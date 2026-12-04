//! What a key does to a single-line text field.

use gpui::{App, Keystroke};

/// Apply a key to `text`: typing, Backspace, paste (Ctrl+V), and clear
/// (Ctrl+U). False for any other key, such as Enter, which is the
/// field's own business.
pub fn edit(text: &mut String, keystroke: &Keystroke, cx: &App) -> bool {
    let modifiers = &keystroke.modifiers;
    let shortcut = modifiers.control || modifiers.platform;
    match keystroke.key.as_str() {
        "backspace" => {
            text.pop();
            true
        }
        "v" if shortcut => {
            if let Some(pasted) = crate::paste::pasted_text(cx) {
                text.push_str(&pasted);
            }
            true
        }
        "u" if shortcut => {
            text.clear();
            true
        }
        _ => match typed(keystroke) {
            Some(typed) => {
                text.push_str(typed);
                true
            }
            None => false,
        },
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

    fn key(name: &str, key_char: Option<&str>) -> Keystroke {
        let mut keystroke = Keystroke::parse_with_os(name, gpui::OperatingSystem::Linux).unwrap();
        keystroke.key_char = key_char.map(str::to_owned);
        keystroke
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
