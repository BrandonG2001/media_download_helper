//! MKV to MP4 conversion with OMDb metadata and cover-art embedding.
//!
//! Pipeline per file:
//! 1. `ffmpeg` remux to `.mp4` next to the source
//! 2. Extract the IMDb ID from the filename (`[imdbid - tt1234567]`)
//! 3. Fetch OMDb metadata
//! 4. Download the poster (kept in memory; no temp file)
//! 5. Embed cover + title/year/genre/plot tags
//! 6. Move into a rating subfolder (e.g. `PG-13/`) and strip the IMDb tag

use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::Duration;

use mp4ameta::{Img, MediaType, Tag};
use regex::Regex;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::tools::ExternalTool;
use super::{
    CancelToken, FileOperation, Outcome, background_command, display_name, file_size,
    list_files_with_extension, output_cancellable, rename_no_clobber,
};

/// Default number of files converted in parallel.
pub const DEFAULT_CONVERT_WORKERS: usize = 4;
/// Maximum parallel conversions offered in the GUI (ffmpeg is CPU/disk heavy).
pub const MAX_CONVERT_WORKERS: usize = 8;

const OMDB_URL: &str = "https://www.omdbapi.com/";
const HTTP_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a cached OMDb answer is reused before it is fetched again.
pub const OMDB_CACHE_MAX_AGE: Duration = Duration::from_secs(30 * 24 * 60 * 60);

/// Stream mapping passed to ffmpeg between the input and output paths.
const FFMPEG_STREAM_ARGS: [&str; 16] = [
    "-map",
    "0:v:0", // primary video stream
    "-map",
    "0:a?", // all audio streams
    "-map",
    "0:s:0?", // first subtitle stream, if present
    "-map",
    "-0:t?", // drop attachments (fonts, covers)
    "-c:v",
    "copy",
    "-c:a",
    "copy", // copy video and audio unchanged...
    "-c:s",
    "mov_text", // ...and convert subtitles to the MP4 format
    // Put the index at the front so playback starts immediately when streamed.
    "-movflags",
    "+faststart",
];

/// Re-encode the first audio track to AAC, for players that only handle AAC.
/// Skipped when that track is already AAC (see [`first_audio_codec`]).
const FFMPEG_AAC_REENCODE_ARGS: [&str; 4] = ["-c:a:0", "aac", "-b:a:0", "640k"];

/// IMDb ID embedded in filenames by the MKV Muxer tab, e.g. `[imdbid - tt1234567]`.
///
/// `LazyLock` compiles the regex once, on first use, and shares it across threads.
static IMDB_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\[imdbid\s*-\s*(tt\d+)\]").expect("IMDb pattern is a valid regex")
});

/// Errors from the conversion pipeline.
#[derive(Debug, Error)]
pub enum Mp4Error {
    /// `ffmpeg` could not be started.
    #[error("could not run ffmpeg (install it or set FFMPEG_PATH): {0}")]
    FfmpegLaunch(#[source] io::Error),
    /// `ffmpeg` ran but failed; contains its error output.
    #[error("{0}")]
    Ffmpeg(String),
    /// Network or HTTP-level failure (never includes the request URL or API key).
    #[error("HTTP request failed: {0}")]
    Http(String),
    /// OMDb answered but reported an error such as "Movie not found!".
    #[error("OMDb: {0}")]
    Omdb(String),
    /// Reading or writing MP4 tags failed.
    #[error("tagging failed: {0}")]
    Tag(#[from] mp4ameta::Error),
    /// Filesystem failure.
    #[error(transparent)]
    Io(#[from] io::Error),
    /// The job was cancelled while ffmpeg was running.
    #[error("cancelled")]
    Cancelled,
}

/// Convert a `ureq` error into [`Mp4Error::Http`] without leaking the API key.
///
/// The only `ureq` error whose message contains the URL (and therefore the
/// `apikey` query parameter) is `BadUri`, so it gets a generic message.
fn http_error(error: ureq::Error) -> Mp4Error {
    Mp4Error::Http(match error {
        ureq::Error::BadUri(_) => "invalid request URL".to_owned(),
        other => other.to_string(),
    })
}

/// Metadata returned by the OMDb API (only the fields we use).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct OmdbMetadata {
    title: String,
    year: String,
    genre: String,
    plot: String,
    poster: String,
    rated: String,
    response: String,
    error: String,
}

impl OmdbMetadata {
    /// OMDb uses `"N/A"` for missing values.
    fn present(value: &str) -> Option<&str> {
        (!value.is_empty() && value != "N/A").then_some(value)
    }

    /// Poster image URL, if OMDb has one.
    pub fn poster_url(&self) -> Option<&str> {
        Self::present(&self.poster)
    }

    /// MPAA rating such as `"PG-13"`, if known.
    pub fn rating(&self) -> Option<&str> {
        Self::present(&self.rated)
    }
}

/// Source of movie metadata and poster images.
///
/// This is a trait (like a Python `Protocol`) so tests can substitute a fake
/// that never touches the network.
pub trait MetadataProvider: Sync {
    /// Look up metadata for an IMDb ID such as `tt0133093`.
    ///
    /// # Errors
    ///
    /// Returns [`Mp4Error::Http`] or [`Mp4Error::Omdb`] when the lookup fails.
    fn fetch_metadata(&self, imdb_id: &str) -> Result<OmdbMetadata, Mp4Error>;

    /// Download raw bytes (used for poster images).
    ///
    /// # Errors
    ///
    /// Returns [`Mp4Error::Http`] when the download fails.
    fn download(&self, url: &str) -> Result<Vec<u8>, Mp4Error>;
}

/// [`MetadataProvider`] backed by the real OMDb web API.
#[derive(Debug)]
pub struct OmdbClient {
    agent: ureq::Agent,
    api_key: SecretString,
}

impl OmdbClient {
    /// Create a client using `api_key`.
    ///
    /// # Arguments
    ///
    /// * `api_key` - OMDb API key, wrapped so it cannot be printed accidentally
    pub fn new(api_key: SecretString) -> Self {
        let agent = ureq::Agent::config_builder()
            .timeout_global(Some(HTTP_TIMEOUT))
            // Let 4xx/5xx bodies through so OMDb's own error message can be shown.
            .http_status_as_error(false)
            .build()
            .new_agent();
        Self { agent, api_key }
    }
}

impl MetadataProvider for OmdbClient {
    fn fetch_metadata(&self, imdb_id: &str) -> Result<OmdbMetadata, Mp4Error> {
        let metadata: OmdbMetadata = self
            .agent
            .get(OMDB_URL)
            .query("i", imdb_id)
            .query("apikey", self.api_key.expose_secret())
            .query("plot", "short")
            .call()
            .map_err(http_error)?
            .body_mut()
            .read_json()
            .map_err(http_error)?;
        if metadata.response == "True" {
            Ok(metadata)
        } else {
            Err(Mp4Error::Omdb(metadata.error))
        }
    }

    fn download(&self, url: &str) -> Result<Vec<u8>, Mp4Error> {
        let mut response = self.agent.get(url).call().map_err(http_error)?;
        if !response.status().is_success() {
            return Err(Mp4Error::Http(format!("HTTP {}", response.status())));
        }
        response.body_mut().read_to_vec().map_err(http_error)
    }
}

/// [`MetadataProvider`] that remembers successful lookups on disk.
///
/// The free OMDb tier allows 1,000 requests per day, and re-running a batch
/// would otherwise look every movie up again. Each answer is stored as
/// `<imdb id>.json` in the cache folder and reused for [`OMDB_CACHE_MAX_AGE`].
/// Failed lookups are never cached. Poster downloads go straight through.
#[derive(Debug)]
pub struct CachedProvider<P> {
    inner: P,
    cache_dir: Option<PathBuf>,
    max_age: Duration,
}

impl<P: MetadataProvider> CachedProvider<P> {
    /// Wrap `inner`, caching into `cache_dir` (`None` disables caching).
    ///
    /// # Arguments
    ///
    /// * `inner` - The provider that performs real lookups
    /// * `cache_dir` - Folder for cached answers; created on first write
    pub fn new(inner: P, cache_dir: Option<PathBuf>) -> Self {
        Self {
            inner,
            cache_dir,
            max_age: OMDB_CACHE_MAX_AGE,
        }
    }

    /// Use a different expiry age (builder style).
    pub fn with_max_age(mut self, max_age: Duration) -> Self {
        self.max_age = max_age;
        self
    }

    /// Cache file for `imdb_id`, or `None` if caching is off or the ID is not a
    /// plain IMDb ID (which keeps arbitrary text out of file names).
    fn cache_path(&self, imdb_id: &str) -> Option<PathBuf> {
        let is_plain_id = !imdb_id.is_empty() && imdb_id.bytes().all(|b| b.is_ascii_alphanumeric());
        let cache_dir = self.cache_dir.as_ref().filter(|_| is_plain_id)?;
        Some(cache_dir.join(format!("{imdb_id}.json")))
    }

    /// A cached answer that is younger than `max_age`, if one exists and parses.
    fn read_fresh(&self, path: &Path) -> Option<OmdbMetadata> {
        let age = fs::metadata(path).ok()?.modified().ok()?.elapsed().ok()?;
        if age >= self.max_age {
            return None;
        }
        serde_json::from_slice(&fs::read(path).ok()?).ok()
    }
}

impl<P: MetadataProvider> MetadataProvider for CachedProvider<P> {
    fn fetch_metadata(&self, imdb_id: &str) -> Result<OmdbMetadata, Mp4Error> {
        let path = self.cache_path(imdb_id);
        if let Some(cached) = path.as_deref().and_then(|path| self.read_fresh(path)) {
            return Ok(cached);
        }
        let metadata = self.inner.fetch_metadata(imdb_id)?;
        if let Some(path) = &path {
            // Best effort: a cache that cannot be written only costs a future lookup.
            let _ = path
                .parent()
                .map_or(Ok(()), fs::create_dir_all)
                .and_then(|()| fs::write(path, serde_json::to_vec(&metadata).unwrap_or_default()));
        }
        Ok(metadata)
    }

    fn download(&self, url: &str) -> Result<Vec<u8>, Mp4Error> {
        self.inner.download(url)
    }
}

/// Return the IMDb ID embedded in `name`, if any.
///
/// # Arguments
///
/// * `name` - A filename such as `Movie [imdbid - tt0133093].mkv`
///
/// # Examples
///
/// ```
/// use media_download_helper::operations::mp4::extract_imdb_id;
///
/// assert_eq!(extract_imdb_id("Movie [IMDBID-tt0133093].mkv"), Some("tt0133093"));
/// assert_eq!(extract_imdb_id("Movie.mkv"), None);
/// ```
pub fn extract_imdb_id(name: &str) -> Option<&str> {
    IMDB_PATTERN.captures(name)?.get(1).map(|id| id.as_str())
}

/// Join whitespace-separated words with single spaces (also trims the ends).
fn collapse_whitespace(text: &str) -> String {
    let mut collapsed = String::with_capacity(text.len());
    for word in text.split_whitespace() {
        if !collapsed.is_empty() {
            collapsed.push(' ');
        }
        collapsed.push_str(word);
    }
    collapsed
}

/// Remux `source` (MKV) into `destination` (MP4) with ffmpeg.
///
/// Does nothing if `destination` already exists. A partially written output is
/// deleted on failure so the next run does not mistake it for a finished file.
///
/// # Errors
///
/// * [`Mp4Error::FfmpegLaunch`] if ffmpeg is not installed
/// * [`Mp4Error::Ffmpeg`] with ffmpeg's error output if the conversion fails
/// * [`Mp4Error::Cancelled`] if `cancel` fired while ffmpeg was running
pub fn ffmpeg_convert(
    source: &Path,
    destination: &Path,
    cancel: &CancelToken,
) -> Result<(), Mp4Error> {
    if destination.exists() {
        return Ok(());
    }
    let mut command = background_command(ExternalTool::Ffmpeg.program());
    command
        .args(["-hide_banner", "-loglevel", "error", "-y", "-i"])
        .arg(source)
        .args(FFMPEG_STREAM_ARGS);
    // Copying an AAC track is near-instant and lossless; re-encoding it is
    // neither. Unknown codecs (e.g. ffprobe missing) take the safe path.
    if first_audio_codec(source, cancel).as_deref() != Some("aac") {
        command.args(FFMPEG_AAC_REENCODE_ARGS);
    }
    command.arg(destination);
    let result = match output_cancellable(&mut command, cancel).map_err(Mp4Error::FfmpegLaunch)? {
        Some(output) if output.status.success() => return Ok(()),
        Some(output) => Err(Mp4Error::Ffmpeg(
            String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        )),
        None => Err(Mp4Error::Cancelled),
    };
    // Best effort: the conversion error (or the cancel) is what gets reported.
    let _ = fs::remove_file(destination);
    result
}

/// The `ffprobe` that belongs to the configured `ffmpeg`.
///
/// A bare program name (found on `PATH`) maps to `ffprobe`; a full path (from
/// `FFMPEG_PATH`) maps to the `ffprobe` in the same folder, since the two
/// always ship together.
fn ffprobe_for(ffmpeg: &OsStr) -> PathBuf {
    let probe_name = format!("ffprobe{}", std::env::consts::EXE_SUFFIX);
    match Path::new(ffmpeg).parent() {
        Some(folder) if !folder.as_os_str().is_empty() => folder.join(probe_name),
        _ => PathBuf::from(probe_name),
    }
}

/// Codec of the first audio track (e.g. `"aac"`, `"ac3"`), read with `ffprobe`.
///
/// # Arguments
///
/// * `source` - Media file to inspect
/// * `cancel` - Stops the probe if the job is cancelled
///
/// # Returns
///
/// The ffmpeg codec name, or `None` if the file has no audio or ffprobe could
/// not be run (callers then fall back to re-encoding).
pub fn first_audio_codec(source: &Path, cancel: &CancelToken) -> Option<String> {
    let mut command = background_command(ffprobe_for(&ExternalTool::Ffmpeg.program()));
    command
        .args(["-v", "error", "-select_streams", "a:0"])
        .args(["-show_entries", "stream=codec_name", "-of", "csv=p=0"])
        .arg(source);
    let output = output_cancellable(&mut command, cancel).ok()??;
    if !output.status.success() {
        return None;
    }
    // Older ffprobe versions print blank lines after some streams (e.g. AC-3
    // side data), so take the first non-empty line.
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(str::to_owned)
}

/// Write cover art and OMDb tags into `mp4` in place.
///
/// # Arguments
///
/// * `mp4` - File to tag
/// * `metadata` - OMDb metadata
/// * `artwork` - JPEG poster bytes, if one was downloaded
///
/// # Errors
///
/// Returns [`Mp4Error::Tag`] if the file cannot be parsed or written.
pub fn embed_metadata(
    mp4: &Path,
    metadata: &OmdbMetadata,
    artwork: Option<Vec<u8>>,
) -> Result<(), Mp4Error> {
    let mut tag = Tag::read_from_path(mp4)?;
    tag.set_title(metadata.title.as_str());
    tag.set_year(metadata.year.as_str());
    tag.set_genre(metadata.genre.as_str());
    tag.set_comment(metadata.plot.as_str());
    // `stik` atom value 9 is "Movie" in Apple's current spec (what the Python
    // version wrote); mp4ameta names that value `ShortFilm`.
    tag.set_media_type(MediaType::ShortFilm);
    if let Some(artwork) = artwork {
        tag.set_artwork(Img::jpeg(artwork));
    }
    tag.write_to_path(mp4)?;
    Ok(())
}

/// Move `mp4` into a rating subfolder and strip the IMDb tag from its name.
///
/// # Arguments
///
/// * `mp4` - Converted file
/// * `metadata` - OMDb metadata (only the rating is used)
///
/// # Returns
///
/// The file's final path.
///
/// # Errors
///
/// Returns an I/O error if a folder cannot be created or a target already exists.
pub fn organize_output(mp4: &Path, metadata: &OmdbMetadata) -> io::Result<PathBuf> {
    let mut current = mp4.to_path_buf();

    if let (Some(rating), Some(parent), Some(name)) =
        (metadata.rating(), mp4.parent(), mp4.file_name())
    {
        let rating_folder = parent.join(rating);
        fs::create_dir_all(&rating_folder)?;
        let target = rating_folder.join(name);
        rename_no_clobber(&current, &target)?;
        current = target;
    }

    // Non-UTF-8 names are left as they are rather than risk mangling them.
    if let Some(stem) = current.file_stem().and_then(|stem| stem.to_str()) {
        let cleaned = collapse_whitespace(&IMDB_PATTERN.replace_all(stem, ""));
        if cleaned != stem && !cleaned.is_empty() {
            let target = current.with_file_name(format!("{cleaned}.mp4"));
            rename_no_clobber(&current, &target)?;
            current = target;
        }
    }
    Ok(current)
}

/// Converts one MKV to MP4, then tags and organizes it.
///
/// `'a` is a lifetime parameter: the operation borrows the shared
/// `provider` for as long as it exists, so many operations can share one
/// HTTP client without copying it.
#[derive(Debug)]
pub struct ConvertAndTagOperation<'a, P: MetadataProvider> {
    source: PathBuf,
    destination: PathBuf,
    provider: &'a P,
    skip_without_imdb: bool,
}

impl<'a, P: MetadataProvider> ConvertAndTagOperation<'a, P> {
    /// Create a conversion of `source` to `<source stem>.mp4`.
    ///
    /// # Arguments
    ///
    /// * `source` - Input MKV
    /// * `provider` - Metadata source shared by the batch
    /// * `skip_without_imdb` - Report files without an IMDb ID as skipped
    ///   (they are still converted) instead of successful
    pub fn new(source: PathBuf, provider: &'a P, skip_without_imdb: bool) -> Self {
        let destination = source.with_extension("mp4");
        Self {
            source,
            destination,
            provider,
            skip_without_imdb,
        }
    }

    /// Input file.
    pub fn source(&self) -> &Path {
        &self.source
    }

    /// Initial MP4 path (before organizing).
    pub fn destination(&self) -> &Path {
        &self.destination
    }
}

impl<P: MetadataProvider> FileOperation for ConvertAndTagOperation<'_, P> {
    /// The MP4 is about the size of the MKV; nothing is needed if it already exists.
    fn space_needed(&self) -> Option<(&Path, u64)> {
        if self.destination.exists() {
            return None;
        }
        Some((self.destination.parent()?, file_size(&self.source)))
    }

    fn execute(&self, cancel: &CancelToken) -> Outcome {
        let source_name = display_name(&self.source);
        match ffmpeg_convert(&self.source, &self.destination, cancel) {
            Ok(()) => {}
            Err(Mp4Error::Cancelled) => {
                return Outcome::skipped(format!("[SKIP] Cancelled: {source_name}"));
            }
            Err(error) => {
                return Outcome::error(format!(
                    "[ERROR] Conversion failed: {source_name}\n{error}"
                ));
            }
        }

        let Some(imdb_id) = extract_imdb_id(&source_name) else {
            return if self.skip_without_imdb {
                Outcome::skipped(format!(
                    "[SKIP] No IMDb ID, skipping metadata: {source_name}"
                ))
            } else {
                let converted = display_name(&self.destination);
                Outcome::success(format!("[OK] Converted (no metadata): {converted}"))
            };
        };

        let metadata = match self.provider.fetch_metadata(imdb_id) {
            Ok(metadata) => metadata,
            Err(error) => {
                return Outcome::skipped(format!(
                    "[SKIP] OMDb lookup failed ({imdb_id}: {error}): {source_name}"
                ));
            }
        };

        // A missing poster or a tagging failure is not fatal: the converted file
        // is still organized, and the problem is noted in the log line.
        let artwork = metadata
            .poster_url()
            .and_then(|url| self.provider.download(url).ok());
        let tag_note = embed_metadata(&self.destination, &metadata, artwork)
            .err()
            .map(|error| format!(" ({error})"))
            .unwrap_or_default();

        match organize_output(&self.destination, &metadata) {
            Ok(final_path) => Outcome::success(format!(
                "[OK] Done: {}{tag_note}",
                display_name(&final_path)
            )),
            Err(error) => Outcome::error(format!(
                "[ERROR] Could not organize {}: {error}",
                display_name(&self.destination)
            )),
        }
    }
}

/// Plan one [`ConvertAndTagOperation`] per `.mkv` directly inside `folder`.
///
/// # Arguments
///
/// * `folder` - Folder to scan (non-recursive)
/// * `provider` - Metadata source shared by every operation
/// * `skip_without_imdb` - See [`ConvertAndTagOperation::new`]
///
/// # Errors
///
/// Returns the I/O error if `folder` cannot be read.
pub fn build_convert_operations<'a, P: MetadataProvider>(
    folder: &Path,
    provider: &'a P,
    skip_without_imdb: bool,
) -> io::Result<Vec<ConvertAndTagOperation<'a, P>>> {
    Ok(list_files_with_extension(folder, "mkv")?
        .into_iter()
        .map(|source| ConvertAndTagOperation::new(source, provider, skip_without_imdb))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::operations::OperationStatus;

    /// Offline stand-in for OMDb.
    struct FakeProvider {
        metadata: Option<OmdbMetadata>,
    }

    impl MetadataProvider for FakeProvider {
        fn fetch_metadata(&self, _imdb_id: &str) -> Result<OmdbMetadata, Mp4Error> {
            self.metadata
                .clone()
                .ok_or_else(|| Mp4Error::Omdb("Movie not found!".to_owned()))
        }

        fn download(&self, _url: &str) -> Result<Vec<u8>, Mp4Error> {
            Err(Mp4Error::Http("offline".to_owned()))
        }
    }

    fn metadata(json: &str) -> OmdbMetadata {
        serde_json::from_str(json).expect("valid metadata json")
    }

    /// Fake provider that counts lookups.
    struct CountingProvider(std::sync::atomic::AtomicUsize);

    impl MetadataProvider for CountingProvider {
        fn fetch_metadata(&self, _imdb_id: &str) -> Result<OmdbMetadata, Mp4Error> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Ok(metadata(r#"{"Title":"Cached","Response":"True"}"#))
        }

        fn download(&self, _url: &str) -> Result<Vec<u8>, Mp4Error> {
            Ok(Vec::new())
        }
    }

    fn lookups(provider: &CachedProvider<CountingProvider>) -> usize {
        provider.inner.0.load(std::sync::atomic::Ordering::Relaxed)
    }

    #[test]
    fn cache_serves_repeat_lookups_from_disk() {
        let dir = tempfile::tempdir().expect("temp dir");
        let provider =
            CachedProvider::new(CountingProvider(0.into()), Some(dir.path().join("omdb")));

        let first = provider.fetch_metadata("tt0133093").expect("first lookup");
        let second = provider.fetch_metadata("tt0133093").expect("second lookup");

        assert_eq!(first, second);
        assert_eq!(lookups(&provider), 1);
        assert!(dir.path().join("omdb").join("tt0133093.json").is_file());
    }

    #[test]
    fn expired_cache_entries_are_fetched_again() {
        let dir = tempfile::tempdir().expect("temp dir");
        let provider =
            CachedProvider::new(CountingProvider(0.into()), Some(dir.path().to_path_buf()))
                .with_max_age(Duration::ZERO);

        provider.fetch_metadata("tt1").expect("first lookup");
        provider.fetch_metadata("tt1").expect("second lookup");

        assert_eq!(lookups(&provider), 2);
    }

    #[test]
    fn unusual_ids_and_disabled_cache_bypass_the_disk() {
        let dir = tempfile::tempdir().expect("temp dir");
        let provider =
            CachedProvider::new(CountingProvider(0.into()), Some(dir.path().to_path_buf()));
        let uncached = CachedProvider::new(CountingProvider(0.into()), None);

        provider.fetch_metadata("../escape").expect("lookup");
        uncached.fetch_metadata("tt1").expect("lookup");
        uncached.fetch_metadata("tt1").expect("lookup");

        assert_eq!(fs::read_dir(dir.path()).expect("list").count(), 0);
        assert_eq!(lookups(&uncached), 2);
    }

    #[test]
    fn ffprobe_is_found_next_to_ffmpeg() {
        let exe = std::env::consts::EXE_SUFFIX;
        assert_eq!(
            ffprobe_for(OsStr::new("ffmpeg")),
            PathBuf::from(format!("ffprobe{exe}"))
        );
        assert_eq!(
            ffprobe_for(OsStr::new("/opt/ffmpeg/bin/ffmpeg")),
            Path::new("/opt/ffmpeg/bin").join(format!("ffprobe{exe}"))
        );
    }

    #[test]
    fn missing_file_has_no_audio_codec() {
        let dir = tempfile::tempdir().expect("temp dir");
        assert_eq!(
            first_audio_codec(&dir.path().join("missing.mkv"), &CancelToken::new()),
            None
        );
    }

    #[test]
    fn imdb_id_extraction_is_case_and_space_insensitive() {
        assert_eq!(extract_imdb_id("A [imdbid - tt123].mkv"), Some("tt123"));
        assert_eq!(extract_imdb_id("A [ImdbId-tt9].mkv"), Some("tt9"));
        assert_eq!(extract_imdb_id("A [imdbid - 123].mkv"), None);
    }

    #[test]
    fn imdb_tag_written_by_muxer_is_recognized() {
        let name = crate::operations::mkv::tagged_output_name("Movie", "tt0133093");
        assert_eq!(extract_imdb_id(&name), Some("tt0133093"));
    }

    #[test]
    fn omdb_json_parses_and_hides_not_available_values() {
        let parsed =
            metadata(r#"{"Title":"X","Rated":"N/A","Poster":"http://p","Response":"True"}"#);
        assert_eq!(parsed.rating(), None);
        assert_eq!(parsed.poster_url(), Some("http://p"));
    }

    #[test]
    fn collapse_whitespace_trims_and_joins() {
        assert_eq!(collapse_whitespace("  The   Matrix  "), "The Matrix");
    }

    #[test]
    fn organize_moves_into_rating_folder_and_strips_tag() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mp4 = dir.path().join("The Matrix [imdbid - tt0133093].mp4");
        fs::write(&mp4, b"").expect("write");

        let final_path = organize_output(&mp4, &metadata(r#"{"Rated":"R"}"#)).expect("organize");

        assert_eq!(final_path, dir.path().join("R").join("The Matrix.mp4"));
        assert!(final_path.is_file());
    }

    #[test]
    fn pipeline_organizes_even_when_tagging_fails() {
        // A pre-existing .mp4 makes the pipeline skip ffmpeg, so no external tool is needed.
        let dir = tempfile::tempdir().expect("temp dir");
        let source = dir.path().join("Movie [imdbid - tt1].mkv");
        fs::write(&source, b"").expect("write source");
        fs::write(source.with_extension("mp4"), b"not really an mp4").expect("write mp4");
        let provider = FakeProvider {
            metadata: Some(metadata(
                r#"{"Title":"Movie","Rated":"PG-13","Response":"True"}"#,
            )),
        };

        let outcome =
            ConvertAndTagOperation::new(source, &provider, true).execute(&CancelToken::new());

        assert_eq!(outcome.status(), OperationStatus::Success);
        assert!(
            outcome
                .message()
                .starts_with("[OK] Done: Movie.mp4 (tagging failed")
        );
        assert!(dir.path().join("PG-13").join("Movie.mp4").is_file());
    }

    #[test]
    fn pipeline_reports_missing_imdb_id_and_failed_lookup() {
        let dir = tempfile::tempdir().expect("temp dir");
        let untagged = dir.path().join("Home Video.mkv");
        let tagged = dir.path().join("Gone [imdbid - tt2].mkv");
        for source in [&untagged, &tagged] {
            fs::write(source, b"").expect("write source");
            fs::write(source.with_extension("mp4"), b"").expect("write mp4");
        }
        let provider = FakeProvider { metadata: None };

        let skipped = ConvertAndTagOperation::new(untagged.clone(), &provider, true)
            .execute(&CancelToken::new());
        let converted =
            ConvertAndTagOperation::new(untagged, &provider, false).execute(&CancelToken::new());
        let lookup_failed =
            ConvertAndTagOperation::new(tagged, &provider, true).execute(&CancelToken::new());

        assert_eq!(skipped.status(), OperationStatus::Skipped);
        assert_eq!(converted.status(), OperationStatus::Success);
        assert_eq!(lookup_failed.status(), OperationStatus::Skipped);
        assert!(lookup_failed.message().contains("Movie not found!"));
    }

    #[test]
    fn builder_finds_mkv_files() {
        let dir = tempfile::tempdir().expect("temp dir");
        fs::write(dir.path().join("a.mkv"), b"").expect("write");
        fs::write(dir.path().join("b.mp4"), b"").expect("write");
        let provider = FakeProvider { metadata: None };

        let operations = build_convert_operations(dir.path(), &provider, true).expect("scan");

        assert_eq!(operations.len(), 1);
        assert_eq!(operations[0].destination(), dir.path().join("a.mp4"));
    }
}
