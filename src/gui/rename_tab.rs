//! "Rename" tab: Filename Cleaner, Power Rename, Prepend / Append and
//! Normalize TV Seasons, all with live preview and multi-level undo.

use std::fs;
use std::io;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};

use eframe::egui::{
    Align, ComboBox, DragValue, Label, Layout, RichText, ScrollArea, TextEdit, Ui, vec2,
};
use media_download_helper::constants::{POWER_RENAME_PRESETS, downloads_folder};
use media_download_helper::operations::rename::{
    AffixPosition, RenameOperation, filename_cleaner_preview, power_rename_preview,
    prepend_append_preview,
};
use media_download_helper::operations::tv_seasons::{
    TvPlanEntry, TvSeasonsConfig, build_tv_rename_plan, format_plan,
};
use media_download_helper::operations::{CancelToken, FileOperation, Outcome, OutcomeSummary};

use serde::{Deserialize, Serialize};

use super::dialogs::{ConfirmAction, Dialog, Dialogs};
use super::job::problem_report;
use super::widgets::{
    FileDrop, MIN_LIST_HEIGHT, UNDO, colored_button, line_list, path_label, pick_folder, row_height,
};

/// Space reserved below the preview for the action buttons.
const FOOTER_HEIGHT: f32 = 40.0;

/// Built-in Filename Cleaner patterns.
const CLEANER_PATTERNS: [&str; 5] = ["[1080p ", "[720p", "[imdbid", "(", "_muxed"];

/// Which rename mode is active.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
enum RenameMode {
    #[default]
    Cleaner,
    Power,
    PrependAppend,
    TvSeasons,
}

impl RenameMode {
    const ALL: [Self; 4] = [
        Self::Cleaner,
        Self::Power,
        Self::PrependAppend,
        Self::TvSeasons,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Cleaner => "Filename Cleaner",
            Self::Power => "Power Rename",
            Self::PrependAppend => "Prepend / Append",
            Self::TvSeasons => "Normalize TV Seasons",
        }
    }
}

/// Filename Cleaner pattern selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum CleanerChoice {
    /// Index into [`CLEANER_PATTERNS`] (an index, not the text, so it can be saved).
    Preset(usize),
    Custom,
}

impl Default for CleanerChoice {
    fn default() -> Self {
        Self::Preset(0)
    }
}

impl CleanerChoice {
    /// The preset pattern text; `None` for custom or an out-of-range saved index.
    fn preset(self) -> Option<&'static str> {
        match self {
            Self::Preset(index) => CLEANER_PATTERNS.get(index).copied(),
            Self::Custom => None,
        }
    }

    fn label(self) -> &'static str {
        self.preset().unwrap_or("Custom...")
    }
}

/// A file in the selected folder.
struct FolderFile {
    path: PathBuf,
    name: String,
}

/// State of the Rename tab.
/// Saved between sessions (see `App::save`); fields marked `#[serde(skip)]` are
/// runtime-only and come back from `Default` on load.
#[derive(Serialize, Deserialize)]
#[serde(default)]
pub struct RenameTab {
    mode: RenameMode,
    folder: Option<PathBuf>,
    #[serde(skip)]
    files: Vec<FolderFile>,
    /// `previews[i]` is the new name for `files[i]`, or `None` for "no change".
    #[serde(skip)]
    previews: Vec<Option<String>>,
    cleaner_choice: CleanerChoice,
    cleaner_custom: String,
    power_preset: usize,
    power_search: String,
    power_replace: String,
    /// `0` means "replace all".
    power_max: usize,
    affix_text: String,
    affix_position: AffixPosition,
    tv_root: Option<PathBuf>,
    tv_config: TvSeasonsConfig,
    #[serde(skip)]
    tv_plan: Vec<TvPlanEntry>,
    #[serde(skip)]
    tv_preview: Vec<String>,
    /// Each entry is one batch of successful renames, newest last.
    #[serde(skip)]
    undo_stack: Vec<Vec<RenameOperation>>,
}

impl Default for RenameTab {
    fn default() -> Self {
        Self {
            mode: RenameMode::default(),
            folder: None,
            files: Vec::new(),
            previews: Vec::new(),
            cleaner_choice: CleanerChoice::default(),
            cleaner_custom: String::new(),
            power_preset: 0,
            power_search: String::new(),
            power_replace: String::new(),
            power_max: 1,
            affix_text: String::new(),
            affix_position: AffixPosition::default(),
            tv_root: None,
            tv_config: TvSeasonsConfig::default(),
            tv_plan: Vec::new(),
            tv_preview: Vec::new(),
            undo_stack: Vec::new(),
        }
    }
}

/// List the regular files in `folder`, sorted by name.
///
/// Files whose names are not valid UTF-8 are left out because they cannot be
/// edited as text without risking corruption.
fn read_folder_files(folder: &Path) -> io::Result<Vec<FolderFile>> {
    let mut files = Vec::new();
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            continue;
        }
        if let Ok(name) = entry.file_name().into_string() {
            files.push(FolderFile {
                path: entry.path(),
                name,
            });
        }
    }
    files.sort_unstable_by(|a, b| a.name.cmp(&b.name));
    Ok(files)
}

impl RenameTab {
    /// Draw the tab.
    pub fn ui(&mut self, ui: &mut Ui, dialogs: &mut Dialogs) {
        let mut changed = false;

        let drop = FileDrop::read(ui);
        let tv_mode = self.mode == RenameMode::TvSeasons;
        if let Some(folder) = drop.first_folder() {
            if tv_mode {
                self.tv_root = Some(folder);
            } else {
                self.folder = Some(folder);
                self.reload_folder(dialogs);
            }
            changed = true;
        }
        drop.hint_ui(
            ui,
            if tv_mode {
                "Drop a show folder"
            } else {
                "Drop a folder to preview renaming its files"
            },
        );

        if self.mode != RenameMode::TvSeasons {
            ui.horizontal(|ui| {
                ui.strong("Folder");
                if ui.button("Browse").clicked() {
                    let start = self
                        .folder
                        .as_deref()
                        .and_then(Path::parent)
                        .map(Path::to_path_buf);
                    if let Some(folder) = pick_folder(Some(&start.unwrap_or_else(downloads_folder)))
                    {
                        self.folder = Some(folder);
                        self.reload_folder(dialogs);
                        changed = true;
                    }
                }
                ui.label(path_label(self.folder.as_deref(), "No folder selected"));
            });
        }

        ui.horizontal_top(|ui| {
            ui.group(|ui| {
                ui.vertical(|ui| {
                    ui.strong("Mode");
                    for mode in RenameMode::ALL {
                        changed |= ui.radio_value(&mut self.mode, mode, mode.label()).changed();
                    }
                });
            });
            ui.group(|ui| {
                ui.vertical(|ui| {
                    changed |= match self.mode {
                        RenameMode::Cleaner => self.cleaner_options_ui(ui),
                        RenameMode::Power => self.power_options_ui(ui),
                        RenameMode::PrependAppend => self.affix_options_ui(ui),
                        RenameMode::TvSeasons => self.tv_options_ui(ui),
                    };
                });
            });
        });

        if changed {
            self.refresh_preview();
        }

        let preview_height = (ui.available_height() - FOOTER_HEIGHT).max(MIN_LIST_HEIGHT);
        if self.mode == RenameMode::TvSeasons {
            ui.strong("Live Preview (All Seasons)");
            line_list(ui, "tv_preview", &self.tv_preview, false, preview_height);
        } else {
            self.two_column_preview(ui, preview_height);
        }

        ui.horizontal(|ui| {
            let run_label = if self.mode == RenameMode::TvSeasons {
                "Execute TV Rename"
            } else {
                "Run Rename"
            };
            if ui.button(run_label).clicked() {
                self.run(dialogs);
            }
            let undo_label = match self.undo_stack.len() {
                0 | 1 => "Undo Last Rename".to_owned(),
                depth => format!("Undo Last Rename ({depth})"),
            };
            let can_undo = !self.undo_stack.is_empty();
            if ui
                .add_enabled(can_undo, colored_button(&undo_label, UNDO))
                .clicked()
            {
                self.undo(dialogs);
            }
        });
    }

    fn cleaner_options_ui(&mut self, ui: &mut Ui) -> bool {
        ui.label("Strip everything after pattern");
        let mut changed = false;
        ComboBox::from_id_salt("cleaner_pattern")
            .selected_text(self.cleaner_choice.label())
            .show_ui(ui, |ui| {
                let presets = (0..CLEANER_PATTERNS.len()).map(CleanerChoice::Preset);
                for choice in presets.chain([CleanerChoice::Custom]) {
                    changed |= ui
                        .selectable_value(&mut self.cleaner_choice, choice, choice.label())
                        .changed();
                }
            });
        let custom = self.cleaner_choice == CleanerChoice::Custom;
        changed |= ui
            .add_enabled(
                custom,
                TextEdit::singleline(&mut self.cleaner_custom).hint_text("Enter custom pattern..."),
            )
            .changed();
        changed
    }

    fn power_options_ui(&mut self, ui: &mut Ui) -> bool {
        let mut changed = false;
        ui.horizontal(|ui| {
            ui.label("Preset");
            ComboBox::from_id_salt("power_preset")
                .selected_text(
                    POWER_RENAME_PRESETS
                        .get(self.power_preset)
                        .map_or("(Custom)", |preset| preset.label),
                )
                .show_ui(ui, |ui| {
                    for (index, preset) in POWER_RENAME_PRESETS.iter().enumerate() {
                        if ui
                            .selectable_value(&mut self.power_preset, index, preset.label)
                            .changed()
                        {
                            self.power_search = preset.search.to_owned();
                            self.power_replace = preset.replace.to_owned();
                            self.power_max = preset.max_occurrences;
                            changed = true;
                        }
                    }
                });
        });
        ui.label("Search for");
        changed |= ui.text_edit_singleline(&mut self.power_search).changed();
        ui.label("Replace with");
        changed |= ui.text_edit_singleline(&mut self.power_replace).changed();
        ui.horizontal(|ui| {
            ui.label("Maximum occurrences");
            changed |= ui
                .add(DragValue::new(&mut self.power_max).range(0..=999))
                .changed();
            ui.weak("(0 = all)");
        });
        changed
    }

    fn affix_options_ui(&mut self, ui: &mut Ui) -> bool {
        ui.label("Text to add");
        let mut changed = ui
            .add(TextEdit::singleline(&mut self.affix_text).hint_text("e.g.  MyShow - "))
            .changed();
        ui.horizontal(|ui| {
            for (position, label) in [
                (AffixPosition::Prepend, "Prepend"),
                (AffixPosition::Append, "Append"),
            ] {
                changed |= ui
                    .radio_value(&mut self.affix_position, position, label)
                    .changed();
            }
        });
        changed
    }

    fn tv_options_ui(&mut self, ui: &mut Ui) -> bool {
        let mut changed = false;
        ui.horizontal(|ui| {
            if ui.button("Select Show Folder").clicked()
                && let Some(folder) = pick_folder(None)
            {
                self.tv_root = Some(folder);
                changed = true;
            }
            ui.label(path_label(self.tv_root.as_deref(), "No folder selected"));
        });
        let config = &mut self.tv_config;
        changed |= ui
            .checkbox(
                &mut config.show_root_mode,
                "Selected folder is show root (Season XX subfolders)",
            )
            .changed();
        for (label, value) in [
            ("Input Episode Digits", &mut config.input_digits),
            ("Output Episode Digits", &mut config.output_digits),
        ] {
            ui.horizontal(|ui| {
                ui.add_sized([160.0, 18.0], Label::new(label));
                changed |= ui.add(DragValue::new(value).range(1..=6)).changed();
            });
        }
        ui.horizontal(|ui| {
            ui.add_sized([160.0, 18.0], Label::new("Separator"));
            changed |= ui
                .add(TextEdit::singleline(&mut config.separator).desired_width(80.0))
                .changed();
        });
        changed
    }

    /// Side-by-side "Original | Preview" list; one shared scroll area keeps both in sync.
    fn two_column_preview(&self, ui: &mut Ui, height: f32) {
        let row_height = row_height(ui);
        let column_width = (ui.available_width() / 2.0).max(120.0);
        let cell = |ui: &mut Ui, text: RichText| {
            ui.allocate_ui_with_layout(
                vec2(column_width, row_height),
                Layout::left_to_right(Align::Center),
                |ui| {
                    // Claim the full column width so the second column lines up.
                    ui.set_min_width(column_width);
                    ui.add(Label::new(text).truncate());
                },
            );
        };
        ui.horizontal(|ui| {
            cell(ui, RichText::new("Original").strong());
            cell(ui, RichText::new("Preview").strong());
        });
        ui.group(|ui| {
            ScrollArea::vertical()
                .id_salt("rename_preview")
                .auto_shrink(false)
                .max_height(height - row_height)
                .show_rows(ui, row_height, self.files.len(), |ui, range| {
                    let files = self.files.get(range.clone()).unwrap_or_default();
                    let previews = self.previews.get(range).unwrap_or_default();
                    for (file, preview) in files.iter().zip(previews) {
                        ui.horizontal(|ui| {
                            cell(ui, RichText::new(&file.name).monospace());
                            let preview = preview.as_deref().unwrap_or("(no change)");
                            cell(ui, RichText::new(preview).monospace());
                        });
                    }
                });
        });
    }

    /// The active Filename Cleaner pattern (trimmed, like the Python version).
    fn cleaner_pattern(&self) -> &str {
        match self.cleaner_choice {
            CleanerChoice::Preset(_) => self.cleaner_choice.preset().unwrap_or_default().trim(),
            CleanerChoice::Custom => self.cleaner_custom.trim(),
        }
    }

    /// New name for `name` under the current mode, or `None` for no change.
    fn preview_for(&self, name: &str) -> Option<String> {
        match self.mode {
            RenameMode::Cleaner => filename_cleaner_preview(name, self.cleaner_pattern()),
            RenameMode::Power => power_rename_preview(
                name,
                &self.power_search,
                &self.power_replace,
                NonZeroUsize::new(self.power_max),
            ),
            RenameMode::PrependAppend => {
                prepend_append_preview(name, &self.affix_text, self.affix_position)
            }
            RenameMode::TvSeasons => None,
        }
    }

    /// Recompute the preview for the current mode and settings.
    /// Rebuild what is not saved (file list, previews, TV plan) after the
    /// settings were loaded at startup.
    pub fn restore(&mut self, dialogs: &mut Dialogs) {
        self.reload_folder(dialogs);
        self.refresh_preview();
    }

    fn refresh_preview(&mut self) {
        if self.mode == RenameMode::TvSeasons {
            self.rebuild_tv_plan();
        } else {
            self.previews = self
                .files
                .iter()
                .map(|file| self.preview_for(&file.name))
                .collect();
        }
    }

    /// Re-read the selected folder (after a rename or undo).
    fn reload_folder(&mut self, dialogs: &mut Dialogs) {
        let Some(folder) = &self.folder else {
            return;
        };
        match read_folder_files(folder) {
            Ok(files) => self.files = files,
            Err(error) => {
                self.files.clear();
                dialogs.push(Dialog::error(
                    "Error",
                    format!("Could not read {}: {error}", folder.display()),
                ));
            }
        }
    }

    fn rebuild_tv_plan(&mut self) {
        let Some(root) = &self.tv_root else {
            self.tv_plan.clear();
            self.tv_preview.clear();
            return;
        };
        match build_tv_rename_plan(root, &self.tv_config) {
            Ok(plan) => {
                self.tv_preview = format_plan(&plan);
                self.tv_plan = plan;
            }
            Err(error) => {
                self.tv_plan.clear();
                self.tv_preview = vec![error.to_string()];
            }
        }
    }

    /// Handle the Run / Execute button.
    fn run(&mut self, dialogs: &mut Dialogs) {
        if self.mode == RenameMode::TvSeasons {
            let count = self
                .tv_plan
                .iter()
                .filter(|entry| matches!(entry, TvPlanEntry::Rename(_)))
                .count();
            dialogs.push(if count == 0 {
                Dialog::info("Nothing to Rename", "No valid files found.")
            } else {
                Dialog::confirm(
                    ConfirmAction::TvRename,
                    "Confirm Rename",
                    format!("Rename {count} files across all seasons?"),
                )
            });
            return;
        }
        if self.folder.is_none() {
            dialogs.push(Dialog::warning("No Folder", "Select a folder first."));
            return;
        }
        let operations = self
            .files
            .iter()
            .zip(&self.previews)
            .filter_map(|(file, preview)| {
                let new_name = preview.as_ref()?;
                Some(RenameOperation::new(
                    file.path.clone(),
                    file.path.with_file_name(new_name),
                ))
            })
            .collect();
        self.execute_batch(operations, dialogs);
        self.reload_folder(dialogs);
        self.refresh_preview();
    }

    /// Execute the confirmed TV rename plan.
    pub fn execute_tv(&mut self, dialogs: &mut Dialogs) {
        let operations = std::mem::take(&mut self.tv_plan)
            .into_iter()
            .filter_map(|entry| match entry {
                TvPlanEntry::Rename(operation) => Some(operation),
                TvPlanEntry::Season(_) | TvPlanEntry::Skip(_) => None,
            })
            .collect();
        self.execute_batch(operations, dialogs);
        self.rebuild_tv_plan();
    }

    /// Rename sequentially (so two files never race for the same new name),
    /// then remember the successes for undo.
    fn execute_batch(&mut self, operations: Vec<RenameOperation>, dialogs: &mut Dialogs) {
        // Renames are instant metadata changes, so they are never cancelled.
        let cancel = CancelToken::new();
        let outcomes: Vec<Outcome> = operations
            .iter()
            .map(|operation| operation.execute(&cancel))
            .collect();
        let successful: Vec<RenameOperation> = operations
            .into_iter()
            .zip(&outcomes)
            .filter_map(|(operation, outcome)| outcome.is_success().then_some(operation))
            .collect();
        if !successful.is_empty() {
            self.undo_stack.push(successful);
        }
        let summary = OutcomeSummary::from_outcomes(&outcomes);
        dialogs.push(Dialog::info(
            "Done",
            format!("Rename completed: {summary}{}", problem_report(&outcomes)),
        ));
    }

    /// Reverse the most recent batch of renames.
    fn undo(&mut self, dialogs: &mut Dialogs) {
        let Some(batch) = self.undo_stack.pop() else {
            return;
        };
        let cancel = CancelToken::new();
        let failures: Vec<String> = batch
            .iter()
            .filter_map(|operation| {
                if !operation.destination().exists() {
                    return Some(format!("Missing: {}", operation.destination().display()));
                }
                let outcome = operation.reversed().execute(&cancel);
                (!outcome.is_success()).then(|| outcome.message().to_owned())
            })
            .collect();

        self.reload_folder(dialogs);
        self.refresh_preview();

        let restored = batch.len() - failures.len();
        dialogs.push(if failures.is_empty() {
            Dialog::info("Undo Complete", format!("Restored {restored} file(s)."))
        } else {
            Dialog::warning(
                "Undo Partial",
                format!(
                    "{restored} / {} files restored.\n\n{}",
                    batch.len(),
                    failures.join("\n")
                ),
            )
        });
    }
}
