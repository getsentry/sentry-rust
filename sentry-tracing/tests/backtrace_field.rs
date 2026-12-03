//! Tests that a `backtrace` field on an error event becomes the event's stack trace.
#![cfg(feature = "backtrace")]

use std::backtrace::Backtrace;

use sentry::protocol::{Context, Event};
use sentry_tracing::ErrorLayer;
use tracing_subscriber::prelude::*;

/// Captures a backtrace the way an error type does when it is created.
#[inline(never)]
fn create_error() -> (std::io::Error, Backtrace) {
    (
        std::io::Error::other("the report couldn't be read"),
        Backtrace::force_capture(),
    )
}

fn capture(log: impl FnOnce()) -> Event<'static> {
    let _subscriber = tracing_subscriber::registry()
        .with(ErrorLayer::new())
        .set_default();
    let mut events = sentry::test::with_captured_events(log);
    assert_eq!(events.len(), 1);
    events.pop().unwrap()
}

fn has_frame(event: &Event, exception: usize, function: &str) -> bool {
    event.exception[exception]
        .stacktrace
        .as_ref()
        .expect("stack trace")
        .frames
        .iter()
        .any(|frame| {
            frame
                .function
                .as_deref()
                .is_some_and(|f| f.contains(function))
        })
}

#[test]
fn backtrace_field_on_message_event_becomes_exception() {
    let event = capture(|| {
        let (error, backtrace) = create_error();
        tracing::error!(r#type = "std::io::Error", backtrace = %backtrace, "{error}");
    });

    assert_eq!(event.message, None);
    assert_eq!(event.exception.len(), 1);
    assert_eq!(event.exception[0].ty, "tracing::error!");
    assert_eq!(
        event.exception[0].value.as_deref(),
        Some("the report couldn't be read")
    );
    assert!(has_frame(&event, 0, "create_error"));

    let Some(Context::Other(fields)) = event.contexts.get("Rust Tracing Fields") else {
        panic!("expected tracing fields");
    };
    assert!(!fields.contains_key("backtrace"));
    assert_eq!(fields.get("type"), Some(&"std::io::Error".into()));
}

#[test]
fn backtrace_field_attaches_to_recorded_error() {
    let event = capture(|| {
        let (error, backtrace) = create_error();
        tracing::error!(
            error = &error as &dyn std::error::Error,
            backtrace = %backtrace,
            "the report failed"
        );
    });

    assert_eq!(event.message.as_deref(), Some("the report failed"));
    assert_eq!(event.exception.len(), 1);
    assert_eq!(
        event.exception[0].value.as_deref(),
        Some("the report couldn't be read")
    );
    assert!(has_frame(&event, 0, "create_error"));
}
