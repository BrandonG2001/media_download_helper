# Changelog

All notable changes to Media Download Helper are recorded here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project uses
[Semantic Versioning](https://semver.org/).

When releasing, rename **Unreleased** to the new version and date, and push a matching
`vX.Y.Z` tag. The release workflow publishes that section as the GitHub release notes.

## [Unreleased]

## [15.3.0] - 2026-11-22

### Added
- Free-space check before ZIP extraction, muxing and MKV to MP4 conversion: if a destination
  drive is too small, the app says how much is needed and asks before starting.
- MKV Muxer orders audio and subtitle tracks by language preference (the order the languages
  were checked) and marks the first audio track as the default, so players pick it
  automatically.
- Option to show forced subtitles by default.
- "Save log..." button above every log.
- The taskbar entry flashes when a job finishes while the window is in the background.

### Changed
- MKV to MP4 copies the first audio track unchanged when it is already AAC instead of
  re-encoding it, which is lossless and much faster. Other codecs are still converted to AAC.
- Converted MP4s start playing immediately when streamed (`+faststart`).
- Moves between drives are flushed to disk and size-checked before the original is deleted.

## [15.2.0] - 2026-11-22

### Added
- Pick audio and subtitle languages from 12 common languages or any ISO 639 code, and
  optionally keep forced subtitles in any language.
- OMDb lookups are cached for 30 days, so re-running a batch does not use up the free tier's
  daily limit.
- App icon in the window, the Windows `.exe` (which also shows its version in file
  properties) and the Linux app menu.
- Debian/Ubuntu `.deb` packages for x86-64 and ARM64.

### Changed
- The MKV Muxer's language settings use a new format, so that tab starts from the defaults
  (English audio and subtitles) once.

### Fixed
- ZIP extraction is all-or-nothing: a corrupt archive, a full disk or a cancel leaves the
  folder exactly as it was, and the ZIP is only deleted after a complete extraction. Cancel
  also stops in the middle of a large archive.

## [15.1.0] - 2026-11-22

### Added
- Cancel button next to every progress bar; running ffmpeg/mkvmerge processes are stopped
  and their partial output deleted.
- Settings are remembered between sessions (theme, zoom, window size, active tab, folders,
  thread counts and options). The OMDb API key is never saved there.
- Thread counts drop to 2 for folders on spinning hard drives.
- Startup check for ffmpeg and mkvmerge, with a banner and a "Check again" button;
  `FFMPEG_PATH` / `MKVMERGE_PATH` in `.env` can point at a specific install.
- Drag and drop on every tab.
- CI on Linux and Windows, including end-to-end tests against real ffmpeg and mkvmerge.
- Licensed under MIT OR Apache-2.0.

### Changed
- Building from source needs Rust 1.98 or newer.

### Fixed
- Renames, moves, undo and the MP4 organizer use the operating system's atomic no-replace
  rename, so a file can never be overwritten.
- Single-file mux output defaults to `<name>_muxed` so it cannot collide with the input.
- The Folder Flattener only copies when moving across drives; other errors are reported.

## [15.0.0] - 2026-11-22

### Added
- Rust port of the Python MediaDownloadHelper v15 with all five tabs: ZIP Extractor, Folder
  Flattener, Rename (four modes with multi-level undo), MKV Muxer and MKV to MP4.
- Ctrl + scroll zoom and Dark, Light, Dark Blue and Gray themes.
- Multi-folder picker and drag and drop in the ZIP Extractor.
- `_muxed` pattern in the Filename Cleaner.
- Portable Windows `.exe` and Linux x86-64/ARM64 builds.

### Fixed
- The Folder Flattener no longer overwrites same-named files from different subfolders.
- Re-running a batch mux skips existing outputs and ignores `*_muxed.mkv` inputs.
- Failed ffmpeg runs no longer leave partial `.mp4` files behind.
- Commentary tracks are detected by flag or by name.
- The OMDb API key is no longer hard-coded.

[Unreleased]: https://github.com/BrandonG2001/media_download_helper/compare/v15.3.0...HEAD
[15.3.0]: https://github.com/BrandonG2001/media_download_helper/compare/v15.2.0...v15.3.0
[15.2.0]: https://github.com/BrandonG2001/media_download_helper/compare/v15.1.0...v15.2.0
[15.1.0]: https://github.com/BrandonG2001/media_download_helper/compare/v15.0.0...v15.1.0
[15.0.0]: https://github.com/BrandonG2001/media_download_helper/releases/tag/v15.0.0
