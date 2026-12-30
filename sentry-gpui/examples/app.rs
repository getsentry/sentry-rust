//! A GPUI application that reports app hangs to Sentry.
//!
//! ```sh
//! SENTRY_DSN="<your dsn>" cargo run --example app
//! ```

use std::thread;
use std::time::Duration;

use gpui::prelude::*;
use gpui::{
    actions, div, px, rgb, size, Action, App, Bounds, Context, FocusHandle, TaskExt,
    TitlebarOptions, Window, WindowBounds, WindowOptions,
};

/// Longer than the default threshold for app hangs.
const FREEZE: Duration = Duration::from_secs(3);

actions!(
    example,
    [
        /// Blocks the main thread in the action handler.
        FreezeInAction,
        /// Blocks the main thread in a task.
        FreezeInTask,
        /// Blocks the main thread while the view renders.
        FreezeInView,
        /// Sends an error to Sentry.
        SendError,
        /// Quits the application.
        Quit
    ]
);

struct Example {
    focus_handle: FocusHandle,
    status: &'static str,
    freeze_next_draw: bool,
}

impl Example {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus_handle = cx.focus_handle();
        // Actions are sent to the focused element.
        focus_handle.focus(window, cx);
        Self {
            focus_handle,
            status: "",
            freeze_next_draw: false,
        }
    }

    fn show(&mut self, status: &'static str, cx: &mut Context<Self>) {
        self.status = status;
        cx.notify();
    }
}

impl Render for Example {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if std::mem::take(&mut self.freeze_next_draw) {
            thread::sleep(FREEZE);
        }

        div()
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|this, _: &FreezeInAction, _, cx| {
                thread::sleep(FREEZE);
                this.show("An action blocked the main thread for 3 seconds.", cx);
            }))
            .on_action(cx.listener(|this, _: &FreezeInTask, _, cx| {
                cx.spawn(async |_, _| thread::sleep(FREEZE)).detach();
                this.show("A task blocked the main thread for 3 seconds.", cx);
            }))
            .on_action(cx.listener(|this, _: &FreezeInView, _, cx| {
                this.freeze_next_draw = true;
                this.show("A view blocked the main thread for 3 seconds.", cx);
            }))
            .on_action(cx.listener(|this, _: &SendError, _, cx| {
                sentry::capture_message("Something went wrong", sentry::Level::Error);
                this.show("Sent an error.", cx);
            }))
            .size_full()
            .flex()
            .flex_col()
            .gap_4()
            .p_8()
            .bg(rgb(0x1f1633))
            .text_color(rgb(0xffffff))
            .child(div().text_2xl().child("Sentry for GPUI"))
            .child("Freeze the application, then look for an App Hang in Sentry.")
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_3()
                    .child(button("Freeze in action", FreezeInAction))
                    .child(button("Freeze in task", FreezeInTask))
                    .child(button("Freeze in view", FreezeInView))
                    .child(button("Send error", SendError))
                    .child(button("Quit", Quit)),
            )
            .child(div().text_color(rgb(0x83da90)).child(self.status))
    }
}

fn button<A>(label: &'static str, action: A) -> impl IntoElement
where
    A: Action,
{
    div()
        .id(label)
        .px_4()
        .py_2()
        .rounded_md()
        .bg(rgb(0x6559c5))
        .hover(|style| style.bg(rgb(0x7a6fe0)))
        .cursor_pointer()
        .child(label)
        .on_click(move |_, window, cx| window.dispatch_action(action.boxed_clone(), cx))
}

fn main() {
    // Uses the DSN from the SENTRY_DSN environment variable.
    let _guard = sentry::init(
        sentry::ClientOptions::new()
            .maybe_release(sentry::release_name!())
            .auto_session_tracking(true),
    );

    gpui_platform::application().run(|cx: &mut App| {
        sentry_gpui::init(cx, sentry_gpui::Options::new());
        cx.on_action(|_: &Quit, cx| cx.quit());

        let bounds = Bounds::centered(None, size(px(760.), px(300.)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitlebarOptions {
                title: Some("Sentry for GPUI".into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        cx.open_window(options, |window, cx| {
            sentry_gpui::set_gpu_context(window);
            cx.new(|cx| Example::new(window, cx))
        })
        .detach_and_log_err(cx);
        cx.activate(true);
    });
}
