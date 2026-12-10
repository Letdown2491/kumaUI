//! The keyboard: what each key does in each state, moving the cursor
//! through the list and the icon grid, and the key hints overlay.

use super::*;

/// The sidebar cheatsheet's lines: key, what it does.
/// The cheat sheet, kept in step with route_key: every row was
/// checked against the dispatcher (the window-level on_key_down owns
/// Shift+F10 and Ctrl+Q, the match below owns the rest).
pub(super) const KEY_HINTS: &[(&str, &str)] = &[
    ("Arrows", "move the cursor"),
    ("Home / End", "first / last entry"),
    ("Enter", "open"),
    ("Alt+Enter", "info rail"),
    ("Space", "quick look; pauses or resumes a video"),
    ("F1", "this cheat sheet (the ? chip)"),
    ("J/L · +/- · M", "video seek, volume, mute (Quick Look)"),
    ("F11", "full screen a video (Quick Look)"),
    ("Backspace", "up folder; pops the filter first"),
    ("Escape", "close Quick Look, clear filter, else selection"),
    ("F2", "rename"),
    ("Del", "trash"),
    ("Shift+Del", "delete"),
    ("Ctrl+A", "select all"),
    ("Ctrl+C X V Z", "copy, cut, paste, undo"),
    ("Ctrl+Shift+C", "copy path(s)"),
    ("Ctrl+Left/Right", "back / forward (Alt too)"),
    ("Ctrl+Up", "up folder (Alt too)"),
    ("Alt+Home", "home"),
    ("Ctrl+L / F6", "edit path"),
    ("Ctrl+Tab", "next tab (Shift: previous)"),
    ("Ctrl+T / W", "new / close tab"),
    ("Ctrl+Shift+N", "new folder"),
    ("Ctrl+Alt+N", "new file"),
    ("F5", "refresh"),
    ("Ctrl+H", "hidden files"),
    ("Ctrl+1 / 2", "list / icons view"),
    ("Ctrl+= - 0", "zoom in, out, reset"),
    ("Right-click / Shift+F10", "context menu"),
    ("Ctrl+Q", "close window"),
    ("Type", "filter; also searches subfolders"),
];

/// The modal's two columns: the hint list split down the middle.
pub(super) fn key_columns() -> (&'static [(&'static str, &'static str)], &'static [(&'static str, &'static str)]) {
    let half = KEY_HINTS.len().div_ceil(2);
    (&KEY_HINTS[..half], &KEY_HINTS[half..])
}

impl Browser {
    /// After a filter edit the cursor must sit on a visible entry.
    pub(super) fn snap_cursor_visible(&mut self) {
        let visible = self.visible_indices();
        let tab = self.tab_mut();
        match tab.cursor {
            Some(ix) if visible.contains(&ix) => {}
            _ => tab.cursor = visible.first().copied(),
        }
    }

    /// The sidebar's tail: the Keybindings button (opens the modal).
    pub(super) fn keys_section(&self, cx: &mut Context<Self>) -> Div {
        let keybindings_row = div()
            .id("keys-button")
            .px_3()
            .py_1()
            .rounded_sm()
            .cursor_pointer()
            .text_size(px(13.))
            .text_color(theme::text_dim())
            .hover(|this| this.bg(theme::row_hover()))
            .on_click(cx.listener(|this, _, _, cx| {
                this.keys_modal = true;
                cx.notify();
            }))
            .child("Keybindings");
        div().flex().flex_col().gap_px().child(keybindings_row)
    }

    pub(super) fn route_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        let keystroke = event.keystroke.clone();
        let filtering = !self.filter.is_empty();

        if self.conflict_dialog.is_some() {
            match keystroke.key.as_str() {
                "escape" => self.conflict_skip_all(cx),
                // enter picks the common intent; when the collision is a
                // folder Replace is not offered, so enter falls back to
                // Keep both, matching the rendered buttons
                "enter" => {
                    let can_replace = self.conflict_dialog.as_ref().is_some_and(|d| {
                        let op = &d.ops[d.conflicts[d.ix]];
                        op.from.is_file() && op.to.is_file()
                    });
                    if can_replace {
                        self.conflict_decide(ConflictDecision::Replace, cx);
                    } else {
                        self.conflict_decide(ConflictDecision::KeepBoth, cx);
                    }
                }
                "k" => self.conflict_decide(ConflictDecision::KeepBoth, cx),
                "s" => self.conflict_decide(ConflictDecision::Skip, cx),
                "a" => {
                    if let Some(mut dialog) = self.conflict_dialog.take() {
                        dialog.apply_all = !dialog.apply_all;
                        self.conflict_dialog = Some(dialog);
                        cx.notify();
                    }
                }
                _ => {}
            }
            return;
        }

        if self.connect.is_some() {
            let mut dialog = self.connect.take().unwrap();
            let at_prompt = dialog.session.is_some() && dialog.prompt.is_some();
            match keystroke.key.as_str() {
                "escape" => {
                    self.connect = Some(dialog);
                    self.cancel_connect(cx);
                    return;
                }
                "enter" => {
                    if at_prompt {
                        self.connect = Some(dialog);
                        self.connect_submit(cx);
                    } else if dialog.session.is_some() {
                        // between prompts: gio is thinking
                        self.connect = Some(dialog);
                        cx.notify();
                    } else if dialog.focus == dialog.last_visible() {
                        self.connect = Some(dialog);
                        self.connect_start(cx);
                    } else {
                        dialog.cycle(false);
                        self.connect = Some(dialog);
                        cx.notify();
                    }
                    return;
                }
                "tab" => {
                    if dialog.session.is_none() {
                        dialog.cycle(keystroke.modifiers.shift);
                    }
                    self.connect = Some(dialog);
                    cx.notify();
                    return;
                }
                "a" if keystroke.modifiers.control || keystroke.modifiers.platform => {
                    if at_prompt {
                        dialog.input.select_all();
                    } else if dialog.session.is_none() {
                        dialog.focused_mut().select_all();
                    }
                }
                "v" if keystroke.modifiers.control || keystroke.modifiers.platform => {
                    // paste into the active field: the focused field
                    // before the pump runs, the credential answer at a
                    // prompt; a pasted URI fills the whole form
                    if let Some(item) = cx.read_from_clipboard() {
                        // a URI or a credential is one line; pasted
                        // newlines would corrupt the stdin protocol
                        let text = item
                            .text()
                            .unwrap_or_default()
                            .trim_matches(|c: char| c == '\r' || c == '\n')
                            .to_string();
                        if at_prompt {
                            dialog.input.paste(&text);
                        } else if dialog.session.is_none() {
                            if text.contains("://") {
                                match parse_server_uri(&text) {
                                    Some((proto, host, user, port, share)) => {
                                        dialog.proto = proto;
                                        dialog.fields[FIELD_HOST] = input::Field::new(host);
                                        dialog.fields[FIELD_USER] = input::Field::new(user);
                                        dialog.fields[FIELD_PORT] = input::Field::new(port);
                                        dialog.fields[FIELD_SHARE] = input::Field::new(share);
                                        dialog.focus = dialog.last_visible();
                                    }
                                    None => {
                                        dialog.status =
                                            "schemes I can connect: smb, sftp, ftp".into()
                                    }
                                }
                            } else {
                                dialog.focused_mut().paste(&text);
                            }
                        }
                    }
                }
                key => {
                    // two phases: the focused field before the pump
                    // runs, the credential answer while a prompt is up
                    if at_prompt {
                        dialog.input.key(key, &keystroke);
                    } else if dialog.session.is_none() {
                        dialog.focused_mut().key(key, &keystroke);
                    }
                }
            }
            self.connect = Some(dialog);
            cx.notify();
            return;
        }

        if self.compress.is_some() {
            let mut dialog = self.compress.take().unwrap();
            match keystroke.key.as_str() {
                "enter" => {
                    self.compress = Some(dialog);
                    self.compress_create(cx);
                    return;
                }
                "escape" => {
                    cx.notify();
                    return;
                }
                "a" if keystroke.modifiers.control || keystroke.modifiers.platform => {
                    dialog.name.select_all();
                }
                "v" if keystroke.modifiers.control || keystroke.modifiers.platform => {
                    if let Some(item) = cx.read_from_clipboard() {
                        // an archive name is one line
                        let text = item
                            .text()
                            .unwrap_or_default()
                            .trim_matches(|c: char| c == '\r' || c == '\n')
                            .to_string();
                        dialog.name.paste(&text);
                    }
                }
                key => {
                    dialog.name.key(key, &keystroke);
                }
            }
            self.compress = Some(dialog);
            cx.notify();
            return;
        }

        // the keybindings modal takes the rung over everything under
        // it, Quick Look included: it can open from the Quick Look
        // header's chip, and its escape must close the modal, never
        // the pane beneath
        if self.keys_modal {
            // the modal takes the rung: escape closes, everything
            // else is ignored while it is up
            if keystroke.key == "escape" {
                self.keys_modal = false;
                cx.notify();
            }
            return;
        }

        if self.quicklook.is_some() {
            match keystroke.key.as_str() {
                // space pauses a playing video, resumes a paused one,
                // replays an ended one, and closes the overlay when
                // no player owns the file. It keeps the cursor where
                // it was
                "space" => {
                    if !self.quicklook_video_toggle(cx) {
                        self.close_quicklook(cx);
                    }
                }
                // F1 opens the keys modal (the header's ? chip is its
                // click road); escape closes the pane
                "f1" => {
                    self.keys_modal = true;
                    cx.notify();
                }
                "escape" => self.close_quicklook(cx),
                // shift+arrows: same direction, bigger step, a page
                // instead of a file
                "up" | "left" if keystroke.modifiers.shift => {
                    self.quicklook_page_step(-1, cx)
                }
                "down" | "right" if keystroke.modifiers.shift => {
                    self.quicklook_page_step(1, cx)
                }
                "up" | "left" => self.quicklook_flip(-1, cx),
                "down" | "right" => self.quicklook_flip(1, cx),
                // enter hands off: a file goes to the system opener
                // (the ADR-0013 road), a folder navigates; the overlay
                // closes either way
                "enter" => {
                    self.close_quicklook(cx);
                    self.open_selection(cx);
                }
                // the video rung: j/l seek by ten seconds, m mutes,
                // and +/- re-mean from zoom to volume while a video
                // is up (videos do not zoom). Arrows keep flipping
                // files; the Quick Look spine stays put.
                "j" => self.quicklook_video_seek(-10.0, cx),
                "l" => self.quicklook_video_seek(10.0, cx),
                "m" => self.quicklook_video_mute(cx),
                "=" | "+" if self.ql_video.is_some() => {
                    self.quicklook_video_volume(32, cx)
                }
                "-" | "_" if self.ql_video.is_some() => {
                    self.quicklook_video_volume(-32, cx)
                }
                "=" | "+" => self.quicklook_zoom_step(1.2, cx),
                "-" | "_" => self.quicklook_zoom_step(1.0 / 1.2, cx),
                // PDF paging: no-ops while the count is unknown
                "pageup" => self.quicklook_page_step(-1, cx),
                "pagedown" => self.quicklook_page_step(1, cx),
                "home" => self.quicklook_page(1, cx),
                "end" => {
                    let last = self
                        .quicklook
                        .as_ref()
                        .and_then(|ql| ql.pages)
                        .unwrap_or(1);
                    self.quicklook_page(last, cx);
                }
                "0" => {
                    if let Some(ql) = self.quicklook.as_mut() {
                        ql.zoom = 1.0;
                        ql.pan = (0.0, 0.0);
                    }
                    cx.notify();
                }
                _ => {}
            }
            return;
        }

        if self.accent_picker {
            if keystroke.key == "escape" {
                self.accent_picker = false;
                cx.notify();
            }
            return;
        }

        if self.filter_menu.is_some() && keystroke.key == "escape" {
            self.filter_menu = None;
            cx.notify();
            return;
        }

        if self.history_open {
            if keystroke.key == "escape" {
                self.history_open = false;
                cx.notify();
                return;
            }
        }

        if self.menu.is_some() {
            if keystroke.key == "escape" {
                self.menu = None;
                cx.notify();
            }
            return;
        }

        // the checksum compare field (#122): typing and pasting edit
        // it, Enter or Escape hand the keys back to the listing
        if self.sum_editing {
            match keystroke.key.as_str() {
                "enter" => {
                    self.sum_editing = false;
                    self.sum_field_changed(cx);
                }
                "escape" => self.sum_editing = false,
                "a" if keystroke.modifiers.control || keystroke.modifiers.platform => {
                    self.sum_field.select_all();
                }
                "v" if keystroke.modifiers.control || keystroke.modifiers.platform => {
                    if let Some(item) = cx.read_from_clipboard() {
                        let text = item.text().unwrap_or_default().trim().to_string();
                        self.sum_field.paste(&text);
                        self.sum_field_changed(cx);
                    }
                }
                key => {
                    self.sum_field.key(key, &keystroke);
                }
            }
            cx.notify();
            return;
        }

        if self.path_editing {
            match keystroke.key.as_str() {
                "enter" => self.commit_path_edit(cx),
                "escape" => self.cancel_path_edit(cx),
                // fish-style cycling: the ghost flips to the next
                // match, the typed text never moves
                "tab" => {
                    if !self.path_matches.is_empty() {
                        self.path_match_ix =
                            (self.path_match_ix + 1) % self.path_matches.len();
                        self.refresh_path_ghost();
                        cx.notify();
                    }
                }
                // at the end of the line the right arrow (and an
                // already-there End) lands the ghost; the catch-all
                // keeps them moving the caret otherwise
                "right" | "end"
                    if !keystroke.modifiers.control
                        && !keystroke.modifiers.alt
                        && !keystroke.modifiers.platform
                        && self.path_ghost_landable() =>
                {
                    self.accept_path_suggestion(cx)
                }
                "a" if keystroke.modifiers.control || keystroke.modifiers.platform => {
                    self.path_field.select_all();
                    cx.notify();
                }
                "v" if keystroke.modifiers.control || keystroke.modifiers.platform => {
                    if let Some(item) = cx.read_from_clipboard() {
                        // a path is one line
                        let text = item
                            .text()
                            .unwrap_or_default()
                            .trim_matches(|c: char| c == '\r' || c == '\n')
                            .to_string();
                        self.path_field.paste(&text);
                        self.refresh_path_matches();
                        cx.notify();
                    }
                }
                key => {
                    if self.path_field.key(key, &keystroke) {
                        self.refresh_path_matches();
                    }
                    cx.notify();
                }
            }
            return;
        }

        let tab = self.tab_mut();

        if tab.renaming.is_some() {
            match keystroke.key.as_str() {
                "enter" => self.commit_rename(cx),
                "escape" => {
                    tab.renaming = None;
                    cx.notify();
                }
                "a" if keystroke.modifiers.control || keystroke.modifiers.platform => {
                    tab.rename_field.select_all();
                    cx.notify();
                }
                "v" if keystroke.modifiers.control || keystroke.modifiers.platform => {
                    if let Some(item) = cx.read_from_clipboard() {
                        // a file name is one line
                        let text = item
                            .text()
                            .unwrap_or_default()
                            .trim_matches(|c: char| c == '\r' || c == '\n')
                            .to_string();
                        tab.rename_field.paste(&text);
                        cx.notify();
                    }
                }
                key => {
                    tab.rename_field.key(key, &keystroke);
                    cx.notify();
                }
            }
            return;
        }

        match keystroke.key.as_str() {
            "enter" if keystroke.modifiers.alt => self.toggle_inspector(cx),
            "enter" => self.open_selection(cx),
            // space: Quick Look over the cursor entry (route_key's
            // rung owns it once open)
            "space" => self.toggle_quicklook(cx),
            // Backspace edits the filter while one is active, otherwise
            // it goes to the parent directory
            "backspace" => {
                if filtering {
                    self.filter.pop();
                    self.filter_changed(cx);
                } else {
                    self.go_up(cx);
                }
            }
            "escape" => {
                if filtering {
                    self.filter.clear();
                    self.filter_changed(cx);
                } else {
                    tab.selection.clear();
                    tab.cursor = None;
                    self.disarm();
                    cx.notify();
                }
            }
            "delete" if keystroke.modifiers.shift => self.delete_selection(cx),
            "delete" => self.trash_selection(cx),
            // the keys modal, from the listing too (F1, help's key)
            "f1" => {
                self.keys_modal = true;
                cx.notify();
            }
            "f2" => self.start_rename(cx),
            // path bar: type a location instead of clicking crumbs
            "l" if keystroke.modifiers.control => self.start_path_edit(cx),
            "f6" => self.start_path_edit(cx),
            // tab cycling, browser style
            "tab" if keystroke.modifiers.control && keystroke.modifiers.shift => {
                self.cycle_tab(-1, cx)
            }
            "tab" if keystroke.modifiers.control => self.cycle_tab(1, cx),
            "home" if keystroke.modifiers.alt => {
                let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
                self.load_source(Source::Dir(home), cx);
            }
            // manual refresh; the watcher usually beats you to it
            "f5" => {
                let show_hidden = self.show_hidden;
                self.tab_mut().reload(show_hidden);
                self.filter_changed(cx);
                self.status = "refreshed".into();
                cx.notify();
            }

            "left" if keystroke.modifiers.alt => self.go_back(cx),
            "right" if keystroke.modifiers.alt => self.go_forward(cx),
            "up" if keystroke.modifiers.alt => self.go_up(cx),
            "left" if keystroke.modifiers.control => self.go_back(cx),
            "right" if keystroke.modifiers.control => self.go_forward(cx),
            "up" if keystroke.modifiers.control => self.go_up(cx),
            "down" => {
                let per_line = self.grid_per_line();
                if per_line > 1 {
                    self.move_cursor_grid(0, 1, per_line, cx)
                } else {
                    self.move_cursor(1, cx)
                }
            }
            "up" => {
                let per_line = self.grid_per_line();
                if per_line > 1 {
                    self.move_cursor_grid(0, -1, per_line, cx)
                } else {
                    self.move_cursor(-1, cx)
                }
            }
            "left" => {
                let per_line = self.grid_per_line();
                if per_line > 1 {
                    self.move_cursor_grid(-1, 0, per_line, cx)
                }
            }
            "right" => {
                let per_line = self.grid_per_line();
                if per_line > 1 {
                    self.move_cursor_grid(1, 0, per_line, cx)
                }
            }
            "home" => {
                let first = self.visible_indices().first().copied();
                if let Some(entry_ix) = first {
                    self.jump_cursor(entry_ix, cx);
                }
            }
            "end" => {
                let last = self.visible_indices().iter().next_back().copied();
                if let Some(entry_ix) = last {
                    self.jump_cursor(entry_ix, cx);
                }
            },
            "a" if keystroke.modifiers.control => {
                tab.selection = tab.entries.iter().map(|e| e.key.clone()).collect();
                cx.notify();
            }
            "c" if keystroke.modifiers.control && !keystroke.modifiers.shift => {
                self.copy_selection(cx)
            }
            "c" if keystroke.modifiers.control && keystroke.modifiers.shift => {
                self.copy_paths_to_system(false, cx)
            }
            "x" if keystroke.modifiers.control => self.cut_selection(cx),
            "v" if keystroke.modifiers.control => self.paste(cx),
            "z" if keystroke.modifiers.control => self.undo_last(cx),
            "t" if keystroke.modifiers.control => self.new_tab(cx),
            "w" if keystroke.modifiers.control => {
                let active = self.active;
                self.close_tab(active, cx);
            }
            "h" if keystroke.modifiers.control && !keystroke.modifiers.shift => {
                self.toggle_hidden(cx)
            }
            "1" if keystroke.modifiers.control => self.set_view_mode(ViewMode::List, cx),
            "2" if keystroke.modifiers.control => self.set_view_mode(ViewMode::Icons, cx),
            "=" | "+" if keystroke.modifiers.control => self.zoom_in(cx),
            "-" | "_" if keystroke.modifiers.control => self.zoom_out(cx),
            "0" if keystroke.modifiers.control => self.zoom_reset(cx),
            "n" if keystroke.modifiers.control && keystroke.modifiers.shift => {
                self.new_folder(cx)
            }
            "n" if keystroke.modifiers.control && keystroke.modifiers.alt => {
                self.new_file(cx)
            }
            // bare single characters feed the type-in filter; shift is
            // allowed (uppercase), everything else filters it out
            _ if !keystroke.modifiers.control
                && !keystroke.modifiers.alt
                && !keystroke.modifiers.platform
                && !keystroke.modifiers.function
                && keystroke.key.chars().count() == 1
                && !keystroke.key.chars().all(|ch| ch.is_control()) =>
            {
                self.filter.push_str(&keystroke.key);
                self.filter_changed(cx);
            }
            _ => {}
        }
    }

    pub(super) fn move_cursor(&mut self, step: isize, cx: &mut Context<Self>) {
        let visible = self.visible_indices();
        if visible.is_empty() {
            return;
        }
        let current_pos = self
            .tab()
            .cursor
            .and_then(|ix| visible.iter().position(|&v| v == ix));
        let next_pos = match current_pos {
            Some(pos) => (pos as isize + step).clamp(0, visible.len() as isize - 1) as usize,
            None => 0,
        };
        self.focus_visible(visible, next_pos, cx);
    }

    /// Cells per grid row from the last paint; 0 when unknown.
    pub(super) fn grid_per_line(&self) -> usize {
        if self.tab().view_mode != ViewMode::Icons {
            return 0;
        }
        self.grid_shape(usize::MAX).0
    }

    /// The icon grid's shape from the pinned cell geometry (112-wide
    /// cells, 4 gap, 8 pad, scaled): cells per line and the listing's
    /// row count. Deterministic, so keyboard navigation, the window
    /// math, and the rubber band's hit test all read the same numbers
    /// instead of paint-time feedback.
    pub(super) fn grid_shape(&self, count: usize) -> (usize, usize) {
        let pad = 8. * self.scale;
        let cell = (112. + 4.) * self.scale;
        let w = f32::from(self.list_scroll.bounds().size.width);
        let per_line = if w > 2. * pad {
            (((w - 2. * pad) / cell).floor() as usize).max(1)
        } else {
            1
        };
        (per_line, count.div_ceil(per_line))
    }

    /// Scroll the keyboard cursor's row into view. The row's on-screen
    /// bounds come from the last paint (painted_rows), so the fix is a
    /// straight delta against the scroll viewport's own bounds; the
    /// offset's clamp on the next paint absorbs any overshoot. Home
    /// and End land exactly at the top and bottom of the content.
    pub(super) fn scroll_cursor_into_view(&mut self, cx: &mut Context<Self>) {
        let Some(entry_ix) = self.tab().cursor else {
            return;
        };
        let visible = self.visible_indices();
        let Some(pos) = visible.iter().position(|&v| v == entry_ix) else {
            return;
        };
        let view = self.list_scroll.bounds();
        if view.size.width <= px(0.) || view.size.height <= px(0.) {
            return;
        }
        let mut offset = self.list_scroll.offset();
        if pos == 0 {
            offset = point(px(0.), px(0.));
        } else if pos + 1 == visible.len() {
            offset.y = -self.list_scroll.max_offset().y;
        } else if let Some(row) = self
            .painted_rows
            .lock()
            .ok()
            .and_then(|rows| rows.get(pos - self.list_window_start.load(Ordering::Relaxed)).copied())
        {
            let view_top: f32 = view.origin.y.into();
            let view_bottom = view_top + f32::from(view.size.height);
            let row_top: f32 = row.origin.y.into();
            let row_bottom = row_top + f32::from(row.size.height);
            let mut moved = 0.0f32;
            if row_top < view_top {
                moved = view_top - row_top;
            } else if row_bottom > view_bottom {
                moved = view_bottom - row_bottom;
            }
            if moved == 0.0 {
                return;
            }
            offset.y += px(moved);
        } else {
            // the cursor row is not painted this frame: a jump far
            // outside the window lands on the estimated pitch, and the
            // window already includes the cursor, so the next paint
            // corrects with real bounds
            let y = match self.tab().view_mode {
                ViewMode::Icons => {
                    let per_line = self.grid_per_line().max(1);
                    (pos / per_line) as f32 * (116. + 4.) * self.scale
                }
                ViewMode::List => pos as f32 * LIST_ROW_PITCH * self.scale,
            };
            offset.y = -px(y).min(self.list_scroll.max_offset().y);
        }
        self.list_scroll.set_offset(offset);
        cx.notify();
    }

    /// Grid navigation for icon view. Horizontal steps stay inside the
    /// row; vertical steps jump a full row and clamp at the ends.
    pub(super) fn move_cursor_grid(
        &mut self,
        d_col: isize,
        d_row: isize,
        per_line: usize,
        cx: &mut Context<Self>,
    ) {
        let visible = self.visible_indices();
        if visible.is_empty() {
            return;
        }
        let next_pos = match self
            .tab()
            .cursor
            .and_then(|ix| visible.iter().position(|&v| v == ix))
        {
            Some(pos) => {
                if d_row == 0 {
                    let col = (pos % per_line) as isize + d_col;
                    if col < 0 || col as usize >= per_line {
                        return;
                    }
                    let next = (pos / per_line) * per_line + col as usize;
                    // a partial last row's phantom cells: the column
                    // exists in the grid's shape but not in the listing
                    if next >= visible.len() {
                        return;
                    }
                    next
                } else {
                    (pos as isize + d_row * per_line as isize)
                        .clamp(0, visible.len() as isize - 1) as usize
                }
            }
            None => 0,
        };
        self.focus_visible(visible, next_pos, cx);
    }

    /// Put the cursor on `visible[target]`, selecting just that entry.
    pub(super) fn focus_visible(
        &mut self,
        visible: std::sync::Arc<Vec<usize>>,
        target: usize,
        cx: &mut Context<Self>,
    ) {
        let entry_ix = visible[target];
        let tab = self.tab_mut();
        tab.cursor = Some(entry_ix);
        let key = tab.entries[entry_ix].key.clone();
        tab.selection.clear();
        tab.selection.insert(key);
        cx.notify();
        self.scroll_cursor_into_view(cx);
    }

    /// Home/End: jump to first/last entry. A no-op on an empty listing.
    pub(super) fn jump_cursor(&mut self, ix: usize, cx: &mut Context<Self>) {
        if self.tab().entries.is_empty() {
            return;
        }
        let tab = self.tab_mut();
        let ix = ix.min(tab.entries.len() - 1);
        tab.cursor = Some(ix);
        let key = tab.entries[ix].key.clone();
        tab.selection.clear();
        tab.selection.insert(key);
        cx.notify();
        self.scroll_cursor_into_view(cx);
    }

    pub(super) fn handle_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        self.route_key(event, cx);
    }

    /// The keybindings modal: the audited cheat sheet in two columns.
    /// Escape (route_key) or a click outside the card closes it.
    pub(super) fn keys_overlay(&self, cx: &mut Context<Self>) -> Option<Div> {
        if !self.keys_modal {
            return None;
        }
        let (left, right) = key_columns();
        let column = |tag: &str, rows: &'static [(&'static str, &'static str)]| {
            div().flex_1().flex().flex_col().gap_0p5().children(
                rows.iter().enumerate().map(|(ix, (key, action))| {
                    div()
                        .id(format!("keys-{tag}-{ix}"))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .py_px()
                        .text_size(px(12.))
                        .child(div().flex_none().text_color(theme::text()).child(*key))
                        .child(
                            div()
                                .truncate()
                                .text_right()
                                .text_color(theme::text_dim())
                                .child(*action),
                        )
                }),
            )
        };
        Some(
            div()
                .absolute()
                .inset_0()
                .occlude()
                .flex()
                .items_center()
                .justify_center()
                .bg(rgba(0x00000066))
                // a click outside the card closes it
                .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                    this.keys_modal = false;
                    cx.notify();
                }))
                .child(
                    div()
                        .w(px(640.))
                        .flex()
                        .flex_col()
                        .gap_3()
                        .p_4()
                        .rounded_md()
                        .bg(theme::sidebar())
                        .border_1()
                        .border_color(theme::border())
                        // clicks inside the card must not fall through
                        // to the catcher above
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .child(
                                    div()
                                        .text_size(px(13.))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme::text())
                                        .child("Keybindings"),
                                )
                                .child(
                                    div()
                                        .id("keys-close")
                                        .px_2()
                                        .cursor_pointer()
                                        .text_size(px(13.))
                                        .text_color(theme::text_dim())
                                        .hover(|this| this.text_color(theme::text()))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.keys_modal = false;
                                            cx.notify();
                                        }))
                                        .child("×"),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .gap_5()
                                .child(column("l", left))
                                .child(column("r", right)),
                        ),
                ),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_columns_cover_every_hint() {
        let (left, right) = key_columns();
        assert!(!left.is_empty() && !right.is_empty());
        assert_eq!(left.len() + right.len(), KEY_HINTS.len());
        // no row leaks between columns
        assert!(left.iter().all(|row| !right.contains(row)));
        // every row is populated
        assert!(KEY_HINTS
            .iter()
            .all(|(key, action)| !key.is_empty() && !action.is_empty()));
    }

    #[test]
    fn grid_right_arrow_at_a_partial_last_row_stays_put() {
        // the field report: deleting files shrank the icon grid, and
        // the right arrow's horizontal step still counted the last
        // row's missing columns, so the index went one past the
        // listing's end (three crashes in the journal, each the
        // instant before a relaunch).
        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(icons::Assets),
        );
        // 7 entries at 4 per line: the last row holds three, so
        // right from its middle cell reads a phantom fourth
        let dir = std::env::temp_dir()
            .join(format!("koguma-ux-grid-partial-{}", std::process::id()))
            .join("dir");
        fs::create_dir_all(&dir).unwrap();
        for i in 0..7 {
            fs::write(dir.join(format!("f{i}.txt")), "x").unwrap();
        }
        let mut window = open_browser(&mut app, &dir);
        window.update(|browser, _, cx| {
            use crate::browser::ViewMode;
            browser.tab_mut().view_mode = ViewMode::Icons;
            browser.jump_cursor(6, cx);
            browser.move_cursor_grid(1, 0, 4, cx);
            assert_eq!(
                browser.tab().cursor,
                Some(6),
                "right past a partial row's end must stay put"
            );
        });
        // a one-entry grid's single right arrow was the same crash
        // at len 1
        let one = std::env::temp_dir()
            .join(format!("koguma-ux-grid-single-{}", std::process::id()))
            .join("dir");
        fs::create_dir_all(&one).unwrap();
        fs::write(one.join("only.txt"), "x").unwrap();
        let mut window = open_browser(&mut app, &one);
        window.update(|browser, _, cx| {
            use crate::browser::ViewMode;
            browser.tab_mut().view_mode = ViewMode::Icons;
            browser.jump_cursor(0, cx);
            browser.move_cursor_grid(1, 0, 4, cx);
            assert_eq!(browser.tab().cursor, Some(0));
            // left past the row's start was already guarded, but pin it
            browser.move_cursor_grid(-1, 0, 4, cx);
            assert_eq!(browser.tab().cursor, Some(0));
        });
        let _ = fs::remove_dir_all(dir.parent().unwrap());
        let _ = fs::remove_dir_all(one.parent().unwrap());
    }
}
