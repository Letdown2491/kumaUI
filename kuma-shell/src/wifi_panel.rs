use gpui::{
    Context, Div, Entity, FocusHandle, Render, SharedString, Window, div, prelude::*, px, rgb, rgba,
};
use kuma_platform::design;
use zeroize::Zeroize as _;

use crate::controls;
use crate::keys::{Follow, KeyTarget as _};
use crate::panel_kit as kit;
use crate::sysmon::{AccessPoint, SysMon};

/// The Wi-Fi panel: the radio toggle, the network we are on, and the
/// visible APs. Opens from the Internet widget; the scan rides the
/// poll's panel-open gate plus a scan-now on open.
pub struct WifiPanelView {
    /// Set when this is a page of the quick settings panel, which
    /// draws the drawer around it.
    on_back: Option<kit::OnBack>,
    geometry: crate::panel::PanelGeometry,
    sysmon: Entity<SysMon>,
    /// The password card's state: which secured unknown network it
    /// opened on, the typed text, and the field's focus.
    password: Option<PasswordEdit>,
    /// The forget button's armed confirm: the ssid waiting for its
    /// second click, one arm at a time, expiring like the kit's row.
    armed_forget: Option<String>,
    /// Bumped on every arm; a pending disarm timer only disarms the
    /// arm it was minted for.
    forget_arm: u64,
    follow: Follow,
}

struct PasswordEdit {
    ssid: String,
    text: String,
    /// All of the text is selected (Ctrl+A): the next key replaces it.
    selected: bool,
    /// The eye button: the password drawn as typed, not as dots.
    shown: bool,
    /// Join was pressed and the answer is not back: the field stops
    /// taking keys and the button says so.
    joining: bool,
    /// Why the last join failed, under the field. The text stays,
    /// selected, so a retype replaces it.
    error: Option<String>,
    focus: FocusHandle,
}

impl PasswordEdit {
    fn new(ssid: String, focus: FocusHandle) -> Self {
        Self {
            ssid,
            text: String::new(),
            selected: false,
            shown: false,
            joining: false,
            error: None,
            focus,
        }
    }
}

impl Drop for PasswordEdit {
    // the password leaves memory with the card, as typing's own
    // edits leave none behind
    fn drop(&mut self) {
        self.text.zeroize();
    }
}

impl WifiPanelView {
    pub fn new(
        sysmon: Entity<SysMon>,
        _window: &mut Window,
        cx: &mut Context<Self>,
        geometry: crate::panel::PanelGeometry,
    ) -> Self {
        cx.observe(&sysmon, |this, _, cx| {
            this.settle_join(cx);
            cx.notify();
        })
        .detach();
        sysmon.update(cx, |sysmon, cx| sysmon.scan_wifi_now(cx));
        Self {
            on_back: None,
            geometry,
            sysmon,
            password: None,
            follow: Follow::default(),
            armed_forget: None,
            forget_arm: 0,
        }
    }

    /// The same view as a page inside another panel.
    pub fn embedded(mut self, on_back: kit::OnBack) -> Self {
        self.on_back = Some(on_back);
        self
    }

    /// Arm (or confirm) the forget for one ssid: the first click arms
    /// (label swaps to the question, self-disarms in 5s), the second
    /// fires. The kit's arm-then-confirm, keyed to a dynamic row.
    fn forget_clicked(&mut self, ssid: &str, cx: &mut Context<Self>) {
        if self.armed_forget.as_deref() == Some(ssid) {
            let ssid = ssid.to_string();
            self.armed_forget = None;
            self.sysmon
                .update(cx, |sysmon, cx| sysmon.request_wifi_forget(ssid, cx));
            cx.notify();
        } else {
            self.armed_forget = Some(ssid.to_string());
            self.forget_arm += 1;
            let stamp = self.forget_arm;
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(kit::CONFIRM_DISARM).await;
                let _ = this.update(cx, |this, cx| {
                    if this.forget_arm == stamp {
                        this.armed_forget = None;
                        cx.notify();
                    }
                });
            })
            .detach();
            cx.notify();
        }
    }

    /// One AP row's signal glyph: three runs of the feather arcs.
    fn signal_icon(strength: u8) -> &'static str {
        if strength >= 70 {
            "icons/wifi.svg"
        } else if strength >= 35 {
            "icons/wifi-mid.svg"
        } else {
            "icons/wifi-low.svg"
        }
    }

    /// Join with what the card holds. The card stays open, joining,
    /// until `settle_join` hears how it went.
    fn submit(&mut self, cx: &mut Context<Self>) {
        let Some(edit) = self.password.as_mut() else {
            return;
        };
        if edit.joining || edit.text.is_empty() {
            return;
        }
        edit.joining = true;
        edit.error = None;
        edit.selected = false;
        let (ssid, password) = (edit.ssid.clone(), edit.text.clone());
        self.sysmon.update(cx, |sysmon, cx| {
            sysmon.request_wifi_connect(ssid, Some(password), cx)
        });
        cx.notify();
    }

    /// A join the card is waiting on has an answer: success closes
    /// the card, a failure says why in it and selects the password.
    /// The card owns the failure, so the line above the list does
    /// not repeat it.
    fn settle_join(&mut self, cx: &mut Context<Self>) {
        let Some(edit) = self.password.as_mut() else {
            return;
        };
        if !edit.joining {
            return;
        }
        let failure = match &self.sysmon.read(cx).wifi_joined {
            Some((ssid, failure)) if *ssid == edit.ssid => failure.clone(),
            _ => return,
        };
        self.sysmon.update(cx, |sysmon, _| {
            sysmon.wifi_joined = None;
            sysmon.wifi_error = None;
        });
        match failure {
            Some(failure) => {
                edit.joining = false;
                edit.error = Some(failure);
                edit.selected = true;
            }
            None => self.password = None,
        }
    }

    /// The password card's key handling: Enter joins with what is
    /// typed, escape backs out, characters type silently, ctrl+v
    /// pastes (a 40-char vault password is typed once, by the
    /// password manager), ctrl+u starts over. While it joins, only
    /// escape counts: it closes the card and the join goes on.
    fn password_key(
        &mut self,
        event: &gpui::KeyDownEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(edit) = self.password.as_mut() else {
            return;
        };
        if edit.joining {
            if event.keystroke.key == "escape" {
                self.password = None;
                cx.stop_propagation();
                cx.notify();
            }
            return;
        }
        // any key drops a selection; only typing::edit keeps or makes one
        let mut selected = std::mem::take(&mut edit.selected);
        if selected {
            cx.notify();
            // Escape only drops the selection, leaving the password
            if event.keystroke.key == "escape" {
                cx.stop_propagation();
                return;
            }
        }
        match event.keystroke.key.as_str() {
            "enter" => {
                self.submit(cx);
                return;
            }
            "escape" => {
                self.password = None;
                // the field consumed the cancel: it must not bubble to
                // the panel chrome and close the whole panel with it
                cx.stop_propagation();
            }
            "up" | "down" | "left" | "right" => {
                cx.stop_propagation();
                return;
            }
            _ => {
                let edited =
                    crate::typing::edit(&mut edit.text, &mut selected, &event.keystroke, cx);
                edit.selected = selected;
                if !edited {
                    return;
                }
                edit.error = None;
            }
        }
        cx.notify();
    }

    fn ap_row(
        &mut self,
        point: &AccessPoint,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        if let Some(edit) = self
            .password
            .as_ref()
            .filter(|edit| edit.ssid == point.ssid)
        {
            return self.password_card(edit, point, window, cx);
        }
        let ssid = point.ssid.clone();
        let joins_blind = joins_blind(point);
        let joining = self.sysmon.read(cx).connecting_ssid.as_ref() == Some(&ssid);

        let mut row = div()
            .id(gpui::SharedString::from(format!("ap-{}", ssid)))
            .flex()
            .items_center()
            .gap_2()
            .px_3()
            .py_2()
            .rounded(px(design::RADIUS_INNER))
            .bg(rgb(if point.active {
                crate::theme::current().surface
            } else {
                crate::theme::current().inset
            }))
            .hover(|el| el.bg(rgb(crate::theme::current().surface_hover)))
            .child(
                gpui::svg()
                    .path(Self::signal_icon(point.strength))
                    .size(px(15.))
                    .text_color(rgb(if point.active {
                        crate::theme::current().accent
                    } else {
                        crate::theme::current().text
                    })),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(px(design::TEXT_BODY))
                    .text_color(rgb(if point.active {
                        crate::theme::current().accent
                    } else {
                        crate::theme::current().text
                    }))
                    .truncate()
                    .child(ssid.clone()),
            );
        if joining {
            row = row.child(
                div()
                    .text_size(px(design::TEXT_SMALL))
                    .text_color(rgb(crate::theme::current().text_dim))
                    .child("joining..."),
            );
        } else {
            if point.known {
                row = row.child(
                    gpui::svg()
                        .path("icons/check.svg")
                        .size(px(12.))
                        .text_color(rgb(crate::theme::current().text_dim)),
                );
            }
            if point.secured {
                row = row.child(
                    gpui::svg()
                        .path("icons/key.svg")
                        .size(px(12.))
                        .text_color(rgb(crate::theme::current().text_dim)),
                );
            }
        }
        if joins_blind {
            row = row.key_stop().on_click(cx.listener(move |this, _, _, cx| {
                this.sysmon.update(cx, |sysmon, cx| {
                    sysmon.request_wifi_connect(ssid.clone(), None, cx)
                });
            }));
        } else {
            row = row
                .key_stop()
                .on_click(cx.listener(move |this, _, window, cx| {
                    if this.password.as_ref().is_some_and(|edit| edit.ssid == ssid) {
                        return;
                    }
                    // Tab can leave it and come back
                    let focus = cx.focus_handle().tab_stop(true);
                    focus.focus(window, cx);
                    this.password = Some(PasswordEdit::new(ssid.clone(), focus));
                    cx.notify();
                }));
        }
        row
    }

    /// The network's row, opened in place to ask for its password:
    /// the name, the field with its eye button, why a join failed,
    /// and Cancel and Join. A long password keeps its end and the
    /// caret in view: the field shows its tail, clipped at the start.
    fn password_card(
        &self,
        edit: &PasswordEdit,
        point: &AccessPoint,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let theme = crate::theme::current();
        let focused = edit.focus.is_focused(window);
        let drawn = if edit.shown {
            edit.text.clone()
        } else {
            "\u{2022}".repeat(edit.text.chars().count())
        };
        let border = if edit.error.is_some() {
            crate::theme::URGENT
        } else if focused && !edit.joining {
            theme.accent
        } else {
            theme.divider
        };
        let field = div()
            .id("wifi-password")
            .h(px(36.))
            .pl(px(design::SPACE_MD))
            .pr(px(6.))
            .flex()
            .items_center()
            .gap(px(6.))
            .rounded(px(design::RADIUS_CONTROL))
            .bg(rgb(theme.inset))
            .border_2()
            .border_color(rgb(border))
            .cursor_text()
            .text_size(px(design::TEXT_BODY))
            .text_color(rgb(if edit.joining {
                theme.text_dim
            } else {
                theme.text
            }))
            .on_click(cx.listener(|this, _, window, cx| {
                if let Some(edit) = &this.password {
                    edit.focus.focus(window, cx);
                }
            }))
            .child(
                // end-aligned so an overflow clips the start; the
                // spacer takes the room back while the text fits
                div()
                    .debug_selector(|| "wifi-password-text".into())
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .overflow_hidden()
                    .flex()
                    .items_center()
                    .justify_end()
                    .child(
                        crate::typing::text(drawn, edit.selected)
                            .whitespace_nowrap()
                            .debug_selector(|| "wifi-password-typed".into()),
                    )
                    .when(focused && !edit.joining, |el| {
                        el.child(
                            div()
                                .debug_selector(|| "wifi-password-caret".into())
                                .flex_none()
                                .w(px(1.))
                                .h(px(18.))
                                .bg(rgb(theme.accent)),
                        )
                    })
                    .when(edit.text.is_empty(), |el| {
                        el.child(
                            div()
                                .flex_none()
                                .text_color(rgb(theme.text_dim))
                                .child("Password"),
                        )
                    })
                    .child(div().flex_1()),
            )
            .child(kit::icon_button(
                "wifi-password-show",
                if edit.shown {
                    "icons/eye-off.svg"
                } else {
                    "icons/eye.svg"
                },
                kit::ButtonVariant::Ghost,
                cx.listener(|this, _, _, cx| {
                    if let Some(edit) = this.password.as_mut() {
                        edit.shown = !edit.shown;
                        cx.notify();
                    }
                }),
            ));

        let buttons = div()
            .flex()
            .items_center()
            .gap_2()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(px(design::TEXT_SMALL))
                    .text_color(rgb(theme.text_dim))
                    .truncate()
                    .when(!edit.joining, |el| el.child("Enter to join")),
            )
            .child(kit::button(
                "wifi-password-cancel",
                "Cancel",
                None,
                kit::ButtonVariant::Ghost,
                cx.listener(|this, _, _, cx| {
                    this.password = None;
                    cx.notify();
                }),
            ))
            .child(kit::button(
                "wifi-password-join",
                if edit.joining { "Joining..." } else { "Join" },
                None,
                kit::ButtonVariant::Primary,
                cx.listener(|this, _, _, cx| this.submit(cx)),
            ));

        div()
            .id(gpui::SharedString::from(format!("ap-{}", point.ssid)))
            .track_focus(&edit.focus)
            .on_key_down(cx.listener(Self::password_key))
            .flex()
            .flex_col()
            .gap_2()
            .px_3()
            .pt_2()
            .pb_3()
            .rounded(px(design::RADIUS_INNER))
            .bg(rgb(theme.surface))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        gpui::svg()
                            .path(Self::signal_icon(point.strength))
                            .size(px(15.))
                            .text_color(rgb(theme.text)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(design::TEXT_BODY))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(rgb(theme.text))
                            .truncate()
                            .child(point.ssid.clone()),
                    )
                    .child(
                        gpui::svg()
                            .path("icons/key.svg")
                            .size(px(12.))
                            .text_color(rgb(theme.text_dim)),
                    ),
            )
            .child(field)
            .when_some(edit.error.clone(), |el, error| {
                el.child(
                    div()
                        .text_size(px(design::TEXT_SMALL))
                        .text_color(rgb(crate::theme::URGENT))
                        .child(error),
                )
            })
            .child(buttons)
    }

    /// measured-panel flow: the content height refines the panel
    /// height, so the list's length sets the surface's size.
    fn measured(
        &self,
        content: gpui::Div,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        if self.on_back.is_some() {
            return content.p(px(design::SPACE_XL)).into_any_element();
        }
        crate::panel::measured_chrome(
            self.geometry,
            content,
            |this| &mut this.geometry.height,
            window,
            cx,
        )
        .into_any_element()
    }
}

impl Render for WifiPanelView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let network = self.sysmon.read(cx).network.clone();
        let enabled = network.as_ref().is_some_and(|net| net.wifi_enabled);
        let sysmon_handle = self.sysmon.clone();

        let mut content = div()
            .flex()
            .flex_col()
            .pt(px(10.))
            .px(px(16.))
            .pb(px(12.))
            .gap_2()
            .child(match &self.on_back {
                Some(on_back) => kit::back_header("Wi-Fi", on_back.clone()),
                None => kit::pane_header("Wi-Fi"),
            })
            .child(controls::toggle_row(
                "wifi-radio-toggle",
                "icons/wifi.svg",
                "Wi-Fi radio",
                enabled,
                {
                    let sysmon_handle = sysmon_handle.clone();
                    move |_, _, cx| {
                        sysmon_handle.update(cx, |sysmon, cx| sysmon.request_wifi_toggle(cx));
                    }
                },
            ));

        let Some(network) = network else {
            content = content.child(kit::empty_state(
                "icons/wifi.svg",
                "Network unknown",
                "nmcli did not answer",
            ));
            return self.measured(content, window, cx);
        };

        // the VPN section, above the radio's gate: a wired machine (or
        // one with the radio off) still toggles its tunnel here. One
        // row per defined connection, the active one named connected.
        if !network.vpn_defined.is_empty() {
            let mut rows = Vec::new();
            for name in &network.vpn_defined {
                let active = network.vpn.as_deref() == Some(name.as_str());
                rows.push(
                    div()
                        .id(SharedString::from(format!("vpn-row-{name}")))
                        .flex()
                        .items_center()
                        .gap_2()
                        .px_2()
                        .py_1()
                        .child(
                            gpui::svg()
                                .path("icons/shield.svg")
                                .size(px(16.))
                                .text_color(rgb(if active {
                                    crate::theme::current().accent
                                } else {
                                    crate::theme::current().text_dim
                                })),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(px(design::TEXT_BODY))
                                .text_color(rgb(crate::theme::current().text))
                                .truncate()
                                .child(name.clone()),
                        )
                        .when(active, |el| {
                            el.child(
                                div()
                                    .text_size(px(design::TEXT_SMALL))
                                    .text_color(rgb(crate::theme::current().text_dim))
                                    .child("connected"),
                            )
                        })
                        .child(kit::button(
                            SharedString::from(format!("vpn-toggle-{name}")),
                            if active { "Disconnect" } else { "Connect" },
                            None,
                            if active {
                                kit::ButtonVariant::Ghost
                            } else {
                                kit::ButtonVariant::Primary
                            },
                            {
                                let name = name.clone();
                                let up = !active;
                                let sysmon_handle = sysmon_handle.clone();
                                move |_, _, cx| {
                                    sysmon_handle
                                        .update(cx, |sysmon, cx| sysmon.request_vpn(&name, up, cx))
                                }
                            },
                        )),
                );
            }
            content = content.child(kit::card_title("VPN")).children(rows);
        }

        if !enabled {
            content = content.child(kit::empty_state(
                "icons/wifi.svg",
                "Wi-Fi is off",
                "Turn the radio on to see networks",
            ));
            return self.measured(content, window, cx);
        }

        // the network we are on: pinned, named as connected, with the
        // forget affordance when it is also a saved connection
        if let Some(ssid) = &network.ssid {
            let saved_here = network.saved.contains(ssid);
            content = content.child(
                kit::card("wifi-connected").child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .px_2()
                        .py_1()
                        .child(
                            gpui::svg()
                                .path("icons/wifi.svg")
                                .size(px(16.))
                                .text_color(rgb(crate::theme::current().accent)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(px(design::TEXT_BODY))
                                .text_color(rgb(crate::theme::current().text))
                                .truncate()
                                .child(ssid.clone()),
                        )
                        .child(
                            div()
                                .text_size(px(design::TEXT_SMALL))
                                .text_color(rgb(crate::theme::current().text_dim))
                                .child("connected"),
                        )
                        .when(saved_here, |el| {
                            let forget_ssid = ssid.clone();
                            // the kit's arm-then-confirm, keyed to this
                            // row: rest is the quiet trash icon, the arm
                            // swaps in the question
                            if self.armed_forget.as_deref() == Some(ssid.as_str()) {
                                el.child(kit::button(
                                    "wifi-forget",
                                    "Forget this network?",
                                    Some("icons/trash.svg"),
                                    kit::ButtonVariant::Destructive,
                                    cx.listener(move |this, _, _, cx| {
                                        this.forget_clicked(&forget_ssid, cx)
                                    }),
                                ))
                            } else {
                                el.child(kit::icon_button(
                                    "wifi-forget",
                                    "icons/trash.svg",
                                    kit::ButtonVariant::Ghost,
                                    cx.listener(move |this, _, _, cx| {
                                        this.forget_clicked(&forget_ssid, cx)
                                    }),
                                ))
                            }
                        }),
                ),
            );
        }

        let points = networks(&network.access_points);

        content = content
            .child(
                div()
                    .h(px(1.))
                    .w_full()
                    .bg(rgba(crate::theme::current().divider_soft)),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(design::TEXT_BODY))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(rgb(crate::theme::current().text))
                            .child("Networks"),
                    )
                    .child(kit::button(
                        "wifi-rescan",
                        "Rescan",
                        Some("icons/refresh.svg"),
                        kit::ButtonVariant::Ghost,
                        cx.listener(|this, _, _, cx| {
                            this.sysmon
                                .update(cx, |sysmon, cx| sysmon.request_wifi_rescan(cx));
                        }),
                    )),
            )
            .when_some(self.sysmon.read(cx).wifi_error.clone(), |el, error| {
                el.child(
                    div()
                        .text_size(px(design::TEXT_SMALL))
                        .text_color(rgb(crate::theme::URGENT))
                        .child(error),
                )
            })
            .children(if points.is_empty() {
                vec![
                    kit::empty_state("icons/wifi.svg", "No networks found", "Try a rescan")
                        .into_any_element(),
                ]
            } else {
                // ten rows visible, the rest scroll: a long list must
                // not stretch the panel to the screen's edge
                vec![
                    self.follow
                        .clone()
                        .keep(
                            div()
                                .id("wifi-networks-list")
                                .flex()
                                .flex_col()
                                .gap_2()
                                .max_h(px(392.))
                                .overflow_y_scroll()
                                .children(
                                    points
                                        .iter()
                                        .map(|point| {
                                            self.ap_row(point, window, cx).into_any_element()
                                        })
                                        .collect::<Vec<_>>(),
                                ),
                        )
                        .into_any_element(),
                ]
            });

        self.measured(content, window, cx)
    }
}

/// The list's rows: one for each network, strongest first. A network
/// with several access points is listed once, at its strongest.
fn networks(points: &[AccessPoint]) -> Vec<AccessPoint> {
    let mut points = points.to_vec();
    points.sort_by_key(|point| std::cmp::Reverse(point.strength));
    let mut listed: Vec<AccessPoint> = Vec::new();
    for point in points {
        match listed.iter_mut().find(|row| row.ssid == point.ssid) {
            // the one in use may not be the strongest
            Some(row) => row.active |= point.active,
            None => listed.push(point),
        }
    }
    listed
}

/// A network nmcli can join as it is (open, or remembered): a press
/// connects. A secured stranger asks for its password instead.
fn joins_blind(point: &AccessPoint) -> bool {
    point.known || !point.secured
}

#[cfg(test)]
mod tests {
    use super::*;

    fn point(ssid: &str, strength: u8) -> AccessPoint {
        AccessPoint {
            ssid: ssid.into(),
            strength,
            secured: true,
            active: false,
            known: false,
        }
    }

    #[test]
    fn a_network_with_several_access_points_is_listed_once() {
        let mut far = point("Home", 40);
        // connected through the weaker one, as after walking away
        far.active = true;
        let listed = networks(&[point("Cafe", 60), far, point("Home", 80)]);
        let names: Vec<_> = listed
            .iter()
            .map(|p| (p.ssid.as_str(), p.strength))
            .collect();
        assert_eq!(names, [("Home", 80), ("Cafe", 60)]);
        assert!(listed[0].active, "the network in use lost its mark");
        assert!(!listed[1].active);
        assert!(networks(&[]).is_empty());
    }

    #[test]
    fn only_a_secured_stranger_asks_for_a_password() {
        let mut network = point("Home", 80);
        assert!(!joins_blind(&network));
        network.known = true;
        assert!(joins_blind(&network));
        network.known = false;
        network.secured = false;
        assert!(joins_blind(&network));
    }

    fn view(cx: &mut Context<WifiPanelView>) -> WifiPanelView {
        WifiPanelView {
            // as a page: a panel of its own needs the shell around it
            on_back: Some(std::rc::Rc::new(|_, _, _| {})),
            geometry: crate::panel::PanelGeometry {
                width: 300.,
                height: 300.,
                cove: 0.,
            },
            sysmon: cx.new(|_| SysMon::default()),
            password: None,
            armed_forget: None,
            forget_arm: 0,
            follow: Follow::default(),
        }
    }

    #[test]
    fn a_forget_click_waits_for_its_own_second_click() {
        let mut app = gpui::TestApp::new();
        let mut window = app.open_window(|_, cx| view(cx));
        let armed = |window: &mut gpui::TestAppWindow<WifiPanelView>| {
            window.update(|view, _, _| view.armed_forget.clone())
        };
        window.update(|view, _, cx| view.forget_clicked("Home", cx));
        app.run_until_parked();
        app.advance_clock(kit::CONFIRM_DISARM / 2);
        // another network takes the question over, with its full time
        window.update(|view, _, cx| view.forget_clicked("Cafe", cx));
        app.run_until_parked();
        app.advance_clock(kit::CONFIRM_DISARM * 3 / 4);
        app.run_until_parked();
        assert_eq!(armed(&mut window).as_deref(), Some("Cafe"));
        app.advance_clock(kit::CONFIRM_DISARM / 2);
        app.run_until_parked();
        assert_eq!(armed(&mut window), None);
    }

    /// A card for "Home" with `text` typed, as a join left it.
    fn card(text: &str, joining: bool, cx: &mut Context<WifiPanelView>) -> PasswordEdit {
        let mut edit = PasswordEdit::new("Home".into(), cx.focus_handle());
        edit.text = text.into();
        edit.joining = joining;
        edit
    }

    #[test]
    fn a_join_answer_closes_the_card_or_says_why() {
        let mut app = gpui::TestApp::new();
        let mut window = app.open_window(|_, cx| view(cx));
        // a failure keeps the card, says why, and selects the password
        let shown = window.update(|view, _, cx| {
            view.password = Some(card("hunter2", true, cx));
            view.sysmon.update(cx, |sysmon, _| {
                sysmon.wifi_error = Some("Wrong password".into());
                sysmon.wifi_joined = Some(("Home".into(), Some("Wrong password".into())));
            });
            view.settle_join(cx);
            let edit = view.password.as_ref().expect("a failure closed the card");
            let sysmon = view.sysmon.read(cx);
            assert!(
                sysmon.wifi_error.is_none(),
                "the line above the list repeats it"
            );
            assert!(sysmon.wifi_joined.is_none());
            (
                edit.joining,
                edit.error.clone(),
                edit.selected,
                edit.text.clone(),
            )
        });
        assert_eq!(
            shown,
            (false, Some("Wrong password".into()), true, "hunter2".into())
        );
        // another network's answer is not this card's
        window.update(|view, _, cx| {
            view.password = Some(card("hunter2", true, cx));
            view.sysmon.update(cx, |sysmon, _| {
                sysmon.wifi_joined = Some(("Cafe".into(), None));
            });
            view.settle_join(cx);
            assert!(view.password.as_ref().is_some_and(|edit| edit.joining));
        });
        // success closes it
        window.update(|view, _, cx| {
            view.sysmon.update(cx, |sysmon, _| {
                sysmon.wifi_joined = Some(("Home".into(), None));
            });
            view.settle_join(cx);
            assert!(view.password.is_none(), "a joined network kept its card");
        });
    }

    #[test]
    fn a_joining_card_takes_no_typing_and_escape_closes_it() {
        let mut app = gpui::TestApp::new();
        let mut window = app.open_window(|_, cx| view(cx));
        let mut press = |key: &str| {
            let event = gpui::KeyDownEvent {
                keystroke: gpui::Keystroke::parse_with_os(key, gpui::OperatingSystem::Linux)
                    .unwrap(),
                is_held: false,
                prefer_character_input: false,
            };
            window.update(|view, window, cx| {
                if view.password.is_none() {
                    view.password = Some(card("secret", true, cx));
                }
                view.password_key(&event, window, cx);
                view.password.as_ref().map(|edit| edit.text.clone())
            })
        };
        assert_eq!(press("backspace"), Some("secret".into()));
        assert_eq!(press("enter"), Some("secret".into()));
        assert_eq!(press("escape"), None);
    }

    #[test]
    fn a_long_password_stays_inside_its_field() {
        let mut app = gpui::TestApp::with_text_system_and_assets(
            std::sync::Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            std::sync::Arc::new(crate::icons::KumaAssets),
        );
        // a panel's width: the field must be narrower than 63 dots
        let options = gpui::WindowOptions {
            window_bounds: Some(gpui::WindowBounds::Windowed(gpui::Bounds::new(
                gpui::point(px(0.), px(0.)),
                gpui::size(px(360.), px(700.)),
            ))),
            ..Default::default()
        };
        let mut window = app.open_window_with_options(options, |_, cx| {
            let view = view(cx);
            view.sysmon.update(cx, |sysmon, _| {
                sysmon.network = Some(crate::sysmon::NetworkState {
                    wifi_enabled: true,
                    access_points: vec![point("Home", 80)],
                    ..Default::default()
                });
            });
            view
        });
        let mut typed = |text: &str| {
            window.update(|view, window, cx| {
                let edit = card(text, false, cx);
                edit.focus.focus(window, cx);
                view.password = Some(edit);
                cx.notify();
            });
            app.run_until_parked();
            window.update(|_, window, _| {
                let bounds = |name| {
                    window
                        .debug_element_bounds(name)
                        .unwrap_or_else(|| panic!("{name} never painted"))
                };
                (
                    bounds("wifi-password-text"),
                    bounds("wifi-password-typed"),
                    bounds("wifi-password-caret"),
                )
            })
        };
        // a short one sits at the start
        let (area, text, caret) = typed("abc");
        assert_eq!(text.left(), area.left());
        assert!(caret.right() <= area.right());
        // the longest WPA password: its end and the caret stay in
        // view, and the start is what gets clipped
        let (area, text, caret) = typed(&"x".repeat(63));
        assert!(
            caret.right() <= area.right() && caret.left() >= area.left(),
            "the caret left the field: {caret:?} in {area:?}"
        );
        assert!(
            text.left() < area.left(),
            "63 dots fit, so nothing was tested: {text:?} in {area:?}, caret {caret:?}"
        );
    }

    #[test]
    fn escape_drops_the_selection_before_the_password() {
        let mut app = gpui::TestApp::new();
        let mut window = app.open_window(|_, cx| view(cx));
        let mut press = |key: &str| {
            let event = gpui::KeyDownEvent {
                keystroke: gpui::Keystroke::parse_with_os(key, gpui::OperatingSystem::Linux)
                    .unwrap(),
                is_held: false,
                prefer_character_input: false,
            };
            window.update(|view, window, cx| {
                if key == "ctrl-a" {
                    let mut edit = PasswordEdit::new("Home".into(), cx.focus_handle());
                    edit.text = "secret".into();
                    view.password = Some(edit);
                }
                view.password_key(&event, window, cx);
                view.password
                    .as_ref()
                    .map(|edit| (edit.text.clone(), edit.selected))
            })
        };
        assert_eq!(press("ctrl-a"), Some(("secret".into(), true)));
        assert_eq!(press("escape"), Some(("secret".into(), false)));
        assert_eq!(press("left"), Some(("secret".into(), false)));
        assert_eq!(press("escape"), None);
    }
}
