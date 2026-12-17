use std::borrow::Cow;
use std::fmt;
use std::num::NonZeroUsize;
use std::sync::Arc;
use std::time::Duration;

use crate::constants::USER_AGENT;
use crate::performance::{TracesSampler, TransactionContext};
use crate::protocol::{Breadcrumb, Event, Log, Metric, OrganizationId};
use crate::types::Dsn;
use crate::{Integration, IntoDsn, TransportFactory};

/// Type alias for before event/breadcrumb handlers.
pub type BeforeCallback<T> = Arc<dyn Fn(T) -> Option<T> + Send + Sync>;

/// The Session Mode of the SDK.
///
/// Depending on the use-case, the SDK can be set to two different session modes:
///
/// * **Application Mode Sessions**:
///   This mode should be used for user-attended programs, which typically have
///   a single long running session that span the applications' lifetime.
///
/// * **Request Mode Sessions**:
///   This mode is intended for servers that use one session per incoming
///   request, and thus have a lot of very short lived sessions.
///
/// Setting the SDK to *request-mode* sessions means that session durations will
/// not be tracked, and sessions will be pre-aggregated before being sent upstream.
/// This applies both to automatic and manually triggered sessions.
///
/// **NOTE**: Support for *request-mode* sessions was added in Sentry `21.2`.
///
/// See the
/// [Documentation on Session Modes](https://develop.sentry.dev/sdk/sessions/#sdk-considerations)
/// for more information.
///
/// **NOTE**: The `release-health` feature (enabled by default) needs to be enabled for this
/// option to have any effect.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum SessionMode {
    /// Long running application session.
    Application,
    /// Lots of short per-request sessions.
    Request,
}

/// The maximum size of an HTTP request body that the SDK captures.
///
/// Only request bodies that parse as JSON or form data are currently captured.
/// See the Sentry documentation on [attaching request bodies] and [handling sensitive data] for
/// more information.
///
/// [attaching request bodies]: https://develop.sentry.dev/sdk/expected-features/#attaching-request-body-in-server-sdks
/// [handling sensitive data]: https://develop.sentry.dev/sdk/expected-features/data-handling/#sensitive-data
#[derive(Clone, Copy, PartialEq)]
pub enum MaxRequestBodySize {
    /// Don't capture request body
    None,
    /// Capture up to 1000 bytes
    Small,
    /// Capture up to 10000 bytes
    Medium,
    /// Capture entire body
    Always,
    /// Capture up to a specific size
    Explicit(usize),
}

impl MaxRequestBodySize {
    /// Check if the content length is within the size limit.
    pub fn is_within_size_limit(&self, content_length: usize) -> bool {
        match self {
            MaxRequestBodySize::None => false,
            MaxRequestBodySize::Small => content_length <= 1_000,
            MaxRequestBodySize::Medium => content_length <= 10_000,
            MaxRequestBodySize::Always => true,
            MaxRequestBodySize::Explicit(size) => content_length <= *size,
        }
    }
}

/// Defines how traces should be sampled.
///
/// Leaving this at [`Disabled`](Self::Disabled) is distinct from explicitly configuring
/// [`FixedRate`](Self::FixedRate) with a rate of `0.0`. Both disable local transaction sampling
/// when there is no parent sampling decision, but an explicit fixed-rate strategy can still honor
/// an inherited sampling decision.
#[derive(Clone, Default)]
#[non_exhaustive]
pub enum TracesSamplingStrategy {
    /// Sample the trace at a fixed sample rate. The rate should be between 0.0 and 1.0, inclusive.
    FixedRate(f32),
    /// Sample the traces using a [`TracesSampler`] function.
    Function(Arc<TracesSampler>),
    /// Disable tracing.
    #[default]
    Disabled,
}

impl fmt::Debug for TracesSamplingStrategy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::FixedRate(rate) => f.debug_tuple("FixedRate").field(rate).finish(),
            Self::Function(callback) => f
                .debug_tuple("Function")
                .field(&format_args!("{:p}", Arc::as_ptr(callback)))
                .finish(),
            Self::Disabled => f.write_str("Disabled"),
        }
    }
}

/// The sampling strategy for events.
///
/// Currently, we only support fixed rates. This defaults to `Self::FixedRate(1.0)`.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum EventSamplingStrategy {
    /// Sample events at a fixed sample rate. The rate should be between 0.0 and 1.0, inclusive.
    FixedRate(f32),
}

impl Default for EventSamplingStrategy {
    fn default() -> Self {
        Self::FixedRate(1.0)
    }
}

/// The default URL of a local Spotlight server, such as `sentry local`.
const DEFAULT_SPOTLIGHT_URL: &str = "http://localhost:8969/stream";

/// Whether and where to send a copy of every envelope to a local Spotlight server.
///
/// [Spotlight](https://develop.sentry.dev/sdk/foundations/client/integrations/spotlight/), such as
/// `sentry local` from Sentry CLI, shows errors, traces, and logs on the developer's machine.
///
/// Converts from a `bool` (`true` uses `http://localhost:8969/stream`) or from a URL string.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Spotlight {
    /// Send to `http://localhost:8969/stream`, or to the URL in `SENTRY_SPOTLIGHT` when it holds
    /// one.
    Enabled,
    /// Send to this URL. It takes precedence over `SENTRY_SPOTLIGHT`.
    Url(Cow<'static, str>),
    /// Don't send to Spotlight, even when `SENTRY_SPOTLIGHT` is set.
    Disabled,
}

impl Spotlight {
    /// The URL to send envelopes to, or `None` when Spotlight is disabled.
    pub fn url(&self) -> Option<&str> {
        match self {
            Self::Enabled => Some(DEFAULT_SPOTLIGHT_URL),
            Self::Url(url) => Some(url),
            Self::Disabled => None,
        }
    }
}

impl From<bool> for Spotlight {
    fn from(enabled: bool) -> Self {
        if enabled {
            Self::Enabled
        } else {
            Self::Disabled
        }
    }
}

impl From<&'static str> for Spotlight {
    fn from(url: &'static str) -> Self {
        Self::Url(Cow::Borrowed(url))
    }
}

impl From<String> for Spotlight {
    fn from(url: String) -> Self {
        Self::Url(Cow::Owned(url))
    }
}

/// Configuration settings for the client.
///
/// These options are explained in more detail in the general
/// [sentry documentation](https://docs.sentry.io/error-reporting/configuration/?platform=rust).
///
/// # Examples
///
/// ```
/// let _options = sentry::ClientOptions::new().debug(true);
/// ```
#[derive(Clone)]
#[must_use = "ClientOptions must be passed to sentry::init to have any effect"]
#[non_exhaustive]
pub struct ClientOptions {
    // Common options
    /// The DSN to use.
    ///
    /// See [`dsn`](method@ClientOptions::dsn) for details.
    pub dsn: Option<Dsn>,
    /// Enables debug mode.
    ///
    /// See [`debug`](method@ClientOptions::debug) for details.
    pub debug: bool,
    /// The release to be sent with events.
    ///
    /// See [`release`](method@ClientOptions::release) for details.
    pub release: Option<Cow<'static, str>>,
    /// The environment to be sent with events.
    ///
    /// See [`environment`](method@ClientOptions::environment) for details.
    pub environment: Option<Cow<'static, str>>,
    /// The sampling strategy for event submission.
    ///
    /// This can be set to with [`sample_rate`](method@ClientOptions::sample_rate).
    pub event_sampling_strategy: EventSamplingStrategy,
    /// The traces sampling strategy.
    ///
    /// This can be set to a fixed rate with
    /// [`traces_sample_rate`](method@ClientOptions::traces_sample_rate), a function with
    /// [`traces_sampler`](method@ClientOptions::traces_sampler), or can be left at the default
    /// disabled value.
    pub traces_sampling_strategy: TracesSamplingStrategy,
    /// The organization ID used for trace continuation.
    ///
    /// See [`org_id`](method@ClientOptions::org_id) for details.
    pub org_id: Option<OrganizationId>,
    /// Enables strict trace continuation.
    ///
    /// See [`strict_trace_continuation`](method@ClientOptions::strict_trace_continuation) for
    /// details.
    pub strict_trace_continuation: bool,
    /// Maximum number of breadcrumbs.
    ///
    /// See [`max_breadcrumbs`](method@ClientOptions::max_breadcrumbs) for details.
    pub max_breadcrumbs: usize,
    /// Attaches stacktraces to messages.
    ///
    /// See [`attach_stacktrace`](method@ClientOptions::attach_stacktrace) for details.
    pub attach_stacktrace: bool,
    /// Whether to send default PII.
    ///
    /// See [`send_default_pii`](method@ClientOptions::send_default_pii) for details.
    pub send_default_pii: bool,
    /// The server name to be reported.
    ///
    /// See [`server_name`](method@ClientOptions::server_name) for details.
    pub server_name: Option<Cow<'static, str>>,
    /// Module prefixes that are always considered "in_app".
    ///
    /// See [`in_app_include`](method@ClientOptions::in_app_include) for details.
    pub in_app_include: Vec<&'static str>,
    /// Module prefixes that are never "in_app".
    ///
    /// See [`in_app_exclude`](method@ClientOptions::in_app_exclude) for details.
    pub in_app_exclude: Vec<&'static str>,
    // Integration options
    /// A list of integrations to enable.
    ///
    /// See [`integrations`](method@ClientOptions::integrations) and
    /// [`add_integration`](method@ClientOptions::add_integration) for details.
    pub integrations: Vec<Arc<dyn Integration>>,
    /// Whether to add default integrations.
    ///
    /// See [`default_integrations`](method@ClientOptions::default_integrations) for details.
    pub default_integrations: bool,
    // Hooks
    /// Callback that is executed before event sending.
    ///
    /// See [`before_send`](method@ClientOptions::before_send) for details.
    pub before_send: Option<BeforeCallback<Event<'static>>>,
    /// Callback that is executed for each Breadcrumb being added.
    ///
    /// See [`before_breadcrumb`](method@ClientOptions::before_breadcrumb) for details.
    pub before_breadcrumb: Option<BeforeCallback<Breadcrumb>>,
    /// Callback that is executed for each Log being added.
    ///
    /// See [`before_send_log`](method@ClientOptions::before_send_log) for details.
    pub before_send_log: Option<BeforeCallback<Log>>,
    // Transport options
    /// The transport to use.
    ///
    /// See [`transport`](method@ClientOptions::transport) for details.
    pub transport: Option<Arc<dyn TransportFactory>>,
    /// An optional HTTP proxy to use.
    ///
    /// See [`http_proxy`](method@ClientOptions::http_proxy) for details.
    pub http_proxy: Option<Cow<'static, str>>,
    /// An optional HTTPS proxy to use.
    ///
    /// See [`https_proxy`](method@ClientOptions::https_proxy) for details.
    pub https_proxy: Option<Cow<'static, str>>,
    /// The timeout on client drop for draining events on shutdown.
    ///
    /// See [`shutdown_timeout`](method@ClientOptions::shutdown_timeout) for details.
    pub shutdown_timeout: Duration,
    /// The maximum size of an HTTP request body to capture.
    ///
    /// See [`max_request_body_size`](method@ClientOptions::max_request_body_size) for details.
    pub max_request_body_size: MaxRequestBodySize,
    /// The maximum number of commands the transport channel can queue.
    ///
    /// The channel primarily carries envelopes, which are sent to Sentry on a background thread.
    /// If the channel is full — for example, in high-throughput scenarios — new envelopes are
    /// dropped and recorded as queue-overflow client reports, so increasing this value trades
    /// memory usage for reliability. Control commands, such as flushing and shutdown, also count
    /// against this capacity.
    ///
    /// If left unset, each transport uses its own default. The current default is `30` for all
    /// built-in transports, but this is subject to change.
    ///
    /// See [`transport_channel_capacity`](method@ClientOptions::transport_channel_capacity).
    pub transport_channel_capacity: Option<NonZeroUsize>,
    /// Deprecated. Setting this to `false` only disables automatic log capture by the
    /// log-capturing integrations (`log` and `tracing` with the `logs` feature); it does not
    /// disable logs captured manually via [`Hub::capture_log`](crate::Hub::capture_log) and the
    /// `logger_*` macros. Defaults to `true`.
    ///
    /// To stop an integration from sending logs, use its own options to configure what it
    /// captures.
    #[deprecated = "logs captured manually are always sent; only automatic capture by integrations respects this option"]
    pub enable_logs: bool,
    /// Deprecated no-op. Metrics are always enabled, regardless of this option's value.
    #[deprecated = "this option is a deprecated no-op"]
    pub enable_metrics: bool,
    /// Callback that is executed for each [`Metric`] before sending.
    ///
    /// See [`before_send_metric`](method@ClientOptions::before_send_metric) for details.
    pub before_send_metric: Option<BeforeCallback<Metric>>,
    // Other options not documented in Unified API
    /// Whether to disable SSL verification.
    ///
    /// See [`accept_invalid_certs`](method@ClientOptions::accept_invalid_certs) for details.
    pub accept_invalid_certs: bool,
    /// Whether Release Health Session tracking is enabled.
    ///
    /// See [`auto_session_tracking`](method@ClientOptions::auto_session_tracking) for details.
    pub auto_session_tracking: bool,
    /// Determine how Sessions are being tracked.
    ///
    /// See [`session_mode`](method@ClientOptions::session_mode) for details.
    pub session_mode: SessionMode,
    /// The user agent that should be reported.
    ///
    /// See [`user_agent`](method@ClientOptions::user_agent) for details.
    pub user_agent: Cow<'static, str>,
    /// Whether and where to send a copy of every envelope to a local Spotlight server.
    ///
    /// See [`spotlight`](method@ClientOptions::spotlight) for details.
    pub spotlight: Option<Spotlight>,
}

impl ClientOptions {
    /// Creates new Options.
    #[inline]
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the [DSN](field@ClientOptions::dsn) to use.
    ///
    /// # Panics
    ///
    /// Panics if the value fails to parse as a [DSN](`Dsn`).
    #[inline]
    pub fn dsn(self, dsn: &str) -> Self {
        let dsn = Some(dsn.parse().expect("invalid value for DSN"));
        Self { dsn, ..self }
    }

    /// Enables or disables [debug mode](field@ClientOptions::debug).
    ///
    /// In debug mode debug information is printed to stderr to help you understand what sentry is
    /// doing. Defaults to `false`.
    #[inline]
    pub fn debug(self, debug: bool) -> Self {
        Self { debug, ..self }
    }

    /// Sets the [release](field@ClientOptions::release) to be sent with events.
    #[inline]
    pub fn release<T>(self, release: T) -> Self
    where
        T: Into<Cow<'static, str>>,
    {
        let release = Some(release.into());
        Self { release, ..self }
    }

    /// Sets the [release](field@ClientOptions::release) to be sent with events if one is provided.
    ///
    /// Use this with [`release_name!`](crate::release_name), which returns the release as an
    /// `Option`.
    #[inline]
    pub fn maybe_release<T>(self, release: Option<T>) -> Self
    where
        T: Into<Cow<'static, str>>,
    {
        match release {
            Some(release) => self.release(release),
            None => self,
        }
    }

    /// Sets the [environment](field@ClientOptions::environment) to be sent with events.
    ///
    /// Defaults to either `"development"` or `"production"` depending on the `debug_assertions`
    /// cfg-attribute.
    #[inline]
    pub fn environment<T>(self, environment: T) -> Self
    where
        T: Into<Cow<'static, str>>,
    {
        let environment = Some(environment.into());
        Self {
            environment,
            ..self
        }
    }

    /// Sets the [event sampling strategy](field@ClientOptions::event_sampling_strategy) to a fixed
    /// sample rate for event submission.
    ///
    /// Must be between `0.0` and `1.0`. Defaults to `1.0`.
    ///
    /// # Panics
    ///
    /// Panics if the `sample_rate` is outside the allowed range.
    #[inline]
    pub fn sample_rate(self, sample_rate: f32) -> Self {
        if !(0.0..=1.0).contains(&sample_rate) {
            panic!("Sample rate {sample_rate} is outside the allowed range [0.0, 1.0].")
        }

        let event_sampling_strategy = EventSamplingStrategy::FixedRate(sample_rate);

        Self {
            event_sampling_strategy,
            ..self
        }
    }

    /// Sets the [traces sampling strategy](field@ClientOptions::traces_sampling_strategy) to a
    /// fixed sample rate for tracing transactions.
    ///
    /// Must be between `0.0` and `1.0`.
    ///
    /// Calling this method stores an explicit fixed-rate traces sampling strategy, even when the
    /// rate is `0.0`. That is distinct from leaving traces sampling unset, which uses
    /// [`TracesSamplingStrategy::Disabled`].
    ///
    /// # Panics
    ///
    /// Panics if the `traces_sample_rate` is outside the allowed range.
    #[inline]
    pub fn traces_sample_rate(self, traces_sample_rate: f32) -> Self {
        if !(0.0..=1.0).contains(&traces_sample_rate) {
            panic!(
                "Traces sample rate {traces_sample_rate} is outside the allowed range [0.0, 1.0]."
            )
        }

        let traces_sampling_strategy = TracesSamplingStrategy::FixedRate(traces_sample_rate);

        Self {
            traces_sampling_strategy,
            ..self
        }
    }

    /// Sets the [traces sampling strategy](field@ClientOptions::traces_sampling_strategy) to a
    /// sampler callback for tracing transactions.
    ///
    /// Return a sample rate between `0.0` and `1.0` for the transaction in question. This replaces
    /// any fixed-rate strategy configured with [`Self::traces_sample_rate`] and is distinct from
    /// leaving traces sampling unset.
    #[inline]
    pub fn traces_sampler<F>(self, traces_sampler: F) -> Self
    where
        F: Fn(&TransactionContext) -> f32 + Send + Sync + 'static,
    {
        let traces_sampling_strategy =
            TracesSamplingStrategy::Function(Arc::new(traces_sampler) as Arc<TracesSampler>);

        Self {
            traces_sampling_strategy,
            ..self
        }
    }

    /// Sets the [organization ID](field@ClientOptions::org_id) used for trace continuation.
    ///
    /// By default, we infer the organization ID from the DSN when available. Setting this option
    /// overrides the DSN-derived organization ID.
    ///
    /// This option should be used in local Relay and self-hosted setups, as the organization ID
    /// cannot be inferred from the DSN in these cases.
    #[inline]
    pub fn org_id(self, org_id: OrganizationId) -> Self {
        let org_id = Some(org_id);
        Self { org_id, ..self }
    }

    /// Enables or disables [strict trace continuation](field@ClientOptions::strict_trace_continuation).
    ///
    /// Strict trace continuation helps prevent the SDK from continuing traces that originate from
    /// services instrumented with Sentry by another organization.
    ///
    /// By default, the SDK will always continue incoming traces, unless this SDK has an org ID
    /// embedded in the DSN or explicitly set with [`Self::org_id`] **and** the incoming trace
    /// includes a different org ID.
    ///
    /// When strict trace continuation is enabled, the SDK additionally will not continue traces in
    /// the case where one of the SDK's org ID or the incoming trace org ID are missing.
    #[inline]
    pub fn strict_trace_continuation(self, strict_trace_continuation: bool) -> Self {
        Self {
            strict_trace_continuation,
            ..self
        }
    }

    /// Sets the [maximum number of breadcrumbs](field@ClientOptions::max_breadcrumbs).
    ///
    /// Defaults to `100`.
    #[inline]
    pub fn max_breadcrumbs(self, max_breadcrumbs: usize) -> Self {
        Self {
            max_breadcrumbs,
            ..self
        }
    }

    /// Enables or disables [attaching stacktraces](field@ClientOptions::attach_stacktrace) to
    /// messages.
    ///
    /// Defaults to `false`.
    #[inline]
    pub fn attach_stacktrace(self, attach_stacktrace: bool) -> Self {
        Self {
            attach_stacktrace,
            ..self
        }
    }

    /// Enables or disables sending [default PII](field@ClientOptions::send_default_pii).
    ///
    /// This includes information such as potentially sensitive HTTP headers and user IP addresses
    /// in HTTP server integrations. Defaults to `false`.
    #[inline]
    pub fn send_default_pii(self, send_default_pii: bool) -> Self {
        Self {
            send_default_pii,
            ..self
        }
    }

    /// Sets the [server name](field@ClientOptions::server_name) to be reported.
    #[inline]
    pub fn server_name<T>(self, server_name: T) -> Self
    where
        T: Into<Cow<'static, str>>,
    {
        let server_name = Some(server_name.into());
        Self {
            server_name,
            ..self
        }
    }

    /// Sets [module prefixes](field@ClientOptions::in_app_include) that are always considered
    /// in-app.
    #[inline]
    pub fn in_app_include<I>(self, in_app_include: I) -> Self
    where
        I: IntoIterator<Item = &'static str>,
    {
        let in_app_include = in_app_include.into_iter().collect();
        Self {
            in_app_include,
            ..self
        }
    }

    /// Sets [module prefixes](field@ClientOptions::in_app_exclude) that are never considered
    /// in-app.
    #[inline]
    pub fn in_app_exclude<I>(self, in_app_exclude: I) -> Self
    where
        I: IntoIterator<Item = &'static str>,
    {
        let in_app_exclude = in_app_exclude.into_iter().collect();
        Self {
            in_app_exclude,
            ..self
        }
    }

    /// Sets the [integrations](field@ClientOptions::integrations) to enable, replacing the
    /// existing list.
    ///
    /// See [`sentry::integrations`](integrations/index.html#installing-integrations) for how to
    /// use this to enable extra integrations. Use
    /// [`add_integration`](method@ClientOptions::add_integration) to append.
    #[inline]
    pub fn integrations<I>(self, integrations: I) -> Self
    where
        I: IntoIterator<Item = Arc<dyn Integration>>,
    {
        let integrations = integrations.into_iter().collect();
        Self {
            integrations,
            ..self
        }
    }

    /// Enables or disables [default integrations](field@ClientOptions::default_integrations).
    ///
    /// See [`sentry::integrations`](integrations/index.html#default-integrations) for details.
    /// Defaults to `true`.
    #[inline]
    pub fn default_integrations(self, default_integrations: bool) -> Self {
        Self {
            default_integrations,
            ..self
        }
    }

    /// Sets the [callback](field@ClientOptions::before_send) that is executed before event
    /// sending.
    #[inline]
    pub fn before_send<F>(self, before_send: F) -> Self
    where
        F: Fn(Event<'static>) -> Option<Event<'static>> + Send + Sync + 'static,
    {
        let before_send = Some(Arc::new(before_send) as BeforeCallback<Event<'static>>);
        Self {
            before_send,
            ..self
        }
    }

    /// Sets the [callback](field@ClientOptions::before_breadcrumb) that is executed before adding
    /// each breadcrumb.
    #[inline]
    pub fn before_breadcrumb<F>(self, before_breadcrumb: F) -> Self
    where
        F: Fn(Breadcrumb) -> Option<Breadcrumb> + Send + Sync + 'static,
    {
        let before_breadcrumb = Some(Arc::new(before_breadcrumb) as BeforeCallback<Breadcrumb>);
        Self {
            before_breadcrumb,
            ..self
        }
    }

    /// Sets the [callback](field@ClientOptions::before_send_log) that is executed before sending
    /// each log.
    #[cfg(feature = "logs")]
    #[inline]
    pub fn before_send_log<F>(self, before_send_log: F) -> Self
    where
        F: Fn(Log) -> Option<Log> + Send + Sync + 'static,
    {
        let before_send_log = Some(Arc::new(before_send_log) as BeforeCallback<Log>);
        Self {
            before_send_log,
            ..self
        }
    }

    /// Sets the [callback](field@ClientOptions::before_send_metric) that is executed before
    /// sending each metric.
    ///
    /// This callback can modify a metric or return `None` to drop it.
    #[cfg(feature = "metrics")]
    #[inline]
    pub fn before_send_metric<F>(self, before_send_metric: F) -> Self
    where
        F: Fn(Metric) -> Option<Metric> + Send + Sync + 'static,
    {
        let before_send_metric = Some(Arc::new(before_send_metric) as BeforeCallback<Metric>);
        Self {
            before_send_metric,
            ..self
        }
    }

    /// Sets the [transport](field@ClientOptions::transport) to use.
    ///
    /// This is typically either a function taking the client options by reference and returning a
    /// transport, an `Arc<Transport>`, or the `DefaultTransportFactory`. Types that do not
    /// implement [`TransportFactory`] use direct field assignment.
    #[inline]
    pub fn transport<T: TransportFactory + 'static>(self, transport: T) -> Self {
        let transport = Some(Arc::new(transport) as Arc<dyn TransportFactory>);
        Self { transport, ..self }
    }

    /// Sets the optional [HTTP proxy](field@ClientOptions::http_proxy) to use.
    ///
    /// This defaults to the `http_proxy` environment variable.
    #[inline]
    pub fn http_proxy<T>(self, http_proxy: T) -> Self
    where
        T: Into<Cow<'static, str>>,
    {
        let http_proxy = Some(http_proxy.into());
        Self { http_proxy, ..self }
    }

    /// Sets the optional [HTTPS proxy](field@ClientOptions::https_proxy) to use.
    ///
    /// This defaults to the `HTTPS_PROXY` environment variable, or `http_proxy` if that one
    /// exists.
    #[inline]
    pub fn https_proxy<T>(self, https_proxy: T) -> Self
    where
        T: Into<Cow<'static, str>>,
    {
        let https_proxy = Some(https_proxy.into());
        Self {
            https_proxy,
            ..self
        }
    }

    /// Sets the [shutdown drain timeout](field@ClientOptions::shutdown_timeout).
    ///
    /// Defaults to 2 seconds.
    #[inline]
    pub fn shutdown_timeout(self, shutdown_timeout: Duration) -> Self {
        Self {
            shutdown_timeout,
            ..self
        }
    }

    /// Sets the [maximum request body size](field@ClientOptions::max_request_body_size) to
    /// capture.
    ///
    /// Controls the maximum size of an HTTP request body that can be captured when using HTTP
    /// server integrations. Needs [`send_default_pii`](method@ClientOptions::send_default_pii) to
    /// be enabled to have any effect. Defaults to [`MaxRequestBodySize::Medium`].
    #[inline]
    pub fn max_request_body_size(self, max_request_body_size: MaxRequestBodySize) -> Self {
        Self {
            max_request_body_size,
            ..self
        }
    }

    /// Sets the
    /// [transport channel capacity](field@ClientOptions::transport_channel_capacity).
    ///
    /// The smallest usable channel capacity is `1`. If `0` is passed, the capacity is clamped
    /// to `1` and a debug message is emitted.
    #[inline]
    pub fn transport_channel_capacity(self, transport_channel_capacity: usize) -> Self {
        #[cfg_attr(not(feature = "client"), expect(clippy::unnecessary_lazy_evaluations))]
        let transport_channel_capacity = NonZeroUsize::new(transport_channel_capacity)
            .unwrap_or_else(|| {
                #[cfg(feature = "client")]
                sentry_debug!("cannot set transport channel capacity to 0; clamping to 1");
                NonZeroUsize::MIN
            })
            .into();
        Self {
            transport_channel_capacity,
            ..self
        }
    }

    /// Deprecated. Setting [`enable_logs`](field@ClientOptions::enable_logs) to `false` only
    /// disables automatic log capture by the log-capturing integrations (`log` and `tracing`
    /// with the `logs` feature); it does not disable logs captured manually via
    /// [`Hub::capture_log`](crate::Hub::capture_log) and the `logger_*` macros.
    ///
    /// To stop an integration from sending logs, use its own options to configure what it
    /// captures. Alternatively, use [`Self::before_send_log`] to filter logs.
    #[deprecated = "logs captured manually are always sent; only automatic capture by integrations respects this option"]
    #[inline]
    pub fn enable_logs(self, enable_logs: bool) -> Self {
        Self {
            #[expect(deprecated, reason = "need to set deprecated field")]
            enable_logs,
            ..self
        }
    }

    /// This function is a no-op, as it sets the deprecated field
    /// [`enable_metrics`](field@ClientOptions::enable_metrics). Metrics are always enabled.
    ///
    /// To stop sending metrics, simply remove any calls to our metrics APIs.
    #[deprecated = "this function sets a no-op option"]
    #[inline]
    pub fn enable_metrics(self, enable_metrics: bool) -> Self {
        Self {
            #[expect(deprecated, reason = "need to set deprecated field")]
            enable_metrics,
            ..self
        }
    }

    /// Enables or disables
    /// [accepting invalid TLS certificates](field@ClientOptions::accept_invalid_certs).
    ///
    /// This introduces significant vulnerabilities, and should only be used as a last resort.
    /// Defaults to `false`.
    #[inline]
    pub fn accept_invalid_certs(self, accept_invalid_certs: bool) -> Self {
        Self {
            accept_invalid_certs,
            ..self
        }
    }

    /// Enables or disables
    /// [automatic session tracking](field@ClientOptions::auto_session_tracking).
    ///
    /// When enabled, a new "user-mode" session is started at `sentry::init` and persists for the
    /// application lifetime. Defaults to `false`.
    #[cfg(feature = "release-health")]
    #[inline]
    pub fn auto_session_tracking(self, auto_session_tracking: bool) -> Self {
        Self {
            auto_session_tracking,
            ..self
        }
    }

    /// Sets how [sessions are tracked](field@ClientOptions::session_mode).
    ///
    /// See [`SessionMode`] for the available modes. Defaults to [`SessionMode::Application`].
    #[cfg(feature = "release-health")]
    #[inline]
    pub fn session_mode(self, session_mode: SessionMode) -> Self {
        Self {
            session_mode,
            ..self
        }
    }

    /// Sets the [user agent](field@ClientOptions::user_agent) that should be reported.
    ///
    /// Defaults to the SDK user agent.
    #[inline]
    pub fn user_agent<T>(self, user_agent: T) -> Self
    where
        T: Into<Cow<'static, str>>,
    {
        let user_agent = user_agent.into();
        Self { user_agent, ..self }
    }

    /// Sends a copy of every envelope to a local [`Spotlight`] server, such as
    /// `sentry local`.
    ///
    /// [`sentry::init`] also reads the `SENTRY_SPOTLIGHT` environment variable, which
    /// `sentry local run` sets:
    ///
    /// - `true` uses the URL in `SENTRY_SPOTLIGHT` if it holds one, and
    ///   `http://localhost:8969/stream` otherwise.
    /// - A URL string is used as is, even when `SENTRY_SPOTLIGHT` holds another URL.
    /// - `false` turns Spotlight off, even when `SENTRY_SPOTLIGHT` is set.
    /// - Left unset, `SENTRY_SPOTLIGHT` alone decides.
    ///
    /// Spotlight works without a DSN. Envelopes then go only to Spotlight.
    ///
    /// [`sentry::init`]: https://docs.rs/sentry/latest/sentry/fn.init.html
    ///
    /// # Examples
    ///
    /// ```
    /// let options = sentry::ClientOptions::new().spotlight(true);
    /// let options = sentry::ClientOptions::new().spotlight("http://localhost:8969/stream");
    /// ```
    #[inline]
    pub fn spotlight<T>(self, spotlight: T) -> Self
    where
        T: Into<Spotlight>,
    {
        Self {
            spotlight: Some(spotlight.into()),
            ..self
        }
    }

    /// Adds a configured integration to the options.
    ///
    /// # Examples
    ///
    /// ```
    /// struct MyIntegration;
    ///
    /// impl sentry::Integration for MyIntegration {}
    ///
    /// let options = sentry::ClientOptions::new().add_integration(MyIntegration);
    /// assert_eq!(options.integrations.len(), 1);
    /// ```
    #[inline]
    pub fn add_integration<I: Integration>(mut self, integration: I) -> Self {
        self.integrations.push(Arc::new(integration));
        self
    }
}
impl fmt::Debug for ClientOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        #[derive(Debug)]
        struct BeforeSend;
        let before_send = self.before_send.as_ref().map(|_| BeforeSend);
        #[derive(Debug)]
        struct BeforeBreadcrumb;
        let before_breadcrumb = self.before_breadcrumb.as_ref().map(|_| BeforeBreadcrumb);
        let before_send_log = {
            #[derive(Debug)]
            struct BeforeSendLog;
            self.before_send_log.as_ref().map(|_| BeforeSendLog)
        };
        let before_send_metric = {
            #[derive(Debug)]
            struct BeforeSendMetric;
            self.before_send_metric.as_ref().map(|_| BeforeSendMetric)
        };
        #[derive(Debug)]
        struct TransportFactory;

        let integrations: Vec<_> = self.integrations.iter().map(|i| i.name()).collect();

        let mut debug_struct = f.debug_struct("ClientOptions");
        debug_struct
            .field("dsn", &self.dsn)
            .field("debug", &self.debug)
            .field("release", &self.release)
            .field("environment", &self.environment)
            .field("event_sampling_strategy", &self.event_sampling_strategy)
            .field("traces_sampling_strategy", &self.traces_sampling_strategy)
            .field("max_breadcrumbs", &self.max_breadcrumbs)
            .field("attach_stacktrace", &self.attach_stacktrace)
            .field("send_default_pii", &self.send_default_pii)
            .field("server_name", &self.server_name)
            .field("in_app_include", &self.in_app_include)
            .field("in_app_exclude", &self.in_app_exclude)
            .field("integrations", &integrations)
            .field("default_integrations", &self.default_integrations)
            .field("before_send", &before_send)
            .field("before_breadcrumb", &before_breadcrumb)
            .field("transport", &TransportFactory)
            .field("http_proxy", &self.http_proxy)
            .field("https_proxy", &self.https_proxy)
            .field("shutdown_timeout", &self.shutdown_timeout)
            .field(
                "transport_channel_capacity",
                &self.transport_channel_capacity,
            )
            .field("accept_invalid_certs", &self.accept_invalid_certs)
            .field("auto_session_tracking", &self.auto_session_tracking)
            .field("session_mode", &self.session_mode)
            .field(
                "enable_logs",
                #[expect(deprecated, reason = "still need to debug-log this field")]
                &self.enable_logs,
            )
            .field("before_send_log", &before_send_log)
            .field(
                "enable_metrics",
                #[expect(deprecated, reason = "still need to debug-log this field")]
                &self.enable_metrics,
            )
            .field("before_send_metric", &before_send_metric)
            .field("org_id", &self.org_id)
            .field("strict_trace_continuation", &self.strict_trace_continuation)
            .field("user_agent", &self.user_agent)
            .field("spotlight", &self.spotlight)
            .finish()
    }
}

impl Default for ClientOptions {
    fn default() -> ClientOptions {
        ClientOptions {
            dsn: None,
            org_id: None,
            strict_trace_continuation: false,
            debug: false,
            release: None,
            environment: None,
            event_sampling_strategy: Default::default(),
            traces_sampling_strategy: Default::default(),
            max_breadcrumbs: 100,
            attach_stacktrace: false,
            send_default_pii: false,
            server_name: None,
            in_app_include: vec![],
            in_app_exclude: vec![],
            integrations: vec![],
            default_integrations: true,
            before_send: None,
            before_breadcrumb: None,
            transport: None,
            http_proxy: None,
            https_proxy: None,
            shutdown_timeout: Duration::from_secs(2),
            accept_invalid_certs: false,
            auto_session_tracking: false,
            session_mode: SessionMode::Application,
            user_agent: Cow::Borrowed(USER_AGENT),
            max_request_body_size: MaxRequestBodySize::Medium,
            transport_channel_capacity: None,
            #[expect(deprecated, reason = "still need to set deprecated fields")]
            enable_logs: true,
            before_send_log: None,
            #[expect(deprecated, reason = "still need to set deprecated fields")]
            enable_metrics: true,
            before_send_metric: None,
            spotlight: None,
        }
    }
}

impl<T: IntoDsn> From<(T, ClientOptions)> for ClientOptions {
    fn from((into_dsn, mut opts): (T, ClientOptions)) -> ClientOptions {
        opts.dsn = into_dsn.into_dsn().expect("invalid value for DSN");
        opts
    }
}

impl<T: IntoDsn> From<T> for ClientOptions {
    fn from(into_dsn: T) -> ClientOptions {
        ClientOptions {
            dsn: into_dsn.into_dsn().expect("invalid value for DSN"),
            ..ClientOptions::default()
        }
    }
}
