//! The key=value state-file store: the grammar Koguma's and Kamuy's
//! state files speak, one home. A record per line, the key split at
//! the first `=` (a value may carry `=`; the filter buffer does),
//! unknown keys and malformed lines die quietly in the reader, so a
//! future key or a hand-edited file cannot break an older reader. A
//! save goes through [`Loaded`], which puts back what the reader did not
//! know, so going back to an older version and forward again loses
//! nothing. docs/file-formats.md is what both apps promise.
//!
//! The file lands through `files::write_atomic` (one rename, the
//! bytes fsynced first, 0600); the debounce cadence is the caller's
//! policy (a slider drag and a typing buffer quiet at different
//! rates), so only the grammar and the location live here.

use std::path::PathBuf;

/// Where an app's state file lives: the config dir (the spec's
/// fallback chain) under the app's name, then `state`.
pub fn state_file(app: &str) -> Option<PathBuf> {
    Some(crate::xdg::config_dir().join(app).join("state"))
}

/// Read a state file's text. A byte that isn't UTF-8 (a hand edit in
/// another encoding) becomes U+FFFD instead of making the whole file
/// unreadable: a file read as missing would be saved over, losing what
/// a newer version kept in it. None only when the file can't be read.
pub fn read(path: &std::path::Path) -> Option<String> {
    let bytes = std::fs::read(path).ok()?;
    Some(match String::from_utf8(bytes) {
        Ok(text) => text,
        Err(err) => String::from_utf8_lossy(err.as_bytes()).into_owned(),
    })
}

/// Parse the file's text into records, in file order. Lines without
/// `=` are skipped (blank lines, hand-edit debris); a value keeps
/// everything after the first `=`, `=` included.
pub fn parse(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter_map(|line| {
            let (key, value) = line.split_once('=')?;
            Some((key.to_string(), value.to_string()))
        })
        .collect()
}

/// Render records to the file's text. A value carrying a newline
/// would tear the line-based record and silently lose every line
/// after it on the next load (a newline is legal in a Linux path),
/// so that record is dropped rather than saved wrong. A trailing
/// newline because a config file ends with one.
pub fn render<'a, I>(records: I) -> String
where
    I: IntoIterator<Item = (&'a str, &'a str)>,
{
    let mut text = String::new();
    for (key, value) in records {
        if value.contains('\n') || value.contains('\r') {
            continue;
        }
        text.push_str(key);
        text.push('=');
        text.push_str(value);
        text.push('\n');
    }
    text
}

/// A state file as it was read: its records, and what this version made
/// of them. Saving through it keeps what a newer version wrote (#182),
/// as kuma-shell does for config.toml (#201).
#[derive(Debug, Default)]
pub struct Loaded {
    file: Vec<(String, String)>,
    understood: Vec<(String, String)>,
}

impl Loaded {
    /// `understood` is what the app would have saved right after reading
    /// `text`.
    pub fn new(text: &str, understood: Vec<(String, String)>) -> Self {
        Self {
            file: parse(text),
            understood,
        }
    }

    /// After a save: what it wrote is the file now, and `now` the records
    /// it was made from. Without this, a later save would compare against
    /// the file as it was at startup, and changing a setting back would
    /// put a newer version's value back too.
    pub fn saved(&mut self, text: &str, now: Vec<(String, String)>) {
        *self = Self::new(text, now);
    }

    /// The text to save, given the app's records now. A key the app did
    /// not change keeps the file's own lines, so a choice this version
    /// does not know survives. A key it does not know at all is kept as
    /// it was. `listed` names the keys that number a list, such as
    /// `tab0` and `tab1`: the app always writes those itself, or a
    /// closed tab would come back.
    pub fn render(&self, now: &[(String, String)], listed: impl Fn(&str) -> bool) -> String {
        fn lines<'a>(records: &'a [(String, String)], key: &str) -> Vec<(&'a str, &'a str)> {
            records
                .iter()
                .filter(|(name, _)| name == key)
                .map(|(name, value)| (name.as_str(), value.as_str()))
                .collect()
        }
        let mut seen = std::collections::HashSet::new();
        let mut out = Vec::new();
        for (key, _) in now {
            if !seen.insert(key.as_str()) {
                continue;
            }
            let (ours, theirs) = (lines(now, key), lines(&self.file, key));
            let untouched = !theirs.is_empty() && ours == lines(&self.understood, key);
            out.extend(if untouched && !listed(key) {
                theirs
            } else {
                ours
            });
        }
        for (key, value) in &self.file {
            let known = seen.contains(key.as_str())
                || listed(key)
                || self.understood.iter().any(|(name, _)| name == key);
            if !known {
                out.push((key, value));
            }
        }
        render(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_state_file_with_a_stray_byte_still_reads() {
        let path = std::env::temp_dir().join(format!("kuma-config-read-{}", std::process::id()));
        std::fs::write(&path, b"view=list\nfrom_newer=caf\xe9\n").unwrap();
        let text = read(&path).expect("read, not lost");
        let records = parse(&text);
        assert_eq!(records[0], ("view".to_string(), "list".to_string()));
        assert_eq!(records[1].0, "from_newer");
        let _ = std::fs::remove_file(&path);
    }

    fn records(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect()
    }

    fn tabs(key: &str) -> bool {
        key.starts_with("tab")
    }

    const NEWER: &str = "sort=created\nscale=1.0\ntab0=/a\ntab1=/b\nlater=1\nlater=2\n";

    #[test]
    fn a_save_keeps_what_this_version_does_not_know() {
        let understood = records(&[
            ("sort", "name"),
            ("scale", "1"),
            ("tab0", "/a"),
            ("tab1", "/b"),
        ]);
        let loaded = Loaded::new(NEWER, understood.clone());
        assert_eq!(loaded.render(&understood, tabs), NEWER);
        // what changed is written, and only that
        let now = records(&[("sort", "size"), ("scale", "1"), ("tab0", "/b")]);
        assert_eq!(
            loaded.render(&now, tabs),
            "sort=size\nscale=1.0\ntab0=/b\nlater=1\nlater=2\n",
            "a closed tab stays closed"
        );
    }

    #[test]
    fn a_setting_changed_back_stays_as_chosen() {
        let understood = records(&[("sort", "name")]);
        let mut loaded = Loaded::new("sort=created\nlater=1\n", understood);
        let other = records(&[("sort", "size")]);
        let text = loaded.render(&other, |_| false);
        loaded.saved(&text, other);
        // back to what this version first made of the file
        let back = records(&[("sort", "name")]);
        assert_eq!(loaded.render(&back, |_| false), "sort=name\nlater=1\n");
    }

    #[test]
    fn a_key_with_many_lines_is_one_value() {
        let understood = records(&[("unfolded", "a"), ("unfolded", "b")]);
        let loaded = Loaded::new("unfolded=b\nunfolded=a\n", understood);
        let one = records(&[("unfolded", "b")]);
        assert_eq!(loaded.render(&one, |_| false), "unfolded=b\n");
        // the last one folded again takes its lines out
        assert_eq!(loaded.render(&[], |_| false), "");
    }

    #[test]
    fn a_first_save_writes_everything() {
        let now = records(&[("sort", "name"), ("tab0", "/a")]);
        assert_eq!(Loaded::default().render(&now, tabs), "sort=name\ntab0=/a\n");
    }

    #[test]
    fn parse_splits_at_the_first_equals() {
        let records = parse("sort=name\nfilter=a=b=c\n\nnoise\nlast=wins\nsort=size\n");
        assert_eq!(
            records,
            vec![
                ("sort".to_string(), "name".to_string()),
                ("filter".to_string(), "a=b=c".to_string()),
                ("last".to_string(), "wins".to_string()),
                ("sort".to_string(), "size".to_string()),
            ]
        );
    }

    #[test]
    fn parse_of_an_empty_or_absent_file_is_empty() {
        assert!(parse("").is_empty());
        assert!(parse("\n\n").is_empty());
    }

    #[test]
    fn render_writes_one_record_per_line() {
        let text = render([("sort", "name"), ("filter", "a=b"), ("scale", "1.25")]);
        assert_eq!(text, "sort=name\nfilter=a=b\nscale=1.25\n");
    }

    #[test]
    fn render_drops_a_tearing_value_rather_than_saving_it_wrong() {
        let text = render([
            ("tab0", "/home/martin/docs"),
            ("tab1", "/odd\nname"),
            ("tab2", "/ok"),
        ]);
        assert_eq!(text, "tab0=/home/martin/docs\ntab2=/ok\n");
    }
}
