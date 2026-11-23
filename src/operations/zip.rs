//! ZIP archive extraction, all-or-nothing.
//!
//! Each archive is first unpacked into a hidden staging folder inside the
//! destination. Only when every entry has been unpacked are the files moved into
//! place. The staging folder is on the same drive, so those moves are instant
//! renames. A corrupt archive, a full disk or a cancel therefore leaves the
//! destination exactly as it was, and the archive is only deleted on success.

use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::io::{self, BufReader, Read, Seek};
use std::path::{Path, PathBuf};

use thiserror::Error;
use walkdir::WalkDir;
use zip::ZipArchive;
use zip::result::ZipError;

use super::{
    CancelToken, FileOperation, Outcome, display_name, file_size, list_files_with_extension,
    rename_no_clobber,
};

/// Default number of archives extracted in parallel.
pub const ZIP_WORKERS: usize = 12;

/// How many numbered names (`<zip>_<name> (2)`, `(3)`, ...) to try for one file.
const MAX_NAME_ATTEMPTS: u32 = 10_000;

/// Internal failure modes of a single extraction.
#[derive(Debug, Error)]
enum ExtractError {
    /// The archive is corrupt or uses an unsupported feature.
    #[error("{0}")]
    Archive(#[from] ZipError),
    /// Reading the archive or writing an extracted file failed.
    #[error("{0}")]
    Io(#[from] io::Error),
    /// The job was cancelled before the archive was fully unpacked.
    #[error("cancelled")]
    Cancelled,
}

/// Extracts one ZIP archive into a destination folder, then deletes the archive.
///
/// If an extracted file would overwrite an existing one, it is named
/// `<zip stem>_<file name>` instead (then `<zip stem>_<stem> (2).<ext>`, ...).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZipExtractOperation {
    source: PathBuf,
    destination: PathBuf,
}

impl ZipExtractOperation {
    /// Create an extraction of `source` into the folder `destination`.
    ///
    /// # Arguments
    ///
    /// * `source` - Path of the `.zip` file
    /// * `destination` - Folder that receives the extracted files
    pub fn new(source: PathBuf, destination: PathBuf) -> Self {
        Self {
            source,
            destination,
        }
    }

    /// Path of the archive.
    pub fn source(&self) -> &Path {
        &self.source
    }

    /// Folder the archive is extracted into.
    pub fn destination(&self) -> &Path {
        &self.destination
    }

    /// Unpack into a staging folder, then move everything into place.
    fn extract(&self, cancel: &CancelToken) -> Result<(), ExtractError> {
        let mut archive = ZipArchive::new(BufReader::new(File::open(&self.source)?))?;
        // `TempDir` deletes the folder and anything left in it when it goes out
        // of scope, including on every error path below.
        let staging = tempfile::Builder::new()
            .prefix(".extracting-")
            .tempdir_in(&self.destination)?;
        unpack(&mut archive, staging.path(), cancel)?;
        let zip_stem = self.source.file_stem().unwrap_or_default();
        move_all_into_place(staging.path(), &self.destination, zip_stem)?;
        Ok(())
    }
}

/// Write every regular file entry of `archive` below `staging`.
fn unpack<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    staging: &Path,
    cancel: &CancelToken,
) -> Result<(), ExtractError> {
    // Entries are usually grouped by folder, so remembering the last folder
    // created avoids a redundant `create_dir_all` call for most entries.
    let mut created_folder: Option<PathBuf> = None;
    for index in 0..archive.len() {
        if cancel.is_cancelled() {
            return Err(ExtractError::Cancelled);
        }
        let mut entry = archive.by_index(index)?;
        // Directory entries are implied by the file paths inside them.
        if !entry.is_file() {
            continue;
        }
        // `enclosed_name` is `None` for absolute paths or paths containing
        // `..`; skipping those prevents "zip slip" writes outside the folder.
        let Some(relative) = entry.enclosed_name() else {
            continue;
        };
        let target = staging.join(relative);
        if let Some(parent) = target.parent()
            && created_folder.as_deref() != Some(parent)
        {
            fs::create_dir_all(parent)?;
            created_folder = Some(parent.to_path_buf());
        }
        // A name repeated inside one archive overwrites, like Python's `extractall`.
        io::copy(&mut entry, &mut File::create(&target)?)?;
    }
    Ok(())
}

/// Move every file from `staging` to the same relative path under `destination`.
///
/// If any move fails, the files already moved are moved back so the destination
/// is left unchanged.
fn move_all_into_place(staging: &Path, destination: &Path, zip_stem: &OsStr) -> io::Result<()> {
    let mut moved: Vec<(PathBuf, PathBuf)> = Vec::new();
    let result = move_each(staging, destination, zip_stem, &mut moved);
    if result.is_err() {
        for (target, staged) in moved.iter().rev() {
            // Best effort: the original error is the one worth reporting.
            let _ = fs::rename(target, staged);
        }
    }
    result
}

/// Move the staged files one by one, recording each `(target, staged)` pair.
fn move_each(
    staging: &Path,
    destination: &Path,
    zip_stem: &OsStr,
    moved: &mut Vec<(PathBuf, PathBuf)>,
) -> io::Result<()> {
    for entry in WalkDir::new(staging).min_depth(1).sort_by_file_name() {
        let entry = entry?;
        if !entry.file_type().is_file() {
            continue;
        }
        let relative = entry
            .path()
            .strip_prefix(staging)
            .expect("walkdir only yields paths inside its root");
        let folder = destination.join(relative.parent().unwrap_or(Path::new("")));
        fs::create_dir_all(&folder)?;
        let name = entry.file_name();
        let target = place_file(entry.path(), &folder, name, zip_stem)?;
        moved.push((target, entry.into_path()));
    }
    Ok(())
}

/// Move `staged` into `folder` under the first name that is free.
///
/// Each attempt is an atomic no-overwrite rename, so archives extracted in
/// parallel can never replace each other's files.
fn place_file(staged: &Path, folder: &Path, name: &OsStr, zip_stem: &OsStr) -> io::Result<PathBuf> {
    for candidate in candidate_names(name, zip_stem) {
        let target = folder.join(candidate);
        match rename_no_clobber(staged, &target) {
            Ok(()) => return Ok(target),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        format!(
            "no free name for {} in {}",
            Path::new(name).display(),
            folder.display()
        ),
    ))
}

/// Names to try for an extracted file: `name`, `<zip>_<name>`, then
/// `<zip>_<stem> (2).<ext>`, `(3)`, ... up to [`MAX_NAME_ATTEMPTS`].
fn candidate_names(name: &OsStr, zip_stem: &OsStr) -> impl Iterator<Item = OsString> {
    let mut prefixed = zip_stem.to_os_string();
    prefixed.push("_");
    prefixed.push(name);
    let prefixed_path = PathBuf::from(&prefixed);
    let stem = prefixed_path.file_stem().unwrap_or_default().to_os_string();
    let extension = prefixed_path.extension().map(OsStr::to_os_string);
    let numbered = (2..=MAX_NAME_ATTEMPTS).map(move |counter| {
        let mut candidate = stem.clone();
        candidate.push(format!(" ({counter})"));
        if let Some(extension) = &extension {
            candidate.push(".");
            candidate.push(extension);
        }
        candidate
    });
    [name.to_os_string(), prefixed].into_iter().chain(numbered)
}

/// Unpacked size of an archive, read from its directory without extracting.
///
/// Falls back to the archive's own size when the archive does not record the
/// sizes up front (streamed ZIPs) or cannot be read.
///
/// # Arguments
///
/// * `archive` - Path of the `.zip` file
pub fn extracted_size(archive: &Path) -> u64 {
    File::open(archive)
        .ok()
        .and_then(|file| ZipArchive::new(BufReader::new(file)).ok())
        .and_then(|zip| zip.decompressed_size())
        .map_or_else(
            || file_size(archive),
            |size| u64::try_from(size).unwrap_or(u64::MAX),
        )
}

impl FileOperation for ZipExtractOperation {
    fn space_needed(&self) -> Option<(&Path, u64)> {
        Some((&self.destination, extracted_size(&self.source)))
    }

    fn execute(&self, cancel: &CancelToken) -> Outcome {
        let name = display_name(&self.source);
        let result = self
            .extract(cancel)
            .and_then(|()| fs::remove_file(&self.source).map_err(ExtractError::from));
        match result {
            Ok(()) => Outcome::success(format!("Extracted + deleted: {name}")),
            Err(ExtractError::Cancelled) => Outcome::skipped(format!("Cancelled: {name}")),
            Err(ExtractError::Archive(error)) => {
                Outcome::error(format!("BAD ZIP: {name} ({error})"))
            }
            Err(ExtractError::Io(error)) => Outcome::error(format!("Error: {name} -> {error}")),
        }
    }
}

/// Build one [`ZipExtractOperation`] per `.zip` file directly inside `folder`.
///
/// # Arguments
///
/// * `folder` - Folder to scan (non-recursive); archives extract into it
///
/// # Returns
///
/// Operations sorted by archive path.
///
/// # Errors
///
/// Returns the I/O error if `folder` cannot be read.
pub fn build_zip_operations(folder: &Path) -> io::Result<Vec<ZipExtractOperation>> {
    Ok(list_files_with_extension(folder, "zip")?
        .into_iter()
        .map(|archive| ZipExtractOperation::new(archive, folder.to_path_buf()))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::operations::OperationStatus;
    use std::io::Write;
    use zip::write::{SimpleFileOptions, ZipWriter};

    fn write_zip(path: &Path, entries: &[(&str, &[u8])]) {
        let mut writer = ZipWriter::new(File::create(path).expect("create zip"));
        for (name, data) in entries {
            writer
                .start_file(*name, SimpleFileOptions::default())
                .expect("start entry");
            writer.write_all(data).expect("write entry");
        }
        writer.finish().expect("finish zip");
    }

    #[test]
    fn extracts_nested_entries_and_deletes_archive() {
        let dir = tempfile::tempdir().expect("temp dir");
        let archive = dir.path().join("pack.zip");
        write_zip(&archive, &[("a.txt", b"alpha"), ("sub/b.txt", b"beta")]);

        let outcome = ZipExtractOperation::new(archive.clone(), dir.path().to_path_buf())
            .execute(&CancelToken::new());

        assert_eq!(outcome.status(), OperationStatus::Success);
        assert_eq!(fs::read(dir.path().join("a.txt")).expect("a"), b"alpha");
        assert_eq!(fs::read(dir.path().join("sub/b.txt")).expect("b"), b"beta");
        assert!(!archive.exists());
    }

    #[test]
    fn conflicting_names_get_zip_stem_prefix() {
        let dir = tempfile::tempdir().expect("temp dir");
        fs::write(dir.path().join("a.txt"), b"original").expect("existing file");
        let archive = dir.path().join("pack.zip");
        write_zip(&archive, &[("a.txt", b"from zip")]);

        ZipExtractOperation::new(archive, dir.path().to_path_buf()).execute(&CancelToken::new());

        assert_eq!(fs::read(dir.path().join("a.txt")).expect("a"), b"original");
        assert_eq!(
            fs::read(dir.path().join("pack_a.txt")).expect("prefixed"),
            b"from zip"
        );
    }

    #[test]
    fn corrupt_archive_is_reported_and_kept() {
        let dir = tempfile::tempdir().expect("temp dir");
        let archive = dir.path().join("broken.zip");
        fs::write(&archive, b"definitely not a zip").expect("write");

        let outcome = ZipExtractOperation::new(archive.clone(), dir.path().to_path_buf())
            .execute(&CancelToken::new());

        assert_eq!(outcome.status(), OperationStatus::Error);
        assert!(outcome.message().starts_with("BAD ZIP: broken.zip"));
        assert!(archive.exists());
    }

    #[test]
    fn repeated_conflicts_get_numbered_names() {
        let dir = tempfile::tempdir().expect("temp dir");
        fs::write(dir.path().join("a.txt"), b"original").expect("existing file");
        fs::write(dir.path().join("pack_a.txt"), b"older extract").expect("existing file");
        let archive = dir.path().join("pack.zip");
        write_zip(&archive, &[("a.txt", b"from zip")]);

        ZipExtractOperation::new(archive, dir.path().to_path_buf()).execute(&CancelToken::new());

        assert_eq!(
            fs::read(dir.path().join("pack_a.txt")).expect("kept"),
            b"older extract"
        );
        assert_eq!(
            fs::read(dir.path().join("pack_a (2).txt")).expect("numbered"),
            b"from zip"
        );
    }

    #[test]
    fn cancelled_extraction_changes_nothing() {
        let dir = tempfile::tempdir().expect("temp dir");
        let archive = dir.path().join("pack.zip");
        write_zip(&archive, &[("a.txt", b"alpha"), ("sub/b.txt", b"beta")]);
        let cancel = CancelToken::new();
        cancel.cancel();

        let outcome =
            ZipExtractOperation::new(archive.clone(), dir.path().to_path_buf()).execute(&cancel);

        assert_eq!(outcome.status(), OperationStatus::Skipped);
        assert!(archive.exists());
        let remaining: Vec<_> = fs::read_dir(dir.path()).expect("list").flatten().collect();
        assert_eq!(remaining.len(), 1, "only the archive should remain");
    }

    #[test]
    fn no_staging_folder_is_left_behind() {
        let dir = tempfile::tempdir().expect("temp dir");
        let archive = dir.path().join("pack.zip");
        write_zip(&archive, &[("a.txt", b"alpha")]);

        ZipExtractOperation::new(archive, dir.path().to_path_buf()).execute(&CancelToken::new());

        let names: Vec<_> = fs::read_dir(dir.path())
            .expect("list")
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["a.txt"]);
    }

    #[test]
    fn failed_move_rolls_back_already_moved_files() {
        let dir = tempfile::tempdir().expect("temp dir");
        let staging = dir.path().join("staging");
        let destination = dir.path().join("dest");
        fs::create_dir_all(staging.join("sub")).expect("mkdir");
        fs::create_dir_all(&destination).expect("mkdir");
        fs::write(staging.join("a.txt"), b"a").expect("write");
        fs::write(staging.join("sub").join("b.txt"), b"b").expect("write");
        // A *file* named `sub` blocks creating the `sub` folder, so the second move fails.
        fs::write(destination.join("sub"), b"blocker").expect("write");

        let result = move_all_into_place(&staging, &destination, OsStr::new("pack"));

        assert!(result.is_err());
        assert!(
            !destination.join("a.txt").exists(),
            "moved file must be rolled back"
        );
        assert!(staging.join("a.txt").exists());
    }

    #[test]
    fn extracted_size_reads_the_archive_directory() {
        let dir = tempfile::tempdir().expect("temp dir");
        let archive = dir.path().join("pack.zip");
        write_zip(
            &archive,
            &[("a.txt", &[b'x'; 3000]), ("b.txt", &[b'y'; 500])],
        );

        assert_eq!(extracted_size(&archive), 3500);
    }

    #[test]
    fn builder_finds_only_zip_files() {
        let dir = tempfile::tempdir().expect("temp dir");
        write_zip(&dir.path().join("one.zip"), &[]);
        fs::write(dir.path().join("notes.txt"), b"x").expect("write");

        let operations = build_zip_operations(dir.path()).expect("scan");

        assert_eq!(operations.len(), 1);
        assert_eq!(operations[0].destination(), dir.path());
        assert_eq!(display_name(operations[0].source()), "one.zip");
    }
}
