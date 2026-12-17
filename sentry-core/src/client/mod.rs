use std::any::TypeId;
use std::borrow::Cow;
#[cfg(any(feature = "logs", feature = "metrics"))]
use std::collections::BTreeMap;
use std::fmt;
use std::panic::RefUnwindSafe;
use std::sync::Arc;
#[cfg(any(feature = "logs", feature = "metrics", feature = "release-health"))]
use std::sync::RwLock;
use std::time::Duration;

#[cfg(feature = "metrics")]
use crate::metrics::IntoProtocolMetric;
#[cfg(feature = "release-health")]
use crate::protocol::SessionUpdate;
use crate::transport::TransportOptions;
use rand::random;
use sentry_types::protocol::v7::client_report::{
    Category as ClientReportCategory, LossSource, Reason as ClientReportReason,
};
use sentry_types::random_uuid;

#[cfg(any(feature = "logs", feature = "metrics"))]
use self::batcher::Batcher;
use crate::constants::SDK_INFO;
use crate::protocol::{ClientSdkInfo, Event};
#[cfg(feature = "release-health")]
use crate::session::SessionFlusher;
use crate::spotlight::{SpotlightEndpoint, SpotlightTransport};
use crate::types::{Dsn, Uuid};
#[cfg(feature = "release-health")]
use crate::SessionMode;
use crate::{
    ClientOptions, Envelope, EventSamplingStrategy, Hub, Integration, Scope, TransportFactory,
};

#[cfg(feature = "logs")]
use sentry_types::protocol::v7::Context;
#[cfg(feature = "logs")]
use sentry_types::protocol::v7::Log;
#[cfg(any(feature = "logs", feature = "metrics"))]
use sentry_types::protocol::v7::LogAttribute;
#[cfg(feature = "metrics")]
use sentry_types::protocol::v7::Metric;

mod batcher;
mod envelope_sender;

pub(crate) mod client_reports;

pub(crate) use self::envelope_sender::EnvelopeSender;

/// Functional implementation of how an event's sample rate is chosen.
fn event_sample_rate(event_sampling_strategy: &EventSamplingStrategy) -> f32 {
    match event_sampling_strategy {
        &EventSamplingStrategy::FixedRate(rate) => rate,
    }
}

impl<T: Into<ClientOptions>> From<T> for Client {
    fn from(o: T) -> Client {
        Client::with_options(o.into())
    }
}

/// The Sentry Client.
///
/// The Client is responsible for event processing and sending events to the
/// sentry server via the configured [`Transport`]. It can be created from a
/// [`ClientOptions`].
///
/// See the [Unified API] document for more details.
///
/// # Examples
///
/// ```
/// sentry::Client::from(sentry::ClientOptions::default());
/// ```
///
/// [`ClientOptions`]: struct.ClientOptions.html
/// [`Transport`]: trait.Transport.html
/// [Unified API]: https://develop.sentry.dev/sdk/unified-api/
pub struct Client {
    options: ClientOptions,
    envelope_sender: EnvelopeSender,
    #[cfg(feature = "release-health")]
    session_flusher: RwLock<Option<SessionFlusher>>,
    #[cfg(feature = "logs")]
    logs_batcher: RwLock<Option<Batcher<Log>>>,
    #[cfg(feature = "metrics")]
    metrics_batcher: RwLock<Option<Batcher<Metric>>>,
    #[cfg(feature = "logs")]
    default_log_attributes: Option<BTreeMap<String, LogAttribute>>,
    #[cfg(feature = "metrics")]
    default_metric_attributes: BTreeMap<Cow<'static, str>, LogAttribute>,
    integrations: Vec<(TypeId, Arc<dyn Integration>)>,
    pub(crate) sdk_info: ClientSdkInfo,
}

impl fmt::Debug for Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Client")
            .field("dsn", &self.dsn())
            .field("options", &self.options)
            .finish()
    }
}

impl Clone for Client {
    fn clone(&self) -> Client {
        let envelope_sender = self.envelope_sender.clone_with_new_transport_slot();

        #[cfg(feature = "release-health")]
        let session_flusher = RwLock::new(Some(SessionFlusher::new(
            envelope_sender.clone(),
            self.options.session_mode,
        )));

        #[cfg(feature = "logs")]
        let logs_batcher = RwLock::new(Some(Batcher::new(envelope_sender.clone())));

        #[cfg(feature = "metrics")]
        let metrics_batcher = RwLock::new(Some(Batcher::new(envelope_sender.clone())));

        Client {
            options: self.options.clone(),
            envelope_sender,
            #[cfg(feature = "release-health")]
            session_flusher,
            #[cfg(feature = "logs")]
            logs_batcher,
            #[cfg(feature = "metrics")]
            metrics_batcher,
            #[cfg(feature = "logs")]
            default_log_attributes: self.default_log_attributes.clone(),
            #[cfg(feature = "metrics")]
            default_metric_attributes: self.default_metric_attributes.clone(),
            integrations: self.integrations.clone(),
            sdk_info: self.sdk_info.clone(),
        }
    }
}

impl Client {
    /// Creates a new Sentry client from a config.
    ///
    /// # Supported Configs
    ///
    /// The following common values are supported for the client config:
    ///
    /// * `ClientOptions`: configure the client with the given client options.
    /// * `()` or empty string: Disable the client.
    /// * `&str` / `String` / `&OsStr` / `String`: configure the client with the given DSN.
    /// * `Dsn` / `&Dsn`: configure the client with a given DSN.
    /// * `(Dsn, ClientOptions)`: configure the client from the given DSN and optional options.
    ///
    /// The `Default` implementation of `ClientOptions` pulls in the DSN from the
    /// `SENTRY_DSN` environment variable.
    ///
    /// # Panics
    ///
    /// The `Into<ClientOptions>` implementations can panic for the forms where a DSN needs to be
    /// parsed.  If you want to handle invalid DSNs you need to parse them manually by calling
    /// parse on it and handle the error.
    pub fn from_config<O: Into<ClientOptions>>(opts: O) -> Client {
        Client::with_options(opts.into())
    }

    /// Creates a new sentry client for the given options.
    ///
    /// If the DSN on the options is set to `None` the client will be entirely
    /// disabled.
    pub fn with_options(mut options: ClientOptions) -> Client {
        // Create the main hub eagerly to avoid problems with the background thread
        // See https://github.com/getsentry/sentry-rust/issues/237
        Hub::with_current(|_| {});

        let envelope_sender = build_envelope_sender(&options);
        let mut sdk_info = SDK_INFO.clone();

        // NOTE: We do not filter out duplicate integrations based on their
        // TypeId.
        let integrations: Vec<_> = options
            .integrations
            .iter()
            .map(|integration| (integration.as_ref().type_id(), integration.clone()))
            .collect();

        for (_, integration) in integrations.iter() {
            integration.setup(&mut options);
            sdk_info.integrations.push(integration.name().to_string());
        }

        #[cfg(feature = "release-health")]
        let session_flusher = RwLock::new(Some(SessionFlusher::new(
            envelope_sender.clone(),
            options.session_mode,
        )));

        #[cfg(feature = "logs")]
        let logs_batcher = RwLock::new(Some(Batcher::new(envelope_sender.clone())));

        #[cfg(feature = "metrics")]
        let metrics_batcher = RwLock::new(Some(Batcher::new(envelope_sender.clone())));

        let client = Client {
            options,
            envelope_sender,
            #[cfg(feature = "release-health")]
            session_flusher,
            #[cfg(feature = "logs")]
            logs_batcher,
            #[cfg(feature = "metrics")]
            metrics_batcher,
            #[cfg(feature = "logs")]
            default_log_attributes: None,
            #[cfg(feature = "metrics")]
            default_metric_attributes: Default::default(),
            integrations,
            sdk_info,
        };

        #[cfg(feature = "logs")]
        let client = client.with_cached_default_log_attributes();

        #[cfg(feature = "metrics")]
        let client = client.with_cached_default_metric_attributes();

        client
    }

    #[cfg(feature = "logs")]
    fn with_cached_default_log_attributes(mut self) -> Self {
        let mut attributes = BTreeMap::new();

        if let Some(environment) = self.options.environment.as_ref() {
            attributes.insert("sentry.environment".to_owned(), environment.clone().into());
        }

        if let Some(release) = self.options.release.as_ref() {
            attributes.insert("sentry.release".to_owned(), release.clone().into());
        }

        attributes.insert(
            "sentry.sdk.name".to_owned(),
            self.sdk_info.name.to_owned().into(),
        );

        attributes.insert(
            "sentry.sdk.version".to_owned(),
            self.sdk_info.version.to_owned().into(),
        );

        // Process a fake event through integrations, so that `ContextIntegration` (if available)
        // provides the OS Context.
        // This is needed as that integration adds the OS Context to events using an event
        // processor, which logs don't go through.
        // We cannot get the `ContextIntegration` directly, as its type lives in `sentry-contexts`,
        // which `sentry-core` doesn't depend on.
        let mut fake_event = Event::default();
        for (_, integration) in self.integrations.iter() {
            if let Some(res) = integration.process_event(fake_event.clone(), &self.options) {
                fake_event = res;
            }
        }

        if let Some(Context::Os(os)) = fake_event.contexts.get("os") {
            if let Some(name) = os.name.as_ref() {
                attributes.insert("os.name".to_owned(), name.to_owned().into());
            }
            if let Some(version) = os.version.as_ref() {
                attributes.insert("os.version".to_owned(), version.to_owned().into());
            }
        }

        if let Some(server) = &self.options.server_name {
            attributes.insert("server.address".to_owned(), server.clone().into());
        }

        self.default_log_attributes = Some(attributes);

        self
    }

    #[cfg(feature = "metrics")]
    fn with_cached_default_metric_attributes(mut self) -> Self {
        let always_present_attributes = [
            ("sentry.sdk.name", &self.sdk_info.name),
            ("sentry.sdk.version", &self.sdk_info.version),
        ]
        .into_iter()
        .map(|(name, value)| (name.into(), value.as_str().into()));

        let maybe_present_attributes = [
            ("sentry.environment", &self.options.environment),
            ("sentry.release", &self.options.release),
            ("server.address", &self.options.server_name),
        ]
        .into_iter()
        .filter_map(|(name, value)| value.clone().map(|value| (name.into(), value.into())));

        self.default_metric_attributes = maybe_present_attributes
            .chain(always_present_attributes)
            .collect();

        self
    }

    pub(crate) fn get_integration<I>(&self) -> Option<&I>
    where
        I: Integration,
    {
        let id = TypeId::of::<I>();
        let integration = &self.integrations.iter().find(|(iid, _)| *iid == id)?.1;
        integration.as_ref().as_any().downcast_ref()
    }

    /// Prepares an event for transmission to sentry.
    pub fn prepare_event(
        &self,
        mut event: Event<'static>,
        scope: Option<&Scope>,
    ) -> Option<Event<'static>> {
        // event_id and sdk_info are set before the processors run so that the
        // processors can poke around in that data.
        if event.event_id.is_nil() {
            event.event_id = random_uuid();
        }

        if event.sdk.is_none() {
            // NOTE: we need to clone here because `Event` must be `'static`
            event.sdk = Some(Cow::Owned(self.sdk_info.clone()));
        }

        if let Some(scope) = scope {
            event = match scope.apply_to_event(event) {
                Some(event) => event,
                None => {
                    self.record_lost_event(ClientReportReason::EventProcessor);
                    return None;
                }
            };
        }

        for (_, integration) in self.integrations.iter() {
            let id = event.event_id;
            event = match integration.process_event(event, &self.options) {
                Some(event) => event,
                None => {
                    sentry_debug!("integration dropped event {:?}", id);
                    self.record_lost_event(ClientReportReason::EventProcessor);
                    return None;
                }
            }
        }

        if event.release.is_none() {
            event.release.clone_from(&self.options.release);
        }
        if event.environment.is_none() {
            event.environment.clone_from(&self.options.environment);
        }
        if event.server_name.is_none() {
            event.server_name.clone_from(&self.options.server_name);
        }
        if &event.platform == "other" {
            event.platform = "native".into();
        }

        if let Some(ref func) = self.options.before_send {
            sentry_debug!("invoking before_send callback");
            let id = event.event_id;
            if let Some(processed_event) = func(event) {
                event = processed_event;
            } else {
                sentry_debug!("before_send dropped event {:?}", id);
                self.record_lost_event(ClientReportReason::BeforeSend);
                return None;
            }
        }

        #[cfg(feature = "release-health")]
        if let Some(scope) = scope {
            scope.update_session_from_event(&event);
        }

        let sample_rate = event_sample_rate(&self.options.event_sampling_strategy);
        if !self.sample_should_send(sample_rate) {
            self.record_lost_event(ClientReportReason::SampleRate);
            None
        } else {
            Some(event)
        }
    }

    /// Returns the options of this client.
    pub fn options(&self) -> &ClientOptions {
        &self.options
    }

    /// Returns the DSN that constructed this client.
    pub fn dsn(&self) -> Option<&Dsn> {
        self.options.dsn.as_ref()
    }

    /// Quick check to see if the client is enabled.
    ///
    /// The Client is enabled if it has a valid DSN and Transport configured, or if it sends to
    /// [Spotlight](crate::Spotlight).
    ///
    /// # Examples
    ///
    /// ```
    /// let client = sentry::Client::from(sentry::ClientOptions::new());
    /// assert!(!client.is_enabled());
    ///
    /// let dsn = "https://public@example.com/1";
    /// let transport = sentry::test::TestTransport::new();
    /// let client = sentry::Client::from((
    ///     dsn,
    ///     sentry::ClientOptions::new().transport(transport),
    /// ));
    /// assert!(client.is_enabled());
    /// ```
    pub fn is_enabled(&self) -> bool {
        // The sender exists only for a DSN with a transport, or for Spotlight.
        self.envelope_sender.is_enabled()
    }

    /// Captures an event and sends it to sentry.
    pub fn capture_event(&self, event: Event<'static>, scope: Option<&Scope>) -> Uuid {
        let mut event_id = Default::default();
        self.envelope_sender.send_envelope_with(|| {
            self.prepare_event(event, scope).map(|event| {
                event_id = event.event_id;
                let mut envelope: Envelope = event.into();
                // For request-mode sessions, we aggregate them all instead of
                // flushing them out early.
                #[cfg(feature = "release-health")]
                if self.options.session_mode == SessionMode::Application {
                    let session_item = scope.and_then(|scope| {
                        scope
                            .session
                            .lock()
                            .unwrap()
                            .as_mut()
                            .and_then(|session| session.create_envelope_item())
                    });
                    if let Some(session_item) = session_item {
                        envelope.add_item(session_item);
                    }
                }

                if let Some(scope) = scope {
                    for attachment in scope.attachments.iter().cloned() {
                        envelope.add_item(attachment);
                    }
                }

                envelope
            })
        });
        event_id
    }

    pub(crate) fn record_lost_data<L>(&self, data: &L, reason: ClientReportReason)
    where
        L: LossSource + ?Sized,
    {
        self.envelope_sender.record_lost_data(data, reason);
    }

    /// Records `quantity` lost items for `category` and `reason`.
    fn record_loss(
        &self,
        category: ClientReportCategory,
        reason: ClientReportReason,
        quantity: u64,
    ) {
        self.envelope_sender.record_loss(category, reason, quantity);
    }

    /// Records one lost error event for `reason`.
    fn record_lost_event(&self, reason: ClientReportReason) {
        self.record_loss(ClientReportCategory::Error, reason, 1);
    }

    /// Sends the specified [`Envelope`] to sentry.
    pub fn send_envelope(&self, envelope: Envelope) {
        self.envelope_sender.send_envelope(envelope);
    }

    #[cfg(feature = "release-health")]
    pub(crate) fn enqueue_session(&self, session_update: SessionUpdate<'static>) {
        if let Some(ref flusher) = *self.session_flusher.read().unwrap() {
            flusher.enqueue(session_update);
        }
    }

    /// Drains all pending events without shutting down.
    pub fn flush(&self, timeout: Option<Duration>) -> bool {
        #[cfg(feature = "release-health")]
        if let Some(ref flusher) = *self.session_flusher.read().unwrap() {
            flusher.flush();
        }
        #[cfg(feature = "logs")]
        if let Some(ref batcher) = *self.logs_batcher.read().unwrap() {
            batcher.flush();
        }
        #[cfg(feature = "metrics")]
        if let Some(ref batcher) = *self.metrics_batcher.read().unwrap() {
            batcher.flush();
        }
        self.envelope_sender
            .flush(timeout.unwrap_or(self.options.shutdown_timeout))
    }

    /// Drains all pending events and shuts down the transport behind the
    /// client.  After shutting down the transport is removed.
    ///
    /// This returns `true` if the queue was successfully drained in the
    /// given time or `false` if not (for instance because of a timeout).
    /// If no timeout is provided the client will wait for as long a
    /// `shutdown_timeout` in the client options.
    pub fn close(&self, timeout: Option<Duration>) -> bool {
        #[cfg(feature = "release-health")]
        drop(self.session_flusher.write().unwrap().take());
        #[cfg(feature = "logs")]
        drop(self.logs_batcher.write().unwrap().take());
        #[cfg(feature = "metrics")]
        drop(self.metrics_batcher.write().unwrap().take());
        self.envelope_sender
            .shutdown(timeout.unwrap_or(self.options.shutdown_timeout))
    }

    /// Returns a random boolean with a probability defined
    /// by rate
    pub fn sample_should_send(&self, rate: f32) -> bool {
        if rate >= 1.0 {
            true
        } else if rate <= 0.0 {
            false
        } else {
            random::<f32>() < rate
        }
    }

    /// Captures a log and sends it to Sentry.
    #[cfg(feature = "logs")]
    pub fn capture_log(&self, log: Log, scope: &Scope) {
        if let Some(log) = self.prepare_log(log, scope) {
            if let Some(ref batcher) = *self.logs_batcher.read().unwrap() {
                batcher.enqueue(log);
            }
        }
    }

    /// Prepares a log to be sent, setting the `trace_id` and other default attributes, and
    /// processing it through `before_send_log`.
    #[cfg(feature = "logs")]
    fn prepare_log(&self, mut log: Log, scope: &Scope) -> Option<Log> {
        scope.apply_to_log(&mut log);

        if let Some(default_attributes) = self.default_log_attributes.as_ref() {
            for (key, val) in default_attributes.iter() {
                log.attributes.entry(key.to_owned()).or_insert(val.clone());
            }
        }

        if let Some(ref func) = self.options.before_send_log {
            let losses: Vec<_> = log.losses().collect();
            log = match func(log) {
                Some(log) => log,
                None => {
                    self.record_lost_data(losses.as_slice(), ClientReportReason::BeforeSend);
                    return None;
                }
            };
        }

        Some(log)
    }

    /// Captures a metric and sends it to Sentry.
    #[cfg(feature = "metrics")]
    pub fn capture_metric<M: IntoProtocolMetric>(&self, metric: M, scope: &Scope) {
        if let Some(metric) = self.prepare_metric(metric, scope) {
            if let Some(batcher) = self
                .metrics_batcher
                .read()
                .expect("metrics batcher lock could not be acquired")
                .as_ref()
            {
                batcher.enqueue(metric);
            }
        }
    }

    /// Prepares a metric to be sent, setting the `trace_id` and other default attributes, and
    /// processing it through `before_send_metric`.
    #[cfg(feature = "metrics")]
    fn prepare_metric<M: IntoProtocolMetric>(&self, metric: M, scope: &Scope) -> Option<Metric> {
        let mut metric = scope.apply_to_metric(metric, self.options().send_default_pii);

        for (key, val) in &self.default_metric_attributes {
            metric.attributes.entry(key.clone()).or_insert(val.clone());
        }

        if let Some(ref func) = self.options.before_send_metric {
            let losses: Vec<_> = metric.losses().collect();
            metric = match func(metric) {
                Some(metric) => metric,
                None => {
                    self.record_lost_data(losses.as_slice(), ClientReportReason::BeforeSend);
                    return None;
                }
            };
        }

        Some(metric)
    }
}

// Make this unwind safe. It's not out of the box because of the
// `BeforeCallback`s inside `ClientOptions`, and the contained Integrations
impl RefUnwindSafe for Client {}

/// Build an [`EnvelopeSender`] from the given [`ClientOptions`].
///
/// The sender sends to the `transport` when there is a `dsn`, and a copy of every envelope to
/// Spotlight when it is enabled. If neither applies, a no-op [`EnvelopeSender`] is returned.
fn build_envelope_sender(client_options: &ClientOptions) -> EnvelopeSender {
    let ClientOptions {
        dsn,
        transport: transport_factory,
        user_agent,
        http_proxy,
        https_proxy,
        accept_invalid_certs,
        transport_channel_capacity,
        ..
    } = client_options;

    let create_upstream = |(dsn, transport_factory): (&Dsn, &Arc<dyn TransportFactory>),
                           client_report_recorder| {
        let options = TransportOptions {
            dsn: dsn.clone(),
            user_agent: user_agent.clone(),
            http_proxy: http_proxy.clone(),
            https_proxy: https_proxy.clone(),
            accept_invalid_certs: *accept_invalid_certs,
            client_report_recorder,
            transport_channel_capacity: *transport_channel_capacity,
        };

        transport_factory.create_transport_with_options(options)
    };
    let upstream = dsn.as_ref().zip(transport_factory.as_ref());

    match (spotlight_endpoint(client_options), upstream) {
        (Some(endpoint), upstream) => EnvelopeSender::new(|client_report_recorder| {
            let upstream =
                upstream.map(|upstream| create_upstream(upstream, client_report_recorder));
            Arc::new(SpotlightTransport::new(endpoint, upstream))
        }),
        (None, Some(upstream)) => EnvelopeSender::new(|client_report_recorder| {
            create_upstream(upstream, client_report_recorder)
        }),
        (None, None) => Default::default(),
    }
}

/// The Spotlight server to send copies to, if Spotlight is enabled and its URL is usable.
fn spotlight_endpoint(client_options: &ClientOptions) -> Option<SpotlightEndpoint> {
    let url = client_options.spotlight.as_ref()?.url()?;
    SpotlightEndpoint::parse(url)
        .inspect_err(|err| eprintln!("[sentry] Spotlight is off: invalid URL {url}: {err}"))
        .ok()
}
