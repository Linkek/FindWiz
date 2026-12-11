use std::collections::HashSet;
use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};

use super::{DriveKind, DriveRoot, network_filesystem};

pub(super) fn discover_roots() -> Vec<DriveRoot> {
    std::fs::read("/proc/self/mountinfo")
        .map(|mounts| roots_from_mountinfo(&mounts))
        .unwrap_or_else(|_| vec![DriveRoot::filesystem_root()])
}

struct Mount<'a> {
    path: PathBuf,
    device: &'a [u8],
    root: &'a [u8],
    filesystem: &'a [u8],
    source: &'a [u8],
}

impl Mount<'_> {
    fn kind(&self) -> DriveKind {
        let windows_share = matches!(self.filesystem, b"9p" | b"drvfs")
            && (self.source.starts_with(b"//") || self.source.starts_with(b"\\134\\134"));
        let fuse_share = self.filesystem == b"fuse"
            && [b"sshfs#".as_slice(), b"curlftpfs#", b"davfs#"]
                .iter()
                .any(|prefix| self.source.starts_with(prefix));
        if network_filesystem(self.filesystem) || windows_share || fuse_share {
            DriveKind::Network
        } else {
            DriveKind::Local
        }
    }

    fn is_selectable(&self, kind: DriveKind) -> bool {
        let pseudo = matches!(
            self.filesystem,
            b"proc"
                | b"sysfs"
                | b"devtmpfs"
                | b"devpts"
                | b"tmpfs"
                | b"ramfs"
                | b"cgroup"
                | b"cgroup2"
                | b"securityfs"
                | b"debugfs"
                | b"tracefs"
                | b"pstore"
                | b"configfs"
                | b"mqueue"
                | b"hugetlbfs"
                | b"autofs"
                | b"binfmt_misc"
                | b"fusectl"
                | b"fuse.portal"
                | b"fuse.gvfsd-fuse"
                | b"overlay"
                | b"squashfs"
                | b"nsfs"
                | b"efivarfs"
                | b"rpc_pipefs"
        );
        let storage = kind == DriveKind::Network
            || self.source.starts_with(b"/dev/")
            || self.filesystem == b"zfs"
            || self.filesystem.starts_with(b"fuse.")
            || ["/mnt", "/media", "/run/media"]
                .iter()
                .any(|prefix| self.path.starts_with(prefix));
        // Local subtrees are usually bind mounts. Remote exports and Btrfs
        // subvolumes can legitimately use a different root.
        let bind_subtree =
            self.root != b"/" && kind == DriveKind::Local && self.filesystem != b"btrfs";
        storage && !pseudo && !bind_subtree
    }
}

fn mountinfo_entry(line: &[u8]) -> Option<Mount<'_>> {
    let fields: Vec<_> = line.split(|byte| *byte == b' ').collect();
    let separator = fields.iter().position(|field| *field == b"-")?;
    if separator < 6 || fields.len() <= separator + 2 {
        return None;
    }
    let path = PathBuf::from(OsString::from_vec(unescape_mount(fields[4])));
    path.is_absolute().then_some(Mount {
        path,
        device: fields[2],
        root: fields[3],
        filesystem: fields[separator + 1],
        source: fields[separator + 2],
    })
}

fn roots_from_mountinfo(mounts: &[u8]) -> Vec<DriveRoot> {
    let mut system_root = DriveRoot::filesystem_root();
    let mut entries = Vec::new();
    let mut seen_filesystems = HashSet::new();
    for mount in mounts
        .split(|byte| *byte == b'\n')
        .filter_map(mountinfo_entry)
    {
        let kind = mount.kind();
        let identity = (mount.device, mount.root);
        if mount.path == Path::new("/") {
            if kind == DriveKind::Network {
                system_root.kind = kind;
            }
            seen_filesystems.insert(identity);
        } else if mount.is_selectable(kind) {
            entries.push((mount.path, identity, kind));
        }
    }
    // Prefer the shorter path when several mounts refer to the same storage.
    entries.sort_by(|left, right| {
        left.0
            .as_os_str()
            .len()
            .cmp(&right.0.as_os_str().len())
            .then_with(|| left.0.cmp(&right.0))
            .then_with(|| (right.2 == DriveKind::Network).cmp(&(left.2 == DriveKind::Network)))
    });

    let mut roots = vec![system_root];
    let mut seen_paths = HashSet::new();
    for (path, identity, kind) in entries {
        if !seen_paths.contains(&path) && seen_filesystems.insert(identity) {
            seen_paths.insert(path.clone());
            roots.push(DriveRoot::new(path, kind));
        }
    }
    roots
}

fn unescape_mount(value: &[u8]) -> Vec<u8> {
    let mut decoded = Vec::with_capacity(value.len());
    let mut index = 0;
    while index < value.len() {
        if value[index] == b'\\'
            && let Some(
                [
                    hundreds @ b'0'..=b'3',
                    tens @ b'0'..=b'7',
                    ones @ b'0'..=b'7',
                ],
            ) = value.get(index + 1..index + 4)
        {
            decoded.push((hundreds - b'0') * 64 + (tens - b'0') * 8 + (ones - b'0'));
            index += 4;
            continue;
        }
        decoded.push(value[index]);
        index += 1;
    }
    decoded
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::ffi::OsStrExt;

    #[test]
    fn classifies_disks_and_network_mounts_without_following_them() {
        let mounts = b"1 0 8:1 / / rw - ext4 /dev/sda1 rw\n\
            2 1 0:1 / /proc rw - proc proc rw\n\
            3 1 8:1 /home/user /mnt/bind rw - ext4 /dev/sda1 rw\n\
            4 1 0:2 / /mnt/tmp rw - tmpfs tmpfs rw\n\
            5 1 8:2 / /media/Big\\040Disk rw - exfat /dev/sdb1 rw\n\
            6 1 0:4 /upload /mnt/NAS rw - cifs //unavailable/private rw\n\
            7 1 0:4 /upload /media/Mirror rw - cifs //unavailable/private rw\n\
            8 1 0:5 / /home/user/remote rw - fuse.sshfs user@private-host:/ rw\n\
            9 1 0:6 / /srv/archive rw - 9p \\134\\134unavailable\\134share rw\n";
        let roots = roots_from_mountinfo(mounts);
        let choices: Vec<_> = roots
            .iter()
            .map(|root| (root.path.to_str().unwrap(), root.kind))
            .collect();
        assert_eq!(
            choices,
            [
                ("/", DriveKind::Local),
                ("/mnt/NAS", DriveKind::Network),
                ("/srv/archive", DriveKind::Network),
                ("/media/Big Disk", DriveKind::Local),
                ("/home/user/remote", DriveKind::Network),
            ]
        );
        assert_eq!(roots[2].label, "/srv/archive");
    }

    #[test]
    fn preserves_non_utf8_paths_and_ignores_invalid_mount_records() {
        let roots = roots_from_mountinfo(
            b"invalid\n1 0 8:2 / relative rw - ext4 /dev/sdb1 rw\n\
            2 0 8:2 / /media/a\\134b\\377 rw - ext4 /dev/sdb1 rw\n",
        );
        assert_eq!(roots.len(), 2);
        assert_eq!(roots[1].path.as_os_str().as_bytes(), b"/media/a\\b\xff");
    }
}
