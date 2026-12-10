//! How long ago something happened, in words, for the panels: "just
//! now", "12 minutes ago", "yesterday". Coarse on purpose, since the
//! panels redraw when they open, not on a clock. The Nostr panel keeps
//! its own compact "2m ago".

use std::time::Duration;

/// The age in words, lower case, to sit inside a sentence ("Checked
/// just now"). [`ago_capitalized`] starts a line with it.
pub fn ago(age: Duration) -> String {
    let minutes = age.as_secs() / 60;
    match minutes {
        0 => "just now".into(),
        1 => "1 minute ago".into(),
        2..60 => format!("{minutes} minutes ago"),
        60..120 => "1 hour ago".into(),
        120..1440 => format!("{} hours ago", minutes / 60),
        1440..2880 => "yesterday".into(),
        _ => format!("{} days ago", minutes / 1440),
    }
}

/// The same words, starting with a capital: "Just now", "Yesterday".
pub fn ago_capitalized(age: Duration) -> String {
    let words = ago(age);
    let mut chars = words.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => words,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ages_read_as_people_say_them() {
        let mins = |m: u64| Duration::from_secs(m * 60);
        assert_eq!(ago(Duration::from_secs(20)), "just now");
        assert_eq!(ago(mins(1)), "1 minute ago");
        assert_eq!(ago(mins(12)), "12 minutes ago");
        assert_eq!(ago(mins(90)), "1 hour ago");
        assert_eq!(ago(mins(5 * 60)), "5 hours ago");
        assert_eq!(ago(mins(30 * 60)), "yesterday");
        assert_eq!(ago(mins(3 * 1440)), "3 days ago");
        assert_eq!(ago_capitalized(Duration::ZERO), "Just now");
        assert_eq!(ago_capitalized(mins(30 * 60)), "Yesterday");
    }
}
