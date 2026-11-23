//! Drive information: drive type (for worker-thread counts) and free space.
//!
//! Parallel file work speeds things up on SSDs, but on a spinning hard drive
//! several threads make the read head jump between files ("seek thrashing"),
//! which is slower than working on one or two files at a time.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use sysinfo::{DiskKind, DiskRefreshKind, Disks};

/// Worker threads recommended for folders on a spinning hard drive.
pub const HDD_WORKERS: usize = 2;

/// The kind of drive a folder lives on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DriveKind {
    /// Spinning hard drive.
    Hdd,
    /// Solid-state drive.
    Ssd,
    /// Could not be determined (network shares, virtual disks, unsupported OS).
    Unknown,
}

impl From<DiskKind> for DriveKind {
    fn from(kind: DiskKind) -> Self {
        match kind {
            DiskKind::HDD => Self::Hdd,
            DiskKind::SSD => Self::Ssd,
            DiskKind::Unknown(_) => Self::Unknown,
        }
    }
}

/// The mount point that most specifically contains `path`, with its data.
///
/// Pure helper so the matching logic can be tested without real disks.
fn containing_mount<'a, T>(
    path: &Path,
    mounts: impl IntoIterator<Item = (&'a Path, T)>,
) -> Option<(&'a Path, T)> {
    mounts
        .into_iter()
        .filter(|(mount_point, _)| path.starts_with(mount_point))
        // The longest matching mount point wins (e.g. `/mnt/media` over `/`).
        .max_by_key(|(mount_point, _)| mount_point.components().count())
}

/// The drive kind of the mount point that most specifically contains `path`.
fn kind_for_path<'a>(
    path: &Path,
    mounts: impl IntoIterator<Item = (&'a Path, DriveKind)>,
) -> DriveKind {
    containing_mount(path, mounts).map_or(DriveKind::Unknown, |(_, kind)| kind)
}

/// Find out what kind of drive `path` is on.
///
/// Lists the system's disks, so call it when a folder is chosen rather than
/// every frame.
///
/// # Arguments
///
/// * `path` - Any absolute path on the drive of interest
pub fn drive_kind(path: &Path) -> DriveKind {
    let Ok(disks) =
        Disks::new_with_refreshed_list_specifics(DiskRefreshKind::nothing().with_kind())
    else {
        return DriveKind::Unknown;
    };
    kind_for_path(
        path,
        disks
            .iter()
            .map(|disk| (disk.mount_point(), disk.kind().into())),
    )
}

/// Worker count to use for folders: `default`, or at most [`HDD_WORKERS`] if any
/// of them is on a spinning hard drive.
///
/// # Arguments
///
/// * `paths` - Folders the job reads from or writes to
/// * `default` - Worker count for SSDs and unknown drives
///
/// # Examples
///
/// ```no_run
/// use std::path::Path;
/// use media_download_helper::operations::storage::recommended_workers;
///
/// let workers = recommended_workers([Path::new("D:/Downloads")], 8);
/// assert!(workers >= 1);
/// ```
pub fn recommended_workers<'a>(paths: impl IntoIterator<Item = &'a Path>, default: usize) -> usize {
    if paths
        .into_iter()
        .any(|path| drive_kind(path) == DriveKind::Hdd)
    {
        default.min(HDD_WORKERS)
    } else {
        default
    }
}

/// A drive that does not have enough free space for a job.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpaceShortfall {
    /// Mount point of the drive, e.g. `D:\\` or `/mnt/media`.
    pub drive: PathBuf,
    /// Estimated bytes the job will write there.
    pub needed: u64,
    /// Bytes currently free there.
    pub available: u64,
}

/// Add up the needs per drive and return the drives that are too small.
///
/// Pure helper; needs on drives that cannot be identified are ignored.
fn shortfalls_from<'a>(
    needs: impl IntoIterator<Item = (&'a Path, u64)>,
    drives: &[(&Path, u64)],
) -> Vec<SpaceShortfall> {
    // A `BTreeMap` keeps the drives in a stable, sorted order for display.
    let mut needed_per_drive: BTreeMap<&Path, u64> = BTreeMap::new();
    for (folder, bytes) in needs {
        if let Some((drive, _)) = containing_mount(folder, drives.iter().copied()) {
            let total = needed_per_drive.entry(drive).or_default();
            *total = total.saturating_add(bytes);
        }
    }
    needed_per_drive
        .into_iter()
        .filter_map(|(drive, needed)| {
            let (_, available) = containing_mount(drive, drives.iter().copied())?;
            (needed > available).then(|| SpaceShortfall {
                drive: drive.to_path_buf(),
                needed,
                available,
            })
        })
        .collect()
}

/// Check whether the drives have room for the bytes a job will write.
///
/// # Arguments
///
/// * `needs` - `(destination folder, estimated bytes)` pairs; several folders on
///   the same drive are added together
///
/// # Returns
///
/// One entry per drive without enough free space (empty if all is well or the
/// drives cannot be queried).
pub fn space_shortfalls<'a>(
    needs: impl IntoIterator<Item = (&'a Path, u64)>,
) -> Vec<SpaceShortfall> {
    let Ok(disks) =
        Disks::new_with_refreshed_list_specifics(DiskRefreshKind::nothing().with_storage())
    else {
        return Vec::new();
    };
    let drives: Vec<(&Path, u64)> = disks
        .iter()
        .map(|disk| (disk.mount_point(), disk.available_space()))
        .collect();
    shortfalls_from(needs, &drives)
}

/// Format a byte count for people, e.g. `1.5 GB` (1 GB = 1024 MB, as Windows shows it).
///
/// # Examples
///
/// ```
/// use media_download_helper::operations::storage::format_bytes;
///
/// assert_eq!(format_bytes(1536 * 1024 * 1024), "1.5 GB");
/// assert_eq!(format_bytes(512), "512 B");
/// ```
pub fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    // Precision loss is irrelevant for a one-decimal display value.
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn most_specific_mount_point_wins() {
        let mounts = [
            (Path::new("/"), DriveKind::Ssd),
            (Path::new("/mnt/media"), DriveKind::Hdd),
        ];
        assert_eq!(
            kind_for_path(Path::new("/mnt/media/movies"), mounts),
            DriveKind::Hdd
        );
        assert_eq!(
            kind_for_path(Path::new("/home/user"), mounts),
            DriveKind::Ssd
        );
    }

    #[test]
    fn unmatched_path_is_unknown() {
        let mounts = [(Path::new("/mnt/media"), DriveKind::Hdd)];
        assert_eq!(
            kind_for_path(Path::new("/home"), mounts),
            DriveKind::Unknown
        );
    }

    #[test]
    fn mount_matching_is_by_component_not_text() {
        // `/mnt/media2` must not match the `/mnt/media` mount point.
        let mounts = [(Path::new("/mnt/media"), DriveKind::Hdd)];
        assert_eq!(
            kind_for_path(Path::new("/mnt/media2/x"), mounts),
            DriveKind::Unknown
        );
    }

    #[test]
    fn needs_on_one_drive_are_added_up() {
        let drives = [(Path::new("/"), 100), (Path::new("/mnt/media"), 1_000)];
        let needs = [
            (Path::new("/mnt/media/a"), 600),
            (Path::new("/mnt/media/b"), 600),
            (Path::new("/home/user"), 50),
        ];

        let shortfalls = shortfalls_from(needs, &drives);

        assert_eq!(
            shortfalls,
            [SpaceShortfall {
                drive: PathBuf::from("/mnt/media"),
                needed: 1_200,
                available: 1_000
            }]
        );
    }

    #[test]
    fn unknown_drives_are_not_reported() {
        let drives = [(Path::new("/mnt/media"), 10)];
        assert!(shortfalls_from([(Path::new("/other"), 1_000)], &drives).is_empty());
    }

    #[test]
    fn byte_formatting() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(2048), "2.0 KB");
        assert_eq!(format_bytes(5 * 1024 * 1024 * 1024 * 1024), "5.0 TB");
    }

    #[test]
    fn recommendation_never_exceeds_default() {
        let current_dir = std::env::current_dir().expect("current dir");
        assert!(recommended_workers([current_dir.as_path()], 1) <= 1);
    }
}
