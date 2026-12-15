//! Typing through an input method, such as Fcitx 5 (#210): which field
//! the input method types into, and what it does there.
//!
//! The field is the one `route_key` sends typing to, in the same
//! order. A password, in the connect dialog's form or at gio's prompt,
//! takes no input method, and neither do the dialogs and menus that
//! use keys for choices.

use kuma_platform::ime::{ImeEdit, ImeField, ImeState};

use super::*;

/// Where the input method types.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum ImeTarget {
    /// The answer to gio's prompt, when it is not a password.
    ConnectPrompt,
    /// A field of the connect form, other than its password.
    ConnectField,
    CompressName,
    /// The format dialog's name; its passwords take none.
    FormatName,
    Checksum,
    Path,
    Rename,
    /// The type-in filter, the listing's typing when no field is open.
    Filter,
}

impl Browser {
    pub(super) fn ime_target(&self) -> Option<ImeTarget> {
        if self.conflict_dialog.is_some() {
            return None;
        }
        if let Some(dialog) = &self.format_dialog {
            return (dialog.state == format::FormatState::Asking
                && dialog.field == format::FormatField::Name)
                .then_some(ImeTarget::FormatName);
        }
        if let Some(dialog) = &self.connect {
            return if dialog.session.is_some() {
                (dialog.prompt.is_some() && !dialog.mask).then_some(ImeTarget::ConnectPrompt)
            } else {
                (dialog.focus != FIELD_PASSWORD).then_some(ImeTarget::ConnectField)
            };
        }
        if self.compress.is_some() {
            return Some(ImeTarget::CompressName);
        }
        if self.keys_modal || self.quicklook.is_some() || self.accent_picker || self.menu.is_some()
        {
            return None;
        }
        if self.sum_editing {
            return Some(ImeTarget::Checksum);
        }
        if self.path_editing {
            return Some(ImeTarget::Path);
        }
        if self.tab().renaming.is_some() {
            return Some(ImeTarget::Rename);
        }
        Some(ImeTarget::Filter)
    }

    fn ime_field(&self, target: ImeTarget) -> Option<&input::Field> {
        Some(match target {
            ImeTarget::ConnectPrompt => &self.connect.as_ref()?.input,
            ImeTarget::ConnectField => {
                let dialog = self.connect.as_ref()?;
                &dialog.fields[dialog.focus]
            }
            ImeTarget::CompressName => &self.compress.as_ref()?.name,
            ImeTarget::FormatName => &self.format_dialog.as_ref()?.name,
            ImeTarget::Checksum => &self.sum_field,
            ImeTarget::Path => &self.path_field,
            ImeTarget::Rename => &self.tab().rename_field,
            ImeTarget::Filter => return None,
        })
    }

    fn ime_field_mut(&mut self, target: ImeTarget) -> Option<&mut input::Field> {
        Some(match target {
            ImeTarget::ConnectPrompt => &mut self.connect.as_mut()?.input,
            ImeTarget::ConnectField => self.connect.as_mut()?.focused_mut(),
            ImeTarget::CompressName => &mut self.compress.as_mut()?.name,
            ImeTarget::FormatName => &mut self.format_dialog.as_mut()?.name,
            ImeTarget::Checksum => &mut self.sum_field,
            ImeTarget::Path => &mut self.path_field,
            ImeTarget::Rename => &mut self.tab_mut().rename_field,
            ImeTarget::Filter => return None,
        })
    }

    /// The anchor for the field `target` names, while it is the one
    /// being typed in: the input method's candidates open beside it.
    pub(super) fn ime_anchor(
        &self,
        target: ImeTarget,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        (self.ime_target() == Some(target))
            .then(|| kuma_platform::ime::anchor(cx.entity(), self.focus.clone()))
    }
}

impl ImeField for Browser {
    fn ime_state(&self, _cx: &App) -> Option<ImeState> {
        let target = self.ime_target()?;
        let Some(field) = self.ime_field(target) else {
            return Some(ImeState {
                before: self.filter.clone(),
                after: String::new(),
                composing: self.filter_composing.clone(),
            });
        };
        // typing replaces a selection, so the input method sees the
        // text around it
        let (start, end) = field.sel.unwrap_or((field.cursor, field.cursor));
        let text = field.text();
        let start = start.min(text.len());
        let end = end.clamp(start, text.len());
        Some(ImeState {
            before: text.get(..start).unwrap_or(text).to_string(),
            after: text.get(end..).unwrap_or_default().to_string(),
            composing: field.composing.clone(),
        })
    }

    fn ime_edit(&mut self, edit: ImeEdit, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(target) = self.ime_target() else {
            return;
        };
        if target == ImeTarget::Filter {
            match edit {
                ImeEdit::Compose(next) => self.filter_composing = next,
                ImeEdit::Commit(text) => {
                    self.filter.push_str(&text);
                    self.filter_changed(cx);
                }
            }
            return;
        }
        let Some(field) = self.ime_field_mut(target) else {
            return;
        };
        match edit {
            ImeEdit::Compose(next) => field.composing = next,
            ImeEdit::Commit(text) => {
                field.paste(&text);
                // what typing or a paste sets off in each field
                match target {
                    ImeTarget::Checksum => self.sum_field_changed(cx),
                    ImeTarget::Path => self.refresh_path_matches(),
                    _ => {}
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_support::{Lab, key, open_browser};
    use super::*;

    fn app() -> gpui::TestApp {
        gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(icons::Assets),
        )
    }

    #[test]
    fn the_filter_takes_a_key_once_and_what_an_input_method_types() {
        let lab = Lab::new("ime-filter");
        let mut app = app();
        let mut window = open_browser(&mut app, &lab.dir);
        window.update(|browser, window, cx| browser.focus.focus(window, cx));
        app.run_until_parked();
        // the listing has the input method's handler: a key Koguma
        // lets through would be typed a second time by it
        window.simulate_keystroke("b");
        window.update(|browser, window, cx| {
            assert_eq!(browser.filter, "b", "a plain key types once");
            assert_eq!(browser.ime_target(), Some(ImeTarget::Filter));
            browser.ime_edit(ImeEdit::Compose(Some("てき".into())), window, cx);
            assert_eq!(browser.filter, "b");
            assert_eq!(
                browser.ime_state(cx).unwrap().composing.as_deref(),
                Some("てき")
            );
            browser.ime_edit(ImeEdit::Compose(None), window, cx);
            browser.ime_edit(ImeEdit::Commit("本".into()), window, cx);
            assert_eq!(browser.filter, "b本");
        });
    }

    #[test]
    fn a_rename_takes_the_input_method_at_the_caret() {
        let lab = Lab::new("ime-rename");
        let mut app = app();
        let mut window = open_browser(&mut app, &lab.dir);
        window.update(|browser, window, cx| {
            browser.route_key(&key("down"), cx);
            browser.start_rename(cx);
            assert_eq!(browser.ime_target(), Some(ImeTarget::Rename));
            let field = &mut browser.tab_mut().rename_field;
            *field = input::Field::new("notes.txt");
            field.cursor = "notes".len();
            let state = browser.ime_state(cx).unwrap();
            assert_eq!(
                (state.before.as_str(), state.after.as_str()),
                ("notes", ".txt")
            );
            browser.ime_edit(ImeEdit::Compose(Some("にっき".into())), window, cx);
            assert_eq!(browser.tab().rename_field.text(), "notes.txt");
            browser.ime_edit(ImeEdit::Compose(None), window, cx);
            browser.ime_edit(ImeEdit::Commit("日記".into()), window, cx);
            assert_eq!(browser.tab().rename_field.text(), "notes日記.txt");
            assert_eq!(browser.tab().rename_field.composing, None);
        });
    }

    #[test]
    fn a_password_takes_no_input_method() {
        let lab = Lab::new("ime-password");
        let mut app = app();
        let mut window = open_browser(&mut app, &lab.dir);
        window.update(|browser, _, cx| {
            browser.open_connect_dialog(cx);
            assert_eq!(browser.ime_target(), Some(ImeTarget::ConnectField));
            browser.connect.as_mut().unwrap().focus = FIELD_PASSWORD;
            assert_eq!(browser.ime_target(), None);
            assert!(browser.ime_state(cx).is_none());
        });
    }
}
