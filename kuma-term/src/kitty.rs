//! The kitty keyboard protocol: the progressive-enhancement flags the
//! input encoder reads.
//!
//! A program turns the protocol on by writing CSI-u sequences on its
//! own output: `CSI ? u` asks what the terminal has active,
//! `CSI = flags ; mode u` sets the flags, `CSI > flags u` pushes a mode
//! and `CSI < n u` pops. alacritty_terminal keeps that stack (with
//! `kitty_keyboard` on): one for each screen, swapped when a program
//! enters or leaves the alternate screen, cleared by a reset, and the
//! query answered through the event proxy. The encoder shifts into the
//! CSI-u encoding while the program asked for disambiguation:
//! shift+enter, ctrl+tab, and chords that would otherwise collapse
//! into bare C0 bytes arrive as distinct escapes.
//!
//! Only the disambiguate flag changes the encoding today. The other
//! enhancement bits (event types, alternate keys, all keys as escape
//! codes, associated text) are reported honestly, but the encoder keeps
//! their legacy shapes: gpui's keystroke carries no release events and
//! no key location, so event reporting cannot be honest and the numpad
//! keys arrive under the names of their twin keys anyway.

use alacritty_terminal::term::TermMode;

/// Flag 1: disambiguate escape codes, the CSI-u encoding for chords.
pub const DISAMBIGUATE: u16 = 0b00001;

/// The protocol's flags in force, from the terminal's mode: bit for bit
/// the numbers the protocol uses (1, 2, 4, 8, 16).
pub fn flags(mode: TermMode) -> u16 {
    [
        (TermMode::DISAMBIGUATE_ESC_CODES, 1),
        (TermMode::REPORT_EVENT_TYPES, 2),
        (TermMode::REPORT_ALTERNATE_KEYS, 4),
        (TermMode::REPORT_ALL_KEYS_AS_ESC, 8),
        (TermMode::REPORT_ASSOCIATED_TEXT, 16),
    ]
    .into_iter()
    .filter(|(bit, _)| mode.contains(*bit))
    .map(|(_, flag)| flag)
    .sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_flags_are_the_protocols_numbers() {
        assert_eq!(flags(TermMode::empty()), 0);
        assert_eq!(flags(TermMode::DISAMBIGUATE_ESC_CODES), DISAMBIGUATE);
        assert_eq!(
            flags(TermMode::DISAMBIGUATE_ESC_CODES | TermMode::REPORT_ALL_KEYS_AS_ESC),
            9
        );
        assert_eq!(flags(TermMode::KITTY_KEYBOARD_PROTOCOL), 31);
    }
}
