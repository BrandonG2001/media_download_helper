//! The application window: tab bar, theme picker, zoom and dialog routing.
//!
//! Python composed tabs with mixin classes; here each tab is a plain struct
//! owned by [`App`], and `App` routes frames, dialogs and confirmations to them.

mod dialogs;
mod flatten_tab;
mod job;
mod mkv_tab;
mod mp4_tab;
mod rename_tab;
mod theme;
mod tool_check;
mod widgets;
mod zip_tab;

use eframe::egui::{self, CentralPanel, ComboBox, Panel};

use dialogs::{ConfirmAction, Dialogs};
use flatten_tab::FlattenTab;
use media_download_helper::operations::tools::ExternalTool;
use mkv_tab::MkvTab;
use mp4_tab::Mp4Tab;
use rename_tab::RenameTab;
use theme::ThemeChoice;
use tool_check::ToolCheck;
use zip_tab::ZipTab;

/// Smallest allowed UI zoom factor.
const MIN_ZOOM: f32 = 0.5;
/// Largest allowed UI zoom factor.
const MAX_ZOOM: f32 = 3.0;

/// Top-level tabs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Tab {
    #[default]
    Zip,
    Flatten,
    Rename,
    Mkv,
    Mp4,
}

impl Tab {
    const ALL: [Self; 5] = [Self::Zip, Self::Flatten, Self::Rename, Self::Mkv, Self::Mp4];

    fn label(self) -> &'static str {
        match self {
            Self::Zip => "ZIP Extractor",
            Self::Flatten => "Folder Flattener",
            Self::Rename => "Rename",
            Self::Mkv => "MKV Muxer",
            Self::Mp4 => "MKV -> MP4",
        }
    }
}

/// Whole-application state.
pub struct App {
    active_tab: Tab,
    theme: ThemeChoice,
    dialogs: Dialogs,
    tools: ToolCheck,
    zip: ZipTab,
    flatten: FlattenTab,
    rename: RenameTab,
    mkv: MkvTab,
    mp4: Mp4Tab,
}

impl App {
    /// Create the app, apply the default (dark) theme and start checking for
    /// the external tools in the background.
    ///
    /// # Arguments
    ///
    /// * `cc` - eframe creation context (gives access to the egui context)
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let theme = ThemeChoice::default();
        theme.apply(&cc.egui_ctx);
        Self {
            active_tab: Tab::default(),
            theme,
            dialogs: Dialogs::default(),
            tools: ToolCheck::start(&cc.egui_ctx),
            zip: ZipTab::default(),
            flatten: FlattenTab::default(),
            rename: RenameTab::default(),
            mkv: MkvTab::default(),
            mp4: Mp4Tab::default(),
        }
    }

    /// Drain every tab's background events, including tabs that are not visible.
    fn poll_jobs(&mut self) {
        self.zip.poll(&mut self.dialogs);
        self.flatten.poll(&mut self.dialogs);
        self.mkv.poll(&mut self.dialogs);
        self.mp4.poll(&mut self.dialogs);
    }

    fn tab_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            for tab in Tab::ALL {
                ui.selectable_value(&mut self.active_tab, tab, tab.label());
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let previous = self.theme;
                ComboBox::from_id_salt("theme")
                    .selected_text(self.theme.label())
                    .show_ui(ui, |ui| {
                        for theme in ThemeChoice::ALL {
                            ui.selectable_value(&mut self.theme, theme, theme.label());
                        }
                    });
                ui.label("Theme:");
                if self.theme != previous {
                    self.theme.apply(ui.ctx());
                }
                ui.weak("Ctrl + scroll to zoom");
            });
        });
    }
}

/// Zoom the whole UI with Ctrl + mouse wheel (or a pinch gesture).
fn apply_ctrl_scroll_zoom(ctx: &egui::Context) {
    let delta = ctx.input(|input| input.zoom_delta());
    if delta != 1.0 {
        ctx.set_zoom_factor((ctx.zoom_factor() * delta).clamp(MIN_ZOOM, MAX_ZOOM));
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        // `Context` is a cheap reference-counted handle, so cloning it is fine.
        let ctx = ui.ctx().clone();
        apply_ctrl_scroll_zoom(&ctx);
        self.poll_jobs();
        self.tools.poll();

        Panel::top("tab_bar").show(ui, |ui| self.tab_bar(ui));
        CentralPanel::default().show(ui, |ui| match self.active_tab {
            Tab::Zip => self.zip.ui(ui),
            Tab::Flatten => self.flatten.ui(ui, &mut self.dialogs),
            Tab::Rename => self.rename.ui(ui, &mut self.dialogs),
            Tab::Mkv => {
                self.tools.banner_ui(ui, ExternalTool::Mkvmerge);
                self.mkv.ui(ui);
            }
            Tab::Mp4 => {
                self.tools.banner_ui(ui, ExternalTool::Ffmpeg);
                self.mp4.ui(ui);
            }
        });

        match self.dialogs.show(&ctx) {
            Some(ConfirmAction::FlattenMove) => self.flatten.execute(&ctx),
            Some(ConfirmAction::TvRename) => self.rename.execute_tv(&mut self.dialogs),
            None => {}
        }
    }
}
