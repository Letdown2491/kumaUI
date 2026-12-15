//! Typing through an input method, such as Fcitx 5 for Chinese,
//! Japanese and Korean (#210).
//!
//! gpui sends an input method's text only to a field that registers an
//! input handler while it paints, and turns the input method off for a
//! window that has none. A view with text fields implements
//! [`ImeField`] and puts [`anchor`] inside the field it is typing in.
//! A password field registers nothing, so its keys never pass through
//! an input method.
//!
//! The text being composed is kept apart from the field's text, and
//! drawn after it, underlined, until the input method commits it or
//! takes it back. A plain key still reaches the view's own key handler
//! first; a handler that types the key stops it there, or gpui would
//! type it a second time through the input handler.

use std::ops::Range;

use gpui::{
    App, Bounds, Entity, FocusHandle, InputHandler, IntoElement, Pixels, Point, Styled,
    UTF16Selection, Window, canvas,
};

/// What an input method sees of the field being typed in: its text
/// before and after the caret, and what is being composed at the caret.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ImeState {
    pub before: String,
    pub after: String,
    pub composing: Option<String>,
}

/// What an input method does to the field.
#[derive(Clone, Debug, PartialEq)]
pub enum ImeEdit {
    /// Text to type at the caret, in place of what was being composed.
    Commit(String),
    /// What is being composed now, or None when it was taken back.
    Compose(Option<String>),
}

/// A view whose text fields an input method can type into.
pub trait ImeField: 'static + Sized {
    /// The field being typed in, or None when there is none, or it
    /// takes a password: the input method then stays off.
    fn ime_state(&self, cx: &App) -> Option<ImeState>;

    /// Apply what the input method did to that field.
    fn ime_edit(&mut self, edit: ImeEdit, window: &mut Window, cx: &mut gpui::Context<Self>);
}

/// An invisible element that fills its parent, which should be the
/// field (give it `relative()`), and registers the view's input handler
/// while `focus` has the keyboard. The input method's candidate window
/// opens beside it.
pub fn anchor<V: ImeField>(view: Entity<V>, focus: FocusHandle) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |bounds, _, window, cx| {
            window.handle_input(&focus, Adapter { view, bounds }, cx);
        },
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

struct Adapter<V: ImeField> {
    view: Entity<V>,
    bounds: Bounds<Pixels>,
}

fn utf16(text: &str) -> usize {
    text.encode_utf16().count()
}

/// The part of `text` between two UTF-16 offsets, clamped to it.
fn slice_utf16(text: &str, range: Range<usize>) -> String {
    let units: Vec<u16> = text.encode_utf16().collect();
    let end = range.end.min(units.len());
    let start = range.start.min(end);
    String::from_utf16_lossy(&units[start..end])
}

impl ImeState {
    /// The whole field as the input method sees it.
    fn document(&self) -> String {
        format!(
            "{}{}{}",
            self.before,
            self.composing.as_deref().unwrap_or(""),
            self.after
        )
    }

    fn marked(&self) -> Option<Range<usize>> {
        let start = utf16(&self.before);
        self.composing
            .as_deref()
            .map(|text| start..start + utf16(text))
    }

    /// The caret: after what is being composed.
    fn caret(&self) -> usize {
        utf16(&self.before) + self.composing.as_deref().map_or(0, utf16)
    }
}

impl<V: ImeField> Adapter<V> {
    fn state(&self, cx: &App) -> Option<ImeState> {
        self.view.read(cx).ime_state(cx)
    }

    fn edit(&self, edit: ImeEdit, window: &mut Window, cx: &mut App) {
        self.view.update(cx, |view, cx| {
            view.ime_edit(edit, window, cx);
            cx.notify();
        });
    }
}

impl<V: ImeField> InputHandler for Adapter<V> {
    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        cx: &mut App,
    ) -> Option<UTF16Selection> {
        let caret = self.state(cx)?.caret();
        Some(UTF16Selection {
            range: caret..caret,
            reversed: false,
        })
    }

    fn marked_text_range(&mut self, _window: &mut Window, cx: &mut App) -> Option<Range<usize>> {
        self.state(cx)?.marked()
    }

    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        adjusted_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        cx: &mut App,
    ) -> Option<String> {
        let document = self.state(cx)?.document();
        let len = utf16(&document);
        let end = range_utf16.end.min(len);
        let start = range_utf16.start.min(end);
        *adjusted_range = Some(start..end);
        Some(slice_utf16(&document, start..end))
    }

    /// Typing replaces what was being composed. The fields type only at
    /// the caret, so another range is not honored, but deleting what
    /// was being composed is.
    fn replace_text_in_range(
        &mut self,
        _replacement_range: Option<Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.edit(ImeEdit::Compose(None), window, cx);
        if !text.is_empty() {
            self.edit(ImeEdit::Commit(text.to_string()), window, cx);
        }
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _range_utf16: Option<Range<usize>>,
        new_text: &str,
        _new_selected_range: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let composing = (!new_text.is_empty()).then(|| new_text.to_string());
        self.edit(ImeEdit::Compose(composing), window, cx);
    }

    /// The text being composed stays, as typed text.
    fn unmark_text(&mut self, window: &mut Window, cx: &mut App) {
        if let Some(text) = self.state(cx).and_then(|state| state.composing) {
            self.edit(ImeEdit::Compose(None), window, cx);
            self.edit(ImeEdit::Commit(text), window, cx);
        }
    }

    /// The field, for any range: the candidate window opens under it.
    fn bounds_for_range(
        &mut self,
        _range_utf16: Range<usize>,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Option<Bounds<Pixels>> {
        Some(self.bounds)
    }

    fn character_index_for_point(
        &mut self,
        _point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Option<usize> {
        None
    }

    fn element_bounds(&mut self, _window: &mut Window, _cx: &mut App) -> Option<Bounds<Pixels>> {
        Some(self.bounds)
    }

    fn accepts_text_input(&mut self, _window: &mut Window, cx: &mut App) -> bool {
        self.state(cx).is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_input_method_sees_the_text_and_what_is_composed_at_the_caret() {
        let state = ImeState {
            before: "日本".to_string(),
            after: "!".to_string(),
            composing: Some("ご".to_string()),
        };
        assert_eq!(state.document(), "日本ご!");
        assert_eq!(state.marked(), Some(2..3));
        assert_eq!(state.caret(), 3);
        // offsets count UTF-16 units: an emoji takes two
        assert_eq!(slice_utf16("a😀b", 1..3), "😀");
        assert_eq!(slice_utf16("abc", 2..9), "c");
        let plain = ImeState {
            before: "ab".to_string(),
            ..Default::default()
        };
        assert_eq!(plain.marked(), None);
        assert_eq!(plain.caret(), 2);
    }
}
