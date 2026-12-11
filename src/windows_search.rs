//! Integration with the Windows Search file index used by the taskbar.

use std::path::Path;

/// Read effective scope membership. This does not start a crawl or change a rule.
pub fn folder_included(folder: &Path) -> Result<bool, String> {
    #[cfg(windows)]
    {
        native::with_scope(folder, |scope, url| {
            // SAFETY: scope is live on this COM thread and url remains valid for the call.
            unsafe { scope.IncludedInCrawlScope(url) }.map(|included| included.as_bool())
        })
    }
    #[cfg(not(windows))]
    {
        let _ = folder;
        Err("Windows Search integration is available on Windows.".into())
    }
}

/// Include this directory in the native index after the user requests it.
/// Existing child rules are preserved. Windows schedules the actual indexing.
pub fn include_folder(folder: &Path) -> Result<(), String> {
    #[cfg(windows)]
    {
        let included = native::with_scope(folder, |scope, url| {
            // SAFETY: these method calls use a live scope manager on its COM thread
            // and the same fully decoded, terminated file URL throughout.
            unsafe {
                native::include_if_needed(
                    || {
                        scope
                            .IncludedInCrawlScope(url)
                            .map(|result| result.as_bool())
                    },
                    || {
                        scope.AddUserScopeRule(url, true, false, 0)?;
                        scope.SaveAll()
                    },
                )
            }
        })?;
        if included {
            Ok(())
        } else {
            Err("Windows Search still excludes this folder. Check its indexing locations and any administrator policy.".into())
        }
    }
    #[cfg(not(windows))]
    {
        let _ = folder;
        Err("Windows Search integration is available on Windows.".into())
    }
}

#[cfg(windows)]
mod native {
    use std::os::windows::ffi::OsStrExt;
    use std::path::{Component, Path, Prefix};
    use windows::Win32::Foundation::{E_ACCESSDENIED, RPC_E_CHANGED_MODE};
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, CLSCTX_LOCAL_SERVER, COINIT_MULTITHREADED, CoCreateInstance,
        CoInitializeEx, CoUninitialize,
    };
    use windows::Win32::System::Search::{
        CSearchManager, ISearchCrawlScopeManager, ISearchManager,
    };
    use windows::core::{Error, HSTRING, Result as WinResult, w};
    use windows_sys::Win32::Storage::FileSystem::GetDriveTypeW;
    use windows_sys::Win32::System::WindowsProgramming::DRIVE_REMOTE;

    pub(super) fn include_if_needed(
        read: impl Fn() -> WinResult<bool>,
        save_rule: impl FnOnce() -> WinResult<()>,
    ) -> WinResult<bool> {
        if read()? {
            return Ok(true);
        }
        save_rule()?;
        read()
    }

    struct Apartment(bool);

    impl Apartment {
        fn enter() -> WinResult<Self> {
            // SAFETY: initializes this thread. Threads already using another
            // apartment can use that apartment without taking another COM reference.
            let result = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            if result == RPC_E_CHANGED_MODE {
                Ok(Self(false))
            } else {
                result.ok().map(|()| Self(true))
            }
        }
    }

    impl Drop for Apartment {
        fn drop(&mut self) {
            if self.0 {
                // SAFETY: balances exactly one successful CoInitializeEx on this thread.
                unsafe { CoUninitialize() };
            }
        }
    }

    fn service_error(error: Error) -> String {
        if error.code() == E_ACCESSDENIED {
            format!(
                "Windows denied access to its search settings. Open Indexing Options and choose Modify, or ask your administrator. {error}"
            )
        } else {
            format!(
                "Windows Search could not complete the request. Check that the Windows Search service is running. {error}"
            )
        }
    }

    pub(super) fn with_scope<T>(
        folder: &Path,
        action: impl FnOnce(&ISearchCrawlScopeManager, &HSTRING) -> WinResult<T>,
    ) -> Result<T, String> {
        let path = std::path::absolute(folder).map_err(|error| error.to_string())?;
        let (url, drive_root) = folder_location(&path)?;
        // SAFETY: drive_root is a terminated drive root. The system indexer cannot
        // rely on drive letters mapped to a network share in a user session.
        if unsafe { GetDriveTypeW(drive_root.as_ptr()) } == DRIVE_REMOTE {
            return Err("Choose a local folder for Windows Search. FindWiz can search a network folder using its own index.".into());
        }
        if !path.is_dir() {
            return Err(format!(
                "Choose an existing, accessible folder ({})",
                path.display()
            ));
        }
        let _apartment = Apartment::enter().map_err(service_error)?;
        // SAFETY: initialize the documented local Search Manager COM class and
        // use its SystemIndex catalog in the current thread's apartment.
        let scope = unsafe {
            let manager: ISearchManager = CoCreateInstance(
                &CSearchManager,
                None,
                CLSCTX_INPROC_SERVER | CLSCTX_LOCAL_SERVER,
            )
            .map_err(service_error)?;
            manager
                .GetCatalog(w!("SystemIndex"))
                .and_then(|catalog| catalog.GetCrawlScopeManager())
        }
        .map_err(service_error)?;
        action(&scope, &url).map_err(service_error)
    }

    // Crawl scope URLs use decoded DOS paths, including literal spaces. A
    // directory must end in a separator so similarly named siblings stay distinct.
    fn folder_location(path: &Path) -> Result<(HSTRING, [u16; 4]), String> {
        let mut parts = path.components();
        let Some(Component::Prefix(prefix)) = parts.next() else {
            return Err("Choose an absolute Windows drive path.".into());
        };
        let (Prefix::Disk(drive) | Prefix::VerbatimDisk(drive)) = prefix.kind() else {
            return Err("Choose a local drive folder for Windows Search.".into());
        };
        if parts.next() != Some(Component::RootDir) {
            return Err("Choose an absolute Windows drive path.".into());
        }
        let root = [u16::from(drive), b':' as u16, b'\\' as u16, 0];
        let mut url: Vec<u16> = "file:///".encode_utf16().collect();
        url.extend_from_slice(&root[..3]);
        for component in parts {
            let Component::Normal(name) = component else {
                return Err("Choose a folder path without relative components.".into());
            };
            for unit in name.encode_wide() {
                if unit < 32 || [b'*' as u16, b'?' as u16, b':' as u16].contains(&unit) {
                    return Err(
                        "Windows Search requires a folder path without scope patterns or streams."
                            .into(),
                    );
                }
                url.push(unit);
            }
            url.push(b'\\' as u16);
        }
        Ok((HSTRING::from_wide(&url), root))
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::cell::Cell;

        #[test]
        fn include_is_idempotent_and_reports_the_effective_rule_after_saving() {
            let included = Cell::new(false);
            assert!(
                include_if_needed(
                    || Ok(included.get()),
                    || {
                        included.set(true);
                        Ok(())
                    }
                )
                .unwrap()
            );
            assert!(
                include_if_needed(|| Ok(true), || panic!("existing scope was rewritten")).unwrap()
            );
            assert!(!include_if_needed(|| Ok(false), || Ok(())).unwrap());
            assert!(
                include_if_needed(|| Ok(false), || Err(Error::from_hresult(E_ACCESSDENIED)))
                    .is_err()
            );
        }

        #[test]
        fn scope_urls_preserve_decoded_names_and_folder_boundaries() {
            for path in [
                r"C:\Données #1\100% ready",
                r"\\?\C:\Données #1\100% ready\",
            ] {
                assert_eq!(
                    folder_location(Path::new(path))
                        .unwrap()
                        .0
                        .to_string_lossy(),
                    r"file:///C:\Données #1\100% ready\"
                );
            }
            assert_eq!(
                folder_location(Path::new(r"D:\"))
                    .unwrap()
                    .0
                    .to_string_lossy(),
                r"file:///D:\"
            );
        }

        #[test]
        fn invalid_or_remote_scope_inputs_are_refused() {
            for value in [
                r"relative\file",
                r"C:relative",
                r"\\host\share",
                r"\\?\UNC\host\share",
                r"C:\folder\*",
                r"C:\folder:stream",
            ] {
                assert!(folder_location(Path::new(value)).is_err(), "{value}");
            }
        }
    }
}
