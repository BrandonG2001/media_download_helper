//! "Normalize TV Seasons": rename episodes to `Show Name - S01E01.ext`.
//!
//! Episode numbers come from the trailing digits of each filename and are
//! renumbered so the lowest episode in a season becomes `E01`. Season numbers
//! come from `Season NN` folder names (show-root mode) or from the first number
//! in the selected folder's name (single-season mode).

use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::rename::RenameOperation;
use super::{display_name, split_name};

/// Settings for building a TV rename plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
// Missing fields (e.g. from an older settings file) fall back to `Default`.
#[serde(default)]
pub struct TvSeasonsConfig {
    /// How many trailing digits of the stem hold the episode number.
    pub input_digits: usize,
    /// Zero-padded width of the episode number in the new name.
    pub output_digits: usize,
    /// Everything after the last occurrence of this text is replaced.
    pub separator: String,
    /// `true`: the folder holds `Season NN` subfolders. `false`: it is one season.
    pub show_root_mode: bool,
}

impl Default for TvSeasonsConfig {
    fn default() -> Self {
        Self {
            input_digits: 2,
            output_digits: 2,
            separator: "-".to_owned(),
            show_root_mode: true,
        }
    }
}

/// One line of the rename plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TvPlanEntry {
    /// Heading for a season folder.
    Season(String),
    /// An entry that will not be renamed.
    Skip(String),
    /// A planned episode rename.
    Rename(RenameOperation),
}

/// Errors while building a plan.
#[derive(Debug, Error)]
pub enum TvPlanError {
    /// Show-root mode found no `Season NN` subfolders.
    #[error("No valid season folders found")]
    NoSeasonFolders,
    /// A folder could not be listed.
    #[error("Could not read {path}: {source}")]
    Io {
        /// Folder that failed to list.
        path: PathBuf,
        /// Underlying I/O error.
        #[source]
        source: io::Error,
    },
}

/// Fold ASCII digit bytes into a number (callers guarantee they are digits).
fn parse_ascii_digits(digits: &[u8]) -> u64 {
    digits
        .iter()
        .fold(0, |value, digit| value * 10 + u64::from(digit - b'0'))
}

/// Season number from a show-root subfolder named `Season NN...`.
fn root_season_number(name: &str) -> Option<u64> {
    let digits = name.strip_prefix("Season ")?.as_bytes().get(..2)?;
    digits
        .iter()
        .all(u8::is_ascii_digit)
        .then(|| parse_ascii_digits(digits))
}

/// The first 1-2 digit number in `name`, e.g. `"Show S03"` gives `3`.
fn first_number(name: &str) -> Option<u64> {
    let bytes = name.as_bytes();
    let start = bytes.iter().position(u8::is_ascii_digit)?;
    let length = bytes[start..]
        .iter()
        .take(2)
        .take_while(|byte| byte.is_ascii_digit())
        .count();
    Some(parse_ascii_digits(&bytes[start..start + length]))
}

/// Episode number from the last `digits` characters of a stem.
///
/// The stem must be longer than `digits` so a name remains after renaming.
fn trailing_episode(stem: &str, digits: usize) -> Option<u64> {
    if digits == 0 || stem.len() <= digits {
        return None;
    }
    // Working on bytes is safe: if the tail bytes are all ASCII digits they are
    // whole characters, never part of a multi-byte UTF-8 sequence.
    let tail = &stem.as_bytes()[stem.len() - digits..];
    // `u64::MAX` has 20 digits; longer runs cannot be represented.
    (digits <= 19 && tail.iter().all(u8::is_ascii_digit)).then(|| parse_ascii_digits(tail))
}

/// List a folder's entries sorted by name, with a flag for "is a regular file".
fn sorted_entries(dir: &Path) -> Result<Vec<(PathBuf, bool)>, TvPlanError> {
    let to_error = |source| TvPlanError::Io {
        path: dir.to_path_buf(),
        source,
    };
    let mut entries = fs::read_dir(dir)
        .map_err(to_error)?
        .map(|entry| {
            let entry = entry?;
            Ok((entry.path(), entry.file_type()?.is_file()))
        })
        .collect::<io::Result<Vec<_>>>()
        .map_err(to_error)?;
    entries.sort_unstable();
    Ok(entries)
}

/// The season folders to process, each paired with its season number.
fn season_folders(root: &Path, show_root_mode: bool) -> Result<Vec<(PathBuf, u64)>, TvPlanError> {
    if !show_root_mode {
        let season = root
            .file_name()
            .and_then(OsStr::to_str)
            .and_then(first_number)
            .unwrap_or(1);
        return Ok(vec![(root.to_path_buf(), season)]);
    }
    Ok(sorted_entries(root)?
        .into_iter()
        .filter(|(path, _)| path.is_dir())
        .filter_map(|(path, _)| {
            let season = path.file_name()?.to_str().and_then(root_season_number)?;
            Some((path, season))
        })
        .collect())
}

/// Build the new filename for one episode.
fn episode_file_name(name: &str, season: u64, episode: u64, config: &TvSeasonsConfig) -> String {
    let base = name
        .rsplit_once(config.separator.as_str())
        .map_or(name, |(base, _)| base)
        .trim();
    let (_, suffix) = split_name(name);
    let width = config.output_digits;
    format!("{base} - S{season:02}E{episode:0width$}{suffix}")
}

/// Append the plan entries for one season folder.
fn plan_season(
    folder: &Path,
    season: u64,
    config: &TvSeasonsConfig,
    plan: &mut Vec<TvPlanEntry>,
) -> Result<(), TvPlanError> {
    let entries = sorted_entries(folder)?;
    plan.push(TvPlanEntry::Season(display_name(folder).into_owned()));

    // `None` for folders, non-UTF-8 names and files without an episode number.
    let episodes: Vec<Option<(u64, &str)>> = entries
        .iter()
        .map(|(path, is_file)| {
            let name = path.file_name()?.to_str().filter(|_| *is_file)?;
            Some((
                trailing_episode(split_name(name).0, config.input_digits)?,
                name,
            ))
        })
        .collect();
    let Some(first_episode) = episodes.iter().flatten().map(|(episode, _)| *episode).min() else {
        return Ok(());
    };

    for ((path, _), episode) in entries.iter().zip(&episodes) {
        plan.push(match episode {
            Some((episode, name)) => {
                let new_name = episode_file_name(name, season, episode - first_episode + 1, config);
                TvPlanEntry::Rename(RenameOperation::new(
                    path.clone(),
                    path.with_file_name(new_name),
                ))
            }
            None => TvPlanEntry::Skip(display_name(path).into_owned()),
        });
    }
    Ok(())
}

/// Build the full rename plan for a show (or single season) folder.
///
/// # Arguments
///
/// * `root` - Show folder (show-root mode) or a single season folder
/// * `config` - Digit counts, separator and mode
///
/// # Returns
///
/// Plan entries in display order: a [`TvPlanEntry::Season`] heading per season,
/// followed by its skips and renames. Nothing is renamed yet.
///
/// # Errors
///
/// * [`TvPlanError::NoSeasonFolders`] if show-root mode finds no `Season NN` folders
/// * [`TvPlanError::Io`] if a folder cannot be listed
pub fn build_tv_rename_plan(
    root: &Path,
    config: &TvSeasonsConfig,
) -> Result<Vec<TvPlanEntry>, TvPlanError> {
    let seasons = season_folders(root, config.show_root_mode)?;
    if seasons.is_empty() {
        return Err(TvPlanError::NoSeasonFolders);
    }
    let mut plan = Vec::new();
    for (folder, season) in &seasons {
        plan_season(folder, *season, config, &mut plan)?;
    }
    Ok(plan)
}

/// Render a plan as preview lines.
///
/// # Arguments
///
/// * `plan` - Entries from [`build_tv_rename_plan`]
///
/// # Returns
///
/// One string per display line.
pub fn format_plan(plan: &[TvPlanEntry]) -> Vec<String> {
    let mut lines = Vec::with_capacity(plan.len() * 3);
    for entry in plan {
        match entry {
            TvPlanEntry::Season(name) => {
                lines.extend([String::new(), format!("=== {name} ==="), String::new()]);
            }
            TvPlanEntry::Skip(name) => lines.push(format!("SKIP  | {name}")),
            TvPlanEntry::Rename(operation) => lines.extend([
                display_name(operation.source()).into_owned(),
                format!("  -> {}", display_name(operation.destination())),
                String::new(),
            ]),
        }
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    fn touch(path: &Path) {
        fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        fs::write(path, b"").expect("write");
    }

    fn renames(plan: &[TvPlanEntry]) -> Vec<String> {
        plan.iter()
            .filter_map(|entry| match entry {
                TvPlanEntry::Rename(operation) => {
                    Some(display_name(operation.destination()).into_owned())
                }
                TvPlanEntry::Season(_) | TvPlanEntry::Skip(_) => None,
            })
            .collect()
    }

    #[test]
    fn season_number_parsing() {
        assert_eq!(root_season_number("Season 03"), Some(3));
        assert_eq!(root_season_number("Season 12 (2020)"), Some(12));
        assert_eq!(root_season_number("Season 3"), None);
        assert_eq!(root_season_number("Specials"), None);
        assert_eq!(first_number("Show S03"), Some(3));
        assert_eq!(first_number("Show 2019"), Some(20));
        assert_eq!(first_number("Specials"), None);
    }

    #[test]
    fn trailing_episode_requires_digits_and_a_prefix() {
        assert_eq!(trailing_episode("Show - 07", 2), Some(7));
        assert_eq!(trailing_episode("Show - 7a", 2), None);
        assert_eq!(trailing_episode("07", 2), None);
        assert_eq!(trailing_episode("番組 - 12", 2), Some(12));
    }

    #[test]
    fn show_root_mode_renumbers_each_season_from_one() {
        let dir = tempfile::tempdir().expect("temp dir");
        let root = dir.path();
        touch(&root.join("Season 01/My Show - 13.mkv"));
        touch(&root.join("Season 01/My Show - 14.mkv"));
        touch(&root.join("Season 02/My Show - 01.mkv"));
        touch(&root.join("Season 02/notes.txt"));
        touch(&root.join("Extras/My Show - 99.mkv"));

        let plan = build_tv_rename_plan(root, &TvSeasonsConfig::default()).expect("plan");

        assert_eq!(
            renames(&plan),
            [
                "My Show - S01E01.mkv",
                "My Show - S01E02.mkv",
                "My Show - S02E01.mkv"
            ]
        );
        assert!(plan.contains(&TvPlanEntry::Skip("notes.txt".to_owned())));
    }

    #[test]
    fn single_season_mode_uses_folder_number_and_output_width() {
        let dir = tempfile::tempdir().expect("temp dir");
        let season = dir.path().join("Show S3");
        touch(&season.join("Show_05.mkv"));
        let config = TvSeasonsConfig {
            output_digits: 3,
            separator: "_".to_owned(),
            show_root_mode: false,
            ..TvSeasonsConfig::default()
        };

        let plan = build_tv_rename_plan(&season, &config).expect("plan");

        assert_eq!(renames(&plan), ["Show - S03E001.mkv"]);
    }

    #[test]
    fn missing_season_folders_is_an_error() {
        let dir = tempfile::tempdir().expect("temp dir");
        let result = build_tv_rename_plan(dir.path(), &TvSeasonsConfig::default());
        assert!(matches!(result, Err(TvPlanError::NoSeasonFolders)));
    }

    #[test]
    fn format_plan_renders_headers_skips_and_renames() {
        let plan = [
            TvPlanEntry::Season("Season 01".to_owned()),
            TvPlanEntry::Skip("x.txt".to_owned()),
            TvPlanEntry::Rename(RenameOperation::new(
                "a - 01.mkv".into(),
                "a - S01E01.mkv".into(),
            )),
        ];
        assert_eq!(
            format_plan(&plan),
            [
                "",
                "=== Season 01 ===",
                "",
                "SKIP  | x.txt",
                "a - 01.mkv",
                "  -> a - S01E01.mkv",
                ""
            ]
        );
    }
}
