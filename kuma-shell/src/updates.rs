//! The system updates chip's state. Two questions, asked of `kuma` at
//! boot and then on a long cadence, each with its own answer and its
//! own action (#163):
//!
//! - **kumaOS releases:** `kuma upgrade --check --json` compares this
//!   computer with the published release, and `kuma upgrade --yes`
//!   installs it.
//! - **Fedora updates:** `kuma update --check --json` lists the moved
//!   packages, and `kuma update --yes` builds them into a new image on
//!   this computer. On a computer that runs the published image, that
//!   build moves it off the published image, so the panel asks first.
//!
//! - **Firmware:** fwupd's updatable devices and their offers, read
//!   over D-Bus (see `crate::firmware`), installed one device at a
//!   time (#187).
//!
//! Neither check pulls or builds anything. Every action runs under
//! `pkexec`, so the shell's polkit agent asks for the password.

use std::io::{BufRead, BufReader, Read};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use gpui::{App, AppContext as _, Context, Entity};
use log::warn;
use serde::Deserialize;

use crate::firmware::{FirmwareList, FirmwareUpdate, InstallOutcome};

/// Check at boot, then every four hours: the check costs a network
/// round-trip, and packages do not move faster than that.
const POLL: Duration = Duration::from_secs(4 * 60 * 60);
/// The Fedora check's budget: a slow registry counts as a failure, not
/// a hang.
const CHECK_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// The release check reads one manifest (kuma bounds that read at 60
/// seconds); the rest is local.
const RELEASE_TIMEOUT: Duration = Duration::from_secs(3 * 60);
/// An action pulls, and for Fedora updates also builds. Past this the
/// panel says it is taking too long. Nothing is stopped: once pkexec has
/// the password the action runs as root, so the shell could not stop it
/// (`timeout` can't either), and stopping an install partway would be
/// worse than waiting (#213).
const APPLY_EXPECTED: Duration = Duration::from_secs(60 * 60);
/// How much of an action's stdout is kept for its closing document.
const STDOUT_CAP: usize = 1 << 20;

/// One moved package, as `kuma update --check --json` reports it.
#[derive(Clone, Debug, PartialEq)]
pub struct PackageUpdate {
    pub name: String,
    pub from: String,
    pub to: String,
    pub severity: Option<String>,
}

/// One Fedora check's result: the list is empty when nothing moved.
#[derive(Debug, PartialEq)]
pub struct CheckResult {
    pub updates: Vec<PackageUpdate>,
    pub security: u32,
}

/// One setting the computer's `kuma.toml` asks for that only an update
/// builds in, such as a language the installer was told (#220): kuma's
/// `waiting` list, in words for the panel.
#[derive(Clone, Debug, PartialEq)]
pub struct WaitingSetting {
    /// What kind of setting: "Language", "Typing", "App stores".
    pub label: &'static str,
    /// What the file asks for.
    pub value: String,
}

/// Which of the panel's two actions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Job {
    Release,
    Fedora,
}

/// kuma as root, by its full path: through PATH, a `kuma` in
/// ~/.local/bin would get root once the password is typed.
const KUMA_AS_ROOT: &str = "/usr/bin/kuma";

impl Job {
    fn name(self) -> &'static str {
        match self {
            Job::Release => "release",
            Job::Fedora => "fedora",
        }
    }

    fn args(self) -> [&'static str; 3] {
        match self {
            Job::Release => [KUMA_AS_ROOT, "upgrade", "--yes"],
            Job::Fedora => [KUMA_AS_ROOT, "update", "--yes"],
        }
    }
}

/// Where this computer's system comes from, as kuma's release check
/// names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lane {
    /// The published image: a release is a download.
    Fetch,
    /// Built on this computer: a release is built here, with this
    /// computer's own setup added.
    Delta,
}

/// kuma's verdict on the release.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReleaseStatus {
    Current,
    Behind,
    /// Built here with no record of a release: kuma cannot compare.
    Unknown,
}

/// What `kuma upgrade --check --json` said.
#[derive(Clone, Debug, PartialEq)]
pub struct ReleaseCheck {
    pub lane: Lane,
    pub status: ReleaseStatus,
    /// The version this computer runs, when its image carries one.
    pub running: Option<String>,
    /// The published release's version, when its image carries one.
    pub latest: Option<String>,
}

/// The release check's answer, including "there is nothing to check":
/// a computer with no desktop, or a desktop with no published image.
#[derive(Debug, PartialEq)]
enum ReleaseAnswer {
    Checked(ReleaseCheck),
    NotOffered,
}

/// How an action ended. Cancellation is its own outcome because a
/// dismissed or denied polkit dialog never ran anything: the system is
/// untouched, and "the update failed" would be a lie. Nothing new is
/// its own outcome too: kuma succeeded, staged nothing, and a restart
/// would do nothing.
#[derive(Clone, Debug, PartialEq)]
pub enum ApplyOutcome {
    Staged { version: Option<String> },
    NothingNew,
    Cancelled,
    Failed(String),
}

/// Something is installed and waits for the restart.
#[derive(Clone, Debug, PartialEq)]
pub struct Staged {
    pub job: Job,
    pub version: Option<String>,
}

pub struct UpdatesState {
    /// What moved at the last successful Fedora check, empty until it
    /// lands.
    pub updates: Vec<PackageUpdate>,
    /// How many of them carry a security flag, for the chip's tint.
    pub security: u32,
    /// What kuma.toml asks for that only an update adds (#220). From the
    /// same check as the packages, and kept when a check can't run.
    pub waiting: Vec<WaitingSetting>,
    /// The last Fedora check failed: the old list stays, dimmed.
    pub stale: bool,
    /// The last Fedora check's error, in kuma's words.
    pub check_error: Option<String>,
    /// The last release check's answer, kept when a later one fails.
    pub release: Option<ReleaseCheck>,
    /// The last release check's error, in kuma's words.
    pub release_error: Option<String>,
    /// False once kuma says this computer has no published release to
    /// follow: the panel then shows Fedora updates alone.
    pub releases_offered: bool,
    pub checked_at: Option<Instant>,
    pub checking: bool,
    /// The action that is running, if any. Only one runs at a time.
    pub applying: Option<Job>,
    /// It has run longer than [`APPLY_EXPECTED`].
    pub applying_overdue: bool,
    /// The action's live position: the newest step line it printed, a
    /// poll behind the pipe.
    pub progress: Option<String>,
    /// The system refused the restart.
    pub reboot_refused: bool,
    /// Whether `kuma` was found on this system. False until the boot
    /// probe lands; the chip, its checks, and its panel are kumaOS
    /// machinery, and on a stock distro there is nothing to drive.
    pub available: bool,
    /// What waits for the restart. It survives a shell restart (see the
    /// state file below) and ends with the reboot.
    pub staged: Option<Staged>,
    /// The last action's other outcomes (nothing new, cancelled,
    /// failed), kept until the next action starts.
    pub outcome: Option<(Job, ApplyOutcome)>,
    /// fwupd's last good answer, kept when a later check fails.
    pub firmware: Option<FirmwareList>,
    /// The last firmware check's error, and when the kept list is from.
    pub firmware_error: Option<String>,
    pub firmware_checked: Option<Instant>,
    /// The device whose firmware is installing, and fwupd's percentage.
    pub firmware_installing: Option<String>,
    pub firmware_progress: Option<u32>,
    /// It has run longer than [`crate::firmware::INSTALL_EXPECTED`].
    pub firmware_overdue: bool,
    /// The last install's device name and how it ended.
    pub firmware_outcome: Option<(String, InstallOutcome)>,
    /// Devices installed this session whose firmware waits for the
    /// restart (fwupd's own flag covers the ones from before).
    pub firmware_restart: Vec<String>,
}

impl Default for UpdatesState {
    fn default() -> Self {
        Self {
            updates: Vec::new(),
            waiting: Vec::new(),
            security: 0,
            stale: false,
            check_error: None,
            release: None,
            release_error: None,
            releases_offered: true,
            checked_at: None,
            checking: false,
            applying: None,
            applying_overdue: false,
            progress: None,
            reboot_refused: false,
            available: false,
            staged: None,
            outcome: None,
            firmware: None,
            firmware_error: None,
            firmware_checked: None,
            firmware_installing: None,
            firmware_progress: None,
            firmware_overdue: false,
            firmware_outcome: None,
            firmware_restart: Vec::new(),
        }
    }
}

impl UpdatesState {
    /// Everything waiting to install: package updates, settings that
    /// need an update, and firmware. The bar's count; a new kind of
    /// update joins here, not there.
    pub fn pending_count(&self) -> usize {
        self.updates.len() + self.waiting.len() + self.firmware_count()
    }

    /// A staged Fedora update has been used: the check compares the
    /// running system, so nothing moved and nothing waiting means the
    /// restart already applied it. An update that only adds settings
    /// moves no packages, so the settings decide that one (#220).
    pub fn fedora_staged_applied(&self) -> bool {
        self.updates.is_empty()
            && self.waiting.is_empty()
            && self.staged.as_ref().is_some_and(|s| s.job == Job::Fedora)
    }

    /// Whether something installed waits for the restart: a staged
    /// update, or firmware that needs one.
    pub fn restart_waiting(&self) -> bool {
        self.staged.is_some() || !self.firmware_waiting().is_empty()
    }

    pub fn firmware_count(&self) -> usize {
        self.firmware.as_ref().map_or(0, |list| list.updates.len())
    }

    /// Devices whose new firmware waits for the restart, each once.
    pub fn firmware_waiting(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .firmware
            .as_ref()
            .map(|list| list.pending_restart.clone())
            .unwrap_or_default();
        for name in &self.firmware_restart {
            if !names.contains(name) {
                names.push(name.clone());
            }
        }
        names
    }

    fn take_firmware(&mut self, answer: Result<FirmwareList, String>) {
        match answer {
            Ok(list) => {
                // fwupd's own flag now carries what this session
                // installed; an empty flag after a restart retires it
                self.firmware_restart
                    .retain(|name| !list.pending_restart.contains(name));
                self.firmware = Some(list);
                self.firmware_error = None;
                self.firmware_checked = Some(Instant::now());
            }
            Err(err) => {
                warn!("firmware check failed: {err}");
                self.firmware_error = Some(err);
            }
        }
    }

    /// Ask fwupd again, alone: after an install, and from Check again.
    pub fn check_firmware(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let answer = cx
                .background_spawn(async { crate::firmware::check() })
                .await;
            let _ = this.update(cx, |state, cx| {
                state.take_firmware(answer);
                cx.notify();
            });
        })
        .detach();
    }

    /// Install one device's firmware. One install at a time: a second
    /// click while one runs does nothing.
    pub fn install_firmware(&mut self, update: FirmwareUpdate, cx: &mut Context<Self>) {
        if self.firmware_installing.is_some() {
            return;
        }
        self.firmware_installing = Some(update.device_id.clone());
        self.firmware_progress = None;
        self.firmware_overdue = false;
        self.firmware_outcome = None;
        cx.notify();
        let started = Instant::now();
        let done = Arc::new(AtomicBool::new(false));
        let flag = done.clone();
        let id = update.device_id.clone();
        cx.spawn(async move |this, cx| {
            let handle = cx.background_spawn(async move {
                let outcome = crate::firmware::install(&id);
                flag.store(true, Ordering::Relaxed);
                outcome
            });
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(700))
                    .await;
                if done.load(Ordering::Relaxed) {
                    break;
                }
                let percent = cx
                    .background_spawn(async { crate::firmware::percentage() })
                    .await;
                let _ = this.update(cx, |state, cx| {
                    if percent.is_some() && state.firmware_progress != percent {
                        state.firmware_progress = percent;
                        cx.notify();
                    }
                    let overdue = started.elapsed() >= crate::firmware::INSTALL_EXPECTED;
                    if overdue && !state.firmware_overdue {
                        warn!("a firmware install is taking longer than expected");
                        state.firmware_overdue = true;
                        cx.notify();
                    }
                });
            }
            let outcome = handle.await;
            let _ = this.update(cx, |state, cx| {
                state.firmware_installing = None;
                state.firmware_progress = None;
                state.firmware_overdue = false;
                if outcome == InstallOutcome::Installed
                    && update.needs_restart
                    && !state.firmware_restart.contains(&update.name)
                {
                    state.firmware_restart.push(update.name.clone());
                }
                state.firmware_outcome = Some((update.name.clone(), outcome));
                state.check_firmware(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// A newer kumaOS release is published.
    pub fn release_behind(&self) -> bool {
        self.releases_offered
            && self
                .release
                .as_ref()
                .is_some_and(|release| release.status == ReleaseStatus::Behind)
    }

    /// Where this computer's system comes from, if the release check
    /// has said.
    pub fn lane(&self) -> Option<Lane> {
        self.release.as_ref().map(|release| release.lane)
    }

    /// Whether installing Fedora updates needs a warning first: it does
    /// unless kuma said this computer is already built here, or that no
    /// published image exists for it. Unknown asks too, because the
    /// move off the published image is the one that is hard to undo.
    pub fn fedora_needs_confirm(&self) -> bool {
        self.releases_offered && self.lane() != Some(Lane::Delta)
    }

    /// Both checks, one after the other, off the foreground: each
    /// bounded, each keeping its last answer when it fails.
    pub fn check(&mut self, cx: &mut Context<Self>) {
        if self.checking || !self.available {
            return;
        }
        self.checking = true;
        cx.notify();
        let ask_release = self.releases_offered;
        cx.spawn(async move |this, cx| {
            let (fedora, waiting, release, firmware) = cx
                .background_spawn(async move {
                    let (fedora, waiting) = check_updates();
                    let release = ask_release.then(check_release);
                    (fedora, waiting, release, crate::firmware::check())
                })
                .await;
            let _ = this.update(cx, |state, cx| {
                state.checking = false;
                state.take_firmware(firmware);
                state.checked_at = Some(Instant::now());
                if let Some(waiting) = waiting {
                    state.waiting = waiting;
                }
                match fedora {
                    Ok(fresh) => {
                        state.updates = fresh.updates;
                        state.security = fresh.security;
                        state.stale = false;
                        state.check_error = None;
                        if state.fedora_staged_applied() {
                            state.staged = None;
                            clear_staged();
                        }
                    }
                    Err(err) => {
                        warn!("updates check failed: {err}");
                        state.stale = true;
                        state.check_error = Some(err);
                    }
                }
                match release {
                    None => {}
                    Some(Ok(ReleaseAnswer::Checked(release))) => {
                        state.release = Some(release);
                        state.release_error = None;
                    }
                    Some(Ok(ReleaseAnswer::NotOffered)) => {
                        state.releases_offered = false;
                        state.release = None;
                        state.release_error = None;
                    }
                    Some(Err(err)) => {
                        warn!("release check failed: {err}");
                        state.release_error = Some(err);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Run one action, then check again so the panel shows where things
    /// stand. Its step lines stream into the panel while it works; the
    /// polkit agent (this shell's password card) asks for the password.
    pub fn apply(&mut self, job: Job, cx: &mut Context<Self>) {
        if self.applying.is_some() || self.staged.is_some() {
            return;
        }
        self.applying = Some(job);
        self.applying_overdue = false;
        self.outcome = None;
        self.progress = None;
        self.reboot_refused = false;
        cx.notify();
        let started = Instant::now();
        let lines: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let watch = lines.clone();
        let done = Arc::new(AtomicBool::new(false));
        let flag = done.clone();
        cx.spawn(async move |this, cx| {
            let handle = cx.background_spawn(async move { run_action(job, watch, flag) });
            // the position rides a shared line and a small poll: the
            // entity only moves on the foreground executor, and a
            // seven-tenths cadence is cheap next to a build
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(700))
                    .await;
                if done.load(Ordering::Relaxed) {
                    break;
                }
                let latest = lines.lock().ok().and_then(|guard| guard.clone());
                let _ = this.update(cx, |state, cx| {
                    if state.progress != latest {
                        state.progress = latest;
                        cx.notify();
                    }
                    if started.elapsed() >= APPLY_EXPECTED && !state.applying_overdue {
                        warn!("kuma {} is taking longer than expected", job.name());
                        state.applying_overdue = true;
                        cx.notify();
                    }
                });
            }
            let result = handle.await;
            let _ = this.update(cx, |state, cx| {
                state.applying = None;
                state.applying_overdue = false;
                state.progress = None;
                match result {
                    ApplyOutcome::Staged { version } => {
                        let staged = Staged { job, version };
                        persist_staged(&staged);
                        state.staged = Some(staged);
                    }
                    other => state.outcome = Some((job, other)),
                }
                state.check(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Use what is staged: one click, one reboot. If the system refuses
    /// it, the panel says so and the staged result still stands.
    pub fn restart(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let ok = cx
                .background_spawn(async {
                    Command::new("systemctl")
                        .arg("reboot")
                        .status()
                        .map(|status| status.success())
                        .unwrap_or(false)
                })
                .await;
            if !ok {
                let _ = this.update(cx, |state, cx| {
                    state.reboot_refused = true;
                    cx.notify();
                });
            }
        })
        .detach();
    }
}

/// Run a kuma check to completion and return its document. Blocking by
/// design: the caller runs it inside `background_spawn`, and `timeout`
/// bounds the wait. kuma prints one JSON document even when it fails
/// (`{"ok":false,"error":...}`), so its own words reach the panel.
fn run_check(args: &[&str], limit: Duration) -> Result<serde_json::Value, String> {
    // a check must never reach a password question: see never_asks
    let path = never_asks()?;
    let output = Command::new("timeout")
        .arg(limit.as_secs().to_string())
        .args(args)
        .env("PATH", path)
        .stdin(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .map_err(|err| format!("could not run kuma: {err}"))?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    document(output.status.code(), &stdout, &stderr)
}

/// The real `sudo`, which the stand-in below runs.
const SUDO: &str = "/usr/bin/sudo";

/// A PATH for the checks whose first entry is a `sudo` that never asks
/// for a password. kuma's release check runs `sudo` for things it only
/// reads (kumaOS#150), and with no terminal, `sudo` still asks PAM for a
/// password and fails: faillock counts every such check as a failed
/// login. `sudo -n` fails before asking, and counts nothing. Where sudo
/// needs no password, the check still works; once kuma stops using sudo
/// for checks, the stand-in goes unused. The actions run through pkexec
/// as root and never see it.
fn never_asks() -> Result<std::ffi::OsString, String> {
    static DIR: OnceLock<Result<PathBuf, String>> = OnceLock::new();
    let dir = DIR
        .get_or_init(|| {
            let runtime = std::env::var_os("XDG_RUNTIME_DIR")
                .filter(|dir| !dir.is_empty())
                .ok_or_else(|| {
                    "XDG_RUNTIME_DIR is not set, so kuma could not be checked safely".to_string()
                })?;
            let dir = PathBuf::from(runtime).join("kuma-shell").join("never-asks");
            write_stand_in(&dir, SUDO)
                .map_err(|err| format!("could not prepare the check: {err}"))?;
            Ok(dir)
        })
        .clone()?;
    let mut path = dir.into_os_string();
    if let Some(rest) = std::env::var_os("PATH").filter(|rest| !rest.is_empty()) {
        path.push(":");
        path.push(rest);
    }
    Ok(path)
}

/// The stand-in `sudo`: the real one, told never to ask.
fn stand_in(real: &str) -> String {
    format!(
        "#!/bin/sh\n# kuma-shell's checks must never ask for a password\nexec {real} -n \"$@\"\n"
    )
}

fn write_stand_in(dir: &std::path::Path, real: &str) -> std::io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    let file = dir.join("sudo");
    kuma_platform::files::write_atomic(&file, stand_in(real).as_bytes())?;
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o700))
}

/// A finished kuma run's document, or the best words for why there is
/// none.
fn document(code: Option<i32>, stdout: &str, stderr: &str) -> Result<serde_json::Value, String> {
    if let Ok(doc) = serde_json::from_str::<serde_json::Value>(stdout.trim()) {
        if doc.get("ok").and_then(|ok| ok.as_bool()) == Some(false) {
            let error = doc
                .get("error")
                .and_then(|error| error.as_str())
                .unwrap_or("kuma reported a failure without saying why");
            return Err(clip(error));
        }
        if code == Some(0) {
            return Ok(doc);
        }
    }
    Err(match code {
        Some(124) => "kuma took too long and was stopped".to_string(),
        _ => last_line(stderr).map(clip).unwrap_or_else(|| match code {
            Some(code) => format!("kuma exited {code}"),
            None => "kuma was stopped by a signal".to_string(),
        }),
    })
}

/// The last line with words on it: where tools put the reason.
fn last_line(text: &str) -> Option<&str> {
    text.lines().map(str::trim).rfind(|line| !line.is_empty())
}

/// Errors land in a small panel: keep them to a few lines.
fn clip(text: &str) -> String {
    const MAX: usize = 400;
    let text = text.trim();
    if text.chars().count() <= MAX {
        return text.to_string();
    }
    let mut short: String = text.chars().take(MAX).collect();
    short.push_str("...");
    short
}

/// The Fedora check, and what kuma.toml is waiting for. The second is
/// None when kuma gave no document at all, so the last list stays; a
/// document whose package check failed still has it.
fn check_updates() -> (Result<CheckResult, String>, Option<Vec<WaitingSetting>>) {
    match run_check(&["kuma", "update", "--check", "--json"], CHECK_TIMEOUT) {
        Ok(doc) => (parse_check(&doc), Some(parse_waiting(&doc))),
        Err(err) => (Err(err), None),
    }
}

/// The languages kumaOS's installer offers, by locale, in English.
/// Any other locale shows as its code.
const LANGUAGES: &[(&str, &str)] = &[
    ("en_US", "English (US)"),
    ("en_GB", "English (UK)"),
    ("de_DE", "German"),
    ("es_ES", "Spanish"),
    ("es_MX", "Spanish, Mexico"),
    ("fr_FR", "French"),
    ("it_IT", "Italian"),
    ("nl_NL", "Dutch"),
    ("pt_BR", "Portuguese, Brazil"),
    ("pt_PT", "Portuguese"),
    ("pl_PL", "Polish"),
    ("sv_SE", "Swedish"),
    ("tr_TR", "Turkish"),
    ("ru_RU", "Russian"),
    ("uk_UA", "Ukrainian"),
    ("ja_JP", "Japanese"),
    ("ko_KR", "Korean"),
    ("zh_CN", "Chinese, simplified"),
    ("zh_TW", "Chinese, traditional"),
    ("hi_IN", "Hindi"),
];

/// kuma's `waiting` list in words (kumaOS 45.16.0, docs/agents.md). A
/// document without it, from an older kuma, waits for nothing. `wants`
/// is null when the file leaves out something the system has.
fn parse_waiting(doc: &serde_json::Value) -> Vec<WaitingSetting> {
    let Some(list) = doc.get("waiting").and_then(|w| w.as_array()) else {
        return Vec::new();
    };
    list.iter()
        .filter_map(|entry| {
            let setting = entry.get("setting")?.as_str()?;
            let wants = entry.get("wants").unwrap_or(&serde_json::Value::Null);
            Some(waiting_words(setting, wants))
        })
        .collect()
}

fn waiting_words(setting: &str, wants: &serde_json::Value) -> WaitingSetting {
    let names = |value: &serde_json::Value| -> Vec<String> {
        value
            .as_array()
            .map(|list| {
                list.iter()
                    .filter_map(|v| v.as_str().map(capital))
                    .collect()
            })
            .unwrap_or_default()
    };
    match setting {
        "system.locale" => WaitingSetting {
            label: "Language",
            value: wants
                .as_str()
                .map(language_name)
                .unwrap_or_else(|| "English (US), the default".to_string()),
        },
        "system.input_methods" => WaitingSetting {
            label: "Typing",
            value: match names(wants).join(", ") {
                none if none.is_empty() => "No other languages".to_string(),
                list => list,
            },
        },
        "packages.flatpak_remotes" => {
            let stores: Vec<&str> = wants
                .as_object()
                .map(|map| map.keys().map(String::as_str).collect())
                .unwrap_or_default();
            WaitingSetting {
                label: if stores.len() == 1 {
                    "App store"
                } else {
                    "App stores"
                },
                value: stores.join(", "),
            }
        }
        // a setting a newer kuma adds: said in general words, not hidden
        other => WaitingSetting {
            label: "Other settings",
            value: other.to_string(),
        },
    }
}

/// "de_DE.UTF-8" reads "German (de_DE)"; a locale the installer
/// doesn't list reads as its code.
fn language_name(locale: &str) -> String {
    let code = locale.split('.').next().unwrap_or(locale);
    match LANGUAGES.iter().find(|(c, _)| *c == code) {
        Some((_, name)) => format!("{name} ({code})"),
        None => code.to_string(),
    }
}

fn capital(word: &str) -> String {
    let mut chars = word.chars();
    chars
        .next()
        .map(|first| first.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

fn check_release() -> Result<ReleaseAnswer, String> {
    match run_check(&["kuma", "upgrade", "--check", "--json"], RELEASE_TIMEOUT) {
        Ok(doc) => release_answer(&doc),
        Err(err) if no_release_for_this_computer(&err) => Ok(ReleaseAnswer::NotOffered),
        Err(err) => Err(err),
    }
}

/// The release check's answer. A computer with no published release
/// (one without a desktop) answers `lane: "none"` from kuma 45.11.0 on
/// (kumaOS#158). That is not a failure to show: it means the panel has
/// one section.
fn release_answer(doc: &serde_json::Value) -> Result<ReleaseAnswer, String> {
    if doc.get("lane").and_then(|lane| lane.as_str()) == Some("none") {
        return Ok(ReleaseAnswer::NotOffered);
    }
    parse_release(doc).map(ReleaseAnswer::Checked)
}

/// Before kumaOS#158, kuma refused the check for a computer with no
/// published release, and only its words told that refusal apart. Kept
/// for images before 45.11.0, whose wording will not change again.
fn no_release_for_this_computer(error: &str) -> bool {
    error.contains("no release to upgrade to")
}

/// The Fedora check's document into rows. A missing `updates` object
/// reads as a failure; an empty `moved` list means nothing moved.
fn parse_check(doc: &serde_json::Value) -> Result<CheckResult, String> {
    #[derive(Deserialize)]
    struct CheckJson {
        updates: Option<UpdatesJson>,
    }
    #[derive(Deserialize)]
    struct UpdatesJson {
        /// False when kuma could not check (no network, a dnf
        /// failure): then `error` says why and there is no `moved`
        /// (#212). Older kuma left it out on success.
        #[serde(default = "checked_default")]
        checked: bool,
        #[serde(default)]
        error: Option<String>,
        #[serde(default)]
        moved: Vec<MovedJson>,
        #[serde(default)]
        security: u32,
    }
    #[derive(Deserialize)]
    struct MovedJson {
        name: String,
        #[serde(default)]
        from: String,
        #[serde(default)]
        to: String,
        severity: Option<String>,
    }

    let json =
        CheckJson::deserialize(doc).map_err(|err| format!("kuma's answer did not parse: {err}"))?;
    let updates = json
        .updates
        .ok_or_else(|| "kuma's answer had no updates in it".to_string())?;
    // a check that could not run is a failure, never "no updates"
    if !updates.checked {
        // clipped like every other kuma error: dnf's can run long
        return Err(updates
            .error
            .map(|err| clip(err.trim()))
            .filter(|err| !err.is_empty())
            .unwrap_or_else(|| "kuma could not check for package updates".to_string()));
    }
    Ok(CheckResult {
        updates: updates
            .moved
            .into_iter()
            .map(|m| PackageUpdate {
                name: m.name,
                from: m.from,
                to: m.to,
                severity: m.severity,
            })
            .collect(),
        security: updates.security,
    })
}

fn checked_default() -> bool {
    true
}

/// The release check's document. `status` tells "behind" from "can't
/// tell", which `current: false` alone does not.
fn parse_release(doc: &serde_json::Value) -> Result<ReleaseCheck, String> {
    #[derive(Deserialize)]
    struct ReleaseJson {
        lane: String,
        status: String,
        #[serde(default)]
        running: Versioned,
        #[serde(default)]
        release: Versioned,
    }
    #[derive(Deserialize, Default)]
    struct Versioned {
        version: Option<String>,
    }

    let json = ReleaseJson::deserialize(doc)
        .map_err(|err| format!("kuma's answer did not parse: {err}"))?;
    let lane = match json.lane.as_str() {
        "fetch" => Lane::Fetch,
        "delta" => Lane::Delta,
        other => {
            return Err(format!(
                "kuma named a lane this shell does not know: {other}"
            ));
        }
    };
    let status = match json.status.as_str() {
        "current" => ReleaseStatus::Current,
        "behind" => ReleaseStatus::Behind,
        // kuma says "unknown" when it can't compare images, as on a
        // computer built here, even while it names both versions; the
        // versions then decide, and anything else claims nothing
        _ => match (
            json.running.version.as_deref(),
            json.release.version.as_deref(),
        ) {
            (Some(running), Some(latest)) => {
                match (version_parts(running), version_parts(latest)) {
                    (Some(running), Some(latest)) if latest > running => ReleaseStatus::Behind,
                    (Some(running), Some(latest)) if latest == running => ReleaseStatus::Current,
                    _ => ReleaseStatus::Unknown,
                }
            }
            _ => ReleaseStatus::Unknown,
        },
    };
    Ok(ReleaseCheck {
        lane,
        status,
        running: json.running.version,
        latest: json.release.version,
    })
}

/// A kumaOS version as numbers ("45.12.0" is [45, 12, 0]), or None when
/// any part is not a number. Missing trailing parts count as zero, so
/// "45.12" and "45.12.0" are the same version.
fn version_parts(version: &str) -> Option<Vec<u64>> {
    let mut parts: Vec<u64> = version
        .split('.')
        .map(|part| part.parse().ok())
        .collect::<Option<_>>()?;
    while parts.len() > 1 && parts.last() == Some(&0) {
        parts.pop();
    }
    Some(parts)
}

/// Run one action under `pkexec`, for as long as it takes. Its step
/// lines are sipped off stderr by a reader thread (podman numbers its
/// steps, `COMMIT` closes the build, bootc says what it fetches, and
/// kuma writes its own notes; see `step_text`); stdout carries the closing
/// document that says whether anything was staged.
fn run_action(job: Job, watch: Arc<Mutex<Option<String>>>, done: Arc<AtomicBool>) -> ApplyOutcome {
    let mut child = match Command::new(crate::firmware::PKEXEC)
        .args(job.args())
        .arg("--json")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(child) => child,
        Err(err) => {
            done.store(true, Ordering::Relaxed);
            return ApplyOutcome::Failed(format!("could not run kuma: {err}"));
        }
    };
    // stdout must drain or the writer blocks; the document is at its end
    let stdout = child.stdout.take().map(|stdout| {
        std::thread::spawn(move || {
            let mut kept = Vec::new();
            let mut stdout = stdout;
            let _ = (&mut stdout).take(STDOUT_CAP as u64).read_to_end(&mut kept);
            // past the cap, keep draining so kuma never blocks on a full pipe
            let _ = std::io::copy(&mut stdout, &mut std::io::sink());
            String::from_utf8_lossy(&kept).into_owned()
        })
    });
    let last_err: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let stderr = child.stderr.take().map(|stderr| {
        let last_err = last_err.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                let line = line.trim_end();
                if line.trim().is_empty() {
                    continue;
                }
                // the reader caps each line so a \r-refreshing progress
                // bar cannot pile the whole stream into one string
                let capped: String = line.chars().take(400).collect();
                // a progress note is kept as its words, not its JSON, in
                // case it ends up as the reason for a failure
                let capped = progress_note(&capped).unwrap_or(capped);
                if let Some(step) = step_text(line)
                    && let Ok(mut guard) = watch.lock()
                {
                    *guard = Some(step.chars().take(160).collect());
                }
                if let Ok(mut guard) = last_err.lock() {
                    *guard = Some(capped);
                }
            }
        })
    });
    let code = match child.wait() {
        Ok(status) => status.code(),
        Err(err) => {
            done.store(true, Ordering::Relaxed);
            return ApplyOutcome::Failed(format!("could not wait for kuma: {err}"));
        }
    };
    let stdout = stdout
        .and_then(|reader| reader.join().ok())
        .unwrap_or_default();
    if let Some(reader) = stderr {
        let _ = reader.join();
    }
    let last_err = last_err
        .lock()
        .ok()
        .and_then(|guard| guard.clone())
        .unwrap_or_default();
    done.store(true, Ordering::Relaxed);
    action_outcome(code, &stdout, &last_err)
}

/// What to show for a line of an action's stderr, if anything. kuma's
/// own progress notes come as `{"progress": "..."}` lines from 45.11.0 on
/// (kumaOS#158); podman's and bootc's lines are matched by how they
/// start, as are the notes of kumas before 45.11.0, which were plain
/// sentences. 45.11.0's sentences are not matched: they may change, and
/// it writes the progress lines.
fn step_text(line: &str) -> Option<String> {
    if let Some(note) = progress_note(line) {
        return Some(note);
    }
    const STARTS: [&str; 8] = [
        // podman
        "STEP ",
        "COMMIT",
        "--> ",
        // bootc
        "Queued ",
        "Fetching",
        // kuma 45.10.0 and earlier
        "Pulling the release",
        "Building the upgrade",
        "Staging",
    ];
    STARTS
        .iter()
        .any(|start| line.starts_with(start))
        .then(|| line.to_string())
}

/// The words of one of kuma's `{"progress": "..."}` lines, on one line:
/// a message may carry line breaks, and the panel shows a single line.
fn progress_note(line: &str) -> Option<String> {
    if !line.starts_with('{') {
        return None;
    }
    let doc: serde_json::Value = serde_json::from_str(line).ok()?;
    let note = doc.get("progress")?.as_str()?;
    let note = note.split_whitespace().collect::<Vec<_>>().join(" ");
    (!note.is_empty()).then_some(note)
}

/// Whether pkexec never ran the command: its own codes for a dismissed
/// password question (126) and an authorization it could not get (127),
/// with nothing printed, since a command that ran could exit with the
/// same codes after saying something. Shared by every privileged
/// install, so they agree on what "cancelled" means.
pub(crate) fn pkexec_refused(code: Option<i32>, stdout: &str) -> bool {
    matches!(code, Some(126 | 127)) && stdout.trim().is_empty()
}

/// What a finished action means. pkexec's own codes for a dismissed
/// dialog (126) and an authorization it could not get (127) mean the
/// action never started. Otherwise kuma's document decides: staged,
/// nothing new, or its error.
fn action_outcome(code: Option<i32>, stdout: &str, stderr: &str) -> ApplyOutcome {
    if pkexec_refused(code, stdout) {
        return ApplyOutcome::Cancelled;
    }
    match document(code, stdout, stderr) {
        Ok(doc) => {
            if doc.get("staged").and_then(|staged| staged.as_bool()) == Some(true) {
                let version = doc
                    .get("version")
                    .and_then(|version| version.as_str())
                    .map(str::to_string);
                ApplyOutcome::Staged { version }
            } else {
                ApplyOutcome::NothingNew
            }
        }
        Err(err) => ApplyOutcome::Failed(err),
    }
}

/// Whether this system has `kuma` at all: the widget is built for
/// kumaOS, and a stock distro has nothing for it to drive. Set once by
/// the boot probe; everything that renders the widget asks here, since
/// a capability of the machine is not one view's state to hold.
static KUMA_PROBE: OnceLock<bool> = OnceLock::new();

pub fn kuma_available() -> bool {
    *KUMA_PROBE.get().unwrap_or(&false)
}

/// The capability test: does `kuma` exist on PATH? The checks and the
/// actions both invoke it bare, so its presence under the same
/// environment is the whole test; there is no deeper "am I on kumaOS"
/// mark worth chasing.
fn detect_kuma() -> bool {
    Command::new("sh")
        .args(["-c", "command -v kuma >/dev/null 2>&1"])
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

// the staged flag: one small state file beside config.toml, because a
// shell restart must not lie about a staged result. Without it, after a
// crash or a `systemctl --user restart kuma-shell`, the panel went back
// to offering the action that was already staged, and the user would
// run it again. The file carries the boot id of the action; a reboot is
// precisely the event that retires the flag, so a different boot id on
// load means the stage is over and the checks speak for themselves.

/// The state file's path: beside config.toml, same resolution.
fn state_path() -> PathBuf {
    kuma_platform::xdg::config_dir()
        .join("kuma-shell")
        .join("updates-state.toml")
}

/// This boot's identity, or empty when the kernel does not provide
/// one (a non-Linux test box): an empty id never matches a stored
/// one, so the flag retires instead of sticking forever.
fn boot_id() -> String {
    std::fs::read_to_string("/proc/sys/kernel/random/boot_id")
        .map(|id| id.trim().to_string())
        .unwrap_or_default()
}

/// The stored flag's boot id and what was staged, if a staged result is
/// on file. A file from before #163 has no job: it was a Fedora update,
/// the only action there was.
fn read_staged_at(path: &PathBuf) -> Option<(String, Staged)> {
    #[derive(serde::Deserialize)]
    struct StagedState {
        staged: bool,
        #[serde(default)]
        boot_id: String,
        #[serde(default)]
        job: Option<String>,
        #[serde(default)]
        version: Option<String>,
    }
    let text = std::fs::read_to_string(path).ok()?;
    let state: StagedState = toml::from_str(&text).ok()?;
    let job = match state.job.as_deref() {
        Some("release") => Job::Release,
        _ => Job::Fedora,
    };
    state.staged.then_some((
        state.boot_id,
        Staged {
            job,
            version: state.version,
        },
    ))
}

/// Record that this boot's action staged. Best effort: a failure to
/// write costs the flag on the next shell restart, never the staging
/// itself, so a warning is the whole complaint.
fn persist_staged(staged: &Staged) {
    persist_staged_at(&state_path(), &boot_id(), staged)
}

fn persist_staged_at(path: &std::path::Path, boot: &str, staged: &Staged) {
    #[derive(serde::Serialize)]
    struct StagedState<'a> {
        staged: bool,
        boot_id: &'a str,
        job: &'a str,
        #[serde(skip_serializing_if = "Option::is_none")]
        version: Option<&'a str>,
    }
    let body = match toml::to_string(&StagedState {
        staged: true,
        boot_id: boot,
        job: staged.job.name(),
        version: staged.version.as_deref(),
    }) {
        Ok(body) => body,
        Err(err) => {
            warn!("updates: could not write the staged flag: {err}");
            return;
        }
    };
    // one atomic rename: a torn state file reads as no state, which
    // would offer the same action a second time
    if let Err(err) = kuma_platform::files::write_atomic(path, body.as_bytes()) {
        warn!("updates: could not persist the staged flag: {err}");
    }
}

fn clear_staged() {
    clear_staged_at(&state_path())
}

fn clear_staged_at(path: &PathBuf) {
    if let Err(err) = std::fs::remove_file(path)
        && err.kind() != std::io::ErrorKind::NotFound
    {
        warn!("updates: could not clear the staged flag: {err}");
    }
}

/// What a stored flag means for this boot: the same boot keeps the
/// stage alive, any other answer (no file, other boot) restores
/// nothing and lets the checks speak. An unknown current boot id (no
/// /proc) never matches, so the flag retires instead of sticking
/// forever.
fn restore_decision(stored: Option<(String, Staged)>, current: &str) -> Option<Staged> {
    if current.is_empty() {
        return None;
    }
    stored
        .filter(|(id, _)| id == current)
        .map(|(_, staged)| staged)
}

/// Wire the poller up: probe for `kuma`, and only on a hit run the
/// checks at boot and once per cadence. On a system without `kuma` the
/// widget stays out of the bar and out of the scheduler entirely.
pub fn run(state: &Entity<UpdatesState>, cx: &mut App) {
    // restore a staged result from before the last shell restart: the
    // same boot means it still waits for the restart, and a different
    // boot means the computer did restart, which retires the flag
    state.update(cx, |state, cx| {
        let stored = read_staged_at(&state_path());
        let had = stored.is_some();
        state.staged = restore_decision(stored, &boot_id());
        if had && state.staged.is_none() {
            clear_staged();
        }
        if state.staged.is_some() {
            cx.notify();
        }
    });
    let probe = state.downgrade();
    cx.spawn(async move |cx| {
        let found = cx.background_spawn(async { detect_kuma() }).await;
        let _ = probe.update(cx, |state, cx| {
            let _ = KUMA_PROBE.set(found);
            state.available = found;
            if found {
                state.check(cx);
            }
            cx.notify();
        });
    })
    .detach();
    let state = state.downgrade();
    cx.spawn(async move |cx| {
        loop {
            cx.background_executor().timer(POLL).await;
            let _ = state.update(cx, |state, cx| {
                if state.available {
                    state.check(cx)
                }
            });
        }
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doc(text: &str) -> serde_json::Value {
        serde_json::from_str(text).unwrap()
    }

    #[test]
    fn the_real_check_json_parses() {
        // lifted from a live `kuma update --check --json`, trimmed
        let json = r#"{"actions":[],"base":"localhost/kuma-base:m38","composed":true,
            "fedora_release":{"changed":false,"current":"44","from":null,"to":null},
            "locked":true,"manifest_changed":false,"ok":true,
            "updates":{"checked":true,
              "moved":[
                {"from":"3.13.3-1.fc44.x86_64","name":"libaom","severity":"important","to":"3.15.2-1.fc44.x86_64"},
                {"from":"1.16.13-1.fc44.x86_64","name":"bootc","severity":null,"to":"1.17.1-1.fc44.x86_64"}
              ],
              "security":1,"source":"machine"}}"#;
        let result = parse_check(&doc(json)).unwrap();
        assert_eq!(result.updates.len(), 2);
        assert_eq!(result.security, 1);
        assert_eq!(result.updates[0].name, "libaom");
        assert_eq!(result.updates[0].severity.as_deref(), Some("important"));
        assert_eq!(result.updates[1].severity, None);
    }

    #[test]
    fn a_current_base_moves_nothing() {
        let json = r#"{"ok":true,"updates":{"checked":true,"moved":[],"security":0}}"#;
        let result = parse_check(&doc(json)).unwrap();
        assert!(result.updates.is_empty());
        assert_eq!(result.security, 0);
    }

    #[test]
    fn versions_compare_by_number_whatever_their_length() {
        assert_eq!(version_parts("45.12"), version_parts("45.12.0"));
        assert!(version_parts("45.12.1") > version_parts("45.12"));
        assert!(version_parts("45.10.0") > version_parts("45.9.0"));
        assert_eq!(version_parts("45.x"), None);
    }

    #[test]
    fn a_check_that_could_not_run_is_a_failure_with_kumas_reason() {
        // kumaOS docs/agents.md: checked false means error says why and
        // there is no moved list (#212)
        let json = r#"{"ok":true,"updates":{"checked":false,"source":"machine",
            "error":"Curl error (6): Couldn't resolve host name"}}"#;
        assert_eq!(
            parse_check(&doc(json)).unwrap_err(),
            "Curl error (6): Couldn't resolve host name"
        );
        let long = format!(
            r#"{{"ok":true,"updates":{{"checked":false,"error":"{}"}}}}"#,
            "x".repeat(2000)
        );
        assert!(
            parse_check(&doc(&long)).unwrap_err().ends_with("..."),
            "a long error is clipped"
        );
        let bare = r#"{"ok":true,"updates":{"checked":false}}"#;
        assert!(
            parse_check(&doc(bare))
                .unwrap_err()
                .contains("could not check")
        );
        // older kuma said nothing about checked on success
        let older = r#"{"ok":true,"updates":{"moved":[],"security":0}}"#;
        assert!(parse_check(&doc(older)).unwrap().updates.is_empty());
    }

    #[test]
    fn an_unsuccessful_check_is_an_error_not_an_empty_list() {
        // an empty list means "nothing moved"; a failed check means
        // nothing, and conflating them would hide a real batch
        assert!(parse_check(&doc(r#"{"ok":true}"#)).is_err());
        assert!(
            document(
                Some(1),
                r#"{"ok":false,"updates":{"moved":[],"security":0}}"#,
                ""
            )
            .is_err()
        );
        assert!(document(Some(0), "not json", "").is_err());
    }

    #[test]
    fn a_failure_carries_kumas_own_words() {
        // the document's error wins over the exit code
        let out =
            r#"{"ok":false,"error":"podman pull quay.io/fedora/fedora-bootc:45: no such host"}"#;
        assert_eq!(
            document(Some(1), out, "Error: something").unwrap_err(),
            "podman pull quay.io/fedora/fedora-bootc:45: no such host"
        );
        // no document: the last line of stderr, then the exit code
        assert_eq!(
            document(Some(1), "", "working...\nsudo: a terminal is required\n\n").unwrap_err(),
            "sudo: a terminal is required"
        );
        assert_eq!(document(Some(3), "", "").unwrap_err(), "kuma exited 3");
        assert_eq!(
            document(Some(124), "", "half a build").unwrap_err(),
            "kuma took too long and was stopped"
        );
        // a long error is clipped, not dropped
        let long = format!(r#"{{"ok":false,"error":"{}"}}"#, "x".repeat(2000));
        assert!(document(Some(1), &long, "").unwrap_err().len() < 500);
    }

    #[test]
    fn the_stand_in_sudo_never_asks() {
        // the stand-in passes -n and every argument through, unchanged;
        // a script that prints its arguments plays the real sudo
        let dir = std::env::temp_dir().join(format!("kuma-never-asks-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let real = dir.join("real-sudo");
        std::fs::write(&real, "#!/bin/sh\nprintf '[%s]' \"$@\"\n").unwrap();
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o700)).unwrap();
        let real = real.to_str().unwrap();
        let stand_in_dir = dir.join("never-asks");
        write_stand_in(&stand_in_dir, real).unwrap();
        // a program written a moment ago can be briefly "busy" while a
        // parallel test starts a process, so try a few times
        let run = || {
            Command::new(stand_in_dir.join("sudo"))
                .args(["bootc", "status", "--format", "json", "a b"])
                .output()
        };
        let mut out = run();
        for _ in 0..20 {
            match &out {
                Err(err) if err.raw_os_error() == Some(libc::ETXTBSY) => {
                    std::thread::sleep(std::time::Duration::from_millis(50));
                    out = run();
                }
                _ => break,
            }
        }
        let out = out.unwrap();
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            "[-n][bootc][status][--format][json][a b]"
        );
        // written again on the next start, over the old one
        write_stand_in(&stand_in_dir, real).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(stand_in(SUDO).contains("exec /usr/bin/sudo -n \"$@\""));
    }

    #[test]
    fn the_settings_waiting_for_an_update_read_in_words() {
        // the document kumaOS 45.16.0's docs/agents.md describes
        let doc: serde_json::Value = serde_json::from_str(
            r#"{"ok":true,"updates":{"checked":true,"moved":[],"security":0},
            "waiting":[
              {"setting":"system.locale","wants":"de_DE.UTF-8"},
              {"setting":"system.input_methods","wants":["japanese","korean"]},
              {"setting":"packages.flatpak_remotes","wants":{"orchard-rocks":"https://example.org/o.flatpakrepo"}},
              {"setting":"system.something_new","wants":true}
            ]}"#,
        )
        .unwrap();
        let words: Vec<(&str, String)> = parse_waiting(&doc)
            .into_iter()
            .map(|w| (w.label, w.value))
            .collect();
        assert_eq!(
            words,
            [
                ("Language", "German (de_DE)".to_string()),
                ("Typing", "Japanese, Korean".to_string()),
                ("App store", "orchard-rocks".to_string()),
                ("Other settings", "system.something_new".to_string()),
            ]
        );
        // a locale the installer doesn't list shows as its code
        assert_eq!(language_name("de_AT.UTF-8"), "de_AT");
        // null: the file leaves out something the system has
        let back: serde_json::Value = serde_json::from_str(
            r#"{"waiting":[{"setting":"system.locale","wants":null},
              {"setting":"system.input_methods","wants":null}]}"#,
        )
        .unwrap();
        let values: Vec<String> = parse_waiting(&back).into_iter().map(|w| w.value).collect();
        assert_eq!(values, ["English (US), the default", "No other languages"]);
        // an older kuma says nothing, and nothing is waiting
        let older: serde_json::Value =
            serde_json::from_str(r#"{"ok":true,"updates":{"moved":[]}}"#).unwrap();
        assert!(parse_waiting(&older).is_empty());
    }

    #[test]
    fn a_staged_update_that_only_adds_settings_waits_for_the_restart() {
        let mut state = UpdatesState {
            staged: Some(Staged {
                job: Job::Fedora,
                version: None,
            }),
            waiting: vec![WaitingSetting {
                label: "Language",
                value: "German (de_DE)".to_string(),
            }],
            ..Default::default()
        };
        // no packages moved, but the language is still waiting: the
        // restart that adds it hasn't happened
        assert!(!state.fedora_staged_applied());
        state.waiting.clear();
        assert!(state.fedora_staged_applied());
        // settings count on the bar with everything else
        state.waiting.push(WaitingSetting {
            label: "Typing",
            value: "Korean".to_string(),
        });
        assert_eq!(state.pending_count(), 1);
    }

    #[test]
    fn the_release_check_parses_each_lane_and_verdict() {
        // lifted from a live `kuma upgrade --check --json` on a computer
        // built here, then varied
        let delta = r#"{"actions":[],"check":true,"current":true,"lane":"delta","ok":true,
            "origin":"ghcr.io/letdown2491/kuma:niri",
            "release":{"digest":"sha256:daab","version":"45.9.0"},
            "running":{"digest":"sha256:7fc2","version":"45.9.0"},"status":"current"}"#;
        assert_eq!(
            parse_release(&doc(delta)).unwrap(),
            ReleaseCheck {
                lane: Lane::Delta,
                status: ReleaseStatus::Current,
                running: Some("45.9.0".into()),
                latest: Some("45.9.0".into()),
            }
        );
        let fetch = r#"{"check":true,"current":false,"lane":"fetch","ok":true,
            "release":{"digest":"sha256:1","version":"45.10.0"},
            "running":{"digest":"sha256:2","version":"45.9.0"},"status":"behind"}"#;
        let fetch = parse_release(&doc(fetch)).unwrap();
        assert_eq!(
            (fetch.lane, fetch.status),
            (Lane::Fetch, ReleaseStatus::Behind)
        );
        assert_eq!(fetch.latest.as_deref(), Some("45.10.0"));
        let unknown =
            r#"{"lane":"delta","status":"unknown","release":{"version":null},"running":{}}"#;
        let unknown = parse_release(&doc(unknown)).unwrap();
        assert_eq!(unknown.status, ReleaseStatus::Unknown);
        assert_eq!(unknown.latest, None);
        // a computer with no published release, from kuma 45.11.0 on
        // (the shape in kumaOS 83774f8: no status, one action)
        let none = r#"{"ok":true,"check":true,"lane":"none",
            "actions":[{"rel":"update","cmd":"kuma update","why":"x"}]}"#;
        assert_eq!(release_answer(&doc(none)), Ok(ReleaseAnswer::NotOffered));
        assert!(matches!(
            release_answer(&doc(r#"{"lane":"fetch","status":"current"}"#)),
            Ok(ReleaseAnswer::Checked(_))
        ));
        // kuma 45.12.0 on a computer built here: "unknown", yet both
        // versions are named, and they say a release is out (live)
        let named = r#"{"actions":[{"cmd":"kuma upgrade --yes","rel":"upgrade","why":"x"}],"check":true,
            "current":false,"lane":"delta","ok":true,"origin":"ghcr.io/letdown2491/kuma:niri",
            "release":{"digest":"sha256:bea8","version":"45.12.0"},
            "running":{"digest":"sha256:1925","version":"45.11.0"},"status":"unknown"}"#;
        assert_eq!(
            parse_release(&doc(named)).unwrap().status,
            ReleaseStatus::Behind
        );
        let same = named.replace("45.11.0", "45.12.0");
        assert_eq!(
            parse_release(&doc(&same)).unwrap().status,
            ReleaseStatus::Current
        );
        // 45.9.0 is older than 45.10.0, by number, not by text
        let older = named.replace("45.11.0", "45.9.0");
        assert_eq!(
            parse_release(&doc(&older)).unwrap().status,
            ReleaseStatus::Behind
        );
        let odd = named.replace("45.11.0", "45.11.0-dev");
        assert_eq!(
            parse_release(&doc(&odd)).unwrap().status,
            ReleaseStatus::Unknown
        );
        // a verdict this shell does not know claims nothing
        let newer = r#"{"lane":"fetch","status":"sideways"}"#;
        assert_eq!(
            parse_release(&doc(newer)).unwrap().status,
            ReleaseStatus::Unknown
        );
        assert!(parse_release(&doc(r#"{"lane":"teleport","status":"current"}"#)).is_err());
    }

    #[test]
    fn a_computer_without_a_published_release_is_not_an_error() {
        // kuma's exact words for a computer with no desktop
        let err = "a headless machine has no release to upgrade to: no published image tier \
                   exists for it. `kuma update` rebuilds from the declaration.";
        assert!(no_release_for_this_computer(err));
        assert!(!no_release_for_this_computer(
            "skopeo inspect exited with 1: timeout"
        ));
    }

    #[test]
    fn each_kuma_shows_its_steps() {
        let step = |line: &str| step_text(line);
        // kumaOS#158's progress lines show their words
        assert_eq!(
            step(r#"{"progress":"Downloading the release (45.11.0)..."}"#).as_deref(),
            Some("Downloading the release (45.11.0)...")
        );
        assert_eq!(step(r#"{"progress":"  "}"#), None);
        assert_eq!(
            step(r#"{"progress":"Two\nlines"}"#).as_deref(),
            Some("Two lines")
        );
        assert_eq!(step(r#"{"other":"x"}"#), None);
        assert_eq!(step("{not json"), None);
        // podman and bootc
        assert!(step("STEP 3/7: RUN dnf install").is_some());
        assert!(step("COMMIT localhost/kuma:latest").is_some());
        assert!(step("--> 1a2b3c").is_some());
        assert!(step("Fetching ostree chunk sha256:1 (40 MB)").is_some());
        // kuma 45.10.0's notes, all three now
        assert!(step("Pulling the release image (45.10.0)...").is_some());
        assert!(step("Building the upgrade image...").is_some());
        assert!(step("Staging the upgrade image...").is_some());
        // anything else stays out of the panel, including sentences,
        // which can change in any release
        assert_eq!(step("Copying blob sha256:1"), None);
        assert_eq!(step("Setting it to start on the next restart..."), None);
        assert_eq!(step("Error: bootc upgrade exited with 1"), None);
        // a failure's reason reads as words, not JSON
        assert_eq!(
            progress_note(r#"{"progress":"Building your upgraded system..."}"#).as_deref(),
            Some("Building your upgraded system...")
        );
    }

    #[test]
    fn an_action_says_whether_a_restart_would_do_anything() {
        // `kuma upgrade --yes --json` with something staged
        let staged =
            r#"{"ok":true,"staged":true,"version":"45.10.0","digest":"sha256:1","actions":[]}"#;
        assert_eq!(
            action_outcome(Some(0), staged, ""),
            ApplyOutcome::Staged {
                version: Some("45.10.0".into())
            }
        );
        // `kuma update --yes --json` that built the same image
        let same = r#"{"ok":true,"staged":false,"up_to_date":true,"tag":"latest","actions":[]}"#;
        assert_eq!(action_outcome(Some(0), same, ""), ApplyOutcome::NothingNew);
        // `kuma upgrade --yes --json` with nothing newer
        let current = r#"{"ok":true,"staged":false,"current":true,"origin":"x","actions":[]}"#;
        assert_eq!(
            action_outcome(Some(0), current, ""),
            ApplyOutcome::NothingNew
        );
        // a dismissed password card never ran anything
        assert_eq!(action_outcome(Some(126), "", ""), ApplyOutcome::Cancelled);
        assert_eq!(action_outcome(Some(127), "", ""), ApplyOutcome::Cancelled);
        // a failure carries kuma's words
        let failed = r#"{"ok":false,"error":"bootc upgrade exited with 1: signature rejected"}"#;
        assert_eq!(
            action_outcome(Some(1), failed, "Error: bootc upgrade"),
            ApplyOutcome::Failed("bootc upgrade exited with 1: signature rejected".into())
        );
    }

    #[test]
    fn only_a_computer_built_here_skips_the_warning() {
        let mut state = UpdatesState::default();
        // not known yet: ask, since the move is hard to undo
        assert!(state.fedora_needs_confirm());
        let check = |lane| ReleaseCheck {
            lane,
            status: ReleaseStatus::Current,
            running: None,
            latest: None,
        };
        state.release = Some(check(Lane::Fetch));
        assert!(state.fedora_needs_confirm());
        state.release = Some(check(Lane::Delta));
        assert!(!state.fedora_needs_confirm());
        // no published image for this computer: nothing to move off
        state.release = None;
        state.releases_offered = false;
        assert!(!state.fedora_needs_confirm());
    }

    #[test]
    fn the_staged_flag_round_trips_and_retires() {
        // no tempfile dependency, so the tests build their own path
        let path = std::env::temp_dir().join(format!("kuma-updates-flag-{}", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let release = Staged {
            job: Job::Release,
            version: Some("45.10.0".into()),
        };

        // no file: nothing to restore
        assert_eq!(read_staged_at(&path), None);
        assert_eq!(restore_decision(read_staged_at(&path), "boot-a"), None);

        // a staged result survives a shell restart on the same boot
        persist_staged_at(&path, "boot-a", &release);
        assert_eq!(
            restore_decision(read_staged_at(&path), "boot-a"),
            Some(release.clone())
        );

        // a restart is the event that retires it
        assert_eq!(restore_decision(read_staged_at(&path), "boot-b"), None);

        // a file from before #163 was a Fedora update
        std::fs::write(&path, "staged = true\nboot_id = \"boot-a\"\n").unwrap();
        assert_eq!(
            restore_decision(read_staged_at(&path), "boot-a"),
            Some(Staged {
                job: Job::Fedora,
                version: None
            })
        );

        // junk in the file restores nothing and does not panic
        std::fs::write(&path, "staged = false\nboot_id = \"boot-a\"\n").unwrap();
        assert_eq!(read_staged_at(&path), None);
        std::fs::write(&path, "not toml at all").unwrap();
        assert_eq!(read_staged_at(&path), None);

        // clearing a file that is not there is quiet
        clear_staged_at(&path);
        clear_staged_at(&path);
        assert_eq!(read_staged_at(&path), None);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn an_unknown_boot_never_restores_the_flag() {
        // a stored flag plus no way to know this boot: the flag
        // retires, it does not stick forever
        let staged = Staged {
            job: Job::Fedora,
            version: None,
        };
        assert_eq!(
            restore_decision(Some((String::new(), staged.clone())), ""),
            None
        );
        assert_eq!(restore_decision(Some(("boot-a".into(), staged)), ""), None);
    }
}
