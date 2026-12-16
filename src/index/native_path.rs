use std::io;
use std::path::PathBuf;

use rusqlite::{Error, Row, types::Type};

// Version 3 stored the last separator in the parent, so splitting and joining
// bytes is lossless even for a verbatim Windows path or a non-Unicode name.
#[cfg(test)]
pub(super) fn split(bytes: &[u8]) -> Result<(&[u8], &[u8]), io::Error> {
    #[cfg(unix)]
    let split = bytes.iter().rposition(|&b| b == b'/').map_or(0, |i| i + 1);
    #[cfg(windows)]
    let split = {
        let (pairs, remainder) = bytes.as_chunks::<2>();
        if !remainder.is_empty() {
            return Err(invalid_path());
        }
        pairs
            .iter()
            .rposition(|pair| matches!(u16::from_le_bytes(*pair), 0x2f | 0x5c))
            .map_or(0, |i| (i + 1) * 2)
    };
    Ok(bytes.split_at(split))
}

fn blob<'row>(row: &'row Row<'_>, column: usize) -> rusqlite::Result<&'row [u8]> {
    row.get_ref(column)?
        .as_blob()
        .map_err(|error| Error::FromSqlConversionFailure(column, Type::Blob, Box::new(error)))
}

pub(super) fn read_joined(row: &Row<'_>, leaf: usize, parent: usize) -> rusqlite::Result<PathBuf> {
    decode_path(blob(row, parent)?, blob(row, leaf)?, leaf)
}

pub(super) fn read_path(row: &Row<'_>, column: usize) -> rusqlite::Result<PathBuf> {
    decode_path(&[], blob(row, column)?, column)
}

#[cfg(unix)]
fn decode_path(parent: &[u8], leaf: &[u8], _column: usize) -> rusqlite::Result<PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    Ok(std::ffi::OsString::from_vec([parent, leaf].concat()).into())
}

#[cfg(windows)]
fn decode_path(parent: &[u8], leaf: &[u8], column: usize) -> rusqlite::Result<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    let (parent, parent_rest) = parent.as_chunks::<2>();
    let (leaf, leaf_rest) = leaf.as_chunks::<2>();
    if !parent_rest.is_empty() || !leaf_rest.is_empty() {
        return Err(Error::FromSqlConversionFailure(
            column,
            Type::Blob,
            Box::new(invalid_path()),
        ));
    }
    let wide: Vec<_> = parent
        .iter()
        .chain(leaf)
        .copied()
        .map(u16::from_le_bytes)
        .collect();
    Ok(std::ffi::OsString::from_wide(&wide).into())
}

#[cfg(windows)]
fn invalid_path() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "Invalid stored path")
}
