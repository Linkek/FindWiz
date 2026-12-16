//! Compact storage of the indexed filename tree.
//!
//! Each entry stores its own name, its kind and the ID of its parent folder.
//! Full paths are rebuilt on demand by walking parents up to a root node, so a
//! folder name is stored once rather than in every path below it.
//!
//! Entries live in fixed segments of `SLOTS` IDs. A segment is stored as one
//! zstd-compressed row with its columns grouped (kinds, parent deltas, name
//! lengths, names), which compresses well because sibling names and parent
//! deltas repeat. Readers keep a NUL-separated buffer of case-folded names per
//! segment in memory and scan it with SIMD substring search. Only the segments
//! changed by a commit are reloaded.

use std::borrow::Cow;
use std::collections::HashMap;
use std::ffi::OsStr;
use std::sync::Arc;

use super::search_key;

pub(super) const SEGMENT_BITS: u32 = 12;
pub(super) const SLOTS: usize = 1 << SEGMENT_BITS;
const FORMAT: u8 = 1;
const COMPRESSION_LEVEL: i32 = 3;

pub(super) const KIND_ROOT: u8 = 4;
pub(super) const KIND_FREE: u8 = 0xff;

/// One editable entry. For a root node, `parent` is the ID in `roots`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Node {
    pub kind: u8,
    pub parent: u32,
    pub name: Box<[u8]>,
}

pub(super) fn free() -> Node {
    Node {
        kind: KIND_FREE,
        parent: 0,
        name: Box::default(),
    }
}

pub(super) fn segment_of(id: u32) -> u32 {
    id >> SEGMENT_BITS
}

pub(super) fn slot_of(id: u32) -> usize {
    (id as usize) & (SLOTS - 1)
}

pub(super) fn first_id(segment: u32) -> u32 {
    segment << SEGMENT_BITS
}

fn put_varint(out: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        out.push((value as u8) | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

fn get_varint(data: &[u8], at: &mut usize) -> Option<u64> {
    let mut value = 0u64;
    for shift in (0..64).step_by(7) {
        let byte = *data.get(*at)?;
        *at += 1;
        value |= u64::from(byte & 0x7f) << shift;
        if byte < 0x80 {
            return Some(value);
        }
    }
    None
}

fn zigzag(value: i64) -> u64 {
    ((value << 1) ^ (value >> 63)) as u64
}

fn unzigzag(value: u64) -> i64 {
    ((value >> 1) as i64) ^ -((value & 1) as i64)
}

/// Serialize the nodes of one segment. Trailing free slots are omitted.
pub(super) fn encode(segment: u32, nodes: &[Node]) -> Vec<u8> {
    let used = nodes
        .iter()
        .rposition(|node| node.kind != KIND_FREE)
        .map_or(0, |last| last + 1);
    let nodes = &nodes[..used];
    let names: usize = nodes.iter().map(|node| node.name.len()).sum();
    let mut raw = Vec::with_capacity(16 + used * 4 + names);
    raw.push(FORMAT);
    put_varint(&mut raw, used as u64);
    raw.extend(nodes.iter().map(|node| node.kind));
    let base = first_id(segment);
    for (slot, node) in nodes.iter().enumerate() {
        match node.kind {
            KIND_FREE => {}
            KIND_ROOT => put_varint(&mut raw, u64::from(node.parent)),
            _ => {
                let id = i64::from(base) + slot as i64;
                put_varint(&mut raw, zigzag(id - i64::from(node.parent)));
            }
        }
    }
    for node in nodes.iter().filter(|node| node.kind != KIND_FREE) {
        put_varint(&mut raw, node.name.len() as u64);
    }
    for node in nodes {
        raw.extend_from_slice(&node.name);
    }
    zstd::bulk::compress(&raw, COMPRESSION_LEVEL).expect("zstd compression of an in-memory buffer")
}

/// Uncompressed columns of one segment.
#[derive(Debug, Default)]
pub(super) struct Columns {
    pub kinds: Vec<u8>,
    pub parents: Vec<u32>,
    /// End offset of each slot's name in `names`.
    pub ends: Vec<u32>,
    pub names: Vec<u8>,
}

impl Columns {
    pub(super) fn len(&self) -> usize {
        self.kinds.len()
    }

    pub(super) fn name(&self, slot: usize) -> &[u8] {
        let start = if slot == 0 { 0 } else { self.ends[slot - 1] };
        &self.names[start as usize..self.ends[slot] as usize]
    }

    pub(super) fn node(&self, slot: usize) -> Node {
        Node {
            kind: self.kinds[slot],
            parent: self.parents[slot],
            name: self.name(slot).into(),
        }
    }

    pub(super) fn nodes(&self) -> Vec<Node> {
        (0..self.len()).map(|slot| self.node(slot)).collect()
    }
}

pub(super) fn decode(segment: u32, data: &[u8]) -> Option<Columns> {
    let raw = zstd::bulk::decompress(data, 64 << 20).ok()?;
    let mut at = 0;
    if *raw.first()? != FORMAT {
        return None;
    }
    at += 1;
    let used = usize::try_from(get_varint(&raw, &mut at)?).ok()?;
    if used > SLOTS {
        return None;
    }
    let kinds = raw.get(at..at + used)?.to_vec();
    at += used;
    let base = i64::from(first_id(segment));
    let mut parents = Vec::with_capacity(used);
    for (slot, &kind) in kinds.iter().enumerate() {
        parents.push(match kind {
            KIND_FREE => 0,
            KIND_ROOT => u32::try_from(get_varint(&raw, &mut at)?).ok()?,
            _ => {
                let id = base + slot as i64;
                u32::try_from(id - unzigzag(get_varint(&raw, &mut at)?)).ok()?
            }
        });
    }
    let mut ends = Vec::with_capacity(used);
    let mut end = 0u32;
    for &kind in &kinds {
        if kind != KIND_FREE {
            end = end.checked_add(u32::try_from(get_varint(&raw, &mut at)?).ok()?)?;
        }
        ends.push(end);
    }
    let names = raw.get(at..at + end as usize)?.to_vec();
    if at + end as usize != raw.len() {
        return None;
    }
    Some(Columns {
        kinds,
        parents,
        ends,
        names,
    })
}

/// A segment as kept in memory by readers.
pub(super) struct Segment {
    pub version: i64,
    pub packed: Arc<[u8]>,
    pub kinds: Box<[u8]>,
    pub parents: Box<[u32]>,
    /// `\0key\0key\0…`: the case-folded name of every slot, free and root
    /// slots included with an empty key. A literal without NUL bytes can only
    /// match inside one key.
    pub folded: Box<[u8]>,
    /// Start of each slot's key in `folded`, plus the end of the buffer.
    pub starts: Box<[u32]>,
}

impl Segment {
    pub(super) fn build(version: i64, packed: Arc<[u8]>, columns: &Columns) -> Self {
        let mut folded = Vec::with_capacity(columns.names.len() + columns.len() + 1);
        let mut starts = Vec::with_capacity(columns.len() + 1);
        folded.push(0);
        for slot in 0..columns.len() {
            starts.push(folded.len() as u32);
            let kind = columns.kinds[slot];
            if kind != KIND_FREE && kind != KIND_ROOT {
                let name = columns.name(slot);
                if name.is_ascii() {
                    folded.extend(name.iter().map(u8::to_ascii_lowercase));
                } else {
                    folded.extend_from_slice(fold(name).as_bytes());
                }
            }
            folded.push(0);
        }
        starts.push(folded.len() as u32);
        Self {
            version,
            packed,
            kinds: columns.kinds.clone().into(),
            parents: columns.parents.clone().into(),
            folded: folded.into(),
            starts: starts.into(),
        }
    }

    pub(super) fn len(&self) -> usize {
        self.kinds.len()
    }

    /// The case-folded name of a slot, without separators.
    pub(super) fn key(&self, slot: usize) -> &[u8] {
        &self.folded[self.starts[slot] as usize..self.starts[slot + 1] as usize - 1]
    }

    /// The slot that contains a byte offset of `folded`.
    pub(super) fn slot_at(&self, offset: usize) -> usize {
        self.starts
            .partition_point(|&start| start as usize <= offset)
            .saturating_sub(1)
    }
}

/// Case-folded search key of a stored native name.
pub(super) fn fold(name: &[u8]) -> String {
    search_key(&lossy(name))
}

/// Native names are stored as the platform's bytes on Unix and as WTF-8 (UTF-8
/// that can also carry unpaired surrogates) on Windows.
#[cfg(unix)]
pub(super) fn name_bytes(name: &OsStr) -> Cow<'_, [u8]> {
    use std::os::unix::ffi::OsStrExt;
    Cow::Borrowed(name.as_bytes())
}

#[cfg(unix)]
pub(super) fn name_os(name: &[u8]) -> Cow<'_, OsStr> {
    use std::os::unix::ffi::OsStrExt;
    Cow::Borrowed(OsStr::from_bytes(name))
}

#[cfg(unix)]
pub(super) fn lossy(name: &[u8]) -> Cow<'_, str> {
    String::from_utf8_lossy(name)
}

#[cfg(windows)]
pub(super) fn name_bytes(name: &OsStr) -> Cow<'_, [u8]> {
    if let Some(text) = name.to_str() {
        return Cow::Borrowed(text.as_bytes());
    }
    use std::os::windows::ffi::OsStrExt;
    let mut out = Vec::with_capacity(name.len() * 3);
    for unit in char::decode_utf16(name.encode_wide()) {
        match unit {
            Ok(ch) => {
                let mut buffer = [0; 4];
                out.extend_from_slice(ch.encode_utf8(&mut buffer).as_bytes());
            }
            // Generalized UTF-8 for a lone surrogate.
            Err(error) => {
                let unit = error.unpaired_surrogate();
                out.extend_from_slice(&[
                    0xe0 | (unit >> 12) as u8,
                    0x80 | ((unit >> 6) & 0x3f) as u8,
                    0x80 | (unit & 0x3f) as u8,
                ]);
            }
        }
    }
    Cow::Owned(out)
}

#[cfg(windows)]
fn wide(name: &[u8]) -> Vec<u16> {
    let mut out = Vec::with_capacity(name.len());
    let mut at = 0;
    while at < name.len() {
        let byte = name[at];
        let (code, width) = match byte {
            0x00..=0x7f => (u32::from(byte), 1),
            0xc0..=0xdf if at + 1 < name.len() => (
                (u32::from(byte & 0x1f) << 6) | u32::from(name[at + 1] & 0x3f),
                2,
            ),
            0xe0..=0xef if at + 2 < name.len() => (
                (u32::from(byte & 0x0f) << 12)
                    | (u32::from(name[at + 1] & 0x3f) << 6)
                    | u32::from(name[at + 2] & 0x3f),
                3,
            ),
            0xf0..=0xf7 if at + 3 < name.len() => (
                (u32::from(byte & 0x07) << 18)
                    | (u32::from(name[at + 1] & 0x3f) << 12)
                    | (u32::from(name[at + 2] & 0x3f) << 6)
                    | u32::from(name[at + 3] & 0x3f),
                4,
            ),
            _ => (0xfffd, 1),
        };
        at += width;
        if code >= 0x1_0000 {
            let code = code - 0x1_0000;
            out.push(0xd800 | (code >> 10) as u16);
            out.push(0xdc00 | (code & 0x3ff) as u16);
        } else {
            out.push(code as u16);
        }
    }
    out
}

#[cfg(windows)]
pub(super) fn name_os(name: &[u8]) -> Cow<'_, OsStr> {
    match std::str::from_utf8(name) {
        Ok(text) => Cow::Borrowed(OsStr::new(text)),
        Err(_) => {
            use std::os::windows::ffi::OsStringExt;
            Cow::Owned(std::ffi::OsString::from_wide(&wide(name)))
        }
    }
}

#[cfg(windows)]
pub(super) fn lossy(name: &[u8]) -> Cow<'_, str> {
    match std::str::from_utf8(name) {
        Ok(text) => Cow::Borrowed(text),
        Err(_) => Cow::Owned(String::from_utf16_lossy(&wide(name))),
    }
}

/// Decoded original names, kept for recently used segments.
pub(super) struct NameCache {
    entries: HashMap<u32, (i64, Arc<Columns>)>,
    order: Vec<u32>,
    capacity: usize,
}

impl NameCache {
    pub(super) fn new(capacity: usize) -> Self {
        Self {
            entries: HashMap::new(),
            order: Vec::new(),
            capacity,
        }
    }

    pub(super) fn get(&mut self, segment: u32, current: &Segment) -> Option<Arc<Columns>> {
        if let Some((version, columns)) = self.entries.get(&segment)
            && *version == current.version
        {
            return Some(Arc::clone(columns));
        }
        let columns = Arc::new(decode(segment, &current.packed)?);
        if self.entries.len() >= self.capacity
            && !self.entries.contains_key(&segment)
            && !self.order.is_empty()
        {
            let evicted = self.order.remove(0);
            self.entries.remove(&evicted);
        }
        self.order.retain(|&cached| cached != segment);
        self.order.push(segment);
        self.entries
            .insert(segment, (current.version, Arc::clone(&columns)));
        Some(columns)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(kind: u8, parent: u32, name: &str) -> Node {
        Node {
            kind,
            parent,
            name: name.as_bytes().into(),
        }
    }

    #[test]
    fn segments_round_trip_with_free_slots_and_backward_parents() {
        let segment = 3;
        let base = first_id(segment);
        let mut nodes = vec![free(); 6];
        nodes[0] = node(KIND_ROOT, 7, "");
        nodes[1] = node(1, base, "Folder");
        nodes[3] = node(0, base + 1, "Café.txt");
        nodes[4] = node(0, base + 4000, "after.txt");
        let data = encode(segment, &nodes);
        let columns = decode(segment, &data).unwrap();
        assert_eq!(columns.len(), 5);
        assert_eq!(columns.nodes(), nodes[..5]);
        let memory = Segment::build(1, data.into(), &columns);
        assert_eq!(memory.key(3), "café.txt".as_bytes());
        assert_eq!(memory.key(0), b"");
        let offset = memory.folded.windows(4).position(|w| w == b"afte").unwrap();
        assert_eq!(memory.slot_at(offset), 4);
    }

    #[test]
    fn corrupt_segments_are_rejected() {
        let data = encode(0, &[node(0, 5, "x")]);
        assert!(decode(0, &data[..data.len() - 1]).is_none());
        assert!(decode(0, b"not zstd").is_none());
    }

    #[cfg(windows)]
    #[test]
    fn windows_names_with_lone_surrogates_are_lossless() {
        use std::os::windows::ffi::OsStringExt;
        let name = std::ffi::OsString::from_wide(&[0x61, 0xd800, 0x62, 0xd83d, 0xde00]);
        let bytes = name_bytes(&name);
        assert_eq!(name_os(&bytes), name.as_os_str());
        assert_eq!(lossy(&bytes), "a\u{fffd}b😀");
    }
}
