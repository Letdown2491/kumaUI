//! Koguma's file browser: its state (tabs, the listing, selection and
//! the open dialogs), loading folders, tabs and history, and opening
//! files. Each other area lives in its own module below.

pub(crate) use kuma_platform::format::human_bytes as human_size;
use std::collections::{HashMap, HashSet, VecDeque};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::mpsc;
use std::time::{Duration, Instant};
use std::{env, fs, io};

// the desktop Exec tokenizer, the platform's one home
use kuma_platform::desktop::exec_argv;

use std::io::{BufRead as _, Read as _, Write as _};

use gpui::{
    AnyElement, App, AppContext, Bounds, ClickEvent, ClipboardItem, Context, Div, DragMoveEvent,
    ExternalDragPayload, ExternalPaths, FileDragPaths, FocusHandle, Focusable, Font, FontStyle,
    FontWeight, HighlightStyle, ImageSource, KeyDownEvent, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, ObjectFit, Pixels, Point, Render, RenderImage, Rgba, ScrollEvent,
    SharedString, Stateful, StyledText, TextRun, UnderlineStyle, Window, div, img, list, point,
    prelude::*, px, relative, rgb, rgba, svg, uniform_list,
};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use trash::{TrashItem, os_limited};

use notify::Watcher as _;
use std::os::unix::fs::PermissionsExt;

use crate::input;
use crate::videopane;

#[cfg(test)]
mod test_support;
#[cfg(test)]
use test_support::*;

mod accent;
mod apps;
mod archive;
mod checksum;
mod connect;
mod drag;
mod filters;
mod format;
mod history;
mod ime;
mod inspector;
mod keys;
mod markdown;
mod menu;
mod mime;
mod ops;
mod path_bar;
mod places;
mod quicklook;
mod recent;
mod render;
mod search;
mod state;
mod thumbs;
mod watch;

use apps::*;
use archive::*;
use checksum::*;
use connect::*;
use drag::*;
use filters::*;
use history::*;
use inspector::*;
use markdown::*;
use menu::*;
use mime::*;
use ops::*;
use places::*;
use quicklook::*;
use recent::*;
use render::*;
use thumbs::*;

pub(crate) use quicklook::{
    QL_DECODE_MAX, QL_ZOOM_MAX, TextKind, csv_lines, line_list_pane, parse_pdf_pages, ql_clamp_pan,
    ql_fit_scale, read_text_capped, text_kind,
};
pub(crate) use recent::write_recent;

use crate::{epub, icons, theme};

#[derive(Clone)]
struct Entry {
    /// Directory view: the file's path. Trash view: the trash item's
    /// `.trashinfo` path, unique even when two trashed files share an
    /// original name. Selection and cursor key off this.
    key: PathBuf,
    path: PathBuf,
    name: String,
    is_dir: bool,
    size: Option<u64>,
    /// mtime as seconds since the epoch, for the details column.
    modified: Option<i64>,
    item: Option<TrashItem>,
    /// Recursive search hit: the containing folder's path relative to
    /// the tab's directory, shown as a dim second line. `None` for
    /// rows the flat listing produced.
    rel: Option<String>,
    /// A magic-byte sniff's verdict for files whose extension says
    /// nothing: the listing task reads the first 4 KB and classifies.
    /// `None` when the extension settled it, the file is not a
    /// regular file, or the bytes matched nothing known.
    mime: Option<&'static str>,
    /// A content-search hit: the row came from a bytes match, not a
    /// name match, so the name filter must not drop it from view.
    content_hit: bool,
    /// The content hit's first matching line, trimmed and capped,
    /// shown after the folder path on the row's second line.
    hit_line: Option<String>,
}

#[derive(Clone)]
enum Source {
    Dir(PathBuf),
    Trash,
    /// Virtual listing backed by ~/.local/share/recently-used.xbel
    Recent,
    /// One snapshot's copy of the folder the live tree holds at
    /// `live`: the listing reads `<target>/.snapshots/<id>/…` (the
    /// road `snapshots::KumaSnapshots::resolve` splices), the entry
    /// paths point into the store, and the only write back is
    /// restore-to-live, a copy op. `target` is the declared snapshot
    /// root and `live` the live folder this view mirrors, both kept on
    /// the source so the listing, navigation down, and
    /// restore-to-live need no other lookup.
    Snapshot {
        target: PathBuf,
        live: PathBuf,
        id: String,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ViewMode {
    List,
    Icons,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SortKey {
    Name,
    Size,
    Modified,
    Type,
}

impl PartialEq for Source {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Source::Dir(a), Source::Dir(b)) => a == b,
            (Source::Trash, Source::Trash) => true,
            (Source::Recent, Source::Recent) => true,
            (
                Source::Snapshot {
                    target: a,
                    live: b,
                    id: x,
                },
                Source::Snapshot {
                    target: c,
                    live: d,
                    id: y,
                },
            ) => a == c && b == d && x == y,
            _ => false,
        }
    }
}
impl Source {
    fn label(&self) -> String {
        match self {
            Source::Dir(dir) => dir.file_name().map_or_else(
                || dir.display().to_string(),
                |n| n.to_string_lossy().into_owned(),
            ),
            Source::Trash => "Trash".into(),
            Source::Recent => "Recent".into(),
            Source::Snapshot {
                target: _,
                live,
                id,
            } => {
                let name = live.file_name().map_or_else(
                    || live.display().to_string(),
                    |n| n.to_string_lossy().into_owned(),
                );
                format!("{name} ({})", crate::snapshots::humanize(id))
            }
        }
    }
}

struct Tab {
    source: Source,
    entries: std::sync::Arc<Vec<Entry>>,
    selection: HashSet<PathBuf>,
    cursor: Option<usize>,
    history: Vec<Source>,
    forward: Vec<Source>,
    renaming: Option<PathBuf>,
    /// the in-place rename editor, live while `renaming` is Some
    rename_field: input::Field,
    view_mode: ViewMode,
    sort_key: SortKey,
    sort_asc: bool,
    /// A hidden-toggle reload this tab owes its next activation: a
    /// background tab is not rendered, so paying a full listing per
    /// toggle per tab bought nothing.
    stale_hidden: bool,
}

pub(crate) struct Browser {
    tabs: Vec<Tab>,
    active: usize,
    clipboard: Option<(bool, Vec<PathBuf>)>,
    /// The paths of a cut clipboard as a set, so each row can tell
    /// cheaply whether it is cut and draw it so (#127). Kept in step
    /// with `clipboard` by `set_clipboard`.
    cut_paths: HashSet<PathBuf>,
    /// One step per operation, newest last: Undo and Ctrl+Z reverse
    /// a whole step (#125).
    undo: Vec<UndoStep>,
    /// The recent operations, newest first, and the popover's state.
    history: VecDeque<OpRecord>,
    next_record: u64,
    history_open: bool,
    conflict_dialog: Option<ConflictDialog>,
    connect: Option<ConnectDialog>,
    /// Compress dialog state: target name, caret, and format.
    compress: Option<CompressDialog>,
    /// Formatting a removable drive (#192).
    format_dialog: Option<format::FormatDialog>,
    /// The removable drives udisks2 lists, mounted or not.
    drives: Vec<crate::udisks::Drive>,
    /// Installed applications, scanned once on first Open With.
    desktop_apps: Option<Arc<Vec<DesktopApp>>>,
    /// The apps listed in the open-with picker, indexed by item action.
    /// The bool marks generic fallback entries (claim text/plain or
    /// octet-stream instead of the file's own type).
    openwith_apps: Vec<(DesktopApp, bool)>,
    /// Info rail on the right, following the cursor entry. On by
    /// default; it only shows while an entry is selected.
    inspector: bool,
    /// Info rail docked to the bottom edge instead of the right.
    inspector_bottom: bool,
    /// Pinned dock: None follows the window width (auto), Some pins
    /// bottom or right no matter how the window is resized.
    inspector_lock: Option<bool>,
    /// Chosen accent: None follows the wallpaper (kuma-shell palette
    /// when present), Some pins a user color over it.
    accent: Option<u32>,
    /// Last seen mtime of the shell's palette file, so wallpaper
    /// changes are noticed on the regular refresh tick.
    palette_beat: kuma_platform::palette::Beat,
    /// Last seen mtime of the active directory when it sits on a
    /// gvfs-FUSE mount: the remote side sends no inotify events
    /// through the bridge, so the idle tick polls this stat instead
    /// of a watch. Keyed by path; a navigation re-baselines.
    gvfs_mtime: Option<(PathBuf, std::time::SystemTime)>,
    /// The gvfs mtime probe is in flight (a slow remote link can
    /// stat for seconds): skip piling another on the next tick.
    gvfs_probe_inflight: bool,
    theme_refresh: Instant,
    accent_picker: bool,
    /// The keybindings modal (the sidebar button opens it).
    keys_modal: bool,
    /// Text snippet for the rail, when the focused entry is textual.
    text_preview: Option<TextPreview>,
    /// The visible-order index cache: the tab's listing Arc (the
    /// generation check), the filter it scored, the order. See
    /// `visible_indices`.
    visible_cache: std::cell::RefCell<
        Option<(
            std::sync::Arc<Vec<Entry>>,
            (String, Filters),
            std::sync::Arc<Vec<usize>>,
        )>,
    >,
    /// Monotonic counter stamped on each background rescan request:
    /// the landing checks it, so a superseded scan drops whole
    /// instead of overwriting a newer listing.
    rescan_seq: u64,
    /// The directory an in-flight rescan is reading, if any: a burst
    /// of watcher events (a big extract fires them for seconds) used
    /// to stack one full listing per 50ms batch on the same folder.
    rescan_inflight: Option<PathBuf>,
    /// An event arrived while that scan was reading: the landing
    /// re-arms the scan, so nothing the read raced is stale until
    /// some later event happens to fix it.
    rescan_owed: bool,
    /// A knob save is queued behind the debounce clock (see
    /// `save_state`).
    save_pending: bool,
    /// The state file as it was read, so a save keeps what a newer
    /// version wrote.
    loaded_state: kuma_platform::config::Loaded,
    /// The first visible-order position the list window built as real
    /// elements this frame: the prepaint capture skips the window's
    /// top spacer, so painted rows stay indexed by visible position.
    list_window_start: Arc<AtomicUsize>,
    /// The most rows or cells any one frame has built.
    #[cfg(test)]
    most_built: usize,
    preview_key: Option<PathBuf>,
    preview_inflight: HashSet<PathBuf>,
    /// Quick Look's whole-file read for text-ish entries (capped;
    /// the rail keeps its 48-line snippet). Keyed by path; None
    /// while loading. Plain data, no tile.
    ql_text: Option<(PathBuf, TextPreview)>,
    /// The whole-file read in flight, if any.
    ql_text_inflight: Option<PathBuf>,
    /// The path whose whole-file read failed or smelled binary: the
    /// card stands in and the failed slot stops the respawn loop.
    ql_text_failed: Option<PathBuf>,
    /// The reading pane's scroll for the uniform line rows.
    ql_text_scroll: gpui::UniformListScrollHandle,
    /// The markdown reading pane's list state (item counts ride it).
    ql_md_state: gpui::ListState,
    /// Quick Look: the full-pane preview overlay. `None` when closed;
    /// while open it owns the keyboard (route_key's rung) and follows
    /// the cursor entry. `zoom` is 1.0 = fit; pan only matters zoomed.
    quicklook: Option<QuickLook>,
    /// The one held Quick Look decode, keyed by the path and (for
    /// PDFs) the page it belongs to. Dropped via `cx.drop_image` on
    /// close and flip: the img element never drops its own atlas
    /// tile (ADR-0016).
    ql_render: Option<(PathBuf, usize, Arc<RenderImage>)>,
    /// The decode in flight, if any.
    ql_inflight: Option<(PathBuf, usize)>,
    /// The path whose opening decode landed empty (corrupt file,
    /// missing pdftocairo), or whose codec this system's libav has
    /// no decoder for: stands in as the card so sync does not
    /// re-spawn the decode every frame.
    ql_failed: Option<(PathBuf, crate::video::PosterFail)>,
    /// pdfinfo has been asked for the current PDF's page count (one
    /// ask per open path; reset on file flips).
    ql_counting: bool,
    /// The open epub's metadata (title, author, cover flag), landed
    /// by the same background decode; reset on file flips.
    ql_book: Option<epub::BookMeta>,
    /// The open video's duration label, when the container header
    /// answered.
    ql_video_len: Option<(PathBuf, String)>,
    /// The container header has been read for the current video's
    /// duration (one ask per open path; reset on file flips). A
    /// header that will not read just leaves the label out.
    video_meta_asked: bool,
    /// The Quick Look video player: the muted playback engine, the
    /// shared pane (the state machine and the transport strip live
    /// in videopane). The wall clock stands in for the audio clock
    /// until the sink lands; space toggles play/pause while a video
    /// is up.
    ql_video: Option<videopane::VideoPane>,
    /// The player has been asked for the current video (one ask per
    /// open path; reset on file flips, close, and teardown).
    video_player_asked: bool,
    /// The window went fullscreen for the video (F11). The window is
    /// the real state; this flag is the pane's memory of the request,
    /// so escape unwinds it before closing and a close path restores
    /// the window even when no key handler is around.
    ql_fullscreen: bool,
    /// The selected video's poster slot for the details pane, keyed
    /// by entry key like the text snippet. Grid and search previews
    /// keep type icons; Quick Look has its own pane-scale poster.
    sel_video: Option<(PathBuf, VideoPoster)>,
    /// The selected video's duration label, same keying.
    sel_video_len: Option<(PathBuf, String)>,
    /// The armed settle kick (key, path): the decode spawns only
    /// after the selection rests out the delay, and a spent kick
    /// stays armed so an absent tool cannot respawn per frame.
    sel_video_kick: Option<(PathBuf, PathBuf)>,
    /// Bumps on every selection change so a resting timer can tell
    /// it lost the race.
    sel_video_gen: usize,
    /// The open epub's reading pane: spine chapters decoded in order
    /// by one background chain, blocks appending as each lands.
    /// One Arc per landed chapter: the append is an Arc push, not a
    /// deep clone of everything landed so far (which was O(chapters²)
    /// of copying on the UI thread). Plain data, no tile.
    ql_text_blocks: Arc<Vec<Arc<Vec<epub::ChapterBlock>>>>,
    /// Total flat block count across the landed chapters: the list
    /// state's item count and the flat-index space.
    ql_text_len: usize,
    /// Flat block index where each decoded chapter starts (chapter k
    /// is starts[k - 1]); a failed chapter's marker gets one too.
    ql_text_starts: Vec<usize>,
    /// The book the accumulation belongs to; set once starts the
    /// chain, cleared on flip kills it.
    ql_text_for: Option<PathBuf>,
    /// Where the reader is in an epub: 0 is the cover, k >= 1 is
    /// chapter k at the last jump or scroll.
    ql_book_at: usize,
    /// The epub reading pane's list state (item counts ride it).
    ql_book_state: gpui::ListState,
    /// The overlay's text column scrolls through the snippet.
    ql_scroll: gpui::ScrollHandle,
    /// Hand-rolled right-click menu: position plus a flat item list.
    menu: Option<ContextMenu>,
    /// The listing's scroll, tracked so keyboard cursor moves can
    /// bring the cursor row into view and the icon grid can gate its
    /// thumbnail requests to the rows the viewport actually shows.
    list_scroll: gpui::ScrollHandle,
    /// Painted bounds of the listing's rows (list view) or cells
    /// (icon view) in visible order, captured at paint time in window
    /// coordinates. Keyboard scroll-into-view reads the cursor's row
    /// here: it needs the row's on-screen position, which only paint
    /// knows.
    painted_rows: Arc<Mutex<Vec<Bounds<Pixels>>>>,
    status: String,
    progress: String,
    busy: bool,
    focus: FocusHandle,
    places: Vec<Place>,
    /// Whether any trash folder holds an item: the sidebar's Trash
    /// icon and the Empty Trash button follow it (#200).
    trash_full: bool,
    /// The details pane's checksum and its compare field (#122).
    checksum: Option<Checksum>,
    sum_field: input::Field,
    sum_editing: bool,
    /// The file the checksum section last showed: moving to another
    /// one drops the checksum and the field.
    sum_for: Option<PathBuf>,
    /// when purge was armed, and for which trash items: a second press
    /// purges only what the first one armed
    purge_armed: Option<(Instant, Vec<std::ffi::OsString>)>,
    /// the same for Shift+Delete, by path
    delete_armed: Option<(Instant, Vec<PathBuf>)>,
    /// Armed confirm for the trash tab's Empty Trash button.
    empty_armed: Option<Instant>,
    /// Available bytes on the active tab's volume, fetched in the
    /// background on navigation; keyed by directory.
    free_space: Option<(PathBuf, u64)>,
    free_inflight: Option<PathBuf>,
    show_hidden: bool,
    /// Decoded thumbnails keyed by path, each stamped with the mtime
    /// it decoded from: a hit whose stamp no longer matches the
    /// listing's file version re-decodes (request_thumb retires it).
    thumbs: HashMap<PathBuf, ThumbHit>,
    thumbs_inflight: HashSet<PathBuf>,
    /// Pending thumb kicks, FIFO: the pool pops from here as slots
    /// free, and pops die for paths the last paint stopped asking
    /// about (off-screen work dies).
    thumbs_queue: VecDeque<PathBuf>,
    /// The paths the current paint asked thumbnails for: refreshed
    /// every render, consulted when the pool pops the queue.
    thumb_wanted: HashSet<PathBuf>,
    /// Files with no thumbnail to show, by modified time and size.
    /// They wait for the file to change or the folder to be opened
    /// again: a retry on every repaint would never end.
    thumbs_failed: HashMap<PathBuf, (u64, u64)>,
    /// The grid thumb disk cache root, keyed (path, mtime, size),
    /// PNGs of the fitted pixels. Survives restarts.
    thumb_cache: PathBuf,
    /// Insertion order into `thumbs`, so trimming drops the oldest
    /// entries instead of clearing the whole cache.
    thumb_order: VecDeque<PathBuf>,
    path_editing: bool,
    /// the path bar's editor, live while `path_editing`
    path_field: input::Field,
    /// fish-style location-bar completion: the child directories
    /// extending the typed text, in typed form, and which one the
    /// ghost currently shows
    path_matches: Vec<String>,
    path_match_ix: usize,
    /// Content zoom, 1.0 = normal; clamped to 0.75..=2.0.
    scale: f32,
    titled: Option<PathBuf>,
    watcher: Option<notify::RecommendedWatcher>,
    watched: Option<PathBuf>,
    /// The snapshot store of the declared target: the toolbar's
    /// timeline surface reads it, and BrowseSnapshot rides its target.
    snapshots: crate::snapshots::KumaSnapshots,
    /// Current-name filter, typed straight into the listing.
    filter: String,
    /// What an input method is composing after the filter (#210).
    filter_composing: Option<String>,
    /// The type, size, and date filters (#120), the chip row's
    /// visibility, and which chip's menu is open.
    filters: Filters,
    filter_bar: bool,
    filter_menu: Option<FilterMenu>,
    /// Where the icon-grid rubber band started and now sits, in window
    /// coordinates, plus the grid's own bounds for local conversion.
    rubber_origin: Option<Point<Pixels>>,
    rubber_current: Option<Point<Pixels>>,
    rubber_bounds: Option<Bounds<Pixels>>,
    rubber_ctrl: bool,
    places_refresh: Instant,
    /// Sidebar order the user arranged by dragging; paths not in the
    /// list (and list entries not in the sidebar) fall back to the
    /// computed order, so churny mounts stay safe.
    place_order: Vec<PathBuf>,
    /// Bumped on every filter edit, navigation, and tab switch; a
    /// recursive-search walker that finishes under an older
    /// generation drops its results.
    search_gen: u64,
    /// A search walker is in flight; drives the banner's indicator.
    searching: bool,
    /// The search banner's content rung: when on, the recursive
    /// search also greps file contents and streams the hits into
    /// the same result list. Off means names only.
    content_search: bool,
    /// Whether niri has the browser window inside the tiling layout:
    /// the titlebar folds on it. The xdg tiled states never carry it
    /// (on niri they are a CSD hint, and this client negotiates CSD),
    /// so the IPC is the only voice
    niri_tiled: bool,
    /// The running file operation's shared state: the Cancel button
    /// sets its flag, the ticker reads its counters. None while idle.
    run_state: Option<Arc<RunState>>,
    /// The inspector's directory du cache: total tree bytes keyed by
    /// path, with the directory's mtime as the validity witness
    /// (`None` mtime marks a walk in flight).
    dir_sizes: Arc<Mutex<HashMap<PathBuf, (Option<i64>, u64)>>>,
}

impl Focusable for Browser {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Browser {
    pub(crate) fn new(
        cli_dir: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        let mut browser = Self {
            tabs: vec![Tab::new(Source::Dir(
                dirs::home_dir().unwrap_or_else(|| PathBuf::from(".")),
            ))],
            active: 0,
            clipboard: None,
            cut_paths: HashSet::new(),
            undo: Vec::new(),
            history: VecDeque::new(),
            next_record: 0,
            history_open: false,
            conflict_dialog: None,
            connect: None,
            compress: None,
            format_dialog: None,
            drives: crate::udisks::drives(),
            desktop_apps: None,
            openwith_apps: Vec::new(),
            inspector: true,
            inspector_bottom: true,
            inspector_lock: None,
            accent: None,
            palette_beat: kuma_platform::palette::Beat::new(),
            gvfs_mtime: None,
            gvfs_probe_inflight: false,
            theme_refresh: Instant::now(),
            accent_picker: false,
            keys_modal: false,
            text_preview: None,
            visible_cache: std::cell::RefCell::new(None),
            rescan_seq: 0,
            rescan_inflight: None,
            rescan_owed: false,
            save_pending: false,
            loaded_state: Default::default(),
            list_window_start: Arc::new(AtomicUsize::new(0)),
            #[cfg(test)]
            most_built: 0,
            preview_key: None,
            preview_inflight: HashSet::new(),
            ql_text: None,
            ql_text_inflight: None,
            ql_text_failed: None,
            ql_text_scroll: gpui::UniformListScrollHandle::new(),
            ql_md_state: gpui::ListState::new(0, gpui::ListAlignment::Top, px(256.)),
            quicklook: None,
            ql_render: None,
            ql_inflight: None,
            ql_failed: None,
            ql_counting: false,
            ql_book: None,
            ql_video_len: None,
            video_meta_asked: false,
            ql_video: None,
            video_player_asked: false,
            ql_fullscreen: false,
            sel_video: None,
            sel_video_len: None,
            sel_video_kick: None,
            sel_video_gen: 0,
            ql_text_blocks: Arc::new(Vec::new()),
            ql_text_len: 0,
            ql_text_starts: Vec::new(),
            ql_text_for: None,
            ql_book_at: 0,
            ql_book_state: gpui::ListState::new(0, gpui::ListAlignment::Top, px(256.)),
            ql_scroll: gpui::ScrollHandle::new(),
            menu: None,
            list_scroll: gpui::ScrollHandle::new(),
            painted_rows: Arc::new(Mutex::new(Vec::new())),
            status: String::new(),
            progress: String::new(),
            busy: false,
            focus,
            places: Self::places(),
            trash_full: false,
            checksum: None,
            sum_field: Default::default(),
            sum_editing: false,
            sum_for: None,
            purge_armed: None,
            delete_armed: None,
            empty_armed: None,
            free_space: None,
            free_inflight: None,
            show_hidden: false,
            thumbs: HashMap::new(),
            thumbs_inflight: HashSet::new(),
            thumbs_queue: VecDeque::new(),
            thumb_wanted: HashSet::new(),
            thumbs_failed: HashMap::new(),
            thumb_cache: dirs::cache_dir()
                .unwrap_or_else(std::env::temp_dir)
                .join("kuma/files"),
            thumb_order: VecDeque::new(),
            path_editing: false,
            path_field: Default::default(),
            path_matches: Vec::new(),
            path_match_ix: 0,
            scale: 1.25,
            titled: None,
            watcher: None,
            watched: None,
            snapshots: crate::snapshots::KumaSnapshots::discover(),
            filter: String::new(),
            filter_composing: None,
            filters: Filters::default(),
            filter_bar: false,
            filter_menu: None,
            rubber_origin: None,
            rubber_current: None,
            rubber_bounds: None,
            rubber_ctrl: false,
            place_order: Vec::new(),
            places_refresh: Instant::now(),
            search_gen: 0,
            searching: false,
            content_search: false,
            niri_tiled: false,
            run_state: None,
            dir_sizes: Arc::new(Mutex::new(HashMap::new())),
        };
        // the epub reading pane's indicator follows the wheel: the
        // chapter under the visible top becomes the position, so the
        // label never lies about where the reader is
        let entity = cx.entity();
        browser
            .ql_book_state
            .set_scroll_handler(move |event, _, cx| {
                entity.update(cx, |browser, cx| {
                    if browser.ql_book_at == 0 {
                        return;
                    }
                    let at = browser
                        .ql_text_starts
                        .iter()
                        .rposition(|&start| start <= event.visible_range.start)
                        .map_or(1, |i| i + 1);
                    if at != browser.ql_book_at {
                        browser.ql_book_at = at;
                        cx.notify();
                    }
                });
            });
        browser.load_state(cli_dir.as_deref());
        let show_hidden = browser.show_hidden;
        browser.tab_mut().reload(show_hidden);
        browser.palette_beat.changed();
        browser.apply_theme();
        browser.places = browser.ordered_places();
        browser.start_dir_watch(cx);
        // replaced files wait aside for an undo that can't come after quit
        cx.on_app_quit(|browser: &mut Self, _| {
            browser.clear_all_asides();
            async {}
        })
        .detach();
        // the fold's niri half, seeded before the first paint: niri
        // tiles a window at birth and the window is not in niri's
        // list until it maps, so the best pre-paint answer is "tiled
        // while niri is there"; a rule-floated birth corrects within
        // one tick. The states themselves never carry it (on niri
        // they are a CSD hint), so the IPC is the only voice. The
        // browser's windows are titled Koguma or Koguma: <dir>; the
        // viewer's titles are file names, and it draws no bar. No
        // niri (any other desktop) never answers, and the bar stays
        browser.niri_tiled = kuma_platform::niri::own_windows().is_ok();
        // the gvfs-FUSE bridge, so mounts made anywhere in the session
        // (ours or gio's CLI) turn into browsable folders
        ensure_gvfs_fuse();
        browser.refresh_trash_full();
        // the idle tick: palette republishes and mount changes land
        // without any input, and render cannot tick (an idle window
        // draws no frames). Check on a timer, wake the UI only when
        // something actually changed.
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(2)).await;
                // the fold's niri half, fresh each tick; a failed ask
                // (no niri, restart) keeps the last answer
                let own = cx
                    .background_spawn(async move { kuma_platform::niri::own_windows() })
                    .await;
                let update = this.update(cx, |this, cx| {
                    let palette = this.refresh_palette(cx);
                    let places = this.refresh_places();
                    // after places, so a drive that just mounted has its
                    // trash looked at in the same tick
                    let trash = this.refresh_trash_full();
                    // a running connect shows its elapsed seconds: a
                    // silent server (slow banner, filtered port) looks
                    // alive instead of hung
                    let mut connect_tick = false;
                    if let Some(dialog) = this.connect.as_mut()
                        && dialog.session.is_some()
                        && let Some(since) = dialog.since
                    {
                        let uri = dialog.uri.trim().to_string();
                        dialog.status =
                            format!("connecting to {uri}… {}s", since.elapsed().as_secs());
                        connect_tick = true;
                    }
                    if let Ok(own) = own {
                        let tiled = own.iter().any(|w| {
                            w.is_floating == Some(false)
                                && w.title
                                    .as_deref()
                                    .is_some_and(|t| t == "Koguma" || t.starts_with("Koguma: "))
                        });
                        if this.niri_tiled != tiled {
                            this.niri_tiled = tiled;
                            cx.notify();
                        }
                    }
                    // a gvfs-FUSE mount delivers no inotify events for
                    // changes made on the remote side (local writes
                    // through the bridge still fire): probe the
                    // directory's mtime every tick as a stand-in for
                    // the watch, and rescan on movement. A remote
                    // append to an existing file moves no directory
                    // mtime; F5 stays the last word there.
                    if !this.gvfs_probe_inflight
                        && let Some(dir) = this.tab().current_dir().map(Path::to_path_buf)
                        && is_gvfs_path(&dir)
                    {
                        this.gvfs_probe_inflight = true;
                        let probe_dir = dir.clone();
                        cx.spawn(async move |this, cx| {
                            let probe = cx
                                .background_spawn(async move {
                                    fs::metadata(&probe_dir)
                                        .ok()
                                        .and_then(|m| m.modified().ok())
                                })
                                .await;
                            let _ = this.update(cx, |this, cx| {
                                this.gvfs_probe_inflight = false;
                                let Some(mtime) = probe else {
                                    return;
                                };
                                // navigated away mid-probe: nothing to
                                // compare
                                if this.tab().current_dir().map(Path::to_path_buf).as_ref()
                                    != Some(&dir)
                                {
                                    return;
                                }
                                match poll_outcome(&this.gvfs_mtime, &dir, mtime) {
                                    PollOutcome::Baseline => {
                                        // first sighting of this
                                        // directory: the navigation just
                                        // built the listing, so store the
                                        // baseline only
                                        this.gvfs_mtime = Some((dir, mtime));
                                    }
                                    PollOutcome::Rescan => {
                                        this.gvfs_mtime = Some((dir.clone(), mtime));
                                        log::info!(
                                            "gvfs mount changed on the remote side, rescanning"
                                        );
                                        this.spawn_rescan(dir, cx);
                                    }
                                    PollOutcome::Quiet => {}
                                }
                            });
                        })
                        .detach();
                    }
                    if palette || places || connect_tick || trash {
                        cx.notify();
                    }
                });
                if update.is_err() {
                    return;
                }
            }
        })
        .detach();
        // stale disk cache entries are pure disk weight: sweep them
        // once per process start, in the background
        let cache_root = browser.thumb_cache.clone();
        cx.spawn(async move |_this, cx| {
            cx.background_spawn(async move { sweep_thumb_cache(&cache_root) })
                .await;
        })
        .detach();
        browser
    }

    fn tab(&self) -> &Tab {
        &self.tabs[self.active]
    }

    fn tab_mut(&mut self) -> &mut Tab {
        &mut self.tabs[self.active]
    }

    fn zoom_in(&mut self, cx: &mut Context<Self>) {
        self.scale = ((self.scale * 1.25 * 100.).round() / 100.).min(2.0);
        self.save_state(cx);
        self.status = format!("zoom {}%", (self.scale * 100.) as i32);
        cx.notify();
    }

    fn zoom_out(&mut self, cx: &mut Context<Self>) {
        self.scale = ((self.scale / 1.25 * 100.).round() / 100.).max(0.75);
        self.save_state(cx);
        self.status = format!("zoom {}%", (self.scale * 100.) as i32);
        cx.notify();
    }

    fn zoom_reset(&mut self, cx: &mut Context<Self>) {
        self.scale = 1.0;
        self.save_state(cx);
        self.status = "zoom 100%".into();
        cx.notify();
    }

    fn toggle_hidden(&mut self, cx: &mut Context<Self>) {
        self.show_hidden = !self.show_hidden;
        self.save_state(cx);
        let show_hidden = self.show_hidden;
        // only the active tab is rendering: background tabs owe their
        // reload until activation (refresh_if_stale), so a ten-tab
        // session stopped paying ten full listings per toggle
        for tab in &mut self.tabs {
            tab.stale_hidden = true;
        }
        self.tab_mut().stale_hidden = false;
        self.tab_mut().reload(show_hidden);
        self.status = if self.show_hidden {
            "hidden files shown".into()
        } else {
            "hidden files hidden".into()
        };
        self.filter_changed(cx);
        cx.notify();
    }

    fn set_view_mode(&mut self, mode: ViewMode, cx: &mut Context<Self>) {
        let tab = self.tab_mut();
        if tab.view_mode != mode {
            tab.view_mode = mode;
            self.rubber_origin = None;
            self.rubber_current = None;
            self.save_state(cx);
            cx.notify();
        }
    }

    /// Header click: same key flips direction, a new key sorts ascending.
    fn set_sort(&mut self, key: SortKey, cx: &mut Context<Self>) {
        let tab = self.tab_mut();
        if tab.sort_key == key {
            tab.sort_asc = !tab.sort_asc;
        } else {
            tab.sort_key = key;
            tab.sort_asc = true;
        }
        // the cached listing re-sorts in place: the entries already
        // carry size, mtime, and mime, so a disk read per header
        // click bought nothing (the watcher keeps them fresh)
        let (sort_key, sort_asc) = (tab.sort_key, tab.sort_asc);
        let entries = std::sync::Arc::make_mut(&mut tab.entries);
        sort_entries(entries, sort_key, sort_asc);
        self.save_state(cx);
        cx.notify();
    }

    fn open_trash(&mut self, cx: &mut Context<Self>) {
        self.load_source(Source::Trash, cx);
    }

    fn load_source(&mut self, source: Source, cx: &mut Context<Self>) {
        let show_hidden = self.show_hidden;
        self.rubber_origin = None;
        self.rubber_current = None;
        self.menu = None;
        let tab = self.tab_mut();
        if tab.source == source {
            return;
        }
        tab.history.push(tab.source.clone());
        tab.forward.clear();
        tab.source = source;
        tab.selection.clear();
        tab.cursor = None;
        tab.renaming = None;
        tab.reload(show_hidden);
        self.thumbs_failed.clear();
        self.status.clear();
        self.disarm();
        // a new folder reads from its top; the handle persists across
        // renders, so the stale offset must go explicitly
        self.reset_list_scroll();
        // the type, size, and date filters belong to the folder they
        // were set in; the name filter survives navigation, so search
        // the new tree too
        self.clear_filters();
        self.filter_changed(cx);
        self.save_state(cx);
        cx.notify();
    }

    /// The listing reads from its top whenever the active folder
    /// changes: the scroll handle outlives the render, so the stale
    /// offset must go explicitly.
    fn reset_list_scroll(&self) {
        self.list_scroll.set_offset(point(px(0.), px(0.)));
        self.list_window_start.store(0, Ordering::Relaxed);
    }

    /// Ctrl+Tab / Ctrl+Shift+Tab: rotate through the tabs.
    fn cycle_tab(&mut self, step: isize, cx: &mut Context<Self>) {
        if self.tabs.len() < 2 {
            return;
        }
        let count = self.tabs.len() as isize;
        let next = (self.active as isize + step).rem_euclid(count);
        self.active = next as usize;
        self.clear_filters();
        // the incoming tab may owe its hidden-toggle reload
        self.refresh_if_stale();
        // the incoming tab needs its own deep rows for a live filter
        self.reset_list_scroll();
        self.filter_changed(cx);
        self.save_state(cx);
        cx.notify();
    }

    /// New tabs start at home but keep the working view: the active
    /// tab's view mode and sort carry over.
    fn new_tab(&mut self, cx: &mut Context<Self>) {
        let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
        let mut tab = Tab::new(Source::Dir(home));
        let current = self.tab();
        tab.view_mode = current.view_mode;
        tab.sort_key = current.sort_key;
        tab.sort_asc = current.sort_asc;
        self.tabs.push(tab);
        self.active = self.tabs.len() - 1;
        self.clear_filters();
        self.tabs.last_mut().unwrap().reload(self.show_hidden);
        self.reset_list_scroll();
        self.status.clear();
        self.save_state(cx);
        cx.notify();
    }

    /// A dir request from a second launch: open it as a new tab in
    /// the first window.
    pub(crate) fn open_dir_in_new_tab(&mut self, dir: PathBuf, cx: &mut Context<Self>) {
        if !dir.is_dir() {
            self.status = format!("not a directory: {}", dir.display());
            cx.notify();
            return;
        }
        let mut tab = Tab::new(Source::Dir(dir));
        let current = self.tab();
        tab.view_mode = current.view_mode;
        tab.sort_key = current.sort_key;
        tab.sort_asc = current.sort_asc;
        self.tabs.push(tab);
        self.active = self.tabs.len() - 1;
        self.clear_filters();
        self.tabs.last_mut().unwrap().reload(self.show_hidden);
        self.reset_list_scroll();
        self.save_state(cx);
        cx.notify();
    }

    fn close_tab(&mut self, ix: usize, cx: &mut Context<Self>) {
        // the listing on show changes only when the active tab closes
        if ix == self.active {
            self.clear_filters();
        }
        if self.tabs.len() == 1 {
            // the last tab becomes a fresh home tab rather than closing
            let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
            let mut tab = Tab::new(Source::Dir(home));
            let current = self.tab();
            tab.view_mode = current.view_mode;
            tab.sort_key = current.sort_key;
            tab.sort_asc = current.sort_asc;
            self.tabs[0] = tab;
            self.tabs[0].reload(self.show_hidden);
            self.reset_list_scroll();
        } else {
            self.tabs.remove(ix);
            if self.active >= self.tabs.len() {
                self.active = self.tabs.len() - 1;
            } else if ix < self.active {
                self.active -= 1;
            }
            // the tab that took focus may owe its hidden-toggle reload
            self.refresh_if_stale();
            self.reset_list_scroll();
        }
        self.save_state(cx);
        cx.notify();
    }
}

impl Tab {
    fn new(source: Source) -> Self {
        Self {
            source,
            entries: std::sync::Arc::new(Vec::new()),
            selection: HashSet::new(),
            cursor: None,
            history: Vec::new(),
            forward: Vec::new(),
            renaming: None,
            rename_field: Default::default(),
            view_mode: ViewMode::List,
            sort_key: SortKey::Name,
            sort_asc: true,
            stale_hidden: false,
        }
    }

    fn reload(&mut self, show_hidden: bool) {
        let (sort_key, sort_asc) = (self.sort_key, self.sort_asc);
        let entries = match &self.source {
            Source::Dir(dir) => Self::read_dir_listing(dir, show_hidden, sort_key, sort_asc),
            Source::Snapshot { target, live, id } => {
                // the store's copy of this folder, read like any other
                // directory: a snapshot is a plain (read-only) tree to
                // a listing. A pruned or unresolvable id lists empty,
                // which is what the folder holds now.
                let store = crate::snapshots::KumaSnapshots {
                    target: target.clone(),
                };
                let resolved = store.resolve(live, id).unwrap_or_default();
                Self::read_dir_listing(&resolved, show_hidden, sort_key, sort_asc)
            }
            Source::Recent => {
                // the xbel store is the listing, newest first; capped
                // well below what the store may hold so we do not stat
                // thousands of dead screenshots
                let mut recents = Browser::read_recents();
                recents.sort_by_key(|recent| std::cmp::Reverse(recent.modified));
                recents.truncate(200);
                let mut entries = Vec::new();
                for recent in recents {
                    // gone files do not belong in the listing
                    let Ok(meta) = fs::symlink_metadata(&recent.path) else {
                        continue;
                    };
                    let name = recent
                        .path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| recent.path.display().to_string());
                    entries.push(Entry {
                        key: recent.path.clone(),
                        path: recent.path,
                        name,
                        // recent files are files; pinned dirs live in
                        // the bookmarks section of the sidebar
                        is_dir: false,
                        size: Some(meta.len()),
                        modified: Some(recent.modified),
                        item: None,
                        rel: None,
                        mime: None,
                        content_hit: false,
                        hit_line: None,
                    });
                }
                entries
            }
            Source::Trash => {
                let items = match os_limited::list() {
                    Ok(items) => items,
                    Err(err) => {
                        log::error!("trash list: {err}");
                        Vec::new()
                    }
                };
                let mut entries = Vec::new();
                for item in items {
                    let size = os_limited::metadata(&item)
                        .ok()
                        .map(|meta| meta.size)
                        .and_then(|size| size.size());
                    let is_dir = os_limited::metadata(&item)
                        .ok()
                        .map(|meta| matches!(meta.size, trash::TrashItemSize::Entries(_)))
                        .unwrap_or(false);
                    entries.push(Entry {
                        key: PathBuf::from(&item.id),
                        path: item.original_path(),
                        name: item.name.to_string_lossy().into_owned(),
                        is_dir,
                        size,
                        // the Modified column shows when the item was
                        // trashed
                        modified: Some(item.time_deleted),
                        item: Some(item),
                        rel: None,
                        mime: None,
                        content_hit: false,
                        hit_line: None,
                    });
                }
                entries.sort_by_key(|a| a.name.to_lowercase());
                entries
            }
        };
        self.land_listing(entries);
    }

    /// Swap in a freshly built flat listing. The Arc swap is the whole
    /// render cost now; the selection survives only where the entry
    /// does (a set lookup, not a scan of every entry per selected key;
    /// select-all plus one watcher event was O(selection x entries) of
    /// PathBuf compares on this thread), and the cursor dies when its
    /// entry is gone.
    fn land_listing(&mut self, entries: Vec<Entry>) {
        self.entries = std::sync::Arc::new(entries);
        let live: std::collections::HashSet<&Path> = self
            .entries
            .iter()
            .map(|entry| entry.key.as_path())
            .collect();
        self.selection.retain(|key| live.contains(key.as_path()));
        if let Some(ix) = self.cursor
            && self.entries.get(ix).is_none()
        {
            self.cursor = None;
        }
    }

    /// The flat listing of a directory, off-thread ready: read_dir,
    /// stat per entry, hidden gated, sorted. This is the walk the
    /// background rescan runs; the UI thread only ever lands its
    /// result.
    fn read_dir_listing(
        dir: &Path,
        show_hidden: bool,
        sort_key: SortKey,
        sort_asc: bool,
    ) -> Vec<Entry> {
        let mut entries = Vec::new();
        let read = match fs::read_dir(dir) {
            Ok(read) => read,
            Err(err) => {
                log::error!("read_dir {}: {err}", dir.display());
                return entries;
            }
        };
        for entry in read.flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            if !show_hidden && name.starts_with('.') {
                continue;
            }
            let is_dir = entry.file_type().is_ok_and(|t| t.is_dir());
            let meta = fs::symlink_metadata(&path).ok();
            let size = meta.as_ref().and_then(|meta| {
                if meta.is_dir() {
                    None
                } else {
                    Some(meta.len())
                }
            });
            let is_regular = meta.as_ref().is_some_and(|m| m.is_file());
            let modified = meta.and_then(|meta| meta.modified().ok()).and_then(|time| {
                time.duration_since(std::time::UNIX_EPOCH)
                    .ok()
                    .map(|d| d.as_secs() as i64)
            });
            // extension says nothing: the first 4 KB gets a vote.
            // Only regular files (a FIFO would block the open) and
            // only when the extension mapped to the generic mime.
            // A regular file rides the verdict cache (keyed on
            // mtime and size); a symlink still follows to decide,
            // uncached, exactly as before
            let sniffed = if !is_dir && mime_for_ext(&ext_of(&name)) == "application/octet-stream" {
                if is_regular {
                    match (size, modified) {
                        (Some(len), Some(mtime)) => sniff_mime_cached(&path, mtime, len),
                        _ => sniff_mime(&path),
                    }
                } else if fs::metadata(&path).is_ok_and(|m| m.is_file()) {
                    sniff_mime(&path)
                } else {
                    None
                }
            } else {
                None
            };
            entries.push(Entry {
                key: path.clone(),
                path,
                name,
                is_dir,
                size,
                modified,
                item: None,
                rel: None,
                mime: sniffed,
                content_hit: false,
                hit_line: None,
            });
        }
        sort_entries(&mut entries, sort_key, sort_asc);
        entries
    }

    fn current_dir(&self) -> Option<&Path> {
        match &self.source {
            Source::Dir(dir) => Some(dir.as_path()),
            // a snapshot's folder is not addressable for writes: the
            // path bar falls back to the label and the write-shaped
            // actions (new folder, paste, terminal here) all gate on
            // this and go quiet
            Source::Trash | Source::Recent | Source::Snapshot { .. } => None,
        }
    }
}

impl Browser {
    fn open_selection(&mut self, cx: &mut Context<Self>) {
        if let Some(ix) = self.tab().cursor
            && let Some(entry) = self.tab().entries.get(ix).cloned()
        {
            self.open(&entry, cx);
        }
    }

    fn open(&mut self, entry: &Entry, cx: &mut Context<Self>) {
        if entry.item.is_some() {
            // trash view: Enter restores
            if let Some(item) = entry.item.clone() {
                self.enqueue(vec![Op::Restore { items: vec![item] }], cx);
            }
            return;
        }
        if entry.is_dir {
            // inside a snapshot, down is more snapshot: the store path
            // the entry carries maps back to the mirrored live folder,
            // and the same id reads the next level down
            let source = match self.tab().source.clone() {
                Source::Snapshot { target, live, id } => Source::Snapshot {
                    target,
                    live: live.join(&entry.name),
                    id,
                },
                _ => Source::Dir(entry.path.clone()),
            };
            self.load_source(source, cx);
        } else if crate::viewer::is_openable(&entry.name) {
            // the open surface: kuma-files claims these kinds as the
            // system default, so Enter opens in-process instead of
            // round-tripping xdg-open back to ourselves. The recency
            // note is the viewer's job on this road.
            crate::viewer::open_or_focus(entry.path.clone(), cx);
            self.status = format!("opened {}", entry.name);
        } else {
            match Command::new("xdg-open").arg(&entry.path).spawn() {
                Ok(mut child) => {
                    // reap from a throwaway thread so the opener never
                    // lingers as a zombie under our pid
                    std::thread::spawn(move || {
                        let _ = child.wait();
                    });
                    self.status = format!("opened {}", entry.name);
                    // freedesktop recency: other file managers and the
                    // shell read the same store. A snapshot's interior
                    // stays out of it: the store prunes, and a recent
                    // entry that points at a pruned snapshot is dead
                    // weight in every manager that reads the store
                    if !matches!(self.tab().source, Source::Snapshot { .. }) {
                        self.note_recent(&entry.path);
                    }
                }
                Err(err) => {
                    log::error!("xdg-open {}: {err}", entry.path.display());
                    self.status = format!("open failed: {err}");
                }
            }
            cx.notify();
        }
    }

    fn go_back(&mut self, cx: &mut Context<Self>) {
        let show_hidden = self.show_hidden;
        let tab = self.tab_mut();
        let Some(previous) = tab.history.pop() else {
            return;
        };
        tab.forward.push(tab.source.clone());
        tab.source = previous;
        tab.selection.clear();
        tab.cursor = None;
        tab.renaming = None;
        tab.reload(show_hidden);
        self.thumbs_failed.clear();
        self.reset_list_scroll();
        self.save_state(cx);
        cx.notify();
    }

    fn go_forward(&mut self, cx: &mut Context<Self>) {
        let show_hidden = self.show_hidden;
        let tab = self.tab_mut();
        let Some(next) = tab.forward.pop() else {
            return;
        };
        tab.history.push(tab.source.clone());
        tab.source = next;
        tab.selection.clear();
        tab.cursor = None;
        tab.renaming = None;
        tab.reload(show_hidden);
        self.thumbs_failed.clear();
        self.reset_list_scroll();
        self.save_state(cx);
        cx.notify();
    }

    fn go_up(&mut self, cx: &mut Context<Self>) {
        let Some(dir) = self.tab().current_dir().map(Path::to_path_buf) else {
            return;
        };
        if let Some(parent) = dir.parent().map(Path::to_path_buf) {
            self.load_source(Source::Dir(parent), cx);
        }
    }
}

/// Is `name` on PATH?
fn have_tool(name: &str) -> bool {
    env::var_os("PATH").is_some_and(|paths| {
        env::split_paths(&paths).any(|dir| {
            let candidate = dir.join(name);
            candidate.is_file()
        })
    })
}

/// Natural order: digit runs compare as numbers (file2 before
/// file10), everything else case-insensitively. A digit run longer
/// than u64 saturates, which only matters for absurd names.
fn natural_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    let mut ac = a.chars().peekable();
    let mut bc = b.chars().peekable();
    loop {
        match (ac.peek(), bc.peek()) {
            (None, None) => return std::cmp::Ordering::Equal,
            (None, Some(_)) => return std::cmp::Ordering::Less,
            (Some(_), None) => return std::cmp::Ordering::Greater,
            (Some(&x), Some(&y)) => {
                if x.is_ascii_digit() && y.is_ascii_digit() {
                    let mut na: u64 = 0;
                    let mut nb: u64 = 0;
                    while let Some(c) = ac.peek()
                        && c.is_ascii_digit()
                    {
                        na = na
                            .saturating_mul(10)
                            .saturating_add(c.to_digit(10).unwrap_or(0) as u64);
                        ac.next();
                    }
                    while let Some(c) = bc.peek()
                        && c.is_ascii_digit()
                    {
                        nb = nb
                            .saturating_mul(10)
                            .saturating_add(c.to_digit(10).unwrap_or(0) as u64);
                        bc.next();
                    }
                    if na != nb {
                        return na.cmp(&nb);
                    }
                } else {
                    let (x, y) = (ac.next().unwrap(), bc.next().unwrap());
                    let (lx, ly) = (
                        x.to_lowercase().next().unwrap_or(x),
                        y.to_lowercase().next().unwrap_or(y),
                    );
                    if lx != ly {
                        return lx.cmp(&ly);
                    }
                }
            }
        }
    }
}

fn sort_entries(entries: &mut [Entry], key: SortKey, asc: bool) {
    entries.sort_by(|a, b| {
        // directories always first, then the chosen key
        b.is_dir.cmp(&a.is_dir).then_with(|| {
            let ord = match key {
                SortKey::Name => natural_cmp(&a.name, &b.name),
                SortKey::Size => a.size.unwrap_or(0).cmp(&b.size.unwrap_or(0)),
                SortKey::Modified => a.modified.unwrap_or(0).cmp(&b.modified.unwrap_or(0)),
                SortKey::Type => mime_for_type(a)
                    .cmp(mime_for_type(b))
                    .then_with(|| natural_cmp(&a.name, &b.name)),
            };
            if asc { ord } else { ord.reverse() }
        })
    });
}

/// Relative mtime for the details column: minutes/hours/days ago, then
/// a plain UTC date (no tz dep; good enough for a listing).
fn relative_time(secs: i64, now: i64) -> String {
    let delta = now - secs;
    match delta {
        ..0 => "in the future".into(),
        0..=59 => "just now".into(),
        60..=3599 => format!("{}m ago", delta / 60),
        3600..=86399 => format!("{}h ago", delta / 3600),
        86400..=604799 => format!("{}d ago", delta / 86400),
        _ => utc_date(secs),
    }
}

/// Days-since-epoch to "YYYY-MM-DD" (Howard Hinnant's civil_from_days).
fn utc_date(secs: i64) -> String {
    let days = secs.div_euclid(86400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02}")
}

fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_snapshot_tab_lists_the_store_copy() {
        let lab = SnapLab::new("reload");
        let mut tab = Tab::new(Source::Snapshot {
            target: lab.base.clone(),
            live: lab.live.clone(),
            id: SnapLab::ID.into(),
        });
        tab.reload(false);
        assert_eq!(
            tab.entries.len(),
            1,
            "the listing reads the snapshot, not the live tree"
        );
        let entry = &tab.entries[0];
        assert_eq!(entry.name, "notes.txt");
        // the entry's road points into the store: opening and copying
        // read the snapshot's version, never the live one
        assert!(entry.path.starts_with(lab.base.join(".snapshots")));
    }

    #[test]
    fn a_pruned_snapshot_lists_empty_instead_of_failing() {
        let lab = SnapLab::new("pruned");
        let mut tab = Tab::new(Source::Snapshot {
            target: lab.base.clone(),
            live: lab.live.clone(),
            id: "2025-01-01T000000".into(),
        });
        tab.reload(false);
        assert!(
            tab.entries.is_empty(),
            "an id the store never held is an empty folder, not an error"
        );
    }

    #[test]
    fn snapshot_rows_refuse_the_destructive_roads() {
        let lab = SnapLab::new("readonly");
        fs::write(lab.live.join("notes.txt"), "live version").unwrap();
        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(icons::Assets),
        );
        let mut window = open_browser(&mut app, &lab.live);
        window.update(|browser, _, cx| {
            browser.snapshots = lab.snapshots();
            browser.load_source(
                Source::Snapshot {
                    target: lab.base.clone(),
                    live: lab.live.clone(),
                    id: SnapLab::ID.into(),
                },
                cx,
            );
            browser.route_key(&key("ctrl-a"), cx);
            // delete and trash must not touch the read-only store,
            // however the request arrived (menu, key, gesture)
            browser.route_key(&key("delete"), cx);
            browser.route_key(&key("shift-delete"), cx);
        });
        app.run_until_parked();
        window.update(|browser, _, _| {
            assert_eq!(
                browser.tab().entries.len(),
                1,
                "the snapshot's listing survives the destructive keys"
            );
            assert!(
                browser.tab().source.clone() != Source::Trash,
                "nothing lands in the trash either"
            );
        });
    }

    #[test]
    fn enter_on_a_claimed_type_opens_the_viewer() {
        let lab = Lab::new("enter-viewer");
        let mut png = Vec::new();
        image::DynamicImage::new_rgb8(8, 8)
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        fs::write(lab.dir.join("a.png"), &png).unwrap();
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
                .position(|e| e.name == "a.png")
                .expect("a.png in the listing");
            browser.jump_cursor(ix, cx);
            browser.route_key(&key("enter"), cx);
            assert_eq!(browser.status, "opened a.png");
        });
        app.run_until_parked();
        // the viewer window owns the file; the grid never shelled
        // out to xdg-open on this road. The pane is probed through
        // the viewer's own window, after a refresh so a frame drew.
        app.update(|cx| {
            let handle = *cx
                .try_global::<crate::viewer::Hosts>()
                .expect("viewer host global")
                .viewer
                .as_ref()
                .expect("no viewer window");
            let shown = handle
                .update(cx, |_, window, _| {
                    window.refresh();
                    window.debug_element_bounds("viewer-pane").is_some()
                })
                .unwrap();
            assert!(shown, "the viewer pane never painted");
        });
        app.update(|cx| {
            let handle = *cx
                .try_global::<crate::viewer::Hosts>()
                .expect("viewer host global")
                .viewer
                .as_ref()
                .expect("no viewer window");
            handle
                .update(cx, |viewer, _, _| {
                    assert_eq!(viewer.path, lab.dir.join("a.png"));
                })
                .unwrap();
        });
    }

    #[test]
    fn enter_on_an_unclaimed_type_still_hands_off() {
        let lab = Lab::new("enter-unclaimed");
        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(icons::Assets),
        );
        let mut window = open_browser(&mut app, &lab.dir);
        window.update(|browser, _, cx| {
            // dirs first: sub, a.txt, b.txt, c.txt; a.txt is no kind
            // the open surface claims
            browser.jump_cursor(1, cx);
            browser.route_key(&key("enter"), cx);
            // the handoff road ran (its status wording depends on
            // the env's xdg-open); the viewer stayed shut
            assert_ne!(browser.status, "opened a.txt");
        });
        app.update(|cx| {
            let hosts = cx.try_global::<crate::viewer::Hosts>();
            assert!(hosts.is_none_or(|hosts| hosts.viewer.is_none()));
        });
    }

    #[test]
    fn desktop_file_claims_what_the_surface_renders() {
        let text = fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("packaging/kuma-files.desktop.in"),
        )
        .unwrap();
        let exec = text
            .lines()
            .find(|line| line.starts_with("Exec="))
            .expect("Exec line");
        // glib passes the file only through a field code: without
        // one the mimetype claims are inert
        assert!(exec.ends_with(" %u"), "Exec lacks a %u field code: {exec}");
        // one template, two substitutions: build.sh installs the
        // user copy ($HOME/.local/bin), kumaOS's kuma-shell action
        // stages the image copy (/usr/bin); both ride @BIN@
        assert!(
            exec.contains("@BIN@/kuma-files"),
            "Exec must ride the @BIN@ substitution: {exec}"
        );
        let mime_line = text
            .lines()
            .find(|line| line.starts_with("MimeType="))
            .expect("MimeType line");
        let claimed: Vec<&str> = mime_line
            .strip_prefix("MimeType=")
            .unwrap()
            .split(';')
            .filter(|t| !t.is_empty())
            .collect();
        for mime in [
            "inode/directory",
            "x-scheme-handler/file",
            "image/png",
            "image/jpeg",
            "image/webp",
            "image/gif",
            "image/tiff",
            "image/svg+xml",
            "image/avif",
            "application/pdf",
        ] {
            assert!(claimed.contains(&mime), "{mime} not claimed");
        }
    }

    #[test]
    fn natural_order_puts_file2_before_file10() {
        use std::cmp::Ordering;
        assert_eq!(natural_cmp("file2", "file10"), Ordering::Less);
        assert_eq!(natural_cmp("file10", "file2"), Ordering::Greater);
        assert_eq!(natural_cmp("file2", "file2"), Ordering::Equal);
        // case-insensitive, like the old lowercase compare
        assert_eq!(natural_cmp("File2", "file2"), Ordering::Equal);
        // equal numbers with different padding still tie
        assert_eq!(natural_cmp("img001", "img1"), Ordering::Equal);
        assert_eq!(natural_cmp("x2y", "x10a"), Ordering::Less);
        assert_eq!(natural_cmp("a", "b"), Ordering::Less);
    }
}
