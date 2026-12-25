//! Pull-based heap materialization after full-text candidate evaluation.

use super::super::analyze_stats::{self, FulltextStats};
use super::*;
use crate::engine::executor::mem_budget::{estimate_row_bytes, ScopedCharge};

pub(in crate::engine::executor::select) const FULLTEXT_BATCH_ROWS: usize = 256;

// Only the immediate ordered consumer can supply a rank goal. A LIMIT
// above a join, aggregate or DISTINCT cannot restrict the posting set.
#[derive(Clone, Copy)]
pub(super) struct Rank {
    k: usize,
    asc: bool,
    ties: bool,
    fingerprint: u64,
}
impl Rank {
    pub(super) fn for_order(plan: &PhysicalPlan, order: &[OrderBy], k: usize) -> Option<Self> {
        use crate::parser::{BinaryOp, Literal};
        let PhysicalPlan::FulltextScan {
            table,
            filter,
            like_prefilter: None,
            restrict_to_matches: true,
            match_fingerprint,
            needs_score,
            additional_matches,
            ..
        } = plan
        else {
            return None;
        };
        fn safe_filter(expr: &Expr, table: &PlanTable) -> bool {
            match expr {
                Expr::Identifier(col) => table
                    .schema
                    .column_index(col)
                    .is_ok_and(|i| table.schema.columns[i].data_type.is_integer()),
                Expr::CompoundIdentifier(parts) => parts.last().is_some_and(|col| {
                    table
                        .schema
                        .column_index(col)
                        .is_ok_and(|i| table.schema.columns[i].data_type.is_integer())
                }),
                Expr::Literal(Literal::Int(_))
                | Expr::BoundValue(Value::Int(_) | Value::UInt(_)) => true,
                Expr::Binary { left, op, right }
                    if matches!(
                        op,
                        BinaryOp::Eq
                            | BinaryOp::NotEq
                            | BinaryOp::Gt
                            | BinaryOp::GtEq
                            | BinaryOp::Lt
                            | BinaryOp::LtEq
                            | BinaryOp::And
                            | BinaryOp::Or
                    ) =>
                {
                    safe_filter(left, table) && safe_filter(right, table)
                }
                _ => false,
            }
        }
        let first = order.first()?;
        if k == 0
            || table.schema.row_security.enabled
            || filter.as_ref().is_some_and(|x| !safe_filter(x, table))
            || order[1..]
                .iter()
                .any(|item| !matches!(item.expr, Expr::Identifier(_) | Expr::CompoundIdentifier(_)))
        {
            return None;
        }
        let fingerprint = crate::engine::expr_program::expr_fingerprint(&first.expr);
        if !(*needs_score && *match_fingerprint == fingerprint
            || additional_matches
                .iter()
                .any(|m| m.needs_score && m.match_fingerprint == fingerprint))
        {
            return None;
        }
        Some(Self {
            k,
            asc: first.asc,
            ties: order.len() > 1,
            fingerprint,
        })
    }
}

struct RankedRows {
    rank: Rank,
    runtime: usize,
    returned: usize,
    cutoff: Option<f64>,
    plan_key: Option<PlanNodeId>,
    unsorted_tail: usize,
    next_window: usize,
}

impl Rank {
    fn compare(&self, scores: &AhHashMap<RowId, f64>, a: &RowId, b: &RowId) -> std::cmp::Ordering {
        let value = |id| scores.get(id).copied().unwrap_or_default();
        let c = value(a)
            .partial_cmp(&value(b))
            .unwrap_or(std::cmp::Ordering::Equal);
        (if self.asc { c } else { c.reverse() }).then_with(|| a.cmp(b))
    }
}

pub(super) fn open(
    db: &Arc<Database>,
    txn: TxnView,
    plan: &PhysicalPlan,
    rank: Option<Rank>,
) -> Result<Box<dyn PlanStream>, QueryError> {
    let plan_key = analyze_stats::plan_key(plan);
    if let PhysicalPlan::FulltextScan {
        table,
        index,
        mode,
        filter,
        additional_matches,
        restrict_to_matches: true,
        like_prefilter: None,
        ..
    } = plan
    {
        if table.schema.is_partitioned()
            && *mode != crate::parser::FtMode::QueryExpansion
            && additional_matches
                .iter()
                .all(|spec| spec.mode != crate::parser::FtMode::QueryExpansion)
            && crate::storage::rowid::query_column_index(&table.schema).is_none()
            && table.system_time.is_none()
            && !txn.historical
        {
            let mut covered = true;
            for idx in std::iter::once(index).chain(additional_matches.iter().map(|m| &m.index)) {
                covered &= idx.predicate.is_none()
                    && !idx.is_global()
                    && db.fulltext_index_covers_snapshot(idx, txn)?;
            }
            if covered {
                let ids = table
                    .resolved_partition_storage_ids(filter.as_ref())
                    .unwrap_or_else(|| table.schema.storage_ids());
                return Ok(Box::new(PartitionStreams {
                    db: Arc::clone(db),
                    txn,
                    plan: plan.clone(),
                    plan_key,
                    rank,
                    remaining: ids.into_iter(),
                    current: None,
                }));
            }
        }
    }
    open_leaf(db, txn, plan, None, plan_key, rank)
}

// A local RowId never escapes its physical stream. Only one set of posting
// lists is live at a time, while df and document lengths use the logical
// table (including any explicit PARTITION clause) in the same snapshot.
struct PartitionStreams {
    db: Arc<Database>,
    txn: TxnView,
    plan: PhysicalPlan,
    plan_key: Option<PlanNodeId>,
    remaining: std::vec::IntoIter<u64>,
    rank: Option<Rank>,
    current: Option<Box<dyn PlanStream>>,
}

impl PlanStream for PartitionStreams {
    fn next(&mut self) -> Result<Option<PlanRow>, QueryError> {
        loop {
            if let Some(stream) = &mut self.current {
                if let Some(row) = stream.next()? {
                    return Ok(Some(row));
                }
                self.current = None;
            }
            let Some(sid) = self.remaining.next() else {
                return Ok(None);
            };
            crate::engine::cancel::check_cancelled()?;
            self.current = Some(open_leaf(
                &self.db,
                self.txn,
                &self.plan,
                Some(sid),
                self.plan_key,
                self.rank,
            )?);
        }
    }
}

fn open_leaf(
    db: &Arc<Database>,
    txn: TxnView,
    plan: &PhysicalPlan,
    storage_id: Option<u64>,
    plan_key: Option<PlanNodeId>,
    rank: Option<Rank>,
) -> Result<Box<dyn PlanStream>, QueryError> {
    let PhysicalPlan::FulltextScan {
        table: corpus_table,
        index,
        mode,
        query,
        query_param,
        columns,
        match_fingerprint,
        filter,
        projected_columns,
        needs_score,
        restrict_to_matches,
        additional_matches,
        like_prefilter,
        base_access,
        row_goal,
        ..
    } = plan
    else {
        unreachable!("full-text stream requires a FulltextScan");
    };
    let mut local;
    let table = if let Some(sid) = storage_id {
        local = corpus_table.clone();
        let schema = Arc::make_mut(&mut local.schema);
        schema.id = sid;
        schema.partitioning = None;
        schema.indexes.retain(|idx| !idx.is_global());
        &local
    } else {
        corpus_table
    };
    let txn = crate::engine::executor::temporal::txn_for_table(txn, corpus_table);
    // A single positive term or prefix needs no global set for membership.
    // Pull bounded posting chunks so LIMIT can stop before reading every
    // expansion. Other boolean shapes retain the complete-set evaluator.
    // The row goal selects access/batch size only; the stream is never capped.
    if row_goal.is_some()
        && !needs_score
        && *restrict_to_matches
        && additional_matches.is_empty()
        && like_prefilter.is_none()
        && base_access.is_none()
        && filter.is_none()
        && !txn.historical
        && !table.schema.is_partitioned()
        && index.predicate.is_none()
        && db.fulltext_index_covers_snapshot(index, txn)?
    {
        use crate::storage::fulltext::boolean::{parse_boolean_query, Matcher, Occur};
        let query = resolve_fulltext_query(query, *query_param)?;
        let meta = index.fulltext.clone().unwrap_or_default();
        let tokenizer = crate::storage::fulltext::build_tokenizer_from_meta(&meta);
        let single = match mode {
            crate::parser::FtMode::QueryExpansion => None,
            crate::parser::FtMode::Boolean
                if crate::storage::fulltext::expression::extended(&query) =>
            {
                None
            }
            crate::parser::FtMode::NaturalLanguage => {
                match tokenizer.query_tokens(&query)?.as_slice() {
                    [term] => Some((term.clone(), true)),
                    _ => None,
                }
            }
            crate::parser::FtMode::Boolean => {
                match parse_boolean_query(&query, tokenizer.as_ref())?.as_slice() {
                    [clause] if clause.occur != Occur::MustNot => match &clause.matcher {
                        // The raw cursor cannot recheck secondary/tertiary weights.
                        Matcher::Prefix(prefix) if tokenizer.prefix_levels(prefix)[0] == prefix => {
                            Some((prefix.clone(), false))
                        }
                        Matcher::Term(tokens) if tokens.len() == 1 => {
                            Some((tokens[0].clone(), true))
                        }
                        _ => None,
                    },
                    _ => None,
                }
            }
        };
        if let Some((prefix, exact)) = single {
            let (low, high) = crate::storage::fulltext::boolean::posting_bounds(&prefix, exact);
            let cursor = db.range_index_snapshot_cursor(&table.schema, index, low, high, txn)?;
            let mut stream = FulltextScanStream::new(
                db,
                txn,
                table,
                filter,
                projected_columns.as_ref(),
                Vec::new(),
                Vec::new(),
                None,
            )?;
            if let Some(key) = plan_key {
                analyze_stats::add_fulltext_stats(
                    key,
                    FulltextStats {
                        path: if exact {
                            "term_cursor"
                        } else {
                            "prefix_cursor"
                        },
                        statistics: "none",
                        ..Default::default()
                    },
                );
            }
            stream.prefix = Some(PrefixCandidates {
                plan_key,
                cursor,
                index: index.clone(),
                prefix,
                exact,
                seen: ah_hash_set(),
                charge: ScopedCharge::new(0),
                batch_rows: row_goal
                    .unwrap_or(FULLTEXT_BATCH_ROWS)
                    .clamp(1, FULLTEXT_BATCH_ROWS),
                rollback_epoch: db.index_repair_rollback_epoch(table.schema.id, &index.name),
            });
            return Ok(Box::new(stream));
        }
    }
    if *mode == crate::parser::FtMode::NaturalLanguage
        && *restrict_to_matches
        && additional_matches.is_empty()
        && like_prefilter.is_none()
        && !txn.historical
        && !table.schema.is_partitioned()
        && index.predicate.is_none()
    {
        if let Some((spill, runtime)) = super::fulltext_spill::try_open(
            db,
            txn,
            table,
            corpus_table,
            index,
            query,
            *query_param,
            *match_fingerprint,
            *needs_score,
            plan_key,
        )? {
            let mut stream = FulltextScanStream::new(
                db,
                txn,
                table,
                filter,
                projected_columns.as_ref(),
                vec![runtime],
                Vec::new(),
                None,
            )?;
            stream.spill = Some(spill);
            return Ok(Box::new(stream));
        }
    }
    open_fulltext_scan(
        db,
        txn,
        table,
        corpus_table,
        index,
        *mode,
        query,
        *query_param,
        columns,
        *match_fingerprint,
        filter,
        projected_columns.as_ref(),
        *needs_score,
        *restrict_to_matches,
        additional_matches,
        like_prefilter.as_ref(),
        base_access.as_ref(),
        plan_key,
        rank,
    )
}

struct PrefixCandidates {
    plan_key: Option<PlanNodeId>,
    cursor: crate::storage::IndexRangeCursor,
    index: IndexSchema,
    prefix: String,
    exact: bool,
    seen: AhHashSet<RowId>,
    charge: ScopedCharge,
    batch_rows: usize,
    rollback_epoch: u64,
}

impl PrefixCandidates {
    fn next_batch(
        &mut self,
        db: &Arc<Database>,
        table: &PlanTable,
        txn: TxnView,
    ) -> Result<Vec<RowId>, QueryError> {
        loop {
            crate::engine::cancel::check_cancelled()?;
            let entries = self.cursor.next_chunk(self.batch_rows)?;
            if entries.is_empty() {
                return Ok(Vec::new());
            }
            let bytes = entries.iter().fold(0usize, |bytes, (key, _)| {
                let parts = key.0.iter().fold(0usize, |bytes, part| {
                    bytes
                        .saturating_add(std::mem::size_of::<KeyPart>())
                        .saturating_add(match part {
                            KeyPart::String(value) => value.capacity(),
                            KeyPart::Bytes(value) => value.capacity(),
                            _ => 0,
                        })
                });
                bytes
                    .saturating_add(std::mem::size_of::<(IndexKey, RowId)>())
                    .saturating_add(parts)
            });
            let mut chunk_charge = ScopedCharge::new(0);
            chunk_charge.add_non_spillable(bytes)?;
            // Validate every visited posting, even for membership-only reads.
            // Full keys must reach visibility checks: a retired payload and
            // the current payload can share the same token and RowId.
            db.validate_fulltext_posting_entries(&table.schema, &self.index, &entries)?;
            let visible = db.retry_if_rollback_overlapped(&table.schema, &self.index, || {
                let _exact = (db.index_repair_rollback_epoch(table.schema.id, &self.index.name)
                    != self.rollback_epoch)
                    .then(crate::storage::ExactIndexVisibility::enter);
                db.filter_visible_index_entries_mask(&table.schema, &self.index, &entries, txn)
            })?;
            let mut ids = Vec::with_capacity(entries.len());
            for ((key, row_id), visible) in entries.into_iter().zip(visible) {
                if !visible
                    || !matches!(key.0.first(), Some(KeyPart::String(token)) if token.starts_with(&self.prefix) && (!self.exact || token == &self.prefix))
                {
                    continue;
                }
                if !self.seen.contains(&row_id) {
                    // Hash-table growth headroom, retained until the stream
                    // is dropped. Deduplicate across all prefix expansions.
                    self.charge.add_non_spillable(64)?;
                    self.seen.insert(row_id);
                    ids.push(row_id);
                }
            }
            if let Some(key) = self.plan_key {
                analyze_stats::add_fulltext_stats(
                    key,
                    FulltextStats {
                        candidates: ids.len() as u64,
                        reserved_bytes: (chunk_charge.charged() + self.charge.charged()) as u64,
                        ..Default::default()
                    },
                );
            }
            if !ids.is_empty() {
                return Ok(ids);
            }
        }
    }
}

pub(super) struct FulltextScanStream {
    pub(super) zone_ids_charge: ScopedCharge,
    db: Arc<Database>,
    txn: TxnView,
    table: PlanTable,
    filter: Option<Expr>,
    projected_columns: Option<Arc<Vec<usize>>>,
    runtimes: Vec<FtMatchRuntime>,
    candidates: std::vec::IntoIter<RowId>,
    prefix: Option<PrefixCandidates>,
    ranked: Option<RankedRows>,
    spill: Option<super::fulltext_spill::Spilled>,
    heap_documents: Option<(Vec<Vec<Value>>, ScopedCharge)>,
    heap: Option<HeapHandle>,
    columns: Vec<usize>,
    column_metas: Vec<ColMetaRef>,
    score_metas: Vec<(usize, ColMetaRef)>,
    row_schema: super::super::row_schema::RowSchemaRef,
    current: std::vec::IntoIter<(RowId, Vec<Value>)>,
    batch_charge: ScopedCharge,
    eval_ctx: EvalQueryContext,
}

impl FulltextScanStream {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(
        db: &Arc<Database>,
        txn: TxnView,
        table: &PlanTable,
        filter: &Option<Expr>,
        projected_columns: Option<&Arc<Vec<usize>>>,
        runtimes: Vec<FtMatchRuntime>,
        candidates: Vec<RowId>,
        heap_documents: Option<(Vec<Vec<Value>>, ScopedCharge)>,
    ) -> Result<Self, QueryError> {
        let heap = if projected_columns.is_some() && heap_documents.is_none() {
            Some(db.cached_heap_handle(table.schema.id)?)
        } else {
            None
        };
        // Hidden score columns have one stable shape per query. Intern once,
        // rather than allocate and hash the same strings for every match.
        let score_metas: Vec<_> = runtimes
            .iter()
            .enumerate()
            .filter(|(_, runtime)| runtime.need_score)
            .map(|(index, runtime)| {
                (
                    index,
                    intern_col_meta(ColMeta {
                        table: table.schema.name.clone(),
                        alias: table.alias.clone(),
                        column: format!("{FT_SCORE_PREFIX}{:016x}", runtime.fingerprint),
                        column_type: ColumnType::Double,
                        ..Default::default()
                    }),
                )
            })
            .collect();
        let columns = projected_columns
            .map(|columns| columns.as_ref().clone())
            .unwrap_or_else(|| logical_visible_column_indices(&table.schema));
        let metas = cached_column_metas(table);
        let column_metas = columns
            .iter()
            .map(|&index| {
                metas.get(index).cloned().ok_or_else(|| {
                    error(
                        crate::error::catalog::ER_GET_ERRNO,
                        "projected column index out of bounds",
                    )
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        let mut all_metas = column_metas.clone();
        all_metas.extend(score_metas.iter().map(|(_, meta)| meta.clone()));
        // Narrow rows use linear lookup regardless of schema ownership.
        // Avoid an Arc increment/decrement per candidate on that path;
        // wide rows share the lazily built hashed lookup across the scan.
        let row_schema = if all_metas.len() > super::super::row_schema::LOOKUP_THRESHOLD {
            RowSchema::from_metas(&all_metas).into()
        } else {
            PlanRow::empty_schema()
        };
        Ok(Self {
            db: db.clone(),
            txn,
            table: table.clone(),
            filter: filter.clone(),
            projected_columns: projected_columns.cloned(),
            runtimes,
            zone_ids_charge: ScopedCharge::new(0),
            candidates: candidates.into_iter(),
            prefix: None,
            ranked: None,
            spill: None,
            heap_documents,
            heap,
            columns,
            column_metas,
            score_metas,
            row_schema,
            current: Vec::new().into_iter(),
            batch_charge: ScopedCharge::new(0),
            eval_ctx: EvalQueryContext::default(),
        })
    }

    pub(super) fn apply_rank(&mut self, rank: Rank, plan_key: Option<PlanNodeId>) {
        let Some(runtime) = self
            .runtimes
            .iter()
            .position(|r| r.fingerprint == rank.fingerprint && r.need_score)
        else {
            return;
        };
        let candidates = self.candidates.as_mut_slice();
        if candidates.len() <= rank.k {
            return;
        }
        let scores = &self.runtimes[runtime].scores;
        let value = |id: &RowId| scores.get(id).copied().unwrap_or_default();
        if rank.ties {
            // All peers must reach the outer comparison of secondary
            // keys. Keep the original heap order when selection cannot
            // eliminate any rows, even after applying a residual filter.
            let first = value(&candidates[0]);
            if value(candidates.last().unwrap()) == first
                && candidates.iter().all(|id| value(id) == first)
            {
                return;
            }
        }
        let mut unsorted_tail = 0;
        if self.filter.is_none() {
            // Candidate sets have passed snapshot visibility. Partition
            // before fetching projected columns. The outer heap still
            // handles secondary keys, collations and the final order.
            candidates.select_nth_unstable_by(rank.k - 1, |a, b| rank.compare(scores, a, b));
            let boundary = value(&candidates[rank.k - 1]);
            let mut keep = rank.k;
            if rank.ties {
                for i in rank.k..candidates.len() {
                    if value(&candidates[i]) == boundary {
                        candidates.swap(keep, i);
                        keep += 1;
                    }
                }
            }
            let mut selected =
                std::mem::replace(&mut self.candidates, Vec::new().into_iter()).collect::<Vec<_>>();
            selected.truncate(keep);
            selected.sort_unstable();
            self.candidates = selected.into_iter();
        } else {
            // Restrict only after k rows have actually passed the residual.
            unsorted_tail = candidates.len();
        }
        self.ranked = Some(RankedRows {
            rank,
            runtime,
            returned: 0,
            cutoff: None,
            plan_key,
            unsorted_tail,
            next_window: rank.k.saturating_mul(2).max(2 * FULLTEXT_BATCH_ROWS),
        });
        if let Some(key) = plan_key {
            analyze_stats::add_fulltext_stats(
                key,
                FulltextStats {
                    rank_goal: rank.k as u64,
                    ..Default::default()
                },
            );
        }
    }

    // Keep the unvisited suffix in place. A sparse residual may require
    // more windows, including all peers of a score that straddles a cut.
    // Geometric growth bounds the number of passes over the suffix.
    fn ready_candidates(&mut self) -> usize {
        let ids = self.candidates.as_mut_slice();
        let Some(state) = &mut self.ranked else {
            return ids.len();
        };
        if state.unsorted_tail != 0 && ids.len() == state.unsorted_tail {
            let n = state.next_window.min(ids.len());
            let scores = &self.runtimes[state.runtime].scores;
            let cmp = |a: &RowId, b: &RowId| state.rank.compare(scores, a, b);
            if n < ids.len() {
                ids.select_nth_unstable_by(n, cmp);
            }
            ids[..n].sort_unstable_by(cmp);
            state.unsorted_tail -= n;
            state.next_window = state.next_window.saturating_mul(2);
        }
        ids.len() - state.unsorted_tail
    }

    fn refill_candidates(&mut self) -> Result<bool, QueryError> {
        if let Some(spill) = &mut self.spill {
            self.candidates = spill.batch(&mut self.runtimes[0])?.into_iter();
            return Ok(self.candidates.len() != 0);
        }
        let Some(prefix) = &mut self.prefix else {
            return Ok(false);
        };
        let ids = prefix.next_batch(&self.db, &self.table, self.txn)?;
        let nonempty = !ids.is_empty();
        self.candidates = ids.into_iter();
        Ok(nonempty)
    }

    fn next_values(&mut self) -> Result<Option<(RowId, Vec<Value>)>, QueryError> {
        if self.heap.is_some() && self.projected_columns.is_some() {
            loop {
                if let Some(row) = self.current.next() {
                    return Ok(Some(row));
                }
                self.batch_charge = ScopedCharge::new(0);
                if self.candidates.as_slice().is_empty() && !self.refill_candidates()? {
                    return Ok(None);
                }
                crate::engine::cancel::check_cancelled()?;
                let ready = self.ready_candidates();
                if ready == 0 {
                    return Ok(None);
                }
                let remaining = self.candidates.as_slice();
                let count = ready.min(FULLTEXT_BATCH_ROWS).min(
                    self.ranked.as_ref().map_or(FULLTEXT_BATCH_ROWS, |r| {
                        r.rank.k.saturating_sub(r.returned).max(16)
                    }),
                );
                let rows = self.db.read_row_columns_many_with_handle(
                    self.heap.as_ref().unwrap(),
                    &self.table.schema,
                    &remaining[..count],
                    self.txn,
                    self.projected_columns.as_ref().unwrap(),
                )?;
                self.candidates.nth(count - 1);
                let bytes = rows.iter().fold(0usize, |bytes, (_, values)| {
                    bytes.saturating_add(estimate_row_bytes(values))
                });
                self.batch_charge.add_non_spillable(bytes)?;
                self.current = rows.into_iter();
            }
        }
        loop {
            if self.ranked.is_some() {
                self.ready_candidates();
            }
            let row_id = match self.candidates.next() {
                Some(id) => id,
                None if self.refill_candidates()? => continue,
                None => return Ok(None),
            };
            let values = if let Some((rows, _charge)) = &self.heap_documents {
                rows[super::fulltext_source::heap_document_offset(row_id)].clone()
            } else {
                let Some(stored) = self.db.read_row(&self.table.schema, row_id, self.txn)? else {
                    continue;
                };
                stored.values
            };
            return Ok(Some((row_id, values)));
        }
    }
}

impl PlanStream for FulltextScanStream {
    fn next(&mut self) -> Result<Option<PlanRow>, QueryError> {
        loop {
            // Projected, predicate-free rows are bounded by the heap batch;
            // check once per refill, as native batch scans do. Residual
            // expressions and row-at-a-time fallbacks retain per-row checks.
            if self.filter.is_some() || self.heap.is_none() {
                crate::engine::cancel::check_cancelled()?;
            }
            let Some((row_id, mut values)) = self.next_values()? else {
                return Ok(None);
            };
            if let Some(r) = &self.ranked {
                if let Some(key) = r.plan_key {
                    analyze_stats::add_fulltext_stats(
                        key,
                        FulltextStats {
                            rank_rows: 1,
                            ..Default::default()
                        },
                    );
                }
                if let Some(cutoff) = r.cutoff {
                    if !r.rank.ties
                        || fulltext_runtime_score(&self.runtimes[r.runtime], row_id) != cutoff
                    {
                        return Ok(None);
                    }
                }
            }
            let mut fields = Vec::with_capacity(self.column_metas.len() + self.score_metas.len());
            for (offset, (&column, meta)) in self.columns.iter().zip(&self.column_metas).enumerate()
            {
                let source = if self.heap.is_some() { offset } else { column };
                let value = values.get_mut(source).ok_or_else(|| {
                    error(
                        crate::error::catalog::ER_GET_ERRNO,
                        "stored row has too few values",
                    )
                })?;
                fields.push(PlanField {
                    meta: meta.clone(),
                    value: std::mem::replace(value, Value::Null),
                });
            }
            for (index, meta) in &self.score_metas {
                fields.push(PlanField {
                    meta: meta.clone(),
                    value: Value::Double(fulltext_runtime_score(&self.runtimes[*index], row_id)),
                });
            }
            let row = PlanRow {
                fields,
                schema: self.row_schema.clone(),
                ..Default::default()
            };
            if let Some(filter) = &self.filter {
                if !eval_plan_bool_with_db(&self.db, self.txn, filter, &row, &mut self.eval_ctx)? {
                    continue;
                }
            }
            if let Some(r) = &mut self.ranked {
                r.returned += 1;
                if self.filter.is_some() && r.returned == r.rank.k {
                    r.cutoff = Some(fulltext_runtime_score(&self.runtimes[r.runtime], row_id));
                }
            }
            return Ok(Some(row));
        }
    }
}
