//! End-to-end tests that run the real `ffmpeg` and `mkvmerge` binaries.
//!
//! They are `#[ignore]`d so a plain `cargo test` works without the tools. CI
//! installs both and runs them with `cargo test -- --include-ignored`; locally:
//!
//! ```text
//! cargo test --test media_pipeline -- --include-ignored
//! ```

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use media_download_helper::operations::mkv::{
    LanguageSelection, MkvTrack, MuxConfig, MuxOperation, TrackKind, identify,
};
use media_download_helper::operations::mp4::{
    ConvertAndTagOperation, MetadataProvider, Mp4Error, OmdbMetadata, first_audio_codec,
};
use media_download_helper::operations::tools::ExternalTool;
use media_download_helper::operations::{CancelToken, FileOperation, OperationStatus};

/// Build a 1-second MKV with: one video track, English + Japanese audio, an
/// English commentary track, and one forced English subtitle track.
fn make_sample_mkv(dir: &Path, name: &str) -> PathBuf {
    make_sample_mkv_with_audio(dir, name, "aac")
}

/// Like [`make_sample_mkv`], with every audio track encoded as `audio_codec`.
fn make_sample_mkv_with_audio(dir: &Path, name: &str, audio_codec: &str) -> PathBuf {
    let subtitles = dir.join("subs.srt");
    fs::write(&subtitles, "1\n00:00:00,000 --> 00:00:00,900\nHello\n").expect("write srt");
    let output = dir.join(name);
    let status = Command::new(ExternalTool::Ffmpeg.program())
        .args(["-hide_banner", "-loglevel", "error", "-y"])
        .args(["-f", "lavfi", "-i", "testsrc=duration=1:size=64x64:rate=10"])
        .args(["-f", "lavfi", "-i", "sine=frequency=440:duration=1"])
        .args(["-f", "lavfi", "-i", "sine=frequency=660:duration=1"])
        .args(["-f", "lavfi", "-i", "sine=frequency=880:duration=1"])
        .arg("-i")
        .arg(&subtitles)
        .args([
            "-map", "0:v", "-map", "1:a", "-map", "2:a", "-map", "3:a", "-map", "4:s",
        ])
        .args(["-c:v", "mpeg4", "-c:a", audio_codec, "-c:s", "srt"])
        .args([
            "-metadata:s:a:0",
            "language=eng",
            "-metadata:s:a:0",
            "title=Main",
        ])
        .args(["-metadata:s:a:1", "language=jpn"])
        .args([
            "-metadata:s:a:2",
            "language=eng",
            "-metadata:s:a:2",
            "title=Director Commentary",
        ])
        .args([
            "-metadata:s:s:0",
            "language=eng",
            "-disposition:s:0",
            "forced",
        ])
        .arg(&output)
        .status()
        .expect("ffmpeg should start");
    assert!(status.success(), "ffmpeg failed to build the sample file");
    output
}

/// Tracks of one kind, as `(language, name)` pairs.
fn tracks_of(tracks: &[MkvTrack], kind: TrackKind) -> Vec<(String, String)> {
    tracks
        .iter()
        .filter(|track| track.kind() == kind)
        .map(|track| {
            (
                track.language().unwrap_or("und").to_owned(),
                track.name().unwrap_or_default().to_owned(),
            )
        })
        .collect()
}

#[test]
#[ignore = "needs ffmpeg and mkvmerge (run with --include-ignored)"]
fn sample_file_has_the_expected_tracks() {
    let dir = tempfile::tempdir().expect("temp dir");
    let source = make_sample_mkv(dir.path(), "sample.mkv");

    let tracks = identify(&source, &CancelToken::new()).expect("identify");

    assert_eq!(tracks_of(&tracks, TrackKind::Video).len(), 1);
    assert_eq!(tracks_of(&tracks, TrackKind::Audio).len(), 3);
    assert_eq!(tracks_of(&tracks, TrackKind::Subtitles).len(), 1);
}

#[test]
#[ignore = "needs ffmpeg and mkvmerge (run with --include-ignored)"]
fn mux_keeps_english_audio_and_subtitles_and_drops_commentary() {
    let dir = tempfile::tempdir().expect("temp dir");
    let source = make_sample_mkv(dir.path(), "sample.mkv");
    let destination = dir.path().join("out").join("sample_muxed.mkv");
    let config = MuxConfig {
        include_subtitles: true,
        ..MuxConfig::default()
    };

    let outcome =
        MuxOperation::new(source, destination.clone(), config).execute(&CancelToken::new());

    assert_eq!(
        outcome.status(),
        OperationStatus::Success,
        "{}",
        outcome.message()
    );
    let tracks = identify(&destination, &CancelToken::new()).expect("identify output");
    assert_eq!(
        tracks_of(&tracks, TrackKind::Video),
        [("und".to_owned(), String::new())]
    );
    // Audio is renamed to its codec; the commentary and Japanese tracks are gone.
    assert_eq!(
        tracks_of(&tracks, TrackKind::Audio),
        [("eng".to_owned(), "AAC".to_owned())]
    );
    assert_eq!(tracks_of(&tracks, TrackKind::Subtitles).len(), 1);
}

#[test]
#[ignore = "needs ffmpeg and mkvmerge (run with --include-ignored)"]
fn mux_with_japanese_keeps_both_languages_without_subtitles() {
    let dir = tempfile::tempdir().expect("temp dir");
    let source = make_sample_mkv(dir.path(), "sample.mkv");
    let destination = dir.path().join("both.mkv");
    let config = MuxConfig {
        audio_languages: LanguageSelection::of(&["eng", "jpn"]),
        include_subtitles: false,
        ..MuxConfig::default()
    };

    let outcome =
        MuxOperation::new(source, destination.clone(), config).execute(&CancelToken::new());

    assert_eq!(
        outcome.status(),
        OperationStatus::Success,
        "{}",
        outcome.message()
    );
    let tracks = identify(&destination, &CancelToken::new()).expect("identify output");
    let languages: Vec<_> = tracks_of(&tracks, TrackKind::Audio)
        .into_iter()
        .map(|(language, _)| language)
        .collect();
    assert_eq!(languages, ["eng", "jpn"]);
    assert!(tracks_of(&tracks, TrackKind::Subtitles).is_empty());
}

#[test]
#[ignore = "needs ffmpeg and mkvmerge (run with --include-ignored)"]
fn cancelled_mux_leaves_no_output() {
    let dir = tempfile::tempdir().expect("temp dir");
    let source = make_sample_mkv(dir.path(), "sample.mkv");
    let destination = dir.path().join("cancelled.mkv");
    let cancel = CancelToken::new();
    cancel.cancel();

    let outcome =
        MuxOperation::new(source, destination.clone(), MuxConfig::default()).execute(&cancel);

    assert_eq!(outcome.status(), OperationStatus::Skipped);
    assert!(outcome.message().starts_with("Cancelled"));
    assert!(!destination.exists());
}

/// Offline stand-in for OMDb returning fixed metadata.
struct FakeOmdb;

impl MetadataProvider for FakeOmdb {
    fn fetch_metadata(&self, _imdb_id: &str) -> Result<OmdbMetadata, Mp4Error> {
        Ok(serde_json::from_str(
            r#"{"Title":"The Matrix","Year":"1999","Genre":"Action","Plot":"A hacker learns the truth.",
                "Rated":"R","Poster":"N/A","Response":"True"}"#,
        )
        .expect("valid metadata"))
    }

    fn download(&self, _url: &str) -> Result<Vec<u8>, Mp4Error> {
        Err(Mp4Error::Http("offline".to_owned()))
    }
}

#[test]
#[ignore = "needs ffmpeg and mkvmerge (run with --include-ignored)"]
fn convert_tags_and_organizes_the_mp4() {
    let dir = tempfile::tempdir().expect("temp dir");
    let source = make_sample_mkv(dir.path(), "The Matrix [imdbid - tt0133093].mkv");

    let outcome = ConvertAndTagOperation::new(source, &FakeOmdb, true).execute(&CancelToken::new());

    assert_eq!(
        outcome.status(),
        OperationStatus::Success,
        "{}",
        outcome.message()
    );
    let final_path = dir.path().join("R").join("The Matrix.mp4");
    assert!(final_path.is_file(), "expected {}", final_path.display());
    let tag = mp4ameta::Tag::read_from_path(&final_path).expect("read tags");
    assert_eq!(tag.title(), Some("The Matrix"));
    assert_eq!(tag.year(), Some("1999"));
    // `+faststart` puts the index before the media data, and tagging keeps it there.
    let boxes = top_level_boxes(&final_path);
    let position = |name: &str| boxes.iter().position(|found| found == name);
    assert!(
        matches!((position("moov"), position("mdat")), (Some(moov), Some(mdat)) if moov < mdat),
        "box order: {boxes:?}"
    );
    // All three audio tracks survive (the first re-encoded to AAC) and the
    // subtitle becomes MP4 timed text.
    assert_eq!(stream_codecs(&final_path, "a"), ["aac", "aac", "aac"]);
    assert_eq!(stream_codecs(&final_path, "s"), ["mov_text"]);
}

/// Codec names of the streams of one type (`a` audio, `s` subtitles) via ffprobe.
///
/// ffprobe is used rather than `mkvmerge -J` because older MKVToolNix releases
/// (e.g. Ubuntu 22.04's) do not list MP4 timed-text subtitle tracks.
fn stream_codecs(file: &Path, stream_type: &str) -> Vec<String> {
    let output = Command::new("ffprobe")
        .args(["-v", "error", "-select_streams", stream_type])
        .args(["-show_entries", "stream=codec_name", "-of", "csv=p=0"])
        .arg(file)
        .output()
        .expect("ffprobe should start");
    assert!(
        output.status.success(),
        "ffprobe failed on {}",
        file.display()
    );
    // Older ffprobe versions (e.g. Ubuntu 22.04's) print blank lines after
    // AC-3 streams, so skip empty lines.
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect()
}

#[test]
#[ignore = "needs ffmpeg and mkvmerge (run with --include-ignored)"]
fn cancelled_conversion_leaves_no_mp4() {
    let dir = tempfile::tempdir().expect("temp dir");
    let source = make_sample_mkv(dir.path(), "Movie.mkv");
    let cancel = CancelToken::new();
    cancel.cancel();

    let outcome = ConvertAndTagOperation::new(source, &FakeOmdb, false).execute(&cancel);

    assert_eq!(outcome.status(), OperationStatus::Skipped);
    assert!(!dir.path().join("Movie.mp4").exists());
}

/// Total bytes of the first audio track's packets. A stream copy keeps them
/// byte-for-byte; a re-encode changes them.
fn first_audio_packet_bytes(file: &Path) -> u64 {
    let output = Command::new("ffprobe")
        .args(["-v", "error", "-select_streams", "a:0"])
        .args(["-show_entries", "packet=size", "-of", "csv=p=0"])
        .arg(file)
        .output()
        .expect("ffprobe should start");
    assert!(
        output.status.success(),
        "ffprobe failed on {}",
        file.display()
    );
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| line.trim().trim_end_matches(',').parse::<u64>().ok())
        .sum()
}

#[test]
#[ignore = "needs ffmpeg and mkvmerge (run with --include-ignored)"]
fn aac_audio_is_copied_not_reencoded() {
    let dir = tempfile::tempdir().expect("temp dir");
    let source = make_sample_mkv(dir.path(), "Movie.mkv");
    assert_eq!(
        first_audio_codec(&source, &CancelToken::new()).as_deref(),
        Some("aac")
    );

    let outcome =
        ConvertAndTagOperation::new(source.clone(), &FakeOmdb, false).execute(&CancelToken::new());

    assert_eq!(
        outcome.status(),
        OperationStatus::Success,
        "{}",
        outcome.message()
    );
    let converted = dir.path().join("Movie.mp4");
    assert_eq!(
        first_audio_packet_bytes(&converted),
        first_audio_packet_bytes(&source)
    );
}

#[test]
#[ignore = "needs ffmpeg and mkvmerge (run with --include-ignored)"]
fn non_aac_first_audio_is_reencoded_to_aac() {
    let dir = tempfile::tempdir().expect("temp dir");
    let source = make_sample_mkv_with_audio(dir.path(), "Movie.mkv", "ac3");
    assert_eq!(
        first_audio_codec(&source, &CancelToken::new()).as_deref(),
        Some("ac3")
    );

    let outcome =
        ConvertAndTagOperation::new(source, &FakeOmdb, false).execute(&CancelToken::new());

    assert_eq!(
        outcome.status(),
        OperationStatus::Success,
        "{}",
        outcome.message()
    );
    // Only the first track is converted; the others are copied as they are.
    assert_eq!(
        stream_codecs(&dir.path().join("Movie.mp4"), "a"),
        ["aac", "ac3", "ac3"]
    );
}

/// Names of the top-level MP4 boxes, in file order (e.g. `ftyp`, `moov`, `mdat`).
fn top_level_boxes(file: &Path) -> Vec<String> {
    let data = fs::read(file).expect("read mp4");
    let mut boxes = Vec::new();
    let mut offset = 0usize;
    while offset + 8 <= data.len() {
        let size32 = u32::from_be_bytes(data[offset..offset + 4].try_into().expect("4 bytes"));
        boxes.push(String::from_utf8_lossy(&data[offset + 4..offset + 8]).into_owned());
        let size = match size32 {
            0 => break, // box runs to the end of the file
            1 => usize::try_from(u64::from_be_bytes(
                data[offset + 8..offset + 16].try_into().expect("8 bytes"),
            ))
            .expect("box size fits in memory"),
            size => size as usize,
        };
        offset += size;
    }
    boxes
}

#[test]
#[ignore = "needs ffmpeg and mkvmerge (run with --include-ignored)"]
fn mux_orders_audio_by_preference_and_sets_default_flags() {
    let dir = tempfile::tempdir().expect("temp dir");
    let source = make_sample_mkv(dir.path(), "sample.mkv");
    let destination = dir.path().join("ordered.mkv");
    let config = MuxConfig {
        audio_languages: LanguageSelection::of(&["jpn", "eng"]),
        keep_forced_subtitles: true,
        default_forced_subtitles: true,
        ..MuxConfig::default()
    };

    let outcome =
        MuxOperation::new(source, destination.clone(), config).execute(&CancelToken::new());

    assert_eq!(
        outcome.status(),
        OperationStatus::Success,
        "{}",
        outcome.message()
    );
    let tracks = identify(&destination, &CancelToken::new()).expect("identify output");
    let audio: Vec<_> = tracks
        .iter()
        .filter(|track| track.kind() == TrackKind::Audio)
        .map(|track| {
            (
                track.language().unwrap_or("und").to_owned(),
                track.is_default(),
            )
        })
        .collect();
    assert_eq!(audio, [("jpn".to_owned(), true), ("eng".to_owned(), false)]);
    let subtitle = tracks
        .iter()
        .find(|track| track.kind() == TrackKind::Subtitles)
        .expect("forced subtitle kept");
    assert!(subtitle.is_forced() && subtitle.is_default());
}
