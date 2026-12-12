//! Album art, and the file loading notification pictures share. A
//! player's art URL is untrusted: a web page can choose it. Files must be regular ones, web images come over https alone
//! with time and size limits, and every decode is bounded and shrunk
//! before it is kept.
//!
//! Nothing is written to disk, since the covers would be a listening
//! history. The covers stay out of the image registry too: its cap
//! counts entries, and is sized for icons.

use std::collections::VecDeque;
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

use gpui::RenderImage;

/// Twice the size the panel paints, for hidpi screens.
const SIZE: u32 = 208;
const KEEP: usize = 8;
const FETCH_SECS: u32 = 10;
const MAX_BYTES: usize = 5_000_000;

static RECENT: Mutex<VecDeque<(String, Arc<RenderImage>)>> = Mutex::new(VecDeque::new());

/// The image at `url`, from the last few or loaded now. Blocking: call
/// it from a background task. A failure is not kept, so the next open
/// tries again.
pub fn load(url: &str) -> Option<Arc<RenderImage>> {
    let recent = || RECENT.lock().expect("album art poisoned");
    {
        let mut recent = recent();
        if let Some(at) = recent.iter().position(|(kept, _)| kept == url) {
            let hit = recent.remove(at)?;
            let image = hit.1.clone();
            recent.push_back(hit);
            return Some(image);
        }
    }
    let image = Arc::new(match source(url)? {
        Source::File(path) => load_file(&path, SIZE)?,
        Source::Web => kuma_platform::imaging::decode_bytes_fit(&fetch(url)?, SIZE, SIZE)?,
    });
    let mut recent = recent();
    recent.push_back((url.to_string(), image.clone()));
    while recent.len() > KEEP {
        recent.pop_front();
    }
    Some(image)
}

/// Whether a file is safe to read: a fifo or a device would block the
/// read, or never end it.
pub fn is_readable(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|meta| meta.is_file() && meta.len() <= MAX_BYTES as u64)
}

/// The image in a file, shrunk to fit `size`. Blocking, and not kept.
pub fn load_file(path: &Path, size: u32) -> Option<RenderImage> {
    if !is_readable(path) {
        return None;
    }
    kuma_platform::imaging::decode_bytes_fit(&std::fs::read(path).ok()?, size, size)
}

/// The path in a `file://` URL.
pub fn file_path(url: &str) -> Option<PathBuf> {
    match source(url)? {
        Source::File(path) => Some(path),
        Source::Web => None,
    }
}

#[derive(Debug, PartialEq)]
enum Source {
    File(PathBuf),
    Web,
}

/// Where a URL points. Anything else (http, data, a bare path) has no
/// art.
fn source(url: &str) -> Option<Source> {
    if url.starts_with("https://") {
        return Some(Source::Web);
    }
    let rest = url.strip_prefix("file://")?;
    let path = rest.strip_prefix("localhost").unwrap_or(rest);
    path.starts_with('/').then(|| Source::File(decoded(path)))
}

fn decoded(path: &str) -> PathBuf {
    let bytes = path.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        let escape = (bytes[at] == b'%')
            .then(|| bytes.get(at + 1..at + 3))
            .flatten()
            .filter(|hex| hex.iter().all(u8::is_ascii_hexdigit))
            .and_then(|hex| std::str::from_utf8(hex).ok())
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        out.push(escape.unwrap_or(bytes[at]));
        at += if escape.is_some() { 3 } else { 1 };
    }
    std::ffi::OsString::from_vec(out).into()
}

fn fetch(url: &str) -> Option<Vec<u8>> {
    let output =
        kuma_platform::process::bounded_output(fetch_command(url), FETCH_SECS, MAX_BYTES).ok()?;
    output.status.success().then_some(output.stdout)
}

fn fetch_command(url: &str) -> Command {
    let mut command = Command::new("timeout");
    command
        .arg(FETCH_SECS.to_string())
        // -q first, or curl reads the user's config
        .args(["curl", "-q", "-fsSL", "--globoff"])
        // "=": a bare name adds to curl's defaults instead of
        // replacing them
        .args(["--proto", "=https", "--proto-redir", "=https"])
        .args(["--max-redirs", "3"])
        .args(["--max-filesize", &MAX_BYTES.to_string()])
        .arg("--")
        .arg(url);
    command
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str) -> Option<Source> {
        Some(Source::File(path.into()))
    }

    #[test]
    fn only_https_and_local_files_are_sources() {
        assert_eq!(source("https://example.com/a.jpg"), Some(Source::Web));
        assert_eq!(source("file:///tmp/a.png"), file("/tmp/a.png"));
        assert_eq!(source("file://localhost/tmp/a.png"), file("/tmp/a.png"));
        for url in [
            "",
            "http://example.com/a.jpg",
            "ftp://example.com/a.jpg",
            "data:image/png;base64,AAAA",
            "/tmp/a.png",
            "file://elsewhere/tmp/a.png",
            "file://tmp",
            "--output=/tmp/x",
        ] {
            assert_eq!(source(url), None, "{url}");
        }
    }

    #[test]
    fn file_paths_decode_their_escapes_and_nothing_else() {
        assert_eq!(source("file:///a%20b/%C3%A9.png"), file("/a b/é.png"));
        assert_eq!(source("file:///100%/a%2"), file("/100%/a%2"));
        assert_eq!(source("file:///a%+1%zz"), file("/a%+1%zz"));
    }

    #[test]
    fn the_fetch_is_https_alone_redirects_included() {
        let command = fetch_command("https://example.com/a.jpg");
        let args: Vec<_> = command
            .get_args()
            .map(|arg| arg.to_str().unwrap())
            .collect();
        assert!(args.windows(2).any(|pair| pair == ["--proto", "=https"]));
        assert!(
            args.windows(2)
                .any(|pair| pair == ["--proto-redir", "=https"])
        );
        // curl honors -q only as its first argument
        assert!(args.windows(2).any(|pair| pair == ["curl", "-q"]));
        assert_eq!(args[args.len() - 2..], ["--", "https://example.com/a.jpg"]);
    }

    #[test]
    fn a_file_that_is_not_a_small_regular_one_is_no_art() {
        assert!(load("file:///dev/zero").is_none());
        assert!(load("file:///tmp").is_none());
        assert!(load("file:///nonexistent.png").is_none());
    }
}
