use std::borrow::Cow;
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;
use std::time::Duration;

use gpui::profiler::hang::{HangMonitorConfig, HangMonitorPollReason, HangTrigger};
use gpui::profiler::journal::ForegroundEvent;
use gpui::App;
use sentry_core::protocol::{Context, Event, Exception, Map, Mechanism, Value};
use sentry_core::{sentry_debug, Hub, Level};

/// How often GPUI's monitor thread looks for hangs that have ended.
const POLL_INTERVAL: Duration = Duration::from_secs(1);

/// Starts to report hangs.
///
/// The returned receiver gets a message when GPUI quits and the last hangs are
/// reported.
pub(crate) fn start(cx: &mut App, hub: Arc<Hub>, threshold: Duration) -> Option<Receiver<()>> {
    let config = HangMonitorConfig {
        threshold,
        frame_budget: threshold,
        interval: POLL_INTERVAL,
    };
    let (sender, finished) = mpsc::channel();
    let result = cx.start_hang_monitor(config, move |poll| {
        for incident in &poll.incidents {
            // The other triggers are slow frames, not hangs.
            if incident.trigger != HangTrigger::Threshold {
                continue;
            }
            for hang in hangs(&incident.contributors) {
                hub.capture_event(hang_event(&hang, incident.during_active_use));
            }
        }
        if poll.reason == HangMonitorPollReason::Flush {
            // The receiver is gone if the quit handler stopped waiting.
            let _ = sender.send(());
        }
    });
    match result {
        Ok(()) => Some(finished),
        Err(error) => {
            sentry_debug!("[sentry-gpui] app hangs are not reported: {error}");
            None
        }
    }
}

/// One block of work on the main thread, from the outermost work to the
/// innermost work that is at least as long as the threshold.
type Hang<'a> = Vec<&'a ForegroundEvent>;

/// Splits the work of an incident, sorted from longest to shortest, into hangs.
///
/// An incident covers everything between two frames, so it can hold hangs that
/// happened one after the other. The work of one hang is nested, such as an
/// input event that runs an action.
fn hangs(contributors: &[ForegroundEvent]) -> Vec<Hang<'_>> {
    let mut hangs: Vec<Hang<'_>> = Vec::new();
    for work in contributors {
        match hangs.iter_mut().find(|hang| contains(hang[0], work)) {
            Some(hang) => {
                // Work next to the innermost work is shorter, so skip it.
                if hang.last().is_some_and(|inner| contains(inner, work)) {
                    hang.push(work);
                }
            }
            None => hangs.push(vec![work]),
        }
    }
    hangs
}

fn contains(outer: &ForegroundEvent, inner: &ForegroundEvent) -> bool {
    outer.start_time() <= inner.start_time() && inner.end_time() <= outer.end_time()
}

fn hang_event(hang: &Hang<'_>, during_active_use: bool) -> Event<'static> {
    let duration = hang[0].duration();
    let cause = Work::from(hang[hang.len().saturating_sub(1)]);

    let blocking_work = hang
        .iter()
        .map(|event| {
            let work = Work::from(*event);
            format!(
                "{} {} ({} ms)",
                work.kind,
                work.name,
                event.duration().as_millis()
            )
            .into()
        })
        .collect();
    let context = Map::from([
        ("duration_ms".into(), millis(duration)),
        ("during_active_use".into(), during_active_use.into()),
        ("blocking_work".into(), Value::Array(blocking_work)),
    ]);

    Event {
        level: Level::Error,
        fingerprint: Cow::Owned(vec![
            "gpui-app-hang".into(),
            cause.kind.into(),
            cause.group.into(),
        ]),
        exception: vec![Exception {
            ty: "App Hang".into(),
            value: Some(format!(
                "{} {} blocked the main thread for {} ms",
                cause.kind,
                cause.name,
                duration.as_millis()
            )),
            mechanism: Some(Mechanism {
                ty: "AppHang".into(),
                // The application recovered, so the session did not crash.
                handled: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        }]
        .into(),
        culprit: Some(cause.name),
        contexts: Map::from([("App Hang".into(), Context::Other(context))]),
        ..Default::default()
    }
}

fn millis(duration: Duration) -> Value {
    u64::try_from(duration.as_millis())
        .unwrap_or(u64::MAX)
        .into()
}

/// Describes work on the main thread.
struct Work {
    kind: &'static str,
    name: String,
    /// The name without the parts that change between releases.
    group: String,
}

impl From<&ForegroundEvent> for Work {
    fn from(event: &ForegroundEvent) -> Self {
        let (kind, name) = match event {
            ForegroundEvent::TaskPoll(task) => {
                let file = task.location.file();
                return Self {
                    kind: "Task",
                    name: format!("{file}:{}", task.location.line()),
                    group: file.into(),
                };
            }
            ForegroundEvent::Action(action) => ("Action", action.name),
            ForegroundEvent::Input(input) => ("Input", input.kind),
            ForegroundEvent::View(view) => ("View", view.name),
            ForegroundEvent::Draw(_) => ("Frame", "draw"),
            ForegroundEvent::Present(_) => ("Frame", "present"),
            ForegroundEvent::SmallPolls(_) => ("Task", "small polls"),
        };
        Self {
            kind,
            name: name.into(),
            group: name.into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::time::Instant;

    use gpui::profiler::journal::InputTiming;
    use gpui::profiler::{ActionTiming, TaskTiming};

    fn at(base: Instant, ms: u64) -> Instant {
        base.checked_add(Duration::from_millis(ms)).unwrap()
    }

    fn action(base: Instant, name: &'static str, start: u64, end: u64) -> ForegroundEvent {
        ForegroundEvent::Action(ActionTiming {
            name,
            start: at(base, start),
            end: at(base, end),
        })
    }

    fn input(base: Instant, start: u64, end: u64) -> ForegroundEvent {
        ForegroundEvent::Input(InputTiming {
            kind: "mouse_up",
            start: at(base, start),
            end: at(base, end),
            caused_invalidation: true,
        })
    }

    fn names(contributors: &[ForegroundEvent]) -> Vec<Vec<String>> {
        hangs(contributors)
            .into_iter()
            .map(|hang| hang.into_iter().map(|work| Work::from(work).name).collect())
            .collect()
    }

    #[test]
    fn nested_work_is_one_hang() {
        let base = Instant::now();
        let work = [
            input(base, 0, 3000),
            action(base, "app::Save", 10, 2900),
            action(base, "app::Format", 20, 2800),
        ];

        assert_eq!(
            names(&work),
            [["mouse_up", "app::Save", "app::Format"].map(String::from)]
        );
    }

    #[test]
    fn consecutive_work_is_separate_hangs() {
        let base = Instant::now();
        let work = [
            action(base, "app::Save", 0, 4000),
            action(base, "app::Load", 5000, 7000),
        ];

        assert_eq!(names(&work), [["app::Save"], ["app::Load"]]);
    }

    #[test]
    fn the_longest_of_two_nested_siblings_is_blamed() {
        let base = Instant::now();
        let work = [
            input(base, 0, 6000),
            action(base, "app::Save", 0, 3500),
            action(base, "app::Load", 3500, 6000),
        ];

        assert_eq!(names(&work), [["mouse_up", "app::Save"]]);
    }

    #[test]
    fn event_describes_the_innermost_work_and_the_full_duration() {
        let base = Instant::now();
        let input = input(base, 0, 3000);
        let action = action(base, "app::Save", 10, 2900);

        let event = hang_event(&vec![&input, &action], true);

        assert_eq!(event.level, Level::Error);
        assert_eq!(
            event.fingerprint.as_ref(),
            ["gpui-app-hang", "Action", "app::Save"]
        );
        let exception = &event.exception.values[0];
        assert_eq!(exception.ty, "App Hang");
        assert_eq!(
            exception.value.as_deref(),
            Some("Action app::Save blocked the main thread for 3000 ms")
        );
        let Some(Context::Other(context)) = event.contexts.get("App Hang") else {
            panic!("event has no hang context");
        };
        assert_eq!(context["duration_ms"], 3000);
        assert_eq!(context["during_active_use"], true);
        assert_eq!(
            context["blocking_work"],
            Value::from(vec![
                "Input mouse_up (3000 ms)",
                "Action app::Save (2890 ms)"
            ])
        );
    }

    #[test]
    fn hang_does_not_crash_the_session() {
        let work = action(Instant::now(), "app::Save", 0, 3000);
        let event = hang_event(&vec![&work], false);
        let mechanism = event.exception.values[0].mechanism.as_ref().unwrap();

        assert_eq!(mechanism.handled, Some(true));
    }

    #[test]
    fn task_group_has_no_line_number() {
        let task = TaskTiming::placeholder();
        let work = Work::from(&ForegroundEvent::TaskPoll(task));

        assert_eq!(work.group, task.location.file());
        assert_eq!(
            work.name,
            format!("{}:{}", work.group, task.location.line())
        );
    }
}
