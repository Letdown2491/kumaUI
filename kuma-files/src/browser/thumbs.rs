//! Grid thumbnails: the decode pool, the in-memory cache and its
//! bound, and the disk cache under the user's cache folder.

use super::*;

/// Thumbnail cache bound. 256x256 RGBA each, so ~300 thumbs is the
/// most memory the cache can hold (about 75 MiB worst case).
pub(super) const THUMB_CACHE_MAX: usize = 300;

/// The grid thumb decode pool: at most this many decodes in flight
/// (the kumaOS ffmpeg contract's 2 to 4 worker pool), whatever the
/// kind: libav posters, pdftocairo pages, raw image files.
pub(super) const THUMB_POOL: usize = 3;

/// Disk cache entries older than this get swept on startup; the key
/// carries (path, mtime, size), so stale entries can never be read
/// again anyway and are pure disk weight.
pub(super) const THUMB_CACHE_SWEEP_SECS: u64 = 30 * 24 * 3600;

/// One in-memory grid thumb: the decoded image plus the file version
/// (mtime seconds) it decoded from. The stamp is what the disk cache
/// key already carries, applied to the memory side too, so a file
/// overwritten in place re-decodes on the next paint instead of
/// serving old pixels until restart.
pub(super) struct ThumbHit {
    pub(super) mtime: u64,
    pub(super) image: Arc<RenderImage>,
}

/// mtime as seconds since the epoch: the stamp every thumb cache
/// keys on, the disk hash and the in-memory hit and the listing's
/// `Entry::modified` alike.
pub(super) fn mtime_secs(meta: &std::fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// The listing's view of a file's version. A missing mtime (the
/// walker's stat failed) stamps 0, matching only a decode that also
/// saw no mtime.
pub(super) fn entry_stamp(entry: &Entry) -> u64 {
    u64::try_from(entry.modified.unwrap_or(0)).unwrap_or(0)
}

/// Insertion-order trim for the thumb cache: evicts down to the cap,
/// oldest first (dropping the oldest keeps the visible window's thumbs
/// warm, where a wholesale clear re-decoded everything at once), and
/// returns the evicted images so the caller drops their atlas tiles:
/// the img element never drops the tile it paints, so a heap-only
/// eviction would leave every thumbnail ever scrolled past painted
/// until the window closed (ADR-0016).
pub(super) fn trim_thumbs(
    thumbs: &mut HashMap<PathBuf, ThumbHit>,
    order: &mut VecDeque<PathBuf>,
) -> Vec<Arc<RenderImage>> {
    let mut droplets = Vec::new();
    while thumbs.len() >= THUMB_CACHE_MAX {
        let Some(oldest) = order.pop_front() else {
            droplets.extend(thumbs.drain().map(|(_, hit)| hit.image));
            break;
        };
        if let Some(hit) = thumbs.remove(&oldest) {
            droplets.push(hit.image);
        }
    }
    droplets
}

/// One grid thumb job: the disk cache first (a PNG of the fitted
/// pixels, keyed (path, mtime, size)), the source decode second,
/// with the result written back before it lands. Returns the BGRA
/// `RenderImage` ready for the thumbs map. Runs off the UI thread,
/// inside the caller's catch_unwind.
pub(super) fn thumb_job(path: &Path, cache_path: &Path) -> Option<gpui::RenderImage> {
    if let Ok(bytes) = fs::read(cache_path)
        && let Some(image) = image::load_from_memory(&bytes).ok()
    {
        return Some(kuma_platform::imaging::fit(image, 256, 256));
    }
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let dynamic = if icons::is_pdf(&name) {
        icons::decode_pdf_dynamic(path, 1, 256)
    } else if icons::is_svg(&name) {
        // rasterized in-process at the fit size, then the common
        // fit below: the disk cache stores the raster like any
        // other kind's
        icons::decode_svg_dynamic(path, 256)
    } else if icons::is_epub(&name) {
        // a pathological cover stays sane: cap the bytes handed to
        // the decoder
        crate::epub::read_epub_meta(path).and_then(|meta| {
            let bytes = meta.cover?;
            (bytes.len() <= 16 * 1024 * 1024)
                .then_some(bytes)
                .and_then(|bytes| icons::decode_cover_dynamic(&bytes))
        })
    } else if icons::is_video(&name) {
        crate::video::poster_dynamic(path, 256).ok()
    } else {
        icons::decode_thumbnail_dynamic(path)
    }?;
    // the cache stores the fitted pixels, not the raw decode: a
    // 12 MP photo would balloon the cache dir. Pdfs, epub covers,
    // and video posters arrive fitted already; fitting a fitted
    // image is a no-op (never enlarged).
    let fitted = if dynamic.width() > 256 || dynamic.height() > 256 {
        dynamic.thumbnail(256, 256)
    } else {
        dynamic
    };
    // best effort: the cache is a durability win, not a dependency
    let _ = write_thumb_cache(cache_path, &fitted);
    Some(kuma_platform::imaging::fit(fitted, 256, 256))
}

/// PNG the fitted pixels into the cache root, creating it as needed.
pub(super) fn write_thumb_cache(
    cache_path: &Path,
    image: &image::DynamicImage,
) -> std::io::Result<()> {
    if let Some(parent) = cache_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut bytes = Vec::new();
    image
        .write_to(
            &mut std::io::Cursor::new(&mut bytes),
            image::ImageFormat::Png,
        )
        .map_err(|err| std::io::Error::other(err.to_string()))?;
    fs::write(cache_path, bytes)
}

/// The disk cache filename for a thumbable path: a hash over the
/// (path, mtime seconds, byte size) triple, so a changed file never
/// reads a stale PNG. std's hasher is only stable within a build: a
/// toolchain change re-decodes once and repopulates, which is
/// harmless.
pub(super) fn thumb_cache_key(path: &Path, mtime: u64, size: u64) -> String {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    path.as_os_str().hash(&mut hasher);
    mtime.hash(&mut hasher);
    size.hash(&mut hasher);
    format!("{:016x}", hasher.finish())
}

/// Startup sweep: disk cache entries older than the age bound are
/// unreachable by their keys' nature only when their files change,
/// which resets the key anyway; anything this old is pure disk
/// weight. Best effort.
pub(super) fn sweep_thumb_cache(root: &Path) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    let cutoff = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs().saturating_sub(THUMB_CACHE_SWEEP_SECS))
        .unwrap_or(0);
    for entry in entries.flatten() {
        let stale = entry
            .metadata()
            .ok()
            .and_then(|m| {
                m.modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            })
            .map(|modified| modified.as_secs() < cutoff)
            .unwrap_or(false);
        if stale {
            let _ = fs::remove_file(entry.path());
        }
    }
}

impl Browser {
    /// Kick off a background decode for a thumbable file; the result
    /// arrives with a notify. `mtime` is the file version the caller
    /// sees (the listing entry's stamp). Safe to call every render:
    /// a matching cached decode, an inflight job, and a queued path
    /// are no-ops; a cached decode whose stamp no longer matches
    /// retires (dropping its atlas tile, ADR-0016) and re-queues.
    /// The kick marks the path wanted (this paint is asking) and
    /// queues it; the pool pops the queue up to THUMB_POOL concurrent
    /// decodes, and a queued path the paints stopped asking about
    /// dies at pop time instead of spending a decode. Results go
    /// through the disk cache keyed (path, mtime, size), so a restart
    /// or a re-scroll past an evicted entry reads the PNG instead of
    /// the source.
    pub(super) fn request_thumb(&mut self, path: PathBuf, mtime: u64, cx: &mut Context<Self>) {
        match self.thumbs.get(&path) {
            Some(hit) if hit.mtime == mtime => return,
            // a decode of an older file version: retire it below
            Some(_) => {}
            None => {
                if self.thumbs_inflight.contains(&path) || self.thumbs_queue.contains(&path) {
                    return;
                }
            }
        }
        if let Some(hit) = self.thumbs.remove(&path) {
            self.thumb_order.retain(|ordered| ordered != &path);
            cx.drop_image(hit.image, None);
        }
        self.thumb_wanted.insert(path.clone());
        // the size and kind of what a link points at: a FIFO named x.png
        // would hold a decode slot forever, and a link's own size says
        // nothing about the file it names
        let Ok(meta) = fs::metadata(&path) else {
            return;
        };
        if !meta.is_file() {
            return;
        }
        if self.thumbs_failed.get(&path) == Some(&(mtime_secs(&meta), meta.len())) {
            return;
        }
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        // decoding cost is in the file read, not the resize; cap it.
        // epubs read selectively (zip directory, manifest, cover
        // bytes) and videos stream through libav's seek, so the
        // file-size cap does not apply to them
        if !icons::is_epub(&name) && !icons::is_video(&name) && meta.len() > 32 * 1024 * 1024 {
            return;
        }
        self.thumbs_queue.push_back(path);
        self.pump_thumbs(cx);
    }

    /// Start queued thumb decodes while the pool has room. Called
    /// from kicks and from landings, whichever comes first.
    pub(super) fn pump_thumbs(&mut self, cx: &mut Context<Self>) {
        while self.thumbs_inflight.len() < THUMB_POOL {
            let Some(path) = self.thumbs_queue.pop_front() else {
                return;
            };
            if !self.thumb_wanted.contains(&path) {
                continue; // off-screen since it was queued: dies here
            }
            let (cache_path, stamp) = self.cache_path_for(&path);
            // read before the decode: a file that changes during it
            // gets another try
            let version = fs::symlink_metadata(&path).map(|meta| (mtime_secs(&meta), meta.len()));
            self.thumbs_inflight.insert(path.clone());
            cx.spawn(async move |this, cx| {
                let bg_path = path.clone();
                let render = cx
                    .background_spawn(async move {
                        std::panic::catch_unwind(|| thumb_job(&bg_path, &cache_path))
                            .unwrap_or(None)
                    })
                    .await;
                let update = this.update(cx, |this, cx| {
                    this.thumbs_inflight.remove(&path);
                    if render.is_none()
                        && let Ok(version) = version
                    {
                        this.thumbs_failed.insert(path.clone(), version);
                    }
                    if let Some(render) = render {
                        // evicted thumbs release their atlas tiles: the img
                        // element never drops the tile it paints, so a
                        // heap-only eviction would leave every thumbnail
                        // ever scrolled past painted until the window
                        // closed (ADR-0016)
                        for image in trim_thumbs(&mut this.thumbs, &mut this.thumb_order) {
                            cx.drop_image(image, None);
                        }
                        this.thumb_order.push_back(path.clone());
                        this.thumbs.insert(
                            path,
                            ThumbHit {
                                mtime: stamp,
                                image: Arc::new(render),
                            },
                        );
                        cx.notify();
                    }
                    this.pump_thumbs(cx);
                });
                if let Err(err) = update {
                    log::error!("thumbnail update failed: {err:#}");
                }
            })
            .detach();
        }
    }

    /// The disk cache entry for a thumbable path, keyed by the
    /// (path, mtime, size) triple, plus the mtime stamp the landed
    /// decode files under. The metadata is read fresh here: the kick
    /// already stat'ed the file, but this stays correct for any path
    /// handed in later.
    pub(super) fn cache_path_for(&self, path: &Path) -> (PathBuf, u64) {
        let (mtime, len) = match fs::symlink_metadata(path) {
            Ok(meta) => (mtime_secs(&meta), meta.len()),
            Err(_) => (0, 0),
        };
        let key = thumb_cache_key(path, mtime, len);
        (self.thumb_cache.join(format!("{key}.png")), mtime)
    }

    /// The cached thumb for a listing entry, when the decode's file
    /// version still matches the entry's mtime. A stale decode paints
    /// the kind glyph while request_thumb (kicked from the same
    /// paint) re-decodes it.
    pub(super) fn thumb_hit(&self, entry: &Entry) -> Option<Arc<RenderImage>> {
        let hit = self.thumbs.get(&entry.path)?;
        (hit.mtime == entry_stamp(entry)).then(|| hit.image.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thumb_eviction_drops_the_oldest_and_reports_the_droplets() {
        let mut thumbs: HashMap<PathBuf, ThumbHit> = HashMap::new();
        let mut order: VecDeque<PathBuf> = VecDeque::new();
        for i in 0..THUMB_CACHE_MAX {
            let path = PathBuf::from(format!("/tmp/thumb-{i}.png"));
            thumbs.insert(
                path.clone(),
                ThumbHit {
                    mtime: 0,
                    image: Arc::new(render_image()),
                },
            );
            order.push_back(path);
        }
        let oldest_key = order.front().unwrap().clone();

        // one over the cap: exactly one eviction, the oldest, with a
        // droplet whose tile the caller must release
        let new_key = PathBuf::from("/tmp/thumb-new.png");
        let droplets = trim_thumbs(&mut thumbs, &mut order);
        thumbs.insert(
            new_key.clone(),
            ThumbHit {
                mtime: 0,
                image: Arc::new(render_image()),
            },
        );
        order.push_back(new_key);

        assert_eq!(droplets.len(), 1);
        assert!(
            !thumbs.contains_key(&oldest_key),
            "the oldest left the cache"
        );
        assert_eq!(thumbs.len(), THUMB_CACHE_MAX);
        assert!(!order.contains(&oldest_key));
    }

    #[test]
    fn thumb_trim_drains_stray_entries_when_the_order_lags() {
        // the defensive path: thumbs populated without order entries
        // (should not happen) must still come back under the cap
        let mut thumbs: HashMap<PathBuf, ThumbHit> = HashMap::new();
        let mut order: VecDeque<PathBuf> = VecDeque::new();
        for i in 0..THUMB_CACHE_MAX {
            thumbs.insert(
                PathBuf::from(format!("/tmp/stray-{i}.png")),
                ThumbHit {
                    mtime: 0,
                    image: Arc::new(render_image()),
                },
            );
        }
        let droplets = trim_thumbs(&mut thumbs, &mut order);
        assert_eq!(droplets.len(), THUMB_CACHE_MAX);
        assert!(thumbs.is_empty());
    }

    fn render_image() -> RenderImage {
        RenderImage::new(smallvec::smallvec![image::Frame::new(
            image::RgbaImage::new(1, 1)
        )])
    }

    #[test]
    fn thumb_pool_bounds_and_cancels_queued() {
        let lab = Lab::new("thumb-pool");
        // eight decodable pngs; more kicks than pool slots
        let mut png = Vec::new();
        image::DynamicImage::new_rgb8(8, 8)
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let mut paths = Vec::new();
        for i in 0..8 {
            let path = lab.dir.join(format!("img{i}.png"));
            fs::write(&path, &png).unwrap();
            paths.push(path);
        }
        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(icons::Assets),
        );
        let mut window = open_browser(&mut app, &lab.dir);
        window.update(|browser, _, cx| {
            // the first draw's paint kicks may have queued, started,
            // or even landed some of these against the default cache
            // root: clear every slot so this update's own requests
            // are the whole experiment
            browser.thumbs.clear();
            browser.thumbs_inflight.clear();
            browser.thumbs_queue.clear();
            browser.thumb_wanted.clear();
            for path in &paths {
                browser.request_thumb(path.clone(), stamp_of(path), cx);
            }
            // the pool bounds concurrency no matter how many kicks,
            // whatever landed or started before these
            assert!(browser.thumbs_inflight.len() <= 3);
            assert_eq!(
                browser.thumbs.len() + browser.thumbs_inflight.len() + browser.thumbs_queue.len(),
                8
            );
            // every path scrolled away from: the queue dies at pop
            // time instead of spending decodes
            browser.thumb_wanted.clear();
            browser.thumbs_inflight.clear();
            browser.pump_thumbs(cx);
            assert!(browser.thumbs_queue.is_empty());
            assert!(browser.thumbs_inflight.is_empty());
            // wanted again: fresh kicks re-enqueue, and the pump
            // starts at most three
            for path in &paths {
                browser.request_thumb(path.clone(), stamp_of(path), cx);
            }
            assert_eq!(browser.thumbs_inflight.len(), 3);
        });
        app.run_until_parked();
        window.update(|browser, _, _| {
            // started jobs always land, whatever the repaints did to
            // wanted; in list mode nothing re-kicks, so the queue's
            // unstarted entries died exactly as designed
            assert!(browser.thumbs.len() >= 3);
            for path in browser.thumbs.keys() {
                assert!(paths.contains(path));
            }
        });
    }

    #[test]
    fn a_failed_thumb_waits_for_its_file_to_change() {
        let lab = Lab::new("thumb-failed");
        let path = lab.dir.join("broken.png");
        fs::write(&path, "not a picture").unwrap();
        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(icons::Assets),
        );
        let mut window = open_browser(&mut app, &lab.dir);
        window.update(|browser, _, cx| browser.request_thumb(path.clone(), 0, cx));
        app.run_until_parked();

        let busy = |browser: &Browser| {
            browser.thumbs_inflight.contains(&path) || browser.thumbs_queue.contains(&path)
        };
        window.update(|browser, _, cx| {
            assert!(browser.thumbs_failed.contains_key(&path));
            browser.request_thumb(path.clone(), 0, cx);
            assert!(!busy(browser), "it tried again");

            fs::write(&path, "still not a picture, but not the same file").unwrap();
            browser.request_thumb(path.clone(), 0, cx);
            assert!(busy(browser), "the changed file gets a try");
        });
        app.run_until_parked();

        // and so does one in a folder opened again
        window.update(|browser, _, cx| {
            assert!(browser.thumbs_failed.contains_key(&path));
            browser.load_source(Source::Dir(lab.dir.join("sub")), cx);
            assert!(browser.thumbs_failed.is_empty());
        });
    }

    #[test]
    fn thumb_job_rasterizes_svg() {
        let dir = std::env::temp_dir().join(format!("koguma-svg-thumb-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("logo.svg");
        fs::write(
            &path,
            "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"200\" height=\"100\">\
             <rect width=\"200\" height=\"100\" fill=\"#ff0000\"/></svg>",
        )
        .unwrap();
        let cache = dir.join("cache");
        fs::create_dir_all(&cache).unwrap();
        let render = thumb_job(&path, &cache.join("x.png")).expect("an svg thumb decodes");
        assert_eq!(
            render.size(0),
            gpui::Size::new(gpui::DevicePixels(256), gpui::DevicePixels(128))
        );
        // the raster landed in the disk cache like any other kind's
        let cached = fs::read(cache.join("x.png")).unwrap();
        let image = image::load_from_memory(&cached).unwrap();
        assert_eq!((image.width(), image.height()), (256, 128));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn thumb_disk_cache_survives_and_shields_the_source() {
        let lab = Lab::new("thumb-cache");
        let mut png = Vec::new();
        image::DynamicImage::new_rgb8(8, 8)
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let path = lab.dir.join("photo.png");
        fs::write(&path, &png).unwrap();
        let cache = std::env::temp_dir().join(format!("kuma-thumb-cache-{}", std::process::id()));
        let _ = fs::remove_dir_all(&cache);
        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(icons::Assets),
        );
        let mut window = open_browser(&mut app, &lab.dir);
        window.update(|browser, _, cx| {
            browser.thumb_cache = cache.clone();
            // a first-draw paint kick may have started a job against
            // the default cache root before this update ran: clear
            // the slots so this request is the one that runs, and it
            // runs against the test's own cache root
            browser.thumbs.clear();
            browser.thumbs_inflight.clear();
            browser.thumbs_queue.clear();
            browser.thumb_wanted.clear();
            browser.request_thumb(path.clone(), stamp_of(&path), cx);
        });
        app.run_until_parked();
        window.update(|browser, _, _| {
            assert!(browser.thumbs.contains_key(&path));
        });
        // the cache root now holds exactly one PNG
        let mut entries = fs::read_dir(&cache).unwrap();
        let cached = entries.next().unwrap().unwrap().path();
        assert!(entries.next().is_none());
        assert_eq!(cached.extension().unwrap(), "png");

        // poison the source but restore its (mtime, size): the key
        // must not move, and the cache read must shield the decode
        // from the corrupt file
        let meta = fs::metadata(&path).unwrap();
        let mtime = meta.modified().unwrap();
        fs::write(&path, vec![0u8; png.len()]).unwrap();
        let file = fs::OpenOptions::new().write(true).open(&path).unwrap();
        file.set_times(std::fs::FileTimes::new().set_modified(mtime))
            .unwrap();
        drop(file);

        // a fresh browser is the restart case: empty memory, warm
        // disk
        let mut window2 = open_browser(&mut app, &lab.dir);
        window2.update(|browser, _, cx| {
            browser.thumb_cache = cache.clone();
            // same clean slate as the first phase: the first draw's
            // paint kick must not run this test's job against the
            // default cache root (or the poisoned source)
            browser.thumbs.clear();
            browser.thumbs_inflight.clear();
            browser.thumbs_queue.clear();
            browser.thumb_wanted.clear();
            browser.request_thumb(path.clone(), stamp_of(&path), cx);
        });
        app.run_until_parked();
        window2.update(|browser, _, _| {
            assert!(browser.thumbs.contains_key(&path));
            let bytes = browser.thumbs[&path].image.as_bytes(0).unwrap().to_vec();
            assert!(bytes.iter().any(|b| *b != 0));
        });
        let _ = fs::remove_dir_all(&cache);
    }

    #[test]
    fn thumb_request_retires_a_stale_decode() {
        let lab = Lab::new("thumb-stale");
        let mut png = Vec::new();
        image::DynamicImage::new_rgb8(8, 8)
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let path = lab.dir.join("photo.png");
        fs::write(&path, &png).unwrap();
        let stamp = stamp_of(&path);
        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(icons::Assets),
        );
        let mut window = open_browser(&mut app, &lab.dir);
        window.update(|browser, _, cx| {
            // the first draw's paint kicks may have queued, started,
            // or landed jobs: clear every slot so this request is the
            // whole experiment
            browser.thumbs.clear();
            browser.thumbs_inflight.clear();
            browser.thumbs_queue.clear();
            browser.thumb_wanted.clear();
            browser.request_thumb(path.clone(), stamp, cx);
        });
        app.run_until_parked();
        window.update(|browser, _, cx| {
            assert!(browser.thumbs.contains_key(&path));
            // the same stamp again: a fresh hit is a no-op
            browser.request_thumb(path.clone(), stamp, cx);
            assert!(browser.thumbs_inflight.is_empty());
            assert!(browser.thumbs_queue.is_empty());

            // overwrite in place with a later mtime, as an editor
            // would: the listing reloads, the next paint passes the
            // new stamp, and the cached decode of the old bytes must
            // retire and re-decode, never serve the old pixels
            let old = fs::symlink_metadata(&path).unwrap().modified().unwrap();
            fs::write(&path, &png).unwrap();
            let file = fs::OpenOptions::new().write(true).open(&path).unwrap();
            file.set_times(
                std::fs::FileTimes::new().set_modified(old + std::time::Duration::from_secs(60)),
            )
            .unwrap();
            drop(file);
            let stamp2 = stamp_of(&path);
            assert_ne!(stamp2, stamp, "the overwrite moved the mtime");
            browser.request_thumb(path.clone(), stamp2, cx);
            assert!(
                !browser.thumbs.contains_key(&path),
                "the stale decode left the cache"
            );
            assert!(
                !browser.thumb_order.contains(&path),
                "the stale decode left the order"
            );
            assert_eq!(browser.thumbs_inflight.len(), 1, "the file re-decodes");
        });
        app.run_until_parked();
        window.update(|browser, _, _| {
            // the re-decode lands stamped with the file's new version,
            // so the following paints are fresh hits again
            let hit = browser.thumbs.get(&path).expect("the re-decode landed");
            assert_eq!(hit.mtime, stamp_of(&path));
        });
    }

    #[test]
    #[cfg(feature = "video")]
    fn video_posters_decode_through_the_grid_pipeline() {
        let lab = Lab::new("thumb-video");
        // the committed fixture decodes in-process: no CLI, no GPU
        fs::copy("tests/fixtures/sample.mp4", lab.dir.join("a.mp4")).unwrap();
        fs::copy("tests/fixtures/sample.mp4", lab.dir.join("b.mp4")).unwrap();
        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(icons::Assets),
        );
        let mut window = open_browser(&mut app, &lab.dir);
        window.update(|browser, _, cx| {
            browser.request_thumb(lab.dir.join("a.mp4"), stamp_of(&lab.dir.join("a.mp4")), cx);
            browser.request_thumb(lab.dir.join("b.mp4"), stamp_of(&lab.dir.join("b.mp4")), cx);
            assert!(icons::is_thumbable("a.mp4"));
        });
        app.run_until_parked();
        window.update(|browser, _, _| {
            assert!(browser.thumbs.contains_key(&lab.dir.join("a.mp4")));
            assert!(browser.thumbs.contains_key(&lab.dir.join("b.mp4")));
            let bytes = browser.thumbs[&lab.dir.join("a.mp4")]
                .image
                .as_bytes(0)
                .unwrap();
            assert!(bytes.iter().any(|b| *b != 0));
        });
    }
}
