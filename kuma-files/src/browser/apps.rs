//! Other apps: Open With, default apps in mimeapps.list, and the
//! terminal opened in a folder.

use super::*;

/// The "Open Terminal Here" candidate ladder: $TERMINAL wins, then
/// the image's own terminal (kumaOS bakes exactly one, and ships no
/// others to fall back to), then the freedesktop executor, then the
/// usual suspects by prevalence.
pub(super) fn terminal_candidates(custom: Option<String>) -> Vec<String> {
    let mut candidates: Vec<String> = Vec::new();
    if let Some(custom) = custom {
        candidates.push(custom);
    }
    candidates.extend([
        "kuma-term".into(),
        "xdg-terminal-exec".into(),
        "ptyxis".into(),
        "kgx".into(),
        "gnome-terminal".into(),
        "konsole".into(),
        "alacritty".into(),
        "foot".into(),
        "kitty".into(),
        "wezterm".into(),
    ]);
    candidates
}

/// Record the default handler for a mime type in the user's
/// mimeapps.list (XDG spec): our app goes first, any previous
/// defaults stay on the line as fallbacks.
pub(super) fn write_mimeapps(path: &Path, mime: &str, desktop_id: &str) -> std::io::Result<()> {
    let text = fs::read_to_string(path).unwrap_or_default();
    let mut out = String::new();
    let mut in_defaults = false;
    let mut section_found = false;
    let mut inserted = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            // leaving the defaults section without having placed our
            // app: put it at the end of the section
            if in_defaults && !inserted {
                out.push_str(&format!("{mime}={desktop_id}\n"));
                inserted = true;
            }
            in_defaults = trimmed == "[Default Applications]";
            section_found |= in_defaults;
        } else if in_defaults && !inserted {
            let ours = trimmed.starts_with(&format!("{mime}="))
                || trimmed.starts_with(&format!("{mime} "));
            if ours {
                let rest = trimmed.split_once('=').map(|(_, v)| v).unwrap_or("");
                let others: Vec<&str> = rest
                    .split(';')
                    .filter(|a| !a.is_empty() && *a != desktop_id)
                    .collect();
                out.push_str(&format!("{mime}={desktop_id};{}\n", others.join(";")));
                inserted = true;
                continue;
            }
        }
        out.push_str(line);
        out.push('\n');
    }
    if !inserted {
        if !section_found {
            out.push_str("[Default Applications]\n");
        }
        out.push_str(&format!("{mime}={desktop_id}\n"));
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    // the user's default-app choices are a config record: atomic,
    // fsynced, 0600 through the platform seam
    kuma_platform::files::write_atomic(path, out.as_bytes())
}

/// One installed application from the freedesktop .desktop files.
#[derive(Clone)]
pub(super) struct DesktopApp {
    pub(super) name: String,
    /// the .desktop file id, needed to name the app in mimeapps.list
    pub(super) id: String,
    pub(super) exec: String,
    pub(super) mimes: Vec<String>,
    /// unlocalized Comment, shown as a quiet line in the Open With picker
    pub(super) comment: Option<String>,
}

/// Scan the standard applications directories. Runs once per session
/// and is cached; a few hundred small INI files read in milliseconds.
/// The walk, the parse (visibility flags included, which the old local
/// copy never consulted), and the Exec tokenizer are the platform's;
/// what stays here is the first-per-label dedupe and the open-with
/// shape.
pub(super) fn scan_desktop_apps() -> Vec<DesktopApp> {
    let mut apps: Vec<DesktopApp> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for scanned in kuma_platform::desktop::scan_applications(None) {
        let entry = scanned.entry;
        let label = if entry.name.is_empty() {
            entry.exec.clone()
        } else {
            entry.name
        };
        if seen.insert(label.clone()) {
            apps.push(DesktopApp {
                name: label,
                id: scanned
                    .path
                    .file_name()
                    .and_then(|f| f.to_str())
                    .unwrap_or_default()
                    .to_string(),
                exec: entry.exec,
                mimes: entry.mimes,
                comment: entry.comment,
            });
        }
    }
    apps
}

impl Browser {
    /// Spawn the user's terminal in the current directory. $TERMINAL
    /// wins, then the image's own terminal, then the freedesktop
    /// launcher, then the usual suspects. Each candidate is tried
    /// with the terminal's own cwd inheritance, which every emulator
    /// honors.
    pub(super) fn open_terminal(&mut self, cx: &mut Context<Self>) {
        let Some(dir) = self.tab().current_dir().map(Path::to_path_buf) else {
            self.status = "no folder to open a terminal in".into();
            cx.notify();
            return;
        };
        for name in terminal_candidates(env::var("TERMINAL").ok()) {
            match Command::new(&name).current_dir(&dir).spawn() {
                Ok(mut child) => {
                    log::info!("terminal: spawned {name} in {}", dir.display());
                    // reap from a throwaway thread so the shell never
                    // lingers as a zombie under our pid
                    std::thread::spawn(move || {
                        let _ = child.wait();
                    });
                    self.status = format!("opened {name}");
                    cx.notify();
                    return;
                }
                Err(err) if err.kind() == io::ErrorKind::NotFound => {
                    log::info!("terminal: {name} not found");
                    continue;
                }
                Err(err) => {
                    log::info!("terminal: {name} failed: {err}");
                    self.status = format!("terminal: {err}");
                    cx.notify();
                    return;
                }
            }
        }
        self.status = "no terminal found; set $TERMINAL".into();
        cx.notify();
    }

    /// Swap the menu for the open-with picker: apps claiming the
    /// entry's mime type, name order. The apps vec is cached.
    pub(super) fn open_with_menu(&mut self, x: f32, y: f32, cx: &mut Context<Self>) {
        let entry = self
            .tab()
            .cursor
            .and_then(|ix| self.tab().entries.get(ix))
            .cloned();
        let Some(entry) = entry.filter(|e| !e.is_dir && e.item.is_none()) else {
            return;
        };
        if self.desktop_apps.is_none() {
            self.desktop_apps = Some(Arc::new(scan_desktop_apps()));
        }
        let ext = Path::new(&entry.name)
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_lowercase)
            .unwrap_or_default();
        let mime = mime_for_ext(&ext);
        let apps = self.desktop_apps.as_ref().unwrap();
        // fallback chain like shared-mime-info intends: apps claiming
        // the exact type, then plain-text handlers, then anything that
        // opens unknown files. Fallback entries are flagged so the
        // picker can render them quieter.
        let mut ranked: Vec<(DesktopApp, bool)> = Vec::new();
        let push_ranked =
            |app: &DesktopApp, fallback: bool, ranked: &mut Vec<(DesktopApp, bool)>| {
                // the same program often ships several .desktop entries
                // (kitty vs kitty-open); show it once
                let program = app.exec.split_whitespace().next().unwrap_or(&app.exec);
                if !ranked
                    .iter()
                    .any(|(seen, _)| seen.exec.split_whitespace().next() == Some(program))
                {
                    ranked.push((app.clone(), fallback));
                }
            };
        for claimant in apps
            .iter()
            .filter(|app| app.mimes.iter().any(|m| m == mime))
        {
            push_ranked(claimant, false, &mut ranked);
        }
        if mime != "text/plain" && ranked.is_empty() {
            for claimant in apps
                .iter()
                .filter(|app| app.mimes.iter().any(|m| m == "text/plain"))
            {
                push_ranked(claimant, true, &mut ranked);
            }
        }
        if ranked.is_empty() {
            for claimant in apps
                .iter()
                .filter(|app| app.mimes.iter().any(|m| m == "application/octet-stream"))
            {
                push_ranked(claimant, true, &mut ranked);
            }
        }
        log::info!(
            "open with: {} claims {} ({} total apps)",
            ranked.len(),
            mime,
            apps.len()
        );
        self.openwith_apps = ranked;
        if self.openwith_apps.is_empty() {
            self.menu = None;
            self.status = format!("no apps claim {mime}");
            cx.notify();
            return;
        }
        self.menu = Some(ContextMenu {
            x,
            y,
            hint: Some("click to open, right-click to always use".into()),
            items: self
                .openwith_apps
                .iter()
                .enumerate()
                .map(|(ix, (app, fallback))| MenuItem {
                    label: app.name.clone(),
                    action: MenuAction::OpenWithApp(ix),
                    detail: app.comment.clone(),
                    dim: *fallback,
                })
                .collect(),
        });
        cx.notify();
    }

    /// Launch a picked application on the cursor entry's path.
    pub(super) fn launch_app(&mut self, ix: usize, cx: &mut Context<Self>) {
        self.menu = None;
        let Some((app, _)) = self.openwith_apps.get(ix).cloned() else {
            return;
        };
        let Some(entry) = self
            .tab()
            .cursor
            .and_then(|entry_ix| self.tab().entries.get(entry_ix))
            .cloned()
        else {
            return;
        };
        let argv = exec_argv(&app.exec, &entry.path, &app.name);
        let Some((program, args)) = argv.split_first() else {
            return;
        };
        log::info!(
            "open with: launching {program:?} {args:?} on {}",
            entry.name
        );
        match Command::new(program).args(args).spawn() {
            Ok(mut child) => {
                std::thread::spawn(move || {
                    let _ = child.wait();
                });
                self.status = format!("opened with {}", app.name);
            }
            Err(err) => {
                log::error!("launch {}: {err}", app.name);
                self.status = format!("could not launch {}: {err}", app.name);
            }
        }
        cx.notify();
    }

    /// Right-click in the open-with picker: write the app into
    /// ~/.config/mimeapps.list so xdg-open (and our own double-click)
    /// picks it for this file type from now on.
    pub(super) fn set_default_app(&mut self, ix: usize, cx: &mut Context<Self>) {
        let mime = self
            .tab()
            .cursor
            .and_then(|i| self.tab().entries.get(i))
            .and_then(|entry| Path::new(&entry.name).extension().and_then(|e| e.to_str()))
            .map(|e| mime_for_ext(e.to_lowercase().as_str()))
            .unwrap_or_else(|| "application/octet-stream");
        let Some((app, _)) = self.openwith_apps.get(ix) else {
            return;
        };
        let Some(config) = dirs::config_dir() else {
            self.status = "could not find the config directory".into();
            cx.notify();
            return;
        };
        let path = config.join("mimeapps.list");
        match write_mimeapps(&path, mime, &app.id) {
            Ok(()) => {
                self.menu = None;
                self.status = format!("default for {mime}: {}", app.name);
            }
            Err(err) => {
                log::error!("mimeapps write: {err}");
                self.status = format!("could not set default: {err}");
            }
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_ladder_names_the_image_terminal_and_honors_overrides() {
        // no $TERMINAL: kuma-term first, the freedesktop executor
        // second, prevalence after that
        let ladder = terminal_candidates(None);
        assert_eq!(ladder.first().map(String::as_str), Some("kuma-term"));
        assert_eq!(ladder[1], "xdg-terminal-exec");

        // $TERMINAL set: it wins, the image terminal stays second
        let ladder = terminal_candidates(Some("myterm".into()));
        assert_eq!(ladder.first().map(String::as_str), Some("myterm"));
        assert_eq!(ladder[1], "kuma-term");
    }

    #[test]
    fn exec_field_codes_substitute() {
        let path = Path::new("/tmp/a b/f.txt");
        assert_eq!(
            exec_argv("gedit %F", path, "gedit"),
            vec!["gedit", "/tmp/a b/f.txt"]
        );
        // no field code means the path is appended
        assert_eq!(
            exec_argv("eogui --loose", path, "eogui"),
            vec!["eogui", "--loose", "/tmp/a b/f.txt"]
        );
        assert_eq!(
            exec_argv("%c %u", path, "Editor"),
            vec!["Editor", "/tmp/a b/f.txt"]
        );
    }

    #[test]
    fn mimeapps_creates_section_and_merges_defaults() {
        let path =
            std::env::temp_dir().join(format!("koguma-mimeapps-{}-1.list", std::process::id()));
        let _ = fs::remove_file(&path);

        // fresh file: section + entry appear
        write_mimeapps(&path, "text/markdown", "app-a.desktop").unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("[Default Applications]"));
        assert!(text.contains("text/markdown=app-a.desktop"));

        // second write prepends our app and keeps the old default
        fs::write(&path, "[Default Applications]\ntext/markdown=old.desktop\n").unwrap();
        write_mimeapps(&path, "text/markdown", "app-b.desktop").unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("text/markdown=app-b.desktop;old.desktop"));

        // other types and sections survive untouched
        fs::write(
            &path,
            "[Added Associations]\nx=y.desktop\n\n[Default Applications]\nimage/png=loupe.desktop\ntext/markdown=old.desktop\n",
        )
        .unwrap();
        write_mimeapps(&path, "text/markdown", "app-c.desktop").unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("[Added Associations]"));
        assert!(text.contains("x=y.desktop"));
        assert!(text.contains("image/png=loupe.desktop"));
        assert!(text.contains("text/markdown=app-c.desktop;old.desktop"));
        let _ = fs::remove_file(&path);
    }
}
