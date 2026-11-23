//! "Folder Flattener" tab.

use std::path::PathBuf;

use eframe::egui::{self, Button, ComboBox, TextEdit, Ui};
use media_download_helper::operations::flatten::{
    DEFAULT_FLATTEN_THREADS, FileCategory, FlattenMoveOperation, MAX_FLATTEN_THREADS,
    build_flatten_operations, delete_empty_folders, parse_custom_extensions,
};
use media_download_helper::operations::{OutcomeSummary, display_name};

use serde::{Deserialize, Serialize};

use super::dialogs::{ConfirmAction, Dialog, Dialogs};
use super::job::{Job, problem_report, run_batch};
use super::threads::ThreadSetting;
use super::widgets::{
    DANGER, FileDrop, MIN_LIST_HEIGHT, colored_button, line_list, path_label, pick_folder,
};

/// Space reserved below the preview for the progress bar and execute button.
const FOOTER_HEIGHT: f32 = 70.0;

/// State of the Folder Flattener tab.
/// Saved between sessions (see `App::save`); fields marked `#[serde(skip)]` are
/// runtime-only and come back from `Default` on load.
#[derive(Serialize, Deserialize)]
#[serde(default)]
pub struct FlattenTab {
    root: Option<PathBuf>,
    delete_empty: bool,
    category: FileCategory,
    custom_extensions: String,
    threads: ThreadSetting,
    #[serde(skip)]
    operations: Vec<FlattenMoveOperation>,
    #[serde(skip)]
    preview: Vec<String>,
    #[serde(skip)]
    job: Job,
}

impl Default for FlattenTab {
    fn default() -> Self {
        Self {
            root: None,
            delete_empty: false,
            category: FileCategory::default(),
            custom_extensions: String::new(),
            threads: ThreadSetting::new(DEFAULT_FLATTEN_THREADS),
            operations: Vec::new(),
            preview: Vec::new(),
            job: Job::default(),
        }
    }
}

impl FlattenTab {
    /// Process background-job events; refreshes the preview after a move finishes.
    pub fn poll(&mut self, dialogs: &mut Dialogs) {
        if self.job.poll(dialogs).is_some() {
            self.generate_preview(dialogs);
        }
    }

    /// Draw the tab.
    pub fn ui(&mut self, ui: &mut Ui, dialogs: &mut Dialogs) {
        let idle = !self.job.is_running();
        let drop = FileDrop::read(ui);
        if idle && let Some(folder) = drop.first_folder() {
            self.set_root(folder);
        }
        drop.hint_ui(ui, "Drop a folder to use it as the root folder");
        ui.horizontal(|ui| {
            if ui
                .add_enabled(idle, Button::new("Select Root Folder"))
                .clicked()
                && let Some(folder) = pick_folder(None)
            {
                self.set_root(folder);
            }
            ui.label(path_label(self.root.as_deref(), "No folder selected"));
        });

        ui.horizontal_top(|ui| {
            self.threads.ui(ui, "Max Threads", MAX_FLATTEN_THREADS);
            ui.checkbox(&mut self.delete_empty, "Delete Empty Folders");
        });

        ui.horizontal(|ui| {
            ui.label("File Category:");
            ComboBox::from_id_salt("flatten_category")
                .selected_text(self.category.label())
                .show_ui(ui, |ui| {
                    for category in FileCategory::VARIANTS {
                        ui.selectable_value(&mut self.category, category, category.label());
                    }
                });
            ui.add_space(20.0);
            ui.label("Custom Extensions (comma separated):");
            ui.add(TextEdit::singleline(&mut self.custom_extensions).desired_width(220.0));
            if ui.add_enabled(idle, Button::new("Preview")).clicked() {
                self.generate_preview(dialogs);
            }
        });

        line_list(
            ui,
            "flatten_preview",
            &self.preview,
            false,
            (ui.available_height() - FOOTER_HEIGHT).max(MIN_LIST_HEIGHT),
        );
        self.job.progress_ui(ui);
        ui.vertical_centered(|ui| {
            if ui
                .add_enabled(idle, colored_button("Execute Move", DANGER))
                .clicked()
            {
                self.request_move(dialogs);
            }
        });
    }

    /// Use `folder` as the root and discard the old preview.
    fn set_root(&mut self, folder: PathBuf) {
        self.threads
            .adapt_to([folder.as_path()], DEFAULT_FLATTEN_THREADS);
        self.root = Some(folder);
        self.operations.clear();
        self.preview.clear();
    }

    /// Scan the root folder and rebuild the planned moves.
    fn generate_preview(&mut self, dialogs: &mut Dialogs) {
        let Some(root) = &self.root else {
            dialogs.push(Dialog::error("Error", "Select a root folder first."));
            return;
        };
        let custom = parse_custom_extensions(&self.custom_extensions);
        // Custom extensions take precedence over the category dropdown.
        self.operations = if custom.is_empty() {
            build_flatten_operations(root, self.category.extensions())
        } else {
            build_flatten_operations(root, &custom)
        };
        self.preview = if self.operations.is_empty() {
            vec!["No matching files found.".to_owned()]
        } else {
            self.operations
                .iter()
                .map(|operation| {
                    let relative = operation
                        .source()
                        .strip_prefix(root)
                        .unwrap_or(operation.source());
                    format!(
                        "{}  ->  {}",
                        relative.display(),
                        display_name(operation.destination())
                    )
                })
                .collect()
        };
    }

    /// Ask for confirmation before moving anything.
    fn request_move(&self, dialogs: &mut Dialogs) {
        if self.operations.is_empty() {
            dialogs.push(Dialog::info(
                "Nothing to do",
                "No files to move. Generate a preview first.",
            ));
            return;
        }
        dialogs.push(Dialog::confirm(
            ConfirmAction::FlattenMove,
            "Confirm",
            format!(
                "Move {} files using {} threads?",
                self.operations.len(),
                self.threads.get()
            ),
        ));
    }

    /// Run the confirmed moves on a background thread.
    pub fn execute(&mut self, ctx: &egui::Context) {
        let Some(root) = self.root.clone() else {
            return;
        };
        let operations = std::mem::take(&mut self.operations);
        let (threads, delete_empty) = (self.threads.get(), self.delete_empty);
        self.job.start(ctx, move |reporter| {
            let Some(outcomes) = run_batch(reporter, &operations, threads) else {
                return;
            };
            if delete_empty {
                delete_empty_folders(&root);
            }
            let summary = OutcomeSummary::from_outcomes(&outcomes);
            reporter.dialog(Dialog::info(
                "Complete",
                format!(
                    "Moved {} / {} files.{}",
                    summary.succeeded,
                    operations.len(),
                    problem_report(&outcomes)
                ),
            ));
        });
    }
}
