//! Says when an app is installed, changed or removed, so the dock can
//! read the desktop files again without polling for them.

use std::collections::HashSet;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::mpsc::RecvTimeoutError;
use std::time::{Duration, Instant};

use gpui::{App, AppContext as _, Entity, Global};
use notify::{EventKind, RecursiveMode, Watcher, event::ModifyKind};

/// An install is many file changes: wait until they stop.
const QUIET: Duration = Duration::from_millis(500);
/// A directory that never goes quiet must not hold the news back.
const LONGEST_WAIT: Duration = Duration::from_secs(5);

/// Notified on every change. It holds nothing: observers scan again.
pub struct AppChanges;

struct AppChangesGlobal(Entity<AppChanges>);
impl Global for AppChangesGlobal {}

/// The one watch, started by the first caller and kept for the session
/// (a thread asleep on a channel).
pub fn changes(cx: &mut App) -> Entity<AppChanges> {
    if let Some(global) = cx.try_global::<AppChangesGlobal>() {
        return global.0.clone();
    }
    let entity = cx.new(|_| AppChanges);
    cx.set_global(AppChangesGlobal(entity.clone()));
    let (changed, changes) = smol::channel::bounded(1);
    watch(kuma_platform::desktop::application_dirs(), changed);
    let weak = entity.downgrade();
    cx.spawn(async move |cx| {
        while changes.recv().await.is_ok() {
            if weak.update(cx, |_, cx| cx.notify()).is_err() {
                break;
            }
        }
    })
    .detach();
    entity
}

/// Watching starts before this returns, so a scan begun afterwards
/// cannot miss an install. One waiting message is enough: it means
/// "scan again", however many changes are behind it.
fn watch(dirs: Vec<PathBuf>, changed: smol::channel::Sender<()>) {
    let (tx, rx) = std::sync::mpsc::channel();
    let mut watcher = match notify::recommended_watcher(tx) {
        Ok(watcher) => watcher,
        Err(err) => {
            log::error!("watching for new apps failed: {err}");
            return;
        }
    };
    let mut watched = HashSet::new();
    arm(&mut watcher, &dirs, &mut watched);
    let spawned = std::thread::Builder::new()
        .name("kuma-apps-watch".to_string())
        .spawn(move || {
            while let Ok(first) = rx.recv() {
                let mut events = vec![first];
                let started = Instant::now();
                while started.elapsed() < LONGEST_WAIT {
                    match rx.recv_timeout(QUIET) {
                        Ok(event) => events.push(event),
                        Err(RecvTimeoutError::Timeout) => break,
                        Err(RecvTimeoutError::Disconnected) => return,
                    }
                }
                let mut scan = false;
                for event in events.iter().flatten() {
                    scan |= is_app_change(event);
                    // a watched directory that went away takes its watch
                    // with it, even if another has its name by now
                    if is_removal(event) {
                        for path in &event.paths {
                            if watched.remove(path) {
                                let _ = watcher.unwatch(path);
                            }
                        }
                    }
                }
                scan |= arm(&mut watcher, &dirs, &mut watched);
                if scan && matches!(changed.try_send(()), Err(err) if err.is_closed()) {
                    return;
                }
            }
        });
    if let Err(err) = spawned {
        log::error!("watching for new apps failed: {err}");
    }
}

/// What to watch: each directory, or the nearest one above it while it
/// does not exist (on a first boot, Flatpak's may not yet).
fn targets(dirs: &[PathBuf]) -> HashSet<PathBuf> {
    dirs.iter()
        .filter_map(|dir| dir.ancestors().find(|path| path.is_dir()))
        .map(Path::to_path_buf)
        .collect()
}

/// Watch the targets as they are now. True when they changed. A
/// directory can appear between the look and the watch, so it looks
/// again until nothing moves; the limit is for one that cannot be
/// watched.
fn arm(watcher: &mut impl Watcher, dirs: &[PathBuf], watched: &mut HashSet<PathBuf>) -> bool {
    let mut changed = false;
    for _ in 0..16 {
        let wanted = targets(dirs);
        let mut moved = false;
        for path in wanted.difference(&watched.clone()) {
            match watcher.watch(path, RecursiveMode::NonRecursive) {
                Ok(()) => {
                    watched.insert(path.clone());
                    moved = true;
                }
                Err(err) => log::debug!("watching {path:?} failed: {err}"),
            }
        }
        for path in watched.difference(&wanted).cloned().collect::<Vec<_>>() {
            let _ = watcher.unwatch(&path);
            watched.remove(&path);
            moved = true;
        }
        if !moved {
            break;
        }
        changed = true;
    }
    changed
}

/// Access events are dropped: the scan's own reads cause them, and
/// would start the next scan forever.
fn is_app_change(event: &notify::Event) -> bool {
    event.need_rescan()
        || (!matches!(event.kind, EventKind::Access(_))
            && event
                .paths
                .iter()
                .any(|path| path.extension() == Some(OsStr::new("desktop"))))
}

fn is_removal(event: &notify::Event) -> bool {
    matches!(
        event.kind,
        EventKind::Remove(_) | EventKind::Modify(ModifyKind::Name(_))
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("kuma-apps-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn heard(changes: &smol::channel::Receiver<()>) -> bool {
        let deadline = Instant::now() + Duration::from_secs(8);
        while Instant::now() < deadline {
            if changes.try_recv().is_ok() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        false
    }

    #[test]
    fn a_missing_directory_is_watched_from_above() {
        let root = scratch("targets");
        let deep = root.join("flatpak/exports/applications");
        assert_eq!(
            targets(std::slice::from_ref(&deep)),
            HashSet::from([root.clone()])
        );
        std::fs::create_dir_all(&deep).unwrap();
        assert_eq!(
            targets(std::slice::from_ref(&deep)),
            HashSet::from([deep.clone()])
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn apps_are_noticed_in_a_directory_made_later_and_made_again() {
        let root = scratch("later");
        let deep = root.join("flatpak/exports/applications");
        let (changed, changes) = smol::channel::bounded(1);
        watch(vec![deep.clone()], changed);

        std::fs::create_dir_all(&deep).unwrap();
        assert!(heard(&changes), "the directory appeared");
        std::fs::write(deep.join("a.desktop"), "x").unwrap();
        assert!(heard(&changes), "an app appeared");

        // the whole tree is replaced
        std::fs::remove_dir_all(root.join("flatpak")).unwrap();
        assert!(heard(&changes), "the directory went away");
        std::fs::create_dir_all(&deep).unwrap();
        assert!(heard(&changes), "the directory came back");
        std::fs::write(deep.join("b.desktop"), "x").unwrap();
        assert!(heard(&changes), "an app appeared in the new one");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn reading_and_other_files_are_not_changes() {
        use notify::event::{AccessKind, CreateKind};
        let event = |kind, path: &str| notify::Event::new(kind).add_path(path.into());
        let made = EventKind::Create(CreateKind::File);
        assert!(is_app_change(&event(made, "/x/a.desktop")));
        assert!(!is_app_change(&event(made, "/x/mimeinfo.cache")));
        let read = EventKind::Access(AccessKind::Any);
        assert!(!is_app_change(&event(read, "/x/a.desktop")));
    }
}
