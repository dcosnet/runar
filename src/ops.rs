//! File-operations engine — copy / move / delete / trash / create / rename.
//!
//! Everything here is plain `std::fs` + `tokio::fs`. No D-Bus, no gvfs, no
//! FUSE, no desktop-spec compliance layer: the trash is an ordinary
//! directory runar owns, and every move is a rename — or a copy + delete
//! when the two ends live on different filesystems.
//!
//! ## Trash
//!
//! Trashed items sit at the top level of `~/.config/runar/trash/`, next to
//! the config files. Because it is just a directory it can be browsed in
//! runar like any other folder, and used from a shell
//! (`mv file ~/.config/runar/trash/`).
//!
//! To undo a trash, runar must know where an item came from. Each item
//! gets a one-line record file in the hidden sibling
//! `~/.config/runar/.trash-records/`, named after the item, holding the
//! absolute path it was removed from. Items with no record (dropped in by
//! hand) are restored to the home directory.
//!
//! ## Progress and cancellation
//!
//! Every long-running operation takes a [`JobHandle`]: a shared progress
//! record the operation keeps up to date, and a cancel flag the UI can
//! raise. The UI polls the record and never has to talk to the operation.
//! Files are copied in 1 MiB chunks and the flag is checked between
//! chunks and between items, so a cancel is noticed promptly even inside a
//! huge file. Cancelling stops cleanly:
//!
//!   * items that finished stay done, and are recorded so they can be undone;
//!   * the file in progress is removed;
//!   * a folder cut off part-way keeps the files copied so far (recorded too);
//!   * a move is all-or-nothing per item — a cross-filesystem move never
//!     touches its source until the copy is complete, and drops the
//!     partial copy if cancelled.
//!
//! ## Undo / redo model
//!
//! Every user-visible operation returns an [`OpOutcome`] carrying an
//! optional [`FileOp`] record. The UI pushes that record onto its undo
//! stack. [`apply_inverse`] performs the inverse of a record and returns
//! a NEW record describing what the inverse actually did — which is
//! exactly the redo entry. Undo and redo are therefore the same code
//! path applied to opposite stacks. Move-style records are always
//! `(where it was, where it is now)`.
//!
//! Permanent deletion and emptying the trash return no record: their
//! results cannot be inverted.

use std::future::Future;
use std::io;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use tokio::fs;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// How much of a file is read and written per step while copying.
const CHUNK_BYTES: usize = 1024 * 1024;

/// A recorded, invertible file operation (the undo/redo currency).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileOp {
    /// Files/dirs created by the user (New Folder, New File, template
    /// copies). Inverse: move them to the trash.
    Created { paths: Vec<PathBuf> },
    /// `from` was renamed to `to`. Inverse: rename back.
    Renamed { from: PathBuf, to: PathBuf },
    /// Copies: `(source, created_destination)` pairs. Inverse: trash the
    /// destinations.
    Copied { pairs: Vec<(PathBuf, PathBuf)> },
    /// Moves: `(where it was, where it is now)` pairs. Inverse: move each
    /// one back.
    Moved { pairs: Vec<(PathBuf, PathBuf)> },
    /// Trashed items: `(path_inside_the_trash, original_location)` pairs.
    /// Inverse: restore.
    Trashed { pairs: Vec<(PathBuf, PathBuf)> },
}

/// What an operation did, for status-bar feedback and the undo stack.
#[derive(Debug, Clone)]
pub struct OpOutcome {
    /// Human-readable summary, shown in the status bar.
    pub summary: String,
    /// Record for the undo stack, if the operation is invertible.
    pub record: Option<FileOp>,
    /// True when the caller should rescan the current directory.
    pub touched_cwd: bool,
    /// True when the operation stopped early because it was cancelled.
    /// `summary` and `record` then describe what was done up to that point.
    pub cancelled: bool,
    /// Set when the operation stopped on an error after some items were
    /// already done: `record` still covers those, so undo can take them
    /// back, and the job is reported as failed with this message.
    pub error: Option<String>,
}

impl OpOutcome {
    fn new(summary: impl Into<String>, record: Option<FileOp>) -> Self {
        Self {
            summary: summary.into(),
            record,
            touched_cwd: true,
            cancelled: false,
            error: None,
        }
    }

    fn with_cancelled(mut self, cancelled: bool) -> Self {
        self.cancelled = cancelled;
        self
    }

    /// Attach the error a batch stopped on (see [`OpOutcome::error`]).
    fn with_error(mut self, error: Option<String>) -> Self {
        if let Some(e) = &error {
            self.summary.push_str(&format!("; stopped: {e}"));
        }
        self.error = error;
        self
    }
}

/// A batch that failed before doing anything is a plain error; one that
/// failed part-way is an outcome carrying the error, so the items already
/// done keep their undo record.
fn fail_if_nothing_done(done: usize, failure: &Option<String>) -> Result<(), String> {
    match failure {
        Some(e) if done == 0 => Err(e.clone()),
        _ => Ok(()),
    }
}

/// Result alias used throughout this module.
pub type OpResult = Result<OpOutcome, String>;

fn ioerr(e: io::Error) -> String {
    e.to_string()
}

// --- Job handle: progress + cancellation --------------------------------------

/// How far through an operation is. Files are what gets counted: folders
/// and symlinks take no measurable time on their own.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct JobProgress {
    /// The file being worked on right now.
    pub current: Option<PathBuf>,
    pub files_done: usize,
    pub files_total: usize,
    pub bytes_done: u64,
    pub bytes_total: u64,
}

/// The UI's handle on a running operation: it reads progress from here and
/// raises the cancel flag. Cheap to clone; the operation holds the other
/// end. The default handle works for anything (and never cancels).
#[derive(Clone, Default)]
pub struct JobHandle {
    shared: Arc<Shared>,
}

#[derive(Default)]
struct Shared {
    progress: Mutex<JobProgress>,
    cancel: AtomicBool,
    /// Test hook: cancel by itself once this many files are done.
    #[cfg(test)]
    cancel_after: Option<usize>,
}

impl JobHandle {
    /// Ask the operation to stop at its next check point.
    pub fn cancel(&self) {
        self.shared.cancel.store(true, Ordering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.shared.cancel.load(Ordering::Relaxed)
    }

    pub fn snapshot(&self) -> JobProgress {
        self.shared
            .progress
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn update(&self, change: impl FnOnce(&mut JobProgress)) {
        let mut progress = self
            .shared
            .progress
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        change(&mut progress);
    }

    /// One more file is completely done.
    fn file_done(&self) {
        self.update(|p| p.files_done += 1);
        #[cfg(test)]
        if let Some(limit) = self.shared.cancel_after {
            if self.snapshot().files_done >= limit {
                self.cancel();
            }
        }
    }
}

/// Bookkeeping threaded through the recursive copy: the job, and the count
/// of files that could not be copied (see `copy_item`).
struct Ctx<'a> {
    job: &'a JobHandle,
    skipped: &'a AtomicUsize,
}

/// Existence test that does not follow symlinks, so a dangling link
/// counts as present (`Path::exists` says false, which would leave such
/// entries impossible to trash or delete).
fn present(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok()
}

// --- runar's own directories -------------------------------------------------

#[cfg(test)]
std::thread_local! {
    /// Test-only stand-in for runar's root directory. Thread-local
    /// because `#[tokio::test]` uses a current-thread runtime, so
    /// parallel tests on other threads never see each other's override.
    static ROOT_OVERRIDE: std::cell::RefCell<Option<PathBuf>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
pub(crate) fn set_root_for_tests(root: Option<PathBuf>) {
    ROOT_OVERRIDE.with_borrow_mut(|o| *o = root);
}

#[cfg(test)]
fn root_override() -> Option<PathBuf> {
    ROOT_OVERRIDE.with_borrow(|o| o.clone())
}

#[cfg(not(test))]
fn root_override() -> Option<PathBuf> {
    None
}

/// runar's root directory (`~/.config/runar/`), where the config files,
/// the trash, and the templates all live.
fn runar_root() -> PathBuf {
    root_override().unwrap_or_else(crate::config::config_dir)
}

/// The trash: a plain directory holding trashed items at its top level.
pub fn trash_dir() -> PathBuf {
    runar_root().join("trash")
}

/// Directory of restore records (one small text file per trashed item).
fn trash_records_dir() -> PathBuf {
    runar_root().join(".trash-records")
}

/// True if `path` is the trash directory. Compares resolved paths so a
/// symlinked home directory doesn't defeat the check.
pub fn is_trash_dir(dir: &Path) -> bool {
    match (std::fs::canonicalize(dir), std::fs::canonicalize(trash_dir())) {
        (Ok(a), Ok(b)) => a == b,
        _ => dir == trash_dir(),
    }
}

/// True if `path` is an item sitting in the trash.
fn inside_trash(path: &Path) -> bool {
    path.parent().is_some_and(is_trash_dir)
}

/// Number of items in the trash. Blocking; call from a background task.
pub fn trash_count_sync() -> usize {
    std::fs::read_dir(trash_dir())
        .map(|rd| rd.flatten().count())
        .unwrap_or(0)
}

/// Directory the "New from Template" picker reads.
pub fn templates_dir() -> PathBuf {
    runar_root().join("templates")
}

/// Files in the templates directory, sorted by name: `(name, full path)`.
pub fn list_templates() -> Vec<(String, PathBuf)> {
    let mut out = Vec::new();
    if let Ok(rd) = std::fs::read_dir(templates_dir()) {
        for entry in rd.flatten() {
            if entry.file_type().map(|t| t.is_file()).unwrap_or(false) {
                let name = entry.file_name().to_string_lossy().into_owned();
                out.push((name, entry.path()));
            }
        }
    }
    out.sort();
    out
}

// --- Path-text codec ---------------------------------------------------------

/// Percent-encode a path for storage in a text file: unreserved characters
/// (RFC 3986 §2.3) pass through, every other byte becomes `%XX`. Lossless
/// for arbitrary (including non-UTF-8) file names, and the result can
/// never contain a newline or `/`.
pub fn percent_encode(path: &Path) -> String {
    let bytes = path.as_os_str().as_encoded_bytes();
    let mut out = String::with_capacity(bytes.len());
    for &b in bytes {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Decode a [`percent_encode`]d string back into a path. Malformed
/// sequences are kept literally rather than failing the restore.
pub fn percent_decode(s: &str) -> PathBuf {
    use std::os::unix::ffi::OsStrExt;
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = &bytes[i + 1..i + 3];
            if let Ok(s) = std::str::from_utf8(hex) {
                if let Ok(v) = u8::from_str_radix(s, 16) {
                    out.push(v);
                    i += 3;
                    continue;
                }
            }
            out.push(b'%');
            i += 1;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    PathBuf::from(std::ffi::OsStr::from_bytes(&out))
}

// --- Collision handling ------------------------------------------------------

/// Return a path in `dir` that doesn't collide with an existing entry:
/// `dir/name` if free, otherwise `dir/"stem (copy).ext"`, then
/// `"stem (copy 2).ext"`, `"stem (copy 3).ext"`, …
pub fn unique_sibling(dir: &Path, name: &str) -> PathBuf {
    let direct = dir.join(name);
    if !present(&direct) {
        return direct;
    }
    let stem = Path::new(name)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(name);
    let ext = Path::new(name).extension().and_then(|e| e.to_str());
    let with_suffix = |suffix: &str| -> String {
        match ext {
            Some(e) => format!("{stem} {suffix}.{e}"),
            None => format!("{stem} {suffix}"),
        }
    };
    let candidate = dir.join(with_suffix("(copy)"));
    if !present(&candidate) {
        return candidate;
    }
    for n in 2..u32::MAX {
        let candidate = dir.join(with_suffix(&format!("(copy {n})")));
        if !present(&candidate) {
            return candidate;
        }
    }
    // Astronomically unreachable; fall back to the colliding name.
    direct
}

/// Uniquify a name inside the trash: `name`, `name.2`, `name.3`, …
fn unique_in_trash(files_dir: &Path, name: &str) -> PathBuf {
    let direct = files_dir.join(name);
    if !present(&direct) {
        return direct;
    }
    for n in 2..u32::MAX {
        let candidate = files_dir.join(format!("{name}.{n}"));
        if !present(&candidate) {
            return candidate;
        }
    }
    direct
}

// --- Core single-item primitives ----------------------------------------------

/// How a copy ended. `Cancelled` leaves nothing of the item behind;
/// `CancelledWithRemainder` is a folder cut off part-way, whose finished
/// files are still at the destination.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Copied {
    Complete,
    Cancelled,
    CancelledWithRemainder,
}

/// Copy `input` to `output` a chunk at a time, reporting progress and
/// checking for cancellation between chunks. `Ok(false)` means cancelled.
async fn pump(input: &mut fs::File, output: &mut fs::File, job: &JobHandle) -> io::Result<bool> {
    let mut buffer = vec![0u8; CHUNK_BYTES];
    loop {
        if job.is_cancelled() {
            return Ok(false);
        }
        let read = input.read(&mut buffer).await?;
        if read == 0 {
            return Ok(true);
        }
        output.write_all(&buffer[..read]).await?;
        job.update(|p| p.bytes_done += read as u64);
    }
}

/// Copy one regular file. A file cut off or failing is removed again, so
/// no half-written file is left behind.
async fn copy_file(
    src: &Path,
    dst: &Path,
    meta: &std::fs::Metadata,
    ctx: &Ctx<'_>,
) -> io::Result<Copied> {
    ctx.job.update(|p| p.current = Some(src.to_path_buf()));
    let mut input = fs::File::open(src).await?;
    // `create_new` rather than truncate: the destination was chosen to be
    // free, and if it isn't, something is wrong — never overwrite.
    let mut output = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dst)
        .await?;
    // tokio hands writes to a blocking thread: `flush` waits for the last
    // one and surfaces its error. Without it a failed final write went
    // unnoticed, and a cross-device move then deleted the source.
    let pumped = match pump(&mut input, &mut output, ctx.job).await {
        Ok(true) => output.flush().await.map(|()| true),
        other => other,
    };
    match pumped {
        Ok(true) => {}
        Ok(false) => {
            drop(output);
            let _ = fs::remove_file(dst).await;
            return Ok(Copied::Cancelled);
        }
        Err(e) => {
            drop(output);
            let _ = fs::remove_file(dst).await;
            return Err(e);
        }
    }
    drop(output);
    // Carry the permission bits over, as `fs::copy` does.
    fs::set_permissions(dst, meta.permissions()).await?;
    ctx.job.file_done();
    Ok(Copied::Complete)
}

/// Recursively copy `src` to `dst`. `dst` must not exist. Symlinks are
/// reproduced as symlinks (never followed).
///
/// Boxed because the recursion (dir → children) can't express a finite
/// future size otherwise.
fn copy_item<'a>(
    src: &'a Path,
    dst: &'a Path,
    ctx: &'a Ctx<'a>,
) -> Pin<Box<dyn Future<Output = io::Result<Copied>> + Send + 'a>> {
    Box::pin(async move {
        if ctx.job.is_cancelled() {
            return Ok(Copied::Cancelled);
        }
        let meta = fs::symlink_metadata(src).await?;
        let file_type = meta.file_type();
        if file_type.is_symlink() {
            let target = fs::read_link(src).await?;
            fs::symlink(target, dst).await?;
            return Ok(Copied::Complete);
        }
        if meta.is_dir() {
            ctx.job.update(|p| p.current = Some(src.to_path_buf()));
            // `all`, not `create_dir`: the destination folder itself may
            // have been removed since the copy was asked for.
            fs::create_dir_all(dst).await?;
            let mut rd = fs::read_dir(src).await?;
            let mut outcome = Copied::Complete;
            while let Some(child) = rd.next_entry().await? {
                if ctx.job.is_cancelled() {
                    outcome = Copied::CancelledWithRemainder;
                    break;
                }
                let child_dst = dst.join(child.file_name());
                if copy_item(&child.path(), &child_dst, ctx).await? != Copied::Complete {
                    outcome = Copied::CancelledWithRemainder;
                    break;
                }
            }
            // The folder's own permissions go on last: a read-only source
            // folder must still accept the contents being copied into it.
            fs::set_permissions(dst, meta.permissions()).await?;
            return Ok(outcome);
        }
        if !file_type.is_file() {
            // A socket, FIFO, or device node has no contents to copy, and
            // opening a FIFO for reading blocks until something writes to
            // it. Leave it out and let the summary say so.
            ctx.skipped.fetch_add(1, Ordering::Relaxed);
            return Ok(Copied::Complete);
        }
        copy_file(src, dst, &meta, ctx).await
    })
}

/// Recursively delete `path` (file, symlink, or directory). Symlinks are
/// unlinked, never followed. `Ok(false)` means cancelled part-way.
async fn delete_item(path: &Path, job: &JobHandle) -> io::Result<bool> {
    // Iterative, with a stack: a fixed-size future, and a tree of any
    // depth costs no recursion.
    let mut stack = vec![path.to_path_buf()];
    while let Some(target) = stack.pop() {
        if job.is_cancelled() {
            return Ok(false);
        }
        let meta = fs::symlink_metadata(&target).await?;
        if !meta.is_dir() {
            fs::remove_file(&target).await?;
            if meta.is_file() {
                job.file_done();
            }
            continue;
        }
        let mut rd = fs::read_dir(&target).await?;
        let mut children = Vec::new();
        while let Some(child) = rd.next_entry().await? {
            children.push(child.path());
        }
        if children.is_empty() {
            fs::remove_dir(&target).await?;
        } else {
            // Back on the stack beneath its children: by the time it comes
            // up again they are gone.
            stack.push(target);
            stack.extend(children);
        }
    }
    Ok(true)
}

/// Delete `path` outright, ignoring errors. Used to drop a copy this
/// module has just made and is throwing away.
async fn discard(path: &Path) {
    let _ = delete_item(path, &JobHandle::default()).await;
}

/// Copy `src` to `dst`, then delete `src`: the cross-filesystem fallback
/// for [`move_item`], and the behavior of `mv` across devices.
async fn move_by_copy(src: &Path, dst: &Path, ctx: &Ctx<'_>) -> io::Result<Copied> {
    let copied = match copy_item(src, dst, ctx).await {
        Ok(c) => c,
        Err(e) => {
            // The source is intact; leave no half-copied tree behind.
            discard(dst).await;
            return Err(e);
        }
    };
    match copied {
        Copied::Complete => {
            // The move is committed from here on: the source goes even if
            // the cancel flag is raised during its deletion.
            delete_item(src, &JobHandle::default()).await?;
            Ok(Copied::Complete)
        }
        _ => {
            // Nothing moved: drop the partial copy, the source is intact.
            discard(dst).await;
            Ok(Copied::Cancelled)
        }
    }
}

/// Move `src` to `dst`. Tries `rename` first (atomic, same-filesystem);
/// on `EXDEV` falls back to copy + delete. Without the fallback, moving
/// anything from `/tmp` (often tmpfs) into the home directory's trash
/// fails with "Invalid cross-device link".
///
/// `files` / `bytes` are the amounts of work `src` represents, so a
/// rename — which does them all at once — can book them as done.
async fn move_item(
    src: &Path,
    dst: &Path,
    files: usize,
    bytes: u64,
    ctx: &Ctx<'_>,
) -> io::Result<Copied> {
    const EXDEV: i32 = 18;
    match fs::rename(src, dst).await {
        Ok(()) => {
            ctx.job.update(|p| {
                p.current = Some(src.to_path_buf());
                p.files_done += files;
                p.bytes_done += bytes;
            });
            Ok(Copied::Complete)
        }
        Err(e) if e.raw_os_error() == Some(EXDEV) => move_by_copy(src, dst, ctx).await,
        Err(e) => Err(e),
    }
}

/// Reject copying/moving a folder into itself (or into a subfolder of
/// itself): the copy would recurse forever and the move fails at
/// rename(2) with an unintelligible error.
fn overlaps(src: &Path, dest_dir: &Path) -> bool {
    dest_dir.starts_with(src)
}

/// `(regular files, their bytes)` under each source, recursively.
fn measure_sync(sources: &[PathBuf]) -> Vec<(usize, u64)> {
    sources
        .iter()
        .map(|src| {
            let Ok(meta) = std::fs::symlink_metadata(src) else {
                return (0, 0);
            };
            if !meta.is_dir() {
                return if meta.is_file() { (1, meta.len()) } else { (0, 0) };
            }
            let mut files = 0usize;
            let mut bytes = 0u64;
            for e in walkdir::WalkDir::new(src)
                .follow_links(false)
                .into_iter()
                .filter_map(Result::ok)
            {
                if e.file_type().is_file() {
                    files += 1;
                    bytes += e.metadata().map(|m| m.len()).unwrap_or(0);
                }
            }
            (files, bytes)
        })
        .collect()
}

/// Count the work in `sources` (off the UI thread) and prime the job's
/// totals, so a progress bar can show a real fraction.
async fn measure(sources: &[PathBuf], job: &JobHandle) -> Vec<(usize, u64)> {
    let paths = sources.to_vec();
    let work = tokio::task::spawn_blocking(move || measure_sync(&paths))
        .await
        .unwrap_or_default();
    job.update(|p| {
        p.files_total = work.iter().map(|w| w.0).sum();
        p.bytes_total = work.iter().map(|w| w.1).sum();
    });
    work
}

/// The first line of a summary: what was done, or what had been done when
/// the operation was cancelled.
fn summary_line(head: String, missing: usize, skipped: usize, job: &JobHandle, cancelled: bool) -> String {
    let mut line = if cancelled {
        let p = job.snapshot();
        format!(
            "cancelled with {} of {} file(s) done — {head}",
            p.files_done, p.files_total
        )
    } else {
        head
    };
    if missing > 0 {
        line.push_str(&format!(" ({missing} already gone)"));
    }
    if skipped > 0 {
        line.push_str(&format!(" ({skipped} special file(s) skipped)"));
    }
    line
}

// --- Trash mechanics ----------------------------------------------------------

/// The record file describing a trashed item.
fn record_path_for(trash_path: &Path) -> Option<PathBuf> {
    let name = trash_path.file_name()?;
    Some(trash_records_dir().join(format!(
        "{}.origin",
        percent_encode(Path::new(name))
    )))
}

/// Write the restore record for the item at `trash_path`.
fn write_record(trash_path: &Path, original: &Path) -> io::Result<()> {
    let Some(record) = record_path_for(trash_path) else {
        return Ok(());
    };
    std::fs::create_dir_all(trash_records_dir())?;
    std::fs::write(record, format!("{}\n", percent_encode(original)))
}

/// Keep a trashed item's restore record filed under its current name.
/// No-op for items outside the trash.
fn rename_record(old: &Path, new: &Path) {
    if inside_trash(old) {
        if let (Some(from), Some(to)) = (record_path_for(old), record_path_for(new)) {
            let _ = std::fs::rename(from, to);
        }
    }
}

/// The path a trashed item was removed from, if runar recorded one.
pub fn trash_original_of(trash_path: &Path) -> Option<PathBuf> {
    let record = std::fs::read_to_string(record_path_for(trash_path)?).ok()?;
    let line = record.lines().next()?;
    if line.is_empty() {
        return None;
    }
    Some(percent_decode(line))
}

// --- Public operations --------------------------------------------------------

/// Copy `sources` into `dest_dir`, uniquifying on collision. Skips
/// sources that vanished mid-flight (reported in the summary).
pub async fn copy_into(sources: Vec<PathBuf>, dest_dir: PathBuf, job: JobHandle) -> OpResult {
    let work = measure(&sources, &job).await;
    let skipped = AtomicUsize::new(0);
    let ctx = Ctx {
        job: &job,
        skipped: &skipped,
    };
    let mut pairs = Vec::new();
    let mut missing = 0usize;
    let mut cancelled = false;
    let mut failure = None;
    for (src, _) in sources.iter().zip(&work) {
        if job.is_cancelled() {
            cancelled = true;
            break;
        }
        let Some(name) = src.file_name().map(|n| n.to_string_lossy().into_owned()) else {
            continue;
        };
        if overlaps(src, &dest_dir) {
            return Err(format!("cannot copy “{}” into itself", src.display()));
        }
        if !present(src) {
            missing += 1;
            continue;
        }
        let dst = unique_sibling(&dest_dir, &name);
        match copy_item(src, &dst, &ctx).await {
            Ok(Copied::Complete) => pairs.push((src.clone(), dst)),
            // A folder cut off part-way keeps the files that finished;
            // recording it lets undo take them back.
            Ok(Copied::CancelledWithRemainder) => {
                pairs.push((src.clone(), dst));
                cancelled = true;
                break;
            }
            Ok(Copied::Cancelled) => {
                cancelled = true;
                break;
            }
            Err(e) => {
                // `dst` is a fresh name this copy created: drop what part
                // of it was written.
                discard(&dst).await;
                failure = Some(format!("{}: {e}", src.display()));
                break;
            }
        }
    }
    let n = pairs.len();
    fail_if_nothing_done(n, &failure)?;
    Ok(OpOutcome::new(
        summary_line(
            format!("copied {n} item(s) to {}", dest_dir.display()),
            missing,
            skipped.load(Ordering::Relaxed),
            &job,
            cancelled,
        ),
        if n == 0 { None } else { Some(FileOp::Copied { pairs }) },
    )
    .with_cancelled(cancelled)
    .with_error(failure))
}

/// Move `sources` into `dest_dir` (cut & paste). Moving an item into the
/// directory it already lives in is a no-op skip. Collisions are
/// uniquified rather than overwritten.
pub async fn move_into(sources: Vec<PathBuf>, dest_dir: PathBuf, job: JobHandle) -> OpResult {
    let work = measure(&sources, &job).await;
    let skipped = AtomicUsize::new(0);
    let ctx = Ctx {
        job: &job,
        skipped: &skipped,
    };
    let mut pairs = Vec::new();
    let mut skipped_same = 0usize;
    let mut missing = 0usize;
    let mut cancelled = false;
    let mut failure = None;
    for (src, &(files, bytes)) in sources.iter().zip(&work) {
        if job.is_cancelled() {
            cancelled = true;
            break;
        }
        let Some(name) = src.file_name().map(|n| n.to_string_lossy().into_owned()) else {
            continue;
        };
        if overlaps(src, &dest_dir) {
            return Err(format!("cannot move “{}” into itself", src.display()));
        }
        if !present(src) {
            missing += 1;
            continue;
        }
        if src.parent() == Some(dest_dir.as_path()) {
            skipped_same += 1;
            continue;
        }
        let dst = unique_sibling(&dest_dir, &name);
        match move_item(src, &dst, files, bytes, &ctx).await {
            Ok(Copied::Complete) => pairs.push((src.clone(), dst)),
            Ok(_) => {
                cancelled = true;
                break;
            }
            Err(e) => {
                failure = Some(format!("{}: {e}", src.display()));
                break;
            }
        }
    }
    let n = pairs.len();
    fail_if_nothing_done(n, &failure)?;
    let mut line = summary_line(
        format!("moved {n} item(s) to {}", dest_dir.display()),
        missing,
        skipped.load(Ordering::Relaxed),
        &job,
        cancelled,
    );
    if skipped_same > 0 {
        line.push_str(&format!(" ({skipped_same} already there)"));
    }
    Ok(OpOutcome::new(
        line,
        if n == 0 { None } else { Some(FileOp::Moved { pairs }) },
    )
    .with_cancelled(cancelled)
    .with_error(failure))
}

/// Move `sources` to the trash, recording where each one came from.
pub async fn trash_paths(sources: Vec<PathBuf>, job: JobHandle) -> OpResult {
    let files_dir = trash_dir();
    fs::create_dir_all(&files_dir).await.map_err(ioerr)?;
    let work = measure(&sources, &job).await;
    let skipped = AtomicUsize::new(0);
    let ctx = Ctx {
        job: &job,
        skipped: &skipped,
    };
    let mut pairs = Vec::new();
    let mut missing = 0usize;
    let mut cancelled = false;
    let mut failure = None;
    for (src, &(files, bytes)) in sources.iter().zip(&work) {
        // Moving a directory into itself fails at rename(2) anyway, but
        // "Invalid argument" would tell the user nothing.
        if files_dir.starts_with(src) {
            return Err(format!(
                "cannot trash “{}”: it contains the trash",
                src.display()
            ));
        }
        if job.is_cancelled() {
            cancelled = true;
            break;
        }
        if !present(src) {
            missing += 1;
            continue;
        }
        let name = src
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "item".into());
        let trash_path = unique_in_trash(&files_dir, &name);
        match move_item(src, &trash_path, files, bytes, &ctx).await {
            Ok(Copied::Complete) => {
                // The item is in the trash either way: keep its undo
                // record even when the restore record cannot be written.
                let recorded = write_record(&trash_path, src);
                pairs.push((trash_path, src.clone()));
                if let Err(e) = recorded {
                    failure = Some(format!("restore record for {}: {e}", src.display()));
                    break;
                }
            }
            Ok(_) => {
                cancelled = true;
                break;
            }
            Err(e) => {
                failure = Some(format!("{}: {e}", src.display()));
                break;
            }
        }
    }
    let n = pairs.len();
    fail_if_nothing_done(n, &failure)?;
    Ok(OpOutcome::new(
        summary_line(
            format!("moved {n} item(s) to trash"),
            missing,
            skipped.load(Ordering::Relaxed),
            &job,
            cancelled,
        ),
        if n == 0 { None } else { Some(FileOp::Trashed { pairs }) },
    )
    .with_cancelled(cancelled)
    .with_error(failure))
}

/// Restore items from the trash to their recorded original locations.
pub async fn restore_from_trash(trash_paths: Vec<PathBuf>, job: JobHandle) -> OpResult {
    let fallback = crate::config::home_dir().unwrap_or_else(|| PathBuf::from("/"));
    restore_from_trash_to(trash_paths, fallback, job).await
}

/// Restore trashed items; items without a record go to `fallback_dir`.
async fn restore_from_trash_to(
    trash_paths: Vec<PathBuf>,
    fallback_dir: PathBuf,
    job: JobHandle,
) -> OpResult {
    let work = measure(&trash_paths, &job).await;
    let skipped = AtomicUsize::new(0);
    let ctx = Ctx {
        job: &job,
        skipped: &skipped,
    };
    let mut pairs = Vec::new();
    let mut no_record = 0usize;
    let mut cancelled = false;
    let mut failure = None;
    for (tp, &(files, bytes)) in trash_paths.iter().zip(&work) {
        if fs::symlink_metadata(tp).await.is_err() {
            continue;
        }
        if job.is_cancelled() {
            cancelled = true;
            break;
        }
        let (parent, name, had_record) = match trash_original_of(tp) {
            Some(orig) => {
                let parent = orig
                    .parent()
                    .map(|p| p.to_path_buf())
                    .unwrap_or_else(|| PathBuf::from("/"));
                let name = orig
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "restored".into());
                (parent, name, true)
            }
            None => {
                let name = tp
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "restored".into());
                (fallback_dir.clone(), name, false)
            }
        };
        // A missing original folder is recreated rather than failing the
        // restore.
        if let Err(e) = fs::create_dir_all(&parent).await {
            failure = Some(format!("{}: {e}", parent.display()));
            break;
        }
        let dst = unique_sibling(&parent, &name);
        match move_item(tp, &dst, files, bytes, &ctx).await {
            Ok(Copied::Complete) => {
                if let Some(record) = record_path_for(tp) {
                    let _ = fs::remove_file(record).await;
                }
                if !had_record {
                    no_record += 1;
                }
                pairs.push((tp.clone(), dst));
            }
            Ok(_) => {
                cancelled = true;
                break;
            }
            Err(e) => {
                failure = Some(format!("{}: {e}", tp.display()));
                break;
            }
        }
    }
    let n = pairs.len();
    fail_if_nothing_done(n, &failure)?;
    let mut line = summary_line(
        format!("restored {n} item(s) from trash"),
        0,
        skipped.load(Ordering::Relaxed),
        &job,
        cancelled,
    );
    if no_record > 0 {
        line.push_str(&format!(
            " ({no_record} had no record; put back in {})",
            fallback_dir.display()
        ));
    }
    Ok(OpOutcome::new(
        line,
        if n == 0 { None } else { Some(FileOp::Moved { pairs }) },
    )
    .with_cancelled(cancelled)
    .with_error(failure))
}

/// Permanently delete `sources`. Not invertible — no undo record.
pub async fn delete_paths(sources: Vec<PathBuf>, job: JobHandle) -> OpResult {
    measure(&sources, &job).await;
    let mut n = 0usize;
    let mut missing = 0usize;
    let mut cancelled = false;
    for src in &sources {
        if job.is_cancelled() {
            cancelled = true;
            break;
        }
        if !present(src) {
            missing += 1;
            continue;
        }
        job.update(|p| p.current = Some(src.clone()));
        match delete_item(src, &job).await {
            Ok(true) => n += 1,
            Ok(false) => {
                cancelled = true;
                break;
            }
            Err(e) => return Err(format!("{}: {e}", src.display())),
        }
    }
    Ok(OpOutcome::new(
        summary_line(
            format!("deleted {n} item(s) permanently"),
            missing,
            0,
            &job,
            cancelled,
        ),
        None,
    )
    .with_cancelled(cancelled))
}

/// Permanently delete everything in the trash, and all restore records.
/// Not invertible.
pub async fn empty_trash(job: JobHandle) -> OpResult {
    let mut n = 0usize;
    let mut cancelled = false;
    match fs::read_dir(trash_dir()).await {
        Ok(mut rd) => {
            while let Some(entry) = rd.next_entry().await.map_err(ioerr)? {
                if job.is_cancelled() {
                    cancelled = true;
                    break;
                }
                if !delete_item(&entry.path(), &job).await.map_err(ioerr)? {
                    cancelled = true;
                    break;
                }
                n += 1;
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(ioerr(e)),
    }
    // Records go too (including orphans left by hand-deleted items).
    if let Ok(mut rd) = fs::read_dir(trash_records_dir()).await {
        while let Ok(Some(entry)) = rd.next_entry().await {
            let _ = fs::remove_file(entry.path()).await;
        }
    }
    Ok(OpOutcome::new(
        summary_line(
            format!("emptied trash ({n} item(s))"),
            0,
            0,
            &job,
            cancelled,
        ),
        None,
    )
    .with_cancelled(cancelled))
}

/// Rename `path` (in its parent directory) to `new_name`.
pub async fn rename_to(path: PathBuf, new_name: String) -> OpResult {
    if new_name.is_empty() || new_name.contains('/') {
        return Err("invalid name".into());
    }
    let parent = path
        .parent()
        .map(|p| p.to_path_buf())
        .ok_or_else(|| "no parent directory".to_string())?;
    let to = parent.join(&new_name);
    if to == path {
        return Ok(OpOutcome::new("unchanged", None));
    }
    if present(&to) {
        return Err(format!("{new_name} already exists"));
    }
    fs::rename(&path, &to).await.map_err(ioerr)?;
    // A trashed item's restore record is filed under its name.
    rename_record(&path, &to);
    Ok(OpOutcome::new(
        format!("renamed to {new_name}"),
        Some(FileOp::Renamed { from: path, to }),
    ))
}

/// Create a directory `dest_dir/name` (uniquified on collision).
pub async fn create_dir(dest_dir: PathBuf, name: String) -> OpResult {
    let path = unique_sibling(&dest_dir, &name);
    fs::create_dir(&path).await.map_err(ioerr)?;
    Ok(OpOutcome::new(
        format!("created folder {}", path.display()),
        Some(FileOp::Created { paths: vec![path] }),
    ))
}

/// Create an empty file `dest_dir/name` (uniquified on collision).
pub async fn create_file(dest_dir: PathBuf, name: String) -> OpResult {
    let path = unique_sibling(&dest_dir, &name);
    // `create_new`: never truncate a file that appeared since the name was
    // picked.
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .await
        .map_err(ioerr)?;
    Ok(OpOutcome::new(
        format!("created file {}", path.display()),
        Some(FileOp::Created { paths: vec![path] }),
    ))
}

/// Copy a template file into `dest_dir`, keeping the template's name
/// (uniquified on collision).
pub async fn create_from_template(template: PathBuf, dest_dir: PathBuf) -> OpResult {
    let name = template
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "template".into());
    let path = unique_sibling(&dest_dir, &name);
    fs::copy(&template, &path).await.map_err(ioerr)?;
    Ok(OpOutcome::new(
        format!("created {} from template", path.display()),
        Some(FileOp::Created { paths: vec![path] }),
    ))
}

/// Apply the inverse of `op` (undo if `op` came from the undo stack,
/// redo if it came from the redo stack — the math is identical).
/// Returns the record describing what the inverse did, for the opposite
/// stack.
pub async fn apply_inverse(op: FileOp, job: JobHandle) -> OpResult {
    match op {
        FileOp::Created { paths } => trash_paths(paths, job).await,
        FileOp::Renamed { from, to } => {
            if fs::symlink_metadata(&to).await.is_err() {
                return Ok(OpOutcome::new("the renamed item is no longer there", None));
            }
            let parent = from
                .parent()
                .map(|p| p.to_path_buf())
                .unwrap_or_else(|| PathBuf::from("/"));
            let name = from
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "item".into());
            // If something now occupies the old name, uniquify.
            let target = unique_sibling(&parent, &name);
            let skipped = AtomicUsize::new(0);
            let ctx = Ctx {
                job: &job,
                skipped: &skipped,
            };
            move_item(&to, &target, 0, 0, &ctx).await.map_err(ioerr)?;
            rename_record(&to, &target);
            Ok(OpOutcome::new(
                "undo rename",
                Some(FileOp::Renamed { from: to, to: target }),
            ))
        }
        FileOp::Copied { pairs } => {
            let copies: Vec<PathBuf> = pairs.iter().map(|(_, d)| d.clone()).collect();
            trash_paths(copies, job).await
        }
        FileOp::Moved { pairs } => {
            let work = measure(
                &pairs.iter().map(|(_, after)| after.clone()).collect::<Vec<_>>(),
                &job,
            )
            .await;
            let skipped = AtomicUsize::new(0);
            let ctx = Ctx {
                job: &job,
                skipped: &skipped,
            };
            let mut back = Vec::new();
            let mut cancelled = false;
            for ((before, after), &(files, bytes)) in pairs.iter().zip(&work) {
                if fs::symlink_metadata(after).await.is_err() {
                    continue;
                }
                if job.is_cancelled() {
                    cancelled = true;
                    break;
                }
                let parent = before
                    .parent()
                    .map(|p| p.to_path_buf())
                    .unwrap_or_else(|| PathBuf::from("/"));
                let name = before
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "item".into());
                let target = unique_sibling(&parent, &name);
                match move_item(after, &target, files, bytes, &ctx).await {
                    Ok(Copied::Complete) => {
                        if inside_trash(&target) {
                            // Moving back into the trash (redo of a
                            // restore) must carry the restore record
                            // along: the place the item is leaving now is
                            // its original location.
                            write_record(&target, after).map_err(ioerr)?;
                        } else if inside_trash(after) {
                            if let Some(record) = record_path_for(after) {
                                let _ = fs::remove_file(record).await;
                            }
                        }
                        back.push((after.clone(), target));
                    }
                    Ok(_) => {
                        cancelled = true;
                        break;
                    }
                    Err(e) => return Err(format!("{}: {e}", after.display())),
                }
            }
            let record = if back.is_empty() {
                None
            } else {
                Some(FileOp::Moved { pairs: back })
            };
            let head = if record.is_some() {
                "undo move".to_string()
            } else {
                "the moved items are no longer there".to_string()
            };
            Ok(OpOutcome::new(head, record).with_cancelled(cancelled))
        }
        FileOp::Trashed { pairs } => {
            let trashed: Vec<PathBuf> = pairs.iter().map(|(t, _)| t.clone()).collect();
            restore_from_trash(trashed, job).await
        }
    }
}

/// Change permission bits of `path` to `mode` (only the low 12 bits are
/// applied; file-type bits in the stored mode are ignored).
pub async fn set_permissions(path: PathBuf, mode: u32) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    let meta = fs::metadata(&path).await.map_err(ioerr)?;
    let mut perms = meta.permissions();
    perms.set_mode(mode & 0o7777);
    fs::set_permissions(&path, perms).await.map_err(ioerr)?;
    Ok(())
}

/// Recursively compute (total bytes of the files inside, item count) of
/// `path`. Directory entries' own block counts are excluded so the
/// number matches what users expect a folder's size to mean. Blocking
/// (walkdir) — call from `spawn_blocking`.
pub fn recursive_stats_sync(path: &Path) -> (u64, usize) {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(_) => return (0, 0),
    };
    if !meta.is_dir() {
        return (meta.len(), 1);
    }
    let mut bytes = 0u64;
    let mut count = 0usize;
    for entry in walkdir::WalkDir::new(path)
        .follow_links(false)
        .into_iter()
        .skip(1) // don't count the folder itself
    {
        match entry {
            Ok(e) if e.file_type().is_dir() => count += 1,
            Ok(e) => {
                count += 1;
                if let Ok(m) = e.metadata() {
                    bytes += m.len();
                }
            }
            Err(_) => continue,
        }
    }
    (bytes, count)
}

// --- Tests --------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    /// RAII guard pointing runar's root at a scratch directory for the
    /// duration of a test, so the real `~/.config/runar/` is never
    /// touched. No env-var mutation — parallel tests stay deterministic.
    struct RootGuard;
    impl RootGuard {
        fn set(root: &Path) -> Self {
            set_root_for_tests(Some(root.to_path_buf()));
            RootGuard
        }
    }
    impl Drop for RootGuard {
        fn drop(&mut self) {
            set_root_for_tests(None);
        }
    }

    impl JobHandle {
        /// A handle that raises its own cancel flag once `files` files
        /// have been completed, for exercising cancellation deterministically.
        fn cancelling_after(files: usize) -> Self {
            Self {
                shared: Arc::new(Shared {
                    cancel_after: Some(files),
                    ..Shared::default()
                }),
            }
        }
    }

    fn tmpdir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "runar-ops-{tag}-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn names_in(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    fn ctx_of(job: &JobHandle) -> Ctx<'_> {
        Ctx {
            job,
            skipped: &SKIPPED,
        }
    }

    static SKIPPED: AtomicUsize = AtomicUsize::new(0);

    #[tokio::test]
    async fn copy_move_roundtrip() {
        let dir = tmpdir("cm");
        std::fs::write(dir.join("a.txt"), b"hello").unwrap();
        let sub = dir.join("sub");
        std::fs::create_dir(&sub).unwrap();

        let out = copy_into(
            vec![dir.join("a.txt")],
            sub.clone(),
            JobHandle::default(),
        )
        .await
        .unwrap();
        assert!(out.record.is_some());
        assert!(sub.join("a.txt").exists());
        assert!(dir.join("a.txt").exists()); // original kept

        // Collision: second copy uniquifies.
        copy_into(
            vec![dir.join("a.txt")],
            sub.clone(),
            JobHandle::default(),
        )
        .await
        .unwrap();
        assert!(sub.join("a (copy).txt").exists());

        // Move: original gone, destination exists, undo record present.
        let out = move_into(
            vec![dir.join("a.txt")],
            sub.clone(),
            JobHandle::default(),
        )
        .await
        .unwrap();
        assert!(matches!(out.record, Some(FileOp::Moved { .. })));
        assert!(!dir.join("a.txt").exists());
        assert!(sub.join("a.txt").exists());

        // Move into the same dir is a skip.
        let out = move_into(
            vec![sub.join("a.txt")],
            sub.clone(),
            JobHandle::default(),
        )
        .await
        .unwrap();
        assert!(out.record.is_none());
        assert!(sub.join("a.txt").exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn copy_recursive_with_symlink() {
        let dir = tmpdir("rec");
        let srcroot = dir.join("src");
        std::fs::create_dir_all(srcroot.join("nested")).unwrap();
        std::fs::write(srcroot.join("nested/inner.txt"), b"inner").unwrap();
        std::fs::write(srcroot.join("top.txt"), b"top").unwrap();
        std::os::unix::fs::symlink("top.txt", srcroot.join("link")).unwrap();

        copy_into(
            vec![srcroot.clone()],
            dir.join("dst-root"),
            JobHandle::default(),
        )
        .await
        .unwrap();
        let dst = dir.join("dst-root/src");
        assert!(dst.join("nested/inner.txt").exists());
        assert!(dst.join("top.txt").exists());
        assert!(dst.join("link").is_symlink());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn copying_or_moving_a_folder_into_itself_is_refused() {
        let dir = tmpdir("self");
        let inner = dir.join("inner");
        std::fs::create_dir_all(&inner).unwrap();

        let err = copy_into(vec![dir.clone()], inner.clone(), JobHandle::default())
            .await
            .unwrap_err();
        assert!(err.contains("into itself"), "{err}");
        let err = move_into(vec![dir.clone()], inner.clone(), JobHandle::default())
            .await
            .unwrap_err();
        assert!(err.contains("into itself"), "{err}");
        // Nothing was created or moved.
        assert_eq!(names_in(&inner), Vec::<String>::new());
        assert!(dir.join("inner").is_dir());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn cross_filesystem_move_fallback() {
        // `rename` can't be forced to return EXDEV in a unit test, so the
        // fallback itself (copy + delete) is exercised directly.
        let dir = tmpdir("xfs");
        let src = dir.join("src");
        std::fs::create_dir_all(src.join("nested")).unwrap();
        std::fs::write(src.join("nested/f.txt"), b"data").unwrap();

        let dst = dir.join("dst");
        let job = JobHandle::default();
        let outcome = move_by_copy(&src, &dst, &ctx_of(&job)).await.unwrap();
        assert_eq!(outcome, Copied::Complete);
        assert!(!src.exists());
        assert_eq!(
            std::fs::read_to_string(dst.join("nested/f.txt")).unwrap(),
            "data"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn progress_tracks_files_and_bytes() {
        let dir = tmpdir("prog");
        let src = dir.join("src");
        std::fs::create_dir_all(src.join("sub")).unwrap();
        std::fs::write(src.join("a.txt"), b"123").unwrap();
        std::fs::write(src.join("b.txt"), b"12345").unwrap();
        std::fs::write(src.join("sub/c.txt"), b"12").unwrap();

        let job = JobHandle::default();
        copy_into(vec![src.clone()], dir.join("dest"), job.clone())
            .await
            .unwrap();
        let p = job.snapshot();
        assert_eq!(
            (p.files_done, p.files_total, p.bytes_done, p.bytes_total),
            (3, 3, 10, 10)
        );

        // A same-filesystem move is a rename: the whole tree's work is
        // booked at once, so it also ends at 100%.
        std::fs::create_dir_all(dir.join("dest2")).unwrap();
        let job = JobHandle::default();
        move_into(
            vec![dir.join("dest/src")],
            dir.join("dest2"),
            job.clone(),
        )
        .await
        .unwrap();
        let p = job.snapshot();
        assert_eq!(
            (p.files_done, p.files_total, p.bytes_done, p.bytes_total),
            (3, 3, 10, 10)
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn cancelling_before_the_start_does_nothing() {
        let dir = tmpdir("cb");
        std::fs::write(dir.join("a.txt"), b"a").unwrap();
        std::fs::create_dir_all(dir.join("dest")).unwrap();
        let job = JobHandle::default();
        job.cancel();

        let out = copy_into(vec![dir.join("a.txt")], dir.join("dest"), job)
            .await
            .unwrap();
        assert!(out.cancelled);
        assert!(out.record.is_none());
        assert_eq!(names_in(&dir.join("dest")), Vec::<String>::new());
        assert!(dir.join("a.txt").exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn cancelled_copy_keeps_what_finished() {
        let dir = tmpdir("cancel");
        let src = dir.join("src");
        std::fs::create_dir_all(&src).unwrap();
        for i in 0..6 {
            std::fs::write(src.join(format!("f{i}.txt")), format!("content {i}")).unwrap();
        }
        let dest = dir.join("dest");
        std::fs::create_dir_all(&dest).unwrap();

        let job = JobHandle::cancelling_after(2);
        let out = copy_into(vec![src.clone()], dest.clone(), job.clone())
            .await
            .unwrap();
        assert!(out.cancelled);
        assert!(out.summary.starts_with("cancelled"), "{}", out.summary);
        let p = job.snapshot();
        assert_eq!((p.files_done, p.files_total), (2, 6));
        assert_eq!(p.bytes_done, 2 * "content 0".len() as u64);

        // Exactly the finished files are there, nothing half-written, and
        // the partial folder is recorded so undo can take it back.
        let copied = dest.join("src");
        assert_eq!(names_in(&copied).len(), 2);
        for name in names_in(&copied) {
            let text = std::fs::read_to_string(copied.join(&name)).unwrap();
            assert!(text.starts_with("content "), "half-written file: {name}");
        }
        assert!(matches!(out.record, Some(FileOp::Copied { .. })));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn cancelling_between_files_starts_nothing_new() {
        let dir = tmpdir("cfile");
        let src = dir.join("big.bin");
        std::fs::write(&src, vec![7u8; 100_000]).unwrap();
        let dest = dir.join("dest");
        std::fs::create_dir_all(&dest).unwrap();

        // Cancel is only checked between files, so a lone file completes;
        // cancelling between two files drops the second entirely.
        let second = dir.join("second.bin");
        std::fs::write(&second, vec![7u8; 50_000]).unwrap();
        let job = JobHandle::cancelling_after(1);
        let out = copy_into(vec![src.clone(), second], dest.clone(), job)
            .await
            .unwrap();
        assert!(out.cancelled);
        assert_eq!(names_in(&dest), vec!["big.bin"]);
        assert!(src.exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn cancelled_cross_filesystem_move_keeps_the_source() {
        let dir = tmpdir("cmove");
        let src = dir.join("src");
        std::fs::create_dir_all(&src).unwrap();
        for i in 0..4 {
            std::fs::write(src.join(format!("f{i}")), b"0123456789").unwrap();
        }
        let dst = dir.join("dst");

        let job = JobHandle::cancelling_after(1);
        let outcome = move_by_copy(&src, &dst, &ctx_of(&job)).await.unwrap();
        assert_eq!(outcome, Copied::Cancelled);
        // All or nothing: no partial copy, and the source is untouched.
        assert!(!dst.exists());
        assert_eq!(names_in(&src).len(), 4);

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A folder holding one unreadable file: copying it fails part-way.
    fn folder_with_unreadable_file(dir: &Path) -> Option<PathBuf> {
        use std::os::unix::fs::PermissionsExt;
        let bad = dir.join("bad");
        std::fs::create_dir_all(&bad).unwrap();
        std::fs::write(bad.join("fine.txt"), b"fine").unwrap();
        let locked = bad.join("locked.txt");
        std::fs::write(&locked, b"secret").unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        // Root reads mode-000 files; the failure can't be staged then.
        if std::fs::File::open(&locked).is_ok() {
            return None;
        }
        Some(bad)
    }

    #[tokio::test]
    async fn copy_failing_part_way_keeps_undo_and_leaves_no_debris() {
        let dir = tmpdir("partial");
        std::fs::write(dir.join("a.txt"), b"a").unwrap();
        let Some(bad) = folder_with_unreadable_file(&dir) else {
            return;
        };
        let dest = dir.join("dest");
        std::fs::create_dir_all(&dest).unwrap();

        let out = copy_into(
            vec![dir.join("a.txt"), bad.clone()],
            dest.clone(),
            JobHandle::default(),
        )
        .await
        .expect("a batch that did some work is an outcome, not an error");
        assert!(out.error.is_some(), "the failure must be reported");
        assert!(out.summary.contains("stopped:"), "{}", out.summary);
        match out.record {
            Some(FileOp::Copied { pairs }) => assert_eq!(pairs.len(), 1),
            other => panic!("expected the finished copy on record, got {other:?}"),
        }
        // The half-copied folder is gone; the finished file stays.
        assert_eq!(names_in(&dest), vec!["a.txt".to_string()]);

        // Nothing done at all: still a plain error.
        let err = copy_into(vec![bad.clone()], dest.clone(), JobHandle::default()).await;
        assert!(err.is_err());
        assert_eq!(names_in(&dest), vec!["a.txt".to_string()]);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn failed_cross_filesystem_move_leaves_no_partial_copy() {
        let dir = tmpdir("fmove");
        let Some(bad) = folder_with_unreadable_file(&dir) else {
            return;
        };
        let dst = dir.join("moved");
        let job = JobHandle::default();
        assert!(move_by_copy(&bad, &dst, &ctx_of(&job)).await.is_err());
        assert!(!dst.exists(), "partial copy must be removed");
        assert_eq!(names_in(&bad).len(), 2, "source untouched");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn read_only_folder_is_copied_with_its_contents() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tmpdir("ro");
        let src = dir.join("ro");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("inside.txt"), b"x").unwrap();
        std::fs::set_permissions(&src, std::fs::Permissions::from_mode(0o555)).unwrap();
        let dest = dir.join("dest");
        std::fs::create_dir_all(&dest).unwrap();

        copy_into(vec![src.clone()], dest.clone(), JobHandle::default())
            .await
            .unwrap();
        let copied = dest.join("ro");
        assert!(copied.join("inside.txt").exists());
        assert_eq!(
            std::fs::metadata(&copied).unwrap().permissions().mode() & 0o777,
            0o555
        );

        std::fs::set_permissions(&src, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::set_permissions(&copied, std::fs::Permissions::from_mode(0o755)).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn special_files_are_skipped_not_waited_on() {
        let dir = tmpdir("fifo");
        let src = dir.join("src");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("keep.txt"), b"keep").unwrap();
        let fifo = src.join("pipe");
        let made = std::process::Command::new("mkfifo").arg(&fifo).status();
        if !matches!(made, Ok(s) if s.success()) {
            eprintln!("mkfifo not available; test skipped");
            let _ = std::fs::remove_dir_all(&dir);
            return;
        }
        let dest = dir.join("dest");
        std::fs::create_dir_all(&dest).unwrap();

        // If the FIFO were opened for reading this would never return.
        let out = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            copy_into(vec![src.clone()], dest.clone(), JobHandle::default()),
        )
        .await
        .expect("copy hung on a FIFO")
        .unwrap();
        assert!(!out.cancelled);
        assert!(out.summary.contains("1 special file(s) skipped"), "{}", out.summary);
        assert_eq!(names_in(&dest.join("src")), vec!["keep.txt"]);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn cancelling_a_delete_stops_part_way() {
        let dir = tmpdir("cdel");
        let target = dir.join("tree");
        std::fs::create_dir_all(target.join("a")).unwrap();
        for name in ["a/one", "a/two", "a/three", "four"] {
            std::fs::write(target.join(name), b"x").unwrap();
        }
        let job = JobHandle::cancelling_after(1);
        let out = delete_paths(vec![target.clone()], job).await.unwrap();
        assert!(out.cancelled);
        // Something is left, and whatever is left is whole.
        let left = walkdir::WalkDir::new(&target)
            .into_iter()
            .filter_map(Result::ok)
            .filter(|e| e.file_type().is_file())
            .count();
        assert!((1..=3).contains(&left), "{left} files left");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn trash_restore_roundtrip() {
        let dir = tmpdir("tr");
        let _guard = RootGuard::set(&dir.join("root"));
        std::fs::write(dir.join("victim.txt"), b"bye").unwrap();
        let orig = dir.join("victim.txt");

        let out = trash_paths(vec![orig.clone()], JobHandle::default())
            .await
            .unwrap();
        assert!(!orig.exists());
        let trashed = trash_dir().join("victim.txt");
        assert!(trashed.exists());
        assert_eq!(trash_count_sync(), 1);
        assert_eq!(trash_original_of(&trashed), Some(orig.clone()));

        // Undo: back where it came from, record removed.
        let Some(FileOp::Trashed { pairs }) = out.record else { panic!() };
        assert_eq!(pairs, vec![(trashed.clone(), orig.clone())]);
        let out = apply_inverse(FileOp::Trashed { pairs }, JobHandle::default())
            .await
            .unwrap();
        assert_eq!(std::fs::read_to_string(&orig).unwrap(), "bye");
        assert!(!trashed.exists());
        assert_eq!(trash_count_sync(), 0);
        assert!(!record_path_for(&trashed).unwrap().exists());

        // Redo (the inverse of the restore is a move into the trash) must
        // carry the restore record along…
        let redo = out.record.expect("redo record");
        let out = apply_inverse(redo, JobHandle::default()).await.unwrap();
        assert!(!orig.exists());
        assert!(trashed.exists());
        assert_eq!(trash_original_of(&trashed), Some(orig.clone()));

        // …so that a second undo puts it back again.
        let undo = out.record.expect("second undo record");
        apply_inverse(undo, JobHandle::default()).await.unwrap();
        assert_eq!(std::fs::read_to_string(&orig).unwrap(), "bye");
        assert_eq!(trash_count_sync(), 0);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn restore_without_record_goes_to_fallback_dir() {
        let dir = tmpdir("fb");
        let _guard = RootGuard::set(&dir.join("root"));
        let trashed = trash_dir().join("dropped-in-by-hand.txt");
        std::fs::create_dir_all(trash_dir()).unwrap();
        std::fs::write(&trashed, b"hand").unwrap();
        assert!(trash_original_of(&trashed).is_none());

        let fallback = dir.join("fallback-home");
        let out = restore_from_trash_to(
            vec![trashed.clone()],
            fallback.clone(),
            JobHandle::default(),
        )
        .await
        .unwrap();
        assert!(!trashed.exists());
        assert_eq!(
            std::fs::read_to_string(fallback.join("dropped-in-by-hand.txt")).unwrap(),
            "hand"
        );
        assert!(out.summary.contains("no record"), "{}", out.summary);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn restore_recreates_a_missing_original_folder() {
        let dir = tmpdir("rmf");
        let _guard = RootGuard::set(&dir.join("root"));
        let orig_dir = dir.join("gone");
        std::fs::create_dir_all(&orig_dir).unwrap();
        std::fs::write(orig_dir.join("f.txt"), b"x").unwrap();

        trash_paths(vec![orig_dir.join("f.txt")], JobHandle::default())
            .await
            .unwrap();
        std::fs::remove_dir_all(&orig_dir).unwrap();

        let trashed = trash_dir().join("f.txt");
        restore_from_trash(vec![trashed], JobHandle::default())
            .await
            .unwrap();
        assert_eq!(std::fs::read_to_string(orig_dir.join("f.txt")).unwrap(), "x");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn renaming_a_trashed_item_keeps_it_restorable() {
        let dir = tmpdir("rtr");
        let _guard = RootGuard::set(&dir.join("root"));
        std::fs::write(dir.join("notes.txt"), b"n").unwrap();
        trash_paths(vec![dir.join("notes.txt")], JobHandle::default())
            .await
            .unwrap();

        // Renamed inside the trash: the record follows the new name…
        rename_to(trash_dir().join("notes.txt"), "old-notes.txt".into())
            .await
            .unwrap();
        let trashed = trash_dir().join("old-notes.txt");
        assert_eq!(trash_original_of(&trashed), Some(dir.join("notes.txt")));

        // …so restoring still brings it home.
        restore_from_trash(vec![trashed], JobHandle::default())
            .await
            .unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("notes.txt")).unwrap(), "n");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn trash_collision_gets_suffix() {
        let dir = tmpdir("tc");
        let _guard = RootGuard::set(&dir.join("root"));

        // Two files with the same name in different source dirs.
        let a = dir.join("a");
        let b = dir.join("b");
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        std::fs::write(a.join("x.txt"), b"one").unwrap();
        std::fs::write(b.join("x.txt"), b"two").unwrap();

        trash_paths(vec![a.join("x.txt")], JobHandle::default())
            .await
            .unwrap();
        trash_paths(vec![b.join("x.txt")], JobHandle::default())
            .await
            .unwrap();
        assert_eq!(names_in(&trash_dir()), vec!["x.txt", "x.txt.2"]);
        // Each keeps its own record.
        assert_eq!(
            trash_original_of(&trash_dir().join("x.txt")),
            Some(a.join("x.txt"))
        );
        assert_eq!(
            trash_original_of(&trash_dir().join("x.txt.2")),
            Some(b.join("x.txt"))
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn dangling_symlink_can_be_trashed() {
        let dir = tmpdir("dang");
        let _guard = RootGuard::set(&dir.join("root"));
        let link = dir.join("broken-link");
        std::os::unix::fs::symlink("/nonexistent/target", &link).unwrap();
        assert!(!link.exists(), "precondition: dangling link");

        let out = trash_paths(vec![link.clone()], JobHandle::default())
            .await
            .unwrap();
        assert!(out.record.is_some());
        assert!(std::fs::symlink_metadata(&link).is_err());
        let trashed = trash_dir().join("broken-link");
        assert!(std::fs::symlink_metadata(&trashed).unwrap().file_type().is_symlink());
        // And it comes back still as a link.
        apply_inverse(out.record.unwrap(), JobHandle::default())
            .await
            .unwrap();
        assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn cannot_trash_the_folder_that_contains_the_trash() {
        let dir = tmpdir("anc");
        let _guard = RootGuard::set(&dir.join("root"));
        let err = trash_paths(vec![dir.join("root")], JobHandle::default())
            .await
            .unwrap_err();
        assert!(err.contains("contains the trash"), "{err}");
        let err = trash_paths(vec![dir.clone()], JobHandle::default())
            .await
            .unwrap_err();
        assert!(err.contains("contains the trash"), "{err}");
        // Nothing was moved.
        assert!(dir.join("root").is_dir());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn empty_trash_clears_items_and_records() {
        let dir = tmpdir("et");
        let _guard = RootGuard::set(&dir.join("root"));
        std::fs::write(dir.join("one.txt"), b"1").unwrap();
        std::fs::create_dir_all(dir.join("two")).unwrap();
        trash_paths(
            vec![dir.join("one.txt"), dir.join("two")],
            JobHandle::default(),
        )
        .await
        .unwrap();
        assert_eq!(trash_count_sync(), 2);

        let out = empty_trash(JobHandle::default()).await.unwrap();
        assert!(out.record.is_none()); // not invertible
        assert_eq!(trash_count_sync(), 0);
        assert_eq!(names_in(&trash_records_dir()), Vec::<String>::new());

        // Emptying an already-empty (or never-created) trash is fine.
        empty_trash(JobHandle::default()).await.unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn undo_copy_redo_cycle() {
        let dir = tmpdir("uc");
        let _guard = RootGuard::set(&dir.join("root"));
        std::fs::write(dir.join("f.txt"), b"data").unwrap();
        let dest = dir.join("dest");
        std::fs::create_dir_all(&dest).unwrap();

        let out = copy_into(vec![dir.join("f.txt")], dest.clone(), JobHandle::default())
            .await
            .unwrap();
        let copied = dest.join("f.txt");
        assert!(copied.exists());

        // Undo: the copy lands in the trash.
        let out = apply_inverse(out.record.unwrap(), JobHandle::default())
            .await
            .unwrap();
        assert!(!copied.exists());
        assert_eq!(trash_count_sync(), 1);

        // Redo: restored to where the copy was made.
        apply_inverse(out.record.expect("redo record"), JobHandle::default())
            .await
            .unwrap();
        assert_eq!(std::fs::read_to_string(&copied).unwrap(), "data");
        assert_eq!(trash_count_sync(), 0);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn rename_and_undo() {
        let dir = tmpdir("rn");
        std::fs::write(dir.join("old.txt"), b"x").unwrap();
        let out = rename_to(dir.join("old.txt"), "new.txt".into())
            .await
            .unwrap();
        assert!(dir.join("new.txt").exists());
        let out = apply_inverse(out.record.unwrap(), JobHandle::default())
            .await
            .unwrap();
        assert!(dir.join("old.txt").exists());
        assert!(!dir.join("new.txt").exists());
        // Redo renames it forward again.
        apply_inverse(out.record.unwrap(), JobHandle::default())
            .await
            .unwrap();
        assert!(dir.join("new.txt").exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn rename_refuses_to_clobber() {
        let dir = tmpdir("rnc");
        std::fs::write(dir.join("a.txt"), b"a").unwrap();
        std::fs::write(dir.join("b.txt"), b"b").unwrap();
        assert!(rename_to(dir.join("a.txt"), "b.txt".into()).await.is_err());
        assert!(rename_to(dir.join("a.txt"), "x/y".into()).await.is_err());
        assert!(rename_to(dir.join("a.txt"), "".into()).await.is_err());
        assert_eq!(std::fs::read_to_string(dir.join("b.txt")).unwrap(), "b");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn delete_permanent() {
        let dir = tmpdir("del");
        let nested = dir.join("nested");
        std::fs::create_dir_all(nested.join("deep")).unwrap();
        std::fs::write(nested.join("deep/f.txt"), b"x").unwrap();
        let out = delete_paths(vec![nested.clone()], JobHandle::default())
            .await
            .unwrap();
        assert!(out.record.is_none()); // not invertible
        assert!(!dir.join("nested").exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn create_operations_record_for_undo() {
        let dir = tmpdir("new");
        let _guard = RootGuard::set(&dir.join("root"));

        let out = create_dir(dir.clone(), "folder".into()).await.unwrap();
        assert!(dir.join("folder").is_dir());
        apply_inverse(out.record.unwrap(), JobHandle::default())
            .await
            .unwrap();
        assert!(!dir.join("folder").exists());

        let out = create_file(dir.clone(), "file.txt".into()).await.unwrap();
        assert!(dir.join("file.txt").is_file());
        apply_inverse(out.record.unwrap(), JobHandle::default())
            .await
            .unwrap();
        assert!(!dir.join("file.txt").exists());

        // Template: a file in the templates directory is copied in.
        std::fs::create_dir_all(templates_dir()).unwrap();
        std::fs::write(templates_dir().join("letter.txt"), b"Dear sir").unwrap();
        assert_eq!(list_templates()[0].0, "letter.txt");
        let out = create_from_template(list_templates()[0].1.clone(), dir.clone())
            .await
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.join("letter.txt")).unwrap(),
            "Dear sir"
        );
        apply_inverse(out.record.unwrap(), JobHandle::default())
            .await
            .unwrap();
        assert!(!dir.join("letter.txt").exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn permissions_can_be_changed() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tmpdir("perm");
        let f = dir.join("script.sh");
        std::fs::write(&f, b"#!/bin/sh").unwrap();
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o644)).unwrap();

        // File-type bits in the stored mode must not leak into chmod.
        set_permissions(f.clone(), 0o100755).await.unwrap();
        assert_eq!(
            std::fs::metadata(&f).unwrap().permissions().mode() & 0o7777,
            0o755
        );
        set_permissions(f.clone(), 0o100644).await.unwrap();
        assert_eq!(
            std::fs::metadata(&f).unwrap().permissions().mode() & 0o7777,
            0o644
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn percent_codec_roundtrip() {
        let p = PathBuf::from("/home/user/my file (copy).txt");
        assert_eq!(percent_decode(&percent_encode(&p)), p);
        let weird = PathBuf::from("/tmp/процент%");
        assert_eq!(percent_decode(&percent_encode(&weird)), weird);
        // Non-UTF-8 names survive too.
        use std::os::unix::ffi::OsStringExt;
        let raw = PathBuf::from(std::ffi::OsString::from_vec(vec![b'x', 0xff, b'y']));
        assert_eq!(percent_decode(&percent_encode(&raw)), raw);
        // Malformed sequences are kept literally.
        assert_eq!(percent_decode("a%zzb%4"), PathBuf::from("a%zzb%4"));
        // Encoded text is always a single line with no separators.
        assert!(!percent_encode(Path::new("/a\nb")).contains('\n'));
    }

    #[test]
    fn unique_sibling_forms() {
        let dir = tmpdir("uq");
        std::fs::write(dir.join("a.txt"), b"x").unwrap();
        assert_eq!(unique_sibling(&dir, "b.txt"), dir.join("b.txt"));
        let first = unique_sibling(&dir, "a.txt");
        assert_eq!(first, dir.join("a (copy).txt"));
        std::fs::write(&first, b"x").unwrap();
        assert_eq!(
            unique_sibling(&dir, "a.txt"),
            dir.join("a (copy 2).txt")
        );
        // Extensionless names.
        std::fs::create_dir(dir.join("Makefile")).unwrap();
        assert_eq!(
            unique_sibling(&dir, "Makefile"),
            dir.join("Makefile (copy)")
        );

        // A dangling symlink is an occupied name: writing "through" it
        // would create a file at the link's target.
        std::os::unix::fs::symlink("/nonexistent", dir.join("busy.txt")).unwrap();
        assert_eq!(
            unique_sibling(&dir, "busy.txt"),
            dir.join("busy (copy).txt")
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn recursive_stats_counts_contents() {
        let dir = tmpdir("stat");
        std::fs::create_dir_all(dir.join("d/e")).unwrap();
        std::fs::write(dir.join("d/one"), b"12345").unwrap();
        std::fs::write(dir.join("d/e/two"), b"1234567890").unwrap();
        // 15 file bytes; 3 items inside (one file, one folder, one file
        // in that folder).
        assert_eq!(recursive_stats_sync(&dir.join("d")), (15, 3));
        assert_eq!(recursive_stats_sync(&dir.join("d/one")), (5, 1));
        assert_eq!(recursive_stats_sync(&dir.join("missing")), (0, 0));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn trash_and_templates_live_under_runar_root() {
        // No override here, so this only checks the shape of the path —
        // nothing is created on disk.
        assert!(trash_dir().ends_with("runar/trash"));
        assert!(trash_records_dir().ends_with("runar/.trash-records"));
        assert!(templates_dir().ends_with("runar/templates"));
    }
}
