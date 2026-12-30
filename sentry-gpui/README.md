<p align="center">
  <a href="https://sentry.io/?utm_source=github&utm_medium=logo" target="_blank">
    <picture>
      <source srcset="https://sentry-brand.storage.googleapis.com/sentry-logo-white.png" media="(prefers-color-scheme: dark)" />
      <source srcset="https://sentry-brand.storage.googleapis.com/sentry-wordmark-dark-280x84.png" media="(prefers-color-scheme: light), (prefers-color-scheme: no-preference)" />
      <img src="https://sentry-brand.storage.googleapis.com/sentry-wordmark-dark-280x84.png" alt="Sentry" width="280">
    </picture>
  </a>
</p>

# Sentry Rust SDK: sentry-gpui

Adds support for [GPUI](https://gpui.rs) desktop applications.

This crate is experimental and is not published to crates.io yet.

[`init`] does two things:

- It reports app hangs: work that blocks the main thread, so that the
  application stops drawing and reacting to input.
- It ends the release health session and sends pending events when the
  application quits. On macOS, GPUI ends the process without returning
  from `main`, so the guard from `sentry::init` is never dropped there.
  This does not work for headless applications on macOS, because GPUI does
  not call quit handlers for them.

[`set_gpu_context`] adds the graphics card and driver to events.

## Example

```rust
let _guard = sentry::init(
    sentry::ClientOptions::new()
        .dsn("https://your-dsn@sentry.io/0")
        .maybe_release(sentry::release_name!())
        .auto_session_tracking(true),
);

gpui_platform::application().run(|cx| {
    sentry_gpui::init(cx, sentry_gpui::Options::new());

    cx.open_window(WindowOptions::default(), |window, cx| {
        sentry_gpui::set_gpu_context(window);
        cx.new(|_| MyView)
    })
    .detach_and_log_err(cx);
});
```

## App hangs

A hang is reported as an `App Hang` error, grouped by what blocked the main
thread: an action, a view, an input event, or the source file that spawned
a task.

- GPUI records work when it ends, so a hang is reported once the
  application responds again. A permanent freeze is not reported.
- GPUI records how long work took and not where it was stuck, so hang
  events have no stack trace.

Hangs are detected with GPUI's own hang monitor, which an application can
start only once. Turn hang reports off with [`Options::hang_threshold`] if
your application starts the monitor itself.

## Resources

License: MIT

- [Discord](https://discord.gg/ez5KZN7) server for project discussions.
- Follow [@sentry](https://x.com/sentry) on X for updates.
