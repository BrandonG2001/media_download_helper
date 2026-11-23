//! MKV track filtering and re-muxing via `mkvmerge` (from MKVToolNix).
//!
//! Python used `pymkv2`, which itself shells out to `mkvmerge`. Here we call
//! `mkvmerge -J` directly to read the track list as JSON, choose tracks, and
//! run one `mkvmerge` command with a single input file.

use std::ffi::OsString;
use std::fmt::Write as _;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::tools::ExternalTool;
use super::{
    CancelToken, FileOperation, Outcome, background_command, display_name, file_size,
    find_files_recursive, output_cancellable,
};

/// Default number of parallel mux threads in batch mode.
pub const DEFAULT_MUX_THREADS: usize = 8;
/// Maximum number of parallel mux threads offered in the GUI.
pub const MAX_MUX_THREADS: usize = 12;
/// Stem suffix of files written by [`OutputMode::Inline`].
pub const MUXED_SUFFIX: &str = "_muxed";

/// Errors while identifying or muxing a file.
#[derive(Debug, Error)]
pub enum MkvError {
    /// `mkvmerge` could not be started.
    #[error("could not run mkvmerge (install MKVToolNix or set MKVMERGE_PATH): {0}")]
    Launch(#[source] io::Error),
    /// `mkvmerge -J` printed something that is not the expected JSON.
    #[error("unexpected mkvmerge output: {0}")]
    Json(#[from] serde_json::Error),
    /// `mkvmerge` could not read the file.
    #[error("{0}")]
    Identify(String),
    /// `mkvmerge` failed while writing the output.
    #[error("{0}")]
    Mux(String),
    /// Creating the output folder failed.
    #[error(transparent)]
    Io(#[from] io::Error),
    /// The job was cancelled while `mkvmerge` was running.
    #[error("cancelled")]
    Cancelled,
}

/// Kind of a track as reported by `mkvmerge -J`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TrackKind {
    /// Video track.
    Video,
    /// Audio track.
    Audio,
    /// Subtitle track.
    Subtitles,
    /// Anything else (e.g. DVD menu buttons).
    #[serde(other)]
    Other,
}

/// Per-track properties nested inside `mkvmerge -J` output.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
struct TrackProperties {
    /// ISO 639-2 language code such as `"eng"`.
    language: Option<String>,
    /// BCP 47 language tag such as `"en-US"` (newer files and mkvmerge versions).
    language_ietf: Option<String>,
    /// Track title.
    track_name: Option<String>,
    /// Container-level commentary flag.
    #[serde(default)]
    flag_commentary: bool,
    /// "Forced" flag: subtitles meant to always show (e.g. foreign-language signs).
    #[serde(default)]
    forced_track: bool,
    /// "Default" flag: the track players pick automatically.
    #[serde(default)]
    default_track: bool,
}

/// One track of an MKV file.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct MkvTrack {
    id: u64,
    #[serde(rename = "type")]
    kind: TrackKind,
    #[serde(default)]
    codec: String,
    #[serde(default)]
    properties: TrackProperties,
}

impl MkvTrack {
    /// Track ID as used in `mkvmerge` arguments.
    pub fn id(&self) -> u64 {
        self.id
    }

    /// Track kind.
    pub fn kind(&self) -> TrackKind {
        self.kind
    }

    /// Codec name, e.g. `"E-AC-3"`.
    pub fn codec(&self) -> &str {
        &self.codec
    }

    /// Language code, if tagged.
    pub fn language(&self) -> Option<&str> {
        self.properties.language.as_deref()
    }

    /// Track title, if set.
    pub fn name(&self) -> Option<&str> {
        self.properties
            .track_name
            .as_deref()
            .filter(|name| !name.is_empty())
    }

    /// Whether the track is flagged as forced.
    pub fn is_forced(&self) -> bool {
        self.properties.forced_track
    }

    /// Whether the track is flagged as the default of its kind.
    pub fn is_default(&self) -> bool {
        self.properties.default_track
    }

    /// Whether the track is commentary, judged by its flag or a name containing "comment".
    pub fn is_commentary(&self) -> bool {
        self.properties.flag_commentary
            || self
                .name()
                .is_some_and(|name| contains_ignore_ascii_case(name, "comment"))
    }
}

/// ASCII case-insensitive substring search that does not allocate.
fn contains_ignore_ascii_case(haystack: &str, needle: &str) -> bool {
    haystack
        .as_bytes()
        .windows(needle.len())
        .any(|window| window.eq_ignore_ascii_case(needle.as_bytes()))
}

/// A language offered in the GUI, with every code it can appear under.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Language {
    /// Name shown in the GUI.
    pub name: &'static str,
    /// Codes meaning this language: the Matroska (ISO 639-2/B) code first, then
    /// any ISO 639-2/T and ISO 639-1 variants. Never empty.
    pub codes: &'static [&'static str],
}

impl Language {
    /// The code stored in settings (the Matroska code).
    pub fn code(self) -> &'static str {
        self.codes[0]
    }
}

/// Languages offered as checkboxes in the MKV Muxer tab.
pub const COMMON_LANGUAGES: [Language; 12] = [
    Language {
        name: "English",
        codes: &["eng", "en"],
    },
    Language {
        name: "Japanese",
        codes: &["jpn", "ja"],
    },
    Language {
        name: "Spanish",
        codes: &["spa", "es"],
    },
    Language {
        name: "French",
        codes: &["fre", "fra", "fr"],
    },
    Language {
        name: "German",
        codes: &["ger", "deu", "de"],
    },
    Language {
        name: "Italian",
        codes: &["ita", "it"],
    },
    Language {
        name: "Portuguese",
        codes: &["por", "pt"],
    },
    Language {
        name: "Russian",
        codes: &["rus", "ru"],
    },
    Language {
        name: "Korean",
        codes: &["kor", "ko"],
    },
    Language {
        name: "Chinese",
        codes: &["chi", "zho", "zh"],
    },
    Language {
        name: "Hindi",
        codes: &["hin", "hi"],
    },
    Language {
        name: "Arabic",
        codes: &["ara", "ar"],
    },
];

/// Whether a selected code and a track's code mean the same language, either
/// literally or as two codes of one entry in [`COMMON_LANGUAGES`].
fn codes_match(selected: &str, track_code: &str) -> bool {
    let known_as = |language: &Language, code: &str| {
        language
            .codes
            .iter()
            .any(|known| known.eq_ignore_ascii_case(code))
    };
    selected.eq_ignore_ascii_case(track_code)
        || COMMON_LANGUAGES
            .iter()
            .any(|language| known_as(language, selected) && known_as(language, track_code))
}

/// A set of chosen languages: checked common languages plus typed-in codes.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LanguageSelection {
    /// Codes of the checked [`COMMON_LANGUAGES`] (their [`Language::code`]).
    pub common: Vec<String>,
    /// Extra comma-separated codes typed by the user, e.g. `"pol, swe"`.
    pub custom: String,
}

impl LanguageSelection {
    /// A selection of the given common-language codes.
    ///
    /// # Examples
    ///
    /// ```
    /// use media_download_helper::operations::mkv::LanguageSelection;
    ///
    /// assert!(!LanguageSelection::of(&["eng"]).is_empty());
    /// ```
    pub fn of(codes: &[&str]) -> Self {
        Self {
            common: codes.iter().map(|code| (*code).to_owned()).collect(),
            custom: String::new(),
        }
    }

    /// Every selected code, common and custom.
    fn codes(&self) -> impl Iterator<Item = &str> {
        let custom = self
            .custom
            .split(',')
            .map(str::trim)
            .filter(|code| !code.is_empty());
        self.common.iter().map(String::as_str).chain(custom)
    }

    /// Whether nothing is selected.
    pub fn is_empty(&self) -> bool {
        self.codes().next().is_none()
    }

    /// Whether `language` is checked.
    pub fn contains(&self, language: Language) -> bool {
        self.common.iter().any(|code| code == language.code())
    }

    /// Check or uncheck `language`.
    pub fn set(&mut self, language: Language, selected: bool) {
        self.common.retain(|code| code != language.code());
        if selected {
            self.common.push(language.code().to_owned());
        }
    }

    /// Whether `track` is in one of the selected languages, judged by its
    /// ISO 639-2 code or the primary part of its IETF tag (`en` of `en-US`).
    pub fn matches(&self, track: &MkvTrack) -> bool {
        self.preference(track).is_some()
    }

    /// Position of `track`'s language in the selection (0 = first choice), or
    /// `None` if its language is not selected.
    fn preference(&self, track: &MkvTrack) -> Option<usize> {
        let ietf_primary = track
            .properties
            .language_ietf
            .as_deref()
            .and_then(|tag| tag.split('-').next());
        let track_codes = [track.language(), ietf_primary];
        self.codes().position(|selected| {
            track_codes
                .iter()
                .flatten()
                .any(|track_code| codes_match(selected, track_code))
        })
    }

    /// Selected languages in order of preference, as names where known
    /// (e.g. `["Japanese", "English", "pol"]`).
    pub fn ordered_names(&self) -> Vec<&str> {
        self.codes()
            .map(|code| {
                COMMON_LANGUAGES
                    .iter()
                    .find(|language| {
                        language
                            .codes
                            .iter()
                            .any(|known| known.eq_ignore_ascii_case(code))
                    })
                    .map_or(code, |language| language.name)
            })
            .collect()
    }
}

/// Track-selection settings shared by batch and single-file muxing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
// Missing fields (e.g. from an older settings file) fall back to `Default`.
#[serde(default)]
pub struct MuxConfig {
    /// Audio languages to keep.
    pub audio_languages: LanguageSelection,
    /// Keep subtitle tracks in [`Self::subtitle_languages`].
    pub include_subtitles: bool,
    /// Subtitle languages to keep when [`Self::include_subtitles`] is on.
    pub subtitle_languages: LanguageSelection,
    /// Keep forced subtitle tracks in any language.
    pub keep_forced_subtitles: bool,
    /// Mark the first kept forced subtitle track as the default subtitle.
    pub default_forced_subtitles: bool,
    /// Skip files that have no non-commentary audio in a selected language.
    pub require_audio_language: bool,
}

impl Default for MuxConfig {
    fn default() -> Self {
        Self {
            audio_languages: LanguageSelection::of(&["eng"]),
            include_subtitles: false,
            subtitle_languages: LanguageSelection::of(&["eng"]),
            keep_forced_subtitles: false,
            default_forced_subtitles: false,
            require_audio_language: true,
        }
    }
}

/// Whether any non-commentary audio track is in one of `languages`.
///
/// # Arguments
///
/// * `tracks` - Tracks from [`identify`]
/// * `languages` - The wanted audio languages
pub fn has_wanted_audio(tracks: &[MkvTrack], languages: &LanguageSelection) -> bool {
    tracks.iter().any(|track| {
        track.kind == TrackKind::Audio && languages.matches(track) && !track.is_commentary()
    })
}

/// Tracks chosen for the output file.
#[derive(Debug, Default, PartialEq, Eq)]
struct MuxSelection<'a> {
    video: Vec<&'a MkvTrack>,
    /// In output order; the first becomes the default audio track.
    audio: Vec<&'a MkvTrack>,
    /// In output order.
    subtitles: Vec<&'a MkvTrack>,
    /// Subtitle track to mark as default, if any.
    default_subtitle: Option<u64>,
}

/// Choose all video, wanted non-commentary audio, and the wanted subtitles.
///
/// Audio and subtitles are ordered by language preference (the order the
/// languages were chosen in); tracks of the same language keep file order.
fn select_tracks<'a>(tracks: &'a [MkvTrack], config: &MuxConfig) -> MuxSelection<'a> {
    let of_kind = |kind: TrackKind| tracks.iter().filter(move |track| track.kind == kind);
    let mut audio: Vec<&MkvTrack> = of_kind(TrackKind::Audio)
        .filter(|track| config.audio_languages.matches(track) && !track.is_commentary())
        .collect();
    // `sort_by_key` is stable, so equal preferences keep their original order.
    audio.sort_by_key(|track| config.audio_languages.preference(track));
    let mut subtitles: Vec<&MkvTrack> = of_kind(TrackKind::Subtitles)
        .filter(|track| {
            (config.include_subtitles && config.subtitle_languages.matches(track))
                || (config.keep_forced_subtitles && track.is_forced())
        })
        .collect();
    // Forced-only picks in other languages (`None`) go after the chosen languages.
    subtitles.sort_by_key(|track| {
        config
            .subtitle_languages
            .preference(track)
            .unwrap_or(usize::MAX)
    });
    let default_subtitle = config
        .default_forced_subtitles
        .then(|| {
            subtitles
                .iter()
                .find(|track| track.is_forced())
                .map(|track| track.id)
        })
        .flatten();
    MuxSelection {
        video: of_kind(TrackKind::Video).collect(),
        audio,
        subtitles,
        default_subtitle,
    }
}

/// Append `--default-track-flag ID:1|0` for every track in `tracks`.
fn push_default_flags(
    args: &mut Vec<OsString>,
    tracks: &[&MkvTrack],
    is_default: impl Fn(usize, &MkvTrack) -> bool,
) {
    for (index, track) in tracks.iter().enumerate() {
        args.push("--default-track-flag".into());
        args.push(format!("{}:{}", track.id, u8::from(is_default(index, track))).into());
    }
}

/// Comma-join track IDs, each preceded by `prefix` (`"0:"` for `--track-order`).
fn join_track_ids<'a>(tracks: impl Iterator<Item = &'a MkvTrack>, prefix: &str) -> String {
    let mut joined = String::new();
    for (index, track) in tracks.enumerate() {
        if index > 0 {
            joined.push(',');
        }
        // Writing into a `String` cannot fail.
        let _ = write!(joined, "{prefix}{}", track.id);
    }
    joined
}

/// Append the select/exclude flags for one kind of track.
///
/// `rename` (a plain function pointer) gives each kept track its new title;
/// `None` keeps the existing titles.
fn push_track_group(
    args: &mut Vec<OsString>,
    tracks: &[&MkvTrack],
    select_flag: &str,
    exclude_flag: &str,
    rename: Option<fn(&MkvTrack) -> &str>,
) {
    if tracks.is_empty() {
        args.push(exclude_flag.into());
        return;
    }
    args.push(select_flag.into());
    args.push(join_track_ids(tracks.iter().copied(), "").into());
    if let Some(rename) = rename {
        for track in tracks {
            args.push("--track-name".into());
            args.push(format!("{}:{}", track.id, rename(track)).into());
        }
    }
}

/// Build the complete `mkvmerge` argument list.
///
/// Video titles are cleared, audio tracks are titled with their codec, and the
/// global title is cleared, matching the original Python behaviour.
fn build_mux_args(
    source: &Path,
    destination: &Path,
    selection: &MuxSelection<'_>,
) -> Vec<OsString> {
    let mut args: Vec<OsString> = vec![
        "-o".into(),
        destination.into(),
        "--title".into(),
        OsString::new(),
    ];
    push_track_group(
        &mut args,
        &selection.video,
        "--video-tracks",
        "--no-video",
        Some(|_| ""),
    );
    push_track_group(
        &mut args,
        &selection.audio,
        "--audio-tracks",
        "--no-audio",
        Some(MkvTrack::codec),
    );
    push_track_group(
        &mut args,
        &selection.subtitles,
        "--subtitle-tracks",
        "--no-subtitles",
        None,
    );
    // Set the default flags explicitly so players pick the preferred tracks.
    push_default_flags(&mut args, &selection.audio, |index, _| index == 0);
    push_default_flags(&mut args, &selection.subtitles, |_, track| {
        selection.default_subtitle == Some(track.id)
    });
    let ordered = selection
        .video
        .iter()
        .chain(&selection.audio)
        .chain(&selection.subtitles);
    args.push("--track-order".into());
    args.push(join_track_ids(ordered.copied(), "0:").into());
    args.push(source.into());
    args
}

/// Shape of `mkvmerge -J` output (only the fields we use).
#[derive(Debug, Deserialize)]
struct Identification {
    #[serde(default)]
    tracks: Vec<MkvTrack>,
    #[serde(default)]
    errors: Vec<String>,
}

/// Read the track list of an MKV file with `mkvmerge -J`.
///
/// # Arguments
///
/// * `path` - MKV file to inspect
///
/// # Returns
///
/// All tracks in container order.
///
/// # Errors
///
/// * [`MkvError::Launch`] if `mkvmerge` is not installed
/// * [`MkvError::Json`] if the output cannot be parsed
/// * [`MkvError::Identify`] if `mkvmerge` reports that the file is unreadable
/// * [`MkvError::Cancelled`] if `cancel` fired while `mkvmerge` was running
pub fn identify(path: &Path, cancel: &CancelToken) -> Result<Vec<MkvTrack>, MkvError> {
    let mut command = background_command(ExternalTool::Mkvmerge.program());
    command.arg("-J").arg(path);
    let output = output_cancellable(&mut command, cancel)
        .map_err(MkvError::Launch)?
        .ok_or(MkvError::Cancelled)?;
    let identification: Identification = serde_json::from_slice(&output.stdout)?;
    if !identification.errors.is_empty() {
        return Err(MkvError::Identify(identification.errors.join("; ")));
    }
    Ok(identification.tracks)
}

/// Human-readable track listing for the single-file preview.
///
/// # Arguments
///
/// * `tracks` - Tracks from [`identify`]
///
/// # Returns
///
/// Preview lines, grouped by video / audio / subtitles.
pub fn describe_tracks(tracks: &[MkvTrack]) -> Vec<String> {
    let mut lines = Vec::with_capacity(tracks.len() + 6);
    let sections = [
        (TrackKind::Video, "=== VIDEO TRACKS ==="),
        (TrackKind::Audio, "=== AUDIO TRACKS ==="),
        (TrackKind::Subtitles, "=== SUBTITLE TRACKS ==="),
    ];
    for (section, (kind, heading)) in sections.into_iter().enumerate() {
        if section > 0 {
            lines.push(String::new());
        }
        lines.push(heading.to_owned());
        for (number, track) in tracks.iter().filter(|track| track.kind == kind).enumerate() {
            let number = number + 1;
            lines.push(match kind {
                TrackKind::Video => format!("[{number}] Codec: {}", track.codec),
                TrackKind::Audio | TrackKind::Subtitles | TrackKind::Other => format!(
                    "[{number}] {} | {} | {}{}",
                    track.language().unwrap_or("und"),
                    track.codec,
                    track.name().unwrap_or("No name"),
                    match (track.is_commentary(), track.is_forced()) {
                        (true, true) => "  [COMMENTARY] [FORCED]",
                        (true, false) => "  [COMMENTARY]",
                        (false, true) => "  [FORCED]",
                        (false, false) => "",
                    },
                ),
            });
        }
    }
    lines
}

/// Output filename for single-file mode, optionally tagged with an IMDb ID.
///
/// The `[imdbid - tt...]` tag is what the MKV to MP4 tab looks for.
///
/// # Arguments
///
/// * `base` - Name without extension
/// * `imdb_id` - IMDb ID such as `tt0133093`, or empty for none
///
/// # Examples
///
/// ```
/// use media_download_helper::operations::mkv::tagged_output_name;
///
/// assert_eq!(tagged_output_name("Movie", "tt1"), "Movie [imdbid - tt1].mkv");
/// assert_eq!(tagged_output_name("Movie", ""), "Movie.mkv");
/// ```
pub fn tagged_output_name(base: &str, imdb_id: &str) -> String {
    if imdb_id.is_empty() {
        format!("{base}.mkv")
    } else {
        format!("{base} [imdbid - {imdb_id}].mkv")
    }
}

/// Re-muxes one MKV into a new file containing only the wanted tracks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MuxOperation {
    source: PathBuf,
    destination: PathBuf,
    config: MuxConfig,
}

impl MuxOperation {
    /// Create a mux of `source` into `destination`.
    ///
    /// # Arguments
    ///
    /// * `source` - Input MKV
    /// * `destination` - Output MKV path (parent folders are created as needed)
    /// * `config` - Track-selection settings
    pub fn new(source: PathBuf, destination: PathBuf, config: MuxConfig) -> Self {
        Self {
            source,
            destination,
            config,
        }
    }

    /// Input file.
    pub fn source(&self) -> &Path {
        &self.source
    }

    /// Output file.
    pub fn destination(&self) -> &Path {
        &self.destination
    }

    fn mux(&self, cancel: &CancelToken) -> Result<Outcome, MkvError> {
        let name = display_name(&self.source);
        // mkvmerge silently replaces an existing output file, so check first.
        // Done before `identify` so re-runs skip finished files without any work.
        if self.destination.exists() {
            return Ok(Outcome::skipped(format!(
                "Skipped (output exists): {}",
                display_name(&self.destination)
            )));
        }
        let tracks = identify(&self.source, cancel)?;
        if self.config.require_audio_language
            && !has_wanted_audio(&tracks, &self.config.audio_languages)
        {
            return Ok(Outcome::skipped(format!(
                "Skipped (no audio in the selected languages): {name}"
            )));
        }
        let selection = select_tracks(&tracks, &self.config);
        if let Some(parent) = self.destination.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut command = background_command(ExternalTool::Mkvmerge.program());
        command.args(build_mux_args(&self.source, &self.destination, &selection));
        let Some(output) = output_cancellable(&mut command, cancel).map_err(MkvError::Launch)?
        else {
            // Killed midway: remove the half-written file so it is not mistaken
            // for a finished one (best effort; the cancel is what gets reported).
            let _ = fs::remove_file(&self.destination);
            return Err(MkvError::Cancelled);
        };
        // mkvmerge exit codes: 0 = OK, 1 = finished with warnings, 2 = error.
        if !matches!(output.status.code(), Some(0 | 1)) {
            let stdout = String::from_utf8_lossy(&output.stdout);
            let errors: Vec<&str> = stdout
                .lines()
                .filter(|line| line.starts_with("Error"))
                .collect();
            let detail = if errors.is_empty() {
                stdout.trim().to_owned()
            } else {
                errors.join("\n")
            };
            return Err(MkvError::Mux(detail));
        }
        Ok(Outcome::success(format!(
            "Muxed: {name} -> {}",
            display_name(&self.destination)
        )))
    }
}

impl FileOperation for MuxOperation {
    /// The output is at most the size of the input (tracks are only removed).
    fn space_needed(&self) -> Option<(&Path, u64)> {
        Some((self.destination.parent()?, file_size(&self.source)))
    }

    fn execute(&self, cancel: &CancelToken) -> Outcome {
        let name = display_name(&self.source);
        self.mux(cancel).unwrap_or_else(|error| match error {
            MkvError::Cancelled => Outcome::skipped(format!("Cancelled: {name}")),
            other => Outcome::error(format!("Error muxing {name}: {other}")),
        })
    }
}

/// Where batch mode writes its output files.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum OutputMode {
    /// Mirror the input folder tree inside a separate output folder.
    #[default]
    OutputFolder,
    /// Write `<stem>_muxed.mkv` next to each source file.
    Inline,
}

/// Whether `path` looks like a file this tool already muxed (`<stem>_muxed.mkv`).
fn is_muxed_output(path: &Path) -> bool {
    path.file_stem()
        .and_then(|stem| stem.to_str())
        .is_some_and(|stem| stem.ends_with(MUXED_SUFFIX))
}

/// Plan one [`MuxOperation`] per MKV found recursively under `input_dir`.
///
/// Files whose stem ends in [`MUXED_SUFFIX`] are skipped: they are outputs of an
/// earlier inline run, and muxing them again would create `*_muxed_muxed.mkv`.
///
/// # Arguments
///
/// * `input_dir` - Folder tree to search
/// * `output_dir` - Output root (used only with [`OutputMode::OutputFolder`])
/// * `mode` - How destination paths are derived
/// * `config` - Track-selection settings for every file
///
/// # Returns
///
/// Operations sorted by source path.
pub fn build_batch_mux_operations(
    input_dir: &Path,
    output_dir: &Path,
    mode: OutputMode,
    config: &MuxConfig,
) -> Vec<MuxOperation> {
    find_files_recursive(input_dir, "mkv")
        .into_iter()
        .filter(|source| !is_muxed_output(source))
        .map(|source| {
            let destination = match mode {
                OutputMode::Inline => {
                    let mut name = source.file_stem().unwrap_or_default().to_os_string();
                    name.push(MUXED_SUFFIX);
                    name.push(".mkv");
                    source.with_file_name(name)
                }
                OutputMode::OutputFolder => {
                    let relative = source
                        .strip_prefix(input_dir)
                        .expect("walkdir only yields paths inside its root");
                    output_dir.join(relative).with_extension("mkv")
                }
            };
            MuxOperation::new(source, destination, config.clone())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args_as_strings(args: &[OsString]) -> Vec<String> {
        args.iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect()
    }

    const SAMPLE_JSON: &str = r#"{
        "tracks": [
            {"id": 0, "type": "video", "codec": "AVC", "properties": {"language": "und"}},
            {"id": 1, "type": "audio", "codec": "E-AC-3",
             "properties": {"language": "eng", "track_name": "Surround"}},
            {"id": 2, "type": "audio", "codec": "AC-3",
             "properties": {"language": "eng", "track_name": "Director's Commentary"}},
            {"id": 3, "type": "audio", "codec": "AAC",
             "properties": {"language": "jpn", "flag_commentary": true}},
            {"id": 4, "type": "audio", "codec": "Opus", "properties": {"language": "jpn"}},
            {"id": 5, "type": "subtitles", "codec": "SRT", "properties": {"language": "eng"}},
            {"id": 6, "type": "subtitles", "codec": "SRT", "properties": {"language": "spa"}},
            {"id": 8, "type": "subtitles", "codec": "SRT",
             "properties": {"language": "fre", "language_ietf": "fr-CA", "forced_track": true}},
            {"id": 7, "type": "buttons", "codec": "VobBtn"}
        ]
    }"#;

    fn sample_tracks() -> Vec<MkvTrack> {
        serde_json::from_str::<Identification>(SAMPLE_JSON)
            .expect("valid sample")
            .tracks
    }

    #[test]
    fn parses_mkvmerge_json() {
        let tracks = sample_tracks();
        assert_eq!(tracks.len(), 9);
        assert!(tracks[7].is_forced());
        assert_eq!(tracks[8].kind(), TrackKind::Other);
        assert_eq!(tracks[1].name(), Some("Surround"));
    }

    #[test]
    fn commentary_detected_by_name_or_flag() {
        let tracks = sample_tracks();
        assert!(!tracks[1].is_commentary());
        assert!(tracks[2].is_commentary());
        assert!(tracks[3].is_commentary());
    }

    #[test]
    fn selection_filters_languages_commentary_and_subtitles() {
        let tracks = sample_tracks();
        let config = MuxConfig {
            audio_languages: LanguageSelection::of(&["eng", "jpn"]),
            include_subtitles: true,
            ..MuxConfig::default()
        };

        let selection = select_tracks(&tracks, &config);

        let ids = |list: &[&MkvTrack]| list.iter().map(|track| track.id()).collect::<Vec<_>>();
        assert_eq!(ids(&selection.video), [0]);
        assert_eq!(ids(&selection.audio), [1, 4]);
        assert_eq!(ids(&selection.subtitles), [5]);
    }

    #[test]
    fn forced_subtitles_are_kept_in_any_language_when_asked() {
        let tracks = sample_tracks();
        let config = MuxConfig {
            keep_forced_subtitles: true,
            ..MuxConfig::default()
        };

        let selection = select_tracks(&tracks, &config);

        let ids: Vec<_> = selection.subtitles.iter().map(|track| track.id()).collect();
        assert_eq!(ids, [8]);
    }

    #[test]
    fn languages_match_across_code_systems_and_custom_codes() {
        let tracks = sample_tracks();
        let french_by_t_code = LanguageSelection::of(&["fra"]);
        let custom_spanish = LanguageSelection {
            common: Vec::new(),
            custom: " pol, SPA ".to_owned(),
        };

        assert!(french_by_t_code.matches(&tracks[7]));
        assert!(custom_spanish.matches(&tracks[6]));
        assert!(!custom_spanish.matches(&tracks[5]));
        assert!(LanguageSelection::default().is_empty());
    }

    #[test]
    fn checking_and_unchecking_common_languages() {
        let mut selection = LanguageSelection::default();
        let japanese = COMMON_LANGUAGES[1];

        selection.set(japanese, true);
        selection.set(japanese, true);
        assert_eq!(selection.common, ["jpn"]);
        selection.set(japanese, false);
        assert!(!selection.contains(japanese));
    }

    #[test]
    fn mux_args_rename_tracks_and_set_order() {
        let tracks = sample_tracks();
        let selection = select_tracks(&tracks, &MuxConfig::default());

        let args = args_as_strings(&build_mux_args(
            Path::new("in.mkv"),
            Path::new("out.mkv"),
            &selection,
        ));

        assert_eq!(
            args,
            [
                "-o",
                "out.mkv",
                "--title",
                "",
                "--video-tracks",
                "0",
                "--track-name",
                "0:",
                "--audio-tracks",
                "1",
                "--track-name",
                "1:E-AC-3",
                "--no-subtitles",
                "--default-track-flag",
                "1:1",
                "--track-order",
                "0:0,0:1",
                "in.mkv",
            ]
        );
    }

    #[test]
    fn audio_follows_language_preference_and_first_is_default() {
        let tracks = sample_tracks();
        let config = MuxConfig {
            audio_languages: LanguageSelection::of(&["jpn", "eng"]),
            include_subtitles: true,
            keep_forced_subtitles: true,
            default_forced_subtitles: true,
            ..MuxConfig::default()
        };

        let selection = select_tracks(&tracks, &config);
        let args = args_as_strings(&build_mux_args(
            Path::new("in.mkv"),
            Path::new("out.mkv"),
            &selection,
        ));

        let audio: Vec<_> = selection.audio.iter().map(|track| track.id()).collect();
        let subtitles: Vec<_> = selection.subtitles.iter().map(|track| track.id()).collect();
        assert_eq!(audio, [4, 1]);
        // English subtitle first (a chosen language), then the forced French one.
        assert_eq!(subtitles, [5, 8]);
        assert_eq!(selection.default_subtitle, Some(8));
        let flags: Vec<_> = args
            .windows(2)
            .filter(|pair| pair[0] == "--default-track-flag")
            .map(|pair| pair[1].clone())
            .collect();
        assert_eq!(flags, ["4:1", "1:0", "5:0", "8:1"]);
        assert_eq!(
            config.audio_languages.ordered_names(),
            ["Japanese", "English"]
        );
    }

    #[test]
    fn audio_requirement_ignores_commentary() {
        let tracks = sample_tracks();
        let english = LanguageSelection::of(&["eng"]);
        assert!(has_wanted_audio(&tracks, &english));
        assert!(!has_wanted_audio(&tracks[2..], &english));
    }

    #[test]
    fn describe_tracks_flags_commentary() {
        let lines = describe_tracks(&sample_tracks());
        assert_eq!(lines[0], "=== VIDEO TRACKS ===");
        assert!(
            lines
                .iter()
                .any(|line| line == "[2] eng | AC-3 | Director's Commentary  [COMMENTARY]")
        );
    }

    #[test]
    fn batch_destinations_follow_output_mode() {
        let dir = tempfile::tempdir().expect("temp dir");
        let input = dir.path().join("in");
        fs::create_dir_all(input.join("show")).expect("mkdir");
        fs::write(input.join("show/ep.MKV"), b"").expect("write");
        let output = dir.path().join("out");

        let mirrored = build_batch_mux_operations(
            &input,
            &output,
            OutputMode::OutputFolder,
            &MuxConfig::default(),
        );
        let inline =
            build_batch_mux_operations(&input, &output, OutputMode::Inline, &MuxConfig::default());

        assert_eq!(
            mirrored[0].destination(),
            output.join("show").join("ep.mkv")
        );
        assert_eq!(
            inline[0].destination(),
            input.join("show").join("ep_muxed.mkv")
        );
    }

    #[test]
    fn batch_skips_previous_muxed_outputs() {
        let dir = tempfile::tempdir().expect("temp dir");
        fs::write(dir.path().join("Movie.mkv"), b"").expect("write");
        fs::write(dir.path().join("Movie_muxed.mkv"), b"").expect("write");

        let operations = build_batch_mux_operations(
            dir.path(),
            dir.path(),
            OutputMode::Inline,
            &MuxConfig::default(),
        );

        assert_eq!(operations.len(), 1);
        assert_eq!(display_name(operations[0].source()), "Movie.mkv");
    }

    #[test]
    fn existing_output_is_skipped_not_overwritten() {
        // The existence check runs before mkvmerge, so no external tool is needed.
        let dir = tempfile::tempdir().expect("temp dir");
        let source = dir.path().join("Movie.mkv");
        let destination = dir.path().join("Movie_muxed.mkv");
        fs::write(&source, b"source").expect("write");
        fs::write(&destination, b"earlier result").expect("write");

        let outcome = MuxOperation::new(source, destination.clone(), MuxConfig::default())
            .execute(&CancelToken::new());

        assert_eq!(
            outcome.status(),
            crate::operations::OperationStatus::Skipped
        );
        assert_eq!(
            outcome.message(),
            "Skipped (output exists): Movie_muxed.mkv"
        );
        assert_eq!(fs::read(destination).expect("read"), b"earlier result");
    }
}
