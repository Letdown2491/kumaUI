use gpui::{
    Context, Div, Entity, FocusHandle, Render, SharedString, Window, div, prelude::*, px, rgb, rgba,
};
use kuma_platform::design;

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
    /// The password prompt's state: which secured unknown network it
    /// belongs to, the typed text, and the field's focus.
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
    focus: FocusHandle,
}

impl WifiPanelView {
    pub fn new(
        sysmon: Entity<SysMon>,
        _window: &mut Window,
        cx: &mut Context<Self>,
        geometry: crate::panel::PanelGeometry,
    ) -> Self {
        cx.observe(&sysmon, |_, _, cx| cx.notify()).detach();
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

    /// A password prompt's key handling: Enter joins with what is
    /// typed, escape backs out, characters type silently, ctrl+v
    /// pastes (a 40-char vault password is typed once, by the
    /// password manager), ctrl+u starts over.
    fn password_key(
        &mut self,
        event: &gpui::KeyDownEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(edit) = self.password.as_mut() else {
            return;
        };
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
                let ssid = edit.ssid.clone();
                let password = std::mem::take(&mut edit.text);
                self.password = None;
                self.sysmon.update(cx, |sysmon, cx| {
                    sysmon.request_wifi_connect(ssid, Some(password), cx)
                });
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
            }
        }
        cx.notify();
    }

    fn ap_row(&mut self, point: &AccessPoint, cx: &mut Context<Self>) -> gpui::Stateful<Div> {
        let ssid = point.ssid.clone();
        // a network nmcli can join blind (open, or remembered): press
        // connects. A secured stranger asks for its password instead.
        let joins_blind = point.known || !point.secured;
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
                    this.password = Some(PasswordEdit {
                        ssid: ssid.clone(),
                        text: String::new(),
                        selected: false,
                        focus,
                    });
                    cx.notify();
                }));
        }
        row
    }

    fn password_row(&self, edit: &PasswordEdit) -> gpui::Stateful<Div> {
        div()
            .id("wifi-password")
            .flex()
            .items_center()
            .gap_2()
            .px_3()
            .py_2()
            .rounded(px(design::RADIUS_INNER))
            .bg(rgb(crate::theme::current().inset))
            .border_1()
            .border_color(rgb(crate::theme::current().accent))
            .child(
                div()
                    .text_size(px(design::TEXT_SMALL))
                    .text_color(rgb(crate::theme::current().text_dim))
                    .child(format!("Password for {}", edit.ssid)),
            )
            .child(
                div()
                    .flex_1()
                    .text_size(px(design::TEXT_BODY))
                    .text_color(rgb(crate::theme::current().text))
                    .child(crate::typing::text(
                        "•".repeat(edit.text.chars().count()),
                        edit.selected,
                    )),
            )
            .child(
                div()
                    .text_size(px(design::TEXT_SMALL))
                    .text_color(rgb(crate::theme::current().text_dim))
                    .child("Enter to join, Esc to cancel"),
            )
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

        let mut points = network.access_points.clone();
        points.sort_by_key(|point| std::cmp::Reverse(point.strength));
        points.dedup_by(|a, b| a.ssid == b.ssid);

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
                                        .map(|point| self.ap_row(point, cx).into_any_element())
                                        .collect::<Vec<_>>(),
                                ),
                        )
                        .into_any_element(),
                ]
            });

        // the open password prompt rides under the list
        if let Some(edit) = &self.password {
            content = content.child(
                div()
                    .track_focus(&edit.focus.clone())
                    .on_key_down(cx.listener(Self::password_key))
                    .child(self.password_row(edit)),
            );
        }

        self.measured(content, window, cx)
    }
}
