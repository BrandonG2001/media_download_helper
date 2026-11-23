//! "MKV -> MP4" tab: convert, fetch OMDb metadata, embed cover art, organize.

use std::path::PathBuf;

use eframe::egui::{self, Slider, TextEdit, Ui};
use media_download_helper::constants::{OMDB_API_KEY_ENV, downloads_folder};
use media_download_helper::operations::OutcomeSummary;
use media_download_helper::operations::mp4::{
    DEFAULT_CONVERT_WORKERS, MAX_CONVERT_WORKERS, OmdbClient, build_convert_operations,
};
use secrecy::SecretString;

use super::dialogs::Dialogs;
use super::job::{Job, run_batch};
use super::widgets::{FileDrop, GO, colored_button, pick_folder};

/// State of the MKV -> MP4 tab.
pub struct Mp4Tab {
    folder: String,
    /// Plain `String` because the text box edits it in place; it is wrapped in
    /// a `SecretString` before it leaves the UI.
    api_key: String,
    show_key: bool,
    workers: usize,
    skip_without_imdb: bool,
    job: Job,
}

impl Default for Mp4Tab {
    fn default() -> Self {
        let mut job = Job::default();
        job.log("Ready.");
        Self {
            folder: String::new(),
            api_key: std::env::var(OMDB_API_KEY_ENV).unwrap_or_default(),
            show_key: false,
            workers: DEFAULT_CONVERT_WORKERS,
            skip_without_imdb: true,
            job,
        }
    }
}

impl Mp4Tab {
    /// Process background-job events.
    pub fn poll(&mut self, dialogs: &mut Dialogs) {
        self.job.poll(dialogs);
    }

    /// Draw the tab.
    pub fn ui(&mut self, ui: &mut Ui) {
        let drop = FileDrop::read(ui);
        if let Some(folder) = drop.first_folder() {
            self.folder = folder.display().to_string();
        }
        drop.hint_ui(ui, "Drop a folder to use it as the source folder");
        ui.horizontal(|ui| {
            ui.add_sized([110.0, 18.0], egui::Label::new("Source folder:"));
            ui.add(TextEdit::singleline(&mut self.folder).desired_width(600.0));
            if ui.button("Browse").clicked()
                && let Some(folder) = pick_folder(Some(&downloads_folder()))
            {
                self.folder = folder.display().to_string();
            }
        });
        ui.horizontal(|ui| {
            ui.add_sized([110.0, 18.0], egui::Label::new("OMDb API key:"));
            ui.add(
                TextEdit::singleline(&mut self.api_key)
                    .password(!self.show_key)
                    .desired_width(300.0)
                    .hint_text(format!("or set {OMDB_API_KEY_ENV} in .env")),
            );
            ui.checkbox(&mut self.show_key, "Show");
        });

        ui.horizontal_top(|ui| {
            ui.group(|ui| {
                ui.vertical(|ui| {
                    ui.strong("Max Workers");
                    ui.add(Slider::new(&mut self.workers, 1..=MAX_CONVERT_WORKERS));
                });
            });
            ui.group(|ui| {
                ui.vertical(|ui| {
                    ui.strong("Options");
                    ui.checkbox(
                        &mut self.skip_without_imdb,
                        "Skip files without an IMDb ID in filename",
                    );
                });
            });
        });

        if ui
            .add_enabled(
                !self.job.is_running(),
                colored_button("Convert + Embed + Tag", GO),
            )
            .clicked()
        {
            self.start(ui.ctx());
        }
        self.job.progress_ui(ui);
        self.job.log_ui(ui, "mp4_log");
    }

    fn start(&mut self, ctx: &egui::Context) {
        let folder = self.folder.trim();
        if folder.is_empty() {
            self.job.log("[ERROR] No source folder selected.");
            return;
        }
        let api_key = self.api_key.trim();
        if api_key.is_empty() {
            self.job.log("[ERROR] OMDb API key is required.");
            return;
        }
        let folder = PathBuf::from(folder);
        let api_key = SecretString::from(api_key);
        let (workers, skip_without_imdb) = (self.workers, self.skip_without_imdb);

        self.job.start(ctx, move |reporter| {
            let client = OmdbClient::new(api_key);
            let operations = match build_convert_operations(&folder, &client, skip_without_imdb) {
                Ok(operations) => operations,
                Err(error) => {
                    reporter.log(format!(
                        "[ERROR] Could not read {}: {error}",
                        folder.display()
                    ));
                    return;
                }
            };
            if operations.is_empty() {
                reporter.log("[ERROR] No MKV files found in folder.");
                return;
            }
            reporter.log(format!(
                "Starting - {} file(s), {workers} worker(s)",
                operations.len()
            ));
            if let Some(outcomes) = run_batch(reporter, &operations, workers) {
                let summary = OutcomeSummary::from_outcomes(&outcomes);
                reporter.log(format!("Batch complete - {summary}"));
            }
        });
    }
}
