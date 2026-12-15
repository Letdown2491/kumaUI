use kuma_shell::media::MediaAct;
use kuma_shell::{icons::KumaAssets, session::SessionState, sysmon::SysMon};

use gpui::{App, AppContext, QuitMode};

use kuma_shell::settings::Settings;

use gpui_platform::application;

/// How many heap arenas glibc may spread the Shell's threads over.
const ARENA_MAX: libc::c_int = 2;

/// Blocks this large, such as decoded pictures, go back to the system as
/// soon as they are freed. Left alone, glibc raises the size to 32 MB as
/// such blocks are freed, then keeps up to 50 MB of them at the end of an
/// arena, where the 30 s trim does not reach (ADR-0011).
const LARGE_BLOCK: libc::c_int = 2 * 1024 * 1024;

fn return_large_blocks() -> bool {
    // SAFETY: as in cap_arenas.
    unsafe {
        libc::mallopt(libc::M_MMAP_THRESHOLD, LARGE_BLOCK) == 1
            && libc::mallopt(libc::M_TRIM_THRESHOLD, 2 * LARGE_BLOCK) == 1
    }
}

/// Cap glibc's arenas, before any thread exists to claim one. Its
/// default is eight per core, and what a burst of image decodes leaves
/// behind in them mostly stays: the 30 s trim alone did not get it back
/// (ADR-0011). A MALLOC_ARENA_MAX in the environment wins, so
/// a measurement can still compare values.
fn cap_arenas() -> bool {
    if std::env::var_os("MALLOC_ARENA_MAX").is_some() {
        return true;
    }
    // SAFETY: mallopt only sets an allocator parameter, and main has
    // not started any other thread yet.
    unsafe { libc::mallopt(libc::M_ARENA_MAX, ARENA_MAX) == 1 }
}

fn main() {
    let arenas_capped = cap_arenas();
    let large_blocks_return = return_large_blocks();
    kuma_platform::logging::init();
    if !large_blocks_return {
        log::warn!("glibc refused the large block size; expect a larger footprint");
    }
    if !arenas_capped {
        log::warn!("glibc refused the arena cap; expect a larger footprint");
    }

    // Startup instrumentation: every marker logs elapsed-since-main, so
    // one journalctl pass over a login prices the phases (config read,
    // gpui init, first surfaces) against the greetd handoff outside the
    // process. Cheap enough to leave in: an Instant and a few logs.
    let started = std::time::Instant::now();

    let args: Vec<String> = std::env::args().skip(1).collect();
    if !args.is_empty() {
        std::process::exit(run_cli(&args));
    }

    // GUI mode needs a compositor session
    if std::env::var("WAYLAND_DISPLAY").is_err() && std::env::var("DISPLAY").is_err() {
        eprintln!("kuma-shell: no Wayland/X11 session detected");
        std::process::exit(1);
    }

    log::info!("boot: {}", kuma_shell::version_line());
    log::info!("boot: entering gpui, {}ms", started.elapsed().as_millis());

    application()
        .with_quit_mode(QuitMode::Explicit)
        .with_assets(KumaAssets)
        .run(move |cx: &mut App| {
            log::info!("boot: app closure, {}ms", started.elapsed().as_millis());
            let niri = cx.new(|_| SessionState::default());
            kuma_shell::session::connect(&niri, cx);
            kuma_shell::switcher::init(niri.clone(), cx);
            // the switcher's keys live in niri's local.kdl: a store from
            // before them gets them now, and niri reloads it on its own
            cx.background_spawn(async {
                if std::env::var_os("NIRI_SOCKET").is_none() {
                    return;
                }
                match kuma_shell::displays::ensure_store() {
                    Ok(true) => log::info!("switcher: wrote its keys into niri's local.kdl"),
                    Ok(false) => {}
                    Err(err) => log::warn!("switcher: niri's local.kdl left alone: {err:#}"),
                }
            })
            .detach();
            log::info!(
                "boot: session connected, {}ms",
                started.elapsed().as_millis()
            );

            let settings = cx.new(|_| Settings::load());
            settings.update(cx, |settings, cx| settings.refresh_theme(cx));
            log::info!("boot: settings loaded, {}ms", started.elapsed().as_millis());

            kuma_shell::wallpaper::run(&settings, cx);
            kuma_shell::night_light::run(&settings, cx);

            let sysmon = cx.new(|_| SysMon::default());
            kuma_shell::sysmon::run(&sysmon, &settings, cx);

            let osd = cx.new(|_| kuma_shell::osd::Osd::new(sysmon.clone(), settings.clone()));
            kuma_shell::osd::run(&osd, &sysmon, &settings, cx);

            let notifications = kuma_shell::notifications::start(settings.clone(), cx);
            // the battery threshold notifier: rides udev power_supply
            // events (the image's battery-watch script's road, now
            // absorbed here) and pushes through the notification state,
            // so it warns while the shell idles displayless too
            kuma_shell::battery::run(&notifications, cx);
            let tray = kuma_shell::tray::start(cx);
            let nostr = cx.new(|_| kuma_shell::nostr::NostrState::new(notifications.clone()));
            kuma_shell::nostr::run(&nostr, cx);
            let weather = cx.new(|_| kuma_shell::weather::WeatherState::default());
            kuma_shell::weather::run(&weather, &settings, cx);
            let lock = cx.new(|_| kuma_shell::lock::LockState::new(settings.clone()));
            kuma_shell::lock::connect(&lock, cx);
            let widgets = kuma_shell::widgets::start(&settings, cx);
            let updates = cx.new(|_| kuma_shell::updates::UpdatesState::default());
            kuma_shell::updates::run(&updates, cx);
            let awake = kuma_shell::keep_awake::start(&lock, cx);
            kuma_shell::idle::run(&settings, &lock, &awake, cx);
            kuma_shell::polkit::run(&lock, cx);
            kuma_shell::display_prompt::run(&lock, cx);
            cx.set_global(kuma_shell::panel::PanelHost::new(
                niri.clone(),
                settings.clone(),
                sysmon.clone(),
                notifications.clone(),
                nostr.clone(),
                weather.clone(),
                widgets.clone(),
                updates.clone(),
            ));
            cx.global_mut::<kuma_shell::panel::PanelHost>()
                .set_tray(Some(tray.clone()));

            // the dock: its own layer-shell surface, synced to the dock settings
            kuma_shell::dock::run(niri.clone(), settings.clone(), cx);
            // apps that open on a chosen workspace
            kuma_shell::app_workspaces::run(niri.clone(), settings.clone(), cx);

            let (bar_toggle_tx, bar_toggle_rx) =
                smol::channel::unbounded::<kuma_shell::msg::Request>();
            kuma_shell::msg::spawn_listener(bar_toggle_tx);

            let msg_settings = settings.clone();
            let msg_nostr = nostr.clone();
            let msg_sysmon = sysmon.clone();
            let msg_notifications = notifications.clone();

            // The persistent surfaces (wallpaper, bar) and the watch that
            // keeps them alive: opened by the same `ensure` pass that
            // recreates them after their outputs go away, so startup and
            // recovery are one code path. The shell does not quit when
            // windows close: gpui's default quit mode exits on the last
            // window close (QuitMode::Default on non-macOS, set above), so
            // the builder pins QuitMode::Explicit and the shell idles
            // displayless (bus names held, and no logind sleep inhibitor:
            // the shell deliberately takes no part in the suspend path)
            // while the watch brings the surfaces back when outputs do.
            // Exit is the compositor's death, which is session end.
            let lock_state = lock.clone();
            kuma_shell::surfaces::init(
                kuma_shell::surfaces::SurfaceDeps {
                    niri,
                    sysmon,
                    settings,
                    notifications,
                    tray,
                    nostr,
                    weather,
                    widgets,
                    updates,
                    lock,
                },
                started,
                cx,
            );
            kuma_shell::lock::resume(&lock_state, cx);
            kuma_shell::surfaces::ensure(cx);
            kuma_shell::surfaces::watch(cx);
            // the bar opens later, once the compositor has named its
            // outputs: "boot: first bar up" is the one to compare
            log::info!("boot: setup done, {}ms", started.elapsed().as_millis());

            // Hand freed heap back to the OS on a slow cadence. glibc's
            // per-thread arenas never shrink on their own: weeks of panel
            // and toast churn leave every page a session ever touched
            // mapped, and each suspend cycle swaps the lot out for good.
            // malloc_trim(0) walks all arenas and madvises the free ones
            // away; it is cheap when there is nothing to release.
            let background = cx.background_executor().clone();
            cx.background_spawn(async move {
                loop {
                    background.timer(std::time::Duration::from_secs(30)).await;
                    // SAFETY: malloc_trim takes the arena locks itself
                    // and only madvises pages nothing can reach.
                    unsafe { libc::malloc_trim(0) };
                }
            })
            .detach();

            cx.spawn(async move |cx| {
                while let Ok(request) = bar_toggle_rx.recv().await {
                    log::info!("msg: {request:?}");
                    cx.update(|cx| match request {
                        kuma_shell::msg::Request::Launcher => {
                            kuma_shell::panel::toggle_panel(
                                kuma_shell::panel::PanelKind::Launcher,
                                cx,
                            );
                        }
                        kuma_shell::msg::Request::QuickSettings => {
                            kuma_shell::panel::toggle_panel(
                                kuma_shell::panel::PanelKind::QuickSettings,
                                cx,
                            );
                        }
                        kuma_shell::msg::Request::KeepAwake => {
                            kuma_shell::keep_awake::toggle_and_say(cx);
                        }
                        kuma_shell::msg::Request::Settings(Some(page)) => {
                            kuma_shell::settings_view::toggle_page(page, cx);
                        }
                        kuma_shell::msg::Request::Settings(None) => {
                            kuma_shell::panel::toggle_panel(
                                kuma_shell::panel::PanelKind::Settings,
                                cx,
                            );
                        }
                        kuma_shell::msg::Request::Updates => {
                            kuma_shell::panel::toggle_panel(
                                kuma_shell::panel::PanelKind::Updates,
                                cx,
                            );
                        }
                        kuma_shell::msg::Request::Switcher(step) => {
                            kuma_shell::switcher::step(step, cx);
                        }
                        kuma_shell::msg::Request::Notifications => {
                            let settings = msg_settings.clone();
                            settings.update(cx, |settings, cx| {
                                let dnd = !settings.notifications.dnd;
                                settings.set_notifications_dnd(dnd, cx);
                            });
                        }
                        kuma_shell::msg::Request::NotificationsPanel => {
                            kuma_shell::panel::toggle_panel(
                                kuma_shell::panel::PanelKind::Notifications,
                                cx,
                            );
                        }
                        kuma_shell::msg::Request::Volume(cmd) => {
                            msg_sysmon.update(cx, |sysmon, cx| match cmd {
                                kuma_shell::msg::VolumeCmd::Up => sysmon.request_volume(5, cx),
                                kuma_shell::msg::VolumeCmd::Down => sysmon.request_volume(-5, cx),
                                kuma_shell::msg::VolumeCmd::Mute => sysmon.request_mute_toggle(cx),
                            });
                        }
                        kuma_shell::msg::Request::Brightness(cmd) => {
                            msg_sysmon.update(cx, |sysmon, cx| match cmd {
                                kuma_shell::msg::BrightnessCmd::Up => {
                                    sysmon.request_brightness(5, cx)
                                }
                                kuma_shell::msg::BrightnessCmd::Down => {
                                    sysmon.request_brightness(-5, cx)
                                }
                            });
                        }
                        kuma_shell::msg::Request::Media(act) => {
                            msg_sysmon.update(cx, |sysmon, cx| sysmon.request_media(act, cx));
                        }
                        kuma_shell::msg::Request::MicMute => {
                            msg_sysmon.update(cx, |sysmon, cx| sysmon.request_mic_toggle(cx));
                        }
                        kuma_shell::msg::Request::Notify { title, body } => {
                            // A terminal-side notification lands exactly
                            // where a dbus client's does: same push,
                            // same queue, same DND gate. Normal urgency:
                            // neither OSC spelling carries one.
                            let received_at = jiff::Timestamp::now();
                            msg_notifications.update(cx, |_, cx| {
                                cx.spawn(async move |this, cx| {
                                    let icon = cx
                                        .background_spawn(async {
                                            kuma_shell::notification_art::app_icon("kuma-term")
                                        })
                                        .await;
                                    let _ = this.update(cx, |state, cx| {
                                        state.push(
                                            kuma_shell::notifications::Notification {
                                                id: 0,
                                                app_name: "kuma-term".into(),
                                                icon,
                                                picture: None,
                                                summary: title.unwrap_or_else(|| "Terminal".into()),
                                                body,
                                                actions: Vec::new(),
                                                urgency: kuma_shell::notifications::Urgency::Normal,
                                                received_at,
                                                expire_timeout: -1,
                                                closed: false,
                                            },
                                            cx,
                                        );
                                    });
                                })
                                .detach();
                            });
                        }
                        kuma_shell::msg::Request::Nostr(uri) => {
                            // The scheme handler's landing: the offer
                            // arrives even with the panel open; the view
                            // watches the entity and lands on Pair. The
                            // panel is opened, not toggled: a clicked link
                            // must never close the panel over its own offer.
                            msg_nostr.update(cx, |state, cx| state.offer(uri, cx));
                            let open = kuma_shell::panel::is_open(
                                &kuma_shell::panel::PanelKind::Nostr,
                                cx,
                            );
                            if !open {
                                kuma_shell::panel::toggle_panel(
                                    kuma_shell::panel::PanelKind::Nostr,
                                    cx,
                                );
                            }
                        }
                        kuma_shell::msg::Request::NostrPanel => {
                            // The keybind's landing: the same open, no
                            // offer. A second press toggles closed; the
                            // panel belongs to whoever opened it last.
                            let open = kuma_shell::panel::is_open(
                                &kuma_shell::panel::PanelKind::Nostr,
                                cx,
                            );
                            if !open {
                                kuma_shell::panel::toggle_panel(
                                    kuma_shell::panel::PanelKind::Nostr,
                                    cx,
                                );
                            }
                        }
                    });
                }
            })
            .detach();
        });
}

fn run_cli(args: &[String]) -> i32 {
    // version goes first: it must work with no session, no running
    // instance and no IPC, straight off any tty
    let mut iter = args.iter().map(String::as_str);
    let mut action = iter.next().unwrap_or_default();
    if action == "--version" || action == "-V" || action == "version" {
        println!("{}", kuma_shell::version_line());
        return 0;
    }
    // the lock screen's fingerprint helper, not for people (#216)
    if action == kuma_shell::touch_check::HELPER_ARG {
        return kuma_shell::touch_check::run_helper();
    }
    // accepts both `kuma-shell volume-up` and noctalia-compatible `kuma-shell msg volume-up`
    if action == "msg" {
        action = iter.next().unwrap_or_default();
    }
    let result = match action {
        "volume-up" => cli_av(
            &kuma_shell::msg::Request::Volume(kuma_shell::msg::VolumeCmd::Up),
            || kuma_shell::sysmon::change_volume(5),
        ),
        "volume-down" => cli_av(
            &kuma_shell::msg::Request::Volume(kuma_shell::msg::VolumeCmd::Down),
            || kuma_shell::sysmon::change_volume(-5),
        ),
        "volume-mute" | "mute" => cli_av(
            &kuma_shell::msg::Request::Volume(kuma_shell::msg::VolumeCmd::Mute),
            kuma_shell::sysmon::toggle_mute,
        ),
        "mic-mute" => cli_av(
            &kuma_shell::msg::Request::MicMute,
            kuma_shell::sysmon::toggle_mic,
        ),
        "launcher-toggle" => kuma_shell::msg::send(&kuma_shell::msg::Request::Launcher),
        "quick-settings" => kuma_shell::msg::send(&kuma_shell::msg::Request::QuickSettings),
        "keep-awake" => kuma_shell::msg::send(&kuma_shell::msg::Request::KeepAwake),
        "settings" => {
            use kuma_shell::settings_view::Page;
            let page = match iter.next() {
                None => None,
                Some(name) => match Page::named(name) {
                    Some(page) => Some(page),
                    None => {
                        eprintln!("kuma-shell: unknown settings page {name:?}");
                        let names: Vec<&str> = Page::ALL.into_iter().map(Page::name).collect();
                        eprintln!("usage: kuma-shell msg settings [{}]", names.join("|"));
                        return 1;
                    }
                },
            };
            kuma_shell::msg::send(&kuma_shell::msg::Request::Settings(page))
        }
        "updates" => kuma_shell::msg::send(&kuma_shell::msg::Request::Updates),
        // the switcher's keys (#198): `switcher` for Alt+Tab, then
        // `back` for Alt+Shift+Tab and `windows` for Alt+`
        "switcher" => {
            let step = match iter.next() {
                None => Some(kuma_shell::switcher::Step::Next),
                Some(name) => kuma_shell::switcher::Step::named(name),
            };
            match step {
                Some(step) => kuma_shell::msg::send(&kuma_shell::msg::Request::Switcher(step)),
                None => {
                    eprintln!("usage: kuma-shell msg switcher [next|back|windows]");
                    return 1;
                }
            }
        }
        "notifications" => kuma_shell::msg::send(&kuma_shell::msg::Request::NotificationsPanel),
        "notifications-dnd" => kuma_shell::msg::send(&kuma_shell::msg::Request::Notifications),
        // the terminal's road, exposed for testing the same pipe
        // kuma-term's OSC 9/777 notifications ride: `kuma-shell notify
        // <title> <body>` (or `msg notify`), body from the rest
        "notify" => {
            let rest = iter.collect::<Vec<_>>().join(" ");
            let (title, body) = match rest.split_once(' ') {
                Some((title, body)) => (Some(title.to_string()), body.to_string()),
                None => (None, rest),
            };
            if body.is_empty() {
                eprintln!("usage: kuma-shell msg notify <title> <body>");
                return 1;
            }
            kuma_shell::msg::send(&kuma_shell::msg::Request::Notify { title, body })
        }
        // the scheme handler's road: `kuma-shell msg nostr <nostrconnect://…>`,
        // the URI is argv end to end, never a shell string. Bare
        // `nostr` (no URI) is the keybind's road: open the panel.
        "nostr" => {
            let uri = iter.collect::<Vec<_>>().join(" ");
            if uri.is_empty() {
                kuma_shell::msg::send(&kuma_shell::msg::Request::NostrPanel)
            } else {
                kuma_shell::msg::send(&kuma_shell::msg::Request::Nostr(uri))
            }
        }
        // the running shell knows which player was used last; with no
        // shell to ask, the CLI picks one itself
        "media" => match iter.next() {
            Some("play-pause" | "toggle") => cli_media(MediaAct::PlayPause),
            Some("stop") => cli_media(MediaAct::Stop),
            Some("next") => cli_media(MediaAct::Next),
            Some("previous" | "prev") => cli_media(MediaAct::Previous),
            other => {
                eprintln!("kuma-shell: unknown media command {other:?}");
                eprintln!("usage: kuma-shell msg media <play-pause|stop|next|previous>");
                return 1;
            }
        },
        // optional step: `msg brightness-up 10` (default 5)
        "brightness-up" => {
            let step = iter.next().and_then(|step| step.parse().ok()).unwrap_or(5);
            // the wire's Up steps by the shell's own five; a custom
            // step stays standalone, which steps exactly
            if step == 5 {
                cli_av(
                    &kuma_shell::msg::Request::Brightness(kuma_shell::msg::BrightnessCmd::Up),
                    move || kuma_shell::sysmon::change_brightness(step),
                )
            } else {
                kuma_shell::sysmon::change_brightness(step)
            }
        }
        "brightness-down" => {
            let step = iter.next().and_then(|step| step.parse().ok()).unwrap_or(5);
            if step == 5 {
                cli_av(
                    &kuma_shell::msg::Request::Brightness(kuma_shell::msg::BrightnessCmd::Down),
                    move || kuma_shell::sysmon::change_brightness(-step),
                )
            } else {
                kuma_shell::sysmon::change_brightness(-step)
            }
        }
        "workspace" => {
            let Some(number) = iter.next().and_then(|n| n.parse().ok()) else {
                eprintln!("usage: kuma-shell msg workspace <1-based workspace number>");
                return 1;
            };
            kuma_shell::session::focus_workspace_index(number)
        }
        // the keyboard layout: `msg layout next|prev|<0-based index>`.
        // The compositor's own road, the workspace verb's shape: no
        // shell round trip, a keybind works even mid-restart of the
        // shell, and the mirror hears of the switch through the
        // compositor's own event.
        "layout" => {
            let Some(argument) = iter.next() else {
                eprintln!("usage: kuma-shell msg layout <next|prev|0-based layout index>");
                return 1;
            };
            match kuma_shell::session::parse_layout_target(argument) {
                Some(target) => kuma_shell::session::switch_layout(target),
                None => {
                    eprintln!("kuma-shell: unknown layout {argument:?}");
                    eprintln!("usage: kuma-shell msg layout <next|prev|0-based layout index>");
                    return 1;
                }
            }
        }
        other => {
            eprintln!("kuma-shell: unknown command {other:?}");
            eprintln!(
                "usage: kuma-shell [msg] volume-up | volume-down | volume-mute | mute | mic-mute | launcher-toggle | quick-settings | keep-awake | settings [page] | updates | notifications | notifications-dnd | nostr [uri] | media <play-pause|stop|next|previous> | brightness-up [step] | brightness-down [step] | workspace <n> | layout <next|prev|n>"
            );
            return 1;
        }
    };
    if let Err(err) = result {
        eprintln!("kuma-shell: {err:#}");
        return 1;
    }
    0
}

/// The audio and brightness verbs prefer the running shell: applied
/// in-process, the widgets and the OSD react at once, with no second
/// wpctl round trip racing the shell's. With no shell listening, the
/// request errors and the standalone path runs instead.
fn cli_av(
    request: &kuma_shell::msg::Request,
    standalone: impl FnOnce() -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    if kuma_shell::msg::send_quiet(request).is_ok() {
        return Ok(());
    }
    standalone()
}

fn cli_media(act: MediaAct) -> anyhow::Result<()> {
    cli_av(&kuma_shell::msg::Request::Media(act), || {
        kuma_shell::media::send_standalone(act)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_line_names_the_binary() {
        let line = kuma_shell::version_line();
        assert!(line.starts_with("kuma-shell "));
        assert!(line.contains("(g"));
    }

    #[test]
    fn version_tag_is_short() {
        // the about page's tag: no name, the card title says it already
        let tag = kuma_shell::version_tag();
        assert!(tag.starts_with('v'));
        assert!(!tag.contains("kuma-shell"));
        assert!(tag.contains("(g"));
    }

    #[test]
    fn run_cli_version_exits_clean_without_a_session() {
        // no compositor, no running instance, no socket: the flag
        // must print and return before any of that matters
        assert_eq!(run_cli(&["--version".to_string()]), 0);
        assert_eq!(run_cli(&["-V".to_string()]), 0);
        assert_eq!(run_cli(&["version".to_string()]), 0);
    }
}
