//! Reuse small, read-mostly runs of exact B-tree probes. This stores only
//! physical key -> RID mappings. Heap reads, visibility, repair validation
//! and all residual expressions still run on every statement.
use super::*;
use crate::engine::executor::mem_budget::{ControlledMemoryCategory, ControlledMemoryCharge};

const RUNS: usize = 4;
const BYTE_LIMIT: usize = 256 * 1024;

#[derive(Debug)]
struct Run {
    keys: Vec<IndexKey>,
    ids: Vec<RowId>,
    bytes: usize,
    _charge: ControlledMemoryCharge,
}

impl Run {
    fn lookup(&self, keys: &[IndexKey]) -> Option<Vec<(u32, RowId)>> {
        if self.keys.len() < keys.len() {
            return None;
        }
        let start = if self.keys.len() == keys.len() {
            0
        } else {
            self.keys.partition_point(|k| k < &keys[0])
        };
        let segment = self.keys.get(start..start + keys.len())?;
        if !segment
            .iter()
            .zip(keys)
            .all(|(a, b)| a.same_stored_value(b))
        {
            return None;
        }
        Some(
            self.ids[start..start + keys.len()]
                .iter()
                .enumerate()
                .map(|(i, id)| (i as u32, *id))
                .collect(),
        )
    }

    fn build(keys: &[IndexKey], entries: &[(u32, RowId)]) -> Option<Self> {
        // Missing keys and duplicates can straddle leaf boundaries. Cache
        // only complete, ordered positive mappings; never infer uniqueness.
        if entries.len() != keys.len()
            || entries
                .iter()
                .enumerate()
                .any(|(i, (k, _))| i != *k as usize)
        {
            return None;
        }
        let bytes = keys
            .iter()
            .try_fold(std::mem::size_of::<Self>() + 64, |bytes, key| {
                if key.0.iter().any(|p| {
                    matches!(
                        p,
                        KeyPart::CollationBound { .. } | KeyPart::DecimalWide { .. }
                    ) || p.is_deferred()
                }) {
                    return None;
                }
                let bytes = bytes
                    .checked_add(std::mem::size_of::<IndexKey>() + std::mem::size_of::<RowId>())?
                    .checked_add(key.heap_capacity_bytes())?;
                (bytes <= BYTE_LIMIT).then_some(bytes)
            })?;
        let charge = ControlledMemoryCharge::try_new_optional(
            ControlledMemoryCategory::DerivedCache,
            bytes,
        )?;
        Some(Self {
            keys: keys.to_vec(),
            ids: entries.iter().map(|(_, id)| *id).collect(),
            bytes,
            _charge: charge,
        })
    }
}

#[derive(Default, Debug)]
pub(super) struct ProbeDirectory {
    generation: Option<u64>,
    runs: [Option<Arc<Run>>; RUNS],
    next: usize,
}

impl IndexFile {
    pub(crate) fn exact_batch_probes(
        &self,
        keys: &[IndexKey],
    ) -> Result<Vec<(u32, RowId)>, QueryError> {
        let fallback = || self.lookup_entries_many_sorted_keyed(keys, true, false);
        if keys.len() < 16 || keys.len() > BYTE_LIMIT / std::mem::size_of::<IndexKey>() {
            return fallback();
        }
        let Some(generation) = self.stable_generation() else {
            return fallback();
        };
        let Some(mut directory) = self.probe_directory.try_lock() else {
            return fallback();
        };
        if crate::engine::memory_reclaimer::pressure_backoff()
            || directory.generation != Some(generation)
        {
            // Allow one cold batch after a change without retaining its keys.
            let old = std::mem::replace(
                &mut *directory,
                ProbeDirectory {
                    generation: Some(generation),
                    ..Default::default()
                },
            );
            drop(directory);
            drop(old);
            return fallback();
        }
        let runs = directory.runs.clone();
        drop(directory);
        // No directory mutex is held while comparing, charging memory or
        // pinning pages. As with optimistic cursors, reject concurrent writes.
        if let Some(found) = runs.iter().flatten().find_map(|run| run.lookup(keys)) {
            self.ensure_healthy()?;
            if self.stable_generation() == Some(generation) {
                return Ok(found);
            }
            return fallback();
        }
        drop(runs);
        let entries = fallback()?;
        if self.stable_generation() != Some(generation) {
            return Ok(entries);
        }
        if let Some(run) = Run::build(keys, &entries) {
            if let Some(mut cache) = self.probe_directory.try_lock() {
                if cache.generation == Some(generation) {
                    let mut used: usize = cache.runs.iter().flatten().map(|r| r.bytes).sum();
                    while used + run.bytes > BYTE_LIMIT {
                        let idx = cache.next;
                        if let Some(old) = cache.runs[idx].take() {
                            used -= old.bytes
                        }
                        cache.next = (idx + 1) % RUNS;
                    }
                    let idx = cache.next;
                    cache.runs[idx] = Some(Arc::new(run));
                    cache.next = (idx + 1) % RUNS;
                }
            }
        }
        Ok(entries)
    }
}
