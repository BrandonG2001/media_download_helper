//! Drive-type detection, used to pick sensible worker-thread counts.
//!
//! Parallel file work speeds things up on SSDs, but on a spinning hard drive
//! several threads make the read head jump between files ("seek thrashing"),
//! which is slower than working on one or two files at a time.

use std::path::Path;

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

/// The drive kind of the mount point that most specifically contains `path`.
///
/// Pure helper so the matching logic can be tested without real disks.
fn kind_for_path<'a>(
    path: &Path,
    mounts: impl IntoIterator<Item = (&'a Path, DriveKind)>,
) -> DriveKind {
    mounts
        .into_iter()
        .filter(|(mount_point, _)| path.starts_with(mount_point))
        // The longest matching mount point wins (e.g. `/mnt/media` over `/`).
        .max_by_key(|(mount_point, _)| mount_point.components().count())
        .map_or(DriveKind::Unknown, |(_, kind)| kind)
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
    fn recommendation_never_exceeds_default() {
        let current_dir = std::env::current_dir().expect("current dir");
        assert!(recommended_workers([current_dir.as_path()], 1) <= 1);
    }
}
