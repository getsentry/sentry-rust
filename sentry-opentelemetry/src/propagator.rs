//! An OpenTelemetry [Propagator](https://opentelemetry.io/docs/specs/otel/context/api-propagators/) for Sentry.
//!
//! [`SentryPropagator`] serves two purposes:
//! - extracts Sentry tracing metadata from incoming traces, so that OpenTelemetry spans and the
//!   Sentry spans created by [`crate::processor::SentrySpanProcessor`] continue the incoming trace.
//! - injects Sentry tracing metadata in outgoing traces. This information can be used by
//!   downstream Sentry SDKs to achieve distributed tracing.
//!
//! # Configuration
//!
//! This should be used together with [`crate::processor::SentrySpanProcessor`]. An example of
//! setting up both is provided in the [crate-level documentation](../).

use std::sync::LazyLock;

use opentelemetry::{
    propagation::{text_map_propagator::FieldIter, Extractor, Injector, TextMapPropagator},
    trace::{SpanContext, TraceContextExt, TraceFlags, TraceState},
    Context, SpanId, TraceId,
};
use sentry_core::TracePropagationContext;

use crate::converters::{
    convert_span_id, convert_to_otel_span_id, convert_to_otel_trace_id, convert_trace_id,
};
use crate::processor::SPAN_MAP;

const SENTRY_TRACE_KEY: &str = "sentry-trace";

// list of headers used in the inject operation
static SENTRY_PROPAGATOR_FIELDS: LazyLock<[String; 1]> =
    LazyLock::new(|| [SENTRY_TRACE_KEY.to_owned()]);

/// An OpenTelemetry Propagator that injects and extracts Sentry's tracing headers to achieve
/// distributed tracing.
#[derive(Debug, Copy, Clone)]
pub struct SentryPropagator {}

impl SentryPropagator {
    /// Creates a new `SentryPropagator`
    pub fn new() -> Self {
        Self {}
    }
}

impl Default for SentryPropagator {
    /// Creates a default `SentryPropagator`.
    fn default() -> Self {
        Self::new()
    }
}

impl TextMapPropagator for SentryPropagator {
    fn inject_context(&self, ctx: &Context, injector: &mut dyn Injector) {
        let trace_id = ctx.span().span_context().trace_id();
        let span_id = ctx.span().span_context().span_id();
        let sampled = ctx.span().span_context().is_sampled();
        if trace_id == TraceId::INVALID || span_id == SpanId::INVALID {
            return;
        }
        // Propagate the Sentry span created by `SentrySpanProcessor`, as its sampling decision can
        // differ from the OTEL span's.
        if let Some(sentry_span) = SPAN_MAP.lock().unwrap().get(&convert_span_id(&span_id)) {
            for (key, value) in sentry_span.iter_headers() {
                injector.set(key, value);
            }
            return;
        }
        let trace_context =
            TracePropagationContext::new(convert_trace_id(&trace_id), convert_span_id(&span_id))
                .with_sampled(sampled);
        injector.set(SENTRY_TRACE_KEY, trace_context.sentry_trace_header());
    }

    fn extract_with_context(&self, ctx: &Context, extractor: &dyn Extractor) -> Context {
        let keys = extractor.keys();
        let pairs = keys
            .iter()
            .filter_map(|&key| extractor.get(key).map(|value| (key, value)));
        if let Ok(trace_context) = TracePropagationContext::try_from_headers(pairs) {
            // Continue the incoming trace in OTEL too, so OTEL spans get the same trace ID as their
            // Sentry spans. Marking the remote span as sampled makes OTEL record the spans, and
            // leaves the sampling decision to Sentry, like the OTEL integrations of other SDKs.
            let remote_span_context = SpanContext::new(
                convert_to_otel_trace_id(trace_context.trace_id()),
                convert_to_otel_span_id(trace_context.span_id()),
                TraceFlags::SAMPLED,
                true,
                TraceState::default(),
            );
            return ctx
                .with_value(trace_context)
                .with_remote_span_context(remote_span_context);
        }
        ctx.clone()
    }

    fn fields(&self) -> FieldIter<'_> {
        FieldIter::new(&*SENTRY_PROPAGATOR_FIELDS)
    }
}
