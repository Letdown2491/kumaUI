//! Whether this session was locked when the shell last stopped. The
//! compositor keeps a session lock through a crash, but cannot say so to
//! the shell that starts next: without this, nothing would ask for a
//! password, and the session could not be unlocked.

use std::io::ErrorKind;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

const NAME: &str = "kuma-shell.locked";

/// Call before locking: a crash in between only locks again.
pub fn write() {
    let Some(path) = path() else {
        log::error!("no XDG_RUNTIME_DIR: a restart while locked will not lock again");
        return;
    };
    if let Err(err) = write_to(&path, compositor().as_deref()) {
        log::error!("recording the lock at {path:?} failed: {err}");
    }
}

/// Call after unlocking.
pub fn clear() {
    if let Some(path) = path() {
        clear_at(&path);
    }
}

/// Whether the last shell stopped while this session was locked. Forgets a
/// record from another session.
pub fn left_locked() -> bool {
    let Some(path) = path() else {
        return false;
    };
    let locked = match std::fs::read_to_string(&path) {
        Ok(record) => is_this_session(&record, compositor().as_deref()),
        Err(err) if err.kind() == ErrorKind::NotFound => return false,
        Err(err) => {
            log::error!("reading {path:?} failed, so locking: {err}");
            true
        }
    };
    if !locked {
        clear_at(&path);
    }
    locked
}

fn path() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?).join(NAME))
}

/// What tells this compositor from an earlier one: its socket, which can
/// reuse the name but not the time it was made.
fn compositor() -> Option<String> {
    let dir = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?);
    // join keeps an absolute WAYLAND_DISPLAY as it is
    let socket = std::fs::metadata(dir.join(std::env::var_os("WAYLAND_DISPLAY")?)).ok()?;
    Some(format!(
        "{}:{}.{}",
        socket.ino(),
        socket.mtime(),
        socket.mtime_nsec()
    ))
}

/// Only a record that names another compositor is not this session's. When
/// in doubt, lock: that costs a password.
fn is_this_session(record: &str, compositor: Option<&str>) -> bool {
    let record = record.trim();
    record.is_empty() || compositor.is_none_or(|compositor| compositor == record)
}

fn write_to(path: &Path, compositor: Option<&str>) -> std::io::Result<()> {
    use std::io::Write;
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(compositor.unwrap_or_default().as_bytes())
}

fn clear_at(path: &Path) {
    if let Err(err) = std::fs::remove_file(path)
        && err.kind() != ErrorKind::NotFound
    {
        log::error!("removing {path:?} failed: {err}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_another_compositors_record_is_ignored() {
        assert!(is_this_session("12:34.5\n", Some("12:34.5")));
        assert!(!is_this_session("12:34.5", Some("12:99.5")));
        // cut short, or nothing to compare it with
        assert!(is_this_session("", Some("12:34.5")));
        assert!(is_this_session("12:34.5", None));
    }

    #[test]
    fn a_record_is_private_and_goes_away() {
        use std::os::unix::fs::PermissionsExt;
        let path = std::env::temp_dir().join(format!("kuma-lock-record-{}", std::process::id()));
        write_to(&path, Some("12:34.5")).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "12:34.5");
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        clear_at(&path);
        assert!(!path.exists());
        // one that is already gone is fine
        clear_at(&path);
    }
}
