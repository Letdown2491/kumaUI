//! The MSG protocol: the socket the CLI talks to, in one module; the
//! request enum, the accept loop, the client sender, and the reply.
//!
//! This module exists because the nostr offer became the second socket
//! verb. ADR-0005 deferred the extraction until exactly that arrival:
//! with one verb, a module was a pass-through shim; with the offer
//! carrying a URI through the wire, substring matching on the request
//! line stopped being enough to be honest. Parsing is serde now, the
//! wire shape is unchanged (`{"Launcher":"Toggle"}`), and the CLI is a
//! verb → request mapping.

use anyhow::Context;

use crate::media::MediaAct;
use crate::settings_view::Page;

/// What the MSG socket can ask the running shell to do.
#[derive(Clone, Debug, PartialEq)]
pub enum Request {
    Launcher,
    /// Toggle do-not-disturb: the bell's sleep, not the panel. The
    /// CLI's `do-not-disturb` command.
    Notifications,
    /// Open the notifications panel: the CLI's `notifications` verb,
    /// the expected pair with the DND toggle beside it.
    NotificationsPanel,
    /// The scheme handler's nostrconnect:// link: the URI rides the
    /// request, the shell opens the Pair pane with it as an offer.
    /// Argv form end to end: the URI's `&` and `?` never meet a shell.
    Nostr(String),
    /// Open the Nostr Signer panel with no offer attached; the
    /// keybind's and the app grid's road. An offer must come with a
    /// URI; a hand coming from a keybind has none.
    NostrPanel,
    /// Toggle the quick settings panel, as the bar's button does.
    QuickSettings,
    /// Turn Keep awake on or off, as its switch does.
    KeepAwake,
    /// The settings keybind's road: toggle the
    /// settings panel. The road out of the KUMA_DEBUG_OPEN_SETTINGS
    /// scaffolding the panel was built behind. With a page, it opens
    /// there, switches there, or closes if it is there.
    Settings(Option<Page>),
    /// Toggle the Kuma Updates panel: the memory probe's and scripted
    /// sessions' road into the row-and-badge render.
    Updates,
    /// A terminal-side notification (OSC 9 or OSC 777 from kuma-term):
    /// the same push into the notification center the dbus daemon's
    /// clients get, minus the dbus hop. The title is optional (OSC 9
    /// has none), the body required; no urgency rides either OSC
    /// spelling, so normal it is.
    Notify {
        title: Option<String>,
        body: String,
    },
    /// The audio and brightness keybinds' road: applied in-process, the
    /// widgets and the OSD react at once instead of at the next poll.
    Volume(VolumeCmd),
    Brightness(BrightnessCmd),
    MicMute,
    /// The media keys' road: only the running shell knows which player
    /// was used last.
    Media(MediaAct),
    /// A switcher key: niri's Alt+Tab, Alt+Shift+Tab and Alt+` binds
    /// (#198).
    Switcher(crate::switcher::Step),
}

/// The volume keybind's direction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VolumeCmd {
    Up,
    Down,
    Mute,
}

/// The brightness keybind's direction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BrightnessCmd {
    Up,
    Down,
}

impl Request {
    fn key(&self) -> &'static str {
        match self {
            Request::Launcher => "Launcher",
            Request::Notifications => "Notifications",
            Request::NotificationsPanel => "NotificationsPanel",
            Request::Nostr(_) => "Nostr",
            Request::NostrPanel => "NostrPanel",
            Request::QuickSettings => "QuickSettings",
            Request::KeepAwake => "KeepAwake",
            Request::Settings(_) => "Settings",
            Request::Updates => "Updates",
            Request::Notify { .. } => "Notify",
            Request::Volume(_) => "Volume",
            Request::Brightness(_) => "Brightness",
            Request::MicMute => "Mic",
            Request::Media(_) => "Media",
            Request::Switcher(_) => "Switcher",
        }
    }

    fn value(&self) -> String {
        match self {
            Request::Launcher => "Toggle".into(),
            Request::Notifications => "Dnd".into(),
            Request::NotificationsPanel => "Open".into(),
            Request::Nostr(uri) => uri.clone(),
            Request::NostrPanel => "Open".into(),
            Request::QuickSettings => "Toggle".into(),
            Request::KeepAwake => "Toggle".into(),
            Request::Settings(page) => page.map_or("Toggle", Page::name).into(),
            Request::Updates => "Toggle".into(),
            // the object payload path in to_line handles Notify;
            // value() never sees it
            Request::Notify { .. } => String::new(),
            Request::Volume(cmd) => match cmd {
                VolumeCmd::Up => "Up".into(),
                VolumeCmd::Down => "Down".into(),
                VolumeCmd::Mute => "Mute".into(),
            },
            Request::Brightness(cmd) => match cmd {
                BrightnessCmd::Up => "Up".into(),
                BrightnessCmd::Down => "Down".into(),
            },
            Request::MicMute => "Mute".into(),
            Request::Media(act) => act.method().into(),
            Request::Switcher(step) => step.name().into(),
        }
    }
}

/// The reply the running shell sends, one line.
fn reply(handled: bool) -> &'static str {
    if handled {
        "{\"Ok\":\"Handled\"}\n"
    } else {
        "{\"Err\":\"unknown request\"}\n"
    }
}

/// The wire: `{"Key":"Value"}`, the shape the first verb shipped with,
/// kept byte-compatible so the two CLI spellings (`kuma-shell
/// launcher-toggle` and the noctalia-compatible `kuma-shell msg
/// launcher-toggle`) keep working across this refactor. Serialization is
/// serde's, not hand-escaped: a URI arriving over argv can carry raw
/// control bytes, and a hand-rolled escape lets them tear the line.
fn to_line(request: &Request) -> String {
    let mut map = serde_json::Map::new();
    // Notify's payload is an object (title and body, and more may come:
    // an urgency variant would ride here), every other verb's is a
    // string, the shape the first verbs shipped with.
    let payload = match request {
        Request::Notify { title, body } => {
            let mut object = serde_json::Map::new();
            if let Some(title) = title {
                object.insert("title".into(), serde_json::Value::String(title.clone()));
            }
            object.insert("body".into(), serde_json::Value::String(body.clone()));
            serde_json::Value::Object(object)
        }
        _ => serde_json::Value::String(request.value()),
    };
    map.insert(request.key().to_string(), payload);
    serde_json::Value::Object(map).to_string()
}

/// The same wire, read back. Case-insensitive on the key (the old
/// dispatch lowercased the whole line), and an unrecognized key is
/// None; the reply says so.
pub fn parse(line: &str) -> Option<Request> {
    let doc: serde_json::Value = serde_json::from_str(line.trim()).ok()?;
    let map = doc.as_object()?;
    let (key, value) = map.iter().next()?;
    // Notify's payload is the object to_line sends; every other verb's
    // is a string.
    match key.to_lowercase().as_str() {
        "notify" => {
            let object = value.as_object()?;
            // the body is the notification's content; the title is
            // optional (OSC 9 has none). Anything else reads as absent.
            let string_field =
                |name: &str| object.get(name).and_then(|v| v.as_str()).map(str::to_owned);
            Some(Request::Notify {
                title: string_field("title"),
                body: string_field("body")?,
            })
        }
        _ => {
            let value = value.as_str()?;
            match key.to_lowercase().as_str() {
                "launcher" => Some(Request::Launcher),
                "notifications" => Some(Request::Notifications),
                "notificationspanel" => Some(Request::NotificationsPanel),
                "nostr" => Some(Request::Nostr(value.to_string())),
                "nostrpanel" => Some(Request::NostrPanel),
                "quicksettings" => Some(Request::QuickSettings),
                "keepawake" if value.eq_ignore_ascii_case("toggle") => Some(Request::KeepAwake),
                "settings" if value.eq_ignore_ascii_case("toggle") => Some(Request::Settings(None)),
                "settings" => Page::named(value).map(|page| Request::Settings(Some(page))),
                "updates" => Some(Request::Updates),
                "switcher" => crate::switcher::Step::named(value).map(Request::Switcher),
                "volume" => match value.to_lowercase().as_str() {
                    "up" => Some(Request::Volume(VolumeCmd::Up)),
                    "down" => Some(Request::Volume(VolumeCmd::Down)),
                    "mute" => Some(Request::Volume(VolumeCmd::Mute)),
                    _ => None,
                },
                "brightness" => match value.to_lowercase().as_str() {
                    "up" => Some(Request::Brightness(BrightnessCmd::Up)),
                    "down" => Some(Request::Brightness(BrightnessCmd::Down)),
                    _ => None,
                },
                "mic" => match value.to_lowercase().as_str() {
                    "mute" => Some(Request::MicMute),
                    _ => None,
                },
                "media" => MediaAct::ALL
                    .into_iter()
                    .find(|act| act.method().eq_ignore_ascii_case(value))
                    .map(Request::Media),
                _ => None,
            }
        }
    }
}

/// The client half: connect, send one line, read the reply. Bounded like
/// the server half, for the same reason mirrored: a wedged or bogus
/// listener on the socket path must cost this CLI a wait, not a hang,
/// and its reply line must not grow without bound.
fn transmit(request: &Request) -> anyhow::Result<String> {
    use std::io::{BufRead, BufReader, Read, Write};
    let runtime_dir = std::env::var("XDG_RUNTIME_DIR").context("XDG_RUNTIME_DIR is not set")?;
    let path = std::path::PathBuf::from(runtime_dir).join("kuma-shell.sock");
    let stream = std::os::unix::net::UnixStream::connect(&path)
        .with_context(|| format!("is kuma-shell running? (connect to {path:?} failed)"))?;
    let _ = stream.set_read_timeout(Some(REQUEST_READ_TIMEOUT));
    let mut writer = &stream;
    writer.write_all(to_line(request).as_bytes())?;
    writer.write_all(b"\n")?;
    let mut reader = BufReader::new(stream).take(MAX_REQUEST_LINE);
    let mut reply_line = String::new();
    reader.read_line(&mut reply_line)?;
    Ok(reply_line)
}

/// Send one request and print the reply. A refusal is an error, so
/// the CLI exits non-zero: a newer CLI than the running shell, or a
/// script checking that its command landed, must be able to tell.
pub fn send(request: &Request) -> anyhow::Result<()> {
    let line = transmit(request)?;
    print!("{line}");
    anyhow::ensure!(
        !refused(&line),
        "the running shell does not know this request"
    );
    Ok(())
}

/// Send one request without printing the reply: the audio,
/// brightness, and media verbs have no terminal to show JSON on. A
/// refusal is an error, so the caller's fallback runs: after an update
/// the CLI can be newer than the shell that is still running, and know
/// a verb the shell does not.
pub fn send_quiet(request: &Request) -> anyhow::Result<()> {
    let line = transmit(request)?;
    anyhow::ensure!(
        !refused(&line),
        "the running shell does not know this request"
    );
    Ok(())
}

fn refused(line: &str) -> bool {
    line.trim() == reply(false).trim()
}

/// How long the listener waits for one peer's whole request line, all
/// reads together. The accept loop is single-threaded, so a peer that
/// connects and sends nothing, or a byte now and then, must cost a
/// bounded wait, not the socket forever: every real client (the CLI, a
/// keybind's spawn) writes within microseconds of connect, so the
/// window is short. The socket is made owner-only just after it is
/// bound; the 0700 runtime dir guards the moment in between.
const REQUEST_READ_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(500);
/// How many bytes one request line may grow to. A peer that floods
/// bytes without a newline hits this ceiling instead of growing the
/// String without bound.
const MAX_REQUEST_LINE: u64 = 64 * 1024;

/// One capped read of a request line, with one deadline for all of it.
fn read_request_line(
    stream: &std::os::unix::net::UnixStream,
    line: &mut String,
    timeout: std::time::Duration,
) -> std::io::Result<()> {
    use std::io::Read;
    let deadline = std::time::Instant::now() + timeout;
    let mut bytes: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 4096];
    let mut reader = stream;
    while (bytes.len() as u64) < MAX_REQUEST_LINE && !bytes.contains(&b'\n') {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            return Err(std::io::ErrorKind::TimedOut.into());
        }
        stream.set_read_timeout(Some(left))?;
        let room = (MAX_REQUEST_LINE as usize - bytes.len()).min(chunk.len());
        match reader.read(&mut chunk[..room]) {
            Ok(0) => break,
            Ok(n) => bytes.extend_from_slice(&chunk[..n]),
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {}
            Err(err) => return Err(err),
        }
    }
    if let Some(end) = bytes.iter().position(|&b| b == b'\n') {
        bytes.truncate(end + 1);
    }
    line.push_str(&String::from_utf8_lossy(&bytes));
    Ok(())
}

/// The server half: one thread, accept loop, parse, reply, forward.
/// The channel hands the request to the GUI main loop, which owns the
/// entities; the accept thread never touches state.
pub fn spawn_listener(txs: smol::channel::Sender<Request>) {
    let Some(runtime_dir) = std::env::var("XDG_RUNTIME_DIR").ok() else {
        return;
    };
    std::thread::spawn(move || {
        use std::io::Write;
        use std::os::unix::fs::PermissionsExt;

        let path = std::path::PathBuf::from(runtime_dir).join("kuma-shell.sock");
        let _ = std::fs::remove_file(&path);
        let Ok(listener) = std::os::unix::net::UnixListener::bind(&path) else {
            log::error!("failed to bind IPC socket at {path:?}");
            return;
        };
        // owner-only, enforced rather than assumed: the 0700 runtime dir
        // usually covers it, and a session started oddly should not hand
        // the toggle verbs to other local accounts
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
        for stream in listener.incoming() {
            let Ok(stream) = stream else { continue };
            let mut writer = &stream;
            let mut line = String::new();
            if read_request_line(&stream, &mut line, REQUEST_READ_TIMEOUT).is_err() {
                continue;
            }
            let request = parse(&line);
            let _ = writer.write_all(reply(request.is_some()).as_bytes());
            if let Some(request) = request {
                let _ = smol::block_on(txs.send(request));
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_flooded_line_stops_at_the_cap() {
        let (mine, peers) = std::os::unix::net::UnixStream::pair().unwrap();
        use std::io::Write;
        // 70k of bytes with no newline in sight: past the 64k cap
        (&peers).write_all(&[b'x'; 70_000]).unwrap();
        let mut line = String::new();
        read_request_line(&mine, &mut line, std::time::Duration::from_secs(2)).unwrap();
        assert_eq!(line.len() as u64, MAX_REQUEST_LINE);
    }

    #[test]
    fn a_silent_peer_hits_the_timeout_not_a_wedge() {
        let (mine, _peers) = std::os::unix::net::UnixStream::pair().unwrap();
        let mut line = String::new();
        let started = std::time::Instant::now();
        assert!(read_request_line(&mine, &mut line, std::time::Duration::from_millis(50)).is_err());
        assert!(started.elapsed() < std::time::Duration::from_secs(1));
    }

    #[test]
    fn a_trickling_peer_is_held_to_one_deadline() {
        let (mine, peers) = std::os::unix::net::UnixStream::pair().unwrap();
        let trickle = std::thread::spawn(move || {
            use std::io::Write;
            for _ in 0..20 {
                if (&peers).write_all(b"x").is_err() {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(30));
            }
        });
        let mut line = String::new();
        let started = std::time::Instant::now();
        // each byte lands well inside 100 ms, but the whole line doesn't
        assert!(
            read_request_line(&mine, &mut line, std::time::Duration::from_millis(100)).is_err()
        );
        assert!(started.elapsed() < std::time::Duration::from_millis(400));
        drop(mine);
        trickle.join().unwrap();
    }

    #[test]
    fn a_healthy_line_reads_whole() {
        let (mine, peers) = std::os::unix::net::UnixStream::pair().unwrap();
        use std::io::Write;
        (&peers).write_all(b"{\"Launcher\":\"Toggle\"}\n").unwrap();
        let mut line = String::new();
        read_request_line(&mine, &mut line, std::time::Duration::from_secs(2)).unwrap();
        assert_eq!(parse(&line), Some(Request::Launcher));
    }

    #[test]
    fn the_wire_round_trips_through_the_first_verbs_exact_bytes() {
        // the bytes the first CLI shipped, parsed back honestly
        assert_eq!(parse("{\"Launcher\":\"Toggle\"}"), Some(Request::Launcher));
        assert_eq!(
            parse("{\"Notifications\":\"Dnd\"}"),
            Some(Request::Notifications)
        );
        // the panel verb: open the notifications surface, the expected
        // pair with the DND toggle beside it
        assert_eq!(
            parse("{\"NotificationsPanel\":\"Open\"}"),
            Some(Request::NotificationsPanel)
        );
        // and the new verb carries its URI whole
        let uri = "nostrconnect://pubkey?relay=wss%3A%2F%2Frelay&name=Signet";
        assert_eq!(
            parse(&to_line(&Request::Nostr(uri.into()))),
            Some(Request::Nostr(uri.into()))
        );
    }

    #[test]
    fn the_panel_request_carries_no_offer() {
        // the keybind's road: open, and nothing lands
        assert_eq!(
            parse(&to_line(&Request::NostrPanel)),
            Some(Request::NostrPanel)
        );
        assert_eq!(to_line(&Request::NostrPanel), "{\"NostrPanel\":\"Open\"}");
    }

    #[test]
    fn a_terminal_notification_round_trips_whole() {
        // OSC 777's shape: title and body. The wire is the object
        // payload, and serde's escaping keeps a body of quotes and
        // backslashes (a build log's, say) intact
        let request = Request::Notify {
            title: Some("build".into()),
            body: "say \"hi\" \\ done".into(),
        };
        assert_eq!(parse(&to_line(&request)), Some(request));
        // OSC 9's shape: body only, the shell names the app
        let body_only = Request::Notify {
            title: None,
            body: "done".into(),
        };
        assert_eq!(parse(&to_line(&body_only)), Some(body_only));
        // a body-less object is nothing: the reply says unknown request
        assert_eq!(parse("{\"Notify\":{\"title\":\"x\"}}"), None);
    }

    #[test]
    fn the_settings_verb_toggles_the_panel() {
        // launcher semantics: the same press that opened closes
        assert_eq!(
            parse(&to_line(&Request::Settings(None))),
            Some(Request::Settings(None))
        );
        for page in Page::ALL {
            let request = Request::Settings(Some(page));
            assert_eq!(parse(&to_line(&request)), Some(request));
        }
        assert_eq!(
            to_line(&Request::Settings(Some(Page::Backgrounds))),
            "{\"Settings\":\"wallpapers\"}"
        );
        // a page it does not know opens nothing
        assert_eq!(parse("{\"Settings\":\"backgrounds\"}"), None);
        assert_eq!(
            parse(&to_line(&Request::QuickSettings)),
            Some(Request::QuickSettings)
        );
        assert_eq!(
            to_line(&Request::Settings(None)),
            "{\"Settings\":\"Toggle\"}"
        );
    }

    #[test]
    fn keep_awake_round_trips_and_only_toggles() {
        assert_eq!(to_line(&Request::KeepAwake), "{\"KeepAwake\":\"Toggle\"}");
        assert_eq!(
            parse(&to_line(&Request::KeepAwake)),
            Some(Request::KeepAwake)
        );
        assert_eq!(parse("{\"KeepAwake\":\"Forever\"}"), None);
    }

    #[test]
    fn control_bytes_in_a_uri_serialize_as_json_not_as_line_noise() {
        // a raw newline (legal in argv) used to escape the hand-rolled
        // way as an unescaped control byte, and serde on the server
        // dropped the request as malformed
        let uri = "nostr://ab\ned".to_string();
        let line = to_line(&Request::Nostr(uri.clone()));
        assert!(!line.contains('\n'));
        assert_eq!(parse(&line), Some(Request::Nostr(uri)));
    }

    #[test]
    fn a_garbage_line_is_none_and_the_reply_says_so() {
        assert_eq!(parse("hello"), None);
        assert_eq!(parse("{\"Nostr\": 3}"), None);
        assert_eq!(parse("{\"Bogus\":\"x\"}"), None);
        assert_eq!(reply(false), "{\"Err\":\"unknown request\"}\n");
    }

    #[test]
    fn the_audio_and_brightness_verbs_round_trip() {
        assert_eq!(
            parse(&to_line(&Request::Volume(VolumeCmd::Up))),
            Some(Request::Volume(VolumeCmd::Up))
        );
        assert_eq!(
            to_line(&Request::Volume(VolumeCmd::Down)),
            "{\"Volume\":\"Down\"}"
        );
        assert_eq!(
            parse(&to_line(&Request::Volume(VolumeCmd::Mute))),
            Some(Request::Volume(VolumeCmd::Mute))
        );
        assert_eq!(
            parse(&to_line(&Request::Brightness(BrightnessCmd::Up))),
            Some(Request::Brightness(BrightnessCmd::Up))
        );
        assert_eq!(
            to_line(&Request::Brightness(BrightnessCmd::Down)),
            "{\"Brightness\":\"Down\"}"
        );
        assert_eq!(parse(&to_line(&Request::MicMute)), Some(Request::MicMute));
        assert_eq!(to_line(&Request::MicMute), "{\"Mic\":\"Mute\"}");
        // a verb with a bogus direction is not a request
        assert_eq!(parse("{\"Volume\":\"Sideways\"}"), None);
    }

    #[test]
    fn the_media_verbs_round_trip() {
        for act in MediaAct::ALL {
            let request = Request::Media(act);
            assert_eq!(parse(&to_line(&request)), Some(request));
        }
        assert_eq!(
            to_line(&Request::Media(MediaAct::PlayPause)),
            "{\"Media\":\"PlayPause\"}"
        );
        assert_eq!(parse("{\"Media\":\"Rewind\"}"), None);
    }

    #[test]
    fn only_a_refusal_reads_as_one() {
        assert!(refused(reply(false)));
        assert!(!refused(reply(true)));
        // a reply that never came is not a refusal
        assert!(!refused(""));
    }
}
