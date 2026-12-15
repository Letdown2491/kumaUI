pub mod app_watch;
pub mod app_workspaces;
pub mod audio_devices;
pub mod audio_events;
pub mod auth_ui;
pub mod bar;
pub mod bar_fit;
pub mod battery;
pub mod bluetooth_panel;
pub mod bluez;
pub mod calendar;
pub mod clock;
pub mod controls;
pub mod ddc;
pub mod display_prompt;
pub mod display_reset;
pub mod display_trial;
pub mod displays;
pub mod dnd_options;
pub mod dock;
pub mod dock_layout;
pub mod fingerprint;
pub mod firmware;
pub mod greeter;
pub mod icons;
pub mod idle;
pub mod imaging;
pub mod keep_awake;
pub mod keyboard;
pub mod keys;
pub mod launcher;
pub mod lock;
pub mod lock_record;
pub mod marquee;
pub mod media;
pub mod media_art;
pub mod media_panel;
pub mod msg;
pub mod night_light;
pub mod night_options;
pub mod niri;
pub mod nm;
pub mod nostr;
pub mod nostr_panel;
pub mod notification_art;
pub mod notifications;
pub mod notifications_view;
pub mod osd;
pub mod palette;
pub mod panel;
pub mod panel_kit;
pub mod paste;
pub mod polkit;
pub mod power_panel;
pub mod power_profiles;
pub mod quick_panel;
pub mod relative_time;
pub mod schedule;
pub mod scroll;
pub mod session;
pub mod settings;
pub mod settings_search;
pub mod settings_view;
pub mod slider_panel;
pub mod surfaces;
pub mod sway;
pub mod switcher;
pub mod sysinfo_panel;
pub mod sysmon;
pub mod system_alert;
pub mod system_panel;
pub mod theme;
pub mod touch_check;
pub mod tray;
pub mod tray_menu;
pub mod typing;
pub mod uevent;
pub mod updates;
pub mod updates_panel;
pub mod wallpaper;
pub mod weather;
pub mod weather_panel;
pub mod widgets;
pub mod wifi_panel;
pub mod workspace_icons;
pub mod workspace_name;

/// The version line every surface carries: the crate version plus the
/// commit build.sh stamped in (unstamped builds read unknown), so a
/// running instance pins to an exact build. The format lives in the
/// platform crate; the version stays a call-site argument because it
/// is this crate's.
pub fn version_line() -> String {
    kuma_platform::version::line("kuma-shell", env!("CARGO_PKG_VERSION"))
}

/// The short tag for in-app surfaces: the version alone, the name is
/// already on the page.
pub fn version_tag() -> String {
    kuma_platform::version::tag(env!("CARGO_PKG_VERSION"))
}

#[cfg(test)]
mod changelog_tests {

    #[test]
    fn the_changelog_names_this_version() {
        // bumping Cargo.toml without writing the changelog fails here;
        // the parser lives in the platform crate
        let md = include_str!("../../CHANGELOG.md");
        assert_eq!(
            kuma_platform::version::changelog_version(md, "kuma-shell").as_deref(),
            Some(env!("CARGO_PKG_VERSION"))
        );
    }
}
