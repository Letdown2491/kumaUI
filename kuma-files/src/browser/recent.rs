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

/// Parse the bookmark entries out of an xbel document. Attribute
/// values are XML-unescaped by the parser (GTK writes `&amp;` and
/// `&apos;` in names). Timestamps come from the spec's `visited` ISO
/// attribute, falling back to a unix `timestamp` some writers use. A
/// document that won't parse has no entries.
pub(super) fn parse_xbel(text: &str) -> Vec<RecentEntry> {
    let Ok(doc) = roxmltree::Document::parse(text) else {
        return Vec::new();
    };
    let mut out: Vec<RecentEntry> = Vec::new();
    for bookmark in bookmarks(&doc) {
        let Some(path) = bookmark_path(&bookmark) else {
            continue;
        };
        let modified = bookmark
            .attribute("visited")
            .and_then(iso_to_secs)
            .or_else(|| {
                bookmark
                    .attribute("timestamp")
                    .and_then(|ts| ts.parse::<i64>().ok())
            })
            .unwrap_or(0);
        // a file may appear more than once (appended by different
        // apps); keep the newest visit
        match out.iter_mut().find(|entry| entry.path == path) {
            Some(existing) => existing.modified = existing.modified.max(modified),
            None => out.push(RecentEntry { path, modified }),
        }
    }
    out.sort_by(|a, b| {
        b.modified
            .cmp(&a.modified)
            .then_with(|| a.path.cmp(&b.path))
    });
    out
}

/// The document's `<bookmark>` elements.
fn bookmarks<'a, 'input>(
    doc: &'a roxmltree::Document<'input>,
) -> impl Iterator<Item = roxmltree::Node<'a, 'input>> {
    doc.root_element()
        .children()
        .filter(|node| node.is_element() && node.tag_name().name() == "bookmark")
}

/// The local file a bookmark names, if it names one.
fn bookmark_path(bookmark: &roxmltree::Node) -> Option<PathBuf> {
    bookmark
        .attribute("href")?
        .strip_prefix("file://")
        .map(uri_decode)
}

/// The store's new text after one open of `path`: that file's bookmark
/// gets the visit time and Koguma's application entry, or a new
/// bookmark is added. Everything else (other apps' entries, MIME types,
/// groups, private flags) stays as it was, byte for byte. None when
/// the text isn't an xbel document: then it isn't Koguma's to rewrite.
pub(super) fn noted(text: &str, path: &Path, now: i64) -> Option<String> {
    let doc = roxmltree::Document::parse(text).ok()?;
    let iso = secs_to_iso(now);
    let mut edits: Vec<(std::ops::Range<usize>, String)> = Vec::new();
    match bookmarks(&doc).find(|b| bookmark_path(b).as_deref() == Some(path)) {
        Some(bookmark) => {
            for name in ["visited", "modified"] {
                if let Some(attr) = bookmark.attributes().find(|a| a.name() == name) {
                    edits.push((attr.range_value(), iso.clone()));
                }
            }
            if !bookmark.attributes().any(|a| a.name() == "visited")
                && let Some(href) = bookmark.attributes().find(|a| a.name() == "href")
            {
                let at = href.range().end;
                edits.push((at..at, format!(" visited=\"{iso}\"")));
            }
            let mine = bookmark.descendants().find(|n| {
                n.tag_name().name() == "application" && n.attribute("name") == Some("kuma-files")
            });
            match mine {
                Some(app) => {
                    if let Some(attr) = app.attributes().find(|a| a.name() == "modified") {
                        edits.push((attr.range_value(), iso.clone()));
                    }
                    if let Some(attr) = app.attributes().find(|a| a.name() == "count") {
                        let count = attr.value().parse::<u64>().unwrap_or(0).saturating_add(1);
                        edits.push((attr.range_value(), count.to_string()));
                    }
                }
                None => {
                    let apps = bookmark
                        .descendants()
                        .find(|n| n.is_element() && n.tag_name().name() == "applications");
                    if let Some(apps) = apps {
                        let range = apps.range();
                        if let Some(close) = text[range.clone()].rfind("</") {
                            let at = range.start + close;
                            edits.push((at..at, format!("  {}\n          ", application(&iso))));
                        }
                    }
                }
            }
        }
        None => {
            let root = doc.root_element().range();
            let close = text[root.clone()].rfind("</")?;
            let at = root.start + close;
            edits.push((at..at, bookmark_text(path, &iso)));
        }
    }
    edits.sort_by_key(|(range, _)| std::cmp::Reverse(range.start));
    let mut out = text.to_string();
    for (range, with) in edits {
        out.replace_range(range, &with);
    }
    Some(out)
}

/// The store's new text without `path`'s bookmark (the Recent row
/// menu's Forget). Everything else stays as it was.
pub(super) fn forgotten(text: &str, path: &Path) -> Option<String> {
    let doc = roxmltree::Document::parse(text).ok()?;
    let mut ranges: Vec<std::ops::Range<usize>> = bookmarks(&doc)
        .filter(|b| bookmark_path(b).as_deref() == Some(path))
        .map(|b| {
            // the bookmark's whole lines, when nothing else shares them
            let mut range = b.range();
            let line_start = text[..range.start].rfind('\n').map_or(0, |i| i + 1);
            if text[line_start..range.start].trim().is_empty() {
                range.start = line_start;
                if text[range.end..].starts_with('\n') {
                    range.end += 1;
                }
            }
            range
        })
        .collect();
    ranges.sort_by_key(|range| std::cmp::Reverse(range.start));
    let mut out = text.to_string();
    for range in ranges {
        out.replace_range(range, "");
    }
    Some(out)
}

/// Koguma's `<bookmark:application>` element.
fn application(iso: &str) -> String {
    format!(
        "<bookmark:application name=\"kuma-files\" exec=\"&apos;kuma-files&apos; %u\" modified=\"{iso}\" count=\"1\"/>"
    )
}

/// One new bookmark, in the shape GTK writes.
fn bookmark_text(path: &Path, iso: &str) -> String {
    format!(
        "  <bookmark href=\"{}\" added=\"{iso}\" modified=\"{iso}\" visited=\"{iso}\">\n    <info>\n      <metadata owner=\"http://freedesktop.org\">\n        <bookmark:applications>\n          {}\n        </bookmark:applications>\n      </metadata>\n    </info>\n  </bookmark>\n",
        xml_escape(&path_uri(path)),
        application(iso),
    )
}

/// An empty store, for the first open.
const EMPTY_XBEL: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<xbel version=\"1.0\"\n      xmlns:bookmark=\"http://www.freedesktop.org/standards/desktop-bookmarks\"\n      xmlns:mime=\"http://www.freedesktop.org/standards/shared-mime-info\">\n</xbel>\n";

/// The freedesktop recency write: every open road notes here, the
/// manager's Enter and the viewer's launches alike, so the Recent
/// list and other apps' stores stay one truth.
pub(crate) fn write_recent(path: &Path) {
    let Some(store) = recent_xbel_path() else {
        return;
    };
    let text = match fs::read_to_string(&store) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => EMPTY_XBEL.to_string(),
        Err(err) => {
            log::warn!("recent read: {err}");
            return;
        }
    };
    let Some(updated) = noted(&text, path, now_secs()) else {
        // another app's store Koguma can't read is not Koguma's to replace
        log::warn!(
            "recent: {} isn't an xbel document; left alone",
            store.display()
        );
        return;
    };
    if let Some(parent) = store.parent()
        && let Err(err) = fs::create_dir_all(parent)
    {
        log::error!("recent dir: {err}");
        return;
    }
    // recents are browsing history: atomic, fsynced, 0600
    if let Err(err) = kuma_platform::files::write_atomic(&store, updated.as_bytes()) {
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
        if let Some(store) = recent_xbel_path()
            && let Ok(text) = fs::read_to_string(&store)
            && let Some(updated) = forgotten(&text, &path)
            && let Err(err) = kuma_platform::files::write_atomic(&store, updated.as_bytes())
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
  <bookmark href=\"file:///home/user/notes.md\" visited=\"2026-10-05T09:30:00Z\">\n\
    <info>\n\
      <metadata owner=\"http://freedesktop.org\">\n\
        <bookmark:application name=\"kuma-files\" exec=\"&apos;kuma-files&apos; %u\" modified=\"2026-10-05T09:30:00Z\" count=\"1\"/>\n\
      </metadata>\n\
    </info>\n\
  </bookmark>\n\
  <bookmark href=\"file:///home/user/My%20Reports/q1.odt\" timestamp=\"1700000100\">\n\
    <info>\n\
      <metadata owner=\"http://freedesktop.org\"/>\n\
    </info>\n\
  </bookmark>\n\
</xbel>\n";
        let entries = parse_xbel(text);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].path, PathBuf::from("/home/user/notes.md"));
        // 2026-10-05T09:30:00Z as unix seconds
        assert_eq!(entries[0].modified, 1791192600);
        assert_eq!(
            entries[1].path,
            PathBuf::from("/home/user/My Reports/q1.odt")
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

    /// A store as GTK leaves it: another app's entry with its MIME
    /// type, group and private flag, a name with an escaped `&`, and a
    /// bookmark that isn't a local file.
    const GTK_STORE: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>
<xbel version=\"1.0\"
      xmlns:bookmark=\"http://www.freedesktop.org/standards/desktop-bookmarks\"
      xmlns:mime=\"http://www.freedesktop.org/standards/shared-mime-info\">
  <bookmark href=\"file:///home/user/a%20&amp;%20b.txt\" added=\"2026-01-01T10:00:00Z\" modified=\"2026-01-01T10:00:00Z\" visited=\"2026-01-01T10:00:00Z\">
    <info>
      <metadata owner=\"http://freedesktop.org\">
        <mime:mime-type type=\"text/plain\"/>
        <bookmark:groups>
          <bookmark:group>gedit</bookmark:group>
        </bookmark:groups>
        <bookmark:applications>
          <bookmark:application name=\"gedit\" exec=\"&apos;gedit %u&apos;\" modified=\"2026-01-01T10:00:00Z\" count=\"3\"/>
        </bookmark:applications>
        <bookmark:private/>
      </metadata>
    </info>
  </bookmark>
  <bookmark href=\"sftp://nas/share/report.pdf\" added=\"2026-01-02T10:00:00Z\" modified=\"2026-01-02T10:00:00Z\" visited=\"2026-01-02T10:00:00Z\">
    <info>
      <metadata owner=\"http://freedesktop.org\">
        <mime:mime-type type=\"application/pdf\"/>
      </metadata>
    </info>
  </bookmark>
</xbel>
";

    #[test]
    fn names_with_escaped_characters_read_right() {
        let entries = parse_xbel(GTK_STORE);
        assert_eq!(entries.len(), 1, "only local files are listed");
        assert_eq!(entries[0].path, PathBuf::from("/home/user/a & b.txt"));
    }

    #[test]
    fn opening_a_known_file_changes_only_its_times_and_koguma_s_entry() {
        let path = Path::new("/home/user/a & b.txt");
        let now = iso_to_secs("2026-12-16T12:00:00Z").unwrap();
        let once = noted(GTK_STORE, path, now).unwrap();
        // other apps' data stays as it was
        for kept in [
            "<mime:mime-type type=\"text/plain\"/>",
            "<bookmark:group>gedit</bookmark:group>",
            "name=\"gedit\" exec=\"&apos;gedit %u&apos;\" modified=\"2026-01-01T10:00:00Z\" count=\"3\"",
            "<bookmark:private/>",
            "added=\"2026-01-01T10:00:00Z\"",
            "href=\"file:///home/user/a%20&amp;%20b.txt\"",
            "sftp://nas/share/report.pdf",
        ] {
            assert!(once.contains(kept), "lost: {kept}");
        }
        assert!(once.contains("visited=\"2026-12-16T12:00:00Z\""));
        assert!(once.contains("name=\"kuma-files\""));
        assert_eq!(parse_xbel(&once)[0].modified, now);
        // a second open counts, and adds nothing new
        let twice = noted(&once, path, now + 60).unwrap();
        assert!(twice.contains("count=\"2\""));
        assert_eq!(twice.matches("name=\"kuma-files\"").count(), 1);
        assert_eq!(twice.len(), once.len());
    }

    #[test]
    fn opening_a_new_file_adds_one_bookmark_and_keeps_the_rest() {
        let path = Path::new("/home/user/new.md");
        let out = noted(GTK_STORE, path, 1_800_000_000).unwrap();
        let end = GTK_STORE.rfind("</xbel>").unwrap();
        assert!(
            out.starts_with(&GTK_STORE[..end]),
            "the old entries changed"
        );
        assert_eq!(out.matches("<bookmark ").count(), 3);
        assert_eq!(parse_xbel(&out)[0].path, path);
        // a first open makes the store
        let first = noted(EMPTY_XBEL, path, 1_800_000_000).unwrap();
        assert_eq!(parse_xbel(&first).len(), 1);
    }

    #[test]
    fn a_store_that_isn_t_xbel_is_left_alone() {
        assert_eq!(noted("not xml <", Path::new("/tmp/x"), 0), None);
        assert_eq!(forgotten("not xml <", Path::new("/tmp/x")), None);
    }

    #[test]
    fn forgetting_removes_only_that_bookmark() {
        let path = Path::new("/home/user/a & b.txt");
        let out = forgotten(GTK_STORE, path).unwrap();
        assert!(parse_xbel(&out).is_empty());
        assert!(out.contains("sftp://nas/share/report.pdf"));
        assert!(!out.contains("gedit"));
        assert!(roxmltree::Document::parse(&out).is_ok());
        assert!(
            out.contains("\n  <bookmark href=\"sftp"),
            "the lines around it moved"
        );
    }

    #[test]
    fn uri_decode_undoes_path_uri() {
        let path = PathBuf::from("/tmp/opencode/my files/report 2026é.md");
        assert_eq!(uri_decode(&path_uri(&path)), path);
    }
}
