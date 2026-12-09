//! Watching the open folder: inotify through notify for local folders,
//! and rescans when a folder changes on its own.

use super::*;

impl Browser {
    /// A background tab deferred its hidden-toggle reload until now:
    /// its listing only matters once its tab renders.
    pub(super) fn refresh_if_stale(&mut self) {
        if self.tab().stale_hidden {
            let show_hidden = self.show_hidden;
            self.tab_mut().stale_hidden = false;
            self.tab_mut().reload(show_hidden);
        }
    }

    /// Watch the active tab's directory so external changes (other apps,
    /// other windows, mounts) show up without touching anything. One
    /// watcher for the app's lifetime; paths are swapped on navigation.
    /// The raw notify channel is pumped by a plain thread that forwards
    /// coalesced batches over an async channel into the UI.
    pub(super) fn start_dir_watch(&mut self, cx: &mut Context<Self>) {
        let (tx, rx) = std::sync::mpsc::channel();
        match notify::recommended_watcher(tx) {
            Ok(watcher) => self.watcher = Some(watcher),
            Err(err) => {
                log::error!("notify watcher: {err}");
                return;
            }
        }

        // bounded: a stalled UI thread applies backpressure at the
        // pump instead of growing a queue without bound. notify's own
        // channel holds the line meanwhile; a forever-stalled UI is a
        // dead app either way, the difference is only who holds the
        // memory.
        let (mut batch_tx, mut batch_rx) = futures::channel::mpsc::channel(256);
        std::thread::Builder::new()
            .name("kuma-files-watch".into())
            .spawn(move || {
                use futures::SinkExt as _;
                // the channel carries Result<Event, Error>; notify
                // errors are per-event noise, skip them
                loop {
                    let first = match rx.recv() {
                        Ok(Ok(event)) => event,
                        Ok(Err(_)) => continue,
                        Err(_) => return,
                    };
                    let mut batch = vec![first];
                    // events arrive in bursts (create + metadata +
                    // writes); wait out the burst, then deliver once
                    loop {
                        match rx.recv_timeout(Duration::from_millis(50)) {
                            Ok(Ok(event)) => batch.push(event),
                            Ok(Err(_)) => continue,
                            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => break,
                            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return,
                        }
                    }
                    if futures::executor::block_on(batch_tx.send(batch)).is_err() {
                        return;
                    }
                }
            })
            .expect("spawn watch pump");

        cx.spawn(async move |this, cx| {
            use futures::StreamExt;
            while let Some(batch) = batch_rx.next().await {
                let update = this.update(cx, |this, cx| {
                    let current = this.tab().current_dir().map(Path::to_path_buf);
                    // notify's mask includes OPEN: every readdir of a
                    // child (ours and the search walker's own) fires
                    // an Access event that would feed the watcher
                    // itself. Only content changes matter.
                    let meaningful = |event: &&notify::Event| {
                        !matches!(event.kind, notify::EventKind::Access(_))
                    };
                    let relevant = batch
                        .iter()
                        .filter(meaningful)
                        .flat_map(|event| event.paths.iter())
                        .any(|p| {
                            matches!(&p.parent(), Some(parent) if Some(*parent) == current.as_deref())
                        });
                    if relevant {
                        let Some(dir) = current else {
                            return;
                        };
                        this.spawn_rescan(dir, cx);
                    }
                });
                if update.is_err() {
                    return;
                }
            }
        })
        .detach();
    }

    /// Rescan the active tab's directory off the UI thread. The
    /// read_dir + stat walk runs in the background; the land is an
    /// Arc swap guarded by the scan's sequence number and the tab's
    /// directory, so a stale scan (a navigation or a newer scan won)
    /// drops whole. The watcher's external events and the gvfs mtime
    /// poll both land here.
    pub(super) fn spawn_rescan(&mut self, dir: PathBuf, cx: &mut Context<Self>) {
        // one scan per directory at a time: an event while the read
        // runs is folded into it if it landed before the read, and
        // re-arms the scan at the land otherwise (rescan_owed)
        if self.rescan_inflight.as_ref() == Some(&dir) {
            self.rescan_owed = true;
            return;
        }
        self.rescan_inflight = Some(dir.clone());
        let (show_hidden, sort_key, sort_asc) =
            (self.show_hidden, self.tab().sort_key, self.tab().sort_asc);
        let filtering = !self.filter.is_empty();
        self.rescan_seq = self.rescan_seq.wrapping_add(1);
        let seq = self.rescan_seq;
        let guard_dir = dir.clone();
        cx.spawn(async move |this, cx| {
            let listing = cx
                .background_spawn(async move {
                    Tab::read_dir_listing(&dir, show_hidden, sort_key, sort_asc)
                })
                .await;
            let mut landed = None;
            let _ = this.update(cx, |this, cx| {
                landed = this.rescan_inflight.take();
                if this.rescan_seq != seq || this.tab().current_dir() != Some(guard_dir.as_path()) {
                    return;
                }
                // the user may have re-sorted mid-scan
                let (key, asc) = (this.tab().sort_key, this.tab().sort_asc);
                let mut listing = listing;
                if (key, asc) != (sort_key, sort_asc) {
                    sort_entries(&mut listing, key, asc);
                }
                this.tab_mut().land_listing(listing);
                // the flat listing was rebuilt; deep rows
                // died with it, so re-run a live search
                if filtering {
                    this.filter_changed(cx);
                }
                log::info!("dir changed externally, rescanned off the ui thread");
                cx.notify();
            });
            // an event raced the read: go again, the listing above is
            // the fresher base either way (the seq guard still drops
            // it if a navigation won the race)
            let rearm = this.update(cx, |this, cx| {
                if this.rescan_owed {
                    this.rescan_owed = false;
                    if let Some(dir) = landed {
                        this.spawn_rescan(dir, cx);
                    }
                }
            });
            let _ = rearm;
        })
        .detach();
    }

    /// Point the watcher at the active tab's directory. Called from
    /// render, so it stays correct through any navigation path.
    pub(super) fn arm_watcher(&mut self) {
        let Some(dir) = self.tab().current_dir().map(Path::to_path_buf) else {
            // a snapshot view (or trash, or recents) has no watchable
            // folder: drop the old watch so background churn in the
            // last live folder cannot even queue a rescan the guards
            // would have to throw away
            if let Some(old) = self.watched.take()
                && let Some(watcher) = self.watcher.as_mut()
                && let Err(err) = watcher.unwatch(&old)
            {
                log::error!("unwatch {}: {err}", old.display());
            }
            return;
        };
        if self.watched.as_ref() == Some(&dir) {
            return;
        }
        if let Some(old) = self.watched.take()
            && let Some(watcher) = self.watcher.as_mut()
            && let Err(err) = watcher.unwatch(&old)
        {
            log::error!("unwatch {}: {err}", old.display());
        }
        let Some(watcher) = self.watcher.as_mut() else {
            return;
        };
        match watcher.watch(&dir, notify::RecursiveMode::NonRecursive) {
            Ok(()) => {
                self.watched = Some(dir.clone());
                log::info!("watching {}", dir.display());
            }
            Err(err) => log::error!("watch {}: {err}", dir.display()),
        }
    }
}
