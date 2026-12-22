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
            // displayless (bus names held, and the sleep inhibitor that
            // lock before suspend needs, see lock::connect) while the
            // watch brings the surfaces back when outputs do.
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
                            // offer, and a second press closes it, as
                            // the README promises for `msg nostr`.
                            kuma_shell::panel::toggle_panel(
                                kuma_shell::panel::PanelKind::Nostr,
                                cx,
                            );
                        }
                    });
                }
            })
            .detach();
        });
}

/// What one `kuma-shell msg` command line asks for. The names and
/// arguments people may rely on are listed in docs/compatibility.md;
/// [`parse_cli`] also takes the older spellings, which keep working
/// until 2.0 but are not documented (#222).
#[derive(Debug, PartialEq)]
enum Cli {
    Version,
    /// The lock screen's fingerprint helper, not for people (#216).
    TouchHelper,
    Volume(kuma_shell::msg::VolumeCmd),
    MicMute,
    Launcher,
    QuickSettings,
    KeepAwake,
    Settings(Option<kuma_shell::settings_view::Page>),
    Updates,
    Switcher(kuma_shell::switcher::Step),
    NotificationsPanel,
    DoNotDisturb,
    Notify {
        title: Option<String>,
        body: String,
    },
    NostrPanel,
    Nostr(String),
    Media(MediaAct),
    /// The step in percent: negative darkens.
    Brightness(i32),
    /// The workspace's number, counting from 1.
    Workspace(u32),
    Layout(kuma_shell::session::LayoutTarget),
}

const USAGE: &str = "usage: kuma-shell msg <command>, where the command is one of:\n  launcher | quick-settings | keep-awake | settings [page] | updates | nostr [uri]\n  notifications | do-not-disturb | notify <title> <message>\n  switcher [next|previous|windows]\n  volume-up | volume-down | volume-mute | mic-mute\n  brightness-up [step] | brightness-down [step]\n  media <play-pause|stop|next|previous>\n  workspace <number> | layout <next|previous|number>";

/// Read a command line, without acting on it. An error is the text to
/// print before failing.
fn parse_cli(args: &[String]) -> Result<Cli, String> {
    use kuma_shell::msg::VolumeCmd;
    let mut iter = args.iter().map(String::as_str);
    let mut action = iter.next().unwrap_or_default();
    // version goes first: it must work with no session, no running
    // instance and no IPC, straight off any tty. `-V` and `version`
    // are the older spellings.
    if action == "--version" || action == "-V" || action == "version" {
        return Ok(Cli::Version);
    }
    if action == kuma_shell::touch_check::HELPER_ARG {
        return Ok(Cli::TouchHelper);
    }
    // `kuma-shell msg volume-up` is the documented form; the bare
    // `kuma-shell volume-up` keeps working until 2.0
    if action == "msg" {
        action = iter.next().unwrap_or_default();
    }
    let command = match action {
        "volume-up" => Cli::Volume(VolumeCmd::Up),
        "volume-down" => Cli::Volume(VolumeCmd::Down),
        "volume-mute" | "mute" => Cli::Volume(VolumeCmd::Mute),
        "mic-mute" => Cli::MicMute,
        "launcher" | "launcher-toggle" => Cli::Launcher,
        "quick-settings" => Cli::QuickSettings,
        "keep-awake" => Cli::KeepAwake,
        "settings" => {
            use kuma_shell::settings_view::Page;
            match iter.next() {
                None => Cli::Settings(None),
                Some(name) => match Page::named(name) {
                    Some(page) => Cli::Settings(Some(page)),
                    None => {
                        let names: Vec<&str> = Page::ALL.into_iter().map(Page::name).collect();
                        return Err(format!(
                            "kuma-shell: unknown settings page {name:?}\nusage: kuma-shell msg settings [{}]",
                            names.join("|")
                        ));
                    }
                },
            }
        }
        "updates" => Cli::Updates,
        // the switcher's keys (#198): `switcher` for Alt+Tab, then
        // `previous` for Alt+Shift+Tab and `windows` for Alt+`
        "switcher" => {
            let step = match iter.next() {
                None => Some(kuma_shell::switcher::Step::Next),
                Some(name) => kuma_shell::switcher::Step::named(name),
            };
            match step {
                Some(step) => Cli::Switcher(step),
                None => return Err("usage: kuma-shell msg switcher [next|previous|windows]".into()),
            }
        }
        "notifications" => Cli::NotificationsPanel,
        "do-not-disturb" | "notifications-dnd" => Cli::DoNotDisturb,
        // the same push kuma-term's OSC 9/777 notifications make: the
        // first argument is the title, the rest the message; a lone
        // argument is a message with no title
        "notify" => {
            let rest: Vec<&str> = iter.collect();
            let (title, body) = match rest.as_slice() {
                [] => (None, String::new()),
                [body] => (None, body.to_string()),
                [title, body @ ..] => (
                    Some(title.to_string()).filter(|title| !title.is_empty()),
                    body.join(" "),
                ),
            };
            if body.is_empty() {
                return Err("usage: kuma-shell msg notify <title> <message>".into());
            }
            Cli::Notify { title, body }
        }
        // the scheme handler's road: `kuma-shell msg nostr <nostrconnect://…>`,
        // the URI is argv end to end, never a shell string. Bare
        // `nostr` (no URI) is the keybind's road: open the panel.
        "nostr" => {
            let uri = iter.collect::<Vec<_>>().join(" ");
            if uri.is_empty() {
                Cli::NostrPanel
            } else {
                Cli::Nostr(uri)
            }
        }
        "media" => match iter.next() {
            Some("play-pause" | "toggle") => Cli::Media(MediaAct::PlayPause),
            Some("stop") => Cli::Media(MediaAct::Stop),
            Some("next") => Cli::Media(MediaAct::Next),
            Some("previous" | "prev") => Cli::Media(MediaAct::Previous),
            other => {
                return Err(format!(
                    "kuma-shell: unknown media command {other:?}\nusage: kuma-shell msg media <play-pause|stop|next|previous>"
                ));
            }
        },
        // optional step: `msg brightness-up 10` (default 5, also when
        // the step is not a number), at most the whole range
        "brightness-up" => Cli::Brightness(brightness_step(iter.next())),
        "brightness-down" => Cli::Brightness(-brightness_step(iter.next())),
        "workspace" => match iter.next().and_then(|n| n.parse::<u32>().ok()) {
            Some(number @ 1..=255) => Cli::Workspace(number),
            _ => return Err("usage: kuma-shell msg workspace <number, counting from 1>".into()),
        },
        // the keyboard layout: `msg layout next|previous|<number>`,
        // counting from 1 like workspaces
        "layout" => {
            let usage = "usage: kuma-shell msg layout <next|previous|number, counting from 1>";
            let Some(argument) = iter.next() else {
                return Err(usage.into());
            };
            match kuma_shell::session::parse_layout_target(argument) {
                Some(target) => Cli::Layout(target),
                None => return Err(format!("kuma-shell: unknown layout {argument:?}\n{usage}")),
            }
        }
        other => return Err(format!("kuma-shell: unknown command {other:?}\n{USAGE}")),
    };
    Ok(command)
}

/// A brightness step from the command line: 5 when absent or not a
/// number, and never past 100 either way, so a huge step can't wrap.
fn brightness_step(argument: Option<&str>) -> i32 {
    argument
        .and_then(|step| step.parse::<i32>().ok())
        .unwrap_or(5)
        .clamp(-100, 100)
}

fn run_cli(args: &[String]) -> i32 {
    use kuma_shell::msg::{BrightnessCmd, Request, send};
    let command = match parse_cli(args) {
        Ok(command) => command,
        Err(message) => {
            eprintln!("{message}");
            return 1;
        }
    };
    let result = match command {
        Cli::Version => {
            println!("{}", kuma_shell::version_line());
            return 0;
        }
        Cli::TouchHelper => return kuma_shell::touch_check::run_helper(),
        Cli::Volume(cmd) => cli_av(&Request::Volume(cmd), move || match cmd {
            kuma_shell::msg::VolumeCmd::Up => kuma_shell::sysmon::change_volume(5),
            kuma_shell::msg::VolumeCmd::Down => kuma_shell::sysmon::change_volume(-5),
            kuma_shell::msg::VolumeCmd::Mute => kuma_shell::sysmon::toggle_mute(),
        }),
        Cli::MicMute => cli_av(&Request::MicMute, kuma_shell::sysmon::toggle_mic),
        Cli::Launcher => send(&Request::Launcher),
        Cli::QuickSettings => send(&Request::QuickSettings),
        Cli::KeepAwake => send(&Request::KeepAwake),
        Cli::Settings(page) => send(&Request::Settings(page)),
        Cli::Updates => send(&Request::Updates),
        Cli::Switcher(step) => send(&Request::Switcher(step)),
        Cli::NotificationsPanel => send(&Request::NotificationsPanel),
        Cli::DoNotDisturb => send(&Request::Notifications),
        Cli::Notify { title, body } => send(&Request::Notify { title, body }),
        Cli::NostrPanel => send(&Request::NostrPanel),
        Cli::Nostr(uri) => send(&Request::Nostr(uri)),
        // the running shell knows which player was used last; with no
        // shell to ask, the CLI picks one itself
        Cli::Media(act) => cli_media(act),
        // the wire's Up and Down step by the shell's own five; a
        // custom step stays standalone, which steps exactly
        Cli::Brightness(5) => cli_av(&Request::Brightness(BrightnessCmd::Up), || {
            kuma_shell::sysmon::change_brightness(5)
        }),
        Cli::Brightness(-5) => cli_av(&Request::Brightness(BrightnessCmd::Down), || {
            kuma_shell::sysmon::change_brightness(-5)
        }),
        Cli::Brightness(step) => kuma_shell::sysmon::change_brightness(step),
        Cli::Workspace(number) => kuma_shell::session::focus_workspace_index(number),
        // the compositor's own road, the workspace command's shape: no
        // shell round trip, so a keybind works even while the shell
        // restarts
        Cli::Layout(target) => kuma_shell::session::switch_layout(target),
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

    fn parse(line: &str) -> Result<Cli, String> {
        let args: Vec<String> = line.split(' ').map(String::from).collect();
        parse_cli(&args)
    }

    /// The command lines docs/compatibility.md promises, one per line
    /// of its `promised-commands` block.
    fn promised_commands() -> Vec<&'static str> {
        let doc = include_str!("../../docs/compatibility.md");
        let block = doc
            .split("```promised-commands\n")
            .nth(1)
            .and_then(|rest| rest.split("```").next())
            .expect("docs/compatibility.md lists the promised commands");
        block.lines().filter(|line| !line.is_empty()).collect()
    }

    /// What each promised command means. A promise is kept by meaning,
    /// not by parsing: `layout 1` once meant the second layout.
    fn promised_meaning(line: &str) -> Option<Cli> {
        use kuma_shell::msg::VolumeCmd;
        use kuma_shell::session::LayoutTarget;
        use kuma_shell::settings_view::Page;
        use kuma_shell::switcher::Step;
        Some(match line {
            "kuma-shell msg launcher" => Cli::Launcher,
            "kuma-shell msg quick-settings" => Cli::QuickSettings,
            "kuma-shell msg keep-awake" => Cli::KeepAwake,
            "kuma-shell msg settings" => Cli::Settings(None),
            "kuma-shell msg settings bar" => Cli::Settings(Some(Page::Bar)),
            "kuma-shell msg settings widgets" => Cli::Settings(Some(Page::Widgets)),
            "kuma-shell msg settings dock" => Cli::Settings(Some(Page::Dock)),
            "kuma-shell msg settings displays" => Cli::Settings(Some(Page::Displays)),
            "kuma-shell msg settings idle" => Cli::Settings(Some(Page::Idle)),
            "kuma-shell msg settings wallpapers" => Cli::Settings(Some(Page::Backgrounds)),
            "kuma-shell msg settings about" => Cli::Settings(Some(Page::About)),
            "kuma-shell msg updates" => Cli::Updates,
            "kuma-shell msg nostr" => Cli::NostrPanel,
            "kuma-shell msg nostr nostrconnect://example" => {
                Cli::Nostr("nostrconnect://example".into())
            }
            "kuma-shell msg notifications" => Cli::NotificationsPanel,
            "kuma-shell msg do-not-disturb" => Cli::DoNotDisturb,
            "kuma-shell msg notify Title The message" => Cli::Notify {
                title: Some("Title".into()),
                body: "The message".into(),
            },
            "kuma-shell msg notify The-message-alone" => Cli::Notify {
                title: None,
                body: "The-message-alone".into(),
            },
            "kuma-shell msg switcher" | "kuma-shell msg switcher next" => Cli::Switcher(Step::Next),
            "kuma-shell msg switcher previous" => Cli::Switcher(Step::Back),
            "kuma-shell msg switcher windows" => Cli::Switcher(Step::Windows),
            "kuma-shell msg volume-up" => Cli::Volume(VolumeCmd::Up),
            "kuma-shell msg volume-down" => Cli::Volume(VolumeCmd::Down),
            "kuma-shell msg volume-mute" => Cli::Volume(VolumeCmd::Mute),
            "kuma-shell msg mic-mute" => Cli::MicMute,
            "kuma-shell msg brightness-up" => Cli::Brightness(5),
            "kuma-shell msg brightness-up 10" => Cli::Brightness(10),
            "kuma-shell msg brightness-down" => Cli::Brightness(-5),
            "kuma-shell msg brightness-down 10" => Cli::Brightness(-10),
            "kuma-shell msg media play-pause" => Cli::Media(MediaAct::PlayPause),
            "kuma-shell msg media stop" => Cli::Media(MediaAct::Stop),
            "kuma-shell msg media next" => Cli::Media(MediaAct::Next),
            "kuma-shell msg media previous" => Cli::Media(MediaAct::Previous),
            "kuma-shell msg workspace 1" => Cli::Workspace(1),
            "kuma-shell msg layout next" => Cli::Layout(LayoutTarget::Next),
            "kuma-shell msg layout previous" => Cli::Layout(LayoutTarget::Prev),
            // counting from 1: the first layout, index 0
            "kuma-shell msg layout 1" => Cli::Layout(LayoutTarget::Index(0)),
            "kuma-shell --version" => Cli::Version,
            _ => return None,
        })
    }

    #[test]
    fn every_promised_command_means_what_it_meant() {
        let commands = promised_commands();
        assert!(commands.len() > 20, "the list is all there");
        for line in commands {
            let args = line
                .strip_prefix("kuma-shell ")
                .unwrap_or_else(|| panic!("{line:?} starts with kuma-shell"));
            let meaning = promised_meaning(line)
                .unwrap_or_else(|| panic!("{line:?} is promised: give it its meaning here"));
            assert_eq!(parse(args), Ok(meaning), "{line:?} must keep its meaning");
        }
    }

    #[test]
    fn the_older_spellings_mean_what_the_new_ones_do() {
        // kept until 2.0 (#222): kumaOS and people's own key bindings
        // use some of them
        let same = [
            ("volume-up", "msg volume-up"),
            ("msg launcher-toggle", "msg launcher"),
            ("msg notifications-dnd", "msg do-not-disturb"),
            ("msg mute", "msg volume-mute"),
            ("msg media toggle", "msg media play-pause"),
            ("msg media prev", "msg media previous"),
            ("msg layout prev", "msg layout previous"),
            ("msg switcher back", "msg switcher previous"),
            ("-V", "--version"),
            ("version", "--version"),
        ];
        for (old, new) in same {
            assert_eq!(parse(old), parse(new), "{old:?} still means {new:?}");
            assert!(parse(new).is_ok());
        }
    }

    #[test]
    fn notify_takes_the_first_argument_as_the_title() {
        let args = ["msg", "notify", "Build done", "all", "good"].map(String::from);
        assert_eq!(
            parse_cli(&args),
            Ok(Cli::Notify {
                title: Some("Build done".into()),
                body: "all good".into(),
            })
        );
        // one argument is a message with no title
        let args = ["msg", "notify", "just this"].map(String::from);
        assert_eq!(
            parse_cli(&args),
            Ok(Cli::Notify {
                title: None,
                body: "just this".into(),
            })
        );
        assert!(parse("msg notify").is_err());
    }

    #[test]
    fn layouts_and_workspaces_count_from_1() {
        use kuma_shell::session::LayoutTarget;
        assert_eq!(
            parse("msg layout 1"),
            Ok(Cli::Layout(LayoutTarget::Index(0)))
        );
        assert!(parse("msg layout 0").is_err());
        assert_eq!(parse("msg workspace 1"), Ok(Cli::Workspace(1)));
        assert_eq!(parse("msg workspace 255"), Ok(Cli::Workspace(255)));
        assert!(parse("msg workspace 0").is_err());
        assert!(parse("msg workspace 256").is_err());
        assert_eq!(
            parse("msg brightness-up 2147483647"),
            Ok(Cli::Brightness(100))
        );
        assert_eq!(
            parse("msg brightness-down -2147483648"),
            Ok(Cli::Brightness(100))
        );
    }

    #[test]
    fn a_brightness_step_that_is_not_a_number_is_5() {
        assert_eq!(parse("msg brightness-up"), Ok(Cli::Brightness(5)));
        assert_eq!(parse("msg brightness-up 1O"), Ok(Cli::Brightness(5)));
        assert_eq!(parse("msg brightness-down 10"), Ok(Cli::Brightness(-10)));
    }

    #[test]
    fn unknown_commands_fail_with_the_usage() {
        let err = parse("msg sideways").unwrap_err();
        assert!(err.contains("usage: kuma-shell msg"));
        // the usage shows only the documented names
        assert!(err.contains("launcher") && !err.contains("launcher-toggle"));
        assert!(err.contains("do-not-disturb") && !err.contains("notifications-dnd"));
        assert!(parse("msg media sideways").is_err());
        assert!(parse("msg switcher sideways").is_err());
        assert!(parse("msg settings sideways").is_err());
    }
}
