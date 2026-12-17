//! The sidebar's places: home, bookmarks, mounts and network shares,
//! their sections and their saved order.

use super::*;

/// The home trash, `$XDG_DATA_HOME/Trash`.
pub(super) fn home_trash() -> Option<PathBuf> {
    dirs::data_dir().map(|data| data.join("Trash"))
}

/// Does any trash folder hold an item (#200)? Looks in the home trash
/// and in each drive's trash (`.Trash/<uid>` and `.Trash-<uid>` at its
/// top), and stops at the first entry it finds, so it costs a few
/// directory reads however full the trash is. A missing folder counts
/// as empty.
pub(super) fn trash_has_items(home_trash: Option<&Path>, drives: &[PathBuf], uid: u32) -> bool {
    let has_entry =
        |trash: PathBuf| fs::read_dir(trash.join("files")).is_ok_and(|mut d| d.any(|e| e.is_ok()));
    home_trash.is_some_and(|trash| has_entry(trash.to_path_buf()))
        || drives.iter().any(|top| {
            has_entry(top.join(".Trash").join(uid.to_string()))
                || has_entry(top.join(format!(".Trash-{uid}")))
        })
}

pub(super) struct Place {
    pub(super) name: String,
    pub(super) path: PathBuf,
    /// pinned through the GTK bookmarks file (removable)
    pub(super) bookmark: bool,
    /// a gvfs-FUSE bridge or udisks mount point: lives under the
    /// Network or Removable header, not pinnable (it appears and
    /// disappears on its own)
    pub(super) mount: Option<MountKind>,
    /// a bookmark into the gvfs root whose mount is gone: renders
    /// dimmed, and clicking opens the connect dialog prefilled with
    /// the URI parsed from the gvfs dir name
    pub(super) stale: bool,
}

/// What a mount place unplugs as. Both ride `gio mount -u`; the
/// distinction is the verb the menu shows and the status line speaks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum MountKind {
    /// a gvfs-FUSE bridge for a network protocol (samba, sftp, webdav)
    Network,
    /// a udisks2 mount point or a local-device gvfs backend
    /// (USB drives, MTP phones, cameras, iPods)
    Removable,
}

/// Which sidebar section a place renders in. Home shares the top
/// block with Recent and Trash; the rest group under headers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PlaceSection {
    Top,
    Places,
    Network,
    Removable,
}

pub(super) fn place_section(place: &Place) -> PlaceSection {
    match place.mount {
        Some(MountKind::Network) => PlaceSection::Network,
        Some(MountKind::Removable) => PlaceSection::Removable,
        None if place.stale => PlaceSection::Network,
        None => {
            if is_home_dir(&place.path) {
                PlaceSection::Top
            } else {
                PlaceSection::Places
            }
        }
    }
}

pub(super) fn is_home_dir(path: &std::path::Path) -> bool {
    dirs::home_dir().is_some_and(|home| home == path)
}

/// A dragged place row landed on another: the dragged place takes
/// the target's slot. The stored order is folded together with the
/// live sidebar first, so churny mounts and fresh bookmarks keep
/// their computed position and churned ones drop out.
pub(super) fn apply_place_order(
    mut order: Vec<PathBuf>,
    live: &[PathBuf],
    dragged: &Path,
    target: &Path,
) -> Vec<PathBuf> {
    for path in live {
        if !order.contains(path) {
            order.push(path.clone());
        }
    }
    order.retain(|path| live.contains(path));
    if dragged == target {
        return order;
    }
    order.retain(|path| path != dragged);
    let at = order
        .iter()
        .position(|path| path == target)
        .unwrap_or(order.len());
    order.insert(at, dragged.to_path_buf());
    order
}

/// The GTK bookmarks file: one file:// URI per line, optional custom
/// name after a space.
pub(super) fn bookmarks_path() -> Option<PathBuf> {
    Some(dirs::config_dir()?.join("gtk-3.0/bookmarks"))
}

/// Parse bookmarks lines into (path, custom name) pairs. Non-file
/// URIs (sftp and friends from other apps) are kept out; we only pin
/// local dirs.
pub(super) fn parse_bookmarks(text: &str) -> Vec<(PathBuf, Option<String>)> {
    text.lines()
        .filter_map(|line| {
            let line = line.trim();
            if line.is_empty() {
                return None;
            }
            let (uri, name) = match line.split_once(' ') {
                Some((uri, name)) => (uri, Some(name.trim().to_string()).filter(|n| !n.is_empty())),
                None => (line, None),
            };
            if !uri.starts_with("file://") {
                return None;
            }
            let path = uri_decode(uri);
            Some((path, name))
        })
        .collect()
}

/// The bookmarks file's new text: Koguma's folders, in order, then
/// every line it doesn't own (another app's `sftp://`, `smb://` or
/// `trash:///` bookmark) as it was. The file is shared with GTK's file
/// chooser and other file managers.
pub(super) fn bookmarks_text(existing: &str, marks: &[(PathBuf, Option<String>)]) -> String {
    let mut text = String::new();
    for (path, name) in marks {
        text.push_str(&path_uri(path));
        if let Some(name) = name {
            text.push(' ');
            text.push_str(name);
        }
        text.push('\n');
    }
    for line in existing.lines() {
        let trimmed = line.trim();
        if !trimmed.is_empty() && !trimmed.starts_with("file://") {
            text.push_str(line);
            text.push('\n');
        }
    }
    text
}

impl Browser {
    /// The computed place list with the user's drag order applied.
    /// Unknown paths sort to the end, so a fresh bookmark or a just
    /// mounted volume shows up at the bottom until it is moved.
    pub(super) fn ordered_places(&self) -> Vec<Place> {
        let mut places = Self::places();
        places.sort_by_key(|place: &Place| {
            self.place_order
                .iter()
                .position(|path| path == &place.path)
                .unwrap_or(usize::MAX)
        });
        places
    }

    /// XDG user directories; missing ones just don't render ("ask, don't
    /// assume": the sidebar is a function of what the machine answers).
    pub(super) fn places() -> Vec<Place> {
        let mut places = Vec::new();
        let mut push = |name: &str, path: Option<PathBuf>| {
            if let Some(path) = path {
                places.push(Place {
                    name: name.into(),
                    path,
                    bookmark: false,
                    mount: None,
                    stale: false,
                });
            }
        };
        push("Home", dirs::home_dir());
        push("Desktop", dirs::desktop_dir());
        push("Documents", dirs::document_dir());
        push("Downloads", dirs::download_dir());
        push("Music", dirs::audio_dir());
        push("Pictures", dirs::picture_dir());
        push("Videos", dirs::video_dir());

        // removable and remote mounts: udisks2 mount points, then the
        // gvfs-FUSE bridges that back samba, MTP, phones, and friends.
        // Mounted volumes appear here without any protocol code on our
        // side (gio mount / the desktop session do that part).
        let mount_root =
            |root: PathBuf, classify: fn(&str) -> MountKind, places: &mut Vec<Place>| {
                let Ok(read) = fs::read_dir(&root) else {
                    return;
                };
                let mut mounts: Vec<Place> = read
                    .flatten()
                    .map(|entry| {
                        let raw = entry.file_name().to_string_lossy().into_owned();
                        let kind = classify(&raw);
                        let name = match kind {
                            MountKind::Network => mount_label(&raw),
                            MountKind::Removable => raw,
                        };
                        Place {
                            name,
                            path: entry.path(),
                            bookmark: false,
                            mount: Some(kind),
                            stale: false,
                        }
                    })
                    .collect();
                mounts.sort_by_key(|a| a.name.to_lowercase());
                places.extend(mounts);
            };
        if let Some(runtime) = std::env::var_os("XDG_RUNTIME_DIR") {
            let mut gvfs = PathBuf::from(&runtime);
            gvfs.push("gvfs");
            mount_root(gvfs, gvfs_mount_kind, &mut places);
        }
        if let Some(user) = std::env::var_os("USER") {
            let mut media = PathBuf::from("/run/media");
            media.push(user);
            mount_root(media, |_| MountKind::Removable, &mut places);
        }

        // pinned folders ride the GTK bookmarks file, so Thunar and
        // Nautilus agree with us about what is pinned; entries the
        // XDG dirs or mounts already cover are not repeated
        for (path, name) in Self::read_bookmarks() {
            let raw = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            // a bookmark into the gvfs root whose mount is gone
            // (reboot, disconnect): keep it, dimmed, as a reconnect
            // affordance, instead of letting the saved connection
            // vanish. Local dead bookmarks (moved folders) still drop.
            if !path.is_dir() {
                if !is_gvfs_path(&path)
                    || uri_from_gvfs_name(&raw).is_none()
                    || places.iter().any(|place| place.path == path)
                {
                    continue;
                }
                places.push(Place {
                    name: name.unwrap_or_else(|| mount_label(&raw)),
                    path,
                    bookmark: true,
                    mount: None,
                    stale: true,
                });
                continue;
            }
            if places.iter().any(|place| place.path == path) {
                continue;
            }
            let name = name.unwrap_or_else(|| {
                path.file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| path.display().to_string())
            });
            places.push(Place {
                name,
                path,
                bookmark: true,
                mount: None,
                stale: false,
            });
        }
        places
    }

    /// Mounts come and go without us doing anything; re-scan the places
    /// roots at most every couple of seconds. Reports whether the
    /// sidebar changed, so the idle tick only wakes the renderer on
    /// real changes.
    pub(super) fn refresh_places(&mut self) -> bool {
        if self.places_refresh.elapsed() < Duration::from_secs(2) {
            return false;
        }
        self.places_refresh = Instant::now();
        let drives = crate::udisks::drives();
        let drives_changed = drives != self.drives;
        self.drives = drives;
        self.forget_gone_format();
        let next = self.ordered_places();
        let changed = next.len() != self.places.len()
            || next.iter().zip(&self.places).any(|(a, b)| {
                a.name != b.name
                    || a.path != b.path
                    || a.bookmark != b.bookmark
                    || a.mount != b.mount
                    || a.stale != b.stale
            });
        if changed {
            self.places = next;
        }
        changed || drives_changed
    }

    /// Check the trash folders again, and report whether the answer
    /// changed. The drives are the removable places the sidebar lists;
    /// network shares are left out, as a remote server's trash is not
    /// ours to show and asking it could stall.
    pub(super) fn refresh_trash_full(&mut self) -> bool {
        let drives: Vec<PathBuf> = self
            .places
            .iter()
            .filter(|place| place.mount == Some(MountKind::Removable))
            .map(|place| place.path.clone())
            .collect();
        // SAFETY: getuid has no preconditions and cannot fail
        let uid = unsafe { libc::getuid() };
        let full = trash_has_items(home_trash().as_deref(), &drives, uid);
        let changed = full != self.trash_full;
        self.trash_full = full;
        changed
    }

    /// Is this dir already pinned? Menus consult this so "Add
    /// Bookmark" never offers a duplicate.
    pub(super) fn dir_is_bookmarked(path: &Path) -> bool {
        Self::read_bookmarks().iter().any(|(p, _)| p == path)
    }

    /// The GTK bookmarks file, parsed. Missing file just means none.
    pub(super) fn read_bookmarks() -> Vec<(PathBuf, Option<String>)> {
        match bookmarks_path().and_then(|path| fs::read_to_string(path).ok()) {
            Some(text) => parse_bookmarks(&text),
            None => Vec::new(),
        }
    }

    /// Pin a folder in the GTK bookmarks file, deduped against the
    /// rest of the sidebar so XDG dirs never show twice.
    pub(super) fn add_bookmark(&mut self, dir: PathBuf, cx: &mut Context<Self>) {
        let mut marks = Self::read_bookmarks();
        if marks.iter().any(|(path, _)| *path == dir) {
            self.status = "already bookmarked".into();
            cx.notify();
            return;
        }
        marks.push((dir.clone(), None));
        if let Err(err) = Self::write_bookmarks(&marks) {
            log::error!("bookmark write: {err}");
            self.status = format!("bookmark failed: {err}");
        } else {
            let name = dir
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| dir.display().to_string());
            self.status = format!("bookmarked {name}");
        }
        self.refresh_places_now();
        cx.notify();
    }

    /// Unpin a folder pinned through the bookmarks file.
    pub(super) fn remove_bookmark(&mut self, dir: PathBuf, cx: &mut Context<Self>) {
        let marks: Vec<_> = Self::read_bookmarks()
            .into_iter()
            .filter(|(path, _)| *path != dir)
            .collect();
        if let Err(err) = Self::write_bookmarks(&marks) {
            log::error!("bookmark write: {err}");
            self.status = format!("bookmark failed: {err}");
        } else {
            self.status = "bookmark removed".into();
        }
        self.refresh_places_now();
        cx.notify();
    }

    /// Rewrite the bookmarks file, preserving custom names. Other
    /// apps' non-file lines (sftp and friends) are kept untouched.
    pub(super) fn write_bookmarks(marks: &[(PathBuf, Option<String>)]) -> std::io::Result<()> {
        let Some(path) = bookmarks_path() else {
            return Ok(());
        };
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let existing = fs::read(&path)
            .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
            .unwrap_or_default();
        let text = bookmarks_text(&existing, marks);
        // the marks carry where you browse: the platform write keeps
        // the record atomic, fsynced, and 0600
        kuma_platform::files::write_atomic(std::path::Path::new(&path), text.as_bytes())
    }

    pub(super) fn refresh_places_now(&mut self) {
        crate::udisks::refresh_now();
        self.drives = crate::udisks::drives();
        self.places = self.ordered_places();
        self.places_refresh = Instant::now();
    }

    /// A dragged place row landed on another: the dragged place takes
    /// the target's slot. The order is ours (state file), unlike the
    /// bookmarks file whose order belongs to every GTK app.
    pub(super) fn reorder_places(
        &mut self,
        dragged: PathBuf,
        target: PathBuf,
        cx: &mut Context<Self>,
    ) {
        let live: Vec<PathBuf> = self.places.iter().map(|place| place.path.clone()).collect();
        self.place_order = apply_place_order(self.place_order.clone(), &live, &dragged, &target);
        self.refresh_places_now();
        self.save_state(cx);
        cx.notify();
    }

    pub(super) fn place_row(
        &self,
        ix: usize,
        place: &Place,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let here = !place.stale && self.tab().current_dir() == Some(place.path.as_path());
        let path = place.path.clone();
        let unbookmark_path = place.path.clone();
        let unmount_path = place.path.clone();
        let reconnect_path = place.path.clone();
        let mount_kind = place.mount;
        let stale = place.stale;
        let bookmarked = place.bookmark;
        let place_drag = PlaceDrag(path.clone());
        let reorder_drag = path.clone();
        let move_target = path.clone();
        let external_name = place.name.clone();
        div()
            .id(format!("place-{ix}"))
            .on_drag(place_drag, |dragged: &PlaceDrag, position, _, cx| {
                let name = dragged
                    .0
                    .file_name()
                    .map_or_else(|| "folder".into(), |n| n.to_string_lossy().into_owned());
                cx.new(|_| Ghost { name, position })
            })
            .drag_over::<PlaceDrag>(|style, _, _, _| style.bg(theme::drag_over()))
            .on_drop(cx.listener(move |this, dragged: &PlaceDrag, _, cx| {
                this.reorder_places(dragged.0.clone(), reorder_drag.clone(), cx);
            }))
            // dropping files on a place moves them into that folder,
            // the same gesture as dropping them on a dir row
            .drag_over::<DragEntry>(|style, _, _, _| style.bg(theme::drag_over()))
            .on_drop(cx.listener(move |this, dragged: &DragEntry, _, cx| {
                this.move_into(dragged, &move_target, cx);
            }))
            .on_drop(cx.listener(move |this, _paths: &ExternalPaths, _, cx| {
                this.status = format!(
                    "can't drop onto {external_name}: dropping files from other apps isn't supported yet"
                );
                cx.notify();
            }))
            .px_3()
            .py_1()
            .rounded_sm()
            .text_size(px(13.))
            .cursor_pointer()
            .text_color(if here {
                theme::accent()
            } else {
                theme::text_dim()
            })
            .bg(if here {
                theme::row_selected()
            } else {
                theme::clear()
            })
            .hover(|this| this.bg(theme::row_hover()))
            .on_click(cx.listener(move |this, _, _, cx| {
                if stale {
                    // nothing to navigate into: offer the reconnect
                    this.reconnect_place(path.clone(), cx);
                } else {
                    this.load_source(Source::Dir(path.clone()), cx);
                }
            }))
            // pinned places can be unpinned from their row menu;
            // mounts disconnect or eject; stale network bookmarks
            // reconnect
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    if stale {
                        this.open_menu(
                            f32::from(event.position.x),
                            f32::from(event.position.y),
                            vec![
                                MenuItem::new(
                                    "Connect...",
                                    MenuAction::Reconnect(reconnect_path.clone()),
                                ),
                                MenuItem::new(
                                    "Remove Bookmark",
                                    MenuAction::Unbookmark(unbookmark_path.clone()),
                                ),
                            ],
                        );
                    } else if let Some(kind) = mount_kind {
                        let mut items = vec![MenuItem::new(
                            match kind {
                                MountKind::Network => "Disconnect",
                                MountKind::Removable => "Eject",
                            },
                            MenuAction::Unmount(unmount_path.clone(), kind),
                        )];
                        // a drive udisks2 lists as removable can be
                        // formatted (#192)
                        if let Some(drive) = this.drive_for_mount(&unmount_path) {
                            items.push(MenuItem::new(
                                "Format…",
                                MenuAction::Format(drive.object.clone()),
                            ));
                        }
                        this.open_menu(
                            f32::from(event.position.x),
                            f32::from(event.position.y),
                            items,
                        );
                    } else if bookmarked {
                        this.open_menu(
                            f32::from(event.position.x),
                            f32::from(event.position.y),
                            vec![MenuItem::new(
                                "Remove Bookmark",
                                MenuAction::Unbookmark(unbookmark_path.clone()),
                            )],
                        );
                    }
                    cx.notify();
                }),
            )
            .flex()
            .items_center()
            .gap_2()
            .child(
                svg()
                    .path("icons/folder.svg")
                    .size(px(14.))
                    .flex_none()
                    .text_color(if here {
                        theme::accent()
                    } else {
                        theme::text_dim()
                    }),
            )
            .child(
                // mount labels run long (host/share strings): keep
                // them inside the rail instead of painting over the
                // file pane
                div()
                    .id("place-name")
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(if stale {
                        // say why the click does not navigate
                        format!("{} (not connected)", place.name)
                    } else {
                        place.name.clone()
                    }),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn other_apps_bookmarks_survive_a_rewrite() {
        let existing = "file:///home/user/Old Old\nsftp://nas/share NAS\nsmb://box/media\n";
        let marks = vec![(PathBuf::from("/home/user/New"), None)];
        let text = bookmarks_text(existing, &marks);
        assert_eq!(
            text,
            "file:///home/user/New\nsftp://nas/share NAS\nsmb://box/media\n"
        );
    }

    #[test]
    fn the_trash_check_finds_an_item_in_any_trash_folder() {
        let root = test_dir("trash-check");
        let home = root.join("home-trash");
        let drive = root.join("drive");
        // nothing there at all: empty, not an error
        assert!(!trash_has_items(
            Some(&home),
            std::slice::from_ref(&drive),
            1000
        ));
        assert!(!trash_has_items(None, &[], 1000));
        // folders without entries are empty too
        fs::create_dir_all(home.join("files")).unwrap();
        fs::create_dir_all(drive.join(".Trash-1000/files")).unwrap();
        assert!(!trash_has_items(
            Some(&home),
            std::slice::from_ref(&drive),
            1000
        ));
        // an item in the home trash
        fs::write(home.join("files/a.txt"), "a").unwrap();
        assert!(trash_has_items(
            Some(&home),
            std::slice::from_ref(&drive),
            1000
        ));
        fs::remove_file(home.join("files/a.txt")).unwrap();
        // an item in a drive's .Trash-<uid>
        fs::write(drive.join(".Trash-1000/files/b.txt"), "b").unwrap();
        assert!(trash_has_items(
            Some(&home),
            std::slice::from_ref(&drive),
            1000
        ));
        // another user's trash on the drive is not ours
        assert!(!trash_has_items(
            Some(&home),
            std::slice::from_ref(&drive),
            1001
        ));
        fs::remove_file(drive.join(".Trash-1000/files/b.txt")).unwrap();
        // and the shared .Trash/<uid> form
        fs::create_dir_all(drive.join(".Trash/1000/files")).unwrap();
        fs::write(drive.join(".Trash/1000/files/c.txt"), "c").unwrap();
        assert!(trash_has_items(Some(&home), &[drive], 1000));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn bookmarks_parse_custom_names_and_uris() {
        let text = "\
file:///home/user/Documents
file:///home/user/My%20Projects pen
sftp://remote/share skip-me
";
        let marks = parse_bookmarks(text);
        assert_eq!(marks.len(), 2, "non-file lines are kept out");
        assert_eq!(marks[0].0, PathBuf::from("/home/user/Documents"));
        assert_eq!(marks[0].1, None);
        assert_eq!(marks[1].0, PathBuf::from("/home/user/My Projects"));
        assert_eq!(marks[1].1, Some("pen".into()));
    }

    #[test]
    fn bookmarks_round_trip_through_the_file_format() {
        let dir = PathBuf::from("/home/user/My Projects");
        let marks: Vec<(PathBuf, Option<String>)> = vec![
            (dir.clone(), Some("projects".to_string())),
            (PathBuf::from("/tmp"), None),
        ];
        let text = marks
            .iter()
            .map(|(path, name)| match name {
                Some(name) => format!("{} {name}", path_uri(path)),
                None => path_uri(path),
            })
            .collect::<Vec<_>>()
            .join("\n");
        let parsed = parse_bookmarks(&text);
        assert_eq!(parsed[0], (dir, Some("projects".into())));
        assert_eq!(parsed[1], (PathBuf::from("/tmp"), None));
    }

    #[test]
    fn place_reorder_takes_the_target_slot() {
        let home = PathBuf::from("/home/u");
        let games = PathBuf::from("/home/u/Games");
        let docs = PathBuf::from("/home/u/Documents");
        let music = PathBuf::from("/home/u/Music");
        let live = vec![home.clone(), docs.clone(), music.clone(), games.clone()];

        // dragging Games onto Documents puts Games before Documents
        let order = apply_place_order(Vec::new(), &live, &games, &docs);
        assert_eq!(
            order,
            vec![home.clone(), games.clone(), docs.clone(), music.clone()]
        );

        // reordering is idempotent: saved order plus live list keeps
        // the arrangement across restarts
        let again = apply_place_order(order.clone(), &live, &games, &docs);
        assert_eq!(again, order);

        // dropping a place on itself changes nothing
        assert_eq!(
            apply_place_order(order.clone(), &live, &games, &games),
            order
        );

        // a mount that disappeared is forgotten, a new one appends
        let mounts_gone = vec![home.clone(), docs.clone()];
        let order = apply_place_order(order, &mounts_gone, &music, &docs);
        assert_eq!(order, vec![home.clone(), music.clone(), docs.clone()]);
        let with_new = vec![
            home.clone(),
            docs.clone(),
            games.clone(),
            PathBuf::from("/run/media/u/USB"),
        ];
        let order = apply_place_order(order, &with_new, &games, &docs);
        assert_eq!(
            order,
            vec![home.clone(), games, docs, PathBuf::from("/run/media/u/USB")]
        );
    }

    #[test]
    fn places_group_into_sections() {
        let place =
            |name: &str, path: PathBuf, bookmark: bool, mount: Option<MountKind>, stale: bool| {
                Place {
                    name: name.into(),
                    path,
                    bookmark,
                    mount,
                    stale,
                }
            };
        let home = dirs::home_dir().expect("tests run with a home dir");
        assert_eq!(
            place_section(&place("Home", home.clone(), false, None, false)),
            PlaceSection::Top
        );
        assert_eq!(
            place_section(&place(
                "Documents",
                home.join("Documents"),
                false,
                None,
                false
            )),
            PlaceSection::Places
        );
        assert_eq!(
            place_section(&place("Notes", home.join("notes"), true, None, false)),
            PlaceSection::Places
        );
        let share = PathBuf::from("/run/user/1/gvfs/smb-share:server=NAS,share=media");
        assert_eq!(
            place_section(&place(
                "NAS/media",
                share.clone(),
                false,
                Some(MountKind::Network),
                false
            )),
            PlaceSection::Network
        );
        // a stale network bookmark keeps its network seat
        assert_eq!(
            place_section(&place("NAS/media", share, true, None, true)),
            PlaceSection::Network
        );
        assert_eq!(
            place_section(&place(
                "Stick",
                PathBuf::from("/run/media/user/Stick"),
                false,
                Some(MountKind::Removable),
                false
            )),
            PlaceSection::Removable
        );
    }
}
