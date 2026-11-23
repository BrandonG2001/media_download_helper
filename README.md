# Media Download Helper (Rust)

A desktop GUI for managing and processing downloaded media files: a Rust port of the
Python/CustomTkinter **MediaDownloadHelper** (v15), built with [egui/eframe](https://github.com/emilk/egui).

It produces a single self-contained executable with no Python runtime and no installer.

---

## Features

| Tab | What it does |
|---|---|
| **ZIP Extractor** | Batch-extracts ZIP archives from one or more folders (multi-select picker or drag-and-drop from your file manager) in parallel, with a live progress bar. Each archive extracts all-or-nothing: a corrupt archive or a cancel leaves the folder untouched, and the ZIP is only deleted on success |
| **Folder Flattener** | Moves files from nested subfolders up to a root folder, with file-type filters, `(n)` conflict suffixes, and optional empty-folder cleanup |
| **Rename** | Filename Cleaner, Power Rename (with presets), Prepend / Append, and Normalize TV Seasons, all with live preview and multi-level undo |
| **MKV Muxer** | Keeps audio and subtitle tracks in the languages you pick (12 common languages plus any ISO 639 code), ordered by preference with the first audio track as the default; removes commentary, optionally keeps forced subtitles (and shows them by default); batch and single-file modes |
| **MKV -> MP4** | Converts MKV to MP4 with ffmpeg, fetches OMDb metadata + poster, embeds them, and files the result into rating folders (`PG-13/`, `R/`, ...) |

General UI:

- **Ctrl + mouse wheel** zooms the whole interface (Ctrl + `+` / `-` / `0` also work).
- Themes: **Dark** (default), **Light**, **Dark Blue**, **Gray** (picker in the top-right corner).
- **Drag and drop** folders (or an `.mkv` in MKV Muxer > Single File) onto any tab instead of browsing.
- Long-running work runs on background threads; the window stays responsive, and a **Cancel**
  button next to each progress bar stops the batch (running `ffmpeg`/`mkvmerge` processes are
  killed and their partial output deleted).
- **Settings are remembered** between sessions: theme, zoom, window size, the active tab, folders,
  thread counts and options. They are stored per user by eframe (on Windows under
  `%APPDATA%\Media Download Helper`). The OMDb API key is never written there.
- **Free-space check:** before extracting, muxing or converting, the app estimates how much each
  destination drive needs and asks before starting a job that would not fit.
- Every log has a **Save log...** button, and the taskbar entry flashes when a job finishes while
  the window is in the background.
- **Hard-drive aware:** when a chosen folder is on a spinning hard drive, thread counts drop to 2
  (parallel access makes HDDs slower); you can still raise them.

---

## Requirements

### External tools (must be on `PATH`)

| Tool | Needed by | Install |
|---|---|---|
| `ffmpeg` | MKV -> MP4 tab | [ffmpeg.org](https://ffmpeg.org/download.html), `winget install ffmpeg`, `apt install ffmpeg` |
| `mkvmerge` | MKV Muxer tab | Part of [MKVToolNix](https://mkvtoolnix.download/) (`apt install mkvtoolnix`) |

If a tool isn't on `PATH`, set `FFMPEG_PATH` or `MKVMERGE_PATH` in `.env` to its full path (see `.env.example`).
The app checks for both tools at startup and shows a warning banner on the tab that needs a missing one.

### OMDb API key

The MKV -> MP4 tab looks up movie metadata on [OMDb](https://www.omdbapi.com/).
Get a free key at [omdbapi.com/apikey.aspx](https://www.omdbapi.com/apikey.aspx), then either:

- copy `.env.example` to `.env` (next to the executable, or in the folder you launch it from) and set `OMDB_API_KEY=...`, or
- type the key into the tab's **OMDb API key** field.

`.env` is git-ignored. The key is held in a `secrecy::SecretString` and is never written to the log.

Successful lookups are cached for 30 days in your user cache folder (on Windows
`%LOCALAPPDATA%\media_download_helper\omdb`), so re-running a batch does not use up the free tier's
1,000 requests per day. Delete that folder to force fresh lookups.

---

## Building

Requires Rust **1.98+** ([rustup.rs](https://rustup.rs)).

```bash
cargo build --release
# Windows: target/release/media_download_helper.exe
# Linux:   target/release/media_download_helper
```

### Portable release

- **Windows (x86-64):** `.cargo/config.toml` statically links the C runtime, so
  `media_download_helper.exe` runs on any Windows 10/11 machine without the VC++ redistributable.
  Copy the `.exe` (plus an optional `.env`) anywhere. Prebuilt `.zip` archives are attached to each
  GitHub release by the [release workflow](.github/workflows/release.yml).
- **Linux (x86-64 / ARM64):** each GitHub release has a portable `.tar.gz` and a Debian/Ubuntu
  package. The package adds a menu entry with the app icon and pulls in ffmpeg and MKVToolNix as
  recommended packages:

  ```bash
  sudo apt install ./media-download-helper_<version>-1_amd64.deb   # or _arm64.deb
  ```

  Both are built by the [release workflow](.github/workflows/release.yml) on Ubuntu 22.04, so they
  run on glibc 2.35+ distributions. To build yourself, do it on
  the target machine (or a matching container) because `ring` (used for HTTPS) compiles a little C code:

  ```bash
  # Debian/Ubuntu build prerequisites
  sudo apt install build-essential pkg-config libxkbcommon-dev
  cargo build --release
  ```

  Native file dialogs use the XDG desktop portal (`xdg-desktop-portal`), which ships with
  GNOME, KDE and most other desktops.

---

## Development

```bash
cargo test                       # unit tests + doc tests
cargo test --test media_pipeline -- --include-ignored   # end-to-end, needs ffmpeg + mkvmerge
cargo clippy --all-targets -- -D warnings
cargo fmt --check
cargo doc --no-deps --open       # API documentation
```

The [CI workflow](.github/workflows/ci.yml) runs these checks on Linux and Windows for every push to `main`
and every pull request.

Tests use temporary directories and a fake metadata provider, so they never touch your real files
or the network. The end-to-end tests in `tests/media_pipeline.rs` generate a small MKV with ffmpeg
and run the real muxer and converter on it; they are skipped by a plain `cargo test` and run in CI
on Linux.

---

## Project structure

```
build.rs                    # Embeds the icon + version info into the Windows .exe
assets/
├── icon.png / icon.ico     # App icon (window, .exe, Linux menu entry)
└── media-download-helper.desktop  # Linux menu entry (installed by the .deb)
src/
├── lib.rs                  # Library root: GUI-independent logic
├── constants.rs            # Presets, extension lists, default and cache folders
├── main.rs                 # Binary entry point (loads .env, sets the icon, opens the window)
├── operations/
│   ├── mod.rs              # FileOperation, Outcome, CancelToken, run_operations(), path helpers
│   ├── zip.rs              # ZipExtractOperation (all-or-nothing, via a staging folder)
│   ├── flatten.rs          # FlattenMoveOperation, FileCategory, empty-folder cleanup
│   ├── rename.rs           # RenameOperation + pure preview functions
│   ├── tv_seasons.rs       # Normalize TV Seasons planner
│   ├── mkv.rs              # mkvmerge identify, language selection, MuxOperation
│   ├── mp4.rs              # ffmpeg, OMDb client + cache, tagging, ConvertAndTagOperation
│   ├── tools.rs            # Locating and probing ffmpeg / mkvmerge (PATH or .env override)
│   └── storage.rs          # HDD/SSD detection and recommended worker counts
└── gui/
    ├── mod.rs              # App: tab bar, theme picker, Ctrl+scroll zoom, dialog routing
    ├── theme.rs            # Dark / Light / Dark Blue / Gray
    ├── tool_check.rs       # Startup tool check + missing-tool banner
    ├── threads.rs          # Thread-count slider that adapts to hard drives
    ├── dialogs.rs          # In-app modal dialogs and confirmations
    ├── job.rs              # Background jobs: log + progress streaming over channels
    ├── widgets.rs          # Shared widgets (virtualised line list, coloured buttons)
    ├── zip_tab.rs
    ├── flatten_tab.rs
    ├── rename_tab.rs
    ├── mkv_tab.rs
    └── mp4_tab.rs
tests/
└── media_pipeline.rs       # End-to-end tests with real ffmpeg / mkvmerge
```

### Architecture

- Every filesystem action implements the `FileOperation` trait: `execute(&self) -> Outcome`.
  `run_operations` runs a batch on a bounded `rayon` thread pool and streams each `Outcome` to a
  callback as it completes (the equivalent of Python's `ThreadPoolExecutor` + `as_completed`).
- GUI tabs are plain structs owned by `App` (instead of Python mixins). Background work runs on a
  worker thread that sends events through an `mpsc` channel; the UI drains it every frame
  (instead of Tk's `after(0, ...)`).
- Lists (logs, previews) only lay out visible rows, so folders with thousands of files stay smooth.

---

## Differences from the Python version

Behaviour matches the Python app, except for these deliberate fixes:

| Area | Python | Rust |
|---|---|---|
| Folder Flattener | Two same-named files from different subfolders got the same destination and one overwrote the other | Destinations are deduplicated within the batch (case-insensitively on Windows/macOS) and existing files are never overwritten |
| ZIP Extractor | Extracted to the system temp folder, then moved files one by one (a failure midway left a partial extraction) | Extracts into a staging folder on the same drive, then moves everything in with no-overwrite renames, rolling back on failure; entries with unsafe paths (`../`) are skipped |
| MKV Muxer | Commentary flag ignored when a track had no name | Commentary detected by name **or** flag |
| MKV Muxer | Re-running a batch overwrote existing outputs and re-muxed `_muxed` files into `*_muxed_muxed.mkv` | Existing outputs are skipped (`Skipped (output exists)`) and `*_muxed.mkv` inputs are ignored |
| MKV Muxer | Single-file output name defaulted to the input name, colliding with it | Defaults to `<name>_muxed` |
| MKV Muxer | `pymkv2` dependency | Calls `mkvmerge -J` / `mkvmerge` directly |
| MKV -> MP4 | Failed ffmpeg runs left a partial `.mp4` that later runs skipped | Partial output is deleted on failure |
| MKV -> MP4 | Always re-encoded the first audio track to AAC 640k | Copies it unchanged when it is already AAC (checked with `ffprobe`), which is lossless and much faster |
| MKV -> MP4 | Tags were only written when a poster downloaded; poster saved to a temp file | Tags always written, cover art added when available; poster kept in memory |
| MKV -> MP4 | API key hard-coded in source | Read from `.env` / typed in, stored as a secret |
| Renames / moves | Some paths could silently overwrite an existing file | Never overwrites: uses the OS's atomic no-replace rename; conflicts are reported as skipped |
| Logs | Emoji status icons | Plain-text tags such as `[OK]`, `[SKIP]`, `[ERROR]` |

The PyInstaller helper (`GUI_create_exe.py`) has no equivalent: `cargo build --release` produces
the executable directly.

---

## Version history

Versions 1-15 were the Python app (ZIP extractor through MKV -> MP4 converter). Every Rust release
is described in [CHANGELOG.md](CHANGELOG.md), which is also the source of the GitHub release notes.

To release: move the **Unreleased** entries under a new `## [X.Y.Z] - YYYY-MM-DD` heading, set the
same `version` in `Cargo.toml`, and push a `vX.Y.Z` tag. The release workflow refuses to run if the
tag, `Cargo.toml` and the changelog disagree.

---

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option.
