//! File operations: the GUI-independent business logic.
//!
//! Every concrete operation implements [`FileOperation`]. Its `execute` method
//! performs one filesystem action and returns an [`Outcome`]. [`run_operations`]
//! runs a batch of operations on a bounded thread pool and reports each result
//! as soon as it finishes (like Python's `ThreadPoolExecutor` + `as_completed`).

pub mod flatten;
pub mod mkv;
pub mod mp4;
pub mod rename;
pub mod tools;
pub mod tv_seasons;
pub mod zip;

use std::borrow::Cow;
use std::ffi::OsStr;
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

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

/// One self-contained filesystem action.
///
/// All configuration is supplied at construction time so `execute` takes no
/// arguments. The `Sync` bound means a shared reference can be used from
/// several threads at once, which is what lets [`run_operations`] fan
/// operations out over a thread pool.
pub trait FileOperation: Sync {
    /// Perform the action and describe what happened.
    ///
    /// Never panics on I/O failure; failures are reported as an
    /// [`OperationStatus::Error`] outcome instead.
    fn execute(&self) -> Outcome;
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
/// finishes, so the caller can stream progress to the UI.
///
/// # Arguments
///
/// * `operations` - The operations to run
/// * `max_workers` - Upper bound on worker threads (clamped to `1..=operations.len()`)
/// * `on_complete` - Callback invoked with every outcome, in completion order
///
/// # Returns
///
/// One outcome per operation, in the same order as `operations`.
///
/// # Errors
///
/// Returns [`RunError::ThreadPool`] if the thread pool cannot be created.
///
/// # Examples
///
/// ```
/// use media_download_helper::operations::{run_operations, FileOperation, Outcome};
///
/// struct Noop;
/// impl FileOperation for Noop {
///     fn execute(&self) -> Outcome {
///         Outcome::success("done")
///     }
/// }
///
/// let outcomes = run_operations(&[Noop, Noop], 4, |_| {})?;
/// assert_eq!(outcomes.len(), 2);
/// # Ok::<(), media_download_helper::operations::RunError>(())
/// ```
pub fn run_operations<O, F>(
    operations: &[O],
    max_workers: usize,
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
            .map(|operation| {
                let outcome = operation.execute();
                on_complete(&outcome);
                outcome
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

/// Rename `from` to `to`, refusing to overwrite an existing file.
///
/// `std::fs::rename` silently replaces the target on both Windows and Unix,
/// which could destroy a user's file.
///
/// # Errors
///
/// Returns [`io::ErrorKind::AlreadyExists`] if `to` exists, or the rename error.
pub(crate) fn rename_no_clobber(from: &Path, to: &Path) -> io::Result<()> {
    if to.exists() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("{} already exists", to.display()),
        ));
    }
    fs::rename(from, to)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct FixedOperation(OperationStatus);

    impl FileOperation for FixedOperation {
        fn execute(&self) -> Outcome {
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

        let outcomes = run_operations(&operations, 8, |_| {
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
        let outcomes = run_operations::<FixedOperation, _>(&[], 4, |_| {}).expect("no pool needed");
        assert!(outcomes.is_empty());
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
