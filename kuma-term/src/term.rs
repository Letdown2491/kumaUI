//! The engine seam: everything alacritty_terminal-specific lives in this
//! module. The rest of kuma-term sees only `Engine`, `Snapshot`, `UiEvent`
//! and raw bytes, so the emulator behind the seam stays swappable.
//!
//! Ownership model: the pump thread reads the PTY and shares the term
//! behind a fair mutex; the UI never touches the PTY read side, it pushes
//! encoded bytes back through the master's write half.

use std::io::{self, Read, Write};
use std::sync::Arc;
use std::thread;

use alacritty_terminal::event::{Event, EventListener, WindowSize};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Direction, Line, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionRange, SelectionType};
use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::term::cell::{self, Flags};
use alacritty_terminal::term::color;
use alacritty_terminal::term::search::RegexSearch;
use alacritty_terminal::term::{RenderableContent, Term, TermMode};
use alacritty_terminal::tty;
use alacritty_terminal::vte::ansi::{Color, Processor, Rgb};
use rustc_hash::FxHasher;
use std::hash::Hasher;
use term_tap::{OscEvent, Tap as OscTap};

/// The cursor shape rides through the term seam so the view never
/// touches alacritty directly.
pub use alacritty_terminal::vte::ansi::{CursorShape, CursorStyle};

use crate::palette::{self, Rgb8};
use crate::theme::Theme;
use futures::channel::mpsc::UnboundedSender;

/// Events the engine forwards to the UI thread. Alacritty's own event type
/// is rewrapped here so its callback types never escape the seam.
pub enum UiEvent {
    /// Grid changed, the view should re-render.
    Wakeup,
    /// The shell set the window title (OSC 0/2).
    Title(String),
    ResetTitle,
    Bell,
    /// The child process is gone.
    Exit,
    /// A color query (OSC 4/10/11): the UI resolves the index to a color and
    /// the callback encodes the reply for the PTY.
    ColorRequest(usize, Arc<dyn Fn(Rgb8) -> Vec<u8> + Send + Sync>),
    /// A text-area size query (CSI 14t): same shape as ColorRequest, the
    /// callback wants the current WindowSize.
    TextAreaSizeRequest(Arc<dyn Fn(WindowSize) -> Vec<u8> + Send + Sync>),
    /// The shell asked to write to the clipboard (OSC 52, copy only by
    /// default per the emulator's security default).
    ClipboardStore(String),
    /// The shell asked to write bytes to the PTY (DA replies, DSR, and the
    /// replies to the queries above).
    PtyWrite(Vec<u8>),
    /// OSC 133;A: a prompt started. The value is the prompt line's depth
    /// below the history buffer's top (the grid's own absolute lines
    /// shift on every scroll; the depth does not until the line scrolls
    /// off), which a jump converts to a display offset at its own time.
    PromptMark(i64),
    /// OSC 133;D: the shell reported a command's exit. The honest
    /// command-finish event: shell-integration truth, not a heuristic.
    CommandFinished(Option<i32>),
    /// OSC 7 / OSC 9;9: the shell reported its working directory. The
    /// host is the file URI's authority, validated against this
    /// machine before the path is trusted (an ssh session's remote
    /// report must not steer a local spawn).
    Cwd {
        host: Option<String>,
        path: String,
    },
    /// OSC 7501: a program reported its status (the Program Status
    /// Protocol, parsed and typed by the tap).
    ProgramStatus(term_tap::ProgramStatus),
}

/// The event proxy: lives on the PTY reader thread, forwards into the UI
/// channel.
#[derive(Clone)]
pub struct UiProxy {
    tx: UnboundedSender<UiEvent>,
}

impl UiProxy {
    fn forward(&self, event: UiEvent) {
        let _ = self.tx.unbounded_send(event);
    }
}

impl EventListener for UiProxy {
    fn send_event(&self, event: Event) {
        match event {
            Event::Wakeup => self.forward(UiEvent::Wakeup),
            Event::MouseCursorDirty | Event::CursorBlinkingChange => self.forward(UiEvent::Wakeup),
            Event::Title(title) => self.forward(UiEvent::Title(title)),
            Event::ResetTitle => self.forward(UiEvent::ResetTitle),
            Event::Bell => self.forward(UiEvent::Bell),
            Event::Exit => self.forward(UiEvent::Exit),
            Event::ChildExit(_) => self.forward(UiEvent::Exit),
            Event::ClipboardStore(_, text) => self.forward(UiEvent::ClipboardStore(text)),
            Event::PtyWrite(text) => self.forward(UiEvent::PtyWrite(text.into_bytes())),
            Event::ColorRequest(index, format) => {
                let f = Arc::new(move |c: Rgb8| {
                    format(Rgb {
                        r: c.0,
                        g: c.1,
                        b: c.2,
                    })
                    .into_bytes()
                });
                self.forward(UiEvent::ColorRequest(index, f));
            }
            Event::TextAreaSizeRequest(format) => {
                let f = Arc::new(move |ws: WindowSize| format(ws).into_bytes());
                self.forward(UiEvent::TextAreaSizeRequest(f));
            }
            Event::ClipboardLoad(_, _) => {
                // paste-from-terminal (application asks the terminal for its
                // clipboard): deliberately unsupported, like copy-heavy
                // defaults elsewhere
            }
        }
    }
}

/// Grid dimensions for term construction and resize.
/// Grid dimensions for term construction and resize. Scrollback is NOT
/// carried here: the emulator's Term::new reads only columns and
/// screen_lines off the dims, and the history size rides the term
/// config's scrolling_history instead.
struct GridDims {
    columns: usize,
    screen_lines: usize,
}

impl GridDims {
    fn from_window_size(ws: WindowSize) -> Self {
        Self {
            columns: ws.num_cols as usize,
            screen_lines: ws.num_lines as usize,
        }
    }
}

impl Dimensions for GridDims {
    fn total_lines(&self) -> usize {
        self.screen_lines
    }

    fn screen_lines(&self) -> usize {
        self.screen_lines
    }

    fn columns(&self) -> usize {
        self.columns
    }
}

/// One rendered cell. Spacers (the second half of a wide char) are kept for
/// column arithmetic but skipped when the display string is built.
#[derive(Clone, Copy, Debug)]
pub struct RenderCell {
    pub c: char,
    pub fg: Rgb8,
    pub bg: Rgb8,
    pub bold: bool,
    pub italic: bool,
    pub underline: Underline,
    /// The underline's own color (SGR 58), resolved to rgb. `None`
    /// paints the foreground, the classic behavior.
    pub underline_color: Option<Rgb8>,
    pub strikeout: bool,
    /// true for the second half of a wide char: no glyph, no width
    pub spacer: bool,
}

/// The underline styles the grid can carry: the classic straight one
/// and the SGR 4:2..4:5 styled set. Straight and curly paint inside the
/// text runs; double, dotted, and dashed paint as quads (the run
/// underline only speaks straight and wavy).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Underline {
    None,
    Straight,
    Double,
    Curly,
    Dotted,
    Dashed,
}

impl Underline {
    /// Whether any underline at all paints here.
    pub fn is_some(self) -> bool {
        self != Underline::None
    }
}

#[derive(Clone, Debug, Default)]
pub struct Row {
    pub cells: Vec<RenderCell>,
    /// The row's OSC 8 hyperlinks, cell aligned: the explicit links the
    /// program drew (a separate channel from the text-detected url
    /// spans, which guess at printed text).
    pub links: Vec<LinkSpan>,
}

/// One hyperlink run: the cells [start, start+len) share one URI.
#[derive(Clone, Debug)]
pub struct LinkSpan {
    pub start: usize,
    pub len: usize,
    pub uri: String,
}

/// What the cursor looks like, in viewport coordinates.
#[derive(Clone, Copy, Debug)]
/// Where the cursor paints this frame, and what it looks like: the
/// block's colors bake into the row's own cells, the other shapes
/// paint as overlays in the view.
pub struct CursorSpot {
    pub row: usize,
    pub col: usize,
    /// the DECSCUSR shape in effect this frame
    pub shape: CursorShape,
    /// the style asks for a blink; the view animates it while focused
    pub blinking: bool,
}

/// A grid position for selection, in buffer coordinates: line 0 is the top
/// of the live screen, negative lines are scrollback history. The view
/// converts pointer pixels into this, the engine converts it into the
/// emulator's own point type behind the seam.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GridPoint {
    pub line: i32,
    pub column: usize,
}

/// Which half of a cell a pointer position lands in: terminals anchor a
/// selection's ends to cell edges, not cell centers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CellEdge {
    Left,
    Right,
}

/// What a pointer gesture selects: plain drag, double-click word, or
/// triple-click line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectMode {
    Char,
    Word,
    Line,
}

/// One highlighted run of cells, in viewport coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SelectSpan {
    pub row: usize,
    pub start: usize,
    pub len: usize,
}

/// A frame's worth of terminal state, plain data for the renderer.
/// Input-mode flags (alt screen, bracketed paste) are read on demand
/// through their accessors: no consumer needs them per frame.
pub struct Snapshot {
    pub rows: Vec<Arc<Row>>,
    pub cursor: Option<CursorSpot>,
    /// how far the viewport is scrolled back into history (0 = live)
    pub display_offset: usize,
    /// the active selection, projected into viewport row spans
    pub selection: Vec<SelectSpan>,
}

fn cell_edge(edge: CellEdge) -> Side {
    match edge {
        CellEdge::Left => Side::Left,
        CellEdge::Right => Side::Right,
    }
}

fn select_type(mode: SelectMode) -> SelectionType {
    match mode {
        SelectMode::Char => SelectionType::Simple,
        SelectMode::Word => SelectionType::Semantic,
        SelectMode::Line => SelectionType::Lines,
    }
}

/// Project a selection range (buffer coordinates) into viewport row spans:
/// middle rows run the full width, the anchor rows clamp to the range's
/// columns. A line selection fills every row it touches.
fn selection_spans(
    range: &SelectionRange,
    mode: SelectMode,
    display_offset: usize,
    screen_lines: usize,
    columns: usize,
) -> Vec<SelectSpan> {
    let last_col = columns.saturating_sub(1);
    let mut spans = Vec::new();
    for row in 0..screen_lines {
        let line = row as i32 - display_offset as i32;
        if line < range.start.line.0 || line > range.end.line.0 {
            continue;
        }
        let (start_col, end_col) = match mode {
            SelectMode::Line => (0, last_col),
            _ => {
                let start_col = if line == range.start.line.0 {
                    range.start.column.0
                } else {
                    0
                };
                let end_col = if line == range.end.line.0 {
                    range.end.column.0
                } else {
                    last_col
                };
                (start_col, end_col)
            }
        };
        let start_col = start_col.min(last_col);
        let end_col = end_col.min(last_col);
        if end_col >= start_col {
            spans.push(SelectSpan {
                row,
                start: start_col,
                len: end_col - start_col + 1,
            });
        }
    }
    spans
}

/// One scrollback-search match, in buffer coordinates: line 0 is the top
/// of the live screen, negative lines are history. Columns are inclusive
/// on both ends; a match can wrap rows and the view expands it into
/// per-row spans at paint time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SearchMatch {
    pub from: GridPoint,
    pub to: GridPoint,
}

/// The cap on reported matches: a pathological buffer full of hits ends
/// the scan and the user narrows the query instead.
const SEARCH_MATCH_CAP: usize = 10_000;

/// Escape a plain-text query into a regex literal: every regex
/// metacharacter becomes a literal. Case handling stays with the search
/// DFA, which is case-insensitive unless the query has uppercase.
fn escape_regex(query: &str) -> String {
    let mut out = String::with_capacity(query.len() + 8);
    for c in query.chars() {
        if matches!(
            c,
            '\\' | '^' | '.' | '$' | '|' | '(' | ')' | '[' | ']' | '{' | '}' | '*' | '+' | '?'
        ) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// A thread-safe scan handle: a background task runs buffer searches
/// through it without dragging the engine (and its PTY handles) across
/// threads.
pub struct SearchHandle {
    term: Arc<FairMutex<Term<UiProxy>>>,
}

impl SearchHandle {
    /// All matches of the `query` across the whole buffer, oldest
    /// history first. Literal text by default; `regex` treats the query
    /// as a regex instead (ctrl+enter in the bar toggles it). Holds the
    /// term lock for the scan; the pump and the renderer interleave
    /// behind the same fair mutex.
    pub fn search(&self, query: &str, regex: bool) -> SearchScan {
        let term = self.term.lock();
        search_scan(&term, query, regex)
    }
}

/// The scan's outcome: matches plus a bad-pattern flag, so the search
/// bar can name a rejected pattern instead of calling it no matches.
/// Building the flag into the scan also keeps the DFA construction off
/// the render path: the bar reads the stored result, it never rebuilds
/// the pattern per frame.
pub struct SearchScan {
    pub matches: Vec<SearchMatch>,
    /// regex mode rejected the pattern outright
    pub bad_pattern: bool,
}

/// The scan behind `SearchHandle::search`: enumerate alacritty's own
/// matches from the topmost buffer line forward. Two quirks of the
/// emulator's search shape the loop: the window bound must stay below
/// `total_lines - 1` or the scan silently covers nothing, and past the
/// last match it falls back to the window's first match (search wraps in
/// the emulator), so any result before the origin ends the walk.
/// The scan as a bare match list: the tests' view. Production callers
/// go through `search_scan`, whose bad-pattern flag the bar reports.
#[cfg(test)]
fn search_term(term: &Term<UiProxy>, query: &str, regex: bool) -> Vec<SearchMatch> {
    search_scan(term, query, regex).matches
}

/// The scan behind `SearchHandle::search`: enumerate alacritty's own
/// matches from the topmost buffer line forward. Two quirks of the
/// emulator's search shape the loop: the window bound must stay below
/// `total_lines - 1` or the scan silently covers nothing, and past the
/// last match it falls back to the window's first match (search wraps in
/// the emulator), so any result before the origin ends the walk.
fn search_scan(term: &Term<UiProxy>, query: &str, regex: bool) -> SearchScan {
    let mut out = Vec::new();
    if query.is_empty() {
        return SearchScan {
            matches: out,
            bad_pattern: false,
        };
    }
    // literal mode escapes the metacharacters; regex mode hands the
    // query over as typed. Both share the emulator's smart case: an
    // uppercase anywhere makes the scan case-sensitive.
    let pattern = if regex {
        query.to_string()
    } else {
        escape_regex(query)
    };
    let mut regex_engine = match RegexSearch::new(&pattern) {
        Ok(regex_engine) => regex_engine,
        // a rejected pattern is information, not an empty result
        Err(_) => {
            return SearchScan {
                matches: out,
                bad_pattern: true,
            };
        }
    };
    let columns = term.columns();
    let bottommost = term.bottommost_line().0;
    let max_lines = term.total_lines().saturating_sub(2);
    if max_lines == 0 {
        return SearchScan {
            matches: out,
            bad_pattern: false,
        };
    }
    let mut origin = Point::new(term.topmost_line(), Column(0));
    for _ in 0..SEARCH_MATCH_CAP {
        if origin.line.0 > bottommost {
            break;
        }
        let Some(found) = term.search_next(
            &mut regex_engine,
            origin,
            Direction::Right,
            Side::Left,
            Some(max_lines),
        ) else {
            break;
        };
        // the wrap fallback: a match starting before the origin means
        // the buffer behind us is all that is left
        if (found.start().line, found.start().column) < (origin.line, origin.column) {
            break;
        }
        out.push(SearchMatch {
            from: GridPoint {
                line: found.start().line.0,
                column: found.start().column.0,
            },
            to: GridPoint {
                line: found.end().line.0,
                column: found.end().column.0,
            },
        });
        // continue one cell past the match's last cell
        let (line, col) = (found.end().line.0, found.end().column.0);
        if col + 1 >= columns {
            if line >= bottommost {
                break;
            }
            origin = Point::new(Line(line + 1), Column(0));
        } else {
            origin = Point::new(Line(line), Column(col + 1));
        }
    }
    SearchScan {
        matches: out,
        bad_pattern: false,
    }
}

/// Scroll the viewport to an absolute history offset (0 = live), clamped
/// to the buffer's actual history. No-op on the alternate screen, where
/// the program owns the viewport.
fn scroll_display_to(term: &mut Term<UiProxy>, offset: usize) {
    if term.mode().contains(TermMode::ALT_SCREEN) {
        return;
    }
    let max = term.grid().history_size();
    let target = offset.min(max);
    let delta = target as i32 - term.grid().display_offset() as i32;
    if delta != 0 {
        term.scroll_display(Scroll::Delta(delta));
    }
}

/// The PTY master out of alacritty's Pty: the pump owns reading, input
/// writes own the same fd through a clone. The child handle stays inside
/// the Pty (its Drop sends SIGHUP and reaps), which the Engine keeps.
fn pty_take_master(pty: &mut tty::Pty) -> io::Result<std::fs::File> {
    pty.file().try_clone()
}

/// How long the pump keeps reading after the child exits: its last
/// output lands, then the tab closes even if a program it started (a
/// disowned `firefox &`) still holds the terminal open.
const EXIT_DRAIN: std::time::Duration = std::time::Duration::from_millis(200);

/// A pidfd for the child: readable once it exits, without reaping it
/// (the Pty's drop reaps). None on a kernel without pidfd_open, where
/// the tab closes only once the terminal itself ends, as before.
fn child_pidfd(pid: u32) -> Option<std::os::fd::OwnedFd> {
    use std::os::fd::FromRawFd;
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid as libc::pid_t, 0) };
    if fd < 0 {
        log::info!("no pidfd for the child: {}", io::Error::last_os_error());
        return None;
    }
    Some(unsafe { std::os::fd::OwnedFd::from_raw_fd(fd as i32) })
}

/// One tap event, processed with the grid parser advanced exactly to
/// the sequence's boundary: the prompt mark reads the cursor here, so
/// the prompt text following in the same read has not moved it yet.
fn handle_osc(term: &mut Term<UiProxy>, proxy: &UiProxy, event: OscEvent) {
    match event {
        OscEvent::PromptStart => {
            let grid = term.grid();
            let depth = grid.history_size() as i64 + grid.cursor.point.line.0 as i64;
            proxy.forward(UiEvent::PromptMark(depth));
        }
        OscEvent::CommandFinished(code) => proxy.forward(UiEvent::CommandFinished(code)),
        OscEvent::Cwd { host, path } => proxy.forward(UiEvent::Cwd { host, path }),
        OscEvent::ProgramStatus(status) => proxy.forward(UiEvent::ProgramStatus(status)),
        OscEvent::ProgramStatusQuery => {
            // the protocol's feature-detection reply: the states and
            // blocked kinds this terminal speaks
            proxy.forward(UiEvent::PtyWrite(
                term_tap::PROGRAM_STATUS_REPLY.as_bytes().to_vec(),
            ));
        }
        // notifications ride the MSG socket into the shell's
        // notification center: same push, same queue, same DND gate as
        // a dbus client's (see notify.rs)
        OscEvent::Notification { title, body } => crate::notify::send(title.as_deref(), &body),
        OscEvent::CommandStart | OscEvent::OutputStart => {}
    }
}

/// The byte pump: the terminal's own read loop, replacing alacritty's
/// EventLoop. Reads the PTY master in blocking mode, hands the bytes to
/// the vte parser (which updates the grid and fires UiProxy events for
/// queries/titles) and to the shell-integration tap, whose events come
/// with their byte offsets so the parser advances in slices and the
/// cursor reads exactly at each sequence's boundary.
/// On Linux a PTY master read after child exit returns EIO once the
/// kernel buffer drains, which is the drain-on-exit behavior alacritty's
/// loop implemented: final output lands, then the Exit event closes the
/// window. The child's pidfd ends the tab too, after [`EXIT_DRAIN`], when
/// something else still holds the terminal. The stop pipe ends the pump
/// without an Exit: its write end lives in the Engine, so dropping the
/// Engine closes the pump's copy of the master.
fn pump_thread(
    mut master: std::fs::File,
    term: Arc<FairMutex<Term<UiProxy>>>,
    proxy: UiProxy,
    stop: std::io::PipeReader,
    mut child: Option<std::os::fd::OwnedFd>,
) {
    // alacritty leaves the master nonblocking for its poller; the pump
    // wants blocking reads: zero idle CPU, the child's exit surfaces as
    // EIO once the buffer drains, and input writes never lose bytes to
    // EAGAIN
    use std::os::fd::AsRawFd;
    let flags = unsafe { libc::fcntl(master.as_raw_fd(), libc::F_GETFL) };
    if flags >= 0 {
        unsafe { libc::fcntl(master.as_raw_fd(), libc::F_SETFL, flags & !libc::O_NONBLOCK) };
    }

    let mut parser = Processor::<alacritty_terminal::vte::ansi::StdSyncHandler>::new();
    // vte grows its OSC buffer without bound: the cap drops what an
    // OSC carries past it, before the parser sees it
    let mut osc_cap = OscCap::default();
    // the shell-integration tap: OSC 133/7/9/777/7501, the same
    // observe-only arrangement, its events converted to UiEvents at
    // the sequence's exact grid boundary (see handle_osc)
    let mut osc = OscTap::default();
    let mut buf = [0u8; 8192];
    let mut child_gone: Option<std::time::Instant> = None;
    loop {
        let mut fds = [
            libc::pollfd {
                fd: master.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: stop.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: child.as_ref().map_or(-1, |fd| fd.as_raw_fd()),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        let timeout = match child_gone {
            Some(at) => EXIT_DRAIN.saturating_sub(at.elapsed()).as_millis() as i32,
            None => -1,
        };
        let ready = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout) };
        if ready < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            log::warn!("pty poll failed: {err}");
            proxy.forward(UiEvent::Exit);
            return;
        }
        if fds[1].revents != 0 {
            // the Engine is gone: so is the tab
            return;
        }
        if ready == 0 || child_gone.is_some_and(|at| at.elapsed() >= EXIT_DRAIN) {
            // the child exited and its last output is in
            proxy.forward(UiEvent::Exit);
            return;
        }
        if fds[2].revents != 0 {
            child_gone = Some(std::time::Instant::now());
            child = None;
        }
        if fds[0].revents == 0 {
            continue;
        }
        match master.read(&mut buf) {
            Ok(0) => {
                // EOF: child gone, buffer drained
                proxy.forward(UiEvent::Exit);
                return;
            }
            Ok(n) => {
                let bytes = &buf[..n];
                let osc_events = osc.feed(bytes);
                let mut locked = term.lock();
                // advance the grid parser in slices so each OSC event
                // is handled with the cursor exactly at its sequence's
                // terminator: the prompt mark's line is the cursor at
                // `133;A`, before the prompt text lands. No events in
                // the chunk means the single advance of old.
                let mut ate = 0;
                for (at, event) in osc_events {
                    parser.advance(&mut *locked, &osc_cap.filter(&bytes[ate..at]));
                    ate = at;
                    handle_osc(&mut locked, &proxy, event);
                }
                parser.advance(&mut *locked, &osc_cap.filter(&bytes[ate..]));
                // like alacritty's loop: wake the UI once per chunk, after
                // the grid took the bytes
                drop(locked);
                proxy.forward(UiEvent::Wakeup);
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => {
                // EIO is the normal end: the child exited and the kernel
                // buffer drained. Anything else is a real error, but the
                // terminal is done either way.
                if err.raw_os_error() != Some(libc::EIO) {
                    log::warn!("pty read failed: {err}");
                }
                proxy.forward(UiEvent::Exit);
                return;
            }
        }
    }
}

/// The most an OSC may carry into vte, which buffers it whole. OSC 52
/// clipboard writes are the big ones: 1 MiB of base64 is 750 KiB of
/// text. Past it the rest of the sequence is dropped, up to whatever
/// ends it.
const VTE_OSC_CAP: usize = 1 << 20;

/// Keeps vte's OSC buffer bounded. It follows the escapes far enough to
/// know when an OSC (`ESC ]`) is open, and ends it where vte does: BEL,
/// CAN, SUB, or any ESC.
#[derive(Default)]
struct OscCap {
    esc: bool,
    /// bytes of the open OSC so far, None outside one
    open: Option<usize>,
}

impl OscCap {
    fn filter<'a>(&mut self, bytes: &'a [u8]) -> std::borrow::Cow<'a, [u8]> {
        let mut kept: Option<Vec<u8>> = None;
        for (i, &b) in bytes.iter().enumerate() {
            let drop = match self.open {
                Some(_) if matches!(b, 0x07 | 0x18 | 0x1a | 0x1b) => {
                    self.open = None;
                    self.esc = b == 0x1b;
                    false
                }
                Some(len) => {
                    self.open = Some(len + 1);
                    len >= VTE_OSC_CAP
                }
                None => {
                    if self.esc && b == b']' {
                        self.open = Some(0);
                    }
                    self.esc = b == 0x1b;
                    false
                }
            };
            match (&mut kept, drop) {
                (None, true) => kept = Some(bytes[..i].to_vec()),
                (Some(kept), false) => kept.push(b),
                _ => {}
            }
        }
        match kept {
            Some(kept) => std::borrow::Cow::Owned(kept),
            None => std::borrow::Cow::Borrowed(bytes),
        }
    }
}

/// The mouse reporting mode a program asked for (DECSET 1000/1002/1003).
/// While any is active the pointer belongs to the program: wheel and
/// clicks are reported to it instead of scrolling the local scrollback.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum MouseTracking {
    /// No reporting: the terminal owns the pointer (selection, wheel
    /// scrolling, URL hover).
    #[default]
    Off,
    /// 1000: clicks only.
    Click,
    /// 1002: clicks and motion while a button is held.
    Drag,
    /// 1003: clicks and every motion.
    Motion,
}

/// The xterm protocol's button codes: three buttons, the wheel as
/// buttons 64/65, motion flagged by adding 32.
pub(crate) const MOUSE_LEFT: u8 = 0;
pub(crate) const MOUSE_MIDDLE: u8 = 1;
pub(crate) const MOUSE_RIGHT: u8 = 2;
pub(crate) const MOUSE_WHEEL_UP: u8 = 64;
pub(crate) const MOUSE_WHEEL_DOWN: u8 = 65;
pub(crate) const MOUSE_MOTION_FLAG: u8 = 32;
/// X10's "no button held" code, used in release events and motion
/// without a button.
pub(crate) const MOUSE_NONE: u8 = 3;

/// Which reporting mode the mode bits ask for.
fn tracking_of(mode: &TermMode) -> MouseTracking {
    if mode.contains(TermMode::MOUSE_MOTION) {
        MouseTracking::Motion
    } else if mode.contains(TermMode::MOUSE_DRAG) {
        MouseTracking::Drag
    } else if mode.contains(TermMode::MOUSE_REPORT_CLICK) {
        MouseTracking::Click
    } else {
        MouseTracking::Off
    }
}

/// The bytes for one mouse event: SGR 1006 when the program asked for
/// that encoding, X10's three-byte form otherwise. The protocol is
/// 1-based; X10's position bytes top out at 223 or they leave the
/// printable range.
pub(crate) fn encode_mouse(
    sgr: bool,
    button: u8,
    col: usize,
    row: usize,
    release: bool,
) -> Vec<u8> {
    if sgr {
        format!(
            "\x1b[<{};{};{}{}",
            button,
            col + 1,
            row + 1,
            if release { 'm' } else { 'M' }
        )
        .into_bytes()
    } else {
        // X10 releases report "no button" (3); the wheel is press-only
        // and the caller knows that
        let code = if release { MOUSE_NONE } else { button };
        let x = ((col + 1).min(223) as u8) + 32;
        let y = ((row + 1).min(223) as u8) + 32;
        vec![0x1b, b'[', b'M', code + 32, x, y]
    }
}

pub struct Engine {
    term: Arc<FairMutex<Term<UiProxy>>>,
    /// alacritty's Pty handle, kept for its Drop: it sends SIGHUP to the
    /// child and reaps it when the view (and with it the Engine) goes
    /// away. Held as an Option so Drop can hand it to a reaper thread:
    /// the wait inside blocks until the child exits, and a child that
    /// traps SIGHUP would freeze the dropping thread (the UI thread,
    /// on tab close) for as long as the child lives.
    pty: Option<tty::Pty>,
    /// the PTY master: the resize ioctl rides its fd, input writes go
    /// through the writer thread's clone
    master: std::fs::File,
    /// input queued for the writer thread: the UI thread must never
    /// block on a pty write (see `input`)
    write_tx: std::sync::mpsc::SyncSender<Vec<u8>>,
    window_size: WindowSize,
    theme: Theme,
    /// how the current selection started, so the snapshot projects its
    /// spans the way the gesture expects (a line select fills whole rows)
    selection_mode: Option<SelectMode>,
    /// The last snapshot's line decode: per viewport row, the raw-grid
    /// hash the decode answered to and the Arc it landed in. A line
    /// whose hash repeats hands back the same Arc undecoded, so a
    /// stream that moves one line decodes one line, not the screen.
    /// Cleared on theme changes and resize; every other decode input
    /// (cells, flags, raw colors, dynamic color overrides, the block
    /// cursor's bake facts) rides the line's hash itself.
    line_cache: Vec<CachedLine>,
    /// The pump's stop: dropping it (with the Engine) ends the pump,
    /// which closes its copy of the master.
    _stop: std::io::PipeWriter,
    /// Started with `-e`: the child is the program, not a shell.
    runs_program: bool,
}

/// One viewport row's cached decode: the hash of everything the line's
/// decode reads, and the decoded row behind that hash.
struct CachedLine {
    hash: u64,
    row: Arc<Row>,
}

impl Engine {
    /// Spawn the shell, wire the PTY reader thread. `window_size` carries
    /// the initial cell geometry (measured from the real font by the view).
    /// `command` is `-e`'s argv, run directly (no shell between), which
    /// wins over the env hook when both are present. `cwd` seeds the
    /// child's working directory (a spawned tab inherits the active
    /// pane's, per the shell integration's OSC 7 report).
    pub fn new(
        window_size: WindowSize,
        theme: Theme,
        tx: UnboundedSender<UiEvent>,
        command: Option<Vec<String>>,
        cwd: Option<std::path::PathBuf>,
    ) -> io::Result<Self> {
        // TERM and COLORTERM for the child; alacritty's own helper picks
        // alacritty terminfo when installed, xterm-256color otherwise
        tty::setup_env();

        // `-e` first, then the spike hook: KUMA_TERM_COMMAND replaces
        // the login shell so the headless smoke and visual tests can
        // drive exact content (the hook is env, so it persists into
        // child processes: exactly why `-e` never rides it)
        // a program run with `-e` is the child itself: closing asks
        // while it lives
        let runs_program = command.is_some();
        let argv = command.or_else(|| {
            std::env::var("KUMA_TERM_COMMAND")
                .ok()
                .map(|hook| vec!["/bin/sh".to_string(), "-c".to_string(), hook])
        });
        let mut options = match argv {
            Some(argv) => tty::Options {
                shell: Some(tty::Shell::new(argv[0].clone(), argv[1..].to_vec())),
                ..Default::default()
            },
            None => tty::Options::default(),
        };
        options.working_directory = cwd;
        let mut pty = tty::new(&options, window_size, 0)?;

        let proxy = UiProxy { tx };
        let term = Term::new(
            alacritty_terminal::term::Config {
                scrolling_history: theme.scrollback_lines,
                // kitty parity: the plain prompt cursor blinks; apps
                // that manage the cursor send DECSCUSR and take over
                default_cursor_style: CursorStyle {
                    shape: CursorShape::Block,
                    blinking: true,
                },
                // the keyboard protocol's mode stack, one for each
                // screen, cleared by a reset (see kitty.rs)
                kitty_keyboard: true,
                ..Default::default()
            },
            &GridDims::from_window_size(window_size),
            proxy.clone(),
        );
        let term = Arc::new(FairMutex::new(term));

        // The byte pump: read the PTY master, feed the vte parser, wake
        // the UI. alacritty's own EventLoop is not used: its vte version
        // has no hook for arbitrary OSC sequences, which a future
        // shell-integration (OSC 133/7) tap will need; that tap is not
        // wired yet, and until it is this loop stays a small
        // read-parse-wake cycle this module can own. The parser lives on
        // the pump thread only, so no lock is held while bytes decode.
        let pump_proxy = proxy.clone();
        let pump_term = term.clone();
        let master = pty_take_master(&mut pty)?;
        let pump_master = master.try_clone()?;
        let (stop_reader, stop) = std::io::pipe()?;
        let child = child_pidfd(pty.child().id());
        thread::Builder::new()
            .name("kuma-term-pty".into())
            .spawn(move || pump_thread(pump_master, pump_term, pump_proxy, stop_reader, child))?;

        // The writer thread. The pump cleared O_NONBLOCK on the shared
        // open file description, so a pty write blocks until the child
        // reads: a UI thread writing there freezes every tab on one
        // paste into a stopped program. The writer takes the blocking
        // write; the UI thread only queues.
        let (write_tx, write_rx) = std::sync::mpsc::sync_channel::<Vec<u8>>(64);
        let writer_master = master.try_clone()?;
        thread::Builder::new()
            .name("kuma-term-write".into())
            .spawn(move || {
                for bytes in write_rx {
                    if let Err(err) = (&writer_master).write_all(&bytes) {
                        log::warn!("pty write failed: {err}");
                    }
                }
            })?;

        Ok(Self {
            term,
            pty: Some(pty),
            master,
            write_tx,
            window_size,
            theme,
            selection_mode: None,
            line_cache: Vec::new(),
            _stop: stop,
            runs_program,
        })
    }

    /// The kitty keyboard protocol flags the foreground program asked
    /// for: while it asked for disambiguation the encoder shifts into
    /// the CSI-u encoding (shift+enter, ctrl+tab, chords that legacy
    /// bytes would collapse).
    pub fn kitty_flags(&self) -> u16 {
        crate::kitty::flags(*self.term.lock().mode())
    }

    /// Swap the chrome colors for a republished shell palette; the next
    /// snapshot picks it up.
    pub fn set_theme(&mut self, theme: Theme) {
        self.theme = theme;
        // theme colors ride every line's decode: the cache's hashes
        // speak for the old palette, so the whole decode starts over
        self.line_cache.clear();
    }

    /// Queue bytes for the PTY (user input, query replies). The write
    /// happens on the writer thread: a child that is not reading (a
    /// stopped program mid-paste) would otherwise hold the UI thread
    /// in a blocking write, freezing every tab. A full queue drops the
    /// input and says so in the journal; worse than a lost keystroke
    /// is a frozen terminal.
    pub fn input(&self, bytes: Vec<u8>) {
        if self.write_tx.try_send(bytes).is_err() {
            log::warn!("pty input queue full; input dropped");
        }
    }

    /// Resize the grid and PTY. Cell pixel size is unchanged (font fixed for
    /// the spike); only the counts move.
    pub fn resize(&mut self, cols: u16, lines: u16) {
        let ws = WindowSize {
            num_lines: lines,
            num_cols: cols,
            cell_width: self.window_size.cell_width,
            cell_height: self.window_size.cell_height,
        };
        if ws.num_cols == self.window_size.num_cols && ws.num_lines == self.window_size.num_lines {
            return;
        }
        self.window_size = ws;
        // the PTY first so SIGWINCH lands with the new size already set
        // u32 intermediates: u16 cell widths times column counts wrap
        // past ~6500 columns, and a clamped pixel size is a better
        // answer than a wrapped one
        use std::os::fd::AsRawFd;
        let winsize = libc::winsize {
            ws_row: lines,
            ws_col: cols,
            ws_xpixel: (self.window_size.cell_width as u32 * cols as u32).min(u16::MAX as u32)
                as u16,
            ws_ypixel: (self.window_size.cell_height as u32 * lines as u32).min(u16::MAX as u32)
                as u16,
        };
        let ok = unsafe { libc::ioctl(self.master.as_raw_fd(), libc::TIOCSWINSZ, &winsize) };
        if ok != 0 {
            log::warn!("TIOCSWINSZ failed: {}", std::io::Error::last_os_error());
        }
        self.term.lock().resize(GridDims::from_window_size(ws));
    }

    pub fn window_size(&self) -> WindowSize {
        self.window_size
    }

    /// How far the viewport is scrolled back into history (0 = live).
    pub fn display_offset(&self) -> usize {
        self.term.lock().grid().display_offset()
    }

    /// The scrollback history's line count (the buffer above the live
    /// screen): prompt marks are depths below the buffer's top, and a
    /// jump converts depth to a display offset with this.
    pub fn history_size(&self) -> usize {
        self.term.lock().grid().history_size()
    }

    /// The grid row just above the viewport's top: the partial row a
    /// fractional (mid-animation) scroll reveals at the screen's top
    /// edge. Decodes straight from the grid, the same cell conversion
    /// the viewport rows get. `None` at the buffer's top (nothing
    /// above it) or on the alternate screen, where scrolling is the
    /// program's.
    pub fn row_above(&self) -> Option<Row> {
        let term = self.term.lock();
        if term.mode().contains(TermMode::ALT_SCREEN) {
            return None;
        }
        let offset = term.grid().display_offset();
        if offset >= term.grid().history_size() {
            return None;
        }
        let content = term.renderable_content();
        let line = Line(-(offset as i32) - 1);
        let columns = term.columns();
        let mut row = Row::default();
        let mut links = Vec::new();
        for column in 0..columns {
            decode_and_push(
                &mut row,
                &mut links,
                &self.theme,
                content.colors,
                &term.grid()[line][Column(column)],
            );
        }
        row.links = group_links(&row.cells, &links);
        Some(row)
    }

    /// A handle for background search scans: shares the term behind its
    /// fair mutex without moving the engine across threads.
    pub fn search_handle(&self) -> SearchHandle {
        SearchHandle {
            term: self.term.clone(),
        }
    }

    /// Scroll the viewport to an absolute history offset (0 = live),
    /// clamped to the buffer's actual history. No-op on the alternate
    /// screen.
    pub fn scroll_to_offset(&self, offset: usize) {
        let mut term = self.term.lock();
        scroll_display_to(&mut term, offset);
    }

    /// Start a selection: a pointer press at `point` anchors one end.
    pub fn begin_selection(&mut self, point: GridPoint, edge: CellEdge, mode: SelectMode) {
        let mut term = self.term.lock();
        term.selection = Some(Selection::new(
            select_type(mode),
            Point::new(Line(point.line), Column(point.column)),
            cell_edge(edge),
        ));
        self.selection_mode = Some(mode);
    }

    /// Drag the selection's moving end.
    pub fn update_selection(&mut self, point: GridPoint, edge: CellEdge) {
        let mut term = self.term.lock();
        let point = Point::new(Line(point.line), Column(point.column));
        match &mut term.selection {
            Some(selection) => selection.update(point, cell_edge(edge)),
            None => {
                // the emulator cleared under us (scroll or input); start over
                term.selection = Some(Selection::new(
                    SelectionType::Simple,
                    point,
                    cell_edge(edge),
                ));
            }
        }
    }

    /// A pointer release: drop selections that never left the anchor.
    pub fn finish_selection(&mut self) {
        let mut term = self.term.lock();
        if term.selection.as_ref().is_some_and(|s| s.is_empty()) {
            term.selection = None;
            self.selection_mode = None;
        }
    }

    /// Collapse any active selection (a keystroke lands).
    pub fn clear_selection(&mut self) {
        let mut term = self.term.lock();
        term.selection = None;
        self.selection_mode = None;
    }

    /// The selected text, if any, in reading order with line breaks.
    pub fn selection_text(&self) -> Option<String> {
        self.term.lock().selection_to_string()
    }

    /// Resolve a raw palette index (0..269) for OSC 4 replies.
    pub fn resolve_index(&self, index: usize) -> Rgb8 {
        let term = self.term.lock();
        palette::resolve_index(index, term.colors(), &self.theme)
    }

    /// The shell's current input mode flags the encoder needs.
    pub fn app_cursor(&self) -> bool {
        self.term.lock().mode().contains(TermMode::APP_CURSOR)
    }

    /// Whether the alternate screen buffer is active: full-screen
    /// programs own the viewport, so the wheel becomes arrows.
    pub fn alt_screen(&self) -> bool {
        self.term.lock().mode().contains(TermMode::ALT_SCREEN)
    }

    /// Whether the program wants pastes wrapped in the bracket markers.
    pub fn bracketed_paste(&self) -> bool {
        self.term.lock().mode().contains(TermMode::BRACKETED_PASTE)
    }

    /// The program's mouse reporting mode, if it asked for the pointer.
    pub fn mouse_tracking(&self) -> MouseTracking {
        tracking_of(self.term.lock().mode())
    }

    /// Hand the program one mouse event: SGR 1006 when it asked for
    /// that encoding, X10 bytes otherwise. Wheel events are presses
    /// only; clicks get a press from the down handler and a release
    /// from the up handler.
    pub fn report_mouse(&self, button: u8, col: usize, row: usize, release: bool) {
        let sgr = self.term.lock().mode().contains(TermMode::SGR_MOUSE);
        self.input(encode_mouse(sgr, button, col, row, release));
    }

    /// One visible row's cells, the same decode a snapshot row gets,
    /// without materializing the rest of the frame.
    pub fn row_cells(&self, row: usize) -> Option<Row> {
        let term = self.term.lock();
        let content = term.renderable_content();
        let lines = term.screen_lines();
        let mut rows: Vec<Row> = (0..lines).map(|_| Row::default()).collect();
        let mut mask = vec![false; lines];
        mask[row] = true;
        fill_rows(&self.theme, content, &mut rows, Some(&mask));
        rows.into_iter().nth(row)
    }

    /// Take a snapshot of the visible grid for the renderer.
    /// A frame's worth of terminal state, plain data for the renderer.
    /// `cursor_visible` says whether a blinking style is in its lit
    /// phase right now (the view folds in focus and typing); the block
    /// bakes its colors into the cell only when it would paint.
    ///
    /// Damage tracked per viewport row: a raw-cell hash pass decides
    /// which lines changed since the last snapshot, and only those
    /// decode. An unchanged line hands back the same `Arc<Row>` it
    /// handed out before, so a stream that moves one line pays one
    /// decode, not the screen's.
    pub fn snapshot(&mut self, cursor_visible: bool) -> Snapshot {
        let term = self.term.lock();
        let content = term.renderable_content();
        let offset = content.display_offset;
        let screen_lines = term.screen_lines();
        let columns = term.columns();

        // the cursor: decided before any decode, so the block's bake
        // facts can ride the one line they restyle. The block restyles
        // the cell under it (cursor color behind, the theme's cursor
        // text on the glyph); the bar, underline, and hollow shapes
        // paint as overlays in the view so the cell's own colors
        // survive. With the line cache the bake lands inside the
        // decode of the line that carries the cursor: that line's
        // hash folds the bake's inputs in, so a stable cursor line's
        // Arc is already baked from the frame that decoded it, and a
        // moved or blinked cursor re-decodes exactly that line
        let cursor = if offset == 0 {
            cursor_spot(&term, &content)
        } else {
            None
        };

        // a line count that moved (a resize) is a new grid wholesale:
        // the cache starts over, every line decoding once
        if self.line_cache.len() != screen_lines {
            self.line_cache.clear();
            self.line_cache.resize_with(screen_lines, || CachedLine {
                // a sentinel no frame's hash matches: the first
                // snapshot after a resize decodes every line
                hash: u64::MAX,
                row: Arc::new(Row::default()),
            });
        }

        // the dynamic-color overrides ride every line's decode (raw
        // Named and Indexed colors resolve through them), so they
        // fold into every line's hash as one per-frame seed
        let mut seeder = FxHasher::default();
        for index in 0..color::COUNT {
            if let Some(rgb) = &content.colors[index] {
                seeder.write_u8(index as u8);
                seeder.write_u8(rgb.r);
                seeder.write_u8(rgb.g);
                seeder.write_u8(rgb.b);
            }
        }
        let colors_seed = seeder.finish();

        // pass one: the raw cells hash per viewport row, nothing
        // decodes. Everything fill_rows reads lands here: the char,
        // the flags (INVERSE, HIDDEN, DIM, the width flags, the
        // styles), the raw colors it resolves, the per-frame color
        // seed, and, on the line the block cursor would bake onto,
        // the bake's own inputs
        let mut hashes: Vec<u64> = vec![0; screen_lines];
        {
            let mut hashers: Vec<FxHasher> =
                (0..screen_lines).map(|_| FxHasher::default()).collect();
            for indexed in content.display_iter {
                let viewport_row = indexed.point.line.0 + offset as i32;
                if viewport_row < 0 {
                    continue;
                }
                let viewport_row = viewport_row as usize;
                if viewport_row >= screen_lines {
                    continue;
                }
                let hasher = &mut hashers[viewport_row];
                let cell = indexed.cell;
                hasher.write_u32(cell.c as u32);
                hasher.write_u16(cell.flags.bits());
                hash_color(hasher, cell.fg);
                hash_color(hasher, cell.bg);
                // the fill's other reads: the underline's own color and
                // the cell's hyperlink (identity by uri and id, the
                // Arc's contents, not its address)
                if let Some(color) = cell.underline_color() {
                    hash_color(hasher, color);
                } else {
                    hasher.write_u8(3);
                }
                match cell.hyperlink() {
                    Some(link) => {
                        hasher.write(b"link");
                        hasher.write(link.uri().as_bytes());
                        hasher.write(link.id().as_bytes());
                    }
                    None => hasher.write_u8(4),
                }
            }
            for (row, hasher) in hashers.into_iter().enumerate() {
                let mut hasher = hasher;
                hasher.write_u64(colors_seed);
                if let Some(spot) = &cursor
                    && spot.row == row
                {
                    hasher.write_u8(cursor_visible as u8);
                    hasher.write_usize(spot.col);
                    hasher.write_u8(match spot.shape {
                        CursorShape::Block => 0,
                        CursorShape::Beam => 1,
                        CursorShape::Underline => 2,
                        CursorShape::HollowBlock => 3,
                        CursorShape::Hidden => 4,
                    });
                }
                hashes[row] = hasher.finish();
            }
        }

        // pass two: the changed lines decode into scratch rows and
        // move into the cache; the rest keep their Arcs
        let changed: Vec<bool> = self
            .line_cache
            .iter()
            .zip(&hashes)
            .map(|(line, hash)| line.hash != *hash)
            .collect();
        if changed.iter().any(|changed| *changed) {
            // the first pass moved its iterator: a fresh one for the
            // decode pass, over the same locked grid
            let content = term.renderable_content();
            let mut rows: Vec<Row> = (0..screen_lines).map(|_| Row::default()).collect();
            fill_rows(&self.theme, content, &mut rows, Some(&changed));
            for (row, changed_line) in changed.iter().enumerate() {
                if !changed_line {
                    continue;
                }
                if let Some(spot) = &cursor
                    && spot.row == row
                    && cursor_visible
                    && spot.shape == CursorShape::Block
                    && let Some(cell) = rows[row].cells.get_mut(spot.col)
                {
                    // cursor color behind, the theme's cursor text color
                    // for the glyph, regardless of what the cell wore
                    cell.bg = self.theme.cursor;
                    cell.fg = self.theme.cursor_text;
                }
                self.line_cache[row] = CachedLine {
                    hash: hashes[row],
                    row: Arc::new(std::mem::take(&mut rows[row])),
                };
            }
        }

        let rows: Vec<Arc<Row>> = self
            .line_cache
            .iter()
            .map(|line| line.row.clone())
            .collect();

        // the active selection, as viewport row spans for the renderer
        let selection = match (&term.selection, self.selection_mode) {
            (Some(sel), Some(mode)) => sel
                .to_range(&*term)
                .map(|range| selection_spans(&range, mode, offset, screen_lines, columns))
                .unwrap_or_default(),
            (Some(sel), None) => sel
                .to_range(&*term)
                .map(|range| {
                    selection_spans(&range, SelectMode::Char, offset, screen_lines, columns)
                })
                .unwrap_or_default(),
            _ => Vec::new(),
        };

        Snapshot {
            rows,
            cursor,
            display_offset: offset,
            selection,
        }
    }
}

/// Hash one raw cell color: the discriminant plus the payload, so a
/// Named hue, a truecolor Spec, and an Indexed palette slot never
/// collide into one hash.
fn hash_color(hasher: &mut FxHasher, color: Color) {
    match color {
        Color::Named(named) => {
            hasher.write_u8(0);
            hasher.write_u8(named as u8);
        }
        Color::Spec(rgb) => {
            hasher.write_u8(1);
            hasher.write_u8(rgb.r);
            hasher.write_u8(rgb.g);
            hasher.write_u8(rgb.b);
        }
        Color::Indexed(index) => {
            hasher.write_u8(2);
            hasher.write_u8(index);
        }
    }
}

/// The program in front of the shell, by name (#204): the terminal's
/// foreground process group, when it is not the shell's own. None at a
/// prompt. A group whose first process already ended (`printf x | vim -`)
/// is named by another member, or as "A program": something still runs.
/// Under `-e` (`runs_program`) the child is the program, so it counts
/// while it lives.
pub fn running_program(
    shell: i32,
    foreground: i32,
    runs_program: bool,
    name_of: impl Fn(i32) -> Option<String>,
    member_of: impl Fn(i32) -> Option<i32>,
) -> Option<String> {
    if foreground <= 0 || (foreground == shell && !runs_program) {
        return None;
    }
    let named = |pid: i32| {
        name_of(pid)
            .map(|name| name.trim().to_string())
            .filter(|name| !name.is_empty())
    };
    named(foreground)
        .or_else(|| member_of(foreground).and_then(named))
        .or_else(|| Some("A program".to_string()))
}

/// A live process in the group `pgid`, from `/proc/*/stat` (field 5).
fn group_member(pgid: i32) -> Option<i32> {
    std::fs::read_dir("/proc")
        .ok()?
        .flatten()
        .find_map(|entry| {
            let pid: i32 = entry.file_name().to_str()?.parse().ok()?;
            let stat = std::fs::read_to_string(entry.path().join("stat")).ok()?;
            // the name in parentheses can hold spaces: count from its end
            let fields: Vec<&str> = stat.get(stat.rfind(')')? + 2..)?.split(' ').collect();
            (fields.get(2)?.parse::<i32>().ok()? == pgid).then_some(pid)
        })
}

impl Engine {
    /// What runs in front of the shell, if anything (#204): asked
    /// before a tab or window closes.
    pub fn foreground_program(&self) -> Option<String> {
        let shell = self.pty.as_ref()?.child().id() as i32;
        use std::os::fd::AsRawFd;
        let foreground = unsafe { libc::tcgetpgrp(self.master.as_raw_fd()) };
        running_program(
            shell,
            foreground,
            self.runs_program,
            |pid| std::fs::read_to_string(format!("/proc/{pid}/comm")).ok(),
            group_member,
        )
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        // The pty's drop sends SIGHUP and then blocks in wait() until
        // the child is gone. A child that traps or ignores SIGHUP
        // would block whichever thread drops the Engine, which is the
        // UI thread on a tab close: every tab frozen, no repaint, no
        // input, until the child exits. A throwaway reaper thread
        // takes the blocking wait instead.
        // Every copy of the master has to close for the kernel to hang
        // up the session: the pump's goes with the stop pipe (this
        // Engine's `_stop`), the writer's when its queue's sender drops,
        // and the Pty's own is swapped for /dev/null before its drop
        // waits for the child. Without that, a program that ignores
        // SIGHUP keeps the tab's terminal, and the pump, alive.
        if let Some(pty) = self.pty.take() {
            use std::os::fd::AsRawFd;
            if let Ok(null) = std::fs::File::open("/dev/null") {
                unsafe { libc::dup2(null.as_raw_fd(), pty.file().as_raw_fd()) };
            }
            let reaper = std::thread::Builder::new()
                .name("kuma-term-reaper".into())
                .spawn(move || drop(pty));
            if let Err(err) = reaper {
                log::warn!("no thread to reap the shell: {err}");
            }
        }
    }
}

/// The visible-grid cell walk behind `snapshot` and `row_cells`: decodes
/// each grid cell into a viewport `RenderCell` (INVERSE swaps, HIDDEN
/// blanks, DIM dims, wide-char spacers as blank two-wide slots). The
/// styled underlines and OSC 8 hyperlinks decode with the styles: the
/// links group into per-row spans, one per URI run.
/// `only_rows` decodes just the masked viewport rows' cells and leaves
/// the other
/// rows empty: the URL hover reads one row per mouse move and has no
/// business materializing the whole frame.
fn fill_rows(
    theme: &Theme,
    content: RenderableContent,
    rows: &mut [Row],
    only_rows: Option<&[bool]>,
) {
    let offset = content.display_offset;
    // per-row hyperlinks parallel to the cells pushed below: the span
    // grouping pass reads them once the row is complete
    let mut link_cells: Vec<Vec<Option<cell::Hyperlink>>> =
        (0..rows.len()).map(|_| Vec::new()).collect();
    for indexed in content.display_iter {
        let viewport_row = indexed.point.line.0 + offset as i32;
        if viewport_row < 0 || viewport_row as usize >= rows.len() {
            continue;
        }
        if let Some(mask) = only_rows
            && !mask[viewport_row as usize]
        {
            continue;
        }
        let row = viewport_row as usize;
        decode_and_push(
            &mut rows[row],
            &mut link_cells[row],
            theme,
            content.colors,
            indexed.cell,
        );
    }

    // the links group: consecutive cells sharing one hyperlink become
    // one span, measured in grid columns (a wide leader's spacer rides
    // inside its leader's two columns)
    for (row, links) in link_cells.iter_mut().enumerate() {
        if links.iter().all(Option::is_none) {
            continue;
        }
        rows[row].links = group_links(&rows[row].cells, links);
    }
}

/// One grid cell into the row's render list: the decode everything
/// visible rides (fill_rows' loop body, shared with `row_above`, which
/// reads history rows the viewport iterator cannot reach). Returns the
/// cell's hyperlink for the caller's span grouping.
fn decode_and_push(
    row: &mut Row,
    links: &mut Vec<Option<cell::Hyperlink>>,
    theme: &Theme,
    colors: &color::Colors,
    cell: &cell::Cell,
) {
    let flags = cell.flags;
    let link = cell.hyperlink();

    if flags.contains(Flags::WIDE_CHAR_SPACER) {
        row.cells.push(RenderCell {
            c: ' ',
            fg: theme.foreground,
            bg: theme.background,
            bold: false,
            italic: false,
            underline: Underline::None,
            underline_color: None,
            strikeout: false,
            spacer: true,
        });
        links.push(link);
        return;
    }

    let mut fg = palette::resolve(cell.fg, colors, theme);
    let mut bg = palette::resolve(cell.bg, colors, theme);
    if flags.contains(Flags::INVERSE) {
        std::mem::swap(&mut fg, &mut bg);
    }
    if flags.contains(Flags::HIDDEN) {
        fg = bg;
    }
    if flags.contains(Flags::DIM) {
        fg = fg.scale(2.0 / 3.0);
    }

    let underline = if flags.contains(Flags::UNDERLINE) {
        Underline::Straight
    } else if flags.contains(Flags::DOUBLE_UNDERLINE) {
        Underline::Double
    } else if flags.contains(Flags::UNDERCURL) {
        Underline::Curly
    } else if flags.contains(Flags::DOTTED_UNDERLINE) {
        Underline::Dotted
    } else if flags.contains(Flags::DASHED_UNDERLINE) {
        Underline::Dashed
    } else {
        Underline::None
    };
    // SGR 58's color, through the same resolution the fg gets (a
    // Named or Indexed underline color rides the dynamic overrides)
    let underline_color = cell
        .underline_color()
        .map(|color| palette::resolve(color, colors, theme));

    row.cells.push(RenderCell {
        c: if flags.contains(Flags::HIDDEN) {
            ' '
        } else {
            cell.c
        },
        fg,
        bg,
        bold: flags.contains(Flags::BOLD),
        italic: flags.contains(Flags::ITALIC),
        underline,
        underline_color,
        strikeout: flags.contains(Flags::STRIKEOUT),
        spacer: false,
    });
    links.push(link);
}

/// Consecutive same-hyperlink cells as column-measured spans. Grouped
/// by URI alone: two adjacent runs of one URI click and paint the same,
/// whatever their ids were.
fn group_links(cells: &[RenderCell], links: &[Option<cell::Hyperlink>]) -> Vec<LinkSpan> {
    let mut out: Vec<LinkSpan> = Vec::new();
    let mut col = 0usize;
    for (i, _) in cells.iter().enumerate() {
        if cells[i].spacer {
            continue;
        }
        let width = if cells.get(i + 1).is_some_and(|next| next.spacer) {
            2
        } else {
            1
        };
        match (&links[i], out.last_mut()) {
            (Some(link), Some(open)) if open.uri == link.uri() => open.len += width,
            (Some(link), _) => out.push(LinkSpan {
                start: col,
                len: width,
                uri: link.uri().to_owned(),
            }),
            (None, _) => {}
        }
        col += width;
    }
    out
}

/// The frame's cursor spot: position, the DECSCUSR shape in effect,
/// and the style's blink flag. None when the cursor is hidden or off
/// the live screen (a vi-mode cursor can sit in history).
fn cursor_spot(term: &Term<UiProxy>, content: &RenderableContent) -> Option<CursorSpot> {
    if content.cursor.shape == CursorShape::Hidden {
        return None;
    }
    let point = content.cursor.point;
    let row = point.line.0 as usize;
    let col = point.column.0;
    if row >= term.screen_lines() || col >= term.columns() {
        return None;
    }
    Some(CursorSpot {
        row,
        col,
        shape: content.cursor.shape,
        blinking: term.cursor_style().blinking,
    })
}

/// The block cursor bakes its colors into the cell under it; the bar,
/// underline, and hollow shapes paint as overlays, leaving the cell's
/// own colors alone. `visible` folds in focus and the blink phase.
#[cfg(test)]
fn bakes_block(shape: CursorShape, visible: bool) -> bool {
    shape == CursorShape::Block && visible
}

#[cfg(test)]
mod tests {
    use super::*;
    use alacritty_terminal::vte::ansi::Processor;

    #[test]
    fn only_a_program_in_front_of_the_shell_counts() {
        let names = |pid: i32| match pid {
            20 => Some("vim\n".to_string()),
            30 => Some("  ".to_string()),
            _ => None,
        };
        let members = |pgid: i32| (pgid == 40).then_some(20);
        let none = |_: i32| None;
        // at the prompt the shell's own group is in front
        assert_eq!(running_program(10, 10, false, names, none), None);
        assert_eq!(
            running_program(10, 20, false, names, none),
            Some("vim".to_string())
        );
        assert_eq!(running_program(10, -1, false, names, none), None);
        // a pipeline whose first process ended: another member names it
        assert_eq!(
            running_program(10, 40, false, names, members),
            Some("vim".to_string())
        );
        // a name that can't be read still means something runs
        assert_eq!(
            running_program(10, 30, false, names, none),
            Some("A program".to_string())
        );
        assert_eq!(
            running_program(10, 50, false, names, none),
            Some("A program".to_string())
        );
        // under -e the child is the program
        assert_eq!(
            running_program(20, 20, true, names, none),
            Some("vim".to_string())
        );
    }
    use futures::StreamExt;

    /// A term wired to a dead channel: events are fire-and-forget in tests.
    fn test_term(cols: usize, lines: usize) -> Term<UiProxy> {
        let (tx, _rx) = futures::channel::mpsc::unbounded::<UiEvent>();
        Term::new(
            alacritty_terminal::term::Config::default(),
            &GridDims {
                columns: cols,
                screen_lines: lines,
            },
            UiProxy { tx },
        )
    }

    fn feed(term: &mut Term<UiProxy>, bytes: &[u8]) {
        let mut parser = Processor::<alacritty_terminal::vte::ansi::StdSyncHandler>::new();
        parser.advance(term, bytes);
    }

    fn text_of_row(term: &Term<UiProxy>, row: usize) -> String {
        let snapshot = term.renderable_content();
        let mut out = String::new();
        // rows arrive in viewport order, top to bottom
        for indexed in snapshot.display_iter {
            if (indexed.point.line.0 as usize) == row {
                out.push(indexed.cell.c);
            }
        }
        out
    }

    #[test]
    fn plain_bytes_land_on_the_grid() {
        let mut term = test_term(10, 3);
        feed(&mut term, b"hello");
        // the grid pads rows to the column count
        assert_eq!(text_of_row(&term, 0).trim_end(), "hello");
    }

    /// fill_rows over a fed term, no engine: the direct decode read.
    fn filled(theme: &Theme, term: &Term<UiProxy>) -> Vec<Row> {
        let content = term.renderable_content();
        let lines = term.screen_lines();
        let mut rows: Vec<Row> = (0..lines).map(|_| Row::default()).collect();
        fill_rows(theme, content, &mut rows, None);
        rows
    }

    #[test]
    fn osc8_links_group_into_row_spans() {
        let mut term = test_term(20, 3);
        feed(
            &mut term,
            b"\x1b]8;;https://example.com\x07click\x1b]8;;\x07 rest",
        );
        let rows = filled(&Theme::builtin(), &term);
        assert_eq!(rows[0].links.len(), 1);
        let span = &rows[0].links[0];
        assert_eq!(span.start, 0);
        assert_eq!(span.len, 5);
        assert_eq!(span.uri, "https://example.com");
        // the terminator restores plain cells: nothing else is linked
        assert!(rows[0].links.iter().all(|s| s.start + s.len <= 5));
    }

    #[test]
    fn two_adjacent_links_do_not_merge() {
        let mut term = test_term(20, 3);
        feed(
            &mut term,
            b"\x1b]8;;https://a\x07ab\x1b]8;;\x07\x1b]8;;https://b\x07cd\x1b]8;;\x07",
        );
        let rows = filled(&Theme::builtin(), &term);
        let uris: Vec<&str> = rows[0].links.iter().map(|s| s.uri.as_str()).collect();
        assert_eq!(uris, ["https://a", "https://b"]);
        assert_eq!(rows[0].links[0].len, 2);
        assert_eq!(rows[0].links[1].start, 2);
    }

    #[test]
    fn styled_underlines_decode_to_their_kinds() {
        let theme = Theme::builtin();
        // 4:2 double, 4:3 curly, 4:4 dotted, 4:5 dashed, then reset
        let mut term = test_term(10, 3);
        feed(
            &mut term,
            b"\x1b[4:2md\x1b[4:3mc\x1b[4:4mo\x1b[4:5ma\x1b[0mx",
        );
        let rows = filled(&theme, &term);
        assert_eq!(rows[0].cells[0].underline, Underline::Double);
        assert_eq!(rows[0].cells[1].underline, Underline::Curly);
        assert_eq!(rows[0].cells[2].underline, Underline::Dotted);
        assert_eq!(rows[0].cells[3].underline, Underline::Dashed);
        assert_eq!(rows[0].cells[4].underline, Underline::None);
    }

    #[test]
    fn an_underline_color_rides_the_cell() {
        let theme = Theme::builtin();
        let mut term = test_term(10, 3);
        // SGR 58:2 truecolor red underlined, then 59 resets the color
        feed(&mut term, b"\x1b[58:2::255:0:0;4mu\x1b[59mv");
        let rows = filled(&theme, &term);
        assert_eq!(rows[0].cells[0].underline_color, Some(Rgb8(255, 0, 0)));
        assert_eq!(rows[0].cells[0].underline, Underline::Straight);
        // after 59, the underline color is back to the fg (None)
        assert_eq!(rows[0].cells[1].underline_color, None);
    }

    #[test]
    fn history_scrolls_and_display_offset_moves() {
        let mut term = test_term(10, 3);
        for _ in 0..10 {
            feed(&mut term, b"line\r\n");
        }
        // viewport shows the last 3 lines; the earlier ones live in history
        assert_eq!(term.grid().display_offset(), 0);
        term.scroll_display(Scroll::Delta(10));
        assert!(term.grid().display_offset() > 0);
    }

    #[test]
    fn decscusr_rides_the_snapshot() {
        let mut term = test_term(10, 3);
        feed(&mut term, b"\x1b[?25h"); // DECTCEM: the cursor shows
        feed(&mut term, b"\x1b[2 q"); // DECSCUSR 2: steady block
        let spot = cursor_spot(&term, &term.renderable_content()).unwrap();
        assert_eq!(spot.shape, CursorShape::Block);
        assert!(!spot.blinking);
        // the block's restyle bakes into the cell only when lit
        assert!(bakes_block(spot.shape, true));
        assert!(!bakes_block(spot.shape, false));
    }

    #[test]
    fn decscusr_underline_beam_and_blink() {
        let mut term = test_term(10, 3);
        feed(&mut term, b"\x1b[?25h");
        feed(&mut term, b"\x1b[4 q"); // steady underline
        let spot = cursor_spot(&term, &term.renderable_content()).unwrap();
        assert_eq!(spot.shape, CursorShape::Underline);
        assert!(!spot.blinking);
        // overlay shapes leave the cell's own colors alone
        assert!(!bakes_block(spot.shape, true));

        feed(&mut term, b"\x1b[5 q"); // blinking beam
        let spot = cursor_spot(&term, &term.renderable_content()).unwrap();
        assert_eq!(spot.shape, CursorShape::Beam);
        assert!(spot.blinking);

        // DECSCUSR 0 resets to the term's default style
        feed(&mut term, b"\x1b[0 q");
        assert_eq!(
            cursor_spot(&term, &term.renderable_content())
                .unwrap()
                .shape,
            CursorShape::Block
        );
    }

    #[test]
    fn decscusr_hidden_cursor_has_no_spot() {
        let mut term = test_term(10, 3);
        feed(&mut term, b"\x1b[?25h");
        feed(&mut term, b"\x1b[2 q"); // steady block
        assert!(cursor_spot(&term, &term.renderable_content()).is_some());
        feed(&mut term, b"\x1b[?25l"); // DECTCEM: hide the cursor
        assert!(cursor_spot(&term, &term.renderable_content()).is_none());
    }

    #[test]
    fn row_walk_can_target_a_single_row() {
        let mut term = test_term(10, 3);
        feed(&mut term, b"\x1b[2;1Hrow one");
        let theme = crate::theme::Theme::builtin();

        // only the targeted viewport row decodes; the others stay empty
        let content = term.renderable_content();
        let mut rows: Vec<Row> = (0..3).map(|_| Row::default()).collect();
        let mut mask = vec![false; 3];
        mask[1] = true;
        fill_rows(&theme, content, &mut rows, Some(&mask));
        assert!(rows[0].cells.is_empty());
        assert!(rows[1].cells.iter().any(|c| c.c == 'r'));
        assert!(rows[2].cells.is_empty());

        // the unfiltered walk (snapshot's path) fills every row
        let content = term.renderable_content();
        let mut rows: Vec<Row> = (0..3).map(|_| Row::default()).collect();
        fill_rows(&theme, content, &mut rows, None);
        assert!(!rows[0].cells.iter().any(|c| c.c == 'r'));
        assert!(rows[1].cells.iter().any(|c| c.c == 'r'));

        // a row past the screen is None territory for row_cells' caller:
        // the walk never indexes it
        let content = term.renderable_content();
        let mut rows: Vec<Row> = (0..3).map(|_| Row::default()).collect();
        fill_rows(&theme, content, &mut rows, Some(&[false; 3]));
        assert!(rows.iter().all(|row| row.cells.is_empty()));
    }

    #[test]
    fn scrollback_size_rides_the_term_config() {
        // the default grid keeps 10,000 history lines; a config can keep
        // fewer (or none), and the cap is honored exactly
        let (tx, _rx) = futures::channel::mpsc::unbounded::<UiEvent>();
        let mut term = Term::new(
            alacritty_terminal::term::Config {
                scrolling_history: 5,
                ..Default::default()
            },
            &GridDims {
                columns: 10,
                screen_lines: 3,
            },
            UiProxy { tx },
        );
        for _ in 0..50 {
            feed(&mut term, b"line\r\n");
        }
        assert_eq!(term.grid().history_size(), 5);
    }

    #[test]
    fn search_reaches_the_configured_scrollback() {
        // a needle 30 lines above the live screen, on a 3-line viewport:
        // finding it means the history the config asked for is really
        // there and the scan spans it
        let (tx, _rx) = futures::channel::mpsc::unbounded::<UiEvent>();
        let mut term = Term::new(
            alacritty_terminal::term::Config {
                scrolling_history: 100,
                ..Default::default()
            },
            &GridDims {
                columns: 20,
                screen_lines: 3,
            },
            UiProxy { tx },
        );
        feed(&mut term, b"needle\r\n");
        for _ in 0..30 {
            feed(&mut term, b"pad pad pad\r\n");
        }
        let matches = search_term(&term, "needle", false);
        assert_eq!(matches.len(), 1);
        // buffer coordinates: the live screen is rows 0..3, history is
        // negative, and the needle scrolled off 30 lines ago
        assert!(matches[0].from.line < 0);
    }

    #[test]
    fn mode_flags_cross_the_seam() {
        let mut term = test_term(10, 3);
        assert!(!term.mode().contains(TermMode::ALT_SCREEN));
        feed(&mut term, b"\x1b[?1049h");
        assert!(term.mode().contains(TermMode::ALT_SCREEN));
        feed(&mut term, b"\x1b[?1h");
        assert!(term.mode().contains(TermMode::APP_CURSOR));
        feed(&mut term, b"\x1b[?2004h");
        assert!(term.mode().contains(TermMode::BRACKETED_PASTE));
    }

    #[test]
    fn mouse_modes_cross_the_seam() {
        let mut term = test_term(10, 3);
        assert_eq!(tracking_of(term.mode()), MouseTracking::Off);
        feed(&mut term, b"\x1b[?1000h");
        assert_eq!(tracking_of(term.mode()), MouseTracking::Click);
        feed(&mut term, b"\x1b[?1002h");
        assert_eq!(tracking_of(term.mode()), MouseTracking::Drag);
        feed(&mut term, b"\x1b[?1003h");
        assert_eq!(tracking_of(term.mode()), MouseTracking::Motion);
        // SGR encoding rides 1006
        feed(&mut term, b"\x1b[?1006h");
        assert!(term.mode().contains(TermMode::SGR_MOUSE));
        // and every reset returns the pointer to the terminal
        feed(&mut term, b"\x1b[?1003l\x1b[?1006l");
        assert_eq!(tracking_of(term.mode()), MouseTracking::Off);
        assert!(!term.mode().contains(TermMode::SGR_MOUSE));
    }

    #[test]
    fn sgr_mouse_encoding_is_one_based_and_marked_releases() {
        assert_eq!(
            encode_mouse(true, MOUSE_LEFT, 0, 0, false),
            b"\x1b[<0;1;1M".to_vec()
        );
        assert_eq!(
            encode_mouse(true, MOUSE_RIGHT, 3, 7, false),
            b"\x1b[<2;4;8M".to_vec()
        );
        assert_eq!(
            encode_mouse(true, MOUSE_LEFT, 3, 7, true),
            b"\x1b[<0;4;8m".to_vec()
        );
        // the wheel is press-only and keeps its high button numbers
        assert_eq!(
            encode_mouse(true, MOUSE_WHEEL_UP, 9, 2, false),
            b"\x1b[<64;10;3M".to_vec()
        );
        assert_eq!(
            encode_mouse(true, MOUSE_WHEEL_DOWN, 9, 2, false),
            b"\x1b[<65;10;3M".to_vec()
        );
    }

    #[test]
    fn x10_mouse_encoding_caps_and_marks_releases() {
        // X10 packs each field into one byte, offset by 32
        assert_eq!(
            encode_mouse(false, MOUSE_LEFT, 0, 0, false),
            vec![0x1b, b'[', b'M', 32, 33, 33]
        );
        // a release reports "no button" (3)
        assert_eq!(
            encode_mouse(false, MOUSE_LEFT, 5, 5, true),
            vec![0x1b, b'[', b'M', 35, 38, 38]
        );
        // positions cap at 223 so the bytes stay printable
        assert_eq!(
            encode_mouse(false, MOUSE_RIGHT, 500, 900, false),
            vec![0x1b, b'[', b'M', 34, 223 + 32, 223 + 32]
        );
    }

    #[test]
    fn truecolor_and_indexed_cells_resolve() {
        let mut term = test_term(10, 3);
        feed(&mut term, b"\x1b[38;5;196mX\x1b[0m");
        let content = term.renderable_content();
        for indexed in content.display_iter {
            if indexed.cell.c == 'X' {
                let theme = crate::theme::Theme::builtin();
                let fg = palette::resolve(indexed.cell.fg, content.colors, &theme);
                assert_eq!(fg, palette::Rgb8(255, 0, 0));
                return;
            }
        }
        panic!("no X cell found");
    }

    #[test]
    fn snapshot_marks_wide_chars_and_spacers() {
        let mut term = test_term(10, 3);
        // a wide CJK char followed by a normal one
        feed(&mut term, "漢x".as_bytes());
        let content = term.renderable_content();
        let mut row0: Vec<(char, bool)> = Vec::new();
        for indexed in content.display_iter {
            if indexed.point.line.0 == 0 {
                row0.push((
                    indexed.cell.c,
                    indexed.cell.flags.contains(Flags::WIDE_CHAR_SPACER),
                ));
            }
        }
        // wide char first, spacer second, then the x
        assert!(!row0[0].1);
        assert!(row0[1].1);
        assert!(!row0[2].1);
    }

    /// Mirror of the engine's gesture: anchor, drag, park on the term.
    fn drag_select(term: &mut Term<UiProxy>, from: (i32, usize), to: (i32, usize)) {
        let mut selection = Selection::new(
            SelectionType::Simple,
            Point::new(Line(from.0), Column(from.1)),
            Side::Left,
        );
        selection.update(Point::new(Line(to.0), Column(to.1)), Side::Right);
        term.selection = Some(selection);
    }

    #[test]
    fn selection_text_crosses_lines() {
        let mut term = test_term(10, 3);
        feed(&mut term, b"alpha\r\nbeta\r\ngamma");
        // right edge of column 2 includes that column: "bet"
        drag_select(&mut term, (0, 0), (1, 2));
        assert_eq!(term.selection_to_string().as_deref(), Some("alpha\nbet"));
    }

    #[test]
    fn selection_text_reaches_into_history() {
        let mut term = test_term(10, 3);
        for _ in 0..10 {
            feed(&mut term, b"line\r\n");
        }
        term.scroll_display(Scroll::Delta(10));
        // buffer line -2 is two lines above the live screen top
        drag_select(&mut term, (-2, 0), (-1, 4));
        assert_eq!(term.selection_to_string().as_deref(), Some("line\nline"));
    }

    #[test]
    fn selection_spans_fill_middle_rows() {
        let range = SelectionRange::new(
            Point::new(Line(0), Column(2)),
            Point::new(Line(2), Column(5)),
            false,
        );
        let spans = selection_spans(&range, SelectMode::Char, 0, 3, 10);
        assert_eq!(
            spans,
            vec![
                SelectSpan {
                    row: 0,
                    start: 2,
                    len: 8
                },
                SelectSpan {
                    row: 1,
                    start: 0,
                    len: 10
                },
                SelectSpan {
                    row: 2,
                    start: 0,
                    len: 6
                },
            ]
        );
    }

    #[test]
    fn selection_spans_track_display_offset() {
        let range = SelectionRange::new(
            Point::new(Line(0), Column(2)),
            Point::new(Line(2), Column(5)),
            false,
        );
        // scrolled back one line: buffer line 0 sits at viewport row 1, and
        // the range's last line (buffer line 2) is off the viewport, so its
        // row renders as a middle row at full width
        let spans = selection_spans(&range, SelectMode::Char, 1, 3, 10);
        assert_eq!(
            spans,
            vec![
                SelectSpan {
                    row: 1,
                    start: 2,
                    len: 8
                },
                SelectSpan {
                    row: 2,
                    start: 0,
                    len: 10
                },
            ]
        );
    }

    #[test]
    fn line_selection_fills_whole_rows() {
        let range = SelectionRange::new(
            Point::new(Line(0), Column(4)),
            Point::new(Line(1), Column(7)),
            false,
        );
        let spans = selection_spans(&range, SelectMode::Line, 0, 3, 10);
        assert_eq!(
            spans,
            vec![
                SelectSpan {
                    row: 0,
                    start: 0,
                    len: 10
                },
                SelectSpan {
                    row: 1,
                    start: 0,
                    len: 10
                },
            ]
        );
    }

    #[test]
    fn single_cell_selection_is_one_span() {
        let range = SelectionRange::new(
            Point::new(Line(0), Column(2)),
            Point::new(Line(0), Column(2)),
            false,
        );
        let spans = selection_spans(&range, SelectMode::Char, 0, 2, 10);
        assert_eq!(
            spans,
            vec![SelectSpan {
                row: 0,
                start: 2,
                len: 1
            }]
        );
    }

    #[test]
    fn escape_regex_makes_metacharacters_literal() {
        assert_eq!(
            escape_regex("a.b*c?d[e]f(g)h|i^j$k\\l{m}"),
            "a\\.b\\*c\\?d\\[e\\]f\\(g\\)h\\|i\\^j\\$k\\\\l\\{m\\}"
        );
        assert_eq!(escape_regex("plain text"), "plain text");
        assert_eq!(escape_regex(""), "");
    }

    #[test]
    fn search_finds_matches_across_history_oldest_first() {
        let mut term = test_term(10, 3);
        for _ in 0..6 {
            feed(&mut term, b"find me\r\n");
        }
        feed(&mut term, b"nothing");
        let hits = search_term(&term, "find", false);
        assert_eq!(hits.len(), 6);
        // oldest history first, and never out of buffer order
        for pair in hits.windows(2) {
            assert!(
                (pair[0].from.line, pair[0].from.column) < (pair[1].from.line, pair[1].from.column)
            );
        }
        // "find" occupies columns 0..=3 of its row
        assert!(hits.iter().all(|m| m.from.column == 0 && m.to.column == 3));
    }

    #[test]
    fn search_is_literal_text() {
        let mut term = test_term(10, 3);
        feed(&mut term, b"a.b c*x");
        // metacharacters in the query match themselves, not patterns
        assert_eq!(search_term(&term, "a.b", false).len(), 1);
        assert_eq!(search_term(&term, "aXb", false).len(), 0);
        assert_eq!(search_term(&term, "c*x", false).len(), 1);
        assert_eq!(search_term(&term, "cXx", false).len(), 0);
        assert!(search_term(&term, "", false).is_empty());
    }

    #[test]
    fn search_is_smart_case() {
        let mut term = test_term(10, 3);
        feed(&mut term, b"Kuma KUMA kuma");
        // a lowercase query ignores case, an uppercase one demands it:
        // the DFA builder's own rule, kitty's too
        assert_eq!(search_term(&term, "kuma", false).len(), 3);
        assert_eq!(search_term(&term, "Kuma", false).len(), 1);
    }

    #[test]
    fn regex_mode_takes_the_query_as_typed() {
        let mut term = test_term(10, 3);
        feed(&mut term, b"a.b cxx axb c*x");
        // literal mode: the dot matches a dot
        assert_eq!(search_term(&term, "a.b", false).len(), 1);
        // regex mode: the dot matches any character
        assert_eq!(search_term(&term, "a.b", true).len(), 2);
        // alternation and classes work
        assert_eq!(search_term(&term, "c[xy]+x", true).len(), 1);
        assert_eq!(search_term(&term, "cxx|c\\*x", true).len(), 2);
    }

    #[test]
    fn regex_mode_keeps_smart_case_and_rejects_bad_patterns() {
        let mut term = test_term(10, 3);
        feed(&mut term, b"Kuma kuma");
        assert_eq!(search_term(&term, "k.ma", true).len(), 2);
        assert_eq!(search_term(&term, "K.ma", true).len(), 1);
        // an unbalanced pattern builds no DFA: no matches, no panic
        assert!(search_term(&term, "(unclosed", true).is_empty());
        // an empty match pattern also builds, but the scan's dedup keeps
        // the walk finite; it just finds nothing useful to report
        assert!(search_term(&term, "x*", true).is_empty());
    }

    #[test]
    fn search_matches_wrap_across_rows() {
        let mut term = test_term(10, 3);
        // 12 characters on a 10-column grid wrap onto the next row
        feed(&mut term, b"abcdefghijkl");
        let hits = search_term(&term, "hijk", false);
        assert_eq!(hits.len(), 1);
        // h, i, j fill row 0's last three columns; k opens row 1
        assert_eq!(hits[0].from, GridPoint { line: 0, column: 7 });
        assert_eq!(hits[0].to, GridPoint { line: 1, column: 0 });
    }

    #[test]
    fn scroll_display_to_clamps_and_sets() {
        let mut term = test_term(10, 3);
        for _ in 0..10 {
            feed(&mut term, b"line\r\n");
        }
        let max = term.grid().history_size();
        assert!(max >= 8);
        scroll_display_to(&mut term, usize::MAX);
        assert_eq!(term.grid().display_offset(), max);
        scroll_display_to(&mut term, 2);
        assert_eq!(term.grid().display_offset(), 2);
    }
    /// Waits for the tab's Exit, polling so a broken pump fails the
    /// test instead of hanging it.
    fn exits_within(
        rx: &mut futures::channel::mpsc::UnboundedReceiver<UiEvent>,
        limit: std::time::Duration,
    ) -> bool {
        let deadline = std::time::Instant::now() + limit;
        while std::time::Instant::now() < deadline {
            match rx.try_recv() {
                Ok(UiEvent::Exit) => return true,
                Ok(_) => {}
                Err(_) => std::thread::sleep(std::time::Duration::from_millis(20)),
            }
        }
        false
    }

    fn sh(script: &str) -> Option<Vec<String>> {
        Some(vec!["/bin/sh".into(), "-c".into(), script.into()])
    }

    const SMALL: WindowSize = WindowSize {
        num_cols: 20,
        num_lines: 5,
        cell_width: 10,
        cell_height: 20,
    };

    #[test]
    fn the_tab_closes_when_its_shell_exits_though_a_child_keeps_the_terminal() {
        if std::env::var("KUMA_TERM_SKIP_PTY_TEST").is_ok() {
            return;
        }
        let _env = crate::PTY_ENV_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (tx, mut rx) = futures::channel::mpsc::unbounded::<UiEvent>();
        // the background sleep keeps the terminal open after sh exits,
        // like `firefox & disown; exit`. sh -c has no job control, so
        // the sleep shares sh's group, which the kernel sends SIGHUP
        // when sh exits; ignoring it stands in for the separate group
        // an interactive shell gives a job
        let engine = Engine::new(
            SMALL,
            crate::theme::Theme::builtin(),
            tx,
            sh("trap '' HUP; sleep 5 & exit 0"),
            None,
        )
        .expect("engine with a live pty");
        assert!(
            exits_within(&mut rx, std::time::Duration::from_secs(3)),
            "the tab stayed open after its shell exited"
        );
        drop(engine);
    }

    #[test]
    fn a_closed_tab_hangs_up_its_terminal() {
        if std::env::var("KUMA_TERM_SKIP_PTY_TEST").is_ok() {
            return;
        }
        let _env = crate::PTY_ENV_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let dir = std::env::temp_dir().join(format!("kuma-term-hangup-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let ready = dir.join("ready");
        let gone = dir.join("gone");
        // ignoring SIGHUP, the only way out is the terminal ending: cat
        // reads until the last copy of the master closes
        let script = format!(
            "trap '' HUP; touch '{}'; cat >/dev/null; touch '{}'",
            ready.display(),
            gone.display()
        );
        let (tx, _rx) = futures::channel::mpsc::unbounded::<UiEvent>();
        let engine = Engine::new(SMALL, crate::theme::Theme::builtin(), tx, sh(&script), None)
            .expect("engine with a live pty");
        let waited = |path: &std::path::Path| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while std::time::Instant::now() < deadline {
                if path.exists() {
                    return true;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            false
        };
        assert!(waited(&ready), "the shell never started");
        drop(engine);
        assert!(waited(&gone), "closing the tab left its terminal open");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A real PTY end to end: a child writes bytes, the pump parses them
    /// into the grid, the UI channel carries Wakeup/Exit, and a resize
    /// lands on the live pty. Skipped when the sandbox has no /bin/sh
    /// (the container has it).
    #[test]
    fn pump_moves_pty_bytes_through_a_live_engine() {
        if std::env::var("KUMA_TERM_SKIP_PTY_TEST").is_ok() {
            return;
        }
        let window_size = WindowSize {
            num_cols: 20,
            num_lines: 5,
            cell_width: 10,
            cell_height: 20,
        };
        // the child prints visible text then exits: exercises the pump,
        // the parser, and the EIO exit path in one go. Env mutation is
        // safe here: the PTY_ENV_LOCK keeps the other engine-spawning
        // test from reading a clobbered fixture.
        let _env = crate::PTY_ENV_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        unsafe { std::env::set_var("KUMA_TERM_COMMAND", "echo kuma") };
        let (tx, mut rx) = futures::channel::mpsc::unbounded::<UiEvent>();
        let mut engine = Engine::new(window_size, crate::theme::Theme::builtin(), tx, None, None)
            .expect("engine with a live pty");

        // pump the event channel until the child exits, with a wall clock
        // bound so a broken pump fails instead of hanging the suite
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let mut saw_text = false;
        let mut saw_exit = false;
        while std::time::Instant::now() < deadline && !saw_exit {
            let event = futures::executor::block_on(rx.next());
            match event {
                Some(UiEvent::Wakeup) => {
                    if engine.snapshot(true).rows.iter().any(|r| {
                        r.cells.iter().any(|c| c.c == 'k')
                            && r.cells.iter().any(|c| c.c == 'a')
                            && r.cells.iter().any(|c| c.c == 'm')
                            && r.cells.iter().any(|c| c.c == 'u')
                    }) {
                        saw_text = true;
                    }
                }
                Some(UiEvent::Exit) => saw_exit = true,
                Some(_) => {}
                None => break,
            }
        }
        unsafe { std::env::remove_var("KUMA_TERM_COMMAND") };

        assert!(saw_text, "grid never received the visible text");
        assert!(saw_exit, "pump never reported the child exit");
        engine.resize(19, 4);
    }

    #[test]
    fn engine_command_beats_the_env_hook() {
        if std::env::var("KUMA_TERM_SKIP_PTY_TEST").is_ok() {
            return;
        }
        let window_size = WindowSize {
            num_cols: 20,
            num_lines: 5,
            cell_width: 10,
            cell_height: 20,
        };
        // `-e` is a stateless argv contract: even with the env hook
        // set (as a kuma-launch'd kuma-term inside a kuma-launch'd
        // kuma-term would see), the explicit command runs and the
        // hook's script does not
        let _env = crate::PTY_ENV_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        unsafe { std::env::set_var("KUMA_TERM_COMMAND", "echo envhook-mistake") };
        let (tx, mut rx) = futures::channel::mpsc::unbounded::<UiEvent>();
        let mut engine = Engine::new(
            window_size,
            crate::theme::Theme::builtin(),
            tx,
            Some(vec!["echo".to_string(), "direct-wins".to_string()]),
            None,
        )
        .expect("engine with a live pty");

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let mut saw_direct = false;
        let mut saw_hook = false;
        let mut saw_exit = false;
        while std::time::Instant::now() < deadline && !saw_exit {
            let event = futures::executor::block_on(rx.next());
            match event {
                Some(UiEvent::Wakeup) => {
                    for row in engine.snapshot(true).rows {
                        let line: String = row.cells.iter().map(|c| c.c).collect();
                        saw_direct |= line.contains("direct-wins");
                        saw_hook |= line.contains("envhook");
                    }
                }
                Some(UiEvent::Exit) => saw_exit = true,
                Some(_) => {}
                None => break,
            }
        }
        unsafe { std::env::remove_var("KUMA_TERM_COMMAND") };

        assert!(saw_direct, "the -e command never reached the grid");
        assert!(!saw_hook, "the env hook leaked past an explicit -e");
        assert!(saw_exit, "pump never reported the child exit");
        engine.resize(19, 4);
    }

    /// A Term with the engine's keyboard setting, fed directly.
    fn kitty_term() -> (
        Term<UiProxy>,
        futures::channel::mpsc::UnboundedReceiver<UiEvent>,
    ) {
        let (tx, rx) = futures::channel::mpsc::unbounded::<UiEvent>();
        let size = WindowSize {
            num_cols: 20,
            num_lines: 5,
            cell_width: 10,
            cell_height: 20,
        };
        let term = Term::new(
            alacritty_terminal::term::Config {
                kitty_keyboard: true,
                ..Default::default()
            },
            &GridDims::from_window_size(size),
            UiProxy { tx },
        );
        (term, rx)
    }

    #[test]
    fn a_reset_ends_a_keyboard_mode_left_behind() {
        let (mut term, _rx) = kitty_term();
        let mut parser = Processor::<alacritty_terminal::vte::ansi::StdSyncHandler>::new();
        // a program that crashed after pushing a mode
        parser.advance(&mut term, b"\x1b[>1u");
        assert_eq!(crate::kitty::flags(*term.mode()), 1);
        // `reset` (or `tput reset`) sends RIS
        parser.advance(&mut term, b"\x1bc");
        assert_eq!(
            crate::kitty::flags(*term.mode()),
            0,
            "Ctrl+C would stay encoded"
        );
    }

    #[test]
    fn the_alternate_screen_keeps_its_own_keyboard_mode() {
        let (mut term, _rx) = kitty_term();
        let mut parser = Processor::<alacritty_terminal::vte::ansi::StdSyncHandler>::new();
        parser.advance(&mut term, b"\x1b[?1049h\x1b[>1u");
        assert_eq!(crate::kitty::flags(*term.mode()), 1);
        // the full-screen program leaves without popping
        parser.advance(&mut term, b"\x1b[?1049l");
        assert_eq!(
            crate::kitty::flags(*term.mode()),
            0,
            "the main screen took its mode"
        );
    }

    #[test]
    fn the_keyboard_query_is_answered_through_the_writer() {
        let (mut term, mut rx) = kitty_term();
        let mut parser = Processor::<alacritty_terminal::vte::ansi::StdSyncHandler>::new();
        parser.advance(&mut term, b"\x1b[>1u\x1b[?u");
        let mut replies = Vec::new();
        while let Ok(event) = rx.try_recv() {
            if let UiEvent::PtyWrite(bytes) = event {
                replies.push(bytes);
            }
        }
        assert_eq!(replies, vec![b"\x1b[?1u".to_vec()]);
    }

    #[test]
    fn an_osc_is_cut_at_the_cap_and_still_ends() {
        let mut cap = OscCap::default();
        let short = b"\x1b]0;title\x07after";
        assert!(matches!(cap.filter(short), std::borrow::Cow::Borrowed(_)));
        let mut long = b"\x1b]52;c;".to_vec();
        long.extend(std::iter::repeat_n(b'A', VTE_OSC_CAP + 5000));
        long.extend(b"\x1b\\after");
        // fed in pieces, as the pump reads them
        let mut out = Vec::new();
        for piece in long.chunks(8192) {
            out.extend_from_slice(&cap.filter(piece));
        }
        assert_eq!(
            out.len(),
            2 + VTE_OSC_CAP + 2 + 5,
            "the OSC wasn't cut to the cap"
        );
        assert!(
            out.ends_with(b"\x1b\\after"),
            "the terminator and what follows survive"
        );
    }

    #[test]
    fn pump_applies_kitty_modes_from_the_stream() {
        if std::env::var("KUMA_TERM_SKIP_PTY_TEST").is_ok() {
            return;
        }
        let window_size = WindowSize {
            num_cols: 20,
            num_lines: 5,
            cell_width: 10,
            cell_height: 20,
        };
        // the lock keeps the other engine tests from spawning beside
        // this one (live PTYs race the same shell startup)
        let _env = crate::PTY_ENV_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        use std::time::Duration;
        // the command rides the -e argument, not the env hook (see the
        // damage test's note): the child pushes one keyboard mode, so
        // the tap must lift the shared flags off the output stream
        let (tx, _rx) = futures::channel::mpsc::unbounded::<UiEvent>();
        let engine = Engine::new(
            window_size,
            crate::theme::Theme::builtin(),
            tx,
            Some(vec![
                "sh".to_string(),
                "-c".to_string(),
                "printf '\\033[>1u'; sleep 30".to_string(),
            ]),
            None,
        )
        .expect("engine");
        let mut applied = false;
        for _ in 0..100 {
            if engine.kitty_flags() == 1 {
                applied = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(
            applied,
            "the program's keyboard push never reached the flags"
        );
    }

    #[test]
    fn snapshot_reuses_unchanged_lines_and_decodes_the_rest() {
        if std::env::var("KUMA_TERM_SKIP_PTY_TEST").is_ok() {
            return;
        }
        let window_size = WindowSize {
            num_cols: 20,
            num_lines: 5,
            cell_width: 10,
            cell_height: 20,
        };
        // the lock keeps the other engine tests from spawning beside
        // this one (three live PTYs race the same shell startup)
        let _env = crate::PTY_ENV_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        // the command rides the -e argument, not the env hook: the env
        // var is process-global and would redirect the other engine
        // tests' shells running beside this one
        let (tx, mut rx) = futures::channel::mpsc::unbounded::<UiEvent>();
        let mut engine = Engine::new(
            window_size,
            crate::theme::Theme::builtin(),
            tx,
            Some(vec![
                "sh".to_string(),
                "-c".to_string(),
                "echo one; sleep 30".to_string(),
            ]),
            None,
        )
        .expect("engine");

        // wait for the shell's echo to land on the grid
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while std::time::Instant::now() < deadline {
            match futures::executor::block_on(rx.next()) {
                Some(UiEvent::Wakeup) => {
                    if engine.snapshot(true).rows.iter().any(|r| {
                        r.cells
                            .iter()
                            .map(|c| c.c)
                            .collect::<String>()
                            .contains("one")
                    }) {
                        break;
                    }
                }
                Some(_) => {}
                None => break,
            }
        }

        // two snapshots over a still grid: every line hands back the
        // Arc it handed out before, nothing decodes twice
        let first = engine.snapshot(true);
        let second = engine.snapshot(true);
        assert!(
            first
                .rows
                .iter()
                .zip(&second.rows)
                .all(|(a, b)| Arc::ptr_eq(a, b)),
            "a still grid must reuse every line"
        );

        // type at the shell: the grid moves, most of it does not
        engine.input(b"echo two\r".to_vec());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let third = loop {
            if std::time::Instant::now() >= deadline {
                panic!("the echo never reached the grid");
            }
            match futures::executor::block_on(rx.next()) {
                Some(UiEvent::Wakeup) => {
                    let snap = engine.snapshot(true);
                    if snap.rows.iter().any(|r| {
                        r.cells
                            .iter()
                            .map(|c| c.c)
                            .collect::<String>()
                            .contains("two")
                    }) {
                        break snap;
                    }
                }
                Some(_) => {}
                None => panic!("the pump died mid-test"),
            }
        };
        let reused = third
            .rows
            .iter()
            .zip(&second.rows)
            .filter(|(a, b)| Arc::ptr_eq(a, b))
            .count();
        assert!(
            reused < third.rows.len(),
            "a moved grid must re-decode at least one line"
        );
        assert!(
            reused > 0,
            "a few-lines move must not re-decode the whole screen"
        );

        // a theme change decodes everything again: the cache's hashes
        // spoke for the old palette
        engine.set_theme(crate::theme::Theme::builtin());
        let fourth = engine.snapshot(true);
        assert!(
            !fourth
                .rows
                .iter()
                .zip(&third.rows)
                .any(|(a, b)| Arc::ptr_eq(a, b)),
            "a theme change must re-decode the screen"
        );

        // a resize resets the cache too, and the frame follows the grid
        engine.resize(19, 4);
        let fifth = engine.snapshot(true);
        assert_eq!(fifth.rows.len(), 4);
    }

    /// The prompt mark's depth is the cursor at the sequence's
    /// terminator, not the cursor after the chunk: the shell prints
    /// the prompt (and maybe scrolls the screen) after announcing it,
    /// and a mark read after the fact would point a line or more low.
    #[test]
    fn prompt_marks_read_the_cursor_at_the_boundary() {
        let (tx, mut rx) = futures::channel::mpsc::unbounded::<UiEvent>();
        let proxy = UiProxy { tx: tx.clone() };
        let mut term = Term::new(
            alacritty_terminal::term::Config::default(),
            &GridDims {
                columns: 10,
                screen_lines: 3,
            },
            proxy.clone(),
        );
        // push history so the mark's chunk scrolls the screen behind it
        feed(&mut term, b"one\r\ntwo\r\nthree\r\nfour\r\nfive\r\n");

        // the marker mid-chunk, prompt text and a scroll after it
        let bytes: &[u8] = b"\x1b]133;A\x07prompt> more\r\n";
        let mut parser = Processor::<alacritty_terminal::vte::ansi::StdSyncHandler>::new();
        let mut osc = OscTap::default();
        let events = osc.feed(bytes);
        assert_eq!(events.len(), 1);
        let mut ate = 0;
        for (at, event) in events {
            parser.advance(&mut term, &bytes[ate..at]);
            ate = at;
            handle_osc(&mut term, &proxy, event);
        }
        parser.advance(&mut term, &bytes[ate..]);

        // the reference: another term with the same content advanced
        // exactly to the boundary
        let (ref_tx, _ref_rx) = futures::channel::mpsc::unbounded::<UiEvent>();
        let mut boundary = Term::new(
            alacritty_terminal::term::Config::default(),
            &GridDims {
                columns: 10,
                screen_lines: 3,
            },
            UiProxy { tx: ref_tx },
        );
        feed(&mut boundary, b"one\r\ntwo\r\nthree\r\nfour\r\nfive\r\n");
        feed(&mut boundary, &bytes[..ate]);
        let expected =
            boundary.grid().history_size() as i64 + boundary.grid().cursor.point.line.0 as i64;
        assert!(expected >= 0);

        match futures::executor::block_on(rx.next()) {
            Some(UiEvent::PromptMark(depth)) => assert_eq!(depth, expected),
            Some(_) => panic!("expected the prompt mark, got another event first"),
            None => panic!("the channel died before the prompt mark"),
        }
        // the boundary really mattered: the chunk's tail moved the cursor
        let naive = term.grid().history_size() as i64 + term.grid().cursor.point.line.0 as i64;
        assert!(
            naive > expected,
            "the test must scroll behind the marker, or it proves nothing"
        );
    }

    /// The engine seeds its child's working directory (the tab spawn's
    /// inherited cwd rides the tty options), and a directory that does
    /// not exist refuses the spawn rather than starting somewhere else.
    #[test]
    fn engine_seeds_the_child_cwd() {
        if std::env::var("KUMA_TERM_SKIP_PTY_TEST").is_ok() {
            return;
        }
        let _env = crate::PTY_ENV_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let window_size = WindowSize {
            num_cols: 20,
            num_lines: 5,
            cell_width: 10,
            cell_height: 20,
        };
        // alacritty's tty::new does not check the directory: a missing
        // one would start the child in the process's cwd. The view
        // validates before handing a path over (spawn_tab), which is
        // the contract this test exercises on the happy path only.
        let (tx, mut rx) = futures::channel::mpsc::unbounded::<UiEvent>();
        let mut engine = Engine::new(
            window_size,
            crate::theme::Theme::builtin(),
            tx,
            Some(vec![
                "sh".to_string(),
                "-c".to_string(),
                "pwd; sleep 30".to_string(),
            ]),
            Some("/tmp".into()),
        )
        .expect("engine with a live pty");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while std::time::Instant::now() < deadline {
            match futures::executor::block_on(rx.next()) {
                Some(UiEvent::Wakeup) => {
                    let saw_tmp = engine.snapshot(true).rows.iter().any(|row| {
                        row.cells
                            .iter()
                            .map(|c| c.c)
                            .collect::<String>()
                            .contains("/tmp")
                    });
                    if saw_tmp {
                        return;
                    }
                }
                Some(_) => {}
                None => panic!("the pump died mid-test"),
            }
        }
        panic!("pwd never reported /tmp on the grid");
    }
}
