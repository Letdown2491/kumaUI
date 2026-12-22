//! The road a terminal-side notification (OSC 9 / OSC 777) takes into
//! the shell's notification center: the MSG socket kuma-shell listens
//! on, one JSON line, fire-and-forget. kuma-term stays dependency-free
//! here: the wire is one object with two strings, and the escaping is
//! the whole protocol (a notification body is attacker-adjacent text:
//! a build log's quotes and backslashes ride this line).
//!
//! Delivery is best-effort by design: no shell running, a wedged
//! listener, a socket removed under us, all degrade to a logged miss,
//! never a blocked pump. `send` only queues: one thread delivers, a
//! few at a time, and a full queue drops what comes next, so a program
//! printing notifications in a loop costs neither the terminal nor
//! the shell.

use std::io::Write;
use std::sync::OnceLock;
use std::sync::mpsc::{SyncSender, TrySendError, sync_channel};
use std::time::Duration;

/// How many notifications may wait, and the pause between two: a
/// burst gets through, a flood is dropped.
const QUEUE: usize = 8;
const SPACING: Duration = Duration::from_millis(250);

/// Queue a notification for the running shell. Never blocks: the
/// caller is the pump, which holds the grid while it reads.
pub fn send(title: Option<&str>, body: &str) {
    let payload = payload(title, body);
    static QUEUE_TX: OnceLock<Option<SyncSender<String>>> = OnceLock::new();
    let sender = QUEUE_TX.get_or_init(|| {
        let (tx, rx) = sync_channel::<String>(QUEUE);
        std::thread::Builder::new()
            .name("term-notify".into())
            .spawn(move || {
                for line in rx {
                    deliver(&line);
                    std::thread::sleep(SPACING);
                }
            })
            .map_err(|err| log::warn!("notify: no thread to send from: {err}"))
            .ok()
            .map(|_| tx)
    });
    match sender.as_ref().map(|tx| tx.try_send(payload)) {
        Some(Ok(())) => {}
        Some(Err(TrySendError::Full(_))) => log::info!("notify: too many at once, dropping one"),
        Some(Err(TrySendError::Disconnected(_))) | None => {
            log::info!("notify: nothing to send with")
        }
    }
}

/// The line the shell's MSG socket reads.
fn payload(title: Option<&str>, body: &str) -> String {
    match title {
        Some(title) => format!(
            "{{\"Notify\":{{\"title\":\"{}\",\"body\":\"{}\"}}}}",
            escape(title),
            escape(body)
        ),
        None => format!("{{\"Notify\":{{\"body\":\"{}\"}}}}", escape(body)),
    }
}

/// The socket attempt, bounded: a wedged or bogus listener on the path
/// costs a second, not the pump.
fn deliver(line: &str) {
    use std::os::unix::net::UnixStream;
    let Some(runtime_dir) = std::env::var_os("XDG_RUNTIME_DIR") else {
        log::info!("notify: no XDG_RUNTIME_DIR, nowhere to send");
        return;
    };
    let path = std::path::PathBuf::from(runtime_dir).join("kuma-shell.sock");
    let Ok(mut stream) = UnixStream::connect(&path) else {
        log::info!("notify: the shell's socket is not listening ({path:?})");
        return;
    };
    let _ = stream.set_write_timeout(Some(Duration::from_secs(1)));
    let _ = stream.set_read_timeout(Some(Duration::from_secs(1)));
    if let Err(err) = stream.write_all(line.as_bytes()).and_then(|()| {
        stream.write_all(b"\n")?;
        // the reply is read only to keep the framing honest; what it
        // says is the shell's business
        let mut reply = [0u8; 64];
        use std::io::Read;
        let _ = stream.read(&mut reply);
        Ok(())
    }) {
        log::warn!("notify: the shell did not take it: {err}");
    }
}

/// JSON string escaping: quotes, backslashes, and the control bytes
/// (a raw newline would tear the line protocol, a raw quote the JSON).
fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                // a control byte nobody can print: dropped, not
                // hex-escaped into noise
            }
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escape_hands_the_rough_text_through() {
        assert_eq!(escape("plain"), "plain");
        assert_eq!(escape("say \"hi\""), "say \\\"hi\\\"");
        assert_eq!(escape("back\\slash"), "back\\\\slash");
        assert_eq!(escape("two\nlines"), "two\\nlines");
        // a control byte cannot tear the line protocol
        assert_eq!(escape("a\u{1}b"), "ab");
    }

    #[test]
    fn the_wire_shape_is_the_shells_parse() {
        use kuma_shell::msg::{Request, parse};
        // the line is the shell's own: its parser reads back what was sent
        let rough = "say \"hi\"\\ on\ntwo lines";
        assert_eq!(
            parse(&payload(Some("Build"), rough)),
            Some(Request::Notify {
                title: Some("Build".into()),
                body: rough.into(),
            })
        );
        assert_eq!(
            parse(&payload(None, "alone")),
            Some(Request::Notify {
                title: None,
                body: "alone".into(),
            })
        );
    }
}
