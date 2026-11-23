//! Background jobs that stream log lines and progress back to the UI.
//!
//! Python used `threading.Thread` + `self.after(0, ...)` to hop back onto the
//! Tk thread. Here a worker thread sends [`JobEvent`]s through a channel, and
//! the UI drains the channel once per frame in [`Job::poll`].

use std::fs;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::thread::{self, JoinHandle};

use eframe::egui::{self, Button, ProgressBar, Ui};
use media_download_helper::operations::storage::{format_bytes, space_shortfalls};
use media_download_helper::operations::{CancelToken, FileOperation, Outcome, run_operations};

use super::dialogs::{ConfirmAction, Dialog, Dialogs, SpaceCheckedJob};
use super::widgets::line_list;

/// A message from a worker thread to the UI.
enum JobEvent {
    /// Append a log line.
    Log(String),
    /// Set the number of items the progress bar counts up to.
    Total(usize),
    /// One item finished; advance the progress bar and log its message.
    Completed(String),
    /// Show a dialog.
    Dialog(Dialog),
    /// Mark the job as having succeeded overall.
    Succeeded,
}

/// Worker-side handle for reporting progress.
///
/// It is `Sync` (`Sender` and `egui::Context` both are), so one `&Reporter`
/// can be shared by every thread of a rayon pool.
pub struct Reporter {
    sender: Sender<JobEvent>,
    ctx: egui::Context,
    cancel: CancelToken,
}

impl Reporter {
    fn send(&self, event: JobEvent) {
        // Sending only fails after the window closed; the message has nowhere to go then.
        if self.sender.send(event).is_ok() {
            // Wake the UI so the update appears immediately.
            self.ctx.request_repaint();
        }
    }

    /// Append a log line.
    pub fn log(&self, message: impl Into<String>) {
        self.send(JobEvent::Log(message.into()));
    }

    /// Set the progress-bar total.
    pub fn set_total(&self, total: usize) {
        self.send(JobEvent::Total(total));
    }

    /// Record one finished item.
    pub fn completed(&self, message: &str) {
        self.send(JobEvent::Completed(message.to_owned()));
    }

    /// Queue a dialog.
    pub fn dialog(&self, dialog: Dialog) {
        self.send(JobEvent::Dialog(dialog));
    }

    /// Mark the job as successful (see [`Job::poll`]).
    pub fn succeeded(&self) {
        self.send(JobEvent::Succeeded);
    }

    /// The job's cancel flag, set when the user presses Cancel.
    pub fn cancel_token(&self) -> &CancelToken {
        &self.cancel
    }
}

/// A job's worker thread and its event channel.
struct Running {
    receiver: Receiver<JobEvent>,
    handle: JoinHandle<()>,
    cancel: CancelToken,
    succeeded: bool,
}

/// UI-side state of a tab's background job: log, progress and the running worker.
#[derive(Default)]
pub struct Job {
    running: Option<Running>,
    log: Vec<String>,
    done: usize,
    total: usize,
}

/// Append `message` to `log`, one entry per line.
fn push_lines(log: &mut Vec<String>, message: &str) {
    log.extend(message.lines().map(str::to_owned));
}

impl Job {
    /// Whether a worker is currently running.
    pub fn is_running(&self) -> bool {
        self.running.is_some()
    }

    /// Append a log line from the UI thread.
    pub fn log(&mut self, message: &str) {
        push_lines(&mut self.log, message);
    }

    /// Start `work` on a new thread, resetting the progress bar.
    ///
    /// # Arguments
    ///
    /// * `ctx` - egui context, used to wake the UI on each update
    /// * `work` - The job body. `Send + 'static` means it may move to another
    ///   thread and must own (not borrow) everything it uses.
    pub fn start<F>(&mut self, ctx: &egui::Context, work: F)
    where
        F: FnOnce(&Reporter) + Send + 'static,
    {
        let (sender, receiver) = mpsc::channel();
        let cancel = CancelToken::new();
        let reporter = Reporter {
            sender,
            ctx: ctx.clone(),
            cancel: cancel.clone(),
        };
        self.done = 0;
        self.total = 0;
        let handle = thread::spawn(move || {
            work(&reporter);
            // Flash the taskbar entry if the user switched to another window
            // while the job ran (`focused` is `None` when unknown).
            let focused = reporter
                .ctx
                .input(|input| input.viewport().focused.unwrap_or(true));
            if !focused {
                reporter
                    .ctx
                    .send_viewport_cmd(egui::ViewportCommand::RequestUserAttention(
                        egui::UserAttentionType::Informational,
                    ));
            }
        });
        self.running = Some(Running {
            receiver,
            handle,
            cancel,
            succeeded: false,
        });
    }

    /// Ask the running job to stop (no effect when idle).
    pub fn cancel(&self) {
        if let Some(running) = &self.running {
            running.cancel.cancel();
        }
    }

    /// Apply all pending events. Call once per frame.
    ///
    /// # Arguments
    ///
    /// * `dialogs` - Receives dialogs queued by the worker
    ///
    /// # Returns
    ///
    /// `Some(succeeded)` on the frame the job finishes, otherwise `None`.
    pub fn poll(&mut self, dialogs: &mut Dialogs) -> Option<bool> {
        let running = self.running.as_mut()?;
        loop {
            match running.receiver.try_recv() {
                Ok(JobEvent::Log(message)) => push_lines(&mut self.log, &message),
                Ok(JobEvent::Total(total)) => self.total = total,
                Ok(JobEvent::Completed(message)) => {
                    self.done += 1;
                    push_lines(&mut self.log, &message);
                }
                Ok(JobEvent::Dialog(dialog)) => dialogs.push(dialog),
                Ok(JobEvent::Succeeded) => running.succeeded = true,
                Err(TryRecvError::Empty) => return None,
                // The worker dropped its `Reporter`, i.e. it returned (or panicked).
                Err(TryRecvError::Disconnected) => break,
            }
        }
        let finished = self.running.take()?;
        if finished.handle.join().is_err() {
            self.log
                .push("[ERROR] The background task stopped unexpectedly.".to_owned());
            return Some(false);
        }
        Some(finished.succeeded)
    }

    /// Draw the progress bar with a `done / total` counter, plus a Cancel
    /// button while the job runs.
    pub fn progress_ui(&self, ui: &mut Ui) {
        /// Width reserved to the right of the bar for the Cancel button.
        const BUTTON_WIDTH: f32 = 100.0;
        // Precision loss in usize -> f32 is irrelevant for a progress fraction.
        let fraction = if self.total == 0 {
            0.0
        } else {
            self.done as f32 / self.total as f32
        };
        ui.horizontal(|ui| {
            let bar = ProgressBar::new(fraction)
                .text(format!("{} / {}", self.done, self.total))
                .animate(self.is_running());
            let Some(running) = &self.running else {
                ui.add(bar);
                return;
            };
            ui.add(bar.desired_width((ui.available_width() - BUTTON_WIDTH).max(50.0)));
            let cancelling = running.cancel.is_cancelled();
            let label = if cancelling {
                "Cancelling..."
            } else {
                "Cancel"
            };
            if ui.add_enabled(!cancelling, Button::new(label)).clicked() {
                self.cancel();
            }
        });
    }

    /// Draw the scrolling log with a "Save log..." button, filling the remaining space.
    ///
    /// # Arguments
    ///
    /// * `ui` - Parent UI
    /// * `id_salt` - Unique ID for the list; also the suggested file name
    pub fn log_ui(&mut self, ui: &mut Ui, id_salt: &str) {
        if !self.log.is_empty()
            && ui
                .small_button("Save log...")
                .on_hover_text("Save this log as a text file")
                .clicked()
        {
            self.save_log(id_salt);
        }
        line_list(ui, id_salt, &self.log, true, f32::INFINITY);
    }

    /// The log as text, one entry per line.
    fn log_text(&self) -> String {
        let mut text = self.log.join("\n");
        text.push('\n');
        text
    }

    /// Ask for a file name and write the log there.
    fn save_log(&mut self, name: &str) {
        let Some(path) = rfd::FileDialog::new()
            .set_file_name(format!("{name}.txt"))
            .add_filter("Text file", &["txt"])
            .save_file()
        else {
            return;
        };
        if let Err(error) = fs::write(&path, self.log_text()) {
            self.log.push(format!(
                "[ERROR] Could not save the log to {}: {error}",
                path.display()
            ));
        }
    }
}

/// Check that the destination drives have room for a job.
///
/// If they do not, the shortfall is logged and a "start anyway?" dialog is
/// queued; answering Yes starts the job again with `ignore_space` set.
///
/// # Arguments
///
/// * `reporter` - Progress sink of the current job
/// * `operations` - The job's planned operations (they report their space needs)
/// * `ignore_space` - Skip the check (the user already chose to go ahead)
/// * `job` - Which job to restart if the user goes ahead
///
/// # Returns
///
/// `true` if the job may run now.
pub fn has_room<O: FileOperation>(
    reporter: &Reporter,
    operations: &[O],
    ignore_space: bool,
    job: SpaceCheckedJob,
) -> bool {
    if ignore_space {
        return true;
    }
    let shortfalls = space_shortfalls(operations.iter().filter_map(FileOperation::space_needed));
    if shortfalls.is_empty() {
        return true;
    }
    let details: Vec<String> = shortfalls
        .iter()
        .map(|shortfall| {
            format!(
                "{} needs about {} but only {} is free.",
                shortfall.drive.display(),
                format_bytes(shortfall.needed),
                format_bytes(shortfall.available)
            )
        })
        .collect();
    for line in &details {
        reporter.log(format!("[WARNING] {line}"));
    }
    reporter.dialog(Dialog::confirm(
        ConfirmAction::StartIgnoringSpace(job),
        "Not enough free space",
        format!("{}\n\nStart anyway?", details.join("\n")),
    ));
    false
}

/// Run a batch of operations from inside a job, streaming each result.
///
/// # Arguments
///
/// * `reporter` - Progress sink of the current job
/// * `operations` - Operations to execute
/// * `max_workers` - Thread-pool size
///
/// # Returns
///
/// The outcomes of the operations that ran, or `None` if the thread pool could
/// not start (an error dialog is queued in that case). After a cancel, a log
/// line says how many operations were never started.
pub fn run_batch<O: FileOperation>(
    reporter: &Reporter,
    operations: &[O],
    max_workers: usize,
) -> Option<Vec<Outcome>> {
    reporter.set_total(operations.len());
    let outcomes = run_operations(
        operations,
        max_workers,
        reporter.cancel_token(),
        |outcome| reporter.completed(outcome.message()),
    )
    .map_err(|error| reporter.dialog(Dialog::error("Error", error.to_string())))
    .ok()?;
    if reporter.cancel_token().is_cancelled() {
        let not_started = operations.len() - outcomes.len();
        reporter.log(format!(
            "Cancelled - {not_started} item(s) were not started."
        ));
    }
    Some(outcomes)
}

/// Messages of every non-successful outcome, ready to append to a dialog body.
///
/// # Arguments
///
/// * `outcomes` - Results to inspect
///
/// # Returns
///
/// An empty string if everything succeeded; otherwise a blank line followed by
/// up to 20 problem messages.
pub fn problem_report(outcomes: &[Outcome]) -> String {
    const MAX_LINES: usize = 20;
    let problems: Vec<&str> = outcomes
        .iter()
        .filter(|outcome| !outcome.is_success())
        .map(Outcome::message)
        .collect();
    if problems.is_empty() {
        return String::new();
    }
    let mut report = format!(
        "\n\n{}",
        problems[..problems.len().min(MAX_LINES)].join("\n")
    );
    if problems.len() > MAX_LINES {
        report.push_str(&format!("\n... and {} more", problems.len() - MAX_LINES));
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn problem_report_lists_only_failures() {
        let outcomes = [
            Outcome::success("ok"),
            Outcome::error("bad"),
            Outcome::skipped("meh"),
        ];
        assert_eq!(problem_report(&outcomes), "\n\nbad\nmeh");
        assert_eq!(problem_report(&[Outcome::success("ok")]), "");
    }

    #[test]
    fn problem_report_truncates_long_lists() {
        let outcomes: Vec<_> = (0..25)
            .map(|index| Outcome::error(index.to_string()))
            .collect();
        assert!(problem_report(&outcomes).ends_with("\n... and 5 more"));
    }

    #[test]
    fn saved_log_has_one_line_per_entry() {
        let mut job = Job::default();
        job.log("first\nsecond");
        job.log("third");
        assert_eq!(job.log_text(), "first\nsecond\nthird\n");
    }

    #[test]
    fn job_collects_events_until_worker_finishes() {
        let ctx = egui::Context::default();
        let mut job = Job::default();
        let mut dialogs = Dialogs::default();

        job.start(&ctx, |reporter| {
            reporter.set_total(2);
            reporter.completed("first\nsecond line");
            reporter.completed("third");
            reporter.succeeded();
        });
        let finished = loop {
            if let Some(result) = job.poll(&mut dialogs) {
                break result;
            }
            thread::yield_now();
        };

        assert!(finished);
        assert!(!job.is_running());
        job.cancel(); // idle: must be a harmless no-op
        assert_eq!((job.done, job.total), (2, 2));
        assert_eq!(job.log, ["first", "second line", "third"]);
    }
}
