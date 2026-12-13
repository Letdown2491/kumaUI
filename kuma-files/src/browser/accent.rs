//! Colors: the palette read from the system theme, and the accent
//! picker.

use super::*;

/// The accent presets in the picker: the built-in blue first, then
/// hues that hold up on a dark surface.
pub(super) const ACCENT_PRESETS: [u32; 8] = [
    0x4f8cc9, 0x89b4fa, 0xa6da95, 0x8bd5ca, 0xc6a0f6, 0xf5a97f, 0xee99a0, 0xeed49f,
];

impl Browser {
    /// The kuma-shell palette file: the session's wallpaper-derived
    /// colors, published for any app that wants them. Absent means we
    /// are not running under kuma-shell (or adaptive is off) and the
    /// built-ins stand.
    pub(super) fn read_palette() -> Option<kuma_platform::palette::Palette> {
        kuma_platform::palette::read()
    }

    /// Accent precedence: an explicit color wins over the wallpaper;
    /// auto means the shell palette when the shell published one, the
    /// built-ins otherwise.
    pub(super) fn apply_theme(&mut self) {
        if let Some(palette) = Self::read_palette() {
            theme::apply_palette(&palette);
        } else {
            theme::apply_palette(&kuma_platform::palette::Palette::default());
        }
        if let Some(hex) = self.accent {
            theme::set_accent(hex);
        }
    }

    /// Wallpaper changes republish the palette; noticed on the
    /// regular two second tick (the idle tick task, not render:
    /// an idle window draws no frames). Reports whether the theme
    /// changed.
    pub(super) fn refresh_palette(&mut self, cx: &mut Context<Self>) -> bool {
        if self.theme_refresh.elapsed() < Duration::from_secs(2) {
            return false;
        }
        self.theme_refresh = Instant::now();
        if !self.palette_beat.changed() {
            return false;
        }
        self.apply_theme();
        log::info!(
            "palette: {} (user accent {})",
            if Self::read_palette().is_some() {
                "applied shell palette"
            } else {
                "applied built-ins"
            },
            match self.accent {
                Some(hex) => format!("#{hex:06x}"),
                None => "unset".into(),
            },
        );
        cx.notify();
        true
    }

    /// The accent picker's choice, written to the state file.
    pub(super) fn set_accent(&mut self, hex: Option<u32>, cx: &mut Context<Self>) {
        self.accent = hex;
        self.accent_picker = false;
        self.apply_theme();
        self.save_state(cx);
        self.status = match hex {
            Some(_) => "accent set".into(),
            None => {
                if Self::read_palette().is_some() {
                    "accent follows the wallpaper".into()
                } else {
                    "accent: auto (no kuma-shell palette found)".into()
                }
            }
        };
        cx.notify();
    }

    /// The compress dialog: name field, format choice, create/cancel.
    /// Painted last so it sits above the listing.
    /// The accent picker: preset swatches plus a follow-the-wallpaper
    /// release. A small card, like the compress dialog.
    pub(super) fn accent_overlay(&self, cx: &mut Context<Self>) -> Option<Div> {
        if !self.accent_picker {
            return None;
        }
        let current = self.accent;
        let palette_live = Self::read_palette().is_some();
        let swatches = ACCENT_PRESETS
            .iter()
            .enumerate()
            .map(|(ix, hex)| {
                let hex = *hex;
                let selected = current == Some(hex);
                div()
                    .id(format!("accent-swatch-{ix}"))
                    .size(px(28.))
                    .rounded_sm()
                    .cursor_pointer()
                    .bg(rgb(hex))
                    .border_1()
                    .border_color(if selected {
                        theme::text()
                    } else {
                        theme::border()
                    })
                    .hover(|this| this.border_color(theme::text()))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.set_accent(Some(hex), cx);
                    }))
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
                // a click outside the card closes it
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.accent_picker = false;
                        cx.notify();
                    }),
                )
                .child(
                    div()
                        .w(px(300.))
                        .flex()
                        .flex_col()
                        .gap_3()
                        .p_4()
                        .rounded_md()
                        .bg(theme::sidebar())
                        .border_1()
                        .border_color(theme::border())
                        // clicks inside the card must not fall through
                        // to the catcher above
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(
                            div()
                                .text_size(px(14.))
                                .text_color(theme::text())
                                .child("Accent"),
                        )
                        .child(div().flex().flex_wrap().gap_2().children(swatches))
                        .child(
                            div()
                                .id("accent-follow-wallpaper")
                                .w_full()
                                .flex()
                                .flex_col()
                                .gap_0p5()
                                .px_2()
                                .py_1p5()
                                .rounded_sm()
                                .cursor_pointer()
                                .text_color(if current.is_none() {
                                    theme::accent()
                                } else {
                                    theme::text_dim()
                                })
                                .hover(|this| this.bg(theme::row_hover()))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.set_accent(None, cx);
                                }))
                                .child("Follow Wallpaper")
                                .child(
                                    div()
                                        .text_size(px(11.))
                                        .text_color(theme::text_dim())
                                        .child(if palette_live {
                                            "kuma-shell palette detected"
                                        } else {
                                            "no kuma-shell palette found"
                                        }),
                                ),
                        ),
                ),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accent_change_drags_the_tints_along() {
        // green accent: the selection tints keep the accent's hue
        theme::set_accent(0xa6da95);
        let tint = kuma_platform::color::rgb_to_hsl(theme::row_selected_hex() & 0xFFFFFF);
        assert!((tint.0 - 100.0).abs() < 30.0, "green hue, got {}", tint.0);
        // back to the default accent, the original blues return
        theme::set_accent(0x4f8cc9);
        let tint = kuma_platform::color::rgb_to_hsl(theme::row_selected_hex() & 0xFFFFFF);
        assert!((tint.0 - 215.0).abs() < 8.0, "blue hue, got {}", tint.0);
    }
}
