//! The sway adapter: translates sway's i3-style IPC socket into the
//! neutral session events and commands (`session.rs`). Nothing above
//! this module may mention sway.
//!
//! The wire protocol is the i3 framing: a 14-byte header (magic, u32
//! LE payload length, u32 LE message type; events have the high bit
//! set) followed by JSON. sway sends no state on subscribe, so the
//! adapter fetches an initial snapshot and then keeps the mirror
//! current from events; workspace changes refetch their snapshot
//! because sway's flags (visible, focused) are authoritative and the
//! events alone cannot clear a workspace the mirror already holds.

use std::{
    collections::VecDeque,
    io::{BufReader, Read, Write},
    os::unix::net::UnixStream,
    path::PathBuf,
};

use anyhow::{Context as _, Result, bail};
use gpui::{App, Entity};
use serde::Deserialize;
use serde_json::Value;
use smol::channel::Sender;

use crate::session::{KeyboardLayouts, SessionEvent, SessionState, SessionWindow, Workspace};

const MAGIC: &[u8; 6] = b"i3-ipc";
/// A ceiling on the payload a length prefix may claim, so a corrupted
/// or hostile header cannot demand a 4 GiB allocation before a single
/// byte of it is read. Real sway payloads never approach this.
const MAX_IPC_PAYLOAD: u32 = 2 * 1024 * 1024;
const RUN_COMMAND: u32 = 0;
const GET_WORKSPACES: u32 = 1;
const SUBSCRIBE: u32 = 2;
const GET_TREE: u32 = 4;
/// i3's input list: the keyboards and their xkb layouts.
const GET_INPUTS: u32 = 100;
const EVENT_WORKSPACE: u32 = 0x8000_0000;
const EVENT_OUTPUT: u32 = 0x8000_0001;
const EVENT_WINDOW: u32 = 0x8000_0003;
const EVENT_INPUT: u32 = 0x8000_0015;

pub fn connect(state: &Entity<SessionState>, cx: &mut App) {
    crate::session::mirror(state, "sway", cx, run_event_stream);
}

pub(crate) fn socket_path() -> Result<PathBuf> {
    if let Ok(path) = std::env::var("SWAYSOCK") {
        return Ok(PathBuf::from(path));
    }
    let runtime_dir = std::env::var("XDG_RUNTIME_DIR").context("XDG_RUNTIME_DIR is not set")?;
    std::fs::read_dir(&runtime_dir)?
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .find(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("sway-ipc.") && name.ends_with(".sock"))
        })
        .context("no sway IPC socket found in XDG_RUNTIME_DIR")
}

/// One open sway IPC connection: writes go to the raw stream, reads
/// come through a persistent buffered reader (a per-read BufReader
/// would drop whatever it prefetched past the message it answered).
struct Ipc {
    writer: UnixStream,
    reader: BufReader<UnixStream>,
    /// Events read while a reply was expected, dispatched later.
    stashed: VecDeque<(u32, Value)>,
}

impl Ipc {
    fn connect() -> Result<Self> {
        let path = socket_path()?;
        let stream = UnixStream::connect(&path).context("failed to connect to sway IPC socket")?;
        let writer = stream.try_clone().context("failed to clone sway socket")?;
        Ok(Self {
            writer,
            reader: BufReader::new(stream),
            stashed: VecDeque::new(),
        })
    }

    fn write_message(&mut self, kind: u32, payload: &[u8]) -> Result<()> {
        let mut message = Vec::with_capacity(14 + payload.len());
        message.extend_from_slice(MAGIC);
        message.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        message.extend_from_slice(&kind.to_le_bytes());
        message.extend_from_slice(payload);
        self.writer.write_all(&message)?;
        self.writer.flush()?;
        Ok(())
    }

    fn read_message(&mut self) -> Result<(u32, Value)> {
        let mut header = [0u8; 14];
        self.reader.read_exact(&mut header)?;
        if &header[..6] != MAGIC {
            bail!("bad sway IPC magic");
        }
        let length = u32::from_le_bytes(header[6..10].try_into()?);
        let kind = u32::from_le_bytes(header[10..14].try_into()?);
        // the peer is sway itself, so this is insurance and not a
        // boundary: still refuse to allocate what a header alone
        // claims, the way every length-prefix reader should
        anyhow::ensure!(
            length <= MAX_IPC_PAYLOAD,
            "sway advertises a {length}-byte payload; refusing the allocation"
        );
        let mut payload = vec![0u8; length as usize];
        self.reader.read_exact(&mut payload)?;
        let value = serde_json::from_slice(&payload).context("bad sway IPC payload")?;
        Ok((kind, value))
    }

    /// Send a request and wait out its reply. Events that arrive in
    /// the meantime are stashed and come back from `next_event`.
    fn request(&mut self, kind: u32, payload: &[u8]) -> Result<Value> {
        self.write_message(kind, payload)?;
        loop {
            let (message_kind, value) = self.read_message()?;
            if message_kind & 0x8000_0000 != 0 {
                self.stashed.push_back((message_kind, value));
                continue;
            }
            return Ok(value);
        }
    }

    /// The next event to dispatch, popping stashed ones first.
    fn next_event(&mut self) -> Result<(u32, Value)> {
        // FIFO: events read while a reply was pending are dispatched
        // in arrival order, the order sway emitted them (a LIFO pop
        // dispatched newest-first and could apply a close before the
        // open it followed)
        if let Some(stashed) = self.stashed.pop_front() {
            return Ok(stashed);
        }
        loop {
            let (kind, value) = self.read_message()?;
            if kind & 0x8000_0000 != 0 {
                return Ok((kind, value));
            }
        }
    }
}

fn run_command(ipc: &mut Ipc, command: &str) -> Result<()> {
    let reply = ipc.request(RUN_COMMAND, command.as_bytes())?;
    check_command(&reply, command)
}

fn check_command(reply: &Value, command: &str) -> Result<()> {
    let replies = reply
        .as_array()
        .context("sway run command reply was not a list")?;
    if replies
        .iter()
        .all(|entry| entry["success"].as_bool().unwrap_or(false))
    {
        Ok(())
    } else {
        bail!("sway rejected {command:?}: {replies:?}")
    }
}

fn fetch_workspaces(ipc: &mut Ipc) -> Result<Vec<Workspace>> {
    let reply = ipc.request(GET_WORKSPACES, b"")?;
    let workspaces: Vec<SwayWorkspace> =
        serde_json::from_value(reply).context("bad sway workspace list")?;
    Ok(workspaces.iter().map(workspace_to_session).collect())
}

/// All windows in the tree, walking outputs, workspaces, and the
/// floating layer for leaf containers.
fn fetch_windows(ipc: &mut Ipc) -> Result<std::collections::HashMap<u64, SessionWindow>> {
    let reply = ipc.request(GET_TREE, b"")?;
    let tree: SwayContainer = serde_json::from_value(reply).context("bad sway tree")?;
    Ok(tree
        .windows()
        .into_iter()
        .map(|window| (window.id, window))
        .collect())
}

/// The keyboard layouts sway knows: the first keyboard input's
/// configured layout names and the live index. No keyboard in the
/// reply (a headless seat) is None, and the mirror keeps what it had.
fn fetch_layouts(ipc: &mut Ipc) -> Result<Option<KeyboardLayouts>> {
    let reply = ipc.request(GET_INPUTS, b"")?;
    Ok(inputs_to_layouts(&reply))
}

/// Pure core of [`fetch_layouts`]: the first keyboard's xkb layouts
/// out of a GET_INPUTS reply.
fn inputs_to_layouts(reply: &Value) -> Option<KeyboardLayouts> {
    let inputs = reply.as_array()?;
    let keyboard = inputs
        .iter()
        .find(|input| input["type"].as_str() == Some("keyboard"))?;
    Some(KeyboardLayouts {
        names: serde_json::from_value(keyboard["xkb_layout_names"].clone()).ok()?,
        current_idx: keyboard["xkb_active_layout_index"].as_u64()? as usize,
    })
}

fn run_event_stream(event_tx: Sender<SessionEvent>) -> Result<()> {
    let mut ipc = Ipc::connect()?;
    let subscribed = ipc.request(SUBSCRIBE, br#"["workspace","window","input","output"]"#)?;
    if !subscribed["success"].as_bool().unwrap_or(false) {
        bail!("sway rejected the event subscription");
    }

    // sway sends no state on subscribe: seed the mirror with a full
    // snapshot so a shell starting mid-session sees the session
    event_tx.send_blocking(SessionEvent::Workspaces(fetch_workspaces(&mut ipc)?))?;
    event_tx.send_blocking(SessionEvent::Windows(fetch_windows(&mut ipc)?))?;
    // the layouts ride the same seed; no keyboard (a headless seat)
    // leaves the field None, and the layout widget stays hidden
    if let Some(layouts) = fetch_layouts(&mut ipc)? {
        event_tx.send_blocking(SessionEvent::KeyboardLayouts(layouts))?;
    }

    loop {
        let (kind, value) = ipc.next_event()?;
        match kind {
            EVENT_WORKSPACE => {
                // the workspace object's flags are the truth: refetch
                // rather than patch, so visible and focused stay exact
                let workspaces = fetch_workspaces(&mut ipc)?;
                event_tx.send_blocking(SessionEvent::Workspaces(workspaces))?;
            }
            EVENT_OUTPUT => {
                // sway's native output event (add, remove, enable,
                // disable): the hint niri's adapter must derive from
                // workspace churn (ADR-0018). The workspaces refetch
                // rides the workspace event's own discipline, because
                // an output change reassigns them.
                let workspaces = fetch_workspaces(&mut ipc)?;
                event_tx.send_blocking(SessionEvent::Workspaces(workspaces))?;
                event_tx.send_blocking(SessionEvent::OutputsChanged)?;
            }
            EVENT_WINDOW => {
                if let Some(event) = window_event(&value) {
                    event_tx.send_blocking(event)?;
                }
                // only the tree says which workspace a window is on, and
                // a move can carry a whole container of them
                if matches!(value["change"].as_str(), Some("new" | "move")) {
                    for window in fetch_windows(&mut ipc)?.into_values() {
                        event_tx.send_blocking(SessionEvent::WindowOpenedOrChanged(window))?;
                    }
                }
            }
            EVENT_INPUT => {
                // only the xkb_layout change says anything the widgets
                // read, and the event's input object is not the whole
                // truth: refetch, the workspace events' own discipline
                if value["change"].as_str() == Some("xkb_layout")
                    && let Some(layouts) = fetch_layouts(&mut ipc)?
                {
                    event_tx.send_blocking(SessionEvent::KeyboardLayouts(layouts))?;
                }
            }
            _ => {}
        }
    }
}

#[derive(Deserialize)]
struct SwayWorkspace {
    id: u64,
    #[serde(default)]
    num: i32,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    output: Option<String>,
    #[serde(default)]
    visible: bool,
    #[serde(default)]
    focused: bool,
    #[serde(default)]
    urgent: bool,
}

fn workspace_to_session(workspace: &SwayWorkspace) -> Workspace {
    Workspace {
        id: workspace.id,
        // sway marks unnumbered workspaces with num = -1; the neutral
        // index is 1-based, and such a workspace carries its own name
        idx: workspace.num.clamp(0, u8::MAX as i32) as u8,
        name: workspace.name.clone(),
        output: workspace.output.clone(),
        is_active: workspace.visible,
        is_focused: workspace.focused,
        is_urgent: workspace.urgent,
        active_window_id: None,
    }
}

#[derive(Deserialize)]
struct WindowProperties {
    #[serde(default)]
    class: Option<String>,
}

#[derive(Deserialize)]
struct SwayContainer {
    id: u64,
    #[serde(default, rename = "type")]
    kind: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    app_id: Option<String>,
    #[serde(default)]
    window_properties: Option<WindowProperties>,
    #[serde(default)]
    focused: bool,
    #[serde(default)]
    urgent: bool,
    #[serde(default)]
    nodes: Vec<SwayContainer>,
    #[serde(default)]
    floating_nodes: Vec<SwayContainer>,
}

impl SwayContainer {
    /// A leaf window: something with an app id (native Wayland) or
    /// window properties (XWayland). Containers, layouts, and the
    /// internal nodes have neither.
    fn is_window(&self) -> bool {
        self.app_id.is_some() || self.window_properties.is_some()
    }

    fn to_session(&self) -> SessionWindow {
        SessionWindow {
            id: self.id,
            title: self.name.clone(),
            // sway leaves app_id empty on XWayland windows; the WM
            // class is what the dock groups by, niri-style
            app_id: self.app_id.clone().or_else(|| {
                self.window_properties
                    .as_ref()
                    .and_then(|p| p.class.clone())
            }),
            workspace_id: None,
            is_focused: self.focused,
            is_urgent: self.urgent,
            // sway keeps none: the mirror's own order is the record
            focus_timestamp: None,
        }
    }

    fn windows(&self) -> Vec<SessionWindow> {
        let mut windows: Vec<SessionWindow> = Vec::new();
        let mut stack: Vec<(&SwayContainer, Option<u64>)> = vec![(self, None)];
        while let Some((node, workspace)) = stack.pop() {
            let workspace = if node.kind == "workspace" {
                Some(node.id)
            } else {
                workspace
            };
            if node.is_window() {
                windows.push(SessionWindow {
                    workspace_id: workspace,
                    ..node.to_session()
                });
            }
            stack.extend(
                node.nodes
                    .iter()
                    .chain(&node.floating_nodes)
                    .map(|node| (node, workspace)),
            );
        }
        windows
    }
}

/// A window event's container maps straight onto the neutral events:
/// new, title, and urgent carry the full window, close and focus only
/// need the id. A move only changes the workspace, which the event
/// loop reads from the tree. The rest (fullscreen, floating) changes
/// nothing the widgets read.
fn window_event(value: &Value) -> Option<SessionEvent> {
    let change = value["change"].as_str()?;
    let container: SwayContainer = serde_json::from_value(value["container"].clone()).ok()?;
    match change {
        "new" | "title" | "urgent" => {
            Some(SessionEvent::WindowOpenedOrChanged(container.to_session()))
        }
        "close" => Some(SessionEvent::WindowClosed(container.id)),
        "focus" => Some(SessionEvent::WindowFocusChanged(Some(container.id))),
        _ => None,
    }
}

/// How sway's commands name a workspace, from the neutral state's id:
/// sway addresses workspaces by number or name, so resolve the id
/// first.
fn workspace_token(ipc: &mut Ipc, id: u64) -> Result<String> {
    let reply = ipc.request(GET_WORKSPACES, b"")?;
    let workspaces: Vec<SwayWorkspace> =
        serde_json::from_value(reply).context("bad sway workspace list")?;
    let workspace = workspaces
        .iter()
        .find(|workspace| workspace.id == id)
        .context("no such sway workspace")?;
    if workspace.num >= 0 {
        Ok(format!("number {}", workspace.num))
    } else {
        let name = workspace
            .name
            .as_deref()
            .context("sway workspace has neither number nor name")?;
        // escape the name for sway's command language: a quote in a
        // workspace name would otherwise break out of the quoted token
        let quoted = name.replace('\\', "\\\\").replace('"', "\\\"");
        Ok(format!("\"{quoted}\""))
    }
}

/// Focus a workspace by the neutral state's id.
pub fn focus_workspace(id: u64) -> Result<()> {
    let mut ipc = Ipc::connect()?;
    let token = workspace_token(&mut ipc, id)?;
    run_command(&mut ipc, &format!("workspace {token}"))
}

/// Put one window on a workspace. Sway leaves the focus where it is.
pub fn move_window_to_workspace(window: u64, workspace: u64) -> Result<()> {
    let mut ipc = Ipc::connect()?;
    let token = workspace_token(&mut ipc, workspace)?;
    run_command(
        &mut ipc,
        &format!("[con_id={window}] move container to workspace {token}"),
    )
}

/// Focus a workspace by its 1-based number: the MSG CLI path.
pub fn focus_workspace_index(index: u32) -> Result<()> {
    let mut ipc = Ipc::connect()?;
    run_command(&mut ipc, &format!("workspace number {index}"))
}

/// Focus one window: the dock's click action.
pub fn focus_window(id: u64) -> Result<()> {
    let mut ipc = Ipc::connect()?;
    run_command(&mut ipc, &format!("[con_id={id}] focus"))
}

/// Close one window: the dock menu's action.
pub fn close_window(id: u64) -> Result<()> {
    let mut ipc = Ipc::connect()?;
    run_command(&mut ipc, &format!("[con_id={id}] kill"))
}

/// Power the monitors off: the idle watcher's ScreenOff clause, the
/// DPMS equivalent niri's power-off action answers to. Sway wakes
/// its outputs at the next input, the same way niri does.
pub fn power_off_monitors() -> Result<()> {
    let mut ipc = Ipc::connect()?;
    run_command(&mut ipc, "output * power off")
}

/// End the session.
pub fn log_out() -> Result<()> {
    let mut ipc = Ipc::connect()?;
    ipc.write_message(RUN_COMMAND, b"exit")?;
    exit_reply(ipc.read_message())
}

/// Sway can close the connection before it answers, so once the command
/// is sent, that is success.
fn exit_reply(reply: Result<(u32, Value)>) -> Result<()> {
    match reply {
        Ok((_, reply)) => check_command(&reply, "exit"),
        Err(err) if kuma_platform::niri::closed(&err) => Ok(()),
        Err(err) => Err(err),
    }
}

/// Switch the keyboard layout: sway's own next/prev/index spelling.
pub fn switch_layout(target: crate::session::LayoutTarget) -> Result<()> {
    let mut ipc = Ipc::connect()?;
    let argument = match target {
        crate::session::LayoutTarget::Next => "next".to_string(),
        crate::session::LayoutTarget::Prev => "prev".to_string(),
        crate::session::LayoutTarget::Index(index) => index.to_string(),
    };
    run_command(
        &mut ipc,
        &format!("input type:keyboard xkb_switch_layout {argument}"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn exiting_may_close_the_connection_but_not_refuse() {
        exit_reply(Ok((RUN_COMMAND, json!([{"success": true}])))).expect("answered, then exited");
        assert!(exit_reply(Ok((RUN_COMMAND, json!([{"success": false}])))).is_err());
        assert!(exit_reply(Err(anyhow::anyhow!("bad sway IPC magic"))).is_err());

        let (writer, theirs) = UnixStream::pair().unwrap();
        let reader = BufReader::new(writer.try_clone().unwrap());
        let mut ipc = Ipc {
            writer,
            reader,
            stashed: VecDeque::new(),
        };
        ipc.write_message(RUN_COMMAND, b"exit").unwrap();
        drop(theirs);
        exit_reply(ipc.read_message()).expect("closed before it answered");
    }

    #[test]
    fn workspace_maps_visible_and_focused() {
        let workspace: SwayWorkspace = serde_json::from_value(json!({
            "id": 7, "num": 3, "name": "3", "output": "HEADLESS-1",
            "visible": true, "focused": true, "urgent": false
        }))
        .unwrap();
        let workspace = workspace_to_session(&workspace);
        assert_eq!(workspace.idx, 3);
        assert_eq!(workspace.output.as_deref(), Some("HEADLESS-1"));
        assert!(workspace.is_active);
        assert!(workspace.is_focused);
    }

    #[test]
    fn window_event_maps_open_close_and_focus() {
        let container = json!({
            "id": 12, "name": "btop", "app_id": "foot", "focused": true,
            "urgent": false, "type": "con"
        });
        let Some(SessionEvent::WindowOpenedOrChanged(window)) =
            window_event(&json!({"change": "new", "container": container}))
        else {
            panic!("expected an open");
        };
        assert_eq!(window.id, 12);
        assert_eq!(window.title.as_deref(), Some("btop"));
        assert_eq!(window.app_id.as_deref(), Some("foot"));
        assert!(window.is_focused);

        let event = window_event(&json!({"change": "focus", "container": container})).unwrap();
        assert!(matches!(event, SessionEvent::WindowFocusChanged(Some(12))));

        let event = window_event(&json!({"change": "close", "container": container})).unwrap();
        assert!(matches!(event, SessionEvent::WindowClosed(12)));

        // the event does not say where the window moved
        assert!(window_event(&json!({"change": "move", "container": container})).is_none());
    }

    #[test]
    fn xwayland_windows_fall_back_to_the_wm_class() {
        let container: SwayContainer = serde_json::from_value(json!({
            "id": 3, "name": "Chromium", "app_id": null,
            "window_properties": {"class": "chromium"},
            "focused": false, "urgent": false, "type": "con"
        }))
        .unwrap();
        let window = container.to_session();
        assert_eq!(window.app_id.as_deref(), Some("chromium"));
    }

    #[test]
    fn tree_walk_collects_leaf_windows_only() {
        let tree: SwayContainer = serde_json::from_value(json!({
            "id": 1, "name": "root", "type": "root",
            "nodes": [{
                "id": 2, "name": "HEADLESS-1", "type": "output",
                "nodes": [{
                    "id": 3, "name": "1", "type": "workspace",
                    "nodes": [
                        {"id": 4, "name": "term", "app_id": "foot", "type": "con",
                         "focused": true, "urgent": false},
                        // a split container holding two more windows
                        {"id": 5, "type": "con", "nodes": [
                            {"id": 6, "name": "editor", "app_id": "foot", "type": "con"},
                            {"id": 7, "name": "web", "app_id": "foot", "type": "con"}
                        ]}
                    ],
                    "floating_nodes": [
                        {"id": 8, "name": "calc", "app_id": "foot", "type": "floating_con"}
                    ]
                }]
            }]
        }))
        .unwrap();
        let windows = tree.windows();
        let mut ids: Vec<u64> = windows.iter().map(|w| w.id).collect();
        ids.sort_unstable();
        // the root, output, workspace, and split container are not windows
        assert_eq!(ids, vec![4, 6, 7, 8]);
        assert!(windows.iter().find(|w| w.id == 4).unwrap().is_focused);
        assert!(windows.iter().all(|window| window.workspace_id == Some(3)));
    }

    #[test]
    fn inputs_reply_names_the_first_keyboard() {
        // the real GET_INPUTS shape: pointers, keyboards, and the
        // touchpads in between; the first keyboard's xkb fields speak
        let reply = json!([
            {"identifier": "1:1:AT_Translated_Set_2_keyboard", "type": "keyboard",
             "xkb_active_layout_index": 1,
             "xkb_active_layout_name": "German",
             "xkb_layout_names": ["English (US)", "German"]},
            {"identifier": "2:2:PIXART_USB_OPTICAL_MOUSE", "type": "pointer"}
        ]);
        let layouts = inputs_to_layouts(&reply).unwrap();
        assert_eq!(layouts.names, vec!["English (US)", "German"]);
        assert_eq!(layouts.current_idx, 1);

        // a pointer before the keyboard does not win: find skips it
        let reply = json!([
            {"identifier": "2:2:PIXART", "type": "pointer"},
            {"identifier": "1:1:AT", "type": "keyboard",
             "xkb_active_layout_index": 0, "xkb_layout_names": ["English (US)"]}
        ]);
        assert_eq!(inputs_to_layouts(&reply).unwrap().names.len(), 1);

        // no keyboard (the displayless smoke's bare seat) is None
        assert!(inputs_to_layouts(&json!([])).is_none());
    }
}
