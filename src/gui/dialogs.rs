//! In-app modal dialogs (info / warning / error / yes-no confirmation).
//!
//! Dialogs are drawn by egui itself rather than the OS, so they work the same
//! on every platform and can be queued from background jobs.

use std::collections::VecDeque;

use eframe::egui::{Context, Id, Modal, RichText, ScrollArea};

/// An action awaiting the user's yes/no confirmation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfirmAction {
    /// Move the previewed files in the Folder Flattener tab.
    FlattenMove,
    /// Execute the planned TV season renames.
    TvRename,
    /// Start a job again although its free-space check failed.
    StartIgnoringSpace(SpaceCheckedJob),
}

/// Jobs that check for free disk space before they start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpaceCheckedJob {
    /// ZIP Extractor.
    Zip,
    /// MKV Muxer, batch mode.
    MkvBatch,
    /// MKV Muxer, single-file mode.
    MkvSingle,
    /// MKV -> MP4 converter.
    Mp4,
}

/// Visual style and buttons of a dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DialogKind {
    Info,
    Warning,
    Error,
    Confirm(ConfirmAction),
}

/// A single dialog message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dialog {
    kind: DialogKind,
    title: String,
    body: String,
}

impl Dialog {
    fn new(kind: DialogKind, title: impl Into<String>, body: impl Into<String>) -> Self {
        Self {
            kind,
            title: title.into(),
            body: body.into(),
        }
    }

    /// Informational message with an OK button.
    pub fn info(title: impl Into<String>, body: impl Into<String>) -> Self {
        Self::new(DialogKind::Info, title, body)
    }

    /// Warning message with an OK button.
    pub fn warning(title: impl Into<String>, body: impl Into<String>) -> Self {
        Self::new(DialogKind::Warning, title, body)
    }

    /// Error message with an OK button.
    pub fn error(title: impl Into<String>, body: impl Into<String>) -> Self {
        Self::new(DialogKind::Error, title, body)
    }

    /// Yes/No question; answering Yes returns `action` from [`Dialogs::show`].
    pub fn confirm(
        action: ConfirmAction,
        title: impl Into<String>,
        body: impl Into<String>,
    ) -> Self {
        Self::new(DialogKind::Confirm(action), title, body)
    }
}

/// Queue of pending dialogs, shown one at a time.
#[derive(Debug, Default)]
pub struct Dialogs {
    queue: VecDeque<Dialog>,
}

impl Dialogs {
    /// Queue a dialog behind any that are already showing.
    pub fn push(&mut self, dialog: Dialog) {
        self.queue.push_back(dialog);
    }

    /// Draw the front dialog, if any.
    ///
    /// # Arguments
    ///
    /// * `ctx` - The egui context
    ///
    /// # Returns
    ///
    /// The confirmed action on the frame the user presses "Yes".
    pub fn show(&mut self, ctx: &Context) -> Option<ConfirmAction> {
        let dialog = self.queue.front()?;
        // `Some(true)` = Yes, `Some(false)` = OK / No / dismissed.
        let mut answer = None;
        let response = Modal::new(Id::unique("app_dialog")).show(ctx, |ui| {
            ui.set_max_width(520.0);
            let visuals = ui.visuals();
            let title = RichText::new(&dialog.title).heading();
            ui.label(match dialog.kind {
                DialogKind::Warning => title.color(visuals.warn_fg_color),
                DialogKind::Error => title.color(visuals.error_fg_color),
                DialogKind::Info | DialogKind::Confirm(_) => title,
            });
            ui.add_space(6.0);
            ScrollArea::vertical()
                .max_height(320.0)
                .show(ui, |ui| ui.label(&dialog.body));
            ui.separator();
            ui.horizontal(|ui| match dialog.kind {
                DialogKind::Confirm(_) => {
                    if ui.button("Yes").clicked() {
                        answer = Some(true);
                    }
                    if ui.button("No").clicked() {
                        answer = Some(false);
                    }
                }
                DialogKind::Info | DialogKind::Warning | DialogKind::Error => {
                    if ui.button("OK").clicked() {
                        answer = Some(false);
                    }
                }
            });
        });
        // Escape or a click outside the dialog counts as "No".
        if response.should_close() && answer.is_none() {
            answer = Some(false);
        }
        let confirmed = answer?;
        match (confirmed, self.queue.pop_front()?.kind) {
            (true, DialogKind::Confirm(action)) => Some(action),
            _ => None,
        }
    }
}
