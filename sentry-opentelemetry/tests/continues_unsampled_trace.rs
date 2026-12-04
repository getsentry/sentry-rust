#![expect(missing_docs, reason = "predates lint enforcement")]

mod shared;

use opentelemetry::{
    propagation::TextMapPropagator,
    trace::{TraceContextExt, Tracer, TracerProvider},
    Context,
};
use opentelemetry_sdk::trace::SdkTracerProvider;
use sentry::protocol::{Context as SentryContext, EnvelopeItem};
use sentry_opentelemetry::{SentryPropagator, SentrySpanProcessor};
use std::collections::HashMap;

const INCOMING_TRACE_ID: &str = "4bf92f3577b34da6a3ce929d0e0e4736";

#[test]
fn test_continues_unsampled_trace() {
    let transport = shared::init_sentry(1.0);

    let tracer_provider = SdkTracerProvider::builder()
        .with_span_processor(SentrySpanProcessor::new())
        .build();
    let tracer = tracer_provider.tracer("test");
    let propagator = SentryPropagator::new();

    // The upstream service decided not to sample the trace
    let incoming_headers = HashMap::from([(
        "sentry-trace".to_owned(),
        format!("{INCOMING_TRACE_ID}-00f067aa0ba902b7-0"),
    )]);
    let parent_ctx = propagator.extract_with_context(&Context::new(), &incoming_headers);

    let mut outgoing_headers = HashMap::new();
    let span = tracer.start_with_context("server", &parent_ctx);
    let server_ctx = parent_ctx.with_span(span);
    {
        let _guard = server_ctx.clone().attach();
        sentry::capture_message("Test message", sentry::Level::Error);
        tracer.in_span("client", |client_ctx| {
            propagator.inject_context(&client_ctx, &mut outgoing_headers);
        });
    }
    server_ctx.span().end();

    // The error is still associated with the incoming trace, and no transaction is sent
    let items: Vec<_> = transport
        .fetch_and_clear_envelopes()
        .into_iter()
        .flat_map(|envelope| envelope.into_items())
        .collect();
    let [EnvelopeItem::Event(event)] = items.as_slice() else {
        panic!("Expected only an event, but got {items:#?}");
    };
    let Some(SentryContext::Trace(trace)) = event.contexts.get("trace") else {
        panic!("Missing trace context in event");
    };
    assert_eq!(trace.trace_id.to_string(), INCOMING_TRACE_ID);

    // Downstream services continue the trace and its sampling decision
    let outgoing = &outgoing_headers["sentry-trace"];
    assert!(
        outgoing.starts_with(INCOMING_TRACE_ID) && outgoing.ends_with("-0"),
        "Unexpected outgoing sentry-trace header: {outgoing}"
    );
}
