//! Page-backed R-tree. Page batches are redo-only; row undo performs logical compensation.
use super::*;
use crate::engine::geo::{Mbr, SearchWindow};

pub(super) const MAGIC: u32 = 0x52545031;
const VERSION: u16 = crate::storage::format_versions::SPATIAL_PAGE_VERSION;
const HEADER: usize = 64;
const CAPACITY: usize = (PAGE_SIZE - HEADER) / 40;
// Reserve space for incremental writes in multi-page bulk leaf tiles.
// Internal pages and small roots keep their full physical capacity.
const BULK_LEAF_TARGET: usize = CAPACITY - CAPACITY / 16;
const RESTORE_WINDOW: usize = 4096;
const MIN_FILL: usize = CAPACITY * 2 / 5;
const MAX_BATCH_PAGES: usize = 128;

#[cfg(test)]
thread_local! { pub(super) static CRASH_AFTER_PAGES: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) }; }
#[cfg(test)]
thread_local! { pub(super) static CRASH_STRUCTURAL_ONLY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; }
#[cfg(test)]
fn crash_point(log: &Arc<crate::wal::LogMutex>, lsn: u64) {
    CRASH_AFTER_PAGES.with(|point| {
        if let Some(remaining) = point.get() {
            if remaining == 0 {
                LogManager::sync_durable_to(log, lsn).unwrap();
                std::process::exit(86);
            }
            point.set(Some(remaining - 1));
        }
    });
}

fn corrupt(message: &str) -> QueryError {
    error(
        crate::error::catalog::ER_INDEX_CORRUPT,
        format!("corrupt spatial index: {message}"),
    )
}

#[derive(Clone, Copy, Debug)]
struct Item {
    mbr: Mbr,
    pointer: u64,
}
impl Item {
    fn read(bytes: &[u8]) -> Self {
        Self {
            mbr: Mbr::new(
                f64::from_bits(read_u64(bytes, 0)),
                f64::from_bits(read_u64(bytes, 8)),
                f64::from_bits(read_u64(bytes, 16)),
                f64::from_bits(read_u64(bytes, 24)),
            ),
            pointer: read_u64(bytes, 32),
        }
    }
    fn write(self, bytes: &mut [u8]) {
        let m = self.mbr;
        for (j, v) in [m.minx, m.miny, m.maxx, m.maxy].into_iter().enumerate() {
            write_u64(bytes, j * 8, v.to_bits());
        }
        write_u64(bytes, 32, self.pointer);
    }
    fn matches(&self, other: Item) -> bool {
        self.pointer == other.pointer && self.mbr.equals(&other.mbr)
    }
}
#[derive(Debug)]
struct Node {
    level: u16,
    items: Vec<Item>,
}
impl Node {
    // A staged page may receive one more item before splitting. Keep
    // this copy within one page instead of doubling a full Vec on push.
    fn copy_for_edit(&self) -> Self {
        let mut items = Vec::with_capacity(self.items.len() + 1);
        items.extend_from_slice(&self.items);
        Self {
            level: self.level,
            items,
        }
    }
    fn cover(&self) -> Option<Mbr> {
        self.items.iter().map(|e| e.mbr).reduce(|a, b| a.union(&b))
    }
    fn encode(&self) -> Result<Vec<u8>, QueryError> {
        let mut bytes = self.encode_body()?;
        refresh_page_checksum(&mut bytes);
        Ok(bytes)
    }
    // Publication stamps the owner before computing the WAL image checksum.
    fn encode_body(&self) -> Result<Vec<u8>, QueryError> {
        Self::encode_items(self.level, &self.items)
    }
    fn encode_items(level: u16, items: &[Item]) -> Result<Vec<u8>, QueryError> {
        if items.len() > CAPACITY {
            return Err(corrupt("page overflow"));
        }
        let mut bytes = page(1);
        write_u16(&mut bytes, 26, level);
        write_u16(&mut bytes, 28, items.len() as u16);
        for (item, slot) in items.iter().zip(bytes[HEADER..].chunks_exact_mut(40)) {
            item.write(slot);
        }
        Ok(bytes)
    }
    fn visit(bytes: &[u8], mut visit: impl FnMut(Item)) -> Result<u16, QueryError> {
        validate_page(bytes)?;
        if bytes[24] != 1 {
            return Err(corrupt("expected tree page"));
        }
        let count = read_u16(bytes, 28) as usize;
        if count > CAPACITY {
            return Err(corrupt("invalid entry count"));
        }
        let level = read_u16(bytes, 26);
        if level > 64 {
            return Err(corrupt("invalid tree level"));
        }
        for slot in bytes[HEADER..].chunks_exact(40).take(count) {
            let item = Item::read(slot);
            validate_mbr(item.mbr)?;
            if level == 0 && item.pointer >> 48 != 0 {
                return Err(corrupt("invalid row id"));
            }
            visit(item);
        }
        Ok(level)
    }
    fn decode(bytes: &[u8]) -> Result<Self, QueryError> {
        let count = if bytes.len() == PAGE_SIZE {
            read_u16(bytes, 28) as usize
        } else {
            0
        };
        let mut items = Vec::with_capacity(count.min(CAPACITY) + 1);
        let level = Self::visit(bytes, |item| items.push(item))?;
        Ok(Self { level, items })
    }
}

// Private copy under the leaf latch. Validate every item as on an ordinary
// read, but avoid expanding and re-encoding all unchanged coordinates.
struct LeafEdit {
    bytes: Vec<u8>,
    count: usize,
    cover: Option<Mbr>,
}

impl LeafEdit {
    fn new(mut bytes: Vec<u8>, need_cover: bool) -> Result<Self, QueryError> {
        let mut cover: Option<Mbr> = None;
        let level = Node::visit(&bytes, |item| {
            if need_cover {
                cover = Some(cover.map_or(item.mbr, |m| m.union(&item.mbr)));
            }
        })?;
        if level != 0 {
            return Err(corrupt("expected leaf page"));
        }
        let count = read_u16(&bytes, 28) as usize;
        // As in encode_body, the new LSN is installed after WAL append.
        set_page_lsn(&mut bytes, 0);
        Ok(Self {
            bytes,
            count,
            cover,
        })
    }
    fn position(&self, item: Item) -> Option<usize> {
        self.bytes[HEADER..]
            .chunks_exact(40)
            .take(self.count)
            .position(|slot| read_u64(slot, 32) == item.pointer && Item::read(slot).matches(item))
    }
    fn put(&mut self, slot: usize, item: Item) {
        item.write(&mut self.bytes[HEADER + slot * 40..]);
    }
    fn remove(&mut self, slot: usize) {
        self.count -= 1;
        let tail = HEADER + self.count * 40;
        self.bytes.copy_within(tail..tail + 40, HEADER + slot * 40);
        self.bytes[tail..tail + 40].fill(0);
    }
    fn finish(mut self) -> Vec<u8> {
        write_u16(&mut self.bytes, 28, self.count as u16);
        self.bytes
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Meta {
    root: u64,
    next: u64,
    free: u64,
    index_id: u64,
    height: u16,
}
impl Meta {
    fn encode(self) -> Vec<u8> {
        let mut bytes = page(0);
        write_u64(&mut bytes, 64, self.root);
        write_u64(&mut bytes, 72, self.next);
        write_u64(&mut bytes, 80, self.free);
        write_u64(&mut bytes, 88, self.index_id);
        write_u16(&mut bytes, 96, self.height);
        refresh_page_checksum(&mut bytes);
        bytes
    }
    fn decode(bytes: &[u8]) -> Result<Self, QueryError> {
        validate_page(bytes)?;
        if bytes[24] != 0 {
            return Err(corrupt("expected meta page"));
        }
        let m = Self {
            root: read_u64(bytes, 64),
            next: read_u64(bytes, 72),
            free: read_u64(bytes, 80),
            index_id: read_u64(bytes, 88),
            height: read_u16(bytes, 96),
        };
        if m.root == 0 || m.root >= m.next || m.free >= m.next || m.height == 0 || m.height > 65 {
            return Err(corrupt("invalid root or allocator"));
        }
        Ok(m)
    }
}
// Stable index IDs survive name changes and shadow-generation relocation.
// Temporary indexes use session-owned names and carry the reserved ID zero.
fn persistent_index_id(path: &Path) -> u64 {
    crate::storage::naming::parse_relative_object_path(&IndexFile::compute_relative_path(path))
        .and_then(|(_, info)| info.part.parse().ok())
        .unwrap_or(0)
}

fn page(kind: u8) -> Vec<u8> {
    let mut p = vec![0; PAGE_SIZE];
    write_u32(&mut p, 0, MAGIC);
    write_u16(&mut p, 4, VERSION);
    write_u32(&mut p, 20, (PAGE_SIZE - 24) as u32);
    p[24] = kind;
    p
}
pub(super) fn validate_page(bytes: &[u8]) -> Result<(), QueryError> {
    if bytes.len() != PAGE_SIZE
        || read_u32(bytes, 0) != MAGIC
        || read_u16(bytes, 4) != VERSION
        || read_u32(bytes, 16) != page_checksum(bytes, 16)
    {
        return Err(corrupt("invalid page format or checksum"));
    }
    Ok(())
}
fn validate_mbr(m: Mbr) -> Result<(), QueryError> {
    if [m.minx, m.miny, m.maxx, m.maxy]
        .iter()
        .any(|x| !x.is_finite())
        || m.minx > m.maxx
        || m.miny > m.maxy
    {
        return Err(corrupt("invalid MBR"));
    }
    Ok(())
}
fn decode_key(key: &IndexKey) -> Result<Mbr, QueryError> {
    if let [KeyPart::Float64(a), KeyPart::Float64(b), KeyPart::Float64(c), KeyPart::Float64(d)] =
        key.0.as_slice()
    {
        let m = Mbr::new(
            f64_from_order_u64(*a),
            f64_from_order_u64(*b),
            f64_from_order_u64(*c),
            f64_from_order_u64(*d),
        );
        validate_mbr(m)?;
        Ok(m)
    } else {
        Err(corrupt("invalid spatial key"))
    }
}
fn key(m: Mbr) -> IndexKey {
    IndexKey::from(
        [m.minx, m.miny, m.maxx, m.maxy]
            .into_iter()
            .map(|v| KeyPart::Float64(f64_to_order_u64(v)))
            .collect::<Vec<_>>(),
    )
}
fn write_delete_key(bytes: &mut [u8], item: Item) {
    item.write(&mut bytes[9..49]);
}

// A point stores the same 16 coordinate bytes twice. Neighboring rows
// also often share bytes across the row-id/X and X/Y boundaries. Try
// those two fixed offsets instead of hashing every four-byte substring.
// This emits an ordinary size-prefixed LZ4 block, with no dictionary.
// The decoder needs no knowledge of page layout or geometry type.
fn point_leaf_redo(bytes: &[u8]) -> Option<Vec<u8>> {
    const ZEROES: [u8; PAGE_SIZE] = [0; PAGE_SIZE];
    if bytes.len() <= 53 || (bytes.len() - 53) % (PAGE_SIZE + 8) != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() + bytes.len() / 255 + 16);
    out.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
    let mut anchor = 0;
    let mut emit = |start: usize, stop: usize, offset: u8| {
        let literals = start - anchor;
        let matched = stop - start - 4;
        out.push((literals.min(15) as u8) << 4 | matched.min(15) as u8);
        if literals >= 15 {
            lz4_extra_length(&mut out, literals - 15);
        }
        out.extend_from_slice(&bytes[anchor..start]);
        out.extend_from_slice(&[offset, 0]);
        if matched >= 15 {
            lz4_extra_length(&mut out, matched - 15);
        }
        anchor = stop;
    };
    for page in (61..bytes.len()).step_by(PAGE_SIZE + 8) {
        let limit = page + PAGE_SIZE;
        let first = page + HEADER;
        let count = read_u16(bytes, page + 28) as usize;
        let end = first + 40 * count;
        if count > CAPACITY {
            return None;
        }
        if bytes[page + 24] == 0 {
            if bytes[page + 128..limit] != ZEROES[128..] {
                return None;
            }
            emit(page + 129, limit - 5, 1);
            continue;
        }
        if bytes[page + 24] != 1 {
            return None;
        }
        if read_u16(bytes, page + 26) != 0 {
            // For internal rectangles only adjacent slots are comparable.
            // Merge runs across equal fields before writing their token.
            // Keep the final 16 bytes literal if this page is full.
            let fields_end = end.min(limit - 16);
            let mut run = None;
            for p in (first + 40..fields_end).step_by(8) {
                let dx = read_u64(bytes, p) ^ read_u64(bytes, p - 40);
                let dr = if p == first + 40 {
                    0
                } else {
                    read_u64(bytes, p - 8) ^ read_u64(bytes, p - 48)
                };
                let suffix = if dr == 0 {
                    0
                } else {
                    (dr.leading_zeros() / 8) as usize
                };
                let prefix = (dx.trailing_zeros() / 8) as usize;
                if dx == 0 {
                    run.get_or_insert(p - suffix);
                    continue;
                }
                let start = run.take().unwrap_or(p - suffix);
                if p + prefix >= start + 4 {
                    emit(start, p + prefix, 40);
                }
            }
            if let Some(start) = run {
                emit(start, fields_end, 40);
            }
        } else {
            if count < 16 {
                return None;
            }
            // Both coordinate copies are available even in the first two slots.
            for p in [first, first + 40] {
                if bytes[p..p + 16] != bytes[p + 16..p + 32] {
                    return None;
                }
                emit(p + 16, p + 32, 16);
            }
            // We now have two complete slots of history. Compare the
            // serialized little-endian bits, including signed zero.
            for i in 2..count {
                let p = first + 40 * i;
                let x = read_u64(bytes, p);
                let y = read_u64(bytes, p + 8);
                if x != read_u64(bytes, p + 16) || y != read_u64(bytes, p + 24) {
                    return None;
                }
                let dx = x ^ read_u64(bytes, p - 40);
                let dy = y ^ read_u64(bytes, p - 32);
                let dr = read_u64(bytes, p - 8) ^ read_u64(bytes, p - 48);
                let row_suffix = (dr.leading_zeros() / 8) as usize;
                if dx == 0 && dy == 0 {
                    emit(p - row_suffix, p + 32, 40);
                    continue;
                }
                let x_prefix = (dx.trailing_zeros() / 8) as usize;
                if row_suffix + x_prefix >= 4 {
                    emit(p - row_suffix, p + x_prefix, 40);
                }
                // A nonzero XOR separates the two matches. When X matches
                // completely the preceding run already consumed its last byte.
                let x_suffix = if dx == 0 {
                    0
                } else {
                    (dx.leading_zeros() / 8) as usize
                };
                let y_prefix = (dy.trailing_zeros() / 8) as usize;
                if x_suffix + y_prefix >= 4 {
                    emit(p + 8 - x_suffix, p + 8 + y_prefix, 40);
                }
                emit(p + 16, p + 32, 16);
            }
        }
        // LZ4 requires five trailing literals and the last match must start
        // at least twelve bytes before the end. A full leaf ends in a row id.
        if end + 32 < limit && bytes[end..limit] == ZEROES[..limit - end] {
            emit(end + 1, limit - 5, 1);
        }
    }
    let last = bytes.len() - anchor;
    out.push((last.min(15) as u8) << 4);
    if last >= 15 {
        lz4_extra_length(&mut out, last - 15);
    }
    out.extend_from_slice(&bytes[anchor..]);
    Some(out)
}

fn lz4_extra_length(out: &mut Vec<u8>, extra: usize) {
    out.resize(out.len() + extra / 255, 255);
    out.push((extra % 255) as u8);
}

// Compress only the invariant suffix so no LZ4 match can refer to a
// changing key. Extend its first literal run by the standard 49-byte
// transaction/key header. All relative match offsets remain unchanged.
// Fall back to whole-record compression for an extended first run.
fn repair_template(bytes: &[u8]) -> Option<Vec<u8>> {
    let suffix = lz4_flex::block::compress(&bytes[49..]);
    let token = suffix[0];
    let literals = token >> 4;
    if literals == 15 {
        return None;
    }
    let mut encoded = Vec::with_capacity(suffix.len() + 54);
    encoded.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
    encoded.push(0xf0 | (token & 15));
    encoded.push(49 + literals - 15);
    encoded.extend_from_slice(&bytes[..49]);
    encoded.extend_from_slice(&suffix[1..]);
    Some(encoded)
}

fn pack(row: RowId) -> u64 {
    ((row.page_id as u64) << 16) | row.slot_id as u64
}
fn unpack(v: u64) -> RowId {
    RowId {
        page_id: (v >> 16) as u32,
        slot_id: v as u16,
    }
}

#[derive(Debug)]
pub(crate) struct SpatialCandidates {
    pub(crate) pages_visited: u64,
    rows: Vec<RowId>,
    repair_budget: crate::engine::executor::mem_budget::ScopedCharge,
    _charge: crate::engine::executor::mem_budget::ControlledMemoryCharge,
}
impl std::ops::Deref for SpatialCandidates {
    type Target = Vec<RowId>;
    fn deref(&self) -> &Self::Target {
        &self.rows
    }
}
impl std::ops::DerefMut for SpatialCandidates {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.rows
    }
}
impl PartialEq<Vec<RowId>> for SpatialCandidates {
    fn eq(&self, rhs: &Vec<RowId>) -> bool {
        &self.rows == rhs
    }
}
impl SpatialCandidates {
    fn repair_budget() -> crate::engine::executor::mem_budget::ScopedCharge {
        use crate::engine::executor::mem_budget::{current_budget, ScopedCharge};
        // StorageScratch already owns the process reservation. Honor any
        // tighter local execution budget without charging the process twice.
        ScopedCharge::for_budget(current_budget().filter(|budget| !budget.tracks_process()))
    }

    pub(crate) fn empty() -> Result<Self, QueryError> {
        use crate::engine::executor::mem_budget::{
            ControlledMemoryCategory, ControlledMemoryCharge,
        };
        Ok(Self {
            rows: Vec::new(),
            pages_visited: 0,
            repair_budget: Self::repair_budget(),
            _charge: ControlledMemoryCharge::try_new(ControlledMemoryCategory::StorageScratch, 0)?,
        })
    }

    pub(crate) fn extend_checked(
        &mut self,
        rows: impl IntoIterator<Item = RowId>,
    ) -> Result<(), QueryError> {
        for row in rows {
            if self.rows.len() == self.rows.capacity() {
                let extra = self.rows.capacity().max(64);
                let bytes = extra.saturating_mul(std::mem::size_of::<RowId>());
                self.repair_budget.add_non_spillable(bytes)?;
                self._charge.try_grow(bytes)?;
                self.rows.try_reserve_exact(extra).map_err(|_| {
                    crate::error::catalog::ER_OUTOFMEMORY
                        .error("spatial candidate allocation failed")
                })?;
            }
            self.rows.push(row);
        }
        Ok(())
    }
}

pub(crate) struct SpatialCursor {
    _handle: parking_lot::ArcRwLockReadGuard<parking_lot::RawRwLock, IndexFile>,
    _structure: parking_lot::ArcRwLockReadGuard<parking_lot::RawRwLock, ()>,
    pool: Arc<BufferPool>,
    file_key: Arc<BufferPageFileKey>,
    query: SearchWindow,
    next_page: u64,
    stack: Vec<(u64, u16)>,
    leaf: std::vec::IntoIter<Item>,
    _charge: crate::engine::executor::mem_budget::ControlledMemoryCharge,
}
impl SpatialCursor {
    pub(super) fn new(handle: IndexHandle, query: SearchWindow) -> Result<Self, QueryError> {
        validate_mbr(query.bounds)?;
        let handle = handle.read_arc_recursive();
        handle.ensure_healthy()?;
        let tree = handle
            .spatial
            .as_ref()
            .ok_or_else(|| corrupt("not a spatial index"))?;
        let structure = tree.structure.read_arc_recursive();
        let meta = tree.meta()?;
        let pool = tree.pool.clone();
        let file_key = tree.file_key.clone();
        let charge = crate::engine::executor::mem_budget::ControlledMemoryCharge::try_new(
            crate::engine::executor::mem_budget::ControlledMemoryCategory::StorageScratch,
            PAGE_SIZE * 4 + usize::from(meta.height) * CAPACITY * std::mem::size_of::<(u64, u16)>(),
        )?;
        Ok(Self {
            _handle: handle,
            _structure: structure,
            pool,
            file_key,
            query,
            next_page: meta.next,
            stack: vec![(meta.root, meta.height - 1)],
            leaf: Vec::new().into_iter(),
            _charge: charge,
        })
    }
    pub(crate) fn next(&mut self) -> Result<Option<RowId>, QueryError> {
        let result = self.next_inner();
        match result {
            Err(err) if err.is(crate::error::catalog::ER_INDEX_CORRUPT) => {
                Err(self._handle.fence_persistent_corruption(err))
            }
            other => other,
        }
    }
    fn read_node(&self, id: u64, level: u16) -> Result<Node, QueryError> {
        if id == 0 || id >= self.next_page {
            return Err(corrupt("invalid cursor child id"));
        }
        let node = self.pool.with_raw_page(
            PageKey {
                file: self.file_key.clone(),
                page_id: id,
            },
            Node::decode,
        )?;
        if node.level != level {
            return Err(corrupt("invalid cursor child level"));
        }
        Ok(node)
    }
    fn next_inner(&mut self) -> Result<Option<RowId>, QueryError> {
        loop {
            if let Some(item) = self.leaf.next() {
                return Ok(Some(unpack(item.pointer)));
            }
            crate::engine::cancel::check_cancelled()?;
            let Some((id, level)) = self.stack.pop() else {
                return Ok(None);
            };
            let node = self.read_node(id, level)?;
            if level == 0 {
                self.leaf = node
                    .items
                    .into_iter()
                    .filter(|item| self.query.intersects(item.mbr))
                    .collect::<Vec<_>>()
                    .into_iter();
            } else {
                self.stack.extend(
                    node.items
                        .into_iter()
                        .rev()
                        .filter(|item| self.query.intersects(item.mbr))
                        .map(|item| (item.pointer, level - 1)),
                );
            }
        }
    }
}

mod knn;
pub(crate) use knn::SpatialKnnCursor;

#[derive(Debug)]
enum RowLocation {
    // Cache only representable page ids. Zero is an unknown hint, never
    // proof of absence. The on-disk page id remains a full u64.
    Single(u32),
    Multiple(u32),
}

impl RowLocation {
    fn single(leaf: u64) -> Self {
        Self::Single(u32::try_from(leaf).unwrap_or(0))
    }

    fn leaf(&self) -> Option<u64> {
        match *self {
            Self::Single(id) if id != 0 => Some(id.into()),
            _ => None,
        }
    }
}

// Resizing one large row map while publishing a leaf stalls every writer
// behind the locator mutex. Split the allocation, not the lock: version
// counts and page relocations still become visible as a single change.
const LOCATOR_SHARDS: usize = 64;
type LocatorShard = hashbrown::HashMap<u64, RowLocation, ahash::RandomState>;

#[derive(Debug)]
struct LocatorRows(Box<[LocatorShard; LOCATOR_SHARDS]>);

impl LocatorRows {
    fn shard(row: u64) -> usize {
        // Mix both page and slot bits even for sequential heap allocation.
        (row.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> (u64::BITS - LOCATOR_SHARDS.ilog2())) as usize
    }

    fn get(&self, row: &u64) -> Option<&RowLocation> {
        self.0[Self::shard(*row)].get(row)
    }

    fn shard_mut(&mut self, row: u64) -> &mut LocatorShard {
        &mut self.0[Self::shard(row)]
    }
}

#[derive(Debug, Default)]
enum Locator {
    #[default]
    Uninitialized,
    Ready {
        rows: LocatorRows,
        charge: crate::engine::executor::mem_budget::ControlledMemoryCharge,
    },
    Disabled,
}
impl Locator {
    fn insert(&mut self, row: u64, leaf: u64) {
        let Self::Ready { rows, charge } = self else {
            return;
        };
        let rows = rows.shard_mut(row);
        if rows.len() == rows.capacity() && !rows.contains_key(&row) {
            let additional = rows.capacity().max(4);
            if !charge.try_grow_optional(additional.saturating_mul(56))
                || rows.try_reserve(additional).is_err()
            {
                *self = Self::Disabled;
                return;
            }
        }
        rows.entry(row)
            .and_modify(|location| {
                *location = RowLocation::Multiple(match *location {
                    RowLocation::Single(_) => 2,
                    RowLocation::Multiple(n) => n.saturating_add(1),
                });
            })
            .or_insert_with(|| RowLocation::single(leaf));
    }

    fn remove(&mut self, row: u64) {
        let Self::Ready { rows, .. } = self else {
            return;
        };
        let rows = rows.shard_mut(row);
        if let Some(location) = rows.get_mut(&row) {
            match *location {
                // Saturation retains a conservative presence hint forever.
                RowLocation::Multiple(u32::MAX) => {}
                RowLocation::Multiple(2) => *location = RowLocation::Single(0),
                RowLocation::Multiple(n) => *location = RowLocation::Multiple(n - 1),
                RowLocation::Single(_) => {
                    rows.remove(&row);
                }
            }
        }
    }

    fn relocate(&mut self, row: u64, leaf: u64) {
        if let Self::Ready { rows, .. } = self {
            if let Some(location) = rows.shard_mut(row).get_mut(&row) {
                if matches!(location, RowLocation::Single(_)) {
                    *location = RowLocation::single(leaf);
                }
            }
        }
    }
}

#[derive(Debug)]
pub(super) struct SpatialIndexFile {
    path: PathBuf,
    rel_path: String,
    index_id: u64,
    pool: Arc<BufferPool>,
    file_key: Arc<BufferPageFileKey>,
    log: Arc<crate::wal::LogMutex>,
    durability: DurabilityMode,
    structure: Arc<parking_lot::RwLock<()>>,
    leaf_latches: Box<[parking_lot::Mutex<()>]>,
    failed: AtomicBool,
    next_page: AtomicU64,
    // Valid only under the structure latch. Leaf-only changes cannot
    // invalidate a route or shrink any ancestor rectangle.
    routing_epoch: AtomicU64,
    locator: parking_lot::Mutex<Locator>,
}
impl SpatialIndexFile {
    pub(super) fn open(
        path: PathBuf,
        log: Arc<crate::wal::LogMutex>,
        durability: DurabilityMode,
        pool: Arc<BufferPool>,
        create: bool,
    ) -> Result<Self, QueryError> {
        let file_key = Arc::new(BufferPool::index_file_key(path.clone()));
        let this = Self {
            rel_path: IndexFile::compute_relative_path(&path),
            index_id: persistent_index_id(&path),
            path,
            pool,
            file_key,
            log,
            durability,
            structure: Arc::new(parking_lot::RwLock::new(())),
            leaf_latches: (0..256).map(|_| parking_lot::Mutex::new(())).collect(),
            failed: AtomicBool::new(false),
            next_page: AtomicU64::new(2),
            routing_epoch: AtomicU64::new(0),
            locator: parking_lot::Mutex::new(Locator::Uninitialized),
        };
        if !create && this.path.with_extension("rtree.failed").exists() {
            return Err(corrupt(
                "incomplete page publication; WAL recovery required",
            ));
        }
        if !create && this.path.with_extension("rtree.corrupt").exists() {
            return Err(corrupt("persistent corruption requires explicit repair"));
        }
        if create {
            this.pool.discard_file(&this.file_key)?;
            if let Some(parent) = this.path.parent() {
                fs::create_dir_all(parent).map_err(io_err)?;
            }
            for path in [this.path.clone(), this.path.with_extension("rtree.corrupt")] {
                match fs::remove_file(path) {
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => return Err(io_err(e)),
                }
            }
            let mut pages = BTreeMap::new();
            pages.insert(
                0,
                Meta {
                    root: 1,
                    next: 2,
                    free: 0,
                    index_id: this.index_id,
                    height: 1,
                }
                .encode(),
            );
            pages.insert(
                1,
                Node {
                    level: 0,
                    items: Vec::new(),
                }
                .encode()?,
            );
            this.publish(pages, 0, &[])?;
        } else {
            let meta = this.meta()?;
            this.next_page.store(meta.next, Ordering::Release);
            if this.node(meta.root)?.level + 1 != meta.height {
                return Err(corrupt("root height mismatch"));
            }
        }
        Ok(this)
    }
    // Hold the topology latch at least shared. Until publication, leaf
    // writers cannot pass cached_leaf and structural writers need the
    // exclusive latch. Readers can continue during a cold locator build.
    fn initialize_locator(&self) -> Result<(), QueryError> {
        let _admission = crate::engine::executor::mem_budget::StorageLatchAdmissionScope::enter();
        let mut slot = self.locator.lock();
        if !matches!(*slot, Locator::Uninitialized) {
            return Ok(());
        }
        let Some(charge) =
            crate::engine::executor::mem_budget::ControlledMemoryCharge::try_new_optional(
                crate::engine::executor::mem_budget::ControlledMemoryCategory::DerivedCache,
                std::mem::size_of::<[LocatorShard; LOCATOR_SHARDS]>(),
            )
        else {
            *slot = Locator::Disabled;
            return Ok(());
        };
        // Never expose a partial negative cache after a failed leaf read.
        let mut locator = Locator::Ready {
            rows: LocatorRows(Box::new(std::array::from_fn(|_| LocatorShard::default()))),
            charge,
        };
        let meta = self.meta()?;
        let mut stack = vec![(meta.root, meta.height - 1)];
        let mut visited = 0u64;
        while let Some((id, level)) = stack.pop() {
            visited += 1;
            if id == 0 || id >= meta.next || visited >= meta.next {
                return Err(corrupt("invalid locator child graph"));
            }
            let node = self.node(id)?;
            if node.level != level {
                return Err(corrupt("invalid locator child level"));
            }
            if node.level == 0 {
                for item in node.items {
                    locator.insert(item.pointer, id);
                }
                if matches!(locator, Locator::Disabled) {
                    break;
                }
            } else {
                stack.extend(node.items.iter().map(|item| (item.pointer, level - 1)));
            }
        }
        *slot = locator;
        Ok(())
    }
    // A recycled table keeps its physical pages for flashback. The locator
    // is derived and can be rebuilt on the first mutation after restore.
    pub(super) fn release_idle_locator(&self) -> usize {
        let Some(_guard) = self.structure.try_write() else {
            return 0;
        };
        let old = std::mem::take(&mut *self.locator.lock());
        drop(_guard);
        match old {
            Locator::Ready { charge, .. } => charge.bytes(),
            _ => 0,
        }
    }

    fn known_absent(&self, row: u64) -> bool {
        matches!(&*self.locator.lock(), Locator::Ready { rows, .. } if rows.get(&row).is_none())
    }
    fn cached_leaf(&self, item: Item) -> Option<Option<u64>> {
        match &*self.locator.lock() {
            Locator::Ready { rows, .. } => match rows.get(&item.pointer) {
                None => Some(None),
                // Different MVCC keys for one row may reside in different leaves.
                Some(location) => location.leaf().map(Some),
            },
            _ => None,
        }
    }

    pub(super) fn healthy(&self) -> Result<(), QueryError> {
        if self.failed.load(Ordering::Acquire) {
            Err(error(
                crate::error::catalog::ER_GET_ERRNO,
                "spatial index page publication failed; restart to rebuild",
            ))
        } else {
            Ok(())
        }
    }
    fn page_key(&self, id: u64) -> PageKey {
        PageKey {
            file: self.file_key.clone(),
            page_id: id,
        }
    }
    fn read(&self, id: u64) -> Result<Vec<u8>, QueryError> {
        self.pool.read_raw_page(self.page_key(id))
    }
    fn meta(&self) -> Result<Meta, QueryError> {
        self.pool.with_raw_page(self.page_key(0), |bytes| {
            let meta = Meta::decode(bytes)?;
            if meta.index_id != self.index_id {
                return Err(corrupt("index identity mismatch"));
            }
            Ok(meta)
        })
    }
    fn node(&self, id: u64) -> Result<Node, QueryError> {
        self.pool.with_raw_page(self.page_key(id), Node::decode)
    }
    // The released WAL carries exactly one replica repair key per redo
    // record. Re-log the current, validated metapage for earlier keys. It
    // stays immutable under the structure latch and its redo is idempotent.
    // Every prefix therefore leaves the old leaf intact until *all* repair
    // keys, including the last one on the leaf image, have been registered.
    // Transaction zero is compensation/maintenance and has no reader repairs.
    fn prepare_leaf_repairs(
        &self,
        txn_id: u64,
        deletes: impl Iterator<Item = Item>,
    ) -> Result<Vec<crate::wal::PreEncodedRecord>, QueryError> {
        let mut bytes = Vec::with_capacity(61 + PAGE_SIZE);
        bytes.extend_from_slice(&txn_id.to_le_bytes());
        bytes.resize(49, 0);
        bytes[8] = 1;
        bytes.extend_from_slice(&1u32.to_le_bytes());
        bytes.extend_from_slice(&0u64.to_le_bytes());
        self.pool.with_raw_page(self.page_key(0), |image| {
            if Meta::decode(image)?.index_id != self.index_id {
                return Err(corrupt("index identity mismatch"));
            }
            bytes.extend_from_slice(image);
            Ok(())
        })?;
        let mut records = Vec::new();
        let mut deletes = deletes.peekable();
        let Some(first) = deletes.next() else {
            return Ok(records);
        };
        // No suffix reuse is possible with just one extra key.
        if deletes.peek().is_none() {
            write_delete_key(&mut bytes, first);
            records.push(self.encode_redo(&bytes)?);
            return Ok(records);
        }
        let mut template = repair_template(&bytes);
        for item in std::iter::once(first).chain(deletes) {
            let record = if let Some(encoded) = template.as_mut() {
                write_delete_key(&mut encoded[6..55], item);
                self.encode_compressed_redo(encoded.clone())?
            } else {
                write_delete_key(&mut bytes, item);
                self.encode_redo(&bytes)?
            };
            records.push(record);
        }
        Ok(records)
    }

    fn encode_redo(&self, bytes: &[u8]) -> Result<crate::wal::PreEncodedRecord, QueryError> {
        self.encode_compressed_redo(lz4_flex::compress_prepend_size(bytes))
    }

    fn encode_compressed_redo(
        &self,
        bytes: Vec<u8>,
    ) -> Result<crate::wal::PreEncodedRecord, QueryError> {
        LogManager::pre_encode_record(
            0,
            WalPayload::SpatialPageBatch {
                path: self.rel_path.clone(),
                bytes,
            },
        )
    }

    fn publish(
        &self,
        mut pages: BTreeMap<u64, Vec<u8>>,
        txn_id: u64,
        changes: &[(WalIndexOpKind, Item)],
    ) -> Result<(), QueryError> {
        for (&id, image) in &mut pages {
            stamp_page_owner(image, &self.file_key.owner, id);
            refresh_page_checksum(image);
        }
        if pages.len() > MAX_BATCH_PAGES {
            return Err(corrupt("structural batch exceeds page limit"));
        }
        let _charge = crate::engine::executor::mem_budget::ControlledMemoryCharge::try_new(
            crate::engine::executor::mem_budget::ControlledMemoryCategory::StorageScratch,
            pages.len() * PAGE_SIZE * 3,
        )?;
        let mut deletes = changes
            .iter()
            .filter_map(|(kind, item)| (*kind == WalIndexOpKind::Delete).then_some(*item));
        let deleted = deletes.next_back();
        let single_leaf_id = pages
            .iter()
            .next()
            .filter(|(id, bytes)| {
                pages.len() == 1
                    && !changes.is_empty()
                    && **id != 0
                    && bytes[24] == 1
                    && read_u16(bytes, 26) == 0
            })
            .map(|(&id, _)| id);
        // Collect new locations before publication. The scratch charge
        // above covers one page of compact (row, leaf) pairs per image.
        let mut moved = Vec::new();
        if single_leaf_id.is_none() && matches!(*self.locator.lock(), Locator::Ready { .. }) {
            for (&id, image) in &pages {
                if id != 0 && image[24] == 1 && read_u16(image, 26) == 0 {
                    Node::visit(image, |item| moved.push((item.pointer, id)))?;
                }
            }
        }
        let lsn = if self.durability == DurabilityMode::Memory {
            0
        } else {
            let mut bytes = Vec::with_capacity(53 + pages.len() * (8 + PAGE_SIZE));
            bytes.extend_from_slice(&txn_id.to_le_bytes());
            bytes.push(u8::from(deleted.is_some()));
            bytes.resize(49, 0);
            if let Some(item) = deleted {
                write_delete_key(&mut bytes, item);
            }
            bytes.extend_from_slice(&(pages.len() as u32).to_le_bytes());
            for (id, image) in &pages {
                bytes.extend_from_slice(&id.to_le_bytes());
                bytes.extend_from_slice(image);
            }
            let compressed = if changes.is_empty() {
                None
            } else {
                point_leaf_redo(&bytes)
            };
            let mut record = match compressed {
                Some(encoded) => self.encode_compressed_redo(encoded)?,
                None => self.encode_redo(&bytes)?,
            };
            drop(bytes);
            // A leaf edit can span several existing undo records. Encode in
            // forward order so walking the transaction chain reverses both
            // records and operations. Never split a row replacement across
            // records. No modified page can reach the pool before all undo.
            let mut undo = smallvec::SmallVec::<[_; 1]>::new();
            if txn_id != 0 {
                let mut remaining = changes;
                while !remaining.is_empty() {
                    let mut n = remaining.len().min(16);
                    if n < remaining.len() && remaining[n - 1].1.pointer == remaining[n].1.pointer {
                        n -= 1;
                    }
                    undo.push(LogManager::pre_encode_record(
                        txn_id,
                        WalPayload::SpatialIndexUndo {
                            path: self.rel_path.clone(),
                            bytes: encode_inverse(&remaining[..n])?,
                        },
                    )?);
                    remaining = &remaining[n..];
                }
            }
            let mut repairs = if txn_id != 0 && deletes.clone().next().is_some() {
                debug_assert!(single_leaf_id.is_some());
                self.prepare_leaf_repairs(txn_id, deletes)?
            } else {
                Vec::new()
            };
            // Keep distinct LSNs for each retirement, then link the
            // inverses and finally publish the leaf redo.
            let mut log = self.log.lock();
            for repair in &mut repairs {
                log.append_pre_encoded_ref(repair)?;
            }
            for undo in &mut undo {
                log.append_pre_encoded_ref(undo)?;
            }
            log.append_pre_encoded_ref(&mut record)?
        };
        let next = pages.get(&0).map(|p| read_u64(p, 72));
        // The complete batch is in WAL before any page becomes evictable.
        #[cfg(test)]
        let inject_crash = !CRASH_STRUCTURAL_ONLY.with(|flag| flag.get())
            || (pages.contains_key(&0) && pages.len() >= 3);
        #[cfg(test)]
        if inject_crash {
            crash_point(&self.log, lsn);
        }
        for (id, image) in &mut pages {
            set_page_lsn_if_formatted(image, lsn);
            if let Err(err) = self
                .pool
                .store_page(self.page_key(*id), std::mem::take(image), lsn)
            {
                self.fail_publication(lsn);
                return Err(err);
            }
            #[cfg(test)]
            if inject_crash {
                crash_point(&self.log, lsn);
            }
        }
        {
            let mut locator = self.locator.lock();
            for (kind, item) in changes {
                match kind {
                    WalIndexOpKind::Delete => locator.remove(item.pointer),
                    WalIndexOpKind::Insert => {
                        locator.insert(item.pointer, single_leaf_id.unwrap_or(0))
                    }
                }
            }
            if matches!(*locator, Locator::Ready { .. }) {
                if let Some(id) = single_leaf_id {
                    // A leaf-only change cannot relocate existing rows. Avoid
                    // decoding and rehashing the entire leaf on each write.
                    for (kind, item) in changes {
                        if *kind == WalIndexOpKind::Insert {
                            locator.relocate(item.pointer, id);
                        }
                    }
                } else {
                    for (row, id) in moved {
                        locator.relocate(row, id);
                    }
                }
            }
        }
        if single_leaf_id.is_none() {
            self.routing_epoch.fetch_add(1, Ordering::Relaxed);
        }
        if let Some(next) = next {
            self.next_page.store(next, Ordering::Release);
        }
        Ok(())
    }
    fn fail_publication(&self, lsn: u64) {
        self.failed.store(true, Ordering::Release);
        if self.durability != DurabilityMode::Memory {
            // A durable failure fence must not outlive the WAL batch that
            // recovery needs to clear it. Page writeback already obeys WAL
            // before data, so an undurable batch cannot have durable pages.
            if let Err(error) = LogManager::sync_durable_to(&self.log, lsn) {
                crate::util::logging::log_message(format_args!(
                    "spatial publication WAL barrier failed: {}",
                    error.message()
                ));
                return;
            }
            let marker = self.path.with_extension("rtree.failed");
            if let Ok(mut file) = File::create(&marker) {
                let _ = file.write_all(&lsn.to_le_bytes());
                let _ = file.sync_all();
            }
        }
    }
    pub(super) fn flush_without_sync(&self) -> Result<(), QueryError> {
        self.healthy()?;
        self.pool.flush_file_pages(&self.file_key)
    }
    pub(super) fn flush(&self) -> Result<(), QueryError> {
        self.healthy()?;
        if self.durability != DurabilityMode::Memory
            || crate::storage::temp_quota::is_temporary_path(&self.path)
        {
            self.pool.flush_file(&self.file_key)?;
        }
        Ok(())
    }
    /// Bounded sort-tile-recursive packing. The existing external sorter supplies
    /// X-ordered leaf keys; tiles are Y-ordered and upper levels spill descriptors.
    pub(super) fn build_sorted(
        &self,
        entries: impl Iterator<Item = Result<IndexEntry, QueryError>>,
    ) -> Result<(), QueryError> {
        let mut last: Option<IndexEntry> = None;
        self.build_items(entries.filter_map(move |entry| {
            let entry = match entry {
                Ok(entry) => entry,
                Err(err) => return Some(Err(err)),
            };
            if last
                .as_ref()
                .is_some_and(|e| e.key == entry.key && e.row_id == entry.row_id)
            {
                return None;
            }
            let item = decode_key(&entry.key).map(|mbr| Item {
                mbr,
                pointer: pack(entry.row_id),
            });
            last = Some(entry);
            Some(item)
        }))
    }

    // The compact online sorter already sorted and deduplicated by all
    // four encoded ordinates and row id. Avoid expanding to IndexKey.
    pub(super) fn build_compact(
        &self,
        entries: impl Iterator<Item = ([u64; 4], RowId)>,
    ) -> Result<(), QueryError> {
        self.build_items(entries.map(|(bounds, row)| {
            let [x, y, xx, yy] = bounds.map(f64_from_order_u64);
            let mbr = Mbr::new(x, y, xx, yy);
            validate_mbr(mbr)?;
            Ok(Item {
                mbr,
                pointer: pack(row),
            })
        }))
    }

    fn build_items(
        &self,
        mut entries: impl Iterator<Item = Result<Item, QueryError>>,
    ) -> Result<(), QueryError> {
        let _structure = self.structure.write();
        let root = self
            .path
            .ancestors()
            .nth(Path::new(&self.rel_path).components().count())
            .ok_or_else(|| corrupt("invalid object path"))?;
        let tmp = IndexSortTmpDir::create(root)?;
        let tile_size = CAPACITY * 16;
        let _charge = crate::engine::executor::mem_budget::ControlledMemoryCharge::try_new(
            crate::engine::executor::mem_budget::ControlledMemoryCategory::StorageScratch,
            tile_size * std::mem::size_of::<Item>() * 3 + PAGE_SIZE * 40,
        )?;
        let mut level = 0u16;
        let mut next_page = 1u64;
        let mut previous: Option<(std::io::BufReader<File>, usize)> = None;
        loop {
            let output_path = tmp.path.join(format!("spatial-level-{level}"));
            let mut output = std::io::BufWriter::new(File::create(&output_path).map_err(io_err)?);
            let mut output_count = 0usize;
            let mut pages = BTreeMap::new();
            let mut last_page = 0;
            loop {
                let mut tile = Vec::with_capacity(tile_size);
                while tile.len() < tile_size {
                    let item = if let Some((reader, remaining)) = previous.as_mut() {
                        if *remaining == 0 {
                            None
                        } else {
                            let mut bytes = [0u8; 40];
                            reader.read_exact(&mut bytes).map_err(io_err)?;
                            *remaining -= 1;
                            Some(Item {
                                mbr: Mbr::new(
                                    f64::from_bits(read_u64(&bytes, 0)),
                                    f64::from_bits(read_u64(&bytes, 8)),
                                    f64::from_bits(read_u64(&bytes, 16)),
                                    f64::from_bits(read_u64(&bytes, 24)),
                                ),
                                pointer: read_u64(&bytes, 32),
                            })
                        }
                    } else {
                        entries.next().transpose()?
                    };
                    match item {
                        Some(e) => tile.push(e),
                        None => break,
                    }
                }
                if tile.is_empty() {
                    break;
                }
                tile.sort_unstable_by(|a, b| {
                    a.mbr
                        .miny
                        .total_cmp(&b.mbr.miny)
                        .then_with(|| a.mbr.minx.total_cmp(&b.mbr.minx))
                        .then_with(|| a.pointer.cmp(&b.pointer))
                        .then_with(|| a.mbr.maxx.total_cmp(&b.mbr.maxx))
                        .then_with(|| a.mbr.maxy.total_cmp(&b.mbr.maxy))
                });
                // Distribute the final tile evenly instead of leaving a nearly empty page.
                let target = if level == 0 && tile.len() > CAPACITY {
                    BULK_LEAF_TARGET
                } else {
                    CAPACITY
                };
                let page_count = tile.len().div_ceil(target);
                let per_page = tile.len().div_ceil(page_count);
                for chunk in tile.chunks(per_page) {
                    let cover = chunk
                        .iter()
                        .map(|item| item.mbr)
                        .reduce(|a, b| a.union(&b))
                        .ok_or_else(|| corrupt("empty bulk page"))?;
                    let id = next_page;
                    next_page = next_page
                        .checked_add(1)
                        .ok_or_else(|| corrupt("page id overflow"))?;
                    last_page = id;
                    // Publication stamps the owner and computes the checksum.
                    pages.insert(id, Node::encode_items(level, chunk)?);
                    output_count += 1;
                    for v in [cover.minx, cover.miny, cover.maxx, cover.maxy] {
                        output.write_all(&v.to_le_bytes()).map_err(io_err)?;
                    }
                    output.write_all(&id.to_le_bytes()).map_err(io_err)?;
                    if pages.len() == 16 {
                        self.publish(std::mem::take(&mut pages), 0, &[])?;
                    }
                }
                crate::engine::cancel::check_cancelled()?;
            }
            output.flush().map_err(io_err)?;
            drop(output);
            if !pages.is_empty() {
                self.publish(pages, 0, &[])?;
            }
            if output_count == 0 {
                return Ok(());
            }
            if output_count == 1 {
                self.publish(
                    BTreeMap::from([(
                        0,
                        Meta {
                            root: last_page,
                            next: next_page,
                            free: 0,
                            index_id: self.index_id,
                            height: level + 1,
                        }
                        .encode(),
                    )]),
                    0,
                    &[],
                )?;
                return Ok(());
            }
            previous = Some((
                std::io::BufReader::new(File::open(output_path).map_err(io_err)?),
                output_count,
            ));
            level = level
                .checked_add(1)
                .ok_or_else(|| corrupt("tree too deep"))?;
        }
    }

    pub(super) fn estimate_fraction(&self, query: Mbr) -> Result<f64, QueryError> {
        self.healthy()?;
        let _guard = self.structure.read_recursive();
        let node = self.node(self.meta()?.root)?;
        self.sample_overlap(&node, query, 4)
    }

    // Allocate at most four additional page reads across partial overlaps,
    // including grandchildren of tall roots. This affects cost only.
    fn sample_overlap(&self, node: &Node, query: Mbr, budget: usize) -> Result<f64, QueryError> {
        if node.items.is_empty() {
            return Ok(0.);
        }
        let mut overlap = 0.0;
        let partial = if budget > 0 && node.level > 0 {
            node.items
                .iter()
                .filter(|item| item.mbr.intersects(&query) && !query.contains(&item.mbr))
                .count()
        } else {
            0
        };
        let mut ordinal = 0;
        for item in &node.items {
            if !item.mbr.intersects(&query) {
                continue;
            }
            if node.level == 0 || query.contains(&item.mbr) {
                overlap += 1.0;
                continue;
            }
            // Difference of cumulative quotas spreads the samples over the
            // page. Spend one read on the child and pass on the remainder.
            let quota = if partial == 0 {
                0
            } else {
                let before = ordinal * budget / partial;
                ordinal += 1;
                ordinal * budget / partial - before
            };
            if quota > 0 {
                let child = self.node(item.pointer)?;
                if child.level != node.level - 1 {
                    return Err(corrupt("invalid sample child level"));
                }
                overlap += self.sample_overlap(&child, query, quota - 1)?;
            } else {
                let axis = |lo: f64, hi: f64, start: f64, end: f64| {
                    if lo == hi {
                        return 1.0;
                    }
                    let ratio = (hi.min(end) - lo.max(start)) / (hi - lo);
                    if ratio.is_finite() {
                        ratio.clamp(0., 1.)
                    } else {
                        1.0
                    }
                };
                let m = item.mbr;
                overlap += (axis(m.minx, m.maxx, query.minx, query.maxx)
                    * axis(m.miny, m.maxy, query.miny, query.maxy))
                .max(1.0 / CAPACITY as f64);
            }
        }
        Ok((overlap / node.items.len() as f64).clamp(0.0, 1.0))
    }

    pub(super) fn count_pages(&self) -> u64 {
        self.next_page.load(Ordering::Acquire)
    }
    pub(super) fn search(
        &self,
        query: impl Into<SearchWindow>,
    ) -> Result<SpatialCandidates, QueryError> {
        self.search_impl(query.into(), false)
    }
    pub(super) fn lookup(&self, key: &IndexKey) -> Result<Vec<RowId>, QueryError> {
        Ok(self.search_impl(decode_key(key)?.into(), true)?.rows)
    }
    pub(super) fn is_empty(&self) -> Result<bool, QueryError> {
        let _guard = self.structure.read();
        Ok(self.node(self.meta()?.root)?.items.is_empty())
    }
    fn search_impl(
        &self,
        query: SearchWindow,
        exact: bool,
    ) -> Result<SpatialCandidates, QueryError> {
        self.healthy()?;
        validate_mbr(query.bounds)?;
        // Nested query probes may run while this thread owns a cursor lease.
        // A queued structural writer must not prevent that lease from draining.
        let _guard = self.structure.read_recursive();
        let meta = self.meta()?;
        let mut stack = vec![(meta.root, None)];
        let mut out = Vec::new();
        let mut charge = crate::engine::executor::mem_budget::ControlledMemoryCharge::try_new(
            crate::engine::executor::mem_budget::ControlledMemoryCategory::StorageScratch,
            PAGE_SIZE * 4,
        )?;
        let mut pages_visited = 0;
        while let Some((id, expected_level)) = stack.pop() {
            pages_visited += 1;
            crate::engine::cancel::check_cancelled()?;
            if id == 0 || id >= meta.next {
                return Err(corrupt("invalid child id"));
            }
            self.pool.with_raw_page(self.page_key(id), |bytes| {
                validate_page(bytes)?;
                let level = read_u16(bytes, 26);
                let count = read_u16(bytes, 28) as usize;
                if bytes[24] != 1
                    || count > CAPACITY
                    || level > 64
                    || expected_level.is_some_and(|expected| expected != level)
                {
                    return Err(corrupt("invalid tree page or level"));
                }
                for i in 0..count {
                    let p = HEADER + i * 40;
                    let m = Mbr::new(
                        f64::from_bits(read_u64(bytes, p)),
                        f64::from_bits(read_u64(bytes, p + 8)),
                        f64::from_bits(read_u64(bytes, p + 16)),
                        f64::from_bits(read_u64(bytes, p + 24)),
                    );
                    validate_mbr(m)?;
                    if !query.intersects(m) {
                        continue;
                    }
                    let pointer = read_u64(bytes, p + 32);
                    if level == 0 {
                        if pointer >> 48 != 0 {
                            return Err(corrupt("invalid row id"));
                        }
                        if exact && !m.equals(&query.bounds) {
                            continue;
                        }
                        if out.len() == out.capacity() {
                            let extra = out.capacity().max(64);
                            charge.try_grow(extra * std::mem::size_of::<RowId>())?;
                            out.reserve_exact(extra);
                        }
                        out.push(unpack(pointer));
                    } else {
                        if stack.len() == stack.capacity() {
                            let extra = stack.capacity().max(64);
                            charge.try_grow(extra * std::mem::size_of::<(u64, Option<u16>)>())?;
                            stack.reserve_exact(extra);
                        }
                        stack.push((pointer, Some(level - 1)));
                    }
                }
                Ok(())
            })?;
        }
        Ok(SpatialCandidates {
            pages_visited,
            rows: out,
            repair_budget: SpatialCandidates::repair_budget(),
            _charge: charge,
        })
    }
    pub(super) fn entries(&self) -> Result<Vec<(IndexKey, RowId)>, QueryError> {
        let mut out = Vec::new();
        self.visit_entries(|key, row_id| {
            out.push((key, row_id));
            Ok(())
        })?;
        Ok(out)
    }

    pub(super) fn visit_entries(
        &self,
        visitor: impl FnMut(IndexKey, RowId) -> Result<(), QueryError>,
    ) -> Result<(), QueryError> {
        let _guard = self.structure.read();
        self.visit_entries_optimistic(visitor)
    }

    // The outer IndexFile generation must be proved unchanged by the caller.
    pub(super) fn visit_entries_optimistic(
        &self,
        mut visitor: impl FnMut(IndexKey, RowId) -> Result<(), QueryError>,
    ) -> Result<(), QueryError> {
        self.healthy()?;
        let meta = self.meta()?;
        let mut charge = crate::engine::executor::mem_budget::ControlledMemoryCharge::try_new(
            crate::engine::executor::mem_budget::ControlledMemoryCategory::StorageScratch,
            PAGE_SIZE * 4,
        )?;
        let mut stack = vec![meta.root];
        let mut seen = HashSet::new();
        while let Some(id) = stack.pop() {
            crate::engine::cancel::check_cancelled()?;
            charge.try_grow(128)?;
            if id == 0 || id >= meta.next || !seen.insert(id) {
                return Err(corrupt("invalid child graph"));
            }
            let n = self.node(id)?;
            for e in n.items {
                if n.level == 0 {
                    visitor(key(e.mbr), unpack(e.pointer))?;
                } else {
                    stack.push(e.pointer);
                }
            }
        }
        Ok(())
    }
    pub(super) fn insert_many(
        &self,
        txn_id: u64,
        entries: Vec<(IndexKey, RowId)>,
    ) -> Result<(), QueryError> {
        self.healthy()?;
        if entries.len() == 1 {
            let (key, row_id) = entries.into_iter().next().unwrap();
            return self.apply(
                txn_id,
                [IndexBatchEntry {
                    kind: WalIndexOpKind::Insert,
                    key,
                    row_id,
                }],
            );
        }
        if !entries.is_empty() {
            let _guard = self.structure.read();
            self.initialize_locator()?;
        }
        for window in entries.chunks(RESTORE_WINDOW) {
            // Route a larger window than we publish. User transactions
            // still log at most 16 inverse operations per page edit.
            if window.len() > 16 {
                use crate::engine::executor::mem_budget::{
                    ControlledMemoryCategory, ControlledMemoryCharge,
                };
                if let Some(_scratch) = ControlledMemoryCharge::try_new_optional(
                    ControlledMemoryCategory::StorageScratch,
                    PAGE_SIZE * 2
                        + window.len()
                            * (std::mem::size_of::<(u64, Item)>() + std::mem::size_of::<Item>()),
                ) {
                    self.insert_window(txn_id, window)?;
                    continue;
                }
            }
            for chunk in window.chunks(16) {
                let mut items = smallvec::SmallVec::<[Item; 16]>::new();
                for (key, row) in chunk {
                    items.push(Item {
                        mbr: decode_key(key)?,
                        pointer: pack(*row),
                    });
                }
                self.insert_chunk(txn_id, items.into_iter())?;
            }
        }
        Ok(())
    }

    // Decode each visited internal page once per bounded window. At each
    // level the sort groups all rows for the same child, so no unbounded
    // page cache or recursive latch acquisition is needed.
    fn insert_window(&self, txn_id: u64, entries: &[(IndexKey, RowId)]) -> Result<(), QueryError> {
        let structure = self.structure.read();
        let epoch = self.routing_epoch.load(Ordering::Relaxed);
        let meta = self.meta()?;
        let mut routed = Vec::with_capacity(entries.len());
        for (key, row) in entries {
            routed.push((
                meta.root,
                Item {
                    mbr: decode_key(key)?,
                    pointer: pack(*row),
                },
            ));
        }
        if txn_id != 0 {
            // Reorder only independent rows. Preserve the caller's order
            // for multiple versions of the same physical row.
            if !routed.is_sorted_by_key(|(_, item)| item.pointer) {
                routed.sort_unstable_by_key(|(_, item)| item.pointer);
            }
            if routed.windows(2).any(|w| w[0].1.pointer == w[1].1.pointer) {
                drop(structure);
                for chunk in entries.chunks(16) {
                    let mut items = smallvec::SmallVec::<[Item; 16]>::new();
                    for (key, row) in chunk {
                        items.push(Item {
                            mbr: decode_key(key)?,
                            pointer: pack(*row),
                        });
                    }
                    self.insert_chunk(txn_id, items.into_iter())?;
                }
                return Ok(());
            }
        }
        for level in (1..meta.height).rev() {
            for group in routed.chunk_by_mut(|a, b| a.0 == b.0) {
                if group[0].0 == 0 {
                    continue;
                }
                let node = self.node(group[0].0)?;
                if node.level != level {
                    return Err(corrupt("unbalanced child"));
                }
                if node.items.is_empty()
                    || node
                        .items
                        .iter()
                        .any(|e| e.pointer == 0 || e.pointer >= meta.next)
                {
                    return Err(corrupt("invalid restore child"));
                }
                let mut previous = None;
                for (id, item) in group {
                    if let Some((mbr, child)) = previous {
                        if item.mbr == mbr {
                            *id = child;
                            continue;
                        }
                    }
                    // Zero requires structural descent. Only a chain of
                    // containing ancestors proves that a direct edit is safe.
                    *id = containing_child(&node.items, item.mbr).unwrap_or(0);
                    previous = Some((item.mbr, *id));
                }
            }
            if !routed.is_sorted_by_key(|(id, item)| (*id, item.pointer)) {
                routed.sort_unstable_by_key(|(id, item)| (*id, item.pointer));
            }
        }
        if meta.height == 1 && txn_id == 0 {
            routed.sort_unstable_by_key(|(_, item)| item.pointer);
        }
        drop(structure);

        // Let waiting structural writers proceed between leaf publications.
        // Do not split until the proven routes have been consumed.
        let mut fallback = Vec::with_capacity(entries.len());
        for group in routed.chunk_by(|a, b| a.0 == b.0) {
            let limit = if txn_id == 0 { group.len() } else { 16 };
            for chunk in group.chunks(limit) {
                if chunk[0].0 == 0 || !self.insert_leaf(txn_id, epoch, chunk)? {
                    fallback.extend(chunk.iter().map(|&(_, item)| item));
                }
            }
        }
        for chunk in fallback.chunks(16) {
            self.insert_chunk(txn_id, chunk.iter().copied())?;
        }
        if entries.len() >= 1024 {
            crate::engine::memory_reclaimer::request_idle_allocator_reclaim();
        }
        Ok(())
    }

    fn insert_leaf(
        &self,
        txn_id: u64,
        epoch: u64,
        group: &[(u64, Item)],
    ) -> Result<bool, QueryError> {
        if group.len() > CAPACITY || group.windows(2).any(|w| w[0].1.pointer == w[1].1.pointer) {
            return Ok(false);
        }
        let id = group[0].0;
        let _structure = self.structure.read();
        self.healthy()?;
        if self.routing_epoch.load(Ordering::Relaxed) != epoch {
            return Ok(false);
        }
        let _leaf = self.leaf_latches[id as usize % self.leaf_latches.len()].lock();
        // A partial rollback can be retried. Existing versions and an
        // unavailable locator require the full idempotent lookup path.
        {
            let locator = self.locator.lock();
            let Locator::Ready { rows, .. } = &*locator else {
                return Ok(false);
            };
            if group
                .iter()
                .any(|(_, item)| rows.get(&item.pointer).is_some())
            {
                return Ok(false);
            }
        }
        let mut leaf = LeafEdit::new(self.read(id)?, false)?;
        if leaf.count + group.len() > CAPACITY {
            return Ok(false);
        }
        let mut changes = Vec::with_capacity(group.len());
        for &(_, item) in group {
            leaf.put(leaf.count, item);
            leaf.count += 1;
            changes.push((WalIndexOpKind::Insert, item));
        }
        self.publish(BTreeMap::from([(id, leaf.finish())]), txn_id, &changes)?;
        Ok(true)
    }

    fn insert_chunk(
        &self,
        txn_id: u64,
        items: impl ExactSizeIterator<Item = Item>,
    ) -> Result<(), QueryError> {
        let _guard = self.structure.write();
        self.initialize_locator()?;
        let mut edit = Edit::new(self)?;
        if items.len() > 1 {
            // The exclusive structure guard keeps this image valid until
            // publication. A staged root always takes precedence.
            edit.original_root = Some(self.node(edit.meta.root)?);
        }
        let mut changes = Vec::with_capacity(items.len());
        for item in items {
            if (!self.known_absent(item.pointer)
                || changes
                    .iter()
                    .any(|(_, previous): &(WalIndexOpKind, Item)| previous.pointer == item.pointer))
                && edit
                    .locate(edit.meta.root, item, &mut Vec::new())?
                    .is_some()
            {
                continue;
            }
            changes.push((WalIndexOpKind::Insert, item));
            edit.insert_root(item)?;
        }
        if !changes.is_empty() {
            edit.publish(txn_id, &changes)?;
        }
        Ok(())
    }

    // Only commute changes to different physical rows. Mixed operations,
    // repeated versions, and short/low-memory calls keep the ordered path.
    pub(super) fn apply_batch(
        &self,
        txn_id: u64,
        entries: &[IndexBatchEntry],
    ) -> Result<(), QueryError> {
        use crate::engine::executor::mem_budget::{
            ControlledMemoryCategory, ControlledMemoryCharge,
        };
        self.healthy()?;
        if entries.len() < 2 || entries[0].kind != WalIndexOpKind::Delete {
            return self.apply(txn_id, entries.iter().cloned());
        }
        // Single-row replacements need neither sorting nor a row-id set.
        if entries.len() == 2
            && entries[1].kind == WalIndexOpKind::Insert
            && entries[0].row_id == entries[1].row_id
        {
            if txn_id != 0 {
                crate::engine::cancel::check_cancelled()?;
            }
            let id = {
                let _guard = self.structure.read();
                self.initialize_locator()?;
                let locator = self.locator.lock();
                match &*locator {
                    Locator::Ready { rows, .. } => rows
                        .get(&pack(entries[0].row_id))
                        .and_then(RowLocation::leaf),
                    _ => None,
                }
            };
            if let Some(id) = id {
                let mut moved = Vec::new();
                if self.try_leaf_batch(txn_id, entries, &[(id, 0)], 2, &mut moved)? {
                    return if moved.is_empty() {
                        Ok(())
                    } else {
                        self.insert_many(txn_id, moved)
                    };
                }
            }
            return self.apply(txn_id, entries.iter().cloned());
        }
        // Pure deletes never stage a replacement key. Spend their saved
        // scratch on a wider routing window, not a larger undo record.
        let (window, per_op) = if entries.iter().all(|e| e.kind == WalIndexOpKind::Delete) {
            (16384, 64)
        } else {
            // Keep both halves of a full compensation batch in one window.
            (
                if txn_id == 0 { 2048 } else { 1024 },
                96 + std::mem::size_of::<(IndexKey, RowId)>(),
            )
        };
        let mut window = window;
        let _scratch = loop {
            if let Some(charge) = ControlledMemoryCharge::try_new_optional(
                ControlledMemoryCategory::StorageScratch,
                entries.len().min(window) * per_op + PAGE_SIZE,
            ) {
                break charge;
            }
            if window <= 1024 {
                return self.apply(txn_id, entries.iter().cloned());
            }
            window /= 2;
        };
        {
            let _guard = self.structure.read();
            self.initialize_locator()?;
        }
        for chunk in entries.chunks(window) {
            if txn_id != 0 {
                crate::engine::cancel::check_cancelled()?;
            }
            let stride = if chunk.iter().all(|e| e.kind == WalIndexOpKind::Delete) {
                1
            } else if chunk.len() % 2 == 0
                && chunk.chunks_exact(2).all(|pair| {
                    pair[0].kind == WalIndexOpKind::Delete
                        && pair[1].kind == WalIndexOpKind::Insert
                        && pair[0].row_id == pair[1].row_id
                })
            {
                2
            } else {
                self.apply(txn_id, chunk.iter().cloned())?;
                continue;
            };
            let mut order = Vec::with_capacity(chunk.len() / stride);
            // A strictly increasing physical row stream is already unique.
            let ordered = chunk
                .iter()
                .step_by(stride)
                .map(|e| pack(e.row_id))
                .is_sorted_by(|a, b| a < b);
            let mut seen = hashbrown::HashSet::with_capacity_and_hasher(
                if ordered { 0 } else { chunk.len() / stride },
                ahash::RandomState::new(),
            );
            {
                let locator = self.locator.lock();
                if let Locator::Ready { rows, .. } = &*locator {
                    for offset in (0..chunk.len()).step_by(stride) {
                        let row = pack(chunk[offset].row_id);
                        if !ordered && !seen.insert(row) {
                            break;
                        }
                        let leaf = rows.get(&row).and_then(RowLocation::leaf).unwrap_or(0);
                        order.push((leaf, offset));
                    }
                }
            }
            if order.len() != chunk.len() / stride {
                self.apply(txn_id, chunk.iter().cloned())?;
                continue;
            }
            if !order.is_sorted() {
                order.sort_unstable();
            }
            let mut moved = Vec::new();
            for group in order.chunk_by(|a, b| a.0 == b.0) {
                if txn_id != 0 && chunk.len() > 4096 {
                    crate::engine::cancel::check_cancelled()?;
                }
                // Bound latch occupancy independently of the 16-operation
                // limit of each individual WAL inverse.
                let limit = 64;
                for part in group.chunks(limit / stride) {
                    if part[0].0 != 0
                        && self.try_leaf_batch(txn_id, chunk, part, stride, &mut moved)?
                    {
                        continue;
                    }
                    // Removing the last entry of a non-root leaf requires
                    // structural descent. Retry the prefix under fresh latches
                    // so one empty leaf cannot force the entire compensation
                    // group through individual delete/insert publications.
                    let mut remaining = part;
                    if part[0].0 != 0 && part.len() > 1 {
                        let (prefix, last) = part.split_at(part.len() - 1);
                        if self.try_leaf_batch(txn_id, chunk, prefix, stride, &mut moved)? {
                            remaining = last;
                        }
                    }
                    for &(_, i) in remaining {
                        self.apply(txn_id, chunk[i..i + stride].iter().cloned())?;
                    }
                }
            }
            // A key moving outside its original cover must be routed from
            // the root. Reuse the ordinary split-aware, WAL-bounded writer.
            if !moved.is_empty() {
                self.insert_many(txn_id, moved)?;
            }
        }
        Ok(())
    }

    fn try_leaf_batch(
        &self,
        txn_id: u64,
        entries: &[IndexBatchEntry],
        group: &[(u64, usize)],
        stride: usize,
        moved: &mut Vec<(IndexKey, RowId)>,
    ) -> Result<bool, QueryError> {
        let id = group[0].0;
        let _structure = self.structure.read();
        let _leaf = self.leaf_latches[id as usize % self.leaf_latches.len()].lock();
        // Sorting used only hints. A split, free or page reuse may have
        // intervened. Validate again after acquiring both latches.
        {
            let locator = self.locator.lock();
            let Locator::Ready { rows, .. } = &*locator else {
                return Ok(false);
            };
            for &(_, i) in group {
                if rows
                    .get(&pack(entries[i].row_id))
                    .and_then(RowLocation::leaf)
                    != Some(id)
                {
                    return Ok(false);
                }
            }
        }
        let _charge = crate::engine::executor::mem_budget::ControlledMemoryCharge::try_new(
            crate::engine::executor::mem_budget::ControlledMemoryCategory::StorageScratch,
            PAGE_SIZE * 4 + group.len().saturating_sub(8) * 512,
        )?;
        let mut leaf = LeafEdit::new(self.read(id)?, stride == 2)?;
        let start = moved.len();
        let mut changes = smallvec::SmallVec::<[(WalIndexOpKind, Item); 16]>::new();
        for &(_, i) in group {
            let old = Item {
                mbr: decode_key(&entries[i].key)?,
                pointer: pack(entries[i].row_id),
            };
            let Some(slot) = leaf.position(old) else {
                moved.truncate(start);
                return Ok(false);
            };
            changes.push((WalIndexOpKind::Delete, old));
            if let Some(cover) = leaf.cover {
                let new = &entries[i + 1];
                let item = Item {
                    mbr: decode_key(&new.key)?,
                    pointer: old.pointer,
                };
                if cover.contains(&item.mbr) {
                    leaf.put(slot, item);
                    changes.push((WalIndexOpKind::Insert, item));
                    continue;
                }
                moved.push((new.key.clone(), new.row_id));
            }
            // R-tree leaves have no key ordering.
            leaf.remove(slot);
        }
        if leaf.count == 0 && id != self.meta()?.root {
            moved.truncate(start);
            return Ok(false);
        }
        self.publish(BTreeMap::from([(id, leaf.finish())]), txn_id, &changes)?;
        Ok(true)
    }

    pub(super) fn apply(
        &self,
        txn_id: u64,
        entries: impl IntoIterator<Item = IndexBatchEntry>,
    ) -> Result<(), QueryError> {
        self.healthy()?;
        for entry in entries {
            let mbr = decode_key(&entry.key)?;
            let item = Item {
                mbr,
                pointer: pack(entry.row_id),
            };
            if self.try_leaf_change(txn_id, entry.kind, item)? {
                continue;
            }
            let _guard = self.structure.write();
            self.initialize_locator()?;
            let mut edit = Edit::new(self)?;
            match entry.kind {
                WalIndexOpKind::Insert => {
                    if edit
                        .locate(edit.meta.root, item, &mut Vec::new())?
                        .is_some()
                    {
                        continue;
                    }
                    edit.insert_root(item)?;
                }
                WalIndexOpKind::Delete => {
                    let mut path = Vec::new();
                    let Some((leaf, slot)) = edit.locate(edit.meta.root, item, &mut path)? else {
                        continue;
                    };
                    let mut n = edit.node(leaf)?;
                    n.items.remove(slot);
                    edit.put(leaf, n)?;
                    let mut child = leaf;
                    for (parent, slot) in path.into_iter().rev() {
                        let mut n = edit.node(parent)?;
                        if let Some(cover) = edit.node(child)?.cover() {
                            if n.items[slot].mbr.equals(&cover) {
                                break;
                            }
                            n.items[slot].mbr = cover;
                        } else {
                            edit.free(child)?;
                            n.items.remove(slot);
                        }
                        edit.put(parent, n)?;
                        child = parent;
                    }
                    loop {
                        let root = edit.meta.root;
                        let n = edit.node(root)?;
                        edit.meta.height = n.level + 1;
                        if n.level > 0 && n.items.len() == 1 {
                            edit.meta.root = n.items[0].pointer;
                            edit.free(root)?;
                        } else {
                            if n.items.is_empty() && n.level > 0 {
                                edit.meta.height = 1;
                                edit.put(
                                    root,
                                    Node {
                                        level: 0,
                                        items: Vec::new(),
                                    },
                                )?;
                            }
                            break;
                        }
                    }
                }
            }
            edit.publish(txn_id, &[(entry.kind, item)])?;
        }
        Ok(())
    }
    fn try_leaf_change(
        &self,
        txn_id: u64,
        kind: WalIndexOpKind,
        item: Item,
    ) -> Result<bool, QueryError> {
        let _structure = self.structure.read();
        let mut location = self.cached_leaf(item);
        if location.is_none() {
            self.initialize_locator()?;
            location = self.cached_leaf(item);
        }
        let Some(location) = location else {
            return Ok(false);
        };
        let _charge = crate::engine::executor::mem_budget::ControlledMemoryCharge::try_new(
            crate::engine::executor::mem_budget::ControlledMemoryCategory::StorageScratch,
            PAGE_SIZE * 4,
        )?;
        let id = if kind == WalIndexOpKind::Delete {
            // The structure latch prevents splits and page reuse. Check the
            // exact key once, under the leaf latch, even for a locator hit.
            let Some(id) = location else {
                return Ok(true);
            };
            id
        } else {
            if let Some(id) = location {
                let node = self.node(id)?;
                if node.items.iter().any(|e| e.matches(item)) {
                    return Ok(true);
                }
            }
            let meta = self.meta()?;
            let mut id = meta.root;
            for level in (1..meta.height).rev() {
                // Validate and route in one pass without materializing the node.
                let child = self.pool.with_raw_page(self.page_key(id), |image| {
                    let mut best: Option<Item> = None;
                    let actual = Node::visit(image, |candidate| {
                        if candidate.mbr.contains(&item.mbr)
                            && best.is_none_or(|old| compare_cover(&candidate, &old).is_lt())
                        {
                            best = Some(candidate);
                        }
                    })?;
                    if actual != level {
                        return Err(corrupt("unbalanced child"));
                    }
                    Ok(best.map(|c| c.pointer))
                })?;
                let Some(child) = child else {
                    return Ok(false);
                };
                if child == 0 || child >= meta.next {
                    return Err(corrupt("invalid child id"));
                }
                id = child;
            }
            id
        };
        let _leaf = self.leaf_latches[id as usize % self.leaf_latches.len()].lock();
        let mut leaf = LeafEdit::new(self.read(id)?, false)?;
        match kind {
            WalIndexOpKind::Insert => {
                if leaf.position(item).is_some() {
                    return Ok(true);
                }
                if leaf.count == CAPACITY {
                    return Ok(false);
                }
                leaf.put(leaf.count, item);
                leaf.count += 1;
            }
            WalIndexOpKind::Delete => {
                let Some(slot) = leaf.position(item) else {
                    return Ok(true);
                };
                if leaf.count == 1 && id != self.meta()?.root {
                    return Ok(false);
                }
                leaf.remove(slot);
            }
        }
        self.publish(
            BTreeMap::from([(id, leaf.finish())]),
            txn_id,
            &[(kind, item)],
        )?;
        Ok(true)
    }

    pub(super) fn validate(&self) -> Result<(), QueryError> {
        let _guard = self.structure.read();
        self.validate_optimistic()
    }

    /// The caller proves that no outer IndexFile mutation spans this scan.
    pub(super) fn validate_optimistic(&self) -> Result<(), QueryError> {
        let meta = self.meta()?;
        let mut charge = crate::engine::executor::mem_budget::ControlledMemoryCharge::try_new(
            crate::engine::executor::mem_budget::ControlledMemoryCategory::StorageScratch,
            PAGE_SIZE * 4,
        )?;
        let mut seen = HashSet::new();
        let mut rows = HashSet::new();
        let mut stack = vec![(meta.root, None, None)];
        while let Some((id, level, cover)) = stack.pop() {
            crate::engine::cancel::check_cancelled()?;
            charge.try_grow(128)?;
            if id == 0 || id >= meta.next || !seen.insert(id) {
                return Err(corrupt("invalid page reachability"));
            }
            let n = self.node(id)?;
            if level.is_some_and(|v| v != n.level) {
                return Err(corrupt("unbalanced levels"));
            }
            if let (Some(parent), Some(child)) = (cover, n.cover()) {
                if !Mbr::contains(&parent, &child) {
                    return Err(corrupt("parent does not cover child"));
                }
            }
            for e in n.items {
                if n.level == 0 {
                    charge.try_grow(256)?;
                    if !rows.insert((key(e.mbr), e.pointer)) {
                        return Err(corrupt("duplicate entry"));
                    }
                } else {
                    charge.try_grow(72)?;
                    stack.push((e.pointer, Some(n.level - 1), Some(e.mbr)));
                }
            }
        }
        let mut free = meta.free;
        while free != 0 {
            crate::engine::cancel::check_cancelled()?;
            charge.try_grow(128)?;
            if free >= meta.next || !seen.insert(free) {
                return Err(corrupt("invalid free list"));
            }
            let p = self.read(free)?;
            validate_page(&p)?;
            if p[24] != 2 {
                return Err(corrupt("invalid free page"));
            }
            free = read_u64(&p, 32);
        }
        if seen.len() as u64 != meta.next - 1 {
            return Err(corrupt("unreachable pages"));
        }
        Ok(())
    }
    pub(super) fn quick_validate(path: PathBuf) -> Result<(), QueryError> {
        if path.with_extension("rtree.failed").exists() {
            return Err(corrupt(
                "incomplete page publication; WAL recovery required",
            ));
        }
        if path.with_extension("rtree.corrupt").exists() {
            return Err(corrupt("persistent corruption requires explicit repair"));
        }
        let index_id = persistent_index_id(&path);
        let mut file = File::open(path).map_err(io_err)?;
        let meta = Meta::decode(&read_index_page(&mut file, 0)?)?;
        if meta.index_id != index_id {
            return Err(corrupt("index identity mismatch"));
        }
        if Node::decode(&read_index_page(&mut file, meta.root)?)?.level + 1 != meta.height {
            return Err(corrupt("root height mismatch"));
        }
        Ok(())
    }
}
// Edits live under the exclusive structure latch. Only the final image
// of a dirty node is encoded and checksummed, even when a batch revisits it.
enum StagedPage {
    Node(Node),
    Free(u64),
}

struct Edit<'a> {
    tree: &'a SpatialIndexFile,
    meta: Meta,
    original: Meta,
    original_root: Option<Node>,
    pages: BTreeMap<u64, StagedPage>,
    charge: crate::engine::executor::mem_budget::ControlledMemoryCharge,
}
impl<'a> Edit<'a> {
    fn new(tree: &'a SpatialIndexFile) -> Result<Self, QueryError> {
        let meta = tree.meta()?;
        Ok(Self {
            tree,
            meta,
            original: meta,
            original_root: None,
            pages: BTreeMap::new(),
            charge: crate::engine::executor::mem_budget::ControlledMemoryCharge::try_new(
                crate::engine::executor::mem_budget::ControlledMemoryCategory::StorageScratch,
                PAGE_SIZE * 4,
            )?,
        })
    }
    fn node(&self, id: u64) -> Result<Node, QueryError> {
        if id == 0 || id >= self.meta.next {
            return Err(corrupt("invalid child id"));
        }
        match self.pages.get(&id) {
            Some(StagedPage::Node(n)) => Ok(n.copy_for_edit()),
            Some(StagedPage::Free(_)) => Err(corrupt("expected tree page")),
            None => {
                if id == self.original.root {
                    if let Some(root) = &self.original_root {
                        return Ok(root.copy_for_edit());
                    }
                }
                self.tree.node(id)
            }
        }
    }

    fn publish(self, txn_id: u64, changes: &[(WalIndexOpKind, Item)]) -> Result<(), QueryError> {
        let mut images = BTreeMap::new();
        if self.meta != self.original {
            images.insert(0, self.meta.encode());
        }
        for (id, staged) in self.pages {
            let image = match staged {
                StagedPage::Node(n) => n.encode_body()?,
                StagedPage::Free(next) => {
                    let mut p = page(2);
                    write_u64(&mut p, 32, next);
                    p
                }
            };
            images.insert(id, image);
        }
        self.tree.publish(images, txn_id, changes)
    }

    fn stage(&mut self, id: u64, page: StagedPage) -> Result<(), QueryError> {
        if !self.pages.contains_key(&id) {
            if self.pages.len() >= MAX_BATCH_PAGES {
                return Err(corrupt("tree too deep"));
            }
            self.charge.try_grow(PAGE_SIZE)?;
        }
        self.pages.insert(id, page);
        Ok(())
    }

    fn put(&mut self, id: u64, n: Node) -> Result<(), QueryError> {
        self.stage(id, StagedPage::Node(n))
    }

    fn allocate(&mut self) -> Result<u64, QueryError> {
        if self.meta.free != 0 {
            let id = self.meta.free;
            self.meta.free = match self.pages.get(&id) {
                Some(StagedPage::Free(next)) => *next,
                Some(StagedPage::Node(_)) => return Err(corrupt("invalid free page")),
                None => {
                    let p = self.tree.read(id)?;
                    validate_page(&p)?;
                    if p[24] != 2 {
                        return Err(corrupt("invalid free page"));
                    }
                    read_u64(&p, 32)
                }
            };
            Ok(id)
        } else {
            let id = self.meta.next;
            self.meta.next = self
                .meta
                .next
                .checked_add(1)
                .ok_or_else(|| corrupt("page id overflow"))?;
            Ok(id)
        }
    }
    fn free(&mut self, id: u64) -> Result<(), QueryError> {
        self.stage(id, StagedPage::Free(self.meta.free))?;
        self.meta.free = id;
        Ok(())
    }
    fn locate(
        &self,
        id: u64,
        item: Item,
        path: &mut Vec<(u64, usize)>,
    ) -> Result<Option<(u64, usize)>, QueryError> {
        if self.pages.is_empty() && self.tree.known_absent(item.pointer) {
            return Ok(None);
        }
        if path.len() > 64 {
            return Err(corrupt("cyclic tree"));
        }
        let n = self.node(id)?;
        if n.level == 0 {
            let found = n
                .items
                .iter()
                .position(|e| e.pointer == item.pointer && e.mbr.equals(&item.mbr))
                .map(|i| (id, i));
            if found.is_some() && self.pages.is_empty() {
                self.tree.locator.lock().relocate(item.pointer, id);
            }
            return Ok(found);
        }
        for (i, e) in n.items.iter().enumerate() {
            if e.mbr.contains(&item.mbr) {
                path.push((id, i));
                if let Some(found) = self.locate(e.pointer, item, path)? {
                    return Ok(Some(found));
                }
                path.pop();
            }
        }
        Ok(None)
    }
    fn insert_root(&mut self, item: Item) -> Result<(), QueryError> {
        if let Some(pair) = self.insert(self.meta.root, self.meta.height - 1, item)? {
            if self.meta.height > 64 {
                return Err(corrupt("tree too deep"));
            }
            let id = self.allocate()?;
            self.put(
                id,
                Node {
                    level: self.meta.height,
                    items: pair.into(),
                },
            )?;
            self.meta.root = id;
            self.meta.height += 1;
        }
        Ok(())
    }

    // Carry new child bounds up on a split. Without a split, the old
    // envelope union the inserted MBR still covers every descendant.
    fn insert(&mut self, id: u64, level: u16, item: Item) -> Result<Option<[Item; 2]>, QueryError> {
        let mut n = self.node(id)?;
        if n.level != level {
            return Err(corrupt("unbalanced child"));
        }
        if level == 0 {
            n.items.push(item);
        } else {
            let slot = choose_child(&n.items, item.mbr)?;
            let child = n.items[slot];
            if let Some([left, right]) = self.insert(child.pointer, level - 1, item)? {
                n.items[slot] = left;
                n.items.push(right);
            } else if child.mbr.contains(&item.mbr) {
                return Ok(None);
            } else {
                n.items[slot].mbr = child.mbr.union(&item.mbr);
            }
        }
        if n.items.len() <= CAPACITY {
            self.put(id, n)?;
            return Ok(None);
        }
        let (a, b) = split(n.items);
        let sibling = self.allocate()?;
        let left = Node { level, items: a };
        let right = Node { level, items: b };
        let pair = [
            Item {
                mbr: left.cover().ok_or_else(|| corrupt("empty split page"))?,
                pointer: id,
            },
            Item {
                mbr: right
                    .cover()
                    .ok_or_else(|| corrupt("empty split sibling"))?,
                pointer: sibling,
            },
        ];
        self.put(id, left)?;
        self.put(sibling, right)?;
        Ok(Some(pair))
    }
}

// A containing child needs no enlargement. Compute tie breakers
// only for overlapping covers. An uncovered item needs a full edit.
fn compare_cover(a: &Item, b: &Item) -> std::cmp::Ordering {
    margin(a.mbr)
        .total_cmp(&margin(b.mbr))
        .then_with(|| a.mbr.area().total_cmp(&b.mbr.area()))
        .then_with(|| a.pointer.cmp(&b.pointer))
}

fn containing_slot(items: &[Item], mbr: Mbr) -> Option<usize> {
    items
        .iter()
        .enumerate()
        .filter(|(_, child)| child.mbr.contains(&mbr))
        .min_by(|(_, a), (_, b)| compare_cover(a, b))
        .map(|(slot, _)| slot)
}

fn containing_child(items: &[Item], mbr: Mbr) -> Option<u64> {
    containing_slot(items, mbr).map(|slot| items[slot].pointer)
}

fn choose_child(items: &[Item], mbr: Mbr) -> Result<usize, QueryError> {
    // As in windowed insertion, prefer an existing cover before scoring growth.
    if let Some(slot) = containing_slot(items, mbr) {
        return Ok(slot);
    }
    items
        .iter()
        .enumerate()
        .map(|(i, item)| {
            let cover = item.mbr.union(&mbr);
            let area = item.mbr.area();
            let growth = cover.area() - area;
            (
                i,
                if growth.is_nan() {
                    f64::INFINITY
                } else {
                    growth
                },
                margin(cover),
                area,
                item.pointer,
            )
        })
        .min_by(|a, b| {
            a.1.total_cmp(&b.1)
                .then_with(|| a.2.total_cmp(&b.2))
                .then_with(|| a.3.total_cmp(&b.3))
                .then_with(|| a.4.cmp(&b.4))
        })
        .map(|score| score.0)
        .ok_or_else(|| corrupt("empty internal page"))
}
fn margin(mbr: Mbr) -> f64 {
    (mbr.maxx - mbr.minx).abs() + (mbr.maxy - mbr.miny).abs()
}
// Compare legal R-tree cuts along both axes. A prefix/suffix sweep
// bounds the work after sorting to O(CAPACITY), including overlapping
// and degenerate rectangles. Keep scratch off recursive insert frames.
#[derive(Clone, Copy, Debug)]
struct SplitScore {
    overlap: f64,
    area: f64,
    margin: f64,
    imbalance: usize,
}

impl SplitScore {
    fn new(a: Mbr, b: Mbr, left: usize, right: usize) -> Self {
        let dx = a.maxx.min(b.maxx) - a.minx.max(b.minx);
        let dy = a.maxy.min(b.maxy) - a.miny.max(b.miny);
        let area = a.area() + b.area();
        Self {
            overlap: if dx > 0.0 && dy > 0.0 { dx * dy } else { 0.0 },
            area: if area.is_nan() { f64::INFINITY } else { area },
            margin: margin(a) + margin(b),
            imbalance: left.abs_diff(right),
        }
    }

    fn better_than(self, other: Self) -> bool {
        self.overlap
            .total_cmp(&other.overlap)
            .then_with(|| self.area.total_cmp(&other.area))
            .then_with(|| self.margin.total_cmp(&other.margin))
            .then_with(|| self.imbalance.cmp(&other.imbalance))
            .is_lt()
    }
}

fn sort_axis(items: &mut [Item], axis: usize) {
    let coord = |m: Mbr| match axis {
        0 => m.minx,
        1 => m.miny,
        2 => m.maxx,
        _ => m.maxy,
    };
    items.sort_unstable_by(|a, b| {
        coord(a.mbr)
            .total_cmp(&coord(b.mbr))
            .then_with(|| a.pointer.cmp(&b.pointer))
            // MVCC versions can have the same row id and axis ordinate.
            // Re-sorting the winning axis must reproduce the scored cut.
            .then_with(|| a.mbr.minx.total_cmp(&b.mbr.minx))
            .then_with(|| a.mbr.miny.total_cmp(&b.mbr.miny))
            .then_with(|| a.mbr.maxx.total_cmp(&b.mbr.maxx))
            .then_with(|| a.mbr.maxy.total_cmp(&b.mbr.maxy))
    });
}

// On a split, sort one machine word per entry instead of moving whole
// rectangles through two sorts. The low bits carry a slot number, never a
// rounded coordinate: refine every prefix tie with the full MVCC ordering.
fn point_order(items: &[Item], axis: usize) -> Vec<Item> {
    const MASK: u64 = (CAPACITY + 1).next_power_of_two() as u64 - 1;
    let mut keys = [0u64; CAPACITY + 1];
    for (i, item) in items.iter().enumerate() {
        let x = if axis == 0 {
            item.mbr.minx
        } else {
            item.mbr.miny
        };
        keys[i] = (crate::util::ordered_float::f64_to_order_u64(x) & !MASK) | i as u64;
    }
    keys.sort_unstable();
    let mut ordered = Vec::with_capacity(items.len());
    for group in keys.chunk_by(|a, b| (a & !MASK) == (b & !MASK)) {
        let start = ordered.len();
        ordered.extend(group.iter().map(|key| items[(key & MASK) as usize]));
        if group.len() > 1 {
            sort_axis(&mut ordered[start..], axis);
        }
    }
    ordered
}

#[inline(never)]
fn split(mut items: Vec<Item>) -> (Vec<Item>, Vec<Item>) {
    let len = items.len();
    debug_assert_eq!(len, CAPACITY + 1);
    if items.iter().all(|item| item.mbr.equals(&items[0].mbr)) {
        items.sort_unstable_by_key(|item| item.pointer);
        let right = items.split_off(len / 2);
        return (items, right);
    }
    // For point data, sorting by upper bounds repeats the same two orders.
    let axes = if items
        .iter()
        .all(|e| e.mbr.minx == e.mbr.maxx && e.mbr.miny == e.mbr.maxy)
    {
        2
    } else {
        4
    };
    let mut best: Option<(SplitScore, usize, usize)> = None;
    let mut suffix = [items[0].mbr; CAPACITY + 2 - MIN_FILL * 2];
    // A page of scratch is already reserved by the edit. Keep both
    // point orders so the winning X cut never needs a third full sort.
    let mut first_order = None;
    for axis in 0..axes {
        if axes == 2 {
            let ordered = point_order(&items, axis);
            if axis == 1 {
                first_order = Some(items);
            }
            items = ordered;
        } else {
            sort_axis(&mut items, axis);
        }
        let mut right = items[len - 1].mbr;
        for i in (MIN_FILL..len - 1).rev() {
            right = right.union(&items[i].mbr);
            if i <= len - MIN_FILL {
                suffix[i - MIN_FILL] = right;
            }
        }
        let mut left = items[0].mbr;
        for i in 2..=len - MIN_FILL {
            left = left.union(&items[i - 1].mbr);
            if i >= MIN_FILL {
                let score = SplitScore::new(left, suffix[i - MIN_FILL], i, len - i);
                if best.is_none_or(|(old, _, _)| score.better_than(old)) {
                    best = Some((score, axis, i));
                }
            }
        }
    }
    let (_, axis, cut) = best.expect("at least one legal split");
    if axis != axes - 1 {
        if let Some(order) = first_order {
            items = order;
        } else {
            sort_axis(&mut items, axis);
        }
    }
    let right = items.split_off(cut);
    (items, right)
}

// The inverse is linked into the user's WAL chain BEFORE publishing redo-only
// pages. Native recovery has no catalog and cannot rely on heap-derived repair.
fn encode_inverse(changes: &[(WalIndexOpKind, Item)]) -> Result<Vec<u8>, QueryError> {
    if changes.is_empty() || changes.len() > 16 {
        return Err(corrupt("invalid spatial undo batch"));
    }
    let mut bytes = Vec::with_capacity(4 + changes.len() * 41);
    bytes.extend_from_slice(&(changes.len() as u32).to_le_bytes());
    for (kind, item) in changes.iter().rev() {
        bytes.push(if *kind == WalIndexOpKind::Insert {
            2
        } else {
            1
        });
        for v in [item.mbr.minx, item.mbr.miny, item.mbr.maxx, item.mbr.maxy] {
            bytes.extend_from_slice(&v.to_le_bytes());
        }
        bytes.extend_from_slice(&item.pointer.to_le_bytes());
    }
    Ok(bytes)
}
pub(super) fn decode_inverse(bytes: &[u8]) -> Result<Vec<IndexBatchEntry>, QueryError> {
    if bytes.len() < 4 {
        return Err(corrupt("truncated spatial undo"));
    }
    let count = read_u32(bytes, 0) as usize;
    if count == 0 || count > 16 || bytes.len() != 4 + count * 41 {
        return Err(corrupt("invalid spatial undo length"));
    }
    let mut out = Vec::with_capacity(count);
    for entry in bytes[4..].chunks_exact(41) {
        let kind = match entry[0] {
            1 => WalIndexOpKind::Insert,
            2 => WalIndexOpKind::Delete,
            _ => return Err(corrupt("invalid spatial undo kind")),
        };
        let m = Mbr::new(
            f64::from_bits(read_u64(entry, 1)),
            f64::from_bits(read_u64(entry, 9)),
            f64::from_bits(read_u64(entry, 17)),
            f64::from_bits(read_u64(entry, 25)),
        );
        validate_mbr(m)?;
        let row = read_u64(entry, 33);
        if row >> 48 != 0 {
            return Err(corrupt("invalid spatial undo row"));
        }
        out.push(IndexBatchEntry {
            kind,
            key: key(m),
            row_id: unpack(row),
        });
    }
    Ok(out)
}

/// Own the decompressed image and its reservation through the last applied page.
pub(super) struct DecodedBatch {
    bytes: Vec<u8>,
    _charge: crate::engine::executor::mem_budget::ControlledMemoryCharge,
}
impl DecodedBatch {
    fn pages(&self) -> impl Iterator<Item = (u64, &[u8])> {
        self.bytes[53..]
            .chunks_exact(8 + PAGE_SIZE)
            .map(|entry| (read_u64(entry, 0), &entry[8..]))
    }
}

/// Validate the entire batch before allowing a prefix to reach disk.
pub(super) fn batch_pages(encoded: &[u8]) -> Result<DecodedBatch, QueryError> {
    if encoded.len() < 4 {
        return Err(corrupt("truncated compressed WAL batch"));
    }
    let length = read_u32(encoded, 0) as usize;
    if length < 53 || length > 53 + MAX_BATCH_PAGES * (8 + PAGE_SIZE) {
        return Err(corrupt("invalid compressed WAL batch"));
    }
    let charge = crate::engine::executor::mem_budget::ControlledMemoryCharge::try_new(
        crate::engine::executor::mem_budget::ControlledMemoryCategory::StorageScratch,
        length + MAX_BATCH_PAGES * 64,
    )?;
    let decoded = lz4_flex::decompress_size_prepended(encoded)
        .map_err(|_| corrupt("invalid compressed WAL batch"))?;
    let count = read_u32(&decoded, 49) as usize;
    if count == 0 || count > MAX_BATCH_PAGES || decoded.len() != 53 + count * (8 + PAGE_SIZE) {
        return Err(corrupt("invalid WAL batch length"));
    }
    let batch = DecodedBatch {
        bytes: decoded,
        _charge: charge,
    };
    let mut seen = HashSet::new();
    for (id, image) in batch.pages() {
        if !seen.insert(id) {
            return Err(corrupt("duplicate WAL page"));
        }
        validate_page(image)?;
    }
    Ok(batch)
}
pub(super) fn redo(data_dir: &Path, path: &str, bytes: &[u8], lsn: u64) -> Result<(), QueryError> {
    redo_batch(data_dir, path, &batch_pages(bytes)?, lsn)
}

pub(super) fn redo_batch(
    data_dir: &Path,
    path: &str,
    batch: &DecodedBatch,
    lsn: u64,
) -> Result<(), QueryError> {
    if !path.ends_with(".rtree")
        || path.split('/').any(|p| p == "..")
        || Path::new(path).is_absolute()
    {
        return Err(corrupt("invalid WAL path"));
    }
    for (id, image) in batch.pages() {
        redo_page_update(data_dir, path, id, lsn, image)?;
    }
    let marker = data_dir.join(path).with_extension("rtree.failed");
    if let Ok(bytes) = fs::read(&marker) {
        if bytes.len() == 8 && read_u64(&bytes, 0) <= lsn {
            fs::remove_file(marker).map_err(io_err)?;
        }
    }
    Ok(())
}

/// Old keys must be registered on replicas before publishing their removal.
pub(super) fn deleted_key(
    batch: &DecodedBatch,
) -> Result<Option<(u64, IndexKey, RowId)>, QueryError> {
    let bytes = batch.bytes.as_slice();
    if bytes[8] == 0 {
        return Ok(None);
    }
    if bytes[8] != 1 {
        return Err(corrupt("invalid WAL operation"));
    }
    let m = Mbr::new(
        f64::from_bits(read_u64(bytes, 9)),
        f64::from_bits(read_u64(bytes, 17)),
        f64::from_bits(read_u64(bytes, 25)),
        f64::from_bits(read_u64(bytes, 33)),
    );
    validate_mbr(m)?;
    Ok(Some((
        read_u64(bytes, 0),
        key(m),
        unpack(read_u64(bytes, 41)),
    )))
}
impl SpatialIndexFile {
    pub(super) fn replay(
        &self,
        data_dir: &Path,
        batch: &DecodedBatch,
        lsn: u64,
    ) -> Result<(), QueryError> {
        let _guard = self.structure.write();
        self.routing_epoch.fetch_add(1, Ordering::Relaxed);
        // Redo replaces leaves without logical insert/delete notifications.
        // Any warmed row locator is now unsafe, even on a read-only replica.
        *self.locator.lock() = Locator::Uninitialized;
        if let Err(err) = redo_batch(data_dir, &self.rel_path, batch, lsn)
            .and_then(|_| self.pool.discard_pages_for_path(&self.path))
        {
            self.fail_publication(lsn);
            return Err(err);
        }
        self.next_page.store(self.meta()?.next, Ordering::Release);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn release_format_golden_spatial_pages() {
        use crate::storage::format_golden::golden;
        let mut meta = Meta {
            root: 1,
            next: 2,
            free: 0,
            index_id: 17,
            height: 1,
        }
        .encode();
        stamp_page_owner(&mut meta, &[0xa5; 16], 0);
        set_page_lsn_if_formatted(&mut meta, 17);
        golden!("spatial-meta", &meta);
        let mut node = Node {
            level: 0,
            items: Vec::new(),
        }
        .encode()
        .unwrap();
        stamp_page_owner(&mut node, &[0xa5; 16], 1);
        set_page_lsn_if_formatted(&mut node, 17);
        golden!("spatial-page", &node);
    }

    use super::*;
    pub(super) fn directory() -> tempfile::TempDir {
        fs::create_dir_all("/tmp/mydb").unwrap();
        tempfile::tempdir_in("/tmp/mydb").unwrap()
    }
    pub(super) fn open(dir: &Path, create: bool) -> SpatialIndexFile {
        let log = Arc::new(parking_lot::Mutex::new(LogManager::open(dir).unwrap()));
        let pool = BufferPool::new(
            128,
            log.clone(),
            DurabilityMode::Strict,
            Duration::from_millis(DEFAULT_LOCK_WAIT_MS),
        );
        SpatialIndexFile::open(
            dir.join("objects/indexes/99/1/1.rtree"),
            log,
            DurabilityMode::Strict,
            pool,
            create,
        )
        .unwrap()
    }
    fn entry(i: u32, kind: WalIndexOpKind) -> IndexBatchEntry {
        let x = ((i as u64 * 7919) % 1009) as f64;
        let y = ((i as u64 * 104729) % 1013) as f64;
        IndexBatchEntry {
            kind,
            key: key(Mbr::new(x, y, x + (i % 7) as f64, y + (i % 11) as f64)),
            row_id: RowId {
                page_id: i / 100,
                slot_id: (i % 100) as u16,
            },
        }
    }
    #[test]
    fn spatial_leaf_edit_validates_unrelated_slots_and_matches_reencoding() {
        let mut node = Node {
            level: 0,
            items: (0..CAPACITY)
                .map(|i| Item {
                    pointer: i as u64,
                    mbr: Mbr::new(i as f64, -0.0, i as f64 + 1.0, 3.0),
                })
                .collect(),
        };
        let original = node.encode().unwrap();
        for offset in [HEADER + 40, HEADER + 40 + 32] {
            let mut damaged = original.clone();
            write_u64(&mut damaged, offset, f64::NAN.to_bits());
            refresh_page_checksum(&mut damaged);
            assert!(LeafEdit::new(damaged, false).is_err());
        }
        let mut edit = LeafEdit::new(original, true).unwrap();
        assert!(edit.cover.unwrap().equals(&node.cover().unwrap()));
        for i in [0, 3, 7, CAPACITY - 4] {
            assert_eq!(edit.position(node.items[i]), Some(i));
            edit.remove(i);
            node.items.swap_remove(i);
        }
        let mut image = edit.finish();
        refresh_page_checksum(&mut image);
        assert_eq!(image, node.encode().unwrap());
        assert_eq!(RowLocation::single(u32::MAX as u64 + 1).leaf(), None);
    }

    #[test]
    fn spatial_point_wal_round_trips_full_sparse_and_mixed_leaves() {
        let mut seed = 0x2468_1357_ace0_0001u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for count in [16, 17, 48, 255, CAPACITY - 1, CAPACITY] {
            for mode in 0..5 {
                let mut items = Vec::new();
                for i in 0..count {
                    let x = match mode {
                        0 => -0.0,
                        1 => (i % 3) as f64,
                        2 => f64::from_bits(1u64 << (i % 63)),
                        _ => (next() as i64) as f64 / 13.0,
                    };
                    let y = if mode == 0 || mode == 3 {
                        0.0
                    } else {
                        next() as f64 / 7.0
                    };
                    items.push(Item {
                        pointer: if mode <= 1 { i as u64 } else { next() >> 16 },
                        mbr: Mbr::new(x, y, x, y),
                    });
                }
                let mut raw = vec![0; 61];
                write_u32(&mut raw, 49, 1);
                write_u64(&mut raw, 53, 5);
                raw.extend_from_slice(&Node { level: 0, items }.encode().unwrap());
                let encoded = point_leaf_redo(&raw).unwrap();
                assert_eq!(batch_pages(&encoded).unwrap().bytes, raw);
                // Even a late mismatch must fall back to general compression.
                raw[61 + HEADER + 40 * (count - 1) + 16] ^= 1;
                assert!(point_leaf_redo(&raw).is_none());
            }
        }
    }

    #[test]
    fn spatial_split_wal_round_trips_full_internal_runs_and_nonzero_padding() {
        for count in [2, 17, CAPACITY - 1, CAPACITY] {
            let mut raw = vec![0; 53];
            write_u32(&mut raw, 49, 4);
            let meta = Meta {
                root: 3,
                next: 4,
                free: 0,
                index_id: 1,
                height: 2,
            }
            .encode();
            raw.extend_from_slice(&0u64.to_le_bytes());
            raw.extend_from_slice(&meta);
            for id in 1..=3u64 {
                let level = u16::from(id == 3);
                let n = if level == 0 { CAPACITY / 2 } else { count };
                let items = (0..n)
                    .map(|i| {
                        let x = if i % 3 == 0 {
                            -0.0
                        } else {
                            (i / 5) as f64 / 7.0
                        };
                        let mbr = if level == 0 {
                            Mbr::new(x, -0.0, x, -0.0)
                        } else if i >= n / 2 {
                            Mbr::new(0.0, 0.0, 0.0, 0.0)
                        } else {
                            Mbr::new(x, -1e100, x + 0.5, i as f64)
                        };
                        Item {
                            mbr,
                            pointer: i as u64 + 1,
                        }
                    })
                    .collect();
                let mut image = Node { level, items }.encode().unwrap();
                if id == 2 {
                    image[PAGE_SIZE - 1] = 19;
                    refresh_page_checksum(&mut image);
                }
                raw.extend_from_slice(&id.to_le_bytes());
                raw.extend_from_slice(&image);
            }
            let encoded = point_leaf_redo(&raw).unwrap();
            assert_eq!(batch_pages(&encoded).unwrap().bytes, raw);
            raw[61 + PAGE_SIZE - 1] = 1;
            assert!(point_leaf_redo(&raw).is_none());
        }
    }

    #[test]
    fn spatial_point_split_matches_exact_order_across_prefix_ties() {
        let items = (0..=CAPACITY)
            .rev()
            .map(|i| {
                let x = match i % 5 {
                    0 => -0.0,
                    1 => 0.0,
                    2 => f64::from_bits(1.0f64.to_bits() + i as u64),
                    3 => -f64::from_bits(i as u64),
                    _ => f64::MAX,
                };
                let y = (i % 9) as f64;
                Item {
                    mbr: Mbr::new(x, y, x, y),
                    pointer: (i % 13) as u64,
                }
            })
            .collect::<Vec<_>>();
        for axis in 0..2 {
            let mut expected = items.clone();
            sort_axis(&mut expected, axis);
            let actual = point_order(&items, axis);
            assert_eq!(
                Node::encode_items(0, &actual[..CAPACITY]).unwrap(),
                Node::encode_items(0, &expected[..CAPACITY]).unwrap()
            );
            assert_eq!(
                Node::encode_items(0, &actual[CAPACITY..]).unwrap(),
                Node::encode_items(0, &expected[CAPACITY..]).unwrap()
            );
        }
    }

    #[test]
    fn spatial_locator_growth_preserves_versions_and_relocations() {
        let dir = directory();
        let tree = open(dir.path(), true);
        let _structure = tree.structure.write();
        tree.initialize_locator().unwrap();
        let mut locator = tree.locator.lock();
        // Stride through heap pages with sparse slots as well as adjacent ids.
        let row = |i: u64| ((i / 41) << 16) | ((i % 41) * 13);
        for i in 0..120_000 {
            locator.insert(row(i), 1);
            if i % 7 == 0 {
                locator.insert(row(i), 2);
            }
        }
        for i in 0..120_000 {
            if i % 7 == 0 {
                locator.remove(row(i));
            }
            locator.relocate(row(i), 3);
            if i % 5 == 0 {
                locator.remove(row(i));
            }
        }
        let Locator::Ready { rows, .. } = &*locator else {
            panic!("unexpected locator fallback");
        };
        for i in 0..120_000 {
            let actual = rows.get(&row(i));
            if i % 5 == 0 {
                assert!(actual.is_none());
            } else {
                assert_eq!(actual.and_then(RowLocation::leaf), Some(3));
            }
        }
    }

    #[test]
    fn spatial_compensation_empty_leaf_batches_prefix_before_root_collapse() {
        let dir = directory();
        let tree = open(dir.path(), true);
        let mut entries = (0..600u16)
            .map(|i| {
                let x = i as f64;
                IndexEntry {
                    key: key(Mbr::new(x, x, x + 1.0, x + 2.0)),
                    row_id: RowId::new(7, i),
                }
            })
            .collect::<Vec<_>>();
        entries.sort();
        tree.build_sorted(entries.into_iter().map(Ok)).unwrap();
        let root = tree.node(tree.meta().unwrap().root).unwrap();
        assert_eq!(root.items.len(), 2);
        let leaf = tree.node(root.items[0].pointer).unwrap();
        let deletes = leaf
            .items
            .iter()
            .map(|item| IndexBatchEntry {
                key: key(item.mbr),
                row_id: unpack(item.pointer),
                kind: WalIndexOpKind::Delete,
            })
            .collect::<Vec<_>>();
        let mut expected = tree
            .node(root.items[1].pointer)
            .unwrap()
            .items
            .iter()
            .map(|item| (key(item.mbr), unpack(item.pointer)))
            .collect::<Vec<_>>();
        expected.sort();
        let base = tree.log.lock().last_lsn();
        tree.apply_batch(0, &deletes).unwrap();
        tree.validate().unwrap();
        assert_eq!(tree.meta().unwrap().height, 1);
        let mut actual = tree.entries().unwrap();
        actual.sort();
        assert_eq!(actual, expected);
        let last = tree.log.lock().last_lsn();
        LogManager::sync_durable_to(&tree.log, last).unwrap();
        let scan = LogManager::scan(dir.path()).unwrap();
        let mut publications = 0;
        for record in scan.records.iter().filter(|r| r.lsn > base) {
            match &record.payload {
                WalPayload::SpatialPageBatch { bytes, .. } => {
                    let batch = batch_pages(bytes).unwrap();
                    assert_eq!(deleted_key(&batch).unwrap().unwrap().0, 0);
                    publications += 1;
                }
                WalPayload::SpatialIndexUndo { .. } => panic!("unexpected compensation undo"),
                _ => {}
            }
        }
        // Even the final group needs at most a prefix and one structural edit.
        assert!(publications <= deletes.len().div_ceil(64) + 1);
    }

    #[test]
    fn spatial_compensation_coalesces_deletes_without_user_inverses() {
        let dir = directory();
        let tree = open(dir.path(), true);
        tree.apply(0, (0..200).map(|i| entry(i, WalIndexOpKind::Insert)))
            .unwrap();
        let base = tree.log.lock().last_lsn();
        let deletes = (0..130)
            .map(|i| entry(i, WalIndexOpKind::Delete))
            .collect::<Vec<_>>();
        tree.apply_batch(0, &deletes).unwrap();
        tree.validate().unwrap();
        let mut actual = tree.entries().unwrap();
        actual.sort();
        let mut expected = (130..200)
            .map(|i| {
                let e = entry(i, WalIndexOpKind::Insert);
                (e.key, e.row_id)
            })
            .collect::<Vec<_>>();
        expected.sort();
        assert_eq!(actual, expected);
        let last = tree.log.lock().last_lsn();
        LogManager::sync_durable_to(&tree.log, last).unwrap();
        let scan = LogManager::scan(dir.path()).unwrap();
        let mut writes = 0;
        for r in scan.records.iter().filter(|r| r.lsn > base) {
            match &r.payload {
                WalPayload::SpatialIndexUndo { .. } => panic!("unexpected compensation undo"),
                WalPayload::SpatialPageBatch { bytes, .. } => {
                    let batch = batch_pages(bytes).unwrap();
                    assert_eq!(deleted_key(&batch).unwrap().unwrap().0, 0);
                    writes += batch.pages().count();
                }
                _ => {}
            }
        }
        assert_eq!(writes, 3);
    }

    #[test]
    fn spatial_repair_template_preserves_all_page_and_key_bytes() {
        let mut raw = vec![0; 61 + PAGE_SIZE];
        write_u64(&mut raw, 0, 0x1234_5678_9abc_def0);
        raw[8] = 1;
        write_u32(&mut raw, 49, 1);
        let image = Meta {
            root: 1,
            next: 2,
            free: 0,
            index_id: 9,
            height: 1,
        }
        .encode();
        raw[61..].copy_from_slice(&image);
        let mut compressed = repair_template(&raw).unwrap();
        for i in 0..16 {
            let item = Item {
                pointer: (1 << 48) - 1 - i,
                mbr: Mbr::new(-1e200, -0.0, i as f64, 1e-200),
            };
            write_delete_key(&mut raw, item);
            write_delete_key(&mut compressed[6..55], item);
            assert_eq!(batch_pages(&compressed).unwrap().bytes, raw);
        }
    }

    #[test]
    fn spatial_user_insert_groups_interleaved_rows_and_preserves_every_inverse() {
        let dir = directory();
        let tree = open(dir.path(), true);
        let mut initial = (0..1280)
            .map(|i| {
                let x = i as f64;
                IndexEntry {
                    key: key(Mbr::new(x, x, x, x)),
                    row_id: RowId::new(7, i),
                }
            })
            .collect::<Vec<_>>();
        initial.sort();
        tree.build_sorted(initial.into_iter().map(Ok)).unwrap();
        let mut original = tree.entries().unwrap();
        original.sort();
        let root = tree.node(tree.meta().unwrap().root).unwrap();
        assert_eq!(root.items.len(), 4);
        let pending = (0..80)
            .map(|i| {
                let m = root.items[i % 4].mbr;
                let x = m.minx + 0.5;
                (key(Mbr::new(x, x, x, x)), RowId::new(8, i as u16))
            })
            .collect::<Vec<_>>();
        let base = tree.log.lock().last_lsn();
        tree.insert_many(42, pending.clone()).unwrap();
        let last = tree.log.lock().last_lsn();
        tree.insert_many(42, pending.clone()).unwrap();
        assert_eq!(tree.log.lock().last_lsn(), last);
        tree.validate().unwrap();
        LogManager::sync_durable_to(&tree.log, last).unwrap();
        let scan = LogManager::scan(dir.path()).unwrap();
        let mut inverses = Vec::new();
        let mut writes = BTreeMap::new();
        let mut awaiting_redo = false;
        for r in scan.records.iter().filter(|r| r.lsn > base) {
            match &r.payload {
                WalPayload::SpatialIndexUndo { bytes, .. } => {
                    assert!(!awaiting_redo);
                    assert_eq!(r.txn_id, 42);
                    let ops = decode_inverse(bytes).unwrap();
                    assert!((1..=16).contains(&ops.len()));
                    assert!(ops.iter().all(|e| e.kind == WalIndexOpKind::Delete));
                    inverses.push(ops);
                    awaiting_redo = true;
                }
                WalPayload::SpatialPageBatch { bytes, .. } => {
                    assert!(awaiting_redo);
                    let batch = batch_pages(bytes).unwrap();
                    assert_eq!(batch.pages().count(), 1);
                    for (id, image) in batch.pages() {
                        assert_eq!(Node::decode(image).unwrap().level, 0);
                        *writes.entry(id).or_insert(0) += 1;
                    }
                    awaiting_redo = false;
                }
                _ => {}
            }
        }
        assert!(!awaiting_redo);
        assert_eq!(writes.values().copied().collect::<Vec<_>>(), vec![2; 4]);
        let mut expected = pending;
        expected.sort();
        let mut deleted = inverses
            .iter()
            .flatten()
            .map(|e| (e.key.clone(), e.row_id))
            .collect::<Vec<_>>();
        deleted.sort();
        assert_eq!(deleted, expected);
        for ops in inverses.into_iter().rev() {
            tree.apply(0, ops).unwrap();
        }
        tree.validate().unwrap();
        let mut actual = tree.entries().unwrap();
        actual.sort();
        assert_eq!(actual, original);
    }

    #[test]
    fn spatial_user_insert_repeated_rows_match_ordered_versions() {
        let dir = directory();
        let tree = open(dir.path(), true);
        let mut expected = (0..70)
            .map(|i| {
                let op = entry(i, WalIndexOpKind::Insert);
                (op.key, RowId::new(9, (i % 3) as u16))
            })
            .collect::<Vec<_>>();
        expected.push(expected[0].clone());
        tree.insert_many(51, expected.clone()).unwrap();
        tree.validate().unwrap();
        let mut actual = tree.entries().unwrap();
        expected.sort();
        expected.dedup();
        actual.sort();
        assert_eq!(expected, actual);
    }

    #[test]
    fn spatial_compensation_publishes_one_leaf_and_retry_is_idempotent() {
        let dir = directory();
        let tree = open(dir.path(), true);
        let base = tree.log.lock().last_lsn();
        let mut rows = (0..97)
            .map(|i| {
                let op = entry(i, WalIndexOpKind::Insert);
                (op.key, op.row_id)
            })
            .collect::<Vec<_>>();
        tree.insert_many(0, rows.clone()).unwrap();
        let last = tree.log.lock().last_lsn();
        tree.insert_many(0, rows.clone()).unwrap();
        assert_eq!(tree.log.lock().last_lsn(), last);
        assert!(tree.release_idle_locator() > 0);
        tree.insert_many(0, rows.clone()).unwrap();
        assert_eq!(tree.log.lock().last_lsn(), last);
        tree.validate().unwrap();
        rows.sort();
        let mut actual = tree.entries().unwrap();
        actual.sort();
        assert_eq!(rows, actual);
        LogManager::sync_durable_to(&tree.log, last).unwrap();
        let scan = LogManager::scan(dir.path()).unwrap();
        let mut writes = 0;
        for record in scan.records.iter().filter(|r| r.lsn > base) {
            if let WalPayload::SpatialPageBatch { bytes, .. } = &record.payload {
                for (_, image) in batch_pages(bytes).unwrap().pages() {
                    assert_eq!(Node::decode(image).unwrap().items.len(), 97);
                    writes += 1;
                }
            }
        }
        assert_eq!(writes, 1);
    }

    #[test]
    fn spatial_bulk_leaves_absorb_inserts_and_reject_stale_restore_routes() {
        let dir = directory();
        let tree = open(dir.path(), true);
        let mut entries = (0..2 * CAPACITY)
            .map(|i| IndexEntry {
                key: key(Mbr::new(i as f64, 0.0, i as f64, 0.0)),
                row_id: RowId::new(7, i as u16),
            })
            .collect::<Vec<_>>();
        entries.sort();
        tree.build_sorted(entries.into_iter().map(Ok)).unwrap();
        let pages = tree.count_pages();
        let epoch = tree.routing_epoch.load(Ordering::Relaxed);
        let mbr = Mbr::new(7.0, 0.0, 7.0, 0.0);
        for i in 0..12 {
            tree.insert_many(0, vec![(key(mbr), RowId::new(8, i))])
                .unwrap();
        }
        assert_eq!(tree.count_pages(), pages);
        assert_eq!(tree.lookup(&key(mbr)).unwrap().len(), 13);
        tree.insert_many(
            0,
            (0..CAPACITY)
                .map(|i| (key(mbr), RowId::new(9, i as u16)))
                .collect(),
        )
        .unwrap();
        assert!(tree.count_pages() > pages);
        let pending = Item {
            mbr,
            pointer: pack(RowId::new(10, 1)),
        };
        assert!(!tree.insert_leaf(0, epoch, &[(1, pending)]).unwrap());
        assert_eq!(tree.lookup(&key(mbr)).unwrap().len(), 13 + CAPACITY);
        tree.validate().unwrap();
    }

    #[test]
    fn spatial_restore_groups_by_leaf_below_internal_nodes() {
        let dir = directory();
        let tree = open(dir.path(), true);
        let mut meta = tree.meta().unwrap();
        meta.root = 7;
        meta.height = 3;
        meta.next = 8;
        let mut pages = BTreeMap::from([(0, meta.encode())]);
        let mut nodes = Vec::new();
        for id in 1..=4 {
            let x = id as f64 * 100.0;
            let mbr = Mbr::new(x, x, x + 10.0, x + 10.0);
            pages.insert(
                id,
                Node {
                    level: 0,
                    items: vec![Item { mbr, pointer: id }],
                }
                .encode()
                .unwrap(),
            );
            nodes.push(Item { mbr, pointer: id });
        }
        let mut root = Vec::new();
        for (i, pair) in nodes.chunks_exact(2).enumerate() {
            let id = 5 + i as u64;
            let child = Node {
                level: 1,
                items: pair.to_vec(),
            };
            root.push(Item {
                mbr: child.cover().unwrap(),
                pointer: id,
            });
            pages.insert(id, child.encode().unwrap());
        }
        pages.insert(
            7,
            Node {
                level: 2,
                items: root,
            }
            .encode()
            .unwrap(),
        );
        tree.publish(pages, 0, &[]).unwrap();
        let base = tree.log.lock().last_lsn();
        let entries = (0..64)
            .map(|i| (key(nodes[i % 4].mbr), RowId::new(7, i as u16)))
            .collect();
        tree.insert_many(0, entries).unwrap();
        tree.validate().unwrap();
        let last = tree.log.lock().last_lsn();
        LogManager::sync_durable_to(&tree.log, last).unwrap();
        let scan = LogManager::scan(dir.path()).unwrap();
        let mut writes = Vec::new();
        for record in scan.records.iter().filter(|r| r.lsn > base) {
            if let WalPayload::SpatialPageBatch { bytes, .. } = &record.payload {
                for (id, image) in batch_pages(bytes).unwrap().pages() {
                    assert_eq!(Node::decode(image).unwrap().items.len(), 17);
                    writes.push(id);
                }
            }
        }
        writes.sort_unstable();
        assert_eq!(writes, vec![1, 2, 3, 4]);
        for (offset, node) in nodes.iter().enumerate() {
            let mut ids = tree.lookup(&key(node.mbr)).unwrap();
            ids.sort();
            let mut expect = vec![unpack(node.pointer)];
            expect.extend((offset..64).step_by(4).map(|i| RowId::new(7, i as u16)));
            assert_eq!(ids, expect);
        }
    }

    #[test]
    fn spatial_wide_leaf_preserves_all_repairs_and_reversible_wal_chunks() {
        for replace in [false, true] {
            let dir = directory();
            let tree = open(dir.path(), true);
            tree.apply(0, (0..160).map(|i| entry(i, WalIndexOpKind::Insert)))
                .unwrap();
            let mut initial = tree.entries().unwrap();
            initial.sort();
            let mut ops = Vec::new();
            let mut expected = Vec::new();
            for i in 1..=if replace { 32 } else { 64 } {
                let old = entry(i, WalIndexOpKind::Delete);
                expected.push((old.key.clone(), old.row_id));
                ops.push(old);
                if replace {
                    ops.push(IndexBatchEntry {
                        key: key(Mbr::new(200., 200., 201., 201.)),
                        ..entry(i, WalIndexOpKind::Insert)
                    });
                }
            }
            let base = tree.log.lock().last_lsn();
            tree.apply_batch(43, &ops).unwrap();
            let last = tree.log.lock().last_lsn();
            LogManager::sync_durable_to(&tree.log, last).unwrap();
            let scan = LogManager::scan(dir.path()).unwrap();
            let (mut keys, mut inverses, mut leaves) = (Vec::new(), Vec::new(), 0);
            for record in scan.records.iter().filter(|r| r.lsn > base) {
                match &record.payload {
                    WalPayload::SpatialIndexUndo { bytes, .. } => {
                        assert_eq!(record.txn_id, 43);
                        let chunk = decode_inverse(bytes).unwrap();
                        assert_eq!(chunk.len(), 16);
                        inverses.push(chunk);
                    }
                    WalPayload::SpatialPageBatch { bytes, .. } => {
                        let redo = batch_pages(bytes).unwrap();
                        let (txn, key, row) = deleted_key(&redo).unwrap().unwrap();
                        assert_eq!(txn, 43);
                        keys.push((key, row));
                        for (id, _) in redo.pages() {
                            if id != 0 {
                                assert_eq!(inverses.len(), 4);
                                assert_eq!(keys, expected);
                                leaves += 1;
                            }
                        }
                    }
                    _ => {}
                }
            }
            assert_eq!(leaves, 1);
            assert_eq!(
                tree.entries().unwrap().len(),
                if replace { 160 } else { 96 }
            );
            for inverse in inverses.into_iter().rev() {
                tree.apply_batch(0, &inverse).unwrap();
                tree.apply_batch(0, &inverse).unwrap();
            }
            let mut restored = tree.entries().unwrap();
            restored.sort();
            assert_eq!(restored, initial);
            tree.validate().unwrap();
        }
    }
    #[test]
    fn spatial_grouped_leaf_wal_registers_every_key_before_removal() {
        for replace in [false, true] {
            let dir = directory();
            let tree = open(dir.path(), true);
            tree.apply(0, (0..80).map(|i| entry(i, WalIndexOpKind::Insert)))
                .unwrap();
            let mut original = tree.entries().unwrap();
            original.sort();
            let mut expected = Vec::new();
            let mut ops = Vec::new();
            for i in 1..=8 {
                let old = entry(i, WalIndexOpKind::Delete);
                expected.push((old.key.clone(), old.row_id));
                ops.push(old);
                if replace {
                    ops.push(IndexBatchEntry {
                        key: key(Mbr::new(200.0, 200.0, 201.0, 201.0)),
                        ..entry(i, WalIndexOpKind::Insert)
                    });
                }
            }
            let base = tree.log.lock().last_lsn();
            tree.apply_batch(42, &ops).unwrap();
            let last = tree.log.lock().last_lsn();
            LogManager::sync_durable_to(&tree.log, last).unwrap();
            let scan = LogManager::scan(dir.path()).unwrap();
            let mut keys = Vec::new();
            let mut inverses = Vec::new();
            let mut leaves = 0;
            for r in scan.records.iter().filter(|r| r.lsn > base) {
                match &r.payload {
                    WalPayload::SpatialIndexUndo { bytes, .. } => {
                        assert_eq!(r.txn_id, 42);
                        inverses.push(decode_inverse(bytes).unwrap());
                    }
                    WalPayload::SpatialPageBatch { bytes, .. } => {
                        let batch = batch_pages(bytes).unwrap();
                        let (txn, key, row) = deleted_key(&batch).unwrap().unwrap();
                        assert_eq!(txn, 42);
                        keys.push((key, row));
                        for (id, image) in batch.pages() {
                            if id == 0 {
                                assert_eq!(Meta::decode(image).unwrap(), tree.meta().unwrap());
                                continue;
                            }
                            leaves += 1;
                            assert_eq!(keys, expected);
                            assert_eq!(inverses.len(), 1);
                            let leaf = Node::decode(image).unwrap();
                            assert_eq!(leaf.items.len(), if replace { 80 } else { 72 });
                            for op in &ops {
                                let item = Item {
                                    pointer: pack(op.row_id),
                                    mbr: decode_key(&op.key).unwrap(),
                                };
                                assert_eq!(
                                    leaf.items.iter().any(|e| e.matches(item)),
                                    op.kind == WalIndexOpKind::Insert
                                );
                            }
                        }
                    }
                    _ => {}
                }
            }
            assert_eq!(leaves, 1);
            assert_eq!(keys, expected);
            assert_eq!(inverses.len(), 1);
            for _ in 0..2 {
                tree.apply(0, inverses[0].clone()).unwrap();
                let mut restored = tree.entries().unwrap();
                restored.sort();
                assert_eq!(restored, original);
                tree.validate().unwrap();
            }
        }
    }

    #[test]
    fn spatial_grouped_delete_preserves_versions_and_repeated_rows() {
        let dir = directory();
        let tree = open(dir.path(), true);
        tree.apply(0, (1..=700).map(|i| entry(i, WalIndexOpKind::Insert)))
            .unwrap();
        let extra = IndexBatchEntry {
            key: key(Mbr::new(9000.0, 9000.0, 9000.0, 9000.0)),
            ..entry(2, WalIndexOpKind::Insert)
        };
        tree.apply(0, [extra.clone()]).unwrap();
        let mut ops = (1..=700)
            .map(|i| entry(i, WalIndexOpKind::Delete))
            .collect::<Vec<_>>();
        ops.push(entry(1, WalIndexOpKind::Delete));
        tree.apply_batch(0, &ops).unwrap();
        assert_eq!(
            tree.entries().unwrap(),
            vec![(extra.key.clone(), extra.row_id)]
        );
        tree.apply_batch(
            0,
            &[
                entry(2, WalIndexOpKind::Delete),
                IndexBatchEntry {
                    kind: WalIndexOpKind::Delete,
                    ..extra
                },
            ],
        )
        .unwrap();
        assert!(tree.entries().unwrap().is_empty());
        tree.validate().unwrap();
    }

    #[test]
    fn spatial_split_matches_exhaustive_cover_recomputation() {
        let cover = |items: &[Item]| {
            items
                .iter()
                .map(|e| e.mbr)
                .reduce(|a, b| a.union(&b))
                .unwrap()
        };
        for shape in 0..5 {
            let mut items = (0..=CAPACITY)
                .map(|i| {
                    let m = decode_key(&entry(i as u32, WalIndexOpKind::Insert).key).unwrap();
                    let mbr = match shape {
                        0 => m,
                        1 => Mbr::new(m.minx, m.miny, m.minx, m.miny),
                        2 => Mbr::new(0.0, m.miny, 0.0, m.maxy),
                        3 => Mbr::new(1.0, 1.0, 2.0, 2.0),
                        _ => Mbr::new(-f64::MAX, m.miny, f64::MAX, m.maxy),
                    };
                    Item {
                        mbr,
                        pointer: i as u64,
                    }
                })
                .collect::<Vec<_>>();
            let (left, right) = split(items.clone());
            assert!(left.len() >= MIN_FILL && right.len() >= MIN_FILL);
            let mut ids = left
                .iter()
                .chain(&right)
                .map(|e| e.pointer)
                .collect::<Vec<_>>();
            ids.sort_unstable();
            assert_eq!(ids, (0..=CAPACITY as u64).collect::<Vec<_>>());
            let actual = SplitScore::new(cover(&left), cover(&right), left.len(), right.len());
            for axis in 0..4 {
                sort_axis(&mut items, axis);
                for i in MIN_FILL..=items.len() - MIN_FILL {
                    let (a, b) = items.split_at(i);
                    let candidate = SplitScore::new(cover(a), cover(b), a.len(), b.len());
                    assert!(!candidate.better_than(actual), "{shape} {axis} {i}");
                }
            }
        }
    }

    #[test]
    fn spatial_regression_failed_locator_scan_does_not_hide_rows() {
        let dir = directory();
        let tree = open(dir.path(), true);
        tree.apply(0, (0..500).map(|i| entry(i, WalIndexOpKind::Insert)))
            .unwrap();
        let root = tree.node(tree.meta().unwrap().root).unwrap();
        let id = root.items[0].pointer;
        let mut child = tree.node(id).unwrap();
        let target = child.items[0];
        // Damage a later leaf of the walk, then repair it on the same handle.
        *tree.locator.lock() = Locator::Uninitialized;
        child.level = 1;
        tree.publish(BTreeMap::from([(id, child.encode().unwrap())]), 0, &[])
            .unwrap();
        assert!(tree.initialize_locator().is_err());
        child.level = 0;
        tree.publish(BTreeMap::from([(id, child.encode().unwrap())]), 0, &[])
            .unwrap();
        tree.apply(
            0,
            [IndexBatchEntry {
                kind: WalIndexOpKind::Delete,
                key: key(target.mbr),
                row_id: unpack(target.pointer),
            }],
        )
        .unwrap();
        assert!(!tree
            .lookup(&key(target.mbr))
            .unwrap()
            .contains(&unpack(target.pointer)));
        tree.validate().unwrap();
    }

    #[test]
    fn spatial_regression_warm_locator_replay_then_delete() {
        let source = directory();
        let target = directory();
        let tree = open(source.path(), true);
        tree.apply(0, (0..400).map(|i| entry(i, WalIndexOpKind::Insert)))
            .unwrap();
        let base = tree.log.lock().last_lsn();
        tree.apply(0, (400..430).map(|i| entry(i, WalIndexOpKind::Insert)))
            .unwrap();
        let last = tree.log.lock().last_lsn();
        LogManager::sync_durable_to(&tree.log, last).unwrap();
        let scan = LogManager::scan(source.path()).unwrap();
        fs::create_dir_all(target.path().join("system")).unwrap();
        fs::copy(
            source.path().join(crate::storage::control::PATH),
            target.path().join(crate::storage::control::PATH),
        )
        .unwrap();
        for r in scan.records.iter().filter(|r| r.lsn <= base) {
            if let WalPayload::SpatialPageBatch { path, bytes } = &r.payload {
                redo(target.path(), path, bytes, r.lsn).unwrap();
            }
        }
        let replica = open(target.path(), false);
        replica.initialize_locator().unwrap();
        for r in scan.records.iter().filter(|r| r.lsn > base) {
            if let WalPayload::SpatialPageBatch { bytes, .. } = &r.payload {
                replica
                    .replay(target.path(), &batch_pages(bytes).unwrap(), r.lsn)
                    .unwrap();
            }
        }
        assert_eq!(replica.entries().unwrap().len(), 430);
        replica
            .apply(0, [entry(425, WalIndexOpKind::Delete)])
            .unwrap();
        assert_eq!(replica.entries().unwrap().len(), 429);
        replica.validate().unwrap();
    }

    #[test]
    fn spatial_index_locator_preserves_multiple_keys_for_one_row() {
        let dir = directory();
        let tree = open(dir.path(), true);
        tree.apply(0, (0..1800).map(|i| entry(i, WalIndexOpKind::Insert)))
            .unwrap();
        let original = entry(7, WalIndexOpKind::Insert);
        let another = IndexBatchEntry {
            key: key(Mbr::new(1_000_000.0, 1_000_000.0, 1_000_001.0, 1_000_001.0)),
            ..original.clone()
        };
        tree.apply(0, [another.clone(), original.clone()]).unwrap();
        tree.validate().unwrap();
        assert_eq!(tree.entries().unwrap().len(), 1801);
        tree.apply(
            0,
            [IndexBatchEntry {
                kind: WalIndexOpKind::Delete,
                ..original.clone()
            }],
        )
        .unwrap();
        let entries = tree.entries().unwrap();
        assert_eq!(entries.len(), 1800);
        assert!(!entries
            .iter()
            .any(|e| e.1 == original.row_id && e.0 == original.key));
        assert!(entries
            .iter()
            .any(|e| e.1 == another.row_id && e.0 == another.key));
        tree.apply(0, [original.clone(), another.clone()]).unwrap();
        tree.validate().unwrap();
        tree.flush().unwrap();
        drop(tree);
        let tree = open(dir.path(), false);
        tree.apply(
            0,
            [
                IndexBatchEntry {
                    kind: WalIndexOpKind::Delete,
                    ..another
                },
                original,
            ],
        )
        .unwrap();
        tree.validate().unwrap();
        assert_eq!(tree.entries().unwrap().len(), 1800);
    }

    #[test]
    fn spatial_index_locator_matches_version_set_through_bulk_replay_and_splits() {
        let dir = directory();
        let mut tree = open(dir.path(), true);
        let mut baseline = (0..1800)
            .map(|i| {
                let e = entry(i, WalIndexOpKind::Insert);
                IndexEntry {
                    key: e.key,
                    row_id: e.row_id,
                }
            })
            .collect::<Vec<_>>();
        baseline.sort();
        let mut expected = baseline
            .iter()
            .map(|e| (e.key.clone(), e.row_id))
            .collect::<HashSet<_>>();
        tree.build_sorted(baseline.into_iter().map(Ok)).unwrap();
        let mut random = 0x62a93c17u64;
        for step in 0..1600 {
            random = random.wrapping_mul(6364136223846793005).wrapping_add(1);
            let row = ((random >> 32) % 8) as u32;
            let version = ((random >> 40) % 48) as u32;
            let x = (version * 137) as f64;
            let y = (row * 23) as f64;
            let key = key(Mbr::new(x, y, x + 2.0, y + 3.0));
            let row_id = entry(row, WalIndexOpKind::Insert).row_id;
            if random & 4 == 0 {
                expected.remove(&(key.clone(), row_id));
                tree.apply(
                    0,
                    [IndexBatchEntry {
                        kind: WalIndexOpKind::Delete,
                        key,
                        row_id,
                    }],
                )
                .unwrap();
            } else {
                expected.insert((key.clone(), row_id));
                if step % 3 == 0 {
                    tree.insert_many(0, vec![(key.clone(), row_id), (key, row_id)])
                        .unwrap();
                } else {
                    let e = IndexBatchEntry {
                        kind: WalIndexOpKind::Insert,
                        key,
                        row_id,
                    };
                    tree.apply(0, [e.clone(), e]).unwrap();
                }
            }
            if step % 100 == 0 {
                tree.validate().unwrap();
                let actual = tree.entries().unwrap();
                assert_eq!(actual.len(), expected.len(), "step {step}");
                assert_eq!(
                    actual.into_iter().collect::<HashSet<_>>(),
                    expected,
                    "step {step}"
                );
            }
            if step == 799 {
                tree.flush().unwrap();
                drop(tree);
                tree = open(dir.path(), false);
            }
        }
        tree.validate().unwrap();
        let actual = tree.entries().unwrap();
        assert_eq!(actual.len(), expected.len());
        assert_eq!(actual.into_iter().collect::<HashSet<_>>(), expected);
    }

    #[test]
    fn spatial_index_persisted_split_delete_reuse_and_reopen() {
        let dir = directory();
        let tree = open(dir.path(), true);
        for i in 0..1800 {
            tree.apply(0, [entry(i, WalIndexOpKind::Insert)]).unwrap();
        }
        tree.validate().unwrap();
        for q in 0..40 {
            let window = Mbr::new(
                (q * 19) as f64,
                (q * 13) as f64,
                (q * 19 + 80) as f64,
                (q * 13 + 100) as f64,
            );
            let mut expected = (0..1800)
                .filter_map(|i| {
                    let e = entry(i, WalIndexOpKind::Insert);
                    decode_key(&e.key)
                        .unwrap()
                        .intersects(&window)
                        .then_some(e.row_id)
                })
                .collect::<Vec<_>>();
            let mut actual = tree.search(window).unwrap();
            expected.sort();
            actual.sort();
            assert_eq!(actual, expected);
        }
        tree.flush().unwrap();
        drop(tree);
        let tree = open(dir.path(), false);
        assert_eq!(tree.entries().unwrap().len(), 1800);
        let pages = tree.count_pages();
        for i in 0..1800 {
            tree.apply(0, [entry(i, WalIndexOpKind::Delete)]).unwrap();
        }
        tree.validate().unwrap();
        assert!(tree.entries().unwrap().is_empty());
        for i in 0..1800 {
            tree.apply(
                0,
                [
                    entry(i, WalIndexOpKind::Insert),
                    entry(i, WalIndexOpKind::Insert),
                ],
            )
            .unwrap();
        }
        assert_eq!(tree.entries().unwrap().len(), 1800);
        assert_eq!(tree.count_pages(), pages);
        tree.validate().unwrap();
    }
    #[test]
    fn audit_failure_fence_is_ordered_after_its_wal_batch() {
        let dir = directory();
        let tree = open(dir.path(), true);
        tree.log.lock().set_write_buffer_enabled(true).unwrap();
        tree.apply(0, [entry(1, WalIndexOpKind::Insert)]).unwrap();
        let lsn = tree.log.lock().last_lsn();
        tree.fail_publication(lsn);
        assert!(tree.log.lock().durable_lsn() >= lsn);
        assert_eq!(
            fs::read(tree.path.with_extension("rtree.failed")).unwrap(),
            lsn.to_le_bytes()
        );
        let scan = LogManager::scan(dir.path()).unwrap();
        assert!(scan.records.iter().any(|record| record.lsn == lsn));
    }

    #[test]
    fn spatial_index_wal_replay_is_idempotent_and_repairs_torn_pages() {
        let source = directory();
        let target = directory();
        let tree = open(source.path(), true);
        for i in 0..700 {
            tree.apply(0, [entry(i, WalIndexOpKind::Insert)]).unwrap();
        }
        let last = tree.log.lock().last_lsn();
        LogManager::sync_durable_to(&tree.log, last).unwrap();
        let scan = LogManager::scan(source.path()).unwrap();
        fs::create_dir_all(target.path().join("system")).unwrap();
        fs::copy(
            source.path().join(crate::storage::control::PATH),
            target.path().join(crate::storage::control::PATH),
        )
        .unwrap();
        for record in &scan.records {
            if let WalPayload::SpatialPageBatch { path, bytes } = &record.payload {
                redo(target.path(), path, bytes, record.lsn).unwrap();
                redo(target.path(), path, bytes, record.lsn).unwrap();
            }
        }
        let replica = open(target.path(), false);
        replica.validate().unwrap();
        assert_eq!(replica.entries().unwrap().len(), 700);
        drop(replica);
        let path = target.path().join("objects/indexes/99/1/1.rtree");
        let mut file = OpenOptions::new().write(true).open(&path).unwrap();
        file.seek(SeekFrom::Start(PAGE_SIZE as u64)).unwrap();
        file.write_all(&vec![0x55; PAGE_SIZE]).unwrap();
        drop(file);
        for record in &scan.records {
            if let WalPayload::SpatialPageBatch { path, bytes } = &record.payload {
                redo(target.path(), path, bytes, record.lsn).unwrap();
            }
        }
        let repaired = open(target.path(), false);
        repaired.validate().unwrap();
        assert_eq!(repaired.entries().unwrap().len(), 700);
        let record = scan
            .records
            .iter()
            .find_map(|r| {
                if let WalPayload::SpatialPageBatch { bytes, .. } = &r.payload {
                    Some(bytes)
                } else {
                    None
                }
            })
            .unwrap();
        assert!(batch_pages(&record[..record.len() - 1]).is_err());
    }
    #[test]
    fn spatial_index_concurrent_leaf_writes_and_queries() {
        let dir = directory();
        let tree = Arc::new(open(dir.path(), true));
        crate::util::thread_spawn::scope(|scope| {
            for worker in 0..4 {
                let tree = tree.clone();
                scope.spawn(move || {
                    for i in worker * 400..worker * 400 + 400 {
                        let e = entry(i, WalIndexOpKind::Insert);
                        let mbr = decode_key(&e.key).unwrap();
                        let row = e.row_id;
                        tree.apply(0, [e]).unwrap();
                        if i % 17 == 0 {
                            assert!(tree.search(mbr).unwrap().contains(&row));
                        }
                    }
                });
            }
        });
        tree.validate().unwrap();
        assert_eq!(tree.entries().unwrap().len(), 1600);
        crate::util::thread_spawn::scope(|scope| {
            for worker in 0..4 {
                let tree = tree.clone();
                scope.spawn(move || {
                    for i in (worker * 400..worker * 400 + 400).step_by(2) {
                        tree.apply(0, [entry(i, WalIndexOpKind::Delete)]).unwrap();
                    }
                });
            }
        });
        tree.validate().unwrap();
        assert_eq!(tree.entries().unwrap().len(), 800);
    }

    #[test]
    fn spatial_index_bulk_tree_exceeds_small_buffer_pool() {
        let dir = directory();
        let log = Arc::new(parking_lot::Mutex::new(
            LogManager::open(dir.path()).unwrap(),
        ));
        let pool = BufferPool::new(
            8,
            log.clone(),
            DurabilityMode::Strict,
            Duration::from_millis(DEFAULT_LOCK_WAIT_MS),
        );
        let path = dir.path().join("objects/indexes/99/1/1.rtree");
        let tree =
            SpatialIndexFile::open(path.clone(), log, DurabilityMode::Strict, pool, true).unwrap();
        let mut entries = (0..12000)
            .map(|i| {
                let e = entry(i, WalIndexOpKind::Insert);
                IndexEntry {
                    key: e.key,
                    row_id: e.row_id,
                }
            })
            .collect::<Vec<_>>();
        entries.sort();
        tree.build_sorted(entries.into_iter().map(Ok)).unwrap();
        tree.validate().unwrap();
        assert!(tree.count_pages() > 8);
        tree.flush().unwrap();
        drop(tree);
        let tree = open(dir.path(), false);
        assert_eq!(
            tree.search(Mbr::new(-1.0, -1.0, 2000.0, 2000.0))
                .unwrap()
                .len(),
            12000
        );
        tree.validate().unwrap();
        drop(tree);
        let wrong = path.with_file_name("2.rtree");
        fs::copy(&path, &wrong).unwrap();
        assert!(SpatialIndexFile::quick_validate(wrong).is_err());
        fs::remove_file(&path).unwrap();
        assert!(SpatialIndexFile::quick_validate(path.clone()).is_err());
        assert!(!path.exists());
    }
}

#[cfg(test)]
mod cursor_lease_tests {
    use super::*;
    #[test]
    fn audit_20261109_cursor_nested_probe_drains_before_queued_writer() {
        let dir = tests::directory();
        let tree = Arc::new(tests::open(dir.path(), true));
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let (probe_tx, probe_rx) = std::sync::mpsc::channel();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let reader = tree.clone();
        let reader = std::thread::spawn(move || {
            let lease = reader.structure.read();
            ready_tx.send(()).unwrap();
            probe_rx.recv().unwrap();
            let window = Mbr::new(0.0, 0.0, 1.0, 1.0);
            assert_eq!(reader.estimate_fraction(window).unwrap(), 0.0);
            assert!(reader.search(window).unwrap().is_empty());
            drop(lease);
            done_tx.send(()).unwrap();
        });
        ready_rx.recv().unwrap();
        let writer_tree = tree.clone();
        let writer = std::thread::spawn(move || {
            let _writer = writer_tree.structure.write();
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while tree.structure.try_read().is_some() {
            assert!(std::time::Instant::now() < deadline, "writer did not queue");
            std::thread::yield_now();
        }
        probe_tx.send(()).unwrap();
        done_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("nested read blocked its own cursor lease");
        reader.join().unwrap();
        writer.join().unwrap();
    }
}
