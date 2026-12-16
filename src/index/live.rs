use super::engine::Edit;
use super::sync::Sync;
use super::{
    ConfiguredRoots, EntryKind, Index, IndexError, RebuildReport, ScanSample, check_cancel,
    normalized_roots, path_bytes, rebuild_snapshot, scan_root,
};
use rusqlite::{Connection, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

const FIRST_BATCH: usize = 64;
const MAX_BATCH: usize = 2048;
const UPDATE_INTERVAL: Duration = Duration::from_millis(150);

// Additive to the original database schema. The absence of this row denotes
// a database from before incremental builds, or one without a build yet.
pub(super) const SCAN_STATE_SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS scan_state (
        id INTEGER PRIMARY KEY CHECK(id=1),
        generation INTEGER NOT NULL,
        incomplete INTEGER NOT NULL
    );";

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct IndexProgress {
    pub entries: u64,
    pub directories: u64,
    pub skipped: u64,
    #[serde(with = "crate::native_paths::optional")]
    pub current_path: Option<PathBuf>,
    /// Readers can now query newly committed entries.
    pub visible: bool,
}

impl Index {
    /// Publish the first scan in searchable batches. Replacements commit atomically.
    /// If an initial scan stops, the next scan replaces its incomplete snapshot.
    pub fn rebuild_live(
        &mut self,
        roots: &[PathBuf],
        cancel: &AtomicBool,
        mut progress: impl FnMut(IndexProgress),
    ) -> Result<RebuildReport, IndexError> {
        check_cancel(cancel)?;
        let (roots, mut configured) = normalized_roots(roots, cancel)?;
        configured.ignore(&self.excluded);
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let tree = self.tree.get_mut();
        tree.refresh(&tx)?;
        let mut edit = Edit::new(tree);
        let has_complete_snapshot = !incomplete(&tx)?
            && tx.query_row("SELECT EXISTS(SELECT 1 FROM roots)", [], |row| row.get(0))?;
        if has_complete_snapshot || roots.is_empty() {
            let mut last_update = None;
            let mut directories = 0;
            let report =
                rebuild_snapshot(&tx, &mut edit, &roots, &configured, cancel, &mut |sample| {
                    directories = sample.directories;
                    if last_update.is_none_or(|last: Instant| last.elapsed() >= UPDATE_INTERVAL) {
                        last_update = Some(Instant::now());
                        progress_at(&mut progress, &sample, false);
                    }
                    Ok(())
                })?;
            complete_scan(&tx)?;
            check_cancel(cancel)?;
            edit.flush(&tx)?;
            tx.commit()?;
            edit.install(&self.db)?;
            self.reclaim_wal();
            finish_progress(&mut progress, &report, directories);
            return Ok(report);
        }

        let generation = tx.query_row(
            "INSERT INTO scan_state(id, generation, incomplete) VALUES(1, 1, 1)
             ON CONFLICT(id) DO UPDATE SET generation=generation+1, incomplete=1
             RETURNING generation",
            [],
            |row| row.get::<_, i64>(0),
        )?;
        edit.clear(&tx)?;
        let mut ids = Vec::with_capacity(roots.len());
        for root in &roots {
            tx.execute("INSERT INTO roots(path) VALUES(?1)", [path_bytes(root)])?;
            let id = tx.last_insert_rowid();
            ids.push((id, edit.insert_root(id)));
        }
        check_cancel(cancel)?;
        edit.flush(&tx)?;
        tx.commit()?;
        edit.install(&self.db)?;
        self.scan_live(
            roots.iter().zip(ids),
            &configured,
            cancel,
            generation,
            &mut progress,
        )
    }

    fn scan_live<'a>(
        &mut self,
        roots: impl ExactSizeIterator<Item = (&'a PathBuf, (i64, u32))>,
        configured: &ConfiguredRoots,
        cancel: &AtomicBool,
        generation: i64,
        progress: &mut dyn FnMut(IndexProgress),
    ) -> Result<RebuildReport, IndexError> {
        let mut report = RebuildReport {
            roots: roots.len(),
            ..Default::default()
        };
        let mut directories = 0;
        let mut batch = Vec::with_capacity(MAX_BATCH);
        let mut committed = 0;
        let mut last_update = None;
        for (root, (id, node)) in roots {
            let mut sync = Sync::new(root, node, true);
            scan_root(
                root,
                configured,
                cancel,
                &mut report,
                &mut directories,
                &mut |sample| {
                    if let Some(kind) = sample.entry {
                        batch.push((sample.path.to_owned(), kind));
                    }
                    let elapsed =
                        last_update.is_none_or(|last: Instant| last.elapsed() >= UPDATE_INTERVAL);
                    let capacity = if committed == 0 {
                        FIRST_BATCH
                    } else {
                        MAX_BATCH
                    };
                    let visible = !batch.is_empty() && (batch.len() >= capacity || elapsed);
                    if visible {
                        self.commit_batch(generation, id, &mut sync, &batch, cancel)?;
                        committed += batch.len();
                        batch.clear();
                    }
                    if visible || elapsed {
                        last_update = Some(Instant::now());
                        progress_at(progress, &sample, visible);
                    }
                    Ok(())
                },
            )?;
            if !batch.is_empty() {
                self.commit_batch(generation, id, &mut sync, &batch, cancel)?;
                committed += batch.len();
                batch.clear();
                last_update = Some(Instant::now());
                progress(IndexProgress {
                    entries: report.entries,
                    directories,
                    skipped: report.skipped,
                    current_path: Some(root.clone()),
                    visible: true,
                });
            }
        }
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        verify_generation(&tx, generation)?;
        complete_scan(&tx)?;
        check_cancel(cancel)?;
        tx.commit()?;
        self.reclaim_wal();
        finish_progress(progress, &report, directories);
        Ok(report)
    }

    fn commit_batch(
        &mut self,
        generation: i64,
        root: i64,
        sync: &mut Sync,
        entries: &[(PathBuf, EntryKind)],
        cancel: &AtomicBool,
    ) -> Result<(), IndexError> {
        check_cancel(cancel)?;
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        verify_generation(&tx, generation)?;
        let tree = self.tree.get_mut();
        tree.refresh(&tx)?;
        let mut edit = Edit::new(tree);
        for (path, kind) in entries {
            check_cancel(cancel)?;
            sync.entry(&mut edit, path, *kind);
        }
        tx.execute(
            "UPDATE roots SET entry_count=entry_count+?1 WHERE id=?2",
            params![entries.len() as i64, root],
        )?;
        check_cancel(cancel)?;
        edit.flush(&tx)?;
        tx.commit()?;
        edit.install(&self.db)?;
        Ok(())
    }
}

fn progress_at(progress: &mut dyn FnMut(IndexProgress), sample: &ScanSample<'_>, visible: bool) {
    progress(IndexProgress {
        entries: sample.report.entries,
        directories: sample.directories,
        skipped: sample.report.skipped,
        current_path: Some(sample.path.to_owned()),
        visible,
    });
}

fn finish_progress(
    progress: &mut dyn FnMut(IndexProgress),
    report: &RebuildReport,
    directories: u64,
) {
    progress(IndexProgress {
        entries: report.entries,
        directories,
        skipped: report.skipped,
        current_path: None,
        visible: true,
    });
}

fn verify_generation(db: &Connection, generation: i64) -> Result<(), IndexError> {
    let active = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM scan_state WHERE generation=?1 AND incomplete=1)",
        [generation],
        |row| row.get::<_, bool>(0),
    )?;
    if active {
        Ok(())
    } else {
        Err(IndexError::Superseded)
    }
}

fn incomplete(db: &Connection) -> Result<bool, IndexError> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM scan_state WHERE incomplete=1)",
        [],
        |row| row.get(0),
    )?)
}

pub(super) fn require_complete(db: &Connection) -> Result<(), IndexError> {
    if incomplete(db)? {
        Err(IndexError::IncompleteIndex)
    } else {
        Ok(())
    }
}

pub(super) fn complete_scan(db: &Connection) -> Result<(), IndexError> {
    db.execute("UPDATE scan_state SET incomplete=0 WHERE incomplete=1", [])?;
    Ok(())
}
