//! Shared constants: rename presets, file-extension categories and default folders.

use std::path::PathBuf;

/// Name of the environment variable (usually set via `.env`) holding the OMDb API key.
pub const OMDB_API_KEY_ENV: &str = "OMDB_API_KEY";

/// A Power Rename preset: a named search/replace pair.
///
/// Fields are public because presets are immutable compile-time data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PowerRenamePreset {
    /// Text shown in the preset dropdown.
    pub label: &'static str,
    /// Text to search for in the filename stem.
    pub search: &'static str,
    /// Replacement text.
    pub replace: &'static str,
    /// Maximum replacements per filename; `0` means "replace all".
    pub max_occurrences: usize,
}

/// Built-in Power Rename presets. The first entry is the editable "custom" preset.
pub const POWER_RENAME_PRESETS: [PowerRenamePreset; 6] = [
    PowerRenamePreset {
        label: "(Custom)",
        search: "",
        replace: "",
        max_occurrences: 1,
    },
    PowerRenamePreset {
        label: "Remove [Kayoanime]",
        search: "[Kayoanime] ",
        replace: "",
        max_occurrences: 0,
    },
    PowerRenamePreset {
        label: "Spaces -> Underscores",
        search: " ",
        replace: "_",
        max_occurrences: 0,
    },
    PowerRenamePreset {
        label: "Underscores -> Spaces",
        search: "_",
        replace: " ",
        max_occurrences: 0,
    },
    PowerRenamePreset {
        label: "Dots -> Spaces",
        search: ".",
        replace: " ",
        max_occurrences: 0,
    },
    PowerRenamePreset {
        label: "Spaces -> Dots",
        search: " ",
        replace: ".",
        max_occurrences: 0,
    },
];

/// Image file extensions (lowercase, without the leading dot).
pub const IMAGE_EXTENSIONS: &[&str] = &["jpg", "jpeg", "png", "bmp", "gif", "tiff", "webp"];
/// Video file extensions (lowercase, without the leading dot).
pub const VIDEO_EXTENSIONS: &[&str] = &["mp4", "mkv", "avi", "mov", "wmv", "webm", "m4v"];
/// Audio file extensions (lowercase, without the leading dot).
pub const AUDIO_EXTENSIONS: &[&str] = &["mp3", "flac", "aac", "wav", "ogg", "m4a", "opus"];
/// E-book file extensions (lowercase, without the leading dot).
pub const EBOOK_EXTENSIONS: &[&str] = &["epub", "mobi", "pdf"];

/// Return the user's Downloads folder, falling back to the home directory.
///
/// # Returns
///
/// The platform Downloads directory, the home directory if that is unknown,
/// or an empty path (the current directory) as a last resort.
pub fn downloads_folder() -> PathBuf {
    dirs::download_dir()
        .or_else(dirs::home_dir)
        .unwrap_or_default()
}

/// Folder where OMDb lookups are cached, inside the user's cache directory.
///
/// # Returns
///
/// `<cache dir>/media_download_helper/omdb` (on Windows under `%LOCALAPPDATA%`),
/// or `None` if the platform has no cache directory.
pub fn omdb_cache_folder() -> Option<PathBuf> {
    dirs::cache_dir().map(|cache| cache.join("media_download_helper").join("omdb"))
}

/// Return the user's Videos folder, falling back to `~/Videos`.
///
/// # Returns
///
/// The platform Videos directory, `<home>/Videos` if that is unknown,
/// or an empty path (the current directory) as a last resort.
pub fn videos_folder() -> PathBuf {
    dirs::video_dir()
        .or_else(|| dirs::home_dir().map(|home| home.join("Videos")))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_preset_is_custom_and_empty() {
        let custom = POWER_RENAME_PRESETS[0];
        assert_eq!(custom.label, "(Custom)");
        assert!(custom.search.is_empty());
    }

    #[test]
    fn extension_lists_are_lowercase_without_dots() {
        let all = [
            IMAGE_EXTENSIONS,
            VIDEO_EXTENSIONS,
            AUDIO_EXTENSIONS,
            EBOOK_EXTENSIONS,
        ];
        for extension in all.iter().flat_map(|list| list.iter()) {
            assert!(!extension.starts_with('.'));
            assert_eq!(*extension, extension.to_ascii_lowercase());
        }
    }
}
