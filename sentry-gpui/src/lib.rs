//! Adds support for [GPUI](https://gpui.rs) desktop applications.
//!
//! This crate is experimental and is not published to crates.io yet.
//!
//! [`init`] does two things:
//!
//! - It reports app hangs: work that blocks the main thread, so that the
//!   application stops drawing and reacting to input.
//! - It ends the release health session and sends pending events when the
//!   application quits. On macOS, GPUI ends the process without returning
//!   from `main`, so the guard from `sentry::init` is never dropped there.
//!   This does not work for headless applications on macOS, because GPUI does
//!   not call quit handlers for them.
//!
//! [`set_gpu_context`] adds the graphics card and driver to events.
//!
//! # Example
//!
//! ```no_run
//! # use gpui::{prelude::*, Context, Empty, TaskExt, Window, WindowOptions};
//! # struct MyView;
//! # impl Render for MyView {
//! #     fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
//! #         Empty
//! #     }
//! # }
//! let _guard = sentry::init(
//!     sentry::ClientOptions::new()
//!         .dsn("https://your-dsn@sentry.io/0")
//!         .maybe_release(sentry::release_name!())
//!         .auto_session_tracking(true),
//! );
//!
//! gpui_platform::application().run(|cx| {
//!     sentry_gpui::init(cx, sentry_gpui::Options::new());
//!
//!     cx.open_window(WindowOptions::default(), |window, cx| {
//!         sentry_gpui::set_gpu_context(window);
//!         cx.new(|_| MyView)
//!     })
//!     .detach_and_log_err(cx);
//! });
//! ```
//!
//! # App hangs
//!
//! A hang is reported as an `App Hang` error, grouped by what blocked the main
//! thread: an action, a view, an input event, or the source file that spawned
//! a task.
//!
//! - GPUI records work when it ends, so a hang is reported once the
//!   application responds again. A permanent freeze is not reported.
//! - GPUI records how long work took and not where it was stuck, so hang
//!   events have no stack trace.
//!
//! Hangs are detected with GPUI's own hang monitor, which an application can
//! start only once. Turn hang reports off with [`Options::hang_threshold`] if
//! your application starts the monitor itself.

#![doc(html_favicon_url = "https://sentry-brand.storage.googleapis.com/favicon.ico")]
#![doc(html_logo_url = "https://sentry-brand.storage.googleapis.com/sentry-glyph-black.png")]
#![deny(unsafe_code)]

mod hang;

use std::time::Duration;

use gpui::{App, Window};
use sentry_core::protocol::{Context, GpuContext};
use sentry_core::Hub;

const DEFAULT_HANG_THRESHOLD: Duration = Duration::from_secs(2);

/// How long to wait for the last hangs when the application quits.
const LAST_HANGS_TIMEOUT: Duration = Duration::from_secs(1);

/// Options for [`init`].
#[derive(Debug, Clone)]
pub struct Options {
    hang_threshold: Option<Duration>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            hang_threshold: Some(DEFAULT_HANG_THRESHOLD),
        }
    }
}

impl Options {
    /// Creates the default options.
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets how long the main thread has to be blocked to report an app hang.
    ///
    /// Defaults to 2 seconds. `None` turns off hang reports.
    #[must_use]
    pub fn hang_threshold<T>(mut self, threshold: T) -> Self
    where
        T: Into<Option<Duration>>,
    {
        self.hang_threshold = threshold.into();
        self
    }
}

/// Connects a GPUI application to Sentry.
///
/// Call this once, on the thread that called `sentry::init`, when the
/// application has started. See the [crate docs](crate) for what it does.
pub fn init(cx: &mut App, options: Options) {
    let hub = Hub::current();

    let last_hangs = options
        .hang_threshold
        .and_then(|threshold| hang::start(cx, hub.clone(), threshold));

    cx.on_app_quit(move |_| {
        // GPUI only gives the returned future a fraction of a second, so do
        // the work before returning it.
        if let Some(last_hangs) = &last_hangs {
            // GPUI asks for the last hangs before it calls this handler.
            let _ = last_hangs.recv_timeout(LAST_HANGS_TIMEOUT);
        }
        hub.end_session();
        if let Some(client) = hub.client() {
            client.flush(None);
        }
        async {}
    })
    .detach();
}

/// Adds the graphics card and driver that draw `window` to the current scope.
///
/// Does nothing on platforms where GPUI does not know them. With GPUI 0.3,
/// only Linux does.
pub fn set_gpu_context(window: &Window) {
    let Some(specs) = window.gpu_specs() else {
        return;
    };
    sentry_core::configure_scope(|scope| {
        scope.set_context("gpu", Context::Gpu(gpu_context(specs).into()))
    });
}

fn gpu_context(specs: gpui::GpuSpecs) -> GpuContext {
    GpuContext {
        name: specs.device_name,
        driver_version: Some(specs.driver_info),
        other: [
            ("driver_name".into(), specs.driver_name.into()),
            (
                "software_emulated".into(),
                specs.is_software_emulated.into(),
            ),
        ]
        .into(),
        ..Default::default()
    }
}
