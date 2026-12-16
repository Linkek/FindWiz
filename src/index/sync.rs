//! Bring the stored tree in line with a depth-first scan of one root.
//!
//! The scanner reports each entry before the entries inside it. A stack of
//! open folders gives every entry its parent ID. For a folder that already
//! existed, its stored children are loaded once into a name map. Each scanned
//! name removes its match from the map; when the scan leaves the folder, the
//! names still in the map no longer exist and are removed with their subtrees.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use rusqlite::{Connection, params};

use super::engine::Edit;
use super::tree::{self, KIND_FREE};
use super::{ConfiguredRoots, EntryKind, IndexError, RebuildReport, ScanSample, scan_root};

struct Frame {
    path: PathBuf,
    id: u32,
    /// Created during this scan, so it has no stored children to compare.
    fresh: bool,
    existing: Option<HashMap<Box<[u8]>, u32>>,
}

pub(super) struct Sync {
    stack: Vec<Frame>,
}

impl Sync {
    pub(super) fn new(root: &Path, node: u32, fresh: bool) -> Self {
        Self {
            stack: vec![Frame {
                path: root.to_path_buf(),
                id: node,
                fresh,
                existing: None,
            }],
        }
    }

    fn close(edit: &mut Edit<'_>, frame: Frame) {
        if frame.fresh {
            return;
        }
        match frame.existing {
            Some(missing) => {
                edit.remove_many(frame.id, missing.into_values());
            }
            // Nothing below this folder was seen in the scan.
            None => {
                edit.remove_children(frame.id);
            }
        }
    }

    pub(super) fn entry(&mut self, edit: &mut Edit<'_>, path: &Path, kind: EntryKind) {
        let Some(parent) = path.parent() else { return };
        while self.stack.len() > 1 && self.stack.last().unwrap().path != parent {
            let frame = self.stack.pop().unwrap();
            Self::close(edit, frame);
        }
        let frame = self.stack.last_mut().unwrap();
        if frame.path != parent {
            return;
        }
        let Some(name) = path.file_name() else { return };
        let name = tree::name_bytes(name);
        let (id, fresh) = if frame.fresh {
            (edit.insert(frame.id, &name, kind), true)
        } else {
            let existing = frame
                .existing
                .get_or_insert_with(|| edit.child_names(frame.id));
            match existing.remove(&*name) {
                Some(id) => {
                    let old = edit.node(id).map_or(KIND_FREE, |node| node.kind);
                    let was_directory = old == EntryKind::Directory as u8;
                    if old != kind as u8 {
                        if was_directory {
                            edit.remove_children(id);
                        }
                        edit.set_kind(id, kind);
                    }
                    (id, !was_directory)
                }
                None => (edit.insert(frame.id, &name, kind), true),
            }
        };
        if kind == EntryKind::Directory {
            self.stack.push(Frame {
                path: path.to_path_buf(),
                id,
                fresh,
                existing: None,
            });
        }
    }

    /// Close every open folder, the root included.
    pub(super) fn finish(mut self, edit: &mut Edit<'_>) {
        while let Some(frame) = self.stack.pop() {
            Self::close(edit, frame);
        }
    }
}

/// Rescan one stored root and apply the differences in the current transaction.
#[allow(clippy::too_many_arguments)]
pub(super) fn reconcile_root(
    db: &Connection,
    edit: &mut Edit<'_>,
    (id, root): (i64, &Path),
    configured: &ConfiguredRoots,
    cancel: &AtomicBool,
    report: &mut RebuildReport,
    directories: &mut u64,
    visit: &mut dyn FnMut(ScanSample<'_>) -> Result<(), IndexError>,
) -> Result<(), IndexError> {
    let before = report.entries;
    let (node, fresh) = match edit.root_node(id) {
        Some(node) => (node, false),
        None => (edit.insert_root(id), true),
    };
    let mut sync = Sync::new(root, node, fresh);
    scan_root(
        root,
        configured,
        cancel,
        report,
        directories,
        &mut |sample| {
            if let Some(kind) = sample.entry {
                sync.entry(edit, sample.path, kind);
                edit.maybe_spill(db)?;
            }
            visit(sample)
        },
    )?;
    sync.finish(edit);
    db.execute(
        "UPDATE roots SET entry_count=?1 WHERE id=?2 AND entry_count!=?1",
        params![(report.entries - before) as i64, id],
    )?;
    Ok(())
}
