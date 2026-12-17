//! Filtering and search: the type-to-filter over the listing, the
//! bounded walk into subfolders, and the content search that streams
//! its hits.

use super::*;

/// How far below the tab's directory the search walks.
pub(super) const SEARCH_MAX_DEPTH: usize = 6;

/// Bounds so a search from a huge tree cannot wedge the app. Walked
/// counts every fs entry visited; matches cap what the listing keeps.
pub(super) const SEARCH_MAX_WALKED: usize = 4000;

pub(super) const SEARCH_MAX_MATCHES: usize = 200;

/// The content rung reads at most this much of a file, and streams
/// landed rows in batches of this many.
pub(super) const CONTENT_MAX_READ: usize = 1 << 20;

pub(super) const CONTENT_STREAM_BATCH: usize = 16;

/// The content rung of the type-in filter: walk `root`'s subtree
/// reading the files the name filter has no claim on, streaming
/// every file whose bytes contain the query through `tx` as it
/// goes. Bounded like the name walk (one hit per file, the first
/// line carried along); a failed send (the receiver is gone) ends
/// the walk. Runs on the background executor.
pub(super) fn search_content_stream(
    root: &Path,
    query: &str,
    show_hidden: bool,
    tx: &futures::channel::mpsc::UnboundedSender<Entry>,
) {
    let needle = query.trim().to_string();
    if needle.is_empty() {
        return;
    }
    let mut matches = 0usize;
    let mut walked = 0usize;
    // (dir, depth below root, dir's path relative to root)
    let mut stack = vec![(root.to_path_buf(), 0usize, String::new())];
    while let Some((dir, depth, rel_prefix)) = stack.pop() {
        let Ok(read) = fs::read_dir(&dir) else {
            continue;
        };
        for item in read.flatten() {
            walked += 1;
            if walked > SEARCH_MAX_WALKED || matches >= SEARCH_MAX_MATCHES {
                return;
            }
            let name = item.file_name().to_string_lossy().into_owned();
            if !show_hidden && name.starts_with('.') {
                continue;
            }
            let path = item.path();
            if item.file_type().is_ok_and(|t| t.is_dir()) {
                if depth < SEARCH_MAX_DEPTH {
                    let child_rel = if rel_prefix.is_empty() {
                        name.clone()
                    } else {
                        format!("{rel_prefix}/{name}")
                    };
                    stack.push((path, depth + 1, child_rel));
                }
                continue;
            }
            let Some(hit_line) = file_first_hit(&path, &needle) else {
                continue;
            };
            let meta = fs::symlink_metadata(&path).ok();
            let size = meta.as_ref().map(|meta| meta.len());
            let modified = meta.and_then(|meta| {
                meta.modified()
                    .ok()
                    .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_secs() as i64)
            });
            let rel = if rel_prefix.is_empty() {
                ".".to_string()
            } else {
                rel_prefix.clone()
            };
            matches += 1;
            if tx
                .unbounded_send(Entry {
                    key: path.clone(),
                    path,
                    name,
                    is_dir: false,
                    size,
                    modified,
                    item: None,
                    rel: Some(rel),
                    mime: None,
                    content_hit: true,
                    hit_line: Some(hit_line),
                })
                .is_err()
            {
                return;
            }
        }
    }
}

/// Read a file's first `CONTENT_MAX_READ` bytes and report its first
/// line containing the needle (case-insensitive on ASCII, exact on
/// the rest), trimmed and capped for the row's second line. `None`
/// when the needle never appears.
pub(super) fn file_first_hit(path: &Path, needle: &str) -> Option<String> {
    let (mut file, _) = kuma_platform::files::open_regular(path).ok()?;
    let mut data = Vec::new();
    let mut buf = [0u8; 65536];
    loop {
        match file.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                data.extend_from_slice(&buf[..n]);
                if data.len() >= CONTENT_MAX_READ {
                    data.truncate(CONTENT_MAX_READ);
                    break;
                }
            }
            Err(_) => return None,
        }
    }
    let nl = needle.as_bytes();
    if nl.is_empty() || data.len() < nl.len() {
        return None;
    }
    let at =
        (0..=data.len() - nl.len()).find(|i| data[*i..*i + nl.len()].eq_ignore_ascii_case(nl))?;
    let start = data[..at]
        .iter()
        .rposition(|b| *b == b'\n')
        .map_or(0, |p| p + 1);
    let end = data[at..]
        .iter()
        .position(|b| *b == b'\n')
        .map_or(data.len(), |p| at + p);
    let bound = String::from_utf8_lossy(&data[start..end]);
    let line = bound.trim();
    let mut cut = 0;
    for (n, c) in line.chars().enumerate() {
        if n == 120 {
            break;
        }
        cut += c.len_utf8();
    }
    Some(line[..cut].to_string())
}

/// The recursive half of the type-in filter: walk `root`'s subtree
/// looking for names the fuzzy filter scores, best first. Runs on the
/// background executor; the caller drops results if the filter or the
/// tab moved on. Skips dot-names unless `show_hidden`. Root-level
/// entries are not produced: the flat listing already has them.
pub(super) fn search_subtree(root: &Path, filter: &str, show_hidden: bool) -> Vec<Entry> {
    use nucleo::pattern::{AtomKind, CaseMatching, Normalization, Pattern};
    use nucleo::{Config, Matcher, Utf32String};

    let pattern = Pattern::new(
        filter,
        CaseMatching::Smart,
        Normalization::Smart,
        AtomKind::Fuzzy,
    );
    let mut matcher = Matcher::new(Config::DEFAULT);
    let mut out: Vec<(u32, Entry)> = Vec::new();
    let mut walked = 0usize;
    // (dir, depth below root, dir's path relative to root)
    let mut stack = vec![(root.to_path_buf(), 0usize, String::new())];
    while let Some((dir, depth, rel_prefix)) = stack.pop() {
        let Ok(read) = fs::read_dir(&dir) else {
            continue;
        };
        for item in read.flatten() {
            walked += 1;
            if walked > SEARCH_MAX_WALKED || out.len() >= SEARCH_MAX_MATCHES {
                return best_first(out);
            }
            let name = item.file_name().to_string_lossy().into_owned();
            if !show_hidden && name.starts_with('.') {
                continue;
            }
            let path = item.path();
            let is_dir = item.file_type().is_ok_and(|t| t.is_dir());
            let child_rel = is_dir.then(|| {
                if rel_prefix.is_empty() {
                    name.clone()
                } else {
                    format!("{rel_prefix}/{name}")
                }
            });
            if is_dir && depth < SEARCH_MAX_DEPTH {
                stack.push((path.clone(), depth + 1, child_rel.unwrap()));
            }
            // depth 0 is the flat listing's job; scoring here would
            // duplicate its rows
            if depth == 0 {
                continue;
            }
            let Some(score) =
                pattern.score(Utf32String::from(name.as_str()).slice(..), &mut matcher)
            else {
                continue;
            };
            let meta = fs::symlink_metadata(&path).ok();
            let size = meta.as_ref().filter(|_| !is_dir).map(|meta| meta.len());
            let modified = meta.and_then(|meta| {
                meta.modified()
                    .ok()
                    .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_secs() as i64)
            });
            out.push((
                score,
                Entry {
                    key: path.clone(),
                    path,
                    name,
                    is_dir,
                    size,
                    modified,
                    item: None,
                    rel: Some(if rel_prefix.is_empty() {
                        ".".into()
                    } else {
                        rel_prefix.clone()
                    }),
                    mime: None,
                    content_hit: false,
                    hit_line: None,
                },
            ));
        }
    }
    best_first(out)
}

/// Sort walker output the way the flat filter ranks: score first,
/// then name. Plain files before folders within one score, mirroring
/// the listing's own sort.
pub(super) fn best_first(mut scored: Vec<(u32, Entry)>) -> Vec<Entry> {
    scored.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| a.1.is_dir.cmp(&b.1.is_dir))
            .then_with(|| a.1.name.to_lowercase().cmp(&b.1.name.to_lowercase()))
    });
    scored.into_iter().map(|(_, entry)| entry).collect()
}

impl Browser {
    /// The listing the user sees: all entries, or the nucleo matches
    /// for the type-in filter, best score first.
    pub(super) fn visible_indices(&self) -> std::sync::Arc<Vec<usize>> {
        let entries = self.tab().entries.clone();
        // memoized: with a filter live this recomputed a full nucleo
        // score of the whole listing three to five times per
        // keystroke (render, banner, quicklook, cursor moves), each
        // pass re-allocating a Utf32String per entry. Every listing
        // mutation lands on a fresh Arc (make_mut or a new Arc), so a
        // pointer compare is the generation check, and the cache's
        // own clone keeps refcounts above one, so no make_mut can
        // ever mutate in place under it.
        let mut cache = self.visible_cache.borrow_mut();
        if let Some((cached_entries, cached_filter, cached)) = cache.as_ref()
            && std::sync::Arc::ptr_eq(cached_entries, &entries)
            && cached_filter.0 == self.filter
            && cached_filter.1 == self.filters
        {
            return cached.clone();
        }
        let mut list = self.score_visible_indices();
        // the type, size, and date filters narrow whatever the name
        // filter let through (#120)
        if self.filters.is_active() {
            let today = today();
            let tab = self.tab();
            list.retain(|&ix| self.filters.matches(&tab.entries[ix], today));
        }
        let list = std::sync::Arc::new(list);
        *cache = Some((
            entries,
            (self.filter.clone(), self.filters.clone()),
            list.clone(),
        ));
        list
    }

    pub(super) fn score_visible_indices(&self) -> Vec<usize> {
        if self.filter.is_empty() {
            return (0..self.tab().entries.len()).collect();
        }
        use nucleo::pattern::{AtomKind, CaseMatching, Normalization, Pattern};
        use nucleo::{Config, Matcher, Utf32String};

        let pattern = Pattern::new(
            &self.filter,
            CaseMatching::Smart,
            Normalization::Smart,
            AtomKind::Fuzzy,
        );
        let mut matcher = Matcher::new(Config::DEFAULT);
        let mut scored: Vec<(u32, usize)> = self
            .tab()
            .entries
            .iter()
            .enumerate()
            .filter_map(|(ix, entry)| {
                // a content hit stays visible no matter its name:
                // the name filter has no voice over what the bytes
                // matched (score 0 lands these rows after the
                // scored ones, in walk order)
                if entry.content_hit {
                    return Some((0, ix));
                }
                let haystack = Utf32String::from(entry.name.as_str());
                pattern
                    .score(haystack.slice(..), &mut matcher)
                    .map(|score| (score, ix))
            })
            .collect();
        scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        scored.into_iter().map(|(_, ix)| ix).collect()
    }

    /// Drop recursive-search rows (they carry a relative path); the
    /// flat listing keeps whatever it has. Reports whether any were
    /// dropped.
    pub(super) fn prune_deep(&mut self) -> bool {
        let tab = self.tab_mut();
        let before = tab.entries.len();
        std::sync::Arc::make_mut(&mut tab.entries).retain(|entry| entry.rel.is_none());
        before != tab.entries.len()
    }

    /// Append a walker's results to the listing.
    pub(super) fn extend_deep(&mut self, matches: Vec<Entry>) {
        std::sync::Arc::make_mut(&mut self.tab_mut().entries).extend(matches);
    }

    /// Append a content-walk batch to the listing, skipping files
    /// the listing already shows (the flat rows and the name walk
    /// claim a file before the bytes do).
    pub(super) fn land_content_batch(&mut self, batch: Vec<Entry>) {
        if batch.is_empty() {
            return;
        }
        let entries = std::sync::Arc::make_mut(&mut self.tab_mut().entries);
        for entry in batch {
            if entries.iter().any(|shown| shown.key == entry.key) {
                continue;
            }
            entries.push(entry);
        }
    }

    /// The filter changed: while the filter is non-empty, kick a
    /// recursive search of the tab's directory subtree (debounced, so
    /// fast typing walks once). Deep rows from the previous filter
    /// stay put until fresh results replace them in one update; the
    /// visible list re-scores names itself, so stale rows still
    /// respect the new filter and nothing flashes.
    pub(super) fn filter_changed(&mut self, cx: &mut Context<Self>) {
        self.search_gen += 1;
        // typing shows matches from the top
        self.reset_list_scroll();
        if self.filter.is_empty() {
            self.searching = false;
            self.prune_deep();
            self.snap_cursor_visible();
            cx.notify();
            return;
        }
        self.searching = true;
        let Source::Dir(root) = self.tab().source.clone() else {
            return;
        };
        let generation = self.search_gen;
        let filter = self.filter.clone();
        let show_hidden = self.show_hidden;
        let content = self.content_search;
        cx.spawn(async move |this, cx| {
            // coalesce fast typing into one walk
            cx.background_executor()
                .timer(std::time::Duration::from_millis(150))
                .await;
            let still_current = this
                .update(cx, |this, _| this.search_gen == generation)
                .unwrap_or(false);
            if !still_current {
                return;
            }
            let content_root = root.clone();
            let content_filter = filter.clone();
            let matches = cx
                .background_spawn(async move { search_subtree(&root, &filter, show_hidden) })
                .await;
            let update = this.update(cx, |this, cx| {
                if this.search_gen != generation {
                    return; // the listing moved on; results are stale
                }
                if !content {
                    this.searching = false;
                }
                // replace the deep rows only when the walk brought
                // something new, or the watcher's re-runs flicker
                let fresh: Vec<PathBuf> = matches.iter().map(|e| e.key.clone()).collect();
                let stale: Vec<PathBuf> = this
                    .tab()
                    .entries
                    .iter()
                    .filter(|e| e.rel.is_some())
                    .map(|e| e.key.clone())
                    .collect();
                if fresh == stale {
                    return;
                }
                this.prune_deep();
                let deep = matches.len();
                this.extend_deep(matches);
                if deep > 0 {
                    this.snap_cursor_visible();
                }
                cx.notify();
            });
            if let Err(err) = update {
                log::error!("search results update failed: {err:#}");
            }
            if !content {
                return;
            }
            // the content rung: grep the subtree's files and stream
            // the hits in as they come (the name walk landed above;
            // these rows join it in batches)
            let (tx, mut rx) = futures::channel::mpsc::unbounded::<Entry>();
            cx.background_spawn(async move {
                search_content_stream(&content_root, &content_filter, show_hidden, &tx)
            })
            .detach();
            use futures::StreamExt as _;
            let mut pending: Vec<Entry> = Vec::new();
            let mut count = 0usize;
            while let Some(entry) = rx.next().await {
                pending.push(entry);
                count += 1;
                if count < CONTENT_STREAM_BATCH {
                    continue;
                }
                count = 0;
                let batch = std::mem::take(&mut pending);
                let alive = this
                    .update(cx, |this, cx| {
                        if this.search_gen != generation {
                            return false;
                        }
                        this.land_content_batch(batch);
                        cx.notify();
                        true
                    })
                    .unwrap_or(false);
                if !alive {
                    // the receiver drops here and the walker's next
                    // send fails, so it stops
                    return;
                }
            }
            let tail = pending;
            let update = this.update(cx, |this, cx| {
                if this.search_gen != generation {
                    return;
                }
                this.land_content_batch(tail);
                this.searching = false;
                this.snap_cursor_visible();
                cx.notify();
            });
            if let Err(err) = update {
                log::error!("content results update failed: {err:#}");
            }
        })
        .detach();
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readers_pass_over_a_fifo_instead_of_waiting_on_it() {
        let dir = std::env::temp_dir().join(format!("koguma-fifo-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let fifo = dir.join("x.png");
        let made = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .is_ok_and(|status| status.success());
        if !made {
            return;
        }
        // each would block forever in open() on a FIFO with no writer
        assert!(file_first_hit(&fifo, "x").is_none());
        assert!(crate::browser::quicklook::read_text_capped(fifo.clone()).is_none());
        assert!(crate::browser::mime::sniff_mime(&fifo).is_none());
        assert!(crate::epub::read_epub_meta(&fifo).is_none());
        assert!(crate::icons::decode_svg_dynamic(&fifo, 64).is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn content_walk_streams_hits_with_their_lines() {
        let dir = test_dir("content-search");
        fs::create_dir_all(dir.join("sub")).unwrap();
        fs::write(
            dir.join("sub/hit.txt"),
            "first line\nhas the NEEDLE inside\nlast\n",
        )
        .unwrap();
        fs::write(dir.join("sub/miss.txt"), "nothing here\n").unwrap();
        fs::write(dir.join(".hidden.txt"), "a hidden needle\n").unwrap();
        fs::write(dir.join("loose.txt"), "top level needle\n").unwrap();

        let (tx, mut rx) = futures::channel::mpsc::unbounded::<Entry>();
        search_content_stream(&dir, "needle", false, &tx);
        drop(tx);
        let mut hits: Vec<Entry> = Vec::new();
        while let Ok(entry) = rx.try_recv() {
            hits.push(entry);
        }
        // walk order is not sorted (a stack over readdir); the set
        // is what matters, and the hidden file stays out
        let mut names: Vec<&str> = hits.iter().map(|e| e.name.as_str()).collect();
        names.sort_unstable();
        assert_eq!(names, ["hit.txt", "loose.txt"]);
        let hit = hits.iter().find(|e| e.name == "hit.txt").unwrap();
        assert_eq!(hit.rel.as_deref(), Some("sub"));
        assert!(hit.content_hit);
        assert_eq!(hit.hit_line.as_deref(), Some("has the NEEDLE inside"));

        // hidden files join when asked
        let (tx, mut rx) = futures::channel::mpsc::unbounded::<Entry>();
        search_content_stream(&dir, "needle", true, &tx);
        drop(tx);
        let mut count = 0;
        while rx.try_recv().is_ok() {
            count += 1;
        }
        assert_eq!(count, 3);

        let _ = fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
/// Recursive search: the walker's tree semantics as pure tests, plus
/// a live-Browser run of filter_changed end to end.
#[cfg(test)]
mod browser_search {
    use super::*;
    use gpui::TestApp;

    struct Tree {
        root: PathBuf,
    }

    impl Tree {
        /// needle.txt/needle.md at the root, one a folder down, one
        /// exactly at the depth cap, one past it, and one under a
        /// hidden dir. Six nested dirs deep at the cap.
        fn new(name: &str) -> Self {
            let root =
                std::env::temp_dir().join(format!("koguma-search-{name}-{}", std::process::id()));
            let deep = root
                .join("d1")
                .join("d2")
                .join("d3")
                .join("d4")
                .join("d5")
                .join("d6");
            fs::create_dir_all(&deep).unwrap();
            fs::create_dir_all(deep.join("d7")).unwrap();
            fs::create_dir_all(root.join("sub")).unwrap();
            fs::create_dir_all(root.join(".hidden")).unwrap();
            fs::write(root.join("needle.txt"), "x").unwrap();
            fs::write(root.join("needle.md"), "x").unwrap();
            fs::write(root.join("sub").join("needle.txt"), "x").unwrap();
            fs::write(deep.join("needle.txt"), "x").unwrap();
            fs::write(deep.join("d7").join("needle.txt"), "x").unwrap();
            fs::write(root.join(".hidden").join("needle.txt"), "x").unwrap();
            Self { root }
        }
    }

    impl Drop for Tree {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn walker_finds_matches_depth_capped_and_skips_hidden() {
        let tree = Tree::new("walker");
        let hits = search_subtree(&tree.root, "needle", false);
        let found: Vec<(String, String)> = hits
            .iter()
            .map(|entry| (entry.name.clone(), entry.rel.clone().unwrap_or_default()))
            .collect();
        // root-level rows are the flat listing's job: the walker must
        // not duplicate them
        assert_eq!(
            found
                .iter()
                .filter(|(name, _)| name == "needle.txt" || name == "needle.md")
                .count(),
            2,
            "root rows leaked into the walker: {found:?}"
        );
        // the sub-folder hit and the depth-cap hit are both in
        assert!(
            found.contains(&("needle.txt".into(), "sub".into())),
            "sub hit missing: {found:?}"
        );
        assert!(
            found.contains(&("needle.txt".into(), "d1/d2/d3/d4/d5/d6".into())),
            "depth-cap hit missing: {found:?}"
        );
        // one past the cap, and the hidden dir: excluded
        assert_eq!(found.len(), 2, "unexpected extra hits: {found:?}");
    }

    #[test]
    fn walker_respects_show_hidden() {
        let tree = Tree::new("hidden");
        let hits = search_subtree(&tree.root, "needle", true);
        assert!(
            hits.iter()
                .any(|entry| entry.rel.as_deref() == Some(".hidden")),
            "hidden dir skipped with show_hidden on"
        );
    }

    #[test]
    fn filter_change_lands_deep_rows_and_escape_clears() {
        let tree = Tree::new("live");
        let mut app = TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(icons::Assets),
        );
        let mut window =
            app.open_window(|window, cx| Browser::new(Some(tree.root.clone()), window, cx));
        app.run_until_parked();
        window.update(|browser, _, cx| {
            browser.filter = "needle".into();
            browser.filter_changed(cx);
        });
        // the walker debounces on a simulated 150ms timer
        app.advance_clock(std::time::Duration::from_millis(200));
        app.run_until_parked();
        window.update(|browser, _, _| {
            let deep: Vec<&Entry> = browser
                .tab()
                .entries
                .iter()
                .filter(|e| e.rel.is_some())
                .collect();
            assert_eq!(deep.len(), 2, "walker results never landed");
            assert!(
                browser
                    .tab()
                    .entries
                    .iter()
                    .any(|e| e.path == tree.root.join("sub").join("needle.txt"))
            );
            assert!(
                !browser.searching,
                "walk finished but the banner still says searching"
            );
        });
        // esc clears the filter and prunes the deep rows
        window.update(|browser, _, cx| {
            browser.filter.clear();
            browser.filter_changed(cx);
        });
        app.run_until_parked();
        window.update(|browser, _, _| {
            assert!(
                browser.tab().entries.iter().all(|e| e.rel.is_none()),
                "deep rows survived esc"
            );
            assert!(browser.filter.is_empty());
        });
    }
}
