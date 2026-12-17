use std::env;
use std::{borrow::Cow, sync::Arc};

use crate::transports::DefaultTransportFactory;
use crate::types::Dsn;
use crate::{ClientOptions, Integration, Spotlight, TracesSamplingStrategy};

/// Apply default client options.
///
/// Extends the given `ClientOptions` with default options such as a default
/// transport, a set of default integrations if not requested otherwise, and
/// also sets the `dsn`, `release`, `environment`, `spotlight`, and proxy settings based on
/// environment variables.
///
/// `SENTRY_SPOTLIGHT`, which `sentry local run` sets, turns on [`Spotlight`] when
/// [`ClientOptions::spotlight`] is unset: `true`, `1`, `yes`, or `on` use the default URL, `false`,
/// `0`, `no`, or `off` turn it off, and any other value is the URL. With `spotlight(true)`, a URL
/// in `SENTRY_SPOTLIGHT` replaces the default URL. With Spotlight on and no DSN, envelopes go only
/// to Spotlight, so all transactions and default PII are captured for it.
///
/// When the [`ClientOptions::default_integrations`] option is set to
/// `true` (the default), the following integrations will be added *before*
/// any manually defined integrations, depending on enabled feature flags:
///
/// 1. [`AttachStacktraceIntegration`] (`feature = "backtrace"`)
/// 2. [`DebugImagesIntegration`] (`feature = "debug-images"`)
/// 3. [`ContextIntegration`] (`feature = "contexts"`)
/// 4. [`PanicIntegration`] (`feature = "panic"`)
/// 5. [`ProcessStacktraceIntegration`] (`feature = "backtrace"`)
///
/// Some integrations can be used multiple times, however, the
/// [`PanicIntegration`] can not, and it will not pick up custom panic
/// extractors when it is defined multiple times.
///
/// # Examples
/// ```
/// std::env::set_var("SENTRY_RELEASE", "release-from-env");
///
/// let options = sentry::ClientOptions::default();
/// assert_eq!(options.release, None);
/// assert!(options.transport.is_none());
///
/// let options = sentry::apply_defaults(options);
/// assert_eq!(options.release, Some("release-from-env".into()));
/// assert!(options.transport.is_some());
/// ```
///
/// [`AttachStacktraceIntegration`]: integrations/backtrace/struct.AttachStacktraceIntegration.html
/// [`DebugImagesIntegration`]: integrations/debug_images/struct.DebugImagesIntegration.html
/// [`ContextIntegration`]: integrations/contexts/struct.ContextIntegration.html
/// [`PanicIntegration`]: integrations/panic/struct.PanicIntegration.html
/// [`ProcessStacktraceIntegration`]: integrations/backtrace/struct.ProcessStacktraceIntegration.html
pub fn apply_defaults(mut opts: ClientOptions) -> ClientOptions {
    if opts.transport.is_none() {
        opts.transport = Some(Arc::new(DefaultTransportFactory));
    }
    if opts.default_integrations {
        // default integrations need to be ordered *before* custom integrations,
        // since they also process events in order
        let mut integrations: Vec<Arc<dyn Integration>> = vec![];
        #[cfg(feature = "backtrace")]
        {
            integrations.push(Arc::new(sentry_backtrace::AttachStacktraceIntegration));
        }
        #[cfg(feature = "debug-images")]
        {
            integrations.push(Arc::new(
                sentry_debug_images::DebugImagesIntegration::default(),
            ))
        }
        #[cfg(feature = "contexts")]
        {
            integrations.push(Arc::new(sentry_contexts::ContextIntegration::default()));
        }
        #[cfg(feature = "panic")]
        {
            integrations.push(Arc::new(sentry_panic::PanicIntegration::default()));
        }
        #[cfg(feature = "backtrace")]
        {
            integrations.push(Arc::new(sentry_backtrace::ProcessStacktraceIntegration));
        }
        integrations.extend(opts.integrations);
        opts.integrations = integrations;
    }
    if opts.dsn.is_none() {
        opts.dsn = env::var("SENTRY_DSN")
            .ok()
            .and_then(|dsn| dsn.parse::<Dsn>().ok());
    }
    opts.spotlight = resolve_spotlight(
        opts.spotlight.take(),
        env::var("SENTRY_SPOTLIGHT").ok().as_deref(),
    );
    if opts.dsn.is_none() && opts.spotlight.as_ref().and_then(Spotlight::url).is_some() {
        // Nothing goes upstream, so capture everything for the local Spotlight server.
        if matches!(
            opts.traces_sampling_strategy,
            TracesSamplingStrategy::Disabled
        ) {
            opts.traces_sampling_strategy = TracesSamplingStrategy::FixedRate(1.0);
        }
        opts.send_default_pii = true;
    }
    if opts.release.is_none() {
        opts.release = env::var("SENTRY_RELEASE").ok().map(Cow::Owned);
    }
    if opts.environment.is_none() {
        opts.environment =
            env::var("SENTRY_ENVIRONMENT")
                .ok()
                .map(Cow::Owned)
                .or(Some(Cow::Borrowed(if cfg!(debug_assertions) {
                    "development"
                } else {
                    "production"
                })));
    }
    if opts.http_proxy.is_none() {
        opts.http_proxy = std::env::var("HTTP_PROXY")
            .ok()
            .map(Cow::Owned)
            .or_else(|| std::env::var("http_proxy").ok().map(Cow::Owned));
    }
    if opts.https_proxy.is_none() {
        opts.https_proxy = std::env::var("HTTPS_PROXY")
            .ok()
            .map(Cow::Owned)
            .or_else(|| std::env::var("https_proxy").ok().map(Cow::Owned))
            .or_else(|| opts.http_proxy.clone());
    }
    if let Ok(accept_invalid_certs) = std::env::var("SSL_VERIFY") {
        opts.accept_invalid_certs = !accept_invalid_certs.parse().unwrap_or(true);
    }
    opts
}

/// A parsed `SENTRY_SPOTLIGHT` value.
#[derive(Debug, PartialEq)]
enum SpotlightEnv<'a> {
    On,
    Off,
    Url(&'a str),
}

fn parse_spotlight_env(value: &str) -> Option<SpotlightEnv<'_>> {
    let value = value.trim();
    match value.to_ascii_lowercase().as_str() {
        "" => None,
        "true" | "t" | "y" | "yes" | "on" | "1" => Some(SpotlightEnv::On),
        "false" | "f" | "n" | "no" | "off" | "0" => Some(SpotlightEnv::Off),
        _ => Some(SpotlightEnv::Url(value)),
    }
}

/// Combines the `spotlight` option with `SENTRY_SPOTLIGHT`.
///
/// The option wins, except that `spotlight(true)` takes its URL from the env var.
fn resolve_spotlight(option: Option<Spotlight>, env: Option<&str>) -> Option<Spotlight> {
    let env = env.and_then(parse_spotlight_env);
    match (option, env) {
        (None, Some(SpotlightEnv::On)) => Some(Spotlight::Enabled),
        (None, Some(SpotlightEnv::Off)) => Some(Spotlight::Disabled),
        (None | Some(Spotlight::Enabled), Some(SpotlightEnv::Url(url))) => {
            Some(Spotlight::Url(Cow::Owned(url.to_owned())))
        }
        (Some(Spotlight::Url(url)), Some(SpotlightEnv::Url(env_url))) if url != env_url => {
            eprintln!(
                "[sentry] Sending to the Spotlight URL from the `spotlight` option ({url}), not the one in SENTRY_SPOTLIGHT ({env_url})."
            );
            Some(Spotlight::Url(url))
        }
        (option, _) => option,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_default_environment() {
        let opts = ClientOptions::new().environment("explicit-env");
        let opts = apply_defaults(opts);
        assert_eq!(opts.environment.unwrap(), "explicit-env");

        let opts = apply_defaults(Default::default());
        // I doubt anyone runs test code without debug assertions
        assert_eq!(opts.environment.unwrap(), "development");

        env::set_var("SENTRY_ENVIRONMENT", "env-from-env");
        let opts = apply_defaults(Default::default());
        assert_eq!(opts.environment.unwrap(), "env-from-env");
    }

    #[test]
    fn test_parse_spotlight_env() {
        assert_eq!(parse_spotlight_env("true"), Some(SpotlightEnv::On));
        assert_eq!(parse_spotlight_env(" YES "), Some(SpotlightEnv::On));
        assert_eq!(parse_spotlight_env("1"), Some(SpotlightEnv::On));
        assert_eq!(parse_spotlight_env("off"), Some(SpotlightEnv::Off));
        assert_eq!(parse_spotlight_env("0"), Some(SpotlightEnv::Off));
        assert_eq!(parse_spotlight_env(""), None);
        assert_eq!(
            parse_spotlight_env("http://localhost:8969/stream/abc"),
            Some(SpotlightEnv::Url("http://localhost:8969/stream/abc"))
        );
    }

    #[test]
    fn test_resolve_spotlight() {
        let session = "http://localhost:8969/stream/abc";
        let url = |url: &'static str| Some(Spotlight::Url(Cow::Borrowed(url)));

        // Unset option: the env var decides.
        assert_eq!(resolve_spotlight(None, None), None);
        assert_eq!(resolve_spotlight(None, Some("1")), Some(Spotlight::Enabled));
        assert_eq!(
            resolve_spotlight(None, Some("no")),
            Some(Spotlight::Disabled)
        );
        assert_eq!(resolve_spotlight(None, Some(session)), url(session));

        // `true` takes the URL from the env var, if it has one.
        assert_eq!(
            resolve_spotlight(Some(Spotlight::Enabled), Some(session)),
            url(session)
        );
        assert_eq!(
            resolve_spotlight(Some(Spotlight::Enabled), Some("0")),
            Some(Spotlight::Enabled)
        );

        // A URL or `false` in the option wins.
        assert_eq!(
            resolve_spotlight(url("http://localhost:3000/stream"), Some(session)),
            url("http://localhost:3000/stream")
        );
        assert_eq!(
            resolve_spotlight(Some(Spotlight::Disabled), Some(session)),
            Some(Spotlight::Disabled)
        );
    }

    #[test]
    fn test_spotlight_without_dsn_captures_everything() {
        let opts = apply_defaults(ClientOptions::new().spotlight(true));
        assert!(opts.send_default_pii);
        assert!(matches!(
            opts.traces_sampling_strategy,
            TracesSamplingStrategy::FixedRate(rate) if rate == 1.0
        ));

        let opts = apply_defaults(
            ClientOptions::new()
                .dsn("https://public@example.com/1")
                .spotlight(true),
        );
        assert!(!opts.send_default_pii);
        assert!(matches!(
            opts.traces_sampling_strategy,
            TracesSamplingStrategy::Disabled
        ));
    }
}
