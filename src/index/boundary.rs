//! Cached mount information used to keep crawls and watches inside their roots.

#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::collections::HashMap;
use std::path::Path;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::path::PathBuf;

pub(crate) struct Mounts {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    paths: Option<HashMap<PathBuf, bool>>,
}

impl Mounts {
    pub(crate) fn read() -> Self {
        Self {
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            paths: mounted_paths(),
        }
    }

    pub(super) fn is_mount(&self, _path: &Path) -> bool {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        return self
            .paths
            .as_ref()
            .is_some_and(|paths| paths.contains_key(_path));
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        false
    }

    pub(super) fn crosses_mount(&self, root: &Path, path: &Path) -> bool {
        path.ancestors()
            .take_while(|ancestor| *ancestor != root)
            .any(|ancestor| self.is_mount(ancestor))
    }

    pub(crate) fn supports_recursive_watch(&self, _root: &Path) -> bool {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        return self.paths.as_ref().is_some_and(|paths| {
            !paths
                .keys()
                .any(|path| path != _root && path.starts_with(_root))
        });
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        true
    }

    pub(crate) fn is_network(&self, _root: &Path) -> bool {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        return self.paths.as_ref().is_some_and(|paths| {
            _root
                .ancestors()
                .find_map(|path| paths.get(path))
                .copied()
                .unwrap_or(false)
        });
        #[cfg(windows)]
        return windows_network(_root);
        #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
        false
    }
}

#[cfg(windows)]
fn windows_network(root: &Path) -> bool {
    use std::path::{Component, Prefix};
    use windows_sys::Win32::Storage::FileSystem::GetDriveTypeW;
    use windows_sys::Win32::System::WindowsProgramming::DRIVE_REMOTE;

    let Some(Component::Prefix(prefix)) = root.components().next() else {
        return false;
    };
    match prefix.kind() {
        Prefix::UNC(_, _) | Prefix::VerbatimUNC(_, _) => true,
        Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => {
            let drive = [u16::from(letter), u16::from(b':'), u16::from(b'\\'), 0];
            // SAFETY: drive points to a NUL-terminated drive root.
            unsafe { GetDriveTypeW(drive.as_ptr()) == DRIVE_REMOTE }
        }
        _ => false,
    }
}

#[cfg(target_os = "linux")]
fn mounted_paths() -> Option<HashMap<PathBuf, bool>> {
    let data = std::fs::read("/proc/self/mountinfo").ok()?;
    let paths = linux_mounts(&data);
    paths.contains_key(Path::new("/")).then_some(paths)
}

#[cfg(target_os = "linux")]
fn linux_mounts(data: &[u8]) -> HashMap<PathBuf, bool> {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;

    data.split(|byte| *byte == b'\n')
        .filter_map(|line| {
            let mut fields = line.split(|byte| *byte == b' ');
            let path = PathBuf::from(OsString::from_vec(unescape_mount(fields.nth(4)?)));
            fields.find(|field| *field == b"-")?;
            let filesystem = fields.next()?;
            let source = fields.next()?;
            let windows_share = matches!(filesystem, b"9p" | b"drvfs")
                && (source.starts_with(b"//") || source.starts_with(b"\\134\\134"));
            let fuse_share = filesystem == b"fuse"
                && [b"sshfs#".as_slice(), b"curlftpfs#", b"davfs#"]
                    .iter()
                    .any(|prefix| source.starts_with(prefix));
            path.is_absolute().then_some((
                path,
                network_filesystem(filesystem) || windows_share || fuse_share,
            ))
        })
        .collect()
}

#[cfg(target_os = "linux")]
fn unescape_mount(mut field: &[u8]) -> Vec<u8> {
    let mut path = Vec::with_capacity(field.len());
    while let Some((&byte, rest)) = field.split_first() {
        match field {
            [
                b'\\',
                a @ b'0'..=b'3',
                b @ b'0'..=b'7',
                c @ b'0'..=b'7',
                remaining @ ..,
            ] => {
                path.push((a - b'0') * 64 + (b - b'0') * 8 + (c - b'0'));
                field = remaining;
            }
            _ => {
                path.push(byte);
                field = rest;
            }
        }
    }
    path
}

#[cfg(target_os = "macos")]
fn mounted_paths() -> Option<HashMap<PathBuf, bool>> {
    use std::ffi::{CStr, OsString};
    use std::os::unix::ffi::OsStringExt;

    // SAFETY: a null buffer requests a count. MNT_NOWAIT avoids refreshing
    // the cached records over the network.
    let count = unsafe { libc::getfsstat(std::ptr::null_mut(), 0, libc::MNT_NOWAIT) };
    if count <= 0 {
        return None;
    }
    let count = count as usize + 8;
    let bytes = i32::try_from(count * size_of::<libc::statfs>()).ok()?;
    let mut mounts = Vec::with_capacity(count);
    // SAFETY: the buffer has room for bytes bytes. A return value equal to
    // capacity may indicate a truncated snapshot.
    let read = unsafe { libc::getfsstat(mounts.as_mut_ptr(), bytes, libc::MNT_NOWAIT) };
    if read <= 0 || read as usize >= count {
        return None;
    }
    // SAFETY: the kernel initialized read entries including NUL-terminated fields.
    unsafe { mounts.set_len(read as usize) };
    Some(
        mounts
            .iter()
            .map(|mount| {
                let path = unsafe { CStr::from_ptr(mount.f_mntonname.as_ptr()) }.to_bytes();
                let filesystem = unsafe { CStr::from_ptr(mount.f_fstypename.as_ptr()) }.to_bytes();
                (
                    PathBuf::from(OsString::from_vec(path.to_vec())),
                    network_filesystem(filesystem) || mount.f_flags & libc::MNT_LOCAL as u32 == 0,
                )
            })
            .collect(),
    )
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

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::index::{FileChanges, Index};
    use std::sync::atomic::AtomicBool;

    #[test]
    fn detects_same_device_bind_mounts_and_remote_subtrees() {
        let paths = linux_mounts(
            b"1 0 8:1 / / rw - ext4 /dev/sda1 rw\n\
            2 1 8:1 /home/real /home/bind\\040dir rw - ext4 /dev/sda1 rw\n\
            3 1 0:2 / /home/NAS rw - cifs //server/share rw\n\
            4 3 8:2 / /home/NAS/disk rw - ext4 /dev/sdb1 rw\n",
        );
        let mounts = Mounts { paths: Some(paths) };
        assert!(mounts.crosses_mount(Path::new("/home"), Path::new("/home/bind dir/a")));
        assert!(!mounts.crosses_mount(Path::new("/home/bind dir"), Path::new("/home/bind dir/a")));
        assert!(!mounts.supports_recursive_watch(Path::new("/home")));
        assert!(mounts.supports_recursive_watch(Path::new("/home/bind dir")));
        assert!(mounts.is_network(Path::new("/home/NAS/folder")));
        assert!(!mounts.is_network(Path::new("/home/NAS/disk/folder")));
    }

    #[test]
    fn crawls_and_deltas_stay_inside_selected_mounts() {
        let parent = Path::new("/dev");
        let child = Path::new("/dev/shm");
        let mounts = Mounts::read();
        if !mounts.is_mount(child) {
            return;
        }
        let Ok(fixture) = tempfile::tempdir_in(child) else {
            return;
        };
        assert!(!mounts.supports_recursive_watch(parent));
        assert!(mounts.supports_recursive_watch(fixture.path()));
        let database = tempfile::tempdir().unwrap();
        let mut index = Index::open(&database.path().join("index.sqlite")).unwrap();
        let cancel = AtomicBool::new(false);
        let original = fixture.path().join("findwiz-boundary-existing-entry.txt");
        std::fs::write(&original, b"fixture").unwrap();

        index.rebuild(&[parent.to_owned()], &cancel).unwrap();
        assert!(!index.contains_path(&original).unwrap());
        assert_eq!(
            index
                .apply_file_changes(std::slice::from_ref(&original), &cancel)
                .unwrap(),
            FileChanges::Applied { changed: 0 }
        );

        index
            .rebuild(&[parent.to_owned(), fixture.path().to_owned()], &cancel)
            .unwrap();
        assert!(index.contains_path(&original).unwrap());
        let added = fixture.path().join("findwiz-boundary-new-entry.txt");
        std::fs::write(&added, b"fixture").unwrap();
        assert_eq!(
            index
                .apply_file_changes(std::slice::from_ref(&added), &cancel)
                .unwrap(),
            FileChanges::Applied { changed: 1 }
        );
        assert!(index.contains_path(&added).unwrap());
    }
}
