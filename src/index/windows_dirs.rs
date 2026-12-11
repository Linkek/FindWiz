use std::ffi::OsString;
use std::io;
use std::mem::{offset_of, size_of_val};
use std::os::windows::ffi::OsStringExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Component, Path};

use cap_std::fs::Dir;
use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_NO_MORE_FILES};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FULL_DIR_INFO,
    FileFullDirectoryInfo, FileFullDirectoryRestartInfo, GetFileInformationByHandleEx,
};

use super::{EntryKind, ReadEntry};

pub(super) fn read_entries(dir: &Dir) -> io::Result<impl Iterator<Item = io::Result<ReadEntry>>> {
    // Enumerate the no-follow capability itself. cap-std converts handles to
    // paths for enumeration on Windows and strips the prefix required by UNC.
    let mut entries = DirectoryEntries {
        dir,
        buffer: vec![0_u64; 2048],
        offset: None,
        finished: false,
    };
    entries.load_batch(true)?;
    Ok(entries)
}

struct DirectoryEntries<'a> {
    dir: &'a Dir,
    buffer: Vec<u64>,
    offset: Option<usize>,
    finished: bool,
}

impl DirectoryEntries<'_> {
    fn load_batch(&mut self, restart: bool) -> io::Result<()> {
        let class = if restart {
            FileFullDirectoryRestartInfo
        } else {
            FileFullDirectoryInfo
        };
        let byte_count = size_of_val(self.buffer.as_slice());
        self.buffer.fill(0);
        // SAFETY: dir keeps the handle alive, and the zeroed output buffer is
        // writable, eight-byte aligned, and as large as the specified count.
        let result = unsafe {
            GetFileInformationByHandleEx(
                self.dir.as_raw_handle(),
                class,
                self.buffer.as_mut_ptr().cast(),
                byte_count as u32,
            )
        };
        if result == 0 {
            let error = io::Error::last_os_error();
            let code = error.raw_os_error().map(|code| code as u32);
            if code == Some(ERROR_NO_MORE_FILES) || (restart && code == Some(ERROR_FILE_NOT_FOUND))
            {
                self.finished = true;
                return Ok(());
            }
            return Err(error);
        }
        self.offset = Some(0);
        Ok(())
    }

    fn pull(&mut self) -> io::Result<Option<ReadEntry>> {
        while !self.finished {
            if self.offset.is_none() {
                self.load_batch(false)?;
            }
            if let Some(offset) = self.offset {
                // SAFETY: the initialized allocation is valid at byte alignment.
                let bytes = unsafe {
                    std::slice::from_raw_parts(
                        self.buffer.as_ptr().cast::<u8>(),
                        size_of_val(self.buffer.as_slice()),
                    )
                };
                let (next, name, kind) = parse_record(&bytes[offset..])?;
                self.offset = next.map(|next| offset + next);
                if name != "." && name != ".." {
                    let mut components = Path::new(&name).components();
                    if components.next() != Some(Component::Normal(&name))
                        || components.next().is_some()
                    {
                        return Err(invalid_record());
                    }
                    return Ok(Some(ReadEntry {
                        name,
                        kind: Ok(kind),
                    }));
                }
            }
        }
        Ok(None)
    }
}

impl Iterator for DirectoryEntries<'_> {
    type Item = io::Result<ReadEntry>;

    fn next(&mut self) -> Option<Self::Item> {
        match self.pull() {
            Ok(entry) => entry.map(Ok),
            Err(error) => {
                self.finished = true;
                Some(Err(error))
            }
        }
    }
}

fn invalid_record() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "Invalid directory record from Windows",
    )
}

fn parse_record(bytes: &[u8]) -> io::Result<(Option<usize>, OsString, EntryKind)> {
    type Record = FILE_FULL_DIR_INFO;
    const NAME: usize = offset_of!(Record, FileName);
    if bytes.len() < NAME {
        return Err(invalid_record());
    }
    let field = |at| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
    let next = field(offset_of!(Record, NextEntryOffset)) as usize;
    let length = field(offset_of!(Record, FileNameLength)) as usize;
    let end = NAME.checked_add(length).ok_or_else(invalid_record)?;
    if length == 0
        || !length.is_multiple_of(2)
        || end > bytes.len()
        || (next != 0 && (next < end || next >= bytes.len() || !next.is_multiple_of(8)))
    {
        return Err(invalid_record());
    }
    // SAFETY: all u16 bit patterns are valid, including unpaired surrogates.
    let (leading, name, trailing) = unsafe { bytes[NAME..end].align_to::<u16>() };
    if !leading.is_empty() || !trailing.is_empty() {
        return Err(invalid_record());
    }
    let attributes = field(offset_of!(Record, FileAttributes));
    let directory = attributes & FILE_ATTRIBUTE_DIRECTORY != 0;
    // FileFullDirectoryInformation stores the reparse tag in EaSize.
    let surrogate = field(offset_of!(Record, EaSize)) & 0x2000_0000 != 0;
    let kind = if attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 && (directory || surrogate) {
        EntryKind::Symlink
    } else if directory {
        EntryKind::Directory
    } else {
        EntryKind::File
    };
    Ok(((next != 0).then_some(next), OsString::from_wide(name), kind))
}
