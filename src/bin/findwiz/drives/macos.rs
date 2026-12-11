use std::ffi::{CStr, OsString};
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};

use super::{DriveKind, DriveRoot, network_filesystem};

pub(super) fn discover_roots() -> Vec<DriveRoot> {
    let mut roots = vec![DriveRoot::filesystem_root()];
    for mount in cached_mounts() {
        // SAFETY: the kernel initializes and terminates both fields.
        let (path, filesystem) = unsafe {
            (
                CStr::from_ptr(mount.f_mntonname.as_ptr()).to_bytes(),
                CStr::from_ptr(mount.f_fstypename.as_ptr()).to_bytes(),
            )
        };
        let path = PathBuf::from(OsString::from_vec(path.to_vec()));
        if let Some(root) = mount_root(path, filesystem, mount.f_flags) {
            if let Some(existing) = roots.iter_mut().find(|existing| existing.path == root.path) {
                if root.kind == DriveKind::Network {
                    *existing = root;
                }
            } else {
                roots.push(root);
            }
        }
    }
    roots
}

fn cached_mounts() -> Vec<libc::statfs> {
    // SAFETY: a null buffer requests a count. MNT_NOWAIT retrieves cached
    // records so an inaccessible network mount does not delay discovery.
    let count = unsafe { libc::getfsstat(std::ptr::null_mut(), 0, libc::MNT_NOWAIT) };
    if count <= 0 {
        return Vec::new();
    }

    let capacity = count as usize + 8;
    let Ok(bytes) = i32::try_from(capacity * size_of::<libc::statfs>()) else {
        return Vec::new();
    };
    let mut mounts = Vec::with_capacity(capacity);
    // SAFETY: the buffer has room for bytes bytes. The kernel reports how
    // many entries were initialized, bounded by the supplied capacity.
    let read = unsafe { libc::getfsstat(mounts.as_mut_ptr(), bytes, libc::MNT_NOWAIT) };
    if read < 0 || read as usize > capacity {
        return Vec::new();
    }
    // SAFETY: the previous call initialized exactly read entries.
    unsafe { mounts.set_len(read as usize) };
    mounts
}

fn mount_root(path: PathBuf, filesystem: &[u8], flags: u32) -> Option<DriveRoot> {
    if !path.is_absolute()
        || matches!(
            filesystem,
            b"autofs" | b"devfs" | b"fdesc" | b"volfs" | b"kernfs" | b"procfs"
        )
    {
        return None;
    }
    let kind = if network_filesystem(filesystem) || flags & libc::MNT_LOCAL as u32 == 0 {
        DriveKind::Network
    } else {
        DriveKind::Local
    };
    if path == Path::new("/") {
        return Some(DriveRoot {
            kind,
            ..DriveRoot::filesystem_root()
        });
    }
    if path == Path::new("/System/Volumes/Data") {
        return Some(DriveRoot {
            label: "Data volume".into(),
            ..DriveRoot::new(path, kind)
        });
    }
    if path.parent() == Some(Path::new("/Volumes")) {
        return Some(DriveRoot {
            label: path.file_name()?.to_string_lossy().into_owned(),
            ..DriveRoot::new(path, kind)
        });
    }
    (kind == DriveKind::Network).then(|| DriveRoot::new(path, kind))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_local_volumes_and_network_mounts_in_arbitrary_folders() {
        let local = |path: &str, filesystem| {
            mount_root(PathBuf::from(path), filesystem, libc::MNT_LOCAL as u32)
        };
        assert!(local("/System/Volumes/VM", b"apfs").is_none());
        assert!(local("/Volumes/Autofs", b"autofs").is_none());
        let root = local("/System/Volumes/Data", b"apfs").unwrap();
        assert_eq!(root.kind, DriveKind::Local);
        assert_eq!(root.label, "Data volume");
        let disk = local("/Volumes/External", b"exfat").unwrap();
        assert_eq!(disk.label, "External");
        let share = local("/Users/me/mnt/NAS", b"smbfs").unwrap();
        assert_eq!(share.kind, DriveKind::Network);
        assert_eq!(share.label, "/Users/me/mnt/NAS");
        let remote = mount_root(PathBuf::from("/Volumes/Remote"), b"fuse", 0).unwrap();
        assert_eq!(remote.kind, DriveKind::Network);
        assert_eq!(remote.label, "Remote");
    }
}
