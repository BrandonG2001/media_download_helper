//! Media Download Helper - desktop entry point.
//!
//! Loads `.env` (for `OMDB_API_KEY`), then opens the GUI window.

// In release builds on Windows, do not open a console window next to the GUI.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod gui;

use anyhow::{Context, anyhow};

/// Window title and persistence identifier.
const APP_NAME: &str = "Media Download Helper";

/// Window/taskbar icon, compiled into the binary.
const ICON_PNG: &[u8] = include_bytes!("../assets/icon.png");

fn main() -> anyhow::Result<()> {
    // `.env` is optional: the API key can also be typed into the MKV -> MP4 tab.
    let _ = dotenvy::dotenv();

    let icon =
        eframe::icon_data::from_png_bytes(ICON_PNG).context("embedded icon is not a valid PNG")?;
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title(APP_NAME)
            .with_inner_size([1200.0, 900.0])
            .with_min_inner_size([800.0, 600.0])
            .with_icon(icon),
        ..Default::default()
    };

    // `Box::new(|cc| ...)` is a heap-allocated closure that eframe calls once
    // the window exists, to construct our app state.
    eframe::run_native(
        APP_NAME,
        options,
        Box::new(|cc| Ok(Box::new(gui::App::new(cc)))),
    )
    // eframe's error type is not `Send + Sync`, so convert it to text for anyhow.
    .map_err(|error| anyhow!(error.to_string()))
    .context("failed to start the GUI")
}
