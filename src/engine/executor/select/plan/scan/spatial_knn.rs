//! The R-tree orders *lower bounds*, never final SQL keys. Certify a
//! prefix with exact distances. Keep boundary ties for unresolved SQL keys.
use super::*;
use crate::engine::executor::mem_budget::ScopedCharge;
use crate::engine::executor::memory_footprint::AllocatedBytes;
use crate::engine::executor::select::analyze_stats;
use crate::storage::SpatialCandidates;
use std::collections::BinaryHeap;

// The last field owns a reusable payload slot, never a sort key (IDs are unique).
type Rank = ((Option<u64>, i64), RowId, usize);

struct Search {
    best: BinaryHeap<Rank>,
    ties: SpatialCandidates,
    payloads: Vec<Value>,
    charge: ScopedCharge,
    examined: u64,
    fetched: u64,
}

pub(in crate::engine::executor::select) struct RankedRows<'a> {
    pub table: &'a PlanTable,
    pub columns: Vec<usize>,
    ranks: std::vec::IntoIter<Rank>,
    payloads: Vec<Value>,
    _charge: ScopedCharge,
}

impl RankedRows<'_> {
    // Native batches consume borrowed values directly, without allocating a
    // Vec<Value> for each winner. The scalar iterator moves the same slots.
    pub fn as_slices(&self) -> impl ExactSizeIterator<Item = &[Value]> {
        let width = self.columns.len();
        self.ranks
            .as_slice()
            .iter()
            .map(move |&(_, _, slot)| &self.payloads[slot * width..(slot + 1) * width])
    }
}

impl Iterator for RankedRows<'_> {
    type Item = Vec<Value>;
    fn next(&mut self) -> Option<Self::Item> {
        let (_, _, slot) = self.ranks.next()?;
        let width = self.columns.len();
        Some(
            self.payloads[slot * width..(slot + 1) * width]
                .iter_mut()
                .map(|v| std::mem::replace(v, Value::Null))
                .collect(),
        )
    }
    fn size_hint(&self) -> (usize, Option<usize>) {
        self.ranks.size_hint()
    }
}
impl ExactSizeIterator for RankedRows<'_> {}

// Only bypass TopK when every ORDER BY component is represented exactly.
// Partial keys still use nearest_candidates and the generic SQL comparator.
pub(in crate::engine::executor::select) fn ranked_rows<'a>(
    db: &Arc<Database>,
    txn: TxnView,
    input: &'a PhysicalPlan,
    order: &[OrderBy],
    k: usize,
) -> Result<Option<RankedRows<'a>>, QueryError> {
    let PhysicalPlan::SpatialScan {
        table,
        index,
        filter: None,
        projected_columns,
        query_probe:
            planner::SpatialProbe::Nearest {
                center,
                k: planned,
                offset,
                binding,
                tie_key,
            },
        ..
    } = input
    else {
        return Ok(None);
    };
    if table.schema.is_partitioned()
        || binding.resolve_k_offset(*planned, *offset).0 != k
        || order.len() != 1 + usize::from(tie_key.is_some())
        || !order[0].asc
    {
        return Ok(None);
    }
    let Some((name, operand, _)) = planner::spatial_distance::arguments(&order[0].expr) else {
        return Ok(None);
    };
    if !name.eq_ignore_ascii_case(&index.columns[0])
        || !crate::engine::expr_program::expr_semantically_eq(operand, center)
    {
        return Ok(None);
    }
    if let Some((pos, asc)) = *tie_key {
        if asc != order[1].asc
            || txn.snapshot_scn < table.schema.columns[pos].not_null_from_scn
            || planner::expr_column_name(&order[1].expr)
                .and_then(|n| table.schema.column_index(n).ok())
                != Some(pos)
        {
            return Ok(None);
        }
    }
    let columns = projected_columns
        .as_deref()
        .cloned()
        .unwrap_or_else(|| logical_visible_column_indices(&table.schema));
    if columns.iter().any(|&i| {
        table
            .schema
            .columns
            .get(i)
            .is_none_or(|c| c.generated_expr.is_some())
    }) {
        return Ok(None);
    }
    let started = analyze_stats::is_recording().then(std::time::Instant::now);
    let io = started.map(|_| db.buffer_stats_counts());
    let Some(result) = search(
        db,
        txn,
        table,
        index,
        center,
        k,
        *tie_key,
        Some(&columns),
        None,
        f64::INFINITY,
    )?
    else {
        return Ok(None);
    };
    if let (Some(started), Some(io)) = (started, io) {
        analyze_stats::record_with_io_snapshot(
            db,
            input,
            started.elapsed().as_nanos(),
            result.best.len() as u64,
            io,
        );
        analyze_stats::add_range_scan_work_for_plan(input, result.examined, result.fetched, 0);
    }
    let mut ranks = result.best.into_vec();
    ranks.sort_unstable();
    Ok(Some(RankedRows {
        table,
        columns,
        ranks: ranks.into_iter(),
        payloads: result.payloads,
        _charge: result.charge,
    }))
}

#[allow(clippy::too_many_arguments)]
pub(in crate::engine::executor::select) fn nearest_candidates(
    db: &Arc<Database>,
    txn: TxnView,
    table: &PlanTable,
    index: &IndexSchema,
    center: &Expr,
    k: usize,
    tie_key: Option<(usize, bool)>,
    filter: Option<&Expr>,
    shared: Option<&mut BinaryHeap<Option<u64>>>,
) -> Result<Option<SpatialCandidates>, QueryError> {
    // Only certified, visible and qualified rows in completed partitions
    // can bound the next walk. The upper bound is distance-only: a tie can
    // still outrank any winner on an unresolved suffix or on the row ID.
    let cutoff = shared
        .as_deref()
        .filter(|scores| scores.len() == k && k != 0)
        .and_then(|scores| scores.peek())
        .map_or(f64::INFINITY, |d| d.map(f64::from_bits).unwrap_or(0.));
    let Some(mut result) = search(
        db, txn, table, index, center, k, tie_key, None, filter, cutoff,
    )?
    else {
        return Ok(None);
    };
    if let Some(scores) = shared {
        for &((distance, _), _, _) in &result.best {
            if scores.len() < k {
                scores.push(distance);
            } else if let Some(mut worst) = scores.peek_mut() {
                if distance < *worst {
                    *worst = distance;
                }
            }
        }
    }
    result
        .ties
        .extend_checked(result.best.into_iter().map(|(_, id, _)| id))?;
    Ok(Some(result.ties))
}

#[allow(clippy::too_many_arguments)]
fn search(
    db: &Arc<Database>,
    txn: TxnView,
    table: &PlanTable,
    index: &IndexSchema,
    center: &Expr,
    k: usize,
    tie_key: Option<(usize, bool)>,
    output: Option<&[usize]>,
    filter: Option<&Expr>,
    upper_bound: f64,
) -> Result<Option<Search>, QueryError> {
    use crate::engine::executor::vec::batch::{BatchAccumSink, ColumnAccumulator, ColumnVector};
    use crate::engine::geo::sql::{geom_value, planar_distance};
    use crate::types::ColumnType;
    let schema = &table.schema;
    let column = schema.column_index(&index.columns[0])?;
    let meta = &schema.columns[column];
    if filter.is_some_and(|f| !planner::spatial_distance::safe_inner_filter(schema, f))
        || txn.dirty_read
        || txn.historical
        || txn.snapshot_scn < meta.not_null_from_scn
        || k == 0
        || k > planner::topk_max_heap_from_env()
        || k.saturating_mul(8) >= schema.stats.row_count as usize
    {
        return Ok(None);
    }
    // The planner only permits ST_DistanceSpheroid on a fixed
    // EPSG:4326 column and ST_Distance on a fixed planar column.
    let geographic = matches!(
        meta.data_type,
        crate::storage::DataTypeKind::Geometry {
            srid: Some(4326),
            ..
        }
    );
    let Some(probe) = planner::spatial_distance::probe(schema, index, center, geographic) else {
        return Ok(None);
    };
    // Retired keys need not appear in the physical tree. Never publish
    // speculative winners across a retirement, including rollback ABA.
    let epoch = db.index_repair_scope_version(schema.id, &index.name);
    if epoch & 1 != 0 {
        return Ok(None);
    }
    let may_have_empty = !matches!(
        meta.data_type,
        crate::storage::DataTypeKind::Geometry {
            subtype: crate::storage::schema::GeometrySubtype::Point,
            ..
        }
    );
    let tie_key = tie_key.filter(|&(i, _)| txn.snapshot_scn >= schema.columns[i].not_null_from_scn);
    let mut columns = vec![column];
    if let Some((i, _)) = tie_key {
        columns.push(i);
    }
    let keys_only = columns.len();
    // Only fetch the extra integer fields needed to test eligibility.
    fn include_filter_columns(
        e: &Expr,
        schema: &crate::storage::TableSchema,
        cols: &mut Vec<usize>,
    ) {
        if let Expr::Binary { left, right, .. } = e {
            include_filter_columns(left, schema, cols);
            include_filter_columns(right, schema, cols);
        } else if let Some(i) =
            planner::expr_column_name(e).and_then(|n| schema.column_index(n).ok())
        {
            if !cols.contains(&i) {
                cols.push(i);
            }
        }
    }
    let mut row = Vec::new();
    if let Some(expr) = filter {
        include_filter_columns(expr, schema, &mut columns);
        row.resize(schema.columns.len(), Value::Null);
    }
    // Read any other projected fields in the same MVCC read. Preserve the
    // scan's column order independently of the order used for scoring.
    let positions: Vec<_> = output
        .unwrap_or_default()
        .iter()
        .map(|&i| {
            columns.iter().position(|&c| c == i).unwrap_or_else(|| {
                columns.push(i);
                columns.len() - 1
            })
        })
        .collect();
    let mut charge = ScopedCharge::new(0);
    let mut payloads = Vec::<Value>::new();
    if output.is_some() {
        let cells = k.saturating_mul(positions.len());
        charge.add_non_spillable(cells.saturating_mul(std::mem::size_of::<Value>()))?;
        payloads.try_reserve_exact(cells).map_err(|_| {
            crate::error::catalog::ER_OUTOFMEMORY.error("spatial KNN payload allocation failed")
        })?;
    }
    let mut examined = 0;
    let mut fetched = 0;
    charge.add_non_spillable(k.saturating_mul(std::mem::size_of::<Rank>()))?;
    let mut best = BinaryHeap::<Rank>::new();
    best.try_reserve_exact(k).map_err(|_| {
        crate::error::catalog::ER_OUTOFMEMORY.error("spatial KNN rank allocation failed")
    })?;
    let mut ties = SpatialCandidates::empty()?;
    let mut seen = HashSet::new();
    let heap = db.cached_heap_handle(schema.id)?;
    db.check_primary_read_view(schema, txn)?;
    // The cursor pins topology, not buffer pages. Prevent memory pressure
    // from reentering storage while that shared lease is outstanding.
    let _admission = crate::engine::executor::mem_budget::StorageLatchAdmissionScope::enter();
    let bounds = if geographic {
        crate::engine::geo::SearchWindow::geographic(&probe, 0., true)
    } else {
        probe.mbr().map(Into::into)
    };
    let Some(envelope) = bounds else {
        return Ok(None);
    };
    let mut walk = db.spatial_knn_cursor(schema, index, envelope, may_have_empty, txn)?;
    let mut geographic_probe =
        geographic.then(|| crate::engine::geo::sql::GeographyProbe::new(&probe));
    let mut cutoff = upper_bound;
    // With expensive spheroid scoring, refresh the first loose cutoff
    // before fetching a full batch. Grow back to full width on dense ties.
    let mut refill = if geographic { k.clamp(4, 64) } else { 64 };
    let mut remaining = k.saturating_mul(64).max(16384);
    let mut exhausted = false;
    while !exhausted {
        crate::engine::cancel::check_cancelled()?;
        let mut batch = [RowId {
            page_id: 0,
            slot_id: 0,
        }; 64];
        // Obtain an initial upper bound promptly; amortize subsequent
        // MVCC lookups for overlapping envelopes in small page-sorted groups.
        let target = if best.len() < k {
            (k - best.len()).min(batch.len())
        } else {
            let n = refill;
            refill = (refill * 2).min(batch.len());
            n
        };
        let mut len = 0;
        while len < target {
            let Some(id) = walk.next(cutoff)? else {
                exhausted = true;
                break;
            };
            if remaining == 0 {
                return Ok(None);
            }
            remaining -= 1;
            examined += 1;
            if seen.len() == seen.capacity() {
                let extra = seen.capacity().max(16);
                charge.add_non_spillable(extra * 32)?;
                seen.try_reserve(extra).map_err(|_| {
                    crate::error::catalog::ER_OUTOFMEMORY
                        .error("spatial KNN visibility set allocation failed")
                })?;
            }
            if seen.insert(id) {
                batch[len] = id;
                len += 1;
            }
        }
        if len == 0 {
            break;
        }
        let batch = &mut batch[..len];
        batch.sort_unstable();
        fetched += len as u64;
        let mut score = |id: RowId,
                         geom: &wodenbase_geo::Geom,
                         secondary: i64|
         -> Result<Option<usize>, QueryError> {
            let secondary = if matches!(tie_key, Some((_, false))) {
                !secondary
            } else {
                secondary
            };
            // No non-empty geometry can have negative distance. A worse
            // secondary key cannot improve an already-zero boundary.
            if best.len() == k {
                let ((d, key), _, _) = *best.peek().unwrap();
                if (d.is_none() || (d == Some(0) && !geom.is_empty())) && secondary > key {
                    return Ok(None);
                }
            }
            let distance = if let Some(prepared) = &mut geographic_probe {
                prepared.distance(geom)?
            } else {
                planar_distance(geom, &probe)?
            };
            if distance.is_some_and(|d| d > upper_bound) {
                return Ok(None);
            }
            // NULL sorts before zero. Distances are non-negative, so
            // their IEEE bit patterns preserve the exact numeric order.
            let key = (distance.map(f64::to_bits), secondary);
            let slot = if best.len() < k {
                let slot = best.len();
                best.push((key, id, slot));
                slot
            } else {
                let (worst, evicted, slot) = *best.peek().unwrap();
                if key > worst {
                    return Ok(None);
                }
                if key == worst {
                    if output.is_none() {
                        ties.extend_checked([id])?;
                        return Ok(None);
                    }
                    // Match stable sorting of the row-ID ordered scan.
                    if id >= evicted {
                        return Ok(None);
                    }
                }
                *best.peek_mut().unwrap() = (key, id, slot);
                if output.is_none() {
                    if best.peek().unwrap().0 == worst {
                        ties.extend_checked([evicted])?;
                    } else {
                        ties.clear();
                    }
                }
                slot
            };
            Ok(output.map(|_| slot))
        };
        // Only associate a lane with its input ID when all rows were
        // decoded. Deleted slots or undo versions require explicit IDs.
        let mut acc = [
            ColumnAccumulator::for_type(ColumnType::Geometry, len),
            ColumnAccumulator::for_type(ColumnType::LongLong, len),
        ];
        let decoded = if filter.is_none() && columns.len() == keys_only {
            db.read_row_columns_many_into_sink(
                &heap,
                schema,
                batch,
                txn,
                &columns,
                &mut BatchAccumSink::new(&mut acc[..columns.len()]),
            )?
        } else {
            None
        };
        if decoded == Some(len) {
            let [geometries, keys] = acc;
            let ColumnVector::Geometry {
                data,
                offsets,
                nulls: None,
            } = geometries.finish()
            else {
                return Ok(None);
            };
            let ColumnVector::I64 {
                data: keys,
                nulls: None,
            } = keys.finish()
            else {
                return Ok(None);
            };
            charge.add_non_spillable(data.capacity())?;
            for (i, &id) in batch.iter().enumerate() {
                let bytes = &data[offsets[i] as usize..offsets[i + 1] as usize];
                let geometry = crate::engine::geo::read_geometry(bytes)?;
                let secondary = if tie_key.is_some() { keys[i] } else { 0 };
                if let Some(slot) = score(id, &geometry.geom, secondary)? {
                    retain_row(&mut payloads, slot, &positions, &mut charge, |pos| {
                        if pos == 0 {
                            Value::Geometry(bytes.to_vec())
                        } else {
                            Value::Int(secondary)
                        }
                    })?;
                }
            }
            charge.release_bytes(data.capacity());
        } else {
            drop(acc);
            for (id, mut values) in
                db.read_row_columns_many_with_handle(&heap, schema, batch, txn, &columns)?
            {
                if let Some(expr) = filter {
                    for (&pos, v) in columns.iter().zip(&values).skip(1) {
                        row[pos] = v.clone();
                    }
                    let value = crate::engine::expr::eval_expr_legacy(expr, schema, &row)?;
                    if !crate::engine::expr::predicate_truthy(&value) {
                        continue;
                    }
                }
                let secondary = match tie_key.map(|_| &values[1]) {
                    None => 0,
                    Some(Value::Int(n)) => *n,
                    _ => return Ok(None),
                };
                let geometry = geom_value(&values[0], "ST_DISTANCE")?;
                if let Some(slot) = score(id, &geometry.geom, secondary)? {
                    retain_row(&mut payloads, slot, &positions, &mut charge, |pos| {
                        std::mem::replace(&mut values[pos], Value::Null)
                    })?;
                }
            }
        }
        if best.len() == k {
            let ((key, _), _, _) = best.peek().unwrap();
            cutoff = upper_bound.min(key.map(f64::from_bits).unwrap_or(0.));
        }
    }
    drop(walk);
    if db.index_repair_scope_version(schema.id, &index.name) != epoch {
        return Ok(None);
    }
    Ok(Some(Search {
        best,
        ties,
        payloads,
        charge,
        examined,
        fetched,
    }))
}

// Fixed cells are reserved once. Only the capacity owned by variable-length
// values changes when the heap replaces an earlier winner.
fn retain_row(
    payloads: &mut Vec<Value>,
    slot: usize,
    positions: &[usize],
    charge: &mut ScopedCharge,
    mut get: impl FnMut(usize) -> Value,
) -> Result<(), QueryError> {
    let start = slot * positions.len();
    let mut old = 0usize;
    let mut new = 0usize;
    for (i, &pos) in positions.iter().enumerate() {
        let value = get(pos);
        new = new.saturating_add(value.allocated_bytes());
        if let Some(previous) = payloads.get_mut(start + i) {
            old = old.saturating_add(previous.allocated_bytes());
            *previous = value;
        } else {
            payloads.push(value);
        }
    }
    charge.resize_component(old, new)
}
