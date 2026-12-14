//! Quick Look: the preview pane over the listing for images, pages,
//! video, books and text, and the decoders that feed it.

use super::*;

/// Quick Look's decode bound: page-style files decode once at glance
/// scale (the listing's 256px thumbs are too small for a pane). Zoom
/// past the decoded pixels goes soft; re-decode-on-zoom is out of
/// scope (see #34).
pub(crate) const QL_DECODE_MAX: u32 = 2048;

/// The book glance chain's total text budget, in bytes: a chapter
/// caps its own blocks, but the spine decides how many chapters.
pub(super) const BOOK_TEXT_BUDGET: usize = 8 * 1024 * 1024;

/// Quick Look's video loop scale: motion rides the same bounded head
/// loop as the details pane, at glance scale (a 2048 loop would blow
/// the byte budget in a handful of frames). The static poster keeps
/// QL_DECODE_MAX where a loop cannot be built.
pub(crate) const QL_PREVIEW_MAX: u32 = 720;

/// Quick Look's zoom bounds around the fit: 1.0 is fit, 6x is as deep
/// as a glance needs.
pub(crate) const QL_ZOOM_MAX: f32 = 6.0;

/// The whole-file read for the text reading pane caps here; past it
/// the file shows its head and a tail marker says so honestly.
pub(super) const TEXT_READ_MAX: usize = 2 * 1024 * 1024;

/// One line of the reading pane caps here: a single enormous line
/// must not become one enormous layout.
pub(super) const TEXT_LINE_MAX: usize = 4096;

/// Contain-scale for the Quick Look pane: the image fills the smaller
/// ratio, never crops. Degenerate sizes read as "already fit".
pub(crate) fn ql_fit_scale(natural: (f32, f32), avail: (f32, f32)) -> f32 {
    if natural.0 <= 0.0 || natural.1 <= 0.0 || avail.0 <= 0.0 || avail.1 <= 0.0 {
        return 1.0;
    }
    (avail.0 / natural.0).min(avail.1 / natural.1)
}

/// Pan clamps so a zoomed image still covers the pane: at most half
/// the overflow to each side, none when fit.
pub(crate) fn ql_clamp_pan(pan: (f32, f32), display: (f32, f32), avail: (f32, f32)) -> (f32, f32) {
    let max_x = ((display.0 - avail.0) / 2.0).max(0.0);
    let max_y = ((display.1 - avail.1) / 2.0).max(0.0);
    (pan.0.clamp(-max_x, max_x), pan.1.clamp(-max_y, max_y))
}

/// How to style a text snippet in the info panel.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum TextKind {
    Plain,
    Code,
    Csv,
    Markdown,
}

#[derive(Clone)]
pub(super) struct TextPreview {
    pub(super) kind: TextKind,
    /// Arc so the reading pane's deferred list closures can capture
    /// it: a whole-file read is up to tens of thousands of lines and
    /// the pane repaints per frame.
    pub(super) lines: Arc<Vec<String>>,
    /// Parsed markdown, when kind is Markdown; None or empty falls
    /// back to plain lines.
    pub(super) blocks: Option<Arc<Vec<MdBlock>>>,
}

/// Quick Look's own state: which entry it shows (follows the cursor),
/// the image zoom and pan, an active drag's anchor (the pointer
/// position the press started at, plus the pan it started from), and
/// the PDF page under view (`pages` is the count from pdfinfo, `None`
/// while unknown: paging hides itself). For an epub `page` stays 0,
/// the cover; the reader's position lives in `ql_book_at`.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct QuickLook {
    pub(super) path: PathBuf,
    pub(super) zoom: f32,
    pub(super) pan: (f32, f32),
    pub(super) drag_from: Option<(Point<Pixels>, (f32, f32))>,
    pub(super) page: usize,
    pub(super) pages: Option<usize>,
}

/// The Quick Look video pane's player state: the decoder handle plus
/// what is on screen. The pane's machine is Poster (no player landed,
/// or no frame due yet: the poster shows), Playing, Paused, and the
/// ended rest (the stream ran out; the last frame holds). The clock
/// is the audio sink's samples-written clock when there is sound,
/// wall time when muted.
/// The manager's side of the shared video pane: where the pane
/// sits, where failures land, and how its close and rebuild paths
/// run. The state machine itself lives in videopane.
impl videopane::Host for Browser {
    fn pane(&mut self) -> &mut Option<videopane::VideoPane> {
        &mut self.ql_video
    }

    fn open_asked(&mut self) -> &mut bool {
        &mut self.video_player_asked
    }

    fn pane_wants(&self, path: &Path) -> bool {
        self.quicklook.as_ref().is_some_and(|ql| ql.path == path)
    }

    fn pane_failed(&mut self, path: &Path, fail: crate::video::PosterFail) {
        self.ql_failed = Some((path.to_path_buf(), fail));
    }

    fn stop_player(&mut self, cx: &mut Context<Self>) {
        self.stop_video_player(cx);
    }

    fn replay(
        &mut self,
        path: PathBuf,
        target: Option<f64>,
        playing: bool,
        cx: &mut Context<Self>,
    ) {
        self.request_video_player_at(path, target, playing, cx);
    }
}

/// Read a text-ish file whole, capped: the head doubles as the
/// binary smell test (a NUL anywhere in the head means None), the
/// byte cap bounds the read, lines cap individually (one enormous
/// line must not become one enormous layout), and a mid-char cut
/// trims back to a char boundary. Returns (lines, capped, total).
/// Quick Look's reading pane and the viewer's text rung share it.
pub(crate) fn read_text_capped(path: PathBuf) -> Option<(Vec<String>, bool, u64)> {
    let mut file = fs::File::open(&path).ok()?;
    let total = fs::symlink_metadata(&path).ok()?.len();
    // the head doubles as the binary smell test
    let mut head = vec![0u8; 4096];
    let mut filled = io::Read::read(&mut file, &mut head).unwrap_or(0);
    if head[..filled].contains(&0) {
        return None;
    }
    let capped = total > TEXT_READ_MAX as u64;
    let mut buf = vec![0u8; TEXT_READ_MAX];
    buf[..filled].copy_from_slice(&head[..filled]);
    while filled < buf.len() {
        let n = io::Read::read(&mut file, &mut buf[filled..]).ok()?;
        if n == 0 {
            break;
        }
        filled += n;
    }
    // the read may cut mid-char; lossy conversion
    // plus a boundary trim keeps the tail clean
    let mut text = String::from_utf8_lossy(&buf[..filled]).into_owned();
    while !text.is_char_boundary(text.len()) {
        text.pop();
    }
    let lines: Vec<String> = text
        .lines()
        .map(|line| match line.char_indices().nth(TEXT_LINE_MAX) {
            Some((cut, _)) => format!("{}\u{2026}", &line[..cut]),
            None => line.to_string(),
        })
        .collect();
    Some((lines, capped, total))
}

pub(crate) fn text_kind(path: &Path) -> TextKind {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default();
    match ext {
        "csv" => TextKind::Csv,
        "md" | "markdown" => TextKind::Markdown,
        "json" | "toml" | "yaml" | "yml" | "ini" | "conf" | "kdl" | "sh" | "bash" | "zsh"
        | "py" | "rs" | "go" | "c" | "h" | "cpp" | "js" | "ts" | "html" | "xml" | "css"
        | "service" | "desktop" => TextKind::Code,
        _ => TextKind::Plain,
    }
}

/// One styled line for the preview box.
pub(super) fn preview_line(line: String) -> Div {
    div().w_full().truncate().child(line)
}

/// The line-rows reading pane: a uniform list of truncated mono
/// rows, deferred so only the visible window lays out (a 2 MB read
/// is tens of thousands of lines). The wrapper is a flex column and
/// the list grows into it: an Auto-sized deferred element is a
/// zero-content div to taffy and paints nothing without a height.
pub(crate) fn line_list_pane(
    lines: Arc<Vec<String>>,
    scroll: &gpui::UniformListScrollHandle,
) -> Div {
    let count = lines.len();
    div()
        .flex_1()
        .overflow_hidden()
        .m_3()
        .flex()
        .flex_col()
        .child(
            uniform_list("quicklook-text-list", count, move |range, _, _| {
                lines[range.clone()]
                    .iter()
                    .map(|line| {
                        div()
                            .h(px(20.))
                            .w_full()
                            .debug_selector(|| "ql-row".into())
                            .truncate()
                            .text_size(px(13.))
                            .font_family("monospace")
                            .text_color(theme::text())
                            .child(line.clone())
                    })
                    .collect()
            })
            .flex_1()
            .track_scroll(scroll),
        )
}

/// One chapter block for the glance pane: tag-carried typography
/// only, no CSS. Headings size by level and render bold; quotes
/// indent and dim; rules are hairlines.
pub(super) fn chapter_block_view(block: &epub::ChapterBlock) -> Div {
    match block {
        epub::ChapterBlock::Rule => div().w_full().h(px(1.)).bg(theme::row_hover()),
        epub::ChapterBlock::Heading { level, text, runs } => {
            let size = match level {
                1 => 20.0,
                2 => 18.0,
                3 => 17.0,
                _ => 16.0,
            };
            div()
                .w_full()
                .pb_2()
                .text_size(px(size))
                .child(chapter_runs_view(text, runs, theme::text(), true))
        }
        epub::ChapterBlock::Para { text, runs, quote } => {
            let color = if *quote {
                theme::text_dim()
            } else {
                theme::text()
            };
            let mut pane = div().w_full().text_size(px(13.)).pb_2();
            if *quote {
                pane = pane.ml_4();
            }
            pane.child(chapter_runs_view(text, runs, color, false))
        }
    }
}

/// A block's runs as one StyledText: the family is the system UI
/// font, size and line height come from the wrapping div's text
/// style, and the runs carry slant, weight, and color. Run lengths
/// are byte counts summing to the text; the scanner guarantees it.
pub(super) fn chapter_runs_view(
    text: &str,
    runs: &[epub::ChapterRun],
    color: Rgba,
    heading: bool,
) -> StyledText {
    let runs = runs
        .iter()
        .map(|run| {
            let mut font = Font::default();
            if run.italic {
                font.style = FontStyle::Italic;
            }
            if run.bold || heading {
                font.weight = FontWeight::BOLD;
            }
            TextRun {
                len: run.len,
                font,
                color: color.into(),
                background_color: None,
                underline: None,
                strikethrough: None,
            }
        })
        .collect();
    StyledText::new(text.to_string()).with_runs(runs)
}

/// Page count out of pdfinfo's stdout: the "Pages:" line. None when
/// the tool said nothing usable (or said zero).
pub(crate) fn parse_pdf_pages(info: &str) -> Option<usize> {
    info.lines()
        .find_map(|line| line.strip_prefix("Pages:"))
        .and_then(|rest| rest.trim().parse::<usize>().ok())
        .filter(|pages| *pages > 0)
}

/// A code-ish line: keys accented, comments dimmed.
pub(super) fn code_line(line: &str) -> Div {
    let trimmed = line.trim_start();
    let indent = line.len() - trimmed.len();
    let line = preview_line(trimmed.to_string()).pl(px(indent as f32 * 6.6));
    if trimmed.starts_with('#') || trimmed.starts_with("//") {
        line.text_color(theme::text_dim())
    } else if trimmed.starts_with('[') {
        line.text_color(theme::accent())
    } else if trimmed.starts_with('<') {
        line.text_color(theme::text())
    } else if let Some((key, value)) = trimmed.split_once(": ").or_else(|| trimmed.split_once('='))
    {
        div()
            .w_full()
            .flex()
            .gap_1()
            .pl(px(indent as f32 * 6.6))
            .child(
                div()
                    .truncate()
                    .text_color(theme::accent())
                    .child(key.to_string()),
            )
            .child(
                div()
                    .truncate()
                    .text_color(theme::text())
                    .child(value.to_string()),
            )
    } else {
        line.text_color(theme::text())
    }
}

/// A csv preview: cells padded into an aligned mono table, first row
/// as the header. Quote handling is out of scope for a glance.
pub(crate) fn csv_lines(lines: &[String]) -> Vec<String> {
    let rows: Vec<Vec<String>> = lines
        .iter()
        .map(|line| line.split(',').map(str::to_string).collect())
        .collect();
    csv_rows(&rows)
}

/// Pad pre-split rows into the same aligned mono table lines. Splitting
/// is the caller's job so a cell may contain commas: the markdown
/// table path reuses this with its cells still separate.
pub(super) fn csv_rows(rows: &[Vec<String>]) -> Vec<String> {
    let columns = rows.iter().map(|row| row.len()).max().unwrap_or(0).min(12);
    let mut widths = vec![0usize; columns];
    for row in rows {
        for (c, cell) in row.iter().enumerate().take(columns) {
            widths[c] = widths[c].max(cell.chars().count().min(24));
        }
    }
    rows.iter()
        .map(|row| {
            row.iter()
                .enumerate()
                .take(columns)
                .map(|(c, cell)| {
                    let mut cell = cell.to_string();
                    // Count and cut in chars: a byte-indexed truncate lands
                    // mid-character whenever a cell has multibyte text
                    // straddling the cap, which is a panic.
                    if cell.chars().count() > 24 {
                        cell = cell.chars().take(23).collect();
                        cell.push('…');
                    }
                    format!("{cell:<width$}", width = widths[c])
                })
                .collect::<Vec<_>>()
                .join("  ")
                .trim_end()
                .to_string()
        })
        .collect()
}

impl Browser {
    /// Space: open Quick Look over the cursor entry, or close it when
    /// open. Trash rows preview nothing (their key is a .trashinfo
    /// path, not a file worth showing).
    pub(super) fn toggle_quicklook(&mut self, cx: &mut Context<Self>) {
        if self.quicklook.is_some() {
            self.close_quicklook(cx);
            return;
        }
        if self.tab().cursor.is_some() {
            self.quicklook = Some(QuickLook {
                path: PathBuf::new(),
                zoom: 1.0,
                pan: (0.0, 0.0),
                drag_from: None,
                page: 1,
                pages: None,
            });
            self.sync_quicklook(cx);
            // open must paint even when the preview is already
            // cached: nothing else lands afterward to notify
            cx.notify();
        }
    }

    pub(super) fn close_quicklook(&mut self, cx: &mut Context<Self>) {
        if let Some((_, _, image)) = self.ql_render.take() {
            cx.drop_image(image, None);
        }
        self.ql_inflight = None;
        self.stop_video_player(cx);
        self.quicklook = None;
        cx.notify();
    }

    /// Tear the Quick Look player down: the held tile drops (the
    /// registry owns tile lifetime, ADR-0016), the lookahead's
    /// pixels were never uploaded (the Arc release is enough), and
    /// the `Player` dropping wakes the decode thread. Also the
    /// video_player_asked reset, so a reopen asks fresh.
    pub(super) fn stop_video_player(&mut self, cx: &mut Context<Self>) {
        self.video_player_asked = false;
        if let Some(mut vid) = self.ql_video.take()
            && let Some((image, _)) = vid.frame.take()
        {
            cx.drop_image(image, None);
        }
    }

    /// Re-point the open overlay at the cursor entry. Flips land
    /// here, and so does the render after a watcher reshuffle moves
    /// the listing under the overlay. A cursor with nothing to show
    /// closes it.
    pub(super) fn sync_quicklook(&mut self, cx: &mut Context<Self>) {
        let Some(entry) = self
            .tab()
            .cursor
            .and_then(|ix| self.tab().entries.get(ix))
            .filter(|entry| entry.item.is_none())
            .cloned()
        else {
            self.close_quicklook(cx);
            return;
        };
        let moved = self
            .quicklook
            .as_ref()
            .is_some_and(|ql| ql.path != entry.path);
        if moved {
            if let Some(ql) = self.quicklook.as_mut() {
                ql.path = entry.path.clone();
                ql.zoom = 1.0;
                ql.pan = (0.0, 0.0);
                ql.drag_from = None;
                // a different file pages from its own start, and its
                // count (if any) gets asked fresh; an epub opens on
                // its cover (page 0), everything else on page 1
                ql.page = if icons::is_epub(&entry.name) { 0 } else { 1 };
                ql.pages = None;
                self.ql_counting = false;
                // the epub reading chain dies here: the next landing
                // sees a foreign book and stops
                self.ql_text_for = None;
                self.ql_text_blocks = Arc::new(Vec::new());
                self.ql_text_len = 0;
                self.ql_text_starts = Vec::new();
                self.ql_book_at = 0;
                self.ql_book_state.reset(0);
                self.ql_text = None;
                self.ql_text_inflight = None;
                self.ql_text_failed = None;
                self.ql_md_state.reset(0);
                self.ql_text_scroll
                    .0
                    .borrow_mut()
                    .base_handle
                    .set_offset(point(px(0.), px(0.)));
            }
            if let Some((_, _, image)) = self.ql_render.take() {
                cx.drop_image(image, None);
            }
            self.ql_book = None;
            self.ql_video_len = None;
            self.video_meta_asked = false;
            self.stop_video_player(cx);
            self.ql_scroll.set_offset(point(px(0.), px(0.)));
        }
        self.feed_quicklook(&entry, cx);
    }

    /// Flip inside Quick Look: one step of cursor movement through the
    /// visible listing, then the overlay follows.
    pub(super) fn quicklook_flip(&mut self, step: isize, cx: &mut Context<Self>) {
        self.move_cursor(step, cx);
        self.sync_quicklook(cx);
        cx.notify();
    }

    /// +/- keys: multiplicative zoom steps; back at fit, the pan
    /// resets.
    pub(super) fn quicklook_zoom_step(&mut self, step: f32, cx: &mut Context<Self>) {
        let Some(ql) = self.quicklook.as_mut() else {
            return;
        };
        ql.zoom = (ql.zoom * step).clamp(1.0, QL_ZOOM_MAX);
        if ql.zoom <= 1.0 {
            ql.pan = (0.0, 0.0);
        }
        cx.notify();
    }

    /// Kick the right pipeline for the entry under Quick Look: a
    /// pane-scale decode for page-style files, the text snippet for
    /// the rest. While Quick Look is open it owns the preview; the
    /// render's rail feed re-syncs the same keys, so double requests
    /// collapse in the guards.
    pub(super) fn feed_quicklook(&mut self, entry: &Entry, cx: &mut Context<Self>) {
        if entry.is_dir {
            return;
        }
        if icons::is_thumbable(&entry.name) || icons::is_epub(&entry.name) {
            // an epub's cover is page 0; everything else starts at 1
            let opening = if icons::is_epub(&entry.name) { 0 } else { 1 };
            self.request_quicklook_render(entry.path.clone(), opening, cx);
            // a multi-page PDF or an epub wants its count so paging
            // and the indicator can wake up (one ask per open path)
            if icons::is_pdf(&entry.name) || icons::is_epub(&entry.name) {
                self.request_page_count(entry.path.clone(), cx);
            }
            // a video's poster rides the image arm, so zoom and pan
            // come free; its header facts land once into the shared
            // label slot, and the player takes the pane over from
            // the poster the moment its first frame is due
            if icons::is_video(&entry.name) {
                self.request_video_duration(entry.path.clone(), cx);
                self.request_video_player(entry.path.clone(), cx);
            }
        } else {
            let key = entry.key.clone();
            if self.preview_key.as_ref() != Some(&key) {
                self.preview_key = Some(key);
                self.text_preview = None;
                self.request_text_preview(entry.path.clone(), cx);
            }
            // and the whole-file read for the reading pane; the
            // snippet above stays the loading state until it lands
            self.request_text_read(entry.path.clone(), cx);
        }
    }

    /// PageUp/PageDown/Home/End: turn pages of the document under
    /// view. A PDF pages through its pages. An epub has no pages, so
    /// the pager jumps spine chapters: position 0 is the cover
    /// (PageUp from chapter 1 settles back onto it), k >= 1 is
    /// chapter k, and the reading pane scrolls to that chapter's
    /// first block. No-ops while the count is unknown.
    pub(super) fn quicklook_page(&mut self, target: usize, cx: &mut Context<Self>) {
        let Some(ql) = self.quicklook.as_mut() else {
            return;
        };
        let Some(pages) = ql.pages else {
            return;
        };
        let is_epub = icons::is_epub(&ql.path.file_name().unwrap_or_default().to_string_lossy());
        if is_epub {
            let next = target.clamp(0, pages);
            if next == self.ql_book_at {
                return;
            }
            self.ql_book_at = next;
            cx.notify();
            if next == 0 {
                // the cover: the image slot already holds it
                return;
            }
            self.jump_book_chapter(next);
            return;
        }
        let next = target.clamp(1, pages);
        if next == ql.page {
            return;
        }
        ql.page = next;
        ql.zoom = 1.0;
        ql.pan = (0.0, 0.0);
        ql.drag_from = None;
        cx.notify();
        self.ql_scroll.set_offset(point(px(0.), px(0.)));
        let path = ql.path.clone();
        self.request_quicklook_render(path, next, cx);
    }

    /// One page step from the current position (negative is back),
    /// clamped by the known count. The keyboard twin of the header
    /// chevrons: arrows step by file, shift+arrows and the page keys
    /// step by page or chapter. Steps may reach 0 before the clamp:
    /// that is an epub settling back on its cover.
    pub(super) fn quicklook_page_step(&mut self, step: isize, cx: &mut Context<Self>) {
        let is_epub = self.quicklook.as_ref().is_some_and(|ql| {
            icons::is_epub(&ql.path.file_name().unwrap_or_default().to_string_lossy())
        });
        let at = if is_epub {
            self.ql_book_at
        } else {
            self.quicklook.as_ref().map(|ql| ql.page).unwrap_or(1)
        };
        let target = (at as isize + step).max(0) as usize;
        self.quicklook_page(target, cx);
    }

    /// A clickable page chevron for the Quick Look header: the mouse
    /// road into paging, for people without (or without reach of)
    /// the page keys. Clamped by quicklook_page at the ends.
    pub(super) fn quicklook_chevron(
        &self,
        id: &'static str,
        glyph: &'static str,
        step: isize,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        div()
            .id(id)
            .cursor_pointer()
            .px_1()
            .rounded_sm()
            .text_size(px(12.))
            .text_color(theme::text_dim())
            .hover(|this| this.text_color(theme::text()).bg(theme::row_hover()))
            .on_click(cx.listener(move |this, _, _, cx| this.quicklook_page_step(step, cx)))
            .child(glyph)
    }

    /// Ask how many pages the open document has: pdfinfo for PDFs,
    /// the spine for epubs. One ask per open path; a missing tool or
    /// a failed call lands as None and paging stays dormant.
    pub(super) fn request_page_count(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if self.ql_counting {
            return;
        }
        self.ql_counting = true;
        cx.spawn(async move |this, cx| {
            let bg_path = path.clone();
            let pages = cx
                .background_spawn(async move {
                    if icons::is_pdf(&bg_path.file_name().unwrap_or_default().to_string_lossy()) {
                        // a wedged pdfinfo must not hold the pane's
                        // page count hostage forever
                        let out = std::process::Command::new("timeout")
                            .arg("30")
                            .arg("pdfinfo")
                            .arg(&bg_path)
                            .output()
                            .ok()?;
                        parse_pdf_pages(&String::from_utf8_lossy(&out.stdout))
                    } else {
                        crate::epub::read_spine(&bg_path).map(|spine| spine.len())
                    }
                })
                .await;
            let open_path = path.clone();
            let update = this.update(cx, |this, cx| {
                if let Some(ql) = this.quicklook.as_mut()
                    && ql.path == path
                {
                    ql.pages = pages;
                    cx.notify();
                }
                // an epub's spine count wakes the reading chain: the
                // whole book decodes in order while the cover shows
                let is_epub = this
                    .quicklook
                    .as_ref()
                    .is_some_and(|ql| ql.path == open_path);
                if pages.is_some() && is_epub {
                    this.request_book_text(open_path, cx);
                }
            });
            if let Err(err) = update {
                log::error!("quick look page count failed: {err:#}");
            }
        })
        .detach();
    }

    /// The open video's header facts: the coded dimensions from the
    /// container, no decode. One ask per open path; the label rides
    /// the header's glance like an epub's book label. The duration
    /// is not in it: the footer's transport owns that once the
    /// player lands. A header that will not read just leaves the
    /// label out; the pane still shows its poster or its card.
    pub(super) fn request_video_duration(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if self.video_meta_asked {
            return;
        }
        self.video_meta_asked = true;
        cx.spawn(async move |this, cx| {
            let bg_path = path.clone();
            let label = cx
                .background_spawn(async move {
                    crate::video::probe(&bg_path).map(|(_, w, h)| format!("{}\u{d7}{}", w, h))
                })
                .await;
            let update = this.update(cx, |this, cx| {
                if let Some(label) = label
                    && this.quicklook.as_ref().is_some_and(|ql| ql.path == path)
                {
                    this.ql_video_len = Some((path, label));
                    cx.notify();
                }
            });
            if let Err(err) = update {
                log::error!("video duration failed: {err:#}");
            }
        })
        .detach();
    }

    /// Kick the Quick Look video player: open the container and
    /// spawn the decode thread off the UI thread, one ask per open
    /// path. The landing starts Playing at media time zero; the
    /// pane's poster shows until the first frame is due. A failed
    /// open lands in the named card slot exactly where the poster
    /// path's failures land. The shared open lives in videopane;
    /// the stale-landing check is this host's part.
    pub(super) fn request_video_player(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.request_video_player_at(path, None, true, cx);
    }

    /// The player request with the seek rung's extras: an optional
    /// landing target (the ended pane's replay-into-seek) and
    /// whether the landing plays or rests. A target lands paused at
    /// that media time: the thread is told to seek before its first
    /// packet, so nothing from the head ever shows.
    pub(super) fn request_video_player_at(
        &mut self,
        path: PathBuf,
        target: Option<f64>,
        start_playing: bool,
        cx: &mut Context<Self>,
    ) {
        videopane::request_player(path, target, start_playing, self, cx);
    }

    /// The video rung's controls, thin delegates onto the shared
    /// pane (the state machine's rules live in videopane).
    /// Space while a video is up: pause, resume, or (at the end)
    /// replay from the head. Returns false when no player owns the
    /// key, so the caller's space-to-close can have it.
    pub(super) fn quicklook_video_toggle(&mut self, cx: &mut Context<Self>) -> bool {
        videopane::toggle(self, cx)
    }

    /// The video rung's seek, relative: j and l step ten seconds
    /// from the shown position (the clock while playing, the frozen
    /// stamp at rest).
    pub(super) fn quicklook_video_seek(&mut self, delta: f64, cx: &mut Context<Self>) {
        videopane::seek(self, delta, cx)
    }

    /// The video rung's volume: integer gain steps, 256 = unity.
    /// Adjusting while muted unmutes.
    pub(super) fn quicklook_video_volume(&mut self, step: i32, cx: &mut Context<Self>) {
        videopane::volume_step(self, step, cx)
    }

    /// The video rung's mute: gain zero, the previous gain kept for
    /// the way back.
    pub(super) fn quicklook_video_mute(&mut self, cx: &mut Context<Self>) {
        videopane::mute_toggle(self, cx)
    }

    /// The video rung's fullscreen: the window itself goes (F11, the
    /// viewers' convention). The flag is the pane's memory so escape
    /// unwinds the fullscreen before it closes the pane, and a close
    /// that runs without a key handler (the close button's road)
    /// still puts the window back.
    pub(super) fn quicklook_video_fullscreen(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ql_fullscreen = !self.ql_fullscreen;
        window.toggle_fullscreen();
        cx.notify();
    }

    /// Kick the background decode for Quick Look's own render (the
    /// listing's thumbs are 256px; a pane wants more). Keyed by path
    /// and page; a newer request supersedes an older one in flight,
    /// and a stale landing drops quietly (its pixels were never
    /// uploaded, so the Arc release is enough). Failures keep the
    /// screen honest: a held tile for the file reverts the counter
    /// to the page it shows; nothing held stands the card in via the
    /// failed slot so sync does not re-spawn every frame.
    pub(super) fn request_quicklook_render(
        &mut self,
        path: PathBuf,
        page: usize,
        cx: &mut Context<Self>,
    ) {
        let nothing_held_failed = self.ql_render.as_ref().is_none_or(|(p, _, _)| *p != path)
            && self.ql_failed.as_ref().is_some_and(|(p, _)| *p == path);
        // an epub whose meta already landed is read: a retry would
        // not find a cover that was not there
        let already_read =
            self.ql_book.is_some() && self.quicklook.as_ref().is_some_and(|ql| ql.path == path);
        if self
            .ql_render
            .as_ref()
            .is_some_and(|(p, pg, _)| *p == path && *pg == page)
            || self.ql_inflight.as_ref() == Some(&(path.clone(), page))
            || nothing_held_failed
            || already_read
        {
            return;
        }
        let Ok(meta) = fs::symlink_metadata(&path) else {
            self.ql_failed = Some((path, crate::video::PosterFail::Empty));
            return;
        };
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let is_epub = icons::is_epub(&name);
        let is_svg = icons::is_svg(&name);
        let is_video = icons::is_video(&name);
        // decoding cost is in the file read, not the resize; cap it.
        // epubs read selectively (zip directory, manifest, cover
        // bytes) and videos stream through libav's seek, so the
        // file-size cap does not apply to them
        if !is_epub && !is_video && meta.len() > 32 * 1024 * 1024 {
            self.ql_failed = Some((path, crate::video::PosterFail::Empty));
            return;
        }
        self.ql_inflight = Some((path.clone(), page));
        // a fresh attempt supersedes an old failure's knowledge
        self.ql_failed = None;
        let is_pdf = icons::is_pdf(&name);
        cx.spawn(async move |this, cx| {
            let bg_path = path.clone();
            let (render, book, video_fail) = cx
                .background_spawn(async move {
                    std::panic::catch_unwind(|| {
                        if is_pdf {
                            (
                                icons::decode_pdf_thumbnail(&bg_path, page, QL_DECODE_MAX),
                                None,
                                None,
                            )
                        } else if is_svg {
                            (
                                icons::decode_svg_dynamic(&bg_path, QL_DECODE_MAX).map(|image| {
                                    kuma_platform::imaging::fit(image, QL_DECODE_MAX, QL_DECODE_MAX)
                                }),
                                None,
                                None,
                            )
                        } else if is_epub {
                            match crate::epub::read_epub_meta(&bg_path) {
                                Some(meta) => (
                                    meta.cover.as_deref().and_then(|bytes| {
                                        icons::decode_cover(bytes, QL_DECODE_MAX)
                                    }),
                                    Some(meta),
                                    None,
                                ),
                                None => (None, None, None),
                            }
                        } else if is_video {
                            // the still beat: one frame, the poster;
                            // the player owns the pane from its own
                            // first frame on
                            match crate::video::decode_poster(&bg_path, QL_PREVIEW_MAX) {
                                Ok(render) => (Some(render), None, None),
                                Err(fail) => (None, None, Some(fail)),
                            }
                        } else {
                            (
                                icons::decode_thumbnail(&bg_path, QL_DECODE_MAX, QL_DECODE_MAX),
                                None,
                                None,
                            )
                        }
                    })
                    .unwrap_or((None, None, None))
                })
                .await;
            let update = this.update(cx, |this, cx| {
                if this.ql_inflight.as_ref() == Some(&(path.clone(), page)) {
                    this.ql_inflight = None;
                }
                // the book's words land regardless of the tile: an
                // epub without a cover still names itself
                if let Some(book) = &book
                    && this.quicklook.as_ref().is_some_and(|ql| ql.path == path)
                {
                    this.ql_book = Some(book.clone());
                    cx.notify();
                }
                // landed empty (corrupt file, missing pdftocairo, a
                // page beyond the end): keep the screen honest. An
                // epub with meta but no cover is a success, not a
                // failure: the enriched card stands in
                let Some(render) = render else {
                    if book.is_some() {
                        return;
                    }
                    match this.ql_render.as_ref() {
                        // paging: the held tile stays up, the counter
                        // reverts to the page it shows; the guard
                        // matches again, so no respawn loop
                        Some((p, pg, _)) if *p == path => {
                            if let Some(ql) = this.quicklook.as_mut()
                                && ql.path == path
                            {
                                ql.page = *pg;
                                cx.notify();
                            }
                        }
                        // nothing held (the opening decode failed):
                        // the card stands in and the failed slot
                        // stops the respawn loop; a missing codec is
                        // the named failure, the card says so
                        _ => {
                            let fail = video_fail.unwrap_or(crate::video::PosterFail::Empty);
                            this.ql_failed = Some((path, fail));
                            cx.notify();
                        }
                    }
                    return;
                };
                // the overlay may have closed, flipped files, or
                // turned pages mid-decode: a stale landing drops
                // quietly (never uploaded, the Arc release suffices)
                if this
                    .quicklook
                    .as_ref()
                    .is_some_and(|ql| ql.path == path && ql.page == page)
                {
                    // the previous tile goes the moment the new one
                    // lands (ADR-0016)
                    if let Some((_, _, old)) = this.ql_render.take() {
                        cx.drop_image(old, None);
                    }
                    this.ql_render = Some((path, page, Arc::new(render)));
                    cx.notify();
                }
            });
            if let Err(err) = update {
                log::error!("quick look decode failed: {err:#}");
            }
        })
        .detach();
    }

    /// Scroll the epub reading pane to a chapter's first block once
    /// the chain has decoded it. A jump onto not-yet-decoded text
    /// re-applies from each chain landing, so an early PageDown
    /// settles when the chapter arrives.
    pub(super) fn jump_book_chapter(&self, chapter: usize) {
        if let Some(&ix) = self.ql_text_starts.get(chapter - 1) {
            self.ql_book_state.scroll_to(gpui::ListOffset {
                item_ix: ix,
                offset_in_item: px(0.),
            });
        }
    }

    /// Start the epub reading chain: spine chapters decode in order
    /// in the background, blocks appending as each lands, until the
    /// book ends or a chapter fails (the tail then carries a marker
    /// and the chain stops: a corrupt container rarely heals between
    /// chapters). One chain per open book; a flip clears the book
    /// slot and the next landing dies.
    pub(super) fn request_book_text(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if self.ql_text_for.as_ref() == Some(&path) {
            return;
        }
        let Some(pages) = self.quicklook.as_ref().and_then(|ql| ql.pages) else {
            return;
        };
        self.ql_text_for = Some(path.clone());
        cx.spawn(async move |this, cx| {
            // the chain's running text budget: each chapter caps its
            // own blocks, but a spine with thousands of them would
            // still grow the pane without end
            let mut grown_budget: usize = 0;
            for chapter in 1..=pages {
                let bg_path = path.clone();
                let blocks = cx
                    .background_spawn(async move {
                        std::panic::catch_unwind(|| crate::epub::read_chapter(&bg_path, chapter))
                            .unwrap_or(None)
                    })
                    .await;
                let mut stop = false;
                let update = this.update(cx, |this, cx| {
                    // flipped away: the chain dies here
                    if this.ql_text_for.as_ref() != Some(&path) {
                        stop = true;
                        return;
                    }
                    let Some(text) = blocks else {
                        stop = true;
                        let marker = format!("… chapter {chapter} failed to read");
                        let len = marker.len();
                        this.ql_text_starts.push(this.ql_text_len);
                        this.ql_text_len += 1;
                        let mut chapters = (*this.ql_text_blocks).clone();
                        chapters.push(Arc::new(vec![epub::ChapterBlock::Para {
                            text: marker,
                            runs: vec![epub::ChapterRun {
                                len,
                                italic: true,
                                bold: false,
                            }],
                            quote: true,
                        }]));
                        this.ql_text_blocks = Arc::new(chapters);
                        this.ql_book_state.reset(this.ql_text_len);
                        cx.notify();
                        return;
                    };
                    // append the chapter as its own Arc and remember
                    // where it starts so jumps can land on it: the
                    // landing is an Arc push, not a copy of every
                    // chapter landed so far
                    this.ql_text_starts.push(this.ql_text_len);
                    grown_budget += text.iter().map(epub::chapter_block_bytes).sum::<usize>();
                    this.ql_text_len += text.len();
                    let mut chapters = (*this.ql_text_blocks).clone();
                    chapters.push(Arc::new(text));
                    // past the budget, one quoted marker ends the book
                    // and the chain
                    if grown_budget > BOOK_TEXT_BUDGET {
                        let marker = "… the book preview ends here".to_string();
                        let len = marker.len();
                        this.ql_text_starts.push(this.ql_text_len);
                        this.ql_text_len += 1;
                        chapters.push(Arc::new(vec![epub::ChapterBlock::Para {
                            text: marker,
                            runs: vec![epub::ChapterRun {
                                len,
                                italic: true,
                                bold: false,
                            }],
                            quote: true,
                        }]));
                        this.ql_text_blocks = Arc::new(chapters);
                        this.ql_book_state.reset(this.ql_text_len);
                        cx.notify();
                        stop = true;
                        return;
                    }
                    this.ql_text_blocks = Arc::new(chapters);
                    this.ql_book_state.reset(this.ql_text_len);
                    // honor a pending jump onto not-yet-decoded text
                    if this.ql_book_at >= 1 {
                        this.jump_book_chapter(this.ql_book_at);
                    }
                    cx.notify();
                });
                if let Err(err) = update {
                    log::error!("book text chain failed: {err:#}");
                    return;
                }
                if stop {
                    return;
                }
            }
        })
        .detach();
    }

    /// Load the rail's text snippet in the background: first lines of a
    /// small file that does not smell binary (no NUL in the head). The
    /// kind comes from the extension; styling happens at render.
    pub(super) fn request_text_preview(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if self.preview_inflight.contains(&path) {
            return;
        }
        let Ok(meta) = fs::symlink_metadata(&path) else {
            return;
        };
        if meta.len() > 1024 * 1024 {
            return;
        }
        self.preview_inflight.insert(path.clone());
        let kind = text_kind(&path);
        let bg_path = path.clone();
        cx.spawn(async move |this, cx| {
            let lines = cx
                .background_spawn(async move {
                    let mut file = fs::File::open(&bg_path).ok()?;
                    let mut buf = vec![0u8; 64 * 1024];
                    let mut filled = 0;
                    while filled < buf.len() {
                        let n = io::Read::read(&mut file, &mut buf[filled..]).ok()?;
                        if n == 0 {
                            break;
                        }
                        filled += n;
                    }
                    if buf[..filled].contains(&0) {
                        return None;
                    }
                    let text = String::from_utf8_lossy(&buf[..filled]);
                    Some(
                        text.lines()
                            .take(48)
                            .map(str::to_string)
                            .collect::<Vec<_>>(),
                    )
                })
                .await;
            let update = this.update(cx, |this, cx| {
                this.preview_inflight.remove(&path);
                if this.preview_key.as_ref() == Some(&path) {
                    this.text_preview = lines.clone().map(|loaded| {
                        let blocks = if kind == TextKind::Markdown {
                            Some(Arc::new(parse_markdown(&loaded.join("\n"))))
                        } else {
                            None
                        };
                        TextPreview {
                            kind,
                            lines: Arc::new(loaded),
                            blocks,
                        }
                    });
                    cx.notify();
                }
            });
            if let Err(err) = update {
                log::error!("preview update failed: {err:#}");
            }
        })
        .detach();
    }

    /// Read a text-ish file whole (capped at TEXT_READ_MAX) for the
    /// reading pane: the rail's snippet stays the loading state until
    /// this lands over it. A binary smell (a NUL in the head) or an
    /// unreadable file lands in the failed slot, the card stands in,
    /// and the respawn loop stays dead. Lines cap individually: one
    /// enormous line must not become one enormous layout. Csv rows
    /// align at decode so the pane renders, not computes.
    pub(super) fn request_text_read(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if self.ql_text.as_ref().is_some_and(|(p, _)| *p == path)
            || self.ql_text_inflight.as_ref() == Some(&path)
            || self.ql_text_failed.as_ref() == Some(&path)
        {
            return;
        }
        if fs::symlink_metadata(&path).is_err() {
            self.ql_text_failed = Some(path);
            return;
        };
        self.ql_text_inflight = Some(path.clone());
        let kind = text_kind(&path);
        cx.spawn(async move |this, cx| {
            let bg_path = path.clone();
            let read = cx
                .background_spawn(async move { read_text_capped(bg_path) })
                .await;
            let update = this.update(cx, |this, cx| {
                if this.ql_text_inflight.as_ref() == Some(&path) {
                    this.ql_text_inflight = None;
                }
                let Some((mut lines, capped, total)) = read else {
                    if this.quicklook.as_ref().is_some_and(|ql| ql.path == path) {
                        this.ql_text_failed = Some(path);
                        cx.notify();
                    }
                    return;
                };
                // the overlay may have flipped files mid-read: a stale
                // landing drops (the fresh file's read owns the slot)
                if !this.quicklook.as_ref().is_some_and(|ql| ql.path == path) {
                    return;
                }
                if kind == TextKind::Csv {
                    lines = csv_lines(&lines);
                }
                if capped {
                    lines.push(format!("… the file continues ({})", human_size(total)));
                }
                let blocks = if kind == TextKind::Markdown {
                    let parsed = Arc::new(parse_markdown(&lines.join("\n")));
                    this.ql_md_state.reset(parsed.len());
                    Some(parsed)
                } else {
                    None
                };
                this.ql_text_failed = None;
                this.ql_text = Some((
                    path,
                    TextPreview {
                        kind,
                        lines: Arc::new(lines),
                        blocks,
                    },
                ));
                cx.notify();
            });
            if let Err(err) = update {
                log::error!("text read update failed: {err:#}");
            }
        })
        .detach();
    }

    /// The Quick Look overlay: a full-pane takeover above the
    /// listing. Nothing renders when closed. Images decode at pane
    /// scale and zoom/pan; text renders the rail's snippet at read
    /// size, scrollable; dirs and unknown files render a card.
    pub(super) fn quicklook_overlay(&self, window: &Window, cx: &mut Context<Self>) -> Option<Div> {
        self.quicklook.as_ref()?;
        let cursor = self.tab().cursor;
        let entry = cursor
            .and_then(|ix| self.tab().entries.get(ix))
            .cloned()
            .filter(|entry| entry.item.is_none());
        let Some(entry) = entry else {
            // the listing moved out from under the overlay: a bare
            // catcher so nothing beneath is clickable; the next sync
            // (or this click) closes it
            return Some(
                div()
                    .absolute()
                    .inset_0()
                    .occlude()
                    .bg(theme::sidebar())
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| this.close_quicklook(cx)),
                    ),
            );
        };
        let visible = self.visible_indices();
        let pos = cursor.and_then(|ix| visible.iter().position(|&v| v == ix));

        // the paging indicator: PDFs count pages from 1; epubs count
        // spine chapters from 1 with the cover at 0, so the cover
        // carries no label, though the hint and the forward chevron
        // still wake as soon as the count lands
        let is_pdf = !entry.is_dir && icons::is_pdf(&entry.name);
        let is_epub = !entry.is_dir && icons::is_epub(&entry.name);
        let paging = self
            .quicklook
            .as_ref()
            .filter(|_| is_pdf || is_epub)
            .and_then(|ql| ql.pages.map(|pages| (ql.page, pages)));
        let book_at = self.ql_book_at;
        let page_label = paging.and_then(|(page, pages)| {
            if is_pdf {
                Some(format!("page {page} / {pages}"))
            } else if book_at >= 1 {
                Some(format!("chapter {book_at} / {pages}"))
            } else {
                None
            }
        });

        // the book glance: dc title and author when the epub told us
        let book_label = self.ql_book.as_ref().and_then(|book| {
            if entry.is_dir || !icons::is_epub(&entry.name) {
                return None;
            }
            let mut label = book.title.clone().unwrap_or_default();
            if let Some(author) = &book.author {
                if !label.is_empty() {
                    label.push_str(" · ");
                }
                label.push_str(author);
            }
            if label.is_empty() { None } else { Some(label) }
        });
        // a video's glance: the coded dimensions straight from the
        // container header, no decode (the duration is the footer's)
        let video_label = self.ql_video_len.as_ref().and_then(|(p, label)| {
            (*p == entry.path && !entry.is_dir && icons::is_video(&entry.name))
                .then(|| label.clone())
        });
        // one dim glance: where you are in the listing, then the
        // file's own facts (a video's dims, an epub's title and
        // author). The hint line is gone from here: the keys modal
        // owns the rungs, the ? chip and F1 open it.
        let glance = pos
            .map(|pos| format!("{} of {}", pos + 1, visible.len()))
            .into_iter()
            .chain(book_label.or(video_label))
            .collect::<Vec<_>>()
            .join(" · ");

        // the video footer's labels and bar come from the shared
        // pane (below, at the strip): the header's glance carries
        // the video's dims until the player lands; its duration is
        // the footer's own.

        // the top row: name, position in the listing, the close road
        let header = div()
            .flex()
            .items_center()
            .gap_3()
            .px_3()
            .flex_none()
            .h(px(40.))
            .child(
                div()
                    .text_size(px(13.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text())
                    .truncate()
                    .child(entry.name.clone()),
            )
            .children((!glance.is_empty()).then(|| {
                div()
                    .text_size(px(12.))
                    .text_color(theme::text_dim())
                    .truncate()
                    .child(glance)
            }))
            .children(paging.is_some().then(|| {
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(self.quicklook_chevron("quicklook-page-back", "‹", -1, cx))
                    .children(page_label.clone().map(|label| {
                        div()
                            .text_size(px(12.))
                            .text_color(theme::text_dim())
                            .child(label)
                    }))
                    .child(self.quicklook_chevron("quicklook-page-fwd", "›", 1, cx))
            }))
            .child(div().flex_1())
            .child(
                // the keys modal's chip: the click road while the
                // overlay hides the sidebar's button; F1 is the key.
                // The two right-edge buttons share one square box and
                // one text size so their glyphs line up; the ? hangs
                // its ink from cap height while the × centers lower
                // (math axis), so the ? carries a small optical nudge
                div()
                    .id("quicklook-keys")
                    .cursor_pointer()
                    .pt(px(2.))
                    .w(px(24.))
                    .h(px(24.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_sm()
                    .text_size(px(14.))
                    .text_color(theme::text_dim())
                    .hover(|this| this.text_color(theme::text()).bg(theme::row_hover()))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.keys_modal = true;
                        cx.notify();
                    }))
                    .child("?"),
            )
            .child(
                div()
                    .id("quicklook-close")
                    .cursor_pointer()
                    .w(px(24.))
                    .h(px(24.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_sm()
                    .text_size(px(14.))
                    .text_color(theme::text_dim())
                    .hover(|this| this.text_color(theme::text()).bg(theme::row_hover()))
                    .on_click(cx.listener(|this, _, _, cx| this.close_quicklook(cx)))
                    .child("×"),
            );

        // the pane: what renders depends on what the entry is.
        // An epub's reading pane wins once the reader has left the
        // cover; the cover lingers until the first chapter's blocks
        // land (same book, close content: the stale-tile rule
        // applied to text). A held tile for this file stays up while
        // the next page decodes; file flips drop the tile in sync,
        // so a foreign file never shows here
        let ql_page = self.quicklook.as_ref().map(|ql| ql.page).unwrap_or(0);
        let reading = is_epub && self.ql_book_at >= 1 && self.ql_text_len > 0;
        let image = self.ql_render.as_ref().and_then(|(path, _, render)| {
            // on an epub only the cover (page 0) shows as an image
            (path == &entry.path && !entry.is_dir && (!is_epub || ql_page == 0))
                .then(|| render.clone())
        });
        // the player's presented frame wins over the poster the
        // moment one is due: the poster holds the pane only for the
        // open beat (the Poster state). The loop itself arms in
        // render, from the playing state alone.
        let ql_frame = self
            .ql_video
            .as_ref()
            .filter(|vid| vid.path == entry.path && !entry.is_dir)
            .and_then(|vid| vid.frame.as_ref().map(|(image, _)| image.clone()))
            .or_else(|| image.clone());
        // the whole-file read lands over the snippet once here
        let full_text = self
            .ql_text
            .as_ref()
            .and_then(|(p, preview)| (p == &entry.path && !entry.is_dir).then(|| preview.clone()));
        let pane: Div = if reading {
            // the whole spine as one continuous scroll: deferred
            // blocks (list, variable heights), chapters decoded in
            // order by the background chain. The wrapper flexes the
            // list into a definite height: Auto-sized deferred
            // elements are zero-content divs to taffy
            let blocks = self.ql_text_blocks.clone();
            let starts = self.ql_text_starts.clone();
            div()
                .flex_1()
                .overflow_hidden()
                .m_3()
                .flex()
                .flex_col()
                .child(
                    list(self.ql_book_state.clone(), move |ix, _, _| {
                        // flat index to (chapter, within): the chapters'
                        // starts are sorted, one binary search
                        let chapter = starts.partition_point(|&start| start <= ix) - 1;
                        let block = &blocks[chapter][ix - starts[chapter]];
                        chapter_block_view(block)
                            .debug_selector(|| "ql-chapter-block".into())
                            .into_any_element()
                    })
                    .flex_1(),
                )
        } else if let Some(render) = ql_frame {
            let viewport = window.viewport_size();
            // the pane's own budget: this overlay's top row and the
            // pane's margin, which the layout below owns
            let avail_w = (viewport.width - px(48.)).max(px(1.)).into();
            let avail_h = (viewport.height - px(76.)).max(px(1.)).into();
            let natural = render.size(0);
            let natural = (
                u32::from(natural.width) as f32,
                u32::from(natural.height) as f32,
            );
            let fit = ql_fit_scale(natural, (avail_w, avail_h));
            let zoom = self
                .quicklook
                .as_ref()
                .map(|ql| ql.zoom.clamp(1.0, QL_ZOOM_MAX))
                .unwrap_or(1.0);
            let display = (natural.0 * fit * zoom, natural.1 * fit * zoom);
            let pan = self
                .quicklook
                .as_ref()
                .map(|ql| ql.pan)
                .unwrap_or((0.0, 0.0));
            let (pan_x, pan_y) = ql_clamp_pan(pan, display, (avail_w, avail_h));
            // symmetric opposed margins: in a centered flex the net
            // shift is (ml - mr) / 2, so this is the pan, plain
            // flexbox, no positioning semantics
            div()
                .flex_1()
                .overflow_hidden()
                .flex()
                .items_center()
                .justify_center()
                .m_3()
                .child(
                    img(ImageSource::Render(render))
                        // the element id keys the persistent element
                        // state: without it the img element has no
                        // frame clock and a video loop paints its
                        // first frame forever
                        .id("ql-image")
                        .w(px(display.0))
                        .h(px(display.1))
                        .ml(px(pan_x))
                        .mr(px(-pan_x))
                        .mt(px(pan_y))
                        .mb(px(-pan_y)),
                )
        } else if let Some(preview) = full_text {
            // the whole-file reading pane: deferred rows (uniform
            // list for lines, list for markdown blocks) so a 2 MB
            // file renders only what is on screen
            match preview.kind {
                TextKind::Markdown => match preview.blocks.filter(|b| !b.is_empty()) {
                    Some(blocks) => div()
                        .flex_1()
                        .overflow_hidden()
                        .m_3()
                        .flex()
                        .flex_col()
                        .child(
                            list(self.ql_md_state.clone(), move |ix, _, _| {
                                div()
                                    .text_size(px(13.))
                                    .pb_2()
                                    .text_color(theme::text())
                                    .debug_selector(|| "ql-md-block".into())
                                    .child(md_block_view(&blocks[ix]))
                                    .into_any_element()
                            })
                            .flex_1(),
                        ),
                    None => line_list_pane(preview.lines.clone(), &self.ql_text_scroll),
                },
                TextKind::Csv | TextKind::Code | TextKind::Plain => {
                    line_list_pane(preview.lines.clone(), &self.ql_text_scroll)
                }
            }
        } else if !entry.is_dir
            && self.preview_key.as_ref() == Some(&entry.key)
            && let Some(text) = self.text_preview.as_ref()
        {
            let mono = div()
                .w_full()
                .text_size(px(13.))
                .text_color(theme::text())
                .font_family("monospace");
            let lines: Div = match text.kind {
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
                    .flex()
                    .flex_col()
                    .gap_2()
                    .text_size(px(13.))
                    .text_color(theme::text())
                    .children(md_blocks(text)),
                TextKind::Plain => mono.children(
                    text.lines
                        .iter()
                        .map(|line| preview_line(line.clone()).text_color(theme::text())),
                ),
            };
            div().flex_1().overflow_hidden().m_3().child(
                div()
                    .id("quicklook-text")
                    .overflow_y_scroll()
                    .track_scroll(&self.ql_scroll)
                    .w_full()
                    .child(lines),
            )
        } else {
            // dirs, undecoded/failed page files, unknown types: the
            // card. Enter still hands the file to the system.
            let kind = if entry.is_dir {
                "Folder".to_string()
            } else {
                let ext = Path::new(&entry.name)
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(|e| e.to_uppercase())
                    .unwrap_or_else(|| "file".into());
                let size = entry
                    .size
                    .map(|size| format!(" · {}", human_size(size)))
                    .unwrap_or_default();
                format!("{ext} file{size}")
            };
            div()
                .flex_1()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_3()
                .m_3()
                .child(self.entry_icon(&entry, px(96.)))
                .child(
                    div()
                        .text_size(px(14.))
                        .text_color(theme::text())
                        .child(entry.name.clone()),
                )
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(theme::text_dim())
                        .child(kind),
                )
                // the named state: the container parses but this
                // system's libav has no decoder for the codec (a
                // stripped libavcodec-free, say). Honest, specific
                .children(
                    self.ql_failed
                        .as_ref()
                        .is_some_and(|(p, fail)| {
                            *p == entry.path && *fail == crate::video::PosterFail::CodecMissing
                        })
                        .then(|| {
                            div()
                                .debug_selector(|| "ql-codec-missing".into())
                                .max_w(px(320.))
                                .text_size(px(12.))
                                .text_color(theme::text_dim())
                                .child("codec unavailable in this system's libav")
                        }),
                )
                .child(
                    div()
                        .text_size(px(11.))
                        .text_color(theme::text_dim())
                        .child("Enter opens with the system"),
                )
        };

        // the image pane's mouse: wheel zooms, a press+move pans (the
        // clamps live in ql_clamp_pan at render), release drops the
        // drag. On non-image panes the handlers idle.
        let drag_pane = pane
            .on_scroll(cx.listener(|this, event: &ScrollEvent, _, cx| {
                let Some(entry) = this
                    .tab()
                    .cursor
                    .and_then(|ix| this.tab().entries.get(ix))
                    .filter(|entry| entry.item.is_none())
                    .cloned()
                else {
                    return;
                };
                if entry.is_dir || !icons::is_thumbable(&entry.name) || this.ql_render.is_none() {
                    return;
                }
                let Some(ql) = this.quicklook.as_mut() else {
                    return;
                };
                // one wheel notch (3 lines) is about 1/1.2, same as
                // the +/- keys; trackpads land in between smoothly
                let dy: f32 = event.delta.pixel_delta(px(20.)).y.into();
                ql.zoom = (ql.zoom * (-dy * 0.003f32).exp()).clamp(1.0, QL_ZOOM_MAX);
                if ql.zoom <= 1.0 {
                    ql.pan = (0.0, 0.0);
                }
                cx.notify();
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, _, _| {
                    // any press arms a pan; at fit the clamps hold the
                    // pan at zero, so only a zoomed image moves
                    if let Some(ql) = this.quicklook.as_mut() {
                        ql.drag_from = Some((event.position, ql.pan));
                    }
                }),
            )
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                let Some(ql) = this.quicklook.as_mut() else {
                    return;
                };
                let Some((from, from_pan)) = ql.drag_from else {
                    return;
                };
                if event.pressed_button != Some(MouseButton::Left) {
                    ql.drag_from = None;
                    cx.notify();
                    return;
                }
                let dx: f32 = (event.position.x - from.x).into();
                let dy: f32 = (event.position.y - from.y).into();
                ql.pan = (from_pan.0 + dx, from_pan.1 + dy);
                cx.notify();
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if let Some(ql) = this.quicklook.as_mut()
                        && ql.drag_from.take().is_some()
                    {
                        cx.notify();
                    }
                }),
            );

        // the video footer: the transport strip under the pane, the
        // players' convention. Elapsed, the full-width bar, total.
        // It appears once the player has landed with a duration.
        // The pane is filtered by the entry being painted, so a
        // stale pane mid-flip never shows its strip here.
        let footer = videopane::footer(
            self.ql_video.as_ref().filter(|vid| vid.path == entry.path),
            cx,
        );

        Some(
            div()
                .absolute()
                .inset_0()
                .occlude()
                .flex()
                .flex_col()
                .bg(theme::sidebar())
                .child(header)
                .child(drag_pane)
                .children(footer)
                // the seek bar's drag: the press armed it on the
                // track; the move re-seeks at most every 150ms and
                // the release lands the pointer's last fraction. On
                // the root, so the pointer may leave the track. The
                // shared handlers live in videopane.
                .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                    videopane::scrub_move(this, event, cx);
                }))
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        videopane::scrub_up(this, cx);
                    }),
                ),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csv_alignment_caps_columns() {
        let lines = csv_lines(&["name,role,city".to_string(), "ada,pilot,berlin".to_string()]);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0], "name  role   city");
        assert_eq!(lines[1], "ada   pilot  berlin");
    }

    #[test]
    fn csv_truncation_is_char_safe() {
        // 30 bytes but 28 chars: the old byte-indexed truncate(23) cut
        // through the middle of the two-byte e-acute and panicked.
        let cell = format!("{}{}{}", "a".repeat(22), "é", "b".repeat(5));
        let lines = csv_lines(&[cell, "short".to_string()]);
        assert_eq!(lines.len(), 2);
        assert!(lines[0].contains("é…"));
        // all-ASCII truncation still works and pads to the width
        let lines = csv_lines(&["a".repeat(30), "short".to_string()]);
        assert_eq!(lines.len(), 2);
        assert!(lines[0].starts_with(&"a".repeat(23)) && lines[0].contains('…'));
    }

    #[test]
    fn space_opens_quick_look_over_the_cursor_and_toggles_shut() {
        let lab = Lab::new("quicklook-toggle");
        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(icons::Assets),
        );
        let mut window = open_browser(&mut app, &lab.dir);
        window.update(|browser, _, cx| {
            // dirs sort first: sub, a.txt, b.txt, c.txt
            browser.jump_cursor(1, cx);
            browser.route_key(&key("space"), cx);
            assert!(
                browser
                    .quicklook
                    .as_ref()
                    .is_some_and(|ql| ql.path == lab.dir.join("a.txt"))
            );
            // the text pipeline fed for the entry under the overlay
            assert_eq!(browser.preview_key.as_ref(), Some(&lab.dir.join("a.txt")));
            // space again closes and keeps the cursor
            browser.route_key(&key("space"), cx);
            assert!(browser.quicklook.is_none());
            assert_eq!(browser.tab().cursor, Some(1));
            // escape closes too
            browser.route_key(&key("space"), cx);
            browser.route_key(&key("escape"), cx);
            assert!(browser.quicklook.is_none());
        });
        app.run_until_parked();
    }

    #[test]
    fn quick_look_flip_follows_the_listing_and_resets_the_image() {
        let lab = Lab::new("quicklook-flip");
        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(icons::Assets),
        );
        let mut window = open_browser(&mut app, &lab.dir);
        window.update(|browser, _, cx| {
            browser.jump_cursor(1, cx); // a.txt
            browser.route_key(&key("space"), cx);
            if let Some(ql) = browser.quicklook.as_mut() {
                ql.zoom = 4.0;
                ql.pan = (100.0, -50.0);
            }
            // down: to b.txt, and the image state resets
            browser.route_key(&key("down"), cx);
            assert!(
                browser
                    .quicklook
                    .as_ref()
                    .is_some_and(|ql| ql.path == lab.dir.join("b.txt"))
            );
            assert_eq!(browser.quicklook.as_ref().unwrap().zoom, 1.0);
            assert_eq!(browser.quicklook.as_ref().unwrap().pan, (0.0, 0.0));
            // up onto the dir card, where a further up clamps
            browser.route_key(&key("up"), cx);
            browser.route_key(&key("up"), cx);
            assert!(
                browser
                    .quicklook
                    .as_ref()
                    .is_some_and(|ql| ql.path == lab.dir.join("sub"))
            );
            // the listing's cursor followed, so a later close leaves
            // the browser parked on the same entry
            browser.route_key(&key("space"), cx);
            assert_eq!(browser.tab().cursor, Some(0));
        });
        app.run_until_parked();
    }

    #[test]
    fn quick_look_flip_respects_the_filter() {
        let lab = Lab::new("quicklook-filter");
        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(icons::Assets),
        );
        let mut window = open_browser(&mut app, &lab.dir);
        window.update(|browser, _, cx| {
            // set directly: the flip path reads visible_indices, no
            // deep search involved
            browser.filter = "b.txt".into();
            browser.snap_cursor_visible();
            browser.route_key(&key("space"), cx);
            assert!(
                browser
                    .quicklook
                    .as_ref()
                    .is_some_and(|ql| ql.path == lab.dir.join("b.txt"))
            );
            // the only visible entry: flipping clamps in place
            browser.route_key(&key("down"), cx);
            browser.route_key(&key("down"), cx);
            assert!(
                browser
                    .quicklook
                    .as_ref()
                    .is_some_and(|ql| ql.path == lab.dir.join("b.txt"))
            );
        });
        app.run_until_parked();
    }

    #[test]
    fn quick_look_video_presents_without_a_manual_pump() {
        let lab = Lab::new("quicklook-video-loop");
        // a real one-second clip, copied in before the browser loads
        // so the listing sees it
        let clip = lab.dir.join("clip.mp4");
        fs::copy(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/sample.mp4"),
            &clip,
        )
        .unwrap();
        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(icons::Assets),
        );
        let mut window = open_browser(&mut app, &lab.dir);
        window.update(|browser, _, cx| {
            let ix = browser
                .tab()
                .entries
                .iter()
                .position(|entry| entry.name == "clip.mp4")
                .expect("clip listed");
            browser.jump_cursor(ix, cx);
            browser.route_key(&key("space"), cx);
        });
        app.run_until_parked(); // the poster and the player land
        window.update(|browser, _, _| {
            assert!(browser.ql_video.as_ref().expect("player landed").playing);
        });
        // the real app's metronome: each compositor frame's callback
        // notifies the view, the draw pass pumps due frames in, and
        // the render arms the next one from the playing state alone
        let mut saw_callbacks = false;
        for _ in 0..5 {
            let callbacks = window.update(|_, window, cx| window.simulate_next_frame(cx));
            app.run_until_parked();
            saw_callbacks |= callbacks > 0;
        }
        window.update(|browser, _, _| {
            assert!(saw_callbacks, "the present loop never armed");
            assert!(
                browser
                    .ql_video
                    .as_ref()
                    .expect("player still up")
                    .frame
                    .is_some(),
                "the present loop never presented a frame"
            );
        });
        app.run_until_parked();
    }

    #[test]
    fn quick_look_video_plays_pauses_and_closes() {
        let lab = Lab::new("quicklook-video-player");
        // a real one-second clip, copied in before the browser loads
        // so the listing sees it
        let clip = lab.dir.join("clip.mp4");
        fs::copy(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/sample.mp4"),
            &clip,
        )
        .unwrap();
        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(icons::Assets),
        );
        let mut window = open_browser(&mut app, &lab.dir);
        window.update(|browser, _, cx| {
            let ix = browser
                .tab()
                .entries
                .iter()
                .position(|entry| entry.name == "clip.mp4")
                .expect("clip listed");
            browser.jump_cursor(ix, cx);
            browser.route_key(&key("space"), cx);
            assert!(browser.quicklook.is_some());
        });
        app.run_until_parked(); // the poster and the player land
        window.update(|browser, _, cx| {
            let vid = browser.ql_video.as_ref().expect("player landed");
            assert!(vid.playing && vid.path == clip);
            // the frame at media time zero is due on the first pump
            videopane::pump(browser, cx);
            assert!(browser.ql_video.as_ref().unwrap().frame.is_some());
            // space pauses now (no longer closes) and holds the frame
            browser.route_key(&key("space"), cx);
            assert!(!browser.ql_video.as_ref().unwrap().playing);
            let before = browser
                .ql_video
                .as_ref()
                .unwrap()
                .frame
                .as_ref()
                .map(|(_, pts)| *pts);
            videopane::pump(browser, cx);
            let after = browser
                .ql_video
                .as_ref()
                .unwrap()
                .frame
                .as_ref()
                .map(|(_, pts)| *pts);
            assert_eq!(before, after, "paused time must not move");
            // space resumes, escape closes and tears the player down
            browser.route_key(&key("space"), cx);
            assert!(browser.ql_video.as_ref().unwrap().playing);
            browser.route_key(&key("escape"), cx);
            assert!(browser.ql_video.is_none());
        });
        app.run_until_parked();
    }

    #[test]
    fn quick_look_video_seeks_by_key_and_lands_the_scrub() {
        let lab = Lab::new("quicklook-video-seek");
        // a real one-second clip, copied in before the browser loads
        // so the listing sees it
        let clip = lab.dir.join("clip.mp4");
        fs::copy(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/sample.mp4"),
            &clip,
        )
        .unwrap();
        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(icons::Assets),
        );
        let mut window = open_browser(&mut app, &lab.dir);
        window.update(|browser, _, cx| {
            let ix = browser
                .tab()
                .entries
                .iter()
                .position(|entry| entry.name == "clip.mp4")
                .expect("clip listed");
            browser.jump_cursor(ix, cx);
            browser.route_key(&key("space"), cx);
        });
        app.run_until_parked(); // the player lands
        window.update(|browser, _, cx| {
            videopane::pump(browser, cx); // frame zero due
            // j: back ten seconds clamps at the head; l: forward ten
            // clamps at the duration
            browser.route_key(&key("j"), cx);
            assert!(browser.ql_video.as_ref().unwrap().seeking.is_some());
            browser.route_key(&key("l"), cx);
            let vid = browser.ql_video.as_ref().unwrap();
            let target = vid.seeking.expect("a scrub armed");
            assert!((0.9..=1.0).contains(&target), "target {target}");
            assert!(vid.playing, "a seek while playing keeps playing");
        });
        // the landing: the first frame of the new generation ends the
        // scrub; everything the ring held before it drops unheard.
        // The decode thread needs wall-clock time even as the test
        // clock runs virtual frames: without the sleep, a busy test
        // machine burns the whole budget before the frame arrives
        let mut landed = false;
        for _ in 0..200 {
            window.update(|browser, _, cx| {
                videopane::pump(browser, cx);
                let landed_here = browser.ql_video.as_ref().is_some_and(|vid| {
                    vid.seeking.is_none() && vid.frame.as_ref().is_some_and(|(_, pts)| *pts > 0.35)
                });
                if landed_here {
                    // stop the stream the moment the scrub lands: the
                    // clip has at most a tenth of a second left and
                    // the audio clock runs on wall time, so the ended
                    // rest would drop the pane before the absolute
                    // seek below runs (the once-observed flake)
                    browser.route_key(&key("space"), cx);
                    landed = true;
                }
            });
            if landed {
                break;
            }
            window.update(|_, window, cx| window.simulate_next_frame(cx));
            app.run_until_parked();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(landed, "the scrub never landed");
        // the absolute path clamps a decisecond short of the
        // duration: the very end is the ended rest's own state
        window.update(|browser, _, cx| {
            videopane::seek_to(browser, 999.0, cx);
            let vid = browser.ql_video.as_ref().unwrap();
            assert_eq!(vid.seeking, Some(vid.duration - 0.1));
        });
        app.run_until_parked();
    }

    /// The keys modal owns the rung over Quick Look: F1 opens it from
    /// the pane (the header's ? chip is the click road), escape closes
    /// the modal and the pane survives the beat.
    #[test]
    fn quick_look_keys_modal_takes_the_rung_over_the_pane() {
        let lab = Lab::new("quicklook-keys-modal");
        let note = lab.dir.join("note.txt");
        fs::write(&note, "hello\n").unwrap();
        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(icons::Assets),
        );
        let mut window = open_browser(&mut app, &lab.dir);
        window.update(|browser, _, cx| {
            let ix = browser
                .tab()
                .entries
                .iter()
                .position(|entry| entry.name == "note.txt")
                .expect("note listed");
            browser.jump_cursor(ix, cx);
            browser.route_key(&key("space"), cx);
            assert!(browser.quicklook.is_some());
            browser.route_key(&key("f1"), cx);
            assert!(browser.keys_modal, "F1 opens the modal");
            browser.route_key(&key("escape"), cx);
            assert!(!browser.keys_modal, "escape closes the modal");
            assert!(browser.quicklook.is_some(), "the pane outlives its modal");
            browser.route_key(&key("escape"), cx);
            assert!(
                browser.quicklook.is_none(),
                "the next escape closes the pane"
            );
        });
        app.run_until_parked();
    }

    /// F11 arms the pane's fullscreen and the pane's own close hands
    /// the window back on the next paint (the × button's road: no key
    /// handler is around to unwind). Escape's unwind-before-close is
    /// the root listener's intercept, above route_key.
    #[test]
    fn quick_look_video_fullscreen_unwinds_before_the_close() {
        let lab = Lab::new("quicklook-video-fullscreen");
        let clip = lab.dir.join("clip.mp4");
        fs::copy(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/sample.mp4"),
            &clip,
        )
        .unwrap();
        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(icons::Assets),
        );
        let mut window = open_browser(&mut app, &lab.dir);
        window.update(|browser, _, cx| {
            let ix = browser
                .tab()
                .entries
                .iter()
                .position(|entry| entry.name == "clip.mp4")
                .expect("clip listed");
            browser.jump_cursor(ix, cx);
            browser.route_key(&key("space"), cx);
            assert!(browser.quicklook.is_some());
        });
        app.run_until_parked(); // the player lands
        window.update(|browser, window, cx| {
            browser.quicklook_video_fullscreen(window, cx);
            assert!(browser.ql_fullscreen, "fullscreen armed");
            assert!(browser.quicklook.is_some(), "fullscreen keeps the pane");
        });
        // the pane's close path (here via route_key; the × button is
        // the other road) does not know the window: the flag rides
        // until the next paint hands it back
        window.update(|browser, _, cx| browser.route_key(&key("escape"), cx));
        window.update(|_, window, cx| window.simulate_next_frame(cx));
        window.update(|browser, _, _cx| {
            assert!(browser.quicklook.is_none());
            assert!(!browser.ql_fullscreen, "the paint restored the window");
        });
    }

    #[test]
    fn quick_look_video_volume_and_mute_keys() {
        let lab = Lab::new("quicklook-video-volume");
        let clip = lab.dir.join("clip.mp4");
        fs::copy(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/sample.mp4"),
            &clip,
        )
        .unwrap();
        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(icons::Assets),
        );
        let mut window = open_browser(&mut app, &lab.dir);
        window.update(|browser, _, cx| {
            let ix = browser
                .tab()
                .entries
                .iter()
                .position(|entry| entry.name == "clip.mp4")
                .expect("clip listed");
            browser.jump_cursor(ix, cx);
            browser.route_key(&key("space"), cx);
        });
        app.run_until_parked();
        window.update(|browser, _, cx| {
            // +/- step the gain by 32 from unity, and never leave the
            // 0..=256 band
            browser.route_key(&key("-"), cx);
            assert_eq!(browser.ql_video.as_ref().unwrap().volume, 224);
            browser.route_key(&key("="), cx);
            assert_eq!(browser.ql_video.as_ref().unwrap().volume, 256);
            for _ in 0..9 {
                browser.route_key(&key("-"), cx);
            }
            assert_eq!(browser.ql_video.as_ref().unwrap().volume, 0);
            // m mutes and unmutes; adjusting while muted unmutes,
            // and the muted spell never loses the gain
            browser.route_key(&key("m"), cx);
            assert!(browser.ql_video.as_ref().unwrap().muted);
            browser.route_key(&key("="), cx);
            assert!(!browser.ql_video.as_ref().unwrap().muted);
            assert_eq!(browser.ql_video.as_ref().unwrap().volume, 32);
            browser.route_key(&key("m"), cx);
            assert!(browser.ql_video.as_ref().unwrap().muted);
            browser.route_key(&key("m"), cx);
            assert!(!browser.ql_video.as_ref().unwrap().muted);
            assert_eq!(browser.ql_video.as_ref().unwrap().volume, 32);
        });
        app.run_until_parked();
    }

    #[test]
    fn quick_look_video_seek_at_the_end_replays_into_the_target() {
        let lab = Lab::new("quicklook-video-replay-seek");
        let clip = lab.dir.join("clip.mp4");
        fs::copy(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/sample.mp4"),
            &clip,
        )
        .unwrap();
        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(icons::Assets),
        );
        let mut window = open_browser(&mut app, &lab.dir);
        window.update(|browser, _, cx| {
            let ix = browser
                .tab()
                .entries
                .iter()
                .position(|entry| entry.name == "clip.mp4")
                .expect("clip listed");
            browser.jump_cursor(ix, cx);
            browser.route_key(&key("space"), cx);
        });
        app.run_until_parked();
        // play the one-second stream out: the ended rest takes about
        // a second of stream time
        let mut ended = false;
        for _ in 0..400 {
            window.update(|browser, _, cx| videopane::pump(browser, cx));
            ended = window
                .update(|browser, _, _| browser.ql_video.as_ref().is_some_and(|vid| vid.ended));
            if ended {
                break;
            }
            window.update(|_, window, cx| window.simulate_next_frame(cx));
            app.run_until_parked();
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(ended, "the stream never ended");
        // a seek at the end: the thread is gone, so the pane replays
        // into the target on a fresh player, paused at the landing
        window.update(|browser, _, cx| {
            browser.route_key(&key("l"), cx);
            assert!(browser.ql_video.is_none(), "the old player must drop");
        });
        app.run_until_parked(); // the fresh player lands
        // same wall-clock note as the scrub landing above: the replay
        // frame comes from a real decode thread
        let mut landed = false;
        for _ in 0..200 {
            window.update(|browser, _, cx| {
                videopane::pump(browser, cx);
                if let Some(vid) = browser.ql_video.as_ref()
                    && !vid.playing
                    && vid.seeking.is_none()
                    && vid.frame.as_ref().is_some_and(|(_, pts)| *pts > 0.35)
                {
                    landed = true;
                }
            });
            if landed {
                break;
            }
            window.update(|_, window, cx| window.simulate_next_frame(cx));
            app.run_until_parked();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(landed, "the replay never landed on its target");
    }

    #[test]
    fn quick_look_enter_hands_off_or_navigates() {
        let lab = Lab::new("quicklook-enter");
        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(icons::Assets),
        );
        let mut window = open_browser(&mut app, &lab.dir);
        window.update(|browser, _, cx| {
            // enter on a folder card navigates (and closes first)
            browser.jump_cursor(0, cx); // sub
            browser.route_key(&key("space"), cx);
            assert!(browser.quicklook.is_some());
            browser.route_key(&key("enter"), cx);
            assert!(browser.quicklook.is_none());
            assert_eq!(
                browser.tab().current_dir().map(Path::to_path_buf),
                Some(lab.dir.join("sub"))
            );
        });
        app.run_until_parked();
    }

    #[test]
    fn quick_look_image_decode_lands_and_flips_drop_it() {
        let lab = Lab::new("quicklook-image");
        // a tiny real png, written before the browser loads so the
        // listing sees it; dirs first, so pic sorts last
        let pic = lab.dir.join("pic.png");
        image::DynamicImage::new_rgb8(8, 8)
            .save_with_format(&pic, image::ImageFormat::Png)
            .unwrap();
        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(icons::Assets),
        );
        let mut window = open_browser(&mut app, &lab.dir);
        window.update(|browser, _, cx| {
            browser.jump_cursor(4, cx); // pic.png
            browser.route_key(&key("space"), cx);
            assert!(browser.quicklook.is_some());
        });
        app.run_until_parked(); // the background decode lands
        window.update(|browser, _, cx| {
            assert!(
                browser
                    .ql_render
                    .as_ref()
                    .is_some_and(|(p, _, _)| *p == pic)
            );
            // flip to a text file: the held tile drops (ADR-0016)
            browser.route_key(&key("up"), cx);
            assert!(browser.ql_render.is_none());
        });
        app.run_until_parked();
    }

    #[test]
    fn quick_look_zoom_and_pan_clamp() {
        // contain: the tighter ratio wins
        assert_eq!(ql_fit_scale((2000.0, 1000.0), (100.0, 100.0)), 0.05);
        // degenerate sizes read as fit instead of dividing by zero
        assert_eq!(ql_fit_scale((0.0, 1000.0), (100.0, 100.0)), 1.0);
        assert_eq!(ql_fit_scale((100.0, 100.0), (0.0, 0.0)), 1.0);
        // pan clamps to half the overflow each way, zero at fit
        assert_eq!(
            ql_clamp_pan((5000.0, 0.0), (2000.0, 1000.0), (1000.0, 1000.0)),
            (500.0, 0.0)
        );
        assert_eq!(
            ql_clamp_pan((5000.0, 0.0), (1000.0, 1000.0), (1000.0, 1000.0)),
            (0.0, 0.0)
        );
    }

    #[test]
    fn pdf_pages_parse_from_pdfinfo_output() {
        assert_eq!(parse_pdf_pages("Pages:          12\n"), Some(12));
        assert_eq!(
            parse_pdf_pages("Title: report\nCreator: x\nPages: 3\n"),
            Some(3)
        );
        // nothing usable: no line, zero, or garbage
        assert_eq!(parse_pdf_pages("Title: report\n"), None);
        assert_eq!(parse_pdf_pages("Pages: 0\n"), None);
        assert_eq!(parse_pdf_pages("Pages: many\n"), None);
    }

    #[test]
    fn quick_look_page_keys_clamp_and_noop_without_a_count() {
        let lab = Lab::new("quicklook-pages");
        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(icons::Assets),
        );
        let mut window = open_browser(&mut app, &lab.dir);
        window.update(|browser, _, cx| {
            browser.jump_cursor(1, cx); // a.txt
            browser.route_key(&key("space"), cx);
            // count unknown: paging hides itself entirely
            browser.route_key(&key("pagedown"), cx);
            assert_eq!(browser.quicklook.as_ref().unwrap().page, 1);
            // simulate pdfinfo landing
            browser.quicklook.as_mut().unwrap().pages = Some(3);
            browser.route_key(&key("pagedown"), cx);
            browser.route_key(&key("pagedown"), cx);
            assert_eq!(browser.quicklook.as_ref().unwrap().page, 3);
            browser.route_key(&key("pagedown"), cx);
            assert_eq!(browser.quicklook.as_ref().unwrap().page, 3);
            browser.route_key(&key("pageup"), cx);
            assert_eq!(browser.quicklook.as_ref().unwrap().page, 2);
            browser.route_key(&key("home"), cx);
            assert_eq!(browser.quicklook.as_ref().unwrap().page, 1);
            browser.route_key(&key("end"), cx);
            assert_eq!(browser.quicklook.as_ref().unwrap().page, 3);
            // a page is a new picture: zoom and pan reset with it
            if let Some(ql) = browser.quicklook.as_mut() {
                ql.zoom = 4.0;
                ql.pan = (100.0, 100.0);
            }
            browser.route_key(&key("pageup"), cx);
            let ql = browser.quicklook.as_ref().unwrap();
            assert_eq!(ql.page, 2);
            assert_eq!(ql.zoom, 1.0);
            assert_eq!(ql.pan, (0.0, 0.0));
        });
        app.run_until_parked();
    }

    #[test]
    fn quick_look_shift_arrows_page_without_moving_the_file() {
        let lab = Lab::new("quicklook-shift-pages");
        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(icons::Assets),
        );
        let mut window = open_browser(&mut app, &lab.dir);
        window.update(|browser, _, cx| {
            browser.jump_cursor(1, cx); // a.txt
            browser.route_key(&key("space"), cx);
            browser.quicklook.as_mut().unwrap().pages = Some(3);
            // shift+down: a page turn, not a file flip
            let mut shift_down = key("down");
            shift_down.keystroke.modifiers.shift = true;
            browser.route_key(&shift_down, cx);
            let ql = browser.quicklook.as_ref().unwrap();
            assert_eq!(ql.page, 2);
            assert_eq!(ql.path, lab.dir.join("a.txt"));
            // plain down still flips the file (and resets the page)
            browser.route_key(&key("down"), cx);
            let ql = browser.quicklook.as_ref().unwrap();
            assert_eq!(ql.path, lab.dir.join("b.txt"));
            assert_eq!(ql.page, 1);
            // shift+up at the first page: clamped no-op
            browser.quicklook.as_mut().unwrap().pages = Some(3);
            let mut shift_up = key("up");
            shift_up.keystroke.modifiers.shift = true;
            browser.route_key(&shift_up, cx);
            assert_eq!(browser.quicklook.as_ref().unwrap().page, 1);
            // count unknown: shift+arrows idle too
            browser.quicklook.as_mut().unwrap().pages = None;
            browser.route_key(&shift_down, cx);
            assert_eq!(browser.quicklook.as_ref().unwrap().page, 1);
        });
        app.run_until_parked();
    }

    #[test]
    fn quick_look_epub_lands_cover_and_metadata() {
        let lab = Lab::new("quicklook-epub");
        let mut png = Vec::new();
        image::DynamicImage::new_rgb8(1, 1)
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let opf = br#"<?xml version="1.0"?>
            <package xmlns="http://www.idpf.org/2007/opf" version="3.0">
              <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
                <dc:title>Neuromancer</dc:title>
                <dc:creator>William Gibson</dc:creator>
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
        let bytes = crate::epub::tests::write_epub(&[
            ("META-INF/container.xml", container),
            ("OEBPS/content.opf", opf),
            ("OEBPS/cover.png", &png),
        ]);
        fs::write(lab.dir.join("zz.epub"), bytes).unwrap();
        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(icons::Assets),
        );
        let mut window = open_browser(&mut app, &lab.dir);
        window.update(|browser, _, cx| {
            // dirs first: sub, a.txt, b.txt, c.txt, zz.epub
            browser.jump_cursor(4, cx);
            browser.route_key(&key("space"), cx);
            assert!(browser.quicklook.is_some());
        });
        app.run_until_parked(); // the background container read lands
        window.update(|browser, _, _| {
            let book = browser.ql_book.as_ref().unwrap();
            assert_eq!(book.title.as_deref(), Some("Neuromancer"));
            assert_eq!(book.author.as_deref(), Some("William Gibson"));
            assert!(
                browser
                    .ql_render
                    .as_ref()
                    .is_some_and(|(p, pg, _)| *p == lab.dir.join("zz.epub") && *pg == 0)
            );
        });
        app.run_until_parked();
    }

    #[test]
    fn quick_look_text_reads_the_whole_file() {
        let lab = Lab::new("quicklook-fulltext");
        // dirs first: sub, then a.txt, big.txt, blob.bin, c.txt, note.md
        let body: String = (0..20_000).map(|i| format!("line {i}\n")).collect();
        fs::write(lab.dir.join("big.txt"), &body).unwrap();
        fs::write(lab.dir.join("blob.bin"), [0u8; 4096]).unwrap();
        fs::write(
            lab.dir.join("note.md"),
            "# Title\n\nhello world\n".repeat(10),
        )
        .unwrap();
        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(icons::Assets),
        );
        let mut window = open_browser(&mut app, &lab.dir);
        window.update(|browser, _, cx| {
            // entries: sub, a.txt, b.txt, big.txt, blob.bin, c.txt, note.md
            browser.jump_cursor(4, cx); // blob.bin
            browser.route_key(&key("space"), cx);
            assert!(browser.quicklook.is_some());
        });
        app.run_until_parked(); // the binary read fails into the slot
        window.update(|browser, _, cx| {
            assert!(browser.ql_text.is_none());
            assert_eq!(
                browser.ql_text_failed.as_deref(),
                Some(lab.dir.join("blob.bin").as_path())
            );
            // flip to c.txt: a plain one-line read
            browser.quicklook_flip(1, cx);
        });
        app.run_until_parked();
        window.update(|browser, _, cx| {
            let (p, preview) = browser.ql_text.as_ref().unwrap();
            assert_eq!(*p, lab.dir.join("c.txt"));
            assert_eq!(preview.lines.last().unwrap(), "old-c");
            // flip on to note.md: blocks parse
            browser.quicklook_flip(2, cx);
        });
        app.run_until_parked();
        window.update(|browser, window, _| {
            let (p, preview) = browser.ql_text.as_ref().unwrap();
            assert_eq!(*p, lab.dir.join("note.md"));
            let blocks = preview.blocks.as_ref().unwrap();
            assert!(blocks.len() >= 10, "markdown blocks unparsed");
            // paint-level guard for the other deferred list too
            let block = window
                .debug_element_bounds("ql-md-block")
                .expect("markdown pane never painted a block");
            assert!(block.size.height > px(0.));
        });
        // the whole-file read of big.txt checked apart
        window.update(|browser, _, cx| {
            browser.close_quicklook(cx);
            browser.jump_cursor(3, cx); // big.txt
            browser.route_key(&key("space"), cx);
        });
        app.run_until_parked();
        window.update(|browser, window, _| {
            let (p, preview) = browser.ql_text.as_ref().unwrap();
            assert_eq!(*p, lab.dir.join("big.txt"));
            assert_eq!(preview.lines.len(), 20_000);
            assert_eq!(preview.lines.first().unwrap(), "line 0");
            assert_eq!(preview.lines.last().unwrap(), "line 19999");
            // paint-level guard: a row really painted, with height.
            // An Auto-sized deferred list without a flexed height is
            // a zero-content div to taffy: a blank pane paints
            // nothing
            let row = window
                .debug_element_bounds("ql-row")
                .expect("reading pane never painted a row");
            assert!(row.size.height > px(0.));
        });
    }

    #[test]
    fn quick_look_text_caps_the_read_and_each_line() {
        let lab = Lab::new("quicklook-fulltext-cap");
        // past the read cap: head plus a tail marker ("abc\n" is 4
        // bytes, so the cap cuts on a whole line)
        let body = "abc\n".repeat(900_000); // 3.6 MB
        fs::write(lab.dir.join("huge.txt"), &body).unwrap();
        // one enormous line caps per line instead of one huge layout
        let wide = format!("w{}x\n", "o".repeat(TEXT_LINE_MAX * 2));
        fs::write(lab.dir.join("a.txt"), &wide).unwrap();
        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(icons::Assets),
        );
        let mut window = open_browser(&mut app, &lab.dir);
        window.update(|browser, _, cx| {
            browser.jump_cursor(1, cx); // a.txt: dirs first, then a.txt
            browser.route_key(&key("space"), cx);
        });
        app.run_until_parked();
        window.update(|browser, _, cx| {
            let (_, preview) = browser.ql_text.as_ref().unwrap();
            // one line, capped at TEXT_LINE_MAX chars plus the mark
            assert_eq!(preview.lines.len(), 1);
            assert_eq!(preview.lines[0].len(), TEXT_LINE_MAX + "\u{2026}".len());
            // over b.txt and c.txt to the huge file
            browser.quicklook_flip(3, cx);
        });
        app.run_until_parked();
        window.update(|browser, _, _| {
            let (_, preview) = browser.ql_text.as_ref().unwrap();
            assert_eq!(
                preview.lines.len(),
                TEXT_READ_MAX / 4 + 1,
                "head of the file plus the tail marker"
            );
            assert!(preview.lines.last().unwrap().contains("continues"));
        });
    }

    #[test]
    fn quick_look_epub_reads_continuously_and_the_pager_jumps_chapters() {
        let lab = Lab::new("quicklook-epub-continuous");
        let opf = br#"<?xml version="1.0"?>
            <package xmlns="http://www.idpf.org/2007/opf" version="3.0">
              <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
                <dc:title>Neuromancer</dc:title>
                <dc:creator>William Gibson</dc:creator>
              </metadata>
              <manifest>
                <item id="c1" href="ch1.xhtml"/>
                <item id="c2" href="ch2.xhtml"/>
              </manifest>
              <spine><itemref idref="c1"/><itemref idref="c2"/></spine>
            </package>"#;
        let container = br#"<?xml version="1.0"?>
            <container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
              <rootfiles><rootfile full-path="OEBPS/content.opf"/></rootfiles>
            </container>"#;
        let ch1: &[u8] = b"<html><body><h1>First</h1><p>alpha body text</p></body></html>";
        let ch2: &[u8] = b"<html><body><p>beta body text</p></body></html>";
        let bytes = crate::epub::tests::write_epub(&[
            ("META-INF/container.xml", container),
            ("OEBPS/content.opf", opf),
            ("OEBPS/ch1.xhtml", ch1),
            ("OEBPS/ch2.xhtml", ch2),
        ]);
        fs::write(lab.dir.join("zz.epub"), bytes).unwrap();
        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(icons::Assets),
        );
        let mut window = open_browser(&mut app, &lab.dir);
        window.update(|browser, _, cx| {
            // dirs first: sub, a.txt, b.txt, c.txt, zz.epub
            browser.jump_cursor(4, cx);
            browser.route_key(&key("space"), cx);
            assert!(browser.quicklook.is_some());
        });
        app.run_until_parked(); // count, cover, and the whole spine land
        window.update(|browser, _, cx| {
            let ql = browser.quicklook.as_ref().unwrap();
            // an epub opens on its cover: position 0, count known
            assert_eq!(ql.page, 0);
            assert_eq!(ql.pages, Some(2));
            assert_eq!(browser.ql_book_at, 0);
            // the chain decoded the whole spine while the cover showed
            assert_eq!(browser.ql_text_len, 3, "h1 + para, then the second para");
            let blocks: Vec<crate::epub::ChapterBlock> = browser
                .ql_text_blocks
                .iter()
                .flat_map(|chapter| chapter.iter().cloned())
                .collect();
            assert_eq!(blocks.len(), 3);
            assert_eq!(browser.ql_text_starts, vec![0, 2]);
            let text = crate::epub::tests::blocks_text(&blocks);
            assert!(text.contains("alpha body text"));
            assert!(text.contains("beta body text"));
            // pagedown leaves the cover for chapter 1
            browser.route_key(&key("pagedown"), cx);
            assert_eq!(browser.ql_book_at, 1);
        });
        app.run_until_parked(); // the reading pane paints
        window.update(|_, window, _| {
            // paint-level guard: the deferred list really painted a
            // block, with height
            let block = window
                .debug_element_bounds("ql-chapter-block")
                .expect("the epub reading pane never painted a block");
            assert!(block.size.height > px(0.));
        });
        window.update(|browser, _, cx| {
            // pagedown: chapter 2
            browser.route_key(&key("pagedown"), cx);
            assert_eq!(browser.ql_book_at, 2);
            // pagedown at the last chapter: clamped no-op
            browser.route_key(&key("pagedown"), cx);
            assert_eq!(browser.ql_book_at, 2);
            // pageup: chapter 1, then the cover, floored there
            browser.route_key(&key("pageup"), cx);
            assert_eq!(browser.ql_book_at, 1);
            browser.route_key(&key("pageup"), cx);
            assert_eq!(browser.ql_book_at, 0);
            browser.route_key(&key("pageup"), cx);
            assert_eq!(browser.ql_book_at, 0);
            // end and home: the last chapter, then the first
            browser.route_key(&key("end"), cx);
            assert_eq!(browser.ql_book_at, 2);
            browser.route_key(&key("home"), cx);
            assert_eq!(browser.ql_book_at, 1);
            // back to the cover: the text pane stays; the cover shows
            browser.route_key(&key("pageup"), cx);
            assert_eq!(browser.ql_book_at, 0);
            // flipping files resets the reader: chain killed, panes empty
            browser.quicklook_flip(-1, cx);
        });
        app.run_until_parked();
        window.update(|browser, _, _| {
            assert!(browser.ql_text_blocks.is_empty());
            assert_eq!(browser.ql_text_len, 0);
            assert!(browser.ql_text_starts.is_empty());
            assert_eq!(browser.ql_text_for, None);
            assert_eq!(browser.ql_book_at, 0);
        });
    }

    #[test]
    fn quick_look_epub_chain_marks_a_failed_chapter_and_stops() {
        let lab = Lab::new("quicklook-epub-gap");
        let opf = br#"<?xml version="1.0"?>
            <package xmlns="http://www.idpf.org/2007/opf" version="3.0">
              <metadata xmlns:dc="http://purl.org/dc/elements/1.1/"/>
              <manifest>
                <item id="c1" href="ch1.xhtml"/>
                <item id="c2" href="missing.xhtml"/>
                <item id="c3" href="ch3.xhtml"/>
              </manifest>
              <spine><itemref idref="c1"/><itemref idref="c2"/><itemref idref="c3"/></spine>
            </package>"#;
        let container = br#"<?xml version="1.0"?>
            <container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
              <rootfiles><rootfile full-path="OEBPS/content.opf"/></rootfiles>
            </container>"#;
        let ch1: &[u8] = b"<html><body><p>alpha body text</p></body></html>";
        let ch3: &[u8] = b"<html><body><p>gamma body text</p></body></html>";
        let bytes = crate::epub::tests::write_epub(&[
            ("META-INF/container.xml", container),
            ("OEBPS/content.opf", opf),
            ("OEBPS/ch1.xhtml", ch1),
            ("OEBPS/ch3.xhtml", ch3),
        ]);
        fs::write(lab.dir.join("zz.epub"), bytes).unwrap();
        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(icons::Assets),
        );
        let mut window = open_browser(&mut app, &lab.dir);
        window.update(|browser, _, cx| {
            browser.jump_cursor(4, cx); // zz.epub
            browser.route_key(&key("space"), cx);
        });
        app.run_until_parked(); // the chain runs and hits the gap
        window.update(|browser, _, _| {
            let blocks: Vec<crate::epub::ChapterBlock> = browser
                .ql_text_blocks
                .iter()
                .flat_map(|chapter| chapter.iter().cloned())
                .collect();
            let text = crate::epub::tests::blocks_text(&blocks);
            assert!(text.contains("alpha body text"));
            assert!(text.contains("chapter 2 failed to read"));
            // the chain stopped: chapter 3 never renders behind the gap
            assert!(!text.contains("gamma body text"));
            // the marker is a chapter for the pager too
            assert_eq!(browser.ql_text_starts.len(), 2);
            assert_eq!(browser.quicklook.as_ref().unwrap().pages, Some(3));
        });
    }

    #[test]
    fn quick_look_video_fails_soft_into_the_card() {
        let lab = Lab::new("quicklook-video");
        // a junk mp4 decodes to nothing in-process: the poster
        // fails soft, the card stands in, and the header ask is
        // spent quietly
        fs::write(lab.dir.join("clip.mp4"), b"not a video").unwrap();
        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(icons::Assets),
        );
        let mut window = open_browser(&mut app, &lab.dir);
        window.update(|browser, _, cx| {
            // dirs first: sub, a.txt, b.txt, c.txt, clip.mp4
            browser.jump_cursor(4, cx);
            browser.route_key(&key("space"), cx);
            assert!(browser.quicklook.is_some());
        });
        app.run_until_parked(); // the failed decode lands
        window.update(|browser, _, _| {
            assert_eq!(
                browser.ql_failed.as_ref().map(|(p, _)| p.as_path()),
                Some(lab.dir.join("clip.mp4").as_path())
            );
            // one ask, no label: nothing respawns per frame
            assert!(browser.video_meta_asked);
            assert!(browser.ql_video_len.is_none());
        });
    }

    #[test]
    fn details_video_preview_does_not_block_quick_look() {
        let lab = Lab::new("video-preview-ql");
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
        window.update(|browser, _, cx| {
            assert!(browser.quicklook.is_none());
            browser.route_key(&key("space"), cx);
            assert!(
                browser.quicklook.is_some(),
                "quick look never opened on a video with the preview loop landed"
            );
        });
        app.run_until_parked(); // the QL pane's poster and player land
        window.update(|browser, _, _| {
            assert!(browser.quicklook.is_some());
            // the QL pane holds the single-frame poster beat; the
            // player owns motion from its first frame on
            let (_, _, render) = browser
                .ql_render
                .as_ref()
                .expect("quick look's poster never landed");
            assert_eq!(render.frame_count(), 1);
            assert!(
                browser
                    .ql_video
                    .as_ref()
                    .is_some_and(|vid| vid.path == lab.dir.join("clip.mp4")),
                "the player never landed beside the poster"
            );
        });
    }

    #[test]
    fn quick_look_video_codec_missing_says_so() {
        let lab = Lab::new("quicklook-codec-missing");
        fs::write(lab.dir.join("clip.mp4"), b"not a video").unwrap();
        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(icons::Assets),
        );
        let mut window = open_browser(&mut app, &lab.dir);
        window.update(|browser, _, cx| {
            // dirs first: sub, a.txt, b.txt, c.txt, clip.mp4
            browser.jump_cursor(4, cx);
            browser.route_key(&key("space"), cx);
            assert!(browser.quicklook.is_some());
        });
        app.run_until_parked(); // the junk mp4's decode fails fast
        window.update(|browser, window, cx| {
            // the generic card landed; now the named state (a
            // runtime fact of the system's libav, injected here)
            browser.ql_failed = Some((
                lab.dir.join("clip.mp4"),
                crate::video::PosterFail::CodecMissing,
            ));
            cx.notify();
            window.refresh();
        });
        window.update(|browser, window, _| {
            let bounds = window
                .debug_element_bounds("ql-codec-missing")
                .expect("the codec-missing line never painted");
            assert!(bounds.size.width > px(0.) && bounds.size.height > px(0.));
            // the failed slot stops the respawn loop: the card
            // stands in, nothing re-decodes
            assert!(browser.ql_render.is_none());
            assert!(browser.quicklook.is_some());
        });
    }

    #[test]
    fn quick_look_corrupt_epub_fails_into_the_card() {
        let lab = Lab::new("quicklook-epub-bad");
        fs::write(lab.dir.join("zz.epub"), b"not a zip").unwrap();
        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(icons::Assets),
        );
        let mut window = open_browser(&mut app, &lab.dir);
        window.update(|browser, _, cx| {
            browser.jump_cursor(4, cx); // zz.epub
            browser.route_key(&key("space"), cx);
            assert!(browser.quicklook.is_some());
        });
        app.run_until_parked(); // the failed decode lands
        window.update(|browser, _, _| {
            assert_eq!(
                browser.ql_failed.as_ref().map(|(p, _)| p.as_path()),
                Some(lab.dir.join("zz.epub").as_path())
            );
            assert!(browser.ql_render.is_none());
            // still open, showing the card
            assert!(browser.quicklook.is_some());
        });
        app.run_until_parked();
    }

    #[test]
    fn quick_look_file_flip_resets_pages() {
        let lab = Lab::new("quicklook-page-flip");
        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(icons::Assets),
        );
        let mut window = open_browser(&mut app, &lab.dir);
        window.update(|browser, _, cx| {
            browser.jump_cursor(1, cx); // a.txt
            browser.route_key(&key("space"), cx);
            browser.quicklook.as_mut().unwrap().page = 2;
            browser.quicklook.as_mut().unwrap().pages = Some(5);
            browser.route_key(&key("down"), cx); // b.txt
            let ql = browser.quicklook.as_ref().unwrap();
            assert_eq!(ql.path, lab.dir.join("b.txt"));
            assert_eq!(ql.page, 1);
            assert_eq!(ql.pages, None);
        });
        app.run_until_parked();
    }
}
