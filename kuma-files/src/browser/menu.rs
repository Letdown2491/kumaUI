//! Context menus: what each kind of row offers, the menu overlay, and
//! running the chosen action.

use super::*;

/// Snapshot for the properties dialog.
/// The right-click menu: where it opened plus a flat item list.
pub(super) struct ContextMenu {
    pub(super) x: f32,
    pub(super) y: f32,
    pub(super) items: Vec<MenuItem>,
    /// one dim helper line rendered under the items (used by the
    /// Open With picker to explain left vs right click)
    pub(super) hint: Option<String>,
}

#[derive(Clone)]
pub(super) struct MenuItem {
    pub(super) label: String,
    pub(super) action: MenuAction,
    /// quiet second line, e.g. an app's comment in the Open With picker
    pub(super) detail: Option<String>,
    /// generic fallback entries render quieter than exact matches
    pub(super) dim: bool,
}

impl MenuItem {
    pub(super) fn new(label: impl Into<String>, action: MenuAction) -> Self {
        Self {
            label: label.into(),
            action,
            detail: None,
            dim: false,
        }
    }
}

/// What a menu item does when clicked. Dispatched through
/// `run_menu_action`, so the menu and the keyboard share handlers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum MenuAction {
    Open,
    OpenWith,
    OpenWithApp(usize),
    Extract,
    Rename,
    Copy,
    Cut,
    CopyPath,
    CopyUri,
    /// Paste the clipboard into a specific folder (dir-row menu).
    PasteInto(PathBuf),
    Compress,
    Paste,
    Terminal,
    Trash,
    Delete,
    EmptyTrash,
    Info,
    NewFolder,
    NewFile,
    SortName,
    SortSize,
    SortModified,
    ToggleHidden,
    /// Pin a folder in the GTK bookmarks file.
    Bookmark(PathBuf),
    /// Unpin a bookmarked folder.
    Unbookmark(PathBuf),
    /// Drop a file from the recency list.
    Forget,
    /// Open one snapshot's copy of the current folder: the id names
    /// the store directory, the target and live folder come from the
    /// current view.
    BrowseSnapshot(String),
    /// Leave the snapshot view, back to the live folder it mirrors.
    LiveFolder,
    /// Copy the selection in a snapshot view back over the live tree.
    /// Collisions go through the conflict dialog, so Replace steps the
    /// old live file aside and Ctrl+Z brings it back.
    Restore,
    /// Disconnect a network mount or eject a removable one:
    /// `gio mount -u` on the mount point; the kind picks the verb.
    Unmount(PathBuf, MountKind),
    /// A stale network place: open the connect dialog prefilled with
    /// the URI parsed from the gvfs dir name.
    Reconnect(PathBuf),
    /// Open the accent (highlight color) picker.
    AccentPicker,
    /// Format a removable drive, by its udisks2 block object (#192).
    Format(String),
}

impl Browser {
    /// The toolbar's snapshot picker: a menu of the current folder's
    /// snapshots, newest first, the one being viewed dimmed. Read at
    /// click time, not render time: the store prunes, and a menu built
    /// from a stale read would offer ghosts.
    pub(super) fn open_snapshot_menu(&mut self, x: f32, y: f32, cx: &mut Context<Self>) {
        let source = self.tab().source.clone();
        let (live, in_snapshot, current_id) = match &source {
            Source::Dir(dir) => (Some(dir.clone()), false, None),
            Source::Snapshot { live, id, .. } => (Some(live.clone()), true, Some(id.clone())),
            _ => (None, false, None),
        };
        let Some(live) = live else {
            return;
        };
        let target = match &source {
            Source::Snapshot { target, .. } => target.clone(),
            _ => self.snapshots.target.clone(),
        };
        let snaps = crate::snapshots::KumaSnapshots { target }.snapshots_for(&live);
        if snaps.is_empty() {
            self.status = "no snapshots yet".into();
            cx.notify();
            return;
        }
        let mut items = Vec::new();
        if in_snapshot {
            items.push(MenuItem::new("Live folder (now)", MenuAction::LiveFolder));
        }
        for snap in snaps {
            let dim = current_id.as_deref() == Some(snap.id.as_str());
            let mut item = MenuItem::new(snap.when, MenuAction::BrowseSnapshot(snap.id));
            item.dim = dim;
            items.push(item);
        }
        self.open_menu(x, y, items);
        cx.notify();
    }

    /// The right-click menu: a backdrop that eats the next click (and
    /// closes) plus the panel itself, siblings so the backdrop never
    /// swallows an item's click through parent-first bubbling.
    pub(super) fn menu_overlay(&self, window: &Window, cx: &mut Context<Self>) -> Option<Div> {
        let menu = self.menu.as_ref()?;
        let viewport = window.viewport_size();
        // keep the panel inside the window: rough height math, 26px a row
        let max_x = f32::from(viewport.width) - 200.;
        let max_y = f32::from(viewport.height) - (menu.items.len() as f32 * 26. + 8.);
        let x = menu.x.min(max_x.max(0.));
        let y = menu.y.min(max_y.max(0.));

        let close_left = cx.listener(|this, _: &MouseDownEvent, _, cx| {
            this.menu = None;
            cx.notify();
        });
        let close_right = cx.listener(|this, _: &MouseDownEvent, _, cx| {
            this.menu = None;
            cx.notify();
        });
        let backdrop = div()
            .absolute()
            .inset_0()
            .on_mouse_down(MouseButton::Left, close_left)
            .on_mouse_down(MouseButton::Right, close_right);

        let mut panel = div()
            .absolute()
            .left(px(x))
            .top(px(y))
            .min_w(px(180.))
            .flex()
            .flex_col()
            .py_1()
            .rounded_md()
            .bg(theme::sidebar())
            .border_1()
            .border_color(theme::border())
            .shadow_lg()
            .text_size(px(13.));
        for (i, item) in menu.items.iter().enumerate() {
            let action = item.action.clone();
            let mut row = div()
                .id(format!("menu-item-{i}"))
                .debug_selector(|| "menu-item-row".into())
                .flex()
                .flex_col()
                .px_3()
                .py_1()
                .cursor_pointer()
                .text_color(if item.dim {
                    theme::text_dim()
                } else {
                    theme::text()
                })
                .hover(|this| this.bg(theme::row_hover()))
                // eat the downs so the backdrop behind does not
                // close the menu mid-click: gpui dispatches bubble
                // handlers last-painted first, so the item's own
                // down runs before the backdrop's and stopping
                // here keeps the menu open until the click lands
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
            // in the open-with picker, right-click makes the app the
            // default handler for the file's type (mimeapps.list)
            let open_with_ix = match &action {
                MenuAction::OpenWithApp(ix) => Some(*ix),
                _ => None,
            };
            if let Some(ix) = open_with_ix {
                row = row.on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        this.set_default_app(ix, cx);
                    }),
                );
            } else {
                row = row.on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation());
            }
            if let Some(detail) = &item.detail {
                row = row.child(
                    div()
                        .text_size(px(11.))
                        .text_color(theme::text_dim())
                        .child(detail.clone()),
                );
            }
            panel = panel.child(row.child(item.label.clone()).on_click(
                cx.listener(move |this, _, _, cx| this.run_menu_action(action.clone(), cx)),
            ));
        }
        if let Some(hint) = &menu.hint {
            panel = panel.child(
                div()
                    .mt_1()
                    .px_3()
                    .py_1()
                    .border_t_1()
                    .border_color(theme::border())
                    .text_size(px(11.))
                    .text_color(theme::text_dim())
                    .child(hint.clone()),
            );
        }

        Some(
            div()
                .absolute()
                .inset_0()
                // clicks on the backdrop close the menu via its own
                // handler and must not rubber-band the listing behind
                .occlude()
                .child(backdrop)
                .child(panel),
        )
    }

    pub(super) fn run_menu_action(&mut self, action: MenuAction, cx: &mut Context<Self>) {
        let menu = self.menu.take();
        match action {
            MenuAction::Open => self.open_selection(cx),
            // the picker replaces this menu in place, so it needs the
            // position before the menu is dropped
            MenuAction::OpenWith => {
                let (x, y) = menu.map(|m| (m.x, m.y)).unwrap_or((120., 120.));
                self.open_with_menu(x, y, cx);
            }
            MenuAction::OpenWithApp(ix) => self.launch_app(ix, cx),
            MenuAction::Extract => self.extract_selection(cx),
            MenuAction::Compress => self.open_compress_dialog(cx),
            MenuAction::Rename => self.start_rename(cx),
            MenuAction::Copy => self.copy_selection(cx),
            MenuAction::Cut => self.cut_selection(cx),
            MenuAction::CopyPath => self.copy_paths_to_system(false, cx),
            MenuAction::CopyUri => self.copy_paths_to_system(true, cx),
            MenuAction::Paste => self.paste(cx),
            MenuAction::PasteInto(dir) => self.paste_into(dir, cx),
            MenuAction::Terminal => self.open_terminal(cx),
            MenuAction::Trash => self.trash_selection(cx),
            MenuAction::Delete => self.delete_selection(cx),
            MenuAction::EmptyTrash => self.empty_trash(cx),
            MenuAction::Info => self.toggle_inspector(cx),
            MenuAction::NewFolder => self.new_folder(cx),
            MenuAction::NewFile => self.new_file(cx),
            MenuAction::SortName => self.set_sort(SortKey::Name, cx),
            MenuAction::SortSize => self.set_sort(SortKey::Size, cx),
            MenuAction::SortModified => self.set_sort(SortKey::Modified, cx),
            MenuAction::ToggleHidden => self.toggle_hidden(cx),
            MenuAction::Bookmark(dir) => self.add_bookmark(dir, cx),
            MenuAction::Unbookmark(dir) => self.remove_bookmark(dir, cx),
            MenuAction::Forget => self.forget_recent(cx),
            MenuAction::Unmount(path, kind) => self.unmount(path, kind, cx),
            MenuAction::Reconnect(path) => self.reconnect_place(path, cx),
            MenuAction::Format(object) => self.open_format(object, cx),
            MenuAction::BrowseSnapshot(id) => {
                // the live folder the menu was opened over: the live
                // view carries it as the dir, a snapshot view as the
                // mirror, and switching snapshots inside a snapshot
                // stays on the same mirror
                let source = match self.tab().source.clone() {
                    Source::Dir(dir) => Some((self.snapshots.target.clone(), dir)),
                    Source::Snapshot { target, live, .. } => Some((target, live)),
                    _ => None,
                };
                if let Some((target, live)) = source {
                    self.load_source(Source::Snapshot { target, live, id }, cx);
                }
            }
            MenuAction::LiveFolder => {
                if let Source::Snapshot { live, .. } = self.tab().source.clone() {
                    self.load_source(Source::Dir(live), cx);
                }
            }
            MenuAction::Restore => self.restore_selection(cx),
            MenuAction::AccentPicker => {
                self.menu = None;
                self.accent_picker = true;
                cx.notify();
            }
        }
    }

    pub(super) fn open_menu(&mut self, x: f32, y: f32, items: Vec<MenuItem>) {
        self.menu = Some(ContextMenu {
            x,
            y,
            items,
            hint: None,
        });
    }

    /// Shift+F10 or the Menu key: the row menu for the keyboard
    /// cursor. The menu system is pointer-coordinate based, so it
    /// anchors at the current mouse position.
    pub(super) fn open_cursor_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let entry = self
            .tab()
            .cursor
            .and_then(|ix| self.tab().entries.get(ix).cloned());
        let Some(entry) = entry else {
            return;
        };
        let items = if self.tab().source == Source::Recent {
            Self::recent_menu_items()
        } else if matches!(self.tab().source, Source::Trash) {
            Self::trash_menu_items()
        } else if let Source::Snapshot { .. } = &self.tab().source {
            Self::snapshot_menu_items(entry.is_dir)
        } else {
            let bookmarked = Self::dir_is_bookmarked(&entry.path);
            Self::row_menu_items(
                entry.is_dir,
                is_archive(&entry.name),
                &entry.path,
                bookmarked,
                self.clipboard.is_some(),
            )
        };
        let pos = window.mouse_position();
        self.open_menu(f32::from(pos.x), f32::from(pos.y), items);
        cx.notify();
    }

    pub(super) fn row_menu_items(
        is_dir: bool,
        archive: bool,
        path: &Path,
        bookmarked: bool,
        has_clipboard: bool,
    ) -> Vec<MenuItem> {
        let mut items = vec![MenuItem::new("Open", MenuAction::Open)];
        if !is_dir {
            items.push(MenuItem::new("Open With…", MenuAction::OpenWith));
        }
        if archive {
            items.push(MenuItem::new("Extract Here", MenuAction::Extract));
        }
        items.extend([
            MenuItem::new("Rename", MenuAction::Rename),
            MenuItem::new("Copy", MenuAction::Copy),
            MenuItem::new("Cut", MenuAction::Cut),
        ]);
        // paste straight into this folder, Explorer style; dimmed
        // (but present) while the clipboard is empty so the item
        // stays put between copy and use
        if is_dir {
            let mut paste = MenuItem::new(
                "Paste Into Folder",
                MenuAction::PasteInto(path.to_path_buf()),
            );
            paste.dim = !has_clipboard;
            items.push(paste);
        }
        items.extend([
            MenuItem::new("Copy Path", MenuAction::CopyPath),
            MenuItem::new("Copy URI", MenuAction::CopyUri),
        ]);
        // pinning only means something for directories, and only
        // once: a pinned dir offers nothing here
        if is_dir && !bookmarked {
            items.push(MenuItem::new(
                "Add Bookmark",
                MenuAction::Bookmark(path.to_path_buf()),
            ));
        }
        items.extend([
            MenuItem::new("Compress…", MenuAction::Compress),
            MenuItem::new("Trash", MenuAction::Trash),
            MenuItem::new("Delete permanently", MenuAction::Delete),
            MenuItem::new("Properties", MenuAction::Info),
        ]);
        items
    }

    pub(super) fn trash_menu_items() -> Vec<MenuItem> {
        vec![
            MenuItem::new("Restore", MenuAction::Open),
            MenuItem::new("Delete permanently", MenuAction::Delete),
            MenuItem::new("Properties", MenuAction::Info),
        ]
    }

    pub(super) fn recent_menu_items() -> Vec<MenuItem> {
        vec![
            MenuItem::new("Open", MenuAction::Open),
            MenuItem::new("Open With…", MenuAction::OpenWith),
            MenuItem::new("Copy", MenuAction::Copy),
            MenuItem::new("Copy Path", MenuAction::CopyPath),
            MenuItem::new("Copy URI", MenuAction::CopyUri),
            MenuItem::new("Forget", MenuAction::Forget),
            MenuItem::new("Properties", MenuAction::Info),
        ]
    }

    /// A row inside a snapshot: reading is everything, restore is the
    /// one write, and it lands on the live tree, not the store. No
    /// rename, trash, delete, cut, compress, or extract: the store is
    /// read-only, and refusing at the menu keeps the keys honest too
    /// (trash/delete/rename guard their own roads regardless).
    pub(super) fn snapshot_menu_items(is_dir: bool) -> Vec<MenuItem> {
        let mut items = vec![MenuItem::new("Open", MenuAction::Open)];
        if !is_dir {
            items.push(MenuItem::new("Open With…", MenuAction::OpenWith));
        }
        items.push(MenuItem::new("Restore to live folder", MenuAction::Restore));
        items.extend([
            MenuItem::new("Copy Path", MenuAction::CopyPath),
            MenuItem::new("Copy URI", MenuAction::CopyUri),
            MenuItem::new("Properties", MenuAction::Info),
        ]);
        items
    }

    pub(super) fn empty_menu_items(source: &Source) -> Vec<MenuItem> {
        let mut items = Vec::new();
        match source {
            Source::Dir(dir) => {
                items.extend([
                    MenuItem::new("New Folder", MenuAction::NewFolder),
                    MenuItem::new("New File", MenuAction::NewFile),
                    MenuItem::new("Paste", MenuAction::Paste),
                ]);
                if !Self::dir_is_bookmarked(dir) {
                    items.push(MenuItem::new(
                        "Bookmark This Folder",
                        MenuAction::Bookmark(dir.to_path_buf()),
                    ));
                }
                items.push(MenuItem::new("Open Terminal Here", MenuAction::Terminal));
                items.push(MenuItem::new("Accent…", MenuAction::AccentPicker));
            }
            // preserve the long-standing trash behavior: the file ops
            // target the selection, paste is inert without a clipboard
            Source::Trash => items.extend([
                MenuItem::new("New Folder", MenuAction::NewFolder),
                MenuItem::new("New File", MenuAction::NewFile),
                MenuItem::new("Paste", MenuAction::Paste),
            ]),
            // a snapshot's empty space: nothing to create or paste
            // into; the sort and hidden toggles below still apply
            Source::Snapshot { .. } => {}
            Source::Recent => {}
        }
        items.extend([
            MenuItem::new("Sort by Name", MenuAction::SortName),
            MenuItem::new("Sort by Size", MenuAction::SortSize),
            MenuItem::new("Sort by Date", MenuAction::SortModified),
            MenuItem::new("Show Hidden", MenuAction::ToggleHidden),
        ]);
        items
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keyboard_menu_uses_the_cursor_row() {
        let lab = Lab::new("kb-menu");
        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(icons::Assets),
        );
        let mut window = open_browser(&mut app, &lab.dir);
        window.update(|browser, window, cx| {
            let sub_ix = browser
                .tab()
                .entries
                .iter()
                .position(|e| e.name == "sub")
                .expect("sub dir not in the listing");
            browser.tab_mut().cursor = Some(sub_ix);
            browser.open_cursor_menu(window, cx);
            let menu = browser.menu.as_ref().expect("cursor menu never opened");
            assert_eq!(menu.items[0].label, "Open");
            let paste = menu
                .items
                .iter()
                .find(|item| item.label == "Paste Into Folder")
                .expect("dir row menu must offer Paste Into Folder");
            assert!(paste.dim, "empty clipboard should render the item dim");
            assert_eq!(
                match &paste.action {
                    MenuAction::PasteInto(dir) => Some(dir.clone()),
                    _ => None,
                },
                Some(lab.dir.join("sub"))
            );
        });
    }

    #[test]
    fn row_menu_items_offer_paste_into_folder_only_for_dirs() {
        let file = Path::new("/tmp/koguma-nothing.txt");
        let items = Browser::row_menu_items(false, false, file, false, true);
        assert!(!items.iter().any(|item| item.label == "Paste Into Folder"));

        let items = Browser::row_menu_items(true, false, file, false, false);
        let paste = items
            .iter()
            .find(|item| item.label == "Paste Into Folder")
            .expect("dir row menu must offer Paste Into Folder");
        assert!(paste.dim, "no clipboard: dim");
    }
}

#[cfg(test)]
/// Minimal harness for the menu dispatch question: does a left click
/// land on an item inside an occluded overlay, or does it fall through
/// to the listing underneath?
#[cfg(test)]
mod overlay_click_repro {
    use super::*;
    use gpui::{TestApp, point};
    use std::cell::Cell;
    use std::rc::Rc;

    struct OverlayRepro {
        menu_open: bool,
        item_clicked: Rc<Cell<bool>>,
        catcher_clicked: Rc<Cell<bool>>,
        backdrop_closed: Rc<Cell<bool>>,
    }

    impl Render for OverlayRepro {
        fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let catcher_clicked = self.catcher_clicked.clone();
            let backdrop_closed = self.backdrop_closed.clone();
            let open_menu = cx.listener(|this, _: &MouseDownEvent, _, cx| {
                this.menu_open = true;
                cx.notify();
            });
            let click_item = cx.listener(|this, _, _, cx| {
                this.item_clicked.set(true);
                cx.notify();
            });

            let mut root = div().size_full().child(
                div()
                    .id("list")
                    .size_full()
                    .bg(rgb(0x222222))
                    .on_mouse_down(MouseButton::Right, open_menu)
                    .on_mouse_down(MouseButton::Left, move |_, _, _| {
                        catcher_clicked.set(true);
                    }),
            );

            if self.menu_open {
                root = root.child(
                    div()
                        .absolute()
                        .inset_0()
                        .occlude()
                        .child(
                            div()
                                .absolute()
                                .inset_0()
                                .on_mouse_down(MouseButton::Left, move |_, _, _| {
                                    backdrop_closed.set(true)
                                }),
                        )
                        .child(
                            div()
                                .absolute()
                                .left(px(100.))
                                .top(px(100.))
                                .w(px(200.))
                                .h(px(100.))
                                .flex()
                                .flex_col()
                                .bg(rgb(0x333333))
                                .child(
                                    div()
                                        .id("menu-item-0")
                                        .flex()
                                        .flex_col()
                                        .h(px(50.))
                                        .px_3()
                                        .py_1()
                                        .cursor_pointer()
                                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                            cx.stop_propagation()
                                        })
                                        .on_click(click_item)
                                        .child("Open"),
                                ),
                        ),
                );
            }
            root
        }
    }

    #[test]
    fn clicks_land_on_occluded_overlay_items() {
        let item_clicked = Rc::new(Cell::new(false));
        let catcher_clicked = Rc::new(Cell::new(false));
        let backdrop_closed = Rc::new(Cell::new(false));
        let mut app = TestApp::new();
        let mut window = app.open_window(|_, _| OverlayRepro {
            menu_open: false,
            item_clicked: item_clicked.clone(),
            catcher_clicked: catcher_clicked.clone(),
            backdrop_closed: backdrop_closed.clone(),
        });
        // open the menu with a right click where the listing is, like
        // the real row menu does
        window.simulate_mouse_down(point(px(400.), px(300.)), MouseButton::Right);
        let pos = point(px(150.), px(125.));
        // a real user moves the mouse onto the item before clicking
        window.simulate_mouse_move(pos);
        window.simulate_mouse_down(pos, MouseButton::Left);
        window.simulate_mouse_up(pos, MouseButton::Left);
        assert!(item_clicked.get(), "menu item click never fired");
        assert!(!catcher_clicked.get(), "click fell through to the listing");
        assert!(!backdrop_closed.get(), "backdrop closed the menu mid-click");
    }
}

#[cfg(test)]
/// A regression test for the dead-menu bug: the item loop was once
/// restructured and the `.on_click` fell off the row, leaving every
/// context-menu item uncapturable (hover worked, clicks did nothing).
/// Open a one-item menu in a live Browser, click it, expect Rename.
#[cfg(test)]
mod browser_menu_repro {
    use super::*;
    use gpui::point;

    #[test]
    fn menu_item_click_dispatches_action() {
        // a tiny real directory with one file to rename
        let dir = std::env::temp_dir().join(format!("koguma-menu-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("notes.txt"), "hello").unwrap();

        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(icons::Assets),
        );
        let mut window = app.open_window(|window, cx| Browser::new(Some(dir.clone()), window, cx));
        // let the async directory load land before poking at entries
        app.run_until_parked();
        window.update(|browser, window, cx| {
            assert!(
                !browser.tab().entries.is_empty(),
                "directory listing never loaded in the test harness (dir: {:?})",
                browser.tab().current_dir()
            );
            // put the cursor on the file so Rename has a target, then
            // open the same menu the right-click would open
            browser.tab_mut().cursor = Some(0);
            browser.open_menu(
                100.,
                100.,
                vec![MenuItem::new("Rename", MenuAction::Rename)],
            );
            cx.notify();
            window.refresh();
        });

        // where does gpui think the item is? (debug_selector on the row
        // feeds this; the harness clicks the item's own painted bounds)
        let pos = window.update(|_, window, _| {
            let bounds = window
                .debug_element_bounds("menu-item-row")
                .expect("menu item never painted");
            point(
                bounds.origin.x + bounds.size.width / 2.,
                bounds.origin.y + bounds.size.height / 2.,
            )
        });
        window.simulate_mouse_move(pos);
        window.simulate_mouse_down(pos, MouseButton::Left);
        window.simulate_mouse_up(pos, MouseButton::Left);
        app.run_until_parked();
        let renamed = window.update(|browser, _, _| browser.tab().renaming.is_some());
        assert!(renamed, "click on the item's own bounds never fired Rename");

        window.update(|browser, _, _| {
            assert!(
                browser.menu.is_none(),
                "menu did not close: item click never dispatched"
            );
            assert!(browser.tab().renaming.is_some(), "Rename action never ran");
        });
        let _ = fs::remove_dir_all(&dir);
    }
}
