//! "MKV Muxer" tab with Batch and Single File sub-views.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::thread;

use eframe::egui::{self, Checkbox, Grid, RichText, TextEdit, Ui};
use media_download_helper::constants::videos_folder;
use media_download_helper::operations::mkv::{
    COMMON_LANGUAGES, DEFAULT_MUX_THREADS, LanguageSelection, MAX_MUX_THREADS, MUXED_SUFFIX,
    MuxConfig, MuxOperation, OutputMode, build_batch_mux_operations, describe_tracks, identify,
    tagged_output_name,
};
use media_download_helper::operations::{
    CancelToken, FileOperation, OperationStatus, OutcomeSummary, display_name,
};

use serde::{Deserialize, Serialize};

use super::dialogs::{Dialog, Dialogs, SpaceCheckedJob};
use super::job::{Job, has_room, run_batch};
use super::threads::ThreadSetting;
use super::widgets::{CLEAR, FileDrop, GO, colored_button, line_list, path_label, pick_folder};

/// Which sub-view is showing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
enum MkvView {
    #[default]
    Batch,
    SingleFile,
}

/// State of the MKV Muxer tab.
/// Saved between sessions (see `App::save`); fields marked `#[serde(skip)]` are
/// runtime-only and come back from `Default` on load.
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub struct MkvTab {
    view: MkvView,
    batch: BatchMux,
    single: SingleMux,
}

impl MkvTab {
    /// Process background events for both sub-views.
    pub fn poll(&mut self, dialogs: &mut Dialogs) {
        self.batch.job.poll(dialogs);
        self.single.poll(dialogs);
    }

    /// Start a job again after the user chose to ignore a free-space warning.
    pub fn start_ignoring_space(&mut self, ctx: &egui::Context, job: SpaceCheckedJob) {
        match job {
            SpaceCheckedJob::MkvBatch => self.batch.start(ctx, true),
            SpaceCheckedJob::MkvSingle => self.single.start(ctx, true),
            SpaceCheckedJob::Zip | SpaceCheckedJob::Mp4 => {}
        }
    }

    /// Draw the tab.
    pub fn ui(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            ui.selectable_value(&mut self.view, MkvView::Batch, "Batch");
            ui.selectable_value(&mut self.view, MkvView::SingleFile, "Single File");
        });
        ui.separator();
        match self.view {
            MkvView::Batch => self.batch.ui(ui),
            MkvView::SingleFile => self.single.ui(ui),
        }
    }
}

/// Columns in the language checkbox grid.
const LANGUAGE_COLUMNS: usize = 3;

/// Checkbox grid of [`COMMON_LANGUAGES`] plus a box for extra codes.
fn language_picker_ui(ui: &mut Ui, id_salt: &str, selection: &mut LanguageSelection) {
    Grid::new(id_salt)
        .num_columns(LANGUAGE_COLUMNS)
        .show(ui, |ui| {
            for (index, language) in COMMON_LANGUAGES.into_iter().enumerate() {
                let mut checked = selection.contains(language);
                if ui.checkbox(&mut checked, language.name).changed() {
                    selection.set(language, checked);
                }
                if (index + 1) % LANGUAGE_COLUMNS == 0 {
                    ui.end_row();
                }
            }
        });
    ui.horizontal(|ui| {
        ui.label("Other codes:");
        ui.add(
            TextEdit::singleline(&mut selection.custom)
                .desired_width(120.0)
                .hint_text("e.g. pol, swe"),
        )
        .on_hover_text("Comma-separated ISO 639 language codes");
    });
}

/// Language and filter options shared by both sub-views, plus optional extra columns.
fn mux_options_ui(ui: &mut Ui, config: &mut MuxConfig, extra: impl FnOnce(&mut Ui)) {
    ui.horizontal_top(|ui| {
        ui.group(|ui| {
            ui.vertical(|ui| {
                ui.strong("Audio Languages");
                language_picker_ui(ui, "audio_languages", &mut config.audio_languages);
                let order = config.audio_languages.ordered_names();
                if order.len() > 1 {
                    ui.weak(format!(
                        "Order (first is the default track): {}",
                        order.join(", ")
                    ))
                    .on_hover_text(
                        "Languages keep the order you checked them in. Uncheck and re-check \
                             one to move it to the end.",
                    );
                }
                ui.checkbox(
                    &mut config.require_audio_language,
                    "Skip files with no audio in these languages",
                );
            });
        });
        ui.group(|ui| {
            ui.vertical(|ui| {
                ui.checkbox(
                    &mut config.include_subtitles,
                    RichText::new("Subtitles").strong(),
                );
                ui.add_enabled_ui(config.include_subtitles, |ui| {
                    language_picker_ui(ui, "subtitle_languages", &mut config.subtitle_languages);
                });
                ui.checkbox(
                    &mut config.keep_forced_subtitles,
                    "Keep forced subtitles in any language",
                );
                ui.add_enabled(
                    config.keep_forced_subtitles,
                    Checkbox::new(
                        &mut config.default_forced_subtitles,
                        "Show forced subtitles by default",
                    ),
                );
            });
        });
        extra(ui);
    });
}

/// Default single-file output name: `<input stem>_muxed`, so the output never
/// collides with the input when both are in the same folder.
fn default_output_base(input: &Path) -> String {
    let stem = input.file_stem().unwrap_or_default().to_string_lossy();
    format!("{stem}{MUXED_SUFFIX}")
}

/// A labelled folder row with a Browse button.
///
/// # Returns
///
/// `true` if the user picked a new folder this frame.
fn folder_row(ui: &mut Ui, label: &str, path: &mut Option<PathBuf>, start: Option<&Path>) -> bool {
    ui.horizontal(|ui| {
        ui.add_sized([110.0, 18.0], egui::Label::new(label));
        let picked = ui.button("Browse").clicked()
            && pick_folder(start)
                .map(|folder| *path = Some(folder))
                .is_some();
        ui.label(path_label(path.as_deref(), "Not selected"));
        picked
    })
    .inner
}

/// Batch sub-view state.
#[derive(Serialize, Deserialize)]
#[serde(default)]
struct BatchMux {
    input_dir: Option<PathBuf>,
    output_dir: Option<PathBuf>,
    output_mode: OutputMode,
    config: MuxConfig,
    threads: ThreadSetting,
    #[serde(skip)]
    job: Job,
}

impl Default for BatchMux {
    fn default() -> Self {
        Self {
            input_dir: None,
            output_dir: Some(videos_folder()),
            output_mode: OutputMode::default(),
            config: MuxConfig {
                include_subtitles: true,
                ..MuxConfig::default()
            },
            threads: ThreadSetting::new(DEFAULT_MUX_THREADS),
            job: Job::default(),
        }
    }
}

impl BatchMux {
    fn ui(&mut self, ui: &mut Ui) {
        let drop = FileDrop::read(ui);
        let mut folders_changed = false;
        if let Some(folder) = drop.first_folder() {
            self.input_dir = Some(folder);
            folders_changed = true;
        }
        drop.hint_ui(ui, "Drop a folder to use it as the input folder");
        folders_changed |= folder_row(ui, "Input folder:", &mut self.input_dir, None);
        let output_start = self.output_dir.clone();
        folders_changed |= folder_row(
            ui,
            "Output folder:",
            &mut self.output_dir,
            output_start.as_deref(),
        );
        if folders_changed {
            let folders = [self.input_dir.as_deref(), self.output_dir.as_deref()];
            self.threads
                .adapt_to(folders.into_iter().flatten(), DEFAULT_MUX_THREADS);
        }

        ui.group(|ui| {
            ui.strong("Output Mode");
            ui.radio_value(
                &mut self.output_mode,
                OutputMode::OutputFolder,
                "Save to output folder (preserve folder structure)",
            );
            ui.radio_value(
                &mut self.output_mode,
                OutputMode::Inline,
                "Append \"_muxed\" and save alongside source file",
            );
        });

        let threads = &mut self.threads;
        mux_options_ui(ui, &mut self.config, |ui| {
            threads.ui(ui, "Max Threads", MAX_MUX_THREADS);
        });

        self.job.progress_ui(ui);
        if ui
            .add_enabled(
                !self.job.is_running(),
                colored_button("Start Batch Mux", GO),
            )
            .clicked()
        {
            self.start(ui.ctx(), false);
        }
        self.job.log_ui(ui, "mkv_batch_log");
    }

    fn start(&mut self, ctx: &egui::Context, ignore_space: bool) {
        let Some(input_dir) = self.input_dir.clone() else {
            self.job.log("[ERROR] No input folder selected");
            return;
        };
        if self.config.audio_languages.is_empty() {
            self.job.log("[ERROR] No audio languages selected");
            return;
        }
        let output_dir = match (self.output_mode, &self.output_dir) {
            (OutputMode::OutputFolder, None) => {
                self.job.log("[ERROR] No output folder selected");
                return;
            }
            (_, output_dir) => output_dir.clone().unwrap_or_default(),
        };
        let (mode, config, threads) = (self.output_mode, self.config.clone(), self.threads.get());
        self.job.start(ctx, move |reporter| {
            let operations = build_batch_mux_operations(&input_dir, &output_dir, mode, &config);
            if operations.is_empty() {
                reporter.log("[ERROR] No MKV files found");
                return;
            }
            if !has_room(
                reporter,
                &operations,
                ignore_space,
                SpaceCheckedJob::MkvBatch,
            ) {
                return;
            }
            reporter.log(format!(
                "Batch mux started - {} file(s), {threads} thread(s)",
                operations.len()
            ));
            if let Some(outcomes) = run_batch(reporter, &operations, threads) {
                let summary = OutcomeSummary::from_outcomes(&outcomes);
                reporter.log(format!("Batch mux complete - {summary}"));
            }
        });
    }
}

/// Single-file sub-view state.
#[derive(Serialize, Deserialize)]
#[serde(default)]
struct SingleMux {
    #[serde(skip)]
    input_file: Option<PathBuf>,
    output_dir: Option<PathBuf>,
    #[serde(skip)]
    output_name: String,
    #[serde(skip)]
    imdb_id: String,
    config: MuxConfig,
    #[serde(skip)]
    track_preview: Vec<String>,
    /// Receives the track listing from the background `mkvmerge -J` call.
    #[serde(skip)]
    track_receiver: Option<Receiver<Vec<String>>>,
    #[serde(skip)]
    job: Job,
}

impl Default for SingleMux {
    fn default() -> Self {
        Self {
            input_file: None,
            output_dir: Some(videos_folder()),
            output_name: String::new(),
            imdb_id: String::new(),
            config: MuxConfig::default(),
            track_preview: Vec::new(),
            track_receiver: None,
            job: Job::default(),
        }
    }
}

impl SingleMux {
    fn poll(&mut self, dialogs: &mut Dialogs) {
        if let Some(receiver) = &self.track_receiver
            && let Ok(lines) = receiver.try_recv()
        {
            self.track_preview = lines;
            self.track_receiver = None;
        }
        // A successful mux clears the form, like the Python version.
        if self.job.poll(dialogs) == Some(true) {
            self.clear();
        }
    }

    fn clear(&mut self) {
        *self = Self {
            job: std::mem::take(&mut self.job),
            ..Self::default()
        };
    }

    fn ui(&mut self, ui: &mut Ui) {
        let drop = FileDrop::read(ui);
        if let Some(file) = drop.first_file_with_extension("mkv") {
            self.select_input(ui.ctx(), file);
        }
        drop.hint_ui(ui, "Drop an .mkv file to use it as the input file");
        ui.horizontal(|ui| {
            ui.add_sized([110.0, 18.0], egui::Label::new("Input file:"));
            if ui.button("Browse").clicked()
                && let Some(file) = rfd::FileDialog::new()
                    .add_filter("MKV files", &["mkv"])
                    .pick_file()
            {
                self.select_input(ui.ctx(), file);
            }
            if ui.add(colored_button("Clear", CLEAR)).clicked() {
                self.clear();
            }
            ui.label(
                self.input_file
                    .as_deref()
                    .map_or("Not selected".into(), display_name),
            );
        });
        let output_start = self.output_dir.clone();
        folder_row(
            ui,
            "Output folder:",
            &mut self.output_dir,
            output_start.as_deref(),
        );

        ui.horizontal(|ui| {
            ui.label("Output filename:");
            ui.add(TextEdit::singleline(&mut self.output_name).desired_width(400.0));
            ui.label("IMDb ID (optional):");
            ui.add(
                TextEdit::singleline(&mut self.imdb_id)
                    .desired_width(140.0)
                    .hint_text("tt1234567"),
            );
        });

        mux_options_ui(ui, &mut self.config, |_| {});

        if ui
            .add_enabled(!self.job.is_running(), colored_button("Mux File", GO))
            .clicked()
        {
            self.start(ui.ctx(), false);
        }

        ui.strong("Track Preview");
        line_list(ui, "mkv_track_preview", &self.track_preview, false, 220.0);
        self.job.log_ui(ui, "mkv_single_log");
    }

    /// Remember the chosen file, pre-fill the form, and read its tracks in the background.
    fn select_input(&mut self, ctx: &egui::Context, file: PathBuf) {
        self.output_name = default_output_base(&file);
        self.output_dir = file.parent().map(Path::to_path_buf);
        self.track_preview = vec!["Reading tracks...".to_owned()];

        let (sender, receiver) = mpsc::channel();
        // Replacing the receiver discards any result still pending for a previous file.
        self.track_receiver = Some(receiver);
        let (path, ctx) = (file.clone(), ctx.clone());
        thread::spawn(move || {
            let lines = match identify(&path, &CancelToken::new()) {
                Ok(tracks) => describe_tracks(&tracks),
                Err(error) => vec![format!("Failed to read file: {error}")],
            };
            if sender.send(lines).is_ok() {
                ctx.request_repaint();
            }
        });
        self.input_file = Some(file);
    }

    fn start(&mut self, ctx: &egui::Context, ignore_space: bool) {
        let Some(input_file) = self.input_file.clone() else {
            self.job.log("[ERROR] No input file selected");
            return;
        };
        if self.config.audio_languages.is_empty() {
            self.job.log("[ERROR] No audio languages selected");
            return;
        }
        let Some(output_dir) = &self.output_dir else {
            self.job.log("[ERROR] No output folder selected");
            return;
        };
        let base = match self.output_name.trim() {
            "" => default_output_base(&input_file),
            name => name.to_owned(),
        };
        let destination = output_dir.join(tagged_output_name(&base, self.imdb_id.trim()));
        let operation = MuxOperation::new(input_file.clone(), destination, self.config.clone());

        self.job.start(ctx, move |reporter| {
            let single = std::slice::from_ref(&operation);
            if !has_room(reporter, single, ignore_space, SpaceCheckedJob::MkvSingle) {
                return;
            }
            let output_name = display_name(operation.destination());
            reporter.log(format!(
                "Mux started\n   Input : {}\n   Output: {output_name}",
                display_name(operation.source())
            ));
            let outcome = operation.execute(reporter.cancel_token());
            reporter.log(outcome.message());
            match outcome.status() {
                OperationStatus::Success => {
                    reporter.dialog(Dialog::info(
                        "Done",
                        format!("Mux complete:\n{output_name}"),
                    ));
                    reporter.succeeded();
                }
                OperationStatus::Error => {
                    reporter.dialog(Dialog::error("Mux Failed", outcome.message()));
                }
                OperationStatus::Skipped => {
                    reporter.dialog(Dialog::warning("Mux Skipped", outcome.message()));
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_output_name_never_matches_the_input() {
        assert_eq!(
            default_output_base(Path::new("dir/Movie.mkv")),
            "Movie_muxed"
        );
    }
}
