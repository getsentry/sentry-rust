//! Capture `tracing` spans and events as Sentry traces and structured logs.
//!
//! We recommend enabling these two layers:
//!
//! - [`SpanLayer`] captures `tracing` spans as Sentry transactions and spans.
//! - [`LogLayer`] captures `tracing` events as Sentry structured logs. Requires the `logs` feature.
//!
//! If you would like Sentry issues for error-level `tracing` events, you can also enable
//! [`ErrorLayer`], which captures `tracing` events as Sentry error events, with support for
//! tags and exception information. Error events count against your error quota, which is
//! typically more expensive than logs. See [Errors](#errors).
//!
//! We also provide [`BreadcrumbLayer`], which adds `tracing` events as breadcrumbs on subsequent
//! Sentry error events. This layer primarily exists to support legacy workflows; we recommend
//! [`LogLayer`] instead.
//!
//! For migration from the legacy combined layer, see [`SentryLayer`].
//!
//! # Getting started
//!
//! Enable the `tracing` and `logs` features on `sentry` to use its tracing integration re-export.
//! Set a traces sample rate to capture transactions, then install the span and log layers with
//! explicit level filters:
//!
//! ```
//! # #[cfg(feature = "logs")]
//! # {
//! use sentry::integrations::tracing::{LogLayer, SpanLayer};
//! use tracing_subscriber::filter::LevelFilter;
//! use tracing_subscriber::prelude::*;
//!
//! let _guard = sentry::init(
//!     sentry::ClientOptions::new()
//!         // Use a lower sample rate in production.
//!         .traces_sample_rate(1.0),
//! );
//!
//! tracing_subscriber::registry()
//!     .with(SpanLayer::new().with_filter(LevelFilter::INFO))
//!     .with(LogLayer::new().with_filter(LevelFilter::INFO))
//!     .init();
//! # }
//! ```
//!
//! The layers do not filter by level internally. The filters above capture `INFO`, `WARN`, and
//! `ERROR` telemetry, excluding `DEBUG` and `TRACE`. Adjust each layer's filter independently to
//! control volume. Global subscriber filters also apply and can suppress telemetry before the
//! Sentry layers receive it.
//!
//! # Spans
//!
//! `SpanLayer` creates a Sentry transaction when no Sentry span is active, or a child span
//! otherwise. For example,
//! [`tracing::instrument`](https://docs.rs/tracing/latest/tracing/attr.instrument.html) creates
//! spans for instrumented functions; arguments become span data unless skipped.
//!
//! With the log layer installed, the `info!` event below produces a log associated with the same
//! trace as the instrumented functions:
//!
//! ```
//! #[tracing::instrument]
//! async fn outer() {
//!     inner(42).await;
//! }
//!
//! #[tracing::instrument]
//! async fn inner(value: i32) {
//!     tracing::info!(value, "completed step");
//! }
//! ```
//!
//! By default, the Sentry span name matches the `tracing` span name, and its operation is
//! `<target>::<span name>`.
//!
//! ## Special span fields
//!
//! - `sentry.name` overrides the Sentry span name, including when recorded after creation.
//! - `sentry.op` overrides the Sentry span operation, including when recorded after creation.
//! - `sentry.trace` continues the trace from a `sentry-trace` header. It must be set when a
//!   **root Sentry span** is created, meaning no Sentry span is active in the current scope.
//!   Applying it to a child Sentry span or recording it after creation has no effect.
//!
//! ```
//! #[tracing::instrument(skip_all, fields(
//!     sentry.name = "GET /payments",
//!     sentry.op = "http.server",
//!     sentry.trace = headers.get("sentry-trace").unwrap_or(&"".to_owned()),
//! ))]
//! async fn handle_request(headers: std::collections::HashMap<String, String>) {
//!     // ...
//! }
//! ```
//!
//! ## Spans finishing after their transaction
//!
//! A Sentry span finishes when its `tracing` span closes, which only happens once every handle to
//! the `tracing` span is dropped. If a library holds on to a clone, as `sqlx`'s SQLite driver does,
//! the span can close after its transaction was sent, and is then dropped. To avoid this, manually
//! start a Sentry span around the affected code.
//!
//! # Logs
//!
//! `LogLayer` sends events accepted by its filter as structured logs. Event fields become log
//! attributes.
//!
//! ```
//! tracing::info!(number = 42, my.key = "value", "Processed request");
//! ```
//!
//! # Errors
//!
//! `ErrorLayer` sends events accepted by its filter as Sentry error events, which create Sentry
//! issues. If you would like Sentry issues for `ERROR` events in addition to logs, you can enable
//! the error layer alongside the span and log layers, with an `ERROR` filter:
//!
//! ```
//! # #[cfg(feature = "logs")]
//! # {
//! use sentry::integrations::tracing::{ErrorLayer, LogLayer, SpanLayer};
//! use tracing_subscriber::filter::LevelFilter;
//! use tracing_subscriber::prelude::*;
//!
//! tracing_subscriber::registry()
//!     .with(SpanLayer::new().with_filter(LevelFilter::INFO))
//!     .with(LogLayer::new().with_filter(LevelFilter::INFO))
//!     .with(ErrorLayer::new().with_filter(LevelFilter::ERROR))
//!     .init();
//! # }
//! ```
//!
//! ## Stack traces from where an error was created
//!
//! With the `backtrace` feature, an error event with a `backtrace` field containing a formatted
//! [`std::backtrace::Backtrace`] uses that backtrace as its stack trace. The stack trace goes on
//! the outermost error recorded on the event, or on an exception made from the event's message
//! when the event records no error. A backtrace captured where an error was created shows where
//! it happened, even when the error is logged elsewhere, such as in a framework's error handler:
//!
//! ```
//! # let backtrace = std::backtrace::Backtrace::force_capture();
//! tracing::error!(backtrace = %backtrace, "the report couldn't be read");
//! ```

#![cfg_attr(doc_cfg, feature(doc_cfg))]
#![doc(html_favicon_url = "https://sentry-brand.storage.googleapis.com/favicon.ico")]
#![doc(html_logo_url = "https://sentry-brand.storage.googleapis.com/sentry-glyph-black.png")]

mod converters;
mod layer;

#[cfg(feature = "logs")]
#[expect(deprecated, reason = "re-exporting deprecated legacy mapper helpers")]
pub use converters::log_from_event;
#[expect(deprecated, reason = "re-exporting deprecated legacy mapper helpers")]
pub use converters::{breadcrumb_from_event, event_from_event};
pub use layer::*;

const TAGS_PREFIX: &str = "tags.";
const SENTRY_OP_FIELD: &str = "sentry.op";
const SENTRY_NAME_FIELD: &str = "sentry.name";
const SENTRY_TRACE_FIELD: &str = "sentry.trace";
