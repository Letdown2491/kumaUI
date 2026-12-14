//! Asks whether to keep a display change, and goes back if no one
//! answers (#179). It belongs to the shell, so it carries on when
//! Settings closes. [`crate::display_trial`] makes and undoes the change,
//! and [`crate::display_reset`] a Reset (#181).

use std::time::{Duration, Instant};

use gpui::{
    App, AppContext, Context, DisplayId, Entity, FocusHandle, FontWeight, KeyDownEvent, Render,
    Window, WindowHandle, WindowOptions, div, layer_shell::KeyboardInteractivity, prelude::*, px,
    rgb, rgba,
};
use kuma_platform::design::{
    RADIUS_INNER, RADIUS_SURFACE, SPACE_LG, SPACE_SM, SPACE_XL, SPACE_XS, TEXT_BODY, TEXT_HEADING,
    TEXT_TITLE,
};

use crate::display_reset::{self as reset, ResetTrial};
use crate::display_trial::{self as trial, Ended, Niri, Started, Trial};
use crate::displays::Pin;
use crate::keys::{self, KeyTarget};
use crate::lock::LockState;

const TIME_TO_ANSWER: Duration = Duration::from_secs(15);
const CARD_WIDTH: f32 = 400.;

enum Stage {
    Idle,
    /// Changing something, or going back.
    Working,
    Asking {
        trial: Pending,
        turned_off: bool,
        until: Instant,
    },
}

/// What waits for an answer: one change, or a display's Reset.
enum Pending {
    Change(Trial),
    Reset(ResetTrial),
}

impl Pending {
    fn output(&self) -> &str {
        match self {
            Pending::Change(trial) => &trial.output,
            Pending::Reset(trial) => &trial.output,
        }
    }

    fn end(&self, keep: bool) -> anyhow::Result<Ended> {
        match (self, keep) {
            (Pending::Change(trial), true) => trial::keep(&Niri, trial),
            (Pending::Change(trial), false) => trial::go_back(&Niri, trial),
            (Pending::Reset(trial), true) => reset::keep(&Niri, trial),
            (Pending::Reset(trial), false) => reset::go_back(&Niri, trial),
        }
    }
}

pub struct DisplayPrompt {
    lock: Entity<LockState>,
    stage: Stage,
    window: Option<WindowHandle<PromptView>>,
    /// What went wrong last time, for Settings.
    message: Option<String>,
}

impl DisplayPrompt {
    /// Whether a change is not settled yet. Others must wait.
    pub fn busy(&self) -> bool {
        !matches!(self.stage, Stage::Idle)
    }

    pub fn message(&self) -> Option<&str> {
        self.message.as_deref()
    }
}

struct Shared(Entity<DisplayPrompt>);

impl gpui::Global for Shared {}

pub fn shared(cx: &App) -> Option<Entity<DisplayPrompt>> {
    cx.try_global::<Shared>().map(|shared| shared.0.clone())
}

pub fn run(lock: &Entity<LockState>, cx: &mut App) {
    let state = cx.new(|_| DisplayPrompt {
        lock: lock.clone(),
        stage: Stage::Idle,
        window: None,
        message: None,
    });
    cx.set_global(Shared(state.clone()));
    // the lock screen would hide the question
    cx.observe(lock, move |lock, cx| {
        if lock.read(cx).is_locked() {
            answer(&state, false, cx);
        }
    })
    .detach();
}

/// Make a change that must be confirmed, unless another is not settled.
pub fn begin(state: &Entity<DisplayPrompt>, output: String, pin: Pin, cx: &mut App) {
    if !claim(state, cx) {
        return;
    }
    let state = state.clone();
    cx.spawn(async move |cx| {
        let turned_off = matches!(pin, Pin::Off(true));
        let name = output.clone();
        let started = cx.background_spawn(async move { trial::start(&Niri, &name, pin) }).await;
        cx.update(|cx| match started {
            Ok(Started::Trial(trial)) => ask(&state, Pending::Change(trial), turned_off, cx),
            Ok(Started::Saved) => settled(&state, None, cx),
            Ok(Started::SavedForLater) => {
                let message = format!(
                    "{output} is not connected right now; the setting will apply when it is plugged in"
                );
                settled(&state, Some(message), cx);
            }
            Err(err) => {
                let message = format!("The change did not apply or could not be saved: {err:#}");
                settled(&state, Some(message), cx);
            }
        });
    })
    .detach();
}

/// Reset a display's saved settings, confirmed like a change, unless
/// another change is not settled.
pub fn begin_reset(state: &Entity<DisplayPrompt>, output: String, cx: &mut App) {
    if !claim(state, cx) {
        return;
    }
    let state = state.clone();
    cx.spawn(async move |cx| {
        let name = output.clone();
        let started = cx
            .background_spawn(async move { reset::start(&Niri, &name) })
            .await;
        cx.update(|cx| match started {
            Ok(reset::Started::Trial(trial)) => ask(&state, Pending::Reset(trial), false, cx),
            Ok(reset::Started::Saved | reset::Started::Nothing) => settled(&state, None, cx),
            Err(err) => {
                let message = format!("{output} could not be reset: {err:#}");
                settled(&state, Some(message), cx);
            }
        });
    })
    .detach();
}

/// Start working on a change, if no other is in the way.
fn claim(state: &Entity<DisplayPrompt>, cx: &mut App) -> bool {
    state.update(cx, |this, cx| {
        let free = !this.busy();
        if free {
            this.stage = Stage::Working;
            this.message = None;
            cx.notify();
        }
        free
    })
}

fn ask(state: &Entity<DisplayPrompt>, trial: Pending, turned_off: bool, cx: &mut App) {
    log::info!(
        "display change on {}: waiting for an answer",
        trial.output()
    );
    let until = Instant::now() + TIME_TO_ANSWER;
    let locked = state.update(cx, |this, cx| {
        this.stage = Stage::Asking {
            trial,
            turned_off,
            until,
        };
        cx.notify();
        this.lock.read(cx).is_locked()
    });
    if locked {
        return answer(state, false, cx);
    }
    show(state, cx);
    let state = state.clone();
    cx.spawn(async move |cx| {
        loop {
            cx.background_executor()
                .timer(Duration::from_millis(500))
                .await;
            // only one change waits at a time, and each has its own end
            let more = cx.update(|cx| {
                let asking = match &state.read(cx).stage {
                    Stage::Asking { until: now, .. } => *now == until,
                    _ => false,
                };
                if asking && Instant::now() >= until {
                    answer(&state, false, cx);
                } else if asking {
                    // its display may have gone
                    show(&state, cx);
                    state.update(cx, |_, cx| cx.notify());
                    return true;
                }
                false
            });
            if !more {
                break;
            }
        }
    })
    .detach();
}

/// Open the question, if it is not open. It opens outside the state's
/// update, since its first frame reads the state.
fn show(state: &Entity<DisplayPrompt>, cx: &mut App) {
    if let Some(window) = state.read(cx).window
        && window.update(cx, |_, _, _| ()).is_ok()
    {
        return;
    }
    let Stage::Asking {
        trial, turned_off, ..
    } = &state.read(cx).stage
    else {
        return;
    };
    let displays = cx.displays();
    let names: Vec<String> = displays.iter().map(crate::surfaces::display_key).collect();
    let Some(ix) = place(&names, trial.output(), *turned_off) else {
        return;
    };
    let view_state = state.clone();
    let opened = cx.open_window_sync(window_options(displays[ix].id()), |window, cx| {
        cx.new(|cx| PromptView::new(view_state, window, cx))
    });
    match opened {
        Ok(window) => state.update(cx, |this, _| this.window = Some(window)),
        Err(err) => log::error!("could not ask about the display change: {err:#}"),
    }
}

/// The changed display, so that seeing the question shows it works. One
/// that was turned off may not have gone yet, so never that one.
fn place(names: &[String], changed: &str, turned_off: bool) -> Option<usize> {
    if turned_off {
        return names.iter().position(|name| name != changed);
    }
    let changed = names.iter().position(|name| name == changed);
    changed.or((!names.is_empty()).then_some(0))
}

fn answer(state: &Entity<DisplayPrompt>, keep: bool, cx: &mut App) {
    let asked = state.update(cx, |this, cx| {
        if !matches!(this.stage, Stage::Asking { .. }) {
            return None;
        }
        cx.notify();
        match std::mem::replace(&mut this.stage, Stage::Working) {
            Stage::Asking { trial, until, .. } => Some((trial, until, this.window.take())),
            _ => None,
        }
    });
    let Some((trial, until, window)) = asked else {
        return;
    };
    // a click can still arrive after the time is up
    let keep = keep && Instant::now() < until;
    if let Some(window) = window {
        // the answer may come from this window, which cannot be updated
        // while it is being updated
        cx.defer(move |cx| {
            let _ = window.update(cx, |_, window, _| window.remove_window());
        });
    }
    let state = state.clone();
    cx.spawn(async move |cx| {
        let output = trial.output().to_string();
        let ended = cx.background_spawn(async move { trial.end(keep) }).await;
        log::info!("display change on {output}: {ended:?}");
        let message = ended_message(&output, keep, ended);
        cx.update(|cx| settled(&state, message, cx));
    })
    .detach();
}

/// What to say, if it is not simply what was asked for.
fn ended_message(output: &str, keep: bool, ended: anyhow::Result<Ended>) -> Option<String> {
    match ended {
        Ok(Ended::Saved) => None,
        Ok(Ended::WentBack) => {
            keep.then(|| "The change was no longer the same, so it was undone.".to_string())
        }
        Ok(Ended::NotSaved(err)) => Some(format!(
            "Your change is in use, but could not be saved: {err}"
        )),
        Ok(Ended::Replaced) => {
            Some("The display settings changed again, so your change was not saved.".to_string())
        }
        Ok(Ended::Disconnected) => Some(format!(
            "{output} is not in use right now. Your change was undone and not saved."
        )),
        Err(err) => Some(format!(
            "Could not go back to the old display settings: {err:#}"
        )),
    }
}

fn settled(state: &Entity<DisplayPrompt>, message: Option<String>, cx: &mut App) {
    if let Some(message) = &message {
        log::warn!("displays: {message}");
        // Settings may be closed
        crate::osd::say(message.clone(), cx);
    }
    state.update(cx, |this, cx| {
        this.stage = Stage::Idle;
        this.message = message;
        cx.notify();
    });
}

/// Rounded up, so that it never says 0 while there is still time.
fn seconds_left(left: Duration) -> u64 {
    left.as_millis().div_ceil(1000) as u64
}

fn window_options(display: DisplayId) -> WindowOptions {
    crate::surfaces::layer_shell_window(crate::surfaces::LayerSurfaceSpec {
        namespace: "kuma-display-prompt".into(),
        app_id: "kuma-shell-display-prompt".into(),
        keyboard: KeyboardInteractivity::Exclusive,
        display_id: Some(display),
        ..Default::default()
    })
}

struct PromptView {
    state: Entity<DisplayPrompt>,
    go_back: FocusHandle,
}

impl PromptView {
    fn new(state: Entity<DisplayPrompt>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.observe(&state, |_, _, cx| cx.notify()).detach();
        let go_back = cx.focus_handle().tab_index(0).tab_stop(true);
        go_back.focus(window, cx);
        Self { state, go_back }
    }
}

impl Render for PromptView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = crate::theme::current();
        let focus = keys::panel_focus(window, cx);
        let card = match &self.state.read(cx).stage {
            Stage::Asking { trial, until, .. } => {
                let left = seconds_left(until.saturating_duration_since(Instant::now()));
                Some((trial.output().to_string(), left))
            }
            _ => None,
        }
        .map(|(output, left)| {
            let button = |id: &'static str, label: &'static str, bg: u32, text: u32, keep: bool| {
                let state = self.state.clone();
                div()
                    .id(id)
                    .h(px(44.))
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(RADIUS_INNER))
                    .bg(rgb(bg))
                    .text_color(rgb(text))
                    .font_weight(FontWeight::SEMIBOLD)
                    .cursor_pointer()
                    .child(label)
                    .key_stop()
                    .on_click(move |_, _, cx| answer(&state, keep, cx))
            };
            div()
                .w(px(CARD_WIDTH))
                .p(px(SPACE_XL))
                .flex()
                .flex_col()
                .gap(px(SPACE_LG))
                .rounded(px(RADIUS_SURFACE))
                .bg(rgba(theme.panel_bg))
                .text_size(px(TEXT_BODY))
                .text_color(rgb(theme.text))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(SPACE_XS))
                        .child(
                            div()
                                .text_size(px(TEXT_TITLE))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child("Keep this change?"),
                        )
                        .child(div().text_size(px(TEXT_HEADING)).child(output))
                        .child(
                            div()
                                .text_color(rgb(theme.text_dim))
                                .child(format!("Going back in {left} s")),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .gap(px(SPACE_SM))
                        .child(button(
                            "display-keep",
                            "Keep",
                            theme.surface,
                            theme.text,
                            true,
                        ))
                        .child(
                            button(
                                "display-go-back",
                                "Go back",
                                theme.accent,
                                theme.accent_text,
                                false,
                            )
                            .track_focus(&self.go_back),
                        ),
                )
        });
        let state = self.state.clone();
        div()
            .id("display-prompt")
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(rgba(0x000000A0))
            .track_focus(&focus)
            .on_key_down(move |event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape" {
                    answer(&state, false, cx);
                } else {
                    keys::navigate(event, window, cx);
                }
            })
            .children(card)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_question_is_on_a_display_that_stays_on() {
        let names = ["A".to_string(), "B".to_string()];
        assert_eq!(place(&names, "B", false), Some(1));
        assert_eq!(place(&names, "A", true), Some(1));
        assert_eq!(
            place(&names[..1], "A", true),
            None,
            "wait for another display"
        );
        assert_eq!(place(&names, "gone", false), Some(0));
        assert_eq!(place(&[], "A", false), None);
    }

    #[test]
    fn the_countdown_rounds_up() {
        assert_eq!(seconds_left(TIME_TO_ANSWER), 15);
        assert_eq!(seconds_left(Duration::from_millis(14_001)), 15);
        assert_eq!(seconds_left(Duration::from_millis(1)), 1);
        assert_eq!(seconds_left(Duration::ZERO), 0);
    }

    #[test]
    fn only_surprises_are_explained() {
        let said = |keep, ended| ended_message("DP-1", keep, ended);
        assert_eq!(said(true, Ok(Ended::Saved)), None);
        assert_eq!(said(false, Ok(Ended::WentBack)), None);
        assert!(
            said(true, Ok(Ended::WentBack)).is_some(),
            "Keep did not keep it"
        );
        assert!(
            said(true, Ok(Ended::NotSaved("disk full".into())))
                .unwrap()
                .contains("disk full")
        );
        assert!(
            said(false, Err(anyhow::anyhow!("refused")))
                .unwrap()
                .contains("refused")
        );
        assert!(
            said(false, Ok(Ended::Disconnected))
                .unwrap()
                .contains("DP-1")
        );
        assert!(said(false, Ok(Ended::Replaced)).is_some());
    }
}
