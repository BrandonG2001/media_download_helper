//! File operations: the GUI-independent business logic.
//!
//! Every concrete operation implements [`FileOperation`]. Its `execute` method
//! performs one filesystem action and returns an [`Outcome`]. [`run_operations`]
//! runs a batch of operations on a bounded thread pool and reports each result
//! as soon as it finishes (like Python's `ThreadPoolExecutor` + `as_completed`).
//! A [`CancelToken`] stops a batch early and kills running external tools.

pub mod flatten;
pub mod mkv;
pub mod mp4;
pub mod rename;
pub mod storage;
pub mod tools;
pub mod tv_seasons;
pub mod zip;

use std::borrow::Cow;
use std::ffi::OsStr;
use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

// `prelude::*` brings rayon's `.par_iter()` extension methods into scope.
use rayon::prelude::*;
use thiserror::Error;
use walkdir::WalkDir;

/// Final state of a single executed [`FileOperation`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OperationStatus {
    /// The action completed.
    Success,
    /// The action was deliberately not performed (e.g. the target already exists).
    Skipped,
    /// The action failed.
    Error,
}

/// The result of executing a [`FileOperation`]: a status plus a log message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    status: OperationStatus,
    message: String,
}

impl Outcome {
    /// Create an outcome with the given status and message.
    ///
    /// # Arguments
    ///
    /// * `status` - Final status of the operation
    /// * `message` - Human-readable log line
    pub fn new(status: OperationStatus, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
        }
    }

    /// Create a [`OperationStatus::Success`] outcome.
    pub fn success(message: impl Into<String>) -> Self {
        Self::new(OperationStatus::Success, message)
    }

    /// Create a [`OperationStatus::Skipped`] outcome.
    pub fn skipped(message: impl Into<String>) -> Self {
        Self::new(OperationStatus::Skipped, message)
    }

    /// Create a [`OperationStatus::Error`] outcome.
    pub fn error(message: impl Into<String>) -> Self {
        Self::new(OperationStatus::Error, message)
    }

    /// The final status.
    pub fn status(&self) -> OperationStatus {
        self.status
    }

    /// The log message.
    pub fn message(&self) -> &str {
        &self.message
    }

    /// `true` when the status is [`OperationStatus::Success`].
    pub fn is_success(&self) -> bool {
        self.status == OperationStatus::Success
    }
}

/// A shared "please stop" flag for a running batch.
///
/// Cloning is cheap (an `Arc`, i.e. a reference-counted pointer, like sharing
/// one Python object between threads), and every clone sees the same flag.
#[derive(Debug, Clone, Default)]
pub struct CancelToken(Arc<AtomicBool>);

impl CancelToken {
    /// Create a token that is not cancelled.
    pub fn new() -> Self {
        Self::default()
    }

    /// Request cancellation. Every clone of this token observes it.
    pub fn cancel(&self) {
        // `Relaxed` is enough: the flag carries no other data that must be visible with it.
        self.0.store(true, Ordering::Relaxed);
    }

    /// Whether cancellation was requested.
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

/// One self-contained filesystem action.
///
/// All configuration is supplied at construction time. The `Sync` bound means
/// a shared reference can be used from several threads at once, which is what
/// lets [`run_operations`] fan operations out over a thread pool.
pub trait FileOperation: Sync {
    /// Perform the action and describe what happened.
    ///
    /// Never panics on I/O failure; failures are reported as an
    /// [`OperationStatus::Error`] outcome instead.
    ///
    /// # Arguments
    ///
    /// * `cancel` - Long-running operations (external tools) stop early when it
    ///   is cancelled and report a skipped outcome; quick ones may ignore it
    fn execute(&self, cancel: &CancelToken) -> Outcome;

    /// Estimated space this operation will need: `(destination folder, bytes)`.
    ///
    /// Used to warn before a job that would fill a drive. The default, `None`,
    /// means "writes nothing new" (e.g. renames and same-drive moves).
    fn space_needed(&self) -> Option<(&Path, u64)> {
        None
    }
}

/// Size of a file in bytes, or 0 if it cannot be read (for space estimates).
pub(crate) fn file_size(path: &Path) -> u64 {
    fs::metadata(path).map_or(0, |metadata| metadata.len())
}

/// Counts of each [`OperationStatus`] across a batch.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OutcomeSummary {
    /// Number of successful operations.
    pub succeeded: usize,
    /// Number of skipped operations.
    pub skipped: usize,
    /// Number of failed operations.
    pub failed: usize,
}

impl OutcomeSummary {
    /// Tally a slice of outcomes.
    ///
    /// # Arguments
    ///
    /// * `outcomes` - Results returned by [`run_operations`] or [`FileOperation::execute`]
    ///
    /// # Returns
    ///
    /// The number of outcomes with each status.
    pub fn from_outcomes(outcomes: &[Outcome]) -> Self {
        outcomes
            .iter()
            .fold(Self::default(), |mut summary, outcome| {
                match outcome.status {
                    OperationStatus::Success => summary.succeeded += 1,
                    OperationStatus::Skipped => summary.skipped += 1,
                    OperationStatus::Error => summary.failed += 1,
                }
                summary
            })
    }
}

impl fmt::Display for OutcomeSummary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} succeeded, {} skipped, {} errors",
            self.succeeded, self.skipped, self.failed
        )
    }
}

/// Errors raised by [`run_operations`] itself (not by individual operations).
#[derive(Debug, Error)]
pub enum RunError {
    /// The operating system refused to create the worker threads.
    #[error("failed to start the worker thread pool: {0}")]
    ThreadPool(#[from] rayon::ThreadPoolBuildError),
}

/// Execute `operations` concurrently on at most `max_workers` threads.
///
/// `on_complete` is called (from a worker thread) as soon as each operation
/// finishes, so the caller can stream progress to the UI. Once `cancel` is
/// cancelled, operations that have not started yet are not started.
///
/// # Arguments
///
/// * `operations` - The operations to run
/// * `max_workers` - Upper bound on worker threads (clamped to `1..=operations.len()`)
/// * `cancel` - Stops the batch early when cancelled
/// * `on_complete` - Callback invoked with every outcome, in completion order
///
/// # Returns
///
/// The outcomes of the operations that ran, in the same relative order as
/// `operations`. Without cancellation there is one outcome per operation.
///
/// # Errors
///
/// Returns [`RunError::ThreadPool`] if the thread pool cannot be created.
///
/// # Examples
///
/// ```
/// use media_download_helper::operations::{
///     run_operations, CancelToken, FileOperation, Outcome,
/// };
///
/// struct Noop;
/// impl FileOperation for Noop {
///     fn execute(&self, _cancel: &CancelToken) -> Outcome {
///         Outcome::success("done")
///     }
/// }
///
/// let outcomes = run_operations(&[Noop, Noop], 4, &CancelToken::new(), |_| {})?;
/// assert_eq!(outcomes.len(), 2);
/// # Ok::<(), media_download_helper::operations::RunError>(())
/// ```
pub fn run_operations<O, F>(
    operations: &[O],
    max_workers: usize,
    cancel: &CancelToken,
    on_complete: F,
) -> Result<Vec<Outcome>, RunError>
where
    O: FileOperation,
    F: Fn(&Outcome) + Sync,
{
    if operations.is_empty() {
        return Ok(Vec::new());
    }
    let workers = max_workers.clamp(1, operations.len());
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(workers)
        .build()?;
    // `install` runs the closure inside our sized pool instead of rayon's global one.
    // `collect` on an indexed parallel iterator preserves the input order.
    Ok(pool.install(|| {
        operations
            .par_iter()
            .filter_map(|operation| {
                if cancel.is_cancelled() {
                    return None;
                }
                let outcome = operation.execute(cancel);
                on_complete(&outcome);
                Some(outcome)
            })
            .collect()
    }))
}

/// Split a filename into `(stem, suffix)` using Python's `pathlib` rules.
///
/// The suffix includes the leading dot. A name that starts with its only dot
/// (`.bashrc`) or ends with a dot (`file.`) has no suffix.
///
/// # Arguments
///
/// * `name` - A bare filename (no directory components)
///
/// # Returns
///
/// Borrowed slices of `name`; concatenating them yields `name` again.
///
/// # Examples
///
/// ```
/// use media_download_helper::operations::split_name;
///
/// assert_eq!(split_name("movie.mkv"), ("movie", ".mkv"));
/// assert_eq!(split_name("archive.tar.gz"), ("archive.tar", ".gz"));
/// assert_eq!(split_name(".bashrc"), (".bashrc", ""));
/// ```
pub fn split_name(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(index) if index > 0 && index < name.len() - 1 => name.split_at(index),
        _ => (name, ""),
    }
}

/// The final path component as text, replacing invalid UTF-8 with U+FFFD.
///
/// # Returns
///
/// A borrowed `&str` when the name is valid UTF-8 (the common case), otherwise
/// an owned lossy copy. `Cow` ("clone on write") avoids allocating in the common case.
pub fn display_name(path: &Path) -> Cow<'_, str> {
    path.file_name()
        .map_or(Cow::Borrowed(""), OsStr::to_string_lossy)
}

/// Whether `path` has the given extension, compared ASCII case-insensitively.
///
/// # Arguments
///
/// * `path` - Path to test
/// * `extension` - Extension without the leading dot, e.g. `"mkv"`
pub fn has_extension(path: &Path, extension: &str) -> bool {
    path.extension()
        .and_then(OsStr::to_str)
        .is_some_and(|actual| actual.eq_ignore_ascii_case(extension))
}

/// List files directly inside `dir` (non-recursive) with the given extension, sorted.
///
/// # Arguments
///
/// * `dir` - Directory to scan
/// * `extension` - Extension without the leading dot, matched case-insensitively
///
/// # Errors
///
/// Returns the underlying I/O error if `dir` cannot be read.
pub fn list_files_with_extension(dir: &Path, extension: &str) -> io::Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        // The cheap name check runs first so `is_file` (a filesystem call) only
        // runs for candidates.
        if has_extension(&path, extension) && path.is_file() {
            files.push(path);
        }
    }
    files.sort_unstable();
    Ok(files)
}

/// Recursively find files under `dir` with the given extension, sorted by path.
///
/// Unreadable subdirectories are skipped silently.
///
/// # Arguments
///
/// * `dir` - Root directory to walk
/// * `extension` - Extension without the leading dot, matched case-insensitively
pub fn find_files_recursive(dir: &Path, extension: &str) -> Vec<PathBuf> {
    WalkDir::new(dir)
        .sort_by_file_name()
        .into_iter()
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_file() && has_extension(entry.path(), extension))
        .map(walkdir::DirEntry::into_path)
        .collect()
}

/// Build a [`Command`] for an external tool that runs without a console window.
///
/// On Windows, a GUI app that spawns a console program would otherwise flash a
/// terminal window for every call.
pub(crate) fn background_command(program: impl AsRef<OsStr>) -> Command {
    let mut command = Command::new(program);
    command.stdin(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        /// `CREATE_NO_WINDOW` process-creation flag from the Win32 API.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

/// Shortest and longest pause between checks on a running external tool.
const POLL_MIN: Duration = Duration::from_millis(2);
const POLL_MAX: Duration = Duration::from_millis(100);

/// Read a child's output pipe to the end (an absent pipe reads as empty).
fn read_pipe(pipe: Option<impl Read>) -> io::Result<Vec<u8>> {
    let mut buffer = Vec::new();
    if let Some(mut pipe) = pipe {
        pipe.read_to_end(&mut buffer)?;
    }
    Ok(buffer)
}

/// Like [`Command::output`], but kills the process if `cancel` is cancelled.
///
/// stdout and stderr are drained on helper threads while this thread polls
/// the process, so a chatty tool can never block on a full pipe.
///
/// # Returns
///
/// `Some(output)` when the process exited on its own, `None` when it was killed.
///
/// # Errors
///
/// Returns the I/O error if the process cannot be started or waited on.
pub(crate) fn output_cancellable(
    command: &mut Command,
    cancel: &CancelToken,
) -> io::Result<Option<Output>> {
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let (stdout, stderr) = (child.stdout.take(), child.stderr.take());
    // `thread::scope` guarantees the reader threads are joined before it returns.
    thread::scope(|scope| {
        let stdout_reader = scope.spawn(move || read_pipe(stdout));
        let stderr_reader = scope.spawn(move || read_pipe(stderr));
        let mut delay = POLL_MIN;
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break Some(status);
            }
            if cancel.is_cancelled() {
                child.kill()?;
                child.wait()?;
                break None;
            }
            thread::sleep(delay);
            delay = (delay * 2).min(POLL_MAX);
        };
        // Re-raise a reader-thread panic on this thread instead of swallowing it.
        let join = |reader: thread::ScopedJoinHandle<'_, io::Result<Vec<u8>>>| {
            reader
                .join()
                .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
        };
        let (stdout, stderr) = (join(stdout_reader)?, join(stderr_reader)?);
        Ok(status.map(|status| Output {
            status,
            stdout,
            stderr,
        }))
    })
}

/// Rename `from` to `to`, refusing to overwrite an existing file.
///
/// `std::fs::rename` silently replaces the target on both Windows and Unix.
/// This uses the operating system's atomic "no replace" rename where the
/// filesystem supports it (`renameat2` on Linux, `MoveFileExW` on Windows), so
/// there is no gap in which another program could create the target first.
///
/// # Errors
///
/// Returns [`io::ErrorKind::AlreadyExists`] if `to` exists,
/// [`io::ErrorKind::CrossesDevices`] if the two paths are on different drives,
/// or the underlying rename error.
pub(crate) fn rename_no_clobber(from: &Path, to: &Path) -> io::Result<()> {
    renamest::rename_exclusive_fallback(from, to).map(drop)
}

/// Copy `from` to a new file `to`, failing instead of overwriting an existing file.
///
/// # Errors
///
/// Returns [`io::ErrorKind::AlreadyExists`] if `to` exists, or the copy error.
pub(crate) fn copy_no_clobber(from: &Path, to: &Path) -> io::Result<()> {
    let mut source = File::open(from)?;
    let source_metadata = source.metadata()?;
    let mut target = File::create_new(to)?;
    io::copy(&mut source, &mut target)?;
    target.set_permissions(source_metadata.permissions())?;
    // Callers delete the original after this returns, so make sure the copy has
    // really reached the disk and is complete first.
    target.sync_all()?;
    let copied = target.metadata()?.len();
    if copied != source_metadata.len() {
        drop(target);
        // Best effort: the size mismatch is the error worth reporting.
        let _ = fs::remove_file(to);
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "copy is {copied} bytes but the original is {}",
                source_metadata.len()
            ),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct FixedOperation(OperationStatus);

    impl FileOperation for FixedOperation {
        fn execute(&self, _cancel: &CancelToken) -> Outcome {
            Outcome::new(self.0, format!("{:?}", self.0))
        }
    }

    #[test]
    fn split_name_follows_pathlib_rules() {
        assert_eq!(split_name("movie.mkv"), ("movie", ".mkv"));
        assert_eq!(split_name("archive.tar.gz"), ("archive.tar", ".gz"));
        assert_eq!(split_name(".bashrc"), (".bashrc", ""));
        assert_eq!(split_name("trailing."), ("trailing.", ""));
        assert_eq!(split_name("no_extension"), ("no_extension", ""));
        assert_eq!(split_name("..x"), (".", ".x"));
    }

    #[test]
    fn split_name_handles_multibyte_characters() {
        assert_eq!(split_name("日本語.mkv"), ("日本語", ".mkv"));
    }

    #[test]
    fn has_extension_is_case_insensitive() {
        assert!(has_extension(Path::new("a/B.MKV"), "mkv"));
        assert!(!has_extension(Path::new("a/b.mp4"), "mkv"));
        assert!(!has_extension(Path::new("a/mkv"), "mkv"));
    }

    #[test]
    fn run_operations_returns_outcomes_in_input_order() {
        let operations = [
            FixedOperation(OperationStatus::Success),
            FixedOperation(OperationStatus::Error),
            FixedOperation(OperationStatus::Skipped),
        ];
        let callbacks = AtomicUsize::new(0);

        let outcomes = run_operations(&operations, 8, &CancelToken::new(), |_| {
            callbacks.fetch_add(1, Ordering::Relaxed);
        })
        .expect("thread pool should start");

        let statuses: Vec<_> = outcomes.iter().map(Outcome::status).collect();
        assert_eq!(
            statuses,
            [
                OperationStatus::Success,
                OperationStatus::Error,
                OperationStatus::Skipped
            ]
        );
        assert_eq!(callbacks.load(Ordering::Relaxed), 3);
    }

    #[test]
    fn run_operations_on_empty_input_does_nothing() {
        let outcomes = run_operations::<FixedOperation, _>(&[], 4, &CancelToken::new(), |_| {})
            .expect("no pool needed");
        assert!(outcomes.is_empty());
    }

    #[test]
    fn cancelled_batch_starts_nothing() {
        let cancel = CancelToken::new();
        cancel.cancel();
        let operations = [FixedOperation(OperationStatus::Success)];

        let outcomes = run_operations(&operations, 2, &cancel, |_| {}).expect("pool");

        assert!(outcomes.is_empty());
    }

    #[test]
    fn cancel_token_clones_share_the_flag() {
        let token = CancelToken::new();
        let clone = token.clone();
        clone.cancel();
        assert!(token.is_cancelled());
    }

    /// A command that runs for about 30 seconds on every supported OS.
    fn long_running_command() -> Command {
        if cfg!(windows) {
            let mut command = background_command("ping");
            command.args(["-n", "30", "127.0.0.1"]);
            command
        } else {
            let mut command = background_command("sleep");
            command.arg("30");
            command
        }
    }

    #[test]
    fn output_cancellable_kills_the_process_promptly() {
        let cancel = CancelToken::new();
        let canceller = {
            let cancel = cancel.clone();
            thread::spawn(move || {
                thread::sleep(Duration::from_millis(200));
                cancel.cancel();
            })
        };
        let started = std::time::Instant::now();

        let output = output_cancellable(&mut long_running_command(), &cancel).expect("spawn");

        canceller.join().expect("canceller thread");
        assert!(output.is_none());
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn output_cancellable_captures_output_when_not_cancelled() {
        let mut command = background_command("rustc");
        command.arg("--version");

        let output = output_cancellable(&mut command, &CancelToken::new())
            .expect("spawn")
            .expect("not cancelled");

        assert!(output.status.success());
        assert!(String::from_utf8_lossy(&output.stdout).starts_with("rustc"));
    }

    #[test]
    fn copy_no_clobber_copies_complete_contents() {
        let dir = tempfile::tempdir().expect("temp dir");
        let from = dir.path().join("from.bin");
        let to = dir.path().join("to.bin");
        let data: Vec<u8> = (0..=255).cycle().take(1_000_000).collect();
        fs::write(&from, &data).expect("write");

        copy_no_clobber(&from, &to).expect("copy");

        assert_eq!(fs::read(&to).expect("read"), data);
    }

    #[test]
    fn copy_no_clobber_refuses_existing_target() {
        let dir = tempfile::tempdir().expect("temp dir");
        let from = dir.path().join("from.txt");
        let to = dir.path().join("to.txt");
        fs::write(&from, b"new").expect("write");
        fs::write(&to, b"old").expect("write");

        let error = copy_no_clobber(&from, &to).expect_err("must not overwrite");

        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&to).expect("read"), b"old");
    }

    #[test]
    fn summary_counts_each_status() {
        let outcomes = [
            Outcome::success("a"),
            Outcome::success("b"),
            Outcome::skipped("c"),
            Outcome::error("d"),
        ];
        let summary = OutcomeSummary::from_outcomes(&outcomes);
        assert_eq!(
            summary,
            OutcomeSummary {
                succeeded: 2,
                skipped: 1,
                failed: 1
            }
        );
        assert_eq!(summary.to_string(), "2 succeeded, 1 skipped, 1 errors");
    }

    #[test]
    fn list_files_with_extension_is_sorted_and_non_recursive() {
        let dir = tempfile::tempdir().expect("temp dir");
        for name in ["b.zip", "a.ZIP", "c.txt"] {
            fs::write(dir.path().join(name), b"x").expect("write");
        }
        fs::create_dir(dir.path().join("nested.zip")).expect("dir named like a zip");
        fs::write(dir.path().join("nested.zip").join("d.zip"), b"x").expect("write");

        let found = list_files_with_extension(dir.path(), "zip").expect("listing");
        let names: Vec<_> = found
            .iter()
            .map(|path| display_name(path).into_owned())
            .collect();
        assert_eq!(names, ["a.ZIP", "b.zip"]);
    }

    #[test]
    fn rename_no_clobber_refuses_existing_target() {
        let dir = tempfile::tempdir().expect("temp dir");
        let from = dir.path().join("from.txt");
        let to = dir.path().join("to.txt");
        fs::write(&from, b"from").expect("write");
        fs::write(&to, b"to").expect("write");

        let error = rename_no_clobber(&from, &to).expect_err("must not overwrite");
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&to).expect("read"), b"to");
    }
}
