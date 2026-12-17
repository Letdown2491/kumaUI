//! The niri IPC envelope. ADR-0003 chose a hand-rolled client over a
//! crate: one request line, one reply line, niri's Ok envelope
//! unwrapped. kuma-shell's adapter is the original; this is the
//! envelope both it and the monitor share. Events, actions, and
//! response types stay in the apps: the platform carries no session
//! policy.

use std::{
    io::{BufRead, BufReader, Write},
    os::unix::net::UnixStream,
    path::PathBuf,
    time::Duration,
};

use anyhow::{Context as _, Result, bail};
use serde::Deserialize;
use serde_json::Value;

/// The socket's path: NIRI_SOCKET when the session set it, else the
/// well-known socket in XDG_RUNTIME_DIR.
pub fn socket_path() -> Result<PathBuf> {
    if let Ok(path) = std::env::var("NIRI_SOCKET") {
        return Ok(PathBuf::from(path));
    }
    let runtime_dir = crate::xdg::runtime_dir().context("XDG_RUNTIME_DIR is not set")?;
    live_socket(&runtime_dir, "niri.").context("no niri IPC socket found in XDG_RUNTIME_DIR")
}

/// The socket in `dir` named `<prefix>*.sock` that answers a connect:
/// a crashed compositor's socket stays behind and refuses, and
/// read_dir's order would otherwise pick it as often as the live one.
/// The newest wins when more than one answers.
pub fn live_socket(dir: &std::path::Path, prefix: &str) -> Option<PathBuf> {
    let mut found: Vec<(std::time::SystemTime, PathBuf)> = std::fs::read_dir(dir)
        .ok()?
        .filter_map(|entry| entry.ok())
        .filter(|entry| {
            entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.starts_with(prefix) && name.ends_with(".sock"))
        })
        .map(|entry| {
            let made = entry
                .metadata()
                .and_then(|meta| meta.modified())
                .unwrap_or(std::time::UNIX_EPOCH);
            (made, entry.path())
        })
        .collect();
    found.sort_by_key(|a| std::cmp::Reverse(a.0));
    found
        .into_iter()
        .map(|(_, path)| path)
        .find(|path| std::os::unix::net::UnixStream::connect(path).is_ok())
}

/// Send one request line and return niri's Ok payload. The error path
/// keeps niri's own answer text, which is what makes IPC failures
/// diagnosable in the journal. Even without an explicit timeout the
/// exchange is bounded: a generous default read/write timeout keeps a
/// stuck socket from stalling the caller forever, and the reply line
/// is capped (a broken peer must not balloon the buffer).
pub fn request(request: &Value) -> Result<Value> {
    exchange(request, None)
}

/// The same exchange under a read/write timeout: a caller on a
/// polling beat keeps a stuck socket from stalling its loop.
pub fn request_with_timeout(request: &Value, timeout: Duration) -> Result<Value> {
    exchange(request, Some(timeout))
}

/// The plain path's timeout: generous, because some callers run on
/// cold caches and slow disks (the greeter is pre-login), but not
/// forever.
const PLAIN_TIMEOUT: Duration = Duration::from_secs(10);

/// The reply cap, greetd-client style: one niri reply line (a session
/// dump is the big case) sits comfortably under a megabyte.
const MAX_REPLY: u64 = 1024 * 1024;

fn exchange(request: &Value, timeout: Option<Duration>) -> Result<Value> {
    let mut reader = send(request, timeout.unwrap_or(PLAIN_TIMEOUT))?;
    let reply = read_capped_reply(&mut reader)?;
    unwrap_envelope(&reply)
}

/// Send a request that makes niri quit. It can close the connection
/// before it answers, so once the request is sent, that is success.
pub fn request_quit(request: &Value) -> Result<()> {
    quit_reply(send(request, PLAIN_TIMEOUT)?)
}

fn quit_reply<R: BufRead>(reader: R) -> Result<()> {
    match read_capped_reply(reader) {
        Ok(reply) if reply.is_empty() => Ok(()),
        Ok(reply) => unwrap_envelope(&reply).map(drop),
        Err(err) if closed(&err) => Ok(()),
        Err(err) => Err(err),
    }
}

/// Whether reading failed because the other side closed the connection.
pub fn closed(err: &anyhow::Error) -> bool {
    use std::io::ErrorKind::{ConnectionReset, UnexpectedEof};
    err.downcast_ref::<std::io::Error>()
        .is_some_and(|err| matches!(err.kind(), ConnectionReset | UnexpectedEof))
}

/// Connect and send one request line. The reply is left to read.
fn send(request: &Value, timeout: Duration) -> Result<BufReader<UnixStream>> {
    let path = socket_path()?;
    let stream = UnixStream::connect(&path).context("failed to connect to niri IPC socket")?;
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;

    let mut writer = &stream;
    writer.write_all(request.to_string().as_bytes())?;
    writer.write_all(b"\n")?;

    Ok(BufReader::new(stream))
}

/// One reply line, capped: `take` bounds the read at cap+1, so an
/// over-long line comes back without a newline and the length check
/// turns it into an error instead of a ballooned buffer.
fn read_capped_reply<R: std::io::BufRead>(reader: R) -> Result<String> {
    let mut reply = String::new();
    if reader.take(MAX_REPLY + 1).read_line(&mut reply)? > MAX_REPLY as usize {
        bail!("niri reply exceeds the {}-byte cap", MAX_REPLY);
    }
    Ok(reply)
}

/// One reply line in, niri's Ok payload out. The `{"Err": ...}`
/// envelope (or anything that is not Ok) fails with niri's own text.
fn unwrap_envelope(reply: &str) -> Result<Value> {
    if !reply.starts_with("{\"Ok\"") {
        bail!("niri request failed: {reply}");
    }
    let envelope: Value = serde_json::from_str(reply.trim())
        .with_context(|| format!("niri reply not JSON: {reply}"))?;
    Ok(envelope["Ok"].clone())
}

/// One niri window, the fields the family's own-window checks need.
/// `is_floating` stays an Option twice over: a niri older than the
/// field parses as None, and None means unknown, which every caller
/// reads as not tiled (the bar stays).
#[derive(Debug, Deserialize)]
pub struct OwnWindow {
    #[serde(default)]
    pub pid: Option<u32>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub is_floating: Option<bool>,
}

/// The niri windows this process owns: niri tags every window with
/// the pid that opened its Wayland connection, and an app's windows
/// are exactly the ones carrying its own. Err when there is no niri
/// to ask (any other desktop): callers treat that as unknown and
/// leave their bars alone.
pub fn own_windows() -> Result<Vec<OwnWindow>> {
    let payload = request_with_timeout(&serde_json::json!("Windows"), Duration::from_secs(2))?;
    own_from_payload(&payload)
}

fn own_from_payload(payload: &Value) -> Result<Vec<OwnWindow>> {
    let windows: Vec<OwnWindow> = serde_json::from_value(payload["Windows"].clone())
        .context("niri's Windows reply did not parse")?;
    let pid = std::process::id();
    Ok(windows
        .into_iter()
        .filter(|window| window.pid == Some(pid))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_ok_envelope_unwraps_to_its_payload() {
        let reply = r#"{"Ok":{"Windows":[{"id":2,"pid":2298}]}}"#;
        let payload = unwrap_envelope(reply).unwrap();
        assert_eq!(payload, json!({"Windows": [{"id": 2, "pid": 2298}]}));
    }

    #[test]
    fn the_err_envelope_fails_with_niris_own_text() {
        let err = unwrap_envelope(r#"{"Err":"some mistake"}"#).unwrap_err();
        assert!(err.to_string().contains("some mistake"), "{err:#}");
        assert!(unwrap_envelope("not json at all").is_err());
        assert!(unwrap_envelope("").is_err());
    }

    #[test]
    fn quitting_may_close_the_connection_but_not_refuse() {
        let reply = |text: &str| quit_reply(std::io::Cursor::new(text.as_bytes().to_vec()));
        reply("").expect("closed before it answered");
        reply("{\"Ok\":\"Handled\"}\n").expect("answered, then quit");
        let err = reply("{\"Err\":\"no\"}\n").unwrap_err();
        assert!(err.to_string().contains("no"), "{err:#}");
    }

    #[test]
    fn quitting_with_the_request_unread_still_counts_but_silence_does_not() {
        use std::io::Write as _;
        // closing with unread data resets the connection
        let (mut ours, theirs) = UnixStream::pair().unwrap();
        ours.write_all(b"request\n").unwrap();
        drop(theirs);
        quit_reply(BufReader::new(ours)).expect("the connection was reset");

        let (ours, _theirs) = UnixStream::pair().unwrap();
        ours.set_read_timeout(Some(Duration::from_millis(20)))
            .unwrap();
        assert!(
            quit_reply(BufReader::new(ours)).is_err(),
            "still open, with no answer"
        );
    }

    #[test]
    fn a_reply_over_the_cap_is_an_error_not_a_balloon() {
        // a normal line passes whole
        let ok = read_capped_reply(&mut std::io::Cursor::new(b"{\"Ok\":null}\n".as_slice()))
            .expect("a small reply reads");
        assert_eq!(ok, "{\"Ok\":null}\n");

        // a line over the cap fails rather than filling memory
        let huge = "x".repeat((MAX_REPLY + 4096) as usize);
        let bytes = format!("{huge}\n").into_bytes();
        let err = read_capped_reply(&mut std::io::Cursor::new(bytes.as_slice()))
            .expect_err("an over-cap reply fails");
        assert!(err.to_string().contains("cap"), "{err:#}");

        // a truncated peer (cap+1 bytes, no newline) fails the same way
        let truncated: Vec<u8> = vec![b'y'; (MAX_REPLY + 1) as usize];
        assert!(read_capped_reply(&mut std::io::Cursor::new(truncated.as_slice())).is_err());
    }

    #[test]
    fn own_windows_keeps_this_pids_windows_only() {
        let mine = std::process::id();
        let payload = serde_json::json!({"Windows": [
            {"id": 1, "pid": mine, "title": "Higuma", "is_floating": false},
            {"id": 2, "pid": 2298, "title": "other", "is_floating": true},
            {"id": 3, "pid": mine, "title": "Koguma", "is_floating": true},
        ]});
        let own = own_from_payload(&payload).unwrap();
        assert_eq!(own.len(), 2, "only this process's windows");
        assert!(own.iter().all(|w| w.pid == Some(mine)));
    }

    #[test]
    fn own_windows_reads_a_reply_without_the_floating_field() {
        // an older niri: the field is absent, the parse holds, and the
        // unknown reads as not tiled
        let payload = serde_json::json!({"Windows": [
            {"id": 2, "pid": std::process::id(), "title": "kuma-term"},
        ]});
        let own = own_from_payload(&payload).unwrap();
        assert_eq!(own.len(), 1);
        assert_eq!(own[0].is_floating, None);
    }
}
