//! Core, GUI-independent logic for Media Download Helper.
//!
//! The crate is split the same way as the original Python project:
//!
//! * [`constants`] - shared presets, extension lists and default folders
//! * [`operations`] - pure business logic (ZIP extraction, flattening, renaming,
//!   MKV muxing, MKV to MP4 conversion). Nothing in here knows about the GUI.
//!
//! The GUI lives in the binary target (`src/main.rs` + `src/gui/`) and is a
//! thin layer over these modules.

pub mod constants;
pub mod operations;
