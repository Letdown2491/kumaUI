//! Archives: extracting them, the compress dialog, and telling archive
//! names apart.

use super::*;

/// The ceiling on archive tool runs, in seconds: a wedged child (a
/// FIFO in the archive is the classic) must not hold the op queue
/// forever. A legitimate extract of this appliance's scale finishes
/// well inside.
pub(super) const ARCHIVE_TIMEOUT_SECS: &str = "600";

/// Compress dialog: target archive name, format choice, and whether
/// the zip option has a tool behind it on this machine.
pub(super) struct CompressDialog {
    pub(super) name: input::Field,
    pub(super) zip: bool,
    pub(super) zip_available: bool,
}

/// (file-name suffix, archive kind), longest first: a name classifies
/// by the first suffix that matches, so ".tar.gz" must sit before
/// ".gz" in the table.
pub(super) const ARCHIVE_SUFFIXES: [(&str, &str); 16] = [
    (".tar.gz", "tar.gz"),
    (".tgz", "tar.gz"),
    (".tar.bz2", "tar.bz2"),
    (".tbz2", "tar.bz2"),
    (".tar.xz", "tar.xz"),
    (".txz", "tar.xz"),
    (".tar.zst", "tar.zst"),
    (".tzst", "tar.zst"),
    (".tar", "tar"),
    (".zip", "zip"),
    (".7z", "7z"),
    (".rar", "rar"),
    (".gz", "gz"),
    (".bz2", "bz2"),
    (".xz", "xz"),
    (".zst", "zst"),
];

/// What kind of archive is this file name, if any?
pub(super) fn archive_kind(name: &str) -> Option<&'static str> {
    let lower = name.to_lowercase();
    archive_suffix(&lower).map(|(_, kind)| kind)
}

/// The (suffix, kind) pair whose suffix the name ends with. Used by
/// both the kind lookup and the stem strip, so the strip always takes
/// the suffix that actually matched.
pub(super) fn archive_suffix(lower: &str) -> Option<(&'static str, &'static str)> {
    ARCHIVE_SUFFIXES
        .iter()
        .find(|(suffix, _)| lower.ends_with(suffix))
        .copied()
}

/// The file name with its archive suffix stripped, for the folder an
/// extraction unpacks into.
pub(super) fn archive_stem(name: &str) -> Option<String> {
    let lower = name.to_lowercase();
    let (suffix, _) = archive_suffix(&lower)?;
    // The suffix is ASCII, so it is the same byte length in the
    // original name and the slice lands on a char boundary. Stripping
    // the kind's long spelling instead is how "1.tgz" used to compute
    // 5 - 7 and panic.
    let stem_end = name.len().checked_sub(suffix.len())?;
    Some(name[..stem_end].to_string())
}

pub(super) fn is_archive(name: &str) -> bool {
    archive_kind(name).is_some()
}

impl Browser {
    /// Extract the cursor entry's archive into a folder named after
    /// it, via the op queue so busy/progress come for free.
    pub(super) fn extract_selection(&mut self, cx: &mut Context<Self>) {
        self.menu = None;
        let entry = self
            .tab()
            .cursor
            .and_then(|ix| self.tab().entries.get(ix))
            .cloned();
        let Some(entry) = entry.filter(|e| !e.is_dir && e.item.is_none()) else {
            return;
        };
        let Some(stem) = archive_stem(&entry.name) else {
            self.status = "not an archive".into();
            cx.notify();
            return;
        };
        // an archive named only ".zip" has no stem: run_extract names
        // that folder "Extracted"
        let stem = if stem.is_empty() {
            "Extracted".to_string()
        } else {
            stem
        };
        let Some(dest) = entry.path.parent().map(|dir| dir.join(stem)) else {
            return;
        };
        self.enqueue(
            vec![Op::Extract {
                archive: entry.path.clone(),
                dest,
            }],
            cx,
        );
    }

    pub(super) fn open_compress_dialog(&mut self, cx: &mut Context<Self>) {
        self.menu = None;
        if matches!(self.tab().source, Source::Dir(_)) && !self.tab().selection.is_empty() {
            let default_name = self
                .tab()
                .entries
                .iter()
                .find(|e| self.tab().selection.contains(&e.key))
                .and_then(|e| e.path.file_stem().map(|s| s.to_string_lossy().into_owned()))
                .unwrap_or_else(|| "archive".into());
            self.compress = Some(CompressDialog {
                name: input::Field::new(format!("{default_name}.tar.gz")),
                zip: false,
                zip_available: have_tool("file-roller"),
            });
            cx.notify();
        }
    }

    /// Flip the dialog's format and keep the name field honest: a
    /// trailing .tar.gz becomes .zip and vice versa; custom names
    /// without the other suffix are left alone.
    pub(super) fn set_zip_format(dialog: &mut CompressDialog, zip: bool) {
        if dialog.zip == zip {
            return;
        }
        let (want, other): (&str, &str) = if zip {
            (".zip", ".tar.gz")
        } else {
            (".tar.gz", ".zip")
        };
        if dialog.name.buf.to_lowercase().ends_with(other) {
            let stem_len = dialog.name.buf.len() - other.len();
            dialog.name.buf = format!("{}{want}", &dialog.name.buf[..stem_len]);
            dialog.name.cursor = dialog.name.cursor.min(dialog.name.buf.len());
            dialog.name.sel = None;
        }
        dialog.zip = zip;
    }

    /// Build the archive from the dialog: name, format, selection.
    pub(super) fn compress_create(&mut self, cx: &mut Context<Self>) {
        let Some(dialog) = self.compress.take() else {
            return;
        };
        let name = dialog.name.text().trim().to_string();
        if name.is_empty() {
            return;
        }
        let Some(dir) = self.tab().current_dir().map(Path::to_path_buf) else {
            return;
        };
        let archive = dir.join(&name);
        let suffix = if dialog.zip { ".zip" } else { ".tar.gz" };
        let archive = if name.to_lowercase().ends_with(suffix) {
            archive
        } else {
            dir.join(format!("{name}{suffix}"))
        };
        let files: Vec<PathBuf> = self
            .tab()
            .entries
            .iter()
            .filter(|e| self.tab().selection.contains(&e.key))
            .map(|e| e.path.clone())
            .collect();
        log::info!(
            "compress: {} item(s) into {} (zip={})",
            files.len(),
            archive.display(),
            dialog.zip
        );
        self.enqueue(vec![Op::Compress { files, archive }], cx);
    }

    pub(super) fn compress_overlay(&self, cx: &mut Context<Self>) -> Option<Div> {
        let dialog = self.compress.as_ref()?;
        let count = self.tab().selection.len();
        Some(
            div()
                .absolute()
                .inset_0()
                // block the listing underneath: without this, clicks on
                // the dialog's buttons also land on the catcher behind
                // and wipe the selection (Create then finds nothing)
                .occlude()
                .flex()
                .items_center()
                .justify_center()
                .bg(rgba(0x00000066))
                .child(
                    div()
                        .w(px(380.))
                        .flex()
                        .flex_col()
                        .gap_3()
                        .p_4()
                        .rounded_md()
                        .bg(theme::sidebar())
                        .border_1()
                        .border_color(theme::border())
                        .shadow_lg()
                        .text_size(px(13.))
                        .child(
                            div()
                                .text_size(px(14.))
                                .text_color(theme::text())
                                .child(format!(
                                    "Compress {} item{} into an archive",
                                    count,
                                    if count == 1 { "" } else { "s" }
                                )),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .border_1()
                                .border_color(theme::accent())
                                .rounded_sm()
                                .px_1()
                                .py_0p5()
                                .text_color(theme::text())
                                .relative()
                                .children(self.ime_anchor(ime::ImeTarget::CompressName, cx))
                                .children(input::field_children(
                                    &dialog.name,
                                    false,
                                    true,
                                    "archive name",
                                )),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1()
                                .child(
                                    div()
                                        .id("fmt-tgz")
                                        .px_2()
                                        .py_0p5()
                                        .rounded_sm()
                                        .cursor_pointer()
                                        .text_color(if dialog.zip {
                                            theme::text_dim()
                                        } else {
                                            theme::accent()
                                        })
                                        .bg(if dialog.zip {
                                            theme::clear()
                                        } else {
                                            theme::row()
                                        })
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            if let Some(dialog) = this.compress.as_mut() {
                                                Self::set_zip_format(dialog, false);
                                            }
                                            cx.notify();
                                        }))
                                        .child("tar.gz"),
                                )
                                .child(if dialog.zip_available {
                                    div()
                                        .id("fmt-zip")
                                        .px_2()
                                        .py_0p5()
                                        .rounded_sm()
                                        .cursor_pointer()
                                        .text_color(if dialog.zip {
                                            theme::accent()
                                        } else {
                                            theme::text_dim()
                                        })
                                        .bg(if dialog.zip {
                                            theme::row()
                                        } else {
                                            theme::clear()
                                        })
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            if let Some(dialog) = this.compress.as_mut() {
                                                Self::set_zip_format(dialog, true);
                                            }
                                            cx.notify();
                                        }))
                                        .child("zip")
                                        .into_any_element()
                                } else {
                                    div()
                                        .px_2()
                                        .py_0p5()
                                        .text_color(theme::text_dim())
                                        .child("zip needs file-roller")
                                        .into_any_element()
                                }),
                        )
                        .child(
                            div()
                                .flex()
                                .justify_end()
                                .gap_2()
                                .child(
                                    div()
                                        .id("compress-cancel")
                                        .px_3()
                                        .py_1()
                                        .rounded_sm()
                                        .cursor_pointer()
                                        .text_color(theme::text_dim())
                                        .hover(|this| this.text_color(theme::text()))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.compress = None;
                                            cx.notify();
                                        }))
                                        .child("Cancel"),
                                )
                                .child(
                                    div()
                                        .id("compress-create")
                                        .px_3()
                                        .py_1()
                                        .rounded_sm()
                                        .cursor_pointer()
                                        .text_color(theme::accent())
                                        .bg(theme::row())
                                        .hover(|this| this.bg(theme::row_hover()))
                                        .on_click(
                                            cx.listener(|this, _, _, cx| this.compress_create(cx)),
                                        )
                                        .child("Create"),
                                ),
                        ),
                ),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn archive_detection_and_stems() {
        assert_eq!(archive_kind("backup.tar.gz"), Some("tar.gz"));
        assert_eq!(archive_kind("PHOTO.ZIP"), Some("zip"));
        assert_eq!(archive_kind("readme.md"), None);
        assert_eq!(archive_stem("backup.tar.gz").as_deref(), Some("backup"));
        assert_eq!(archive_stem("site.tar.xz").as_deref(), Some("site"));
        assert_eq!(archive_stem("notes.zip").as_deref(), Some("notes"));
        // short names: the short suffixes map to long kind spellings,
        // and stripping the kind's spelling instead of the matched
        // suffix used to underflow ("1.tgz" is 5 bytes minus 7) or
        // mangle the stem ("abc.tgz" stripped to "")
        assert_eq!(archive_stem("1.tgz").as_deref(), Some("1"));
        assert_eq!(archive_stem("abc.tgz").as_deref(), Some("abc"));
        assert_eq!(archive_stem("SHOT.TGZ").as_deref(), Some("SHOT"));
        assert_eq!(archive_stem("b.tbz2").as_deref(), Some("b"));
    }

    #[test]
    fn extract_and_compress_round_trip() {
        // only when tar exists (it does in the build container)
        if !have_tool("tar") {
            return;
        }
        let room = std::env::temp_dir().join(format!("koguma-test-{}", std::process::id()));
        fs::create_dir_all(&room).unwrap();
        let src = room.join("hello.txt");
        fs::write(&src, "hi there\n").unwrap();
        let archive = room.join("bundle.tar.gz");

        let made = Op::Compress {
            files: vec![src.clone()],
            archive: archive.clone(),
        };
        if let Err(err) = made.run(&RunState::new(1)) {
            panic!("compress failed: {err}");
        }
        assert!(archive.exists(), "archive should exist after compress");

        fs::remove_file(&src).unwrap();
        let op = Op::Extract {
            archive: archive.clone(),
            dest: room.join("bundle"),
        };
        op.run(&RunState::new(1)).unwrap();
        let restored = room.join("bundle/hello.txt");
        assert!(restored.exists(), "extract should restore the file");
        assert_eq!(fs::read_to_string(&restored).unwrap(), "hi there\n");

        let _ = fs::remove_dir_all(&room);
    }

    #[test]
    fn zip_toggle_swaps_known_suffixes_only() {
        let mut dialog = CompressDialog {
            name: input::Field::new("crew.tar.gz"),
            zip: false,
            zip_available: true,
        };
        Browser::set_zip_format(&mut dialog, true);
        assert_eq!(dialog.name.text(), "crew.zip");
        assert!(dialog.zip);
        Browser::set_zip_format(&mut dialog, false);
        assert_eq!(dialog.name.text(), "crew.tar.gz");

        // custom names without a known suffix stay as typed; Create
        // appends the chosen suffix at build time
        dialog.name = input::Field::new("backup 2026");
        Browser::set_zip_format(&mut dialog, true);
        assert_eq!(dialog.name.text(), "backup 2026");
        assert!(dialog.zip);
        Browser::set_zip_format(&mut dialog, false);
        assert_eq!(dialog.name.text(), "backup 2026");
    }
}
