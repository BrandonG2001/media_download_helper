//! In-place renaming plus the pure preview functions for each rename mode.
//!
//! The preview functions take and return bare filenames (`&str`) and never
//! touch the disk, so the GUI can call them on every keystroke.

use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::{CancelToken, FileOperation, Outcome, display_name, rename_no_clobber, split_name};

/// Renames `source` to `destination` in place, never overwriting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenameOperation {
    source: PathBuf,
    destination: PathBuf,
}

impl RenameOperation {
    /// Create a rename from `source` to `destination`.
    ///
    /// # Arguments
    ///
    /// * `source` - Existing file or folder
    /// * `destination` - Full new path (normally in the same folder)
    pub fn new(source: PathBuf, destination: PathBuf) -> Self {
        Self {
            source,
            destination,
        }
    }

    /// Current path.
    pub fn source(&self) -> &Path {
        &self.source
    }

    /// New path.
    pub fn destination(&self) -> &Path {
        &self.destination
    }

    /// The opposite rename, used for undo.
    pub fn reversed(&self) -> Self {
        Self::new(self.destination.clone(), self.source.clone())
    }
}

impl FileOperation for RenameOperation {
    fn execute(&self, _cancel: &CancelToken) -> Outcome {
        let source_name = display_name(&self.source);
        let destination_name = display_name(&self.destination);
        match rename_no_clobber(&self.source, &self.destination) {
            Ok(()) => Outcome::success(format!("Renamed: {source_name} -> {destination_name}")),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                Outcome::skipped(format!("Skipped (exists): {destination_name}"))
            }
            Err(error) => Outcome::error(format!("Error renaming {source_name}: {error}")),
        }
    }
}

/// Filename Cleaner: cut the stem at the first `pattern` and keep the extension.
///
/// # Arguments
///
/// * `name` - Original filename
/// * `pattern` - Text marking where the junk starts, e.g. `"[1080p"`
///
/// # Returns
///
/// The cleaned name, or `None` when `pattern` is empty, absent, or nothing changes.
///
/// # Examples
///
/// ```
/// use media_download_helper::operations::rename::filename_cleaner_preview;
///
/// let cleaned = filename_cleaner_preview("Movie (2020) [1080p WEB].mkv", "[1080p");
/// assert_eq!(cleaned.as_deref(), Some("Movie (2020).mkv"));
/// ```
pub fn filename_cleaner_preview(name: &str, pattern: &str) -> Option<String> {
    if pattern.is_empty() {
        return None;
    }
    let (stem, suffix) = split_name(name);
    let (kept, _) = stem.split_once(pattern)?;
    let new_name = format!("{}{suffix}", kept.trim());
    (new_name != name).then_some(new_name)
}

/// Power Rename: find-and-replace inside the stem (the extension is untouched).
///
/// # Arguments
///
/// * `name` - Original filename
/// * `search` - Text to find
/// * `replace` - Replacement text
/// * `limit` - Maximum replacements, left to right; `None` replaces all
///
/// # Returns
///
/// The new name, or `None` when `search` is empty or nothing changes.
///
/// # Examples
///
/// ```
/// use std::num::NonZeroUsize;
/// use media_download_helper::operations::rename::power_rename_preview;
///
/// assert_eq!(power_rename_preview("a b c.txt", " ", "_", None).as_deref(), Some("a_b_c.txt"));
/// assert_eq!(
///     power_rename_preview("a b c.txt", " ", "_", NonZeroUsize::new(1)).as_deref(),
///     Some("a_b c.txt"),
/// );
/// ```
pub fn power_rename_preview(
    name: &str,
    search: &str,
    replace: &str,
    limit: Option<NonZeroUsize>,
) -> Option<String> {
    if search.is_empty() {
        return None;
    }
    let (stem, suffix) = split_name(name);
    // Bail out before allocating when there is nothing to replace.
    if !stem.contains(search) {
        return None;
    }
    let new_stem = match limit {
        Some(limit) => stem.replacen(search, replace, limit.get()),
        None => stem.replace(search, replace),
    };
    (new_stem != stem).then(|| format!("{new_stem}{suffix}"))
}

/// Where Prepend / Append inserts its text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum AffixPosition {
    /// Before the whole filename.
    #[default]
    Prepend,
    /// After the stem, before the extension.
    Append,
}

/// Prepend / Append: add fixed text to the start or end of a filename.
///
/// # Arguments
///
/// * `name` - Original filename
/// * `text` - Text to insert
/// * `position` - Insert before the name or before the extension
///
/// # Returns
///
/// The new name, or `None` when `text` is empty.
///
/// # Examples
///
/// ```
/// use media_download_helper::operations::rename::{prepend_append_preview, AffixPosition};
///
/// let appended = prepend_append_preview("ep1.mkv", " [x]", AffixPosition::Append);
/// assert_eq!(appended.as_deref(), Some("ep1 [x].mkv"));
/// ```
pub fn prepend_append_preview(name: &str, text: &str, position: AffixPosition) -> Option<String> {
    if text.is_empty() {
        return None;
    }
    Some(match position {
        AffixPosition::Prepend => format!("{text}{name}"),
        AffixPosition::Append => {
            let (stem, suffix) = split_name(name);
            format!("{stem}{text}{suffix}")
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::operations::OperationStatus;
    use std::fs;

    #[test]
    fn cleaner_cuts_at_pattern_and_keeps_extension() {
        assert_eq!(
            filename_cleaner_preview("Show [1080p x265].mkv", "[1080p").as_deref(),
            Some("Show.mkv")
        );
        assert_eq!(filename_cleaner_preview("Show.mkv", "[1080p"), None);
        assert_eq!(filename_cleaner_preview("Show [1080p].mkv", ""), None);
    }

    #[test]
    fn cleaner_strips_muxed_suffix_from_muxer_output() {
        assert_eq!(
            filename_cleaner_preview("Movie_muxed.mkv", "_muxed").as_deref(),
            Some("Movie.mkv")
        );
    }

    #[test]
    fn cleaner_only_searches_the_stem() {
        assert_eq!(
            filename_cleaner_preview("Show(.mkv", "("),
            Some("Show.mkv".to_owned())
        );
        assert_eq!(filename_cleaner_preview("Show.mkv", "."), None);
    }

    #[test]
    fn power_rename_respects_limit() {
        let one = NonZeroUsize::new(1);
        let two = NonZeroUsize::new(2);
        assert_eq!(
            power_rename_preview("a.a.a.txt", ".", " ", one).as_deref(),
            Some("a a.a.txt")
        );
        assert_eq!(
            power_rename_preview("a.a.a.txt", ".", " ", two).as_deref(),
            Some("a a a.txt")
        );
        assert_eq!(
            power_rename_preview("a.a.a.txt", ".", " ", None).as_deref(),
            Some("a a a.txt")
        );
    }

    #[test]
    fn power_rename_handles_growing_replacements_without_rescanning() {
        // Python's loop resumed scanning after the inserted text; replacen does the same.
        assert_eq!(
            power_rename_preview("aa.txt", "a", "aa", None).as_deref(),
            Some("aaaa.txt")
        );
    }

    #[test]
    fn power_rename_ignores_empty_search_and_missing_text() {
        assert_eq!(power_rename_preview("abc.txt", "", "x", None), None);
        assert_eq!(power_rename_preview("abc.txt", "z", "x", None), None);
        assert_eq!(power_rename_preview("abc.txt", "a", "a", None), None);
    }

    #[test]
    fn prepend_and_append_place_text_correctly() {
        assert_eq!(
            prepend_append_preview("ep.mkv", "Show - ", AffixPosition::Prepend).as_deref(),
            Some("Show - ep.mkv")
        );
        assert_eq!(
            prepend_append_preview("ep.mkv", "_v2", AffixPosition::Append).as_deref(),
            Some("ep_v2.mkv")
        );
        assert_eq!(
            prepend_append_preview("ep.mkv", "", AffixPosition::Append),
            None
        );
    }

    #[test]
    fn rename_and_reverse_round_trip() {
        let dir = tempfile::tempdir().expect("temp dir");
        let original = dir.path().join("old.txt");
        fs::write(&original, b"data").expect("write");
        let operation = RenameOperation::new(original.clone(), dir.path().join("new.txt"));

        assert!(operation.execute(&CancelToken::new()).is_success());
        assert!(operation.destination().exists());
        assert!(
            operation
                .reversed()
                .execute(&CancelToken::new())
                .is_success()
        );
        assert!(original.exists());
    }

    #[test]
    fn rename_skips_existing_destination() {
        let dir = tempfile::tempdir().expect("temp dir");
        let source = dir.path().join("a.txt");
        let destination = dir.path().join("b.txt");
        fs::write(&source, b"a").expect("write");
        fs::write(&destination, b"b").expect("write");

        let outcome = RenameOperation::new(source, destination).execute(&CancelToken::new());

        assert_eq!(outcome.status(), OperationStatus::Skipped);
    }
}
