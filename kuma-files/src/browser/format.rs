//! Formatting a removable drive (#192): the dialog, its keys, and the
//! udisks2 work behind it (`crate::udisks`).

use gpui::AnimationExt as _;

use crate::udisks::{self, Drive, Format, FormatRequest};

use super::*;

/// Which of the dialog's fields has the typing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FormatField {
    Name,
    Password,
    Again,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum FormatState {
    Asking,
    Working,
    /// udisks2's own words
    Failed(String),
}

pub(super) struct FormatDialog {
    pub(super) drive: Drive,
    pub(super) name: input::Field,
    pub(super) format: Format,
    pub(super) encrypt: bool,
    pub(super) password: input::Field,
    pub(super) again: input::Field,
    pub(super) field: FormatField,
    pub(super) state: FormatState,
}

impl FormatDialog {
    pub(super) fn new(drive: Drive) -> Self {
        let name = drive.label.clone().unwrap_or_default();
        Self {
            drive,
            name: input::Field::new(name),
            format: Format::ExFat,
            encrypt: false,
            password: input::Field::default(),
            again: input::Field::default(),
            field: FormatField::Name,
            state: FormatState::Asking,
        }
    }

    pub(super) fn field_mut(&mut self) -> &mut input::Field {
        match self.field {
            FormatField::Name => &mut self.name,
            FormatField::Password => &mut self.password,
            FormatField::Again => &mut self.again,
        }
    }

    /// Tab's order: the name, then both passwords while encrypting.
    fn cycle(&mut self, back: bool) {
        let order: &[FormatField] = if self.encrypt {
            &[FormatField::Name, FormatField::Password, FormatField::Again]
        } else {
            &[FormatField::Name]
        };
        let at = order.iter().position(|f| *f == self.field).unwrap_or(0);
        let len = order.len();
        self.field = order[if back {
            (at + len - 1) % len
        } else {
            (at + 1) % len
        }];
    }

    /// Why the format can't start yet, if it can't.
    pub(super) fn blocked(&self) -> Option<String> {
        if !self.format.name_fits(self.name.text()) {
            return Some(format!(
                "{} names are up to {} characters",
                self.format.label(),
                self.format.name_limit()
            ));
        }
        if self.encrypt {
            if self.password.text().is_empty() {
                return Some("Type a password".into());
            }
            if self.password.text() != self.again.text() {
                return Some("The passwords don't match".into());
            }
        }
        None
    }

    fn request(&self) -> FormatRequest {
        FormatRequest {
            format: self.format,
            name: self.name.text().to_string(),
            password: self.encrypt.then(|| self.password.text().to_string()),
        }
    }

    fn step_format(&mut self, down: bool) {
        let all = Format::ALL;
        let at = all.iter().position(|f| *f == self.format).unwrap_or(0);
        let len = all.len();
        self.format = all[if down {
            (at + 1) % len
        } else {
            (at + len - 1) % len
        }];
    }
}

/// "32 GB": drives are sold in powers of ten.
pub(super) fn drive_size(bytes: u64) -> String {
    let gb = bytes as f64 / 1e9;
    if gb >= 1000.0 {
        format!("{:.1} TB", gb / 1000.0)
    } else if gb >= 10.0 {
        format!("{gb:.0} GB")
    } else if gb >= 1.0 {
        format!("{gb:.1} GB")
    } else {
        format!("{:.0} MB", bytes as f64 / 1e6)
    }
}

impl Browser {
    /// The drive udisks2 lists for this mount point, if any.
    pub(super) fn drive_for_mount(&self, mount: &Path) -> Option<&Drive> {
        self.drives
            .iter()
            .find(|d| d.mounts.iter().any(|m| m == mount))
    }

    pub(super) fn open_format(&mut self, object: String, cx: &mut Context<Self>) {
        self.menu = None;
        if let Some(drive) = self.drives.iter().find(|d| d.object == object) {
            self.format_dialog = Some(FormatDialog::new(drive.clone()));
        }
        cx.notify();
    }

    /// A drive that isn't mounted: mount it and open it, or offer a
    /// format when Fedora can't read it.
    pub(super) fn open_unmounted(&mut self, object: String, cx: &mut Context<Self>) {
        let Some(drive) = self.drives.iter().find(|d| d.object == object).cloned() else {
            return;
        };
        let Some(filesystem) = drive.mountable.clone() else {
            // a locked encrypted drive is readable, just not by Koguma
            // yet: a click must never lead straight to erasing it.
            // Format… stays in its menu.
            if drive.fs_type.as_deref() == Some("crypto_LUKS") {
                self.status = format!(
                    "{} is encrypted, and Koguma can't unlock it yet",
                    drive.title()
                );
                cx.notify();
                return;
            }
            self.format_dialog = Some(FormatDialog::new(drive));
            cx.notify();
            return;
        };
        self.status = format!("mounting {}…", drive.title());
        cx.notify();
        cx.spawn(async move |this, cx| {
            let mounted = cx
                .background_spawn(async move { udisks::mount(&filesystem) })
                .await;
            let _ = this.update(cx, |this, cx| {
                match mounted {
                    Ok(path) => {
                        this.status.clear();
                        this.refresh_places_now();
                        this.load_source(Source::Dir(path), cx);
                    }
                    Err(err) => this.status = format!("mount: {err}"),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// A drive pulled out while its dialog asks: the dialog goes, so
    /// it never stands for another drive put in its place.
    pub(super) fn forget_gone_format(&mut self) {
        let gone = self.format_dialog.as_ref().is_some_and(|dialog| {
            dialog.state != FormatState::Working
                && !self
                    .drives
                    .iter()
                    .any(|now| udisks::same_drive(now, &dialog.drive))
        });
        if gone {
            self.format_dialog = None;
        }
    }

    fn start_format(&mut self, cx: &mut Context<Self>) {
        let Some(dialog) = self.format_dialog.as_mut() else {
            return;
        };
        if dialog.state == FormatState::Working || dialog.blocked().is_some() {
            return;
        }
        dialog.state = FormatState::Working;
        let drive = dialog.drive.clone();
        let request = dialog.request();
        // leave the drive, or its own tab keeps it busy
        for mount in &drive.mounts {
            self.leave_mount(mount, cx);
        }
        cx.notify();
        cx.spawn(async move |this, cx| {
            let done = cx
                .background_spawn(async move { udisks::format(&drive, &request) })
                .await;
            let _ = this.update(cx, |this, cx| {
                match done {
                    Ok(path) => {
                        this.format_dialog = None;
                        this.refresh_places_now();
                        this.open_dir_in_new_tab(path, cx);
                    }
                    Err(err) => {
                        log::info!("format failed: {err:#}");
                        if let Some(dialog) = this.format_dialog.as_mut() {
                            dialog.state = FormatState::Failed(format!("{err:#}"));
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// The dialog's keys; true when the dialog took the key.
    pub(super) fn format_key(
        &mut self,
        keystroke: &gpui::Keystroke,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(dialog) = self.format_dialog.as_mut() else {
            return false;
        };
        let key = keystroke.key.as_str();
        match &dialog.state {
            // udisks2 can't stop a format: the dialog waits it out
            FormatState::Working => return true,
            FormatState::Failed(_) => {
                match key {
                    "escape" => self.format_dialog = None,
                    "enter" => dialog.state = FormatState::Asking,
                    _ => {}
                }
                cx.notify();
                return true;
            }
            FormatState::Asking => {}
        }
        let control = keystroke.modifiers.control || keystroke.modifiers.platform;
        match key {
            "escape" => self.format_dialog = None,
            // erasing takes a click on its button: Enter in the name
            // field is too easy to press by habit
            "enter" => {}
            "tab" => dialog.cycle(keystroke.modifiers.shift),
            "up" | "down" => dialog.step_format(key == "down"),
            "a" if control => dialog.field_mut().select_all(),
            "v" if control => {
                if let Some(item) = cx.read_from_clipboard() {
                    let text = item
                        .text()
                        .unwrap_or_default()
                        .trim_matches(|c: char| c == '\r' || c == '\n')
                        .to_string();
                    dialog.field_mut().paste(&text);
                }
            }
            _ => {
                dialog.field_mut().key(key, keystroke);
            }
        }
        cx.notify();
        true
    }

    pub(super) fn format_overlay(&self, cx: &mut Context<Self>) -> Option<Div> {
        let dialog = self.format_dialog.as_ref()?;
        let drive = &dialog.drive;
        let size = drive_size(drive.size);
        let card = div()
            .w(px(480.))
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
            .text_color(theme::text());
        let heading = |title: String, sub: String| {
            div()
                .flex()
                .flex_col()
                .child(div().text_size(px(15.)).child(title))
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(theme::text_dim())
                        .child(sub),
                )
        };
        let button = |id: &'static str, label: &'static str, strong: bool| {
            div()
                .id(id)
                .px_3()
                .py_1()
                .rounded_sm()
                .cursor_pointer()
                .text_color(if strong {
                    theme::text()
                } else {
                    theme::text_dim()
                })
                .bg(if strong { theme::row() } else { theme::clear() })
                .hover(|this| this.bg(theme::row_hover()))
                .child(label)
        };
        let card =
            match &dialog.state {
                FormatState::Working => card
                    .child(heading(
                        format!("Formatting {}", drive.title()),
                        self.format_summary(dialog),
                    ))
                    .child(
                        div().h(px(4.)).rounded_sm().bg(theme::bg()).child(
                            div()
                                .h(px(4.))
                                .w(px(120.))
                                .rounded_sm()
                                .bg(theme::accent())
                                .with_animation(
                                    "format-working",
                                    gpui::Animation::new(Duration::from_millis(1400)).repeat(),
                                    |bar, delta| bar.ml(px(328. * delta)),
                                ),
                        ),
                    )
                    .child(div().text_color(theme::text_dim()).child(
                        "This takes a few seconds, longer for a big drive. Don't unplug it.",
                    )),
                FormatState::Failed(err) => card
                    .child(heading(
                        format!("{} wasn't formatted", drive.title()),
                        self.format_summary(dialog),
                    ))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .p_2()
                            .rounded_sm()
                            .bg(theme::bg())
                            .child(div().text_color(theme::error()).child("What went wrong:"))
                            .child(div().text_size(px(12.)).child(err.clone())),
                    )
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap_2()
                            .child(button("format-close", "Close", false).on_click(cx.listener(
                                |this, _, _, cx| {
                                    this.format_dialog = None;
                                    cx.notify();
                                },
                            )))
                            .child(button("format-again", "Try again", true).on_click(
                                cx.listener(|this, _, _, cx| {
                                    if let Some(dialog) = this.format_dialog.as_mut() {
                                        dialog.state = FormatState::Asking;
                                    }
                                    cx.notify();
                                }),
                            )),
                    ),
                FormatState::Asking => {
                    let blocked = dialog.blocked();
                    let field = |id: &'static str,
                                 label: &'static str,
                                 which: FormatField,
                                 value: &input::Field,
                                 masked: bool,
                                 cx: &mut Context<Self>| {
                        let focused = dialog.field == which;
                        div()
                            .flex_1()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(theme::text_dim())
                                    .child(label),
                            )
                            .child(
                                div()
                                    .id(id)
                                    .flex()
                                    .items_center()
                                    .h(px(28.))
                                    .px_2()
                                    .rounded_sm()
                                    .border_1()
                                    .border_color(if focused {
                                        theme::accent()
                                    } else {
                                        theme::border()
                                    })
                                    .bg(theme::bg())
                                    .cursor_text()
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if let Some(dialog) = this.format_dialog.as_mut() {
                                            dialog.field = which;
                                        }
                                        cx.notify();
                                    }))
                                    .relative()
                                    .children(
                                        (which == FormatField::Name)
                                            .then(|| {
                                                self.ime_anchor(ime::ImeTarget::FormatName, cx)
                                            })
                                            .flatten(),
                                    )
                                    .children(input::field_children(value, masked, focused, "")),
                            )
                    };
                    let formats = Format::ALL.map(|format| {
                        let on = dialog.format == format;
                        div()
                            .id(format.label())
                            .flex()
                            .items_center()
                            .gap_2()
                            .px_2()
                            .py_1()
                            .rounded_sm()
                            .cursor_pointer()
                            .bg(if on { theme::row() } else { theme::clear() })
                            .hover(|this| this.bg(theme::row_hover()))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(dialog) = this.format_dialog.as_mut() {
                                    dialog.format = format;
                                }
                                cx.notify();
                            }))
                            .child(
                                div()
                                    .size(px(12.))
                                    .flex_none()
                                    .rounded_full()
                                    .border_1()
                                    .border_color(if on {
                                        theme::accent()
                                    } else {
                                        theme::text_dim()
                                    })
                                    .when(on, |dot| dot.border_3()),
                            )
                            .child(div().w(px(56.)).flex_none().child(format.label()))
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(theme::text_dim())
                                    .child(format.note()),
                            )
                    });
                    let encrypt = dialog.encrypt;
                    let name_field = field(
                        "format-name",
                        "Name",
                        FormatField::Name,
                        &dialog.name,
                        false,
                        cx,
                    );
                    let passwords = encrypt.then(|| {
                        div()
                            .flex()
                            .gap_2()
                            .child(field(
                                "format-password",
                                "Password",
                                FormatField::Password,
                                &dialog.password,
                                true,
                                cx,
                            ))
                            .child(field(
                                "format-again",
                                "Again",
                                FormatField::Again,
                                &dialog.again,
                                true,
                                cx,
                            ))
                    });
                    card.child(heading(
                        format!("Format {}", drive.title()),
                        format!("{} · {size} · {}", drive.kind, drive.now()),
                    ))
                    .child(name_field)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_0p5()
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(theme::text_dim())
                                    .child("Format"),
                            )
                            .children(formats),
                    )
                    .child(
                        div()
                            .id("format-encrypt")
                            .flex()
                            .items_start()
                            .gap_2()
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Some(dialog) = this.format_dialog.as_mut() {
                                    dialog.encrypt = !dialog.encrypt;
                                    if !dialog.encrypt {
                                        dialog.field = FormatField::Name;
                                    }
                                }
                                cx.notify();
                            }))
                            .child(
                                div()
                                    .mt(px(2.))
                                    .size(px(14.))
                                    .flex_none()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded_sm()
                                    .border_1()
                                    .border_color(if encrypt {
                                        theme::accent()
                                    } else {
                                        theme::text_dim()
                                    })
                                    .bg(if encrypt {
                                        theme::accent()
                                    } else {
                                        theme::clear()
                                    })
                                    .when(encrypt, |box_| {
                                        box_.child(
                                            svg()
                                                .path("icons/check.svg")
                                                .size(px(10.))
                                                .text_color(theme::bg()),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .child("Encrypt with a password")
                                    .child(
                                        div()
                                            .text_size(px(12.))
                                            .text_color(theme::text_dim())
                                            .child("Only Linux can open an encrypted drive"),
                                    ),
                            ),
                    )
                    .children(passwords)
                    .child(
                        div()
                            .p_2()
                            .rounded_sm()
                            .bg(theme::bg())
                            .text_color(theme::error())
                            .child(format!(
                                "Everything on {} ({size}) will be erased. This can't be undone.",
                                drive.title()
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .text_size(px(12.))
                                    .text_color(theme::text_dim())
                                    .children(blocked.clone()),
                            )
                            .child(
                                button("format-cancel", "Cancel", false).on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.format_dialog = None;
                                        cx.notify();
                                    },
                                )),
                            )
                            .child(
                                div()
                                    .id("format-go")
                                    .px_3()
                                    .py_1()
                                    .rounded_sm()
                                    .text_color(if blocked.is_some() {
                                        theme::text_dim()
                                    } else {
                                        theme::bg()
                                    })
                                    .bg(if blocked.is_some() {
                                        theme::row()
                                    } else {
                                        theme::error()
                                    })
                                    .when(blocked.is_none(), |go| go.cursor_pointer())
                                    .on_click(cx.listener(|this, _, _, cx| this.start_format(cx)))
                                    .child("Erase and format"),
                            ),
                    )
                }
            };
        Some(
            div()
                .absolute()
                .inset_0()
                .occlude()
                .flex()
                .items_center()
                .justify_center()
                .bg(rgba(0x00000066))
                .child(card),
        )
    }

    /// A drive that isn't mounted, in the sidebar's Removable section:
    /// dimmed, with its size. A click opens it, or offers a format when
    /// Fedora can't read it; its menu has Format.
    pub(super) fn drive_row(&self, drive: &Drive, cx: &mut Context<Self>) -> Stateful<Div> {
        let open = drive.object.clone();
        let menu = drive.object.clone();
        let name = drive.label.clone().unwrap_or_else(|| drive.title());
        div()
            .id(SharedString::from(format!("drive-{}", drive.device)))
            .px_3()
            .py_1()
            .rounded_sm()
            .text_size(px(13.))
            .cursor_pointer()
            .text_color(theme::text_dim())
            .opacity(0.7)
            .hover(|this| this.bg(theme::row_hover()))
            .on_click(cx.listener(move |this, _, _, cx| this.open_unmounted(open.clone(), cx)))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    this.open_menu(
                        f32::from(event.position.x),
                        f32::from(event.position.y),
                        vec![MenuItem::new("Format…", MenuAction::Format(menu.clone()))],
                    );
                    cx.notify();
                }),
            )
            .flex()
            .items_center()
            .gap_2()
            .child(
                svg()
                    .path("icons/folder.svg")
                    .size(px(14.))
                    .flex_none()
                    .text_color(theme::text_dim()),
            )
            .child(div().flex_1().min_w_0().truncate().child(name))
            .child(
                div()
                    .flex_none()
                    .text_size(px(11.))
                    .child(drive_size(drive.size)),
            )
    }

    /// "exFAT · named CAMERA", for the dialog while it works or after.
    fn format_summary(&self, dialog: &FormatDialog) -> String {
        let name = dialog.name.text();
        let mut summary = dialog.format.label().to_string();
        if dialog.encrypt {
            summary.push_str(", encrypted");
        }
        if !name.is_empty() {
            summary.push_str(&format!(" · named {name}"));
        }
        summary
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn drive() -> Drive {
        Drive {
            object: "/org/freedesktop/UDisks2/block_devices/sdb".into(),
            drive: "/org/freedesktop/UDisks2/drives/SanDisk_Ultra_1234".into(),
            device: "/dev/sdb".into(),
            name: "SanDisk Ultra".into(),
            size: 32_000_000_000,
            kind: "USB drive",
            label: Some("CAMERA".into()),
            fs_type: Some("exfat".into()),
            mounts: Vec::new(),
            mountable: None,
            teardown: Vec::new(),
        }
    }

    /// Another stick in the same port is another drive, even with the
    /// same block object: the dialog never formats it.
    #[test]
    fn a_stick_in_the_same_port_is_not_the_one_chosen() {
        let chosen = drive();
        let mounted = Drive {
            mounts: vec!["/run/media/user/CAMERA".into()],
            ..drive()
        };
        assert!(
            udisks::same_drive(&mounted, &chosen),
            "a mount changes nothing"
        );
        let other = Drive {
            drive: "/org/freedesktop/UDisks2/drives/Kingston_DataTraveler_99".into(),
            ..drive()
        };
        assert!(!udisks::same_drive(&other, &chosen));
        let resized = Drive {
            size: 64_000_000_000,
            ..drive()
        };
        assert!(!udisks::same_drive(&resized, &chosen));
    }

    #[test]
    fn the_dialog_starts_on_exfat_with_the_drives_name() {
        let dialog = FormatDialog::new(drive());
        assert_eq!(dialog.format, Format::ExFat);
        assert_eq!(dialog.name.text(), "CAMERA");
        assert_eq!(dialog.blocked(), None);
        assert_eq!(drive_size(32_000_000_000), "32 GB");
        assert_eq!(drive_size(4_000_000_000), "4.0 GB");
        assert_eq!(drive_size(2_000_000_000_000), "2.0 TB");
    }

    #[test]
    fn the_format_waits_for_a_name_that_fits_and_matching_passwords() {
        let mut dialog = FormatDialog::new(drive());
        dialog.format = Format::Fat32;
        dialog.name = input::Field::new("HOLIDAY 2026");
        assert_eq!(
            dialog.blocked().as_deref(),
            Some("FAT32 names are up to 11 characters")
        );
        dialog.format = Format::Ext4;
        assert_eq!(dialog.blocked(), None);
        dialog.encrypt = true;
        assert_eq!(dialog.blocked().as_deref(), Some("Type a password"));
        dialog.password = input::Field::new("hunter22");
        dialog.again = input::Field::new("hunter2");
        assert_eq!(
            dialog.blocked().as_deref(),
            Some("The passwords don't match")
        );
        dialog.again = input::Field::new("hunter22");
        assert_eq!(dialog.blocked(), None);
        let request = dialog.request();
        assert_eq!(request.password.as_deref(), Some("hunter22"));
        // Tab walks the name and both passwords, and back
        dialog.cycle(false);
        assert_eq!(dialog.field, FormatField::Password);
        dialog.cycle(false);
        dialog.cycle(false);
        assert_eq!(dialog.field, FormatField::Name);
        dialog.cycle(true);
        assert_eq!(dialog.field, FormatField::Again);
    }

    #[test]
    fn the_keys_type_the_name_and_escape_cancels() {
        let lab = test_support::Lab::new("format-keys");
        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(icons::Assets),
        );
        let mut window = test_support::open_browser(&mut app, &lab.dir);
        window.update(|browser, _, cx| {
            browser.drives = vec![drive()];
            browser.open_format(drive().object, cx);
            let mut s = gpui::Keystroke::parse_with_os("s", gpui::OperatingSystem::Linux).unwrap();
            s.key_char = Some("S".into());
            browser.route_key(&test_support::key("ctrl-a"), cx);
            browser.route_key(
                &KeyDownEvent {
                    keystroke: s,
                    is_held: false,
                    prefer_character_input: false,
                },
                cx,
            );
            browser.route_key(&test_support::key("down"), cx);
            let dialog = browser.format_dialog.as_ref().unwrap();
            assert_eq!(dialog.name.text(), "S");
            assert_eq!(dialog.format, Format::Fat32);
            assert_eq!(browser.ime_target(), Some(ime::ImeTarget::FormatName));
            browser.route_key(&test_support::key("escape"), cx);
            assert!(browser.format_dialog.is_none());
        });
    }

    #[test]
    fn the_dialog_draws_in_each_state() {
        let lab = test_support::Lab::new("format-draw");
        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(icons::Assets),
        );
        let mut window = test_support::open_browser(&mut app, &lab.dir);
        let states = [
            FormatState::Asking,
            FormatState::Working,
            FormatState::Failed("Device or resource busy".into()),
        ];
        for state in states {
            window.update(|browser, _, cx| {
                browser.drives = vec![drive()];
                browser.open_format(drive().object, cx);
                let dialog = browser.format_dialog.as_mut().unwrap();
                dialog.encrypt = true;
                dialog.state = state.clone();
                cx.notify();
            });
            app.run_until_parked();
            window.update(|browser, _, _| {
                assert_eq!(browser.format_dialog.as_ref().unwrap().state, state);
            });
        }
    }

    #[test]
    fn a_password_field_takes_no_input_method() {
        let lab = test_support::Lab::new("format-ime");
        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(icons::Assets),
        );
        let mut window = test_support::open_browser(&mut app, &lab.dir);
        window.update(|browser, _, cx| {
            browser.drives = vec![drive()];
            browser.open_format(drive().object, cx);
            let dialog = browser.format_dialog.as_mut().unwrap();
            dialog.encrypt = true;
            dialog.field = FormatField::Password;
            assert_eq!(browser.ime_target(), None);
        });
    }
}
