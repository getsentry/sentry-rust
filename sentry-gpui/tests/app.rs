//! End to end test with a GPUI application that opens no window.
//!
//! GPUI has to run on the main thread and can end the process when it quits,
//! so this test has no harness and runs each application in a child process.
//! A small HTTP listener stands in for Sentry.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::Command;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use sentry::protocol::{EnvelopeItem, Event, SessionStatus};
use sentry::Envelope;

const SCENARIO_ENV_VAR: &str = "SENTRY_GPUI_TEST_SCENARIO";
const HANG_THRESHOLD: Duration = Duration::from_millis(250);
const HANG: Duration = Duration::from_millis(600);
const HANG_FINGERPRINT: [&str; 3] = ["gpui-app-hang", "Task", file!()];

fn main() {
    if let Ok(scenario) = std::env::var(SCENARIO_ENV_VAR) {
        run_app(&scenario);
        return;
    }

    reports_hang_and_ends_session();
    reports_hang_right_before_quit();
    does_not_report_hangs_when_turned_off();
}

fn reports_hang_and_ends_session() {
    let items = run_scenario("hang");

    let [event] = &events(&items)[..] else {
        panic!("expected one event: {items:#?}");
    };
    assert_eq!(event.exception.values[0].ty, "App Hang");
    assert_eq!(event.fingerprint.as_ref(), HANG_FINGERPRINT);
    assert_eq!(
        event.tags.get("set_after_init").map(String::as_str),
        Some("yes")
    );
    assert_eq!(last_session(&items), (SessionStatus::Exited, 1));
}

fn reports_hang_right_before_quit() {
    let items = run_scenario("hang-then-quit");

    let [event] = &events(&items)[..] else {
        panic!("expected one event: {items:#?}");
    };
    assert_eq!(event.fingerprint.as_ref(), HANG_FINGERPRINT);
    assert_eq!(last_session(&items), (SessionStatus::Exited, 1));
}

fn does_not_report_hangs_when_turned_off() {
    let items = run_scenario("off");

    assert!(events(&items).is_empty(), "{items:#?}");
    assert_eq!(last_session(&items), (SessionStatus::Exited, 0));
}

fn events(items: &[EnvelopeItem]) -> Vec<&Event<'static>> {
    items
        .iter()
        .filter_map(|item| match item {
            EnvelopeItem::Event(event) => Some(&**event),
            _ => None,
        })
        .collect()
}

fn last_session(items: &[EnvelopeItem]) -> (SessionStatus, u64) {
    items
        .iter()
        .filter_map(|item| match item {
            EnvelopeItem::SessionUpdate(session) => Some((session.status, session.errors)),
            _ => None,
        })
        .next_back()
        .expect("a session was sent")
}

/// Runs the application in a child process and returns what it sent.
fn run_scenario(scenario: &str) -> Vec<EnvelopeItem> {
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind listener");
    let port = listener.local_addr().expect("listener has a port").port();
    let (sender, received) = mpsc::channel();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.expect("accept upload");
            // Send first: the application can quit once it has a response.
            let _ = sender.send(read_envelope(&stream));
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nconnection: close\r\ncontent-length: 0\r\n\r\n")
                .expect("write response");
        }
    });

    let status = Command::new(std::env::current_exe().expect("test has a path"))
        .env(SCENARIO_ENV_VAR, scenario)
        .env("SENTRY_DSN", format!("http://key@127.0.0.1:{port}/1"))
        .status()
        .expect("run the application");
    assert!(status.success(), "{scenario}: {status}");

    // The application waits for a response, so everything has arrived.
    received
        .try_iter()
        .flat_map(|envelope| envelope.items().cloned().collect::<Vec<_>>())
        .collect()
}

fn read_envelope(stream: &TcpStream) -> Envelope {
    let mut reader = BufReader::new(stream);
    let mut length = 0;
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).expect("read header");
        let line = line.trim().to_lowercase();
        if line.is_empty() {
            break;
        }
        if let Some(value) = line.strip_prefix("content-length:") {
            length = value.trim().parse().expect("content-length is a number");
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).expect("read body");
    Envelope::from_slice(&body).expect("parse envelope")
}

fn run_app(scenario: &str) {
    let guard = sentry::init(
        sentry::ClientOptions::new()
            .release("test-app@1.0.0")
            .auto_session_tracking(true),
    );
    // GPUI never returns from `run` on macOS. Behave the same everywhere.
    std::mem::forget(guard);

    let quits_after_hang = scenario == "hang-then-quit";
    let threshold = (scenario != "off").then_some(HANG_THRESHOLD);

    // GPUI does not call quit handlers in headless applications on macOS.
    let app = if cfg!(target_os = "macos") {
        gpui_platform::application()
    } else {
        gpui_platform::headless()
    };
    app.run(move |cx| {
        sentry_gpui::init(cx, sentry_gpui::Options::new().hang_threshold(threshold));
        sentry::configure_scope(|scope| scope.set_tag("set_after_init", "yes"));

        cx.spawn(async move |cx| {
            cx.spawn(async |_| thread::sleep(HANG)).await;
            if !quits_after_hang {
                // Longer than the monitor needs to find the hang.
                cx.background_executor().timer(Duration::from_secs(3)).await;
            }
            cx.update(|cx| cx.quit());
        })
        .detach();
    });
}
