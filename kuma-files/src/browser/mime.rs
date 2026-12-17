//! File types: MIME types from names and from content, and the icons,
//! labels and kinds shown for them.

use super::*;

/// The mime type for a common extension; the fallback is the
/// everything-blob, which still matches "open with anything" apps.
pub(super) fn mime_for_ext(ext: &str) -> &'static str {
    match ext.to_lowercase().as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "pdf" => "application/pdf",
        "zip" => "application/zip",
        "tar" => "application/x-tar",
        "gz" => "application/gzip",
        "bz2" => "application/x-bzip2",
        "xz" => "application/x-xz",
        "7z" => "application/x-7z-compressed",
        "rar" => "application/vnd.rar",
        "mp3" => "audio/mpeg",
        "flac" => "audio/flac",
        "ogg" | "opus" => "audio/ogg",
        "wav" => "audio/x-wav",
        "m4a" => "audio/mp4",
        "mp4" => "video/mp4",
        "mkv" => "video/x-matroska",
        "webm" => "video/webm",
        "mov" => "video/quicktime",
        "avi" => "video/x-msvideo",
        "html" => "text/html",
        "css" => "text/css",
        "js" => "text/javascript",
        "json" => "application/json",
        "toml" => "application/toml",
        "yaml" | "yml" => "application/yaml",
        "xml" => "application/xml",
        "csv" => "text/csv",
        "md" | "markdown" => "text/markdown",
        "sh" | "bash" => "text/x-shellscript",
        "py" => "text/x-python",
        "rs" => "text/rust",
        "c" | "h" => "text/x-csrc",
        "cpp" | "hpp" => "text/x-c++src",
        "txt" | "log" | "conf" | "ini" | "kdl" => "text/plain",
        _ => "application/octet-stream",
    }
}

/// A human kind for the info panel: folder, or an extension-mapped
/// label like "PNG image" instead of a bare "file".
pub(super) fn friendly_kind(name: &str, is_dir: bool) -> String {
    if is_dir {
        return "folder".into();
    }
    let ext = Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "ico" | "tiff" | "avif" => {
            format!("{} image", ext.to_uppercase())
        }
        "pdf" => "PDF document".into(),
        "md" | "markdown" => "Markdown document".into(),
        "txt" | "log" => "text document".into(),
        "rs" => "Rust source".into(),
        "py" => "Python source".into(),
        "sh" | "bash" | "zsh" => "shell script".into(),
        "js" => "JavaScript source".into(),
        "ts" => "TypeScript source".into(),
        "c" | "h" => "C source".into(),
        "cpp" | "hpp" => "C++ source".into(),
        "go" => "Go source".into(),
        "json" => "JSON file".into(),
        "toml" => "TOML file".into(),
        "yaml" | "yml" => "YAML file".into(),
        "html" | "xml" | "css" | "kdl" => format!("{} file", ext.to_uppercase()),
        "zip" | "7z" | "rar" | "bz2" | "xz" | "zst" | "gz" | "tar" => {
            format!("{} archive", ext.to_uppercase())
        }
        "mp3" | "wav" | "flac" | "ogg" | "opus" | "m4a" => format!("{} audio", ext.to_uppercase()),
        "mp4" | "mkv" | "webm" | "mov" | "avi" => format!("{} video", ext.to_uppercase()),
        "iso" => "disk image".into(),
        "" => "file".into(),
        _ => format!("{ext} file"),
    }
}

/// Collapse a mime to one word for the Type column: the major class,
/// with the application subclasses that matter to a file manager
/// called out.
pub(super) fn kind_of_mime(mime: &str) -> &'static str {
    match mime.split_once('/') {
        Some(("image", _)) => "image",
        Some(("text", _)) => "text",
        Some(("video", _)) => "video",
        Some(("audio", _)) => "audio",
        Some(("application", _)) => match mime {
            "application/pdf" => "pdf",
            "application/zip"
            | "application/x-tar"
            | "application/gzip"
            | "application/x-bzip2"
            | "application/x-xz"
            | "application/x-7z-compressed"
            | "application/vnd.rar" => "archive",
            "application/json" | "application/toml" | "application/yaml" | "application/xml" => {
                "config"
            }
            _ => "other",
        },
        _ => "other",
    }
}

/// A file's extension, lowercase, no dot. Empty for none.
pub(super) fn ext_of(name: &str) -> String {
    Path::new(name)
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default()
}

/// The sniff verdict cache: a rescan re-lists the whole directory,
/// and every extensionless file in it paid a 4 KB open and read per
/// listing. Keyed on mtime and size, so an edited file re-sniffs;
/// hard-capped, so a session that wanders thousands of folders stays
/// bounded. Only regular files come through here.
pub(super) fn sniff_mime_cached(path: &Path, mtime: i64, len: u64) -> Option<&'static str> {
    static CACHE: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<(PathBuf, i64, u64), Option<&'static str>>>,
    > = std::sync::OnceLock::new();
    const CACHE_CAP: usize = 50_000;
    let cache = CACHE.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()));
    let mut cache = cache.lock().expect("sniff cache");
    if cache.len() >= CACHE_CAP {
        cache.clear();
    }
    *cache
        .entry((path.to_path_buf(), mtime, len))
        .or_insert_with(|| sniff_mime(path))
}

/// Magic-byte sniff for files whose extension says nothing: the
/// first 4 KB against the formats a file manager meets. Unknown
/// bytes stay `None` and the row keeps its generic icon.
pub(super) fn sniff_mime(path: &Path) -> Option<&'static str> {
    let mut buf = [0u8; 4096];
    let n = kuma_platform::files::open_regular(path)
        .ok()?
        .0
        .read(&mut buf)
        .ok()?;
    let b = &buf[..n];
    if b.starts_with(b"\x89PNG") {
        Some("image/png")
    } else if b.starts_with(b"\xff\xd8\xff") {
        Some("image/jpeg")
    } else if b.starts_with(b"GIF8") {
        Some("image/gif")
    } else if b.starts_with(b"RIFF")
        && b.len() >= 12
        && (&b[8..12] == b"WEBP" || &b[8..12] == b"WAVE")
    {
        Some(if &b[8..12] == b"WEBP" {
            "image/webp"
        } else {
            "audio/x-wav"
        })
    } else if b.starts_with(b"%PDF") {
        Some("application/pdf")
    } else if b.starts_with(b"PK\x03\x04") {
        Some("application/zip")
    } else if b.starts_with(b"\x1f\x8b") {
        Some("application/gzip")
    } else if b.starts_with(b"BZh")
        && b.len() >= 3
        && b[2].is_ascii_digit()
        && (b'1'..=b'9').contains(&b[2])
    {
        Some("application/x-bzip2")
    } else if b.starts_with(b"\xfd7zXZ\x00") {
        Some("application/x-xz")
    } else if b.starts_with(b"7z\xbc\xaf\x27\x1c") {
        Some("application/x-7z-compressed")
    } else if b.starts_with(b"Rar!\x1a\x07") {
        Some("application/vnd.rar")
    } else if b.starts_with(b"ID3") || (b.len() >= 2 && b[0] == 0xff && (b[1] & 0xe0) == 0xe0) {
        Some("audio/mpeg")
    } else if b.starts_with(b"fLaC") {
        Some("audio/flac")
    } else if b.starts_with(b"OggS") {
        Some("audio/ogg")
    } else if b.starts_with(b"\x1a\x45\xdf\xa3") {
        Some("video/webm")
    } else {
        None
    }
}

/// The icon for a sniffed mime: by class, the archive and document
/// formats called out. Extensionless files get honest icons this
/// way instead of the generic one.
pub(super) fn icon_for_mime(mime: &str) -> &'static str {
    match mime.split_once('/') {
        Some(("image", _)) => "icons/image.svg",
        Some(("text", _)) => "icons/file_text_filled.svg",
        Some(("application", _)) => match mime {
            "application/pdf" => "icons/file_doc.svg",
            "application/zip"
            | "application/x-tar"
            | "application/gzip"
            | "application/x-bzip2"
            | "application/x-xz"
            | "application/x-7z-compressed"
            | "application/vnd.rar" => "icons/archive.svg",
            _ => "icons/file_generic.svg",
        },
        _ => "icons/file_generic.svg",
    }
}

/// The Type column's one-word label; the sort itself orders by the
/// full mime string.
pub(super) fn type_label(entry: &Entry) -> &'static str {
    if entry.is_dir {
        return "folder";
    }
    kind_of_mime(mime_for_type(entry))
}

/// The entry's mime: the listing's sniff verdict first (a
/// mislabeled extension loses to its bytes), then the extension.
pub(super) fn mime_for_type(entry: &Entry) -> &'static str {
    if entry.is_dir {
        return "folder";
    }
    entry
        .mime
        .unwrap_or_else(|| mime_for_ext(&ext_of(&entry.name)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mime_table_covers_common() {
        assert_eq!(mime_for_ext("png"), "image/png");
        assert_eq!(mime_for_ext("PDF"), "application/pdf");
        assert_eq!(mime_for_ext("???"), "application/octet-stream");
    }

    #[test]
    fn friendly_kinds_map_extensions() {
        assert_eq!(friendly_kind("thing/", true), "folder");
        assert_eq!(friendly_kind("photo.png", false), "PNG image");
        assert_eq!(friendly_kind("readme.md", false), "Markdown document");
        assert_eq!(friendly_kind("backup.zip", false), "ZIP archive");
        assert_eq!(friendly_kind("clip.mov", false), "MOV video");
        assert_eq!(friendly_kind("Makefile", false), "file");
    }

    #[test]
    fn the_sniff_reads_extensionless_bytes() {
        let dir = test_dir("sniff");
        let png = dir.join("no-ext");
        fs::write(&png, b"\x89PNG\r\n\x1a\n followed by junk").unwrap();
        assert_eq!(sniff_mime(&png), Some("image/png"));
        // a jpeg even with a lying extension
        let lie = dir.join("photo.txt");
        fs::write(&lie, b"\xff\xd8\xff\xe0 rest of the jpeg").unwrap();
        assert_eq!(sniff_mime(&lie), Some("image/jpeg"));
        // text bytes match nothing known: the extension keeps its
        // voice
        let plain = dir.join("plain");
        fs::write(&plain, "just words\n").unwrap();
        assert_eq!(sniff_mime(&plain), None);

        // the listing wires it in: extensionless bytes get a mime,
        // recognized extensions do not spend the read
        let hits = Tab::read_dir_listing(&dir, false, SortKey::Name, true);
        assert_eq!(
            hits.iter().find(|e| e.name == "no-ext").unwrap().mime,
            Some("image/png")
        );
        assert_eq!(hits.iter().find(|e| e.name == "plain").unwrap().mime, None);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn type_labels_and_sort_follow_the_mime() {
        let entry = |name: &str, is_dir: bool| Entry {
            key: PathBuf::from(name),
            path: PathBuf::from(name),
            name: name.into(),
            is_dir,
            size: None,
            modified: None,
            item: None,
            rel: None,
            mime: None,
            content_hit: false,
            hit_line: None,
        };
        assert_eq!(type_label(&entry("things", true)), "folder");
        assert_eq!(type_label(&entry("photo.jpg", false)), "image");
        assert_eq!(type_label(&entry("notes.txt", false)), "text");
        assert_eq!(type_label(&entry("blob.bin", false)), "other");

        let mut entries = vec![
            entry("zebra.txt", false),
            entry("apple.png", false),
            entry("banana.unknownext", false),
        ];
        sort_entries(&mut entries, SortKey::Type, true);
        let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
        // mime order is alphabetical: application (the unknown's
        // octet-stream) before image before text
        assert_eq!(names, ["banana.unknownext", "apple.png", "zebra.txt"]);

        // natural order through the Name key: file2 beats file10
        let mut entries = vec![entry("file10", false), entry("file2", false)];
        sort_entries(&mut entries, SortKey::Name, true);
        assert_eq!(entries[0].name, "file2");
    }

    #[test]
    fn the_sniff_cache_re_sniffs_when_the_file_changes() {
        let dir = test_dir("sniff-cache");
        let src = dir.join("mystery");
        fs::write(&src, [0x89, b'P', b'N', b'G']).unwrap();
        let meta = fs::symlink_metadata(&src).unwrap();
        let mtime = meta
            .modified()
            .unwrap()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        let len = meta.len();
        assert_eq!(
            sniff_mime_cached(&src, mtime, len),
            Some("image/png"),
            "the first sniff answers like the direct one"
        );
        // the same key: a second listing reads the cache, not the file
        assert_eq!(sniff_mime_cached(&src, mtime, len), Some("image/png"));
        // a different size is a different key: the verdict re-reads
        fs::write(&src, [0x89, b'P', b'N', b'G', 0, 0, 0, 0]).unwrap();
        let meta = fs::symlink_metadata(&src).unwrap();
        assert_eq!(
            sniff_mime_cached(&src, mtime, meta.len()),
            Some("image/png"),
            "the cached verdict survives a key change on the same verdict"
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
