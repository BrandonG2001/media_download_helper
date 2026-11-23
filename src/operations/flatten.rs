//! Folder flattening: move every file in nested subfolders up to the root.

use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use walkdir::WalkDir;

use super::{
    CancelToken, FileOperation, Outcome, copy_no_clobber, display_name, rename_no_clobber,
};
use crate::constants::{AUDIO_EXTENSIONS, EBOOK_EXTENSIONS, IMAGE_EXTENSIONS, VIDEO_EXTENSIONS};

/// Default number of parallel move threads.
pub const DEFAULT_FLATTEN_THREADS: usize = 8;
/// Maximum number of parallel move threads offered in the GUI.
pub const MAX_FLATTEN_THREADS: usize = 32;

/// A predefined file-type filter for the flattener.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum FileCategory {
    /// Accept every file.
    #[default]
    All,
    /// Image files only.
    Images,
    /// Video files only.
    Videos,
    /// Audio files only.
    Audio,
    /// E-books only.
    Ebooks,
}

impl FileCategory {
    /// Every category, in display order.
    pub const VARIANTS: [Self; 5] = [
        Self::All,
        Self::Images,
        Self::Videos,
        Self::Audio,
        Self::Ebooks,
    ];

    /// Label shown in the GUI.
    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Images => "Images",
            Self::Videos => "Videos",
            Self::Audio => "Audio",
            Self::Ebooks => "Ebooks",
        }
    }

    /// Accepted extensions; an empty slice means "everything".
    pub fn extensions(self) -> &'static [&'static str] {
        match self {
            Self::All => &[],
            Self::Images => IMAGE_EXTENSIONS,
            Self::Videos => VIDEO_EXTENSIONS,
            Self::Audio => AUDIO_EXTENSIONS,
            Self::Ebooks => EBOOK_EXTENSIONS,
        }
    }
}

/// Parse a comma-separated extension list such as `".JPG, png,gif"`.
///
/// # Arguments
///
/// * `input` - User text; leading dots and surrounding whitespace are ignored
///
/// # Returns
///
/// Lowercase extensions without dots; empty items are dropped.
///
/// # Examples
///
/// ```
/// use media_download_helper::operations::flatten::parse_custom_extensions;
///
/// assert_eq!(parse_custom_extensions(" .JPG, png,,"), ["jpg", "png"]);
/// ```
pub fn parse_custom_extensions(input: &str) -> Vec<String> {
    input
        .split(',')
        .map(|item| item.trim().trim_start_matches('.').to_ascii_lowercase())
        .filter(|item| !item.is_empty())
        .collect()
}

/// Whether `path` passes the extension filter (an empty filter accepts all).
fn is_allowed<S: AsRef<str>>(path: &Path, allowed: &[S]) -> bool {
    if allowed.is_empty() {
        return true;
    }
    path.extension()
        .and_then(OsStr::to_str)
        .is_some_and(|extension| {
            allowed
                .iter()
                .any(|candidate| candidate.as_ref().eq_ignore_ascii_case(extension))
        })
}

/// Moves one file into the flattened root folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlattenMoveOperation {
    source: PathBuf,
    destination: PathBuf,
}

impl FlattenMoveOperation {
    /// Create a move from `source` to `destination`.
    ///
    /// # Arguments
    ///
    /// * `source` - File to move
    /// * `destination` - Full target path, already free of name conflicts
    pub fn new(source: PathBuf, destination: PathBuf) -> Self {
        Self {
            source,
            destination,
        }
    }

    /// File being moved.
    pub fn source(&self) -> &Path {
        &self.source
    }

    /// Target path.
    pub fn destination(&self) -> &Path {
        &self.destination
    }
}

/// Move a file without ever overwriting the target.
///
/// Falls back to copy + delete only when source and target are on different
/// devices (e.g. the subfolder is a mount point). Any other error, such as a
/// permission problem or an existing target, is returned as-is.
fn move_file(from: &Path, to: &Path) -> io::Result<()> {
    match rename_no_clobber(from, to) {
        Err(error) if error.kind() == io::ErrorKind::CrossesDevices => {
            copy_no_clobber(from, to)?;
            fs::remove_file(from)
        }
        result => result,
    }
}

impl FileOperation for FlattenMoveOperation {
    fn execute(&self, _cancel: &CancelToken) -> Outcome {
        let name = display_name(&self.source);
        match move_file(&self.source, &self.destination) {
            Ok(()) => Outcome::success(format!("Moved: {name} -> {}", self.destination.display())),
            // Something appeared at the target after the preview was built.
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                Outcome::skipped(format!("Skipped (destination exists): {name}"))
            }
            Err(error) => Outcome::error(format!("Error moving {name}: {error}")),
        }
    }
}

/// Key used to detect two planned moves targeting the same name.
///
/// Windows and macOS filesystems are case-insensitive, so `A.jpg` and `a.jpg`
/// collide there.
fn claim_key(name: &OsStr) -> String {
    let name = name.to_string_lossy();
    if cfg!(any(windows, target_os = "macos")) {
        name.to_lowercase()
    } else {
        name.into_owned()
    }
}

/// Pick `root/<name>`, or `root/<stem> (n).<ext>` for the first free `n`.
///
/// A name is free when it neither exists on disk nor was already claimed by an
/// earlier operation in the same batch. (The Python version only checked the
/// disk, so two `cover.jpg` files from different subfolders overwrote each other.)
fn resolve_destination(root: &Path, file_name: &OsStr, claimed: &mut HashSet<String>) -> PathBuf {
    let as_path = Path::new(file_name);
    let stem = as_path.file_stem().unwrap_or(file_name);
    let extension = as_path.extension();
    let mut candidate_name = file_name.to_os_string();
    let mut counter: u64 = 0;
    loop {
        let candidate = root.join(&candidate_name);
        // `&&` short-circuits, so a name is only claimed when it is also free on disk.
        if !candidate.exists() && claimed.insert(claim_key(&candidate_name)) {
            return candidate;
        }
        counter += 1;
        candidate_name = OsString::from(stem);
        candidate_name.push(format!(" ({counter})"));
        if let Some(extension) = extension {
            candidate_name.push(".");
            candidate_name.push(extension);
        }
    }
}

/// Plan one move per file found in subfolders of `root`.
///
/// Files already directly inside `root` are left alone.
///
/// # Arguments
///
/// * `root` - Folder to flatten into
/// * `allowed_extensions` - Lowercase extensions without dots; empty accepts all
///
/// # Returns
///
/// Operations sorted by source path, each with a unique destination.
///
/// # Examples
///
/// ```no_run
/// use std::path::Path;
/// use media_download_helper::operations::flatten::{build_flatten_operations, FileCategory};
///
/// let ops = build_flatten_operations(Path::new("photos"), FileCategory::Images.extensions());
/// println!("{} files to move", ops.len());
/// ```
pub fn build_flatten_operations<S: AsRef<str>>(
    root: &Path,
    allowed_extensions: &[S],
) -> Vec<FlattenMoveOperation> {
    let mut claimed = HashSet::new();
    // Depth 1 is the root's own children; files at depth >= 2 live in subfolders.
    WalkDir::new(root)
        .min_depth(2)
        .sort_by_file_name()
        .into_iter()
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_file() && is_allowed(entry.path(), allowed_extensions))
        .map(|entry| {
            let destination = resolve_destination(root, entry.file_name(), &mut claimed);
            FlattenMoveOperation::new(entry.into_path(), destination)
        })
        .collect()
}

/// Remove every empty folder below `root` (deepest first); `root` itself is kept.
///
/// # Arguments
///
/// * `root` - Folder whose empty descendants are removed
pub fn delete_empty_folders(root: &Path) {
    // `contents_first` yields children before their parent, so a folder that
    // becomes empty after its children are removed is also removed.
    for entry in WalkDir::new(root)
        .min_depth(1)
        .contents_first(true)
        .into_iter()
        .flatten()
    {
        if entry.file_type().is_dir() {
            // Fails for non-empty folders, which is exactly the folders we keep.
            let _ = fs::remove_dir(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::operations::{OperationStatus, run_operations};

    fn touch(path: &Path) {
        fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        fs::write(path, path.to_string_lossy().as_bytes()).expect("write");
    }

    #[test]
    fn duplicate_names_in_different_subfolders_get_unique_destinations() {
        let dir = tempfile::tempdir().expect("temp dir");
        let root = dir.path();
        touch(&root.join("cover.jpg"));
        touch(&root.join("a/cover.jpg"));
        touch(&root.join("b/cover.jpg"));

        let operations = build_flatten_operations::<&str>(root, &[]);

        let names: Vec<_> = operations
            .iter()
            .map(|op| display_name(op.destination()).into_owned())
            .collect();
        assert_eq!(names, ["cover (1).jpg", "cover (2).jpg"]);
    }

    #[test]
    fn extension_filter_limits_files() {
        let dir = tempfile::tempdir().expect("temp dir");
        touch(&dir.path().join("x/song.MP3"));
        touch(&dir.path().join("x/photo.png"));

        let operations = build_flatten_operations(dir.path(), FileCategory::Audio.extensions());

        assert_eq!(operations.len(), 1);
        assert_eq!(display_name(operations[0].source()), "song.MP3");
    }

    #[test]
    fn moves_files_and_cleans_empty_folders() {
        let dir = tempfile::tempdir().expect("temp dir");
        let root = dir.path();
        touch(&root.join("a/b/deep.txt"));
        fs::create_dir_all(root.join("empty/nested")).expect("mkdir");

        let operations = build_flatten_operations::<&str>(root, &[]);
        let outcomes = run_operations(&operations, 2, &CancelToken::new(), |_| {}).expect("pool");
        delete_empty_folders(root);

        assert!(outcomes.iter().all(Outcome::is_success));
        assert!(root.join("deep.txt").is_file());
        assert!(!root.join("a").exists());
        assert!(!root.join("empty").exists());
    }

    #[test]
    fn existing_destination_is_skipped_not_overwritten() {
        let dir = tempfile::tempdir().expect("temp dir");
        let source = dir.path().join("sub/file.txt");
        let destination = dir.path().join("file.txt");
        touch(&source);
        fs::write(&destination, b"keep me").expect("write");

        let outcome =
            FlattenMoveOperation::new(source, destination.clone()).execute(&CancelToken::new());

        assert_eq!(outcome.status(), OperationStatus::Skipped);
        assert_eq!(fs::read(destination).expect("read"), b"keep me");
    }

    #[test]
    fn custom_extensions_are_normalized() {
        assert_eq!(parse_custom_extensions(" .JPG, png,,"), ["jpg", "png"]);
        assert!(parse_custom_extensions("  ").is_empty());
    }
}
