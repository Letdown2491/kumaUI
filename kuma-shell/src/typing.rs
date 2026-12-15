//! What a key does to a single-line text field.
//!
//! The fields have no caret: typing lands at the end. The one
//! selection is all of the text (Ctrl+A), which the next key replaces,
//! clears, or drops (#197).

use gpui::{App, Div, Keystroke, SharedString, div, prelude::*, px, rgb};

/// Apply a key to `text`: typing, Backspace, paste (Ctrl+V), clear
/// (Ctrl+U), and select all (Ctrl+A). `selected` says whether all of
/// the text is selected: typing or pasting then replaces it, and
/// Backspace or Delete clears it. Any key drops the selection, other
/// than Ctrl+A itself. False for any other key, such as Enter, which
/// is the field's own business.
pub fn edit(text: &mut String, selected: &mut bool, keystroke: &Keystroke, cx: &App) -> bool {
    let paste =
        |text: &mut String| crate::paste::pasted_text(cx).map(|pasted| text.push_str(&pasted));
    apply(text, selected, keystroke, paste)
}

/// `edit` without the clipboard, so tests can hand it a paste.
fn apply(
    text: &mut String,
    selected: &mut bool,
    keystroke: &Keystroke,
    paste: impl FnOnce(&mut String) -> Option<()>,
) -> bool {
    let modifiers = &keystroke.modifiers;
    let shortcut = modifiers.control || modifiers.platform;
    let all = std::mem::take(selected);
    match keystroke.key.as_str() {
        "a" if shortcut => {
            *selected = !text.is_empty();
            true
        }
        "backspace" | "delete" if all => {
            text.clear();
            true
        }
        "backspace" => {
            text.pop();
            true
        }
        "v" if shortcut => {
            let mut pasted = String::new();
            if paste(&mut pasted).is_some() {
                if all {
                    text.clear();
                }
                text.push_str(&pasted);
            } else {
                // nothing to paste: the selection stays
                *selected = all;
            }
            true
        }
        "u" if shortcut => {
            text.clear();
            true
        }
        _ => match typed(keystroke) {
            Some(typed) => {
                if all {
                    text.clear();
                }
                text.push_str(typed);
                true
            }
            None => false,
        },
    }
}

/// A field's text as drawn, highlighted while all of it is selected.
/// Every field draws its selection this way, over dots for a password.
pub fn text(content: impl Into<SharedString>, selected: bool) -> Div {
    let theme = crate::theme::current();
    div()
        .flex_none()
        .min_w_0()
        .when(selected, |el| {
            el.rounded(px(3.))
                .bg(rgb(theme.accent))
                .text_color(rgb(theme.accent_text))
        })
        .child(content.into())
}

/// What an input method is composing, drawn after a field's text and
/// underlined until it is typed or taken back (#210).
pub fn composing(content: impl Into<SharedString>) -> Div {
    div()
        .flex_none()
        .underline()
        .text_color(rgb(crate::theme::current().text))
        .child(content.into())
}

/// An input method's edit to a field that types only at its end, the
/// way `edit` does: typing replaces a selection of all of the text.
/// True when the text changed.
pub fn ime_edit(
    text: &mut String,
    selected: &mut bool,
    composing: &mut Option<String>,
    edit: kuma_platform::ime::ImeEdit,
) -> bool {
    match edit {
        kuma_platform::ime::ImeEdit::Compose(next) => {
            *composing = next;
            false
        }
        kuma_platform::ime::ImeEdit::Commit(typed) => {
            if std::mem::take(selected) {
                text.clear();
            }
            text.push_str(&typed);
            true
        }
    }
}

/// The text a key types. Not its name: shift+a and caps lock both name
/// the key "a", and only `key_char` has the capital.
fn typed(keystroke: &Keystroke) -> Option<&str> {
    let modifiers = &keystroke.modifiers;
    if modifiers.control || modifiers.alt || modifiers.platform || modifiers.function {
        return None;
    }
    keystroke
        .key_char
        .as_deref()
        .filter(|typed| !typed.is_empty() && !typed.chars().any(char::is_control))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A field drawn the way the shell's are: typing by `edit`, with the
    /// input method's handler registered while it paints (#210).
    struct Field {
        focus: gpui::FocusHandle,
        text: String,
        composing: Option<String>,
        stop: bool,
    }

    impl kuma_platform::ime::ImeField for Field {
        fn ime_state(&self, _: &App) -> Option<kuma_platform::ime::ImeState> {
            Some(kuma_platform::ime::ImeState {
                before: self.text.clone(),
                ..Default::default()
            })
        }

        fn ime_edit(
            &mut self,
            edit: kuma_platform::ime::ImeEdit,
            _: &mut gpui::Window,
            _: &mut gpui::Context<Self>,
        ) {
            ime_edit(&mut self.text, &mut false, &mut self.composing, edit);
        }
    }

    impl Render for Field {
        fn render(
            &mut self,
            _: &mut gpui::Window,
            cx: &mut gpui::Context<Self>,
        ) -> impl IntoElement {
            div()
                .size_full()
                .relative()
                .track_focus(&self.focus)
                .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, _, cx| {
                    if edit(&mut this.text, &mut false, &event.keystroke, cx) && this.stop {
                        cx.stop_propagation();
                    }
                }))
                .child(kuma_platform::ime::anchor(cx.entity(), self.focus.clone()))
        }
    }

    fn typed_into(stop: bool) -> String {
        let mut app = gpui::TestApp::new();
        let mut window = app.open_window(|window, cx| {
            let focus = cx.focus_handle();
            focus.focus(window, cx);
            Field {
                focus,
                text: String::new(),
                composing: None,
                stop,
            }
        });
        app.run_until_parked();
        // not through window.update, which would hold the field the
        // input method's handler types into
        window.simulate_keystroke("f");
        window.update(|field, _, _| field.text.clone())
    }

    #[test]
    fn a_field_with_an_input_method_types_a_key_once() {
        // the handler is registered: a key the field lets through is
        // typed a second time by it, which is why every field stops one
        assert_eq!(typed_into(false), "ff");
        assert_eq!(typed_into(true), "f");
    }

    fn key(name: &str, key_char: Option<&str>) -> Keystroke {
        let mut keystroke = Keystroke::parse_with_os(name, gpui::OperatingSystem::Linux).unwrap();
        keystroke.key_char = key_char.map(str::to_owned);
        keystroke
    }

    /// Run keys through `apply`, with `clipboard` as what a paste
    /// finds.
    fn press(text: &mut String, selected: &mut bool, keys: &[Keystroke], clipboard: Option<&str>) {
        for keystroke in keys {
            apply(text, selected, keystroke, |into: &mut String| {
                clipboard.map(|pasted| into.push_str(pasted))
            });
        }
    }

    #[test]
    fn select_all_then_backspace_or_delete_empties() {
        for clear in ["backspace", "delete"] {
            let (mut text, mut selected) = ("firefox".to_string(), false);
            press(&mut text, &mut selected, &[key("ctrl-a", Some("a"))], None);
            assert!(selected);
            press(&mut text, &mut selected, &[key(clear, None)], None);
            assert_eq!(text, "", "{clear}");
            assert!(!selected);
        }
    }

    #[test]
    fn select_all_then_typing_replaces() {
        let (mut text, mut selected) = ("firefox".to_string(), false);
        let keys = [
            key("ctrl-a", Some("a")),
            key("k", Some("k")),
            key("u", Some("u")),
        ];
        press(&mut text, &mut selected, &keys, None);
        assert_eq!(text, "ku");
        assert!(!selected);
    }

    #[test]
    fn select_all_then_paste_replaces() {
        let (mut text, mut selected) = ("old".to_string(), false);
        let keys = [key("ctrl-a", Some("a")), key("ctrl-v", Some("v"))];
        press(&mut text, &mut selected, &keys, Some("new"));
        assert_eq!(text, "new");
        assert!(!selected);
        // an empty clipboard changes nothing, the selection included
        press(&mut text, &mut selected, &[key("ctrl-a", Some("a"))], None);
        press(&mut text, &mut selected, &[key("ctrl-v", Some("v"))], None);
        assert_eq!(text, "new");
        assert!(selected);
    }

    #[test]
    fn another_key_drops_the_selection_and_keeps_the_text() {
        for other in ["left", "escape", "enter", "tab"] {
            let (mut text, mut selected) = ("kuma".to_string(), false);
            press(&mut text, &mut selected, &[key("ctrl-a", Some("a"))], None);
            let mut keystroke = key(other, None);
            if other == "enter" {
                keystroke.key_char = Some("\n".into());
            }
            assert!(!apply(
                &mut text,
                &mut selected,
                &keystroke,
                |_: &mut String| None
            ));
            assert_eq!(text, "kuma", "{other}");
            assert!(!selected, "{other}");
            // and Backspace afterwards takes one character, as before
            press(&mut text, &mut selected, &[key("backspace", None)], None);
            assert_eq!(text, "kum");
        }
    }

    #[test]
    fn an_empty_field_has_nothing_to_select() {
        let (mut text, mut selected) = (String::new(), false);
        press(&mut text, &mut selected, &[key("ctrl-a", Some("a"))], None);
        assert!(!selected);
    }

    #[test]
    fn only_text_is_typed() {
        assert_eq!(typed(&key("shift-a", Some("A"))), Some("A"));
        assert_eq!(typed(&key("space", Some(" "))), Some(" "));
        assert_eq!(typed(&key("e", Some("é"))), Some("é"));
        // shortcuts, and keys that type nothing or a control character
        assert_eq!(typed(&key("ctrl-a", Some("a"))), None);
        assert_eq!(typed(&key("left", None)), None);
        assert_eq!(typed(&key("enter", Some("\n"))), None);
        assert_eq!(typed(&key("tab", Some("\t"))), None);
        assert_eq!(typed(&key("escape", Some("\u{1b}"))), None);
    }
}
