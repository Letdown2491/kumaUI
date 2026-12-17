//! Desktop-entry scanning: the [Desktop Entry] parser, the Exec
//! tokenizer, the applications directory walk, and the wayland-sessions
//! variant. The copies this folds: the shell's launcher, kuma-files'
//! open-with scan, and the greeter's session list, which between them
//! had three INI walkers and two Exec tokenizers with different quote
//! handling.
//!
//! The parse is the spec's: only the `[Desktop Entry]` section speaks,
//! a section header ends it, NoDisplay and Hidden hide, and OnlyShowIn
//! versus NotShowIn follows glib's get_show_in (per stacked value,
//! OnlyShowIn consulted first, the tail hides whatever carries
//! OnlyShowIn when nothing matched).
//!
//! What stays at the callers: the dedupe and sort policies (the shell
//! keeps its most-used entry per name, kuma-files its first per label),
//! the usage bookkeeping, and the launch paths.

use std::path::{Path, PathBuf};

/// One parsed desktop entry. `name` may be empty (kuma-files falls
/// back to the exec, the shell to "Unnamed"); `exec` is the raw Exec
/// line, field codes still in place (the tokenizer is `exec_argv`, the
/// shell's sh -c path strips codes its own way).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Entry {
    pub name: String,
    pub generic: String,
    /// Keywords, semicolon separated as the file carries them.
    pub keywords: String,
    pub exec: String,
    pub icon: String,
    pub terminal: bool,
    pub comment: Option<String>,
    /// MimeType, semicolon separated, empties dropped.
    pub mimes: Vec<String>,
    /// StartupWMClass: what the app's windows call themselves when it
    /// is not the file's name.
    pub wm_class: String,
    /// The app's own shortcuts, in the order its Actions key lists.
    pub actions: Vec<Action>,
    /// The Type key said Application. The scan filters on this; a
    /// Link or Directory entry parses but does not scan.
    pub application: bool,
}

/// One `[Desktop Action ...]` section: a shortcut like "New Window".
/// `exec` is raw, as the entry's is.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Action {
    pub name: String,
    pub exec: String,
}

/// A file's desktop ID: its name without `.desktop`. It stays the same
/// when an app moves between directories.
pub fn desktop_id(path: &Path) -> String {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    name.strip_suffix(".desktop").unwrap_or(&name).to_string()
}

/// One scanned file: where it came from (the launcher records usage
/// against it, kuma-files derives the app id from the file name) and
/// the parsed entry.
#[derive(Clone, Debug, PartialEq)]
pub struct ScannedEntry {
    pub path: PathBuf,
    pub entry: Entry,
}

/// Semicolon-separated list value per the Desktop Entry spec: the
/// trailing semicolon is part of the syntax, so empty segments drop out.
fn show_in_list(value: &str) -> Vec<String> {
    value
        .trim()
        .split(';')
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .collect()
}

/// glib's g_desktop_app_info_get_show_in, hand-rolled: walk the stacked
/// desktop values in order, OnlyShowIn consulted before NotShowIn per
/// value, and the tail hides whatever carries OnlyShowIn when nothing
/// matched (an unset or empty desktop hides every gated entry). Plain
/// case-sensitive equality, like the reference reader and the menu
/// spec's registry ("these are case-sensitive").
pub fn shows_in(only: Option<&[String]>, not: Option<&[String]>, desktop: Option<&str>) -> bool {
    let Some(desktop) = desktop else {
        return only.is_none();
    };
    for env in desktop.split(':').filter(|env| !env.is_empty()) {
        if let Some(only) = only
            && only.iter().any(|name| name.as_str() == env)
        {
            return true;
        }
        if let Some(not) = not
            && not.iter().any(|name| name.as_str() == env)
        {
            return false;
        }
    }
    only.is_none()
}

/// Parse one desktop file's `[Desktop Entry]` section. Hidden,
/// NoDisplay, and not-showing entries read as None (the caller asked
/// for a visible entry); a missing Exec is None. The `desktop` name is
/// the caller's XDG_CURRENT_DESKTOP (None when unset), so the parse is
/// testable without env mutation.
/// Walk `text`'s `[Desktop Entry]` section: every `Key=Value` line
/// inside it hands its trimmed key and value to `visit`. Section
/// headers start or end the section (later sections must not
/// overwrite the main keys), lines outside it and lines without `=`
/// are skipped, not fatal. The one INI walker under parse_entry and
/// parse_session.
fn for_each_entry_line(text: &str, visit: impl FnMut(&str, &str)) {
    for_each_section_line(text, "[Desktop Entry]", visit);
}

/// The same walk over any one section, named by its whole header.
fn for_each_section_line(text: &str, header: &str, mut visit: impl FnMut(&str, &str)) {
    let mut in_entry = false;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') && line.ends_with(']') {
            in_entry = line == header;
            continue;
        }
        if !in_entry {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        visit(key.trim(), value.trim());
    }
}

pub fn parse_entry(text: &str, desktop: Option<&str>) -> Option<Entry> {
    let mut entry = Entry::default();
    let mut hidden = false;
    let mut no_display = false;
    let mut action_ids: Vec<String> = Vec::new();
    let mut only_show_in: Option<Vec<String>> = None;
    let mut not_show_in: Option<Vec<String>> = None;
    for_each_entry_line(text, |key, value| match key {
        "Name" => entry.name = value.to_string(),
        "GenericName" => entry.generic = value.to_string(),
        "Keywords" => entry.keywords = value.to_string(),
        "Exec" => entry.exec = value.to_string(),
        "Icon" => entry.icon = value.to_string(),
        "StartupWMClass" => entry.wm_class = value.to_string(),
        "Actions" => action_ids = show_in_list(value),
        "Comment" => entry.comment = Some(value.to_string()),
        "Terminal" => entry.terminal = value == "true",
        "Type" => entry.application = value == "Application",
        "MimeType" => {
            entry.mimes = value
                .split(';')
                .filter(|m| !m.is_empty())
                .map(str::to_string)
                .collect()
        }
        // two keys: a later `NoDisplay=false` must not undo `Hidden=true`
        "Hidden" => hidden = value == "true",
        "NoDisplay" => no_display = value == "true",
        "OnlyShowIn" => only_show_in = Some(show_in_list(value)),
        "NotShowIn" => not_show_in = Some(show_in_list(value)),
        _ => {}
    });
    if hidden || no_display || !shows_in(only_show_in.as_deref(), not_show_in.as_deref(), desktop) {
        return None;
    }
    if entry.exec.is_empty() {
        return None;
    }
    for id in action_ids {
        let mut action = Action::default();
        for_each_section_line(
            text,
            &format!("[Desktop Action {id}]"),
            |key, value| match key {
                "Name" => action.name = value.to_string(),
                "Exec" => action.exec = value.to_string(),
                _ => {}
            },
        );
        // one without a name or a command has nothing to offer
        if !action.name.is_empty() && !action.exec.is_empty() {
            entry.actions.push(action);
        }
    }
    Some(entry)
}

/// The applications directories, most specific first: the data home,
/// the data dirs, the flatpak exports. The union of the copies (the
/// shell's list missed XDG_DATA_HOME, kuma-files' missed flatpak).
pub fn application_dirs() -> Vec<PathBuf> {
    application_dirs_from(
        crate::xdg::data_home(),
        std::env::var("XDG_DATA_DIRS").ok().as_deref(),
        std::env::var_os("HOME").map(PathBuf::from),
    )
}

/// The rule behind `application_dirs`, given the variables, so a test
/// can hand it the ones kumaOS sets.
fn application_dirs_from(
    data_home: Option<PathBuf>,
    data_dirs: Option<&str>,
    home: Option<PathBuf>,
) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(dir) = data_home {
        dirs.push(dir.join("applications"));
    }
    let data_dirs = data_dirs
        .filter(|value| !value.is_empty())
        .unwrap_or("/usr/local/share:/usr/share");
    // relative entries are errors in the spec, and ignored
    for dir in data_dirs.split(':').filter(|dir| dir.starts_with('/')) {
        dirs.push(PathBuf::from(dir).join("applications"));
    }
    if let Some(home) = home {
        dirs.push(home.join(".local/share/flatpak/exports/share/applications"));
    }
    dirs.push(PathBuf::from("/var/lib/flatpak/exports/share/applications"));
    // XDG_DATA_DIRS often names the flatpak exports already
    let mut seen = std::collections::HashSet::new();
    dirs.retain(|dir| seen.insert(dir.clone()));
    dirs
}

/// Walk the applications directories and parse every .desktop file
/// visible on `desktop` (the caller's XDG_CURRENT_DESKTOP, None when
/// unset). Every visible Type=Application entry surfaces; dedupe and
/// sort are the callers' policies. A few hundred small INI files read
/// in milliseconds; callers scan once and cache.
pub fn scan_applications(desktop: Option<&str>) -> Vec<ScannedEntry> {
    scan_applications_in(&application_dirs(), desktop)
}

/// The scan over given directories, most specific first. A desktop ID
/// belongs to the first file found with it, as the spec says, whether
/// that file shows or not: a user's copy with `Hidden=true` is how an
/// app is removed from the menus, and a user's copy that changes `Exec`
/// replaces the system's.
pub fn scan_applications_in(dirs: &[PathBuf], desktop: Option<&str>) -> Vec<ScannedEntry> {
    let mut scanned = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.filter_map(|entry| entry.ok()) {
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("desktop") {
                continue;
            }
            if !seen.insert(desktop_id(&path)) {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            if let Some(entry) = parse_entry(&text, desktop)
                && entry.application
            {
                scanned.push(ScannedEntry { path, entry });
            }
        }
    }
    scanned
}

/// Turn a .desktop Exec line into an argv for one path: tokenize with
/// quote awareness, substitute the field codes, and append the path
/// when the line names none.
pub fn exec_argv(exec: &str, path: &Path, app_name: &str) -> Vec<std::ffi::OsString> {
    let mut tokens: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut chars = exec.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => {
                if let Some(&next) = chars.peek() {
                    cur.push(next);
                    chars.next();
                }
            }
            '\'' | '"' if quote.is_none() => quote = Some(ch),
            ending if Some(ending) == quote => quote = None,
            split if quote.is_none() && split.is_whitespace() => {
                if !cur.is_empty() {
                    tokens.push(std::mem::take(&mut cur));
                }
            }
            other => cur.push(other),
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }

    // OsStrings: the path goes over as its bytes, so a name that isn't
    // UTF-8 opens that file, not a mangled one
    use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
    let mut argv: Vec<std::ffi::OsString> = Vec::new();
    let mut has_file = false;
    for token in tokens {
        let mut out: Vec<u8> = Vec::new();
        let mut chars = token.chars();
        while let Some(ch) = chars.next() {
            if ch != '%' {
                let mut buf = [0u8; 4];
                out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                continue;
            }
            match chars.next() {
                Some('%') => out.push(b'%'),
                // one path for each, also inside a token (--file=%f)
                Some('f' | 'u' | 'F' | 'U') => {
                    out.extend_from_slice(path.as_os_str().as_bytes());
                    has_file = true;
                }
                Some('c') => out.extend_from_slice(app_name.as_bytes()),
                // %i %k %v %m, the deprecated %d %D %n %N, and unknown
                // codes are removed
                _ => {}
            }
        }
        if !out.is_empty() {
            argv.push(std::ffi::OsString::from_vec(out));
        }
    }
    if !has_file {
        argv.push(path.as_os_str().to_owned());
    }
    argv
}

// --------------------------------------------------------- sessions

/// One wayland session the greeter can start: its display name and
/// the command greetd runs for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Session {
    pub name: String,
    pub exec: String,
}

/// Read the wayland sessions from `dir` (normally
/// /usr/share/wayland-sessions): every desktop entry's Name and Exec,
/// hidden entries skipped. Sorted by name so the list is stable.
pub fn wayland_sessions(dir: &Path) -> Vec<Session> {
    let mut sessions = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return sessions;
    };
    for entry in entries.flatten() {
        let Some(session) = parse_session(&entry.path()) else {
            continue;
        };
        sessions.push(session);
    }
    sessions.sort_by(|a, b| a.name.cmp(&b.name));
    sessions
}

/// Parse one session desktop file: the `[Desktop Entry]` section's
/// Name and Exec, NoDisplay or Hidden rejected. Unlike a regular
/// application entry a session's Exec rides verbatim to greetd (no
/// field-code business), and Icon, Type and friends are irrelevant.
fn parse_session(path: &Path) -> Option<Session> {
    let raw = std::fs::read_to_string(path).ok()?;
    let mut name = None;
    let mut exec = None;
    let mut hidden = false;
    for_each_entry_line(&raw, |key, value| match key {
        "Name" => name = Some(value.to_string()),
        "Exec" => exec = Some(value.to_string()),
        "NoDisplay" | "Hidden" if value == "true" => hidden = true,
        _ => {}
    });
    if hidden {
        return None;
    }
    Some(Session {
        name: name?,
        exec: exec?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_user_copy_hides_or_replaces_the_system_app() {
        let root = std::env::temp_dir().join(format!("kuma-desktop-ids-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (user, system) = (root.join("user"), root.join("system"));
        std::fs::create_dir_all(&user).unwrap();
        std::fs::create_dir_all(&system).unwrap();
        let app = |exec: &str, extra: &str| {
            format!("[Desktop Entry]\nType=Application\nName=App\nExec={exec}\n{extra}")
        };
        std::fs::write(system.join("gone.desktop"), app("gone", "")).unwrap();
        std::fs::write(user.join("gone.desktop"), app("gone", "Hidden=true\n")).unwrap();
        std::fs::write(system.join("mine.desktop"), app("system-exec", "")).unwrap();
        std::fs::write(user.join("mine.desktop"), app("user-exec", "")).unwrap();
        std::fs::write(system.join("plain.desktop"), app("plain", "")).unwrap();
        let found = scan_applications_in(&[user, system], None);
        let mut ids: Vec<String> = found.iter().map(|s| desktop_id(&s.path)).collect();
        ids.sort();
        assert_eq!(ids, vec!["mine", "plain"], "the hidden app still showed");
        let mine = found
            .iter()
            .find(|s| desktop_id(&s.path) == "mine")
            .unwrap();
        assert_eq!(mine.entry.exec, "user-exec");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn no_display_false_does_not_undo_hidden() {
        let text =
            "[Desktop Entry]\nType=Application\nName=A\nExec=a\nHidden=true\nNoDisplay=false\n";
        assert!(parse_entry(text, None).is_none());
    }

    #[test]
    fn actions_come_in_their_listed_order() {
        let entry = parse_entry(
            "[Desktop Entry]\nName=Web\nExec=web %u\nStartupWMClass=Web-App\n\
             Actions=private;window;missing;bare;\n\
             [Desktop Action window]\nName=New Window\nExec=web --new\n\
             [Desktop Action private]\nName=New Private Window\nExec=web --private %u\n\
             [Desktop Action bare]\nName=No command\n\
             [Desktop Action unlisted]\nName=Unlisted\nExec=web --x\n",
            None,
        )
        .unwrap();
        // the sections never overwrite the entry's own keys
        assert_eq!(
            (entry.name.as_str(), entry.exec.as_str()),
            ("Web", "web %u")
        );
        assert_eq!(entry.wm_class, "Web-App");
        let names: Vec<&str> = entry.actions.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(names, ["New Private Window", "New Window"]);
        assert_eq!(entry.actions[0].exec, "web --private %u");
    }

    #[test]
    fn a_desktop_id_is_the_file_name() {
        assert_eq!(desktop_id(Path::new("/a/b/org.x.App.desktop")), "org.x.App");
        assert_eq!(desktop_id(Path::new("kitty.desktop")), "kitty");
        assert_eq!(desktop_id(Path::new("org.x.App")), "org.x.App");
    }

    #[test]
    fn desktop_entry_parses() {
        let entry = parse_entry(
            "[Desktop Entry]\nName=GNU Image\nExec=gimp-3.0 %U\nIcon=gimp\nTerminal=false\nType=Application\n",
            None,
        )
        .unwrap();
        assert_eq!(entry.name, "GNU Image");
        assert_eq!(entry.exec, "gimp-3.0 %U"); // the raw line, codes and all
        assert!(!entry.terminal);
        assert_eq!(entry.icon, "gimp");
        assert!(entry.application);
    }

    #[test]
    fn desktop_entry_hides_no_display() {
        let text = "[Desktop Entry]\nName=X\nExec=x\nNoDisplay=true\n";
        assert!(parse_entry(text, None).is_none());
    }

    #[test]
    fn desktop_entry_hides_hidden() {
        // Hidden=true means the user deleted the entry; same arm as NoDisplay
        assert!(
            parse_entry(
                "[Desktop Entry]\nName=X\nExec=x\nHidden=true\nOnlyShowIn=niri\n",
                Some("niri"),
            )
            .is_none()
        );
    }

    #[test]
    fn desktop_entry_hides_other_desktops() {
        // the live find: blueman-adapters gates itself to XFCE;MATE
        let text = "[Desktop Entry]\nName=X\nExec=x\nOnlyShowIn=XFCE;MATE;\n";
        assert!(parse_entry(text, Some("niri")).is_none());
        assert!(
            parse_entry(
                "[Desktop Entry]\nName=X\nExec=x\nOnlyShowIn=niri\n",
                Some("niri"),
            )
            .is_some()
        );
        // no gating keys at all: the common case, shown on any desktop
        assert!(parse_entry("[Desktop Entry]\nName=X\nExec=x\n", Some("niri")).is_some());
        // case-sensitive, like g_str_equal: no folding
        assert!(
            parse_entry(
                "[Desktop Entry]\nName=X\nExec=x\nOnlyShowIn=NIRI\n",
                Some("niri"),
            )
            .is_none()
        );
    }

    #[test]
    fn desktop_entry_not_show_in_hides() {
        assert!(
            parse_entry(
                "[Desktop Entry]\nName=X\nExec=x\nNotShowIn=niri\n",
                Some("niri"),
            )
            .is_none()
        );
        assert!(
            parse_entry(
                "[Desktop Entry]\nName=X\nExec=x\nNotShowIn=GNOME\n",
                Some("niri"),
            )
            .is_some()
        );
    }

    #[test]
    fn desktop_entry_show_in_precedence_matches_glib() {
        // glib consults OnlyShowIn before NotShowIn per stacked value, so a
        // value both keys share shows the entry; pinned because we claim
        // exact glib behavior
        assert!(
            parse_entry(
                "[Desktop Entry]\nName=X\nExec=x\nOnlyShowIn=niri\nNotShowIn=niri\n",
                Some("niri"),
            )
            .is_some()
        );
        // stacked values: any OnlyShowIn match shows, any NotShowIn match hides
        assert!(
            parse_entry(
                "[Desktop Entry]\nName=X\nExec=x\nOnlyShowIn=niri\n",
                Some("xfce:niri"),
            )
            .is_some()
        );
        assert!(
            parse_entry(
                "[Desktop Entry]\nName=X\nExec=x\nNotShowIn=xfce\n",
                Some("xfce:niri"),
            )
            .is_none()
        );
    }

    #[test]
    fn desktop_entry_no_display_wins_over_show_in() {
        assert!(
            parse_entry(
                "[Desktop Entry]\nName=X\nExec=x\nNoDisplay=true\nOnlyShowIn=niri\n",
                Some("niri"),
            )
            .is_none()
        );
    }

    #[test]
    fn desktop_entry_gated_entry_hides_without_a_desktop() {
        // glib's tail: only_show_in != NULL with no desktop means hidden
        assert!(parse_entry("[Desktop Entry]\nName=X\nExec=x\nOnlyShowIn=XFCE\n", None).is_none());
        assert!(parse_entry("[Desktop Entry]\nName=X\nExec=x\n", None).is_some());
    }

    #[test]
    fn desktop_entry_action_sections_do_not_overwrite() {
        // [Desktop Action newWindow] carries its own Name; the main
        // entry's keys must survive it
        let text = "[Desktop Entry]\nName=Files\nExec=files %u\n\
                    [Desktop Action newWindow]\nName=New Window\nExec=files -n\n";
        let entry = parse_entry(text, None).unwrap();
        assert_eq!(entry.name, "Files");
        assert_eq!(entry.exec, "files %u");
    }

    #[test]
    fn desktop_entry_captures_generic_keywords_comment_mimes() {
        let entry = parse_entry(
            "[Desktop Entry]\nName=Koguma\nGenericName=File Manager\nKeywords=files;folders;\n\
             Comment=Browse files\nMimeType=text/plain;inode/directory;\nExec=kuma-files\n",
            None,
        )
        .unwrap();
        assert_eq!(entry.generic, "File Manager");
        assert_eq!(entry.keywords, "files;folders;");
        assert_eq!(entry.comment.as_deref(), Some("Browse files"));
        assert_eq!(entry.mimes, vec!["text/plain", "inode/directory"]);
        // entries without them just read empty, never panic
        let bare = parse_entry("[Desktop Entry]\nName=X\nExec=x\n", None).unwrap();
        assert_eq!(bare.generic, "");
        assert_eq!(bare.keywords, "");
        assert_eq!(bare.comment, None);
        assert!(bare.mimes.is_empty());
    }

    #[test]
    fn exec_argv_tokenizes_with_quotes_and_substitutes() {
        let path = Path::new("/tmp/a b.txt");
        // quotes keep a space inside one token; the escaped quote rides
        assert_eq!(
            exec_argv("gvim --arg \"a b\" 'c\\'d' %f", path, "Editor"),
            vec!["gvim", "--arg", "a b", "c'd", "/tmp/a b.txt"]
        );
        // the path substitutes into the field code's position
        assert_eq!(
            exec_argv("xdg-open %u", Path::new("/tmp/x"), "X"),
            vec!["xdg-open", "/tmp/x"]
        );
        // a line naming no file code gets the path appended
        assert_eq!(exec_argv("eog", path, "X"), vec!["eog", "/tmp/a b.txt"]);
        // unsupported codes drop (%i icon, %k source path), unknown too
        assert_eq!(
            exec_argv("app %i %k %z tail", path, "App"),
            vec!["app", "tail", "/tmp/a b.txt"]
        );
        // %c becomes the app's name; the path appends (no file code)
        assert_eq!(
            exec_argv("app %c", path, "Editor"),
            vec!["app", "Editor", "/tmp/a b.txt"]
        );
        // %% is a percent, a code inside a token substitutes there, and
        // the deprecated codes go
        assert_eq!(
            exec_argv("app --file=%f 100%% %d %N", path, "App"),
            vec!["app", "--file=/tmp/a b.txt", "100%"]
        );
        // a name that isn't UTF-8 goes over as it is
        use std::os::unix::ffi::OsStrExt;
        let odd = Path::new(std::ffi::OsStr::from_bytes(b"/tmp/caf\xe9"));
        assert_eq!(
            exec_argv("app %f", odd, "App")[1].as_bytes(),
            b"/tmp/caf\xe9"
        );
    }

    #[test]
    fn wayland_sessions_parse_and_sort() {
        let dir = std::env::temp_dir().join(format!("kuma-sessions-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("zshell.desktop"),
            "[Desktop Entry]\nName=Z Shell\nExec=zshell --session\nType=Application\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("niri.desktop"),
            "[Desktop Entry]\nName=Niri\nExec=niri-session\nType=Application\nDesktopNames=niri\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("hidden.desktop"),
            "[Desktop Entry]\nName=Hidden\nExec=hidden\nNoDisplay=true\n",
        )
        .unwrap();
        std::fs::write(dir.join("broken.desktop"), "garbage\n").unwrap();

        let sessions = wayland_sessions(&dir);
        assert_eq!(
            sessions,
            vec![
                Session {
                    name: "Niri".into(),
                    exec: "niri-session".into()
                },
                Session {
                    name: "Z Shell".into(),
                    exec: "zshell --session".into()
                },
            ]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_session_dir_reads_as_empty() {
        assert!(wayland_sessions(Path::new("/nonexistent-kuma-sessions")).is_empty());
    }

    #[test]
    fn application_dirs_are_deduped_and_user_first() {
        // the variables as kumaOS sets them: XDG_DATA_DIRS names both
        // flatpak export dirs first
        let dirs = application_dirs_from(
            Some(PathBuf::from("/home/user/.local/share")),
            Some(
                "/home/user/.local/share/flatpak/exports/share:/var/lib/flatpak/exports/share:/usr/local/share:/usr/share:relative",
            ),
            Some(PathBuf::from("/home/user")),
        );
        let expect = [
            "/home/user/.local/share/applications",
            "/home/user/.local/share/flatpak/exports/share/applications",
            "/var/lib/flatpak/exports/share/applications",
            "/usr/local/share/applications",
            "/usr/share/applications",
        ];
        assert_eq!(dirs, expect.map(PathBuf::from));
    }
}
