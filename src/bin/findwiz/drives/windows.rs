use std::path::{Component, Path, PathBuf, Prefix};

use windows_sys::Win32::Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives};
use windows_sys::Win32::System::WindowsProgramming::{
    DRIVE_CDROM, DRIVE_FIXED, DRIVE_RAMDISK, DRIVE_REMOTE, DRIVE_REMOVABLE,
};
use winreg::RegKey;
use winreg::enums::HKEY_CURRENT_USER;

use super::{DriveKind, DriveRoot};

pub(super) fn discover_roots() -> Vec<DriveRoot> {
    // SAFETY: this reads the current session's assigned drive letters.
    let drives = unsafe { GetLogicalDrives() };
    roots_from_drive_mask(
        drives,
        |letter| {
            let root = [u16::from(letter), u16::from(b':'), u16::from(b'\\'), 0];
            // SAFETY: root is a NUL-terminated drive root, for example C:\.
            unsafe { GetDriveTypeW(root.as_ptr()) }
        },
        cached_network_path,
    )
}

fn roots_from_drive_mask(
    drives: u32,
    mut drive_type: impl FnMut(u8) -> u32,
    mut network_path: impl FnMut(u8) -> Option<PathBuf>,
) -> Vec<DriveRoot> {
    (0..26)
        .filter(|index| drives & (1 << index) != 0)
        .filter_map(|index| {
            let letter = b'A' + index as u8;
            let kind = match drive_type(letter) {
                DRIVE_REMOTE => DriveKind::Network,
                DRIVE_FIXED | DRIVE_REMOVABLE | DRIVE_CDROM | DRIVE_RAMDISK => DriveKind::Local,
                _ => return None,
            };
            let drive = format!("{}:", char::from(letter));
            let path = PathBuf::from(format!("{drive}\\"));
            let network_path = (kind == DriveKind::Network)
                .then(|| network_path(letter))
                .flatten();
            let label = network_path.as_ref().map_or_else(
                || drive.clone(),
                |target| format!("{drive} ({})", target.display()),
            );
            Some(DriveRoot {
                path,
                label,
                kind,
                network_path,
            })
        })
        .collect()
}

fn cached_network_path(letter: u8) -> Option<PathBuf> {
    // The local registry caches persistent mapping targets. Temporary mappings
    // remain selectable by letter, without querying a network provider.
    let user = RegKey::predef(HKEY_CURRENT_USER);
    let key = user
        .open_subkey(format!("Network\\{}", char::from(letter)))
        .ok()?;
    let target: String = key.get_value("RemotePath").ok()?;
    let root = super::manual_root(&target).ok()?;
    (root.kind == DriveKind::Network).then_some(root.path)
}

pub(super) fn root_kind(path: &Path) -> Result<DriveKind, String> {
    let invalid_component = |component: &str| {
        component.is_empty()
            || component.ends_with(['.', ' '])
            || component.contains([':', '<', '>', '"', '|', '?', '*'])
    };
    let mut components = path.components();
    let prefix = match components.next() {
        Some(Component::Prefix(prefix)) => prefix.kind(),
        _ => return Err("Enter a drive or network share path.".into()),
    };
    let kind = match prefix {
        Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share)
            if !invalid_component(&server.to_string_lossy())
                && !invalid_component(&share.to_string_lossy()) =>
        {
            DriveKind::Network
        }
        Prefix::Disk(_) | Prefix::VerbatimDisk(_) => DriveKind::Local,
        _ => return Err("Enter a drive or network share path.".into()),
    };
    if components.any(|part| {
        matches!(
            part,
            Component::Normal(name) if invalid_component(&name.to_string_lossy())
        )
    }) {
        return Err("The path contains an invalid folder name.".into());
    }
    Ok(kind)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_local_and_remote_letters_and_reads_only_remote_aliases() {
        let roots = roots_from_drive_mask(
            (1 << (b'C' - b'A')) | (1 << (b'Y' - b'A')) | (1 << (b'Z' - b'A')),
            |letter| {
                if letter == b'C' {
                    DRIVE_FIXED
                } else {
                    DRIVE_REMOTE
                }
            },
            |letter| match letter {
                b'Y' => Some(PathBuf::from(r"\\server\Share")),
                b'Z' => None,
                _ => panic!("Local drives have no network aliases"),
            },
        );
        assert_eq!(roots.len(), 3);
        assert_eq!(roots[0].path, Path::new(r"C:\"));
        assert_eq!(roots[0].kind, DriveKind::Local);
        assert_eq!(roots[1].path, Path::new(r"Y:\"));
        assert_eq!(roots[1].kind, DriveKind::Network);
        assert_eq!(roots[1].label, r"Y: (\\server\Share)");
        assert_eq!(
            roots[1].network_path.as_deref(),
            Some(Path::new(r"\\server\Share"))
        );
        assert_eq!(roots[2].path, Path::new(r"Z:\"));
        assert_eq!(roots[2].kind, DriveKind::Network);
        assert_eq!(roots[2].network_path, None);
    }
}
