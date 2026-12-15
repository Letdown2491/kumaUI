//! Checksums in the details pane (#122): hashing the selected file in
//! the background with progress and cancel, copying the value, and
//! comparing it with one the user pastes.

use super::*;
use sha2::Digest as _;

/// The algorithms a checksum can use. A pasted value names its own by
/// its length, so no picker is needed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Algo {
    Md5,
    Sha1,
    Sha256,
    Sha512,
}

impl Algo {
    pub(super) fn label(self) -> &'static str {
        match self {
            Algo::Md5 => "MD5",
            Algo::Sha1 => "SHA-1",
            Algo::Sha256 => "SHA-256",
            Algo::Sha512 => "SHA-512",
        }
    }

    /// The algorithm whose hex digest has this many characters.
    fn from_hex_len(len: usize) -> Option<Self> {
        match len {
            32 => Some(Algo::Md5),
            40 => Some(Algo::Sha1),
            64 => Some(Algo::Sha256),
            128 => Some(Algo::Sha512),
            _ => None,
        }
    }
}

/// Read the checksum out of pasted text, lowercased. Takes the first
/// word that is a whole hex digest, so a `sha256sum` line ("<hex>
/// <name>") or a BSD-style one ("SHA256 (name) = <hex>") works as
/// pasted. Failing that, the whole text with its spaces removed, for a
/// value printed in groups.
pub(super) fn parse_expected(text: &str) -> Option<(Algo, String)> {
    let digest = |word: &str| {
        let algo = Algo::from_hex_len(word.len())?;
        word.chars()
            .all(|c| c.is_ascii_hexdigit())
            .then(|| (algo, word.to_ascii_lowercase()))
    };
    text.split_whitespace()
        .find_map(digest)
        .or_else(|| digest(&text.split_whitespace().collect::<String>()))
}

enum Hasher {
    Md5(md5::Md5),
    Sha1(sha1_smol::Sha1),
    Sha256(sha2::Sha256),
    Sha512(sha2::Sha512),
}

impl Hasher {
    fn new(algo: Algo) -> Self {
        match algo {
            Algo::Md5 => Hasher::Md5(md5::Md5::new()),
            Algo::Sha1 => Hasher::Sha1(sha1_smol::Sha1::new()),
            Algo::Sha256 => Hasher::Sha256(sha2::Sha256::new()),
            Algo::Sha512 => Hasher::Sha512(sha2::Sha512::new()),
        }
    }

    fn update(&mut self, bytes: &[u8]) {
        match self {
            Hasher::Md5(h) => h.update(bytes),
            Hasher::Sha1(h) => h.update(bytes),
            Hasher::Sha256(h) => h.update(bytes),
            Hasher::Sha512(h) => h.update(bytes),
        }
    }

    fn hex(self) -> String {
        let bytes: Vec<u8> = match self {
            Hasher::Md5(h) => h.finalize().to_vec(),
            Hasher::Sha1(h) => h.digest().bytes().to_vec(),
            Hasher::Sha256(h) => h.finalize().to_vec(),
            Hasher::Sha512(h) => h.finalize().to_vec(),
        };
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }
}

/// The read size: big enough that a multi-GiB file is a few thousand
/// reads, small enough that memory stays flat and a cancel lands fast.
const SUM_CHUNK: usize = 1 << 20;

/// Hash a file a chunk at a time, adding to `read` as it goes and
/// stopping between chunks when `cancel` is set.
pub(super) fn hash_file(
    path: &Path,
    algo: Algo,
    read: &AtomicU64,
    cancel: &AtomicBool,
) -> io::Result<String> {
    // opened without blocking and checked before any read: a named
    // pipe would block the open itself, where Cancel can't reach, and a
    // device such as /dev/zero would never end
    let mut file = {
        use std::os::unix::fs::OpenOptionsExt as _;
        fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(path)?
    };
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "only a regular file has a checksum",
        ));
    }
    let mut buf = vec![0u8; SUM_CHUNK];
    let mut hasher = Hasher::new(algo);
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(cancel_err());
        }
        let n = match file.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        };
        hasher.update(&buf[..n]);
        read.fetch_add(n as u64, Ordering::Relaxed);
    }
    Ok(hasher.hex())
}

/// The checksum of the file in the details pane.
pub(super) struct Checksum {
    pub(super) algo: Algo,
    pub(super) job: SumJob,
}

pub(super) enum SumJob {
    Running {
        read: Arc<AtomicU64>,
        total: u64,
        cancel: Arc<AtomicBool>,
    },
    Done(String),
    Failed(String),
}

/// What the compare field says about the value it holds.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Verdict {
    Matches,
    Differs,
}

impl Browser {
    /// The file the details pane shows, if a checksum makes sense for
    /// it: a regular file, not a folder, and not a trash row (whose
    /// path names where the file used to be).
    fn checksum_target(&self) -> Option<&Entry> {
        if matches!(self.tab().source, Source::Trash) {
            return None;
        }
        self.tab()
            .cursor
            .and_then(|ix| self.tab().entries.get(ix))
            .filter(|entry| !entry.is_dir)
    }

    /// Hash the details pane's file in the background.
    pub(super) fn compute_checksum(&mut self, algo: Algo, cx: &mut Context<Self>) {
        let Some(path) = self.checksum_target().map(|entry| entry.path.clone()) else {
            return;
        };
        self.cancel_checksum();
        self.sum_for = Some(path.clone());
        let total = fs::metadata(&path).map(|meta| meta.len()).unwrap_or(0);
        let read = Arc::new(AtomicU64::new(0));
        let cancel = Arc::new(AtomicBool::new(false));
        self.checksum = Some(Checksum {
            algo,
            job: SumJob::Running {
                read: read.clone(),
                total,
                cancel: cancel.clone(),
            },
        });
        cx.notify();
        // the progress line moves while the read runs
        let tick_cancel = cancel.clone();
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(200))
                    .await;
                let running = this.update(cx, |this, cx| {
                    let running = this.checksum.as_ref().is_some_and(|sum| {
                        matches!(&sum.job, SumJob::Running { cancel, .. } if Arc::ptr_eq(cancel, &tick_cancel))
                    });
                    if running {
                        cx.notify();
                    }
                    running
                });
                if !matches!(running, Ok(true)) {
                    return;
                }
            }
        })
        .detach();
        cx.spawn(async move |this, cx| {
            let job_read = read.clone();
            let job_cancel = cancel.clone();
            let result = cx
                .background_spawn(async move { hash_file(&path, algo, &job_read, &job_cancel) })
                .await;
            let _ = this.update(cx, |this, cx| {
                // only the run still on show may land: a cancel or a
                // newer run replaced it
                let Some(sum) = this.checksum.as_mut() else {
                    return;
                };
                let current = matches!(&sum.job, SumJob::Running { cancel: c, .. } if Arc::ptr_eq(c, &cancel));
                if !current {
                    return;
                }
                sum.job = match result {
                    Ok(hex) => SumJob::Done(hex),
                    Err(err) => SumJob::Failed(format!("could not read the file: {err}")),
                };
                cx.notify();
            });
        })
        .detach();
    }

    /// Stop a running checksum and forget it.
    pub(super) fn cancel_checksum(&mut self) {
        if let Some(Checksum {
            job: SumJob::Running { cancel, .. },
            ..
        }) = &self.checksum
        {
            cancel.store(true, Ordering::Relaxed);
        }
        self.checksum = None;
    }

    /// Drop the checksum and the compare field when the details pane
    /// moves to another file, cancelling a running read. Runs at the
    /// head of every draw, like the pane's video slot.
    pub(super) fn sync_checksum(&mut self) {
        let shown = self.checksum_target().map(|entry| entry.path.clone());
        if shown != self.sum_for {
            self.cancel_checksum();
            self.sum_field = input::Field::default();
            self.sum_editing = false;
            self.sum_for = shown;
        }
    }

    /// The compare field took a value: when it names a different
    /// algorithm than the one on show, or nothing is hashed yet, hash
    /// with that one, so pasting first works.
    pub(super) fn sum_field_changed(&mut self, cx: &mut Context<Self>) {
        let Some((algo, _)) = parse_expected(self.sum_field.text()) else {
            return;
        };
        let have = self.checksum.as_ref().map(|sum| sum.algo);
        let failed = matches!(
            self.checksum.as_ref().map(|sum| &sum.job),
            Some(SumJob::Failed(_))
        );
        if have != Some(algo) || failed {
            self.compute_checksum(algo, cx);
        }
    }

    /// Match or no match, once the field holds a value and the file's
    /// checksum in the same algorithm is done.
    pub(super) fn checksum_verdict(&self) -> Option<Verdict> {
        let (algo, expected) = parse_expected(self.sum_field.text())?;
        let sum = self.checksum.as_ref().filter(|sum| sum.algo == algo)?;
        let SumJob::Done(hex) = &sum.job else {
            return None;
        };
        Some(if *hex == expected {
            Verdict::Matches
        } else {
            Verdict::Differs
        })
    }

    /// The details pane's checksum section, for a file it makes sense
    /// for.
    /// The checksum as two rows of the details list (#122): the value,
    /// with its action beside it, and the field to compare against.
    pub(super) fn checksum_rows(&self, cx: &mut Context<Self>) -> Vec<Div> {
        if self.checksum_target().is_none() {
            return Vec::new();
        }
        let button = |id: &'static str, primary: bool| {
            div()
                .id(id)
                .min_w_0()
                .truncate()
                .px_2()
                .rounded_sm()
                .border_1()
                .border_color(theme::border())
                .bg(if primary {
                    theme::row_selected()
                } else {
                    theme::row()
                })
                .text_size(px(12.))
                .text_color(theme::text())
                .cursor_pointer()
                .hover(|this| this.bg(theme::row_hover()))
        };

        let value: Div = match &self.checksum {
            None => div().flex().child(
                button("sum-compute", true)
                    .on_click(cx.listener(|this, _, _, cx| this.compute_checksum(Algo::Sha256, cx)))
                    .child("Compute SHA-256"),
            ),
            Some(Checksum {
                algo,
                job: SumJob::Running { read, total, .. },
                ..
            }) => {
                let read = read.load(Ordering::Relaxed);
                let fraction = if *total == 0 {
                    0.
                } else {
                    (read as f32 / *total as f32).min(1.)
                };
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(div().flex_1().min_w_0().truncate().child(format!(
                                "{} · {}%",
                                algo.label(),
                                (fraction * 100.) as u32
                            )))
                            .child(
                                button("sum-cancel", false)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.cancel_checksum();
                                        cx.notify();
                                    }))
                                    .child("Cancel"),
                            ),
                    )
                    .child(
                        div().h(px(4.)).rounded_sm().bg(theme::row()).child(
                            div()
                                .h(px(4.))
                                .w(relative(fraction))
                                .rounded_sm()
                                .bg(theme::accent()),
                        ),
                    )
            }
            Some(Checksum {
                algo,
                job: SumJob::Done(hex),
                ..
            }) => {
                let copy = hex.clone();
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .debug_selector(|| "sum-value".into())
                            .child(
                                div()
                                    .flex()
                                    .gap_1p5()
                                    .child(
                                        div()
                                            .flex_none()
                                            .text_color(theme::text_dim())
                                            .child(algo.label()),
                                    )
                                    .child(
                                        div()
                                            .min_w_0()
                                            .truncate()
                                            .font_family("monospace")
                                            .text_size(px(12.))
                                            .child(short_hex(hex)),
                                    ),
                            ),
                    )
                    .child(
                        button("sum-copy", false)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()));
                                this.status = "checksum copied".into();
                                cx.notify();
                            }))
                            .child("Copy"),
                    )
            }
            Some(Checksum {
                job: SumJob::Failed(err),
                ..
            }) => div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_color(theme::error())
                        .child(err.clone()),
                )
                .child(
                    button("sum-retry", false)
                        .on_click(cx.listener(|this, _, _, cx| {
                            let algo = this.checksum.as_ref().map_or(Algo::Sha256, |s| s.algo);
                            this.compute_checksum(algo, cx)
                        }))
                        .child("Try again"),
                ),
        };

        let verdict = self.checksum_verdict();
        let field = div()
            .id("sum-compare")
            .debug_selector(|| "sum-compare".into())
            .flex()
            .items_center()
            .h(px(24.))
            .px_2()
            .rounded_sm()
            .border_1()
            .border_color(match verdict {
                Some(Verdict::Matches) => theme::accent(),
                Some(Verdict::Differs) => theme::error(),
                None if self.sum_editing => theme::accent(),
                None => theme::border(),
            })
            .bg(theme::bg())
            .overflow_hidden()
            .font_family("monospace")
            .text_size(px(12.))
            .text_color(theme::text())
            .cursor_text()
            .on_click(cx.listener(|this, _, _, cx| {
                this.sum_editing = true;
                cx.notify();
            }))
            .relative()
            .children(self.ime_anchor(ime::ImeTarget::Checksum, cx))
            .children(input::field_children(
                &self.sum_field,
                false,
                self.sum_editing,
                "Paste a checksum",
            ));
        let verdict_line = verdict.map(|verdict| {
            let (color, text) = match verdict {
                Verdict::Matches => (theme::accent(), "✓ Matches"),
                Verdict::Differs => (theme::error(), "✕ Doesn't match"),
            };
            div()
                .text_color(color)
                .font_weight(FontWeight::SEMIBOLD)
                .child(text)
        });

        let mut rows = vec![row_with("checksum", value)];
        // compare only once there is something to compare with: while
        // hashing, or done. A pasted value in another algorithm then
        // recomputes in that one (see sum_field_changed)
        if matches!(
            self.checksum.as_ref().map(|sum| &sum.job),
            Some(SumJob::Running { .. } | SumJob::Done(_))
        ) {
            rows.push(row_with(
                "compare",
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(field)
                    .children(verdict_line),
            ));
        }
        rows
    }
}

/// A long hash, shortened in the middle for the row: the full value
/// is what Copy puts on the clipboard and what Compare checks.
pub(super) fn short_hex(hex: &str) -> String {
    if hex.len() <= 24 {
        return hex.to_string();
    }
    format!("{}…{}", &hex[..12], &hex[hex.len() - 8..])
}

/// A details row whose value is an element, not text: the label column
/// matches `prop_row`'s.
fn row_with(label: &str, value: Div) -> Div {
    div()
        .flex()
        .gap_3()
        .child(
            div()
                .w(px(LABEL_W))
                .flex_none()
                .text_color(theme::text_dim())
                .child(label.to_string()),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .text_color(theme::text())
                .child(value),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_hash_shortens_in_the_middle() {
        let sha = "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08";
        assert_eq!(short_hex(sha), "9f86d081884c…b0f00a08");
        assert_eq!(short_hex("d41d8cd9"), "d41d8cd9");
    }

    #[test]
    fn pasted_values_name_their_algorithm() {
        let sha256 = "9F86D081884C7D659A2FEAA0C55AD015A3BF4F1B2B0B822CD15D6C15B0F00A08";
        assert_eq!(
            parse_expected(sha256),
            Some((Algo::Sha256, sha256.to_ascii_lowercase()))
        );
        // a sha256sum line and a BSD-style line
        let line = format!("{sha256}  kumaos.iso");
        assert_eq!(parse_expected(&line).map(|(a, _)| a), Some(Algo::Sha256));
        let bsd = format!("SHA256 (kumaos.iso) = {sha256}");
        assert_eq!(parse_expected(&bsd).map(|(a, _)| a), Some(Algo::Sha256));
        // printed in groups
        assert_eq!(
            parse_expected("d41d8cd9 8f00b204 e9800998 ecf8427e"),
            Some((Algo::Md5, "d41d8cd98f00b204e9800998ecf8427e".into()))
        );
        assert_eq!(
            parse_expected("da39a3ee5e6b4b0d3255bfef95601890afd80709").map(|(a, _)| a),
            Some(Algo::Sha1)
        );
        assert_eq!(
            parse_expected(&"a".repeat(128)).map(|(a, _)| a),
            Some(Algo::Sha512)
        );
        // not a checksum
        assert_eq!(parse_expected("hello"), None);
        assert_eq!(parse_expected(&"g".repeat(64)), None);
        assert_eq!(parse_expected(""), None);
    }

    #[test]
    fn hashes_match_the_known_values() {
        let dir = test_dir("checksum-known");
        let file = dir.join("abc.txt");
        fs::write(&file, "abc").unwrap();
        let read = AtomicU64::new(0);
        let go = AtomicBool::new(false);
        let hash = |algo| hash_file(&file, algo, &read, &go).unwrap();
        assert_eq!(hash(Algo::Md5), "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(hash(Algo::Sha1), "a9993e364706816aba3e25717850c26c9cd0d89d");
        assert_eq!(
            hash(Algo::Sha256),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            hash(Algo::Sha512),
            "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f"
        );
        assert_eq!(
            read.load(Ordering::Relaxed),
            12,
            "four reads of three bytes"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_cancelled_hash_stops() {
        let dir = test_dir("checksum-cancel");
        let file = dir.join("big.bin");
        fs::write(&file, vec![0u8; 3 * SUM_CHUNK]).unwrap();
        let read = AtomicU64::new(0);
        let cancel = AtomicBool::new(true);
        let err = hash_file(&file, Algo::Sha256, &read, &cancel).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::Interrupted);
        assert_eq!(read.load(Ordering::Relaxed), 0);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_pipe_or_device_is_refused_at_once() {
        let dir = test_dir("checksum-fifo");
        let fifo = dir.join("pipe");
        let name = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: mkfifo reads the NUL-terminated path it is given
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        let read = AtomicU64::new(0);
        let go = AtomicBool::new(false);
        // with no writer, a blocking open would never return
        let err = hash_file(&fifo, Algo::Sha256, &read, &go).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        let err = hash_file(Path::new("/dev/zero"), Algo::Sha256, &read, &go).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        assert_eq!(read.load(Ordering::Relaxed), 0);
        let _ = fs::remove_dir_all(&dir);
    }

    /// The whole flow in a real browser: compute, then a pasted value
    /// compares; another file in the pane drops it all.
    #[test]
    fn compute_then_compare_then_move_on() {
        let lab = Lab::new("checksum-flow");
        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(icons::Assets),
        );
        let mut window = open_browser(&mut app, &lab.dir);
        let a = lab.dir.join("a.txt");
        window.update(|browser, _, cx| {
            let ix = browser
                .tab()
                .entries
                .iter()
                .position(|e| e.path == a)
                .unwrap();
            browser.tab_mut().cursor = Some(ix);
            assert_eq!(
                browser.checksum_rows(cx).len(),
                1,
                "no compare row before a checksum"
            );
            browser.compute_checksum(Algo::Sha256, cx);
        });
        app.run_until_parked();
        let want = "0".repeat(64);
        window.update(|browser, _, cx| {
            let Some(Checksum {
                job: SumJob::Done(hex),
                ..
            }) = &browser.checksum
            else {
                panic!("the checksum landed");
            };
            let hex = hex.clone();
            assert_eq!(hex.len(), 64);
            assert_eq!(
                browser.checksum_rows(cx).len(),
                2,
                "the compare row once it is done"
            );
            assert_ne!(hex, want);
            browser.sum_field = input::Field::new(hex.to_ascii_uppercase());
            browser.sum_field_changed(cx);
            assert_eq!(browser.checksum_verdict(), Some(Verdict::Matches));
            browser.sum_field = input::Field::new(want.clone());
            assert_eq!(browser.checksum_verdict(), Some(Verdict::Differs));
            // an MD5 pasted over a SHA-256 result hashes again with MD5
            browser.sum_field = input::Field::new("d41d8cd98f00b204e9800998ecf8427e");
            browser.sum_field_changed(cx);
            assert!(matches!(
                browser.checksum.as_ref().map(|s| (s.algo, &s.job)),
                Some((Algo::Md5, SumJob::Running { .. }))
            ));
        });
        app.run_until_parked();
        window.update(|browser, _, _| {
            assert_eq!(browser.checksum_verdict(), Some(Verdict::Differs));
            // another file in the pane: everything goes
            let b = lab.dir.join("b.txt");
            let ix = browser
                .tab()
                .entries
                .iter()
                .position(|e| e.path == b)
                .unwrap();
            browser.tab_mut().cursor = Some(ix);
            browser.sync_checksum();
            assert!(browser.checksum.is_none());
            assert!(browser.sum_field.text().is_empty());
        });
    }
}
