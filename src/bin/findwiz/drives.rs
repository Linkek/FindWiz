//! Discover selectable roots without walking the filesystems they represent.

use std::path::{Component, Path, PathBuf};

#[cfg(target_os = "linux")]
#[path = "drives/linux.rs"]
mod linux;
#[cfg(target_os = "macos")]
#[path = "drives/macos.rs"]
mod macos;
#[cfg(windows)]
#[path = "drives/windows.rs"]
mod windows;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DriveKind {
    Local,
    Network,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DriveRoot {
    pub path: PathBuf,
    pub label: String,
    pub kind: DriveKind,
    /// The locally cached UNC target of a mapped Windows drive, when available.
    pub network_path: Option<PathBuf>,
}

impl DriveRoot {
    fn new(path: PathBuf, kind: DriveKind) -> Self {
        Self {
            label: path.to_string_lossy().into_owned(),
            path,
            kind,
            network_path: None,
        }
    }

    #[cfg(not(windows))]
    fn filesystem_root() -> Self {
        Self {
            label: "Filesystem /".into(),
            ..Self::new(PathBuf::from("/"), DriveKind::Local)
        }
    }
}

/// Read the platform's drive or mount records. Call on the drive discovery worker.
pub fn discover_roots() -> Vec<DriveRoot> {
    #[cfg(windows)]
    return windows::discover_roots();
    #[cfg(target_os = "linux")]
    return linux::discover_roots();
    #[cfg(target_os = "macos")]
    return macos::discover_roots();
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    vec![DriveRoot::filesystem_root()]
}

/// Parse an absolute folder or share path without testing its availability.
pub fn manual_root(input: &str) -> Result<DriveRoot, String> {
    let input = input.trim();
    if input.chars().any(char::is_control) {
        return Err("The path contains a control character.".into());
    }

    #[cfg(windows)]
    let input = input.replace('/', "\\");
    let path = Path::new(&input);
    if !path.is_absolute() {
        #[cfg(windows)]
        return Err(r"Enter an absolute folder path or a share like \\server\share.".into());
        #[cfg(not(windows))]
        return Err("Enter an absolute path to the folder or mounted share.".into());
    }
    if path.components().any(|part| part == Component::ParentDir) {
        return Err("Enter a path without parent (..) components.".into());
    }

    #[cfg(windows)]
    let kind = windows::root_kind(path)?;
    #[cfg(not(windows))]
    let kind = DriveKind::Local;

    Ok(DriveRoot::new(path.components().collect(), kind))
}

/// Compare paths lexically so deduplication never contacts a network share.
pub fn same_root(left: &Path, right: &Path) -> bool {
    let equal = left == right;
    #[cfg(windows)]
    {
        // Components normalize separator spellings and trailing separators.
        // Keep the OS strings intact if a browsed path isn't valid Unicode.
        equal
            || match (
                left.components()
                    .collect::<PathBuf>()
                    .into_os_string()
                    .into_string(),
                right
                    .components()
                    .collect::<PathBuf>()
                    .into_os_string()
                    .into_string(),
            ) {
                (Ok(left), Ok(right)) => left.eq_ignore_ascii_case(&right),
                _ => false,
            }
    }
    #[cfg(not(windows))]
    equal
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn network_filesystem(filesystem: &[u8]) -> bool {
    matches!(
        filesystem.strip_prefix(b"fuse.").unwrap_or(filesystem),
        b"nfs"
            | b"nfs4"
            | b"cifs"
            | b"smbfs"
            | b"smb3"
            | b"smbnetfs"
            | b"afpfs"
            | b"sshfs"
            | b"davfs"
            | b"davfs2"
            | b"webdav"
            | b"curlftpfs"
            | b"rclone"
            | b"s3fs"
            | b"gcsfuse"
            | b"ceph"
            | b"glusterfs"
            | b"afs"
            | b"coda"
            | b"lustre"
            | b"orangefs"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_empty_relative_and_url_inputs_without_resolving_them() {
        for path in ["", "  ", "Share/folder", "smb://server/share"] {
            assert!(manual_root(path).is_err(), "{path:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn accepts_paths_to_unavailable_mounts_and_deduplicates_lexically() {
        let share = manual_root("/mnt/Unavailable NAS").unwrap();
        assert_eq!(share.path, Path::new("/mnt/Unavailable NAS"));
        assert!(same_root(&share.path, Path::new("/mnt/./Unavailable NAS/")));
        assert!(!same_root(&share.path, Path::new("/mnt/unavailable NAS")));
        assert!(manual_root("/mnt/../etc").is_err());
    }

    #[cfg(windows)]
    #[test]
    fn accepts_unc_and_absolute_drive_paths_without_probing() {
        let share = manual_root(r"\\Offline-NAS\My Files\Projects").unwrap();
        assert_eq!(share.kind, DriveKind::Network);
        assert_eq!(share.path, Path::new(r"\\Offline-NAS\My Files\Projects"));
        assert!(same_root(
            &share.path,
            &manual_root("//offline-nas/my files/projects/")
                .unwrap()
                .path,
        ));
        let drive = manual_root(r"Z:\Data").unwrap();
        assert_eq!(drive.kind, DriveKind::Local);
        assert!(same_root(&drive.path, Path::new(r"z:\data")));
    }

    #[cfg(windows)]
    #[test]
    fn rejects_incomplete_shares_and_device_paths() {
        for path in [
            r"\\server",
            r"\\server\..",
            r"\\server\share\..\folder",
            r"\\server\sh:are",
            r"\\.\PhysicalDrive0",
            r"C:current",
            r"\folder",
        ] {
            assert!(manual_root(path).is_err(), "{path:?}");
        }
    }
}
