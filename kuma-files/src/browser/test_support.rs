//! Test helpers shared by the browser's test modules: a scratch folder
//! with known files, an empty scratch folder, a snapshot store, a key
//! press builder, and a browser window opener.

use super::*;
use gpui::Keystroke;

pub(crate) struct Lab {
    pub(crate) dir: PathBuf,
    pub(crate) src: PathBuf,
}

impl Lab {
    /// dir holds the browser's listing (a.txt, b.txt, c.txt, sub),
    /// src holds the clipboard payloads of the same names. The
    /// name keeps parallel tests out of each other's dirs.
    pub(crate) fn new(name: &str) -> Self {
        let base =
            std::env::temp_dir().join(format!("koguma-ux-{name}-{}", std::process::id()));
        let dir = base.join("dir");
        let src = base.join("src");
        fs::create_dir_all(&dir).unwrap();
        fs::create_dir_all(&src).unwrap();
        fs::write(dir.join("a.txt"), "old-a").unwrap();
        fs::write(dir.join("b.txt"), "old-b").unwrap();
        fs::write(dir.join("c.txt"), "old-c").unwrap();
        fs::create_dir_all(dir.join("sub")).unwrap();
        fs::write(src.join("a.txt"), "new-a").unwrap();
        fs::write(src.join("b.txt"), "new-b").unwrap();
        fs::write(src.join("c.txt"), "new-c").unwrap();
        Self { dir, src }
    }
}

impl Drop for Lab {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(self.dir.parent().unwrap());
    }
}

pub(crate) fn key(k: &str) -> KeyDownEvent {
    KeyDownEvent {
        keystroke: Keystroke::parse_with_os(k, gpui::OperatingSystem::Linux).unwrap(),
        is_held: false,
        prefer_character_input: false,
    }
}

pub(crate) fn open_browser(
    app: &mut gpui::TestApp,
    dir: &Path,
) -> gpui::TestAppWindow<Browser> {
    let window =
        app.open_window(|window, cx| Browser::new(Some(dir.to_path_buf()), window, cx));
    app.run_until_parked();
    window
}

/// The file's current stamp, for tests that call request_thumb
/// directly with paths rather than listing entries.
pub(crate) fn stamp_of(path: &Path) -> u64 {
    mtime_secs(&fs::symlink_metadata(path).unwrap())
}

/// A synthesized snapshot store over one live folder: the target
/// root plays /var/home, the store holds one engine-shaped id, and
/// the snapshot's copy of Documents carries one file. Standalone
/// dirs (not Lab, which seeds its own entries).
pub(crate) struct SnapLab {
    pub(crate) base: PathBuf,
    pub(crate) live: PathBuf,
}

impl SnapLab {
    pub(crate) const ID: &str = "2026-08-08T134347";

    pub(crate) fn new(name: &str) -> Self {
        let base =
            std::env::temp_dir().join(format!("koguma-snap-ux-{name}-{}", std::process::id()));
        let live = base.join("home/martin/Documents");
        let store_doc = base
            .join(".snapshots")
            .join(Self::ID)
            .join("home/martin/Documents");
        fs::create_dir_all(&live).unwrap();
        fs::create_dir_all(&store_doc).unwrap();
        fs::write(store_doc.join("notes.txt"), "snapshot version").unwrap();
        Self { base, live }
    }

    pub(crate) fn snapshots(&self) -> crate::snapshots::KumaSnapshots {
        crate::snapshots::KumaSnapshots {
            target: self.base.clone(),
        }
    }
}

impl Drop for SnapLab {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.base);
    }
}

/// An empty scratch folder of its own, named for the test.
pub(crate) fn test_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("koguma-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}
