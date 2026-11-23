//! Startup check for the external tools, with a warning banner when one is missing.

use std::sync::mpsc::{self, Receiver};
use std::thread;

use eframe::egui::{self, Frame, RichText, Ui};
use media_download_helper::operations::tools::ExternalTool;

/// Which external tools could not be started.
///
/// The check spawns each tool once, so it runs on a background thread and the
/// result arrives through a channel a moment after launch. The `Default` value
/// has not checked anything yet; [`ToolCheck::start`] begins a check.
#[derive(Default)]
pub struct ToolCheck {
    receiver: Option<Receiver<Vec<ExternalTool>>>,
    missing: Vec<ExternalTool>,
}

impl ToolCheck {
    /// Start checking every tool in the background.
    ///
    /// # Arguments
    ///
    /// * `ctx` - egui context, woken when the result is ready
    pub fn start(ctx: &egui::Context) -> Self {
        let (sender, receiver) = mpsc::channel();
        let ctx = ctx.clone();
        thread::spawn(move || {
            let missing: Vec<_> = ExternalTool::ALL
                .into_iter()
                .filter(|tool| !tool.is_available())
                .collect();
            if sender.send(missing).is_ok() {
                ctx.request_repaint();
            }
        });
        Self {
            receiver: Some(receiver),
            missing: Vec::new(),
        }
    }

    /// Pick up the result once it arrives. Call every frame.
    pub fn poll(&mut self) {
        if let Some(receiver) = &self.receiver
            && let Ok(missing) = receiver.try_recv()
        {
            self.missing = missing;
            self.receiver = None;
        }
    }

    /// Draw a warning banner if `tool` is missing, with a button to check again
    /// (e.g. right after installing it).
    pub fn banner_ui(&mut self, ui: &mut Ui, tool: ExternalTool) {
        if !self.missing.contains(&tool) {
            return;
        }
        let mut recheck = false;
        Frame::group(ui.style())
            .stroke((1.5, ui.visuals().warn_fg_color))
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    let name = tool.default_program();
                    ui.label(
                        RichText::new(format!("{name} was not found."))
                            .strong()
                            .color(ui.visuals().warn_fg_color),
                    );
                    ui.label(format!(
                        "{}, make sure it is on PATH, or set {} in .env to its full path.",
                        tool.install_hint(),
                        tool.env_var()
                    ));
                    recheck = ui.button("Check again").clicked();
                });
            });
        if recheck {
            *self = Self::start(ui.ctx());
        }
    }
}
