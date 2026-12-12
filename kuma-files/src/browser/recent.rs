//! Recent files: reading and writing the shared recently-used.xbel,
//! and the dates and URIs in it.

use super::*;

/// A file:// URI with minimal percent-encoding for odd characters.
pub(super) fn path_uri(path: &Path) -> String {
    let mut uri = String::from("file://");
    for byte in path.as_os_str().as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'/' | b'.' | b'_' | b'-' | b'~' => {
                uri.push(*byte as char)
            }
            other => uri.push_str(&format!("%{other:02X}")),
        }
    }
    uri
}

/// The inverse of path_uri for file:// URIs from gtk bookmarks and
/// recent-files xbel. Undecodable bytes become replacement chars.
pub(super) fn uri_decode(uri: &str) -> PathBuf {
    let uri = uri.strip_prefix("file://").unwrap_or(uri);
    PathBuf::from(kuma_platform::files::percent_decode(uri, false))
}

/// Escape text for XML attribute/character data (xbel hrefs).
pub(super) fn xml_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            other => out.push(other),
        }
    }
    out
}

/// One recently-used file: where it lives and when we last opened it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct RecentEntry {
    pub(super) path: PathBuf,
    pub(super) modified: i64,
}

/// The recently-used store: the freedesktop xbel other GTK apps write.
pub(super) fn recent_xbel_path() -> Option<PathBuf> {
    Some(dirs::data_dir()?.join("recently-used.xbel"))
}

/// Days since 1970-01-01 from a civil date (Howard Hinnant's
/// days_from_civil); the arithmetic works for all of the common era.
pub(super) fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// The inverse: a civil date from days since the epoch.
pub(super) fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// ISO 8601 UTC ("2026-10-06T09:15:00Z") to unix seconds. Fractional
/// seconds and offsets are tolerated by taking the fields literally.
pub(super) fn iso_to_secs(text: &str) -> Option<i64> {
    let text = text.trim().trim_end_matches('Z');
    let (date, time) = text.split_once('T')?;
    let time = time.split('.').next()?.trim_end_matches('Z');
    let mut date = date.split('-');
    let year: i64 = date.next()?.parse().ok()?;
    let month: i64 = date.next()?.parse().ok()?;
    let day: i64 = date.next()?.parse().ok()?;
    let mut time = time.split(':');
    let hour: i64 = time.next()?.parse().ok()?;
    let minute: i64 = time.next()?.parse().ok()?;
    let second: i64 = time.next().unwrap_or("0").parse().ok()?;
    Some(days_from_civil(year, month, day) * 86400 + hour * 3600 + minute * 60 + second)
}

/// Unix seconds back to ISO 8601 UTC, the shape GTK writes.
pub(super) fn secs_to_iso(secs: i64) -> String {
    let days = secs.div_euclid(86400);
    let rem = secs.rem_euclid(86400);
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

/// Parse the bookmark entries out of an xbel document. Tolerant of
/// single-line or multi-line forms: each <bookmark ...> starts a
/// segment whose attributes run to the first '>'. Timestamps come
/// from the spec's `visited` ISO attribute, falling back to a unix
/// `timestamp` some writers use.
pub(super) fn parse_xbel(text: &str) -> Vec<RecentEntry> {
    let mut out: Vec<RecentEntry> = Vec::new();
    for segment in text.split("<bookmark ").skip(1) {
        let Some((attrs, _)) = segment.split_once('>') else {
            continue;
        };
        let Some(href) = attr_value(attrs, "href") else {
            continue;
        };
        let Some(path) = href.strip_prefix("file://").map(uri_decode) else {
            continue;
        };
        let modified = attr_value(attrs, "visited")
            .and_then(|ts| iso_to_secs(&ts))
            .or_else(|| attr_value(attrs, "timestamp").and_then(|ts| ts.parse::<i64>().ok()))
            .unwrap_or(0);
        // a file may appear more than once (appended by different
        // apps); keep the newest visit
        match out.iter_mut().find(|entry| entry.path == path) {
            Some(existing) => existing.modified = existing.modified.max(modified),
            None => out.push(RecentEntry { path, modified }),
        }
    }
    out
}

/// One attribute out of a tag's attribute text: name="value".
pub(super) fn attr_value(attrs: &str, name: &str) -> Option<String> {
    let needle = format!("{name}=\"");
    let start = attrs.find(&needle)? + needle.len();
    let rest = &attrs[start..];
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

/// Merge one open into the recency list: bump to front, newest
/// first, capped so our writes stay bounded (the store may hold
/// thousands of entries other apps put there).
pub(super) fn merge_recent(
    mut entries: Vec<RecentEntry>,
    path: PathBuf,
    timestamp: i64,
    cap: usize,
) -> Vec<RecentEntry> {
    entries.retain(|entry| entry.path != path);
    entries.insert(
        0,
        RecentEntry {
            path,
            modified: timestamp,
        },
    );
    entries.sort_by(|a, b| {
        b.modified
            .cmp(&a.modified)
            .then_with(|| a.path.cmp(&b.path))
    });
    entries.truncate(cap);
    entries
}

/// Serialize recency entries back to the xbel shape GTK expects:
/// ISO `visited` on the bookmark, plus a bookmark:application child
/// carrying the same time in `modified`.
pub(super) fn xbel_text(entries: &[RecentEntry]) -> String {
    let mut out = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"no\"?>\n\
         <xbel version=\"1.0\"\n\
         \x20     xmlns:bookmark=\"http://www.freedesktop.org/standards/desktop-bookmarks\"\n\
         \x20     xmlns:mime=\"http://www.freedesktop.org/standards/thumbnail-module\">\n",
    );
    for entry in entries {
        let iso = secs_to_iso(entry.modified);
        out.push_str(&format!(
            "  <bookmark href=\"{}\" visited=\"{}\">\n    <info>\n      <metadata owner=\"http://freedesktop.org\">\n        <bookmark:applications>\n          <bookmark:application name=\"kuma-files\" exec=\"&apos;kuma-files&apos; %u\" modified=\"{}\" count=\"1\"/>\n        </bookmark:applications>\n      </metadata>\n    </info>\n  </bookmark>\n",
            xml_escape(&path_uri(&entry.path)),
            iso,
            iso,
        ));
    }
    out.push_str("</xbel>\n");
    out
}

/// The freedesktop recency write: every open road notes here, the
/// manager's Enter and the viewer's launches alike, so the Recent
/// list and other apps' stores stay one truth.
pub(crate) fn write_recent(path: &Path) {
    let Some(store) = recent_xbel_path() else {
        return;
    };
    let entries = Browser::read_recents();
    let entries = merge_recent(entries, path.to_path_buf(), now_secs(), 1000);
    if let Some(parent) = store.parent()
        && let Err(err) = fs::create_dir_all(parent)
    {
        log::error!("recent dir: {err}");
        return;
    }
    // recents are browsing history: atomic, fsynced, 0600
    if let Err(err) = kuma_platform::files::write_atomic(&store, xbel_text(&entries).as_bytes()) {
        log::error!("recent write: {err}");
    }
}

impl Browser {
    pub(super) fn open_recent(&mut self, cx: &mut Context<Self>) {
        self.load_source(Source::Recent, cx);
    }

    /// The recency list from the xbel store, newest first.
    pub(super) fn read_recents() -> Vec<RecentEntry> {
        match recent_xbel_path().and_then(|path| fs::read_to_string(path).ok()) {
            Some(text) => parse_xbel(&text),
            None => Vec::new(),
        }
    }

    /// Record an opened file in the xbel store, newest first, capped.
    pub(super) fn note_recent(&mut self, path: &Path) {
        write_recent(path);
        // viewing the Recent list should reflect the open right away
        if self.tab().source == Source::Recent {
            let show_hidden = self.show_hidden;
            self.tab_mut().reload(show_hidden);
        }
    }

    /// Drop one file from the recency list (the Recent row menu's
    /// "Forget").
    pub(super) fn forget_recent(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self
            .tab()
            .cursor
            .and_then(|ix| self.tab().entries.get(ix))
            .map(|entry| entry.path.clone())
        else {
            return;
        };
        let entries: Vec<_> = Self::read_recents()
            .into_iter()
            .filter(|entry| entry.path != path)
            .collect();
        if let Some(store) = recent_xbel_path()
            && let Err(err) =
                kuma_platform::files::write_atomic(&store, xbel_text(&entries).as_bytes())
        {
            log::error!("recent write: {err}");
        }
        let show_hidden = self.show_hidden;
        self.tab_mut().reload(show_hidden);
        self.status = "forgotten".into();
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_uri_escapes_spaces() {
        assert_eq!(
            path_uri(Path::new("/tmp/a b/c.txt")),
            "file:///tmp/a%20b/c.txt"
        );
        assert_eq!(path_uri(Path::new("/tmp/plain")), "file:///tmp/plain");
    }

    #[test]
    fn xbel_parses_gtk_style_documents() {
        let text = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"no\"?>\n\
<xbel version=\"1.0\"\n\
      xmlns:bookmark=\"http://www.freedesktop.org/standards/desktop-bookmarks\">\n\
  <bookmark href=\"file:///home/martin/notes.md\" visited=\"2026-10-05T09:30:00Z\">\n\
    <info>\n\
      <metadata owner=\"http://freedesktop.org\">\n\
        <bookmark:application name=\"kuma-files\" exec=\"&apos;kuma-files&apos; %u\" modified=\"2026-10-05T09:30:00Z\" count=\"1\"/>\n\
      </metadata>\n\
    </info>\n\
  </bookmark>\n\
  <bookmark href=\"file:///home/martin/My%20Reports/q1.odt\" timestamp=\"1700000100\">\n\
    <info>\n\
      <metadata owner=\"http://freedesktop.org\"/>\n\
    </info>\n\
  </bookmark>\n\
</xbel>\n";
        let entries = parse_xbel(text);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].path, PathBuf::from("/home/martin/notes.md"));
        // 2026-10-05T09:30:00Z as unix seconds
        assert_eq!(entries[0].modified, 1791192600);
        assert_eq!(
            entries[1].path,
            PathBuf::from("/home/martin/My Reports/q1.odt")
        );
        // unix timestamps still parse for older writers
        assert_eq!(entries[1].modified, 1700000100);
    }

    #[test]
    fn iso_timestamps_round_trip() {
        for secs in [0i64, 1700000100, 1791287000, 253402300799] {
            assert_eq!(iso_to_secs(&secs_to_iso(secs)), Some(secs));
        }
        assert_eq!(iso_to_secs("not a date"), None);
        // gnome-shell writes fractional seconds
        assert_eq!(
            iso_to_secs("2026-05-23T21:55:35.626342Z"),
            iso_to_secs("2026-05-23T21:55:35Z")
        );
    }

    #[test]
    fn recent_merge_bumps_to_front_and_caps() {
        let a = PathBuf::from("/tmp/a.txt");
        let b = PathBuf::from("/tmp/b.txt");
        let c = PathBuf::from("/tmp/c.txt");
        let entries = merge_recent(Vec::new(), a.clone(), 1, 3);
        let entries = merge_recent(entries, b.clone(), 2, 3);
        let entries = merge_recent(entries, a.clone(), 9, 3);
        // a moved to the front, not duplicated
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].path, a);
        assert_eq!(entries[0].modified, 9);
        let entries = merge_recent(entries, c.clone(), 10, 3);
        let entries = merge_recent(entries, b.clone(), 11, 3);
        assert_eq!(entries.len(), 3, "cap holds");
        assert_eq!(entries[0].path, b);
        assert_eq!(entries[1].path, c, "ties and order fall out of the sort");
        // serializing and re-parsing gives the same list back
        let round = parse_xbel(&xbel_text(&entries));
        assert_eq!(round, entries);
    }

    #[test]
    fn uri_decode_undoes_path_uri() {
        let path = PathBuf::from("/tmp/opencode/my files/report 2026é.md");
        assert_eq!(uri_decode(&path_uri(&path)), path);
    }
}
