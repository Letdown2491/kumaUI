//! `file://` links a program marked with OSC 8, such as `ls --hyperlink`
//! or a compiler's diagnostics (#202). A folder opens in Koguma and a
//! file in its default app. A link is text any program can print, so
//! only a folder or a plain file on this computer opens: never one
//! that would run something.

use std::path::{Path, PathBuf};
use std::process::Command;

/// Where a link leads, once it is allowed.
#[derive(Debug, PartialEq, Eq)]
pub enum Target {
    Folder(PathBuf),
    File(PathBuf),
}

/// Why a link does not open.
#[derive(Debug, PartialEq, Eq)]
pub enum Refused {
    /// Not a `file://` link this parser can read.
    NotAFileLink,
    /// It names a file on another computer, such as over ssh.
    OtherHost(String),
    /// Nothing is there.
    Missing,
    /// Opening it could run something: a desktop entry, an executable,
    /// or something that is neither a folder nor a plain file.
    Unsafe,
}

/// Decide whether a `file://` link opens. `local` says whether a host
/// names this computer.
pub fn resolve(uri: &str, local: impl Fn(Option<&str>) -> bool) -> Result<Target, Refused> {
    let (host, path) = term_tap::parse_file_uri(uri).ok_or(Refused::NotAFileLink)?;
    if !local(host.as_deref()) {
        return Err(Refused::OtherHost(host.unwrap_or_default()));
    }
    // through any symlink: what opens is what it points at
    let path = std::fs::canonicalize(&path).map_err(|_| Refused::Missing)?;
    let meta = std::fs::metadata(&path).map_err(|_| Refused::Missing)?;
    if meta.is_dir() {
        return Ok(Target::Folder(path));
    }
    if !meta.is_file() || runs_something(&path, &meta) {
        return Err(Refused::Unsafe);
    }
    Ok(Target::File(path))
}

/// Whether the default app could run this file instead of showing it.
fn runs_something(path: &Path, meta: &std::fs::Metadata) -> bool {
    use std::io::Read;
    use std::os::unix::fs::PermissionsExt;
    if meta.permissions().mode() & 0o111 != 0 {
        return true;
    }
    let desktop = path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("desktop"));
    if desktop {
        return true;
    }
    // a desktop entry under another name: the opener may sniff it
    let mut head = [0u8; 64];
    let read = std::fs::File::open(path)
        .and_then(|mut file| file.read(&mut head))
        .unwrap_or(0);
    String::from_utf8_lossy(&head[..read])
        .trim_start()
        .starts_with("[Desktop Entry]")
}

/// Open an allowed target: a folder in Koguma, a file with the desktop's
/// default app. The child is reaped from a throwaway thread.
pub fn open(target: &Target) {
    let (program, path) = match target {
        Target::Folder(path) => ("kuma-files", path),
        Target::File(path) => ("xdg-open", path),
    };
    match Command::new(program).arg(path).spawn() {
        Ok(mut child) => {
            std::thread::spawn(move || {
                let _ = child.wait();
            });
        }
        Err(err) => log::warn!(
            "kuma-term: cannot start {program} for {}: {err}",
            path.display()
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn local(host: Option<&str>) -> bool {
        matches!(host, None | Some("here"))
    }

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("kuma-term-links-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn link(path: &Path) -> String {
        format!("file://{}", path.display()).replace(' ', "%20")
    }

    #[test]
    fn a_folder_and_a_plain_file_open() {
        let dir = scratch("open");
        let file = dir.join("notes with space.txt");
        std::fs::write(&file, "hello").unwrap();
        assert_eq!(
            resolve(&link(&dir), local),
            Ok(Target::Folder(dir.canonicalize().unwrap()))
        );
        assert_eq!(
            resolve(&link(&file), local),
            Ok(Target::File(file.canonicalize().unwrap()))
        );
        // this computer's own name works too
        let named = format!("file://here{}", file.display()).replace(' ', "%20");
        assert!(resolve(&named, local).is_ok());
    }

    #[test]
    fn another_computers_file_is_refused() {
        let dir = scratch("host");
        let uri = format!("file://build-server{}", dir.display());
        assert_eq!(
            resolve(&uri, local),
            Err(Refused::OtherHost("build-server".into()))
        );
    }

    #[test]
    fn a_missing_path_or_another_scheme_does_nothing() {
        let dir = scratch("missing");
        assert_eq!(
            resolve(&link(&dir.join("gone")), local),
            Err(Refused::Missing)
        );
        assert_eq!(
            resolve("https://example.com", local),
            Err(Refused::NotAFileLink)
        );
        assert_eq!(resolve("file:relative", local), Err(Refused::NotAFileLink));
    }

    #[test]
    fn what_could_run_something_is_refused() {
        let dir = scratch("unsafe");
        let entry = dir.join("app.desktop");
        std::fs::write(&entry, "[Desktop Entry]\nExec=true\n").unwrap();
        assert_eq!(resolve(&link(&entry), local), Err(Refused::Unsafe));
        // the same entry under an innocent name
        let disguised = dir.join("readme.txt");
        std::fs::write(&disguised, "  [Desktop Entry]\nExec=true\n").unwrap();
        assert_eq!(resolve(&link(&disguised), local), Err(Refused::Unsafe));
        let script = dir.join("run.sh");
        std::fs::write(&script, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(resolve(&link(&script), local), Err(Refused::Unsafe));
        // a link to it is judged by what it points at
        let alias = dir.join("alias.txt");
        std::os::unix::fs::symlink(&entry, &alias).unwrap();
        assert_eq!(resolve(&link(&alias), local), Err(Refused::Unsafe));
    }
}
