//! The compositor-neutral mirror of session state: workspaces, windows,
//! and keyboard focus, however the running compositor spells them.
//! Widgets read this type and never the adapter underneath; `niri.rs`
//! is the first adapter, and sway and hyprland slot in beside it (the
//! adapters are picked at startup by which IPC socket exists).

use std::{collections::HashMap, time::Duration, time::Instant};

use anyhow::Result;
use gpui::{App, AppContext, Entity, EventEmitter};
use log::{debug, error, warn};
use serde::Deserialize;
use smol::channel::{Sender, bounded, unbounded};

/// How long a terminated stream waits before reopening. Long enough
/// that a restarting compositor is not hammered, short enough that a
/// bar goes stale for seconds rather than for the rest of the session.
const RECONNECT_AFTER: Duration = Duration::from_secs(3);
/// The backoff ceiling: a permanently dead socket logs once a minute
/// for the process life, not once every three seconds.
const RECONNECT_MAX: Duration = Duration::from_secs(60);
/// An attempt that stayed up this long was healthy: the next death
/// restarts the ladder at the bottom instead of climbing from sixty
/// seconds.
const RECONNECT_RESET: Duration = Duration::from_secs(60);

#[derive(Clone, Debug, Default, Deserialize)]
pub struct Workspace {
    #[serde(default)]
    pub id: u64,
    #[serde(default)]
    pub idx: u8,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub output: Option<String>,
    #[serde(default)]
    pub is_active: bool,
    #[serde(default)]
    pub is_focused: bool,
    #[serde(default)]
    pub is_urgent: bool,
    #[serde(default)]
    pub active_window_id: Option<u64>,
}

impl Workspace {
    /// The name someone gave it. Sway names every workspace, and a
    /// name that is only its number counts as none.
    pub fn own_name(&self) -> Option<&str> {
        self.name
            .as_deref()
            .filter(|name| !name.is_empty() && *name != self.idx.to_string())
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[allow(dead_code)]
pub struct SessionWindow {
    #[serde(default)]
    pub id: u64,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub app_id: Option<String>,
    #[serde(default)]
    pub workspace_id: Option<u64>,
    #[serde(default)]
    pub is_focused: bool,
    #[serde(default)]
    pub is_urgent: bool,
    /// When it last had focus, where the compositor says (niri): what
    /// a fresh mirror's order starts from.
    #[serde(default)]
    pub focus_timestamp: Option<FocusTime>,
}

/// The monotonic clock, which niri's focus timestamps count on.
fn monotonic_now() -> Option<Duration> {
    let mut now = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: clock_gettime writes only the timespec it is given
    if unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut now) } != 0 {
        return None;
    }
    Some(Duration::new(now.tv_sec as u64, now.tv_nsec as u32))
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
pub struct FocusTime {
    pub secs: u64,
    pub nanos: u32,
}

/// A screencast the compositor knows is running: a portal screen
/// share, a wlr-screencopy capture. Niri reports these first-party
/// (26.04), which is the honest signal the shell half of #66 asked
/// for; no pipewire-graph guessing.
#[derive(Clone, Debug, Deserialize)]
pub struct Cast {
    /// Stream ID: uniquely identifies the cast; the state's key.
    pub stream_id: u64,
    /// Session ID: the stop unit. One session can carry several
    /// streams, and only PipeWire sessions answer a stop.
    pub session_id: u64,
    pub kind: CastKind,
    pub target: CastTarget,
    /// False while the consumer paused the stream (an OBS scene
    /// switch, for one). A paused cast is still a cast.
    #[serde(default)]
    pub is_active: bool,
}

/// How the cast is fed. Niri's wire names are "PipeWire" and
/// "WlrScreencopy"; serde's unit-variant spelling matches as is.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
pub enum CastKind {
    /// A portal screencast, typically xdg-desktop-portal-gnome.
    PipeWire,
    /// A direct capture: wf-recorder and friends.
    WlrScreencopy,
}

impl CastKind {
    /// Whether the compositor accepts a stop for this kind: the
    /// sharing indicator's click only ends PipeWire sessions.
    pub fn stoppable(self) -> bool {
        matches!(self, CastKind::PipeWire)
    }
}

/// What the cast is pointed at. Window casts carry niri's window id,
/// which the bar resolves to a title against the session mirror.
#[derive(Clone, Debug, Deserialize)]
pub enum CastTarget {
    Nothing {},
    Output { name: String },
    Window { id: u64 },
}

/// The set of usable outputs changed: a monitor arrived, left, or a
/// config change enabled or disabled one. The mirror holds no output
/// state of its own (the truth is gpui's `cx.displays()`, which the
/// surfaces read live), so this event carries nothing: it is only the
/// trigger the surfaces reconcile against (ADR-0018).
#[derive(Clone, Copy, Debug)]
pub struct OutputsChanged;

/// The compositor's session events, whatever compositor sent them.
/// Adapters translate their wire format into this enum; the state
/// applies it blind.
#[derive(Debug)]
pub enum SessionEvent {
    Workspaces(Vec<Workspace>),
    WorkspaceActivated {
        id: u64,
        focused: bool,
    },
    Windows(HashMap<u64, SessionWindow>),
    WindowOpenedOrChanged(SessionWindow),
    WindowClosed(u64),
    WindowFocusChanged(Option<u64>),
    WindowUrgencyChanged {
        id: u64,
        urgent: bool,
    },
    WorkspaceUrgencyChanged {
        id: u64,
        urgent: bool,
    },
    Casts(Vec<Cast>),
    CastStartedOrChanged(Cast),
    CastStopped(u64),
    KeyboardLayouts(KeyboardLayouts),
    /// The usable-output set changed (ADR-0018): niri derives it from
    /// `WorkspacesChanged` behind a set-compare gate, sway maps its
    /// native output event. No mirror state; the mirror loop emits
    /// `OutputsChanged` through the entity for the surfaces.
    OutputsChanged,
}

/// The compositor's configured keyboard layouts: the names in their
/// configured order, and which index is live. The bar's layout widget
/// reads this; a single layout is nothing to indicate, so it hides.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct KeyboardLayouts {
    #[serde(default)]
    pub names: Vec<String>,
    #[serde(default)]
    pub current_idx: usize,
}

#[derive(Default)]
pub struct SessionState {
    workspaces: Vec<Workspace>,
    windows: HashMap<u64, SessionWindow>,
    focused_window: Option<u64>,
    /// Each window's place in the order they last had focus: higher is
    /// more recent. Kept here, so it works on every compositor.
    focus_order: HashMap<u64, u64>,
    focus_count: u64,
    /// When each window last had focus, for the switcher's "12 minutes
    /// ago": the compositor's timestamp where it gave one, then this
    /// mirror's own clock.
    focus_times: HashMap<u64, std::time::Instant>,
    casts: HashMap<u64, Cast>,
    keyboard_layouts: Option<KeyboardLayouts>,
    /// How many full window lists the compositor has sent. A window in
    /// one was open already; one that comes after it is new.
    window_lists: u64,
}

impl SessionState {
    pub fn focused_output(&self) -> Option<&str> {
        self.workspaces
            .iter()
            .find(|workspace| workspace.is_focused)
            .and_then(|workspace| workspace.output.as_deref())
    }

    pub fn workspaces_on(&self, output: &str) -> Vec<&Workspace> {
        let mut workspaces: Vec<_> = self
            .workspaces
            .iter()
            .filter(|workspace| workspace.output.as_deref() == Some(output))
            .collect();
        workspaces.sort_by_key(|workspace| workspace.idx);
        workspaces
    }

    pub fn focused_window(&self) -> Option<&SessionWindow> {
        let id = self.focused_window?;
        self.windows.get(&id)
    }

    /// The focused window, or the last one used on this workspace. niri
    /// reports no focused window while a panel has the keyboard, and
    /// the window is still the one in use. None on an empty workspace,
    /// where sway still reports the window it left.
    pub fn current_window(&self) -> Option<&SessionWindow> {
        let workspace = self
            .workspaces
            .iter()
            .find(|workspace| workspace.is_focused)?
            .id;
        let here = |window: &&SessionWindow| window.workspace_id == Some(workspace);
        self.focused_window()
            .filter(|window| window.workspace_id.is_none() || here(window))
            .or_else(|| {
                self.windows
                    .values()
                    .filter(here)
                    .filter(|window| self.focus_rank(window.id) > 0)
                    .max_by_key(|window| self.focus_rank(window.id))
            })
    }

    /// How recently a window had focus: higher is more recent, and 0
    /// is never, as far as the mirror knows.
    pub fn focus_rank(&self, id: u64) -> u64 {
        self.focus_order.get(&id).copied().unwrap_or(0)
    }

    /// When a window last had focus, if the mirror knows.
    pub fn focused_at(&self, id: u64) -> Option<std::time::Instant> {
        self.focus_times.get(&id).copied()
    }

    /// One workspace by id.
    pub fn workspace(&self, id: u64) -> Option<&Workspace> {
        self.workspaces.iter().find(|workspace| workspace.id == id)
    }

    /// How many screens have workspaces: one screen needs no names.
    pub fn output_count(&self) -> usize {
        let mut outputs: Vec<&str> = self
            .workspaces
            .iter()
            .filter_map(|workspace| workspace.output.as_deref())
            .collect();
        outputs.sort_unstable();
        outputs.dedup();
        outputs.len()
    }

    fn focus_moved(&mut self, id: Option<u64>) {
        if let Some(id) = id
            && self.focused_window != Some(id)
        {
            self.focus_count += 1;
            self.focus_order.insert(id, self.focus_count);
            self.focus_times.insert(id, std::time::Instant::now());
        }
        self.focused_window = id;
    }

    /// All windows in a stable order (by id); the dock iterates them.
    pub fn windows(&self) -> Vec<&SessionWindow> {
        let mut windows: Vec<&SessionWindow> = self.windows.values().collect();
        windows.sort_by_key(|window| window.id);
        windows
    }

    /// The live screencasts, in stable order (by stream id): what the
    /// bar's sharing indicator reads.
    pub fn casts(&self) -> Vec<Cast> {
        let mut casts: Vec<Cast> = self.casts.values().cloned().collect();
        casts.sort_by_key(|cast| cast.stream_id);
        casts
    }

    /// The keyboard layouts the compositor reports: what the bar's
    /// layout widget reads. None until the adapter's first report.
    pub fn window_lists(&self) -> u64 {
        self.window_lists
    }

    /// Every workspace, in no particular order.
    pub fn workspaces(&self) -> &[Workspace] {
        &self.workspaces
    }

    pub fn keyboard_layouts(&self) -> Option<&KeyboardLayouts> {
        self.keyboard_layouts.as_ref()
    }

    pub(crate) fn apply(&mut self, event: SessionEvent) {
        let before = self.summary();
        match event {
            SessionEvent::Workspaces(workspaces) => self.workspaces = workspaces,
            SessionEvent::WorkspaceActivated { id, focused } => {
                // a workspace this mirror has not heard of yet changes
                // nothing: the next full report brings it
                let Some(known) = self.workspaces.iter().find(|workspace| workspace.id == id)
                else {
                    return;
                };
                let output = known.output.clone();
                // niri: a focused activation makes this "the single
                // focused workspace" on every output, while each other
                // output keeps its own active workspace
                for workspace in &mut self.workspaces {
                    if workspace.id == id {
                        workspace.is_active = true;
                        workspace.is_focused = focused || workspace.is_focused;
                        continue;
                    }
                    if workspace.output == output {
                        workspace.is_active = false;
                    }
                    if focused {
                        workspace.is_focused = false;
                    }
                }
            }
            SessionEvent::Windows(windows) => {
                self.windows = windows;
                self.window_lists += 1;
                self.focus_order
                    .retain(|id, _| self.windows.contains_key(id));
                self.focus_times
                    .retain(|id, _| self.windows.contains_key(id));
                // the compositor's own order, where it has one: it goes
                // back further than this mirror does
                let mut timed: Vec<(FocusTime, u64)> = self
                    .windows
                    .values()
                    .filter_map(|window| Some((window.focus_timestamp?, window.id)))
                    .collect();
                timed.sort();
                let now = monotonic_now();
                for (time, id) in timed {
                    self.focus_count += 1;
                    self.focus_order.insert(id, self.focus_count);
                    // niri stamps focus with the monotonic clock
                    if let Some(now) = now {
                        let then = Duration::new(time.secs, time.nanos);
                        if let Some(age) = now.checked_sub(then)
                            && let Some(at) = std::time::Instant::now().checked_sub(age)
                        {
                            self.focus_times.insert(id, at);
                        }
                    }
                }
                let focused = self
                    .windows
                    .values()
                    .find(|window| window.is_focused)
                    .map(|window| window.id);
                // the order above may have put another window last
                self.focused_window = None;
                self.focus_moved(focused);
            }
            SessionEvent::WindowOpenedOrChanged(mut window) => {
                if window.is_focused {
                    self.focus_moved(Some(window.id));
                }
                // sway's window events do not say where the window is
                if window.workspace_id.is_none() {
                    window.workspace_id = self
                        .windows
                        .get(&window.id)
                        .and_then(|known| known.workspace_id);
                }
                self.windows.insert(window.id, window);
            }
            SessionEvent::WindowClosed(id) => {
                self.windows.remove(&id);
                self.focus_order.remove(&id);
                if self.focused_window == Some(id) {
                    self.focused_window = None;
                }
            }
            SessionEvent::WindowFocusChanged(id) => self.focus_moved(id),
            SessionEvent::WindowUrgencyChanged { id, urgent } => {
                if let Some(window) = self.windows.get_mut(&id) {
                    window.is_urgent = urgent;
                }
            }
            SessionEvent::WorkspaceUrgencyChanged { id, urgent } => {
                for workspace in &mut self.workspaces {
                    if workspace.id == id {
                        workspace.is_urgent = urgent;
                    }
                }
            }
            SessionEvent::Casts(casts) => {
                self.casts = casts
                    .into_iter()
                    .map(|cast| (cast.stream_id, cast))
                    .collect();
            }
            SessionEvent::CastStartedOrChanged(cast) => {
                self.casts.insert(cast.stream_id, cast);
            }
            SessionEvent::CastStopped(stream_id) => {
                self.casts.remove(&stream_id);
            }
            SessionEvent::KeyboardLayouts(layouts) => self.keyboard_layouts = Some(layouts),
            // no mirror state: the outputs' truth is gpui's displays,
            // and the surfaces reconcile on the emitted event (ADR-0018)
            SessionEvent::OutputsChanged => {}
        }
        // transition-only: the mirror's own telemetry, and the smoke's
        // assertion surface. A summary that kept logging would spam
        // every alt-tab; a summary that never logs leaves nothing to
        // diagnose a dead adapter with.
        let after = self.summary();
        if after != before {
            log::info!(
                "session: workspaces {} (focused {}), windows {} (focused {})",
                after.0,
                after
                    .1
                    .map(|id| id.to_string())
                    .unwrap_or_else(|| "none".into()),
                after.2,
                after
                    .3
                    .map(|id| id.to_string())
                    .unwrap_or_else(|| "none".into()),
            );
        }
    }

    /// (workspace count, focused workspace id, window count, focused
    /// window id): what changed between two applies.
    fn summary(&self) -> (usize, Option<u64>, usize, Option<u64>) {
        (
            self.workspaces.len(),
            self.workspaces
                .iter()
                .find(|workspace| workspace.is_focused)
                .map(|workspace| workspace.id),
            self.windows.len(),
            self.focused_window,
        )
    }
}

/// The mirror is also the hotplug trigger's broadcast point (ADR-0018):
/// an adapter that reports an output change emits `OutputsChanged`
/// through the entity, and the surfaces subscribe to reconcile.
impl EventEmitter<OutputsChanged> for SessionState {}

/// Wire the session state to whatever compositor this session runs:
/// detect the adapter by its IPC socket, then feed the mirror. A
/// session with no known compositor just leaves the state empty; the
/// session-fed widgets hide rather than render stale data.
pub fn connect(state: &Entity<SessionState>, cx: &mut App) {
    if crate::niri::socket_path().is_ok() {
        log::info!("session: niri compositor detected");
        crate::niri::connect(state, cx);
    } else if crate::sway::socket_path().is_ok() {
        log::info!("session: sway compositor detected");
        crate::sway::connect(state, cx);
    } else {
        debug!("no compositor session source found; session widgets stay empty");
    }
}

/// Spawn an adapter's event stream and apply what it reports to the
/// mirror. Both halves of the plumbing live here; only the stream
/// function is the adapter's own. `name` is what a broken stream gets
/// to be called in the log, and what the attempt thread is named.
pub(crate) fn mirror<Stream>(
    state: &Entity<SessionState>,
    name: &'static str,
    cx: &mut App,
    stream: Stream,
) where
    Stream: Fn(Sender<SessionEvent>) -> Result<()> + Send + Sync + 'static,
{
    let state = state.downgrade();
    let (event_tx, event_rx) = unbounded::<SessionEvent>();

    // One connection is one attempt, not the mirror's life: a
    // compositor restart or a dropped socket ends the attempt, and the
    // loop opens a fresh one. State survives the gap and heals on
    // reconnect, because every attempt re-seeds it (niri snapshots on
    // connect, sway fetches after subscribe).
    //
    // Each attempt runs on its own thread: the adapters read their
    // sockets with blocking Unix IO, and a dedicated thread keeps
    // that pinned work off the executor's workers for the attempt's
    // whole life.
    cx.background_spawn(async move {
        let stream = std::sync::Arc::new(stream);
        let mut delay = RECONNECT_AFTER;
        loop {
            let (done_tx, done_rx) = bounded::<Result<()>>(1);
            let event_tx = event_tx.clone();
            let started = Instant::now();
            let spawned = std::thread::Builder::new().name(name.to_string()).spawn({
                let stream = stream.clone();
                move || {
                    let _ = done_tx.send_blocking(stream(event_tx));
                }
            });
            match &spawned {
                Ok(_) => match done_rx.recv().await {
                    Ok(Ok(())) => {
                        warn!("{name} event stream ended without error; retrying in {delay:?}")
                    }
                    // a panic inside the attempt drops the sender, so
                    // a recv error reads like any other death
                    Ok(Err(err)) => {
                        error!("{name} event stream terminated: {err:#}; retrying in {delay:?}")
                    }
                    Err(_) => error!("{name} event stream thread died; retrying in {delay:?}"),
                },
                Err(err) => {
                    error!(
                        "{name} event stream thread could not spawn: {err:#}; retrying in {delay:?}"
                    )
                }
            }
            // the ladder is for a dead socket, not for a compositor
            // that restarts on a human timescale: a long-lived
            // attempt resets it to the bottom
            if spawned.is_ok() && started.elapsed() >= RECONNECT_RESET {
                delay = RECONNECT_AFTER;
            }
            smol::Timer::after(delay).await;
            delay = (delay * 2).min(RECONNECT_MAX);
        }
    })
    .detach();

    cx.spawn(async move |cx| {
        while let Ok(event) = event_rx.recv().await {
            if state
                .update(cx, |state, cx| {
                    // The hotplug event carries no mirror state (the
                    // truth is the displays); it is broadcast instead,
                    // and the surfaces' subscription reconciles.
                    let outputs_changed = matches!(event, SessionEvent::OutputsChanged);
                    state.apply(event);
                    if outputs_changed {
                        cx.emit(OutputsChanged);
                    }
                    cx.notify();
                })
                .is_err()
            {
                break;
            }
        }
    })
    .detach();
}

/// Route a command to whichever adapter's socket exists right now. The
/// probe happens at call time on purpose: the environment owns this
/// fact, and asking is cheaper than caching it wrong. niri first is a
/// target-platform preference, not semantics; the two sockets never
/// coexist in a real session.
fn with_adapter<T>(
    niri: impl FnOnce() -> Result<T>,
    sway: impl FnOnce() -> Result<T>,
) -> Result<T> {
    if crate::niri::socket_path().is_ok() {
        niri()
    } else {
        sway()
    }
}

/// Focus a workspace by its internal id: the bar's click action.
pub fn focus_workspace(id: u64) -> Result<()> {
    with_adapter(
        || crate::niri::focus_workspace(id),
        || crate::sway::focus_workspace(id),
    )
}

/// Focus a workspace by its 1-based number: the MSG CLI path, where the
/// human (or keybind) speaks in workspace numbers, not internal ids.
pub fn focus_workspace_index(index: u32) -> Result<()> {
    with_adapter(
        || crate::niri::focus_workspace_index(index),
        || crate::sway::focus_workspace_index(index),
    )
}

/// Focus one window: the dock's click action.
pub fn focus_window(id: u64) -> Result<()> {
    with_adapter(
        || crate::niri::focus_window(id),
        || crate::sway::focus_window(id),
    )
}

/// Put one window on a workspace, by the workspace's internal id,
/// leaving the focus where it is.
pub fn move_window_to_workspace(window: u64, workspace: u64) -> Result<()> {
    with_adapter(
        || crate::niri::move_window_to_workspace(window, workspace),
        || crate::sway::move_window_to_workspace(window, workspace),
    )
}

/// Whether workspaces can be named from the shell: on niri, which
/// keeps the name in its config. Sway names carry their number, which
/// the shell does not handle yet.
pub fn can_name_workspaces() -> bool {
    crate::niri::socket_path().is_ok()
}

/// Name a workspace, rename it, or take its name away (`name` None),
/// now and after the next login. `old` is the name it has. The name is
/// set first: the outer error is a name that was not set, the inner one
/// a name that was set but lasts only until you log out.
pub fn name_workspace(
    workspace: u64,
    old: Option<&str>,
    name: Option<&str>,
    output: Option<&str>,
) -> Result<Result<()>> {
    crate::niri::set_workspace_name(workspace, name)?;
    Ok(crate::displays::store_workspace_name(old, name, output))
}

/// Ask one window to close, as its own close button would.
pub fn close_window(id: u64) -> Result<()> {
    with_adapter(
        || crate::niri::close_window(id),
        || crate::sway::close_window(id),
    )
}

/// Power the monitors off: the idle watcher's ScreenOff clause. Each
/// adapter speaks its own blank (niri's action, sway's DPMS power
/// off); a compositor with neither socket fails here, and the
/// caller decides how loudly.
pub fn power_off_monitors() -> Result<()> {
    with_adapter(
        crate::niri::power_off_monitors,
        crate::sway::power_off_monitors,
    )
}

/// End the session. The caller has already asked.
pub fn log_out() -> Result<()> {
    with_adapter(crate::niri::log_out, crate::sway::log_out)
}

/// Which layout to switch to: the neutral spelling both adapters
/// translate. Next and Prev step the configured order; Index is the
/// position in it, counting from 0 (the CLI's numbers count from 1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LayoutTarget {
    Next,
    Prev,
    Index(u8),
}

/// The MSG CLI's layout argument: `next`, `previous` (or the older
/// `prev`), or a number counting from 1, like workspaces: `layout 2`
/// is the second configured layout. Before 1.0 it counted from 0
/// (#222).
pub fn parse_layout_target(argument: &str) -> Option<LayoutTarget> {
    match argument {
        "next" => Some(LayoutTarget::Next),
        "previous" | "prev" => Some(LayoutTarget::Prev),
        other => other
            .parse::<u8>()
            .ok()
            .and_then(|number| number.checked_sub(1))
            .map(LayoutTarget::Index),
    }
}

/// Switch the keyboard layout: the msg verb's road and the bar
/// widget's click cycle. Speaks to whichever compositor's socket
/// exists; a session with neither fails here, and the caller decides
/// how loudly.
pub fn switch_layout(target: LayoutTarget) -> Result<()> {
    with_adapter(
        || crate::niri::switch_layout(target),
        || crate::sway::switch_layout(target),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn workspace(id: u64, idx: u8, output: &str, active: bool, focused: bool) -> Workspace {
        Workspace {
            id,
            idx,
            name: None,
            output: Some(output.into()),
            is_active: active,
            is_focused: focused,
            is_urgent: false,
            active_window_id: None,
        }
    }

    fn window(id: u64, workspace_id: u64, focused: bool) -> SessionWindow {
        SessionWindow {
            id,
            title: Some(format!("win-{id}")),
            app_id: None,
            workspace_id: Some(workspace_id),
            is_focused: focused,
            is_urgent: false,
            focus_timestamp: None,
        }
    }

    fn cast(stream_id: u64, session_id: u64) -> Cast {
        Cast {
            stream_id,
            session_id,
            kind: CastKind::PipeWire,
            target: CastTarget::Output {
                name: "eDP-1".into(),
            },
            is_active: true,
        }
    }

    #[test]
    fn a_panel_with_the_keyboard_leaves_the_current_window() {
        let mut state = SessionState::default();
        let id = |state: &SessionState| state.current_window().map(|window| window.id);
        let both = |first| {
            vec![
                workspace(5, 1, "eDP-1", first, first),
                workspace(6, 2, "eDP-1", !first, !first),
            ]
        };
        state.apply(SessionEvent::Workspaces(both(true)));
        let windows = [
            window(1, 5, false),
            window(2, 5, false),
            window(3, 6, false),
        ];
        state.apply(SessionEvent::Windows(windows.map(|w| (w.id, w)).into()));
        // none has been used yet
        assert_eq!(id(&state), None);
        for focus in [3, 1, 2, 3, 1] {
            state.apply(SessionEvent::WindowFocusChanged(Some(focus)));
        }
        assert_eq!(id(&state), Some(1));
        // what niri sends when a panel opens
        state.apply(SessionEvent::WindowFocusChanged(None));
        assert_eq!(id(&state), Some(1));
        // another workspace has its own, and an empty one has none
        state.apply(SessionEvent::Workspaces(both(false)));
        assert_eq!(id(&state), Some(3));
        state.apply(SessionEvent::WindowClosed(3));
        assert_eq!(id(&state), None);
        // even if one elsewhere is said to be focused, as sway does
        state.apply(SessionEvent::WindowFocusChanged(Some(1)));
        assert_eq!(id(&state), None);
    }

    #[test]
    fn windows_rank_by_when_they_last_had_focus() {
        let timed = |id, secs| SessionWindow {
            focus_timestamp: Some(FocusTime { secs, nanos: 0 }),
            ..window(id, 1, false)
        };
        let mut state = SessionState::default();
        // niri's own order, except that the focused window is first
        let mut focused = timed(1, 10);
        focused.is_focused = true;
        let windows = [focused, timed(2, 30), timed(3, 20), window(4, 1, false)];
        state.apply(SessionEvent::Windows(windows.map(|w| (w.id, w)).into()));
        let order = |state: &SessionState| {
            let mut ids = vec![1, 2, 3, 4];
            ids.sort_by_key(|&id| std::cmp::Reverse(state.focus_rank(id)));
            ids
        };
        assert_eq!(order(&state), [1, 2, 3, 4]);
        assert_eq!(state.focus_rank(4), 0);

        state.apply(SessionEvent::WindowFocusChanged(Some(3)));
        assert_eq!(order(&state), [3, 1, 2, 4]);
        // a new title is not a new focus, and nothing focused is no change
        let mut again = window(3, 1, true);
        again.title = Some("new".into());
        let rank = state.focus_rank(3);
        state.apply(SessionEvent::WindowOpenedOrChanged(again));
        state.apply(SessionEvent::WindowFocusChanged(None));
        assert_eq!(state.focus_rank(3), rank);

        state.apply(SessionEvent::WindowClosed(3));
        assert_eq!(state.focus_rank(3), 0);
    }

    #[test]
    fn urgency_changes_on_its_own() {
        let mut state = SessionState::default();
        state.apply(SessionEvent::Windows([(1, window(1, 1, false))].into()));
        state.apply(SessionEvent::Workspaces(vec![workspace(
            5, 1, "eDP-1", true, true,
        )]));
        state.apply(SessionEvent::WindowUrgencyChanged {
            id: 1,
            urgent: true,
        });
        state.apply(SessionEvent::WorkspaceUrgencyChanged {
            id: 5,
            urgent: true,
        });
        assert!(state.windows()[0].is_urgent);
        assert!(state.workspaces_on("eDP-1")[0].is_urgent);
        // one that is already gone is ignored
        state.apply(SessionEvent::WindowUrgencyChanged {
            id: 9,
            urgent: true,
        });
        state.apply(SessionEvent::WindowUrgencyChanged {
            id: 1,
            urgent: false,
        });
        assert!(!state.windows()[0].is_urgent);
    }

    #[test]
    fn casts_replace_upsert_and_stop() {
        let mut state = SessionState::default();
        state.apply(SessionEvent::Casts(vec![cast(1, 10), cast(2, 10)]));
        assert_eq!(state.casts().len(), 2);
        state.apply(SessionEvent::CastStopped(1));
        assert_eq!(state.casts().len(), 1);
        // an upsert of the survivor's stream id refreshes it in place
        state.apply(SessionEvent::CastStartedOrChanged(cast(2, 10)));
        assert_eq!(state.casts().len(), 1);
        // the full replacement drops what it does not name
        state.apply(SessionEvent::Casts(vec![cast(3, 11)]));
        assert_eq!(state.casts().len(), 1);
        assert_eq!(state.casts()[0].session_id, 11);
    }

    #[test]
    fn keyboard_layouts_lie_down_on_apply() {
        let mut state = SessionState::default();
        assert!(state.keyboard_layouts().is_none());
        state.apply(SessionEvent::KeyboardLayouts(
            crate::session::KeyboardLayouts {
                names: vec!["English (US)".into(), "German".into()],
                current_idx: 1,
            },
        ));
        let layouts = state.keyboard_layouts().unwrap();
        assert_eq!(layouts.current_idx, 1);
        // a fresh report replaces the last one whole: the compositor
        // re-reads its config, the list follows
        state.apply(SessionEvent::KeyboardLayouts(
            crate::session::KeyboardLayouts {
                names: vec!["German".into()],
                current_idx: 0,
            },
        ));
        assert_eq!(state.keyboard_layouts().unwrap().names.len(), 1);
    }

    #[test]
    fn the_layout_argument_parses_three_ways() {
        assert_eq!(parse_layout_target("next"), Some(LayoutTarget::Next));
        assert_eq!(parse_layout_target("previous"), Some(LayoutTarget::Prev));
        assert_eq!(parse_layout_target("prev"), Some(LayoutTarget::Prev));
        // counting from 1: the second layout is index 1, and there
        // is no layout 0
        assert_eq!(parse_layout_target("2"), Some(LayoutTarget::Index(1)));
        assert_eq!(parse_layout_target("1"), Some(LayoutTarget::Index(0)));
        assert_eq!(parse_layout_target("0"), None);
        // a garbage argument is not a target, and neither is a
        // negative: the indices are unsigned
        assert_eq!(parse_layout_target("sideways"), None);
        assert_eq!(parse_layout_target("-1"), None);
        assert_eq!(parse_layout_target(""), None);
    }

    #[test]
    fn workspace_activation_updates_state() {
        let mut state = SessionState::default();
        state.apply(SessionEvent::Workspaces(vec![
            workspace(1, 1, "eDP-1", true, true),
            workspace(2, 2, "eDP-1", false, false),
        ]));
        state.apply(SessionEvent::WorkspaceActivated {
            id: 2,
            focused: true,
        });
        assert!(
            state
                .workspaces
                .iter()
                .find(|w| w.id == 2)
                .unwrap()
                .is_focused
        );
        assert!(
            !state
                .workspaces
                .iter()
                .find(|w| w.id == 1)
                .unwrap()
                .is_active
        );
        assert_eq!(state.focused_output(), Some("eDP-1"));
    }

    #[test]
    fn activation_on_another_output_keeps_focus_where_it_was() {
        let mut state = SessionState::default();
        state.apply(SessionEvent::Workspaces(vec![
            workspace(1, 1, "eDP-1", true, true),
            workspace(2, 1, "DP-1", true, true),
        ]));
        // DP-1 activates a workspace without taking keyboard focus
        state.apply(SessionEvent::WorkspaceActivated {
            id: 2,
            focused: false,
        });
        assert!(
            state
                .workspaces
                .iter()
                .find(|w| w.id == 1)
                .unwrap()
                .is_focused
        );
        assert!(
            state
                .workspaces
                .iter()
                .find(|w| w.id == 2)
                .unwrap()
                .is_active
        );
        assert_eq!(state.focused_output(), Some("eDP-1"));
    }

    #[test]
    fn focused_activation_moves_the_single_focus_across_outputs() {
        let mut state = SessionState::default();
        state.apply(SessionEvent::Workspaces(vec![
            workspace(1, 1, "eDP-1", true, true),
            workspace(2, 2, "eDP-1", false, false),
            workspace(3, 1, "DP-1", true, false),
        ]));
        state.apply(SessionEvent::WorkspaceActivated {
            id: 2,
            focused: true,
        });
        assert!(
            !state
                .workspaces
                .iter()
                .find(|w| w.id == 1)
                .unwrap()
                .is_focused
        );
        assert!(
            !state
                .workspaces
                .iter()
                .find(|w| w.id == 1)
                .unwrap()
                .is_active
        );
        assert!(
            state
                .workspaces
                .iter()
                .find(|w| w.id == 2)
                .unwrap()
                .is_focused
        );
        // the other output keeps its active workspace, unfocused
        let other = state.workspaces.iter().find(|w| w.id == 3).unwrap();
        assert!(other.is_active && !other.is_focused);
        assert_eq!(state.focused_output(), Some("eDP-1"));

        // focus moving to the other output leaves eDP-1's workspace
        // active but no longer focused: one focused workspace in all
        state.apply(SessionEvent::WorkspaceActivated {
            id: 3,
            focused: true,
        });
        let laptop = state.workspaces.iter().find(|w| w.id == 2).unwrap();
        assert!(laptop.is_active && !laptop.is_focused);
        assert_eq!(state.workspaces.iter().filter(|w| w.is_focused).count(), 1);
        assert_eq!(state.focused_output(), Some("DP-1"));
    }

    #[test]
    fn activation_of_unknown_workspace_is_a_no_op() {
        let mut state = SessionState::default();
        state.apply(SessionEvent::Workspaces(vec![workspace(
            1, 1, "eDP-1", true, true,
        )]));
        state.apply(SessionEvent::WorkspaceActivated {
            id: 99,
            focused: true,
        });
        assert!(
            state
                .workspaces
                .iter()
                .find(|w| w.id == 1)
                .unwrap()
                .is_focused
        );
        assert!(
            state
                .workspaces
                .iter()
                .find(|w| w.id == 1)
                .unwrap()
                .is_active
        );
    }

    #[test]
    fn workspaces_on_filters_and_sorts_by_index() {
        let mut state = SessionState::default();
        state.apply(SessionEvent::Workspaces(vec![
            workspace(3, 3, "eDP-1", false, false),
            workspace(1, 1, "eDP-1", true, true),
            workspace(2, 1, "DP-1", true, false),
        ]));
        let on_edp: Vec<u64> = state.workspaces_on("eDP-1").iter().map(|w| w.id).collect();
        assert_eq!(on_edp, vec![1, 3]);
        assert!(state.workspaces_on("HDMI-0").is_empty());
    }

    #[test]
    fn windows_snapshot_replaces_and_refocuses() {
        let mut state = SessionState::default();
        state.apply(SessionEvent::Windows(HashMap::from([
            (1, window(1, 1, false)),
            (2, window(2, 1, true)),
        ])));
        assert_eq!(state.focused_window().unwrap().id, 2);

        // a full snapshot replaces the map and re-derives focus
        state.apply(SessionEvent::Windows(HashMap::from([(
            1,
            window(1, 1, true),
        )])));
        assert_eq!(state.focused_window().unwrap().id, 1);
        assert!(!state.windows.contains_key(&2));
    }

    #[test]
    fn window_open_and_focus_changes_track_focus() {
        let mut state = SessionState::default();
        state.apply(SessionEvent::WindowOpenedOrChanged(window(1, 1, true)));
        assert_eq!(state.focused_window().unwrap().id, 1);
        // an unfocused open must not steal focus
        state.apply(SessionEvent::WindowOpenedOrChanged(window(2, 1, false)));
        assert_eq!(state.focused_window().unwrap().id, 1);

        state.apply(SessionEvent::WindowFocusChanged(Some(2)));
        assert_eq!(state.focused_window().unwrap().id, 2);
        state.apply(SessionEvent::WindowFocusChanged(None));
        assert!(state.focused_window().is_none());
    }

    #[test]
    fn closing_the_focused_window_clears_focus() {
        let mut state = SessionState::default();
        state.apply(SessionEvent::Windows(HashMap::from([
            (1, window(1, 1, false)),
            (2, window(2, 1, true)),
        ])));
        state.apply(SessionEvent::WindowClosed(1)); // unrelated close keeps focus
        assert_eq!(state.focused_window().unwrap().id, 2);
        state.apply(SessionEvent::WindowClosed(2));
        assert!(state.focused_window().is_none());
        assert!(!state.windows.contains_key(&2));
    }
}
