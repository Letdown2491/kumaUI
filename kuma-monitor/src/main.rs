//! Kamuy (kuma-monitor), kumaOS's system monitor: a window-aware
//! process table under the machine's cards (CPU, memory, graphics,
//! network, drives). It can close a process (SIGTERM, then SIGKILL
//! after a yes) and start a drive's self-test.

use gpui::App;
use gpui_platform::application;

mod detail;
mod drives;
mod gpu;
mod niri;
mod sample;
mod stats;
mod theme;
mod view;

fn main() {
    if !kuma_platform::app::start("kuma-monitor", env!("CARGO_PKG_VERSION")) {
        return;
    }
    kuma_platform::app::require_session("kuma-monitor");

    // second launch while one is already up: a bare poke over the
    // activation socket and exit; the first window comes forward.
    let listener = kuma_platform::activation::become_single_instance("kuma-monitor", b"");

    application()
        .with_assets(kuma_platform::titlebar::Assets)
        .run(move |cx: &mut App| {
            // the display name is Kamuy, the Ainu spirit that dwells
            // in the bear: the family's watcher (the binary and app id
            // keep kuma-monitor)
            let Some(handle) = kuma_platform::app::main_window(
                cx,
                "kuma-monitor",
                "Kamuy",
                860.,
                640.,
                view::MonitorView::new,
            ) else {
                return;
            };
            cx.activate(true);

            if let Some(listener) = listener {
                // every later launch pokes: the running window comes
                // forward, no second Kamuy
                kuma_platform::activation::pump(listener, cx, move |_, cx| {
                    let _ = handle.update(cx, |_, window, _| window.activate_window());
                    cx.activate(true);
                });
            }
        });
}

#[cfg(test)]
mod tests {

    #[test]
    fn version_line_names_the_binary() {
        let line = kuma_platform::version::line("kuma-monitor", env!("CARGO_PKG_VERSION"));
        assert!(line.starts_with("kuma-monitor "));
        assert!(line.contains("(g"));
    }

    #[test]
    fn the_changelog_names_this_version() {
        // bumping Cargo.toml without writing the changelog fails here;
        // the parser lives in the platform crate
        let md = include_str!("../../CHANGELOG.md");
        assert_eq!(
            kuma_platform::version::changelog_version(md, "kuma-monitor").as_deref(),
            Some(env!("CARGO_PKG_VERSION"))
        );
    }
}
