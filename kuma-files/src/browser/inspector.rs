//! The details pane: properties of the selected file, folder sizes,
//! free space, the video and audio preview, and where the pane docks.

use super::*;

/// The details pane's video slot: a bounded preview loop of the
/// clip's head (the poster stands in where the head could not be
/// turned into a loop), or the named codec-missing state (the
/// portability rule: a missing codec is honest degradation, not a
/// generic failure).
#[derive(Clone)]
pub(super) enum VideoPoster {
    Frame(Arc<gpui::RenderImage>),
    CodecMissing,
}

/// Free bytes on the volume holding dir, the platform's statvfs read.
pub(super) fn free_bytes(dir: &Path) -> Option<u64> {
    kuma_platform::sysfs::statvfs_free_bytes(dir)
}

/// The auto-dock rule behind the inspector's responsive pane: right
/// when the window is wide, bottom when narrow, keep the current dock
/// in the hysteresis band between the two thresholds.
pub(super) fn auto_dock_for(width: f32, current_bottom: bool) -> Option<bool> {
    if width >= 1024.0 {
        Some(false)
    } else if width < 950.0 {
        Some(true)
    } else {
        None
    }
    .filter(|bottom| *bottom != current_bottom)
}

/// Total bytes of a directory tree: regular files only, errors
/// skipped, depth-capped like the copy walk so a mount cycle errors
/// out instead of spinning. Symlinks are not followed (the entry's
/// own file type is the voice, so a link is neither counted nor
/// walked).
pub(super) fn dir_size_tree(dir: &Path, depth: usize) -> io::Result<u64> {
    if depth > COPY_DEPTH_CAP {
        return Err(io::Error::other("directory tree too deep (a mount cycle?)"));
    }
    let mut total = 0u64;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let ft = entry.file_type()?;
        if ft.is_dir() {
            total += dir_size_tree(&entry.path(), depth + 1).unwrap_or(0);
        } else if ft.is_file() {
            total += entry.metadata().map(|m| m.len()).unwrap_or(0);
        }
    }
    Ok(total)
}

/// One label/value line in the properties card.
/// The details' label column: wide enough for "permissions".
pub(super) const LABEL_W: f32 = 80.;

pub(super) fn prop_row(label: &str, value: String) -> Div {
    div()
        .flex()
        .gap_3()
        .child(
            div()
                .w(px(LABEL_W))
                .flex_none()
                .text_color(theme::text_dim())
                .child(label.to_string()),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_color(theme::text())
                .child(value),
        )
}

pub(super) fn mode_string(mode: u32) -> String {
    let mut out = String::with_capacity(9);
    for shift in [6, 3, 0] {
        let bits = (mode >> shift) & 7;
        out.push(if bits & 4 != 0 { 'r' } else { '-' });
        out.push(if bits & 2 != 0 { 'w' } else { '-' });
        out.push(if bits & 1 != 0 { 'x' } else { '-' });
    }
    out
}

impl Browser {
    /// The inspector's size for a directory: a cached du, or a
    /// background walk just started. The walk is deduped with an
    /// in-flight marker and keyed by the directory's mtime, so a
    /// changed tree re-measures and a pending one never respawns.
    /// `None` while nothing measured yet (the row shows an ellipsis
    /// until the notify repaints it).
    pub(super) fn dir_size_for(&self, path: &Path, cx: &mut Context<Self>) -> Option<u64> {
        let mtime = fs::metadata(path)
            .ok()?
            .modified()
            .ok()?
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?
            .as_secs() as i64;
        let mut cache = self.dir_sizes.lock().unwrap_or_else(|p| p.into_inner());
        match cache.get(path) {
            Some((Some(at), bytes)) if *at == mtime => return Some(*bytes),
            // a walk is already in flight (or its start raced a
            // change and the finished walk will settle it)
            Some((None, _)) => return None,
            _ => {}
        }
        // mark in flight before spawning: the render loop calls this
        // again before the walk lands
        cache.insert(path.to_path_buf(), (None, 0));
        drop(cache);
        let key = path.to_path_buf();
        cx.spawn(async move |this, cx| {
            let dir = key.clone();
            let bytes = cx
                .background_spawn(async move { dir_size_tree(&dir, 0).unwrap_or(0) })
                .await;
            let update = this.update(cx, |this, cx| {
                this.dir_sizes
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .insert(key, (Some(mtime), bytes));
                cx.notify();
            });
            if let Err(err) = update {
                log::error!("dir size update failed: {err:#}");
            }
        })
        .detach();
        None
    }

    /// Fetch free bytes for the tab's volume in the background. Safe
    /// to call every render: deduped by directory, refreshed whenever
    /// navigation lands somewhere new.
    pub(super) fn request_free_space(&mut self, cx: &mut Context<Self>) {
        let Some(dir) = self.tab().current_dir().map(Path::to_path_buf) else {
            return;
        };
        if self.free_inflight.is_some()
            || self
                .free_space
                .as_ref()
                .is_some_and(|(cached, _)| *cached == dir)
        {
            return;
        }
        self.free_inflight = Some(dir.clone());
        let bg_dir = dir.clone();
        cx.spawn(async move |this, cx| {
            let bytes = cx
                .background_spawn(async move { free_bytes(&bg_dir) })
                .await;
            let update = this.update(cx, |this, cx| {
                this.free_inflight = None;
                if let Some(bytes) = bytes {
                    this.free_space = Some((dir, bytes));
                    cx.notify();
                }
            });
            if let Err(err) = update {
                log::error!("free space update failed: {err:#}");
            }
        })
        .detach();
    }

    /// Move the info panel between the right edge and the bottom edge.
    /// Auto dock from the window width, with hysteresis so a window
    /// resting near the threshold never flickers between docks: right
    /// at 1024 and up, back to bottom only below 950, unchanged in
    /// between.
    pub(super) fn auto_dock(&mut self, window: &mut Window) {
        if self.inspector_lock.is_some() {
            return;
        }
        let width = window.viewport_size().width.as_f32();
        if let Some(bottom) = auto_dock_for(width, self.inspector_bottom) {
            self.inspector_bottom = bottom;
        }
    }

    pub(super) fn flip_inspector(&mut self, cx: &mut Context<Self>) {
        self.inspector_bottom = !self.inspector_bottom;
        // in auto mode the next render would snap the dock straight
        // back, so a manual flip pins the panel where it is put
        self.inspector_lock = Some(self.inspector_bottom);
        self.save_state(cx);
        cx.notify();
    }

    /// The lock between chevron and close: pin the panel to its
    /// current dock, or release it back to the window-width rule.
    pub(super) fn toggle_inspector_lock(&mut self, cx: &mut Context<Self>) {
        self.inspector_lock = match self.inspector_lock {
            None => Some(self.inspector_bottom),
            Some(_) => None,
        };
        let status = match self.inspector_lock {
            Some(true) => "pane pinned to the bottom",
            Some(false) => "pane pinned to the right",
            None => "pane follows the window width",
        };
        self.status = status.into();
        self.save_state(cx);
        cx.notify();
    }

    /// Alt+Enter: show or hide the info rail.
    pub(super) fn toggle_inspector(&mut self, cx: &mut Context<Self>) {
        self.inspector = !self.inspector;
        if !self.inspector {
            self.preview_key = None;
            self.text_preview = None;
        }
        self.save_state(cx);
        cx.notify();
    }

    /// The modal overlay for unresolved paste conflicts. `None` (rendered
    /// as no child) when no paste is waiting on a decision.
    /// Render-time sync for the details pane's media slot: while a
    /// media file (video, or audio-only) sits selected with the pane
    /// open, arm a settle kick on the first paint and spawn one
    /// preview decode (the bounded head loop at 256, poster fallback
    /// inside; an mp3's embedded art lands through the same path)
    /// plus one header read once the selection has rested out the
    /// delay. A fast arrow-through a media folder therefore spends
    /// one or two in-process decodes, not one per entry passed. The
    /// grid and the search preview keep type icons, always.
    pub(super) fn sync_sel_video(&mut self, cx: &mut Context<Self>) {
        if !self.inspector || self.quicklook.is_some() {
            // nothing feeds while the pane is closed or Quick Look
            // owns the preview; a spent kick re-arms on its return
            self.sel_video_kick = None;
            return;
        }
        let entry = self
            .tab()
            .cursor
            .and_then(|ix| self.tab().entries.get(ix).cloned());
        let entry = match entry {
            Some(entry)
                if !entry.is_dir
                    && (icons::is_video(&entry.name) || icons::is_audio(&entry.name)) =>
            {
                entry
            }
            _ => {
                // not a media file under the cursor: nothing may paint
                // from a stale slot, and a resting timer must learn
                // it lost the race
                if let Some((_, poster)) = self.sel_video.take()
                    && let VideoPoster::Frame(image) = poster
                {
                    cx.drop_image(image, None);
                }
                self.sel_video_len = None;
                self.sel_video_kick = None;
                self.sel_video_gen += 1;
                return;
            }
        };
        let key = entry.key.clone();
        if self.sel_video.as_ref().is_some_and(|(k, _)| *k == key)
            && self.sel_video_len.as_ref().is_some_and(|(k, _)| *k == key)
        {
            return; // both landed for this selection
        }
        if self.sel_video_kick.as_ref().is_some_and(|(k, _)| *k == key) {
            return; // settle already armed (or spent) for this selection
        }
        self.sel_video_len = None;
        self.sel_video_kick = Some((key.clone(), entry.path.clone()));
        self.sel_video_gen += 1;
        let generation = self.sel_video_gen;
        let path = entry.path.clone();
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(200))
                .await;
            let still = this
                .update(cx, |this, _| this.sel_video_gen == generation)
                .unwrap_or(false);
            if !still {
                return;
            }
            let bg_path = path.clone();
            let poster = cx
                .background_spawn(async move {
                    std::panic::catch_unwind(|| crate::video::decode_preview(&bg_path, 256))
                        .unwrap_or(Err(crate::video::PosterFail::Empty))
                })
                .await;
            let bg_path = path.clone();
            let len = cx
                .background_spawn(async move {
                    // videos read the header through the poster's
                    // probe (which also lands the dimensions); an
                    // audio-only file has no video stream, so the
                    // duration-only read stands in
                    crate::video::probe(&bg_path)
                        .map(|(secs, _, _)| secs)
                        .or_else(|| crate::video::probe_duration(&bg_path))
                        .and_then(crate::video::duration_label)
                })
                .await;
            let update = this.update(cx, |this, cx| {
                if this.sel_video_gen != generation {
                    return; // the selection moved on; both lands are stale
                }
                match poster {
                    Ok(render) => {
                        this.replace_sel_video(
                            key.clone(),
                            VideoPoster::Frame(Arc::new(render)),
                            cx,
                        );
                    }
                    // the named state: libav parsed the container but
                    // has no decoder for the codec
                    Err(crate::video::PosterFail::CodecMissing) => {
                        this.replace_sel_video(key.clone(), VideoPoster::CodecMissing, cx);
                    }
                    // fail-soft: the icon stands in, the kick stays
                    // spent so the misses do not respawn
                    Err(crate::video::PosterFail::Empty) => {}
                }
                if let Some(len) = len {
                    this.sel_video_len = Some((key.clone(), len));
                }
                cx.notify();
            });
            if let Err(err) = update {
                log::error!("details video preview failed: {err:#}");
            }
        })
        .detach();
    }

    /// The length row's value for the selected media file (video or
    /// audio-only), when its header read landed under the entry's key.
    pub(super) fn video_len_label(&self, entry: &Entry) -> Option<String> {
        self.sel_video_len
            .as_ref()
            .filter(|(k, _)| *k == entry.key)
            .map(|(_, len)| len.clone())
    }

    /// Swap the details pane's poster slot, releasing the old
    /// frame's atlas tile when the slot held one (ADR-0016: the img
    /// element never drops the tile it paints).
    pub(super) fn replace_sel_video(
        &mut self,
        key: PathBuf,
        poster: VideoPoster,
        cx: &mut Context<Self>,
    ) {
        if let Some((_, old)) = self.sel_video.replace((key, poster))
            && let VideoPoster::Frame(old) = old
        {
            cx.drop_image(old, None);
        }
    }

    /// The info panel: preview plus metadata, following the cursor
    /// entry. Nothing is snapshotted; metadata is read fresh each
    /// render (one stat syscall while open). Docked right by default,
    /// or along the bottom edge when the user prefers landscape room.
    pub(super) fn inspector_panel(&self, bottom: bool, cx: &mut Context<Self>) -> Div {
        let entry = self.tab().cursor.and_then(|ix| self.tab().entries.get(ix));
        let meta = entry.and_then(|e| fs::symlink_metadata(&e.path).ok());
        let mode = meta.as_ref().map(|m| m.permissions().mode());
        let modified = meta.as_ref().and_then(|m| {
            m.modified().ok().and_then(|t| {
                t.duration_since(std::time::UNIX_EPOCH)
                    .ok()
                    .map(|d| d.as_secs() as i64)
            })
        });
        let is_dir = entry.is_some_and(|e| e.is_dir);
        let size = entry.and_then(|e| {
            if e.is_dir {
                None
            } else {
                meta.as_ref().map(|m| m.len())
            }
        });
        // a directory's du: cached, measured on demand in the
        // background (never for trash rows, whose paths point at
        // the live originals)
        let dir_size = if is_dir && !matches!(self.tab().source, Source::Trash | Source::Recent) {
            entry.and_then(|e| self.dir_size_for(&e.path, cx).map(human_size))
        } else {
            None
        };

        // preview: the video slot (the animated loop, or its
        // while-decoding static stand-ins), image thumb, text
        // snippet, or the type icon. The video slot leads because
        // videos also have grid thumbs: the static poster must only
        // hold the pane until the loop lands.
        let preview: AnyElement = if let Some(poster) = entry.and_then(|e| {
            self.sel_video
                .as_ref()
                .filter(|(k, _)| *k == e.key)
                .map(|(_, p)| p.clone())
        }) {
            match poster {
                VideoPoster::Frame(render) => img(ImageSource::Render(render))
                    // the element id is what keys the persistent
                    // element state: without it the img element has
                    // no frame clock and the loop paints its first
                    // frame forever
                    .id("video-preview")
                    .size_full()
                    .object_fit(ObjectFit::Contain)
                    .into_any_element(),
                // the named state: libav parsed the container but
                // this system's libav has no decoder for the codec
                // (Fedora's stripped libavcodec-free, say). Honest
                // degradation, never a generic failure
                VideoPoster::CodecMissing => div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .child(
                        entry
                            .map(|e| self.entry_icon(e, px(56.)))
                            .unwrap_or_else(|| div().into_any_element()),
                    )
                    .child(
                        div()
                            .debug_selector(|| "codec-missing".into())
                            .max_w(px(180.))
                            .text_size(px(11.))
                            .text_color(theme::text_dim())
                            .child("codec unavailable in this system's libav"),
                    )
                    .into_any_element(),
            }
        } else if let Some(render) = entry.and_then(|e| self.thumb_hit(e)) {
            img(ImageSource::Render(render))
                .size_full()
                .object_fit(ObjectFit::Contain)
                .into_any_element()
        } else if let (Some(entry), Some(text)) = (&entry, &self.text_preview)
            && self.preview_key.as_ref() == Some(&entry.key)
        {
            let mono = div()
                .w_full()
                .h_full()
                .flex()
                .flex_col()
                .gap_px()
                .overflow_hidden()
                .text_size(px(11.))
                .text_color(theme::text())
                .font_family("monospace");
            match text.kind {
                TextKind::Csv => mono.children(
                    csv_lines(&text.lines)
                        .iter()
                        .map(|line| preview_line(line.clone()).text_color(theme::text())),
                ),
                TextKind::Code => mono.children(
                    text.lines
                        .iter()
                        .map(|line| code_line(line).into_any_element()),
                ),
                TextKind::Markdown => div()
                    .w_full()
                    .h_full()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .overflow_hidden()
                    .text_size(px(11.))
                    .text_color(theme::text())
                    .children(md_blocks(text)),
                TextKind::Plain => mono.children(
                    text.lines
                        .iter()
                        .map(|line| preview_line(line.clone()).text_color(theme::text())),
                ),
            }
            .into_any_element()
        } else if let Some(entry) = entry {
            self.entry_icon(entry, px(56.))
        } else {
            div().into_any_element()
        };

        let preview_box = div()
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded_sm()
            .bg(theme::row())
            .border_1()
            .border_color(theme::border())
            .p_2()
            .overflow_hidden()
            .child(preview);

        let locked = self.inspector_lock == Some(bottom);
        let header = div()
            .flex()
            .items_center()
            .justify_end()
            .gap_1()
            .child(
                // dock the panel on the other edge
                div()
                    .id("inspector-dock")
                    .flex()
                    .h(px(20.))
                    .items_center()
                    .px_1()
                    .rounded_sm()
                    .cursor_pointer()
                    .text_color(theme::text_dim())
                    .hover(|this| this.text_color(theme::text()).bg(theme::row_hover()))
                    .on_click(cx.listener(|this, _, _, cx| this.flip_inspector(cx)))
                    .child(
                        svg()
                            .path(if bottom {
                                "icons/chevron_right.svg"
                            } else {
                                "icons/chevron_down.svg"
                            })
                            .size(px(14.))
                            .text_color(theme::text_dim()),
                    ),
            )
            .child(
                // pin the panel to its current dock, or release it
                // back to the window-width rule
                div()
                    .id("inspector-lock")
                    .flex()
                    .h(px(20.))
                    .items_center()
                    .px_1()
                    .rounded_sm()
                    .cursor_pointer()
                    .text_color(if locked {
                        theme::accent()
                    } else {
                        theme::text_dim()
                    })
                    .hover(|this| this.text_color(theme::text()).bg(theme::row_hover()))
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_inspector_lock(cx)))
                    .child(
                        svg()
                            .path(if locked {
                                "icons/lock.svg"
                            } else {
                                "icons/lock_open.svg"
                            })
                            .size(px(14.))
                            .text_color(if locked {
                                theme::accent()
                            } else {
                                theme::text_dim()
                            }),
                    ),
            )
            .child(
                div()
                    .id("inspector-close")
                    .flex()
                    .h(px(20.))
                    .items_center()
                    .px_1()
                    .rounded_sm()
                    .cursor_pointer()
                    .text_color(theme::text_dim())
                    .hover(|this| this.text_color(theme::text()).bg(theme::row_hover()))
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_inspector(cx)))
                    .text_size(px(14.))
                    .child("×"),
            );

        // the details, in reading order; the bottom dock splits them
        // into two columns, the side dock stacks them
        let first: Vec<Div> = [
            entry.map(|e| prop_row("name", e.name.clone())),
            entry.map(|e| prop_row("kind", friendly_kind(&e.name, e.is_dir))),
            entry.map(|e| prop_row("path", e.path.display().to_string())),
            entry.map(|_| {
                prop_row(
                    "size",
                    size.map(human_size)
                        .or(dir_size)
                        .unwrap_or_else(|| if is_dir { "…".into() } else { "0 B".into() }),
                )
            }),
        ]
        .into_iter()
        .flatten()
        .collect();
        let mut second: Vec<Div> = [
            entry.map(|_| {
                prop_row(
                    "modified",
                    modified
                        .map(|secs| relative_time(secs, now_secs()))
                        .unwrap_or_default(),
                )
            }),
            entry
                .and_then(|e| self.video_len_label(e))
                .map(|len| prop_row("length", len)),
            entry.map(|_| prop_row("permissions", mode.map(mode_string).unwrap_or_default())),
        ]
        .into_iter()
        .flatten()
        .collect();
        second.extend(self.checksum_rows(cx));
        let column = || div().flex().flex_col().gap_2().min_w_0();
        if bottom {
            div()
                .w_full()
                .flex_none()
                .h(px(220.))
                .min_h_0()
                .flex()
                .gap_3()
                .p_3()
                .overflow_hidden()
                .text_size(px(13.))
                .bg(theme::sidebar())
                .border_t_1()
                .border_color(theme::border())
                .child(
                    preview_box
                        .w(relative(0.3))
                        .max_w(px(280.))
                        .flex_none()
                        .h_full(),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .min_h_0()
                        .overflow_hidden()
                        .flex()
                        .flex_col()
                        .gap_3()
                        .child(header)
                        .child(
                            div()
                                .flex()
                                .gap_6()
                                .min_w_0()
                                .child(column().flex_1().children(first))
                                .child(column().flex_1().children(second)),
                        ),
                )
        } else {
            div()
                .w(px(280.))
                .flex_none()
                .h_full()
                .flex()
                .flex_col()
                .gap_3()
                .p_3()
                .overflow_hidden()
                .text_size(px(13.))
                .bg(theme::sidebar())
                .border_l_1()
                .border_color(theme::border())
                .child(header)
                .child(preview_box.w_full().h(px(200.)))
                .child(column().children(first).children(second))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn free_bytes_reports_a_volume() {
        assert!(free_bytes(Path::new("/tmp")).is_some_and(|n| n > 0));
        assert!(free_bytes(Path::new("/no/such/dir/anywhere")).is_none());
    }

    #[test]
    fn auto_dock_flips_with_hysteresis() {
        // wide: right; narrow: bottom; the band in between keeps the
        // current dock so a resting window cannot flicker
        assert_eq!(auto_dock_for(1200.0, true), Some(false));
        assert_eq!(auto_dock_for(1024.0, true), Some(false));
        assert_eq!(auto_dock_for(1000.0, true), None);
        assert_eq!(auto_dock_for(1000.0, false), None);
        assert_eq!(auto_dock_for(949.0, false), Some(true));
        assert_eq!(auto_dock_for(700.0, false), Some(true));
        // already on the target dock: nothing to change
        assert_eq!(auto_dock_for(1200.0, false), None);
        assert_eq!(auto_dock_for(700.0, true), None);
    }

    #[test]
    fn details_video_codec_missing_is_named() {
        let lab = Lab::new("video-codec-missing");
        // whether libav lacks a codec's decoder is a runtime fact
        // of the system (the free build ships the common decoders,
        // so no file in this container can trigger it end to end):
        // inject the named state and assert the pane says so
        fs::write(lab.dir.join("clip.mp4"), b"not a video").unwrap();
        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(icons::Assets),
        );
        let mut window = open_browser(&mut app, &lab.dir);
        window.update(|browser, window, cx| {
            // dirs first: sub, a.txt, b.txt, c.txt, clip.mp4
            browser.jump_cursor(4, cx);
            browser.sel_video = Some((lab.dir.join("clip.mp4"), VideoPoster::CodecMissing));
            cx.notify();
            window.refresh();
        });
        window.update(|browser, window, _| {
            let bounds = window
                .debug_element_bounds("codec-missing")
                .expect("the codec-missing caption never painted");
            assert!(bounds.size.width > px(0.) && bounds.size.height > px(0.));
            // the slot survives the pane's sync: the matching key
            // is not cleared, not overwritten by the fail-soft
            assert!(matches!(
                browser.sel_video.as_ref().map(|(_, poster)| poster),
                Some(VideoPoster::CodecMissing)
            ));
        });
    }

    #[test]
    fn details_video_preview_lands_a_loop() {
        let lab = Lab::new("video-preview");
        // the committed fixture decodes in-process: no CLI, no GPU
        fs::copy("tests/fixtures/sample.mp4", lab.dir.join("clip.mp4")).unwrap();
        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(icons::Assets),
        );
        let mut window = open_browser(&mut app, &lab.dir);
        window.update(|browser, _, cx| {
            // dirs first: sub, a.txt, b.txt, c.txt, clip.mp4
            browser.jump_cursor(4, cx);
        });
        app.advance_clock(std::time::Duration::from_millis(250)); // the settle kick
        app.run_until_parked(); // the decode lands
        window.update(|browser, _, _| {
            let (_, poster) = browser
                .sel_video
                .as_ref()
                .filter(|(k, _)| *k == lab.dir.join("clip.mp4"))
                .expect("the preview never landed");
            match poster {
                VideoPoster::Frame(render) => {
                    // the one-second fixture loops whole: more than
                    // a poster
                    assert!(render.frame_count() >= 2);
                }
                VideoPoster::CodecMissing => panic!("codec-missing on a healthy fixture"),
            }
        });
    }

    #[test]
    fn details_pane_shows_epub_covers_and_skips_corrupt_ones() {
        let lab = Lab::new("rail-epub-thumb");
        let mut png = Vec::new();
        image::DynamicImage::new_rgb8(1, 1)
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let opf = br#"<?xml version="1.0"?>
            <package xmlns="http://www.idpf.org/2007/opf" version="3.0">
              <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
                <dc:title>Neuromancer</dc:title>
              </metadata>
              <manifest>
                <item id="cover" href="cover.png" properties="cover-image"/>
              </manifest>
              <spine/>
            </package>"#;
        let container = br#"<?xml version="1.0"?>
            <container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
              <rootfiles><rootfile full-path="OEBPS/content.opf"/></rootfiles>
            </container>"#;
        fs::write(
            lab.dir.join("zz.epub"),
            crate::epub::tests::write_epub(&[
                ("META-INF/container.xml", container),
                ("OEBPS/content.opf", opf),
                ("OEBPS/cover.png", &png),
            ]),
        )
        .unwrap();
        // a second, corrupt epub: decode lands empty, no thumb
        fs::write(lab.dir.join("bad.epub"), b"not a zip").unwrap();
        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(icons::Assets),
        );
        let mut window = open_browser(&mut app, &lab.dir);
        window.update(|browser, _, cx| {
            browser.inspector = true;
            // dirs first: sub, a.txt, b.txt, c.txt, bad.epub, zz.epub
            browser.jump_cursor(5, cx);
        });
        app.run_until_parked(); // the rail feed + cover decode land
        window.update(|browser, _, _| {
            assert!(browser.thumbs.contains_key(&lab.dir.join("zz.epub")));
            assert!(!browser.thumbs.contains_key(&lab.dir.join("bad.epub")));
        });
        app.run_until_parked();
    }

    #[test]
    fn details_video_settles_then_fails_soft() {
        let lab = Lab::new("details-video");
        // a junk mp4 decodes to nothing in-process: the poster and
        // the length both come up empty, the icon stands in, and
        // the spent kick keeps the misses from respawning
        fs::write(lab.dir.join("clip.mp4"), b"not a video").unwrap();
        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(icons::Assets),
        );
        let mut window = open_browser(&mut app, &lab.dir);
        window.update(|browser, _, cx| {
            // dirs first: sub, a.txt, b.txt, c.txt, clip.mp4
            browser.jump_cursor(4, cx);
        });
        app.run_until_parked(); // the render arms the settle kick
        window.update(|browser, _, _| {
            assert!(browser.sel_video_kick.is_some());
            assert!(browser.sel_video.is_none());
        });
        app.advance_clock(std::time::Duration::from_millis(250));
        app.run_until_parked(); // the timer wakes, the decodes fail soft
        window.update(|browser, _, _| {
            // spent, not re-armed: no respawn per frame
            assert!(browser.sel_video_kick.is_some());
            assert!(browser.sel_video.is_none());
            assert!(browser.sel_video_len.is_none());
        });
        // selecting a non-video drops everything and kills the timer
        window.update(|browser, _, cx| {
            browser.jump_cursor(1, cx); // a.txt
        });
        app.run_until_parked();
        window.update(|browser, _, _| {
            assert!(browser.sel_video_kick.is_none());
            assert!(browser.sel_video_gen > 1);
        });
    }

    #[test]
    fn details_video_length_row_follows_the_key() {
        let lab = Lab::new("details-video-len");
        fs::write(lab.dir.join("clip.mp4"), b"not a video").unwrap();
        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(icons::Assets),
        );
        let mut window = open_browser(&mut app, &lab.dir);
        window.update(|browser, _, _| {
            let key = browser.tab().entries[4].key.clone();
            browser.sel_video_len = Some((key, "3:25".to_string()));
            let entry = browser.tab().entries[4].clone();
            assert_eq!(browser.video_len_label(&entry).as_deref(), Some("3:25"));
            let other = browser.tab().entries[1].clone();
            assert_eq!(browser.video_len_label(&other), None);
        });
    }

    #[test]
    fn details_audio_length_lands_and_skips_the_poster() {
        let lab = Lab::new("details-audio");
        // a hand-built 2s mono wav: the header read lands a length
        // row through the audio-only probe; no video stream means no
        // poster, and the icon stands in (fail-soft, kick spent)
        let samples = 44100usize * 2;
        let data_len = samples * 2; // 16-bit mono
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + data_len as u32).to_le_bytes());
        wav.extend_from_slice(b"WAVE");
        wav.extend_from_slice(b"fmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes()); // pcm
        wav.extend_from_slice(&1u16.to_le_bytes()); // mono
        wav.extend_from_slice(&44100u32.to_le_bytes());
        wav.extend_from_slice(&(44100u32 * 2).to_le_bytes()); // byte rate
        wav.extend_from_slice(&2u16.to_le_bytes()); // block align
        wav.extend_from_slice(&16u16.to_le_bytes()); // bits
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&(data_len as u32).to_le_bytes());
        wav.extend_from_slice(&vec![0u8; data_len]);
        fs::write(lab.dir.join("tone.wav"), wav).unwrap();

        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(icons::Assets),
        );
        let mut window = open_browser(&mut app, &lab.dir);
        window.update(|browser, _, cx| {
            // dirs first: sub, a.txt, b.txt, c.txt, tone.wav
            browser.jump_cursor(4, cx);
        });
        app.run_until_parked(); // the render arms the settle kick
        app.advance_clock(std::time::Duration::from_millis(250));
        app.run_until_parked(); // the header read lands
        window.update(|browser, _, _| {
            let len = browser.sel_video_len.as_ref().map(|(_, len)| len.clone());
            assert_eq!(
                len.as_deref(),
                Some("0:02"),
                "the wav's header duration landed"
            );
            // no video stream: no poster, the icon stands in
            assert!(browser.sel_video.is_none());
        });
    }

    #[test]
    fn the_dir_walk_sums_regular_files_only() {
        let dir = test_dir("dir-size");
        fs::create_dir_all(dir.join("sub/deeper")).unwrap();
        fs::write(dir.join("a.bin"), [0u8; 1000]).unwrap();
        fs::write(dir.join("sub").join("b.bin"), [0u8; 250]).unwrap();
        fs::write(dir.join("sub").join("deeper").join("c.bin"), [0u8; 40]).unwrap();
        std::os::unix::fs::symlink(dir.join("a.bin"), dir.join("link.bin")).unwrap();
        assert_eq!(dir_size_tree(&dir, 0).unwrap(), 1000 + 250 + 40);
    }
}
