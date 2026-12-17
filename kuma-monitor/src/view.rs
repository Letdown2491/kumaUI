//! Kamuy's one view: a CPU graph over the last two minutes, the
//! memory line, and the table. The table speaks in apps, not
//! processes: every process an app owns files under one row (the
//! windowed process and its helpers together), clicking it unfolds
//! the member roster in place, and the session's background plumbing
//! (the daemons nothing recognizes) hides behind one summary line.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    App, ClickEvent, ClipboardItem, Context, Div, FocusHandle, Focusable, IntoElement,
    KeyDownEvent, Keystroke, MouseButton, Render, Rgba, ScrollStrategy, SharedString, Stateful,
    UniformListScrollHandle, WeakEntity, Window, div, prelude::*, px, uniform_list,
};

use crate::detail::{self, Detail};
use crate::drives::{self, Drive};
use crate::gpu;
use crate::niri;
use crate::sample::{self, AppGroup, GroupHit, ProcRow, Sampler, Snapshot, SortKey};
use crate::stats::{Stats, Vitals};
use crate::theme;

/// One beat's sampling state, living in the tick's background task:
/// both halves compute deltas against the previous beat, so the state
/// must survive across beats. It never touches the UI thread; a beat
/// lands as a `BeatOut` the view reads like a letter.
struct BeatState {
    sampler: Sampler,
    stats: Stats,
    /// niri's last good answer: a request that fails is one beat with
    /// no news, not a session where every app lost its window
    windows: Vec<niri::NiriWindow>,
}

/// What one beat produced: the table's snapshot and the cards'
/// vitals. Plain data, shipped across the executor boundary.
struct BeatOut {
    snap: Snapshot,
    vitals: Vitals,
    cores: Vec<f32>,
    /// whether niri has this process's own window inside the tiling
    /// layout: the titlebar's fold reads it
    niri_tiled: bool,
}

impl BeatState {
    fn new() -> Self {
        Self {
            sampler: Sampler::new(),
            stats: Stats::new(),
            windows: Vec::new(),
        }
    }

    fn run(&mut self) -> BeatOut {
        let windows = match niri::windows() {
            Ok(windows) => {
                self.windows = windows.clone();
                windows
            }
            Err(err) => {
                log::debug!("niri join unavailable this beat: {err:#}");
                self.windows.clone()
            }
        };
        let niri_tiled = windows
            .iter()
            .any(|w| w.pid == Some(std::process::id()) && w.is_floating == Some(false));
        let snap = self.sampler.beat(&windows);
        let (vitals, cores) = self.stats.beat();
        BeatOut {
            snap,
            vitals,
            cores,
            niri_tiled,
        }
    }
}

/// A card sparkline's window: forty seconds of the recent past.
const CARD_HIST: usize = 40;

/// The vitals cards' sparkline height; the rows whisper at theirs.
const CARD_SPARK_H: f32 = 18.;

/// The row spark's height: a strip at the cpu cell's bottom, clear
/// of the digits above it.
const ROW_SPARK_H: f32 = 8.;

/// The cpu card spans two columns, so its sparkline carries twice
/// the window to keep the bars from going fat. Beside a battery card it
/// is one column wide, and shows the last CARD_HIST of it.
const CPU_HIST: usize = 80;

/// The battery's time left averages the power over this many beats (a
/// minute), since the kernel's reading jumps from one second to the
/// next, and waits for half of them before it guesses.
const POWER_WINDOW: usize = 60;

/// The pressure card's rows in display order: (label, psi slot).
const PSI_ROWS: [(&str, usize); 3] = [("cpu", 0), ("mem", 1), ("io", 2)];

/// A group's disk suffix appears at or above this throughput; below
/// it the identity line stays quiet.
const DISK_SUFFIX_AT: u64 = 100 * 1024;

/// The table's columns, one spec for the header and the rows: the
/// same builder shapes both, so a value cannot drift off its title.
/// NAME is the flex column; the rest are fixed and right-set.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Col {
    Name,
    Pid,
    Cpu,
    Mem,
}

const COLS: [Col; 4] = [Col::Name, Col::Pid, Col::Cpu, Col::Mem];

impl Col {
    fn label(self) -> &'static str {
        match self {
            Col::Name => "NAME",
            Col::Pid => "PID",
            Col::Cpu => "CPU%",
            Col::Mem => "MEM",
        }
    }

    /// None: the column flexes (NAME); Some: fixed pixels.
    fn width(self) -> Option<f32> {
        match self {
            Col::Name => None,
            Col::Pid => Some(88.),
            Col::Cpu => Some(72.),
            Col::Mem => Some(104.),
        }
    }

    fn right(self) -> bool {
        !matches!(self, Col::Name)
    }

    fn key(self) -> SortKey {
        match self {
            Col::Name => SortKey::Name,
            Col::Pid => SortKey::Pid,
            Col::Cpu => SortKey::Cpu,
            Col::Mem => SortKey::Mem,
        }
    }
}

/// The vitals cards that open a drop-down.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Card {
    Cores,
    Gpu,
    Battery,
    Mem,
    Disks,
    Drives,
    Nets,
}

impl Card {
    const ALL: [Card; 7] = [
        Card::Cores,
        Card::Gpu,
        Card::Battery,
        Card::Mem,
        Card::Disks,
        Card::Drives,
        Card::Nets,
    ];

    /// Its name in the state file.
    fn name(self) -> &'static str {
        match self {
            Card::Cores => "cores",
            Card::Gpu => "gpu",
            Card::Battery => "battery",
            Card::Mem => "memory",
            Card::Disks => "disks",
            Card::Drives => "drives",
            Card::Nets => "network",
        }
    }
}

/// What the details panel is about.
#[derive(Clone, PartialEq, Debug)]
enum Target {
    Process(u32),
    /// An app, by its group key.
    App(String),
}

/// The open details panel.
struct OpenDetail {
    target: Target,
    /// The process last read: for an app, its main one. None until the
    /// first read lands.
    read: Option<Detail>,
    /// It ended while the panel was open. What was read stays.
    ended: bool,
}

/// One visible line: an app's row (with its fold state), one of its
/// members when unfolded, or the background summary.
enum Item {
    Group {
        index: usize,
        key: String,
        open: bool,
        dim: bool,
    },
    Member {
        group: usize,
        member: usize,
    },
    BgSummary {
        open: bool,
        count: usize,
        cpu: f32,
        mem: u64,
    },
}

pub(crate) struct MonitorView {
    history: Vec<f32>,
    vitals: Vitals,
    /// The cards' own windows: disk and network throughput, recent
    /// past, for their sparklines. The temperature joins only while a
    /// sensor exists, the runnable count because its burstiness is
    /// the story the instant count can't tell.
    disk_hist: Vec<f32>,
    net_hist: Vec<f32>,
    temp_hist: Vec<f32>,
    procs_hist: Vec<f32>,
    /// How busy the busiest graphics card was, in percent.
    gpu_hist: Vec<f32>,
    /// Memory usage in percent, the mem card's sparkline: a fixed
    /// 0-100 scale, since memory's moves are too small for
    /// peak-scaling to tell the truth about.
    mem_hist: Vec<f32>,
    /// Per-core usage from the last beat, shown when the CPU card
    /// opens.
    core_usage: Vec<f32>,
    /// The batteries' power in watts: the card's sparkline, and the
    /// minute the time left averages. Both start over when the battery
    /// starts or stops charging.
    power_hist: Vec<f32>,
    power_window: Vec<f32>,
    power_state: Option<kuma_platform::battery::State>,
    /// The cards whose drop-downs are open.
    open_cards: HashSet<Card>,
    swap_used: u64,
    swap_total: u64,
    /// The app groups, persistent across beats: existing groups keep
    /// their position, the dead drop out, first-seen apps join at the
    /// tail, and only a header click reorders any of it.
    groups: Vec<AppGroup>,
    /// Each group's recent cpu, one sample per beat, keyed by the
    /// group key: the spark behind the row's name. Rings die with
    /// their group, so the map never gathers dead keys.
    group_hists: HashMap<String, Vec<f32>>,
    /// Which app groups are unfolded, keyed by the group key so the
    /// state survives the members churning underneath it.
    expanded_apps: HashSet<String>,
    show_background: bool,
    sort: SortKey,
    /// Biggest (or last) first. Clicking the active column flips it.
    sort_down: bool,
    mem_used: u64,
    mem_total: u64,
    palette_beat: kuma_platform::palette::Beat,
    scroll: UniformListScrollHandle,
    /// The table's filter: plain typing lands here, escape clears,
    /// an empty string is no filter at all.
    filter: String,
    /// What an input method is composing after the filter (#210).
    composing: Option<String>,
    /// The row the user last copied: its name and when, so the
    /// footer can confirm the copy for a couple of seconds.
    copied_flash: Option<(String, Instant)>,
    /// The keyboard cursor: which visible row the kill keys aim at,
    /// as an index into the same item list the render walks. None
    /// until the first arrow press or row click, so a window nobody
    /// has steered in wears no highlight.
    cursor: Option<usize>,
    /// What the cursor was put on: the cursor follows it when the
    /// rows move, and the kill keys act only while it is still the
    /// row under the cursor.
    aimed: Option<Target>,
    /// The drives and their health. Empty hides their card.
    drives: Vec<Drive>,
    /// The drive whose self-test is waiting for the password.
    test_asked: Option<String>,
    /// The drive whose self-test didn't start, and why.
    test_refused: Option<(String, String)>,
    /// The details of the row last aimed at, while open.
    detail: Option<OpenDetail>,
    /// The pid one SIGTERM already went to from the kill key: a
    /// second kill key on the same row means it has not closed yet,
    /// and arms the SIGKILL card instead.
    sigterm_pid: Option<u32>,
    /// That process, held by a pidfd from before the SIGTERM: the
    /// SIGKILL goes to it and to nothing else, even if it has ended
    /// and its pid been given to a newcomer since.
    sigterm_fd: Option<std::sync::Arc<std::os::fd::OwnedFd>>,
    /// The armed SIGKILL: the row's name and pid, shown in a card
    /// above the footer; enter seals it, any other key unwinds it.
    kill_confirm: Option<(String, u32)>,
    /// The last kill action's line, and when, so the footer can
    /// confirm the signal for a couple of seconds (same shape as
    /// copied_flash; a beat re-renders every second, so the line
    /// retires itself).
    signal_flash: Option<(String, Instant)>,
    /// A sort restored from the state file waits for the first
    /// merged table to apply to: the order only moves on the user's
    /// say-so, and this is that say-so arriving from last launch.
    pending_sort: bool,
    /// Where the view's knobs persist. None (no config dir) leaves
    /// both halves dark: nothing loads, nothing saves. Tests point
    /// it at a scratch file.
    state_path: Option<PathBuf>,
    /// The state file as it was read, so a save keeps what a newer
    /// version wrote.
    loaded_state: kuma_platform::config::Loaded,
    /// Whether niri has this process's own window inside the tiling
    /// layout: the titlebar folds on it. niri's xdg tiled states are
    /// a CSD hint, not a tiling signal, so the IPC is the only voice
    niri_tiled: bool,
    focus: FocusHandle,
    /// The last beat that reached the state: an equal beat applies
    /// nothing, so an idle machine stops repainting once a second.
    last_beat: Option<Snapshot>,
    /// The last vitals that reached the state, beside the snapshot:
    /// the gate compares both, or a moving temperature or load
    /// average would never repaint again on an otherwise idle
    /// machine.
    last_vitals: Option<Vitals>,
    /// A knob save is queued behind the debounce clock: a filter
    /// edit is a keystroke stream, and a create + fsync + rename per
    /// keystroke stalled the paint under exactly the IO pressure
    /// this window is open to watch.
    save_pending: bool,
    /// The groups and rings as Arc snapshots for the render closure:
    /// the uniform list's items closure is 'static, and a per-render
    /// deep clone of the whole table was its price. Refreshed by
    /// `refresh_snapshots` wherever the sources mutate.
    groups_snap: Arc<Vec<AppGroup>>,
    hists_snap: Arc<HashMap<String, Vec<f32>>>,
    /// Set by every paint, cleared by every notified beat: the
    /// repaint gate. An occluded surface stops paying for repaints
    /// it cannot show; sampling never stops, so the rings stay
    /// continuous for when it returns.
    painted: bool,
}

impl MonitorView {
    pub(crate) fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        // the window surface must opt into alpha before anything
        // paints, and subpixel AA is wrong over a translucent
        // background (kuma-term/src/view.rs, same stack)
        window.set_background_appearance(gpui::WindowBackgroundAppearance::Transparent);
        // the titlebar trims its buttons to this: worth a line in the
        // log when a button the user expects is missing
        log::info!("window controls: {:?}", window.window_controls());
        // the filter rides the window's focus: the view takes it at
        // birth and nothing in the table steals it, so plain typing
        // always lands in the buffer
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        // the view's knobs outlive the window: the state file under
        // ~/.config (Koguma's shape) carries the sort and the filter
        // across launches. A missing or unreadable file is a first
        // launch, not an error; a malformed line dies quietly so a
        // future key cannot break an older reader.
        let state_path = Self::state_path();
        let text = state_path
            .as_deref()
            .and_then(kuma_platform::config::read)
            .unwrap_or_default();
        let saved = parse_state(&text);
        let sort = saved.sort.unwrap_or(SortKey::Cpu);
        let mut view = Self {
            history: Vec::new(),
            vitals: Vitals::default(),
            disk_hist: Vec::new(),
            net_hist: Vec::new(),
            temp_hist: Vec::new(),
            procs_hist: Vec::new(),
            gpu_hist: Vec::new(),
            mem_hist: Vec::new(),
            core_usage: Vec::new(),
            power_hist: Vec::new(),
            power_window: Vec::new(),
            power_state: None,
            open_cards: saved.cards,
            swap_used: 0,
            swap_total: 0,
            groups: Vec::new(),
            group_hists: HashMap::new(),
            expanded_apps: saved.unfolded,
            show_background: saved.background,
            sort,
            sort_down: saved.down.unwrap_or(sort.sorts_down()),
            mem_used: 0,
            mem_total: 0,
            palette_beat: kuma_platform::palette::Beat::new(),
            scroll: UniformListScrollHandle::new(),
            filter: saved.filter,
            composing: None,
            copied_flash: None,
            cursor: None,
            aimed: None,
            drives: Vec::new(),
            test_asked: None,
            test_refused: None,
            detail: None,
            sigterm_pid: None,
            sigterm_fd: None,
            kill_confirm: None,
            signal_flash: None,
            pending_sort: saved.sort.is_some(),
            state_path,
            loaded_state: Default::default(),
            // the fold's niri half, seeded: a window is not in niri's
            // list until it maps, so until the first beat the best
            // answer is "tiled while niri is there"; niri tiles at
            // birth. The beat's own answer replaces it
            niri_tiled: kuma_platform::niri::own_windows().is_ok(),
            focus,
            last_beat: None,
            last_vitals: None,
            save_pending: false,
            groups_snap: Arc::new(Vec::new()),
            hists_snap: Arc::new(HashMap::new()),
            painted: true,
        };
        view.loaded_state = kuma_platform::config::Loaded::new(&text, view.state_records());
        view.sync_palette();
        // a change made in the half second before closing still lands:
        // the debounce's task dies with the view, so quitting and the
        // view's release both flush a pending save
        cx.on_app_quit(|view: &mut Self, _| {
            view.flush_save();
            async {}
        })
        .detach();
        cx.on_release(|view: &mut Self, _| view.flush_save())
            .detach();

        // The tick: sample in the background, land on the UI thread,
        // wait a second, again. The bar's loop shape (kuma-shell/src/
        // bar.rs): update-or-die, then the executor's timer. The
        // sampling itself lives OFF the UI thread: a beat's reads
        // (niri's socket under its timeout, the /proc walks, the
        // statm round) must never stall a paint, whatever the
        // machine is doing to the disk. A beat's failures degrade
        // that beat, not the loop: the sampler keeps its deltas, the
        // niri join drops to None for a beat and comes back.
        let mut beat = BeatState::new();
        cx.spawn(async move |this, cx| {
            loop {
                // ownership ping-pongs through the pool: the state
                // comes back with its deltas intact
                let (next, out) = cx
                    .background_executor()
                    .spawn(async move {
                        let out = beat.run();
                        (beat, out)
                    })
                    .await;
                beat = next;
                let alive = this
                    .update(cx, |this, cx| {
                        this.apply_beat(out, cx);
                    })
                    .is_ok();
                if !alive {
                    break;
                }
                cx.background_executor().timer(Duration::from_secs(1)).await;
            }
        })
        .detach();

        // the drives' health moves in hours, so it has a slow beat of
        // its own, quicker only while a self-test counts down
        cx.spawn(async move |this, cx| {
            loop {
                let read = cx
                    .background_executor()
                    .spawn(async { drives::read() })
                    .await;
                let Ok(testing) = this.update(cx, |this, cx| this.take_drives(read, cx)) else {
                    break;
                };
                for _ in 0..if testing { 1 } else { 12 } {
                    cx.background_executor().timer(Duration::from_secs(5)).await;
                    // one just started: don't sit out the long wait
                    if this.read_with(cx, |this, _| this.testing()).unwrap_or(true) {
                        break;
                    }
                }
            }
        })
        .detach();
        view
    }

    /// The shell's palette handshake: apply when the file's mtime
    /// moved (wallpaper changed, accent picked); a vanished file
    /// reverts to the built-ins once.
    fn sync_palette(&mut self) {
        if !self.palette_beat.changed() {
            return;
        }
        theme::apply_palette(&read_palette());
    }

    fn apply_beat(&mut self, out: BeatOut, cx: &mut Context<Self>) {
        self.sync_palette();
        self.niri_tiled = out.niri_tiled;
        // an idle process can still change its state or folder, so this
        // does not wait for a beat that differs; nobody sees it while
        // the window is hidden
        if self.painted {
            self.load_detail(cx);
        }
        // an equal beat applies nothing: the table, the rings, and
        // the repaint are all skipped, so an idle machine stops
        // repainting once a second. Vitals ride the same gate: a
        // snapshot-only compare let a moving temperature or load
        // average freeze on an otherwise idle machine
        if self.last_beat.as_ref() == Some(&out.snap)
            && self.last_vitals.as_ref() == Some(&out.vitals)
        {
            return;
        }
        self.last_beat = Some(out.snap.clone());
        self.last_vitals = Some(out.vitals.clone());
        self.apply_snapshot(out.snap, out.vitals, out.cores);
        // the repaint gate: an occluded surface drops the beat
        // instead of queueing a paint nobody can see (sampling never
        // stops, so the rings stay continuous for when it returns)
        if self.painted {
            self.painted = false;
            cx.notify();
        }
    }

    /// Land a beat. Values move in place; the order only moves when
    /// the user clicks a header. A table that reshuffles every second
    /// cannot be read, and a hog announces itself by its number, not
    /// by jumping rows.
    fn apply_snapshot(&mut self, snap: Snapshot, vitals: Vitals, cores: Vec<f32>) {
        if !snap.rows.is_empty() {
            sample::merge_groups(&mut self.groups, snap.rows);
            // the rows' rings: one cpu sample per beat, behind each
            // name. Rings of groups the merge dropped die here too.
            for group in &self.groups {
                push_hist(
                    self.group_hists.entry(group.key.clone()).or_default(),
                    group.cpu,
                    CARD_HIST,
                );
            }
            let live: HashSet<&str> = self.groups.iter().map(|g| g.key.as_str()).collect();
            self.group_hists
                .retain(|key, _| live.contains(key.as_str()));
            // unfolded state dies with its group too, like the rings:
            // without this the set gathers the keys of every app ever
            // expanded, forever
            self.expanded_apps.retain(|key| live.contains(key.as_str()));
            // a restored sort applies once, to the first table there
            // is to sort: from here the order only moves on the
            // user's say-so, like any other launch
            if self.pending_sort {
                self.pending_sort = false;
                sample::sort_groups(&mut self.groups, self.sort, self.sort_down);
            }
            self.follow_aim();
        }

        push_hist(&mut self.history, snap.cpu_total, CPU_HIST);
        self.mem_used = snap.mem_used;
        self.mem_total = snap.mem_total;
        self.swap_used = snap.swap_used;
        self.swap_total = snap.swap_total;
        push_hist(
            &mut self.disk_hist,
            (vitals.io_read + vitals.io_write) as f32,
            CARD_HIST,
        );
        push_hist(
            &mut self.net_hist,
            (vitals.net_rx + vitals.net_tx) as f32,
            CARD_HIST,
        );
        if let Some(temp) = vitals.cpu_temp {
            push_hist(&mut self.temp_hist, temp, CARD_HIST);
        }
        push_hist(&mut self.procs_hist, vitals.procs_running as f32, CARD_HIST);
        if !vitals.gpus.is_empty() {
            let busy = gpu::busiest(&vitals.gpus).map_or(0., |(_, reading)| reading.busy);
            push_hist(&mut self.gpu_hist, busy, CARD_HIST);
        }
        let mem_pct_now = if snap.mem_total > 0 {
            snap.mem_used as f32 / snap.mem_total as f32 * 100.
        } else {
            0.
        };
        push_hist(&mut self.mem_hist, mem_pct_now, CARD_HIST);
        self.push_power(&vitals.batteries);
        self.vitals = vitals;
        if !cores.is_empty() {
            self.core_usage = cores;
        }
        self.refresh_snapshots();
    }

    /// Re-stamp the render's Arc snapshots after any mutation of the
    /// table or its rings: the render closure is 'static and used to
    /// pay a full deep clone of both per frame instead.
    fn refresh_snapshots(&mut self) {
        self.groups_snap = Arc::new(self.groups.clone());
        self.hists_snap = Arc::new(self.group_hists.clone());
    }

    /// Sort by a column, or flip the one already sorted by.
    fn set_sort(&mut self, key: SortKey, cx: &mut Context<Self>) {
        self.sort_down = if self.sort == key {
            !self.sort_down
        } else {
            key.sorts_down()
        };
        self.sort = key;
        sample::sort_groups(&mut self.groups, key, self.sort_down);
        self.save_state();
        self.refresh_snapshots();
        cx.notify();
    }

    /// Open or close a card's drop-down.
    fn toggle_card(&mut self, card: Card, cx: &mut Context<Self>) {
        if !self.open_cards.remove(&card) {
            self.open_cards.insert(card);
        }
        self.save_soon(cx);
        cx.notify();
    }

    // ---------- the state file ----------

    /// Where the view's knobs persist: one tiny key=value file under
    /// the config dir, Koguma's shape (browser.rs `state_path`), spoken
    /// in the same dialect so a reader meets one convention. The
    /// location is the platform's (config::state_file). Not a settings
    /// system, just the knobs you set once and expect to keep.
    fn state_path() -> Option<PathBuf> {
        kuma_platform::config::state_file("kuma-monitor")
    }

    /// The knobs' text, one line each. An unfolded app gets a line of
    /// its own, since its name may hold any character. The filter goes
    /// in whole (it can hold an equals sign; the grammar's split at the
    /// first `=` keeps the value's tail). The render is the platform's,
    /// the keys are this app's.
    fn state_text(&self) -> String {
        self.loaded_state.render(&self.state_records(), |_| false)
    }

    fn state_records(&self) -> Vec<(String, String)> {
        let cards: Vec<&str> = Card::ALL
            .into_iter()
            .filter(|card| self.open_cards.contains(card))
            .map(Card::name)
            .collect();
        let cards = cards.join(",");
        let mut unfolded: Vec<&str> = self.expanded_apps.iter().map(String::as_str).collect();
        unfolded.sort_unstable();
        let mut records = vec![
            ("sort", self.sort.name()),
            ("direction", if self.sort_down { "down" } else { "up" }),
            ("filter", self.filter.as_str()),
            ("cards", cards.as_str()),
            (
                "background",
                if self.show_background {
                    "open"
                } else {
                    "closed"
                },
            ),
        ];
        records.extend(unfolded.into_iter().map(|key| ("unfolded", key)));
        records
            .into_iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect()
    }

    /// The knobs land through the platform's atomic write: one
    /// rename, the bytes fsynced first, the record 0600. A crash
    /// mid-write tears the temp file, never the state the next
    /// launch restores from.
    fn save_state(&mut self) {
        let Some(path) = &self.state_path else {
            return;
        };
        let text = self.state_text();
        match kuma_platform::files::write_atomic(path, text.as_bytes()) {
            Ok(()) => self.loaded_state.saved(&text, self.state_records()),
            Err(err) => log::error!("save state: {err}"),
        }
    }

    /// The knobs' save, debounced: typing pays the fsync once per
    /// half second of quiet instead of once per keystroke, and a
    /// crash inside the window costs the tail of the filter text,
    /// which the next launch's typing regenerates. Coalesced by a
    /// flag, not a handle: extra wakeups see the queue empty.
    /// Save now if a save is waiting.
    fn flush_save(&mut self) {
        if std::mem::take(&mut self.save_pending) {
            self.save_state();
        }
    }

    fn save_soon(&mut self, cx: &mut Context<Self>) {
        self.save_pending = true;
        kuma_platform::app::debounce(
            cx,
            std::time::Duration::from_millis(500),
            |this| &mut this.save_pending,
            |this| this.save_state(),
        );
    }

    // ---------- the drives ----------

    /// Land one read of the drives. Returns whether a self-test runs.
    fn take_drives(&mut self, read: zbus::Result<Vec<Drive>>, cx: &mut Context<Self>) -> bool {
        // old health is worse than none, so a failed read clears it
        let drives = read.unwrap_or_else(|err| {
            log::info!("the drives' health could not be read: {err}");
            Vec::new()
        });
        if self.drives != drives {
            self.drives = drives;
            cx.notify();
        }
        self.testing()
    }

    fn testing(&self) -> bool {
        self.drives.iter().any(|drive| {
            drive
                .report
                .as_ref()
                .is_some_and(|report| matches!(report.test, drives::Test::Running { .. }))
        })
    }

    /// Start one drive's self-test. udisks2 asks for the password.
    fn start_test(&mut self, path: String, kind: drives::Kind, cx: &mut Context<Self>) {
        if self.test_asked.is_some() {
            return;
        }
        self.test_asked = Some(path.clone());
        self.test_refused = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let drive = path.clone();
            let (started, read) = cx
                .background_executor()
                .spawn(async move {
                    let started = drives::start_test(&drive, kind);
                    (started, drives::read())
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.test_asked = None;
                // a password not given is an answer, not a failure
                if let Err(why) = started {
                    this.test_refused = Some((path, why));
                }
                this.take_drives(read, cx);
                cx.notify();
            });
        })
        .detach();
    }

    // ---------- the details panel ----------

    /// Aim the cursor at a row. An open panel follows it.
    fn aim(&mut self, ix: usize, cx: &mut Context<Self>) {
        // a click elsewhere unwinds an armed SIGKILL: the card must
        // never point at a row the user has moved away from
        if self.cursor != Some(ix) {
            self.kill_confirm = None;
        }
        self.cursor = Some(ix);
        self.aimed = self.cursor_target();
        if self.detail.is_some() {
            self.open_detail(cx);
        }
        cx.notify();
    }

    /// What the cursor's row is about. The background summary is about
    /// no process in particular.
    fn cursor_target(&self) -> Option<Target> {
        let item = self.visible_items().into_iter().nth(self.cursor?)?;
        self.item_target(item)
    }

    fn item_target(&self, item: Item) -> Option<Target> {
        match item {
            Item::Group { key, .. } => Some(Target::App(key)),
            Item::Member { group, member } => {
                let row = self.groups.get(group)?.members.get(member)?;
                Some(Target::Process(row.pid))
            }
            Item::BgSummary { .. } => None,
        }
    }

    /// Move the cursor to where its row went after the table changed.
    /// A row that is gone takes the cursor with it, so nothing is aimed
    /// at whatever moved into its place.
    fn follow_aim(&mut self) {
        let Some(aimed) = self.aimed.clone() else {
            return;
        };
        let found = self
            .visible_items()
            .into_iter()
            .position(|item| self.item_target(item).as_ref() == Some(&aimed));
        if found.is_none() {
            self.aimed = None;
        }
        self.cursor = found;
    }

    /// Show the cursor row's details. The panel stays as it was on a
    /// row without any.
    fn open_detail(&mut self, cx: &mut Context<Self>) {
        let Some(target) = self.cursor_target() else {
            return;
        };
        if self
            .detail
            .as_ref()
            .is_some_and(|open| open.target == target)
        {
            return;
        }
        self.detail = Some(OpenDetail {
            target,
            read: None,
            ended: false,
        });
        self.load_detail(cx);
        cx.notify();
    }

    /// Enter: open the cursor row's details, or close them.
    fn toggle_detail(&mut self, cx: &mut Context<Self>) {
        let target = self.cursor_target();
        if self.detail.is_some()
            && (target.is_none()
                || self.detail.as_ref().map(|open| &open.target) == target.as_ref())
        {
            self.detail = None;
            cx.notify();
        } else {
            self.open_detail(cx);
        }
    }

    /// The panel takes its room from the table, and grows when its
    /// first read lands: keep the row it is about in view.
    fn keep_cursor_in_view(&self) {
        if let Some(ix) = self.cursor {
            self.scroll.scroll_to_item(ix, ScrollStrategy::Center);
        }
    }

    /// The process behind a target: an app's is the one with the
    /// window, or the one with the lowest pid.
    fn target_pid(&self, target: &Target) -> Option<u32> {
        match target {
            Target::Process(pid) => Some(*pid),
            Target::App(key) => {
                let group = self.groups.iter().find(|group| &group.key == key)?;
                group
                    .members
                    .iter()
                    .find(|row| row.window.is_some())
                    .or(group.members.first())
                    .map(|row| row.pid)
            }
        }
    }

    /// Read the open target's process, off the UI thread.
    fn load_detail(&mut self, cx: &mut Context<Self>) {
        let Some(target) = self.detail.as_ref().map(|open| open.target.clone()) else {
            return;
        };
        let pid = self.target_pid(&target);
        cx.spawn(async move |this, cx| {
            let read = cx
                .background_executor()
                .spawn(async move { pid.and_then(detail::read) })
                .await;
            let _ = this.update(cx, |this, cx| {
                // the panel may have closed or moved on meanwhile
                let Some(open) = this.detail.as_mut().filter(|open| open.target == target) else {
                    return;
                };
                let first = open.read.is_none() && !open.ended;
                if land_detail(open, read) {
                    if first {
                        this.keep_cursor_in_view();
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }

    // ---------- the kill path ----------

    /// The cursor row's process, if the cursor sits on a member row
    /// (the pid the row carries): group headers and the background
    /// summary are folds and sums, and the kill key reads through
    /// them as nothing to aim at.
    fn cursor_row(&self) -> Option<&ProcRow> {
        let item = self.visible_items().into_iter().nth(self.cursor?)?;
        match item {
            Item::Member { group, member } => {
                self.groups.get(group).and_then(|g| g.members.get(member))
            }
            _ => None,
        }
    }

    /// The arrows walk the visible rows, wrapping at the ends; the
    /// list scrolls the cursor back into view. Nothing armed, no
    /// kill: just the aiming.
    fn move_cursor(&mut self, down: bool, cx: &mut Context<Self>) {
        let count = self.visible_items().len();
        if count == 0 {
            self.cursor = None;
            self.aimed = None;
            cx.notify();
            return;
        }
        let step = if down { 1 } else { count - 1 };
        self.cursor = Some(match self.cursor {
            None if down => 0,
            None => count - 1,
            Some(ix) => (ix + step) % count,
        });
        self.aimed = self.cursor_target();
        self.scroll
            .scroll_to_item(self.cursor.unwrap(), ScrollStrategy::Center);
        if self.detail.is_some() {
            self.open_detail(cx);
        }
        cx.notify();
    }

    /// The kill key on the cursor row. First press: one SIGTERM, the
    /// polite ask, which most apps answer by exiting and saving.
    /// The same row a second time means it has not closed yet, so
    /// that press arms the SIGKILL card instead: nothing dies on a
    /// second keypress without a yes.
    fn kill_key(&mut self, cx: &mut Context<Self>) {
        // only the process the cursor was put on: a row that moved in
        // under it since (the aimed one ended, or the table was sorted
        // or filtered) is never signalled
        if self.aimed.is_none() || self.cursor_target() != self.aimed {
            self.follow_aim();
            cx.notify();
            return;
        }
        let Some(row) = self.cursor_row() else {
            return;
        };
        let (pid, name) = (row.pid, member_lead(row));
        if self.sigterm_pid == Some(pid) {
            self.kill_confirm = Some((name, pid));
            cx.notify();
            return;
        }
        let fd = pidfd_open(pid).map(std::sync::Arc::new);
        let line = send_signal(fd.as_deref(), pid, libc::SIGTERM, name);
        self.signal_flash = Some((line, Instant::now()));
        self.sigterm_pid = Some(pid);
        self.sigterm_fd = fd;
        cx.notify();
    }

    /// The card's yes: SIGKILL to the armed pid, the flash line to
    /// say so. The arm drops whatever the answer was.
    fn confirm_sigkill(&mut self, cx: &mut Context<Self>) {
        if let Some((name, pid)) = self.kill_confirm.take() {
            let fd = self
                .sigterm_fd
                .as_deref()
                .filter(|_| self.sigterm_pid == Some(pid));
            self.signal_flash = Some((send_signal(fd, pid, libc::SIGKILL, name), Instant::now()));
        }
        self.sigterm_pid = None;
        self.sigterm_fd = None;
        cx.notify();
    }

    /// The table's rows for the current beat: apps first, then the
    /// background summary, then the unfolded background groups, each
    /// keeping the groups' sorted order. With a filter active, a
    /// group matched by name shows whole (its expand state still
    /// decides the members), a group matched through a member or pid
    /// pulls its header along and shows just the matches, and
    /// matching background groups surface past the fold. The
    /// summary itself obeys the same hide rule: it shows only when
    /// the filter found something in the background (it is then the
    /// surfaced rows' fold header), and its sums stay machine-wide
    /// whenever it shows.
    fn visible_items(&self) -> Vec<Item> {
        let q = self.filter.to_lowercase();
        let filtering = !q.is_empty();
        let mut items: Vec<Item> = Vec::new();
        let mut background: Vec<(usize, Option<GroupHit>)> = Vec::new();
        for (index, group) in self.groups.iter().enumerate() {
            let hit = if filtering {
                sample::match_group(group, &q)
            } else {
                Some(GroupHit::All)
            };
            if group.background {
                background.push((index, hit));
                continue;
            }
            if let Some(hit) = hit {
                push_group_rows(
                    &mut items,
                    &self.groups,
                    index,
                    &hit,
                    false,
                    &self.expanded_apps,
                );
            }
        }
        let bg_count: usize = background
            .iter()
            .map(|(index, _)| self.groups[*index].members.len())
            .sum();
        let bg_cpu: f32 = background
            .iter()
            .map(|(index, _)| {
                self.groups[*index]
                    .members
                    .iter()
                    .map(|row| row.cpu)
                    .sum::<f32>()
            })
            .sum();
        let bg_mem: u64 = background
            .iter()
            .map(|(index, _)| {
                self.groups[*index]
                    .members
                    .iter()
                    .map(|row| row.mem)
                    .sum::<u64>()
            })
            .sum();
        // the summary is a table row like any other: with a filter
        // active it shows only when the filter found something in
        // the background, and then the miss line in render can
        // speak; unfiltered, it always shows
        let bg_matches = background.iter().any(|(_, hit)| hit.is_some());
        if !background.is_empty() && (!filtering || bg_matches) {
            items.push(Item::BgSummary {
                open: self.show_background,
                count: bg_count,
                cpu: bg_cpu,
                mem: bg_mem,
            });
        }
        for (index, hit) in &background {
            let surfaced = if filtering {
                hit.is_some()
            } else {
                self.show_background
            };
            if surfaced {
                push_group_rows(
                    &mut items,
                    &self.groups,
                    *index,
                    hit.as_ref().unwrap_or(&GroupHit::All),
                    true,
                    &self.expanded_apps,
                );
            }
        }
        items
    }

    /// The filter buffer takes the window's plain typing: printable
    /// keys ride key_char, backspace pops, escape clears. Anything
    /// with a modifier held is not typing. Returns whether the
    /// buffer changed, so a stray keystroke spends no repaint.
    fn filter_key(&mut self, keystroke: &Keystroke) -> bool {
        let modifiers = &keystroke.modifiers;
        match keystroke.key.as_str() {
            "escape" => {
                if self.filter.is_empty() {
                    false
                } else {
                    self.filter.clear();
                    true
                }
            }
            "backspace" => self.filter.pop().is_some(),
            _ => {
                if modifiers.control || modifiers.alt || modifiers.platform || modifiers.function {
                    return false;
                }
                match keystroke.key_char.as_ref() {
                    Some(ch) => {
                        self.filter.push_str(ch);
                        true
                    }
                    None => false,
                }
            }
        }
    }
}

impl kuma_platform::ime::ImeField for MonitorView {
    fn ime_state(&self, _cx: &App) -> Option<kuma_platform::ime::ImeState> {
        Some(kuma_platform::ime::ImeState {
            before: self.filter.clone(),
            after: String::new(),
            composing: self.composing.clone(),
        })
    }

    fn ime_edit(
        &mut self,
        edit: kuma_platform::ime::ImeEdit,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match edit {
            kuma_platform::ime::ImeEdit::Compose(next) => self.composing = next,
            kuma_platform::ime::ImeEdit::Commit(text) => {
                self.filter.push_str(&text);
                self.save_soon(cx);
            }
        }
    }
}

impl Render for MonitorView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // background alpha: the focused window shows the most
        // wallpaper, inactive windows dim toward solid for contrast
        // (kuma-term/src/view.rs). Picked here because render is the
        // one place that sees the window; a focus flip repaints on
        // the next beat at the latest.
        theme::set_window_opacity(if window.is_window_active() {
            theme::BG_OPACITY_FOCUSED
        } else {
            theme::BG_OPACITY_UNFOCUSED
        });
        let cpu_now = self.history.last().copied().unwrap_or(0.);
        let this = cx.weak_entity();
        // the table's rows for this beat: the filter decides what hides
        let items = self.visible_items();
        let filtering = !self.filter.is_empty();
        let count = items.len();
        let total_procs: usize = self.groups.iter().map(|group| group.members.len()).sum();
        // the 'static list closure moves these in: Arc snapshots, not
        // a per-render deep clone of the whole table
        let groups = self.groups_snap.clone();
        let group_hists = self.hists_snap.clone();
        let cursor = self.cursor;
        self.painted = true;
        let this2 = this.clone();

        div()
            .size_full()
            .flex()
            .flex_col()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                // the armed card eats the keyboard first: enter seals
                // the SIGKILL, any other key unwinds the arm so it
                // cannot outlive its moment
                if this.kill_confirm.is_some() {
                    match event.keystroke.key.as_str() {
                        "enter" => this.confirm_sigkill(cx),
                        _ => {
                            this.kill_confirm = None;
                            cx.notify();
                        }
                    }
                    // the key only unwinds the arm: gpui would type it
                    // into the filter through the input method's handler
                    cx.stop_propagation();
                    return;
                }
                match event.keystroke.key.as_str() {
                    "enter" if !event.keystroke.modifiers.modified() => {
                        this.toggle_detail(cx);
                        return;
                    }
                    "escape" if this.detail.is_some() => {
                        this.detail = None;
                        cx.notify();
                        return;
                    }
                    "up" | "down" => {
                        this.move_cursor(event.keystroke.key == "down", cx);
                        return;
                    }
                    // ctrl+k, not plain k: plain typing is the
                    // filter's, and a process monitor that killed
                    // what you meant to search for would be a trap
                    "k" if event.keystroke.modifiers.control => {
                        this.kill_key(cx);
                        return;
                    }
                    _ => {}
                }
                if this.filter_key(&event.keystroke) {
                    // typed here, so gpui doesn't type it again through
                    // the input method's handler
                    cx.stop_propagation();
                    this.save_soon(cx);
                    cx.notify();
                }
            }))
            .bg(theme::bg())
            .text_color(theme::text())
            .text_size(px(13.))
            .children(
                // the CSD bar: the platform's behavior, the monitor's
                // colors. It folds away while the window is tiled: the
                // tile frames the window, and the vitals want the row.
                // niri tells it through the IPC (its xdg tiled states
                // are a CSD hint only); other compositors answer
                // through the states where they send them
                (!(kuma_platform::titlebar::window_is_tiled(window) || self.niri_tiled)).then(
                    || {
                        kuma_platform::titlebar::bar(
                            "Kamuy".into(),
                            window.window_controls(),
                            kuma_platform::titlebar::TitlebarIcons::default(),
                            kuma_platform::titlebar::TitlebarColors {
                                background: theme::surface(),
                                border: theme::border(),
                                title: theme::text_dim(),
                                ink: theme::text_dim(),
                                hover: theme::row_hover(),
                            },
                        )
                    },
                ),
            )
            .child(self.vitals_area(cpu_now, &this))
            .child(
                // the header floats: no rule above or below, its dim
                // text and the row padding do the separating
                div()
                    .flex()
                    .items_center()
                    .px_3()
                    .children(COLS.map(|col| self.header_cell(col, cx))),
            )
            .child(
                // the wrapper is an explicit flex column and the list
                // grows into it: an Auto-sized deferred element is a
                // zero-content div to taffy and paints nothing without
                // a height (the quicklook list's own note)
                div()
                    .flex_1()
                    .overflow_hidden()
                    .px_3()
                    .flex()
                    .flex_col()
                    .child(if filtering && items.is_empty() {
                        // a silent table is never ambiguous
                        div()
                            .py_2()
                            .text_color(theme::text_dim())
                            .child(format!("no processes match \"{}\"", self.filter))
                    } else {
                        div().flex_1().flex().flex_col().child(
                            uniform_list("proc-rows", count, move |range, _, _| {
                                items[range.clone()]
                                    .iter()
                                    .enumerate()
                                    .map(|(offset, item)| {
                                        let ix = range.start + offset;
                                        list_item(item, ix, cursor, &groups, &group_hists, &this2)
                                    })
                                    .collect()
                            })
                            .flex_1()
                            .track_scroll(&self.scroll),
                        )
                    }),
            )
            .children(self.detail_panel())
            // the armed SIGKILL, a card above the footer: the row it
            // would kill named whole, the two keys that answer. Any
            // other key unwound the arm already (the listener), so
            // the card never outlives its moment.
            .children(self.kill_confirm.as_ref().map(|(name, pid)| {
                div()
                    .flex()
                    .items_center()
                    .mx_3()
                    .my_1()
                    .px_2()
                    .py_1()
                    .gap_2()
                    .bg(theme::surface())
                    .border_1()
                    .border_color(theme::accent())
                    .rounded_sm()
                    .text_size(px(11.))
                    .child(
                        div()
                            .flex_1()
                            .truncate()
                            .child(format!("SIGKILL {name} (pid {pid})? it has not closed yet")),
                    )
                    .child(
                        div()
                            .text_color(theme::text_dim())
                            .child("enter confirms \u{b7} any other key steps back"),
                    )
            }))
            .child(self.footer(total_procs))
    }
}

impl MonitorView {
    /// The vitals row: five quiet cards, label over value over
    /// detail. The CPU, MEM, NET and DISK cards are the click
    /// surfaces (each opens a card: the cores detail between rows
    /// one and two, memory's anatomy and the interfaces and disks
    /// below the lattice); the rest read and stay still.
    fn vitals_area(&self, cpu_now: f32, this: &WeakEntity<MonitorView>) -> Div {
        let v = &self.vitals;
        let mem_pct = if self.mem_total > 0 {
            self.mem_used as f64 / self.mem_total as f64
        } else {
            0.
        };

        // -- row one: the processor's story, the cpu card the hero
        // at two columns wide (its sparkline earns the longer window
        // that keeps bars from going fat), temp beside at one. The
        // rows are grids sharing one three-column lattice, so a
        // single-width card is the same width in every row by
        // construction; flex distribution kept drifting by pixels.
        let battery = kuma_platform::battery::total(&v.batteries);
        // the graphics and drives cards add a column, and no height: the
        // table keeps its room. The wide cards fill what is left over
        let has_gpu = !v.gpus.is_empty();
        let has_drives = !self.drives.is_empty();
        let columns: u16 = if has_gpu || has_drives { 4 } else { 3 };
        let cpu_span = columns - 1 - u16::from(has_gpu) - u16::from(battery.is_some());
        let mem_span = columns - 2 - u16::from(has_drives);
        // one column wide, it shows the other cards' window
        let cpu_hist = match cpu_span {
            1 => &self.history[self.history.len().saturating_sub(CARD_HIST)..],
            _ => &self.history[..],
        };
        let cpu_card = self
            .card_base("CPU")
            .col_span(cpu_span)
            .child(
                div()
                    .text_size(px(14.))
                    .truncate()
                    .debug_selector(|| "val-cpu".into())
                    .child(format!("{cpu_now:.1}%")),
            )
            .child(spark(cpu_hist, None, CARD_SPARK_H))
            .child(
                div()
                    .text_size(px(9.))
                    .text_color(theme::text_dim())
                    .truncate()
                    .child({
                        let cores = v.core_count;
                        if cores > 0 {
                            format!("{cores} cores \u{b7} click for each")
                        } else {
                            " ".to_string()
                        }
                    }),
            )
            .id("card-cpu")
            .on_click({
                let this = this.clone();
                move |_, _, app| {
                    let _ = this.update(app, |this, cx| this.toggle_card(Card::Cores, cx));
                }
            })
            .debug_selector(|| "card-cpu".into());

        let temp_card = self
            .card_base("TEMP")
            .child(div().text_size(px(14.)).truncate().child(match v.cpu_temp {
                Some(t) => format!("{t:.1}\u{b0}C"),
                None => "\u{2014}".to_string(),
            }))
            .children(
                (!self.temp_hist.is_empty())
                    .then(|| spark(&self.temp_hist, Some(100.), CARD_SPARK_H)),
            )
            .child(
                div()
                    .text_size(px(9.))
                    .text_color(theme::text_dim())
                    .truncate()
                    .child({
                        match (&v.cpu_temp, self.temp_hist.len() < CARD_HIST) {
                            (Some(_), true) => "warming the sparkline".to_string(),
                            (Some(_), false) => "package sensor".to_string(),
                            (None, _) => "no sensor found".to_string(),
                        }
                    }),
            )
            .debug_selector(|| "card-temp".into());

        let gpu_card = has_gpu.then(|| {
            let (value, note) = gpu_lines(&v.gpus);
            self.card_base("GPU")
                .child(
                    div()
                        .text_size(px(14.))
                        .truncate()
                        .debug_selector(|| "val-gpu".into())
                        .child(value),
                )
                .child(spark(&self.gpu_hist, Some(100.), CARD_SPARK_H))
                .child(
                    div()
                        .text_size(px(9.))
                        .text_color(theme::text_dim())
                        .truncate()
                        .child(note),
                )
                .id("card-gpu")
                .on_click({
                    let this = this.clone();
                    move |_, _, app| {
                        let _ = this.update(app, |this, cx| this.toggle_card(Card::Gpu, cx));
                    }
                })
                .debug_selector(|| "card-gpu".into())
        });

        let battery_card = battery.map(|total| {
            let limit = v.batteries.iter().find_map(|battery| battery.limit);
            self.card_base("BATTERY")
                .child(
                    div()
                        .text_size(px(14.))
                        .truncate()
                        .child(format!("{}%", total.percent)),
                )
                .children(
                    (total.power.is_some() && !self.power_hist.is_empty())
                        .then(|| spark(&self.power_hist, None, CARD_SPARK_H)),
                )
                .child(
                    div()
                        .text_size(px(9.))
                        .text_color(theme::text_dim())
                        .truncate()
                        .child(battery_note(&total, &self.power_window, limit)),
                )
                .id("card-battery")
                .on_click({
                    let this = this.clone();
                    move |_, _, app| {
                        let _ = this.update(app, |this, cx| this.toggle_card(Card::Battery, cx));
                    }
                })
                .debug_selector(|| "card-battery".into())
        });

        // -- row two: the scheduler's story (suffering, queueing,
        // who is stuck), the diagnosis row, in the same clothes as
        // the state rows
        let mut psi_card = self.card_base("PRESSURE");
        if v.psi.iter().all(Option::is_none) {
            psi_card = psi_card.child(
                div()
                    .text_size(px(9.))
                    .text_color(theme::text_dim())
                    .child("not exposed by this kernel"),
            );
        } else {
            psi_card = psi_card.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .justify_center()
                    .h_full()
                    .children(PSI_ROWS.map(|(name, slot)| psi_row(name, v.psi[slot]))),
            );
        }
        let psi_card = psi_card.debug_selector(|| "card-psi".into());

        // load: the familiar decayed count. Each window gets a meter
        // scaled against the core count, so a full bar means one
        // runnable task per core and the figure rides along.
        let cores = v.core_count.max(1) as f32;
        let load_card = {
            let mut card = self.card_base("LOAD");
            if v.core_count > 0 {
                card =
                    card.child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .justify_center()
                            .h_full()
                            .children(["1m", "5m", "15m"].iter().zip(v.load).map(
                                |(window, value)| {
                                    meter_row(
                                        window,
                                        format!("{value:.2}"),
                                        (value / cores).clamp(0., 1.),
                                        value > cores,
                                    )
                                },
                            )),
                    );
            }
            card.child(
                div()
                    .text_size(px(9.))
                    .text_color(theme::text_dim())
                    .truncate()
                    .child(format!("{} cores", v.core_count)),
            )
            .debug_selector(|| "card-load".into())
        };

        // procs: the same counts the load average decays, but right
        // now. Blocked is the abnormal one: uninterruptible waits are
        // io or a driver not answering, so it wears the light.
        let procs_card = self
            .card_base("PROCS")
            .child(
                div()
                    .text_size(px(14.))
                    .truncate()
                    .child(format!("{} running", v.procs_running)),
            )
            .child(spark(&self.procs_hist, None, CARD_SPARK_H))
            .child(
                div()
                    .text_size(px(9.))
                    .text_color(if v.procs_blocked > 0 {
                        theme::accent()
                    } else {
                        theme::text_dim()
                    })
                    .truncate()
                    .child(format!("{} blocked", v.procs_blocked)),
            )
            .debug_selector(|| "card-procs".into());

        // -- row two: the memory and the wires. The memory card
        // reads the same heights as its neighbors (value, spark,
        // detail) with the bar folded into the value line, where it
        // spans the leftover width like a headline's underline.
        let mem_card = self
            .card_base("MEM")
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .text_size(px(14.))
                            .truncate()
                            .debug_selector(|| "val-mem".into())
                            .child(format!("{:.0}%", mem_pct * 100.)),
                    )
                    .child(
                        meter(mem_pct as f32, theme::accent(), Some("mem-fill"))
                            .flex_1()
                            .min_w(px(0.))
                            .debug_selector(|| "mem-track".into()),
                    ),
            )
            .child(spark(&self.mem_hist, Some(100.), CARD_SPARK_H))
            .child(
                div()
                    .text_size(px(9.))
                    .text_color(theme::text_dim())
                    .truncate()
                    .debug_selector(|| "sub-mem".into())
                    .child({
                        let mut text = format!(
                            "{} / {}",
                            sample::human_mem(self.mem_used),
                            sample::human_mem(self.mem_total)
                        );
                        if self.swap_total > 0 {
                            text.push_str(&format!(
                                " \u{b7} swap {}",
                                sample::human_mem(self.swap_used)
                            ));
                        }
                        text.push_str(" \u{b7} click for detail");
                        text
                    }),
            )
            .id("card-mem")
            .on_click({
                let this = this.clone();
                move |_, _, app| {
                    let _ = this.update(app, |this, cx| this.toggle_card(Card::Mem, cx));
                }
            })
            .debug_selector(|| "card-mem".into());

        let disk_card = self
            .card_base("DISK")
            .child(
                div()
                    .text_size(px(14.))
                    .truncate()
                    .debug_selector(|| "val-disk".into())
                    .child(rate(v.io_read + v.io_write)),
            )
            .child(spark(&self.disk_hist, None, CARD_SPARK_H))
            .child(
                div()
                    .text_size(px(9.))
                    .text_color(theme::text_dim())
                    .truncate()
                    .child(format!(
                        "R {} \u{b7} W {} \u{b7} click for devices",
                        rate(v.io_read),
                        rate(v.io_write)
                    )),
            )
            .id("card-disk")
            .on_click({
                let this = this.clone();
                move |_, _, app| {
                    let _ = this.update(app, |this, cx| this.toggle_card(Card::Disks, cx));
                }
            })
            .debug_selector(|| "card-disk".into());

        let drives_card = has_drives.then(|| {
            let (value, note, wrong) = drives_lines(&self.drives);
            self.card_base("DRIVES")
                .child(
                    div()
                        .text_size(px(14.))
                        .truncate()
                        .when(wrong, |value| value.text_color(theme::accent()))
                        .debug_selector(|| "val-drives".into())
                        .child(value),
                )
                // the spark's height, so the notes line up
                .child(div().h(px(CARD_SPARK_H)))
                .child(
                    div()
                        .text_size(px(9.))
                        .text_color(theme::text_dim())
                        .truncate()
                        .child(note),
                )
                .id("card-drives")
                .on_click({
                    let this = this.clone();
                    move |_, _, app| {
                        let _ = this.update(app, |this, cx| this.toggle_card(Card::Drives, cx));
                    }
                })
                .debug_selector(|| "card-drives".into())
        });

        let net_card = self
            .card_base("NET")
            .child(
                div()
                    .text_size(px(14.))
                    .truncate()
                    .debug_selector(|| "val-net".into())
                    .child(rate(v.net_rx + v.net_tx)),
            )
            .child(spark(&self.net_hist, None, CARD_SPARK_H))
            .child(
                div()
                    .text_size(px(9.))
                    .text_color(theme::text_dim())
                    .truncate()
                    .child(format!(
                        "\u{2193} {} \u{b7} \u{2191} {} \u{b7} click for devices",
                        rate(v.net_rx),
                        rate(v.net_tx)
                    )),
            )
            .id("card-net")
            .on_click({
                let this = this.clone();
                move |_, _, app| {
                    let _ = this.update(app, |this, cx| this.toggle_card(Card::Nets, cx));
                }
            })
            .debug_selector(|| "card-net".into());

        div()
            .flex()
            .flex_col()
            .gap_2()
            .px_3()
            .pt_2()
            .pb_2()
            .debug_selector(|| "vitals-area".into())
            .child(
                div()
                    .grid()
                    .grid_cols(columns)
                    .gap_2()
                    .debug_selector(|| "vitals-strip".into())
                    .child(cpu_card)
                    .children(gpu_card)
                    .child(temp_card)
                    .children(battery_card),
            )
            .children(
                (self.open_cards.contains(&Card::Cores) && !self.core_usage.is_empty())
                    .then(|| self.cores_row()),
            )
            .children((self.open_cards.contains(&Card::Gpu) && has_gpu).then(|| self.gpu_detail()))
            .children(
                (self.open_cards.contains(&Card::Battery) && !self.vitals.batteries.is_empty())
                    .then(|| self.battery_detail()),
            )
            .child(
                div()
                    .grid()
                    .grid_cols(columns)
                    .gap_2()
                    .debug_selector(|| "vitals-strip-2".into())
                    .child(psi_card.col_span(columns - 2))
                    .child(load_card)
                    .child(procs_card),
            )
            .child(
                div()
                    .grid()
                    .grid_cols(columns)
                    .gap_2()
                    .debug_selector(|| "vitals-strip-3".into())
                    .child(mem_card.col_span(mem_span))
                    .child(disk_card)
                    .children(drives_card)
                    .child(net_card),
            )
            .children(
                (self.open_cards.contains(&Card::Mem) && self.vitals.mem.total > 0)
                    .then(|| self.mem_detail()),
            )
            .children(
                (self.open_cards.contains(&Card::Disks) && !self.vitals.disks.is_empty()).then(
                    || {
                        self.devices_card(
                            "DISKS",
                            &self.vitals.disks,
                            self.vitals.io_read + self.vitals.io_write,
                        )
                    },
                ),
            )
            .children(
                (self.open_cards.contains(&Card::Drives) && has_drives)
                    .then(|| self.drives_detail(this)),
            )
            .children(
                (self.open_cards.contains(&Card::Nets) && !self.vitals.nets.is_empty()).then(
                    || {
                        self.devices_card(
                            "INTERFACES",
                            &self.vitals.nets,
                            self.vitals.net_rx + self.vitals.net_tx,
                        )
                    },
                ),
            )
    }

    /// The per-core drop-down: the cards' chrome at full width, one
    /// column per core, the bar lit accent past sixty percent (the
    /// LOAD card's lit language: busy is worth finding), the core's
    /// index under it. Opened by clicking the CPU card and hung
    /// directly beneath it, so it reads as that card's own detail.
    fn cores_row(&self) -> Div {
        self.dropdown_base("CORES")
            .h(px(96.))
            .child(div().flex_1().flex().items_end().children(
                self.core_usage.iter().enumerate().map(|(ix, pct)| {
                    div()
                        .flex_1()
                        .h_full()
                        .flex()
                        .flex_col()
                        .items_center()
                        .justify_end()
                        .gap_1()
                        .child(div().w(px(6.)).h(px((pct / 100. * 48.).clamp(1., 48.))).bg(
                            if *pct >= 60. {
                                theme::accent()
                            } else {
                                theme::ghost()
                            },
                        ))
                        .child(
                            div()
                                .text_size(px(8.))
                                .text_color(theme::text_dim())
                                .child(ix.to_string()),
                        )
                }),
            ))
    }

    /// A drop-down's frame: the cards' chrome at full width, the
    /// height content-sized (it hangs below the lattice, so the
    /// strips' ninety-six rhythm does not bind it; the cores card
    /// pins its own).
    fn dropdown_base(&self, label: &str) -> Div {
        self.dropdown_frame().child(
            div()
                .text_size(px(9.))
                .text_color(theme::text_dim())
                .child(label.to_string()),
        )
    }

    /// The same frame, without its label.
    fn dropdown_frame(&self) -> Div {
        div()
            .w_full()
            .min_w(px(0.))
            .overflow_hidden()
            .flex()
            .flex_col()
            .gap_1()
            .px_2()
            .py_2()
            .bg(theme::surface())
            .border_1()
            .border_color(theme::border())
            .rounded_sm()
    }

    /// The memory drop-down's rows: the two sections that answer to
    /// the card above (in use is the card's own used figure,
    /// available is total minus it, so the pair always closes to the
    /// total), then the anatomy under each. Other takes what the
    /// in-use side's named buckets miss (gpu buffers, boot
    /// reservations, unreclaimed fragments); cache is the
    /// headroom's mass, mostly page cache. Rows are
    /// (label, bytes, share of total, is a section).
    fn mem_rows(&self) -> Vec<(&'static str, u64, f32, bool)> {
        let mem = &self.vitals.mem;
        let total = self.mem_total as f32;
        let frac = |bytes: u64| {
            if total > 0. { bytes as f32 / total } else { 0. }
        };
        let available = self.mem_total.saturating_sub(self.mem_used);
        let other = self
            .mem_used
            .saturating_sub(mem.apps)
            .saturating_sub(mem.shared)
            .saturating_sub(mem.kernel);
        let cache = available.saturating_sub(mem.free);
        vec![
            ("IN USE", self.mem_used, frac(self.mem_used), true),
            ("APPS", mem.apps, frac(mem.apps), false),
            ("SHARED", mem.shared, frac(mem.shared), false),
            ("KERNEL", mem.kernel, frac(mem.kernel), false),
            ("OTHER", other, frac(other), false),
            ("AVAILABLE", available, frac(available), true),
            ("FREE", mem.free, frac(mem.free), false),
            ("CACHE", cache, frac(cache), false),
        ]
    }

    /// The memory drop-down: two sections closing against the card
    /// above (the card's own used figure, then the headroom), each
    /// with its anatomy underneath. Section meters carry the card's
    /// accent (in use) and a ghost fill (available); the buckets are
    /// ghost throughout, nothing here is distress.
    fn mem_detail(&self) -> Div {
        self.dropdown_base("MEMORY")
            .children(
                self.mem_rows()
                    .into_iter()
                    .map(|(label, bytes, share, section)| {
                        let ink = if section {
                            theme::text()
                        } else {
                            theme::text_dim()
                        };
                        let fill = if label == "IN USE" {
                            theme::accent()
                        } else {
                            theme::ghost()
                        };
                        div()
                            .h(px(20.))
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .w(px(48.))
                                    .text_size(px(9.))
                                    .text_color(ink)
                                    .child(label.to_string()),
                            )
                            .child(meter(share, fill, None).flex_1().min_w(px(0.)))
                            .child(
                                div()
                                    .flex()
                                    .justify_end()
                                    .text_size(px(9.))
                                    .text_color(ink)
                                    .truncate()
                                    .child(sample::human_mem(bytes)),
                            )
                    }),
            )
    }

    /// The per-device drop-down: the cards' chrome full width, one
    /// meter row per interface or disk in the meter rows' language:
    /// dim nine-pixel label, a ghost meter of the device's share of
    /// the beat's total, the down and up figures closing the line.
    /// The battery drop-down: one line per battery, what wears (health
    /// and cycles, and the charge limit), then what it is. Opened by
    /// clicking the battery card.
    fn battery_detail(&self) -> Div {
        let batteries = &self.vitals.batteries;
        let label = if batteries.len() > 1 {
            "BATTERIES"
        } else {
            "BATTERY"
        };
        self.dropdown_base(label)
            .children(batteries.iter().map(|battery| {
                div()
                    .h(px(20.))
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .w(px(72.))
                            .flex_none()
                            .truncate()
                            .text_size(px(9.))
                            .text_color(theme::text_dim())
                            .child(battery.name.clone()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .text_size(px(9.))
                            .text_color(theme::text_dim())
                            .truncate()
                            .child(battery_line(battery)),
                    )
            }))
    }

    /// The drives drop-down: each drive's name and facts, what is wrong
    /// with it, and its self-test.
    fn drives_detail(&self, this: &WeakEntity<Self>) -> Div {
        self.dropdown_base("DRIVES")
            .children(self.drives.iter().map(|drive| {
                let mut lines: Vec<String> = Vec::new();
                let mut act: Option<(drives::Kind, &str)> = None;
                if let Some(report) = &drive.report {
                    lines.extend(report.problems.iter().cloned());
                    let running = matches!(report.test, drives::Test::Running { .. });
                    if self.test_asked.as_deref() == Some(drive.path.as_str()) {
                        act = Some((report.kind, "Asking\u{2026}"));
                    } else if !running {
                        act = Some((report.kind, "Run self-test"));
                    }
                }
                if let Some((path, why)) = &self.test_refused
                    && *path == drive.path
                {
                    lines.push(format!("The self-test didn't start: {why}"));
                }
                div()
                    .flex()
                    .flex_col()
                    .text_size(px(9.))
                    .child(
                        div()
                            .h(px(20.))
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.))
                                    .truncate()
                                    .child(drive.name.clone()),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .text_color(theme::text_dim())
                                    .child(drive_facts(drive)),
                            )
                            .children(act.map(|(kind, label)| {
                                let (this, path) = (this.clone(), drive.path.clone());
                                div()
                                    .id(SharedString::from(format!("test/{}", drive.path)))
                                    .debug_selector(|| "self-test".into())
                                    .flex_none()
                                    .px_2()
                                    .rounded_sm()
                                    .border_1()
                                    .border_color(theme::border())
                                    .hover(|style| style.bg(theme::row_hover()))
                                    .child(label.to_string())
                                    .on_click(move |_, _, app| {
                                        let _ = this.update(app, |this, cx| {
                                            this.start_test(path.clone(), kind, cx)
                                        });
                                    })
                            })),
                    )
                    .children(
                        lines
                            .into_iter()
                            .map(|line| div().text_color(theme::accent()).child(line)),
                    )
            }))
            .debug_selector(|| "drives-detail".into())
    }

    /// The graphics drop-down: each card's name and sensors, then its
    /// memory. A laptop's graphics have little memory of their own and
    /// borrow the rest, so both pools are shown.
    fn gpu_detail(&self) -> Div {
        let gpus = &self.vitals.gpus;
        self.dropdown_base("GRAPHICS")
            .children(gpus.iter().flat_map(|gpu| {
                let mut rows = vec![
                    div()
                        .h(px(20.))
                        .flex()
                        .items_center()
                        .gap_2()
                        .text_size(px(9.))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .truncate()
                                .child(gpu.name.clone()),
                        )
                        .child(
                            div()
                                .flex_none()
                                .text_color(theme::text_dim())
                                .child(gpu_sensors(gpu)),
                        ),
                ];
                if let Some(reading) = gpu.reading() {
                    let pools = [("OWN MEMORY", reading.vram), ("BORROWED", reading.shared)];
                    rows.extend(pools.into_iter().filter_map(|(label, pool)| {
                        let (used, total) = pool?;
                        Some(pool_row(label, used, total))
                    }));
                }
                rows
            }))
            .debug_selector(|| "gpu-detail".into())
    }

    /// The power sparkline and the minute behind the time left. A
    /// battery that starts or stops charging starts both over: watts
    /// drawn and watts taken in are different stories.
    fn push_power(&mut self, batteries: &[kuma_platform::battery::Battery]) {
        let Some(total) = kuma_platform::battery::total(batteries) else {
            self.power_hist.clear();
            self.power_window.clear();
            self.power_state = None;
            return;
        };
        if self.power_state != Some(total.state) {
            self.power_hist.clear();
            self.power_window.clear();
            self.power_state = Some(total.state);
        }
        if let Some(power) = total.power {
            push_hist(&mut self.power_hist, power as f32, CARD_HIST);
            push_hist(&mut self.power_window, power as f32, POWER_WINDOW);
        }
    }

    fn devices_card(&self, label: &str, devs: &[(String, f64, f64)], total: f64) -> Div {
        self.dropdown_base(label)
            .children(devs.iter().map(|(name, down, up)| {
                div()
                    .h(px(20.))
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .w(px(72.))
                            .truncate()
                            .text_size(px(9.))
                            .text_color(theme::text_dim())
                            .child(name.clone()),
                    )
                    .child(
                        meter(
                            if total > 0. {
                                ((down + up) / total) as f32
                            } else {
                                0.
                            },
                            theme::ghost(),
                            None,
                        )
                        .flex_1()
                        .min_w(px(0.)),
                    )
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .text_size(px(9.))
                            .text_color(theme::text_dim())
                            .truncate()
                            .child(format!(
                                "\u{2193} {} \u{b7} \u{2191} {}",
                                rate(*down),
                                rate(*up)
                            )),
                    )
            }))
    }

    /// The open details: what the table has no column for, under it.
    fn detail_panel(&self) -> Option<Div> {
        let open = self.detail.as_ref()?;
        // few lines, as the table it is about sits right above it
        let mut rows: Vec<(&str, String)> = Vec::new();
        let mut facts: Vec<String> = Vec::new();
        let title = match &open.target {
            Target::App(key) => {
                let group = self.groups.iter().find(|group| &group.key == key);
                if let Some(group) = group.filter(|group| group.members.len() > 1) {
                    facts.push(format!("{} processes", group.members.len()));
                    if let Some(line) = busiest_disks(group) {
                        rows.push(("Disk", line));
                    }
                }
                group.map_or_else(|| key.clone(), |group| group.name.clone())
            }
            Target::Process(pid) => {
                let row = self
                    .groups
                    .iter()
                    .flat_map(|group| &group.members)
                    .find(|row| row.pid == *pid);
                if let Some(row) = row.filter(|row| row.disk > 0) {
                    rows.push(("Disk", rate(row.disk as f64)));
                }
                row.map_or_else(|| format!("Process {pid}"), |row| row.name.clone())
            }
        };
        if let Some(read) = &open.read {
            let unknown = || "not readable".to_string();
            rows.push(("Command", read.command.clone().unwrap_or_else(unknown)));
            rows.push(("Folder", read.folder.clone().unwrap_or_else(unknown)));
            let age = match self.vitals.uptime_secs - read.started {
                secs if secs < 60. => "less than a minute".to_string(),
                secs => human_uptime(secs),
            };
            rows.push((
                "Started",
                match &read.parent {
                    Some((pid, name)) => format!("{age} ago, by {name} (pid {pid})"),
                    None => format!("{age} ago"),
                },
            ));
            facts.push(format!("pid {}", read.pid));
            facts.extend(read.user.as_ref().map(|user| format!("user {user}")));
            facts.extend(read.threads.map(|threads| match threads {
                1 => "1 thread".to_string(),
                threads => format!("{threads} threads"),
            }));
            if !open.ended {
                facts.extend(read.state.map(str::to_string));
            }
        }
        if open.ended {
            facts.push("has ended".into());
        }
        Some(
            self.dropdown_frame()
                .w_auto()
                .mx_3()
                .mb_2()
                .debug_selector(|| "details".into())
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .items_baseline()
                        .child(div().flex_none().max_w(px(320.)).truncate().child(title))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .truncate()
                                .text_size(px(11.))
                                .text_color(theme::text_dim())
                                .child(facts.join(" \u{b7} ")),
                        )
                        .child(
                            div()
                                .flex_none()
                                .text_size(px(11.))
                                .text_color(theme::text_dim())
                                .child("esc closes"),
                        ),
                )
                .children(rows.into_iter().map(|(label, value)| {
                    div()
                        .flex()
                        .gap_2()
                        .text_size(px(11.))
                        .child(
                            div()
                                .w(px(72.))
                                .flex_none()
                                .text_color(theme::text_dim())
                                .child(label.to_string()),
                        )
                        .child(div().flex_1().min_w(px(0.)).line_clamp(2).child(value))
                })),
        )
    }

    /// One vitals card's frame: rounded, hairline border, dim label,
    /// overflow that can never escape (flex's automatic minimum would
    /// otherwise let the content push the card past the strip).
    fn card_base(&self, label: &str) -> Div {
        div()
            .flex_1()
            .min_w(px(0.))
            .overflow_hidden()
            .flex()
            .flex_col()
            .gap_1()
            .px_2()
            .py_2()
            .h(px(96.))
            .bg(theme::surface())
            .border_1()
            .border_color(theme::border())
            .rounded_sm()
            .child(
                div()
                    .text_size(px(9.))
                    .text_color(theme::text_dim())
                    .child(label.to_string()),
            )
    }

    /// The column title, from the same Col spec the rows use: the
    /// same width, the same px_2, the same right-setting. Every
    /// column sorts; the active one wears the accent.
    fn header_cell(&self, col: Col, cx: &mut Context<Self>) -> Stateful<Div> {
        let active = self.sort == col.key();
        let cell = div()
            .id(col.label())
            .debug_selector(move || format!("hdr-{}", col.label()))
            .py_1()
            .px_2()
            .text_size(px(11.))
            .text_color(if active {
                theme::accent()
            } else {
                theme::text_dim()
            })
            .on_click(cx.listener(move |this, _click: &ClickEvent, _, cx| {
                this.set_sort(col.key(), cx);
            }))
            .child(if active {
                format!(
                    "{} {}",
                    col.label(),
                    if self.sort_down {
                        "\u{25be}"
                    } else {
                        "\u{25b4}"
                    }
                )
            } else {
                col.label().to_string()
            });
        // while a filter is active it lives in the name header:
        // state that must never be invisible, at zero layout cost
        let composing = self.composing.as_deref().unwrap_or("");
        let cell = if col == Col::Name && !(self.filter.is_empty() && composing.is_empty()) {
            cell.flex().items_center().child(
                div()
                    .flex()
                    .flex_1()
                    .truncate()
                    .text_color(theme::text_dim())
                    .child(format!(" \u{b7} \"{}", self.filter))
                    .child(
                        div()
                            .underline()
                            .text_color(theme::text())
                            .child(composing.to_string()),
                    )
                    .child("\" (esc clears)"),
            )
        } else {
            cell
        };
        // typing filters the table, so an input method's candidates open
        // by the name header, where the filter shows
        let cell = if col == Col::Name {
            cell.relative()
                .child(kuma_platform::ime::anchor(cx.entity(), self.focus.clone()))
        } else {
            cell
        };
        let cell = match col.width() {
            Some(w) => cell.w(px(w)),
            None => cell.flex_1(),
        };
        if col.right() {
            cell.flex().justify_end()
        } else {
            cell
        }
    }

    /// The line under the table: the list's own counts on the left,
    /// the machine's age on the right. A fresh right-click copy
    /// speaks there for two seconds, and so does a fresh kill: the
    /// signal's line, delivery or excuse alike (a beat re-renders
    /// every second, so the confirmation retires itself). Load has a
    /// card; the build stamp answers to --version, not to every
    /// frame.
    fn footer(&self, processes: usize) -> Div {
        let apps = self.groups.iter().filter(|g| !g.background).count();
        let fresh = |flash: &Option<(String, Instant)>| {
            flash
                .as_ref()
                .filter(|(_, at)| at.elapsed() < Duration::from_secs(2))
                .map(|(line, _)| line.clone())
        };
        let lead = fresh(&self.signal_flash)
            .or_else(|| fresh(&self.copied_flash))
            .unwrap_or_else(|| format!("{apps} apps \u{b7} {processes} processes"));
        div()
            .flex()
            .items_center()
            .border_t_1()
            .border_color(theme::border())
            .py_1()
            .px_3()
            .text_size(px(11.))
            .text_color(theme::text_dim())
            .child(lead)
            .child(div().flex_1())
            .child(format!("up {}", human_uptime(self.vitals.uptime_secs)))
    }
}

impl Focusable for MonitorView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus.clone()
    }
}

/// A micro history: the buffer's samples as one quiet line of
/// bars (each history vec is already capped to its card's
/// window). Scaled to the window's own peak (never the global
/// 100%, or an idle line would be invisible) unless a fixed
/// ceiling is given, as the temperature needs: its drama lives in
/// single degrees, and peak-scaling would lie about the slope.
/// The height is the caller's: the cards announce at eighteen,
/// the rows whisper.
fn spark(history: &[f32], ceiling: Option<f32>, height: f32) -> Div {
    let peak = ceiling.unwrap_or_else(|| history.iter().copied().fold(1.0_f32, f32::max));
    let bars = history
        .iter()
        .map(|v| {
            // a non-finite sample has no length: collapse it to the
            // floor rather than let NaN ride px() into layout
            let v = if v.is_finite() { *v } else { 0. };
            div()
                .flex_1()
                .min_w(px(1.))
                .h(px((v / peak * height).clamp(1., height)))
                .bg(theme::ghost())
        })
        .collect::<Vec<_>>();
    div()
        .h(px(height))
        .w_full()
        .flex()
        .items_end()
        .children(bars)
}

/// The shared cell spec: width, padding, right-setting. The header
/// builds its own cells (stateful, clickable) but every row kind
/// passes through this one function, so the extents cannot drift.
fn apply_spec(cell: Div, col: Col) -> Div {
    let cell = match col.width() {
        Some(w) => cell.w(px(w)),
        None => cell.flex_1(),
    };
    let cell = cell.px_2();
    let cell = cell.debug_selector(move || format!("row-{}", col.label()));
    if col.right() {
        cell.flex().justify_end()
    } else {
        cell
    }
}

/// Land one read in the open panel. Returns whether it changed. A pid
/// that now belongs to another process counts as ended, except for an
/// app, whose main process may change.
fn land_detail(open: &mut OpenDetail, read: Option<Detail>) -> bool {
    let same = |new: &Detail| {
        matches!(open.target, Target::App(_))
            || open
                .read
                .as_ref()
                .is_none_or(|old| old.started == new.started)
    };
    match read.filter(same) {
        Some(new) if !open.ended || matches!(open.target, Target::App(_)) => {
            let changed = open.ended || open.read.as_ref() != Some(&new);
            open.ended = false;
            open.read = Some(new);
            changed
        }
        _ => !std::mem::replace(&mut open.ended, true),
    }
}

/// An app's busiest processes on the disk, three at most. None while
/// all of them are quiet.
fn busiest_disks(group: &AppGroup) -> Option<String> {
    let mut busy: Vec<&ProcRow> = group.members.iter().filter(|row| row.disk > 0).collect();
    busy.sort_by_key(|row| std::cmp::Reverse(row.disk));
    let parts: Vec<String> = busy
        .iter()
        .take(3)
        .map(|row| format!("{} ({}) {}", row.name, row.pid, rate(row.disk as f64)))
        .collect();
    (!parts.is_empty()).then(|| parts.join(" \u{b7} "))
}

/// A pidfd for `pid`: a handle on that one process, which a reused
/// pid can't redirect. None where the kernel has no pidfds.
fn pidfd_open(pid: u32) -> Option<std::os::fd::OwnedFd> {
    use std::os::fd::FromRawFd;
    // SAFETY: pidfd_open takes a pid and flags and returns a new fd
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid as libc::pid_t, 0) };
    (fd >= 0).then(|| unsafe { std::os::fd::OwnedFd::from_raw_fd(fd as i32) })
}

/// One signal to one process: with Kamuy's self-tests, one of its two
/// acts on the machine it watches. Sent through the pidfd when there
/// is one, so it reaches the process that was aimed at or nothing. The
/// answer is a footer line covering both outcomes, the delivery or why
/// nothing was sent ("already gone", ESRCH read charitably; the row
/// dies at the next beat anyway).
fn send_signal(fd: Option<&std::os::fd::OwnedFd>, pid: u32, sig: i32, name: String) -> String {
    use std::os::fd::AsRawFd;
    let done = match fd {
        // SAFETY: pidfd_send_signal takes the fd, a signal, no info
        // and no flags
        Some(fd) => unsafe {
            libc::syscall(
                libc::SYS_pidfd_send_signal,
                fd.as_raw_fd(),
                sig,
                std::ptr::null::<libc::siginfo_t>(),
                0,
            ) as i32
        },
        // SAFETY: kill takes a pid and a signal number and nothing else
        None => unsafe { libc::kill(pid as libc::pid_t, sig) },
    };
    if done == 0 {
        let kind = if sig == libc::SIGKILL {
            "SIGKILL"
        } else {
            "SIGTERM"
        };
        format!("sent {kind} to {name} (pid {pid})")
    } else {
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::ESRCH) {
            format!("{name} (pid {pid}): already gone")
        } else {
            format!("{name} (pid {pid}): {err}")
        }
    }
}

/// What the state file held.
#[derive(Debug, Default, PartialEq)]
struct Saved {
    sort: Option<SortKey>,
    down: Option<bool>,
    filter: String,
    cards: HashSet<Card>,
    background: bool,
    unfolded: HashSet<String>,
}

/// The state file's parse. The grammar is the platform's (unknown keys
/// and malformed values come through and die quietly here, so a future
/// key or a hand-edited file cannot break an older reader; a duplicated
/// line lets the last one win, except `unfolded`, which has one line
/// for each app).
fn parse_state(text: &str) -> Saved {
    let mut saved = Saved::default();
    for (key, value) in kuma_platform::config::parse(text) {
        match key.as_str() {
            "sort" => saved.sort = SortKey::from_name(&value),
            "direction" => {
                saved.down = match value.as_str() {
                    "down" => Some(true),
                    "up" => Some(false),
                    _ => None,
                }
            }
            "filter" => saved.filter = value,
            "cards" => {
                saved.cards = Card::ALL
                    .into_iter()
                    .filter(|card| value.split(',').any(|name| name == card.name()))
                    .collect()
            }
            "background" => saved.background = value == "open",
            "unfolded" => {
                saved.unfolded.insert(value);
            }
            _ => {}
        }
    }
    saved
}

fn list_item(
    item: &Item,
    ix: usize,
    cursor: Option<usize>,
    groups: &[AppGroup],
    hists: &HashMap<String, Vec<f32>>,
    this: &WeakEntity<MonitorView>,
) -> Stateful<Div> {
    let aimed = cursor == Some(ix);
    match item {
        Item::Group {
            index,
            key,
            open,
            dim,
        } => group_row(
            &groups[*index],
            ix,
            key,
            *open,
            *dim,
            aimed,
            hists.get(key).map(|ring| ring.as_slice()),
            this,
        ),
        Item::Member { group, member } => {
            member_row(&groups[*group].members[*member], ix, aimed, this)
        }
        Item::BgSummary {
            open,
            count,
            cpu,
            mem,
        } => background_row(*open, *count, *cpu, *mem, this),
    }
}

/// One group row plus its visible members: the whole roster when the
/// hit is All (the expand state still decides), or just the matching
/// members when the query found them (the header pulled along,
/// effectively open so the triangle never lies).
fn push_group_rows(
    items: &mut Vec<Item>,
    groups: &[AppGroup],
    index: usize,
    hit: &GroupHit,
    dim: bool,
    expanded: &HashSet<String>,
) {
    let group = &groups[index];
    let (open, members): (bool, Vec<usize>) = match hit {
        GroupHit::All => (
            expanded.contains(&group.key),
            (0..group.members.len()).collect(),
        ),
        GroupHit::Members(hits) => (true, hits.clone()),
    };
    items.push(Item::Group {
        index,
        key: group.key.clone(),
        open,
        dim,
    });
    if open {
        for member in members {
            items.push(Item::Member {
                group: index,
                member,
            });
        }
    }
}

/// The app's row: its sums, its process count, and the fold for the
/// roster. The cpu figure carries the group's recent history as a
/// spark strip at its cell's bottom, the figure floating clear
/// above: the row-shaped echo of the cards' value-over-spark
/// pairing. Full bar is one core's worth, fixed rather than
/// peak-scaled, so sparks are comparable row to row and a hog's row
/// reads busy before its number does. Clicking anywhere in it
/// unfolds the members in place.
fn group_row(
    group: &AppGroup,
    ix: usize,
    key: &str,
    open: bool,
    dim: bool,
    aimed: bool,
    hist: Option<&[f32]>,
    this: &WeakEntity<MonitorView>,
) -> Stateful<Div> {
    let click_key = key.to_string();
    let this = this.clone();
    let copy_this = this.clone();
    let copy_key = click_key.clone();
    let aim_ix = ix;
    let text = if dim {
        theme::text_dim()
    } else {
        theme::text()
    };
    let mut name = div()
        .flex()
        .gap_2()
        .truncate()
        .child(div().text_color(theme::text_dim()).child(if open {
            "\u{25be}"
        } else {
            "\u{25b8}"
        }))
        .child(div().truncate().text_color(text).child(group.name.clone()));
    if group.members.len() > 1 {
        name = name.child(
            div()
                .truncate()
                .text_color(theme::text_dim())
                .child(format!("\u{b7} {} procs", group.members.len())),
        );
    }
    if let Some(active) = disk_suffix(group.disk) {
        name = name.child(div().truncate().text_color(theme::text_dim()).child(active));
    }
    div()
        // namespaced ids: the group key is user-influenced content (the
        // app's name), and a bare `m-{pid}` on the member rows could
        // collide with a group literally named that
        .id(SharedString::from(format!("group/{key}")))
        .h(px(26.))
        .w_full()
        .flex()
        .items_center()
        .debug_selector(|| "row-line".into())
        .bg(if group.has_focused {
            theme::row_selected()
        } else if aimed {
            theme::row_hover()
        } else {
            theme::clear()
        })
        // the focused row is already lit, and so is the cursor's;
        // the others lift on hover
        .when(!group.has_focused && !aimed, |row| {
            row.hover(|style| style.bg(theme::row_hover()))
        })
        .on_mouse_down(MouseButton::Right, move |_, _, app| {
            let _ = copy_this.update(app, |this, cx| {
                // the copy line is built here, on the click, not per
                // render per row: it was the only consumer of a
                // string built for every visible row every beat
                let Some(group) = this.groups.iter().find(|group| group.key == copy_key) else {
                    return;
                };
                cx.write_to_clipboard(ClipboardItem::new_string(group_line(group)));
                this.copied_flash = Some((group.name.clone(), Instant::now()));
                cx.notify();
            });
        })
        .on_click(move |event, _, app| {
            let _ = this.update(app, |this, cx| {
                if !this.expanded_apps.remove(&click_key) {
                    this.expanded_apps.insert(click_key.clone());
                }
                this.save_soon(cx);
                // a click aims too: the cursor lands on the row it
                // landed on, so the kill keys answer to the mouse
                // and the arrows alike
                this.aim(aim_ix, cx);
                if event.click_count() == 2 {
                    this.open_detail(cx);
                }
            });
        })
        .child(apply_spec(name, Col::Name))
        .child(apply_spec(div(), Col::Pid))
        .child(apply_spec(
            // the ring lives in the column it explains, as a strip
            // at the cell's bottom: the figure floats clear above
            // it, the row-shaped echo of the cards' value-over-spark
            div()
                .relative()
                .h_full()
                .flex()
                .items_center()
                .children(hist.map(|ring| {
                    div()
                        .absolute()
                        .left_0()
                        .right_0()
                        .bottom_0()
                        .h(px(ROW_SPARK_H))
                        .flex()
                        .items_end()
                        .overflow_hidden()
                        .debug_selector(|| "row-spark".into())
                        .child(spark(ring, Some(100.), ROW_SPARK_H))
                }))
                .child(div().child(format!("{:.1}", group.cpu)).text_color(text)),
            Col::Cpu,
        ))
        .child(apply_spec(
            div()
                .child(sample::human_mem(group.mem))
                .text_color(theme::text_dim()),
            Col::Mem,
        ))
}

/// The background summary: the session's plumbing, folded. Built on
/// the group row's anatomy (triangle at the same indent, the sums in
/// the same columns as the headers they answer to), all of it dim:
/// it is a footnote, not an app.
fn background_row(
    open: bool,
    count: usize,
    cpu: f32,
    mem: u64,
    this: &WeakEntity<MonitorView>,
) -> Stateful<Div> {
    let this = this.clone();
    let copy_this = this.clone();
    let line = format!(
        "{count} background processes  {cpu:.1}%  {}",
        sample::human_mem(mem)
    );
    let name = div()
        .flex()
        .gap_2()
        .truncate()
        .child(div().child(if open { "\u{25be}" } else { "\u{25b8}" }))
        .child(
            div()
                .truncate()
                .child(format!("{count} background processes")),
        );
    div()
        .id("bg-summary")
        .h(px(26.))
        .w_full()
        .flex()
        .items_center()
        .text_color(theme::text_dim())
        .debug_selector(|| "row-line".into())
        .hover(|style| style.bg(theme::row_hover()))
        .on_mouse_down(MouseButton::Right, move |_, _, app| {
            let _ = copy_this.update(app, |this, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(line.clone()));
                this.copied_flash = Some(("background".to_string(), Instant::now()));
                cx.notify();
            });
        })
        .on_click(move |_, _, app| {
            let _ = this.update(app, |this, cx| {
                this.show_background = !this.show_background;
                this.save_soon(cx);
                cx.notify();
            });
        })
        .child(apply_spec(name.flex_1(), Col::Name))
        .child(apply_spec(div(), Col::Pid))
        .child(apply_spec(div().child(format!("{cpu:.1}")), Col::Cpu))
        .child(apply_spec(div().child(sample::human_mem(mem)), Col::Mem))
}

/// A member row: the window's title when it has one (the app's name
/// is the group header now: saying it twice is noise), the process
/// name when not; indented a step under its app. A left click aims
/// the keyboard cursor at it (the kill keys read the cursor); the
/// cursor wears the hover color steady where it sits, under the
/// focused window's own stronger highlight.
fn member_row(
    row: &ProcRow,
    ix: usize,
    aimed: bool,
    this: &WeakEntity<MonitorView>,
) -> Stateful<Div> {
    let aim_this = this.clone();
    let copy_this = this.clone();
    let copy_pid = row.pid;
    let click_ix = ix;
    let windowed = row.window.is_some();
    let focused = row.window.as_ref().is_some_and(|w| w.focused);
    let lead = member_lead(row);
    div()
        .id(SharedString::from(format!("member/{}", row.pid)))
        .h(px(26.))
        .w_full()
        .flex()
        .items_center()
        .debug_selector(|| "row-line".into())
        .bg(if focused {
            theme::row_selected()
        } else if aimed {
            theme::row_hover()
        } else {
            theme::clear()
        })
        .when(!focused && !aimed, |member| {
            member.hover(|style| style.bg(theme::row_hover()))
        })
        .on_mouse_down(MouseButton::Left, move |event, _, app| {
            let _ = aim_this.update(app, |this, cx| {
                this.aim(click_ix, cx);
                if event.click_count == 2 {
                    this.open_detail(cx);
                }
            });
        })
        .on_mouse_down(MouseButton::Right, move |_, _, app| {
            let _ =
                copy_this.update(app, |this, cx| {
                    // same shape as the group row: the copy line is the
                    // click's work, not every beat's
                    let Some(row) = this.groups.iter().find_map(|group| {
                        group.members.iter().find(|member| member.pid == copy_pid)
                    }) else {
                        return;
                    };
                    cx.write_to_clipboard(ClipboardItem::new_string(member_line(row)));
                    this.copied_flash = Some((member_lead(row), Instant::now()));
                    cx.notify();
                });
        })
        .child(
            apply_spec(
                div()
                    .flex()
                    .gap_2()
                    .truncate()
                    .child(
                        div()
                            .truncate()
                            .text_color(if windowed {
                                theme::text()
                            } else {
                                theme::text_dim()
                            })
                            .child(lead),
                    )
                    .flex_1(),
                Col::Name,
            )
            .pl(px(24.)),
        )
        .child(apply_spec(
            div()
                .child(row.pid.to_string())
                .text_color(theme::text_dim()),
            Col::Pid,
        ))
        .child(apply_spec(div().child(format!("{:.1}", row.cpu)), Col::Cpu))
        .child(apply_spec(
            div()
                .child(sample::human_mem(row.mem))
                .text_color(theme::text_dim()),
            Col::Mem,
        ))
}

/// A member's lead: the title when the window has one, the process
/// name otherwise.
fn member_lead(row: &ProcRow) -> String {
    match &row.window {
        Some(window) if !window.title.is_empty() => window.title.clone(),
        _ => row.name.clone(),
    }
}

/// The row as one clipboard line: what the row says, in the order
/// the columns say it.
fn group_line(group: &AppGroup) -> String {
    let pids: Vec<String> = group.members.iter().map(|m| m.pid.to_string()).collect();
    format!(
        "{}  {:.1}%  {}  pids {}",
        group.name,
        group.cpu,
        sample::human_mem(group.mem),
        pids.join(", ")
    )
}

fn member_line(row: &ProcRow) -> String {
    format!(
        "{}  {:.1}%  {}  pid {}",
        member_lead(row),
        row.cpu,
        sample::human_mem(row.mem),
        row.pid
    )
}

/// The identity's activity whisper: what the app is doing to the
/// disk right now, shown only while it does enough to matter.
fn disk_suffix(disk: u64) -> Option<String> {
    (disk >= DISK_SUFFIX_AT).then(|| format!("\u{b7} {}/s", sample::human_mem(disk)))
}

/// Bytes per second at the table's width.
fn rate(bps: f64) -> String {
    format!("{}/s", sample::human_mem(bps.max(0.) as u64))
}

/// A slim horizontal meter: the fill and the remainder split the
/// track by flex-grow, so the fraction is layout-guaranteed and no
/// width arithmetic can disagree with the parent. The fill can carry
/// a debug selector for the bounds tests.
fn meter(frac: f32, fill: Rgba, fill_sel: Option<&str>) -> Div {
    let frac = frac.clamp(0., 1.);
    let mut fill_div = div().h_full().flex_grow(frac).min_w(px(0.)).bg(fill);
    if let Some(sel) = fill_sel {
        fill_div = fill_div.debug_selector(move || sel.into());
    }
    div()
        .h(px(5.))
        .w_full()
        .flex()
        .bg(theme::inset())
        .rounded_full()
        .overflow_hidden()
        .child(fill_div)
        .child(div().h_full().flex_grow(1. - frac).min_w(px(0.)))
}

/// The drives card's headline and note, and whether something is wrong.
fn drives_lines(drives: &[Drive]) -> (String, String, bool) {
    let reports: Vec<&drives::Report> = drives
        .iter()
        .filter_map(|drive| drive.report.as_ref())
        .collect();
    if reports.is_empty() {
        return ("\u{2014}".into(), "health not reported".into(), false);
    }
    let wrong = reports
        .iter()
        .filter(|report| !report.problems.is_empty())
        .count();
    let value = match (wrong, drives.len()) {
        (0, _) => "Healthy".to_string(),
        (_, 1) => "Needs attention".to_string(),
        (1, _) => "1 needs attention".to_string(),
        (wrong, _) => format!("{wrong} need attention"),
    };
    let running = reports
        .iter()
        .any(|report| matches!(report.test, drives::Test::Running { .. }));
    let note = if running {
        "self-test running".to_string()
    } else if let [report] = reports[..]
        && let Some(worn) = report.worn
    {
        format!("{worn}% worn \u{b7} click for detail")
    } else {
        "click for detail".to_string()
    };
    (value, note, wrong > 0)
}

/// What one drive says about itself, on one line.
fn drive_facts(drive: &Drive) -> String {
    let Some(report) = &drive.report else {
        return "doesn't report its health".into();
    };
    let mut parts: Vec<String> = Vec::new();
    parts.extend(report.temp.map(|temp| format!("{temp:.0}\u{b0}C")));
    parts.extend(report.worn.map(|worn| format!("{worn}% worn")));
    parts.extend(report.hours.map(|hours| format!("{hours} hours on")));
    parts.push(match report.test {
        drives::Test::Never => "never self-tested".into(),
        drives::Test::Running { left: Some(left) } => format!("self-test: {left}% left"),
        drives::Test::Running { left: None } => "self-test running".into(),
        drives::Test::Passed => "last self-test passed".into(),
        drives::Test::Failed => "last self-test failed".into(),
        drives::Test::Unfinished => "last self-test didn't finish".into(),
    });
    parts.join(" \u{b7} ")
}

/// The graphics card's headline and note.
fn gpu_lines(gpus: &[gpu::Gpu]) -> (String, String) {
    if let Some((gpu, reading)) = gpu::busiest(gpus) {
        let mut note = String::new();
        if let Some(temp) = reading.temp {
            note.push_str(&format!("{temp:.0}\u{b0}C \u{b7} "));
        }
        note.push_str(&gpu.name);
        return (format!("{:.0}%", reading.busy), note);
    }
    let name = gpus.first().map(|gpu| gpu.name.clone()).unwrap_or_default();
    if gpus.iter().any(|gpu| gpu.state == gpu::State::Asleep) {
        return ("asleep".into(), name);
    }
    (
        "\u{2014}".into(),
        format!("{name} \u{b7} not supported yet"),
    )
}

/// What a card's sensors say, on one line.
fn gpu_sensors(gpu: &gpu::Gpu) -> String {
    let reading = match &gpu.state {
        gpu::State::Reading(reading) => reading,
        gpu::State::Asleep => return "asleep to save power".into(),
        gpu::State::Unsupported => return "not supported yet".into(),
    };
    let mut parts = vec![format!("{:.0}% busy", reading.busy)];
    parts.extend(reading.temp.map(|temp| format!("{temp:.0}\u{b0}C")));
    parts.extend(reading.watts.map(|watts| format!("{watts:.1} W")));
    parts.extend(reading.fan_rpm.map(|rpm| match rpm {
        0 => "fan off".to_string(),
        rpm => format!("fan {rpm} rpm"),
    }));
    parts.join(" \u{b7} ")
}

/// A pool of memory: its name, how full it is, and the figures.
fn pool_row(label: &str, used: u64, total: u64) -> Div {
    div()
        .h(px(20.))
        .flex()
        .items_center()
        .gap_2()
        .text_size(px(9.))
        .text_color(theme::text_dim())
        .child(
            div()
                .w(px(72.))
                .flex_none()
                .truncate()
                .child(label.to_string()),
        )
        .child(
            meter(used as f32 / total as f32, theme::ghost(), None)
                .flex_1()
                .min_w(px(0.)),
        )
        .child(div().flex_none().child(format!(
            "{} / {}",
            sample::human_mem(used),
            sample::human_mem(total)
        )))
}

/// One labeled meter row: a short label, a track whose fill lights
/// when the resource is in distress, the figure at the right. The
/// pressure and load cards share it, so their meters read the same.
fn meter_row(label: &str, value: String, frac: f32, lit: bool) -> Div {
    div()
        .flex()
        .items_center()
        .gap_1()
        .child(
            div()
                .w(px(24.))
                .text_size(px(9.))
                .text_color(theme::text_dim())
                .child(label.to_string()),
        )
        .child(
            meter(
                frac,
                if lit { theme::accent() } else { theme::ghost() },
                None,
            )
            .flex_1()
            .min_w(px(0.)),
        )
        .child(
            div()
                .w(px(28.))
                .text_size(px(9.))
                .text_color(if lit {
                    theme::text()
                } else {
                    theme::text_dim()
                })
                .truncate()
                .child(value),
        )
}

fn psi_row(name: &str, pressure: Option<f32>) -> Div {
    let p = pressure.unwrap_or(0.);
    let strained = p > 10.;
    meter_row(
        name,
        match pressure {
            Some(p) => format!("{p:.1}"),
            None => "\u{2014}".to_string(),
        },
        p / 100.,
        strained,
    )
}

/// Slide a sample into a card's history window.
fn push_hist(buf: &mut Vec<f32>, value: f32, cap: usize) {
    buf.push(value);
    if buf.len() > cap {
        buf.remove(0);
    }
}

/// The battery card's line: what it is doing, the power, and the time
/// left once the last minute's average can say.
fn battery_note(
    total: &kuma_platform::battery::Total,
    window: &[f32],
    limit: Option<u8>,
) -> String {
    use kuma_platform::battery::State;
    let (doing, towards) = match total.state {
        State::Discharging => ("on battery", "left"),
        State::Charging => ("charging", "to full"),
        State::Full => return "full".to_string(),
        State::PluggedIn | State::Unknown => {
            return match limit {
                Some(limit) => format!("plugged in \u{b7} held at {limit}%"),
                None => "plugged in".to_string(),
            };
        }
    };
    let mut note = doing.to_string();
    if let Some(power) = total.power {
        note += &format!(" \u{b7} {power:.1} W");
    }
    if window.len() >= POWER_WINDOW / 2 {
        let average = window.iter().map(|&w| f64::from(w)).sum::<f64>() / window.len() as f64;
        if let Some(secs) = kuma_platform::battery::seconds_left(total, average) {
            note += &format!(" \u{b7} {} {towards}", human_uptime(secs));
        }
    }
    note
}

/// "health 88% · 184 cycles · 29.7 of 39.7 Wh · Sunwoda L22D3PE0 ·
/// Li-poly": what wears first, then what it is, from whatever the
/// battery reports.
fn battery_line(battery: &kuma_platform::battery::Battery) -> String {
    let name = [battery.maker.as_deref(), battery.model.as_deref()]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" ");
    let parts = [
        battery
            .health()
            .map(|health| format!("health {health:.0}%")),
        battery.cycles.map(|cycles| format!("{cycles} cycles")),
        battery.limit.map(|limit| format!("limit {limit}%")),
        battery
            .energy_now
            .zip(battery.energy_full)
            .map(|(now, full)| format!("{now:.1} of {full:.1} Wh")),
        (!name.is_empty()).then_some(name),
        battery.technology.clone(),
    ];
    let line = parts
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" \u{b7} ");
    if line.is_empty() {
        "nothing more reported".to_string()
    } else {
        line
    }
}

/// "3d 4h 12m", "4h 12m", "12m": the machine's age at a glance.
fn human_uptime(secs: f64) -> String {
    let secs = secs as u64;
    let mins = (secs / 60) % 60;
    let hours = (secs / 3600) % 24;
    let days = secs / 86400;
    if days > 0 {
        format!("{days}d {hours}h {mins}m")
    } else if hours > 0 {
        format!("{hours}h {mins}m")
    } else {
        format!("{mins}m")
    }
}

// ---------- the shell's palette handshake ----------

/// Read the shell's published palette, or the built-ins when absent.
fn read_palette() -> kuma_platform::palette::Palette {
    kuma_platform::palette::read().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn member_leads_with_the_title_then_the_name() {
        let mut row = ProcRow {
            pid: 1,
            parent: None,
            name: "electron".into(),
            cpu: 0.,
            mem: 0,
            disk: 0,
            window: Some(sample::WindowRef {
                app_id: Some("kuma-term".into()),
                title: "main".into(),
                focused: false,
            }),
        };
        // the app's name is the group header: the member says the title
        assert_eq!(member_lead(&row), "main");
        row.window.as_mut().unwrap().title = String::new();
        assert_eq!(member_lead(&row), "electron");
        row.window = None;
        assert_eq!(member_lead(&row), "electron");
    }

    #[test]
    fn rows_copy_as_one_greppable_line() {
        let zen = ProcRow {
            pid: 100,
            parent: None,
            name: "zen".into(),
            cpu: 12.34,
            mem: 1_234_567_890,
            disk: 0,
            window: Some(sample::WindowRef {
                app_id: Some("zen".into()),
                title: "blog post".into(),
                focused: false,
            }),
        };
        let helper = ProcRow {
            pid: 101,
            parent: Some(100),
            name: "zen-worker".into(),
            cpu: 3.,
            mem: 1000,
            disk: 0,
            window: None,
        };
        // the group row: the app's name and sums, every member pid
        let group = AppGroup {
            key: "zen".into(),
            name: "Zen".into(),
            cpu: 15.34,
            mem: 1_234_568_890,
            disk: 0,
            background: false,
            has_focused: false,
            members: vec![zen.clone(), helper],
        };
        assert_eq!(group_line(&group), "Zen  15.3%  1.1 GiB  pids 100, 101");
        // the member row: the lead it displays (the title here)
        assert_eq!(member_line(&zen), "blog post  12.3%  1.1 GiB  pid 100");
    }

    #[test]
    fn the_disk_suffix_whispers_only_when_busy() {
        assert_eq!(disk_suffix(0), None);
        assert_eq!(
            disk_suffix(200 * 1024),
            Some("\u{b7} 200.0 KiB/s".to_string())
        );
        assert_eq!(rate(1.5 * 1024. * 1024.), "1.5 MiB/s".to_string());
        assert_eq!(
            human_uptime(3. * 86400. + 4. * 3600. + 12. * 60.),
            "3d 4h 12m"
        );
        assert_eq!(human_uptime(4. * 3600. + 12. * 60.), "4h 12m");
        assert_eq!(human_uptime(12. * 60.), "12m");
    }

    #[test]
    fn the_battery_note_says_what_it_is_doing() {
        use kuma_platform::battery::{State, Total};
        let mut total = Total {
            state: State::Discharging,
            percent: 50,
            energy_now: Some(20.),
            energy_full: Some(40.),
            power: Some(8.4),
        };
        // not enough of a minute yet to guess the time left
        assert_eq!(
            battery_note(&total, &[8.; 10], None),
            "on battery \u{b7} 8.4 W"
        );
        // 20 Wh at an average of 8 W
        assert_eq!(
            battery_note(&total, &[8.; POWER_WINDOW], None),
            "on battery \u{b7} 8.4 W \u{b7} 2h 30m left"
        );
        total.state = State::Charging;
        assert_eq!(
            battery_note(&total, &[20.; POWER_WINDOW], None),
            "charging \u{b7} 8.4 W \u{b7} 1h 0m to full"
        );
        // held below full by a charge limit: not a fault
        total.state = State::PluggedIn;
        assert_eq!(
            battery_note(&total, &[], Some(80)),
            "plugged in \u{b7} held at 80%"
        );
        assert_eq!(battery_note(&total, &[], None), "plugged in");
        total.state = State::Full;
        assert_eq!(battery_note(&total, &[], None), "full");
    }

    fn tdrive(name: &str, test: Option<drives::Test>, problems: &[&str]) -> Drive {
        Drive {
            path: format!("/drives/{name}"),
            name: name.into(),
            report: test.map(|test| drives::Report {
                kind: drives::Kind::Nvme,
                problems: problems.iter().map(|line| line.to_string()).collect(),
                worn: Some(9),
                temp: Some(51.85),
                hours: Some(4574),
                test,
            }),
        }
    }

    #[test]
    fn the_drives_card_leads_with_what_is_wrong() {
        use drives::Test::{Passed, Running};
        let good = || tdrive("good", Some(Passed), &[]);
        let silent = || tdrive("stick", None, &[]);
        let bad = || tdrive("bad", Some(Passed), &["It has 3 bad sectors."]);
        assert_eq!(
            drives_lines(&[good(), silent()]),
            (
                "Healthy".into(),
                "9% worn \u{b7} click for detail".into(),
                false
            )
        );
        // silence is not health
        assert_eq!(drives_lines(&[silent()]).0, "\u{2014}");
        assert_eq!(drives_lines(&[bad()]).0, "Needs attention");
        assert_eq!(drives_lines(&[good(), bad()]).0, "1 needs attention");
        assert!(drives_lines(&[bad(), bad()]).2);
        let testing = tdrive("good", Some(Running { left: Some(40) }), &[]);
        assert_eq!(
            drives_lines(std::slice::from_ref(&testing)).1,
            "self-test running"
        );
        assert!(drive_facts(&testing).ends_with("self-test: 40% left"));
        assert_eq!(
            drive_facts(&good()),
            "52\u{b0}C \u{b7} 9% worn \u{b7} 4574 hours on \u{b7} last self-test passed"
        );
        assert_eq!(drive_facts(&silent()), "doesn't report its health");
    }

    #[test]
    fn the_gpu_card_says_why_it_has_no_number() {
        let gpu = |state| gpu::Gpu {
            name: "Radeon".into(),
            state,
        };
        let reading = gpu::Reading {
            busy: 37.4,
            temp: Some(66.6),
            fan_rpm: Some(0),
            watts: Some(19.98),
            ..gpu::Reading::default()
        };
        let working = gpu(gpu::State::Reading(reading));
        assert_eq!(
            gpu_lines(&[gpu(gpu::State::Asleep), working.clone()]),
            ("37%".into(), "67\u{b0}C \u{b7} Radeon".into())
        );
        assert_eq!(
            gpu_sensors(&working),
            "37% busy \u{b7} 67\u{b0}C \u{b7} 20.0 W \u{b7} fan off"
        );
        assert_eq!(gpu_lines(&[gpu(gpu::State::Asleep)]).0, "asleep");
        assert_eq!(
            gpu_lines(&[gpu(gpu::State::Unsupported)]).1,
            "Radeon \u{b7} not supported yet"
        );
    }

    #[test]
    fn the_battery_detail_is_one_line() {
        let battery = kuma_platform::battery::Battery {
            name: "BAT0".into(),
            energy_now: Some(29.68),
            energy_full: Some(39.7),
            energy_design: Some(45.),
            cycles: Some(184),
            technology: Some("Li-poly".into()),
            model: Some("L22D3PE0".into()),
            maker: Some("Sunwoda".into()),
            ..Default::default()
        };
        assert_eq!(
            battery_line(&battery),
            "health 88% \u{b7} 184 cycles \u{b7} 29.7 of 39.7 Wh \u{b7} Sunwoda L22D3PE0 \u{b7} Li-poly"
        );
        assert_eq!(
            battery_line(&kuma_platform::battery::Battery::default()),
            "nothing more reported"
        );
    }

    #[test]
    fn the_card_histories_cap_at_their_window() {
        let mut hist = Vec::new();
        for sample in 0..60 {
            push_hist(&mut hist, sample as f32, CARD_HIST);
        }
        assert_eq!(hist.len(), CARD_HIST);
        assert_eq!(hist[0], (60 - CARD_HIST) as f32);
        assert_eq!(hist[CARD_HIST - 1], 59.);
        // the cpu card's window runs longer, to match its width
        let mut cpu = Vec::new();
        for sample in 0..(CPU_HIST as u32 + 5) {
            push_hist(&mut cpu, sample as f32, CPU_HIST);
        }
        assert_eq!(cpu.len(), CPU_HIST);
        assert_eq!(cpu[0], 5.);
        assert_eq!(cpu[CPU_HIST - 1], (CPU_HIST + 4) as f32);
    }

    /// The memory drop-down closes against the card: the in-use row
    /// is the card's own used figure, available is what remains, and
    /// every bucket sums into its section, so the rows land on the
    /// total with nothing double counted.
    #[test]
    fn the_memory_rows_close_to_the_card() {
        use std::sync::Arc;

        use crate::stats::MemInfo;

        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(()),
        );
        let mut window = app.open_window(MonitorView::new);
        app.run_until_parked();
        window.update(|view, _, _| {
            // this machine's shape, at the beat the user audited
            view.mem_total = 14_868_776 * 1024;
            view.mem_used = 4_471_152 * 1024;
            view.vitals.mem = MemInfo {
                apps: 2_742_076 * 1024,
                shared: 48_716 * 1024,
                kernel: 336_992 * 1024,
                free: 758_992 * 1024,
                ..MemInfo::default()
            };
            let rows = view.mem_rows();
            let row = |name: &str| {
                rows.iter()
                    .find(|r| r.0 == name)
                    .map(|&(_, bytes, _, _)| bytes)
                    .unwrap_or_else(|| panic!("{name} missing"))
            };
            // the sections answer to the card's own arithmetic
            assert_eq!(row("IN USE"), view.mem_used);
            assert_eq!(row("AVAILABLE"), view.mem_total - view.mem_used);
            // the buckets nest: each side sums to its section
            assert_eq!(
                row("APPS") + row("SHARED") + row("KERNEL") + row("OTHER"),
                view.mem_used
            );
            assert_eq!(row("FREE") + row("CACHE"), view.mem_total - view.mem_used);
            // and every byte of ram is spoken for exactly once
            let all: u64 = rows.iter().filter(|r| !r.3).map(|r| r.1).sum();
            assert_eq!(all, view.mem_total);
        });
    }

    /// The row sparks' rings: one sample per beat capped at the
    /// cards' window, and a ring dies with its group, so the map
    /// never gathers dead keys.
    #[test]
    fn the_row_spark_rings_cap_and_die_with_their_group() {
        use std::sync::Arc;

        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(()),
        );
        let mut window = app.open_window(MonitorView::new);
        app.run_until_parked();
        let snap_row = |pid: u32, name: &str, cpu: f32| ProcRow {
            pid,
            parent: None,
            name: name.into(),
            cpu,
            mem: 10,
            disk: 0,
            window: None,
        };
        let snap = |rows: Vec<ProcRow>| Snapshot {
            cpu_total: 0.,
            mem_used: 0,
            mem_total: 0,
            swap_used: 0,
            swap_total: 0,
            rows,
        };
        window.update(|view, _, _| {
            for beat in 0..(CARD_HIST + 5) {
                view.apply_snapshot(
                    snap(vec![snap_row(7, "sparky", beat as f32)]),
                    Vitals::default(),
                    Vec::new(),
                );
            }
            let ring = &view.group_hists["sparky"];
            assert_eq!(ring.len(), CARD_HIST);
            // the window slides: the first five beats are gone
            assert_eq!(ring[0], 5.);
            assert_eq!(ring[CARD_HIST - 1], (CARD_HIST + 4) as f32);
            // the group dies, its ring dies with it
            view.apply_snapshot(
                snap(vec![snap_row(8, "other", 1.)]),
                Vitals::default(),
                Vec::new(),
            );
            assert!(!view.group_hists.contains_key("sparky"));
            assert!(view.group_hists.contains_key("other"));
        });
    }

    /// The row spark paints under the cpu figure: a short strip at
    /// the cell's bottom, inside the cpu column, never tall enough
    /// to reach the digits.
    #[test]
    fn the_row_spark_paints_under_the_cpu_figure() {
        use std::sync::Arc;

        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(()),
        );
        let mut window = app.open_window(MonitorView::new);
        app.run_until_parked();
        window.update(|view, _, cx| {
            view.apply_snapshot(
                Snapshot {
                    cpu_total: 0.,
                    mem_used: 0,
                    mem_total: 0,
                    swap_used: 0,
                    swap_total: 0,
                    rows: vec![ProcRow {
                        pid: 7,
                        parent: None,
                        name: "sparky".into(),
                        cpu: 40.,
                        mem: 10,
                        disk: 0,
                        window: Some(sample::WindowRef {
                            app_id: Some("Sparky".into()),
                            title: "main".into(),
                            focused: false,
                        }),
                    }],
                },
                Vitals::default(),
                Vec::new(),
            );
            cx.notify();
        });
        app.run_until_parked();
        let bounds = window.update(|_, window, _| {
            let row = window
                .debug_element_bounds("row-line")
                .expect("the group row never painted");
            let spark = window
                .debug_element_bounds("row-spark")
                .expect("the row spark never painted");
            (row, spark)
        });
        let (row, spark) = bounds;
        // a whisper strip: short, pinned to the row's bottom, and
        // living in the cpu column (72px, left of the mem column's
        // 104)
        assert!(
            spark.size.height <= px(ROW_SPARK_H + 1.),
            "spark is {:?} tall",
            spark.size
        );
        assert!(
            spark.size.width <= px(73.),
            "spark is {:?} wide, the cell is {:?}",
            spark.size,
            row.size
        );
        let row_bottom = row.origin.y + row.size.height;
        assert!(
            (spark.origin.y + spark.size.height - row_bottom).abs() < px(1.5),
            "spark {spark:?} is not anchored at the row's bottom {row:?}"
        );
        let row_right = row.origin.x + row.size.width;
        assert!(
            spark.origin.x >= row_right - px(177.5),
            "spark at {:?} strays out of the cpu column (row {row:?})",
            spark.origin
        );
        assert!(
            spark.origin.x >= row.origin.x - px(0.5)
                && spark.origin.y >= row.origin.y - px(0.5)
                && spark.origin.x + spark.size.width <= row.origin.x + row.size.width + px(0.5)
                && spark.origin.y + spark.size.height <= row.origin.y + row.size.height + px(0.5),
            "spark {spark:?} escaped its row {row:?}"
        );
    }

    /// The overflow the first strip died of: cards that refused to
    /// shrink below their text and a memory bar whose width arithmetic
    /// disagreed with its track. Asserts the layout consequences in a
    /// real painted window with absurd injected values: no card may
    /// escape the strip, and the fill must be exactly the fraction of
    /// its track at 100% and at a quarter.
    #[test]
    fn the_vitals_cards_hold_their_numbers() {
        use std::sync::Arc;

        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(()),
        );
        let mut window = app.open_window(MonitorView::new);
        app.run_until_parked();
        window.update(|view, _, cx| {
            view.vitals.net_rx = 3.7e9;
            view.vitals.net_tx = 2.9e9;
            view.vitals.io_read = 1.2e9;
            view.vitals.io_write = 4096.;
            view.vitals.psi = [Some(99.9), Some(50.), None];
            view.vitals.cpu_temp = Some(99.9);
            // whatever battery the machine running the test has: none,
            // so the cpu card is two columns
            view.vitals.batteries = Vec::new();
            // a fourth column, and its drop-down
            view.vitals.gpus = vec![gpu::Gpu {
                name: "Radeon 660M / 680M".into(),
                state: gpu::State::Reading(gpu::Reading {
                    busy: 100.,
                    vram: Some((1, 2)),
                    shared: Some((1, 2)),
                    ..gpu::Reading::default()
                }),
            }];
            view.open_cards.insert(Card::Gpu);
            // a drive takes the wide memory card's second column
            view.drives = vec![tdrive(
                "bear",
                Some(drives::Test::Never),
                &["It is too hot."],
            )];
            view.open_cards.insert(Card::Drives);
            view.mem_used = view.mem_total;
            view.swap_used = 8 * 1024 * 1024 * 1024;
            view.swap_total = view.swap_used;
            view.history = vec![87.; CPU_HIST];
            view.temp_hist = vec![95.; CARD_HIST];
            view.disk_hist = vec![1.2e9; CARD_HIST];
            view.net_hist = vec![6.6e9; CARD_HIST];
            view.procs_hist = vec![3.; CARD_HIST];
            view.mem_hist = vec![87.; CARD_HIST];
            cx.notify();
        });
        app.run_until_parked();
        let bounds = window.update(|_, window, _| {
            let probe = |sel: &str| {
                window
                    .debug_element_bounds(sel)
                    .unwrap_or_else(|| panic!("{sel} never painted"))
            };
            let rows: Vec<(String, _)> = ["vitals-strip", "vitals-strip-2", "vitals-strip-3"]
                .iter()
                .map(|sel| (sel.to_string(), probe(sel)))
                .collect();
            // (card selector, its row selector, bounds)
            let cards: Vec<(String, String, _)> = [
                ("card-cpu", "vitals-strip"),
                ("card-gpu", "vitals-strip"),
                ("card-temp", "vitals-strip"),
                ("card-psi", "vitals-strip-2"),
                ("card-load", "vitals-strip-2"),
                ("card-procs", "vitals-strip-2"),
                ("card-mem", "vitals-strip-3"),
                ("card-disk", "vitals-strip-3"),
                ("card-drives", "vitals-strip-3"),
                ("card-net", "vitals-strip-3"),
            ]
            .iter()
            .map(|(card, row)| (card.to_string(), row.to_string(), probe(card)))
            .collect();
            assert!(probe("gpu-detail").size.height > px(60.));
            let detail = probe("drives-detail");
            let button = probe("self-test");
            assert!(button.right() <= detail.right() && button.bottom() <= detail.bottom());
            let track = probe("mem-track");
            let fill = probe("mem-fill");
            (rows, cards, track, fill)
        });
        let (rows, cards, track, fill) = bounds;
        for (sel, row_sel, card) in &cards {
            let row = &rows
                .iter()
                .find(|(probe_sel, _)| probe_sel == row_sel)
                .unwrap()
                .1;
            assert!(
                card.origin.x >= row.origin.x - px(0.5)
                    && card.size.width + card.origin.x <= row.size.width + row.origin.x + px(0.5)
                    && card.size.height <= row.size.height + px(0.5),
                "{sel} escaped {row_sel}: card {card:?} in row {row:?}"
            );
        }
        // full: the fill is the whole track
        assert!(
            (fill.size.width - track.size.width).abs() < px(1.),
            "fill at 100% is {:?} of track {:?}",
            fill.size,
            track.size
        );
        // the grid: every single-width card is exactly as wide as
        // its neighbors in the other rows, and the cpu hero is two
        // units plus one gap. Taffy rounds per cell, so the slack
        // forgives half a pixel per cell.
        let width_of = |sel: &str| {
            cards
                .iter()
                .find(|(probe_sel, _, _)| probe_sel == sel)
                .unwrap()
                .2
                .size
                .width
        };
        let unit = width_of("card-load");
        for sel in [
            "card-gpu",
            "card-temp",
            "card-procs",
            "card-mem",
            "card-disk",
            "card-drives",
            "card-net",
        ] {
            let w = width_of(sel);
            assert!(
                (w - unit).abs() < px(1.),
                "{sel} is {w:?} wide but the grid unit is {unit:?}"
            );
        }
        for sel in ["card-cpu", "card-psi"] {
            let w = width_of(sel);
            assert!(
                (w - (unit * 2. + px(8.))).abs() < px(2.),
                "{sel} is {w:?} wide but two units plus a gap is {:?}",
                unit * 2. + px(8.)
            );
        }
        // a quarter: the fill is a quarter of the track
        app.run_until_parked();
        window.update(|view, _, cx| {
            view.mem_used = view.mem_total / 4;
            cx.notify();
        });
        app.run_until_parked();
        let quarter = window.update(|_, window, _| {
            let track = window.debug_element_bounds("mem-track").unwrap();
            let fill = window.debug_element_bounds("mem-fill").unwrap();
            (track, fill)
        });
        let (track, fill) = quarter;
        assert!(
            (fill.size.width - track.size.width / 4.).abs() < px(1.),
            "fill at 25% is {:?} of track {:?}",
            fill.size,
            track.size
        );
        assert!(fill.size.width + fill.origin.x <= track.size.width + track.origin.x + px(0.5));
        // with a battery: the cpu card gives up its second column, and
        // the battery card is one grid unit beside temp
        window.update(|view, _, cx| {
            view.vitals.batteries = vec![kuma_platform::battery::Battery {
                name: "BAT0".into(),
                state: kuma_platform::battery::State::Discharging,
                percent: 100,
                energy_now: Some(99.9),
                energy_full: Some(99.9),
                power: Some(99.9),
                ..Default::default()
            }];
            view.power_hist = vec![99.9; CARD_HIST];
            view.power_window = vec![99.9; POWER_WINDOW];
            cx.notify();
        });
        app.run_until_parked();
        let widths = window.update(|_, window, _| {
            let width = |sel: &str| {
                window
                    .debug_element_bounds(sel)
                    .unwrap_or_else(|| panic!("{sel} never painted"))
                    .size
                    .width
            };
            (
                width("card-cpu"),
                width("card-temp"),
                width("card-battery"),
                width("card-load"),
            )
        });
        let (cpu, temp, battery, unit) = widths;
        for (name, w) in [("cpu", cpu), ("temp", temp), ("battery", battery)] {
            assert!(
                (w - unit).abs() < px(1.),
                "{name} is {w:?} wide beside a battery, not the unit {unit:?}"
            );
        }
    }

    /// The proof the last rounds lacked: header and rows get their
    /// cells from one Col spec, and this asserts they land on the
    /// same x-extents in a real painted window, not in my reasoning.
    #[test]
    fn row_cells_share_the_header_s_column_extents() {
        use std::sync::Arc;

        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(()),
        );
        let mut window = app.open_window(MonitorView::new);
        app.run_until_parked();
        // in the test container there are no windows and no windowed
        // ancestors: unfold the background roster so the table surely
        // paints member rows
        window.update(|view, _, cx| {
            view.show_background = true;
            view.expanded_apps = view.groups.iter().map(|g| g.key.clone()).collect();
            cx.notify();
        });
        app.run_until_parked();
        let extents = window.update(|_, window, _| {
            let probe = |sel: &str| {
                window
                    .debug_element_bounds(sel)
                    .map(|b| (sel.to_string(), b))
            };
            let mut all: Vec<(String, gpui::Bounds<gpui::Pixels>)> = Vec::new();
            all.extend(probe("hdr-line"));
            all.extend(probe("row-line"));
            for col in COLS {
                all.extend(probe(&format!("hdr-{}", col.label())));
                all.extend(probe(&format!("row-{}", col.label())));
            }
            all
        });
        let bad: Vec<String> = COLS
            .iter()
            .filter_map(|col| {
                let hdr = extents
                    .iter()
                    .find(|(sel, _)| *sel == format!("hdr-{}", col.label()))
                    .map(|(_, b)| *b)?;
                let row = extents
                    .iter()
                    .find(|(sel, _)| *sel == format!("row-{}", col.label()))
                    .map(|(_, b)| *b)?;
                if (hdr.origin.x - row.origin.x).abs() < px(1.)
                    && (hdr.size.width - row.size.width).abs() < px(1.)
                {
                    None
                } else {
                    Some(format!(
                        "{col:?}: hdr x={} w={} | row x={} w={}",
                        hdr.origin.x, hdr.size.width, row.origin.x, row.size.width
                    ))
                }
            })
            .collect();
        let dump = extents
            .iter()
            .map(|(sel, b)| {
                format!(
                    "{sel}: x={} y={} w={} h={}",
                    b.origin.x, b.origin.y, b.size.width, b.size.height
                )
            })
            .collect::<Vec<_>>()
            .join("\n  ");
        assert!(
            bad.is_empty(),
            "column extents diverge:\n{}\nall bounds:\n  {dump}",
            bad.join("\n")
        );
    }

    // ---------- the filter ----------

    fn prow(pid: u32, name: &str) -> ProcRow {
        ProcRow {
            pid,
            parent: None,
            name: name.to_string(),
            cpu: 1.,
            mem: 10,
            disk: 0,
            window: None,
        }
    }

    fn fgroup(name: &str, background: bool, members: Vec<ProcRow>) -> AppGroup {
        AppGroup {
            key: name.to_lowercase(),
            name: name.to_string(),
            cpu: members.iter().map(|m| m.cpu).sum(),
            mem: members.iter().map(|m| m.mem).sum(),
            disk: 0,
            background,
            has_focused: false,
            members,
        }
    }

    fn k(key: &str, ch: Option<&str>) -> Keystroke {
        Keystroke {
            key: key.to_string(),
            modifiers: gpui::Modifiers::default(),
            key_char: ch.map(str::to_string),
        }
    }

    #[test]
    fn the_filter_takes_plain_typing_only() {
        use std::sync::Arc;

        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(()),
        );
        let mut window = app.open_window(MonitorView::new);
        app.run_until_parked();
        window.update(|view, _, _| {
            // the knobs must not leak into the owner's real state
            // file: a test run that typed here would persist "ku"
            view.state_path = None;
            assert!(view.filter_key(&k("k", Some("k"))));
            assert!(view.filter_key(&k("u", Some("u"))));
            assert_eq!(view.filter, "ku");
            // a plain key without key_char (enter, the arrows) is not typing
            assert!(!view.filter_key(&k("down", None)));
            // a modifier disqualifies even with a char
            let mut ctrl = k("k", Some("k"));
            ctrl.modifiers.control = true;
            assert!(!view.filter_key(&ctrl));
            // backspace pops, escape clears, escape on empty is a no-op
            assert!(view.filter_key(&k("backspace", None)));
            assert_eq!(view.filter, "k");
            assert!(view.filter_key(&k("escape", None)));
            assert_eq!(view.filter, "");
            assert!(!view.filter_key(&k("escape", None)));
        });
    }

    /// Typing reaches the filter once, though the window also has the
    /// input method's handler, and what an input method composes waits
    /// beside the filter until it is typed (#210).
    #[test]
    fn the_filter_takes_a_key_once_and_what_an_input_method_types() {
        use kuma_platform::ime::{ImeEdit, ImeField};
        use std::sync::Arc;

        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(()),
        );
        let mut window = app.open_window(MonitorView::new);
        app.run_until_parked();
        window.update(|view, window, cx| {
            view.state_path = None;
            view.filter.clear();
            view.focus.focus(window, cx);
        });
        app.run_until_parked();
        window.simulate_keystroke("z");
        window.update(|view, window, cx| {
            assert_eq!(view.filter, "z", "a plain key types once");
            view.ime_edit(ImeEdit::Compose(Some("せ".into())), window, cx);
            assert_eq!(view.filter, "z");
            view.ime_edit(ImeEdit::Compose(None), window, cx);
            view.ime_edit(ImeEdit::Commit("全".into()), window, cx);
            assert_eq!(view.filter, "z全");
            assert_eq!(view.composing, None);
        });
    }

    #[test]
    fn the_filter_hides_what_it_misses_and_surfaces_what_it_finds() {
        use std::sync::Arc;

        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(()),
        );
        let mut window = app.open_window(MonitorView::new);
        app.run_until_parked();
        window.update(|view, _, _| {
            view.groups = vec![
                fgroup(
                    "Firefox",
                    false,
                    vec![prow(1, "firefox"), prow(2, "Web Content")],
                ),
                fgroup("zen", false, vec![prow(3, "zen")]),
                fgroup("pipewire", true, vec![prow(4, "pipewire")]),
            ];
            // no filter: both app groups plus the background summary
            // (the background group itself sits behind the closed fold)
            assert_eq!(view.visible_items().len(), 3);

            // a member match pulls its header along, narrowed to the
            // matches; the summary hides, nothing in the background
            // matched "content"
            view.filter = "content".into();
            let items = view.visible_items();
            assert_eq!(items.len(), 2, "firefox header and the match");
            match &items[0] {
                Item::Group { index, open, .. } => {
                    assert_eq!(*index, 0);
                    assert!(*open, "a member-matched group shows its matches");
                }
                _ => panic!("expected a group row"),
            }
            match &items[1] {
                Item::Member { group, member } => {
                    assert_eq!(*group, 0);
                    assert_eq!(*member, 1);
                }
                _ => panic!("expected the matched member"),
            }

            // a background match surfaces past the fold: "pipe" hits
            // the group's name, so the expand state governs (closed
            // until clicked), the row itself dim
            view.filter = "pipe".into();
            let items = view.visible_items();
            assert_eq!(items.len(), 2);
            match &items[1] {
                Item::Group {
                    index, dim, open, ..
                } => {
                    assert_eq!(*index, 2);
                    assert!(*dim);
                    assert!(!*open);
                }
                _ => panic!("expected the surfaced background group"),
            }

            // a miss hides everything, summary included, so the
            // table goes quiet and the miss line speaks
            view.filter = "qqq".into();
            assert!(view.visible_items().is_empty());
        });
    }

    /// The CSD bar renders above the vitals: the drag zone starts at
    /// the window's top, the button cluster stays inside the bar's
    /// height, and the glyphs resolve from the app's asset source.
    #[test]
    fn the_titlebar_renders_over_the_vitals() {
        use std::sync::Arc;

        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(kuma_platform::titlebar::Assets),
        );
        let mut window = app.open_window(MonitorView::new);
        app.run_until_parked();
        // one fresh frame so the bar's paint records its bounds
        window.update(|_, _, cx| cx.notify());
        app.run_until_parked();
        let (drag, close) = window.update(|_, window, _| {
            (
                window.debug_element_bounds("kuma-titlebar-drag").unwrap(),
                window.debug_element_bounds("kuma-titlebar-close").unwrap(),
            )
        });
        assert_eq!(drag.origin.y, px(0.), "the bar is the window's first child");
        // the bar's hairline is inset of its 34px, so the children
        // stop one pixel short
        assert_eq!(close.bottom(), px(kuma_platform::titlebar::BAR_HEIGHT - 1.));
        assert!(
            drag.right() < close.origin.x,
            "drag zone left of the buttons"
        );
    }

    /// The titlebar's glyphs must rasterize to actual ink: a path the
    /// SVG parser drops paints nothing and the button goes blind (the
    /// missing minus, caught here).
    #[test]
    fn the_titlebar_glyphs_rasterize() {
        use gpui::AssetSource;
        use std::sync::Arc;

        let assets = Arc::new(kuma_platform::titlebar::Assets);
        let renderer = gpui::SvgRenderer::new(assets.clone());
        for (name, path) in [
            ("minimize", "icons/titlebar_minimize.svg"),
            ("maximize", "icons/titlebar_maximize.svg"),
            ("close", "icons/titlebar_close.svg"),
        ] {
            let bytes = assets
                .load(path)
                .unwrap()
                .unwrap_or_else(|| panic!("{name}: nothing at {path}"));
            let image = renderer
                .render_single_frame(bytes.as_ref(), 1.0)
                .unwrap_or_else(|err| panic!("{name}: did not parse: {err}"));
            let ink = image
                .as_bytes(0)
                .unwrap()
                .iter()
                .skip(3)
                .step_by(4)
                .filter(|&alpha| *alpha > 0)
                .count();
            assert!(ink > 20, "{name}: only {ink} inked pixels rasterized");
        }
    }

    #[test]
    fn the_state_parse_round_trips_the_knobs_and_forgives_the_rest() {
        let saved = parse_state(
            "sort=mem\ndirection=up\nfilter=zen\ncards=memory,network\nbackground=open\n\
             unfolded=zen\nunfolded=a,b=c\n",
        );
        assert_eq!(
            saved,
            Saved {
                sort: Some(SortKey::Mem),
                down: Some(false),
                filter: "zen".into(),
                cards: HashSet::from([Card::Mem, Card::Nets]),
                background: true,
                unfolded: HashSet::from(["zen".into(), "a,b=c".into()]),
            }
        );
        // a filter can carry an equals sign: split_once keeps the tail
        assert_eq!(parse_state("filter=a=b\nsort=name\n").filter, "a=b");
        // a file from before 0.17.0 has no direction: the column's own
        assert_eq!(parse_state("sort=mem\nfilter=\n").down, None);
        // unknown keys, malformed lines, a bad word: all die quietly, a
        // future key or a hand edit must not break a read
        assert_eq!(
            parse_state("future=1\nnope\nsort=zzz\ndirection=left\ncards=zzz,\nbackground=1\n"),
            Saved::default()
        );
        // every key speaks its own name and only its own
        for key in [SortKey::Cpu, SortKey::Mem, SortKey::Name, SortKey::Pid] {
            assert_eq!(SortKey::from_name(key.name()), Some(key));
        }
    }

    #[test]
    fn a_save_keeps_what_a_newer_version_wrote() {
        use std::sync::Arc;

        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(()),
        );
        let mut window = app.open_window(MonitorView::new);
        app.run_until_parked();
        window.update(|view, _, _| {
            view.state_path = None;
            let newer =
                "sort=threads\ndirection=down\nfilter=\ncards=\nbackground=closed\nlater=1\n";
            let saved = parse_state(newer);
            view.sort = saved.sort.unwrap_or(SortKey::Cpu);
            view.sort_down = true;
            view.filter = saved.filter;
            view.open_cards = saved.cards;
            view.expanded_apps = saved.unfolded;
            view.show_background = saved.background;
            view.loaded_state = kuma_platform::config::Loaded::new(newer, view.state_records());
            assert_eq!(view.state_text(), newer, "a save changed the file");
            view.sort = SortKey::Name;
            assert_eq!(
                view.state_text(),
                newer.replace("sort=threads", "sort=name")
            );
        });
    }

    #[test]
    fn the_knobs_land_in_the_state_file_and_read_back() {
        use std::sync::Arc;

        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(()),
        );
        let mut window = app.open_window(MonitorView::new);
        app.run_until_parked();
        let state = std::env::temp_dir().join(format!("kuma-monitor-state-{}", std::process::id()));
        let _ = std::fs::remove_file(&state);
        window.update(|view, _, cx| {
            view.state_path = Some(state.clone());
            view.filter.push_str("zen");
            view.expanded_apps = HashSet::from(["zen".into()]);
            view.show_background = true;
            view.toggle_card(Card::Nets, cx);
            view.toggle_card(Card::Mem, cx);
            view.toggle_card(Card::Nets, cx);
            // a first click sorts the column's own way, a second flips it
            view.set_sort(SortKey::Mem, cx);
            assert!(view.sort_down);
            view.set_sort(SortKey::Mem, cx);
            assert!(!view.sort_down);
        });
        let text = std::fs::read_to_string(&state).unwrap();
        assert_eq!(
            parse_state(&text),
            Saved {
                sort: Some(SortKey::Mem),
                down: Some(false),
                filter: "zen".into(),
                cards: HashSet::from([Card::Mem]),
                background: true,
                unfolded: HashSet::from(["zen".into()]),
            }
        );
        std::fs::remove_file(&state).ok();
    }

    #[test]
    fn a_restored_sort_applies_to_the_first_table_then_never_again() {
        use std::sync::Arc;

        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(()),
        );
        let mut window = app.open_window(MonitorView::new);
        app.run_until_parked();
        let snap_row = |pid: u32, name: &str, cpu: f32| ProcRow {
            pid,
            parent: None,
            name: name.into(),
            cpu,
            mem: 10,
            disk: 0,
            window: None,
        };
        let snap = |rows: Vec<ProcRow>| Snapshot {
            cpu_total: 0.,
            mem_used: 0,
            mem_total: 0,
            swap_used: 0,
            swap_total: 0,
            rows,
        };
        window.update(|view, _, _| {
            view.pending_sort = true;
            view.sort = SortKey::Name;
            view.sort_down = false;
            view.apply_snapshot(
                snap(vec![snap_row(2, "zeta", 90.), snap_row(1, "alpha", 1.)]),
                Vitals::default(),
                Vec::new(),
            );
            let names: Vec<String> = view.groups.iter().map(|g| g.name.clone()).collect();
            assert_eq!(names, vec!["alpha", "zeta"], "the restored sort applied");
            // a later beat must not re-sort: from here the order only
            // moves on the user's say-so, new groups at the tail
            view.apply_snapshot(
                snap(vec![
                    snap_row(3, "mid", 50.),
                    snap_row(1, "alpha", 1.),
                    snap_row(2, "zeta", 90.),
                ]),
                Vitals::default(),
                Vec::new(),
            );
            let names: Vec<String> = view.groups.iter().map(|g| g.name.clone()).collect();
            assert_eq!(names, vec!["alpha", "zeta", "mid"], "no re-sort, tail join");
        });
    }

    #[test]
    fn the_cursor_walks_the_rows_and_wraps() {
        use std::sync::Arc;

        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(()),
        );
        let mut window = app.open_window(MonitorView::new);
        app.run_until_parked();
        window.update(|view, _, cx| {
            view.groups = vec![
                fgroup("a", false, vec![prow(1, "a")]),
                fgroup("b", false, vec![prow(2, "b")]),
            ];
            // closed folds: two group rows, the cursor wraps both ways
            view.move_cursor(true, cx);
            assert_eq!(view.cursor, Some(0));
            view.move_cursor(true, cx);
            assert_eq!(view.cursor, Some(1));
            view.move_cursor(true, cx);
            assert_eq!(view.cursor, Some(0), "down wraps at the tail");
            view.move_cursor(false, cx);
            assert_eq!(view.cursor, Some(1), "up wraps at the head");
            // the kill key on a fold row is a no-op: a fold is a sum,
            // and the kill keys read the pid a member row carries
            view.kill_key(cx);
            assert!(view.kill_confirm.is_none());
            assert!(view.sigterm_pid.is_none());
        });
    }

    #[test]
    fn the_details_open_on_enter_follow_the_cursor_and_say_when_it_ended() {
        use std::sync::Arc;

        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(()),
        );
        let mut window = app.open_window(MonitorView::new);
        app.run_until_parked();
        window.update(|view, _, cx| {
            view.state_path = None;
            let mut groups = vec![fgroup(
                "zen",
                false,
                vec![prow(4_000_001, "zen"), prow(4_000_002, "helper")],
            )];
            groups[0].members[1].disk = 2048;
            view.groups = groups;
            view.expanded_apps.insert("zen".into());
            // nothing aimed at: nothing opens
            view.toggle_detail(cx);
            assert!(view.detail.is_none());
            view.move_cursor(true, cx);
            view.toggle_detail(cx);
            let target = |view: &MonitorView| view.detail.as_ref().map(|open| open.target.clone());
            assert_eq!(target(view), Some(Target::App("zen".into())));
            assert_eq!(view.target_pid(&Target::App("zen".into())), Some(4_000_001));
            assert!(
                busiest_disks(&view.groups[0])
                    .unwrap()
                    .starts_with("helper (4000002)")
            );
            // the arrows take the open panel along
            view.move_cursor(true, cx);
            view.move_cursor(true, cx);
            assert_eq!(target(view), Some(Target::Process(4_000_002)));
            view.refresh_snapshots();
            cx.notify();
        });
        app.run_until_parked();
        let panel = window.update(|_, window, _| window.debug_element_bounds("details"));
        assert!(panel.is_some_and(|bounds| bounds.size.height > gpui::px(20.)));
        window.update(|view, _, cx| {
            // no such process: the read said so
            assert!(view.detail.as_ref().unwrap().ended);
            view.toggle_detail(cx);
            assert!(view.detail.is_none(), "enter on the same row closes it");
        });
    }

    #[test]
    fn a_reused_pid_is_not_the_process_that_was_open() {
        let read = |started: f64| {
            Some(Detail {
                pid: 7,
                started,
                ..Detail::default()
            })
        };
        let open = |target: Target| OpenDetail {
            target,
            read: None,
            ended: false,
        };
        let mut process = open(Target::Process(7));
        assert!(land_detail(&mut process, read(1.)));
        assert!(!land_detail(&mut process, read(1.)), "nothing new");
        assert!(land_detail(&mut process, read(2.)));
        assert!(process.ended);
        assert_eq!(process.read.as_ref().unwrap().started, 1.);
        assert!(!land_detail(&mut process, read(1.)), "it stays ended");
        // an app goes on in another process
        let mut app = open(Target::App("zen".into()));
        land_detail(&mut app, read(1.));
        land_detail(&mut app, None);
        assert!(app.ended);
        assert!(land_detail(&mut app, read(2.)));
        assert!(!app.ended);
    }

    #[test]
    fn the_kill_key_never_signals_a_row_that_moved_in() {
        use std::sync::Arc;

        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(()),
        );
        let mut window = app.open_window(MonitorView::new);
        app.run_until_parked();
        // pids no process has: nothing real can be hit even if it fails
        let (first, second) = (u32::MAX - 1, u32::MAX - 2);
        window.update(|view, _, cx| {
            view.groups = vec![fgroup(
                "pair",
                false,
                vec![prow(first, "first"), prow(second, "second")],
            )];
            view.expanded_apps.insert("pair".into());
            // the header, then the first member
            view.move_cursor(true, cx);
            view.move_cursor(true, cx);
            assert_eq!(view.aimed, Some(Target::Process(first)));
            // the first ends: the second moves up into its row
            view.groups = vec![fgroup("pair", false, vec![prow(second, "second")])];
            view.kill_key(cx);
            assert!(view.sigterm_pid.is_none(), "nothing was signalled");
            assert!(view.signal_flash.is_none());
            // the cursor let go of the row that is gone
            assert_eq!(view.aimed, None);
            assert_eq!(view.cursor, None);
        });
    }

    #[test]
    fn the_kill_key_asks_with_sigterm_then_arms_the_sigkill_card() {
        use std::sync::Arc;

        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(()),
        );
        let mut window = app.open_window(MonitorView::new);
        app.run_until_parked();
        // a real child to aim at: sleep answers SIGTERM by exiting,
        // which is the whole point of the polite ask
        let mut sleeper = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .expect("sleeper child");
        let pid = sleeper.id();
        window.update(|view, _, cx| {
            view.groups = vec![fgroup("sleeper", false, vec![prow(pid, "sleeper")])];
            view.expanded_apps.insert("sleeper".into());
            // down twice: the header first, the member row second
            view.move_cursor(true, cx);
            view.move_cursor(true, cx);
            assert!(matches!(
                view.visible_items()[view.cursor.unwrap()],
                Item::Member { .. }
            ));
            // first press: one SIGTERM, no card
            view.kill_key(cx);
            assert!(view.kill_confirm.is_none());
            assert_eq!(view.sigterm_pid, Some(pid));
        });
        let mut exited = false;
        for _ in 0..100 {
            if sleeper.try_wait().unwrap().is_some() {
                exited = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(exited, "the sleeper never took the SIGTERM");
        window.update(|view, _, cx| {
            // the row is gone at the next beat: a press then signals
            // nothing and arms nothing
            view.groups = vec![];
            view.kill_key(cx);
            assert!(view.kill_confirm.is_none(), "armed on a row that left");
            // it comes back (a beat that still saw it), and the cursor
            // with it
            view.groups = vec![fgroup("sleeper", false, vec![prow(pid, "sleeper")])];
            view.move_cursor(true, cx);
            view.move_cursor(true, cx);
            view.sigterm_pid = Some(pid);
            // second press on the same row: it has not closed yet, so
            // the card arms instead of signaling again
            view.kill_key(cx);
            let (name, armed) = view.kill_confirm.clone().expect("card armed");
            assert_eq!(armed, pid);
            assert_eq!(name, "sleeper");
        });
        window.update(|view, _, cx| {
            // the yes: SIGKILL through the pidfd taken before the
            // SIGTERM, so it can reach only the sleeper, which is gone,
            // even though its pid is free for reuse by now
            view.confirm_sigkill(cx);
            assert!(view.kill_confirm.is_none());
            let (line, _) = view.signal_flash.clone().unwrap();
            assert!(
                line.contains(&format!("(pid {pid})")) && line.contains("already gone"),
                "flash: {line}"
            );
        });
        let _ = sleeper.wait();
    }
}
