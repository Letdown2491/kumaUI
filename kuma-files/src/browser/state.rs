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
pub(super) fn write_state_atomically(path: PathBuf, text: String) {
    if let Err(err) = kuma_platform::files::write_atomic(&path, text.as_bytes()) {
        log::error!("save state: {err}");
    }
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
        let Ok(text) = fs::read_to_string(path) else {
            if let Some(dir) = cli_dir {
                self.tab_mut().source = Source::Dir(dir.to_path_buf());
            }
            return;
        };

        // parse everything first (the grammar is the platform's): the
        // view knobs must apply AFTER the tabs are resolved, not to a
        // placeholder that gets thrown away
        let mut view: Option<ViewMode> = None;
        let mut sort: Option<SortKey> = None;
        let mut sort_asc = true;
        let mut saved_tabs: Vec<(usize, PathBuf)> = Vec::new();
        let mut saved_places: Vec<(usize, PathBuf)> = Vec::new();
        let mut saved_active: Option<usize> = None;
        for (key, value) in kuma_platform::config::parse(&text) {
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
        let mut seen = std::collections::HashSet::new();
        saved_tabs.retain(|(_, dir)| seen.insert(dir.clone()));
        saved_tabs.truncate(TAB_RESTORE_MAX);
        saved_places.sort_by_key(|(index, _)| *index);
        self.place_order = saved_places.into_iter().map(|(_, path)| path).collect();
        if cli_dir.is_none() && !saved_tabs.is_empty() {
            self.tabs = saved_tabs
                .into_iter()
                .map(|(_, dir)| Tab::new(Source::Dir(dir)))
                .collect();
            if let Some(active) = saved_active {
                self.active = active.min(self.tabs.len() - 1);
            }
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

    pub(super) fn save_state_now(&self) {
        let Some(path) = Self::state_path() else {
            return;
        };
        if let Some(dir) = path.parent()
            && let Err(err) = fs::create_dir_all(dir)
        {
            log::error!("state dir: {err}");
            return;
        }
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
        for (i, tab) in self.tabs.iter().enumerate() {
            if let Some(dir) = tab.current_dir() {
                records.push((format!("tab{i}"), dir.display().to_string()));
            }
        }
        for (i, path) in self.place_order.iter().enumerate() {
            records.push((format!("place{i}"), path.display().to_string()));
        }
        records.push(("active".into(), self.active.to_string()));
        write_state_atomically(
            path,
            kuma_platform::config::render(records.iter().map(|(k, v)| (k.as_str(), v.as_str()))),
        );
    }
}
