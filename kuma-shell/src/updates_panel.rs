//! The system updates panel behind the chip, in two sections (#163).
//! **kumaOS** says whether a newer release is published and installs
//! it. **Fedora updates** lists what moved, package by package, with
//! the versions each one rides between and the severity `kuma`
//! reports, and builds them in. Building Fedora updates moves a
//! computer off the published image, so on such a computer the panel
//! asks first. A restart is offered only when something was staged.
//! **Firmware** lists fwupd's offers per device and installs one at a
//! time, after a warning that firmware can't be rolled back (#187).

use kuma_platform::design;
use std::time::Instant;

use gpui::{
    AnyElement, Context, Div, Entity, FontWeight, Render, SharedString, WeakEntity, Window, div,
    prelude::*, px, rgb, rgba,
};

use crate::firmware::{DeviceKind, FirmwareUpdate, InstallOutcome};
use crate::panel::PanelGeometry;
use crate::panel_kit as kit;
use crate::updates::{
    ApplyOutcome, Job, Lane, PackageUpdate, ReleaseCheck, ReleaseStatus, UpdatesState,
    WaitingSetting,
};

/// One package row's height.
const ROW_H: f32 = 30.;
/// The package list's padding, top and bottom.
const LIST_PAD: f32 = 4.;
/// How tall the package list grows before it scrolls: a dozen rows,
/// plus the padding.
const LIST_MAX: f32 = ROW_H * 12. + LIST_PAD * 2.;
/// The fade over the bottom of a list that scrolls.
const FADE: f32 = 44.;

pub struct UpdatesPanelView {
    geometry: PanelGeometry,
    state: Entity<UpdatesState>,
    /// The warning before Fedora updates move this computer off the
    /// published image is open.
    confirming: bool,
    /// The device whose firmware install is being confirmed.
    confirming_firmware: Option<String>,
}

impl UpdatesPanelView {
    pub fn new(
        state: Entity<UpdatesState>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
        geometry: PanelGeometry,
    ) -> Self {
        Self {
            geometry,
            state,
            confirming: false,
            confirming_firmware: None,
        }
    }
}

impl Render for UpdatesPanelView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.weak_entity();
        let state = self.state.read(cx);
        let checked_ago = state
            .checked_at
            .map(|at| crate::relative_time::ago(Instant::now().duration_since(at)));
        let subtitle = match (state.checking, &checked_ago) {
            (true, _) => "Checking...".to_string(),
            (false, Some(ago)) => format!("Checked {ago}"),
            (false, None) => String::new(),
        };
        let header = div()
            .flex()
            .items_baseline()
            .justify_between()
            .gap_3()
            .child(kit::pane_header("Kuma Updates"))
            .when(!subtitle.is_empty(), |el| {
                el.child(line(subtitle).flex_none())
            });

        // an action that is running, or a result that waits for the
        // restart, takes the other section's button away: one password,
        // one build, at a time
        let busy = state.applying.is_some() || state.staged.is_some();

        let mut content = div()
            .flex()
            .flex_col()
            .p(px(16.))
            .gap(px(16.))
            .child(header);
        if state.releases_offered {
            content = content.child(self.release_section(state, busy));
        }
        content = content.child(self.fedora_section(state, busy, &this));
        content = content.children(self.firmware_section(state, &this));
        if state.reboot_refused {
            content = content.child(
                div()
                    .text_size(px(design::TEXT_SMALL))
                    .text_color(rgb(crate::theme::URGENT))
                    .child("The system refused to restart. The update still waits, and restarting from the power menu uses it."),
            );
        }

        crate::panel::measured_chrome(
            self.geometry,
            content,
            |this| &mut this.geometry.height,
            window,
            cx,
        )
    }
}

impl UpdatesPanelView {
    /// The kumaOS section: what the release check said, and the one
    /// action that installs a release.
    fn release_section(&self, state: &UpdatesState, busy: bool) -> Div {
        let mut section = section("icons/layers.svg", "kumaOS", None);
        let release = state.release.as_ref();
        let running = release.and_then(|r| r.running.clone());

        if let Some(staged) = state.staged.as_ref().filter(|s| s.job == Job::Release) {
            let name = staged
                .version
                .as_ref()
                .map(|v| format!("kumaOS {v} is ready"))
                .unwrap_or_else(|| "The new release is ready".to_string());
            let back = running
                .map(|v| format!("{v} stays on this computer if you need to go back."))
                .unwrap_or_else(|| {
                    "The version you have now stays on this computer if you need to go back."
                        .to_string()
                });
            return section.child(
                boxed()
                    .child(status(
                        Some("icons/circle-check.svg"),
                        name,
                        format!("It's used after you restart. {back}"),
                    ))
                    .child(action_row(self.restart_button("restart-release"))),
            );
        }

        if state.applying == Some(Job::Release) {
            let name = release
                .and_then(|r| r.latest.as_ref())
                .map(|v| format!("Installing kumaOS {v}"))
                .unwrap_or_else(|| "Installing the latest release".to_string());
            let fallback = if release.map(|r| r.lane) == Some(Lane::Delta) {
                "Building the release with your setup. This can take a while."
            } else {
                "Downloading the release. This can take a while."
            };
            return section.child(
                boxed()
                    .child(title(name))
                    .child(progress_line(state.progress.clone(), fallback))
                    .children(
                        state
                            .applying_overdue
                            .then(|| self.overdue("release", UpdatesState::check)),
                    ),
            );
        }

        match release {
            Some(release) => {
                section = section.children(self.release_verdict(release, busy));
                if let Some(err) = &state.release_error {
                    section = section.child(line(format!("The last check failed: {err}")));
                }
            }
            None if state.release_error.is_some() => {
                let err = state.release_error.clone().unwrap_or_default();
                section = section.child(
                    boxed()
                        .child(title("Couldn't check for kumaOS releases"))
                        .child(error_text(err)),
                );
            }
            None if state.checking => section = section.child(line("Checking for releases...")),
            None => section = section.child(line("Not checked yet.")),
        }
        if let Some((Job::Release, outcome)) = &state.outcome {
            section = section.child(outcome_view(Job::Release, outcome));
        }
        section
    }

    /// The release check's verdict, with its Install button when there
    /// is something to install.
    fn release_verdict(&self, release: &ReleaseCheck, busy: bool) -> Vec<AnyElement> {
        let running = release.running.as_deref();
        let latest = release.latest.as_deref();
        let built_here = release.lane == Lane::Delta;
        match release.status {
            ReleaseStatus::Current => {
                let source = if built_here {
                    "built on this computer"
                } else {
                    "from the published image"
                };
                let what = running
                    .map(|v| format!("kumaOS {v}, {source}."))
                    .unwrap_or_else(|| format!("kumaOS, {source}."));
                vec![
                    boxed()
                        .child(status(
                            Some("icons/circle-check.svg"),
                            "You have the latest release",
                            what,
                        ))
                        .into_any_element(),
                ]
            }
            ReleaseStatus::Behind => {
                let name = latest
                    .map(|v| format!("kumaOS {v} is out"))
                    .unwrap_or_else(|| "A new kumaOS release is out".to_string());
                let you = running
                    .map(|v| format!("You have {v}. "))
                    .unwrap_or_default();
                let how = if built_here {
                    "It's built here with your setup added, and used after you restart."
                } else {
                    "It downloads now and is used after you restart."
                };
                let label = latest
                    .map(|v| format!("Install {v}"))
                    .unwrap_or_else(|| "Install it".to_string());
                let theme = crate::theme::current();
                let card = boxed()
                    .bg(rgba((theme.accent << 8) | 0x1F))
                    .border_1()
                    .border_color(rgba((theme.accent << 8) | 0x40))
                    .child(status(None, name, format!("{you}{how}")))
                    .when(!busy, |el| {
                        el.child(action_row(self.install_button(&label)))
                    });
                vec![card.into_any_element()]
            }
            ReleaseStatus::Unknown => {
                let name = latest
                    .map(|v| format!("Is {v} new to you?"))
                    .unwrap_or_else(|| "Is the latest release new to you?".to_string());
                let card = boxed()
                    .child(status(
                        Some("icons/info.svg"),
                        name,
                        "This computer was built here and has no record of a release, so kuma \
                         can't tell. Installing checks first, and changes nothing if you already \
                         have it. Your own setup is added to the release.",
                    ))
                    .when(!busy, |el| {
                        el.child(action_row(self.install_button("Install the latest")))
                    });
                vec![card.into_any_element()]
            }
        }
    }

    /// The Fedora updates section: the package list and its Update
    /// button, or the warning that comes first on the published image.
    fn fedora_section(&self, state: &UpdatesState, busy: bool, this: &WeakEntity<Self>) -> Div {
        let aside = fedora_aside(state.updates.len(), state.waiting.len(), state.security);
        let mut section = section("icons/package.svg", "Fedora updates", aside);

        match state.staged.as_ref().map(|s| s.job) {
            Some(Job::Fedora) => {
                return section.child(
                    boxed()
                        .child(status(
                            Some("icons/circle-check.svg"),
                            "Fedora updates are ready",
                            "They're used after you restart.",
                        ))
                        .child(action_row(self.restart_button("restart-fedora"))),
                );
            }
            Some(Job::Release) => {
                return section.child(line("Checked again after you restart."));
            }
            None => {}
        }

        if state.applying == Some(Job::Fedora) {
            return section
                .child(progress_line(
                    state.progress.clone(),
                    "Building the update on this computer. This can take a while.",
                ))
                .children(
                    state
                        .applying_overdue
                        .then(|| self.overdue("fedora", UpdatesState::check)),
                );
        }

        if state.updates.is_empty() && state.waiting.is_empty() {
            section = match (&state.check_error, state.checked_at) {
                (Some(err), _) => section.child(
                    boxed()
                        .child(title("Couldn't check for Fedora updates"))
                        .child(error_text(err.clone())),
                ),
                (None, None) => section.child(line("Checking...")),
                (None, Some(_)) => section.child(boxed().child(status(
                    Some("icons/circle-check.svg"),
                    "Everything is current",
                    "No Fedora updates are waiting.",
                ))),
            };
        } else {
            // the settings come first: after an install, they are what
            // the person is waiting for (#220)
            if !state.waiting.is_empty() {
                section = section.child(waiting_card(&state.waiting));
            }
            if !state.updates.is_empty() {
                section = section.child(package_list(&state.updates));
            }
            if let Some(err) = &state.check_error {
                section = section.child(line(format!(
                    "The last check for Fedora updates failed: {err}"
                )));
            }
            if !busy {
                section = if self.confirming {
                    section.child(self.confirm_box(state, this))
                } else {
                    section.child(self.fedora_footer(state, this))
                };
            }
        }
        if let Some((Job::Fedora, outcome)) = &state.outcome {
            section = section.child(outcome_view(Job::Fedora, outcome));
        }
        section
    }

    /// The note beside Update: what the build does to this computer.
    fn fedora_footer(&self, state: &UpdatesState, this: &WeakEntity<Self>) -> Div {
        let only_settings = state.updates.is_empty();
        let note = match state.lane() {
            Some(Lane::Fetch) if only_settings => {
                "Your settings are built on this computer, so it stops using the published \
                 kumaOS image. Later releases are then built here too, which takes longer."
            }
            Some(Lane::Fetch) => {
                "Fedora updates are built on this computer, so it stops using the published \
                 kumaOS image. Later releases are then built here too, which takes longer."
            }
            Some(Lane::Delta) => "Built on this computer, and used after you restart.",
            None => "",
        };
        // the release keeps the published image, so it gets the filled
        // button when both are on offer
        let variant = if state.release_behind() {
            kit::ButtonVariant::Ghost
        } else {
            kit::ButtonVariant::Primary
        };
        let needs_confirm = state.fedora_needs_confirm();
        let view = this.clone();
        let updates = self.state.clone();
        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .when(!note.is_empty(), |el| el.child(note_line(note)))
            .child(action_row(kit::button(
                "apply-updates",
                "Update",
                None,
                variant,
                move |_, _, cx| {
                    if needs_confirm {
                        let _ = view.update(cx, |this, cx| {
                            this.confirming = true;
                            cx.notify();
                        });
                    } else {
                        updates.update(cx, |state, cx| state.apply(Job::Fedora, cx));
                    }
                },
            )))
    }

    /// The warning before Fedora updates move this computer off the
    /// published image. When kuma has not said where the system comes
    /// from, it says "if", because the move is the hard one to undo.
    fn confirm_box(&self, state: &UpdatesState, this: &WeakEntity<Self>) -> Div {
        let known = state.lane() == Some(Lane::Fetch);
        let what = match (state.updates.is_empty(), state.waiting.is_empty()) {
            (true, false) => "your settings",
            (false, false) => "your settings and Fedora updates",
            _ => "Fedora updates",
        };
        let body = if known {
            format!(
                "This computer uses the published kumaOS image. To add {what}, kuma builds a new \
                 image here, which can take a while. After that, kumaOS releases are built here too."
            )
        } else {
            format!(
                "If this computer uses the published kumaOS image, adding {what} moves it to an \
                 image built here, which can take a while. After that, kumaOS releases are built \
                 here too."
            )
        };
        let stay = stay_note(state.release.as_ref());
        let cancel = {
            let view = this.clone();
            move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut gpui::App| {
                let _ = view.update(cx, |this, cx| {
                    this.confirming = false;
                    cx.notify();
                });
            }
        };
        let build = {
            let view = this.clone();
            let updates = self.state.clone();
            move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut gpui::App| {
                let _ = view.update(cx, |this, cx| {
                    this.confirming = false;
                    cx.notify();
                });
                updates.update(cx, |state, cx| state.apply(Job::Fedora, cx));
            }
        };
        boxed()
            .child(title("Build the update on this computer?"))
            .child(line(body))
            .when_some(stay, |el, stay| el.child(line(stay)))
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .child(kit::button(
                        "confirm-cancel",
                        "Cancel",
                        None,
                        kit::ButtonVariant::Ghost,
                        cancel,
                    ))
                    .child(kit::button(
                        "confirm-build",
                        "Build and update",
                        None,
                        kit::ButtonVariant::Primary,
                        build,
                    )),
            )
    }

    /// The Firmware section: hidden where fwupd updates nothing, and
    /// before its first answer unless that answer failed.
    fn firmware_section(&self, state: &UpdatesState, this: &WeakEntity<Self>) -> Option<Div> {
        let list = state.firmware.as_ref();
        if list.is_none_or(|list| list.devices.is_empty()) && state.firmware_error.is_none() {
            return None;
        }
        let count = state.firmware_count();
        let waiting = state.firmware_waiting();
        let aside = if let Some(id) = &state.firmware_installing {
            let ix = list
                .and_then(|list| list.updates.iter().position(|u| &u.device_id == id))
                .map_or(1, |ix| ix + 1);
            Some(format!("installing {ix} of {}", count.max(1)))
        } else if count > 0 {
            let mut text = if count == 1 {
                "1 update".to_string()
            } else {
                format!("{count} updates")
            };
            if state.firmware_error.is_some()
                && let Some(at) = state.firmware_checked
            {
                text = format!(
                    "{text}, as of {}",
                    crate::relative_time::ago(Instant::now().duration_since(at))
                );
            }
            Some(text)
        } else {
            None
        };
        let mut section = section("icons/cpu.svg", "Firmware", aside);

        if let Some(err) = &state.firmware_error {
            let kept = if list.is_some_and(|list| !list.updates.is_empty()) {
                " Showing what it listed before."
            } else {
                ""
            };
            section = section.child(
                div()
                    .flex()
                    .items_start()
                    .gap_2()
                    .child(
                        gpui::svg()
                            .path("icons/alert.svg")
                            .size(px(14.))
                            .flex_none()
                            .mt(px(1.5))
                            .text_color(rgb(crate::theme::URGENT)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(design::TEXT_SMALL))
                            .text_color(rgb(crate::theme::URGENT))
                            .child(SharedString::from(format!(
                                "Couldn't check firmware: {err}.{kept}"
                            ))),
                    ),
            );
        } else if let Some(stale) = list.and_then(|list| list.stale.clone()) {
            section = section.child(line(stale));
        }

        if !waiting.is_empty() {
            let names = waiting.join(", ");
            let installed = match &state.firmware_outcome {
                Some((name, InstallOutcome::Installed)) if waiting.contains(name) => {
                    format!("{name} is installed")
                }
                _ if waiting.len() == 1 => format!("{names} is installed"),
                _ => "Firmware is installed".to_string(),
            };
            section = section.child(
                boxed()
                    .child(status(
                        Some("icons/circle-check.svg"),
                        installed,
                        if waiting.len() == 1 {
                            "It takes effect when you restart.".to_string()
                        } else {
                            format!("{names} take effect when you restart.")
                        },
                    ))
                    .child(action_row(self.restart_button("restart-firmware"))),
            );
        }

        let updates = list.map(|list| list.updates.clone()).unwrap_or_default();
        if updates.is_empty() && state.firmware_error.is_none() {
            if waiting.is_empty() {
                let devices = list.map(|list| list.devices.clone()).unwrap_or_default();
                let summary = match devices.len() {
                    1 => format!("{} is up to date.", devices[0]),
                    n => format!("{n} devices are up to date."),
                };
                section = section.child(boxed().child(status(
                    Some("icons/circle-check.svg"),
                    "Firmware is current",
                    summary,
                )));
            }
        } else {
            let failed_check = state.firmware_error.is_some();
            let mut rows = div()
                .flex()
                .flex_col()
                .gap(px(4.))
                .when(failed_check, |el| el.opacity(0.6));
            for (ix, update) in updates.iter().enumerate() {
                rows = rows.child(self.firmware_row(ix, update, state, failed_check, this));
                if state.firmware_installing.as_deref() == Some(update.device_id.as_str()) {
                    let progress = match state.firmware_progress {
                        Some(percent) => format!(
                            "Writing to the device · {percent}%. Don't turn the computer off."
                        ),
                        None => "Starting the install. Don't turn the computer off.".to_string(),
                    };
                    let fraction = state.firmware_progress.unwrap_or(0) as f32 / 100.;
                    rows = rows.child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(6.))
                            .pl(px(42.))
                            .child(
                                div()
                                    .h(px(4.))
                                    .rounded(px(2.))
                                    .bg(rgb(crate::theme::current().surface))
                                    .child(
                                        div()
                                            .h(px(4.))
                                            .rounded(px(2.))
                                            .w(gpui::relative(fraction))
                                            .bg(rgb(crate::theme::current().accent)),
                                    ),
                            )
                            .child(line(progress)),
                    );
                    if state.firmware_overdue {
                        rows = rows.child(
                            self.overdue("firmware", UpdatesState::check_firmware)
                                .pl(px(42.)),
                        );
                    }
                }
                if self.confirming_firmware.as_deref() == Some(update.device_id.as_str()) {
                    rows = rows.child(self.firmware_confirm(update, this));
                }
            }
            section = section.child(rows);
            if failed_check {
                let updates_state = self.state.clone();
                section = section.child(action_row(kit::button(
                    "firmware-check-again",
                    "Check again",
                    Some("icons/refresh.svg"),
                    kit::ButtonVariant::Ghost,
                    move |_, _, cx| updates_state.update(cx, |state, cx| state.check_firmware(cx)),
                )));
            } else {
                section = section.child(note_line(
                    "Firmware is written to the device itself, so unlike kumaOS it can't be rolled \
                     back by restarting into the old version. Keep a laptop plugged in while it installs.",
                ));
            }
        }
        if updates.is_empty() && state.firmware_error.is_some() {
            let updates_state = self.state.clone();
            section = section.child(action_row(kit::button(
                "firmware-check-again",
                "Check again",
                Some("icons/refresh.svg"),
                kit::ButtonVariant::Ghost,
                move |_, _, cx| updates_state.update(cx, |state, cx| state.check_firmware(cx)),
            )));
        }

        match &state.firmware_outcome {
            Some((name, InstallOutcome::Failed(err))) => {
                section = section.child(
                    boxed()
                        .child(
                            div()
                                .text_size(px(design::TEXT_HEADING))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(crate::theme::URGENT))
                                .child(SharedString::from(format!(
                                    "{name}'s firmware didn't install"
                                ))),
                        )
                        .child(error_text(err.clone())),
                );
            }
            Some((_, InstallOutcome::Cancelled)) => {
                section = section.child(line("Cancelled. Nothing was changed."));
            }
            Some((name, InstallOutcome::Installed)) if !waiting.contains(name) => {
                section = section.child(line(format!(
                    "{name}'s new firmware is installed and in use."
                )));
            }
            _ => {}
        }
        Some(section)
    }

    /// One device: its icon, name, and versions, and its own Install.
    fn firmware_row(
        &self,
        ix: usize,
        update: &FirmwareUpdate,
        state: &UpdatesState,
        failed_check: bool,
        this: &WeakEntity<Self>,
    ) -> Div {
        let theme = crate::theme::current();
        let icon = match update.kind {
            DeviceKind::Storage => "icons/drive.svg",
            DeviceKind::System => "icons/shield.svg",
            DeviceKind::Other => "icons/cpu.svg",
        };
        let installing = state.firmware_installing.as_deref();
        let action: AnyElement = if installing == Some(update.device_id.as_str()) {
            div().into_any_element()
        } else if installing.is_some() {
            line("Waiting").flex_none().into_any_element()
        } else if failed_check || self.confirming_firmware.is_some() {
            div().into_any_element()
        } else {
            let confirm_id = update.device_id.clone();
            let view = this.clone();
            kit::button(
                SharedString::from(format!("firmware-install-{ix}")),
                "Install",
                None,
                kit::ButtonVariant::Ghost,
                move |_, _, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.confirming_firmware = Some(confirm_id.clone());
                        cx.notify();
                    });
                },
            )
            .into_any_element()
        };
        let mut detail = format!("{} → {}", update.current, update.new);
        if update.needs_restart {
            detail.push_str(" · applied when you restart");
        }
        div()
            .flex()
            .items_center()
            .gap(px(10.))
            .py(px(4.))
            .child(
                div()
                    .flex_none()
                    .size(px(32.))
                    .rounded(px(8.))
                    .bg(rgb(theme.surface))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        gpui::svg()
                            .path(icon)
                            .size(px(16.))
                            .text_color(rgb(theme.text_dim)),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .truncate()
                            .text_size(px(design::TEXT_BODY))
                            .text_color(rgb(theme.text))
                            .child(SharedString::from(update.name.clone())),
                    )
                    .child(line(detail).truncate()),
            )
            .child(action)
    }

    /// The question before a firmware install: it can't be undone.
    fn firmware_confirm(&self, update: &FirmwareUpdate, this: &WeakEntity<Self>) -> Div {
        let source = match &update.vendor {
            Some(vendor) => format!(
                "Version {} → {}, from {vendor} through the Linux Vendor Firmware Service.",
                update.current, update.new
            ),
            None => format!("Version {} → {}.", update.current, update.new),
        };
        let cancel = {
            let view = this.clone();
            move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut gpui::App| {
                let _ = view.update(cx, |this, cx| {
                    this.confirming_firmware = None;
                    cx.notify();
                });
            }
        };
        let install = {
            let view = this.clone();
            let updates = self.state.clone();
            let update = update.clone();
            move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut gpui::App| {
                let _ = view.update(cx, |this, cx| {
                    this.confirming_firmware = None;
                    cx.notify();
                });
                updates.update(cx, |state, cx| state.install_firmware(update.clone(), cx));
            }
        };
        let warning = crate::theme::WARNING;
        boxed()
            .child(title(format!("Install firmware on the {}?", update.name)))
            .child(line(source))
            .child(
                div()
                    .flex()
                    .items_start()
                    .gap_2()
                    .child(
                        gpui::svg()
                            .path("icons/alert.svg")
                            .size(px(14.))
                            .flex_none()
                            .mt(px(1.5))
                            .text_color(rgb(warning)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(design::TEXT_SMALL))
                            .text_color(rgb(warning))
                            .child(
                                "This can't be undone. Don't turn the computer off until it finishes. \
                                 You'll be asked for your password.",
                            ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .child(kit::button(
                        "firmware-cancel",
                        "Cancel",
                        None,
                        kit::ButtonVariant::Ghost,
                        cancel,
                    ))
                    .child(kit::button(
                        "firmware-confirm",
                        "Install firmware",
                        Some("icons/updates.svg"),
                        kit::ButtonVariant::Primary,
                        install,
                    )),
            )
    }

    fn install_button(&self, label: &str) -> gpui::Stateful<Div> {
        let state = self.state.clone();
        kit::button(
            "install-release",
            label,
            Some("icons/updates.svg"),
            kit::ButtonVariant::Primary,
            move |_, _, cx| {
                state.update(cx, |state, cx| state.apply(Job::Release, cx));
            },
        )
    }

    /// Said under an install that has run far past its time. It may
    /// still finish, so its section keeps its place and its result.
    fn overdue(
        &self,
        id: &'static str,
        check: fn(&mut UpdatesState, &mut gpui::Context<UpdatesState>),
    ) -> Div {
        let state = self.state.clone();
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(line(
                "This is taking much longer than expected. It may still be running, so don't turn \
                 the computer off.",
            ))
            .child(action_row(kit::button(
                SharedString::from(format!("{id}-overdue-check")),
                "Check again",
                Some("icons/refresh.svg"),
                kit::ButtonVariant::Ghost,
                move |_, _, cx| state.update(cx, check),
            )))
    }

    fn restart_button(&self, id: &'static str) -> gpui::Stateful<Div> {
        let state = self.state.clone();
        kit::button(
            id,
            "Restart now",
            Some("icons/power.svg"),
            kit::ButtonVariant::Destructive,
            move |_, _, cx| {
                state.update(cx, |state, cx| state.restart(cx));
            },
        )
    }
}

/// How to stay on the published image instead, when this computer is
/// known to use it: with a release waiting, that comes first.
fn stay_note(release: Option<&ReleaseCheck>) -> Option<String> {
    let release = release.filter(|release| release.lane == Lane::Fetch)?;
    Some(match (release.status, release.latest.as_ref()) {
        (ReleaseStatus::Behind, Some(v)) => format!(
            "To stay on the published image, install {v} and wait for the next release instead."
        ),
        (ReleaseStatus::Behind, None) => {
            "To stay on the published image, install the new release and wait for the next one \
             instead."
                .to_string()
        }
        _ => "To stay on the published image, wait for the next release instead.".to_string(),
    })
}

/// What an action ended with, other than staging: nothing new,
/// cancelled, or kuma's error.
fn outcome_view(job: Job, outcome: &ApplyOutcome) -> AnyElement {
    match outcome {
        ApplyOutcome::NothingNew => div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(title("Already up to date"))
            .child(line(
                "kuma found nothing new to install, so nothing changed and there's nothing to \
                 restart for.",
            ))
            .into_any_element(),
        ApplyOutcome::Cancelled => line("Cancelled. Nothing was changed.").into_any_element(),
        ApplyOutcome::Failed(err) => {
            let heading = match job {
                Job::Release => "The release didn't install",
                Job::Fedora => "The update failed",
            };
            boxed()
                .child(
                    div()
                        .text_size(px(design::TEXT_HEADING))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(crate::theme::URGENT))
                        .child(heading),
                )
                .child(error_text(err.clone()))
                .into_any_element()
        }
        // a staged result is shown as the section's own state
        ApplyOutcome::Staged { .. } => div().into_any_element(),
    }
}

/// The Fedora section's aside: how many packages and settings wait,
/// and how many of the packages are security fixes.
fn fedora_aside(packages: usize, settings: usize, security: u32) -> Option<String> {
    let plural =
        |n: usize, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
    let mut text = match (packages, settings) {
        (0, 0) => return None,
        (0, s) => format!("{} waiting", plural(s, "setting", "settings")),
        (p, 0) => format!("{p} waiting"),
        (p, s) => format!(
            "{}, {}",
            plural(s, "setting", "settings"),
            plural(p, "package", "packages")
        ),
    };
    if packages > 0 && security > 0 {
        text.push_str(&format!(", {security} for security"));
    }
    Some(text)
}

/// The settings kuma.toml asks for that only an update adds (#220): why
/// they are here, then each one on a line, what it is on the left.
fn waiting_card(waiting: &[WaitingSetting]) -> Div {
    let theme = crate::theme::current();
    boxed()
        .child(status(
            Some("icons/sliders.svg"),
            "Your settings need an update",
            "You chose these, and this computer doesn't have them yet. One update adds them, \
             ready after you restart.",
        ))
        .child(
            div()
                .flex()
                .flex_col()
                .pt(px(6.))
                .border_t_1()
                .border_color(rgb(theme.divider))
                .children(waiting.iter().map(|setting| {
                    div()
                        .flex()
                        .items_center()
                        .gap(px(10.))
                        .h(px(ROW_H))
                        .px_1()
                        .child(
                            div()
                                .flex_none()
                                .text_size(px(design::TEXT_BODY))
                                .text_color(rgb(theme.text))
                                .child(setting.label),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .justify_end()
                                .text_size(px(design::TEXT_SMALL))
                                .text_color(rgb(theme.text))
                                .truncate()
                                .child(SharedString::from(setting.value.clone())),
                        )
                })),
        )
}

/// A section: its heading, with a small accent icon and a dim aside on
/// the right, over the section's content.
fn section(icon: &'static str, name: &'static str, aside: Option<String>) -> Div {
    let theme = crate::theme::current();
    let heading = div()
        .flex()
        .items_center()
        .gap_2()
        .child(
            gpui::svg()
                .path(icon)
                .size(px(16.))
                .flex_none()
                .text_color(rgb(theme.accent)),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(px(design::TEXT_BODY))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(theme.text))
                .child(name),
        )
        .when_some(aside, |el, aside| {
            el.child(
                div()
                    .flex_none()
                    .text_size(px(design::TEXT_SMALL))
                    .text_color(rgb(theme.text_dim))
                    .child(SharedString::from(aside)),
            )
        });
    div().flex().flex_col().gap(px(10.)).child(heading)
}

/// What a section's state is, in a line and a dim line under it, with
/// an icon in front when one helps.
fn status(
    icon: Option<&'static str>,
    name: impl Into<SharedString>,
    detail: impl Into<SharedString>,
) -> Div {
    let accent = crate::theme::current().accent;
    div()
        .flex()
        .items_start()
        .gap(px(10.))
        .when_some(icon, |el, icon| {
            el.child(
                gpui::svg()
                    .path(icon)
                    .size(px(16.))
                    .flex_none()
                    .mt(px(1.))
                    .text_color(rgb(accent)),
            )
        })
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_0p5()
                .child(title(name))
                .child(line(detail)),
        )
}

/// A dim note with an info icon, on its own line above a button.
fn note_line(text: &'static str) -> Div {
    let dim = crate::theme::current().text_dim;
    div()
        .flex()
        .items_start()
        .gap_2()
        .child(
            gpui::svg()
                .path("icons/info.svg")
                .size(px(14.))
                .flex_none()
                .mt(px(1.5))
                .text_color(rgb(dim)),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(px(design::TEXT_SMALL))
                .text_color(rgb(dim))
                .child(text),
        )
}

fn title(text: impl Into<SharedString>) -> Div {
    div()
        .text_size(px(design::TEXT_HEADING))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(crate::theme::current().text))
        .child(text.into())
}

fn line(text: impl Into<SharedString>) -> Div {
    div()
        .text_size(px(design::TEXT_SMALL))
        .text_color(rgb(crate::theme::current().text_dim))
        .child(text.into())
}

/// kuma's own words, in the body color so they read as the message.
fn error_text(text: String) -> Div {
    div()
        .text_size(px(design::TEXT_SMALL))
        .text_color(rgb(crate::theme::current().text))
        .child(SharedString::from(text))
}

/// The newest step line, or what the action is doing in words.
fn progress_line(progress: Option<String>, fallback: &str) -> Div {
    line(progress.unwrap_or_else(|| fallback.to_string())).truncate()
}

fn action_row(button: gpui::Stateful<Div>) -> Div {
    div().flex().justify_end().child(button)
}

/// A quiet box for a section's state, a question or a failure.
fn boxed() -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(10.))
        .p_3()
        .rounded(px(10.))
        .bg(rgb(crate::theme::current().surface))
}

/// The moved packages, one line each, in a box. A list too long for
/// the box scrolls, and fades at the bottom so no row looks cut off.
fn package_list(updates: &[PackageUpdate]) -> AnyElement {
    let surface = crate::theme::current().surface;
    let scrolls = updates.len() as f32 * ROW_H + LIST_PAD * 2. > LIST_MAX;
    let rows = div()
        .id("update-list")
        .flex()
        .flex_col()
        .max_h(px(LIST_MAX))
        .overflow_y_scroll()
        .px(px(8.))
        .pt(px(LIST_PAD))
        // room under the last row, so the fade never hides it
        .pb(px(if scrolls { FADE - ROW_H / 2. } else { LIST_PAD }))
        .children(
            updates
                .iter()
                .enumerate()
                .map(|(ix, update)| update_row(ix, update).flex_none()),
        );
    let shade = |amount: f32| gpui::Hsla::from(rgb(surface)).opacity(amount);
    div()
        .relative()
        .rounded(px(10.))
        .bg(rgb(surface))
        .child(rows)
        .when(scrolls, |el| {
            el.child(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .bottom_0()
                    .h(px(FADE))
                    .rounded_b(px(10.))
                    .bg(gpui::linear_gradient(
                        180.,
                        gpui::linear_color_stop(shade(0.), 0.),
                        gpui::linear_color_stop(shade(1.), 1.),
                    )),
            )
        })
        .into_any_element()
}

/// A Fedora version without its release's `.fc45` and architecture
/// ending, which is the same on every row: `26.2.8-1.fc45.x86_64`
/// reads `26.2.8-1`.
fn short_version(version: &str) -> &str {
    if let Some(at) = version.rfind(".fc") {
        let rest = &version[at + 3..];
        let digits = rest.chars().take_while(char::is_ascii_digit).count();
        if digits > 0 && (rest.len() == digits || rest[digits..].starts_with('.')) {
            return &version[..at];
        }
    }
    version
}

/// One moved package on one line: its severity badge (or the badge's
/// space, so the names line up), the name, and the versions it moves
/// between on the right, the new one brighter. The list arrives
/// worst-first from `kuma`, so the badges confirm what the order says.
fn update_row(ix: usize, update: &PackageUpdate) -> Div {
    let theme = crate::theme::current();
    div()
        .flex()
        .items_center()
        .gap(px(10.))
        .h(px(ROW_H))
        .px_1()
        .child(severity_badge(ix, update.severity.as_deref()))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(px(design::TEXT_BODY))
                .text_color(rgb(theme.text))
                .truncate()
                .child(update.name.clone()),
        )
        .child(
            div()
                .flex()
                .flex_none()
                .gap_1()
                .text_size(px(design::TEXT_SMALL))
                .text_color(rgb(theme.text_dim))
                .child(SharedString::from(format!(
                    "{} →",
                    short_version(&update.from)
                )))
                .child(
                    div()
                        .text_color(rgb(theme.text))
                        .child(SharedString::from(short_version(&update.to).to_string())),
                ),
        )
}

/// The severity badge: glyphs, not words, one per level of kuma's
/// scale plus the no-advisory null, tinted by the same three visual
/// classes. Critical rings the bell (urgent red), important locks the
/// shield (the accent: a security advisory that matters), moderate
/// holds the plain shield and low the info dot, both dim, and a null
/// severity (bugfix, enhancement) earns no badge at all: the absence
/// of news is not a color.
fn severity_badge(ix: usize, severity: Option<&str>) -> AnyElement {
    let (icon, color, word) = match severity {
        Some("critical") => ("icons/alert.svg", crate::theme::URGENT, "critical"),
        Some("important") => (
            "icons/shield-lock.svg",
            crate::theme::current().accent,
            "important",
        ),
        Some("moderate") => (
            "icons/shield.svg",
            crate::theme::current().text_dim,
            "moderate",
        ),
        // low, and any severity a future kuma adds: the quiet class
        Some(_) => ("icons/info.svg", crate::theme::current().text_dim, "low"),
        None => return div().w(px(14.)).flex_none().into_any_element(),
    };
    div()
        .id(SharedString::from(format!("update-severity-{ix}")))
        .flex_none()
        .tooltip(kit::text_tooltip(SharedString::from(format!(
            "Security advisory: {word}"
        ))))
        .child(
            // the glyph carries the vocabulary the shapes abstract: the
            // hover names the tier, the severity stays a word somewhere
            gpui::svg().path(icon).size(px(14.)).text_color(rgb(color)),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::{Lane, ReleaseCheck, ReleaseStatus, fedora_aside, short_version, stay_note};

    #[test]
    fn the_aside_counts_settings_and_packages() {
        assert_eq!(fedora_aside(0, 0, 0), None);
        assert_eq!(
            fedora_aside(11, 0, 1).as_deref(),
            Some("11 waiting, 1 for security")
        );
        assert_eq!(fedora_aside(0, 1, 0).as_deref(), Some("1 setting waiting"));
        assert_eq!(fedora_aside(0, 2, 0).as_deref(), Some("2 settings waiting"));
        assert_eq!(
            fedora_aside(11, 2, 1).as_deref(),
            Some("2 settings, 11 packages, 1 for security")
        );
    }

    #[test]
    fn a_version_drops_its_fedora_ending() {
        assert_eq!(short_version("26.2.8-1.fc45.x86_64"), "26.2.8-1");
        assert_eq!(short_version("20261117-3.fc45.noarch"), "20261117-3");
        assert_eq!(short_version("1.0-2.fc45"), "1.0-2");
        // not a Fedora ending: left as it is
        assert_eq!(short_version("2.0.fcx-1"), "2.0.fcx-1");
        assert_eq!(short_version("3.1-1.el9"), "3.1-1.el9");
    }

    #[test]
    fn staying_on_the_published_image_is_offered_only_where_it_is_used() {
        let note = |lane, status, latest: Option<&str>| {
            stay_note(Some(&ReleaseCheck {
                lane,
                status,
                running: None,
                latest: latest.map(str::to_string),
            }))
        };
        // a release waiting comes before the wait for the next one
        assert!(
            note(Lane::Fetch, ReleaseStatus::Behind, Some("1.2.0"))
                .unwrap()
                .contains("install 1.2.0")
        );
        assert!(
            note(Lane::Fetch, ReleaseStatus::Behind, None)
                .unwrap()
                .contains("install the new release")
        );
        assert!(
            !note(Lane::Fetch, ReleaseStatus::Current, Some("1.2.0"))
                .unwrap()
                .contains("install")
        );
        assert_eq!(
            note(Lane::Delta, ReleaseStatus::Behind, Some("1.2.0")),
            None
        );
        assert_eq!(stay_note(None), None);
    }
}
