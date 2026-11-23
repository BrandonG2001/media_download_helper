//! A worker-thread count setting that lowers itself for spinning hard drives.

use std::path::Path;

use eframe::egui::{Slider, Ui};
use media_download_helper::operations::storage::{HDD_WORKERS, recommended_workers};
use serde::{Deserialize, Serialize};

/// Thread-count slider state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadSetting {
    value: usize,
    /// Whether the last folder check found a hard drive (re-checked, not saved).
    #[serde(skip)]
    on_hdd: bool,
}

impl ThreadSetting {
    /// Create a setting with an initial thread count.
    pub fn new(value: usize) -> Self {
        Self {
            value,
            on_hdd: false,
        }
    }

    /// Current thread count.
    pub fn get(&self) -> usize {
        self.value
    }

    /// Re-check the drive type after the job's folders change.
    ///
    /// On a hard drive the count drops to at most [`HDD_WORKERS`]; moving back to
    /// an SSD restores `default`. The user can still change it afterwards.
    ///
    /// # Arguments
    ///
    /// * `folders` - Folders the job will read or write
    /// * `default` - Thread count for SSDs and unknown drives
    pub fn adapt_to<'a>(&mut self, folders: impl IntoIterator<Item = &'a Path>, default: usize) {
        let was_on_hdd = self.on_hdd;
        self.on_hdd = recommended_workers(folders, default) < default;
        if self.on_hdd {
            self.value = self.value.min(HDD_WORKERS);
        } else if was_on_hdd {
            self.value = default;
        }
    }

    /// Draw the labelled slider, with a note when a hard drive was detected.
    ///
    /// # Arguments
    ///
    /// * `ui` - Parent UI
    /// * `label` - Heading above the slider
    /// * `max` - Largest selectable thread count
    pub fn ui(&mut self, ui: &mut Ui, label: &str, max: usize) {
        ui.group(|ui| {
            ui.vertical(|ui| {
                ui.strong(label);
                ui.add(Slider::new(&mut self.value, 1..=max));
                if self.on_hdd {
                    ui.weak(format!(
                        "Hard drive detected: {HDD_WORKERS} or fewer is faster"
                    ));
                }
            });
        });
    }
}
