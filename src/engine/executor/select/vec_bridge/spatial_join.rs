//! Page-ordered spatial scans and index joins. Keep a single window's row IDs, then
//! decode bounded heap batches directly into column vectors.
use super::super::analyze_stats::{add_spatial_stats, plan_key, SpatialStats};
use super::super::plan::{self, PlanStream, SpatialJoinInputs};
use super::*;
use crate::engine::executor::vec::batch::BatchAccumSink;
use crate::engine::geo::{
    sql::GeographyProbe, sql::SpatialPredicate, types::Geometry, Mbr, SearchWindow,
};
use crate::planner::{PlanTable, SpatialProbe};
use crate::storage::{HeapHandle, IndexSchema, RowId, SpatialCandidates};

pub(super) fn build<'a>(
    db: &'a Arc<Database>,
    txn: TxnView,
    plan: &'a PhysicalPlan,
    inputs: SpatialJoinInputs<'a>,
) -> Result<Option<VecBatchInput<'a>>, QueryError> {
    let Some(outer) = try_native_plan_row_stream(db, txn, inputs.outer)? else {
        return Ok(None);
    };
    let template = plan_output_template(plan);
    let schema = template_to_batch_schema(&template);
    let batch_rows = scan_decode_batch_rows(&schema);
    let stream: Box<dyn BatchOperator + 'a> =
        if let Some(access) = Access::new(inputs.inner, &schema, Some(inputs)) {
            plan::record_inlj_per_row_execution();
            Box::new(SpatialBatch {
                db,
                txn,
                driver: Driver::Join { inputs, outer },
                access,
                schema,
                batch_rows,
                current: None,
                fallback: None,
            })
        } else {
            Box::new(InljMrrBatchOperator {
                input: inputs.bind(db, txn, outer),
                schema,
                batch_rows,
                finished: false,
                initial_capacity: (crate::planner::estimated_rows(plan).ceil() as usize)
                    .max(8)
                    .min(batch_rows),
            })
        };
    Ok(Some(VecBatchInput { stream, template }))
}

pub(super) fn build_scan<'a>(
    db: &'a Arc<Database>,
    txn: TxnView,
    plan: &'a PhysicalPlan,
) -> Result<Option<VecBatchInput<'a>>, QueryError> {
    let template = plan_output_template(plan);
    let schema = template_to_batch_schema(&template);
    let Some(access) = Access::new(plan, &schema, None) else {
        return try_build_row_storage_batch(db, txn, plan);
    };
    let stream = Box::new(SpatialBatch {
        db,
        txn,
        driver: Driver::Scan {
            plan,
            started: false,
        },
        access,
        batch_rows: scan_decode_batch_rows(&schema),
        schema,
        current: None,
        fallback: None,
    });
    Ok(Some(VecBatchInput { stream, template }))
}

struct DistanceFilter<'a> {
    center: &'a Expr,
    limit: &'a Expr,
    inclusive: bool,
    first: bool,
}

struct Access<'a> {
    stats: Option<crate::planner::PlanNodeId>,
    distance: Option<DistanceFilter<'a>>,
    table: &'a PlanTable,
    index: &'a IndexSchema,
    probe: std::borrow::Cow<'a, SpatialProbe>,
    filter: &'a Option<Expr>,
    columns: Vec<usize>,
    start: usize,
    geom: usize,
    function: &'a str,
    column_first: bool,
}

impl<'a> Access<'a> {
    fn new(
        scan: &'a PhysicalPlan,
        schema: &BatchSchema,
        join: Option<SpatialJoinInputs<'a>>,
    ) -> Option<Self> {
        use std::borrow::Cow;
        // Small row goals should stop at the cursor, before sorting all IDs.
        if scan_row_goal().is_some() {
            return None;
        }
        let PhysicalPlan::SpatialScan {
            table,
            index,
            query_probe,
            projected_columns,
            filter,
            ..
        } = scan
        else {
            return None;
        };
        // A binary spatial predicate and a distance bound on the same
        // column can share the decoded candidate. Keep the driving window:
        // different parts of a geometry may satisfy each conjunct.
        let mut distance = None;
        let predicate = match (join, query_probe, filter.as_ref()) {
            (
                None,
                SpatialProbe::Parameter { .. } | SpatialProbe::Constant { .. },
                Some(Expr::Binary {
                    op: crate::parser::BinaryOp::And,
                    left,
                    right,
                }),
            ) => {
                use crate::planner::spatial_distance::comparison;
                let (other, (column, center, limit, inclusive), first) =
                    if let Some(cmp) = comparison(right) {
                        (left.as_ref(), cmp, false)
                    } else {
                        (right.as_ref(), comparison(left)?, true)
                    };
                if !column.eq_ignore_ascii_case(index.columns.first()?) {
                    return None;
                }
                distance = Some(DistanceFilter {
                    center,
                    limit,
                    inclusive,
                    first,
                });
                Some(other)
            }
            _ => filter.as_ref(),
        };
        let (function, column_first, probe) = match (join, query_probe, predicate) {
            (None, SpatialProbe::Nearest { .. }, None) if !table.schema.is_partitioned() => {
                ("ST_DISTANCE", true, Cow::Borrowed(query_probe))
            }
            (
                None,
                SpatialProbe::Radius {
                    geographic: true,
                    center,
                    radius,
                    inclusive,
                },
                Some(filter),
            ) => {
                let b = crate::planner::spatial_distance::bound(filter)?;
                // Preserve the order of the exact operands, including tie handling.
                if !matches!(b.name, "ST_DWITHINSPHEROID" | "ST_DISTANCESPHEROID")
                    || b.inclusive != *inclusive
                    || !crate::planner::expr_column_name(&b.args[0])?
                        .eq_ignore_ascii_case(index.columns.first()?)
                    || !crate::engine::expr_program::expr_semantically_eq(&b.args[1], center)
                    || !crate::engine::expr_program::expr_semantically_eq(b.limit, radius)
                {
                    return None;
                }
                (b.name, true, Cow::Borrowed(query_probe))
            }
            (
                Some(inputs),
                SpatialProbe::OuterColumn {
                    function,
                    column_first: true,
                    distance: Some(_),
                    ..
                },
                None,
            ) if matches!(
                function.as_str(),
                "ST_DWITHINSPHEROID" | "ST_DISTANCESPHEROID"
            ) && crate::planner::spatial_distance::bound(inputs.condition).is_some() =>
            {
                (function.as_str(), true, Cow::Borrowed(query_probe))
            }
            (
                None,
                SpatialProbe::Radius {
                    geographic: false,
                    center,
                    radius,
                    inclusive,
                },
                Some(filter),
            ) => {
                let (column, p, r, closed) = crate::planner::spatial_distance::comparison(filter)?;
                if !column.eq_ignore_ascii_case(index.columns.first()?)
                    || closed != *inclusive
                    || !crate::engine::expr_program::expr_semantically_eq(p, center)
                    || !crate::engine::expr_program::expr_semantically_eq(r, radius)
                {
                    return None;
                }
                ("ST_DISTANCE", true, Cow::Borrowed(query_probe))
            }
            (
                Some(inputs),
                SpatialProbe::OuterColumn {
                    function,
                    column_first,
                    distance,
                    ..
                },
                None,
            ) if !function.ends_with("SPHEROID")
                && !inputs.preserve_outer
                && (matches!(inputs.condition, Expr::Function { .. })
                    || distance.is_some()
                        && crate::planner::spatial_distance::bound(inputs.condition).is_some()) =>
            {
                (function.as_str(), *column_first, Cow::Borrowed(query_probe))
            }
            (
                None,
                SpatialProbe::Parameter {
                    function,
                    column_first,
                    ..
                }
                | SpatialProbe::Constant {
                    function,
                    column_first,
                    ..
                },
                Some(Expr::Function { name, args, .. }),
            ) if args.len() == 2 && name.eq_ignore_ascii_case(function) => {
                let col = usize::from(!*column_first);
                let name = crate::planner::expr_column_name(&args[col])?;
                if !name.eq_ignore_ascii_case(index.columns.first()?)
                    || !crate::planner::expr_is_deterministic(&args[1 - col])
                {
                    return None;
                }
                // The costed constant carries only an envelope. Recover the
                // exact operand from the residual and bind once on first pull.
                let probe = match query_probe {
                    SpatialProbe::Constant { .. } => Cow::Owned(SpatialProbe::Parameter {
                        expr: args[1 - col].clone(),
                        function: function.clone(),
                        column_first: *column_first,
                    }),
                    _ => Cow::Borrowed(query_probe),
                };
                (function.as_str(), *column_first, probe)
            }
            _ => return None,
        };
        let columns =
            scan_projection_columns(table, projected_columns.as_deref().map(Vec::as_slice));
        let key = table.schema.column_index(index.columns.first()?).ok()?;
        let geom = columns.iter().position(|&i| i == key)?;
        let start = if join.is_none_or(|inputs| inputs.inner_left) {
            0
        } else {
            schema.fields().len().checked_sub(columns.len())?
        };
        if start + columns.len() > schema.len()
            || schema.fields().get(start + geom)?.column_type != ColumnType::Geometry
        {
            return None;
        }
        Some(Self {
            stats: plan_key(scan),
            distance,
            table,
            index,
            probe,
            filter,
            columns,
            start,
            geom,
            function,
            column_first,
        })
    }

    fn bind(&self, row: &PlanRow) -> Result<Option<(Recheck<'a>, SearchWindow)>, ()> {
        if let SpatialProbe::Radius {
            geographic: true,
            center,
            radius,
            inclusive,
        } = self.probe.as_ref()
        {
            let (g, r, w) = crate::planner::spatial_distance::bind_geographic(
                &self.table.schema,
                self.index,
                center,
                radius,
            )
            .ok_or(())?;
            return Ok(Some((
                Recheck::Geographic(Box::new(GeographyProbe::owned(g)), r, *inclusive),
                w,
            )));
        }
        if let SpatialProbe::Radius {
            geographic: false,
            center,
            radius,
            inclusive,
        } = self.probe.as_ref()
        {
            let (probe, radius, bounds) = crate::planner::spatial_distance::bind_radius(
                &self.table.schema,
                self.index,
                center,
                radius,
            )
            .ok_or(())?;
            return Ok(Some((
                Recheck::Radius(BoundRadius {
                    probe,
                    radius,
                    inclusive: *inclusive,
                }),
                bounds.into(),
            )));
        }
        let distance = if let Some(filter) = &self.distance {
            let (probe, radius, _) = crate::planner::spatial_distance::bind_radius(
                &self.table.schema,
                self.index,
                filter.center,
                filter.limit,
            )
            .ok_or(())?;
            Some((
                BoundRadius {
                    probe,
                    radius,
                    inclusive: filter.inclusive,
                },
                filter.first,
            ))
        } else {
            None
        };
        use plan::SpatialWindow;
        match plan::bind_spatial_window(self.table, self.index, &self.probe, Some(row))
            .map_err(|_| ())?
        {
            SpatialWindow::Geographic(w, g, r, closed) => Ok(Some((
                Recheck::Geographic(Box::new(GeographyProbe::owned(g)), r, closed),
                w,
            ))),
            SpatialWindow::Fallback => Err(()),
            SpatialWindow::Empty => Ok(None),
            SpatialWindow::Distance {
                probe,
                window,
                radius,
                inclusive,
            } => Ok(Some((
                Recheck::Radius(BoundRadius {
                    probe,
                    radius,
                    inclusive,
                }),
                window.into(),
            ))),
            SpatialWindow::Binary(geometry, window) => Ok(Some((
                Recheck::Binary {
                    distance,
                    predicate: SpatialPredicate::from_name(self.function).ok_or(())?,
                    function: self.function,
                    column_first: self.column_first,
                    geometry,
                },
                window.into(),
            ))),
        }
    }

    fn decode(
        &self,
        db: &Database,
        txn: TxnView,
        heap: &HeapHandle,
        ids: &[RowId],
        schema: &BatchSchema,
    ) -> Result<(Vec<ColumnVector>, usize), QueryError> {
        let accumulators = || {
            schema.fields()[self.start..self.start + self.columns.len()]
                .iter()
                .map(|field| ColumnAccumulator::for_field(field, ids.len()))
                .collect::<Vec<_>>()
        };
        let mut acc = accumulators();
        db.check_primary_read_view(&self.table.schema, txn)?;
        let count = if let Some(n) = db.read_row_columns_many_into_sink(
            heap,
            &self.table.schema,
            ids,
            txn,
            &self.columns,
            &mut BatchAccumSink::new(&mut acc),
        )? {
            n
        } else {
            add_spatial_stats(
                self.stats,
                SpatialStats {
                    mvcc_retries: 1,
                    ..Default::default()
                },
            );
            // A cold page, old layout or invisible version invalidates the
            // entire speculative sink. Retry only this window through MVCC.
            drop(acc);
            acc = accumulators();
            let rows = db.read_row_columns_many_with_handle(
                heap,
                &self.table.schema,
                ids,
                txn,
                &self.columns,
            )?;
            for (_, values) in &rows {
                for (column, value) in acc.iter_mut().zip(values) {
                    column.push(value);
                }
            }
            rows.len()
        };
        let columns = acc
            .into_iter()
            .map(ColumnAccumulator::finish_validated)
            .collect::<Result<Vec<_>, _>>()?;
        Ok((columns, count))
    }
}

struct BoundRadius {
    probe: wodenbase_geo::Geom,
    radius: f64,
    inclusive: bool,
}

impl BoundRadius {
    fn matches(&self, candidate: &Geometry) -> Result<bool, QueryError> {
        // Distances are f64. The previous representable radius expresses
        // a strict inequality without rounding a boundary hit inwards.
        if !self.inclusive && self.radius == 0.0 {
            return Ok(false);
        }
        let limit = if self.inclusive {
            self.radius
        } else {
            self.radius.next_down()
        };
        std::panic::catch_unwind(|| {
            wodenbase_geo::algo::dwithin_checked(
                &candidate.geom,
                &self.probe,
                limit,
                crate::engine::cancel::check_cancelled,
            )
        })
        .map_err(|_| crate::engine::geo::invalid_gis_data("ST_DISTANCE"))?
    }
}

enum Recheck<'a> {
    Binary {
        predicate: SpatialPredicate,
        function: &'a str,
        column_first: bool,
        geometry: Geometry,
        distance: Option<(BoundRadius, bool)>,
    },
    Radius(BoundRadius),
    Geographic(Box<GeographyProbe<'static>>, f64, bool),
}

impl Recheck<'_> {
    fn matches(&mut self, bytes: &[u8]) -> Result<bool, QueryError> {
        let candidate = crate::engine::geo::read_geometry(bytes)?;
        match self {
            Self::Binary {
                predicate,
                function,
                column_first,
                geometry,
                distance,
            } => {
                let binary =
                    || predicate.matches_candidate(function, &candidate, geometry, *column_first);
                match distance {
                    Some((d, true)) => Ok(d.matches(&candidate)? && binary()?),
                    Some((d, false)) => Ok(binary()? && d.matches(&candidate)?),
                    None => binary(),
                }
            }
            Self::Radius(d) => d.matches(&candidate),
            Self::Geographic(probe, r, closed) => {
                if candidate.srid != 4326 {
                    return Err(crate::engine::geo::srid_mismatch(
                        "ST_DWithinSpheroid",
                        candidate.srid,
                        4326,
                    ));
                }
                probe.within(&candidate.geom, *r, *closed)
            }
        }
    }
}

struct Probe<'a> {
    row: PlanRow,
    // ORDER BY rechecks the entire final batch, including ties.
    recheck: Option<Recheck<'a>>,
    window: SearchWindow,
    matched: bool,
    partitions: std::vec::IntoIter<u64>,
    pending: Option<Partition>,
    batch_rows: usize,
    row_bytes: usize,
}

struct Partition {
    heap: HeapHandle,
    ids: SpatialCandidates,
    offset: usize,
    _local: mem_budget::ScopedCharge,
}

enum Driver<'a> {
    Scan {
        plan: &'a PhysicalPlan,
        started: bool,
    },
    Join {
        inputs: SpatialJoinInputs<'a>,
        outer: Box<dyn PlanStream + 'a>,
    },
}

struct SpatialBatch<'a> {
    db: &'a Arc<Database>,
    txn: TxnView,
    driver: Driver<'a>,
    access: Access<'a>,
    schema: Arc<BatchSchema>,
    batch_rows: usize,
    current: Option<Probe<'a>>,
    fallback: Option<Box<dyn BatchOperator + 'a>>,
}

impl BatchOperator for SpatialBatch<'_> {
    fn schema(&self) -> &Arc<BatchSchema> {
        &self.schema
    }
    fn properties(&self) -> BatchProperties {
        BatchProperties::UNORDERED_SINGLE
    }

    fn next_batch(&mut self) -> Result<Option<Batch>, QueryError> {
        let a = &self.access;
        loop {
            crate::engine::cancel::check_cancelled()?;
            if let Some(stream) = &mut self.fallback {
                if let Some(batch) = stream.next_batch()? {
                    return Ok(Some(batch));
                }
                self.fallback = None;
            }
            let Some(probe) = &mut self.current else {
                // A standalone scan drives a single window and contributes
                // no outer fields to the resulting batch.
                let row = match &mut self.driver {
                    Driver::Scan { started, .. } => {
                        if *started {
                            return Ok(None);
                        }
                        *started = true;
                        PlanRow::default()
                    }
                    Driver::Join { outer, .. } => {
                        let Some(row) = outer.next()? else {
                            return Ok(None);
                        };
                        row
                    }
                };
                if let SpatialProbe::Nearest {
                    tie_key,
                    center,
                    k,
                    offset,
                    binding,
                } = a.probe.as_ref()
                {
                    let (k, _) = binding.resolve_k_offset(*k, *offset);
                    let Some(ids) = plan::nearest_candidates(
                        self.db,
                        self.txn,
                        a.table,
                        a.index,
                        center,
                        k,
                        *tie_key,
                        a.filter.as_ref(),
                        None,
                    )?
                    else {
                        // Discovery is complete. Avoid opening the spatial
                        // plan again if a full input is required.
                        self.fallback = Some(Box::new(InljMrrBatchOperator {
                            input: super::super::stream::seq_scan_stream(
                                self.db,
                                self.txn,
                                a.table,
                                a.filter,
                                &[],
                                Some(&a.columns),
                                false,
                            )?,
                            schema: self.schema.clone(),
                            batch_rows: self.batch_rows,
                            finished: false,
                            initial_capacity: self.batch_rows.min(64),
                        }));
                        continue;
                    };
                    // Retain only exact winners and boundary ties. Reuse the
                    // normal page-ordered decoder without a second tree walk.
                    let mut ids = ids;
                    ids.sort_unstable();
                    self.current = Some(Probe {
                        row,
                        recheck: None,
                        window: Mbr::new(0., 0., 0., 0.).into(),
                        matched: false,
                        partitions: Vec::new().into_iter(),
                        pending: Some(Partition {
                            heap: self.db.cached_heap_handle(a.table.schema.id)?,
                            ids,
                            offset: 0,
                            _local: mem_budget::ScopedCharge::new(0),
                        }),
                        batch_rows: self.batch_rows,
                        row_bytes: (a.columns.len() * std::mem::size_of::<Value>()).max(1),
                    });
                    continue;
                }
                let (recheck, window) = match a.bind(&row) {
                    Ok(Some(bound)) => bound,
                    Ok(None) if matches!(&self.driver,Driver::Join{inputs,..} if inputs.preserve_outer) => {
                        return unmatched(&self.schema, a, &row).map(Some)
                    }
                    Ok(None) => continue,
                    Err(_) => {
                        add_spatial_stats(
                            a.stats,
                            SpatialStats {
                                binding_fallbacks: 1,
                                ..Default::default()
                            },
                        );
                        // Preserve deferred diagnostics on the original stream.
                        match &self.driver {
                            Driver::Scan { plan, .. } => {
                                self.fallback =
                                    try_build_row_storage_batch(self.db, self.txn, plan)?
                                        .map(|input| input.stream);
                            }
                            Driver::Join { inputs, .. } => {
                                self.fallback = Some(Box::new(InljMrrBatchOperator {
                                    input: inputs.bind(
                                        self.db,
                                        self.txn,
                                        Box::new(plan::MaterializedStream::new(vec![row])),
                                    ),
                                    schema: self.schema.clone(),
                                    batch_rows: self.batch_rows,
                                    finished: false,
                                    initial_capacity: 1,
                                }));
                            }
                        }
                        continue;
                    }
                };
                if matches!(self.driver, Driver::Join { .. }) {
                    crate::engine::perf_events::record_work(
                        crate::engine::perf_events::WorkField::SelectRangeCheck,
                        1,
                    );
                }
                let partitions =
                    plan::run_plan_scan_with_partition_pruning(a.table, a.filter, || {
                        Ok(self.db.scan_storage_ids(&a.table.schema))
                    })?;
                // Bound repeated variable-width outer values as well as the
                // inner decode workspace. Reconcile with actual lane sizes on
                // publication. A single oversized row still requires admission.
                let row_bytes = plan_row_owned_heap_bytes(&row)
                    .saturating_add(a.columns.len() * std::mem::size_of::<Value>())
                    .max(1);
                let target = scan_worker_buffer_bytes()
                    .unwrap_or(usize::MAX)
                    .min(256 * 1024);
                let batch_rows = (target / row_bytes).clamp(1, self.batch_rows);
                self.current = Some(Probe {
                    row,
                    recheck: Some(recheck),
                    matched: false,
                    window,
                    partitions: partitions.into_iter(),
                    pending: None,
                    batch_rows,
                    row_bytes,
                });
                continue;
            };
            let Some(part) = &mut probe.pending else {
                let Some(id) = probe.partitions.next() else {
                    let finished = self.current.take().unwrap();
                    if !finished.matched
                        && matches!(&self.driver,Driver::Join{inputs,..} if inputs.preserve_outer)
                    {
                        return unmatched(&self.schema, a, &finished.row).map(Some);
                    }
                    continue;
                };
                let mut table = (*a.table.schema).clone();
                table.id = id;
                let mut ids =
                    self.db
                        .spatial_search_visible(&table, a.index, probe.window, self.txn)?;
                add_spatial_stats(
                    a.stats,
                    SpatialStats {
                        pages: ids.pages_visited,
                        candidates: ids.len() as u64,
                        ..Default::default()
                    },
                );
                if ids.is_empty() {
                    continue;
                }
                // StorageScratch owns the process charge. Enforce smaller
                // query-local budgets for the retained physical candidates.
                let mut local = mem_budget::ScopedCharge::for_budget(
                    mem_budget::current_budget().filter(|b| !b.tracks_process()),
                );
                local.add_non_spillable(ids.capacity() * std::mem::size_of::<RowId>())?;
                // Row IDs are local to this partition and driving row. Sort
                // once for both visibility-repair dedup and heap locality.
                crate::engine::cancel::check_cancelled()?;
                ids.sort_unstable();
                ids.dedup();
                probe.pending = Some(Partition {
                    heap: self.db.cached_heap_handle(id)?,
                    ids,
                    offset: 0,
                    _local: local,
                });
                continue;
            };
            if part.offset == part.ids.len() {
                probe.pending = None;
                continue;
            }
            let end = (part.offset + probe.batch_rows).min(part.ids.len());
            let ids = &part.ids[part.offset..end];
            let mut charge = mem_budget::ScopedCharge::new(0);
            charge.add_non_spillable(ids.len().saturating_mul(probe.row_bytes))?;
            let (mut columns, rows) = a.decode(self.db, self.txn, &part.heap, ids, &self.schema)?;
            part.offset = end;
            if rows == 0 {
                continue;
            }
            let Some(recheck) = &mut probe.recheck else {
                return Ok(Some(
                    Batch::with_row_count(self.schema.clone(), columns, rows)
                        .with_memory_charge(charge)?,
                ));
            };
            let lane = &columns[a.geom];
            let ColumnVector::Geometry { offsets, data, .. } = lane else {
                return Err(
                    crate::error::catalog::ER_INTERNAL_ERROR.error("invalid spatial geometry lane")
                );
            };
            // A rectangular window often accepts the entire batch. Build
            // a selection only when the exact predicate rejects a row.
            let mut keep: Option<Vec<u32>> = None;
            let geographic = matches!(recheck, Recheck::Geographic(..));
            let mut previous = None;
            let mut exact = 0u64;
            for i in 0..rows {
                if i % 256 == 0 {
                    crate::engine::cancel::check_cancelled()?;
                }
                let bytes = &data[offsets[i] as usize..offsets[i + 1] as usize];
                // Cache only successful Boolean checks of identical visible
                // bytes within this immutable batch and this driving probe.
                let matched = if lane.is_null(i) {
                    false
                } else if let Some((_, answer)) = previous.filter(|(last, _)| *last == bytes) {
                    answer
                } else {
                    let answer = recheck.matches(bytes)?;
                    exact += 1;
                    if geographic {
                        previous = Some((bytes, answer));
                    }
                    answer
                };
                if !matched {
                    keep.get_or_insert_with(|| {
                        let mut indices = Vec::with_capacity(rows);
                        indices.extend(0..i as u32);
                        indices
                    });
                } else if let Some(indices) = &mut keep {
                    indices.push(i as u32);
                }
            }
            if a.stats.is_some() {
                let decoded = lane.count_non_null() as u64;
                add_spatial_stats(
                    a.stats,
                    SpatialStats {
                        decoded,
                        exact,
                        ..Default::default()
                    },
                );
            }
            if keep.as_ref().is_some_and(Vec::is_empty) {
                continue;
            }
            probe.matched = true;
            let outer_start = if a.start == 0 { columns.len() } else { 0 };
            if probe.row.fields.len() + columns.len() != self.schema.len() {
                return Err(crate::error::catalog::ER_INTERNAL_ERROR
                    .error("spatial projection width mismatch"));
            }
            let mut outer = Vec::with_capacity(probe.row.fields.len());
            for (i, field) in probe.row.fields.iter().enumerate() {
                let mut acc =
                    ColumnAccumulator::for_field(&self.schema.fields()[outer_start + i], rows);
                for _ in 0..rows {
                    acc.push(&field.value);
                }
                outer.push(acc.finish_validated()?);
            }
            if a.start == 0 {
                columns.extend(outer);
            } else {
                outer.extend(columns);
                columns = outer;
            }
            let mut batch = Batch::with_row_count(self.schema.clone(), columns, rows)
                .with_memory_charge(charge)?;
            if let Some(keep) = keep {
                batch = batch.with_selection(Selection::Indices(keep));
            }
            return Ok(Some(batch));
        }
    }
}

fn unmatched(
    schema: &Arc<BatchSchema>,
    a: &Access<'_>,
    row: &PlanRow,
) -> Result<Batch, QueryError> {
    let mut charge = mem_budget::ScopedCharge::new(0);
    charge.add_non_spillable(
        plan_row_owned_heap_bytes(row) + schema.len() * std::mem::size_of::<Value>(),
    )?;
    let mut columns = Vec::with_capacity(schema.len());
    let mut outer = row.fields.iter();
    for (i, field) in schema.fields().iter().enumerate() {
        let mut acc = ColumnAccumulator::for_field(field, 1);
        if (a.start..a.start + a.columns.len()).contains(&i) {
            acc.push(&Value::Null);
        } else {
            acc.push(
                &outer
                    .next()
                    .ok_or_else(|| {
                        crate::error::catalog::ER_INTERNAL_ERROR
                            .error("spatial projection width mismatch")
                    })?
                    .value,
            );
        }
        columns.push(acc.finish_validated()?);
    }
    Batch::with_row_count(schema.clone(), columns, 1).with_memory_charge(charge)
}
