//! The lock screen: opaque, wallpaper-backed surfaces on every output with
//! exclusive keyboard, one shared password field, and PAM authentication
//! (pam-client2, greetd's own lineage). Triggered by logind's session
//! `Lock` signal, so `loginctl lock-session` is the universal keybind and
//! any future idle daemon rides the same seam.

use std::ffi::{CStr, CString};
use std::sync::Arc;
use std::time::Duration;

use chrono::{Local, Timelike};
use futures_lite::StreamExt;
use zeroize::Zeroize;
use gpui::{
    App, AppContext, Context, DisplayId, Entity, FocusHandle, Focusable, KeyDownEvent,
    ObjectFit, Render, RenderImage, SharedString, Window, WindowBackgroundAppearance,
    WindowHandle, WindowOptions, div, img,
    layer_shell::KeyboardInteractivity,
    prelude::*,
    px, rgb, rgba,
};
use smol::channel::{Receiver, Sender, unbounded};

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
/// is refused; a second secret factor is not carried.
struct PasswordConversation {
    /// The typed password as PAM wants it: scrubbed when the
    /// conversation drops, not left in freed heap (see Drop).
    password: CString,
}

impl pam_client2::ConversationHandler for PasswordConversation {
    fn prompt_echo_on(&mut self, _prompt: &CStr) -> Result<CString, pam_client2::ErrorCode> {
        Err(pam_client2::ErrorCode::CONV_ERR)
    }

    fn prompt_echo_off(&mut self, prompt: &CStr) -> Result<CString, pam_client2::ErrorCode> {
        if fingerprint::finger_prompt(&prompt.to_string_lossy()) {
            // pam_fprintd's status prompt: the answer is ignored, so
            // nothing of the password goes along
            return Ok(CString::default());
        }
        Ok(self.password.clone())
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

/// Whether /etc/pam.d/<service> is usable. A missing file is skipped (the
/// `other` policy rejects, see authenticate), and so is an existing file
/// with no applicable `auth` rules: an empty stack does not reject, it
/// succeeds having run nothing, so a truncated deploy (a zero-length file
/// from a failed swap, an editor saving only comments) must read as
/// missing, never as a chain that unlocks on anything.
fn service_has_auth_stack(service: &str) -> bool {
    ["/etc/pam.d", "/usr/lib/pam.d"]
        .iter()
        .any(|dir| match std::fs::read_to_string(std::path::Path::new(dir).join(service)) {
            Ok(text) => has_auth_stack(&text),
            Err(_) => false,
        })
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

/// The fingerprint attempt's conversation: the fingerprint-only stack's
/// only auth module is pam_fprintd, so every secret question is a
/// finger status prompt. Each one is relayed to the surface ("place
/// your finger...") and answered empty; the module ignores the answers
/// either way.
struct FingerConversation {
    notes: smol::channel::Sender<String>,
}

impl pam_client2::ConversationHandler for FingerConversation {
    fn prompt_echo_on(&mut self, _prompt: &CStr) -> Result<CString, pam_client2::ErrorCode> {
        Err(pam_client2::ErrorCode::CONV_ERR)
    }

    fn prompt_echo_off(&mut self, prompt: &CStr) -> Result<CString, pam_client2::ErrorCode> {
        let text = prompt.to_string_lossy().into_owned();
        let _ = self.notes.try_send(text);
        Ok(CString::default())
    }

    fn text_info(&mut self, msg: &CStr) {
        let _ = self.notes.try_send(msg.to_string_lossy().into_owned());
    }

    fn error_msg(&mut self, msg: &CStr) {
        let _ = self.notes.try_send(msg.to_string_lossy().into_owned());
    }
}

/// One fingerprint attempt, on the fingerprint-only stack: a touch
/// succeeds, a no-touch ends at the daemon's ~30 s timeout, and both
/// validate the account like a password attempt would. The service is
/// authselect's `fingerprint-auth`, which is this exact shape; without
/// it there is no fingerprint path.
fn authenticate_fingerprint(user: &str, notes: smol::channel::Sender<String>) -> Result<(), AuthError> {
    if !service_has_auth_stack("fingerprint-auth") {
        return Err(AuthError::Systemic("no fingerprint PAM service".into()));
    }
    let conversation = FingerConversation { notes };
    let mut context = pam_client2::Context::new("fingerprint-auth", Some(user), conversation)
        .map_err(|err| classify_pam(&err))?;
    context
        .authenticate(pam_client2::Flag::NONE)
        .map_err(|err| classify_pam(&err))?;
    context
        .acct_mgmt(pam_client2::Flag::NONE)
        .map_err(|err| classify_pam(&err))?;
    Ok(())
}

/// What a failed attempt means: the two read differently on the lock
/// surface, because one is the user's typo and the other is a machine
/// to fix. A broken PAM config must not look like a wrong password at
/// the worst possible moment (locked out, retrying a correct password
/// forever).
#[derive(Debug, Clone)]
enum AuthError {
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
            AuthError::Rejected => "wrong password".to_string(),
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
        pam_client2::ErrorCode::AUTH_ERR | pam_client2::ErrorCode::PERM_DENIED => AuthError::Rejected,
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

/// The whole lock state: locked or not, the shared password field, one
/// surface per display, the decoded wallpaper. Views observe this; key
/// events from whichever surface has the keyboard all feed into it.
pub struct LockState {
    locked: bool,
    password: String,
    /// Set while a PAM attempt is in flight: the field shows "checking".
    busy: bool,
    /// The last attempt's failure, or the fingerprint listener's status.
    message: Option<AuthNote>,
    wallpaper: Option<Arc<RenderImage>>,
    wallpaper_path: Option<std::path::PathBuf>,
    surfaces: Vec<WindowHandle<LockView>>,
    settings: Entity<Settings>,
}

impl LockState {
    pub fn new(settings: Entity<Settings>) -> Self {
        Self {
            locked: false,
            password: String::new(),
            busy: false,
            message: None,
            wallpaper: None,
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
        cx.notify();

        // under the lock surfaces nothing else should be open
        crate::panel::close_panels(cx);

        // the wallpaper the user set, decoded off-thread; the surfaces
        // show a dark base until it lands
        let path = self.settings.read(cx).background.current_path();
        if self.wallpaper_path.as_deref() != Some(path.as_path()) {
            self.wallpaper = None;
            self.wallpaper_path = Some(path.clone());
            cx.spawn(async move |this, cx| {
                let image = cx
                    .background_spawn(async move { imaging::decode_file(&path).map(Arc::new) })
                    .await;
                let _ = this.update(cx, |this, cx| {
                    this.wallpaper = image;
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

        // the fingerprint loop: while locked, keep a verify running on
        // the fingerprint-only stack so a touch unlocks, the way a
        // typed password does beside it (separate services, separate
        // conversations, first success wins; the loser's thread ends on
        // its own). Started only when a reader exists and prints are
        // enrolled for this user; each failed attempt ended at the
        // daemon's ~30 s no-touch timeout, and the loop re-arms after a
        // pause. Without this loop, the pre-fingerprint behavior is
        // unchanged everywhere.
        cx.spawn(async move |this, cx| {
            let user = fingerprint::current_user();
            if user.is_empty() {
                return;
            }
            let user_for_probe = user.clone();
            let usable = cx
                .background_spawn(async move { fingerprint::available(&user_for_probe) })
                .await;
            if !usable {
                return;
            }
            loop {
                let user = user.clone();
                let (note_tx, note_rx) = smol::channel::unbounded::<String>();
                let attempt = cx
                    .background_spawn(async move { authenticate_fingerprint(&user, note_tx) });
                // the module's finger prompts land on the surface while
                // the attempt runs ("place your finger on the
                // fingerprint reader"); only while locked, so a password
                // win mid-attempt leaves nothing stale behind. The relay
                // ends when the attempt drops its sender.
                let relay_this = this.clone();
                cx.spawn(async move |cx| {
                    while let Ok(text) = note_rx.recv().await {
                        let _ = relay_this.update(cx, |this, cx| {
                            if this.locked {
                                this.message = Some(AuthNote::Status(text.into()));
                                cx.notify();
                            }
                        });
                    }
                })
                .detach();
                let result = attempt.await;
                let (still_locked, verified) = this
                    .update(cx, |this, _| (this.locked, result.is_ok()))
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
                cx.background_executor()
                    .timer(Duration::from_secs(5))
                    .await;
                if !this.update(cx, |this, _| this.locked).unwrap_or(false) {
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
        self.locked = false;
        self.password.zeroize();
        self.busy = false;
        self.message = None;
        // hold nothing while unlocked: the decoded wallpaper is an 8-33 MB
        // Arc nobody looks at between lock cycles; the next lock re-decodes
        // off-thread (its atlas tiles died with the lock surfaces anyway)
        self.wallpaper = None;
        self.wallpaper_path = None;
        cx.notify();
        let surfaces = std::mem::take(&mut self.surfaces);
        for handle in surfaces {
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
        match keystroke.key.as_str() {
            "enter" => self.attempt(cx),
            "backspace" => {
                self.password.pop();
                self.message = None;
                cx.notify();
            }
            "tab" => {}
            // paste: a 40-char vault password is typed once, by the
            // password manager. A lock screen already trusts the
            // session's clipboard as far as it trusts its keyboard.
            "v" if keystroke.modifiers.control || keystroke.modifiers.platform => {
                if let Some(text) = crate::paste::pasted_text(cx) {
                    self.password.push_str(&text);
                    self.message = None;
                    cx.notify();
                }
            }
            // kill line: a fat-fingered paste starts over
            "u" if keystroke.modifiers.control || keystroke.modifiers.platform => {
                if !self.password.is_empty() {
                    self.password.clear();
                    self.message = None;
                    cx.notify();
                }
            }
            // Insert the typed character, not the key name: shift+a and
            // caps-lock+a both report key "a" with key_char "A", a composed
            // accent reports a dead-key name with key_char "á", and space
            // reports key "space" with key_char " ". Shift is the one
            // modifier that still yields text; with the others the key is
            // a shortcut, not input.
            _ if !keystroke.modifiers.control
                && !keystroke.modifiers.alt
                && !keystroke.modifiers.platform
                && !keystroke.modifiers.function =>
            {
                if let Some(character) = keystroke.key_char.as_deref() {
                    self.password.push_str(character);
                    self.message = None;
                    cx.notify();
                }
            }
            _ => {}
        }
    }

    fn attempt(&mut self, cx: &mut Context<Self>) {
        if self.busy || self.password.is_empty() {
            return;
        }
        let user = std::env::var("USER")
            .or_else(|_| std::env::var("LOGNAME"))
            .unwrap_or_default();
        if user.is_empty() {
            self.message = Some(AuthNote::Failure("no user to authenticate".into()));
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
        let busy = state.busy;
        let message = state.message.clone();
        let wallpaper = state.wallpaper.clone();
        let caps_on = window.capslock().on;

        let now = Local::now();
        let time = crate::settings::format_time(
            now.hour(),
            now.minute(),
            state.settings.read(cx).clock.twelve_hour,
        );
        let date = now.format("%A, %B %e").to_string();

        let field: SharedString = if busy {
            "checking…".into()
        } else if password_len == 0 {
            "type your password".into()
        } else {
            "•".repeat(password_len).into()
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
                // just refreshed (the field's hint reads it at render);
                // one notify per keydown on a lock surface is nothing
                cx.notify();
            }))
            .bg(rgb(0x11111B))
            .when_some(wallpaper, |el, image| {
                el.child(
                    img(gpui::ImageSource::Render(image))
                        .object_fit(ObjectFit::Cover)
                        .size_full()
                        .absolute(),
                )
            })
            .child(div().absolute().size_full().bg(rgba(0x000000B4)))
            .child(
                div()
                    .size_full()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap_4()
                    .child(div().text_size(px(64.)).text_color(rgb(crate::theme::current().text)).child(time))
                    .child(
                        div()
                            .text_size(px(14.))
                            .text_color(rgb(crate::theme::current().text_dim))
                            .child(date),
                    )
                    .child(
                        div()
                            .id("lock-password")
                            .flex()
                            .items_center()
                            .justify_center()
                            .w(px(280.))
                            .px_4()
                            .py_2()
                            .rounded_xl()
                            .bg(rgba(crate::theme::current().panel_bg))
                            .border_1()
                            .border_color(rgb(if matches!(message, Some(AuthNote::Failure(_))) {
                                crate::theme::URGENT
                            } else {
                                crate::theme::current().divider
                            }))
                            .text_size(px(13.))
                            .text_color(rgb(if busy || password_len == 0 {
                                crate::theme::current().text_dim
                            } else {
                                crate::theme::current().text
                            }))
                            .child(field),
                    )
                    .when(caps_on, |el| {
                        el.child(
                            div()
                                .text_size(px(11.))
                                .text_color(rgb(crate::theme::current().text_dim))
                                .child("caps lock is on"),
                        )
                    })
                    .when_some(message, |el, message| {
                        let (text, is_failure) = match &message {
                            AuthNote::Status(text) => (text.clone(), false),
                            AuthNote::Failure(text) => (text.clone(), true),
                        };
                        el.child(
                            div()
                                .text_size(px(11.))
                                .text_color(rgb(if is_failure {
                                    crate::theme::URGENT
                                } else {
                                    crate::theme::current().text_dim
                                }))
                                .child(text),
                        )
                    }),
            )
    }
}

/// One lock surface: fullscreen on its display, above everything (overlay
/// layer, created last), opaque, keyboard-exclusive.
fn lock_window_options(display_id: DisplayId) -> WindowOptions {
    crate::surfaces::layer_shell_window(crate::surfaces::LayerSurfaceSpec {
        namespace: "kuma-lock".into(),
        app_id: "kuma-shell-lock".into(),
        background: WindowBackgroundAppearance::Opaque,
        keyboard: KeyboardInteractivity::Exclusive,
        display_id: Some(display_id),
        ..Default::default()
    })
}

/// What logind told us. Copy: both listeners may fire it repeatedly.
#[derive(Clone, Copy)]
enum LockEvent {
    Lock,
    Unlock,
    /// The machine is about to go under (logind's PrepareForSleep,
    /// argument true). Honoured only while lock-before-suspend is on.
    Sleep,
}

/// Open one opaque lock surface per display. Runs OUTSIDE any
/// `LockState` update: opening a window paints its first frame, and the
/// lock view's render reads the state; reading it mid-update would panic.
fn open_lock_surfaces(state: &Entity<LockState>, cx: &mut App) {
    let mut surfaces = Vec::new();
    for display in cx.displays() {
        match cx.open_window(lock_window_options(display.id()), |window, cx| {
            cx.new(|cx| LockView::new(state.clone(), window, cx))
        }) {
            Ok(handle) => surfaces.push(handle),
            Err(err) => log::error!("failed to open lock surface: {err:#}"),
        }
    }
    state.update(cx, |state, _| state.surfaces = surfaces);
}

/// The one lock path every trigger shares: logind's Lock signal, idle
/// reaching its timeout, sleep coming. Idempotent: an already-locked
/// session does nothing, so an idle watcher firing under the lock
/// screen is noise, not a second lock.
pub fn engage(state: &Entity<LockState>, cx: &mut App) {
    // the state flips inside the update; the surfaces open
    // outside it (see open_lock_surfaces)
    let needs_lock = !state.read(cx).is_locked();
    if needs_lock {
        state.update(cx, |state, cx| state.lock(cx));
        open_lock_surfaces(state, cx);
    }
}

/// The surfaces watch's lock arm: a locked session whose surfaces died
/// with their outputs gets them back when displays exist again. An
/// unlocked session needs nothing; its surfaces arrive with the next
/// [`engage`].
pub fn ensure_surfaces(state: &Entity<LockState>, cx: &mut App) {
    let locked = state.read(cx).is_locked();
    if !locked {
        return;
    }
    let surfaces = state.read(cx).surfaces.clone();
    let live = surfaces
        .iter()
        .filter(|surface| surface.update(cx, |_, _, _| {}).is_ok())
        .count();
    if needs_lock_surfaces(locked, live, cx.displays().len()) {
        open_lock_surfaces(state, cx);
    }
}

/// Whether the lock surface pass should run. Pinned by test: outputs
/// returning while locked must bring the lock screen back, and nothing
/// else recreates it.
fn needs_lock_surfaces(locked: bool, live_surfaces: usize, displays: usize) -> bool {
    locked && live_surfaces == 0 && displays > 0
}

/// Listen for logind's session Lock/Unlock signals and drive the state.
/// `loginctl lock-session` (any keybind), the idle watcher, and
/// PrepareForSleep all land here through [`engage`].
pub fn connect(state: &Entity<LockState>, cx: &mut App) {
    let (tx, rx) = unbounded::<LockEvent>();
    // The hint rides back the other way: logind's LockedHint is what
    // session tools and future greeters read, and a lock screen that
    // leaves it `no` is a locked session that reports itself open.
    let (hint_tx, hint_rx) = unbounded::<bool>();

    cx.background_spawn(async move {
        if let Err(err) = run_lock_listener(tx, hint_rx).await {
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

    let state = state.clone();
    cx.spawn(async move |cx| {
        while let Ok(event) = rx.recv().await {
            cx.update(|cx| match event {
                LockEvent::Sleep => {
                    let before_suspend = state.read(cx).settings.read(cx).idle.lock_before_suspend;
                    if before_suspend {
                        engage(&state, cx);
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

async fn run_lock_listener(tx: Sender<LockEvent>, hint_rx: Receiver<bool>) -> anyhow::Result<()> {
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

    for (signal, event) in [("Lock", LockEvent::Lock), ("Unlock", LockEvent::Unlock)] {
        let session = session.clone();
        let tx = tx.clone();
        smol::spawn(async move {
            match session.receive_signal(signal).await {
                Ok(mut stream) => {
                    while stream.next().await.is_some() {
                        let _ = tx.try_send(event);
                    }
                }
                Err(err) => log::error!("subscribing to session {signal} failed: {err:#}"),
            }
        })
        .detach();
    }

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
                    let going_down: bool = message.body().deserialize().unwrap_or(false);
                    if going_down {
                        let _ = tx.try_send(LockEvent::Sleep);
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
    use super::{has_auth_stack, needs_lock_surfaces, AuthError, FingerConversation,
        PasswordConversation};
    use std::ffi::CString;

    #[test]
    fn the_password_conversation_answers_finger_prompts_with_nothing() {
        // ADR-0019: the typed password never rides into a pam_fprintd
        // status prompt, and the answer the module ignores is empty
        let mut conversation = PasswordConversation {
            password: CString::new("hunter2").unwrap(),
        };
        use pam_client2::ConversationHandler;
        let finger = conversation
            .prompt_echo_off(&std::ffi::CStr::from_bytes_with_nul(
                b"Place your finger on the fingerprint reader\0",
            )
            .unwrap())
            .unwrap();
        assert_eq!(finger.to_string_lossy(), "");
        // a real secret prompt still gets the password
        let secret = conversation
            .prompt_echo_off(&std::ffi::CStr::from_bytes_with_nul(b"Password: \0").unwrap())
            .unwrap();
        assert_eq!(secret.to_string_lossy(), "hunter2");
        // and the echo-on refusal stands (a re-prompt is refused, not
        // answered)
        assert!(conversation
            .prompt_echo_on(&std::ffi::CStr::from_bytes_with_nul(b"login: \0").unwrap())
            .is_err());
    }

    #[test]
    fn the_finger_conversation_relays_every_prompt_and_holds_no_secret() {
        // its answers are empty whatever it is asked: the struct has no
        // password to leak
        let (note_tx, note_rx) = smol::channel::unbounded::<String>();
        let mut conversation = FingerConversation { notes: note_tx };
        use pam_client2::ConversationHandler;
        let answer = conversation
            .prompt_echo_off(&std::ffi::CStr::from_bytes_with_nul(
                b"Verification timed out\0",
            )
            .unwrap())
            .unwrap();
        assert_eq!(answer.to_string_lossy(), "");
        assert_eq!(
            note_rx.try_recv().unwrap(),
            "Verification timed out",
            "the relay carried the module's line for the surface"
        );
        conversation.text_info(&std::ffi::CStr::from_bytes_with_nul(b"info line\0").unwrap());
        assert_eq!(note_rx.try_recv().unwrap(), "info line");
        // echo-on is refused like the password conversation's
        assert!(conversation
            .prompt_echo_on(&std::ffi::CStr::from_bytes_with_nul(b"login: \0").unwrap())
            .is_err());
    }

    #[test]
    fn a_pam_stack_counts_only_when_an_auth_rule_exists() {
        // a real stack
        assert!(has_auth_stack("auth required pam_unix.so\naccount permit\n"));
        // leading whitespace is PAM-legal
        assert!(has_auth_stack("  auth required pam_unix.so\n"));
        // the accept-shaped degenerate cases: no auth rules at all
        assert!(!has_auth_stack(""));
        assert!(!has_auth_stack("# just a comment\n"));
        assert!(!has_auth_stack("account permit\nsession required pam_unix.so\n"));
        // the word `auth` alone is a malformed stack (PAM rejects it at
        // parse); the gate treats it as auth-bearing and lets PAM's
        // reject happen
        assert!(has_auth_stack("auth"));
    }

    #[test]
    fn locked_sessions_get_surfaces_back_only_when_displays_exist() {
        // outputs returned while locked: the lock screen comes back
        assert!(needs_lock_surfaces(true, 0, 1));
        // unlocked: surfaces arrive with the next engage, not the watch
        assert!(!needs_lock_surfaces(false, 0, 1));
        // live surfaces: leave them alone
        assert!(!needs_lock_surfaces(true, 2, 1));
        // displayless: there is nothing to attach to; wait
        assert!(!needs_lock_surfaces(true, 0, 0));
    }

    #[test]
    fn the_surface_reads_rejections_as_typos_and_machine_failures_honestly() {
        // a rejection is the terse conventional line, unchanged
        assert_eq!(AuthError::Rejected.surface_text(), "wrong password");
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
