//! Small reusable widgets and helpers shared by the tabs.

use std::path::{Path, PathBuf};

use eframe::egui::{Button, Color32, Frame, Label, RichText, ScrollArea, TextStyle, Ui};

/// Fill colour of destructive action buttons (moves, renames).
pub const DANGER: Color32 = Color32::from_rgb(0xb9, 0x1c, 0x1c);
/// Fill colour of "start processing" buttons.
pub const GO: Color32 = Color32::from_rgb(0x16, 0x65, 0x34);
/// Fill colour of the undo button.
pub const UNDO: Color32 = Color32::from_rgb(0x6b, 0x21, 0xa8);
/// Fill colour of "clear" buttons.
pub const CLEAR: Color32 = Color32::from_rgb(0x7f, 0x1d, 0x1d);

/// Smallest height given to a list that shares its space with a footer.
pub const MIN_LIST_HEIGHT: f32 = 80.0;

/// A button with white text on a solid colour.
pub fn colored_button(text: &str, fill: Color32) -> Button<'_> {
    Button::new(RichText::new(text).color(Color32::WHITE)).fill(fill)
}

/// Height of one monospace text row, for virtualised lists.
pub fn row_height(ui: &Ui) -> f32 {
    ui.text_style_height(&TextStyle::Monospace)
}

/// A framed, scrollable list of monospace lines.
///
/// Only the visible rows are laid out each frame (`show_rows`), so lists with
/// many thousands of lines stay fast.
///
/// # Arguments
///
/// * `ui` - Parent UI
/// * `id_salt` - Unique ID so egui remembers this list's scroll position
/// * `lines` - Lines to show
/// * `stick_to_bottom` - Keep scrolled to the newest line (for logs)
/// * `max_height` - Height limit; `f32::INFINITY` fills the remaining space
pub fn line_list(
    ui: &mut Ui,
    id_salt: &str,
    lines: &[String],
    stick_to_bottom: bool,
    max_height: f32,
) {
    let row_height = row_height(ui);
    Frame::group(ui.style()).show(ui, |ui| {
        ScrollArea::both()
            .id_salt(id_salt)
            .auto_shrink(false)
            .stick_to_bottom(stick_to_bottom)
            .max_height(max_height)
            .show_rows(ui, row_height, lines.len(), |ui, range| {
                for line in lines.get(range).unwrap_or_default() {
                    ui.add(Label::new(RichText::new(line).monospace()).extend());
                }
            });
    });
}

/// A native file dialog that opens in `start`, if given.
fn dialog_at(start: Option<&Path>) -> rfd::FileDialog {
    let dialog = rfd::FileDialog::new();
    match start {
        Some(start) => dialog.set_directory(start),
        None => dialog,
    }
}

/// Open a native folder picker.
///
/// # Arguments
///
/// * `start` - Folder the dialog opens in, if any
///
/// # Returns
///
/// The chosen folder, or `None` if the user cancelled.
pub fn pick_folder(start: Option<&Path>) -> Option<PathBuf> {
    dialog_at(start).pick_folder()
}

/// Open a native folder picker that allows selecting several folders at once
/// (Ctrl+click or Shift+click).
///
/// # Arguments
///
/// * `start` - Folder the dialog opens in, if any
///
/// # Returns
///
/// The chosen folders; empty if the user cancelled.
pub fn pick_folders(start: Option<&Path>) -> Vec<PathBuf> {
    dialog_at(start).pick_folders().unwrap_or_default()
}

/// Text for an optional path label.
pub fn path_label(path: Option<&Path>, placeholder: &str) -> String {
    path.map_or_else(|| placeholder.to_owned(), |path| path.display().to_string())
}
