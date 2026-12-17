//! Connecting to servers: the connect dialog, server addresses, and
//! the gio mount process with its password and host key prompts.

use super::*;

/// Connect-to-server state: the protocol picked and its fields
/// before the mount starts, then whatever the gio pump is asking for.
pub(super) struct ConnectDialog {
    pub(super) proto: ConnectProto,
    /// the per-protocol fields, indexed by FIELD_*; which rows show
    /// depends on the protocol
    pub(super) fields: [input::Field; 5],
    /// which field the caret sits in (an index into fields)
    pub(super) focus: usize,
    /// the composed URI, set when the pump starts; the locked server
    /// line during the prompt phase
    pub(super) uri: String,
    /// credential buffer for the current prompt
    pub(super) input: input::Field,
    /// the prompt gio printed ("User", "Password", "Domain [X]")
    pub(super) prompt: Option<String>,
    /// password-style prompts render the buffer as bullets
    pub(super) mask: bool,
    pub(super) status: String,
    /// gio's non-prompt output (identity text, [1]/[2] choices,
    /// errors), newest last
    pub(super) notes: Vec<String>,
    /// when the current gio run started, for the elapsed counter
    pub(super) since: Option<std::time::Instant>,
    pub(super) session: Option<ConnectSession>,
    /// the form's password already answered one prompt this run, so
    /// the next password prompt (it was wrong) surfaces for typing
    pub(super) password_tried: bool,
}

/// The field rows the dialog shows, in tab order. SMB mounts a share
/// (no port); sftp and ftp take an optional port and no share; every
/// protocol takes an optional password that pre-answers gio's first
/// password prompt.
pub(super) const FIELD_HOST: usize = 0;

pub(super) const FIELD_USER: usize = 1;

pub(super) const FIELD_PORT: usize = 2;

pub(super) const FIELD_SHARE: usize = 3;

pub(super) const FIELD_PASSWORD: usize = 4;

impl ConnectDialog {
    /// The visible field indexes, in tab order.
    pub(super) fn layout(&self) -> [usize; 4] {
        match self.proto {
            ConnectProto::Smb => [FIELD_HOST, FIELD_USER, FIELD_SHARE, FIELD_PASSWORD],
            ConnectProto::Sftp | ConnectProto::Ftp => {
                [FIELD_HOST, FIELD_USER, FIELD_PORT, FIELD_PASSWORD]
            }
        }
    }

    pub(super) fn focused_mut(&mut self) -> &mut input::Field {
        &mut self.fields[self.focus]
    }

    /// Move the caret one visible field back or forward (wrapping).
    pub(super) fn cycle(&mut self, back: bool) {
        let layout = self.layout();
        let pos = layout.iter().position(|&ix| ix == self.focus).unwrap_or(0);
        self.fields[self.focus].collapse();
        self.focus = layout[if back { (pos + 3) % 4 } else { (pos + 1) % 4 }];
    }

    pub(super) fn last_visible(&self) -> usize {
        self.layout()[3]
    }
}

/// The protocols the dialog speaks. Blossom rides here later, as its
/// own picker entry with its own fields (issue #25 phase 5).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ConnectProto {
    Sftp,
    Ftp,
    Smb,
}

impl ConnectProto {
    const ALL: [ConnectProto; 3] = [ConnectProto::Sftp, ConnectProto::Ftp, ConnectProto::Smb];

    pub(super) fn scheme(&self) -> &'static str {
        match self {
            Self::Sftp => "sftp",
            Self::Ftp => "ftp",
            Self::Smb => "smb",
        }
    }

    pub(super) fn label(&self) -> &'static str {
        match self {
            Self::Sftp => "SFTP",
            Self::Ftp => "FTP",
            Self::Smb => "SMB",
        }
    }
}

/// The URI the dialog's fields compose to: scheme from the protocol,
/// user@ when given, :port for sftp/ftp (digits only), /share for smb.
pub(super) fn compose_server_uri(
    proto: ConnectProto,
    host: &str,
    user: &str,
    port: &str,
    share: &str,
) -> String {
    let mut uri = format!("{}://", proto.scheme());
    let user = user.trim();
    if !user.is_empty() {
        uri.push_str(&encode_part(user, false));
        uri.push('@');
    }
    // a host keeps its colons: an IPv6 address in brackets has them
    uri.push_str(&encode_part(host.trim(), true));
    let port = port.trim();
    if proto != ConnectProto::Smb && !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) {
        uri.push(':');
        uri.push_str(port);
    }
    if proto == ConnectProto::Smb {
        let share = share.trim().trim_start_matches('/');
        if !share.is_empty() {
            uri.push('/');
            // a share path keeps its slashes (share/folder)
            let parts: Vec<String> = share
                .split('/')
                .map(|part| encode_part(part, true))
                .collect();
            uri.push_str(&parts.join("/"));
        }
    }
    uri
}

/// Which new gvfs folder is this connection's: the one naming its
/// host (`sftp:host=nas,user=me`, `smb-share:server=nas,share=x`), so a
/// mount another app made meanwhile isn't opened instead. A lone new
/// folder is taken when gvfs spelled the host its own way.
fn new_mount<'a>(new: &[&'a String], host: &str) -> Option<&'a String> {
    let host = host.to_lowercase();
    let names_host = |name: &&&String| {
        let name = name.to_lowercase();
        name.split([':', ',']).any(|field| {
            field
                .strip_prefix("host=")
                .or_else(|| field.strip_prefix("server="))
                == Some(host.as_str())
        })
    };
    match new.iter().find(names_host) {
        Some(found) => Some(found),
        None if new.len() == 1 => Some(new[0]),
        None => None,
    }
}

/// Percent-encode the characters that would change a URI's shape in
/// one part of it: an `@` in a user name (Microsoft accounts) would
/// otherwise end the user info early.
fn encode_part(text: &str, keep_colon: bool) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            ':' if keep_colon => out.push(ch),
            '@' | ':' | '/' | '?' | '#' | '%' | ' ' => out.push_str(&format!("%{:02X}", ch as u8)),
            _ => out.push(ch),
        }
    }
    out
}

/// Split a pasted (or reconnected) server URI into protocol and
/// fields. A pasted password is dropped: gio re-asks through the
/// pump. None when the scheme is not one the dialog speaks.
pub(super) fn parse_server_uri(
    uri: &str,
) -> Option<(ConnectProto, String, String, String, String)> {
    let (scheme, rest) = uri.split_once("://")?;
    let proto = match scheme.to_lowercase().as_str() {
        "smb" => ConnectProto::Smb,
        "sftp" => ConnectProto::Sftp,
        "ftp" => ConnectProto::Ftp,
        _ => return None,
    };
    let (authority, path) = match rest.split_once('/') {
        Some((authority, path)) => (authority, path),
        None => (rest, ""),
    };
    let (userinfo, hostport) = match authority.rsplit_once('@') {
        Some((userinfo, hostport)) => (userinfo, hostport),
        None => ("", authority),
    };
    // a pasted password rides after ':' in the userinfo; drop it
    let user = match userinfo.split_once(':') {
        Some((user, _)) => user,
        None => userinfo,
    };
    let decode = |text: &str| kuma_platform::files::percent_decode(text, false);
    let user = decode(user);
    // bracketed IPv6 hosts: the brackets do not compose back
    let (host, port) = if let Some(inner) = hostport.strip_prefix('[') {
        match inner.split_once(']') {
            Some((host, tail)) => (host.to_string(), tail.trim_start_matches(':').to_string()),
            None => (hostport.to_string(), String::new()),
        }
    } else {
        match hostport.rsplit_once(':') {
            Some((host, port)) => (host.to_string(), port.to_string()),
            None => (hostport.to_string(), String::new()),
        }
    };
    Some((
        proto,
        decode(&host),
        user,
        port,
        decode(path.trim_start_matches('/')),
    ))
}

/// The live `gio mount` pump: answers go down the channel, the child
/// handle is kept for Cancel (kill).
pub(super) struct ConnectSession {
    pub(super) answers: std::sync::mpsc::Sender<String>,
    pub(super) child: Arc<Mutex<Option<std::process::Child>>>,
}

/// What the gio pump reports back to the view.
#[derive(Debug)]
pub(super) enum ConnectEvent {
    /// gio is asking for a credential ("User", "Password", "Domain [W]")
    Prompt { text: String, mask: bool },
    /// non-prompt output lines, kept for the error message
    Note(String),
    /// process exited; mount is the new gvfs entry when it succeeded
    Done {
        ok: bool,
        message: String,
        mount: Option<PathBuf>,
    },
}

/// A gvfs mount directory name like `sftp:host=server,user=bob` becomes
/// a human place label: `server (sftp)`, `server/share (smb)`. Names
/// without a parseable scheme shape pass through unchanged.
pub(super) fn mount_label(raw: &str) -> String {
    let Some((scheme, rest)) = raw.split_once(':') else {
        return raw.to_string();
    };
    // the smb backend's pseudo-scheme reads plainly in a label
    let scheme = if scheme == "smb-share" { "smb" } else { scheme };
    let mut host = None;
    let mut share = None;
    for part in rest.split(',') {
        if let Some((key, value)) = part.split_once('=') {
            match key {
                // the smb backend names its mounts
                // `smb-share:server=X,share=Y`; the others use host=
                "host" | "server" if !value.is_empty() => host = Some(value),
                "share" if !value.is_empty() => share = Some(value),
                _ => {}
            }
        }
    }
    match (host, share) {
        (Some(host), Some(share)) => format!("{host}/{share} ({scheme})"),
        (Some(host), None) => format!("{host} ({scheme})"),
        _ => raw.to_string(),
    }
}

/// The gvfs mtime poll's decision, given the stored stamp and a
/// fresh probe of the active directory.
pub(super) enum PollOutcome {
    /// First sighting of this directory: the navigation just built
    /// that listing, so record the stamp and do nothing else.
    Baseline,
    /// The same directory's mtime moved since the last probe: the
    /// remote side changed it, rescan.
    Rescan,
    /// Nothing moved since the last probe.
    Quiet,
}

pub(super) fn poll_outcome(
    stamp: &Option<(PathBuf, std::time::SystemTime)>,
    dir: &std::path::Path,
    mtime: std::time::SystemTime,
) -> PollOutcome {
    match stamp {
        Some((path, seen)) if path == dir => {
            if *seen != mtime {
                PollOutcome::Rescan
            } else {
                PollOutcome::Quiet
            }
        }
        _ => PollOutcome::Baseline,
    }
}

/// Is this path inside the session's gvfs-FUSE root?
pub(super) fn is_gvfs_path(path: &std::path::Path) -> bool {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(|runtime| PathBuf::from(runtime).join("gvfs"))
        .is_some_and(|gvfs| path.starts_with(&gvfs))
}

/// Parse a gvfs-FUSE mount directory name back into the server URI a
/// reconnect needs: `smb-share:server=X,share=Y` is `smb://X/Y`,
/// `sftp:host=server,user=bob` is `sftp://bob@server`. The backend
/// appends `;N` when the same URI mounts twice; digits after a `;`
/// are stripped. None for names without a network host.
pub(super) fn uri_from_gvfs_name(raw: &str) -> Option<String> {
    let (scheme, rest) = raw.split_once(':')?;
    let scheme = if scheme == "smb-share" { "smb" } else { scheme };
    let mut host = None;
    let mut share = None;
    let mut user = None;
    for part in rest.split(',') {
        if let Some((key, value)) = part.split_once('=') {
            // the backend's `;N` repeat counter rides the last value
            let value = match value.split_once(';') {
                Some((head, tail)) if tail.bytes().all(|b| b.is_ascii_digit()) => head,
                _ => value,
            };
            if value.is_empty() {
                continue;
            }
            match key {
                "host" | "server" => host = Some(value),
                "share" => share = Some(value),
                "user" => user = Some(value),
                _ => {}
            }
        }
    }
    let host = host?;
    let mut uri = format!("{scheme}://");
    if let Some(user) = user {
        uri.push_str(user);
        uri.push('@');
    }
    uri.push_str(host);
    if let Some(share) = share {
        uri.push('/');
        uri.push_str(share);
    }
    Some(uri)
}

/// Network protocols mount under Network; local-device backends
/// (MTP phones, cameras, iPods) ride with the removable drives.
pub(super) fn gvfs_mount_kind(raw: &str) -> MountKind {
    let scheme = raw.split(':').next().unwrap_or_default();
    match scheme {
        "smb-share" | "smb" | "sftp" | "ftp" | "ftps" | "webdav" | "dav" | "davs" | "afp"
        | "nfs" => MountKind::Network,
        _ => MountKind::Removable,
    }
}

/// Is this gio output chunk (text up to a colon) a credential prompt?
/// Real prompts are bare words: `User: `, `Password: `, `Domain [X]: `.
/// Context lines like `Enter user and password for [host]:` end in a
/// colon too but carry prose, so only exact word prompts qualify.
pub(super) fn is_prompt(text: &str) -> bool {
    let last = text.rsplit('\n').next().unwrap_or("").trim().to_lowercase();
    last == "user"
        || last == "login"
        || last == "choice"
        || last.starts_with("password")
        || last.starts_with("passphrase")
        || last.starts_with("domain")
}

/// Password-style prompts hide the typed characters in the dialog.
pub(super) fn mask_prompt(text: &str) -> bool {
    let last = text.rsplit('\n').next().unwrap_or("").trim().to_lowercase();
    last.starts_with("password") || last.starts_with("passphrase")
}

/// Kill the pump's child through its cell; a taken cell means it is
/// already exiting under the pump's control.
pub(super) fn child_cell_lock_kill(cell: &Mutex<Option<std::process::Child>>) {
    if let Ok(mut guard) = cell.lock()
        && let Some(child) = guard.as_mut()
    {
        let _ = child.kill();
    }
}

/// The gvfsd-fuse binary, if this system ships it. Fedora keeps it in
/// the separate gvfs-fuse package, which a minimal image can miss.
pub(super) fn gvfs_fuse_bin() -> Option<String> {
    for candidate in ["/usr/libexec/gvfsd-fuse", "/usr/lib/gvfs/gvfsd-fuse"] {
        if fs::metadata(candidate).is_ok() {
            return Some(candidate.into());
        }
    }
    // unusual packaging: plain PATH scan, no probing (the daemon does
    // not have a help mode and must not be started here)
    std::env::var_os("PATH")
        .map(|paths| {
            std::env::split_paths(&paths).find_map(|dir| {
                let candidate = dir.join("gvfsd-fuse");
                (fs::metadata(&candidate).is_ok()).then(|| candidate.display().to_string())
            })
        })
        .unwrap_or(None)
}

/// Make sure the gvfs-FUSE bridge is running: it exposes mounted
/// network shares as POSIX paths under XDG_RUNTIME_DIR/gvfs, and
/// without it a mount succeeds at the DBus level while there is no
/// folder anywhere to browse. A desktop session usually starts it;
/// kumaOS (niri) has none, so Koguma starts it on demand. Safe to
/// call repeatedly: a mounted bridge is detected by device id.
pub(super) fn ensure_gvfs_fuse() {
    if gvfs_fuse_bin().is_none() {
        return;
    }
    let Some(runtime) = std::env::var_os("XDG_RUNTIME_DIR") else {
        return;
    };
    let runtime = PathBuf::from(runtime);
    let gvfs = runtime.join("gvfs");
    use std::os::unix::fs::MetadataExt;
    if let (Ok(parent), Ok(mount)) = (fs::metadata(&runtime), fs::metadata(&gvfs))
        && parent.dev() != mount.dev()
    {
        return; // bridge already mounted
    }
    let _ = fs::create_dir_all(&gvfs);
    let bin = gvfs_fuse_bin().unwrap_or_else(|| "gvfsd-fuse".into());
    match std::process::Command::new(bin).arg(&gvfs).spawn() {
        Ok(child) => {
            log::info!("connect: started gvfsd-fuse at {}", gvfs.display());
            // reaped on a thread: a dropped Child would zombie
            std::thread::spawn(move || {
                let mut child = child;
                let _ = child.wait();
            });
        }
        Err(err) => log::error!("connect: gvfsd-fuse failed to start: {err}"),
    }
}

/// Drive one `gio mount` child to completion: pipe its stdout through
/// the prompt classifier, relay prompts to the dialog and feed the
/// user's answers back down stdin, then diff the gvfs-FUSE directory
/// so the view learns where the new mount landed. Runs on the
/// background pool. The child sits in a cell so Cancel (another
/// thread) can kill it while this blocks on its stdout; a killed
/// child surfaces as EOF, a failed wait, and a Done with ok=false.
pub(super) fn run_mount_process(
    mut stdin: std::process::ChildStdin,
    stdout: std::process::ChildStdout,
    stderr: std::process::ChildStderr,
    child: Arc<Mutex<Option<std::process::Child>>>,
    gvfs_dir: PathBuf,
    host: String,
    ev: mpsc::Sender<ConnectEvent>,
    answers: mpsc::Receiver<String>,
) {
    let snapshot = || {
        fs::read_dir(&gvfs_dir)
            .map(|read| {
                read.flatten()
                    .map(|entry| entry.file_name().to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default()
    };
    let before = snapshot();

    // gio reports failures on stderr (prompts ride stdout); a thread
    // relays each line live and the last one names the failure in the
    // Done message ("Hostname not known" instead of a bare "failed")
    let last_err = Arc::new(Mutex::new(String::new()));
    {
        let last_err = last_err.clone();
        let ev = ev.clone();
        std::thread::spawn(move || {
            let mut err = io::BufReader::new(stderr);
            let mut line = String::new();
            loop {
                line.clear();
                match err.read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
                let line = line.trim().to_string();
                if line.is_empty() {
                    continue;
                }
                *last_err.lock().unwrap() = line.clone();
                let _ = ev.send(ConnectEvent::Note(line));
            }
        });
    }

    let mut reader = io::BufReader::new(stdout);
    let mut carry = String::new();
    let mut buf = Vec::new();
    loop {
        buf.clear();
        match reader.read_until(b':', &mut buf) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        carry.push_str(&String::from_utf8_lossy(&buf));
        // a colon ends a prompt ("Password:"), but is part of anything
        // else ("SHA256:abc" in a host key), so only a prompt loses it
        let asked = carry.strip_suffix(':').filter(|bare| is_prompt(bare));
        if let Some(bare) = asked {
            let bare = bare.to_string();
            carry = bare.clone();
            // the last fragment is the prompt; the lines above it are
            // context the user needs (identity text, [1]/[2] choices)
            let text = bare.rsplit('\n').next().unwrap_or("").trim().to_string();
            if let Some(pos) = carry.rfind('\n') {
                for line in carry[..pos].lines() {
                    if !line.trim().is_empty() {
                        let _ = ev.send(ConnectEvent::Note(line.to_string()));
                    }
                }
            }
            let mask = mask_prompt(&text);
            carry.clear();
            if ev.send(ConnectEvent::Prompt { text, mask }).is_err() {
                // the view is gone (window closed): kill the child
                child_cell_lock_kill(&child);
                return;
            }
            match answers.recv() {
                Ok(answer) => {
                    let _ = writeln!(stdin, "{answer}");
                }
                Err(_) => {
                    child_cell_lock_kill(&child);
                    return;
                }
            }
            continue;
        }
        // flush complete lines, keep the trailing fragment
        if let Some(pos) = carry.rfind('\n') {
            for line in carry[..pos].lines() {
                if !line.trim().is_empty() {
                    let _ = ev.send(ConnectEvent::Note(line.to_string()));
                }
            }
            carry.drain(..pos + 1);
        }
    }
    if !carry.trim().is_empty() {
        let _ = ev.send(ConnectEvent::Note(carry.trim().to_string()));
    }
    // reap: take the child out of the cell (Cancel may have killed it
    // already; a taken cell means it is exiting either way)
    let child = child
        .lock()
        .ok()
        .and_then(|mut cell| cell.take())
        .and_then(|mut child| child.wait().ok());
    let ok = child.map(|status| status.success()).unwrap_or(false);
    // give the stderr relay a beat to catch the final lines (they are
    // usually printed just before exit)
    if !ok {
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    // the new gvfs entry is the mount's FUSE path; a failed run
    // changes nothing
    let mount = if ok {
        let after = snapshot();
        let new: Vec<&String> = after.iter().filter(|name| !before.contains(name)).collect();
        new_mount(&new, &host).map(|name| gvfs_dir.join(name))
    } else {
        None
    };
    let _ = ev.send(ConnectEvent::Done {
        ok,
        message: if ok {
            "connected".into()
        } else {
            let err = last_err.lock().unwrap().clone();
            if err.is_empty() {
                "connection failed".into()
            } else {
                err
            }
        },
        mount,
    });
}

impl Browser {
    /// The sidebar's Connect to Server entry: a blank dialog whose
    /// host field carries the caret, the pump starts on Enter.
    pub(super) fn open_connect_dialog(&mut self, cx: &mut Context<Self>) {
        self.open_connect_dialog_with(String::new(), cx);
    }

    /// The same dialog, blank or prefilled: reconnecting a stale
    /// network place hands over the URI parsed from the gvfs dir
    /// name, which fills the protocol and its fields and parks the
    /// caret on the last one, so Enter connects.
    pub(super) fn open_connect_dialog_with(&mut self, uri: String, cx: &mut Context<Self>) {
        self.menu = None;
        let mut dialog = ConnectDialog {
            proto: ConnectProto::Sftp,
            fields: Default::default(),
            focus: FIELD_HOST,
            uri: String::new(),
            input: Default::default(),
            prompt: None,
            mask: false,
            status: String::new(),
            notes: Vec::new(),
            since: None,
            session: None,
            password_tried: false,
        };
        if !uri.is_empty() {
            match parse_server_uri(&uri) {
                Some((proto, host, user, port, share)) => {
                    dialog.proto = proto;
                    dialog.fields[FIELD_HOST] = input::Field::new(host);
                    dialog.fields[FIELD_USER] = input::Field::new(user);
                    dialog.fields[FIELD_PORT] = input::Field::new(port);
                    dialog.fields[FIELD_SHARE] = input::Field::new(share);
                    dialog.focus = dialog.last_visible();
                }
                None => {
                    dialog.status =
                        "cannot parse that server; schemes I speak: smb, sftp, ftp".into()
                }
            }
        }
        self.connect = Some(dialog);
        cx.notify();
    }

    /// Click a protocol button in the connect dialog: swap the field
    /// layout, keep the buffers, caret back to Host.
    pub(super) fn set_connect_proto(&mut self, proto: ConnectProto, cx: &mut Context<Self>) {
        if let Some(dialog) = self.connect.as_mut()
            && dialog.session.is_none()
        {
            dialog.proto = proto;
            dialog.focus = FIELD_HOST;
            cx.notify();
        }
    }

    /// Click a field box: the caret moves there (its selection
    /// collapses; mouse-position placement needs text metrics Koguma
    /// does not have).
    pub(super) fn set_connect_focus(&mut self, ix: usize, cx: &mut Context<Self>) {
        if let Some(dialog) = self.connect.as_mut()
            && dialog.session.is_none()
        {
            dialog.fields[dialog.focus].collapse();
            dialog.focus = ix;
            cx.notify();
        }
    }

    /// Click on a stale network place: the mount is gone (reboot,
    /// disconnect), so there is nothing to navigate into. Open the
    /// connect dialog prefilled with the URI parsed from the gvfs
    /// dir name instead.
    pub(super) fn reconnect_place(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.menu = None;
        let raw = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        match uri_from_gvfs_name(&raw) {
            Some(uri) => self.open_connect_dialog_with(uri, cx),
            None => {
                self.status = "cannot tell which server this was; use Connect to Server".into();
                cx.notify();
            }
        }
    }

    /// If the active tab sits inside the mount, step out to Home
    /// first: our own directory watch would hold the mount busy.
    pub(super) fn leave_mount(&mut self, mount: &std::path::Path, cx: &mut Context<Self>) {
        if self
            .tab()
            .current_dir()
            .is_some_and(|dir| dir.starts_with(mount))
        {
            let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
            self.load_source(Source::Dir(home), cx);
        }
    }

    /// Disconnect (gvfs network mount) or eject (udisks removable
    /// mount) a place: `gio mount -u` in the background, then a
    /// places refresh. Unmount asks no prompts; a failure surfaces
    /// gio's own error text, busy mounts included.
    pub(super) fn unmount(&mut self, mount: PathBuf, kind: MountKind, cx: &mut Context<Self>) {
        self.menu = None;
        self.leave_mount(&mount, cx);
        let label = mount.display().to_string();
        cx.spawn(async move |this, cx| {
            let done = cx
                .background_spawn(async move {
                    // bounded: unmounting against a dead NFS/SMB server
                    // can hang gio, and the hang would leave the status
                    // line silent forever
                    std::process::Command::new("timeout")
                        .args(["30", "gio", "mount", "-u"])
                        .arg(&mount)
                        .output()
                })
                .await;
            let update = this.update(cx, |this, cx| {
                match done {
                    Ok(out) if out.status.success() => {
                        this.status = match kind {
                            MountKind::Network => format!("disconnected: {label}"),
                            MountKind::Removable => format!("ejected: {label}"),
                        };
                        this.refresh_places_now();
                    }
                    Ok(out) => {
                        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
                        this.status = if err.is_empty() {
                            format!("unmount failed: {label}")
                        } else {
                            format!("unmount: {err}")
                        };
                    }
                    Err(err) => this.status = format!("unmount: gio: {err}"),
                }
                cx.notify();
            });
            if let Err(err) = update {
                log::error!("unmount update failed: {err:#}");
            }
        })
        .detach();
    }

    /// Enter on the last field: compose the URI from the protocol and
    /// its fields, spawn `gio mount`, and start relaying its prompts.
    /// The pump runs on the background pool; a task forwards its
    /// events into the view. The piped stdio handles belong to the
    /// pump; the child itself stays in a mutex so Cancel can kill it
    /// while the pump is blocked on its stdout.
    pub(super) fn connect_start(&mut self, cx: &mut Context<Self>) {
        let Some(mut dialog) = self.connect.take() else {
            return;
        };
        let host = dialog.fields[FIELD_HOST].text().trim().to_string();
        if host.is_empty() {
            dialog.status = "enter a host, e.g. nas.local or 192.168.1.10".into();
            dialog.focus = FIELD_HOST;
            self.connect = Some(dialog);
            cx.notify();
            return;
        }
        let uri = compose_server_uri(
            dialog.proto,
            &host,
            dialog.fields[FIELD_USER].text(),
            dialog.fields[FIELD_PORT].text(),
            dialog.fields[FIELD_SHARE].text(),
        );
        let Some(runtime) = std::env::var_os("XDG_RUNTIME_DIR") else {
            dialog.status = "no session runtime dir".into();
            self.connect = Some(dialog);
            cx.notify();
            return;
        };
        let gvfs_dir = PathBuf::from(runtime).join("gvfs");
        // the FUSE bridge must be up before the mount lands, or the
        // pump's directory diff cannot see the new entry
        ensure_gvfs_fuse();
        let (ev_tx, ev_rx) = mpsc::channel::<ConnectEvent>();
        let (ans_tx, ans_rx) = mpsc::channel::<String>();
        let mut child = match std::process::Command::new("gio")
            .arg("mount")
            .arg(&uri)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
        {
            Ok(child) => child,
            Err(_) => {
                log::error!("connect: could not spawn gio");
                dialog.status = "gio not found".into();
                self.connect = Some(dialog);
                cx.notify();
                return;
            }
        };
        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let (Some(stdin), Some(stdout), Some(stderr)) = (stdin, stdout, stderr) else {
            dialog.status = "could not pipe gio's stdio".into();
            self.connect = Some(dialog);
            cx.notify();
            return;
        };
        log::info!("connect: gio mount {uri}");
        let child_cell = Arc::new(Mutex::new(Some(child)));
        dialog.session = Some(ConnectSession {
            answers: ans_tx,
            child: child_cell.clone(),
        });
        dialog.prompt = None;
        dialog.mask = false;
        dialog.notes.clear();
        dialog.password_tried = false;
        dialog.uri = uri.clone();
        dialog.status = format!("connecting to {uri}…");
        dialog.since = Some(std::time::Instant::now());
        self.connect = Some(dialog);
        cx.notify();

        // pump: drive gio to completion in the background. Detached:
        // dropping the Task handle would cancel it before it starts
        // (the race made rides go silent with just a live counter).
        cx.background_spawn(async move {
            run_mount_process(
                stdin, stdout, stderr, child_cell, gvfs_dir, host, ev_tx, ans_rx,
            );
        })
        .detach();

        // event relay: block a pool thread per recv, wake the view
        let events = Arc::new(Mutex::new(ev_rx));
        cx.spawn(async move |this, cx| {
            loop {
                let events = events.clone();
                let ev = cx
                    .background_spawn(async move { events.lock().unwrap().recv() })
                    .await;
                match ev {
                    Ok(ev) => {
                        if !this
                            .update(cx, |this, cx| this.connect_event(ev, cx))
                            .unwrap_or(false)
                        {
                            return;
                        }
                    }
                    Err(_) => return,
                }
            }
        })
        .detach();
    }

    /// Relay one pump event into the dialog. Returns false when the
    /// pump should stop (dialog closed, view gone, or Done).
    pub(super) fn connect_event(&mut self, ev: ConnectEvent, cx: &mut Context<Self>) -> bool {
        match ev {
            ConnectEvent::Prompt { text, mask } => {
                let Some(dialog) = self.connect.as_mut() else {
                    return false;
                };
                // a password typed into the form answers the first
                // password prompt by itself (the URI never carries it:
                // process lists are world-readable); a second one, it
                // was wrong, surfaces for typing
                let stored = dialog.fields[FIELD_PASSWORD].text().to_string();
                if mask && !dialog.password_tried && !stored.is_empty() {
                    dialog.password_tried = true;
                    // the question just answered is gone, including
                    // any stale prompt still on screen
                    dialog.prompt = None;
                    dialog.mask = false;
                    dialog.input = input::Field::default();
                    if let Some(session) = dialog.session.as_ref() {
                        let _ = session.answers.send(stored);
                    }
                    log::info!("connect: password prompt answered from the form");
                    cx.notify();
                    return true;
                }
                log::info!("connect: prompt '{text}' (masked: {mask})");
                dialog.prompt = Some(text);
                dialog.mask = mask;
                dialog.input = input::Field::default();
                cx.notify();
                true
            }
            ConnectEvent::Note(line) => {
                // gio's context: identity text, [1]/[2] choices, errors
                if let Some(dialog) = self.connect.as_mut() {
                    dialog.notes.push(line);
                    if dialog.notes.len() > 6 {
                        dialog.notes.remove(0);
                    }
                    cx.notify();
                }
                true
            }
            ConnectEvent::Done { ok, message, mount } => {
                let Some(dialog) = self.connect.take() else {
                    return false;
                };
                log::info!(
                    "connect: done ok={ok} mount={} ({message})",
                    mount
                        .as_deref()
                        .map(|p| p.display().to_string())
                        .unwrap_or_else(|| "none".into())
                );
                if ok {
                    self.status = format!("{}: {}", message, dialog.uri.trim());
                    match mount {
                        Some(path) => self.load_source(Source::Dir(path), cx),
                        None if gvfs_fuse_bin().is_none() => {
                            // connected, but nothing can browse it: the
                            // image lacks the gvfs-fuse bridge
                            if let Some(dialog) = self.connect.as_mut() {
                                dialog.status = "connected. The gvfs-fuse package is missing \
                                    on this system, so there is no folder to browse yet; \
                                    the mount is live and will appear once the bridge is \
                                    installed."
                                    .into();
                            }
                        }
                        None => {
                            log::info!("connect: mount registered, fuse entry not found");
                            self.refresh_places_now();
                        }
                    }
                    self.refresh_places_now();
                } else {
                    // keep the dialog up: the fields are editable for
                    // a retry
                    log::info!("connect: failed ({message})");
                    self.connect = Some(ConnectDialog {
                        proto: dialog.proto,
                        fields: dialog.fields,
                        focus: FIELD_HOST,
                        uri: dialog.uri,
                        input: input::Field::default(),
                        prompt: None,
                        mask: false,
                        status: message,
                        notes: dialog.notes,
                        since: None,
                        session: None,
                        password_tried: false,
                    });
                }
                cx.notify();
                false
            }
        }
    }

    /// Enter at a prompt: ship the buffered credential to gio.
    pub(super) fn connect_submit(&mut self, cx: &mut Context<Self>) {
        let Some(dialog) = self.connect.as_mut() else {
            return;
        };
        let (Some(session), Some(_)) = (dialog.session.as_ref(), dialog.prompt.as_ref()) else {
            return;
        };
        let answer = dialog.input.text().to_string();
        if session.answers.send(answer.clone()).is_ok() {
            log::info!("connect: answer sent ({} chars)", answer.len());
            dialog.prompt = None;
            dialog.mask = false;
            dialog.input = input::Field::default();
            dialog.status = "connecting…".into();
        }
        cx.notify();
    }

    /// Cancel: kill the gio child and close the dialog.
    pub(super) fn cancel_connect(&mut self, cx: &mut Context<Self>) {
        if let Some(dialog) = self.connect.take()
            && let Some(session) = dialog.session
        {
            log::info!("connect: cancelled");
            if let Ok(mut cell) = session.child.lock()
                && let Some(child) = cell.as_mut()
            {
                let _ = child.kill();
            }
        }
        cx.notify();
    }

    /// The Connect to Server dialog. Before the pump runs: the URI
    /// field. At a prompt: the gio prompt text and a masked (or plain)
    /// answer field. Between prompts: the status line alone.
    pub(super) fn connect_overlay(&self, cx: &mut Context<Self>) -> Option<Div> {
        let dialog = self.connect.as_ref()?;
        let at_prompt = dialog.session.is_some();
        let asking = dialog.prompt.is_some();
        // the protocol picker and its field rows, before the pump
        // runs; then the locked server line and the one question at a
        // time answer field
        let picker = (!at_prompt).then(|| {
            let buttons: Vec<AnyElement> = ConnectProto::ALL
                .into_iter()
                .map(|proto| {
                    let active = proto == dialog.proto;
                    div()
                        .id(format!("proto-{}", proto.scheme()))
                        .px_2()
                        .py_0p5()
                        .rounded_sm()
                        .text_size(px(12.))
                        .cursor_pointer()
                        .text_color(if active {
                            theme::accent()
                        } else {
                            theme::text_dim()
                        })
                        .bg(if active {
                            theme::row_selected()
                        } else {
                            theme::clear()
                        })
                        .hover(|this| this.bg(theme::row_hover()))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.set_connect_proto(proto, cx);
                        }))
                        .child(proto.label())
                        .into_any_element()
                })
                .collect();
            div().flex().gap_1().children(buttons)
        });
        let field_rows = (!at_prompt).then(|| {
            let labels: [(&str, &str); 5] = [
                ("Host", "host or IP"),
                ("User", "user, optional"),
                ("Port", "port, optional"),
                ("Share", "share name"),
                ("Password", "optional, asked if empty"),
            ];
            let rows: Vec<AnyElement> = dialog
                .layout()
                .into_iter()
                .map(|ix| {
                    let (label, hint) = labels[ix];
                    let focused = dialog.focus == ix;
                    let masked = ix == FIELD_PASSWORD;
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .w(px(64.))
                                .text_size(px(12.))
                                .text_color(theme::text_dim())
                                .child(label),
                        )
                        .child(
                            div()
                                .id(format!("connect-box-{ix}"))
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .items_center()
                                .border_1()
                                .border_color(if focused {
                                    theme::accent()
                                } else {
                                    theme::border()
                                })
                                .rounded_sm()
                                .px_1()
                                .py_0p5()
                                .text_color(theme::text())
                                .cursor(gpui::CursorStyle::IBeam)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.set_connect_focus(ix, cx);
                                }))
                                .relative()
                                .children(
                                    focused
                                        .then(|| self.ime_anchor(ime::ImeTarget::ConnectField, cx))
                                        .flatten(),
                                )
                                .children(input::field_children(
                                    &dialog.fields[ix],
                                    masked,
                                    focused,
                                    hint,
                                )),
                        )
                        .into_any_element()
                })
                .collect();
            div().flex().flex_col().gap_1().children(rows)
        });
        let label = div().text_size(px(14.)).text_color(theme::text()).child(
            match dialog.prompt.as_ref() {
                Some(prompt) => format!("{prompt}:"),
                None if at_prompt => "Connecting".to_string(),
                None => "Connect to Server".to_string(),
            },
        );
        // while connecting, the server rides along (dim, locked) so
        // the one question at a time field has visible context
        let server_row = at_prompt.then(|| {
            div()
                .flex()
                .gap_2()
                .text_size(px(12.))
                .text_color(theme::text_dim())
                .child("server")
                .child(
                    div()
                        .text_color(theme::text())
                        .child(dialog.uri.trim().to_string()),
                )
        });
        let status = (!dialog.status.is_empty()).then(|| {
            div()
                .text_size(px(12.))
                .text_color(theme::text_dim())
                .child(dialog.status.clone())
        });
        let notes = dialog
            .notes
            .iter()
            .rev()
            .take(4)
            .rev()
            .map(|line| {
                div()
                    .text_size(px(11.))
                    .text_color(theme::text_dim())
                    .child(line.clone())
            })
            .collect::<Vec<_>>();
        Some(
            div()
                .absolute()
                .inset_0()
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
                        .child(label)
                        .children(server_row)
                        .children(picker)
                        .children(field_rows)
                        .children(notes)
                        .children(at_prompt.then(|| {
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
                                .children(self.ime_anchor(ime::ImeTarget::ConnectPrompt, cx))
                                .children(input::field_children(
                                    &dialog.input,
                                    dialog.mask,
                                    asking,
                                    "",
                                ))
                        }))
                        .children(status)
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1()
                                .text_size(px(12.))
                                .text_color(theme::text_dim())
                                .child(if at_prompt {
                                    "Enter submits, Esc cancels"
                                } else if dialog.session.is_some() {
                                    "Connecting, Esc cancels"
                                } else {
                                    "Tab moves, Enter connects, Esc closes"
                                }),
                        ),
                ),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_user_with_an_at_sign_composes_and_parses_back() {
        let uri = compose_server_uri(ConnectProto::Smb, "nas", "me@outlook.com", "", "My Share");
        assert_eq!(uri, "smb://me%40outlook.com@nas/My%20Share");
        let (proto, host, user, _, share) = parse_server_uri(&uri).unwrap();
        assert_eq!(
            (proto, host.as_str(), user.as_str(), share.as_str()),
            (ConnectProto::Smb, "nas", "me@outlook.com", "My Share")
        );
    }

    #[test]
    fn the_new_mount_is_the_one_naming_the_host() {
        let ours = "sftp:host=nas,user=me".to_string();
        let other = "smb-share:server=other,share=x".to_string();
        assert_eq!(new_mount(&[&other, &ours], "NAS"), Some(&ours));
        assert_eq!(
            new_mount(&[&other], "nas"),
            Some(&other),
            "a lone new mount is taken"
        );
        assert_eq!(new_mount(&[&other, &other], "nas"), None);
    }

    #[test]
    fn a_fingerprint_keeps_its_colon() {
        let dir = std::env::temp_dir().join(format!("kuma-connect-colon-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let mut child = std::process::Command::new("sh")
            .arg("-c")
            .arg("echo 'The host key is SHA256:abcdef'; exit 1")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let (stdin, stdout, stderr) = (
            child.stdin.take().unwrap(),
            child.stdout.take().unwrap(),
            child.stderr.take().unwrap(),
        );
        let child = Arc::new(Mutex::new(Some(child)));
        let (ev_tx, ev_rx) = mpsc::channel::<ConnectEvent>();
        let (_ans_tx, ans_rx) = mpsc::channel::<String>();
        let pump_dir = dir.clone();
        let handle = std::thread::spawn(move || {
            run_mount_process(
                stdin,
                stdout,
                stderr,
                child,
                pump_dir,
                "host".into(),
                ev_tx,
                ans_rx,
            )
        });
        let mut notes = Vec::new();
        while let Ok(ev) = ev_rx.recv_timeout(std::time::Duration::from_secs(5)) {
            match ev {
                ConnectEvent::Note(line) => notes.push(line),
                ConnectEvent::Done { .. } => break,
                ConnectEvent::Prompt { .. } => panic!("no prompt here"),
            }
        }
        handle.join().unwrap();
        assert!(
            notes.iter().any(|n| n.contains("SHA256:abcdef")),
            "{notes:?}"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn gvfs_poll_baselines_then_rescans_on_remote_movement() {
        let dir = Path::new("/run/user/1000/gvfs/sftp:host=server");
        let (t0, t1) = (
            std::time::SystemTime::UNIX_EPOCH,
            std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1),
        );

        // first probe: baseline only, the navigation just built the
        // listing
        assert!(matches!(
            poll_outcome(&None, dir, t0),
            PollOutcome::Baseline
        ));

        // same directory, mtime unchanged: quiet
        let stamp = Some((dir.to_path_buf(), t0));
        assert!(matches!(poll_outcome(&stamp, dir, t0), PollOutcome::Quiet));

        // same directory, mtime moved: rescan
        assert!(matches!(poll_outcome(&stamp, dir, t1), PollOutcome::Rescan));

        // a stamp from a directory we since navigated away from
        // never reads as movement for this one
        let stamp = Some((PathBuf::from("/run/user/1000/gvfs/smb-share:server=X"), t0));
        assert!(matches!(
            poll_outcome(&stamp, dir, t0),
            PollOutcome::Baseline
        ));
    }
}

#[cfg(test)]
mod connect_tests {
    use super::*;

    /// Paste into the connect dialog: a pasted URI fills the protocol
    /// and its fields (a pasted password is dropped), plain text
    /// inserts into the focused field.
    #[test]
    fn connect_dialog_paste_fills_the_form_from_a_uri() {
        let lab = Lab::new("connect-dialog-paste");
        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(icons::Assets),
        );
        let mut window = open_browser(&mut app, &lab.dir);
        window.update(|browser, _, cx| {
            browser.open_connect_dialog(cx);
            let dialog = browser.connect.as_ref().unwrap();
            assert_eq!(dialog.proto, ConnectProto::Sftp);
            cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                "smb://bob:hidden@NAS/media".to_string(),
            ));
            let mut v = key("v");
            v.keystroke.modifiers.control = true;
            browser.route_key(&v, cx);
        });
        app.run_until_parked();
        window.update(|browser, _, cx| {
            let dialog = browser.connect.as_ref().unwrap();
            assert_eq!(dialog.proto, ConnectProto::Smb);
            assert_eq!(dialog.fields[FIELD_HOST].text(), "NAS");
            assert_eq!(dialog.fields[FIELD_USER].text(), "bob");
            // a pasted password never lands in a field: gio re-asks
            assert_eq!(dialog.fields[FIELD_PORT].text(), "");
            assert_eq!(dialog.fields[FIELD_SHARE].text(), "media");
            // the caret parks on the last visible field (Password),
            // so Enter connects
            assert_eq!(dialog.focus, dialog.last_visible());
            // plain paste goes to the focused field: click through to
            // Share first, the way the user would
            browser.set_connect_focus(FIELD_SHARE, cx);
            cx.write_to_clipboard(gpui::ClipboardItem::new_string("/sub".to_string()));
            let mut v2 = key("v");
            v2.keystroke.modifiers.control = true;
            browser.route_key(&v2, cx);
        });
        app.run_until_parked();
        window.update(|browser, _, _| {
            let dialog = browser.connect.as_ref().unwrap();
            assert_eq!(dialog.fields[FIELD_SHARE].text(), "media/sub");
        });
    }

    /// Ctrl+A in a connect field selects the whole buffer; typing
    /// replaces the selection.
    #[test]
    fn connect_dialog_ctrl_a_selects_all() {
        let lab = Lab::new("connect-dialog-ctrl-a");
        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(icons::Assets),
        );
        let mut window = open_browser(&mut app, &lab.dir);
        window.update(|browser, _, cx| {
            browser.open_connect_dialog(cx);
            let dialog = browser.connect.as_mut().unwrap();
            dialog.fields[FIELD_HOST] = input::Field::new("nas.local");
            let mut a = key("a");
            a.keystroke.modifiers.control = true;
            browser.route_key(&a, cx);
        });
        app.run_until_parked();
        window.update(|browser, _, cx| {
            let dialog = browser.connect.as_mut().unwrap();
            assert_eq!(dialog.fields[FIELD_HOST].sel, Some((0, 9)));
            // typing over the selection replaces it (printable keys
            // ride key_char, as the real window delivers them)
            let mut n = key("n");
            n.keystroke.key_char = Some("n".into());
            browser.route_key(&n, cx);
            let dialog = browser.connect.as_ref().unwrap();
            assert_eq!(dialog.fields[FIELD_HOST].text(), "n");
        });
    }

    /// Clicking a field box moves the caret there: the next typed
    /// characters land in that field, not the one the keyboard left.
    #[test]
    fn clicking_a_connect_field_moves_the_caret_there() {
        let lab = Lab::new("connect-dialog-click-focus");
        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(icons::Assets),
        );
        let mut window = open_browser(&mut app, &lab.dir);
        window.update(|browser, _, cx| {
            browser.open_connect_dialog(cx);
            let dialog = browser.connect.as_mut().unwrap();
            dialog.fields[FIELD_HOST] = input::Field::new("nas.local");
            browser.set_connect_focus(FIELD_USER, cx);
            let mut b = key("b");
            b.keystroke.key_char = Some("b".into());
            browser.route_key(&b, cx);
        });
        app.run_until_parked();
        window.update(|browser, _, _| {
            let dialog = browser.connect.as_ref().unwrap();
            assert_eq!(dialog.focus, FIELD_USER);
            assert_eq!(dialog.fields[FIELD_USER].text(), "b");
            assert_eq!(dialog.fields[FIELD_HOST].text(), "nas.local");
        });
    }

    #[test]
    fn server_uris_compose_and_parse_round_trip() {
        let uri = compose_server_uri(ConnectProto::Smb, "NAS", "bob", "", "media");
        assert_eq!(uri, "smb://bob@NAS/media");
        let uri = compose_server_uri(ConnectProto::Sftp, "box", "ann", "2222", "");
        assert_eq!(uri, "sftp://ann@box:2222");
        // a non-digit port is not composed: it would break gio
        let uri = compose_server_uri(ConnectProto::Ftp, "box", "", "abc", "");
        assert_eq!(uri, "ftp://box");
        // a share with slashes keeps its path
        let uri = compose_server_uri(ConnectProto::Smb, "NAS", "", "", "/media/sub");
        assert_eq!(uri, "smb://NAS/media/sub");

        let (proto, host, user, port, share) = parse_server_uri("sftp://ann@box:2222").unwrap();
        assert_eq!(
            (
                proto,
                host.as_str(),
                user.as_str(),
                port.as_str(),
                share.as_str()
            ),
            (ConnectProto::Sftp, "box", "ann", "2222", "")
        );
        let (proto, host, user, port, share) =
            parse_server_uri("smb://bob:hidden@NAS/media/sub").unwrap();
        assert_eq!(
            (
                proto,
                host.as_str(),
                user.as_str(),
                port.as_str(),
                share.as_str()
            ),
            (ConnectProto::Smb, "NAS", "bob", "", "media/sub")
        );
        // bracketed IPv6
        let (proto, host, _user, port, _share) = parse_server_uri("sftp://[::1]:2222").unwrap();
        assert_eq!(
            (proto, host.as_str(), port.as_str()),
            (ConnectProto::Sftp, "::1", "2222")
        );
        // a scheme the dialog does not speak
        assert!(parse_server_uri("webdav://box").is_none());
        assert!(parse_server_uri("no scheme at all").is_none());
    }

    #[test]
    fn gvfs_names_become_place_labels() {
        assert_eq!(mount_label("sftp:host=localhost"), "localhost (sftp)");
        assert_eq!(mount_label("smb:host=NAS,share=media"), "NAS/media (smb)");
        // the smb backend's real dir name shape
        assert_eq!(
            mount_label("smb-share:server=NAS,share=media"),
            "NAS/media (smb)"
        );
        // no parseable host: pass the raw name through
        assert_eq!(mount_label("mtp:[usb:003,004]"), "mtp:[usb:003,004]");
        assert_eq!(mount_label("External Drive"), "External Drive");
    }

    #[test]
    fn gvfs_names_parse_back_to_reconnect_uris() {
        assert_eq!(
            uri_from_gvfs_name("smb-share:server=NAS,share=media").as_deref(),
            Some("smb://NAS/media")
        );
        assert_eq!(
            uri_from_gvfs_name("sftp:host=localhost").as_deref(),
            Some("sftp://localhost")
        );
        // user rides the URI as user@host, so gio re-asks only for
        // the password, not the name
        assert_eq!(
            uri_from_gvfs_name("sftp:host=localhost,user=bob").as_deref(),
            Some("sftp://bob@localhost")
        );
        // the backend's `;N` repeat counter strips off
        assert_eq!(
            uri_from_gvfs_name("smb-share:server=NAS,share=media;2").as_deref(),
            Some("smb://NAS/media")
        );
        // local and junk backends have nothing to reconnect to
        assert_eq!(uri_from_gvfs_name("mtp:[usb:003,004]"), None);
        assert_eq!(uri_from_gvfs_name("External Drive"), None);
        assert_eq!(uri_from_gvfs_name("burn://"), None);
    }

    #[test]
    fn gvfs_mounts_split_network_from_local_devices() {
        assert_eq!(
            gvfs_mount_kind("smb-share:server=NAS,share=media"),
            MountKind::Network
        );
        assert_eq!(gvfs_mount_kind("sftp:host=localhost"), MountKind::Network);
        assert_eq!(gvfs_mount_kind("webdav:host=box"), MountKind::Network);
        // local-device backends ride with the removable drives
        assert_eq!(gvfs_mount_kind("mtp:[usb:003,004]"), MountKind::Removable);
        assert_eq!(gvfs_mount_kind("gphoto2:[usb:002]"), MountKind::Removable);
        assert_eq!(gvfs_mount_kind("afc:host=iPod"), MountKind::Removable);
    }

    #[test]
    fn prompt_classifier_matches_bare_word_prompts_only() {
        assert!(is_prompt("User"));
        assert!(is_prompt("Password"));
        assert!(is_prompt("Password for bob@host"));
        assert!(is_prompt("Domain [WORKGROUP]"));
        assert!(is_prompt("passphrase"));
        // gvfs host-key questions ask for a numbered choice
        assert!(is_prompt("Choice"));
        // prose ending in a colon is context, not a prompt
        assert!(!is_prompt("Enter user and password for [localhost]"));
        assert!(!is_prompt("Authentication Required"));
        assert!(!is_prompt("Error mounting gvfs backend"));
    }

    #[test]
    fn password_prompts_mask_their_answer() {
        assert!(mask_prompt("Password"));
        assert!(mask_prompt("passphrase"));
        assert!(!mask_prompt("User"));
        assert!(!mask_prompt("Domain [WORKGROUP]"));
    }

    /// The dialog wiring, without a subprocess: a prompt arriving from
    /// the pump shows in the view, the typed answer routes to the pump
    /// channel on Enter, and Esc closes the dialog.
    #[test]
    fn connect_dialog_prompt_submit_routes_to_the_pump() {
        fn typed(k: &str) -> KeyDownEvent {
            let mut ev = key(k);
            ev.keystroke.key_char = Some(k.to_string());
            ev
        }
        let lab = Lab::new("connect-dialog");
        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(icons::Assets),
        );
        let mut window = open_browser(&mut app, &lab.dir);
        let (ans_tx, ans_rx) = mpsc::channel::<String>();
        window.update(|browser, _, cx| {
            browser.open_connect_dialog(cx);
            let dialog = browser.connect.as_mut().unwrap();
            dialog.session = Some(ConnectSession {
                answers: ans_tx,
                // no child: Cancel's kill is a no-op on a taken cell
                child: Arc::new(Mutex::new(None)),
            });
            browser.connect_event(
                ConnectEvent::Prompt {
                    text: "User".into(),
                    mask: false,
                },
                cx,
            );
        });
        app.run_until_parked();
        window.update(|browser, _, cx| {
            for ch in ["b", "o", "b"] {
                browser.route_key(&typed(ch), cx);
            }
            browser.route_key(&key("enter"), cx);
        });
        app.run_until_parked();
        assert_eq!(
            ans_rx
                .recv_timeout(std::time::Duration::from_secs(5))
                .as_deref(),
            Ok("bob")
        );
        window.update(|browser, _, cx| {
            let dialog = browser.connect.as_ref().unwrap();
            assert!(dialog.prompt.is_none(), "prompt consumed");
            assert!(dialog.input.text().is_empty(), "answer buffer cleared");
            // Esc at this point (no prompt up) still tears the dialog down
            browser.route_key(&key("escape"), cx);
        });
        app.run_until_parked();
        window.update(|browser, _, _| assert!(browser.connect.is_none(), "Esc closes"));
    }

    /// A password typed into the form answers gio's first password
    /// prompt by itself (user prompts and a wrong-password retry
    /// still surface for typing).
    #[test]
    fn connect_dialog_password_field_answers_the_first_prompt() {
        let lab = Lab::new("connect-dialog-password");
        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(icons::Assets),
        );
        let mut window = open_browser(&mut app, &lab.dir);
        let (ans_tx, ans_rx) = mpsc::channel::<String>();
        window.update(|browser, _, cx| {
            browser.open_connect_dialog(cx);
            let dialog = browser.connect.as_mut().unwrap();
            dialog.fields[FIELD_PASSWORD] = input::Field::new("secret");
            dialog.session = Some(ConnectSession {
                answers: ans_tx,
                child: Arc::new(Mutex::new(None)),
            });
            // a user prompt is not a password prompt: it surfaces
            browser.connect_event(
                ConnectEvent::Prompt {
                    text: "User".into(),
                    mask: false,
                },
                cx,
            );
            let dialog = browser.connect.as_ref().unwrap();
            assert_eq!(
                dialog.prompt.as_deref(),
                Some("User"),
                "user prompt surfaces"
            );
            // the password prompt: answered from the form, no typing
            browser.connect_event(
                ConnectEvent::Prompt {
                    text: "Password".into(),
                    mask: true,
                },
                cx,
            );
            let dialog = browser.connect.as_ref().unwrap();
            assert!(
                dialog.prompt.is_none(),
                "password prompt auto-answered, never surfaced"
            );
            assert!(dialog.password_tried);
        });
        app.run_until_parked();
        assert_eq!(
            ans_rx
                .recv_timeout(std::time::Duration::from_secs(5))
                .as_deref(),
            Ok("secret")
        );
        // the second password prompt (the stored one was wrong)
        // surfaces for typing like any other
        window.update(|browser, _, cx| {
            browser.connect_event(
                ConnectEvent::Prompt {
                    text: "Password".into(),
                    mask: true,
                },
                cx,
            );
            let dialog = browser.connect.as_ref().unwrap();
            assert_eq!(
                dialog.prompt.as_deref(),
                Some("Password"),
                "retry prompt surfaces"
            );
        });
    }

    /// The full pump loop against a scripted child that mimics gio's
    /// prompt protocol (context lines with newlines, prompts ending
    /// bare at the colon).
    #[test]
    fn mount_process_relays_prompts_and_answers() {
        let dir = std::env::temp_dir().join(format!("kuma-connect-ok-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let script = "echo Authentication Required; \
            echo 'Enter user and password for [host]:'; \
            printf 'User: '; read u; printf 'Password: '; read p; \
            if [ \"$u\" = bob ] && [ \"$p\" = s3cret ]; then \
              mkdir \"$TESTDIR/sftp:host=host,user=bob\"; exit 0; \
            else echo 'Error mounting: auth failed'; exit 1; fi";
        let mut child = std::process::Command::new("sh")
            .arg("-c")
            .arg(script)
            .env("TESTDIR", &dir)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let stderr = child.stderr.take().unwrap();
        let child = Arc::new(Mutex::new(Some(child)));
        let (ev_tx, ev_rx) = mpsc::channel::<ConnectEvent>();
        let (ans_tx, ans_rx) = mpsc::channel::<String>();
        let pump_dir = dir.clone();
        let handle = std::thread::spawn(move || {
            run_mount_process(
                stdin,
                stdout,
                stderr,
                child,
                pump_dir,
                "host".into(),
                ev_tx,
                ans_rx,
            )
        });

        let mut notes = Vec::new();
        let mut prompts = Vec::new();
        loop {
            let ev = ev_rx
                .recv_timeout(std::time::Duration::from_secs(5))
                .expect("pump finished in time");
            match ev {
                ConnectEvent::Prompt { text, mask } => {
                    prompts.push((text, mask));
                    if prompts.len() == 1 {
                        ans_tx.send("bob".into()).unwrap();
                    } else {
                        ans_tx.send("s3cret".into()).unwrap();
                    }
                }
                ConnectEvent::Note(line) => notes.push(line),
                ConnectEvent::Done { ok, message, mount } => {
                    assert!(ok, "scripted mount should succeed: {message}");
                    let expected = dir.join("sftp:host=host,user=bob");
                    assert_eq!(mount.as_deref(), Some(expected.as_path()));
                    assert!(expected.is_dir());
                    break;
                }
            }
        }
        handle.join().unwrap();
        assert_eq!(prompts.len(), 2, "user and password prompts: {prompts:?}");
        assert_eq!(prompts[0], ("User".into(), false));
        assert_eq!(prompts[1], ("Password".into(), true));
        assert!(notes.iter().any(|n| n.contains("Authentication Required")));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mount_process_relay_host_key_question_with_choices() {
        let dir = std::env::temp_dir().join(format!("kuma-connect-key-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        // gvfs's host-key flow: multi-line context, numbered choices,
        // then a bare "Choice: " prompt that waits on stdin
        let script = "echo 'Identity Verification Failed'; \\\n\
            echo '[1] Log In Anyway'; \\\n\
            echo '[2] Cancel Login'; \\\n\
            printf 'Choice: '; read c; \\\n\
            if [ \"$c\" = 1 ]; then \\\n\
              mkdir \"$TESTDIR/sftp:host=host\"; exit 0; \\\n\
            fi; echo 'Error mounting: cancelled'; exit 1";
        let mut child = std::process::Command::new("sh")
            .arg("-c")
            .arg(script)
            .env("TESTDIR", &dir)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let stderr = child.stderr.take().unwrap();
        let child = Arc::new(Mutex::new(Some(child)));
        let (ev_tx, ev_rx) = mpsc::channel::<ConnectEvent>();
        let (ans_tx, ans_rx) = mpsc::channel::<String>();
        let pump_dir = dir.clone();
        let handle = std::thread::spawn(move || {
            run_mount_process(
                stdin,
                stdout,
                stderr,
                child,
                pump_dir,
                "host".into(),
                ev_tx,
                ans_rx,
            )
        });
        let mut notes = Vec::new();
        loop {
            match ev_rx
                .recv_timeout(std::time::Duration::from_secs(5))
                .expect("pump finished in time")
            {
                ConnectEvent::Prompt { text, mask } => {
                    assert_eq!(text, "Choice");
                    assert!(!mask);
                    // the choices must have arrived before the prompt,
                    // or the user is answering a question they cannot see
                    assert!(
                        notes
                            .iter()
                            .any(|n: &String| n.contains("[1] Log In Anyway"))
                    );
                    assert!(
                        notes
                            .iter()
                            .any(|n: &String| n.contains("[2] Cancel Login"))
                    );
                    ans_tx.send("1".into()).unwrap();
                }
                ConnectEvent::Note(line) => notes.push(line),
                ConnectEvent::Done { ok, mount, .. } => {
                    assert!(ok);
                    assert_eq!(mount.as_deref(), Some(dir.join("sftp:host=host").as_path()));
                    break;
                }
            }
        }
        handle.join().unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mount_process_reports_auth_failure() {
        let dir = std::env::temp_dir().join(format!("kuma-connect-bad-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let script = "printf 'User: '; read u; printf 'Password: '; read p; \
            echo 'Error mounting: auth failed'; exit 1";
        let mut child = std::process::Command::new("sh")
            .arg("-c")
            .arg(script)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let stderr = child.stderr.take().unwrap();
        let child = Arc::new(Mutex::new(Some(child)));
        let (ev_tx, ev_rx) = mpsc::channel::<ConnectEvent>();
        let (ans_tx, ans_rx) = mpsc::channel::<String>();
        let pump_dir = dir.clone();
        let handle = std::thread::spawn(move || {
            run_mount_process(
                stdin,
                stdout,
                stderr,
                child,
                pump_dir,
                "host".into(),
                ev_tx,
                ans_rx,
            )
        });
        let mut answered = 0;
        loop {
            match ev_rx
                .recv_timeout(std::time::Duration::from_secs(5))
                .expect("pump finished in time")
            {
                ConnectEvent::Prompt { .. } => {
                    answered += 1;
                    ans_tx.send(format!("wrong{answered}")).unwrap();
                }
                ConnectEvent::Note(_) => {}
                ConnectEvent::Done { ok, message, mount } => {
                    assert!(!ok);
                    assert_eq!(mount, None);
                    assert_eq!(message, "connection failed");
                    break;
                }
            }
        }
        handle.join().unwrap();
        assert_eq!(answered, 2);
        let _ = fs::remove_dir_all(&dir);
    }
}
