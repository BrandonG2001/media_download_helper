//! "ZIP Extractor" tab.

use std::path::PathBuf;

use eframe::egui::{self, Button, Frame, ScrollArea, Stroke, Ui};
use media_download_helper::constants::downloads_folder;
use media_download_helper::operations::OutcomeSummary;
use media_download_helper::operations::storage::recommended_workers;
use media_download_helper::operations::zip::{ZIP_WORKERS, build_zip_operations};

use serde::{Deserialize, Serialize};

use super::dialogs::{Dialog, Dialogs, SpaceCheckedJob};
use super::job::{Job, Reporter, has_room, run_batch};
use super::widgets::{FileDrop, GO, colored_button, pick_folders};

/// State of the ZIP Extractor tab.
/// Saved between sessions (see `App::save`); fields marked `#[serde(skip)]` are
/// runtime-only and come back from `Default` on load.
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ZipTab {
    folders: Vec<PathBuf>,
    #[serde(skip)]
    job: Job,
}

impl ZipTab {
    /// Process background-job events (call every frame, even when hidden).
    pub fn poll(&mut self, dialogs: &mut Dialogs) {
        self.job.poll(dialogs);
    }

    /// Add folders to the list, ignoring ones already present.
    fn add_folders(&mut self, folders: impl IntoIterator<Item = PathBuf>) {
        for folder in folders {
            if !self.folders.contains(&folder) {
                self.folders.push(folder);
            }
        }
    }

    /// Add folders dragged onto the window; anything that is not a folder is ignored.
    ///
    /// # Returns
    ///
    /// `true` while files are being dragged over the window (to highlight the drop area).
    fn handle_drag_and_drop(&mut self, ui: &Ui) -> bool {
        let FileDrop { hovering, dropped } = FileDrop::read(ui);
        if !dropped.is_empty() {
            let (folders, others): (Vec<_>, Vec<_>) =
                dropped.into_iter().partition(|path| path.is_dir());
            self.add_folders(folders);
            if !others.is_empty() {
                self.job.log(&format!(
                    "Ignored {} dropped item(s) that are not folders",
                    others.len()
                ));
            }
        }
        hovering
    }

    /// Draw the tab.
    pub fn ui(&mut self, ui: &mut Ui) {
        let hovering = self.handle_drag_and_drop(ui);
        ui.horizontal(|ui| {
            if ui
                .button("Add Folders")
                .on_hover_text("Ctrl+click or Shift+click to select several folders")
                .clicked()
            {
                self.add_folders(pick_folders(Some(&downloads_folder())));
            }
            if ui
                .add_enabled(!self.job.is_running(), Button::new("Clear"))
                .clicked()
            {
                self.folders.clear();
            }
        });

        let mut drop_area = Frame::group(ui.style());
        if hovering {
            drop_area = drop_area.stroke(Stroke::new(2.0, ui.visuals().selection.bg_fill));
        }
        drop_area.show(ui, |ui| {
            ScrollArea::vertical()
                .id_salt("zip_folders")
                .max_height(120.0)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    if hovering {
                        ui.strong("Drop to add folders");
                    } else if self.folders.is_empty() {
                        ui.weak("No folders added - drag folders here or click Add Folders");
                    }
                    for folder in &self.folders {
                        ui.monospace(folder.display().to_string());
                    }
                });
        });

        let can_start = !self.job.is_running() && !self.folders.is_empty();
        if ui
            .add_enabled(can_start, colored_button("Extract ZIPs", GO))
            .clicked()
        {
            self.start(ui.ctx(), false);
        }
        self.job.progress_ui(ui);
        self.job.log_ui(ui, "zip_log");
    }
}

impl ZipTab {
    /// Start extracting; `ignore_space` skips the free-space check.
    pub fn start(&mut self, ctx: &egui::Context, ignore_space: bool) {
        let folders = self.folders.clone();
        self.job.start(ctx, move |reporter| {
            extract_all(&folders, reporter, ignore_space)
        });
    }
}

/// Job body: extract every archive in every folder on one shared thread pool.
fn extract_all(folders: &[PathBuf], reporter: &Reporter, ignore_space: bool) {
    let mut operations = Vec::new();
    for folder in folders {
        match build_zip_operations(folder) {
            Ok(found) if found.is_empty() => {
                reporter.log(format!("No ZIP files in {}", folder.display()));
            }
            Ok(found) => {
                reporter.log(format!("{} -> {} ZIPs", folder.display(), found.len()));
                operations.extend(found);
            }
            Err(error) => reporter.log(format!("Could not read {}: {error}", folder.display())),
        }
    }
    if !has_room(reporter, &operations, ignore_space, SpaceCheckedJob::Zip) {
        return;
    }
    let workers = recommended_workers(folders.iter().map(PathBuf::as_path), ZIP_WORKERS);
    if workers < ZIP_WORKERS {
        reporter.log(format!(
            "Hard drive detected: extracting {workers} archives at a time"
        ));
    }
    if let Some(outcomes) = run_batch(reporter, &operations, workers) {
        let summary = OutcomeSummary::from_outcomes(&outcomes);
        reporter.dialog(Dialog::info(
            "Done",
            format!("ZIP extraction complete\n{summary}"),
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn add_folders_skips_duplicates_and_keeps_order() {
        let mut tab = ZipTab::default();

        tab.add_folders([PathBuf::from("a"), PathBuf::from("b")]);
        tab.add_folders([PathBuf::from("b"), PathBuf::from("c")]);

        assert_eq!(
            tab.folders,
            [PathBuf::from("a"), PathBuf::from("b"), PathBuf::from("c")]
        );
    }
}
