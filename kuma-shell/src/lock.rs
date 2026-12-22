//! The lock screen: opaque, wallpaper-backed surfaces on every output,
//! one shared password field, and PAM authentication (pam-client2,
//! greetd's own lineage). Triggered by logind's session `Lock` signal, so
//! `loginctl lock-session` is the universal keybind, by the idle timeout,
//! and by sleep.
//!
//! The compositor holds the lock (ext-session-lock-v1): it hides
//! everything else, blocks its own shortcuts, covers new outputs, and
//! stays locked if the shell dies. The next shell then takes the lock
//! over ([`resume`]). Without that protocol, or if the lock is refused,
//! the surfaces are ordinary windows, which are easier to get around but
//! better than no lock.

use std::ffi::{CStr, CString};
use std::future::Future;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use futures_lite::StreamExt;
use gpui::{
    App, AppContext, Context, DisplayId, Entity, FocusHandle, Focusable, FontWeight, KeyDownEvent,
    ObjectFit, Render, RenderImage, SessionLockEvent, SharedString, Window,
    WindowBackgroundAppearance, WindowHandle, WindowKind, WindowOptions, black, div, img,
    layer_shell::KeyboardInteractivity, prelude::*, px, relative, rgb, rgba,
};
use smol::channel::{Receiver, Sender, bounded, unbounded};
use zeroize::Zeroize;

use kuma_platform::color::contrast;
use kuma_platform::design::{
    MIN_CONTRAST, RADIUS_CONTROL, SPACE_LG, SPACE_MD, SPACE_SM, SPACE_XS, TEXT_HEADING, TEXT_TITLE,
};

use crate::auth_ui::{icon, password_field, status_line};
use crate::fingerprint;
use crate::imaging;
use crate::settings::Settings;

/// The PAM service chain, first that starts wins: a distro-provided
/// `kuma-lock` (someday), swaylock's (if installed), vlock's (on kumaOS
/// today: auth ← system-auth, account permit; a locker's shape, no
/// session modules).
const PAM_SERVICES: [&str; 3] = ["kuma-lock", "swaylock", "vlock"];

/// The PAM conversation for an unlock attempt: the pre-typed password
/// answers the password prompt. pam_fprintd's finger prompts (which
/// arrive as secret questions and ignore their answers) get an empty
/// string instead, so the typed password never rides into a prompt
/// nobody reads. Anything PAM wants asked interactively (a re-prompt)
/// is refused; a second secret question gets an empty answer
/// (`fingerprint::takes_password`).
struct PasswordConversation {
    /// The typed password as PAM wants it: scrubbed when the
    /// conversation drops, not left in freed heap (see Drop).
    password: CString,
    /// Whether the password has been given in this exchange.
    answered: bool,
}

impl pam_client2::ConversationHandler for PasswordConversation {
    fn prompt_echo_on(&mut self, _prompt: &CStr) -> Result<CString, pam_client2::ErrorCode> {
        Err(pam_client2::ErrorCode::CONV_ERR)
    }

    fn prompt_echo_off(&mut self, prompt: &CStr) -> Result<CString, pam_client2::ErrorCode> {
        // pam_fprintd's status prompt ignores its answer, and a second
        // secret has none: neither gets the password
        if fingerprint::takes_password(&prompt.to_string_lossy(), false, &mut self.answered) {
            Ok(self.password.clone())
        } else {
            Ok(CString::default())
        }
    }

    fn text_info(&mut self, msg: &CStr) {
        log::info!("pam says: {}", msg.to_string_lossy());
    }

    fn error_msg(&mut self, msg: &CStr) {
        log::warn!("pam says: {}", msg.to_string_lossy());
    }
}

impl Drop for PasswordConversation {
    fn drop(&mut self) {
        // zeroize has no CString impl: consume it into bytes and scrub
        // what was the password before the buffer goes back to the heap
        let mut bytes = std::mem::take(&mut self.password).into_bytes();
        bytes.zeroize();
    }
}

/// Where Linux-PAM looks for a service. The first file found is the one
/// it uses.
pub(crate) const PAM_DIRS: [&str; 2] = ["/etc/pam.d", "/usr/lib/pam.d"];

/// Whether the <service> file PAM would use is usable. A missing file is skipped (the
/// `other` policy rejects, see authenticate), and so is an existing file
/// with no applicable `auth` rules: an empty stack does not reject, it
/// succeeds having run nothing, so a truncated deploy (a zero-length file
/// from a failed swap, an editor saving only comments) must read as
/// missing, never as a chain that unlocks on anything.
fn service_has_auth_stack(service: &str) -> bool {
    auth_stack_in(&PAM_DIRS.map(Path::new), service)
}

/// An empty /etc file hides a good /usr/lib one from PAM, so it must hide
/// it here too. So must one that cannot be read.
fn auth_stack_in(dirs: &[&Path], service: &str) -> bool {
    for dir in dirs {
        match std::fs::read_to_string(dir.join(service)) {
            Ok(text) => return has_auth_stack(&text),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return false,
        }
    }
    false
}

/// The services for a touch, best first. `kuma-lock-touch` always uses
/// the reader and does not count failed touches toward a lockout.
/// `fingerprint-auth` uses the reader only with authselect's
/// `with-fingerprint` on, and with `with-faillock` too it counts them.
const TOUCH_SERVICES: [&str; 2] = ["kuma-lock-touch", "fingerprint-auth"];

/// Run one touch attempt on the first usable service. Its answer is
/// final: a failure never reaches the second one.
fn touch_once(
    usable: impl Fn(&str) -> bool,
    attempt: impl FnOnce(&str) -> Result<(), AuthError>,
) -> Result<(), AuthError> {
    match TOUCH_SERVICES.into_iter().find(|service| usable(service)) {
        Some(service) => attempt(service),
        None => Err(AuthError::Systemic("no fingerprint PAM service".into())),
    }
}

/// How long to wait before the next touch attempt. One that never asked
/// for a finger did not use the reader: its stack has none, or rejected
/// the account first. Asking again soon changes nothing and may count
/// toward a lockout, so those wait longer each time.
#[derive(Default)]
struct TouchWaits {
    /// attempts in a row that never asked for a finger
    unasked: usize,
}

impl TouchWaits {
    const WAITS: [Duration; 4] = [
        Duration::from_secs(5),
        Duration::from_secs(10),
        Duration::from_secs(30),
        Duration::from_secs(60),
    ];

    fn next(&mut self, asked: bool) -> Duration {
        if asked {
            self.unasked = 0;
            return Self::WAITS[0];
        }
        let wait = Self::WAITS[self.unasked.min(Self::WAITS.len() - 1)];
        self.unasked += 1;
        wait
    }

    /// Wait before the next attempt. Waking from sleep starts the waits
    /// again, cutting a long one short.
    async fn pause<T: Future<Output = ()>>(
        &mut self,
        asked: bool,
        wakes: &Receiver<()>,
        timer: impl Fn(Duration) -> T,
    ) {
        let wait = self.next(asked);
        let woke = smol::future::or(
            async {
                match wakes.recv().await {
                    Ok(()) => true,
                    // this lock is over, so no wake is coming
                    Err(_) => std::future::pending().await,
                }
            },
            async {
                timer(wait).await;
                false
            },
        )
        .await;
        if woke {
            self.unasked = 0;
            timer(Self::WAITS[0]).await;
        }
    }
}

/// The PAM chain for a password attempt. The authselect password-only
/// stack (`password-auth`: pam_unix and friends, no pam_fprintd) is the
/// whole chain when the distro ships it: an enrollment puts
/// pam_fprintd first in system-auth, which kuma-lock includes, and a
/// typed password would then hold for the sensor's ~30 s no-touch
/// timeout before the password prompt ever ran. password-auth carries
/// the same policy minus the fingerprint module, so the password path
/// stays instant whether or not a finger is enrolled. Without it, the
/// distro chain stands, unchanged.
fn password_chain() -> Vec<&'static str> {
    if service_has_auth_stack("password-auth") {
        return vec!["password-auth"];
    }
    PAM_SERVICES.to_vec()
}

/// Whether any line names an `auth` rule: a non-comment line whose first
/// field is `auth` (leading whitespace is PAM-legal).
fn has_auth_stack(text: &str) -> bool {
    text.lines().any(|line| {
        let line = line.trim();
        !line.starts_with('#') && line.split_whitespace().next() == Some("auth")
    })
}

/// One unlock attempt, on a blocking thread: start the first service in
/// the chain, authenticate, validate the account.
fn authenticate(user: &str, mut password: String) -> Result<(), AuthError> {
    // every road out leaves the original scrubbed: PAM's copy rides the
    // conversation (Drop-scrubbed), and the wrapper scrubs the original
    // on the NUL-byte path and the no-service path alike
    let result = authenticate_chain(user, &password);
    password.zeroize();
    result
}

fn authenticate_chain(user: &str, password: &str) -> Result<(), AuthError> {
    let mut last = None;
    for service in password_chain() {
        // Linux-PAM defers reading a service's stack to the first call and,
        // when /etc/pam.d/<service> is missing, answers from the `other`
        // policy (pam_deny here). That rejects every password exactly like
        // a wrong one would, and pam_start succeeds regardless, so the only
        // way the chain reaches the first installed service is to skip the
        // ones that aren't on disk (kuma-lock and swaylock on kumaOS).
        if !service_has_auth_stack(service) {
            continue;
        }
        let conversation = PasswordConversation {
            password: CString::new(password.as_bytes())
                .map_err(|_| AuthError::Systemic("the password holds a NUL byte".into()))?,
            answered: false,
        };
        match pam_client2::Context::new(service, Some(user), conversation) {
            Ok(mut context) => {
                // A real stack's answer is final: wrong password, expired
                // account, whatever; falling through would just repeat
                // the deny in the next service.
                context
                    .authenticate(pam_client2::Flag::NONE)
                    .map_err(|err| classify_pam(&err))?;
                context
                    .acct_mgmt(pam_client2::Flag::NONE)
                    .map_err(|err| classify_pam(&err))?;
                return Ok(());
            }
            Err(err) => last = Some(err),
        }
    }
    Err(AuthError::Systemic(match last {
        Some(err) => format!("no PAM service in the chain starts: {err}"),
        None => "no PAM service in the chain is installed".to_string(),
    }))
}

/// The fingerprint attempt's conversation, in the helper. Each line is
/// relayed ("place your finger...") and each secret question is answered
/// empty: pam_fprintd ignores the answer, and there is no password to
/// give anything else.
struct FingerConversation<F: FnMut(&str)> {
    relay: F,
}

impl<F: FnMut(&str)> pam_client2::ConversationHandler for FingerConversation<F> {
    fn prompt_echo_on(&mut self, _prompt: &CStr) -> Result<CString, pam_client2::ErrorCode> {
        Err(pam_client2::ErrorCode::CONV_ERR)
    }

    fn prompt_echo_off(&mut self, prompt: &CStr) -> Result<CString, pam_client2::ErrorCode> {
        (self.relay)(&prompt.to_string_lossy());
        Ok(CString::default())
    }

    fn text_info(&mut self, msg: &CStr) {
        (self.relay)(&msg.to_string_lossy());
    }

    fn error_msg(&mut self, msg: &CStr) {
        (self.relay)(&msg.to_string_lossy());
    }
}

/// One fingerprint attempt: a touch succeeds, a no-touch ends at the
/// daemon's ~30 s timeout, and both validate the account like a password
/// attempt would. Without a service for it (see [`TOUCH_SERVICES`]) there
/// is no fingerprint path. Only the helper may call this, since
/// pam_fprintd leaks an open file each time (see [`crate::touch_check`]).
pub(crate) fn authenticate_fingerprint(
    user: &str,
    relay: impl FnMut(&str),
) -> Result<(), AuthError> {
    touch_once(service_has_auth_stack, |service| {
        let conversation = FingerConversation { relay };
        let mut context = pam_client2::Context::new(service, Some(user), conversation)
            .map_err(|err| classify_pam(&err))?;
        context
            .authenticate(pam_client2::Flag::NONE)
            .map_err(|err| classify_pam(&err))?;
        context
            .acct_mgmt(pam_client2::Flag::NONE)
            .map_err(|err| classify_pam(&err))?;
        Ok(())
    })
}

/// What a failed attempt means: the two read differently on the lock
/// surface, because one is the user's typo and the other is a machine
/// to fix. A broken PAM config must not look like a wrong password at
/// the worst possible moment (locked out, retrying a correct password
/// forever).
#[derive(Debug, Clone)]
pub(crate) enum AuthError {
    /// PAM said no: the ordinary case, the terse line.
    Rejected,
    /// PAM failed some other way (service, account, module): the
    /// machine's own text is the honest answer.
    Systemic(String),
}

impl AuthError {
    /// The line the lock surface shows: PAM's own description for the
    /// machine's failures, the terse conventional one for a rejection.
    fn surface_text(&self) -> String {
        match self {
            AuthError::Rejected => "Wrong password. Try again.".to_string(),
            AuthError::Systemic(description) => {
                let description = description.trim();
                if description.is_empty() {
                    "authentication is failing (see the journal)".to_string()
                } else {
                    description.to_string()
                }
            }
        }
    }
}

/// A PAM rejection is the password's answer; anything else is the
/// machine's.
fn classify_pam(err: &pam_client2::Error) -> AuthError {
    match err.code() {
        pam_client2::ErrorCode::AUTH_ERR | pam_client2::ErrorCode::PERM_DENIED => {
            AuthError::Rejected
        }
        _ => AuthError::Systemic(
            err.message()
                .map(str::to_string)
                .unwrap_or_else(|| err.to_string()),
        ),
    }
}

/// What an auth surface's message line carries: the exchange's status
/// (the fingerprint reader talking: "place your finger...", "timed
/// out") or a failure of the attempt itself. The styling differs on
/// the lock screen and the polkit card: status never wears the red.
#[derive(Clone, Debug, PartialEq)]
pub enum AuthNote {
    Status(SharedString),
    Failure(SharedString),
}

/// What holds the lock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Hold {
    Nothing,
    /// The compositor was asked, and has not answered yet.
    Requested,
    /// The compositor.
    Session,
    /// Only the surfaces, as ordinary windows.
    Windows,
}

impl Hold {
    /// Whether surfaces belong to a session lock, and not to layer-shell.
    fn is_session(self) -> bool {
        matches!(self, Hold::Requested | Hold::Session)
    }
}

/// The whole lock state: locked or not, the shared password field, one
/// surface per display, the decoded wallpaper. Views observe this; key
/// events from whichever surface has the keyboard all feed into it.
pub struct LockState {
    locked: bool,
    hold: Hold,
    /// Unlocked before the compositor answered. It may not be told until
    /// it has, so the unlock waits for it.
    unlock_pending: bool,
    /// Which lock this is, so an earlier one's events are not taken for
    /// its own.
    generation: u64,
    password: String,
    /// All of the password is selected (Ctrl+A): the next key replaces it.
    password_selected: bool,
    /// Set while a PAM attempt is in flight: the field shows "checking".
    busy: bool,
    /// The last attempt's failure, or the fingerprint listener's status.
    message: Option<AuthNote>,
    /// Set while a touch on the fingerprint reader would unlock.
    reader_waiting: bool,
    /// Counts locks, so a fingerprint loop ends with its own.
    touch_lock: u64,
    /// Tells the fingerprint loop the machine woke from sleep.
    touch_wake: Option<Sender<()>>,
    /// Ends the running fingerprint check when dropped.
    touch_stop: Option<crate::touch_check::Stop>,
    /// Whose password it is.
    name: SharedString,
    wallpaper: Option<Arc<RenderImage>>,
    /// How much the wallpaper is darkened, from 0 to 1.
    dim: f32,
    wallpaper_path: Option<std::path::PathBuf>,
    surfaces: Vec<(DisplayId, WindowHandle<LockView>)>,
    settings: Entity<Settings>,
}

impl LockState {
    pub fn new(settings: Entity<Settings>) -> Self {
        Self {
            locked: false,
            hold: Hold::Nothing,
            unlock_pending: false,
            generation: 0,
            password: String::new(),
            password_selected: false,
            busy: false,
            message: None,
            reader_waiting: false,
            touch_lock: 0,
            touch_wake: None,
            touch_stop: None,
            name: SharedString::default(),
            wallpaper: None,
            dim: MIN_DIM,
            wallpaper_path: None,
            surfaces: Vec::new(),
            settings,
        }
    }

    pub fn is_locked(&self) -> bool {
        self.locked
    }

    pub fn lock(&mut self, cx: &mut Context<Self>) {
        if self.locked {
            return;
        }
        self.locked = true;
        self.password.zeroize();
        self.busy = false;
        self.message = None;
        self.reader_waiting = false;
        let passwd = std::fs::read_to_string("/etc/passwd").unwrap_or_default();
        self.name = display_name(&passwd, &fingerprint::current_user()).into();
        cx.notify();

        // under the lock surfaces nothing else should be open
        crate::panel::close_panels(cx);

        // the wallpaper the user set, decoded off-thread; the surfaces
        // show a dark base until it lands
        let path = self.settings.read(cx).background.current_path();
        if self.wallpaper_path.as_deref() != Some(path.as_path()) {
            self.wallpaper = None;
            self.dim = MIN_DIM;
            self.wallpaper_path = Some(path.clone());
            cx.spawn(async move |this, cx| {
                let text = crate::theme::current().text;
                let decoded = cx
                    .background_spawn(async move {
                        let image = imaging::decode_file(&path)?;
                        let dim = dim_for(brightness(image.as_bytes(0)?), text);
                        Some((Arc::new(image), dim))
                    })
                    .await;
                let _ = this.update(cx, |this, cx| {
                    if let Some((image, dim)) = decoded {
                        this.wallpaper = Some(image);
                        this.dim = dim;
                    }
                    cx.notify();
                });
            })
            .detach();
        }

        // the lock clock ticks while locked (minute-precision, checked
        // often enough to never be a minute stale)
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_secs(10))
                    .await;
                let alive = this
                    .update(cx, |this, cx| {
                        if this.locked {
                            cx.notify();
                            true
                        } else {
                            false
                        }
                    })
                    .unwrap_or(false);
                if !alive {
                    break;
                }
            }
        })
        .detach();

        // the fingerprint loop: while locked, keep a verify running so a
        // touch unlocks, the way a typed password does beside it
        // (separate services, separate conversations, first success
        // wins, and unlocking ends the check). Each attempt runs in a
        // helper process (see touch_check). Started only when a
        // reader exists and prints are enrolled for this user. An
        // attempt that asked for a finger usually ended at the daemon's
        // ~30 s no-touch timeout, and the loop re-arms after a pause.
        // One that never asked waits longer each time (TouchWaits).
        self.touch_lock += 1;
        let lock = self.touch_lock;
        let (wake_tx, wakes) = bounded::<()>(1);
        self.touch_wake = Some(wake_tx);
        cx.spawn(async move |this, cx| {
            // this lock, not a later one: a pause can outlast an unlock
            let holds = move |this: &Self| this.locked && this.touch_lock == lock;
            let mut waits = TouchWaits::default();
            let user = fingerprint::current_user();
            if user.is_empty() {
                return;
            }
            let user_for_probe = user.clone();
            let usable = cx
                .background_spawn(async move { fingerprint::available(&user_for_probe) })
                .await;
            if !usable || !this.update(cx, |this, _| holds(this)).unwrap_or(false) {
                return;
            }
            'attempts: loop {
                // a check that another lock or a password prompt started
                // may still have the reader
                let reader = loop {
                    if let Some(reader) = fingerprint::ReaderUse::try_start() {
                        break reader;
                    }
                    cx.background_executor()
                        .timer(fingerprint::READER_POLL)
                        .await;
                    if !this.update(cx, |this, _| holds(this)).unwrap_or(false) {
                        break 'attempts;
                    }
                };
                let started = cx
                    .background_spawn(async { crate::touch_check::start() })
                    .await;
                let (note_tx, note_rx) = smol::channel::unbounded::<String>();
                let asked = Arc::new(AtomicBool::new(false));
                let saw = asked.clone();
                let started = started.map(|(check, stop)| {
                    // if the lock ended meanwhile, this drops `stop`,
                    // which ends the check
                    let _ = this.update(cx, |this, _| {
                        if holds(this) {
                            this.touch_stop = Some(stop);
                        }
                    });
                    check
                });
                let attempt = cx.background_spawn(async move {
                    let result = match started {
                        Ok(check) => check.wait(|text| {
                            if fingerprint::finger_prompt(&text) {
                                saw.store(true, Ordering::Relaxed);
                            }
                            let _ = note_tx.try_send(text);
                        }),
                        Err(err) => Err(AuthError::Systemic(format!(
                            "the fingerprint check did not start: {err}"
                        ))),
                    };
                    drop(reader);
                    result
                });
                // the module's finger prompts land on the surface while
                // the attempt runs ("place your finger on the
                // fingerprint reader"); only while locked, so a password
                // win mid-attempt leaves nothing stale behind. The relay
                // ends when the attempt drops its sender.
                let relay_this = this.clone();
                cx.spawn(async move |cx| {
                    while let Ok(text) = note_rx.recv().await {
                        let _ = relay_this.update(cx, |this, cx| {
                            if !holds(this) {
                                return;
                            }
                            this.reader_waiting = fingerprint::waiting(&text);
                            if !this.reader_waiting {
                                this.message = Some(AuthNote::Status(text.into()));
                            } else if matches!(this.message, Some(AuthNote::Status(_))) {
                                this.message = None;
                            }
                            cx.notify();
                        });
                    }
                })
                .detach();
                let result = attempt.await;
                let (still_locked, verified) = this
                    .update(cx, |this, cx| {
                        if holds(this) {
                            this.reader_waiting = false;
                            cx.notify();
                        }
                        (holds(this), result.is_ok())
                    })
                    .unwrap_or((false, false));
                if verified && still_locked {
                    // the finger verified: same road a typed password
                    // takes home
                    this.update(cx, |this, cx| this.unlock(cx)).ok();
                    break;
                }
                if !still_locked {
                    break;
                }
                // a rejection (timed out, or the prints vanished under
                // us): the last relayed note stays honest on the
                // surface; pause, then guard again
                log::info!("fingerprint attempt ended: {result:?}");
                let executor = cx.background_executor().clone();
                waits
                    .pause(asked.load(Ordering::Relaxed), &wakes, |wait| {
                        executor.timer(wait)
                    })
                    .await;
                if !this.update(cx, |this, _| holds(this)).unwrap_or(false) {
                    break;
                }
            }
        })
        .detach();
    }

    pub fn unlock(&mut self, cx: &mut Context<Self>) {
        if !self.locked {
            return;
        }
        if self.hold == Hold::Requested {
            self.unlock_pending = true;
            return;
        }
        if self.hold == Hold::Session && !cx.unlock_session() {
            log::warn!("the compositor had already ended the session lock");
        }
        log::info!("the session is unlocked");
        // after the unlock: a crash in between only locks again
        crate::lock_record::clear();
        self.hold = Hold::Nothing;
        self.unlock_pending = false;
        self.locked = false;
        self.touch_wake = None;
        self.touch_stop = None;
        self.password.zeroize();
        self.busy = false;
        self.message = None;
        // hold nothing while unlocked: the decoded wallpaper is an 8-33 MB
        // Arc nobody looks at between lock cycles; the next lock re-decodes
        // off-thread (its atlas tiles died with the lock surfaces anyway)
        self.wallpaper = None;
        self.wallpaper_path = None;
        cx.notify();
        self.close_surfaces(cx);
    }

    fn close_surfaces(&mut self, cx: &mut Context<Self>) {
        for (_, handle) in std::mem::take(&mut self.surfaces) {
            crate::panel::defer_close(
                Box::new(move |cx| {
                    if let Err(err) = handle.update(cx, |_, window, _| window.remove_window()) {
                        log::error!("closing lock surface failed: {err:#}");
                    }
                }),
                cx,
            );
        }
    }

    /// Key routing from whichever lock surface holds the keyboard.
    fn handle_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let keystroke = &event.keystroke;
        // any key drops a selection; only typing::edit keeps or makes one
        let mut selected = std::mem::take(&mut self.password_selected);
        match keystroke.key.as_str() {
            "enter" => self.attempt(cx),
            // everything else: the field's own keys. Pasting is allowed, as
            // a lock screen already trusts the session's clipboard as far
            // as it trusts its keyboard.
            _ => {
                let edited = crate::typing::edit(&mut self.password, &mut selected, keystroke, cx);
                self.password_selected = selected;
                if edited {
                    self.message = None;
                    cx.notify();
                }
            }
        }
    }

    fn attempt(&mut self, cx: &mut Context<Self>) {
        if self.busy || self.password.is_empty() {
            return;
        }
        let user = fingerprint::current_user();
        if user.is_empty() {
            self.message = Some(AuthNote::Failure("There is no user to unlock for.".into()));
            cx.notify();
            return;
        }
        let password = std::mem::take(&mut self.password);
        self.busy = true;
        self.message = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { authenticate(&user, password) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.busy = false;
                match result {
                    Ok(()) => this.unlock(cx),
                    Err(err) => {
                        // the journal keeps the whole case; the surface
                        // shows the honest line (a rejection reads as
                        // one, a machine failure says what broke)
                        log::info!("unlock attempt failed: {err:?}");
                        this.message = Some(AuthNote::Failure(err.surface_text().into()));
                        this.password.zeroize();
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }
}

/// One lock surface on one display: the user's wallpaper (darkened), a
/// big clock, the date, and the shared password field.
pub struct LockView {
    state: Entity<LockState>,
    focus_handle: FocusHandle,
}

impl LockView {
    fn new(state: Entity<LockState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.observe(&state, |_, _, cx| cx.notify()).detach();
        let focus_handle = cx.focus_handle();
        focus_handle.focus(window, cx);
        Self {
            state,
            focus_handle,
        }
    }
}

impl Focusable for LockView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for LockView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let state = self.state.read(cx);
        let password_len = state.password.chars().count();
        let password_selected = state.password_selected;
        let busy = state.busy;
        let message = state.message.clone();
        let wallpaper = state.wallpaper.clone();
        let caps_on = window.capslock().on;

        let now = crate::clock::now();
        let time = crate::clock::time_label(&now, state.settings.read(cx).clock.twelve_hour);
        let date = now.strftime("%A, %B %e").to_string();

        let theme = crate::theme::current();
        let name = state.name.clone();
        let dim = state.dim;
        let failed = matches!(message, Some(AuthNote::Failure(_)));
        let reader_waiting = state.reader_waiting && !busy && password_len == 0;
        let status = crate::auth_ui::status(message.as_ref(), caps_on, reader_waiting);
        let ready = password_len > 0 && !busy;
        let unlock = div()
            .id("lock-unlock")
            .size(px(36.))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(RADIUS_CONTROL))
            .bg(rgb(if ready { theme.accent } else { theme.surface }))
            .when(ready, |button| {
                let state = self.state.clone();
                button
                    .cursor_pointer()
                    .on_click(move |_, _, cx| state.update(cx, |state, cx| state.attempt(cx)))
            })
            .child(icon(
                "icons/arrow-right.svg",
                18.,
                if ready {
                    theme.accent_text
                } else {
                    theme.text_dim
                },
            ));

        // each part has its own place, so a message never moves the rest
        let part = |top: f32| {
            div()
                .absolute()
                .top(relative(top))
                .left_0()
                .w_full()
                .px(px(SPACE_LG))
                .flex()
                .flex_col()
                .items_center()
        };
        div()
            .id("lock")
            .size_full()
            .relative()
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                this.state
                    .update(cx, |state, cx| state.handle_key(event, cx));
                // a repaint picks up the caps-lock state the platform
                // just refreshed (the line under the field reads it);
                // one notify per keydown on a lock surface is nothing
                cx.notify();
            }))
            .on_modifiers_changed(cx.listener(|_, _, _, cx| cx.notify()))
            .bg(rgb(0x11111B))
            .text_color(rgb(theme.text))
            .when_some(wallpaper, |el, image| {
                el.child(
                    img(gpui::ImageSource::Render(image))
                        .object_fit(ObjectFit::Cover)
                        .size_full()
                        .absolute(),
                )
            })
            .child(div().absolute().size_full().bg(black().opacity(dim)))
            .child(
                part(0.19)
                    .gap(px(SPACE_XS))
                    .child(
                        div()
                            .text_size(px(96.))
                            .line_height(px(104.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(time),
                    )
                    .child(div().text_size(px(TEXT_TITLE)).child(date)),
            )
            .child(
                part(0.62)
                    .gap(px(SPACE_MD))
                    .child(
                        div()
                            .text_size(px(TEXT_HEADING))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(name),
                    )
                    .child(
                        password_field(password_len, password_selected, busy, failed)
                            .w(px(320.))
                            .child(unlock),
                    )
                    .child(
                        status_line(status)
                            .max_w(px(480.))
                            .px(px(SPACE_SM))
                            .rounded(px(RADIUS_CONTROL))
                            // red alone is hard to read on a picture
                            .when(failed, |line| line.bg(rgba(theme.panel_bg))),
                    ),
            )
    }
}

/// The least the wallpaper is darkened, and the most.
const MIN_DIM: f32 = 0.45;
const MAX_DIM: f32 = 0.75;

/// How bright a picture's bright parts are, from its BGRA pixels: 95% of
/// it is darker. An average would miss a bright sky.
fn brightness(bgra: &[u8]) -> u8 {
    let pixels = bgra.len() / 4;
    let step = (pixels / 20_000).max(1);
    let mut counts = [0usize; 256];
    let mut total = 0;
    for pixel in bgra.as_chunks::<4>().0.iter().step_by(step) {
        let [b, g, r] = [pixel[0], pixel[1], pixel[2]].map(u32::from);
        counts[((r * 54 + g * 183 + b * 19) >> 8) as usize] += 1;
        total += 1;
    }
    let mut seen = 0;
    for (level, count) in counts.iter().enumerate() {
        seen += count;
        if total > 0 && seen * 100 >= total * 95 {
            return level as u8;
        }
    }
    0
}

/// How much to darken a picture that bright for the text on it to be read.
fn dim_for(brightness: u8, text: u32) -> f32 {
    let readable = |dim: f32| {
        let level = (f32::from(brightness) * (1. - dim)) as u32;
        contrast(text, level << 16 | level << 8 | level) >= MIN_CONTRAST
    };
    let mut dim = MIN_DIM;
    while dim < MAX_DIM && !readable(dim) {
        dim += 0.01;
    }
    dim.min(MAX_DIM)
}

/// A user's full name, or the login name without one.
fn display_name(passwd: &str, user: &str) -> String {
    passwd
        .lines()
        .map(|line| line.split(':').collect::<Vec<_>>())
        .find(|fields| fields[0] == user)
        .and_then(|fields| fields.get(4)?.split(',').next().map(str::trim))
        .filter(|name| !name.is_empty())
        .unwrap_or(user)
        .to_owned()
}

/// One lock surface: fullscreen on its display, and opaque. It is part of
/// the session lock, or else above everything (overlay layer, created
/// last) and keyboard-exclusive.
fn lock_window_options(display_id: DisplayId, session: bool) -> WindowOptions {
    let mut options = crate::surfaces::layer_shell_window(crate::surfaces::LayerSurfaceSpec {
        namespace: "kuma-lock".into(),
        app_id: "kuma-shell-lock".into(),
        background: WindowBackgroundAppearance::Opaque,
        keyboard: KeyboardInteractivity::Exclusive,
        display_id: Some(display_id),
        ..Default::default()
    });
    if session {
        options.kind = WindowKind::SessionLock;
    }
    options
}

/// What logind told us. Copy: both listeners may fire it repeatedly.
#[derive(Clone, Copy)]
enum LockEvent {
    Lock,
    Unlock,
    /// The machine is about to go under (logind's PrepareForSleep,
    /// argument true). Honoured only while lock-before-suspend is on.
    Sleep,
    /// It came back (the same signal, argument false).
    Wake,
}

/// What the sleep inhibitor's keeper is told. logind delays sleep only
/// for a process that holds a `delay` inhibitor, so without one the
/// machine can go under before the lock surfaces are up, and show the
/// open desktop for a moment on wake (#230).
#[derive(Clone, Copy, Debug)]
enum Inhibit {
    /// Lock before suspend was turned on or off.
    Want(bool),
    /// Sleep is coming: let go once the lock is up, or after
    /// [`SLEEP_DELAY_MAX`].
    Sleeping,
    /// The lock is up (or there is nothing to wait for): sleep may go.
    Release,
    /// The machine is back: hold it again, if wanted.
    Woke,
}

/// The longest the shell holds sleep back. logind's own limit
/// (InhibitDelayMaxSec, 5 seconds by default) still applies.
const SLEEP_DELAY_MAX: Duration = Duration::from_secs(3);

/// How long the fallback lock windows get to draw before sleep: they
/// have no confirmation like the compositor's `locked`.
const WINDOWS_DRAW: Duration = Duration::from_millis(300);

/// The one lock path every trigger shares: logind's Lock signal, idle
/// reaching its timeout, sleep coming, and a restart while locked. An
/// already-locked session only drops an unlock that was still waiting.
pub fn engage(state: &Entity<LockState>, cx: &mut App) {
    if state.read(cx).is_locked() {
        state.update(cx, |state, _| state.unlock_pending = false);
        return;
    }
    // the state flips inside the update; the surfaces open
    // outside it (see ensure_surfaces)
    state.update(cx, |state, cx| state.lock(cx));
    hold_session(state, cx);
    ensure_surfaces(state, cx);
}

/// Lock again if the last shell stopped while locked: the compositor is
/// still locked, and only a new lock can unlock it.
pub fn resume(state: &Entity<LockState>, cx: &mut App) {
    if crate::lock_record::left_locked() {
        log::warn!("the shell stopped while locked: locking again");
        engage(state, cx);
    }
}

/// Ask the compositor to hold the lock.
fn hold_session(state: &Entity<LockState>, cx: &mut App) {
    crate::lock_record::write();
    let (hold, events) = match cx.lock_session() {
        Ok(events) => (Hold::Requested, Some(events)),
        Err(err) => {
            log::error!("no session lock, so the lock is only windows: {err:#}");
            (Hold::Windows, None)
        }
    };
    let generation = state.update(cx, |state, _| {
        state.hold = hold;
        state.generation += 1;
        state.generation
    });
    if let Some(mut events) = events {
        let state = state.clone();
        cx.spawn(async move |cx| {
            while let Some(event) = events.next().await {
                cx.update(|cx| session_lock_event(&state, generation, event, cx));
            }
        })
        .detach();
    }
}

fn session_lock_event(
    state: &Entity<LockState>,
    generation: u64,
    event: SessionLockEvent,
    cx: &mut App,
) {
    if !state.read(cx).locked || state.read(cx).generation != generation {
        return;
    }
    state.update(cx, |state, cx| {
        match event {
            SessionLockEvent::Locked => {
                log::info!("the compositor locked the session");
                state.hold = Hold::Session;
            }
            SessionLockEvent::Finished => {
                // another locker may hold it. Under that one or not, stay
                // locked until there is a password
                log::error!("the compositor refused or ended the session lock: using windows");
                state.hold = Hold::Windows;
                state.close_surfaces(cx);
            }
        }
        if state.unlock_pending {
            state.unlock(cx);
        }
    });
    ensure_surfaces(state, cx);
}

/// While locked, open a surface on every display without one: all of them
/// at first, and later any that connect. Runs OUTSIDE any `LockState`
/// update: opening a window paints its first frame, and the lock view's
/// render reads the state; reading it mid-update would panic.
///
/// A surface counts until its window closes, not until its display is
/// missing from the list: a session lock takes one surface per display, so
/// one closed too soon could not be replaced.
pub fn ensure_surfaces(state: &Entity<LockState>, cx: &mut App) {
    if !state.read(cx).locked {
        return;
    }
    let session = state.read(cx).hold.is_session();
    let mut surfaces = state.read(cx).surfaces.clone();
    surfaces.retain(|(_, surface)| surface.update(cx, |_, _, _| {}).is_ok());
    let covered: Vec<DisplayId> = surfaces.iter().map(|(display, _)| *display).collect();
    let displays: Vec<DisplayId> = cx.displays().iter().map(|display| display.id()).collect();
    for display in uncovered(&displays, &covered) {
        match cx.open_window_sync(lock_window_options(display, session), |window, cx| {
            cx.new(|cx| LockView::new(state.clone(), window, cx))
        }) {
            Ok(handle) => surfaces.push((display, handle)),
            Err(err) => log::error!("failed to open lock surface: {err:#}"),
        }
    }
    state.update(cx, |state, _| state.surfaces = surfaces);
}

/// The displays that need a lock surface.
fn uncovered<T: Copy + PartialEq>(displays: &[T], covered: &[T]) -> Vec<T> {
    displays
        .iter()
        .copied()
        .filter(|display| !covered.contains(display))
        .collect()
}

/// Listen for logind's session Lock/Unlock signals and drive the state.
/// `loginctl lock-session` (any keybind), the idle watcher, and
/// PrepareForSleep all land here through [`engage`].
pub fn connect(state: &Entity<LockState>, cx: &mut App) {
    let (tx, rx) = unbounded::<LockEvent>();
    let (inhibit_tx, inhibit_rx) = unbounded::<Inhibit>();
    // The hint rides back the other way: logind's LockedHint is what
    // session tools and future greeters read, and a lock screen that
    // leaves it `no` is a locked session that reports itself open.
    let (hint_tx, hint_rx) = unbounded::<bool>();

    let keeper_tx = inhibit_tx.clone();
    cx.background_spawn(async move {
        if let Err(err) = run_lock_listener(tx, hint_rx, keeper_tx, inhibit_rx).await {
            log::error!("logind lock listener terminated: {err:#}");
        }
    })
    .detach();

    // every way to lock or unlock changes the state, so the hint follows
    // it. The first one clears what an earlier run left behind
    let _ = hint_tx.try_send(state.read(cx).is_locked());
    let mut hinted = state.read(cx).is_locked();
    cx.observe(state, move |state, cx| {
        let locked = state.read(cx).is_locked();
        if locked != hinted {
            hinted = locked;
            let _ = hint_tx.try_send(locked);
        }
    })
    .detach();

    // the inhibitor follows the setting
    let settings = state.read(cx).settings.clone();
    let mut wanted = settings.read(cx).idle.lock_before_suspend;
    let _ = inhibit_tx.try_send(Inhibit::Want(wanted));
    let want_tx = inhibit_tx.clone();
    cx.observe(&settings, move |settings, cx| {
        let now = settings.read(cx).idle.lock_before_suspend;
        if now != wanted {
            wanted = now;
            let _ = want_tx.try_send(Inhibit::Want(now));
        }
    })
    .detach();

    let state = state.clone();
    cx.spawn(async move |cx| {
        while let Ok(event) = rx.recv().await {
            cx.update(|cx| match event {
                LockEvent::Sleep => {
                    let before_suspend = state.read(cx).settings.read(cx).idle.lock_before_suspend;
                    if before_suspend {
                        engage(&state, cx);
                        release_when_locked(&state, inhibit_tx.clone(), cx);
                    } else {
                        let _ = inhibit_tx.try_send(Inhibit::Release);
                    }
                }
                LockEvent::Wake => {
                    if let Some(wake) = &state.read(cx).touch_wake {
                        // full means one is already waiting
                        let _ = wake.try_send(());
                    }
                }
                LockEvent::Lock => {
                    engage(&state, cx);
                }
                LockEvent::Unlock => {
                    state.update(cx, |state, cx| state.unlock(cx));
                }
            });
        }
    })
    .detach();
}

/// Let sleep go once the lock covers the screens: when the compositor
/// says it locked, or once the fallback windows have had a moment to
/// draw. The keeper lets go after [`SLEEP_DELAY_MAX`] whatever happens.
fn release_when_locked(state: &Entity<LockState>, inhibit_tx: Sender<Inhibit>, cx: &mut App) {
    let state = state.clone();
    cx.spawn(async move |cx| {
        let started = std::time::Instant::now();
        while started.elapsed() < SLEEP_DELAY_MAX {
            let hold = cx.update(|cx| state.read(cx).hold);
            match hold {
                Hold::Session => break,
                Hold::Windows => {
                    smol::Timer::after(WINDOWS_DRAW).await;
                    break;
                }
                // unlocked in between: nothing to wait for
                Hold::Nothing => break,
                Hold::Requested => smol::Timer::after(Duration::from_millis(20)).await,
            };
        }
        let _ = inhibit_tx.try_send(Inhibit::Release);
    })
    .detach();
}

/// Holds logind's sleep inhibitor while Lock before suspend is on, and
/// lets go of it for each sleep once the lock is up. A logind that
/// refuses (or a stand-in without Inhibit) costs a warning: the lock
/// still runs on PrepareForSleep, only without the delay.
async fn keep_sleep_inhibitor(
    manager: zbus::Proxy<'static>,
    to_self: Sender<Inhibit>,
    commands: Receiver<Inhibit>,
) {
    let mut wanted = false;
    let mut sleeping = false;
    let mut held: Option<zbus::zvariant::OwnedFd> = None;
    let mut warned = false;
    while let Ok(command) = commands.recv().await {
        match command {
            Inhibit::Want(want) => {
                wanted = want;
                if !want && held.take().is_some() {
                    log::info!("sleep inhibitor: released (lock before suspend is off)");
                }
            }
            Inhibit::Sleeping => {
                sleeping = true;
                let to_self = to_self.clone();
                smol::spawn(async move {
                    smol::Timer::after(SLEEP_DELAY_MAX).await;
                    let _ = to_self.try_send(Inhibit::Release);
                })
                .detach();
                continue;
            }
            Inhibit::Release => {
                if sleeping && held.take().is_some() {
                    log::info!("sleep inhibitor: released, the machine may sleep");
                }
                continue;
            }
            Inhibit::Woke => sleeping = false,
        }
        if wanted && held.is_none() && !sleeping {
            let reply = manager
                .call_method(
                    "Inhibit",
                    &("sleep", "kuma-shell", "Locking the screen first", "delay"),
                )
                .await;
            match reply.and_then(|reply| reply.body().deserialize::<zbus::zvariant::OwnedFd>()) {
                Ok(fd) => {
                    log::info!("sleep inhibitor: taken");
                    held = Some(fd);
                }
                Err(err) if !warned => {
                    warned = true;
                    log::warn!("no sleep inhibitor, so sleep won't wait for the lock: {err:#}");
                }
                Err(_) => {}
            }
        }
    }
}

async fn run_lock_listener(
    tx: Sender<LockEvent>,
    hint_rx: Receiver<bool>,
    inhibit_tx: Sender<Inhibit>,
    inhibit_rx: Receiver<Inhibit>,
) -> anyhow::Result<()> {
    // logind is a system-bus service, not a session one
    let connection = zbus::connection::Builder::system()?.build().await?;
    let manager = zbus::Proxy::new(
        &connection,
        "org.freedesktop.login1",
        "/org/freedesktop/login1",
        "org.freedesktop.login1.Manager",
    )
    .await?;
    // this process's session object: by the inherited session id, else by
    // PID (on this setup everything runs under the user manager, not the
    // session scope, so PID lookup only works on other layouts)
    let reply = match std::env::var("XDG_SESSION_ID") {
        Ok(id) => manager.call_method("GetSession", &id).await?,
        Err(_) => {
            manager
                .call_method("GetSessionByPID", &(std::process::id() as u32))
                .await?
        }
    };
    let path: zbus::zvariant::OwnedObjectPath = reply.body().deserialize()?;
    log::info!("lock listener on session {path}");
    smol::spawn(keep_sleep_inhibitor(
        manager,
        inhibit_tx.clone(),
        inhibit_rx,
    ))
    .detach();

    // One session proxy for everything session-shaped: the two signal
    // subscriptions and the hint calls.
    let session = zbus::Proxy::new(
        &connection,
        "org.freedesktop.login1",
        path.clone(),
        "org.freedesktop.login1.Session",
    )
    .await?;

    // The hint writer. Failures warn and move on: logind refusing the
    // hint is cosmetic next to the lock itself, and a hint that cannot
    // be set must not take the lock path down with it.
    let hint_session = session.clone();
    smol::spawn(async move {
        while let Ok(locked) = hint_rx.recv().await {
            if let Err(err) = hint_session.call_method("SetLockedHint", &(locked,)).await {
                log::warn!("SetLockedHint({locked}) failed: {err:#}");
            }
        }
    })
    .detach();

    // one stream for both: in two, a lock could overtake the unlock before
    // it, and leave the session open
    let signal_tx = tx.clone();
    smol::spawn(async move {
        match session.receive_all_signals().await {
            Ok(mut stream) => {
                while let Some(message) = stream.next().await {
                    let event = match message.header().member().map(|member| member.as_str()) {
                        Some("Lock") => LockEvent::Lock,
                        Some("Unlock") => LockEvent::Unlock,
                        _ => continue,
                    };
                    let _ = signal_tx.try_send(event);
                }
            }
            Err(err) => log::error!("subscribing to session signals failed: {err:#}"),
        }
    })
    .detach();

    // PrepareForSleep is the manager's signal, not the session's: the
    // machine going under, not this session being told to lock. The
    // argument carries the direction: true is going down, false is
    // coming back.
    let proxy = zbus::Proxy::new(
        &connection,
        "org.freedesktop.login1",
        "/org/freedesktop/login1",
        "org.freedesktop.login1.Manager",
    )
    .await?;
    smol::spawn(async move {
        match proxy.receive_signal("PrepareForSleep").await {
            Ok(mut stream) => {
                while let Some(message) = stream.next().await {
                    match message.body().deserialize::<bool>() {
                        Ok(true) => {
                            // the keeper first: its time limit starts now
                            let _ = inhibit_tx.try_send(Inhibit::Sleeping);
                            let _ = tx.try_send(LockEvent::Sleep);
                        }
                        Ok(false) => {
                            let _ = inhibit_tx.try_send(Inhibit::Woke);
                            let _ = tx.try_send(LockEvent::Wake);
                        }
                        Err(err) => log::warn!("unreadable PrepareForSleep: {err}"),
                    }
                }
            }
            Err(err) => log::error!("subscribing to PrepareForSleep failed: {err:#}"),
        }
    })
    .detach();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        AuthError, FingerConversation, MAX_DIM, MIN_DIM, PasswordConversation, brightness, dim_for,
        display_name, has_auth_stack, uncovered,
    };
    use super::{TouchWaits, auth_stack_in, touch_once};
    use std::ffi::CString;

    #[test]
    fn the_password_conversation_answers_finger_prompts_with_nothing() {
        // ADR-0019: the typed password never rides into a pam_fprintd
        // status prompt, and the answer the module ignores is empty
        let mut conversation = PasswordConversation {
            password: CString::new("hunter2").unwrap(),
            answered: false,
        };
        use pam_client2::ConversationHandler;
        let finger = conversation
            .prompt_echo_off(c"Place your finger on the fingerprint reader")
            .unwrap();
        assert_eq!(finger.to_string_lossy(), "");
        // a real secret prompt still gets the password
        let secret = conversation.prompt_echo_off(c"Password: ").unwrap();
        assert_eq!(secret.to_string_lossy(), "hunter2");
        // a second secret (a one-time code) is not sent the password
        let code = conversation
            .prompt_echo_off(c"Verification code: ")
            .unwrap();
        assert_eq!(code.to_string_lossy(), "");
        // and the echo-on refusal stands (a re-prompt is refused, not
        // answered)
        assert!(conversation.prompt_echo_on(c"login: ").is_err());
    }

    #[test]
    fn a_touch_uses_one_service_and_never_a_second() {
        let run = |installed: &[&str]| {
            let tried = std::cell::RefCell::new(Vec::new());
            let result = touch_once(
                |service| installed.contains(&service),
                |service| {
                    tried.borrow_mut().push(service.to_string());
                    Err(AuthError::Rejected)
                },
            );
            assert!(result.is_err());
            tried.into_inner()
        };
        assert_eq!(
            run(&["fingerprint-auth", "kuma-lock-touch"]),
            ["kuma-lock-touch"]
        );
        assert_eq!(run(&["fingerprint-auth"]), ["fingerprint-auth"]);
        assert!(run(&["password-auth"]).is_empty());
    }

    #[test]
    fn the_pam_file_that_counts_is_the_first_one_found() {
        let root = std::env::temp_dir().join(format!("kuma-pam-{}", std::process::id()));
        let (etc, lib) = (root.join("etc"), root.join("lib"));
        std::fs::create_dir_all(&etc).unwrap();
        std::fs::create_dir_all(&lib).unwrap();
        let usable = || auth_stack_in(&[&etc, &lib], "kuma-lock-touch");
        assert!(!usable(), "missing");
        std::fs::write(lib.join("kuma-lock-touch"), "auth required pam_deny.so\n").unwrap();
        assert!(usable(), "the image's");
        // PAM would read this one, and find nothing to check
        std::fs::write(etc.join("kuma-lock-touch"), "# auth\n").unwrap();
        assert!(!usable(), "no auth rules");
        std::fs::remove_file(etc.join("kuma-lock-touch")).unwrap();
        std::fs::create_dir(etc.join("kuma-lock-touch")).unwrap();
        assert!(!usable(), "unreadable");
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// The waits one pause asks for. `woke` is a wake during (or before) it.
    fn pause(waits: &mut TouchWaits, asked: bool, woke: bool) -> Vec<u64> {
        let (tx, rx) = smol::channel::bounded(1);
        if woke {
            tx.try_send(()).unwrap();
        }
        let timers = std::cell::RefCell::new(Vec::new());
        smol::block_on(waits.pause(asked, &rx, |wait| {
            timers.borrow_mut().push(wait.as_secs());
            std::future::ready(())
        }));
        timers.into_inner()
    }

    #[test]
    fn touch_attempts_that_never_ask_wait_longer() {
        let mut waits = TouchWaits::default();
        for expected in [5, 10, 30, 60, 60] {
            assert_eq!(pause(&mut waits, false, false), [expected]);
        }
        // a finger prompt resets it, and normal timeouts stay at 5 s
        assert_eq!(pause(&mut waits, true, false), [5]);
        assert_eq!(pause(&mut waits, true, false), [5]);
        assert_eq!(pause(&mut waits, false, false), [5]);
        assert_eq!(pause(&mut waits, false, false), [10]);
    }

    #[test]
    fn waking_starts_the_touch_waits_again() {
        let mut waits = TouchWaits::default();
        for _ in 0..4 {
            pause(&mut waits, false, false);
        }
        // the 60 s wait is never sat out: only the 5 s one is
        assert_eq!(pause(&mut waits, false, true), [5]);
        assert_eq!(pause(&mut waits, false, false), [5]);
        assert_eq!(pause(&mut waits, false, false), [10]);
    }

    #[test]
    fn the_end_of_a_lock_is_not_a_wake() {
        let (tx, rx) = smol::channel::bounded::<()>(1);
        drop(tx);
        let mut waits = TouchWaits { unasked: 3 };
        let timers = std::cell::RefCell::new(Vec::new());
        smol::block_on(waits.pause(false, &rx, |wait| {
            timers.borrow_mut().push(wait.as_secs());
            std::future::ready(())
        }));
        assert_eq!(timers.into_inner(), [60]);
    }

    #[test]
    fn only_a_finger_prompt_counts_as_asking() {
        use crate::fingerprint::finger_prompt;
        assert!(finger_prompt("Place your finger on the fingerprint reader"));
        assert!(!finger_prompt("Password: "));
        // pam_fprintd's French: it only waits longer, up to a minute
        assert!(!finger_prompt(
            "Placez votre doigt sur le lecteur d’empreintes"
        ));
    }

    #[test]
    fn the_finger_conversation_relays_every_prompt_and_holds_no_secret() {
        // its answers are empty whatever it is asked: the struct has no
        // password to leak
        use pam_client2::ConversationHandler;
        let mut notes = Vec::new();
        let mut conversation = FingerConversation {
            relay: |text: &str| notes.push(text.to_string()),
        };
        let answer = conversation
            .prompt_echo_off(c"Verification timed out")
            .unwrap();
        assert!(answer.is_empty());
        conversation.text_info(c"info line");
        conversation.error_msg(c"error line");
        // echo-on is refused like the password conversation's
        assert!(conversation.prompt_echo_on(c"login: ").is_err());
        assert_eq!(notes, ["Verification timed out", "info line", "error line"]);
    }

    #[test]
    fn a_pam_stack_counts_only_when_an_auth_rule_exists() {
        // a real stack
        assert!(has_auth_stack(
            "auth required pam_unix.so\naccount permit\n"
        ));
        // leading whitespace is PAM-legal
        assert!(has_auth_stack("  auth required pam_unix.so\n"));
        // the accept-shaped degenerate cases: no auth rules at all
        assert!(!has_auth_stack(""));
        assert!(!has_auth_stack("# just a comment\n"));
        assert!(!has_auth_stack(
            "account permit\nsession required pam_unix.so\n"
        ));
        // the word `auth` alone is a malformed stack (PAM rejects it at
        // parse); the gate treats it as auth-bearing and lets PAM's
        // reject happen
        assert!(has_auth_stack("auth"));
    }

    #[test]
    fn bright_wallpapers_are_darkened_more() {
        let text = crate::theme::TEXT;
        assert_eq!(dim_for(0, text), MIN_DIM);
        assert_eq!(dim_for(120, text), MIN_DIM);
        let white = dim_for(255, text);
        assert!(white > MIN_DIM && white < MAX_DIM, "{white}");
        // a bright tenth of the picture counts, a few pixels do not
        let mut pixels = vec![0u8; 400];
        assert_eq!(brightness(&pixels), 0);
        pixels[..8].fill(255);
        assert_eq!(brightness(&pixels), 0);
        pixels[..40].fill(255);
        assert_eq!(brightness(&pixels), 255);
        assert_eq!(brightness(&[]), 0);
    }

    #[test]
    fn the_name_is_the_full_one_when_there_is_one() {
        let passwd = "sam:x:1000:1000:Sam Doe,Room 1:/home/sam:/bin/bash\nalex:x:1001:1001::/home/alex:/bin/sh\n";
        assert_eq!(display_name(passwd, "sam"), "Sam Doe");
        assert_eq!(display_name(passwd, "alex"), "alex");
        assert_eq!(display_name(passwd, "nobody"), "nobody");
        assert_eq!(display_name("", "sam"), "sam");
    }

    #[test]
    fn every_display_gets_one_lock_surface() {
        // all of them at first, then only ones that connect
        assert_eq!(uncovered(&[1, 2], &[]), [1, 2]);
        assert_eq!(uncovered(&[1, 2, 3], &[1, 2]), [3]);
        // never a second one, and one for a display that is gone is no
        // reason for another
        assert!(uncovered(&[1], &[1, 2]).is_empty());
        // nothing to cover: wait
        assert!(uncovered::<u64>(&[], &[]).is_empty());
    }

    #[test]
    fn the_surface_reads_rejections_as_typos_and_machine_failures_honestly() {
        // a rejection is the terse conventional line, unchanged
        assert_eq!(
            AuthError::Rejected.surface_text(),
            "Wrong password. Try again."
        );
        // a machine failure says what broke, PAM's own text
        assert_eq!(
            AuthError::Systemic("Account expired".into()).surface_text(),
            "Account expired"
        );
        // an empty description still says something honest
        assert_eq!(
            AuthError::Systemic("  ".into()).surface_text(),
            "authentication is failing (see the journal)"
        );
    }
}
