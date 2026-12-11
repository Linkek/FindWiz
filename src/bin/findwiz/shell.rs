use std::io;
use std::path::Path;

pub(super) fn show(path: &Path, reveal: bool) -> Result<(), String> {
    if !path.is_absolute() {
        return Err("The result has no absolute path.".into());
    }
    show_native(path, reveal).map_err(|error| {
        let action = if reveal { "reveal" } else { "open" };
        format!("Could not {action} this result. {error}")
    })
}

#[cfg(windows)]
pub(super) fn set_app_identity() {
    use windows_sys::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID;
    use windows_sys::w;

    // The UTF-16 literal is NUL terminated and remains live for the call.
    unsafe { SetCurrentProcessExplicitAppUserModelID(w!("io.github.linkek.findwiz")) };
}

#[cfg(not(windows))]
pub(super) fn set_app_identity() {}

#[cfg(windows)]
fn show_native(path: &Path, reveal: bool) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::System::Com::{
        COINIT_APARTMENTTHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize,
    };
    use windows_sys::Win32::UI::Shell::{
        SHOpenFolderAndSelectItems, SHParseDisplayName, ShellExecuteW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    use windows_sys::w;

    let path: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    // This worker owns the COM apartment and frees the Shell-allocated item.
    unsafe {
        let initialized = CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32);
        if initialized < 0 {
            return Err(io::Error::from_raw_os_error(initialized));
        }
        let result = if reveal {
            let mut item = null_mut();
            let mut status =
                SHParseDisplayName(path.as_ptr(), null_mut(), &mut item, 0, null_mut());
            if status >= 0 {
                status = SHOpenFolderAndSelectItems(item, 0, null(), 0);
            }
            CoTaskMemFree(item.cast());
            if status < 0 {
                Err(io::Error::from_raw_os_error(status))
            } else {
                Ok(())
            }
        } else {
            let status = ShellExecuteW(
                null_mut(),
                w!("open"),
                path.as_ptr(),
                null(),
                null(),
                SW_SHOWNORMAL,
            ) as isize;
            if status <= 32 {
                Err(io::Error::other(format!("Windows Shell error {status}.")))
            } else {
                Ok(())
            }
        };
        CoUninitialize();
        result
    }
}

#[cfg(target_os = "macos")]
fn show_native(path: &Path, reveal: bool) -> io::Result<()> {
    use std::process::Command;

    let mut command = Command::new("/usr/bin/open");
    if reveal {
        command.arg("-R");
    }
    if command.arg(path).status()?.success() {
        Ok(())
    } else {
        Err(io::Error::other("Finder could not show this item."))
    }
}

#[cfg(target_os = "linux")]
fn show_native(path: &Path, reveal: bool) -> io::Result<()> {
    use std::process::{Command, Stdio};

    if reveal
        && Command::new("gdbus")
            .args([
                "call",
                "--session",
                "--timeout",
                "3",
                "--dest",
                "org.freedesktop.FileManager1",
                "--object-path",
                "/org/freedesktop/FileManager1",
                "--method",
                "org.freedesktop.FileManager1.ShowItems",
            ])
            .arg(format!("['{}']", file_uri(path)))
            .arg("''")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    {
        return Ok(());
    }
    let target = if reveal {
        path.parent().unwrap_or(path)
    } else {
        path
    };
    if Command::new("xdg-open")
        .arg(target)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?
        .success()
    {
        Ok(())
    } else {
        Err(io::Error::other(
            "The desktop could not open this location.",
        ))
    }
}

#[cfg(target_os = "linux")]
fn file_uri(path: &Path) -> String {
    use std::fmt::Write as _;
    use std::os::unix::ffi::OsStrExt;

    let mut uri = String::from("file://");
    for &byte in path.as_os_str().as_bytes() {
        if byte.is_ascii_alphanumeric() || b"/-._~".contains(&byte) {
            uri.push(char::from(byte));
        } else {
            write!(uri, "%{byte:02X}").expect("writing to a String");
        }
    }
    uri
}
