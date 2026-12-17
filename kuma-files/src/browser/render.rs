//! Drawing the browser: the window layout, list rows and icon cells,
//! the tab bar and sort header, and the windowing that builds only the
//! rows on screen.

use super::*;

/// A hidden file, by the Unix rule: its name starts with a dot.
pub(super) fn is_hidden(name: &str) -> bool {
    name.starts_with('.')
}

/// The list row's estimated pitch (content height plus the row gap),
/// scaled: the windowing math's unit. Real heights come from paint;
/// the estimate only chooses which rows build and how tall the
/// window's stand-in spacers are, where a few percent of error costs
/// a hair of scrollbar width and nothing else. The window margin
/// absorbs the rest.
pub(super) const LIST_ROW_PITCH: f32 = 28.;

impl Render for Browser {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.arm_watcher();
        self.auto_dock(window);
        self.sync_sel_video(cx);
        self.sync_checksum();
        // the Quick Look video's present tick runs at the head of
        // every draw pass: due frames land in the slot before this
        // pass's tree reads it, and the compositor frame callback
        // keeps the loop armed while a video plays (notify-only, so
        // the pump never runs inside a held entity update)
        if self.quicklook.is_some() {
            videopane::pump(self, cx);
            // playing: the loop feeds itself. A scrub while paused
            // also arms: its landing frame arrives asynchronously
            // and must pump without a resume
            if self.ql_video.as_ref().is_some_and(|vid| {
                (!vid.playing && vid.seeking.is_some()) || (vid.playing && !vid.ended)
            }) {
                window.request_animation_frame();
            }
        } else if self.ql_fullscreen {
            // the overlay closed without a key handler around (the
            // close button's road, a listing that moved out): the
            // window comes back before the listing's first paint
            self.ql_fullscreen = false;
            window.toggle_fullscreen();
        }
        // this paint's thumb kicks define the wanted set; the pool
        // consults it at pop time, so off-screen queue entries die
        self.thumb_wanted.clear();
        let inspector_docked_bottom = self.inspector_bottom;

        // the info rail follows the cursor entry; keep its preview fed
        // the panel only shows while an entry is selected: the knob
        // says the user wants it, the cursor says there is something
        // to show
        let show_panel = self.inspector && self.tab().cursor.is_some();
        if show_panel {
            let focus = self
                .tab()
                .cursor
                .and_then(|ix| self.tab().entries.get(ix))
                .map(|e| e.key.clone());
            match focus {
                Some(key) => {
                    if self.preview_key.as_ref() != Some(&key) {
                        self.preview_key = Some(key.clone());
                        self.text_preview = None;
                        let entry = self.tab().entries.iter().find(|e| e.key == key).cloned();
                        if let Some(entry) = entry.filter(|e| e.item.is_none()) {
                            if !entry.is_dir
                                && (icons::is_thumbable(&entry.name) || icons::is_epub(&entry.name))
                            {
                                self.request_thumb(entry.path.clone(), entry_stamp(&entry), cx);
                            } else if !entry.is_dir {
                                self.request_text_preview(entry.path.clone(), cx);
                            }
                        }
                    }
                }
                None => {
                    self.preview_key = None;
                    self.text_preview = None;
                }
            }
        }

        // Quick Look owns the preview while open: it follows the
        // cursor entry (flips land here, and so do watcher
        // reshuffles). The rail's feed below keeps running on the
        // same keys and guards, so nothing double-fetches.
        if self.quicklook.is_some() {
            self.sync_quicklook(cx);
        }

        // the titlebar follows the active folder
        let current = self.tab().current_dir().map(Path::to_path_buf);
        if current != self.titled {
            self.titled = current.clone();
            let name = current
                .as_deref()
                .and_then(Path::file_name)
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "Koguma".into());
            window.set_window_title(&format!("Koguma: {name}"));
        }

        // owned so the icon cells can kick off thumbnail decodes (which
        // need &mut self) while iterating; rows keep their entry index
        // so element state and cursor stay entry-keyed. The cell's
        // visible-order position rides along for the icon grid's thumb
        // gating: the paint shows every entry, but only the viewport's
        // neighborhood asks for decodes.
        // the Arc is the cheap copy now: one refcount instead of a
        // deep clone of every path, name, and trash item per frame
        let entries: std::sync::Arc<Vec<Entry>> = self.tab().entries.clone();
        let visible = self.visible_indices();

        // List view is windowed: a 20k listing builds the viewport's
        // neighborhood (plus margin, plus the cursor's row) instead of
        // twenty thousand element trees per frame. The two spacers
        // stand in for the rows above and below the window, so the
        // scroll extent and the scrollbar stay the listing's real
        // size. Icon view windows whole grid rows the same way; its
        // thumbnail decodes are viewport-gated on top of that.
        let pitch = LIST_ROW_PITCH * self.scale;
        let vis_count = visible.len();
        let is_list = self.tab().view_mode == ViewMode::List;
        let (win_start, win_end, grid_per) = match self.tab().view_mode {
            ViewMode::List => {
                let window_height = f32::from(window.viewport_size().height);
                let window = self.list_window(pitch, vis_count, window_height);
                // the cursor is always a real element: keyboard moves
                // land on it the same frame, renames render its field
                let cursor_pos = self
                    .tab()
                    .cursor
                    .and_then(|ix| visible.iter().position(|&v| v == ix));
                let (start, end) = match cursor_pos {
                    Some(pos) => (
                        window.start.min(pos.saturating_sub(4)),
                        window.end.max((pos + 5).min(vis_count)),
                    ),
                    None => (window.start, window.end),
                };
                self.list_window_start.store(start, Ordering::Relaxed);
                (start, end, 0)
            }
            ViewMode::Icons => {
                let (per_line, total_rows) = self.grid_shape(vis_count);
                // the window is whole grid rows: content y of row r is
                // r * (cell + gap), and offset.y (<= 0) is how far the
                // viewport has scrolled into it
                let pitch = (116. + 4.) * self.scale;
                let pad = 8. * self.scale;
                let top_content = f32::from(-self.list_scroll.offset().y);
                let view_h = f32::from(self.list_scroll.bounds().size.height);
                let first = ((top_content - pad) / pitch).floor();
                let first = if first < 0. { 0. } else { first };
                let first = (first as usize).saturating_sub(1);
                let last =
                    (((top_content + view_h - pad) / pitch).ceil() as usize + 1).min(total_rows);
                // the cursor is always a real element: opening the
                // inspector narrows the grid after the scroll landed,
                // and the jumped-to row must survive the re-shape
                let cursor_pos = self
                    .tab()
                    .cursor
                    .and_then(|ix| visible.iter().position(|&v| v == ix));
                let (first, last) = match cursor_pos {
                    Some(pos) => {
                        let row = pos / per_line;
                        (
                            first.min(row.saturating_sub(1)),
                            last.max(row + 2).min(total_rows),
                        )
                    }
                    None => (first, last),
                };
                let start = first * per_line;
                self.list_window_start.store(start, Ordering::Relaxed);
                (start, (last * per_line).min(vis_count), per_line)
            }
        };
        let mut rows: Vec<Stateful<Div>> = Vec::new();
        // the stand-in spacers are a flow-layout device: only the
        // windowed list needs them, the absolute grid sizes itself
        if is_list && win_start > 0 {
            rows.push(
                div()
                    .id("list-window-top")
                    .w_full()
                    .h(px(win_start as f32 * pitch)),
            );
        }
        // the window derives from scroll and cursor state that a
        // listing which just shrank invalidates: a mass trash
        // emptying the directory mid-scroll left a start row past the
        // end of the world and the slice died (the process with it,
        // which reads as "the window closed"). Clamp to what the
        // visible list actually holds.
        let win_start = win_start.min(vis_count);
        let win_end = win_end.min(vis_count).max(win_start);
        #[cfg(test)]
        {
            self.most_built = self.most_built.max(win_end - win_start);
        }
        for (i, &entry_ix) in visible[win_start..win_end].iter().enumerate() {
            let vis_pos = win_start + i;
            let entry = &entries[entry_ix];
            match self.tab().view_mode {
                ViewMode::List => rows.push(self.row(entry_ix, entry, cx)),
                ViewMode::Icons => {
                    let place = (vis_pos % grid_per, vis_pos / grid_per);
                    rows.push(self.icon_cell(entry_ix, vis_pos, place, entry, cx))
                }
            }
        }
        if is_list && win_end < vis_count {
            rows.push(
                div()
                    .id("list-window-bottom")
                    .w_full()
                    .h(px((vis_count - win_end) as f32 * pitch)),
            );
        }

        // the sidebar groups into sections: Home with Recent and
        // Trash at the top, then Places (XDG dirs and bookmarks),
        // Network (network mounts, stale network bookmarks, and the
        // always-present Connect to Server row), and Removable (USB
        // drives and local devices). A header renders only when its
        // section is non-empty, except Network: it always shows.
        // Section rows sit slightly indented under their header.
        let mut top_items: Vec<AnyElement> = Vec::new();
        let mut place_items: Vec<AnyElement> = Vec::new();
        let mut network_items: Vec<AnyElement> = Vec::new();
        let mut removable_items: Vec<AnyElement> = Vec::new();
        for (ix, place) in self.places.iter().enumerate() {
            let row = self.place_row(ix, place, cx).into_any_element();
            match place_section(place) {
                PlaceSection::Top => top_items.push(row),
                PlaceSection::Places => place_items.push(row),
                PlaceSection::Network => network_items.push(row),
                PlaceSection::Removable => removable_items.push(row),
            }
        }
        // drives that aren't mounted, dimmed: a click mounts one Fedora
        // can read, and offers a format for one it can't (#192)
        for drive in self.drives.iter().filter(|d| d.mounts.is_empty()) {
            removable_items.push(self.drive_row(drive, cx).into_any_element());
        }

        let in_trash = self.tab().source == Source::Trash;
        let in_recent = self.tab().source == Source::Recent;
        let recent_row = div()
            .id("place-recent")
            .px_3()
            .py_1()
            .rounded_sm()
            .text_size(px(13.))
            .cursor_pointer()
            .text_color(if in_recent {
                theme::accent()
            } else {
                theme::text_dim()
            })
            .bg(if in_recent {
                theme::row_selected()
            } else {
                theme::clear()
            })
            .hover(|this| this.bg(theme::row_hover()))
            .on_click(cx.listener(|this, _, _, cx| this.open_recent(cx)))
            .flex()
            .items_center()
            .gap_2()
            .child(
                svg()
                    .path("icons/clock.svg")
                    .size(px(14.))
                    .flex_none()
                    .text_color(if in_recent {
                        theme::accent()
                    } else {
                        theme::text_dim()
                    }),
            )
            .child("Recent");
        let trash_row = div()
            .id("place-trash")
            .px_3()
            .py_1()
            .rounded_sm()
            .text_size(px(13.))
            .cursor_pointer()
            .text_color(if in_trash {
                theme::accent()
            } else {
                theme::text_dim()
            })
            .bg(if in_trash {
                theme::row_selected()
            } else {
                theme::clear()
            })
            .hover(|this| this.bg(theme::row_hover()))
            .on_click(cx.listener(|this, _, _, cx| this.open_trash(cx)))
            .flex()
            .items_center()
            .gap_2()
            .child(
                svg()
                    // the full icon while any trash folder holds an item
                    .path(if self.trash_full {
                        "icons/trash_full.svg"
                    } else {
                        "icons/trash.svg"
                    })
                    .size(px(14.))
                    .flex_none()
                    .text_color(if in_trash {
                        theme::accent()
                    } else {
                        theme::text_dim()
                    }),
            )
            .child("Trash");

        let section_header = |label: &'static str| {
            div()
                .px_3()
                .pt_2()
                .pb_1()
                .text_size(px(11.))
                .text_color(theme::text_dim())
                .child(label)
                .into_any_element()
        };
        let connect_row = div()
            .id("connect-server")
            .px_3()
            .py_1()
            .rounded_sm()
            .cursor_pointer()
            .flex()
            .items_center()
            .gap_2()
            .text_size(px(13.))
            .text_color(theme::text_dim())
            .hover(|this| this.bg(theme::row_hover()))
            .on_click(cx.listener(|this, _, _, cx| this.open_connect_dialog(cx)))
            .child(
                svg()
                    .path("icons/plus.svg")
                    .size(px(14.))
                    .flex_none()
                    .text_color(theme::text_dim()),
            )
            .child("Connect Server");
        // the slight indent under a header: rows belong to their
        // section, headers do not
        let indent = |items: Vec<AnyElement>| {
            div()
                .w_full()
                .flex()
                .flex_col()
                .pl(px(6.))
                .children(items)
                .into_any_element()
        };
        let mut sidebar: Vec<AnyElement> = top_items;
        sidebar.push(recent_row.into_any_element());
        sidebar.push(trash_row.into_any_element());
        if !place_items.is_empty() {
            sidebar.push(section_header("Places"));
            sidebar.push(indent(place_items));
        }
        // the Network section always shows: its tail row is the
        // affordance that gives it something to list, and mounts
        // collect above it
        sidebar.push(section_header("Network"));
        network_items.push(connect_row.into_any_element());
        sidebar.push(indent(network_items));
        if !removable_items.is_empty() {
            sidebar.push(section_header("Removable"));
            sidebar.push(indent(removable_items));
        }

        let mut tabs: Vec<Stateful<Div>> = Vec::new();
        for ix in 0..self.tabs.len() {
            tabs.push(self.tab_bar_row(ix, cx));
        }

        let error_status = self.status.contains("failed") || self.status.contains("cannot");
        let purge_armed = self
            .purge_armed
            .as_ref()
            .is_some_and(|(armed, _)| armed.elapsed() <= PURGE_ARM);
        let delete_armed = self
            .delete_armed
            .as_ref()
            .is_some_and(|(armed, _)| armed.elapsed() <= PURGE_ARM);

        let status_text = if self.busy {
            self.progress.clone()
        } else if purge_armed {
            "press Delete again to purge permanently (no undo)".into()
        } else if delete_armed {
            "press Shift+Delete again to delete permanently (no undo)".into()
        } else {
            self.status.clone()
        };

        // the volume this tab sits on: refresh free space in the
        // background whenever navigation lands somewhere new
        if matches!(self.tab().source, Source::Dir(_)) {
            self.request_free_space(cx);
        }
        let free_text = self
            .free_space
            .as_ref()
            .filter(|(dir, _)| Some(dir.as_path()) == self.tab().current_dir())
            .map(|(_, bytes)| format!("{} free", human_size(*bytes)));
        let status_color = if error_status {
            theme::error()
        } else if self.busy || purge_armed || delete_armed {
            theme::accent()
        } else {
            theme::text_dim()
        };

        // what the keyboard cursor sits on: name, size, age
        let cursor_info = self
            .tab()
            .cursor
            .and_then(|ix| self.tab().entries.get(ix))
            .map(|entry| {
                let size = entry.size.map(human_size).unwrap_or_else(|| {
                    if entry.is_dir {
                        "folder".into()
                    } else {
                        String::new()
                    }
                });
                let age = entry
                    .modified
                    .map(|secs| relative_time(secs, now_secs()))
                    .unwrap_or_default();
                format!("{} · {} · {}", entry.name, size, age)
            });

        // selection summary: when something is selected, its count and
        // combined byte size ride along in the items cell
        let selected_bytes: u64 = self
            .tab()
            .entries
            .iter()
            .filter(|entry| self.tab().selection.contains(&entry.key))
            .filter_map(|entry| entry.size)
            .sum();
        let deep = self
            .tab()
            .entries
            .iter()
            .filter(|e| e.rel.is_some())
            .count();
        let deep_note = if deep > 0 {
            format!(" (+{deep} in subfolders)")
        } else {
            String::new()
        };
        let items_text = format!(
            "{} items{}, {} selected{}",
            self.tab().entries.len() - deep,
            deep_note,
            self.tab().selection.len(),
            if !self.tab().selection.is_empty() && selected_bytes > 0 {
                format!(", {}", human_size(selected_bytes))
            } else {
                String::new()
            }
        );

        div()
            .size_full()
            .relative()
            .flex()
            .flex_col()
            // the titlebar folds away while the window is tiled: the
            // tile frames the window, and the folder wants the row.
            // niri tells it through the IPC (its xdg tiled states are
            // a CSD hint only); other compositors answer through the
            // states where they send them
            .children(
                (!(kuma_platform::titlebar::window_is_tiled(window) || self.niri_tiled)).then(
                    || {
                        kuma_platform::titlebar::bar(
                            "Koguma".into(),
                            window.window_controls(),
                            kuma_platform::titlebar::TitlebarIcons::default(),
                            kuma_platform::titlebar::TitlebarColors {
                                background: theme::sidebar(),
                                border: theme::border(),
                                title: theme::text_dim(),
                                ink: theme::text_dim(),
                                hover: theme::row_hover(),
                            },
                        )
                    },
                ),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .track_focus(&self.focus)
                    // typing filters the listing before the search banner
                    // shows: the input method's candidates open at the top
                    .child(
                        div()
                            .absolute()
                            .top_0()
                            .left_0()
                            .w_full()
                            .h(px(28.))
                            .children(self.ime_anchor(ime::ImeTarget::Filter, cx)),
                    )
                    .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                        let keystroke = &event.keystroke;
                        // Shift+F10 / the Menu key: context menu at the
                        // keyboard cursor
                        if (keystroke.key == "f10" && keystroke.modifiers.shift)
                            || keystroke.key == "menu"
                        {
                            this.open_cursor_menu(window, cx);
                            return;
                        }
                        // Ctrl+Q closes the window; everything else flows into
                        // the keymap
                        if keystroke.key == "q" && keystroke.modifiers.control {
                            window.remove_window();
                            return;
                        }
                        // F11 fullscreens the window for a video's Quick Look
                        // (the viewers' key); escape unwinds the fullscreen
                        // before it reaches the pane, which would close it
                        if keystroke.key == "f11" && this.ql_video.is_some() {
                            this.quicklook_video_fullscreen(window, cx);
                            return;
                        }
                        if keystroke.key == "escape" && this.ql_fullscreen {
                            this.quicklook_video_fullscreen(window, cx);
                            return;
                        }
                        this.handle_key(event, cx);
                        // Koguma's keys end here: gpui would type a key
                        // again through the input method's handler
                        cx.stop_propagation();
                    }))
                    .bg(theme::bg())
                    .text_color(theme::text())
                    .child(
                        div()
                            .w(px(190.))
                            .h_full()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .p_3()
                            .bg(theme::sidebar())
                            .border_r_1()
                            .border_color(theme::border())
                            .overflow_hidden()
                            .children(sidebar)
                            .child(
                                // push the keys section to the bottom edge
                                div().flex_grow_1(),
                            )
                            .child(self.keys_section(cx))
                            .child(
                                // the version tag: dim, static, the sidebar's
                                // last word
                                div()
                                    .px_3()
                                    .pt_1()
                                    .text_size(px(11.))
                                    .text_color(theme::text_dim())
                                    .child(crate::version_tag()),
                            ),
                    )
                    .child(
                        div()
                            .flex_1()
                            .h_full()
                            .flex()
                            .flex_col()
                            .overflow_hidden()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .px_2()
                                    .border_b_1()
                                    .border_color(theme::border())
                                    .children(tabs)
                                    .child(
                                        div()
                                            .id("tab-new")
                                            .px_2()
                                            .cursor_pointer()
                                            .text_size(px(13.))
                                            .text_color(theme::text_dim())
                                            .hover(|this| this.text_color(theme::text()))
                                            .on_click(
                                                cx.listener(|this, _, _, cx| this.new_tab(cx)),
                                            )
                                            .child("+"),
                                    )
                                    .child(
                                        // double-click anywhere right of the tabs
                                        // opens a new one; a sibling spacer, never a
                                        // handler on this row (parent-first dispatch
                                        // would eat the tabs' own clicks)
                                        div()
                                            .id("tab-bar-empty")
                                            .flex_grow_1()
                                            .min_h(px(8.))
                                            .on_click(cx.listener(
                                                |this, event: &ClickEvent, _, cx| {
                                                    if event.click_count() >= 2 {
                                                        this.new_tab(cx);
                                                    }
                                                },
                                            )),
                                    )
                                    .child(
                                        // the window control: tabs close, the
                                        // window itself closes here (or Ctrl+Q)
                                        div()
                                            .id("window-close")
                                            .px_2()
                                            .h_full()
                                            .flex()
                                            .items_center()
                                            .cursor_pointer()
                                            .text_size(px(13.))
                                            .text_color(theme::text_dim())
                                            .hover(|this| {
                                                this.text_color(theme::error())
                                                    .bg(theme::row_hover())
                                            })
                                            .on_click(cx.listener(|_this, _, window, _| {
                                                window.remove_window();
                                            }))
                                            .child("×"),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_3()
                                    .px_3()
                                    .py_2()
                                    .border_b_1()
                                    .border_color(theme::border())
                                    .text_size(px(13.))
                                    .text_color(theme::text_dim())
                                    .child(
                                        div()
                                            .id("back")
                                            .cursor_pointer()
                                            .hover(|this| this.text_color(theme::text()))
                                            .on_click(
                                                cx.listener(|this, _, _, cx| this.go_back(cx)),
                                            )
                                            .child(
                                                svg()
                                                    .path("icons/arrow_left.svg")
                                                    .size(px(16.))
                                                    .text_color(theme::text_dim()),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .id("forward")
                                            .cursor_pointer()
                                            .hover(|this| this.text_color(theme::text()))
                                            .on_click(
                                                cx.listener(|this, _, _, cx| this.go_forward(cx)),
                                            )
                                            .child(
                                                svg()
                                                    .path("icons/arrow_right.svg")
                                                    .size(px(16.))
                                                    .text_color(theme::text_dim()),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .id("up")
                                            .cursor_pointer()
                                            .hover(|this| this.text_color(theme::text()))
                                            .on_click(cx.listener(|this, _, _, cx| this.go_up(cx)))
                                            .child(
                                                svg()
                                                    .path("icons/arrow_up.svg")
                                                    .size(px(16.))
                                                    .text_color(theme::text_dim()),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .id("new-folder")
                                            .cursor_pointer()
                                            .hover(|this| this.text_color(theme::text()))
                                            .on_click(
                                                cx.listener(|this, _, _, cx| this.new_folder(cx)),
                                            )
                                            .child(
                                                svg()
                                                    .path("icons/folder_add.svg")
                                                    .size(px(16.))
                                                    .text_color(theme::text_dim()),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .id("new-file")
                                            .cursor_pointer()
                                            .hover(|this| this.text_color(theme::text()))
                                            .on_click(
                                                cx.listener(|this, _, _, cx| this.new_file(cx)),
                                            )
                                            .child(
                                                svg()
                                                    .path("icons/square_plus.svg")
                                                    .size(px(16.))
                                                    .text_color(theme::text_dim()),
                                            ),
                                    )
                                    .children(self.snapshot_toolbar_button(cx))
                                    .child(if self.path_editing {
                                        div()
                                            .id("path-edit")
                                            .flex_1()
                                            .min_w_0()
                                            .flex()
                                            .items_center()
                                            .border_1()
                                            .border_color(theme::accent())
                                            .rounded_sm()
                                            .px_1()
                                            .text_color(theme::text())
                                            .relative()
                                            .children(self.ime_anchor(ime::ImeTarget::Path, cx))
                                            .children(input::field_children(
                                                &self.path_field,
                                                false,
                                                true,
                                                "path",
                                            ))
                                    } else {
                                        self.path_crumbs(cx)
                                    })
                                    .child(self.filter_button(cx))
                                    .child(
                                        div()
                                            .id("view-list")
                                            .px_2()
                                            .py_0p5()
                                            .rounded_sm()
                                            .cursor_pointer()
                                            .text_size(px(12.))
                                            .text_color(if self.tab().view_mode == ViewMode::List {
                                                theme::accent()
                                            } else {
                                                theme::text_dim()
                                            })
                                            .bg(if self.tab().view_mode == ViewMode::List {
                                                theme::row()
                                            } else {
                                                theme::clear()
                                            })
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.set_view_mode(ViewMode::List, cx)
                                            }))
                                            .child(
                                                svg()
                                                    .path("icons/list.svg")
                                                    .size(px(14.))
                                                    .text_color(
                                                        if self.tab().view_mode == ViewMode::List {
                                                            theme::accent()
                                                        } else {
                                                            theme::text_dim()
                                                        },
                                                    ),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .id("view-icons")
                                            .px_2()
                                            .py_0p5()
                                            .rounded_sm()
                                            .cursor_pointer()
                                            .text_size(px(12.))
                                            .text_color(
                                                if self.tab().view_mode == ViewMode::Icons {
                                                    theme::accent()
                                                } else {
                                                    theme::text_dim()
                                                },
                                            )
                                            .bg(if self.tab().view_mode == ViewMode::Icons {
                                                theme::row()
                                            } else {
                                                theme::clear()
                                            })
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.set_view_mode(ViewMode::Icons, cx)
                                            }))
                                            .child(
                                                svg()
                                                    .path("icons/grid.svg")
                                                    .size(px(14.))
                                                    .text_color(
                                                        if self.tab().view_mode == ViewMode::Icons {
                                                            theme::accent()
                                                        } else {
                                                            theme::text_dim()
                                                        },
                                                    ),
                                            ),
                                    )
                                    .children(in_trash.then(|| {
                                        let armed = self
                                            .empty_armed
                                            .is_some_and(|armed| armed.elapsed() <= PURGE_ARM);
                                        div()
                                            .id("empty-trash")
                                            .px_2()
                                            .py_0p5()
                                            .rounded_sm()
                                            .cursor_pointer()
                                            .text_size(px(12.))
                                            .text_color(if armed {
                                                theme::error()
                                            } else {
                                                theme::text_dim()
                                            })
                                            .bg(if armed { theme::row() } else { theme::clear() })
                                            // greyed out with nothing to empty (#200)
                                            .when(self.trash_full, |this| {
                                                this.hover(|this| this.text_color(theme::text()))
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.run_menu_action(
                                                            MenuAction::EmptyTrash,
                                                            cx,
                                                        )
                                                    }))
                                            })
                                            .when(!self.trash_full, |this| {
                                                this.cursor_default().opacity(0.5)
                                            })
                                            .child(if armed {
                                                "Are you sure?"
                                            } else {
                                                "Empty Trash"
                                            })
                                    }))
                                    .child(
                                        div()
                                            .id("toggle-hidden")
                                            .cursor_pointer()
                                            .hover(|this| this.text_color(theme::text()))
                                            .on_click(
                                                cx.listener(|this, _, _, cx| {
                                                    this.toggle_hidden(cx)
                                                }),
                                            )
                                            .child(
                                                svg()
                                                    .path(if self.show_hidden {
                                                        "icons/eye.svg"
                                                    } else {
                                                        "icons/eye_off.svg"
                                                    })
                                                    .size(px(16.))
                                                    .text_color(if self.show_hidden {
                                                        theme::accent()
                                                    } else {
                                                        theme::text_dim()
                                                    }),
                                            ),
                                    ),
                            )
                            .children(
                                (!self.filter.is_empty() || self.filter_composing.is_some()).then(
                                    || {
                                        // the search banner: only while a filter is
                                        // live, so the odd two-line rows below it
                                        // explain themselves
                                        let visible = self.visible_indices();
                                        let entries = &self.tab().entries;
                                        let here = visible
                                            .iter()
                                            .filter(|&&ix| entries[ix].rel.is_none())
                                            .count();
                                        let deep =
                                            entries.iter().filter(|e| e.rel.is_some()).count();
                                        let dir_label = self
                                            .tab()
                                            .current_dir()
                                            .and_then(|d| {
                                                d.file_name()
                                                    .map(|n| n.to_string_lossy().into_owned())
                                            })
                                            .unwrap_or_default();
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap_2()
                                            .px_3()
                                            .py_1()
                                            .border_b_1()
                                            .border_color(theme::border())
                                            .bg(theme::row())
                                            .text_size(px(12.))
                                            .text_color(theme::text_dim())
                                            .relative()
                                            .children(self.ime_anchor(ime::ImeTarget::Filter, cx))
                                            .child(div().child("Search"))
                                            .child(
                                                div()
                                                    .text_color(theme::text())
                                                    .flex()
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .child(self.filter.clone())
                                                    .children(self.filter_composing.clone().map(
                                                        |composing| {
                                                            div().underline().child(composing)
                                                        },
                                                    )),
                                            )
                                            .child(div().truncate().child(format!(
                                                "· {here} here, {deep} in subfolders of {dir_label}"
                                            )))
                                            .children(self.searching.then(|| {
                                                div().child(if self.content_search {
                                                    "searching file contents…"
                                                } else {
                                                    "searching subfolders…"
                                                })
                                            }))
                                            .child(div().flex_1())
                                            .child(
                                                div()
                                                    .id("search-content-toggle")
                                                    .px_1()
                                                    .cursor_pointer()
                                                    .text_color(if self.content_search {
                                                        theme::accent()
                                                    } else {
                                                        theme::text_dim()
                                                    })
                                                    .hover(|this| this.text_color(theme::text()))
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.content_search = !this.content_search;
                                                        this.filter_changed(cx);
                                                    }))
                                                    .child(if self.content_search {
                                                        "names + contents"
                                                    } else {
                                                        "names only"
                                                    }),
                                            )
                                            .child(div().child("Esc clears"))
                                            .child(
                                                div()
                                                    .id("search-clear")
                                                    .px_1()
                                                    .cursor_pointer()
                                                    .hover(|this| this.text_color(theme::text()))
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.filter.clear();
                                                        this.filter_changed(cx);
                                                    }))
                                                    .child("×"),
                                            )
                                    },
                                ),
                            )
                            .children(self.filter_row(cx))
                            .children(self.snapshot_banner(cx))
                            // the listing, with the side details pane beside it:
                            // the pane sits under the tab bar and toolbar, the
                            // way the bottom dock sits under the listing
                            .child(
                                div()
                                    .flex()
                                    .flex_1()
                                    .min_h_0()
                                    .min_w_0()
                                    .child(
                                        div().flex().flex_col().flex_1().min_w_0().min_h_0().child(
                                            {
                                                // list flows as rows under sortable headers, icons
                                                // as a wrapping grid. Empty space is a dedicated
                                                // sibling spacer, never a handler on this ancestor:
                                                // bubble dispatch runs parent-first, so an ancestor
                                                // on_click would fire before the rows' own and eat
                                                // their double-clicks. In icon view the spacer also
                                                // starts the rubber band drag.
                                                let s = self.scale;
                                                let list_box = div()
                                                    .id("list")
                                                    .flex_1()
                                                    .min_h_0()
                                                    .overflow_y_scroll()
                                                    .track_scroll(&self.list_scroll)
                                                    .children(self.filter_empty_state(cx));
                                                let clear_on_click = cx.listener(
                                                    |this, event: &ClickEvent, _, cx| {
                                                        if event.click_count() >= 2 {
                                                            this.go_up(cx);
                                                        } else {
                                                            let tab = this.tab_mut();
                                                            tab.selection.clear();
                                                            tab.cursor = None;
                                                            this.disarm();
                                                            cx.notify();
                                                        }
                                                    },
                                                );
                                                match self.tab().view_mode {
                                                    ViewMode::List => {
                                                        let header = self.sort_header(cx);
                                                        let empty_space = div()
                                    .id("list-empty")
                                    .flex_grow_1()
                                    .min_h(px(24.))
                                    .w_full()
                                    .on_click(clear_on_click)
                                    .on_mouse_down(
                                        MouseButton::Right,
                                        cx.listener(|this, event: &MouseDownEvent, _, cx| {
                                            let source = this.tab().source.clone();
                                            this.open_menu(
                                                f32::from(event.position.x),
                                                f32::from(event.position.y),
                                                Self::empty_menu_items(&source),
                                            );
                                            cx.notify();
                                        }),
                                    );
                                                        list_box
                                                            .flex()
                                                            .flex_col()
                                                            .gap_px()
                                                            .p_2()
                                                            .child(header)
                                                            .child(
                                                                // the rows' own container: the
                                                                // prepaint capture needs a plain
                                                                // div (list_box is stateful), and
                                                                // its children are the window's
                                                                // rows in visible order behind
                                                                // the top spacer. The capture
                                                                // skips the spacer, so painted
                                                                // rows stay indexed by visible
                                                                // position
                                                                div()
                                                                    .flex()
                                                                    .flex_col()
                                                                    .gap_px()
                                                                    .on_children_prepainted({
                                                                        let painted_rows = self
                                                                            .painted_rows
                                                                            .clone();
                                                                        let window_start = self
                                                                            .list_window_start
                                                                            .clone();
                                                                        move |children, _, _| {
                                                                            if let Ok(mut rows) =
                                                                                painted_rows.lock()
                                                                            {
                                                                                let skip =
                                                            if window_start.load(Ordering::Relaxed)
                                                                > 0
                                                            {
                                                                1
                                                            } else {
                                                                0
                                                            };
                                                                                *rows = children
                                                                                    .into_iter()
                                                                                    .skip(skip)
                                                                                    .collect();
                                                                            }
                                                                        }
                                                                    })
                                                                    .children(rows),
                                                            )
                                                            .child(empty_space)
                                                    }
                                                    ViewMode::Icons => {
                                                        // a catcher under the grid: in a wrap
                                                        // container a grown spacer only fills its
                                                        // own line, so the open space below the
                                                        // last row must be a real flex_grow child
                                                        // of this column
                                                        let catcher = div()
                                    .id("list-empty")
                                    .flex_grow_1()
                                    .min_h(px(24.))
                                    .w_full()
                                    .on_click(clear_on_click)
                                    .on_mouse_down(
                                        MouseButton::Right,
                                        cx.listener(|this, event: &MouseDownEvent, _, cx| {
                                            let source = this.tab().source.clone();
                                            this.open_menu(
                                                f32::from(event.position.x),
                                                f32::from(event.position.y),
                                                Self::empty_menu_items(&source),
                                            );
                                            cx.notify();
                                        }),
                                    )
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(
                                            |this, event: &MouseDownEvent, _, cx| {
                                                this.rubber_origin = Some(event.position);
                                                this.rubber_current = None;
                                                cx.notify();
                                            },
                                        ),
                                    )
                                    .on_drag(RubberSelect, |_, _, _, cx| {
                                        cx.new(|_| RubberGhost)
                                    })
                                    .on_mouse_up(
                                        MouseButton::Left,
                                        cx.listener(|this, _: &MouseUpEvent, _, cx| {
                                            if this.rubber_current.take().is_some() {
                                                cx.notify();
                                            }
                                        }),
                                    );

                                                        // the selection band, drawn over the grid;
                                                        // hit testing happens against the same
                                                        // pinned geometry at drop
                                                        let overlay = match (
                                                            self.rubber_origin,
                                                            self.rubber_current,
                                                            self.rubber_bounds,
                                                        ) {
                                                            (
                                                                Some(origin),
                                                                Some(current),
                                                                Some(bounds),
                                                            ) => {
                                                                let ax = f32::from(
                                                                    origin.x - bounds.origin.x,
                                                                );
                                                                let ay = f32::from(
                                                                    origin.y - bounds.origin.y,
                                                                );
                                                                let bx = f32::from(
                                                                    current.x - bounds.origin.x,
                                                                );
                                                                let by = f32::from(
                                                                    current.y - bounds.origin.y,
                                                                );
                                                                let (x0, x1) = if ax < bx {
                                                                    (ax, bx)
                                                                } else {
                                                                    (bx, ax)
                                                                };
                                                                let (y0, y1) = if ay < by {
                                                                    (ay, by)
                                                                } else {
                                                                    (by, ay)
                                                                };
                                                                Some(
                                                                    div()
                                                                        .absolute()
                                                                        .left(px(x0))
                                                                        .top(px(y0))
                                                                        .w(px(x1 - x0))
                                                                        .h(px(y1 - y0))
                                                                        .border_1()
                                                                        .border_color(
                                                                            theme::accent(),
                                                                        )
                                                                        .bg(theme::rubber_band()),
                                                                )
                                                            }
                                                            _ => None,
                                                        };

                                                        list_box
                                    .flex()
                                    .flex_col()
                                    .p(px(8. * s))
                                    .relative()
                                    .child({
                                        // the grid canvas: cells are
                                        // absolutely placed on the pinned
                                        // geometry (the rubber band's hit
                                        // math reads the same numbers) and
                                        // the canvas is the listing's full
                                        // row count tall, so the scroll
                                        // extent stays real. Only the
                                        // viewport's rows build as
                                        // elements.
                                        let (_, total_rows) = self.grid_shape(vis_count);
                                        let canvas_h =
                                            total_rows as f32 * (116. + 4.) * self.scale;
                                        div()
                                            .relative()
                                            .flex_none()
                                            .w_full()
                                            .h(px(canvas_h))
                                            .on_children_prepainted({
                                                let painted_rows = self.painted_rows.clone();
                                                move |children, _, _| {
                                                    if let Ok(mut cells) = painted_rows.lock() {
                                                        *cells = children;
                                                    }
                                                }
                                            })
                                            .children(rows)
                                    })
                                    // the band paints after the grid so
                                    // selected-cell backgrounds do not
                                    // cover it; it has no hitbox, so
                                    // clicks pass through to the catcher
                                    .children(overlay)
                                    .child(catcher)
                                    .on_drag_move::<RubberSelect>(cx.listener(
                                        |this, event: &DragMoveEvent<RubberSelect>, _, cx| {
                                            this.rubber_current = Some(event.event.position);
                                            this.rubber_bounds = Some(event.bounds);
                                            this.rubber_ctrl =
                                                event.event.modifiers.control;
                                            cx.notify();
                                        },
                                    ))
                                    .on_drop(cx.listener(|this, _: &RubberSelect, _, cx| {
                                        this.finish_rubber(cx);
                                    }))
                                                    }
                                                }
                                            },
                                        ),
                                    )
                                    .child(if show_panel && !inspector_docked_bottom {
                                        self.inspector_panel(false, cx)
                                    } else {
                                        div()
                                    }),
                            )
                            .child(if show_panel && inspector_docked_bottom {
                                self.inspector_panel(true, cx)
                            } else {
                                div()
                            })
                            .child(
                                div()
                                    .flex()
                                    .justify_between()
                                    .gap_4()
                                    .px_3()
                                    .py_1()
                                    .border_t_1()
                                    .border_color(theme::border())
                                    .text_size(px(12.))
                                    .text_color(status_color)
                                    .child(items_text)
                                    .child(div().flex_1().truncate().child(status_text))
                                    // a running operation can be stopped: the
                                    // flag is honored between ops, entries,
                                    // and copy chunks, so even a 50 GiB paste
                                    // answers within a beat
                                    .when(self.busy, |row| {
                                        row.child(
                                            div()
                                                .id("cancel-ops")
                                                .flex_none()
                                                .px_2()
                                                .text_color(theme::error())
                                                .cursor_pointer()
                                                .hover(|style| style.text_color(theme::accent()))
                                                .on_click(
                                                    cx.listener(|this, _, _, cx| {
                                                        this.cancel_ops(cx)
                                                    }),
                                                )
                                                .child("Cancel"),
                                        )
                                    })
                                    .child(match &cursor_info {
                                        // the info panel shows name, size, and
                                        // age whenever it is open, so the footer
                                        // readout is only for panel-closed use
                                        Some(info) if !show_panel => div()
                                            .flex_none()
                                            .max_w(px(360.))
                                            .text_color(theme::text_dim())
                                            .truncate()
                                            .child(info.clone()),
                                        _ => div(),
                                    })
                                    .child(match &free_text {
                                        Some(text) => div()
                                            .flex_none()
                                            .pl_3()
                                            .text_color(theme::text_dim())
                                            .child(text.clone()),
                                        None => div(),
                                    })
                                    .child(self.history_button(cx)),
                            ),
                    )
                    // overlays paint last so they land on top of the listing:
                    // gpui paints children in tree order and absolute position
                    // does not lift an element above later siblings
                    .children(self.conflict_overlay(cx))
                    .children(self.compress_overlay(cx))
                    .children(self.format_overlay(cx))
                    .children(self.connect_overlay(cx))
                    .children(self.quicklook_overlay(window, cx))
                    .children(self.accent_overlay(cx))
                    .children(self.keys_overlay(cx))
                    .children(self.history_overlay(cx))
                    .children(self.menu_overlay(window, cx)),
            )
    }
}

impl Browser {
    /// The toolbar's snapshot surface: a clock between the creation
    /// buttons and the path bar, present only where the timeline has
    /// something to say (a live folder with snapshots, or a snapshot
    /// view already open, where the menu is the way out). The click
    /// opens a menu of the folder's snapshots, newest first.
    pub(super) fn snapshot_toolbar_button(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        let in_snapshot = matches!(&self.tab().source, Source::Snapshot { .. });
        let has_snapshots = in_snapshot
            || match self.tab().current_dir() {
                Some(dir) => !self.snapshots.snapshots_for(dir).is_empty(),
                None => false,
            };
        if !has_snapshots {
            return None;
        }
        Some(
            div()
                .id("snapshots")
                .cursor_pointer()
                .hover(|this| this.text_color(theme::text()))
                .on_click(cx.listener(|this, event: &ClickEvent, _, cx| {
                    let position = event.position();
                    this.open_snapshot_menu(f32::from(position.x), f32::from(position.y), cx);
                }))
                .child(
                    svg()
                        .path("icons/clock.svg")
                        .size(px(16.))
                        .text_color(if in_snapshot {
                            theme::accent()
                        } else {
                            theme::text_dim()
                        }),
                ),
        )
    }

    /// The strip a snapshot view wears: what moment is being looked
    /// at, that it cannot change, and the one way out. The shape is
    /// the search banner's.
    pub(super) fn snapshot_banner(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let Source::Snapshot { live, id, .. } = &self.tab().source else {
            return None;
        };
        let when = crate::snapshots::humanize(id);
        let folder = live
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| live.display().to_string());
        Some(
            div()
                .flex()
                .items_center()
                .gap_2()
                .px_3()
                .py_1()
                .border_b_1()
                .border_color(theme::border())
                .bg(theme::row())
                .child(
                    svg()
                        .path("icons/clock.svg")
                        .size(px(14.))
                        .text_color(theme::accent()),
                )
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(theme::text_dim())
                        .truncate()
                        .child(format!("Viewing {folder} as it was {when} (read-only)")),
                )
                .child(div().flex_1())
                .child(
                    div()
                        .id("back-to-live")
                        .px_1()
                        .text_size(px(12.))
                        .cursor_pointer()
                        .text_color(theme::accent())
                        .hover(|this| this.text_color(theme::text()))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.run_menu_action(MenuAction::LiveFolder, cx)
                        }))
                        .child("Back to live"),
                )
                .into_any_element(),
        )
    }

    /// The half-open range of visible-order positions the scroll
    /// viewport wants thumbnails for: the rows it shows plus two rows
    /// of margin on each side. `offset_y` is the gpui scroll offset
    /// (negative when scrolled down), `view_height` and `pitch` the
    /// viewport height and the per-cell vertical step, `per_line` the
    /// cells per grid row. An unknown shape (first paint, list view)
    /// ungates everything.
    pub(super) fn thumb_window(
        offset_y: f32,
        view_height: f32,
        pitch: f32,
        per_line: usize,
        count: usize,
    ) -> std::ops::Range<usize> {
        if per_line <= 1 || pitch <= 0.0 || view_height <= 0.0 {
            return 0..count;
        }
        let scrolled_rows = (-offset_y / pitch).max(0.0).floor();
        let shown_rows = (view_height / pitch).ceil();
        let start = scrolled_rows as usize - 2.min(scrolled_rows as usize);
        let end = ((scrolled_rows + shown_rows + 2.0) as usize) * per_line;
        (start * per_line).min(count)..end.min(count)
    }

    /// The list view's window: the viewport's rows plus two rows of
    /// margin on each side, in visible-order positions. The first
    /// frame has no measured viewport, so it goes by the height of the
    /// app's window, which the list always fits in. Never by the whole
    /// listing: 50,000 rows in one frame took 12 seconds and 2 GB.
    pub(super) fn list_window(
        &self,
        pitch: f32,
        count: usize,
        window_height: f32,
    ) -> std::ops::Range<usize> {
        if count == 0 {
            return 0..0;
        }
        let offset_y = f32::from(self.list_scroll.offset().y);
        let measured = f32::from(self.list_scroll.bounds().size.height);
        let view_height = if measured > 0.0 {
            measured
        } else {
            window_height
        };
        let scrolled = (-offset_y / pitch).max(0.0).floor() as usize;
        let shown = (view_height / pitch).ceil() as usize;
        let start = scrolled.saturating_sub(2);
        let end = (scrolled + shown + 2).min(count);
        start..end
    }

    /// Whether the cell at this visible-order position sits inside the
    /// scroll viewport's thumbnail window. Reads the tracked scroll
    /// handle and the grid shape from the last paint.
    pub(super) fn thumb_window_contains(&self, vis_pos: usize) -> bool {
        let offset_y = f32::from(self.list_scroll.offset().y);
        let view_height = f32::from(self.list_scroll.bounds().size.height);
        let pitch = 120. * self.scale;
        let per_line = self.grid_per_line();
        Self::thumb_window(offset_y, view_height, pitch, per_line, usize::MAX).contains(&vis_pos)
    }

    /// Mark a list row or icon cell (#127): a hidden file is drawn at
    /// half strength, and a cut file gets a dashed outline until it is
    /// pasted. Every row and cell has the 1px border, clear unless the
    /// file is cut, so marking one never moves anything.
    fn mark_cut_and_hidden(&self, element: Stateful<Div>, entry: &Entry) -> Stateful<Div> {
        let cut = self.cut_paths.contains(&entry.path);
        element
            .border_1()
            .border_color(if cut {
                theme::text_dim()
            } else {
                theme::clear()
            })
            .when(cut, |this| this.border_dashed())
            .when(is_hidden(&entry.name), |this| this.opacity(0.5))
    }

    pub(super) fn row(&self, ix: usize, entry: &Entry, cx: &mut Context<Self>) -> Stateful<Div> {
        let s = self.scale;
        let selected = self.tab().selection.contains(&entry.key);
        let tab = self.tab();
        let renaming = tab
            .renaming
            .as_ref()
            .is_some_and(|path| *path == entry.path);
        let in_trash = entry.item.is_some();
        let entry_key = entry.key.clone();
        let entry_path = entry.path.clone();
        let size_text = entry.size.map(human_size).unwrap_or_default();
        let menu_key = entry_key.clone();
        let entry_is_dir = entry.is_dir;
        let entry_is_archive = is_archive(&entry.name);

        let mut base = div()
            .id(ix)
            .debug_selector(move || format!("list-row/{ix}"))
            .flex()
            .items_center()
            .justify_between()
            // the 1px border is always there, so a cut row's dashed
            // outline takes no room and nothing shifts
            .px(px(11.))
            .py(px(3.))
            .rounded_sm()
            .text_size(px(14. * s))
            .cursor_pointer()
            .bg(if selected {
                theme::row_selected()
            } else {
                theme::row()
            })
            .map(|row| self.mark_cut_and_hidden(row, entry))
            .hover(|this| this.bg(theme::row_hover()))
            .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                if event.click_count() >= 2 && !in_trash {
                    if let Some(found) = this
                        .tab()
                        .entries
                        .iter()
                        .find(|e| e.path == entry_path)
                        .cloned()
                    {
                        this.open(&found, cx);
                    }
                    return;
                }
                let tab = this.tab_mut();
                if event.modifiers().control {
                    if tab.selection.contains(&entry_key) {
                        tab.selection.remove(&entry_key);
                    } else {
                        tab.selection.insert(entry_key.clone());
                    }
                } else {
                    tab.selection.clear();
                    tab.selection.insert(entry_key.clone());
                }
                tab.cursor = Some(ix);
                this.disarm();
                cx.notify();
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    // Explorer convention: right-click selects the row
                    // unless it is already part of the selection
                    {
                        let tab = this.tab_mut();
                        if !tab.selection.contains(&menu_key) {
                            tab.selection.clear();
                            tab.selection.insert(menu_key.clone());
                        }
                        tab.cursor = Some(ix);
                    }
                    let items = if in_trash {
                        Self::trash_menu_items()
                    } else if this.tab().source == Source::Recent {
                        Self::recent_menu_items()
                    } else if let Source::Snapshot { .. } = &this.tab().source {
                        Self::snapshot_menu_items(entry_is_dir)
                    } else {
                        let bookmarked = Self::dir_is_bookmarked(&menu_key);
                        Self::row_menu_items(
                            entry_is_dir,
                            entry_is_archive,
                            &menu_key,
                            bookmarked,
                            this.clipboard.is_some(),
                        )
                    };
                    this.open_menu(
                        f32::from(event.position.x),
                        f32::from(event.position.y),
                        items,
                    );
                    cx.notify();
                }),
            );

        if in_trash {
            let origin = entry.path.display().to_string();
            base = base
                .drag_over::<DragEntry>(|style, _, _, _| style.bg(theme::drag_over()))
                .on_drop(cx.listener(move |this, _: &ExternalPaths, _, cx| {
                    this.status = "trash rows do not accept drops".into();
                    cx.notify();
                }));
            base = base
                .child(
                    div()
                        .flex_1()
                        .flex()
                        .items_center()
                        .gap_3()
                        .child(self.entry_icon(entry, px(16.)))
                        .child(entry.name.clone())
                        .child(
                            div()
                                .text_size(px(12.))
                                .text_color(theme::text_dim())
                                .truncate()
                                .child(format!("from {}", origin)),
                        ),
                )
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(theme::text_dim())
                        .child(size_text),
                );
            return base;
        }

        let dragged = DragEntry {
            path: entry.path.clone(),
            is_dir: entry.is_dir,
        };
        base = base
            .on_drag(dragged.clone(), |dragged: &DragEntry, position, _, cx| {
                let name = dragged
                    .path
                    .file_name()
                    .map_or_else(|| "unnamed".into(), |n| n.to_string_lossy().into_owned());
                cx.new(|_| Ghost { name, position })
            })
            .external_drag_payload::<DragEntry>(|dragged: &DragEntry, _, _| {
                Some(ExternalDragPayload::Files(FileDragPaths::new([(
                    dragged.path.clone(),
                    dragged.is_dir,
                )])))
            });

        let base = if entry.is_dir {
            let target = entry.clone();
            let target_name = entry.name.clone();
            base.drag_over::<DragEntry>(|style, _, _, _| style.bg(theme::drag_over()))
                .drag_over::<ExternalPaths>(|style, _, _, _| style.bg(theme::drag_over()))
                .on_drop(cx.listener(move |this, dragged: &DragEntry, _, cx| {
                    this.internal_move(dragged, &target, cx);
                }))
                .on_drop(cx.listener(move |this, _paths: &ExternalPaths, _, cx| {
                    this.status = format!(
                        "can't drop onto {target_name}: dropping files from other apps isn't supported yet"
                    );
                    cx.notify();
                }))
        } else {
            base
        };

        let name_child = if renaming {
            // the focused rename editor: highlighted selection, an
            // accent bar for a caret
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .id("rename-box")
                .debug_selector(|| "rename-box".into())
                .border_1()
                .border_color(theme::accent())
                .rounded_sm()
                .px_1()
                .relative()
                .children(self.ime_anchor(ime::ImeTarget::Rename, cx))
                .children(input::field_children(&tab.rename_field, false, true, ""))
        } else if let Some(rel) = &entry.rel {
            // recursive-search hit: name plus where it lives
            div()
                .id("name-deep")
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .justify_center()
                .child(
                    div()
                        .truncate()
                        .text_size(px(13. * s))
                        .child(entry.name.clone()),
                )
                .child(
                    div()
                        .truncate()
                        .text_size(px(11. * s))
                        .text_color(theme::text_dim())
                        .child(
                            entry
                                .hit_line
                                .as_ref()
                                .map_or_else(|| rel.clone(), |line| format!("{rel} · {line}")),
                        ),
                )
        } else {
            div()
                .id("name-plain")
                .flex_1()
                .min_w_0()
                .truncate()
                .child(entry.name.clone())
        };

        let modified_text = entry
            .modified
            .map(|secs| relative_time(secs, now_secs()))
            .unwrap_or_default();

        base.child(self.entry_icon(entry, px(16. * s)))
            .child(name_child)
            .child(
                div()
                    .w(px(60. * s))
                    .flex_none()
                    .text_size(px(12. * s))
                    .text_color(theme::text_dim())
                    .truncate()
                    .child(type_label(entry)),
            )
            .child(
                div()
                    .w(px(72. * s))
                    .flex_none()
                    .text_size(px(12. * s))
                    .text_color(theme::text_dim())
                    .text_right()
                    .child(size_text),
            )
            .child(
                div()
                    .w(px(110. * s))
                    .flex_none()
                    .text_size(px(12. * s))
                    .text_color(theme::text_dim())
                    .text_right()
                    .truncate()
                    .child(modified_text),
            )
    }

    /// The tinted type icon for an entry, at any size.
    pub(super) fn entry_icon(&self, entry: &Entry, size: Pixels) -> AnyElement {
        // a sniffed mime outranks the name: an extensionless png is
        // an image to the eyes, not a generic file
        let icon_path = entry
            .mime
            .map(icon_for_mime)
            .unwrap_or_else(|| icons::icon_path_for(&entry.name, entry.is_dir));
        let color = match icons::ink_for(icon_path) {
            icons::IconInk::Folder => theme::accent(),
            icons::IconInk::Doc => theme::text(),
            icons::IconInk::Plain => theme::text_dim(),
        };
        svg()
            .path(icon_path)
            .size(size)
            .flex_none()
            .text_color(color)
            .into_any_element()
    }

    /// One cell in the icon grid: preview (thumbnail when decodable),
    /// name underneath.
    pub(super) fn icon_cell(
        &mut self,
        ix: usize,
        vis_pos: usize,
        place: (usize, usize),
        entry: &Entry,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        // pinned, scaled geometry: 8 pad + 80 preview + 4 gap + 16 name
        // + 8 pad = 116; the rubber band's hit math depends on this
        let s = self.scale;
        let selected = self.tab().selection.contains(&entry.key);
        let entry_key = entry.key.clone();
        let entry_path = entry.path.clone();
        let menu_key = entry_key.clone();
        let entry_is_dir = entry.is_dir;
        let entry_is_archive = is_archive(&entry.name);
        let in_trash = entry.item.is_some();
        let renaming = self
            .tab()
            .renaming
            .as_ref()
            .is_some_and(|path| *path == entry.path);
        let rename_box = renaming.then(|| {
            let tab = self.tab();
            let (before, selected, after) = input::spans(&tab.rename_field, false);
            (before, selected, tab.rename_field.composing.clone(), after)
        });

        // thumbnails only for local image files: trash entries point at
        // paths that no longer exist. Decodes are asked for only by the
        // viewport's neighborhood (thumb_window, below): the paint shows
        // every entry, but queuing a decode per cell in a ten-thousand
        // image folder would keep the pool busy forever on cells the
        // user may never scroll to. Cells outside the window keep any
        // thumb the cache still holds, so a slow scroll never flickers.
        let show_thumb = !in_trash
            && !entry.is_dir
            && (icons::is_thumbable(&entry.name) || icons::is_epub(&entry.name));
        let thumb = if show_thumb {
            if self.thumb_window_contains(vis_pos) {
                self.request_thumb(entry.path.clone(), entry_stamp(entry), cx);
            }
            self.thumb_hit(entry)
        } else {
            None
        };

        let preview: AnyElement = match thumb {
            Some(render) => img(ImageSource::Render(render))
                .size(px(76. * s))
                .object_fit(ObjectFit::Contain)
                .into_any_element(),
            None => {
                let (icon, ink) = if in_trash {
                    let icon = icons::icon_path_for(&entry.name, entry.is_dir);
                    (icon, icons::ink_for(icon))
                } else if show_thumb {
                    ("icons/image.svg", icons::IconInk::Plain)
                } else {
                    let icon = icons::icon_path_for(&entry.name, entry.is_dir);
                    (icon, icons::ink_for(icon))
                };
                let color = match ink {
                    icons::IconInk::Folder => theme::accent(),
                    icons::IconInk::Doc => theme::text(),
                    icons::IconInk::Plain => theme::text_dim(),
                };
                svg()
                    .path(icon)
                    .size(px(if entry.is_dir { 56. * s } else { 44. * s }))
                    .text_color(color)
                    .into_any_element()
            }
        };

        div()
            .id(ix)
            .debug_selector(move || format!("grid-cell/{ix}"))
            .absolute()
            .left(px(place.0 as f32 * (112. + 4.) * s))
            .top(px(place.1 as f32 * (116. + 4.) * s))
            .w(px(112. * s))
            .h(px(116. * s))
            .flex()
            .flex_col()
            .items_center()
            .gap(px(4. * s))
            // 1px less padding for the border every cell has, so the
            // pinned geometry above still holds
            .p(px(8. * s - 1.))
            .rounded_sm()
            .cursor_pointer()
            .bg(if selected {
                theme::row_selected()
            } else {
                theme::clear()
            })
            .map(|cell| self.mark_cut_and_hidden(cell, entry))
            .hover(|this| this.bg(theme::row_hover()))
            .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                if event.click_count() >= 2 && !in_trash {
                    if let Some(found) = this
                        .tab()
                        .entries
                        .iter()
                        .find(|e| e.path == entry_path)
                        .cloned()
                    {
                        this.open(&found, cx);
                    }
                    return;
                }
                let tab = this.tab_mut();
                if event.modifiers().control {
                    if tab.selection.contains(&entry_key) {
                        tab.selection.remove(&entry_key);
                    } else {
                        tab.selection.insert(entry_key.clone());
                    }
                } else {
                    tab.selection.clear();
                    tab.selection.insert(entry_key.clone());
                }
                tab.cursor = Some(ix);
                this.disarm();
                cx.notify();
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    // Explorer convention: right-click selects the cell
                    // unless it is already part of the selection
                    {
                        let tab = this.tab_mut();
                        if !tab.selection.contains(&menu_key) {
                            tab.selection.clear();
                            tab.selection.insert(menu_key.clone());
                        }
                        tab.cursor = Some(ix);
                    }
                    let items = if in_trash {
                        Self::trash_menu_items()
                    } else if this.tab().source == Source::Recent {
                        Self::recent_menu_items()
                    } else if let Source::Snapshot { .. } = &this.tab().source {
                        Self::snapshot_menu_items(entry_is_dir)
                    } else {
                        let bookmarked = Self::dir_is_bookmarked(&menu_key);
                        Self::row_menu_items(
                            entry_is_dir,
                            entry_is_archive,
                            &menu_key,
                            bookmarked,
                            this.clipboard.is_some(),
                        )
                    };
                    this.open_menu(
                        f32::from(event.position.x),
                        f32::from(event.position.y),
                        items,
                    );
                    cx.notify();
                }),
            )
            .on_drag(
                DragEntry {
                    path: entry.path.clone(),
                    is_dir: entry.is_dir,
                },
                |dragged: &DragEntry, position, _, cx| {
                    let name = dragged
                        .path
                        .file_name()
                        .map_or_else(|| "unnamed".into(), |n| n.to_string_lossy().into_owned());
                    cx.new(|_| Ghost { name, position })
                },
            )
            .external_drag_payload::<DragEntry>(|dragged: &DragEntry, _, _| {
                Some(ExternalDragPayload::Files(FileDragPaths::new([(
                    dragged.path.clone(),
                    dragged.is_dir,
                )])))
            })
            .child(
                div()
                    .h(px(80. * s))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(preview),
            )
            .child(
                if let Some((before, selected, composing, after)) = rename_box {
                    // the rename edit box, same as the list row's
                    div()
                        .id("rename-box")
                        .debug_selector(|| "rename-box".into())
                        .w_full()
                        .flex()
                        .h(px(16. * s))
                        .border_1()
                        .border_color(theme::accent())
                        .rounded_sm()
                        .px_1()
                        .text_size(px(12. * s))
                        .overflow_hidden()
                        .relative()
                        .children(self.ime_anchor(ime::ImeTarget::Rename, cx))
                        .children(input::span_children(
                            &before,
                            selected,
                            composing.as_deref(),
                            &after,
                            true,
                            "",
                        ))
                } else if entry.rel.is_some() {
                    // deep search hit: a second dim line under the name
                    div()
                        .id("tile-name-deep")
                        .w_full()
                        .flex()
                        .flex_col()
                        .items_center()
                        .child(
                            div()
                                .h(px(16. * s))
                                .text_size(px(12. * s))
                                .line_height(relative(1.3))
                                .overflow_hidden()
                                .text_center()
                                .truncate()
                                .child(entry.name.clone()),
                        )
                        .child(
                            div()
                                .text_size(px(10. * s))
                                .text_color(theme::text_dim())
                                .overflow_hidden()
                                .text_center()
                                .truncate()
                                .child(entry.rel.clone().unwrap_or_default()),
                        )
                } else {
                    div()
                        .id("tile-name")
                        .h(px(16. * s))
                        .w_full()
                        .text_size(px(12. * s))
                        .line_height(relative(1.3))
                        .overflow_hidden()
                        .text_center()
                        .truncate()
                        .child(entry.name.clone())
                },
            )
    }

    /// The details header for list view: click a column to sort, click
    /// again to flip. Directories stay first in every sort.
    pub(super) fn sort_header(&self, cx: &mut Context<Self>) -> Div {
        let s = self.scale;
        let tab = self.tab();
        let arrow = |key: SortKey| {
            if tab.sort_key != key {
                String::new()
            } else if tab.sort_asc {
                " ▲".into()
            } else {
                " ▼".into()
            }
        };
        div()
            .flex()
            .items_center()
            .px_3()
            .py_1()
            .text_size(px(12. * s))
            .text_color(theme::text_dim())
            .child(
                div()
                    .id("sort-name")
                    .flex_1()
                    .cursor_pointer()
                    .hover(|this| this.text_color(theme::text()))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.set_sort(SortKey::Name, cx);
                    }))
                    .child(format!("Name{}", arrow(SortKey::Name))),
            )
            .child(
                div()
                    .id("sort-type")
                    .w(px(60. * s))
                    .flex_none()
                    .cursor_pointer()
                    .hover(|this| this.text_color(theme::text()))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.set_sort(SortKey::Type, cx);
                    }))
                    .child(format!("Type{}", arrow(SortKey::Type))),
            )
            .child(
                div()
                    .id("sort-size")
                    .w(px(72. * s))
                    .flex_none()
                    .text_right()
                    .cursor_pointer()
                    .hover(|this| this.text_color(theme::text()))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.set_sort(SortKey::Size, cx);
                    }))
                    .child(format!("Size{}", arrow(SortKey::Size))),
            )
            .child(
                div()
                    .id("sort-modified")
                    .w(px(110. * s))
                    .flex_none()
                    .text_right()
                    .cursor_pointer()
                    .hover(|this| this.text_color(theme::text()))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.set_sort(SortKey::Modified, cx);
                    }))
                    .child(format!("Modified{}", arrow(SortKey::Modified))),
            )
    }

    pub(super) fn tab_bar_row(&self, ix: usize, cx: &mut Context<Self>) -> Stateful<Div> {
        let label = self.tabs[ix].source.label();
        let active = ix == self.active;
        div()
            .id(format!("tab-{ix}"))
            .flex()
            .items_center()
            .gap_2()
            .px_3()
            .py_1()
            .rounded_t_sm()
            .text_size(px(12.))
            .cursor_pointer()
            .bg(if active { theme::row() } else { theme::clear() })
            .text_color(if active {
                theme::text()
            } else {
                theme::text_dim()
            })
            .hover(|this| this.text_color(theme::text()))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.active = ix;
                this.clear_filters();
                this.refresh_if_stale();
                this.save_state(cx);
                cx.notify();
            }))
            .on_mouse_down(
                MouseButton::Middle,
                cx.listener(move |this, _, _, cx| {
                    this.close_tab(ix, cx);
                }),
            )
            .child(label)
            .child(
                div()
                    .id(format!("tab-close-{ix}"))
                    .cursor_pointer()
                    .text_color(theme::text_dim())
                    .hover(|this| this.text_color(theme::error()))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.close_tab(ix, cx);
                        cx.stop_propagation();
                    }))
                    .child("×"),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hidden_names_start_with_a_dot() {
        assert!(is_hidden(".git"));
        assert!(is_hidden(".editorconfig"));
        assert!(!is_hidden("notes.txt"));
        assert!(!is_hidden("a.b"));
    }

    #[test]
    fn a_shrunk_listing_never_panics_the_windowed_render() {
        // the field report: select all in a directory scrolled part
        // way down, press Delete. The trash emptied the listing while
        // the icon grid's window still started at row 30, and the
        // slice took the process (and the window) down with it.
        let lab = Lab::new("shrink-scroll");
        for i in 0..40 {
            fs::write(lab.dir.join(format!("bulk{i:02}.txt")), "x").unwrap();
        }
        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(icons::Assets),
        );
        let mut window = open_browser(&mut app, &lab.dir);
        window.update(|browser, _, cx| {
            use crate::browser::ViewMode;
            browser.tab_mut().view_mode = ViewMode::Icons;
            // scrolled down a few dozen rows: the grid window's start
            // reads the stale offset once the listing empties
            browser
                .list_scroll
                .set_offset(gpui::point(px(0.), px(-3600.)));
            browser.route_key(&key("ctrl-a"), cx);
            browser.route_key(&key("delete"), cx);
        });
        // the trash lands, the watcher and the op completion both
        // rescan to empty, and the frames between render the window
        app.run_until_parked();
        app.advance_clock(std::time::Duration::from_secs(2));
        app.run_until_parked();
        window.update(|browser, _, _| {
            assert!(
                browser.tab().entries.is_empty(),
                "the listing never emptied"
            );
        });
    }
}

#[cfg(test)]
/// A regression test for the dead-scroll bug: the row above the
/// listing (the flex_1 row wrapping sidebar and folder column) had no
/// min_h_0, so as a flex item in the root column it could not shrink
/// below its content height. The listing grew to its full content
/// height instead of the viewport, nothing overflowed the scroll
/// container, and the wheel did nothing: folders with more rows than
/// fit the window could not be scrolled at all. The minimal control
/// below proves a plain overflow_y_scroll div scrolls in this harness.
#[cfg(test)]
mod browser_scroll_repro {
    use super::*;
    use gpui::point;
    use std::cell::Cell;
    use std::rc::Rc;

    #[test]
    fn list_view_windows_to_the_viewport() {
        // 400 entries: a full build paints 400 row trees a frame; the
        // window builds the viewport's neighborhood plus the cursor's
        // row, and the spacers keep the whole listing reachable
        let dir = std::env::temp_dir().join(format!("koguma-list-window-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        for i in 0..400 {
            fs::write(dir.join(format!("file-{i:03}.txt")), "x").unwrap();
        }

        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(icons::Assets),
        );
        let mut window = app.open_window(|window, cx| Browser::new(Some(dir.clone()), window, cx));
        app.run_until_parked();
        // the first frame goes by the app window's height (no list
        // bounds yet); one repaint later the window math is real
        window.update(|_, _, cx| cx.notify());
        app.run_until_parked();

        window.update(|browser, _, cx| {
            // the state file may have saved icon view: the windowing
            // under test is list view's
            browser.set_view_mode(ViewMode::List, cx);
        });
        app.run_until_parked();

        window.update(|_, window, _| {
            // rows far outside the viewport must not exist as elements
            assert!(
                window.debug_element_bounds("list-row/0").is_some(),
                "the first row starts in view at the top of the listing"
            );
            assert!(
                window.debug_element_bounds("list-row/395").is_none(),
                "rows below the viewport must not be built"
            );
        });

        // jump deep into the listing: the cursor's row becomes a real
        // element and lands inside the viewport
        window.update(|browser, _, cx| {
            let visible = browser.visible_indices();
            let entry_ix = visible[350];
            browser.jump_cursor(entry_ix, cx);
        });
        app.run_until_parked();
        window.update(|_, window, _| {
            let far = window
                .debug_element_bounds("list-row/350")
                .expect("the jumped-to row must be a real element after the jump");
            assert!(
                far.origin.y >= px(0.) && far.origin.y < px(1080.),
                "the jumped-to row must sit inside the viewport, got {far:?}"
            );
            assert!(
                window.debug_element_bounds("list-row/0").is_none(),
                "rows scrolled far above the window must not be built"
            );
        });

        // End reaches the true bottom of the listing: the bottom
        // spacer keeps the full extent scrollable
        window.update(|browser, _, cx| {
            browser.route_key(&key("end"), cx);
        });
        app.run_until_parked();
        window.update(|_, window, _| {
            assert!(
                window.debug_element_bounds("list-row/399").is_some(),
                "End must bring the listing's last row into the window"
            );
        });

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn no_frame_builds_the_whole_listing() {
        // the first frame included: it has no measured list to go by,
        // and once built every row of a 50,000-file folder
        let dir = std::env::temp_dir().join(format!("koguma-first-frame-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        for i in 0..400 {
            fs::write(dir.join(format!("file-{i:03}.txt")), "x").unwrap();
        }

        for mode in [ViewMode::List, ViewMode::Icons] {
            let mut app = gpui::TestApp::with_text_system_and_assets(
                Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
                Arc::new(icons::Assets),
            );
            let mut window = app.open_window(|window, cx| {
                let mut browser = Browser::new(Some(dir.clone()), window, cx);
                // before the first frame, whatever the state file says
                browser.tab_mut().view_mode = mode;
                browser
            });
            app.run_until_parked();
            window.update(|browser, _, cx| {
                assert_eq!(browser.visible_indices().len(), 400);
                cx.notify();
            });
            app.run_until_parked();
            window.update(|browser, window, _| {
                let built = browser.most_built;
                assert!(built > 0 && built < 200, "{mode:?} built {built} of 400");
                if mode == ViewMode::List {
                    // and the rows still reach the bottom of the window
                    let pitch = LIST_ROW_PITCH * browser.scale;
                    let shown = f32::from(browser.list_scroll.bounds().size.height) / pitch;
                    let last = (shown as usize).saturating_sub(2);
                    assert!(last > 0);
                    assert!(
                        window
                            .debug_element_bounds(format!("list-row/{last}").leak())
                            .is_some()
                    );
                }
            });
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn wheel_scrolls_the_listing() {
        // enough rows to overflow the window several times over
        let dir = std::env::temp_dir().join(format!("koguma-scroll-repro-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        for i in 0..100 {
            fs::write(dir.join(format!("file-{i:03}.txt")), "x").unwrap();
        }

        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(icons::Assets),
        );
        let mut window = app.open_window(|window, cx| Browser::new(Some(dir.clone()), window, cx));
        app.run_until_parked();

        // the spot sits on a row whether or not anything scrolled
        // (rows start around y=140 in a 1080 viewport and run 36.5px
        // tall); hover first: on_click needs both ends of the gesture
        let spot = point(px(400.), px(400.));
        window.simulate_mouse_move(spot);
        window.simulate_mouse_down(spot, MouseButton::Left);
        window.simulate_mouse_up(spot, MouseButton::Left);
        app.run_until_parked();
        let baseline = window.update(|browser, _, _| browser.tab().cursor);
        assert!(
            baseline.is_some_and(|ix| ix < 20),
            "unscrolled click at the top of the listing must land on an early row, got {baseline:?}"
        );

        window.update(|browser, _, cx| {
            browser.tab_mut().cursor = None;
            browser.tab_mut().selection.clear();
            cx.notify();
        });
        app.run_until_parked();

        // ten notches of -300px: the same spot must now hit a row
        // hundreds of pixels down the listing
        for _ in 0..10 {
            window.simulate_scroll(spot, point(px(0.), px(-300.)));
        }
        app.run_until_parked();
        window.simulate_mouse_move(spot);
        window.simulate_mouse_down(spot, MouseButton::Left);
        window.simulate_mouse_up(spot, MouseButton::Left);
        app.run_until_parked();
        let after = window.update(|browser, _, _| browser.tab().cursor);
        assert!(
            after.is_some_and(|ix| ix > baseline.unwrap() + 20),
            "clicking the same spot after scrolling must reach a later row, baseline {baseline:?} after {after:?}"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    /// Minimal control: a plain overflow_y_scroll div scrolls under
    /// the wheel in this harness. Guards against the harness itself
    /// losing wheel dispatch, which would let the regression above
    /// pass for the wrong reason.
    #[test]
    fn minimal_overflow_div_scrolls_on_wheel() {
        let hit = Rc::new(Cell::new(usize::MAX));
        struct Tall {
            hit: Rc<Cell<usize>>,
        }
        impl Render for Tall {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let hit = self.hit.clone();
                div().id("outer").size_full().overflow_y_scroll().child(
                    div().flex().flex_col().children((0..100).map(move |i| {
                        let hit = hit.clone();
                        div()
                            .id(i)
                            .h(px(50.))
                            .w(px(400.))
                            .bg(rgb(0x222222))
                            .on_click(move |_, _, _| hit.set(i))
                            .child(format!("row {i}"))
                    })),
                )
            }
        }
        let mut app = gpui::TestApp::new();
        let mut window = app.open_window(|_, _| Tall { hit: hit.clone() });
        app.run_until_parked();
        let pos = point(px(200.), px(100.));
        window.simulate_mouse_move(pos);
        window.simulate_mouse_down(pos, MouseButton::Left);
        window.simulate_mouse_up(pos, MouseButton::Left);
        app.run_until_parked();
        assert_eq!(hit.get(), 2, "unscrolled click must hit row 2");
        for _ in 0..5 {
            window.simulate_scroll(pos, point(px(0.), px(-300.)));
        }
        app.run_until_parked();
        window.simulate_mouse_move(pos);
        window.simulate_mouse_down(pos, MouseButton::Left);
        window.simulate_mouse_up(pos, MouseButton::Left);
        app.run_until_parked();
        assert!(
            hit.get() > 2,
            "wheel scroll never moved the content: still hitting row {}",
            hit.get()
        );
    }

    /// The old 200-row render cap hid everything past entry 200 even
    /// with scrolling fixed; End must reach the last entry of a larger
    /// folder and bring it into view.
    #[test]
    fn end_key_reaches_past_the_old_cap_and_scrolls() {
        let dir = std::env::temp_dir().join(format!("koguma-cap-repro-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        for i in 0..300 {
            fs::write(dir.join(format!("file-{i:03}.txt")), "x").unwrap();
        }

        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(icons::Assets),
        );
        let mut window = open_browser(&mut app, &dir);

        window.update(|browser, _, cx| browser.route_key(&key("end"), cx));
        app.run_until_parked();
        let (cursor, count, offset) = window.update(|browser, _, _| {
            (
                browser.tab().cursor,
                browser.visible_indices().len(),
                browser.list_scroll.offset(),
            )
        });
        assert_eq!(count, 300, "the listing must render past the old 200 cap");
        assert_eq!(cursor, Some(299), "End must reach the last entry");
        assert!(
            offset.y < px(-1000.),
            "End must scroll the cursor row into view, offset {offset:?}"
        );

        window.update(|browser, _, cx| browser.route_key(&key("home"), cx));
        app.run_until_parked();
        let (cursor, offset) =
            window.update(|browser, _, _| (browser.tab().cursor, browser.list_scroll.offset()));
        assert_eq!(cursor, Some(0), "Home must return to the first entry");
        assert_eq!(
            offset,
            point(px(0.), px(0.)),
            "Home must land the scroll at the top"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    /// Same jump in icon view: the cells' painted bounds drive the
    /// scroll-into-view there.
    #[test]
    fn end_key_scrolls_the_icon_grid() {
        let dir = std::env::temp_dir().join(format!("koguma-grid-repro-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        for i in 0..300 {
            fs::write(dir.join(format!("file-{i:03}.txt")), "x").unwrap();
        }

        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(icons::Assets),
        );
        let mut window = open_browser(&mut app, &dir);
        window.update(|browser, _, cx| {
            browser.set_view_mode(ViewMode::Icons, cx);
        });
        app.run_until_parked();

        window.update(|browser, _, cx| browser.route_key(&key("end"), cx));
        app.run_until_parked();
        let (cursor, offset) =
            window.update(|browser, _, _| (browser.tab().cursor, browser.list_scroll.offset()));
        assert_eq!(cursor, Some(299));
        assert!(
            offset.y < px(-1000.),
            "End must scroll the icon grid, offset {offset:?}"
        );
        // the grid is windowed like the list: the last cell is a real
        // element after End, the first is gone
        assert!(
            window.update(|_, window, _| window.debug_element_bounds("grid-cell/299").is_some()),
            "the last cell must be built after End"
        );
        assert!(
            window.update(|_, window, _| window.debug_element_bounds("grid-cell/0").is_none()),
            "cells above the viewport must not be built"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn thumb_window_tracks_the_viewport() {
        // unknown shape: ungate everything
        assert_eq!(Browser::thumb_window(0., 950., 120., 0, 1000), 0..1000);
        // at the top: the viewport rows plus two rows of margin
        assert_eq!(Browser::thumb_window(0., 950., 120., 14, 1000), 0..140);
        // scrolled down: the window slides with the offset
        assert_eq!(
            Browser::thumb_window(-1200., 950., 120., 14, 1000),
            112..280
        );
        // the window clamps to the count near the bottom
        assert_eq!(Browser::thumb_window(-1800., 950., 120., 14, 350), 182..350);
    }
}
