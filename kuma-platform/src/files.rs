//! Files that must never tear. State and config records land through
//! a temp sibling and one rename: a crash or power loss mid-write
//! tears the temp file, never the record.

use std::io;
use std::path::Path;

/// Write `bytes` to `path` atomically: the bytes go to a `.tmp`
/// sibling that one rename moves into place. A torn `config.toml`
/// loads as defaults, and the next save would seal the loss, so the
/// record is replaced whole or not at all; a failed rename removes
/// the temp file instead of littering.
///
/// Two promises on top of the rename: the bytes are fsynced first
/// (ext4's delayed allocation otherwise lets a power cut land the
/// rename on a record that never made it to disk), and the record
/// lands 0600 (these files carry where you are and what you browse;
/// there is no reader that needs group or other). The rename keeps
/// the temp file's permissions, so the mode is set on the temp before
/// the move.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::io::Write as _;
    use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
    // a file a dotfiles manager keeps as a link is written where the
    // link points, keeping that file's mode: renaming over the link
    // would turn it into a plain file and part it from the user's repo
    let (path, mode) = match link_target(path) {
        Some(target) => {
            let mode =
                std::fs::metadata(&target).map_or(0o600, |meta| meta.permissions().mode() & 0o7777);
            (target, mode)
        }
        None => (path.to_path_buf(), 0o600),
    };
    let mut tmp = path.as_os_str().to_os_string();
    tmp.push(".tmp");
    let tmp = std::path::PathBuf::from(tmp);
    // any failure cleans the temp: an ENOSPC mid-write must not
    // leave the `.tmp` litter beside the record forever
    let outcome = (|| -> io::Result<()> {
        // a leftover temp from a crash goes; create_new then never
        // writes through a link someone left at the temp's name
        let _ = std::fs::remove_file(&tmp);
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        file.set_permissions(std::fs::Permissions::from_mode(mode))?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&tmp, &path)
    })();
    if outcome.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    outcome
}

/// Where a symlink at `path` finally points, links followed (relative
/// ones from the link's folder). None when `path` is not a link.
fn link_target(path: &Path) -> Option<std::path::PathBuf> {
    let mut current = path.to_path_buf();
    // a loop of links ends here, as the kernel's own limit does
    for _ in 0..40 {
        if !std::fs::symlink_metadata(&current)
            .ok()?
            .file_type()
            .is_symlink()
        {
            return (current != path).then_some(current);
        }
        let next = std::fs::read_link(&current).ok()?;
        current = match current.parent() {
            Some(dir) => dir.join(next),
            None => next,
        };
    }
    None
}

/// Percent-decode a URI's path or component to raw bytes: `%XX` hex
/// escapes grow to bytes, an unterminated or non-hex escape stays
/// literal. `plus_as_space` is the form-encoding quirk: query
/// components spell a space `+`; filesystem paths do not, and a
/// literal `+` in a directory name must survive.
/// Open a file to read, but only a regular one (links followed): opening
/// a FIFO with no writer blocks forever, and a device file reads without
/// end, so previews, thumbnails and searches must never wait on either.
/// The file is opened non-blocking and checked again once open, so one
/// swapped in after the first check still can't hang. Returns the file
/// and its size.
pub fn open_regular(path: &Path) -> io::Result<(std::fs::File, u64)> {
    use std::os::unix::fs::OpenOptionsExt;
    let not_regular = || io::Error::other(format!("{} is not a regular file", path.display()));
    if !std::fs::metadata(path)?.is_file() {
        return Err(not_regular());
    }
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(not_regular());
    }
    Ok((file, meta.len()))
}

/// A regular file's bytes, refused past `cap` (by its real size, not a
/// link's).
pub fn read_regular(path: &Path, cap: u64) -> io::Result<Vec<u8>> {
    use std::io::Read;
    let (file, len) = open_regular(path)?;
    if len > cap {
        return Err(io::Error::other(format!(
            "{} is larger than {cap} bytes",
            path.display()
        )));
    }
    let mut bytes = Vec::with_capacity(len as usize);
    file.take(cap).read_to_end(&mut bytes)?;
    Ok(bytes)
}

pub fn percent_decode_bytes(text: &str, plus_as_space: bool) -> Vec<u8> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'%' if index + 2 < bytes.len() => {
                // hex digits only: from_str_radix would also take a
                // leading sign, and "%+1" is literal text, not byte 1
                let hex = &bytes[index + 1..index + 3];
                match ((hex[0] as char).to_digit(16), (hex[1] as char).to_digit(16)) {
                    (Some(high), Some(low)) => {
                        out.push(high as u8 * 16 + low as u8);
                        index += 3;
                    }
                    _ => {
                        out.push(bytes[index]);
                        index += 1;
                    }
                }
            }
            b'+' if plus_as_space => {
                out.push(b' ');
                index += 1;
            }
            byte => {
                out.push(byte);
                index += 1;
            }
        }
    }
    out
}

/// Percent-decode a URI's path or component: the bytes core above,
/// lossy UTF-8 (undecodable bytes become replacement characters).
pub fn percent_decode(text: &str, plus_as_space: bool) -> String {
    String::from_utf8_lossy(&percent_decode_bytes(text, plus_as_space)).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_linked_file_is_written_where_it_points() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("kuma-atomic-link-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("dotfiles")).unwrap();
        let real = dir.join("dotfiles/config.toml");
        std::fs::write(&real, "old").unwrap();
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o644)).unwrap();
        let link = dir.join("config.toml");
        std::os::unix::fs::symlink("dotfiles/config.toml", &link).unwrap();
        write_atomic(&link, b"new").unwrap();
        assert!(
            std::fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(std::fs::read_to_string(&real).unwrap(), "new");
        assert_eq!(
            std::fs::metadata(&real).unwrap().permissions().mode() & 0o777,
            0o644
        );
        // a plain file stays owner-only
        let plain = dir.join("state");
        write_atomic(&plain, b"x").unwrap();
        assert_eq!(
            std::fs::metadata(&plain).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn percent_decode_grows_escapes_and_keeps_broken_ones() {
        assert_eq!(percent_decode("My%20Wallpapers", false), "My Wallpapers");
        assert_eq!(percent_decode("%2F%2B", false), "/+");
        // a truncated escape and a non-hex one stay literal
        assert_eq!(percent_decode("truncated%2", false), "truncated%2");
        assert_eq!(percent_decode("odd%zz", false), "odd%zz");
        // the form quirk is opt-in: a literal + in a path survives
        assert_eq!(percent_decode("a+b", false), "a+b");
        assert_eq!(percent_decode("a+b", true), "a b");
        // a sign is not a hex digit: "%+1" is literal, not byte 1
        assert_eq!(percent_decode("%2B%20x%+1", false), "+ x%+1");
    }

    #[test]
    fn a_failed_write_never_tears_the_record() {
        let dir = std::env::temp_dir().join(format!("kuma-write-atomic-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("record.toml");
        std::fs::write(&path, "original = true\n").unwrap();

        write_atomic(&path, b"replaced = true\n").expect("the write lands");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "replaced = true\n");
        assert!(
            !dir.join("record.toml.tmp").exists(),
            "the temp sibling is gone after the rename"
        );

        // a write into a directory that vanished fails and leaves the
        // old record alone (and no temp litter)
        let ghost = dir.join("gone").join("record.toml");
        assert!(write_atomic(&ghost, b"x").is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "replaced = true\n");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_record_lands_0600() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!("kuma-write-mode-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("record.toml");

        write_atomic(&path, b"private = true\n").expect("the write lands");
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);

        // a pre-existing wider record tightens too: the rename
        // replaces the file, so the old mode does not survive it
        std::fs::write(&path, "loose = true\n").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        write_atomic(&path, b"tightened = true\n").expect("the rewrite lands");
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
