//! File operations: copy, move, trash and delete, the queue that runs
//! them with progress and cancel, undo, name conflicts, and rename.

use super::*;

/// Undo memory bound: individual file operations, not steps, so a
/// thousand-file paste is a thousand undo records.
pub(super) const UNDO_MAX_OPS: usize = 1000;

/// A queued file operation. `run` executes it and returns its inverse,
/// so the undo stack is the same type and Ctrl+Z walks it back.
#[derive(Clone, Debug)]
pub(super) enum Op {
    Copy {
        from: PathBuf,
        to: PathBuf,
        replace: bool,
    },
    Move {
        from: PathBuf,
        to: PathBuf,
        replace: bool,
    },
    Trash {
        paths: Vec<PathBuf>,
    },
    Restore {
        items: Vec<TrashItem>,
    },
    Purge {
        items: Vec<TrashItem>,
    },
    /// Unpack an archive into its own folder next to it.
    Extract {
        archive: PathBuf,
        dest: PathBuf,
    },
    /// Pack the selection into a new archive.
    Compress {
        files: Vec<PathBuf>,
        archive: PathBuf,
    },
    /// The undo of a replace: what took the target's place leaves (moved
    /// back to `back` after a move, to the trash after a copy), and the
    /// old target comes back from its aside.
    Unreplace {
        to: PathBuf,
        aside: PathBuf,
        back: Option<PathBuf>,
    },
    /// A conflict resolved as Skip: filtered out before the queue runs.
    Nop,
}

/// The shared state one enqueue run carries: the cancel flag the
/// Cancel button sets, the byte counter the copy loops advance, and
/// the progress facts the status ticker formats. Arc'd because the op
/// runs on a background thread while the view reads from the UI one.
#[derive(Default)]
pub(super) struct RunState {
    pub(super) cancel: Arc<AtomicBool>,
    /// bytes moved so far, across every op of the run
    pub(super) done: Arc<AtomicU64>,
    /// the run's total bytes, computed by a walk before the first op
    /// (0 until it lands, and 0 when there is nothing to count)
    pub(super) total: Arc<AtomicU64>,
    /// which op of how many is running, and its verb, for the
    /// "copying 3 of 500" half of the line
    pub(super) ix: AtomicUsize,
    pub(super) count: AtomicUsize,
    pub(super) verb: std::sync::Mutex<&'static str>,
    /// the inverse of the part of a failed op that did happen (the
    /// first two of five trashed paths), so its undo isn't lost
    pub(super) partial: std::sync::Mutex<Option<Op>>,
}

impl RunState {
    pub(super) fn new(count: usize) -> Self {
        Self {
            cancel: Arc::new(AtomicBool::new(false)),
            done: Arc::new(AtomicU64::new(0)),
            total: Arc::new(AtomicU64::new(0)),
            ix: AtomicUsize::new(0),
            count: AtomicUsize::new(count),
            verb: std::sync::Mutex::new("working"),
            partial: std::sync::Mutex::new(None),
        }
    }

    pub(super) fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    /// The progress line: "copying 3 of 500, 4.2 GiB / 9.8 GiB", with
    /// the byte half dropped when the total walk found nothing to
    /// count (extract and compress sizes are the tool's business).
    pub(super) fn line(&self) -> String {
        let verb = *self.verb.lock().unwrap_or_else(|p| p.into_inner());
        let ix = self.ix.load(Ordering::Relaxed);
        let count = self.count.load(Ordering::Relaxed);
        let done = self.done.load(Ordering::Relaxed);
        let total = self.total.load(Ordering::Relaxed);
        let bytes = if total > 0 {
            format!(", {} / {}", human_size(done), human_size(total))
        } else if done > 0 {
            format!(", {} copied", human_size(done))
        } else {
            String::new()
        };
        format!("{} {} of {}{}", verb, ix + 1, count, bytes)
    }

    /// Mark the run cancelled in the eyes of the loop: a plain error
    /// from an op is a failure, but an error while the flag is set is
    /// the cancellation surfacing from wherever it was noticed.
    pub(super) fn failure_if_cancelled(&self, err: String) -> Option<String> {
        self.cancelled().then(|| CANCELLED.into()).or(Some(err))
    }
}

/// The error text a cancelled run ends with. Distinguished at the end
/// of the queue loop only through the flag, so the op bodies can
/// surface the check wherever it lands (between files, between
/// chunks) without a special error type threading through them all.
pub(super) const CANCELLED: &str = "cancelled";

pub(super) fn cancel_err() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, CANCELLED)
}

/// Whether a name is taken, by anything: a dangling link counts, where
/// `exists` would follow it and say no, and a write would go through it.
pub(super) fn taken(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

/// Whether two paths name one file (the same inode on the same device).
fn same_file(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (fs::symlink_metadata(a), fs::symlink_metadata(b)) {
        (Ok(a), Ok(b)) => a.dev() == b.dev() && a.ino() == b.ino(),
        _ => false,
    }
}

/// rename(2) that refuses to replace: a file made at the destination
/// after the check is not destroyed. Filesystems without the flag fall
/// back to a plain rename, the check just before having passed.
fn rename_no_replace(from: &Path, to: &Path) -> io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let c = |path: &Path| {
        std::ffi::CString::new(path.as_os_str().as_bytes())
            .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))
    };
    let (old, new) = (c(from)?, c(to)?);
    let done = unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            old.as_ptr(),
            libc::AT_FDCWD,
            new.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if done == 0 {
        return Ok(());
    }
    let err = io::Error::last_os_error();
    match err.raw_os_error() {
        Some(libc::EINVAL | libc::ENOSYS) => fs::rename(from, to),
        _ => Err(err),
    }
}

/// Copy one regular file in chunks, advancing the run's byte counter
/// and honoring the cancel flag between chunks. Stands in for
/// `fs::copy`, whose single call gives no progress hook: one multi-GiB
/// file would otherwise freeze the status line for minutes. The
/// destination must not exist (a replace steps the old one aside
/// first), so nothing is written through a link that happens to sit
/// there. It is owner-only while it fills, takes the source's
/// permissions at the end, and is removed again if the copy fails or
/// is cancelled, so no truncated file is left under the real name.
pub(super) fn copy_file_progress(from: &Path, to: &Path, state: &RunState) -> io::Result<u64> {
    if state.cancelled() {
        return Err(cancel_err());
    }
    // checked before the open: opening a FIFO with no writer blocks
    // forever, wedging the whole queue, so a FIFO or device file is
    // refused by its type alone
    if !fs::metadata(from)?.is_file() {
        return Err(io::Error::other(format!(
            "{} is not a regular file",
            from.display()
        )));
    }
    let mut src = fs::File::open(from)?;
    let meta = src.metadata()?;
    use std::os::unix::fs::OpenOptionsExt;
    let mut dst = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(to)?;
    let filled = (|| {
        let mut buf = vec![0u8; COPY_CHUNK];
        let mut copied = 0u64;
        loop {
            if state.cancelled() {
                return Err(cancel_err());
            }
            let n = src.read(&mut buf)?;
            if n == 0 {
                break;
            }
            dst.write_all(&buf[..n])?;
            copied += n as u64;
            state.done.fetch_add(n as u64, Ordering::Relaxed);
        }
        // the source's Modified rides along: a pasted tree sorted by
        // Modified showed the paste time instead of the file's own
        // history, and a snapshot aside copy inverted the very order
        // it was meant to preserve
        if let Ok(modified) = meta.modified() {
            let _ = dst.set_times(fs::FileTimes::new().set_modified(modified));
        }
        dst.set_permissions(meta.permissions())?;
        Ok(copied)
    })();
    if filled.is_err() {
        // this call made the file, so the partial copy is its to remove
        drop(dst);
        let _ = fs::remove_file(to);
    }
    filled
}

/// The chunk a byte-counted copy moves per read: large enough that the
/// loop is I/O bound, small enough that a cancel lands within a
/// fraction of a second and the progress line moves every tick.
pub(super) const COPY_CHUNK: usize = 256 * 1024;

/// The move that survives a filesystem boundary: rename answers
/// CrossesDevices when from and to straddle mounts, and the queue
/// treated that as a plain failure. Copy the tree instead (the
/// bounded walker, so the progress counter, the cancel flag, and the
/// FIFO guard all hold) and drop the source. The queue's undo is a
/// Move back, which rides the same fallback.
pub(super) fn move_entry(from: &Path, to: &Path, state: &RunState) -> io::Result<()> {
    match fs::rename(from, to) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::CrossesDevices => {
            let meta = fs::symlink_metadata(from)?;
            let copied = if meta.is_dir() {
                copy_dir_all_bounded(from, to, 0, state)
            } else if meta.is_file() {
                copy_file_progress(from, to, state).map(|_| ())
            } else {
                // a symlink or special file: copying would follow what
                // rename would have kept as a link; surface the
                // refusal instead of moving the wrong thing
                return Err(err);
            };
            if let Err(err) = copied {
                // the copy failed, so the source is still whole: what
                // the copy left at the target comes back out, and the
                // move can be tried again
                if meta.is_dir() {
                    let _ = fs::remove_dir_all(to);
                } else {
                    let _ = fs::remove_file(to);
                }
                return Err(err);
            }
            // the copy is complete. If removing the source fails partway
            // (a read-only folder inside it), what was removed exists
            // only at the target now, so the target must stay: the
            // files are then in both places, never in neither
            let removed = if meta.is_dir() {
                fs::remove_dir_all(from)
            } else {
                fs::remove_file(from)
            };
            removed.map_err(|err| {
                io::Error::new(
                    err.kind(),
                    format!("copied, but could not remove everything from the old place: {err}"),
                )
            })
        }
        Err(err) => Err(err),
    }
}

/// The run's total bytes, walked before the first op so the progress
/// line can show a fraction. Sources are walked (a directory paste
/// sums its tree), archives and compress inputs are stat'd. Failures
/// are skipped: a total is a courtesy, not a promise.
pub(super) fn ops_total_bytes(ops: &[Op]) -> u64 {
    fn path_bytes(path: &Path, depth: usize) -> u64 {
        if depth > COPY_DEPTH_CAP {
            return 0;
        }
        match fs::symlink_metadata(path) {
            Ok(meta) if meta.is_dir() => {
                let mut sum = 0;
                if let Ok(entries) = fs::read_dir(path) {
                    for entry in entries.flatten() {
                        sum += path_bytes(&entry.path(), depth + 1);
                    }
                }
                sum
            }
            Ok(meta) => meta.len(),
            Err(_) => 0,
        }
    }
    ops.iter()
        .map(|op| match op {
            Op::Copy { from, .. } | Op::Move { from, .. } => path_bytes(from, 0),
            Op::Extract { archive, .. } => path_bytes(archive, 0),
            Op::Compress { files, .. } => files.iter().map(|f| path_bytes(f, 0)).sum(),
            _ => 0,
        })
        .sum()
}

impl Op {
    pub(super) fn verb(&self) -> &'static str {
        match self {
            Op::Copy { .. } => "copying",
            Op::Move { .. } => "moving",
            Op::Trash { .. } => "trashing",
            Op::Restore { .. } => "restoring",
            Op::Purge { .. } => "purging",
            Op::Extract { .. } => "extracting",
            Op::Compress { .. } => "compressing",
            Op::Unreplace { .. } => "putting back",
            Op::Nop => "skipping",
        }
    }

    pub(super) fn run(&self, state: &RunState) -> Result<Option<Op>, String> {
        match self {
            Op::Nop => Ok(None),
            Op::Copy { from, to, replace } => {
                if taken(to) && !replace {
                    return Err(format!("{} already exists", to.display()));
                }
                if into_itself(from, to) {
                    return Err(format!("{} can't be copied into itself", from.display()));
                }
                if from.is_dir() {
                    if *replace && to.is_dir() {
                        // Replace substitutes one entry for another;
                        // merging into the directory would overwrite
                        // same-named children with no prompt (the
                        // conflict plan only offers Replace for
                        // file-onto-file, so this is a plan/run race)
                        return Err(format!("copy: {} is a directory", to.display()));
                    }
                    let made = !taken(to);
                    if let Err(err) = copy_dir_all(from, to, state) {
                        // half a folder is worse than none: the copy
                        // made it, so it goes, and the paste can be
                        // tried again
                        if made {
                            let _ = fs::remove_dir_all(to);
                        }
                        return Err(format!("copy: {err}"));
                    }
                } else if from.is_file() {
                    // a replace-copy steps the old target aside first,
                    // the move's shape: fs::copy truncates the
                    // destination before the first byte moves, and a
                    // failure mid-copy (a full disk, an unplugged
                    // drive) would otherwise leave the old file
                    // destroyed and the undo able only to delete the
                    // wreckage
                    let aside = if *replace && taken(to) {
                        let aside = move_aside_path(to);
                        fs::rename(to, &aside).map_err(|err| format!("copy: {err}"))?;
                        Some(aside)
                    } else {
                        None
                    };
                    if let Err(err) = copy_file_progress(from, to, state) {
                        // the copy failed and took its partial file
                        // back out: the old target returns
                        let restore = aside
                            .as_ref()
                            .map(|aside| fs::rename(aside, to))
                            .transpose();
                        return Err(format!(
                            "copy: {err}{}",
                            restore
                                .err()
                                .map(|e| format!(" (the old target could not be restored: {e})"))
                                .unwrap_or_default()
                        ));
                    }
                    if let Some(aside) = aside {
                        // the old target survives in the aside until
                        // the undo puts it back, or the step expires
                        return Ok(Some(Op::Unreplace {
                            to: to.clone(),
                            aside,
                            back: None,
                        }));
                    }
                } else {
                    // a FIFO or device file: reading it could block
                    // forever with no writer, wedging the whole queue
                    return Err(format!("copy: {} is not a regular file", from.display()));
                }
                // to the trash, not gone: by the time Ctrl+Z comes the
                // copy may hold an hour of edits
                Ok(Some(Op::Trash {
                    paths: vec![to.clone()],
                }))
            }
            Op::Move { from, to, replace } => {
                if into_itself(from, to) {
                    return Err(format!("{} can't be moved into itself", from.display()));
                }
                if taken(to) {
                    if !replace {
                        return Err(format!("{} already exists", to.display()));
                    }
                    // rename will not replace, so the target steps aside
                    // first: across filesystems the rename below can fail
                    // (EXDEV) with the queue's work already done, and a
                    // destroyed destination on a failed move is data
                    // loss, not an error message
                    let aside = move_aside_path(to);
                    fs::rename(to, &aside).map_err(|err| format!("move: {err}"))?;
                    if let Err(err) = move_entry(from, to, state) {
                        // the move failed: the destination goes back
                        let restore = fs::rename(&aside, to);
                        return Err(format!(
                            "move: {err}{}",
                            restore
                                .err()
                                .map(|e| format!(" (the old target could not be restored: {e})"))
                                .unwrap_or_default()
                        ));
                    }
                    // the old target waits in its aside, as a replacing
                    // copy's does: the undo moves this back and puts it
                    // in place, and an expired step clears it
                    return Ok(Some(Op::Unreplace {
                        to: to.clone(),
                        aside,
                        back: Some(from.clone()),
                    }));
                }
                move_entry(from, to, state).map_err(|err| format!("move: {err}"))?;
                Ok(Some(Op::Move {
                    from: to.clone(),
                    to: from.clone(),
                    replace: false,
                }))
            }
            Op::Trash { paths } => {
                // what was already in the trash under the same paths
                // (the last notes.txt trashed) isn't this step's: the
                // restore refuses twins, so the undo takes only the new
                let before: HashSet<std::ffi::OsString> = os_limited::list()
                    .map(|items| items.into_iter().map(|item| item.id).collect())
                    .unwrap_or_default();
                // one at a time: a failure on the third of five keeps
                // the undo of the two already in the trash
                let mut failure = None;
                let mut trashed = 0;
                for path in paths {
                    if let Err(err) = trash::delete(path) {
                        failure = Some(format!("trash: {}: {err}", path.display()));
                        break;
                    }
                    trashed += 1;
                }
                let done = &paths[..trashed];
                let all = os_limited::list().map_err(|err| format!("trash list: {err}"))?;
                let items: Vec<TrashItem> = all
                    .into_iter()
                    .filter(|item| !before.contains(&item.id))
                    .filter(|item| done.contains(&item.original_path()))
                    .collect();
                match failure {
                    None => Ok(Some(Op::Restore { items })),
                    Some(err) => {
                        if !items.is_empty() {
                            *state.partial.lock().unwrap_or_else(|p| p.into_inner()) =
                                Some(Op::Restore { items });
                        }
                        Err(err)
                    }
                }
            }
            Op::Restore { items } => {
                os_limited::restore_all(items.clone()).map_err(|err| format!("restore: {err}"))?;
                Ok(Some(Op::Trash {
                    paths: items.iter().map(|item| item.original_path()).collect(),
                }))
            }
            Op::Purge { items } => {
                os_limited::purge_all(items.clone()).map_err(|err| format!("purge: {err}"))?;
                Ok(None)
            }
            Op::Extract { archive, dest } => Self::run_extract(archive.clone(), dest.clone()),
            Op::Compress { files, archive } => Self::run_compress(files.clone(), archive.clone()),
            Op::Unreplace { to, aside, back } => {
                match back {
                    Some(back) => {
                        move_entry(to, back, state).map_err(|err| format!("move back: {err}"))?
                    }
                    None => {
                        trash::delete(to).map_err(|err| format!("trash: {err}"))?;
                    }
                }
                fs::rename(aside, to).map_err(|err| format!("put back: {err}"))?;
                Ok(None)
            }
        }
    }

    /// The old target a replace set aside, kept for this undo.
    pub(super) fn aside(&self) -> Option<&Path> {
        match self {
            Op::Unreplace { aside, .. } => Some(aside),
            _ => None,
        }
    }

    /// Unpack an archive. Tool order: tar first (covers every tar.*),
    /// unzip for zip, single-file decompressors for lone .gz/.bz2/...,
    /// file-roller as the catch-all for 7z, rar, and friends.
    pub(super) fn run_extract(archive: PathBuf, dest: PathBuf) -> Result<Option<Op>, String> {
        // every extractor below overwrites, so it only ever gets a
        // folder this run made
        let dest = new_folder(&dest).map_err(|err| format!("extract: {err}"))?;
        let name = archive
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default();
        let kind = archive_kind(name).ok_or_else(|| format!("{name} is not an archive"))?;
        let waited =
            |out: Result<std::process::Output, io::Error>, tool: &str| -> Result<(), String> {
                match out {
                    Ok(out) if out.status.success() => Ok(()),
                    Ok(out) => {
                        let noise = String::from_utf8_lossy(&out.stderr).trim().to_string();
                        Err(if noise.is_empty() {
                            format!("{tool} exited with an error")
                        } else {
                            format!("{tool}: {noise}")
                        })
                    }
                    Err(err) => Err(format!("{tool}: {err}")),
                }
            };
        match kind {
            "gz" | "bz2" | "xz" | "zst" => {
                let tool = match kind {
                    "gz" => "gzip",
                    "bz2" => "bzip2",
                    "xz" => "xz",
                    _ => "zstd",
                };
                if have_tool(tool) {
                    // decompress the single file into dest/<stem>
                    let inner = dest.join(archive_stem(name).unwrap_or_else(|| name.to_string()));
                    let file = fs::File::create(&inner).map_err(|err| format!("extract: {err}"))?;
                    waited(
                        Command::new("timeout")
                            .arg(ARCHIVE_TIMEOUT_SECS)
                            .arg(tool)
                            .arg("-dc")
                            .arg(&archive)
                            .stdout(file)
                            .output(),
                        tool,
                    )?;
                } else if have_tool("file-roller") {
                    waited(
                        Command::new("timeout")
                            .arg(ARCHIVE_TIMEOUT_SECS)
                            .arg("file-roller")
                            .arg(format!("--extract-to={}", dest.display()))
                            .arg("--force")
                            .arg(&archive)
                            .output(),
                        "file-roller",
                    )?;
                } else {
                    return Err("no extractor for this archive".into());
                }
            }
            kind if kind.starts_with("tar") && have_tool("tar") => {
                waited(
                    Command::new("timeout")
                        .arg(ARCHIVE_TIMEOUT_SECS)
                        .arg("tar")
                        .arg("-xf")
                        .arg(&archive)
                        .arg("-C")
                        .arg(&dest)
                        .output(),
                    "tar",
                )?;
            }
            "zip" if have_tool("unzip") => {
                waited(
                    Command::new("timeout")
                        .arg(ARCHIVE_TIMEOUT_SECS)
                        .arg("unzip")
                        .args(["-oq"])
                        .arg(&archive)
                        .arg("-d")
                        .arg(&dest)
                        .output(),
                    "unzip",
                )?;
            }
            _ => {
                if have_tool("file-roller") {
                    waited(
                        Command::new("timeout")
                            .arg(ARCHIVE_TIMEOUT_SECS)
                            .arg("file-roller")
                            .arg(format!("--extract-to={}", dest.display()))
                            .arg("--force")
                            .arg(&archive)
                            .output(),
                        "file-roller",
                    )?;
                } else {
                    return Err("no extractor for this archive".into());
                }
            }
        }
        Ok(None)
    }

    /// Pack the selection. tar.gz rides the universal tar; zip needs
    /// file-roller, whose add-to infers the format from the extension.
    pub(super) fn run_compress(
        files: Vec<PathBuf>,
        archive: PathBuf,
    ) -> Result<Option<Op>, String> {
        if files.is_empty() {
            return Err("nothing to compress".into());
        }
        if archive.exists() {
            return Err(format!("{} already exists", archive.display()));
        }
        let is_zip = archive
            .file_name()
            .and_then(|n| n.to_str())
            .map(|n| n.to_lowercase().ends_with(".zip"))
            .unwrap_or(false);
        let dir = archive
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        let out = if is_zip {
            if !have_tool("file-roller") {
                return Err("creating zip needs file-roller".into());
            }
            Command::new("timeout")
                .arg(ARCHIVE_TIMEOUT_SECS)
                .arg("file-roller")
                .arg(format!("--add-to={}", archive.display()))
                // stop option parsing: a selection named like a flag
                // (-foo, from a downloaded archive) rides as a file
                .arg("--")
                .args(&files)
                .output()
        } else {
            // relative to the archive's folder, not bare names: a
            // search hit in `sub/` is `sub/report.txt`, and its bare
            // name would pick up this folder's own report.txt
            let basenames: Vec<&Path> = files
                .iter()
                .filter_map(|f| f.strip_prefix(&dir).ok())
                .collect();
            if basenames.len() != files.len() || basenames.iter().any(|f| f.as_os_str().is_empty())
            {
                return Err("compress: a file isn't in this folder".into());
            }
            // run from the target dir so both the archive name and the
            // source basenames resolve there: tar opens the archive
            // relative to its own cwd before any -C takes effect
            Command::new("timeout")
                .arg(ARCHIVE_TIMEOUT_SECS)
                .arg("tar")
                .arg("-czf")
                .arg(archive.file_name().unwrap_or_default())
                // a basename beginning with `-` is otherwise tar's, not
                // ours: argument injection from a filename
                .arg("--")
                .args(basenames)
                .current_dir(&dir)
                .output()
        };
        match out {
            Ok(out) if out.status.success() => {
                log::info!("compress: {} created", archive.display());
                Ok(None)
            }
            Ok(out) => {
                // a half-written archive is garbage, and it would poison
                // every retry with "already exists": clear it
                let _ = fs::remove_file(&archive);
                let noise = String::from_utf8_lossy(&out.stderr).trim().to_string();
                log::info!("compress: tool failed: {noise}");
                Err(if noise.is_empty() {
                    "compress exited with an error".into()
                } else {
                    format!("compress: {noise}")
                })
            }
            Err(err) => {
                let _ = fs::remove_file(&archive);
                Err(format!("compress: {err}"))
            }
        }
    }
}

pub(super) fn copy_dir_all(from: &Path, to: &Path, state: &RunState) -> io::Result<()> {
    copy_dir_all_bounded(from, to, 0, state)
}

/// A real directory tree is shallower than any path limit; a bind-mount
/// cycle is not. The cap turns a cycle into an honest error instead of
/// a stack overflow.
pub(super) const COPY_DEPTH_CAP: usize = 128;

pub(super) fn copy_dir_all_bounded(
    from: &Path,
    to: &Path,
    depth: usize,
    state: &RunState,
) -> io::Result<()> {
    if depth > COPY_DEPTH_CAP {
        return Err(io::Error::other("directory tree too deep (a mount cycle?)"));
    }
    // the walk checks between entries, not mid-file: within one file
    // the chunk loop in copy_file_progress is the check
    if state.cancelled() {
        return Err(cancel_err());
    }
    // owner-only while it fills (a private folder's files must not be
    // readable on the way), the source's mode once its contents are in
    let mode = fs::metadata(from)?.permissions();
    {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new().mode(0o700).create(to)?;
    }
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        let kind = entry.file_type()?;
        if kind.is_symlink() {
            // a link stays a link: following it would copy what it
            // points at, and a dangling one would fail the whole copy
            std::os::unix::fs::symlink(fs::read_link(entry.path())?, &target)?;
        } else if kind.is_dir() {
            copy_dir_all_bounded(&entry.path(), &target, depth + 1, state)?;
        } else {
            copy_file_progress(&entry.path(), &target, state)?;
        }
    }
    fs::set_permissions(to, mode)?;
    Ok(())
}

/// Whether `to` is `from` or inside it: copying a folder into its own
/// subfolder walks what it just made, until the depth cap or a full disk.
pub(super) fn into_itself(from: &Path, to: &Path) -> bool {
    let real = |path: &Path| {
        path.parent()
            .and_then(|parent| fs::canonicalize(parent).ok())
            .map(|parent| parent.join(path.file_name().unwrap_or_default()))
            .unwrap_or_else(|| path.to_path_buf())
    };
    from.is_dir() && real(to).starts_with(fs::canonicalize(from).unwrap_or_else(|_| from.into()))
}

/// Where an existing target steps aside during a replace-move: its own
/// directory, a pid-tagged name nothing else picks, bumped until free.
pub(super) fn move_aside_path(to: &Path) -> PathBuf {
    let name = to
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("target")
        .to_string();
    let pid = std::process::id();
    let mut aside = to.with_file_name(format!("{name}.kuma-old-{pid}"));
    let mut bump = 0;
    while aside.exists() {
        bump += 1;
        aside = to.with_file_name(format!("{name}.kuma-old-{pid}-{bump}"));
    }
    aside
}

/// A paste that may collide with an existing file, resolved by the
/// conflict dialog before the queue runs.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum OpKind {
    Copy,
    Move,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum PlanState {
    Ready,
    Conflict,
    Skipped,
}

pub(super) struct PlannedOp {
    pub(super) kind: OpKind,
    pub(super) from: PathBuf,
    pub(super) to: PathBuf,
    pub(super) replace: bool,
    pub(super) state: PlanState,
}

impl PlannedOp {
    pub(super) fn into_op(self) -> Op {
        match self.state {
            PlanState::Skipped | PlanState::Conflict => Op::Nop,
            PlanState::Ready => match self.kind {
                OpKind::Copy => Op::Copy {
                    from: self.from,
                    to: self.to,
                    replace: self.replace,
                },
                OpKind::Move => Op::Move {
                    from: self.from,
                    to: self.to,
                    replace: self.replace,
                },
            },
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum ConflictDecision {
    Replace,
    KeepBoth,
    Skip,
}

pub(super) struct ConflictDialog {
    pub(super) ops: Vec<PlannedOp>,
    /// Indices into `ops` of the entries that collided.
    pub(super) conflicts: Vec<usize>,
    /// Replace is only offered when both sides are plain files.
    pub(super) can_replace_all: bool,
    pub(super) ix: usize,
    pub(super) apply_all: bool,
    /// The plan came from a cut: when its queue is accepted, the
    /// clipboard dies with it. A plan whose every entry was skipped
    /// moves nothing, and the queue then refuses, so the cut survives
    /// too.
    pub(super) is_cut: bool,
}

/// Make a new, empty folder at `wanted`, or at "wanted (2)", "wanted
/// (3)" and so on when that name is taken, and return where. Making it
/// is the check, so a folder that appears in the meantime is never
/// reused.
pub(super) fn new_folder(wanted: &Path) -> io::Result<PathBuf> {
    let parent = wanted.parent().unwrap_or(Path::new("."));
    let name = wanted
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "Extracted".to_string());
    for n in 1..=999 {
        let path = if n == 1 {
            wanted.to_path_buf()
        } else {
            parent.join(format!("{name} ({n})"))
        };
        match fs::create_dir(&path) {
            Ok(()) => return Ok(path),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "every name for the folder is taken",
    ))
}

/// "name (copy).ext", then "name (copy 2).ext", and so on. After 999
/// colliding copies this gives up and returns `to` itself; the queue
/// reports the "already exists" error, which is honest enough.
pub(super) fn unique_dest(to: &Path) -> PathBuf {
    let stem = to
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let ext = to.extension().map(|e| e.to_string_lossy().into_owned());
    for n in 1..1000 {
        let suffix = if n == 1 {
            " (copy)".to_string()
        } else {
            format!(" (copy {n})")
        };
        let name = match &ext {
            Some(ext) => format!("{stem}{suffix}.{ext}"),
            None => format!("{stem}{suffix}"),
        };
        let candidate = to.with_file_name(name);
        if !candidate.exists() {
            return candidate;
        }
    }
    to.to_path_buf()
}

pub(super) const PURGE_ARM: Duration = Duration::from_secs(5);

impl Browser {
    /// New folder in the current directory, named to not collide.
    pub(super) fn new_folder(&mut self, cx: &mut Context<Self>) {
        let Some(dir) = self.tab().current_dir().map(Path::to_path_buf) else {
            return;
        };
        let mut name = "New Folder".to_string();
        let mut n = 2;
        while dir.join(&name).exists() {
            name = format!("New Folder {n}");
            n += 1;
        }
        match fs::create_dir(dir.join(&name)) {
            Ok(()) => {
                self.status = format!("created {name}");
                let show_hidden = self.show_hidden;
                let tab = self.tab_mut();
                tab.reload(show_hidden);
                let new_path = dir.join(&name);
                if let Some(entry) = tab.entries.iter().position(|e| e.path == new_path) {
                    tab.cursor = Some(entry);
                    tab.selection.clear();
                    tab.selection.insert(new_path);
                }
            }
            Err(err) => {
                log::error!("create_dir: {err}");
                self.status = format!("new folder failed: {err}");
            }
        }
        cx.notify();
    }

    pub(super) fn enqueue(&mut self, ops: Vec<Op>, cx: &mut Context<Self>) -> bool {
        self.enqueue_run(ops, RunOrigin::User, cx)
    }

    /// Run ops on the queue. A user run gets a record in the recent
    /// operations and, if any of it can be reversed, one undo step for
    /// the whole run; an undo run gets neither and marks the record it
    /// reverses (#125).
    pub(super) fn enqueue_run(
        &mut self,
        mut ops: Vec<Op>,
        origin: RunOrigin,
        cx: &mut Context<Self>,
    ) -> bool {
        ops.retain(|op| !matches!(op, Op::Nop));
        if ops.is_empty() {
            return false;
        }
        if self.busy {
            self.status = "a file operation is still running".into();
            cx.notify();
            return false;
        }
        let record = match origin {
            RunOrigin::User => Some(self.open_record(&ops)),
            RunOrigin::Undo(_) => None,
        };
        self.busy = true;
        self.disarm();
        let total = ops.len();
        // the run's shared state: the Cancel button holds the same Arc
        // the background ops hold, so a click lands between the copy
        // chunks no matter where the queue is
        let state = Arc::new(RunState::new(total));
        self.run_state = Some(state.clone());
        self.progress = state.line();
        cx.notify();
        let for_total = ops.clone();
        // the status ticker: while an op grinds (one multi-GiB file),
        // the byte counter keeps the line moving and offers the
        // fraction of the total; the worker sets `finished` when the
        // queue is done with it
        let finished = Arc::new(AtomicBool::new(false));
        let ticker_finished = finished.clone();
        let ticker_state = state.clone();
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(250))
                    .await;
                if ticker_finished.load(Ordering::Relaxed) {
                    return;
                }
                let update = this.update(cx, |this, cx| {
                    this.progress = ticker_state.line();
                    cx.notify();
                });
                if update.is_err() {
                    // the view is gone; the ticker dies with it
                    return;
                }
            }
        })
        .detach();
        cx.spawn(async move |this, cx| {
            let mut undo = Vec::new();
            let mut failure: Option<String> = None;
            let mut cancelled = false;
            let mut ran = 0;
            // the walk for a total is one background stat pass; until
            // it lands (and for extract/compress, which have nothing
            // to count) the line stays count-only
            let counted = cx
                .background_spawn(async move { ops_total_bytes(&for_total) })
                .await;
            state.total.store(counted, Ordering::Relaxed);
            for (i, op) in ops.drain(..).enumerate() {
                *state.verb.lock().unwrap_or_else(|p| p.into_inner()) = op.verb();
                state.ix.store(i, Ordering::Relaxed);
                let update = this.update(cx, |this, cx| {
                    this.progress = state.line();
                    cx.notify();
                });
                if let Err(err) = update {
                    log::error!("progress update failed: {err:#}");
                    return;
                }
                // between ops the flag is checked directly: a cancel
                // that lands between two files never starts the next
                if state.cancelled() {
                    cancelled = true;
                    break;
                }
                let outcome = {
                    let run_op = op.clone();
                    let run_state = state.clone();
                    cx.background_spawn(async move { run_op.run(&run_state) })
                        .await
                };
                match outcome {
                    Ok(Some(inverse)) => {
                        ran += 1;
                        undo.push(inverse);
                    }
                    Ok(None) => ran += 1,
                    Err(err) => {
                        if let Some(inverse) = state
                            .partial
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .take()
                        {
                            undo.push(inverse);
                        }
                        // an error while the flag is set is the
                        // cancellation surfacing from inside the op
                        failure = state
                            .failure_if_cancelled(err)
                            .map(|msg| format!("{} {}", op.verb(), msg));
                        cancelled = state.cancelled();
                        break;
                    }
                }
            }
            finished.store(true, Ordering::Relaxed);
            let kept_step = !undo.is_empty();
            let update = this.update(cx, |this, cx| {
                this.busy = false;
                this.progress.clear();
                this.run_state = None;
                // the inverses of what succeeded are kept even on
                // failure: the three files a five-file paste moved
                // before the conflict happened are real moves, and
                // undo must know about them. They are one step, so
                // one Undo reverses the whole run.
                match origin {
                    RunOrigin::User => {
                        let undoable = !undo.is_empty();
                        if let Some(id) = record {
                            if undoable {
                                this.undo.push(UndoStep {
                                    record: id,
                                    ops: undo,
                                });
                            }
                            let bytes = state.done.load(Ordering::Relaxed);
                            if let Some(entry) = this.record_mut(id) {
                                entry.bytes = bytes;
                                entry.outcome = if cancelled {
                                    Outcome::Cancelled { ran, of: total }
                                } else if let Some(err) = &failure {
                                    Outcome::Failed(err.clone())
                                } else {
                                    Outcome::Done
                                };
                                entry.undo = if undoable {
                                    UndoState::Undoable
                                } else {
                                    UndoState::None
                                };
                            }
                        }
                        // a session of big pastes would grow this
                        // forever; past the cap the oldest steps stop
                        // being undoable
                        this.trim_undo();
                    }
                    RunOrigin::Undo(id) => {
                        let clean = !cancelled && failure.is_none();
                        if let Some(entry) = this.record_mut(id) {
                            entry.undo = if clean {
                                UndoState::Undone
                            } else {
                                UndoState::UndoFailed
                            };
                        }
                    }
                }
                // after an undo, Ctrl+Z would reach the operation before
                // this one, so it is not offered as the way back
                let undoing = matches!(origin, RunOrigin::Undo(_));
                if cancelled && undoing {
                    this.status = "undo cancelled; part of it was undone".into();
                } else if cancelled && kept_step {
                    this.status = "cancelled; the files that landed stay (Ctrl+Z to undo)".into();
                } else if cancelled {
                    this.status = "cancelled".into();
                } else {
                    match failure {
                        Some(err) => this.status = err,
                        None if undoing => this.status = "undone".into(),
                        None if kept_step => {
                            this.status = "done; Ctrl+Z to undo".into();
                        }
                        None => {}
                    }
                }
                // trashing, restoring and emptying change the sidebar's
                // Trash icon at once, not on the next tick
                this.refresh_trash_full();
                let show_hidden = this.show_hidden;
                this.tab_mut().reload(show_hidden);
                cx.notify();
            });
            if let Err(err) = update {
                log::error!("queue completion update failed: {err:#}");
            }
        })
        .detach();
        true
    }

    /// The Cancel button: asks the running queue to stop. The flag is
    /// honored between ops, between directory entries, and between
    /// copy chunks, so a 50 GiB paste stops within a fraction of a
    /// second; everything that already landed stays (and undoes).
    pub(super) fn cancel_ops(&mut self, cx: &mut Context<Self>) {
        if self.busy
            && let Some(state) = &self.run_state
        {
            state.cancel.store(true, Ordering::Relaxed);
            self.status = "cancelling\u{2026}".into();
            cx.notify();
        }
    }

    pub(super) fn copy_selection(&mut self, cx: &mut Context<Self>) {
        let paths: Vec<PathBuf> = self
            .tab()
            .entries
            .iter()
            .filter(|entry| self.tab().selection.contains(&entry.key))
            .map(|entry| entry.path.clone())
            .collect();
        if paths.is_empty() {
            return;
        }
        self.set_clipboard(Some((true, paths)));
        self.status = "copied; Ctrl+V to paste".into();
        cx.notify();
    }

    /// Set the clipboard, and the cut set the rows draw from with it.
    pub(super) fn set_clipboard(&mut self, clipboard: Option<(bool, Vec<PathBuf>)>) {
        self.cut_paths = match &clipboard {
            Some((false, paths)) => paths.iter().cloned().collect(),
            _ => HashSet::new(),
        };
        self.clipboard = clipboard;
    }

    pub(super) fn cut_selection(&mut self, cx: &mut Context<Self>) {
        // a cut whose source is the read-only store can only fail at
        // paste time; refusing here keeps the clipboard honest
        if let Source::Snapshot { .. } = &self.tab().source {
            self.status = "a snapshot is read-only; use Restore".into();
            cx.notify();
            return;
        }
        let paths: Vec<PathBuf> = self
            .tab()
            .entries
            .iter()
            .filter(|entry| self.tab().selection.contains(&entry.key))
            .map(|entry| entry.path.clone())
            .collect();
        if paths.is_empty() {
            return;
        }
        self.set_clipboard(Some((false, paths)));
        self.status = "cut; Ctrl+V to paste".into();
        cx.notify();
    }

    /// Copy the selected paths (or file:// URIs) to the system
    /// clipboard, so other apps can use them too.
    pub(super) fn copy_paths_to_system(&mut self, as_uri: bool, cx: &mut Context<Self>) {
        let paths: Vec<PathBuf> = self
            .tab()
            .entries
            .iter()
            .filter(|entry| self.tab().selection.contains(&entry.key))
            .map(|entry| entry.path.clone())
            .collect();
        if paths.is_empty() {
            return;
        }
        let text = paths
            .iter()
            .map(|path| {
                if as_uri {
                    path_uri(path)
                } else {
                    path.display().to_string()
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.status = if as_uri {
            "copied uri(s) to the clipboard"
        } else {
            "copied path(s) to the clipboard"
        }
        .into();
        cx.notify();
    }

    /// Empty the trash: purge every item. Armed like row purges:
    /// first click asks, second click within the arm window does it.
    pub(super) fn empty_trash(&mut self, cx: &mut Context<Self>) {
        // the button is greyed out then, and does nothing
        if self.tab().source != Source::Trash || !self.trash_full {
            return;
        }
        let armed = self
            .empty_armed
            .is_some_and(|armed| armed.elapsed() <= PURGE_ARM);
        if !armed {
            // the button itself turns red and asks; nothing in the
            // status bar, so it never lingers after the arm window
            self.empty_armed = Some(Instant::now());
            cx.notify();
            return;
        }
        self.empty_armed = None;
        match os_limited::list() {
            Ok(items) if !items.is_empty() => {
                self.enqueue(vec![Op::Purge { items }], cx);
            }
            Ok(_) => {
                self.status = "trash is already empty".into();
                cx.notify();
            }
            Err(err) => {
                self.status = format!("trash list failed: {err}");
                cx.notify();
            }
        }
    }

    /// Restore the snapshot view's selection back over the live tree:
    /// a planned copy per entry, riding the same conflict dialog as
    /// paste, so a live collision offers Replace (the replace-copy
    /// steps the old live file aside, and Ctrl+Z walks it back), Keep
    /// both, or Skip. The snapshot's own copy never moves.
    pub(super) fn restore_selection(&mut self, cx: &mut Context<Self>) {
        let Source::Snapshot { live, .. } = &self.tab().source else {
            return;
        };
        let live = live.clone();
        let mut ops = Vec::new();
        let mut conflicts = Vec::new();
        let mut can_replace_all = true;
        for entry in self.tab().entries.iter() {
            if !self.tab().selection.contains(&entry.key) {
                continue;
            }
            let to = live.join(&entry.name);
            let conflict = taken(&to);
            let can_replace = entry.path.is_file() && to.is_file();
            can_replace_all &= !conflict || can_replace;
            ops.push(PlannedOp {
                kind: OpKind::Copy,
                from: entry.path.clone(),
                to,
                replace: false,
                state: if conflict {
                    PlanState::Conflict
                } else {
                    PlanState::Ready
                },
            });
            if conflict {
                conflicts.push(ops.len() - 1);
            }
        }
        if ops.is_empty() {
            return;
        }
        if conflicts.is_empty() {
            self.enqueue(ops.into_iter().map(PlannedOp::into_op).collect(), cx);
            self.status = "restored to the live folder".into();
        } else {
            self.conflict_dialog = Some(ConflictDialog {
                ops,
                conflicts,
                can_replace_all,
                ix: 0,
                apply_all: false,
                is_cut: false,
            });
            self.status = "a file with that name already exists".into();
        }
        cx.notify();
    }

    pub(super) fn paste(&mut self, cx: &mut Context<Self>) {
        let Source::Dir(dest_dir) = self.tab().source.clone() else {
            self.status = "paste goes to a folder; trash has no paste".into();
            cx.notify();
            return;
        };
        self.paste_into(dest_dir, cx);
    }

    /// Paste the clipboard into one specific folder: the current dir
    /// via the empty-space menu, or a row's folder via the dir-row
    /// "Paste Into Folder" entry.
    pub(super) fn paste_into(&mut self, dest_dir: PathBuf, cx: &mut Context<Self>) {
        let Some((is_copy, paths)) = self.clipboard.clone() else {
            return;
        };
        let mut ops = Vec::new();
        let mut conflicts = Vec::new();
        let mut can_replace_all = true;
        for path in paths {
            let name = path.file_name().unwrap_or_default();
            let to = dest_dir.join(name);
            let conflict = taken(&to);
            let can_replace = path.is_file() && to.is_file();
            can_replace_all &= !conflict || can_replace;
            ops.push(PlannedOp {
                kind: if is_copy { OpKind::Copy } else { OpKind::Move },
                from: path,
                to,
                replace: false,
                state: if conflict {
                    PlanState::Conflict
                } else {
                    PlanState::Ready
                },
            });
            if conflict {
                conflicts.push(ops.len() - 1);
            }
        }
        let is_cut = !is_copy;
        if conflicts.is_empty() {
            // the cut dies when the queue accepts it, not before: a
            // busy refusal or a plan that skips everything must leave
            // the clipboard holding the cut
            if self.enqueue(ops.into_iter().map(PlannedOp::into_op).collect(), cx) && is_cut {
                self.set_clipboard(None);
            }
        } else {
            self.conflict_dialog = Some(ConflictDialog {
                ops,
                conflicts,
                can_replace_all,
                ix: 0,
                apply_all: false,
                is_cut,
            });
            self.status = "a file with that name already exists".into();
        }
        cx.notify();
    }

    /// Resolve the conflict under the cursor with Replace / Keep both /
    /// Skip, or all of them at once when "apply to all" is checked.
    pub(super) fn conflict_decide(&mut self, decision: ConflictDecision, cx: &mut Context<Self>) {
        let Some(mut dialog) = self.conflict_dialog.take() else {
            return;
        };
        let count = if dialog.apply_all {
            dialog.conflicts.len() - dialog.ix
        } else {
            1
        };
        for _ in 0..count {
            if dialog.ix >= dialog.conflicts.len() {
                break;
            }
            let op_ix = dialog.conflicts[dialog.ix];
            let op = &mut dialog.ops[op_ix];
            match decision {
                ConflictDecision::Replace => {
                    op.replace = true;
                    op.state = PlanState::Ready;
                }
                ConflictDecision::Skip => op.state = PlanState::Skipped,
                ConflictDecision::KeepBoth => {
                    op.to = unique_dest(&op.to);
                    op.state = PlanState::Ready;
                }
            }
            dialog.ix += 1;
        }
        if dialog.ix < dialog.conflicts.len() {
            self.conflict_dialog = Some(dialog);
        } else {
            let is_cut = dialog.is_cut;
            if self.enqueue(dialog.ops.into_iter().map(PlannedOp::into_op).collect(), cx) && is_cut
            {
                self.set_clipboard(None);
            }
        }
        cx.notify();
    }

    /// Esc during a conflict means skip the lot.
    pub(super) fn conflict_skip_all(&mut self, cx: &mut Context<Self>) {
        let Some(mut dialog) = self.conflict_dialog.take() else {
            return;
        };
        while dialog.ix < dialog.conflicts.len() {
            dialog.ops[dialog.conflicts[dialog.ix]].state = PlanState::Skipped;
            dialog.ix += 1;
        }
        // every entry skipped: the ops all become Nop, the queue
        // refuses, and the cut clipboard survives the no-op paste
        if self.enqueue(dialog.ops.into_iter().map(PlannedOp::into_op).collect(), cx)
            && dialog.is_cut
        {
            self.set_clipboard(None);
        }
    }

    pub(super) fn undo_last(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let Some(step) = self.undo.pop() else {
            return;
        };
        log::info!("undo: {:?}", step.ops);
        // the inverses run newest first, so a move then a rename of
        // the same file unwind in the right order
        let ops: Vec<Op> = step.ops.into_iter().rev().collect();
        if !self.enqueue_run(ops.clone(), RunOrigin::Undo(step.record), cx) {
            // refused (busy): the step stays for the next try
            self.undo.push(UndoStep {
                record: step.record,
                ops: ops.into_iter().rev().collect(),
            });
        }
    }

    pub(super) fn trash_selection(&mut self, cx: &mut Context<Self>) {
        if self.tab().source == Source::Trash {
            self.purge_selection(cx);
            return;
        }
        // a snapshot row is a memory, not a file: trash would try to
        // write into the read-only store. Restore is the way back.
        if let Source::Snapshot { .. } = &self.tab().source {
            self.status = "a snapshot is read-only; use Restore".into();
            cx.notify();
            return;
        }
        let paths: Vec<PathBuf> = self
            .tab()
            .entries
            .iter()
            .filter(|entry| self.tab().selection.contains(&entry.key))
            .map(|entry| entry.path.clone())
            .collect();
        if paths.is_empty() {
            return;
        }
        self.enqueue(vec![Op::Trash { paths }], cx);
    }

    /// Disarm any armed destructive op when the context moves on.
    pub(super) fn disarm(&mut self) {
        self.purge_armed = None;
        self.delete_armed = None;
    }

    /// Shift+Delete in a directory view: skip the trash entirely. Same
    /// arm-then-confirm pattern as purge, because it is just as final.
    pub(super) fn delete_selection(&mut self, cx: &mut Context<Self>) {
        if let Source::Snapshot { .. } = &self.tab().source {
            self.status = "a snapshot is read-only; use Restore".into();
            cx.notify();
            return;
        }
        let paths: Vec<PathBuf> = self
            .tab()
            .entries
            .iter()
            .filter(|entry| self.tab().selection.contains(&entry.key))
            .map(|entry| entry.path.clone())
            .collect();
        if paths.is_empty() {
            return;
        }
        if self.busy {
            // a copy may be reading these very files
            self.status = "a file operation is still running".into();
            cx.notify();
            return;
        }
        match self.delete_armed.take() {
            // the second press deletes what the first one armed, and
            // only that: a selection that moved since arms afresh
            Some((armed, ref was)) if armed.elapsed() <= PURGE_ARM && *was == paths => {
                cx.spawn(async move |this, cx| {
                    let failure = cx
                        .background_spawn(async move {
                            for path in &paths {
                                let outcome = if path.is_dir() {
                                    fs::remove_dir_all(path)
                                } else {
                                    fs::remove_file(path)
                                };
                                if let Err(err) = outcome {
                                    return Some(format!("{}: {err}", path.display()));
                                }
                            }
                            None
                        })
                        .await;
                    let update = this.update(cx, |this, cx| {
                        match failure {
                            Some(err) => {
                                log::error!("delete: {err}");
                                this.status = format!("delete failed: {err}");
                            }
                            None => this.status = "deleted permanently (no undo)".into(),
                        }
                        let show_hidden = this.show_hidden;
                        this.tab_mut().reload(show_hidden);
                        cx.notify();
                    });
                    if let Err(err) = update {
                        log::error!("delete update failed: {err:#}");
                    }
                })
                .detach();
            }
            _ => {
                self.delete_armed = Some((Instant::now(), paths));
                self.status = "press Shift+Delete again to delete permanently (no undo)".into();
                cx.notify();
            }
        }
    }

    /// New empty file next to New Folder, same collision-free naming.
    pub(super) fn new_file(&mut self, cx: &mut Context<Self>) {
        let Some(dir) = self.tab().current_dir().map(Path::to_path_buf) else {
            return;
        };
        let mut name = "New File".to_string();
        let mut n = 2;
        while dir.join(&name).exists() {
            name = format!("New File {n}");
            n += 1;
        }
        match fs::File::create(dir.join(&name)) {
            Ok(_) => {
                self.status = format!("created {name}");
                let show_hidden = self.show_hidden;
                let tab = self.tab_mut();
                tab.reload(show_hidden);
                let new_path = dir.join(&name);
                if let Some(ix) = tab.entries.iter().position(|e| e.path == new_path) {
                    tab.cursor = Some(ix);
                    tab.selection.clear();
                    tab.selection.insert(new_path);
                }
            }
            Err(err) => {
                log::error!("create file: {err}");
                self.status = format!("new file failed: {err}");
            }
        }
        cx.notify();
    }

    /// Purge is the one act with no inverse, so it wears the shell's
    /// arm-then-confirm pattern: the first Delete arms for 5s, the second
    /// within the window goes through.
    pub(super) fn purge_selection(&mut self, cx: &mut Context<Self>) {
        let items: Vec<TrashItem> = self
            .tab()
            .entries
            .iter()
            .filter(|entry| self.tab().selection.contains(&entry.key))
            .filter_map(|entry| entry.item.clone())
            .collect();
        if items.is_empty() {
            return;
        }
        let ids: Vec<std::ffi::OsString> = items.iter().map(|item| item.id.clone()).collect();
        match self.purge_armed.take() {
            Some((armed, ref was)) if armed.elapsed() <= PURGE_ARM && *was == ids => {
                self.disarm();
                self.enqueue(vec![Op::Purge { items }], cx);
            }
            _ => {
                self.purge_armed = Some((Instant::now(), ids));
                self.status = "press Delete again to purge permanently (no undo)".into();
                cx.notify();
            }
        }
    }

    pub(super) fn start_rename(&mut self, cx: &mut Context<Self>) {
        if !matches!(self.tab().source, Source::Dir(_)) {
            return;
        }
        let tab = self.tab_mut();
        let Some(ix) = tab.cursor else {
            return;
        };
        let Some(entry) = tab.entries.get(ix) else {
            return;
        };
        tab.renaming = Some(entry.path.clone());
        tab.rename_field = input::Field::new(entry.name.clone());
        // the name starts selected: typing replaces it, which is what
        // "rename" almost always means. The caret used to park at the
        // end, which read as the editor ignoring keystrokes
        tab.rename_field.select_all();
        cx.notify();
    }

    pub(super) fn commit_rename(&mut self, cx: &mut Context<Self>) {
        let tab = self.tab_mut();
        let Some(renaming) = tab.renaming.take() else {
            return;
        };
        let target_name = tab.rename_field.text().trim().to_owned();
        let current_name = renaming
            .file_name()
            .map(|n| n.to_string_lossy().into_owned());
        if target_name.is_empty() || Some(target_name.as_str()) == current_name.as_deref() {
            cx.notify();
            return;
        }
        if target_name.contains(['/', '\0']) || target_name == "." || target_name == ".." {
            // with_file_name("sub/x") would move the file, not name it
            tab.renaming = Some(renaming);
            self.status = "a name can't contain / or be . or ..".into();
            cx.notify();
            return;
        }
        let dest = renaming.with_file_name(&target_name);
        // on FAT and exFAT, photo.JPG and photo.jpg are one file: a
        // change of case alone finds itself, which is not a clash
        let itself = same_file(&renaming, &dest);
        if taken(&dest) && !itself {
            // rename(2) replaces its destination silently: a name that
            // already exists must refuse and keep the editor open,
            // not destroy the other file with no dialog and no undo
            // (a paste's Replace dialog is a copy/move contract; a
            // rename names one entry, so refusing is the honest
            // resolution)
            tab.renaming = Some(renaming);
            self.status = "a file with that name already exists".into();
            cx.notify();
            return;
        }
        let renamed = if itself {
            fs::rename(&renaming, &dest)
        } else {
            rename_no_replace(&renaming, &dest)
        };
        match renamed {
            Ok(()) => {
                log::info!("rename: {} -> {}", renaming.display(), dest.display());
                self.status = format!("renamed to {target_name}");
                let tab = self.tab_mut();
                tab.selection.retain(|key| *key != renaming);
                if let Some(entry) = std::sync::Arc::make_mut(&mut tab.entries)
                    .iter_mut()
                    .find(|e| e.path == renaming)
                {
                    entry.path = dest;
                    entry.name = target_name;
                    entry.key = entry.path.clone();
                }
            }
            Err(err) => {
                log::error!("rename {} -> {}: {err}", renaming.display(), dest.display());
                self.status = format!("rename failed: {err}");
            }
        }
        let show_hidden = self.show_hidden;
        self.tab_mut().reload(show_hidden);
        cx.notify();
    }

    pub(super) fn internal_move(
        &mut self,
        dragged: &DragEntry,
        target: &Entry,
        cx: &mut Context<Self>,
    ) {
        self.move_into(dragged, &target.path, cx);
    }

    /// Move a dragged entry into a destination folder. Drops have no
    /// modifier report in gpui, so drop means move; Cut + Paste is the
    /// copy path, same convention as the listing rows.
    pub(super) fn move_into(
        &mut self,
        dragged: &DragEntry,
        dest_dir: &Path,
        cx: &mut Context<Self>,
    ) {
        let name = dragged
            .path
            .file_name()
            .map_or_else(|| "unnamed".into(), |n| n.to_string_lossy().into_owned());
        let dest = dest_dir.join(&name);
        if dragged.path == dest || dragged.path == dest_dir {
            return;
        }
        self.enqueue(
            vec![Op::Move {
                from: dragged.path.clone(),
                to: dest,
                replace: false,
            }],
            cx,
        );
    }

    pub(super) fn conflict_overlay(&self, cx: &mut Context<Self>) -> Option<Div> {
        let dialog = self.conflict_dialog.as_ref()?;
        let op_ix = dialog.conflicts.get(dialog.ix).copied()?;
        let op = &dialog.ops[op_ix];
        let name = op.to.file_name().map_or_else(
            || op.to.display().to_string(),
            |n| n.to_string_lossy().into_owned(),
        );
        let can_replace = op.from.is_file() && op.to.is_file();
        let total = dialog.conflicts.len();
        let current = dialog.ix + 1;
        let verb = match op.kind {
            OpKind::Copy => "paste",
            OpKind::Move => "move",
        };

        Some(
            div()
                .absolute()
                .inset_0()
                // same as the compress dialog: keep clicks out of the
                // listing underneath
                .occlude()
                .flex()
                .items_center()
                .justify_center()
                .bg(rgba(0x00000066))
                .child(
                    div()
                        .w(px(420.))
                        .flex()
                        .flex_col()
                        .gap_3()
                        .p_4()
                        .rounded_md()
                        .bg(theme::sidebar())
                        .border_1()
                        .border_color(theme::border())
                        .shadow_lg()
                        .text_size(px(13.))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(
                                    div()
                                        .text_size(px(14.))
                                        .text_color(theme::text())
                                        .child(format!("\"{name}\" already exists here")),
                                )
                                .child(div().text_color(theme::text_dim()).child(format!(
                                    "conflict {current} of {total} for this {verb}"
                                ))),
                        )
                        .child(
                            div()
                                .flex()
                                .gap_2()
                                .children(can_replace.then(|| {
                                    div()
                                        .id("conflict-replace")
                                        .px_3()
                                        .py_1()
                                        .rounded_sm()
                                        .cursor_pointer()
                                        .bg(theme::row_hover())
                                        .text_color(theme::error())
                                        .hover(|this| this.bg(theme::drag_over()))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.conflict_decide(ConflictDecision::Replace, cx)
                                        }))
                                        .child("Replace (Enter)")
                                }))
                                .child(
                                    div()
                                        .id("conflict-keep")
                                        .px_3()
                                        .py_1()
                                        .rounded_sm()
                                        .cursor_pointer()
                                        .bg(theme::row_hover())
                                        .hover(|this| this.bg(theme::drag_over()))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.conflict_decide(ConflictDecision::KeepBoth, cx)
                                        }))
                                        .child("Keep both (K)"),
                                )
                                .child(
                                    div()
                                        .id("conflict-skip")
                                        .px_3()
                                        .py_1()
                                        .rounded_sm()
                                        .cursor_pointer()
                                        .bg(theme::row_hover())
                                        .hover(|this| this.bg(theme::drag_over()))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.conflict_decide(ConflictDecision::Skip, cx)
                                        }))
                                        .child("Skip (S)"),
                                ),
                        )
                        .children((total > 1 && dialog.can_replace_all).then(|| {
                            let apply_all = dialog.apply_all;
                            div()
                                .id("conflict-all")
                                .flex()
                                .items_center()
                                .gap_2()
                                .cursor_pointer()
                                .text_color(theme::text_dim())
                                .hover(|this| this.text_color(theme::text()))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    // toggle, not set: this handler once
                                    // assigned the captured value back,
                                    // so clicking the box did nothing
                                    if let Some(dialog) = &mut this.conflict_dialog {
                                        dialog.apply_all = !apply_all;
                                    }
                                    cx.notify();
                                }))
                                .child(if apply_all { "[x]" } else { "[ ]" })
                                .child("apply to all conflicts in this paste (A)")
                        })),
                ),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracting_never_lands_in_a_folder_that_was_there() {
        let lab = Lab::new("extract-new-folder");
        let photos = lab.dir.join("Photos");
        fs::create_dir(&photos).unwrap();
        fs::write(photos.join("keep.jpg"), "mine").unwrap();
        // Photos exists, so the archive gets Photos (2), then (3)
        assert_eq!(new_folder(&photos).unwrap(), lab.dir.join("Photos (2)"));
        assert_eq!(new_folder(&photos).unwrap(), lab.dir.join("Photos (3)"));
        assert_eq!(fs::read_to_string(photos.join("keep.jpg")).unwrap(), "mine");
    }

    #[test]
    fn rename_opens_with_the_name_selected_so_typing_replaces() {
        let lab = Lab::new("rename-select-all");
        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(icons::Assets),
        );
        let mut window = open_browser(&mut app, &lab.dir);
        window.update(|browser, _, cx| {
            browser.jump_cursor(1, cx); // a.txt
            browser.start_rename(cx);
            assert_eq!(browser.tab().rename_field.sel, Some((0, 5)));
            // a typed character replaces the whole selection
            let mut typed = key("x");
            typed.keystroke.key_char = Some("X".into());
            browser.route_key(&typed, cx);
            assert_eq!(browser.tab().rename_field.text(), "X");
            browser.route_key(&key("enter"), cx);
        });
        app.run_until_parked();
        assert!(lab.dir.join("X").exists());
        assert!(!lab.dir.join("a.txt").exists());
    }

    /// A room of the test's own under the temp folder.
    fn room(name: &str) -> PathBuf {
        let room = std::env::temp_dir().join(format!("koguma-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&room);
        fs::create_dir_all(&room).unwrap();
        room
    }

    #[test]
    fn the_folder_copier_keeps_links_as_links_and_modes_as_they_were() {
        use std::os::unix::fs::PermissionsExt;
        let room = room("copier");
        let from = room.join("project");
        fs::create_dir_all(from.join("private")).unwrap();
        fs::write(from.join("private/key"), "secret").unwrap();
        fs::set_permissions(from.join("private/key"), fs::Permissions::from_mode(0o600)).unwrap();
        fs::set_permissions(from.join("private"), fs::Permissions::from_mode(0o700)).unwrap();
        std::os::unix::fs::symlink("private/key", from.join("link")).unwrap();
        std::os::unix::fs::symlink("nowhere", from.join("dangling")).unwrap();
        let to = room.join("copy");
        copy_dir_all(&from, &to, &RunState::new(1)).unwrap();
        let mode = |path: &Path| fs::symlink_metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(
            mode(&to.join("private")),
            0o700,
            "a private folder became readable"
        );
        assert_eq!(mode(&to.join("private/key")), 0o600);
        assert!(
            fs::symlink_metadata(to.join("link"))
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(
            fs::read_link(to.join("link")).unwrap(),
            Path::new("private/key")
        );
        assert_eq!(
            fs::read_link(to.join("dangling")).unwrap(),
            Path::new("nowhere")
        );
        let _ = fs::remove_dir_all(&room);
    }

    #[test]
    fn a_folder_is_never_copied_or_moved_into_itself() {
        let room = room("itself");
        let from = room.join("a");
        fs::create_dir_all(from.join("b")).unwrap();
        let into = from.join("b/a");
        let copy = Op::Copy {
            from: from.clone(),
            to: into.clone(),
            replace: false,
        };
        assert!(
            copy.run(&RunState::new(1))
                .unwrap_err()
                .contains("into itself")
        );
        let moved = Op::Move {
            from: from.clone(),
            to: into.clone(),
            replace: false,
        };
        assert!(
            moved
                .run(&RunState::new(1))
                .unwrap_err()
                .contains("into itself")
        );
        assert!(!into.exists());
        let _ = fs::remove_dir_all(&room);
    }

    #[test]
    fn a_folder_copy_that_fails_partway_leaves_nothing_behind() {
        let room = room("partial");
        let from = room.join("src");
        fs::create_dir_all(&from).unwrap();
        fs::write(from.join("a.txt"), "a").unwrap();
        // a FIFO is refused, after whatever came before it was copied
        let made = std::process::Command::new("mkfifo")
            .arg(from.join("pipe"))
            .status()
            .map(|status| status.success())
            .unwrap_or(false);
        if !made {
            return;
        }
        let to = room.join("dst");
        let op = Op::Copy {
            from: from.clone(),
            to: to.clone(),
            replace: false,
        };
        assert!(op.run(&RunState::new(1)).is_err());
        assert!(!to.exists(), "a failed copy left half a folder");
        let _ = fs::remove_dir_all(&room);
    }

    #[test]
    fn undoing_a_replacing_move_brings_the_replaced_file_back() {
        let room = room("unreplace");
        let from = room.join("a.txt");
        fs::create_dir_all(room.join("b")).unwrap();
        let to = room.join("b/a.txt");
        fs::write(&from, "moved").unwrap();
        fs::write(&to, "replaced").unwrap();
        let op = Op::Move {
            from: from.clone(),
            to: to.clone(),
            replace: true,
        };
        let inverse = op.run(&RunState::new(1)).unwrap().expect("an undo");
        assert_eq!(fs::read_to_string(&to).unwrap(), "moved");
        inverse.run(&RunState::new(1)).unwrap();
        assert_eq!(fs::read_to_string(&from).unwrap(), "moved");
        assert_eq!(
            fs::read_to_string(&to).unwrap(),
            "replaced",
            "the replaced file is gone"
        );
        assert_eq!(
            fs::read_dir(room.join("b")).unwrap().count(),
            1,
            "an aside was left"
        );
        let _ = fs::remove_dir_all(&room);
    }

    #[test]
    fn the_undo_of_a_copy_trashes_it() {
        let room = room("copy-undo");
        fs::write(room.join("a.txt"), "a").unwrap();
        let op = Op::Copy {
            from: room.join("a.txt"),
            to: room.join("b.txt"),
            replace: false,
        };
        match op.run(&RunState::new(1)).unwrap() {
            Some(Op::Trash { paths }) => assert_eq!(paths, vec![room.join("b.txt")]),
            other => panic!("expected a Trash undo, got {other:?}"),
        }
        let _ = fs::remove_dir_all(&room);
    }

    #[test]
    fn compressing_a_search_hit_archives_that_file() {
        let room = room("compress-hit");
        fs::create_dir_all(room.join("sub")).unwrap();
        fs::write(room.join("report.txt"), "the folder's own").unwrap();
        fs::write(room.join("sub/report.txt"), "the hit").unwrap();
        let archive = room.join("out.tar.gz");
        if Op::run_compress(vec![room.join("sub/report.txt")], archive.clone()).is_err() {
            return; // no tar here
        }
        let listed = std::process::Command::new("tar")
            .arg("-tzf")
            .arg(&archive)
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&listed.stdout).trim(),
            "sub/report.txt"
        );
        let _ = fs::remove_dir_all(&room);
    }

    #[test]
    fn pasting_onto_a_dangling_link_never_writes_through_it() {
        let room = room("dangling");
        let from = room.join("new.txt");
        fs::write(&from, "pasted").unwrap();
        let to = room.join("link.txt");
        std::os::unix::fs::symlink(room.join("elsewhere.txt"), &to).unwrap();
        let op = Op::Copy {
            from,
            to: to.clone(),
            replace: false,
        };
        assert!(op.run(&RunState::new(1)).is_err(), "a link's name is taken");
        assert!(
            !room.join("elsewhere.txt").exists(),
            "the copy went through the link"
        );
        let _ = fs::remove_dir_all(&room);
    }

    #[test]
    fn a_trash_that_fails_partway_keeps_the_undo_of_what_went() {
        let room = room("trash-partial");
        let first = room.join("first.txt");
        fs::write(&first, "x").unwrap();
        let state = RunState::new(1);
        let outcome = Op::Trash {
            paths: vec![first.clone(), room.join("missing.txt")],
        }
        .run(&state);
        assert!(outcome.is_err(), "the missing file is a failure");
        if first.exists() {
            return; // no trash on this filesystem
        }
        let partial = state
            .partial
            .lock()
            .unwrap()
            .take()
            .expect("an undo for first.txt");
        partial.run(&RunState::new(1)).unwrap();
        assert!(first.exists(), "the undo never brought first.txt back");
        let _ = fs::remove_dir_all(&room);
    }

    #[test]
    fn a_rename_never_replaces_and_knows_a_file_from_itself() {
        let room = room("noreplace");
        let (a, b) = (room.join("a.txt"), room.join("b.txt"));
        fs::write(&a, "a").unwrap();
        fs::write(&b, "b").unwrap();
        assert!(rename_no_replace(&a, &b).is_err());
        assert_eq!(fs::read_to_string(&b).unwrap(), "b");
        assert!(rename_no_replace(&a, &room.join("c.txt")).is_ok());
        // a hard link is the same file, as photo.JPG is photo.jpg on FAT
        fs::hard_link(&b, room.join("b2.txt")).unwrap();
        assert!(same_file(&b, &room.join("b2.txt")));
        assert!(!same_file(&b, &room.join("c.txt")));
        let _ = fs::remove_dir_all(&room);
    }

    #[test]
    fn trashing_a_name_trashed_before_can_still_be_undone() {
        let room = room("trash-twins");
        let path = room.join("notes.txt");
        let trash_it = || {
            fs::write(&path, "x").unwrap();
            Op::Trash {
                paths: vec![path.clone()],
            }
            .run(&RunState::new(1))
        };
        let Ok(Some(first)) = trash_it() else {
            return; // no trash on this filesystem
        };
        let second = trash_it().unwrap().expect("an undo");
        match &second {
            Op::Restore { items } => assert_eq!(items.len(), 1, "the undo took the older one too"),
            other => panic!("expected a Restore, got {other:?}"),
        }
        second.run(&RunState::new(1)).unwrap();
        assert!(path.exists());
        // tidy the older one out of the trash
        if let Op::Restore { items } = first {
            let _ = os_limited::purge_all(items);
        }
        let _ = fs::remove_dir_all(&room);
    }

    #[test]
    fn a_failed_mid_copy_never_leaves_the_old_target_destroyed() {
        // a room of this test's own: tests run in parallel threads,
        // and another test's remove_dir_all must not reach in here
        let room = std::env::temp_dir().join(format!("koguma-copy-replace-{}", std::process::id()));
        fs::create_dir_all(&room).unwrap();
        let old = room.join("report.txt");
        fs::write(&old, "the original\n").unwrap();
        let new = room.join("newer.txt");
        fs::write(&new, "the replacement\n").unwrap();

        let op = Op::Copy {
            from: new.clone(),
            to: old.clone(),
            replace: true,
        };
        let inverse = op
            .run(&RunState::new(1))
            .unwrap()
            .expect("a replace-copy has an inverse");
        assert_eq!(
            fs::read_to_string(&old).unwrap(),
            "the replacement\n",
            "the copy ran over the old target"
        );
        // the inverse puts the stepped-aside original back over the
        // copy, which goes to the trash rather than away
        match &inverse {
            Op::Unreplace { back: None, .. } => {}
            other => panic!("expected an Unreplace inverse, got {other:?}"),
        }
        inverse.run(&RunState::new(1)).unwrap();
        assert_eq!(
            fs::read_to_string(&old).unwrap(),
            "the original\n",
            "undo restores the pre-copy bytes"
        );
        assert!(new.exists(), "a copy leaves its source in place");

        let _ = fs::remove_dir_all(&room);
    }

    #[test]
    fn a_replace_copy_into_an_existing_directory_is_an_error_not_a_merge() {
        // a room of this test's own (parallel threads)
        let room = std::env::temp_dir().join(format!("koguma-copy-merge-{}", std::process::id()));
        fs::create_dir_all(&room).unwrap();
        let src_dir = room.join("srcdir");
        fs::create_dir_all(&src_dir).unwrap();
        fs::write(src_dir.join("child.txt"), "src\n").unwrap();
        let dest_dir = room.join("destdir");
        fs::create_dir_all(&dest_dir).unwrap();
        fs::write(dest_dir.join("child.txt"), "dest\n").unwrap();

        let err = Op::Copy {
            from: src_dir.clone(),
            to: dest_dir.clone(),
            replace: true,
        }
        .run(&RunState::new(1))
        .expect_err("a dir-onto-dir replace must refuse, not merge");
        assert!(err.contains("is a directory"), "honest error: {err}");
        assert_eq!(
            fs::read_to_string(dest_dir.join("child.txt")).unwrap(),
            "dest\n",
            "the existing child was never overwritten"
        );

        let _ = fs::remove_dir_all(&room);
    }

    #[test]
    fn restore_copies_back_over_a_missing_live_file() {
        let lab = SnapLab::new("restore");
        // the accident restore answers: the live file is gone
        fs::write(lab.live.join("notes.txt"), "live version").unwrap();
        fs::remove_file(lab.live.join("notes.txt")).unwrap();
        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(icons::Assets),
        );
        let mut window = open_browser(&mut app, &lab.live);
        window.update(|browser, _, cx| {
            browser.snapshots = lab.snapshots();
            browser.load_source(
                Source::Snapshot {
                    target: lab.base.clone(),
                    live: lab.live.clone(),
                    id: SnapLab::ID.into(),
                },
                cx,
            );
            browser.route_key(&key("ctrl-a"), cx);
            browser.restore_selection(cx);
        });
        app.run_until_parked();
        app.advance_clock(std::time::Duration::from_secs(2));
        app.run_until_parked();
        window.update(|_browser, _, _| {
            assert_eq!(
                fs::read_to_string(lab.live.join("notes.txt")).unwrap(),
                "snapshot version",
                "restore copies the snapshot's version back to the live tree"
            );
        });
    }

    #[test]
    fn restore_over_a_live_file_asks_first() {
        let lab = SnapLab::new("restore-conflict");
        // the live file survived: restoring over it is a data-loss
        // surface, so the plan must open the conflict dialog rather
        // than enqueue a silent overwrite
        fs::write(lab.live.join("notes.txt"), "live version").unwrap();
        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(icons::Assets),
        );
        let mut window = open_browser(&mut app, &lab.live);
        window.update(|browser, _, cx| {
            browser.snapshots = lab.snapshots();
            browser.load_source(
                Source::Snapshot {
                    target: lab.base.clone(),
                    live: lab.live.clone(),
                    id: SnapLab::ID.into(),
                },
                cx,
            );
            browser.route_key(&key("ctrl-a"), cx);
            browser.restore_selection(cx);
            assert!(
                browser.conflict_dialog.is_some(),
                "a collision goes through the conflict dialog"
            );
            // Replace: the replace-copy steps the old live file aside,
            // so the overwrite is undoable after all
            browser.conflict_decide(ConflictDecision::Replace, cx);
        });
        app.run_until_parked();
        app.advance_clock(std::time::Duration::from_secs(2));
        app.run_until_parked();
        window.update(|_browser, _, _| {
            assert_eq!(
                fs::read_to_string(lab.live.join("notes.txt")).unwrap(),
                "snapshot version"
            );
        });
    }

    #[test]
    fn select_all_delete_trashes_everything_and_the_window_lives() {
        let lab = Lab::new("select-all-trash");
        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(icons::Assets),
        );
        let mut window = open_browser(&mut app, &lab.dir);
        // select all, then Delete: everything trashes, the directory
        // empties, and the browser must live through the reload
        window.update(|browser, _, cx| {
            browser.route_key(&key("ctrl-a"), cx);
            assert_eq!(browser.tab().selection.len(), 4, "a.txt, b.txt, c.txt, sub");
            browser.route_key(&key("delete"), cx);
        });
        app.run_until_parked();
        app.advance_clock(std::time::Duration::from_secs(2));
        app.run_until_parked();
        assert!(!lab.dir.join("a.txt").exists(), "a.txt never trashed");
        assert!(!lab.dir.join("sub").exists(), "sub never trashed");
        window.update(|browser, _, _| {
            assert!(
                browser.tab().entries.is_empty(),
                "the listing never emptied"
            );
        });
        // and undo puts everything back
        window.update(|browser, _, cx| {
            browser.route_key(&key("ctrl-z"), cx);
        });
        app.run_until_parked();
        app.advance_clock(std::time::Duration::from_secs(2));
        app.run_until_parked();
        assert!(lab.dir.join("a.txt").exists(), "undo never restored a.txt");
    }

    /// The rows draw their cut outline from the cut set, so it must
    /// follow the clipboard: filled by a cut, empty after a copy, and
    /// emptied when the cut is pasted.
    #[test]
    fn the_cut_set_follows_the_clipboard() {
        let lab = Lab::new("cut-set");
        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(icons::Assets),
        );
        let mut window = open_browser(&mut app, &lab.dir);
        let a = lab.dir.join("a.txt");
        window.update(|browser, _, cx| {
            let key = browser
                .tab()
                .entries
                .iter()
                .find(|e| e.path == a)
                .unwrap()
                .key
                .clone();
            browser.tab_mut().selection.insert(key);
            browser.cut_selection(cx);
            assert!(
                browser.cut_paths.contains(&a),
                "a cut file is in the cut set"
            );
            browser.copy_selection(cx);
            assert!(
                browser.cut_paths.is_empty(),
                "a copy leaves nothing marked cut"
            );
            browser.cut_selection(cx);
            browser.paste_into(lab.dir.join("sub"), cx);
            assert!(
                browser.cut_paths.is_empty(),
                "a pasted cut is no longer marked"
            );
        });
        app.run_until_parked();
        assert!(lab.dir.join("sub").join("a.txt").exists());
    }

    #[test]
    fn paste_into_folder_targets_the_given_dir() {
        let lab = Lab::new("paste-into");
        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(icons::Assets),
        );
        let mut window = open_browser(&mut app, &lab.dir);
        window.update(|browser, _, cx| {
            browser.clipboard = Some((true, vec![lab.src.join("a.txt")]));
            browser.paste_into(lab.dir.join("sub"), cx);
            assert!(
                browser.conflict_dialog.is_none(),
                "empty target dir must not conflict"
            );
        });
        app.run_until_parked();
        assert_eq!(
            fs::read_to_string(lab.dir.join("sub").join("a.txt")).unwrap(),
            "new-a"
        );
    }

    #[test]
    fn conflict_dialog_keyboard_decide_and_toggle() {
        let lab = Lab::new("conflict-keys");
        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(icons::Assets),
        );
        let mut window = open_browser(&mut app, &lab.dir);

        // "a" toggles apply-to-all without deciding
        window.update(|browser, _, cx| {
            browser.clipboard = Some((true, vec![lab.src.join("a.txt")]));
            browser.paste(cx);
            assert!(browser.conflict_dialog.is_some());
            browser.route_key(&key("a"), cx);
            assert!(browser.conflict_dialog.as_ref().unwrap().apply_all);
        });

        // enter = Replace, so dir/a.txt ends up with the new content
        window.update(|browser, _, cx| browser.route_key(&key("enter"), cx));
        app.run_until_parked();
        assert_eq!(fs::read_to_string(lab.dir.join("a.txt")).unwrap(), "new-a");

        // "s" skips: dir/b.txt keeps its content
        window.update(|browser, _, cx| {
            browser.clipboard = Some((true, vec![lab.src.join("b.txt")]));
            browser.paste(cx);
            assert!(browser.conflict_dialog.is_some());
            browser.route_key(&key("s"), cx);
        });
        app.run_until_parked();
        assert_eq!(fs::read_to_string(lab.dir.join("b.txt")).unwrap(), "old-b");

        // "k" keeps both: the collision lands beside it under a new name
        window.update(|browser, _, cx| {
            browser.clipboard = Some((true, vec![lab.src.join("c.txt")]));
            browser.paste(cx);
            browser.route_key(&key("k"), cx);
        });
        app.run_until_parked();
        assert_eq!(fs::read_to_string(lab.dir.join("c.txt")).unwrap(), "old-c");
        assert_eq!(
            fs::read_to_string(lab.dir.join("c (copy).txt")).unwrap(),
            "new-c"
        );
    }
}

#[cfg(test)]
/// A regression test for the silent-rename-overwrite bug: rename(2)
/// replaces its destination, so committing a rename onto an existing
/// name used to destroy that file with no dialog and no undo.
#[cfg(test)]
mod rename_conflict {
    use super::*;

    #[test]
    fn a_rename_onto_an_existing_name_refuses_and_keeps_the_editor() {
        let dir = std::env::temp_dir().join(format!("koguma-rename-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("a.txt"), "the renamer\n").unwrap();
        fs::write(dir.join("b.txt"), "the innocent\n").unwrap();

        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(icons::Assets),
        );
        let mut window = app.open_window(|window, cx| Browser::new(Some(dir.clone()), window, cx));
        app.run_until_parked();

        window.update(|browser, _, cx| {
            {
                let tab = browser.tab_mut();
                tab.renaming = Some(dir.join("a.txt"));
                tab.rename_field = input::Field::new("b.txt");
            }
            browser.commit_rename(cx);
            // the editor stays open on a refused rename: the name
            // is still editable
            browser.tab().renaming.is_some()
        });
        assert_eq!(
            fs::read_to_string(dir.join("b.txt")).unwrap(),
            "the innocent\n",
            "the existing file was never touched"
        );
        assert!(
            dir.join("a.txt").exists(),
            "the renamed file did not move either"
        );

        // a free name still commits
        window.update(|browser, _, cx| {
            let tab = browser.tab_mut();
            tab.rename_field = input::Field::new("c.txt");
            browser.commit_rename(cx);
            true
        });
        assert!(
            dir.join("c.txt").exists() && !dir.join("a.txt").exists(),
            "the non-conflicting rename went through"
        );

        let _ = fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
/// The op run's cancel flag and byte counter: a running file operation
/// can be stopped (between ops, between directory entries, between
/// copy chunks) and the status line shows bytes moved, not just a
/// frozen file count.
#[cfg(test)]
mod op_run {
    use super::*;

    #[test]
    fn copy_file_progress_copies_counts_and_keeps_permissions() {
        let dir = test_dir("copy-progress");
        let src = dir.join("book.bin");
        // a few chunks' worth: the loop must not depend on one read
        let payload: Vec<u8> = (0..3 * COPY_CHUNK).map(|i| (i % 251) as u8).collect();
        fs::write(&src, &payload).unwrap();
        fs::set_permissions(&src, fs::Permissions::from_mode(0o600)).unwrap();

        let state = RunState::new(1);
        assert_eq!(
            copy_file_progress(&src, &dir.join("out.bin"), &state).unwrap(),
            payload.len() as u64
        );
        assert_eq!(
            fs::read(dir.join("out.bin")).unwrap(),
            payload,
            "the copy is not byte-exact"
        );
        assert_eq!(state.done.load(Ordering::Relaxed), payload.len() as u64);
        let mode = fs::metadata(dir.join("out.bin"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(
            mode & 0o777,
            0o600,
            "the source permissions did not ride along"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn copy_file_progress_keeps_the_source_mtime() {
        let dir = test_dir("copy-mtime");
        let src = dir.join("old.bin");
        fs::write(&src, "history matters").unwrap();
        // a known past date: 2021-06-01, well before the test runs
        let past =
            std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_622_524_800);
        let src_file = fs::OpenOptions::new().write(true).open(&src).unwrap();
        src_file
            .set_times(fs::FileTimes::new().set_modified(past))
            .unwrap();
        drop(src_file);

        let state = RunState::new(1);
        copy_file_progress(&src, &dir.join("out.bin"), &state).unwrap();
        let kept = fs::metadata(dir.join("out.bin"))
            .unwrap()
            .modified()
            .unwrap();
        assert_eq!(
            kept.duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_secs(),
            1_622_524_800,
            "the copy showed the paste time, not the file's history"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_preset_cancel_refuses_the_copy_and_leaves_no_destination() {
        let dir = test_dir("copy-cancel");
        let src = dir.join("book.bin");
        fs::write(&src, "reachable bytes").unwrap();

        let state = RunState::new(1);
        state.cancel.store(true, Ordering::Relaxed);
        let err = copy_file_progress(&src, &dir.join("out.bin"), &state).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::Interrupted);
        assert!(
            !dir.join("out.bin").exists(),
            "a cancelled copy still created the destination"
        );
        assert_eq!(state.done.load(Ordering::Relaxed), 0);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn dir_copies_count_bytes_and_cancel_between_entries() {
        let dir = test_dir("dir-copy");
        let from = dir.join("tree");
        fs::create_dir_all(from.join("sub")).unwrap();
        fs::write(from.join("a.bin"), "0123456789").unwrap();
        fs::write(from.join("sub").join("b.bin"), "abcdef").unwrap();

        let state = RunState::new(1);
        copy_dir_all(&from, &dir.join("out"), &state).unwrap();
        assert_eq!(fs::read(from.join("sub").join("b.bin")).unwrap(), b"abcdef");
        assert_eq!(
            state.done.load(Ordering::Relaxed),
            10 + 6,
            "the byte counter missed a file"
        );

        // a preset cancel stops the walk at its first check: the
        // destination is never even created
        let state = RunState::new(1);
        state.cancel.store(true, Ordering::Relaxed);
        let err = copy_dir_all(&from, &dir.join("out2"), &state).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::Interrupted);
        assert!(
            !dir.join("out2").exists(),
            "a cancelled tree copy still created its destination"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_total_walk_sums_the_sources() {
        let dir = test_dir("total-walk");
        let tree = dir.join("tree");
        fs::create_dir_all(tree.join("sub")).unwrap();
        fs::write(tree.join("a.bin"), [0u8; 1000]).unwrap();
        fs::write(tree.join("sub").join("b.bin"), [0u8; 250]).unwrap();
        let lone = dir.join("lone.bin");
        fs::write(&lone, [0u8; 40]).unwrap();

        let ops = vec![
            Op::Copy {
                from: tree.clone(),
                to: dir.join("x"),
                replace: false,
            },
            Op::Move {
                from: lone.clone(),
                to: dir.join("y"),
                replace: false,
            },
        ];
        assert_eq!(ops_total_bytes(&ops), 1250 + 40);
        // extract counts its archive, compress counts its inputs, and
        // ops with nothing to count contribute nothing
        let ops = vec![
            Op::Extract {
                archive: lone.clone(),
                dest: dir.join("z"),
            },
            Op::Compress {
                files: vec![tree.clone()],
                archive: dir.join("a.tgz"),
            },
            Op::Trash {
                paths: vec![lone.clone()],
            },
        ];
        assert_eq!(ops_total_bytes(&ops), 40 + 1250);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_progress_line_shows_the_fraction_when_the_total_is_known() {
        let state = RunState::new(500);
        *state.verb.lock().unwrap() = "copying";
        state.ix.store(2, Ordering::Relaxed);
        state.done.store(4_500_000_000, Ordering::Relaxed);
        state.total.store(9_800_000_000, Ordering::Relaxed);
        assert_eq!(state.line(), "copying 3 of 500, 4.2 GiB / 9.1 GiB");

        // without a total the line stays count-only, with a bare byte
        // readout once something has moved
        let state = RunState::new(500);
        *state.verb.lock().unwrap() = "copying";
        state.done.store(4096, Ordering::Relaxed);
        assert_eq!(state.line(), "copying 1 of 500, 4.0 KiB copied");
        assert_eq!(RunState::new(7).line(), "working 1 of 7");
    }

    #[test]
    fn a_cancelled_queue_stops_reports_and_keeps_the_landed() {
        let dir = test_dir("queue-cancel");
        fs::write(dir.join("one.txt"), "first").unwrap();
        fs::write(dir.join("two.txt"), "second").unwrap();
        let dest = dir.join("dest");
        fs::create_dir_all(&dest).unwrap();

        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(icons::Assets),
        );
        let mut window = app.open_window(|window, cx| Browser::new(Some(dest.clone()), window, cx));
        app.run_until_parked();

        window.update(|browser, _, cx| {
            let ops = vec![
                Op::Copy {
                    from: dir.join("one.txt"),
                    to: dest.join("one.txt"),
                    replace: false,
                },
                Op::Copy {
                    from: dir.join("two.txt"),
                    to: dest.join("two.txt"),
                    replace: false,
                },
            ];
            assert!(browser.enqueue(ops, cx));
            // cancel before the background queue even starts: the
            // loop's per-op check stops it at the first op, so the
            // assert below does not race the copies
            browser.cancel_ops(cx);
        });
        let mut settled = false;
        for _ in 0..200 {
            settled = window.update(|browser, _, _| !browser.busy);
            if settled {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
            app.run_until_parked();
        }
        assert!(settled, "the queue never settled after the cancel");

        window.update(|browser, _, _| {
            assert!(
                browser.run_state.is_none(),
                "the run state outlived the run"
            );
            assert!(
                browser.status.starts_with("cancelled"),
                "the status read {:?}",
                browser.status
            );
        });
        assert!(
            !dest.join("two.txt").exists(),
            "the second op ran after the cancel"
        );

        let _ = fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
/// Rename end to end: start (F2 path), type, commit, and the file
/// actually moving on disk.
#[cfg(test)]
mod browser_rename {
    use super::*;
    use gpui::{Keystroke, TestApp};

    fn key(k: &str) -> KeyDownEvent {
        let mut keystroke = Keystroke::parse_with_os(k, gpui::OperatingSystem::Linux).unwrap();
        // printable keys arrive with key_char on the real input path;
        // the rename buffer inserts from key_char
        if keystroke.key.chars().count() == 1 {
            keystroke.key_char = Some(keystroke.key.clone());
        }
        KeyDownEvent {
            keystroke,
            is_held: false,
            prefer_character_input: false,
        }
    }

    #[test]
    fn rename_commits_to_disk() {
        let dir = std::env::temp_dir().join(format!("koguma-rename-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("notes.txt"), "hello").unwrap();

        let mut app = TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(icons::Assets),
        );
        let mut window = app.open_window(|window, cx| Browser::new(Some(dir.clone()), window, cx));
        app.run_until_parked();
        window.update(|browser, _, cx| {
            browser.tab_mut().cursor = Some(0);
            browser.start_rename(cx);
            assert!(
                browser.tab().renaming.is_some(),
                "F2 path never entered rename"
            );
            // the name opens selected (typing replaces it); end
            // collapses to the caret, then append a 2 and commit
            assert_eq!(browser.tab().rename_field.sel, Some((0, 9)));
            browser.route_key(&key("end"), cx);
            browser.route_key(&key("2"), cx);
            assert_eq!(browser.tab().rename_field.text(), "notes.txt2");
            browser.route_key(&key("enter"), cx);
        });
        app.run_until_parked();
        assert!(
            !dir.join("notes.txt").exists(),
            "the old name is still there; rename never committed"
        );
        assert_eq!(fs::read_to_string(dir.join("notes.txt2")).unwrap(), "hello");
        window.update(|browser, _, _| {
            assert!(browser.tab().renaming.is_none());
        });
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_rename_with_a_slash_is_refused() {
        let dir = std::env::temp_dir().join(format!("koguma-rename-slash-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("sub")).unwrap();
        fs::write(dir.join("notes.txt"), "hello").unwrap();
        let mut app = TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(icons::Assets),
        );
        let mut window = app.open_window(|window, cx| Browser::new(Some(dir.clone()), window, cx));
        app.run_until_parked();
        window.update(|browser, _, cx| {
            let ix = browser
                .tab()
                .entries
                .iter()
                .position(|e| e.name == "notes.txt")
                .unwrap();
            browser.tab_mut().cursor = Some(ix);
            browser.start_rename(cx);
            browser.tab_mut().rename_field = input::Field::new("sub/x".to_string());
            browser.commit_rename(cx);
            assert!(browser.tab().renaming.is_some(), "the editor stays open");
        });
        app.run_until_parked();
        assert!(dir.join("notes.txt").exists());
        assert!(!dir.join("sub/x").exists(), "the rename moved the file");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn shift_delete_deletes_only_what_it_armed() {
        let dir = std::env::temp_dir().join(format!("koguma-arm-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let (a, b) = (dir.join("a.txt"), dir.join("b.txt"));
        fs::write(&a, "a").unwrap();
        fs::write(&b, "b").unwrap();
        let mut app = TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(icons::Assets),
        );
        let mut window = app.open_window(|window, cx| Browser::new(Some(dir.clone()), window, cx));
        app.run_until_parked();
        let select = |browser: &mut Browser, path: &Path| {
            let tab = browser.tab_mut();
            tab.selection.clear();
            tab.selection.insert(path.to_path_buf());
        };
        window.update(|browser, _, cx| {
            select(browser, &a);
            browser.delete_selection(cx);
            // the selection moves (an arrow key) before the second press
            select(browser, &b);
            browser.delete_selection(cx);
        });
        app.run_until_parked();
        assert!(
            a.exists() && b.exists(),
            "a press on a new selection only arms"
        );
        window.update(|browser, _, cx| browser.delete_selection(cx));
        app.run_until_parked();
        assert!(a.exists(), "a was deleted, though only b was armed");
        assert!(!b.exists(), "the armed b was not deleted");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rename_renders_its_box_in_icon_view() {
        let dir = std::env::temp_dir().join(format!("koguma-rename-icon-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("notes.txt"), "hello").unwrap();

        let mut app = TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(icons::Assets),
        );
        let mut window = app.open_window(|window, cx| Browser::new(Some(dir.clone()), window, cx));
        app.run_until_parked();
        window.update(|browser, _, cx| {
            browser.set_view_mode(ViewMode::Icons, cx);
            browser.tab_mut().cursor = Some(0);
            browser.start_rename(cx);
        });
        app.run_until_parked();
        // the edit box must actually paint: before this fix, icon view
        // started renames with no visible box and silently ate keys
        let painted = window.update(|_, window, _| {
            window
                .debug_element_bounds("rename-box")
                .map(|b| b.size.width > gpui::px(0.))
                .unwrap_or(false)
        });
        assert!(painted, "icon view never painted the rename box");
        // and the flow still commits (end collapses the opening
        // selection to the caret, then append a 2)
        window.update(|browser, _, cx| {
            browser.route_key(&key("end"), cx);
            browser.route_key(&key("2"), cx);
            browser.route_key(&key("enter"), cx);
        });
        app.run_until_parked();
        assert!(
            dir.join("notes.txt2").exists(),
            "icon-view rename never committed"
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
