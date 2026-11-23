//! ZIP archive extraction.
//!
//! Unlike the Python version (which extracted into a temp folder and then moved
//! every file), entries are streamed straight to their final location. That
//! halves the disk I/O when the temp folder is on another drive.

use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{self, BufReader};
use std::path::{Path, PathBuf};

use thiserror::Error;
use zip::ZipArchive;
use zip::result::ZipError;

use super::{CancelToken, FileOperation, Outcome, display_name, list_files_with_extension};

/// Default number of archives extracted in parallel.
pub const ZIP_WORKERS: usize = 12;

/// Internal failure modes of a single extraction.
#[derive(Debug, Error)]
enum ExtractError {
    /// The archive is corrupt or uses an unsupported feature.
    #[error("{0}")]
    Archive(#[from] ZipError),
    /// Reading the archive or writing an extracted file failed.
    #[error("{0}")]
    Io(#[from] io::Error),
}

/// Extracts one ZIP archive into a destination folder, then deletes the archive.
///
/// If an extracted file would overwrite an existing one, it is written as
/// `<zip stem>_<file name>` instead.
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

    /// Stream every regular file entry to disk.
    fn extract(&self) -> Result<(), ExtractError> {
        let mut archive = ZipArchive::new(BufReader::new(File::open(&self.source)?))?;
        let zip_stem = self.source.file_stem().unwrap_or_default();
        // Entries are usually grouped by folder, so remembering the last folder
        // created avoids a redundant `create_dir_all` call for most entries.
        let mut created_folder: Option<PathBuf> = None;

        for index in 0..archive.len() {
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
            let target = self.destination.join(relative);
            if let Some(parent) = target.parent()
                && created_folder.as_deref() != Some(parent)
            {
                fs::create_dir_all(parent)?;
                created_folder = Some(parent.to_path_buf());
            }
            let mut output = create_with_fallback(&target, zip_stem)?;
            io::copy(&mut entry, &mut output)?;
        }
        Ok(())
    }
}

/// Create `target`, or `<zip_stem>_<name>` next to it if `target` already exists.
///
/// `File::create_new` checks for existence and creates the file in one atomic
/// step, so archives extracted in parallel cannot race each other.
fn create_with_fallback(target: &Path, zip_stem: &OsStr) -> io::Result<File> {
    match File::create_new(target) {
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            let mut renamed = zip_stem.to_os_string();
            renamed.push("_");
            renamed.push(target.file_name().unwrap_or_default());
            File::create(target.with_file_name(renamed))
        }
        result => result,
    }
}

impl FileOperation for ZipExtractOperation {
    // Archives are not interrupted midway: cancelling stops the batch
    // between archives, so no archive is left half-extracted by a cancel.
    fn execute(&self, _cancel: &CancelToken) -> Outcome {
        let name = display_name(&self.source);
        let result = self
            .extract()
            .and_then(|()| fs::remove_file(&self.source).map_err(ExtractError::from));
        match result {
            Ok(()) => Outcome::success(format!("Extracted + deleted: {name}")),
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
