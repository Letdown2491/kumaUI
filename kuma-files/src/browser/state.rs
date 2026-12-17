//! Saved state: the open tabs and view settings written on change and
//! read back on the next launch.

use super::*;

/// How many tabs a state-file restore may reopen: the file is
/// user-editable, and each tab is a walker and a surface of state.
pub(super) const TAB_RESTORE_MAX: usize = 32;

/// The state file lands through the platform's atomic write: one
/// rename, the bytes fsynced first, the record 0600. A crash or power
/// loss mid-write must tear the temp file, never the state the next
/// launch restores from.
pub(super) fn write_state_atomically(path: PathBuf, text: &str) -> bool {
    match kuma_platform::files::write_atomic(&path, text.as_bytes()) {
        Ok(()) => true,
        Err(err) => {
            log::error!("save state: {err}");
            false
        }
    }
}

/// The keys Koguma always writes itself: the lists, `tab0` and `place3`,
/// and `active`, which counts the tabs as they are now numbered.
fn listed(key: &str) -> bool {
    key == "active"
        || ["tab", "place"].iter().any(|list| {
            key.strip_prefix(list)
                .is_some_and(|number| number.parse::<usize>().is_ok())
        })
}

impl Browser {
    /// View state across restarts: one tiny key=value file under
    /// ~/.config. Not a settings system, just the knobs you set once
    /// and expect to keep.
    pub(super) fn state_path() -> Option<PathBuf> {
        kuma_platform::config::state_file("kuma-files")
    }

    pub(super) fn load_state(&mut self, cli_dir: Option<&Path>) {
        // no state file (or no config dir): the CLI dir, if any, is
        // still the whole session, so do not drop it on the floor
        let Some(path) = Self::state_path() else {
            if let Some(dir) = cli_dir {
                self.tab_mut().source = Source::Dir(dir.to_path_buf());
            }
            return;
        };
        let Some(text) = kuma_platform::config::read(&path) else {
            if let Some(dir) = cli_dir {
                self.tab_mut().source = Source::Dir(dir.to_path_buf());
            }
            return;
        };
        self.read_state(&text, cli_dir);
        self.loaded_state = kuma_platform::config::Loaded::new(&text, self.state_records());
    }

    fn read_state(&mut self, text: &str, cli_dir: Option<&Path>) {
        // parse everything first (the grammar is the platform's): the
        // view knobs must apply AFTER the tabs are resolved, not to a
        // placeholder that gets thrown away
        let mut view: Option<ViewMode> = None;
        let mut sort: Option<SortKey> = None;
        let mut sort_asc = true;
        let mut saved_tabs: Vec<(usize, PathBuf)> = Vec::new();
        let mut saved_places: Vec<(usize, PathBuf)> = Vec::new();
        let mut saved_active: Option<usize> = None;
        for (key, value) in kuma_platform::config::parse(text) {
            match (key.as_str(), value.as_str()) {
                ("view", "icons") => view = Some(ViewMode::Icons),
                ("view", "list") => view = Some(ViewMode::List),
                ("sort", "name") => sort = Some(SortKey::Name),
                ("sort", "size") => sort = Some(SortKey::Size),
                ("sort", "modified") => sort = Some(SortKey::Modified),
                ("sort", "type") => sort = Some(SortKey::Type),
                ("asc", "true") => sort_asc = true,
                ("asc", "false") => sort_asc = false,
                ("hidden", "true") => self.show_hidden = true,
                ("inspector", "true") => self.inspector = true,
                ("inspector", "false") => self.inspector = false,
                ("inspector-bottom", "true") => self.inspector_bottom = true,
                ("inspector-bottom", "false") => self.inspector_bottom = false,
                ("inspector-lock", "auto") => self.inspector_lock = None,
                ("inspector-lock", "bottom") => self.inspector_lock = Some(true),
                ("inspector-lock", "right") => self.inspector_lock = Some(false),
                ("accent", "auto") => self.accent = None,
                ("accent", _) => self.accent = kuma_platform::palette::parse_hex_color(&value),
                // "keys" (once an open flag for a sidebar cheatsheet)
                // is a modal now: the line parses as unknown and dies
                // in the _ arm
                ("active", _) => saved_active = value.parse().ok(),
                ("scale", _) => {
                    if let Ok(parsed) = value.parse::<f32>() {
                        self.scale = parsed.clamp(0.75, 2.0);
                    }
                }
                _ => {
                    if let Some(index) = key.strip_prefix("tab").and_then(|n| n.parse().ok())
                        && !value.is_empty()
                    {
                        saved_tabs.push((index, PathBuf::from(&value)));
                    }
                    if let Some(index) = key.strip_prefix("place").and_then(|n| n.parse().ok())
                        && !value.is_empty()
                    {
                        saved_places.push((index, PathBuf::from(&value)));
                    }
                }
            }
        }

        // an explicit CLI dir always wins; otherwise reopen the folders
        // that were open last time (trash tabs are not persisted). The
        // state file is user-editable, so the restore is capped and
        // deduped: a thousand tabs, or the same dir a hundred times,
        // is a corrupted file, not a session.
        saved_tabs.sort_by_key(|(index, _)| *index);
        // `active` counts the tabs that are not saved too, such as the
        // trash, so it names a saved tab by its number, not its place
        let active_dir = saved_tabs
            .iter()
            .find(|(index, _)| Some(*index) == saved_active)
            .map(|(_, dir)| dir.clone());
        let before_active = saved_tabs
            .iter()
            .filter(|(index, _)| saved_active.is_some_and(|active| *index < active))
            .count();
        let mut seen = std::collections::HashSet::new();
        saved_tabs.retain(|(_, dir)| seen.insert(dir.clone()));
        saved_tabs.truncate(TAB_RESTORE_MAX);
        saved_places.sort_by_key(|(index, _)| *index);
        self.place_order = saved_places.into_iter().map(|(_, path)| path).collect();
        if cli_dir.is_none() && !saved_tabs.is_empty() {
            self.active = saved_tabs
                .iter()
                .position(|(_, dir)| Some(dir) == active_dir.as_ref())
                .unwrap_or(before_active.min(saved_tabs.len() - 1));
            self.tabs = saved_tabs
                .into_iter()
                .map(|(_, dir)| Tab::new(Source::Dir(dir)))
                .collect();
        } else if let Some(dir) = cli_dir {
            self.tab_mut().source = Source::Dir(dir.to_path_buf());
        }

        // the knobs belong to every tab we ended up with
        for tab in &mut self.tabs {
            if let Some(view_mode) = view {
                tab.view_mode = view_mode;
            }
            if let Some(sort_key) = sort {
                tab.sort_key = sort_key;
            }
            tab.sort_asc = sort_asc;
        }
    }

    /// The knobs' save, debounced: a slider drag, a run of tab
    /// switches, or a sort click-race paid a create + fsync + rename
    /// apiece on the UI thread. One write per 300ms of quiet; a crash
    /// inside the window costs the newest knob tweak, and nothing
    /// else. The immediate shape is [`Self::save_state_now`].
    pub(super) fn save_state(&mut self, cx: &mut Context<Self>) {
        self.save_pending = true;
        kuma_platform::app::debounce(
            cx,
            Duration::from_millis(300),
            |this| &mut this.save_pending,
            |this| this.save_state_now(),
        );
    }

    pub(super) fn save_state_now(&mut self) {
        let Some(path) = Self::state_path() else {
            return;
        };
        if let Some(dir) = path.parent()
            && let Err(err) = fs::create_dir_all(dir)
        {
            log::error!("state dir: {err}");
            return;
        }
        let text = self.state_text();
        if write_state_atomically(path, &text) {
            self.loaded_state.saved(&text, self.state_records());
        }
    }

    /// What a save writes: this version's records, over what it did not
    /// know in the file it read.
    fn state_text(&self) -> String {
        self.loaded_state.render(&self.state_records(), listed)
    }

    fn state_records(&self) -> Vec<(String, String)> {
        let tab = self.tab();
        let sort = match tab.sort_key {
            SortKey::Name => "name",
            SortKey::Size => "size",
            SortKey::Modified => "modified",
            SortKey::Type => "type",
        };
        // the grammar is the platform's: one record per line, a value
        // carrying a raw newline (legal in a Linux path) dropped rather
        // than saved wrong, the file written atomically
        let mut records: Vec<(String, String)> = vec![
            (
                "view".into(),
                if tab.view_mode == ViewMode::Icons {
                    "icons"
                } else {
                    "list"
                }
                .into(),
            ),
            ("sort".into(), sort.into()),
            ("asc".into(), tab.sort_asc.to_string()),
            ("hidden".into(), self.show_hidden.to_string()),
            ("inspector".into(), self.inspector.to_string()),
            ("inspector-bottom".into(), self.inspector_bottom.to_string()),
            (
                "inspector-lock".into(),
                match self.inspector_lock {
                    Some(true) => "bottom",
                    Some(false) => "right",
                    None => "auto",
                }
                .into(),
            ),
            (
                "accent".into(),
                match self.accent {
                    Some(hex) => format!("#{hex:06x}"),
                    None => "auto".into(),
                },
            ),
            ("scale".into(), self.scale.to_string()),
        ];
        // the file is UTF-8 lines: a path that isn't UTF-8, or that holds
        // a line break, would come back as another path, so it isn't kept
        let exact = |path: &Path| {
            path.to_str()
                .filter(|text| !text.contains(['\n', '\r']))
                .map(str::to_string)
        };
        for (i, tab) in self.tabs.iter().enumerate() {
            if let Some(dir) = tab.current_dir().and_then(exact) {
                records.push((format!("tab{i}"), dir));
            }
        }
        for (i, path) in self.place_order.iter().enumerate() {
            if let Some(path) = exact(path) {
                records.push((format!("place{i}"), path));
            }
        }
        records.push(("active".into(), self.active.to_string()));
        records
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Opens a browser on `text`, as a launch without a folder does.
    fn restored(app: &mut gpui::TestApp, text: &str) -> gpui::TestAppWindow<Browser> {
        let mut window = open_browser(app, Path::new("/"));
        window.update(|browser, _, _| {
            browser.read_state(text, None);
            browser.loaded_state =
                kuma_platform::config::Loaded::new(text, browser.state_records());
        });
        window
    }

    fn app() -> gpui::TestApp {
        gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(crate::icons::Assets),
        )
    }

    /// v0.3.0's file, before the details pane, the accent and places.
    const V0_3: &str = "view=icons\nsort=modified\nasc=false\nhidden=true\nkeys=true\nscale=1.5\ntab0=/usr\ntab1=/etc\nactive=1\n";
    /// v0.17.0's file.
    const V0_17: &str = "view=list\nsort=type\nasc=true\nhidden=false\ninspector=true\ninspector-bottom=false\ninspector-lock=right\naccent=#89b4fa\nscale=1.25\ntab0=/usr\ntab1=/etc\nplace0=/usr\nactive=0\n";

    #[test]
    fn files_from_earlier_releases_still_load() {
        let mut app = app();
        let mut window = restored(&mut app, V0_3);
        window.update(|browser, _, _| {
            assert_eq!(browser.tabs.len(), 2);
            assert_eq!(browser.tab().current_dir(), Some(Path::new("/etc")));
            assert!(browser.tab().view_mode == ViewMode::Icons);
            assert!(browser.tab().sort_key == SortKey::Modified);
            assert!(!browser.tab().sort_asc && browser.show_hidden);
            assert_eq!(browser.scale, 1.5);
        });
        let mut window = restored(&mut app, V0_17);
        window.update(|browser, _, _| {
            assert_eq!(browser.tab().current_dir(), Some(Path::new("/usr")));
            assert!(browser.tab().view_mode == ViewMode::List);
            assert!(browser.tab().sort_key == SortKey::Type);
            assert!(browser.inspector);
            assert_eq!(browser.inspector_lock, Some(false));
            assert_eq!(browser.accent, Some(0x89b4fa));
            assert_eq!(browser.place_order, [PathBuf::from("/usr")]);
            assert_eq!(browser.state_text(), V0_17, "a save changed the file");
        });
    }

    #[test]
    fn a_save_keeps_what_a_newer_version_wrote() {
        let mut app = app();
        let mut window = restored(
            &mut app,
            "view=columns\nsort=created\ntab0=/usr\ntab1=/etc\nactive=0\nwork.tab0=/opt\n",
        );
        window.update(|browser, _, _| {
            assert_eq!(browser.tabs.len(), 2, "another set's tabs opened here");
            browser.tabs.remove(1);
            browser.tab_mut().sort_key = SortKey::Size;
            let text = browser.state_text();
            let has = |line: &str| text.lines().any(|have| have == line);
            assert!(has("view=columns"), "an untouched choice was lost: {text}");
            assert!(has("work.tab0=/opt"), "a later key was lost: {text}");
            assert!(has("sort=size"), "a change was not saved: {text}");
            assert!(!text.contains("tab1="), "a closed tab came back: {text}");
        });
    }

    #[test]
    fn the_same_tab_is_in_front_after_a_restart() {
        let front = |text: &str| {
            let mut app = app();
            let mut window = restored(&mut app, text);
            window.update(|browser, _, _| browser.tab().current_dir().unwrap().to_path_buf())
        };
        // tab 0 was the trash, which is not saved
        assert_eq!(
            front("tab1=/usr\ntab2=/etc\ntab3=/opt\nactive=1\n"),
            Path::new("/usr")
        );
        assert_eq!(
            front("tab1=/usr\ntab2=/etc\ntab3=/opt\nactive=2\n"),
            Path::new("/etc")
        );
        // the trash itself was in front: the tab after it
        assert_eq!(front("tab0=/usr\ntab2=/etc\nactive=1\n"), Path::new("/etc"));
        assert_eq!(front("tab0=/usr\nactive=9\n"), Path::new("/usr"));
        // and again after a save that changed nothing: the tabs are
        // numbered afresh, so the front one must be too
        let mut app = app();
        let mut window = restored(&mut app, "tab0=/opt\ntab2=/usr\ntab3=/etc\nactive=2\n");
        let saved = window.update(|browser, _, _| browser.state_text());
        assert_eq!(front(&saved), Path::new("/usr"), "saved as {saved:?}");
    }
}
