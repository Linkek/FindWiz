//! In-memory view of the stored tree, search, and transactional edits.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex, Weak};
use std::time::Instant;

use memchr::memmem::Finder;
use rusqlite::{Connection, params};

use super::query::{Driver, Query, Test};
use super::tree::{
    self, Columns, KIND_FREE, KIND_ROOT, NameCache, Node, SLOTS, Segment, first_id, segment_of,
    slot_of,
};
use super::{EntryKind, IndexError, SearchHit, read_path};

pub(super) const SCHEMA: &str = "
    CREATE TABLE roots (
        id INTEGER PRIMARY KEY,
        path BLOB NOT NULL UNIQUE,
        entry_count INTEGER NOT NULL DEFAULT 0
    );
    CREATE TABLE segments (
        id INTEGER PRIMARY KEY,
        version INTEGER NOT NULL,
        data BLOB NOT NULL
    );
    CREATE TABLE segment_clock (
        id INTEGER PRIMARY KEY CHECK(id=1),
        value INTEGER NOT NULL,
        instance INTEGER NOT NULL
    );
";

/// Create the clock row with an identity that tells this database file apart
/// from another one later created at the same path.
pub(super) fn start_clock(db: &Connection) -> rusqlite::Result<()> {
    use std::hash::{BuildHasher, Hasher};
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    hasher.write_u128(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |time| time.as_nanos()),
    );
    hasher.write_u32(std::process::id());
    db.execute(
        "INSERT INTO segment_clock(id, value, instance) VALUES(1, 0, ?1)",
        [hasher.finish() as i64],
    )?;
    Ok(())
}

/// Size and date filters read file metadata at search time. Beyond this many
/// candidates the search asks for a narrower query instead of stalling.
const MAX_METADATA_CHECKS: usize = 100_000;
/// Spill edited segments into the transaction once this many are pending.
const MAX_DIRTY_SEGMENTS: usize = 64;
const MAX_DEPTH: usize = 4096;

/// An immutable snapshot of committed segments. Index handles on the same
/// database file in one process share the latest snapshot, so the desktop
/// app keeps one copy in memory for its search and its background writer.
#[derive(Clone, Default)]
pub(super) struct View {
    segments: Vec<Option<Arc<Segment>>>,
    roots: HashMap<u32, PathBuf>,
    root_nodes: HashMap<u32, u32>,
    /// `segment_clock` when this snapshot was read or written.
    clock: i64,
    instance: Option<i64>,
}

impl View {
    fn rebuild_root_nodes(&mut self) {
        self.root_nodes.clear();
        for (index, segment) in self.segments.iter().enumerate() {
            let Some(segment) = segment else { continue };
            for (slot, &kind) in segment.kinds.iter().enumerate() {
                if kind == KIND_ROOT {
                    self.root_nodes
                        .insert(segment.parents[slot], first_id(index as u32) + slot as u32);
                }
            }
        }
    }
}

/// Lookup tables a writer builds from a view, handed between successive
/// writers on the same database so a new handle need not rebuild them.
struct WriterState {
    clock: i64,
    instance: Option<i64>,
    children: HashMap<u32, Vec<u32>>,
    free: Vec<u32>,
    next: u32,
}

#[derive(Default)]
struct Slot {
    view: Arc<View>,
    writer: Option<WriterState>,
}

type Shared = Arc<Mutex<Slot>>;

static SHARED_VIEWS: LazyLock<Mutex<HashMap<PathBuf, Weak<Mutex<Slot>>>>> =
    LazyLock::new(Default::default);

fn shared_view(database: &Path) -> Shared {
    let mut views = SHARED_VIEWS
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    views.retain(|_, view| view.strong_count() > 0);
    if let Some(view) = views.get(database).and_then(Weak::upgrade) {
        return view;
    }
    let view: Shared = Arc::default();
    views.insert(database.to_path_buf(), Arc::downgrade(&view));
    view
}

fn lock(shared: &Shared) -> std::sync::MutexGuard<'_, Slot> {
    shared.lock().unwrap_or_else(|error| error.into_inner())
}

/// Keeps the in-memory tree of a database loaded after its handles close.
#[derive(Clone)]
pub struct MemoryPin(#[allow(dead_code)] Shared);

impl Drop for Tree {
    fn drop(&mut self) {
        let (Some(shared), Some(children), Some(free)) =
            (&self.shared, self.children.take(), self.free.take())
        else {
            return;
        };
        if self.writer_clock == self.view.clock {
            lock(shared).writer = Some(WriterState {
                clock: self.writer_clock,
                instance: self.view.instance,
                children,
                free,
                next: self.next,
            });
        }
    }
}

#[derive(Default)]
pub(super) struct Tree {
    view: Arc<View>,
    shared: Option<Shared>,
    loaded: bool,
    names: Option<NameCache>,
    // Writer state, built on demand from the view and valid for `writer_clock`.
    children: Option<HashMap<u32, Vec<u32>>>,
    free: Option<Vec<u32>>,
    next: u32,
    writer_clock: i64,
}

fn kind_code(kind: EntryKind) -> u8 {
    kind as u8
}

fn entry_kind(code: u8) -> EntryKind {
    match code {
        0 => EntryKind::File,
        1 => EntryKind::Directory,
        2 => EntryKind::Symlink,
        _ => EntryKind::Other,
    }
}

fn threads() -> usize {
    std::thread::available_parallelism().map_or(1, |n| n.get().min(16))
}

/// Run `work` over `items` on several threads and keep the input order.
fn parallel_map<T: Sync, R: Send>(items: &[T], work: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let threads = threads();
    if items.len() < 8 || threads == 1 {
        return items.iter().map(&work).collect();
    }
    let chunk = items.len().div_ceil(threads);
    std::thread::scope(|scope| {
        let handles: Vec<_> = items
            .chunks(chunk)
            .map(|part| scope.spawn(|| part.iter().map(&work).collect::<Vec<_>>()))
            .collect();
        handles
            .into_iter()
            .flat_map(|handle| handle.join().expect("search worker panicked"))
            .collect()
    })
}

struct Candidate {
    class: u8,
    id: u32,
}

impl Tree {
    /// A tree that shares its snapshot with other handles on `database`.
    pub(super) fn for_database(database: &Path) -> Self {
        let shared = (database != Path::new(":memory:")).then(|| shared_view(database));
        let mut tree = Self::default();
        tree.shared = shared;
        tree
    }

    fn segment(&self, id: u32) -> Option<&Segment> {
        self.view.segments.get(segment_of(id) as usize)?.as_deref()
    }

    fn kind(&self, id: u32) -> Option<u8> {
        let segment = self.segment(id)?;
        segment.kinds.get(slot_of(id)).copied()
    }

    fn parent(&self, id: u32) -> Option<u32> {
        let segment = self.segment(id)?;
        segment.parents.get(slot_of(id)).copied()
    }

    fn columns(&mut self, segment: u32) -> Option<Arc<Columns>> {
        let current = self.view.segments.get(segment as usize)?.as_deref()?;
        let names = self.names.get_or_insert_with(|| NameCache::new(512));
        names.get(segment, current)
    }

    fn key_ref(&self, id: u32) -> &[u8] {
        self.segment(id)
            .map_or(&[], |segment| segment.key(slot_of(id)))
    }

    fn reset_writer_state(&mut self) {
        self.children = None;
        self.free = None;
    }

    /// Heap bytes held by the loaded segments, for benchmarks.
    #[cfg(test)]
    pub(super) fn memory_bytes(&self) -> usize {
        self.view
            .segments
            .iter()
            .flatten()
            .map(|segment| {
                segment.packed.len()
                    + segment.kinds.len()
                    + segment.parents.len() * 4
                    + segment.folded.len()
                    + segment.starts.len() * 4
            })
            .sum()
    }

    pub(super) fn pin(&self) -> Option<MemoryPin> {
        self.shared.clone().map(MemoryPin)
    }

    fn publish(&mut self, view: Arc<View>) {
        if let Some(shared) = &self.shared {
            let mut slot = lock(shared);
            if slot.view.instance != view.instance || slot.view.clock < view.clock {
                slot.view = Arc::clone(&view);
                slot.writer = None;
            }
        }
        if view.clock != self.writer_clock {
            self.reset_writer_state();
        }
        self.view = view;
        self.loaded = true;
    }

    /// Bring the view up to date with the committed database. Call inside a
    /// transaction so roots and segments come from one snapshot.
    pub(super) fn refresh(&mut self, db: &Connection) -> Result<(), IndexError> {
        let (clock, instance): (i64, i64) =
            db.query_row("SELECT value, instance FROM segment_clock", [], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })?;
        let instance = Some(instance);
        let mut base = match &self.shared {
            Some(shared) => Arc::clone(&lock(shared).view),
            None => Arc::clone(&self.view),
        };
        if base.instance == instance && base.clock >= clock {
            if !Arc::ptr_eq(&base, &self.view) {
                self.publish(base);
            }
            return Ok(());
        }
        if base.instance != instance {
            base = Arc::default();
        }
        let mut roots = HashMap::new();
        {
            let mut statement = db.prepare_cached("SELECT id, path FROM roots")?;
            let mut rows = statement.query([])?;
            while let Some(row) = rows.next()? {
                roots.insert(row.get::<_, u32>(0)?, read_path(row, 1)?);
            }
        }
        let mut stored = Vec::new();
        {
            let mut statement =
                db.prepare_cached("SELECT id, version FROM segments ORDER BY id")?;
            let mut rows = statement.query([])?;
            while let Some(row) = rows.next()? {
                stored.push((row.get::<_, u32>(0)?, row.get::<_, i64>(1)?));
            }
        }
        let current = |id: u32, version: i64| {
            base.segments
                .get(id as usize)
                .and_then(Option::as_ref)
                .filter(|segment| segment.version == version)
        };
        let mut packed = Vec::new();
        {
            let mut statement =
                db.prepare_cached("SELECT version, data FROM segments WHERE id=?1")?;
            for &(id, version) in &stored {
                if current(id, version).is_none() {
                    let (version, data) = statement.query_row([id], |row| {
                        Ok((row.get::<_, i64>(0)?, row.get::<_, Vec<u8>>(1)?))
                    })?;
                    packed.push((id, version, Arc::<[u8]>::from(data)));
                }
            }
        }
        let built = parallel_map(&packed, |(id, version, data)| {
            tree::decode(*id, data)
                .map(|columns| Arc::new(Segment::build(*version, Arc::clone(data), &columns)))
        });
        let length = stored.last().map_or(0, |&(id, _)| id as usize + 1);
        let mut segments: Vec<Option<Arc<Segment>>> = vec![None; length];
        for &(id, version) in &stored {
            segments[id as usize] = current(id, version).cloned();
        }
        for ((id, _, _), segment) in packed.iter().zip(built) {
            segments[*id as usize] = Some(segment.ok_or_else(|| {
                IndexError::Database(rusqlite::Error::InvalidColumnType(
                    0,
                    "segment data".into(),
                    rusqlite::types::Type::Blob,
                ))
            })?);
        }
        let mut view = View {
            segments,
            roots,
            root_nodes: HashMap::new(),
            clock,
            instance,
        };
        view.rebuild_root_nodes();
        self.publish(Arc::new(view));
        Ok(())
    }

    pub(super) fn root_node(&self, root: i64) -> Option<u32> {
        self.view
            .root_nodes
            .get(&u32::try_from(root).ok()?)
            .copied()
    }

    /// The native path of an entry, using `memo` for folders.
    fn path_of(&mut self, id: u32, memo: &mut HashMap<u32, PathBuf>) -> Option<PathBuf> {
        let mut chain = Vec::new();
        let mut current = id;
        let base = loop {
            if let Some(path) = memo.get(&current) {
                break path.clone();
            }
            match self.kind(current)? {
                KIND_FREE => return None,
                KIND_ROOT => break self.view.roots.get(&self.parent(current)?)?.clone(),
                _ => {}
            }
            chain.push(current);
            if chain.len() > MAX_DEPTH {
                return None;
            }
            current = self.parent(current)?;
        };
        let mut path = base;
        for &node in chain.iter().rev() {
            let columns = self.columns(segment_of(node))?;
            path.push(tree::name_os(columns.name(slot_of(node))));
            if self.kind(node) == Some(EntryKind::Directory as u8) {
                memo.insert(node, path.clone());
            }
        }
        Some(path)
    }

    fn original_name(&mut self, id: u32) -> Option<Vec<u8>> {
        let columns = self.columns(segment_of(id))?;
        Some(columns.name(slot_of(id)).to_vec())
    }

    pub(super) fn contains_path(&mut self, path: &Path) -> bool {
        let Some(name) = path.file_name() else {
            return false;
        };
        let mut pattern = vec![0];
        pattern.extend_from_slice(tree::fold(&tree::name_bytes(name)).as_bytes());
        pattern.push(0);
        let finder = Finder::new(&pattern);
        let mut candidates = Vec::new();
        for (index, segment) in self.view.segments.iter().enumerate() {
            let Some(segment) = segment else { continue };
            for offset in finder.find_iter(&segment.folded) {
                let slot = segment.slot_at(offset + 1);
                candidates.push(first_id(index as u32) + slot as u32);
            }
        }
        let mut memo = HashMap::new();
        candidates
            .into_iter()
            .any(|id| self.path_of(id, &mut memo).as_deref() == Some(path))
    }

    pub(super) fn search(
        &mut self,
        query: &Query,
        limit: usize,
        cancel: &AtomicBool,
        deadline: Option<Instant>,
    ) -> Result<Vec<SearchHit>, IndexError> {
        if query.is_empty() || limit == 0 {
            return Ok(Vec::new());
        }
        let stop = || {
            cancel.load(Ordering::Relaxed)
                || deadline.is_some_and(|deadline| Instant::now() >= deadline)
        };
        let details = query.needs_details();
        let rank = query.rank.as_deref();
        // Without later filters, the first `limit` unranked matches in ID
        // order are enough. Ranked classes are always collected in full.
        let cap = if details { usize::MAX } else { limit };
        let prefix = rank.map(|rank| {
            let mut pattern = vec![0];
            pattern.extend_from_slice(rank);
            Finder::new(&pattern).into_owned()
        });
        let literal = match &query.driver {
            Driver::Literal(text) => Some(Finder::new(text).into_owned()),
            _ => None,
        };
        let view = Arc::clone(&self.view);
        let indexed: Vec<(u32, &Segment)> = view
            .segments
            .iter()
            .enumerate()
            .filter_map(|(index, segment)| Some((index as u32, segment.as_deref()?)))
            .collect();
        let scan = Scan {
            query,
            rank,
            cap,
            prefix: prefix.as_ref(),
            literal: literal.as_ref(),
        };
        let results = parallel_map(&indexed, |&(index, segment)| {
            (!stop()).then(|| scan.segment(first_id(index), segment))
        });
        let mut ranked = Vec::new();
        let mut unranked = Vec::new();
        for result in results {
            let Some(found) = result else {
                return Err(if cancel.load(Ordering::Relaxed) {
                    IndexError::Cancelled
                } else {
                    IndexError::TimedOut
                });
            };
            for candidate in found {
                if candidate.class < 2 {
                    ranked.push(candidate);
                } else if unranked.len() < cap {
                    unranked.push(candidate);
                }
            }
        }
        {
            let view: &Tree = self;
            let order = |a: &Candidate, b: &Candidate| {
                (a.class, view.key_ref(a.id), a.id).cmp(&(b.class, view.key_ref(b.id), b.id))
            };
            if !details && ranked.len() > limit {
                ranked.select_nth_unstable_by(limit, order);
                ranked.truncate(limit);
            }
            ranked.sort_unstable_by(order);
        }
        if stop() {
            return Err(if cancel.load(Ordering::Relaxed) {
                IndexError::Cancelled
            } else {
                IndexError::TimedOut
            });
        }
        let mut memo = HashMap::new();
        let mut hits = Vec::with_capacity(limit.min(256));
        let mut metadata_checks = 0;
        for (index, candidate) in ranked.into_iter().chain(unranked).enumerate() {
            if hits.len() == limit {
                break;
            }
            if index % 256 == 0 && stop() {
                return Err(if cancel.load(Ordering::Relaxed) {
                    IndexError::Cancelled
                } else {
                    IndexError::TimedOut
                });
            }
            let Some(path) = self.path_of(candidate.id, &mut memo) else {
                continue;
            };
            let kind = self.kind(candidate.id).map_or(EntryKind::Other, entry_kind);
            if details {
                if query.needs_metadata() {
                    metadata_checks += 1;
                    if metadata_checks > MAX_METADATA_CHECKS {
                        return Err(IndexError::Query(
                            "Size and date filters check files on disk. Add a name or folder term to narrow the search, for example *.mkv size:>1gb".into(),
                        ));
                    }
                }
                if !self.check_details(query, candidate.id, &path) {
                    continue;
                }
            }
            hits.push(SearchHit { path, kind });
        }
        Ok(hits)
    }

    fn check_details(&mut self, query: &Query, id: u32, path: &Path) -> bool {
        let mut name = None;
        let mut folded_path = None;
        let mut metadata = None;
        for group in &query.groups {
            let mut any = false;
            for term in group {
                let result = match &term.test {
                    Test::Name(matcher) => {
                        let key = self
                            .segment(id)
                            .map(|segment| segment.key(slot_of(id)).to_vec());
                        key.is_some_and(|key| matcher.is_match(&key))
                    }
                    Test::Kind(_) => {
                        let is_dir = self.kind(id) == Some(EntryKind::Directory as u8);
                        query_kind_matches(&term.test, is_dir)
                    }
                    Test::CaseName(matcher, exact) => {
                        let key = self
                            .segment(id)
                            .map(|segment| segment.key(slot_of(id)).to_vec());
                        key.is_some_and(|key| matcher.is_match(&key)) && {
                            let original = name
                                .get_or_insert_with(|| self.original_name(id).unwrap_or_default());
                            exact.is_match(original)
                        }
                    }
                    Test::Path(matcher) => {
                        let folded = folded_path
                            .get_or_insert_with(|| super::search_key(&path.to_string_lossy()));
                        matcher.is_match(folded.as_bytes())
                    }
                    Test::CasePath(matcher, exact) => {
                        let folded = folded_path
                            .get_or_insert_with(|| super::search_key(&path.to_string_lossy()));
                        matcher.is_match(folded.as_bytes())
                            && exact.is_match(path.to_string_lossy().as_bytes())
                    }
                    Test::Size(bounds) => {
                        let info =
                            metadata.get_or_insert_with(|| std::fs::symlink_metadata(path).ok());
                        info.as_ref().is_some_and(|info| {
                            !info.is_dir()
                                && bounds.contains(i64::try_from(info.len()).unwrap_or(i64::MAX))
                        })
                    }
                    Test::Modified(bounds) => {
                        let info =
                            metadata.get_or_insert_with(|| std::fs::symlink_metadata(path).ok());
                        info.as_ref()
                            .and_then(|info| info.modified().ok())
                            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                            .is_some_and(|time| bounds.contains(time.as_secs() as i64))
                    }
                };
                if result != term.negated {
                    any = true;
                    break;
                }
            }
            if !any {
                return false;
            }
        }
        true
    }
}

struct Scan<'q> {
    query: &'q Query,
    rank: Option<&'q [u8]>,
    cap: usize,
    prefix: Option<&'q Finder<'static>>,
    literal: Option<&'q Finder<'static>>,
}

impl Scan<'_> {
    fn classify(&self, key: &[u8]) -> u8 {
        match self.rank {
            Some(rank) if key == rank => 0,
            Some(rank) if key.starts_with(rank) => 1,
            _ => 2,
        }
    }

    fn accept(&self, segment: &Segment, slot: usize) -> bool {
        let kind = segment.kinds[slot];
        kind != KIND_FREE
            && kind != KIND_ROOT
            && self
                .query
                .quick_match(segment.key(slot), kind == EntryKind::Directory as u8)
    }

    /// Candidates of one segment in ID order. Names that rank first are all
    /// collected; at most `cap` other matches are kept.
    fn segment(&self, base: u32, segment: &Segment) -> Vec<Candidate> {
        let mut found = Vec::new();
        let mut unranked = 0;
        let buffer = &segment.folded;
        let ranked_by_driver = matches!(
            (&self.query.driver, self.rank),
            (Driver::Literal(text), Some(rank)) if text.as_slice() == rank
        );
        if ranked_by_driver && let Some(prefix) = self.prefix {
            for offset in prefix.find_iter(buffer) {
                let slot = segment.slot_at(offset + 1);
                if self.accept(segment, slot) {
                    let class = self.classify(segment.key(slot));
                    found.push(Candidate {
                        class,
                        id: base + slot as u32,
                    });
                }
            }
        }
        // Once the ranked names are known, the rest can stop at the cap.
        let early_stop = self.rank.is_none() || ranked_by_driver;
        let mut at = 1;
        while !(early_stop && unranked >= self.cap) {
            let start = match (&self.query.driver, self.literal) {
                (Driver::Literal(_), Some(finder)) => match finder.find(&buffer[at..]) {
                    Some(offset) => at + offset,
                    None => break,
                },
                (Driver::Regex(regex), _) => match regex.find_at(buffer, at) {
                    Some(found) => found.start(),
                    None => break,
                },
                _ => at,
            };
            let slot = segment.slot_at(start);
            if slot >= segment.len() {
                break;
            }
            let class = self.classify(segment.key(slot));
            let already_ranked = ranked_by_driver && class < 2;
            if !already_ranked && self.accept(segment, slot) {
                if class == 2 {
                    unranked += 1;
                }
                found.push(Candidate {
                    class,
                    id: base + slot as u32,
                });
            }
            at = segment.starts[slot + 1] as usize;
        }
        // Only the best `cap` ranked names of a segment can reach the results.
        let ranked = found.iter().filter(|candidate| candidate.class < 2).count();
        if ranked > self.cap {
            let (mut best, rest): (Vec<_>, Vec<_>) =
                found.into_iter().partition(|candidate| candidate.class < 2);
            let order = |a: &Candidate, b: &Candidate| {
                let key = |candidate: &Candidate| segment.key((candidate.id - base) as usize);
                (a.class, key(a), a.id).cmp(&(b.class, key(b), b.id))
            };
            best.select_nth_unstable_by(self.cap, order);
            best.truncate(self.cap);
            best.extend(rest);
            found = best;
        }
        found
    }
}

fn query_kind_matches(test: &Test, is_dir: bool) -> bool {
    match test {
        Test::Kind(super::query::KindFilter::Files) => !is_dir,
        Test::Kind(super::query::KindFilter::Folders) => is_dir,
        _ => true,
    }
}

/// A segment written in the current transaction, installed after commit.
struct Written {
    version: i64,
    packed: Arc<[u8]>,
}

/// Changes to the tree inside one SQLite transaction. Dropping an edit
/// without `install` discards the writer state, which is rebuilt on demand.
pub(super) struct Edit<'t> {
    tree: &'t mut Tree,
    dirty: BTreeMap<u32, Vec<Node>>,
    written: BTreeMap<u32, Written>,
    reset: bool,
    clock: Option<i64>,
    installed: bool,
}

impl Drop for Edit<'_> {
    fn drop(&mut self) {
        if !self.installed {
            self.tree.reset_writer_state();
        }
    }
}

impl<'t> Edit<'t> {
    pub(super) fn new(tree: &'t mut Tree) -> Self {
        Self {
            tree,
            dirty: BTreeMap::new(),
            written: BTreeMap::new(),
            reset: false,
            clock: None,
            installed: false,
        }
    }

    /// Remove every entry and root. IDs start again from zero.
    pub(super) fn clear(&mut self, db: &Connection) -> Result<(), IndexError> {
        db.execute_batch("DELETE FROM segments; DELETE FROM roots;")?;
        self.next_version(db)?;
        self.reset = true;
        self.dirty.clear();
        self.written.clear();
        self.tree.children = Some(HashMap::new());
        self.tree.free = Some(Vec::new());
        self.tree.next = 0;
        Ok(())
    }

    fn ensure_writer_state(&mut self) {
        if self.tree.children.is_some() && self.tree.free.is_some() {
            return;
        }
        let handed_over = match (&self.tree.shared, self.reset) {
            (Some(shared), false) => lock(shared).writer.take().filter(|state| {
                state.clock == self.tree.view.clock && state.instance == self.tree.view.instance
            }),
            _ => None,
        };
        if let Some(state) = handed_over {
            self.tree.children = Some(state.children);
            self.tree.free = Some(state.free);
            self.tree.next = state.next;
            self.tree.writer_clock = state.clock;
            return;
        }
        let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
        let mut free = Vec::new();
        let mut next = 0;
        let last = if self.reset {
            None
        } else {
            self.tree.view.segments.iter().rposition(Option::is_some)
        };
        if let Some(last) = last {
            for (index, segment) in self.tree.view.segments[..=last].iter().enumerate() {
                let base = first_id(index as u32);
                let Some(segment) = segment else {
                    free.extend(base..base + SLOTS as u32);
                    continue;
                };
                for (slot, &kind) in segment.kinds.iter().enumerate() {
                    let id = base + slot as u32;
                    match kind {
                        KIND_FREE => free.push(id),
                        KIND_ROOT => {}
                        _ => children.entry(segment.parents[slot]).or_default().push(id),
                    }
                }
                let used = base + segment.len() as u32;
                if index < last {
                    free.extend(used..base + SLOTS as u32);
                } else {
                    next = used;
                }
            }
        }
        free.sort_unstable_by(|a, b| b.cmp(a));
        self.tree.writer_clock = self.tree.view.clock;
        self.tree.children = Some(children);
        self.tree.free = Some(free);
        self.tree.next = next;
    }

    fn load(&mut self, segment: u32) -> &mut Vec<Node> {
        if !self.dirty.contains_key(&segment) {
            let nodes = if let Some(written) = self.written.get(&segment) {
                tree::decode(segment, &written.packed).map(|columns| columns.nodes())
            } else if self.reset {
                None
            } else {
                self.tree.columns(segment).map(|columns| columns.nodes())
            };
            self.dirty.insert(segment, nodes.unwrap_or_default());
        }
        self.dirty.get_mut(&segment).unwrap()
    }

    pub(super) fn node(&mut self, id: u32) -> Option<Node> {
        let segment = segment_of(id);
        if self.dirty.contains_key(&segment) || self.written.contains_key(&segment) || self.reset {
            return self.load(segment).get(slot_of(id)).cloned();
        }
        let kind = self.tree.kind(id)?;
        let parent = self.tree.parent(id)?;
        let name = self.tree.original_name(id)?;
        Some(Node {
            kind,
            parent,
            name: name.into(),
        })
    }

    /// Kind and parent without decoding names when possible.
    fn header(&mut self, id: u32) -> Option<(u8, u32)> {
        let segment = segment_of(id);
        if self.dirty.contains_key(&segment) || self.written.contains_key(&segment) || self.reset {
            return self
                .load(segment)
                .get(slot_of(id))
                .map(|node| (node.kind, node.parent));
        }
        Some((self.tree.kind(id)?, self.tree.parent(id)?))
    }

    /// The folded name of an entry, for comparisons.
    fn key(&mut self, id: u32) -> Option<Vec<u8>> {
        let segment = segment_of(id);
        if self.dirty.contains_key(&segment) || self.written.contains_key(&segment) || self.reset {
            let node = self.load(segment).get(slot_of(id))?.clone();
            return Some(tree::fold(&node.name).into_bytes());
        }
        Some(self.tree.segment(id)?.key(slot_of(id)).to_vec())
    }

    fn set(&mut self, id: u32, node: Node) {
        let nodes = self.load(segment_of(id));
        let slot = slot_of(id);
        if nodes.len() <= slot {
            nodes.resize_with(slot + 1, tree::free);
        }
        nodes[slot] = node;
    }

    fn allocate(&mut self) -> u32 {
        self.ensure_writer_state();
        if let Some(id) = self.tree.free.as_mut().unwrap().pop() {
            return id;
        }
        let id = self.tree.next;
        self.tree.next += 1;
        id
    }

    pub(super) fn insert_root(&mut self, root: i64) -> u32 {
        let id = self.allocate();
        self.set(
            id,
            Node {
                kind: KIND_ROOT,
                parent: root as u32,
                name: Box::default(),
            },
        );
        id
    }

    pub(super) fn insert(&mut self, parent: u32, name: &[u8], kind: EntryKind) -> u32 {
        let id = self.allocate();
        self.set(
            id,
            Node {
                kind: kind_code(kind),
                parent,
                name: name.into(),
            },
        );
        self.tree
            .children
            .as_mut()
            .unwrap()
            .entry(parent)
            .or_default()
            .push(id);
        id
    }

    pub(super) fn set_kind(&mut self, id: u32, kind: EntryKind) {
        if let Some(mut node) = self.node(id) {
            node.kind = kind_code(kind);
            self.set(id, node);
        }
    }

    /// Current children of a folder.
    pub(super) fn children(&mut self, parent: u32) -> Vec<u32> {
        self.ensure_writer_state();
        self.tree
            .children
            .as_ref()
            .unwrap()
            .get(&parent)
            .cloned()
            .unwrap_or_default()
    }

    /// Names of a folder's children mapped to their IDs.
    pub(super) fn child_names(&mut self, parent: u32) -> HashMap<Box<[u8]>, u32> {
        let children = self.children(parent);
        let mut names = HashMap::with_capacity(children.len());
        for id in children {
            if let Some(node) = self.node(id) {
                names.insert(node.name, id);
            }
        }
        names
    }

    /// Whether an entry's folded name equals `key`, without copying it.
    fn key_is(&mut self, id: u32, key: &[u8]) -> bool {
        let segment = segment_of(id);
        if self.dirty.contains_key(&segment) || self.written.contains_key(&segment) || self.reset {
            return self.key(id).as_deref() == Some(key);
        }
        self.tree
            .segment(id)
            .is_some_and(|segment| segment.key(slot_of(id)) == key)
    }

    /// Children whose folded name equals `key`.
    fn children_with_key(&mut self, parent: u32, key: &[u8]) -> Vec<u32> {
        self.ensure_writer_state();
        let list = self
            .tree
            .children
            .as_mut()
            .unwrap()
            .remove(&parent)
            .unwrap_or_default();
        let found = list
            .iter()
            .copied()
            .filter(|&id| self.key_is(id, key))
            .collect();
        self.tree.children.as_mut().unwrap().insert(parent, list);
        found
    }

    pub(super) fn find_child(&mut self, parent: u32, name: &[u8]) -> Option<(u32, u8)> {
        let key = tree::fold(name).into_bytes();
        for id in self.children_with_key(parent, &key) {
            if let Some(node) = self.node(id)
                && *node.name == *name
            {
                return Some((id, node.kind));
            }
        }
        None
    }

    /// Children whose folded name equals `name`'s, other spellings included.
    #[cfg(windows)]
    pub(super) fn has_case_alias(&mut self, parent: u32, name: &[u8]) -> bool {
        let key = tree::fold(name).into_bytes();
        !self.children_with_key(parent, &key).is_empty()
    }

    /// Remove an entry and everything below it. Returns the number removed.
    pub(super) fn remove(&mut self, id: u32) -> u64 {
        self.ensure_writer_state();
        if let Some((_, parent)) = self.header(id)
            && let Some(list) = self.tree.children.as_mut().unwrap().get_mut(&parent)
            && let Some(position) = list.iter().position(|&child| child == id)
        {
            list.swap_remove(position);
        }
        self.remove_detached(id)
    }

    /// Remove several children of one folder with a single pass over its list.
    pub(super) fn remove_many(&mut self, parent: u32, ids: impl IntoIterator<Item = u32>) -> u64 {
        self.ensure_writer_state();
        let ids: HashSet<u32> = ids.into_iter().collect();
        if let Some(list) = self.tree.children.as_mut().unwrap().get_mut(&parent) {
            list.retain(|id| !ids.contains(id));
        }
        ids.into_iter().map(|id| self.remove_detached(id)).sum()
    }

    /// Remove an entry that is no longer listed under its folder.
    fn remove_detached(&mut self, id: u32) -> u64 {
        self.ensure_writer_state();
        let mut removed = 0;
        let mut stack = vec![id];
        while let Some(current) = stack.pop() {
            if let Some(children) = self.tree.children.as_mut().unwrap().remove(&current) {
                stack.extend(children);
            }
            self.set(current, tree::free());
            self.tree.free.as_mut().unwrap().push(current);
            removed += 1;
        }
        removed
    }

    /// Remove the entries below a folder and keep the folder itself.
    pub(super) fn remove_children(&mut self, id: u32) -> u64 {
        self.ensure_writer_state();
        let children = self
            .tree
            .children
            .as_mut()
            .unwrap()
            .remove(&id)
            .unwrap_or_default();
        children
            .into_iter()
            .map(|child| self.remove_detached(child))
            .sum()
    }

    pub(super) fn root_node(&mut self, root: i64) -> Option<u32> {
        if self.reset {
            return None;
        }
        self.tree.root_node(root)
    }

    /// Resolve a stored path below a root node.
    pub(super) fn lookup(&mut self, root_node: u32, relative: &Path) -> Option<(u32, u8)> {
        let mut current = (root_node, EntryKind::Directory as u8);
        for component in relative.components() {
            if current.1 != EntryKind::Directory as u8 {
                return None;
            }
            current = self.find_child(current.0, &tree::name_bytes(component.as_os_str()))?;
        }
        Some(current)
    }

    fn next_version(&mut self, db: &Connection) -> Result<i64, IndexError> {
        if let Some(clock) = self.clock {
            return Ok(clock);
        }
        let clock: i64 = db.query_row(
            "UPDATE segment_clock SET value=value+1 WHERE id=1 RETURNING value",
            [],
            |row| row.get(0),
        )?;
        self.clock = Some(clock);
        Ok(clock)
    }

    /// Write edited segments into the transaction, keeping the newest one in
    /// memory when more edits are likely to follow.
    pub(super) fn spill(&mut self, db: &Connection, keep_tail: bool) -> Result<(), IndexError> {
        let keep = if keep_tail {
            self.dirty.keys().next_back().copied()
        } else {
            None
        };
        let segments: Vec<u32> = self
            .dirty
            .keys()
            .copied()
            .filter(|&id| Some(id) != keep)
            .collect();
        if segments.is_empty() {
            return Ok(());
        }
        let version = self.next_version(db)?;
        let mut statement = db.prepare_cached(
            "INSERT INTO segments(id, version, data) VALUES(?1, ?2, ?3)
             ON CONFLICT(id) DO UPDATE SET version=excluded.version, data=excluded.data",
        )?;
        for segment in segments {
            let nodes = self.dirty.remove(&segment).unwrap();
            let packed: Arc<[u8]> = tree::encode(segment, &nodes).into();
            statement.execute(params![segment, version, &packed[..]])?;
            self.written.insert(segment, Written { version, packed });
        }
        Ok(())
    }

    /// Spill when many segments are pending, to bound memory during scans.
    pub(super) fn maybe_spill(&mut self, db: &Connection) -> Result<(), IndexError> {
        if self.dirty.len() > MAX_DIRTY_SEGMENTS {
            self.spill(db, true)?;
        }
        Ok(())
    }

    /// Write all pending changes. Commit the transaction, then `install`.
    pub(super) fn flush(&mut self, db: &Connection) -> Result<(), IndexError> {
        self.spill(db, false)
    }

    /// Publish written segments to the in-memory view after a commit.
    pub(super) fn install(mut self, db: &Connection) -> Result<(), IndexError> {
        debug_assert!(self.dirty.is_empty());
        let Some(clock) = self.clock else {
            self.installed = true;
            return Ok(());
        };
        let mut view = if self.reset {
            View {
                instance: self.tree.view.instance,
                ..View::default()
            }
        } else {
            View::clone(&self.tree.view)
        };
        let written: Vec<_> = std::mem::take(&mut self.written).into_iter().collect();
        let built = parallel_map(&written, |(id, written)| {
            tree::decode(*id, &written.packed).map(|columns| {
                Arc::new(Segment::build(
                    written.version,
                    Arc::clone(&written.packed),
                    &columns,
                ))
            })
        });
        for ((id, _), segment) in written.iter().zip(built) {
            let index = *id as usize;
            if view.segments.len() <= index {
                view.segments.resize(index + 1, None);
            }
            view.segments[index] = segment;
        }
        view.roots.clear();
        {
            let mut statement = db.prepare_cached("SELECT id, path FROM roots")?;
            let mut rows = statement.query([])?;
            while let Some(row) = rows.next()? {
                view.roots.insert(row.get::<_, u32>(0)?, read_path(row, 1)?);
            }
        }
        view.rebuild_root_nodes();
        view.clock = clock;
        // The writer state already reflects these edits.
        self.tree.writer_clock = clock;
        self.tree.publish(Arc::new(view));
        self.installed = true;
        Ok(())
    }
}
