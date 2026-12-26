//! Conservative R-tree windows for planar and WGS84 distance. Keep the original
//! filter and TopK above the scan. A probe is never a cached parameter value.
use super::*;
use crate::engine::geo::{
    sql::geom_value,
    srs::{find, SrsKind},
    types::Geom,
    Mbr,
};

fn scalar(expr: &Expr) -> bool {
    matches!(
        expr,
        Expr::Literal(_) | Expr::BoundValue(_) | Expr::Placeholder(_)
    )
}

pub(crate) fn arguments(expr: &Expr) -> Option<(&str, &Expr, bool)> {
    let Expr::Function { name, args, .. } = expr else {
        return None;
    };
    let geographic = name.eq_ignore_ascii_case("ST_DISTANCESPHEROID");
    if (!name.eq_ignore_ascii_case("ST_DISTANCE") && !geographic) || args.len() != 2 {
        return None;
    }
    operands(args).map(|(col, e)| (col, e, geographic))
}

fn operands(args: &[Expr]) -> Option<(&str, &Expr)> {
    let (column, center) = if let Some(name) = expr_column_name(&args[0]) {
        (name, &args[1])
    } else {
        (expr_column_name(&args[1])?, &args[0])
    };
    if !scalar(center) {
        let Expr::Function { name, args, .. } = center else {
            return None;
        };
        if !matches!(
            name.to_ascii_uppercase().as_str(),
            "POINT"
                | "ST_GEOMFROMEWKT"
                | "ST_GEOMFROMEWKB"
                | "ST_GEOMFROMTEXT"
                | "ST_POINTFROMTEXT"
                | "ST_GEOMFROMWKB"
                | "ST_POINTFROMWKB"
        ) || !args.iter().all(scalar)
        {
            return None;
        }
    }
    Some((column, center))
}

fn planar_srid(table: &TableSchema, column: &str) -> Option<u32> {
    let col = &table.columns[table.column_index(column).ok()?];
    let DataTypeKind::Geometry { srid: Some(id), .. } = col.data_type else {
        return None;
    };
    (!col.nullable && find(id).ok()??.kind != SrsKind::Geographic).then_some(id)
}

// Invalid/NULL operands go back to the original expression, preserving
// deferred errors for empty inputs.
pub(crate) fn probe(
    table: &TableSchema,
    index: &IndexSchema,
    expr: &Expr,
    geographic: bool,
) -> Option<Geom> {
    let srid = if geographic {
        4326
    } else {
        planar_srid(table, index.columns.first()?)?
    };
    let value = crate::engine::expr::eval_expr_legacy(expr, table, &[]).ok()?;
    let geometry = geom_value(&value, "ST_DISTANCE").ok()?;
    (srid == geometry.srid).then_some(geometry.geom)
}

pub(crate) fn radius(table: &TableSchema, expr: &Expr) -> Option<f64> {
    let value = crate::engine::expr::eval_expr_legacy(expr, table, &[]).ok()?;
    radius_value(&value)
}
pub(crate) fn radius_value(value: &Value) -> Option<f64> {
    if !matches!(
        value,
        Value::Int(_)
            | Value::UInt(_)
            | Value::Float(_)
            | Value::Double(_)
            | Value::Decimal(_)
            | Value::DecimalCompact(..)
            | Value::Decimal128(..)
            | Value::DecimalWide(_)
    ) {
        return None;
    }
    let r = crate::engine::expr::numeric(value).ok()?;
    (r.is_finite() && r >= 0.).then_some(r)
}

pub(crate) fn window(p: Mbr, r: f64) -> Option<Mbr> {
    // Expand the complete probe envelope, with slack for rounded differences, segment
    // projection and cancellation in center +/- radius. Never round inward.
    let scale = p
        .minx
        .abs()
        .max(p.miny.abs())
        .max(p.maxx.abs())
        .max(p.maxy.abs())
        .max(r)
        .max(f64::MIN_POSITIVE);
    let pad = scale * (32. * f64::EPSILON);
    let lo = |x: f64| (x - r - pad).next_down();
    let hi = |x: f64| (x + r + pad).next_up();
    let bounds = [lo(p.minx), lo(p.miny), hi(p.maxx), hi(p.maxy)];
    bounds
        .iter()
        .all(|v| v.is_finite())
        .then(|| Mbr::new(bounds[0], bounds[1], bounds[2], bounds[3]))
}

pub(crate) fn bind_radius(
    table: &TableSchema,
    index: &IndexSchema,
    center: &Expr,
    limit: &Expr,
) -> Option<(Geom, f64, Mbr)> {
    let p = probe(table, index, center, false)?;
    let r = radius(table, limit)?;
    let bounds = window(p.mbr()?, r)?;
    Some((p, r, bounds))
}

pub(crate) struct Bound<'a> {
    pub name: &'static str,
    pub args: &'a [Expr],
    pub limit: &'a Expr,
    pub inclusive: bool,
}

pub(crate) fn bound(expr: &Expr) -> Option<Bound<'_>> {
    if let Expr::Function { name, args, .. } = expr {
        if args.len() == 2 && name.eq_ignore_ascii_case("ST_INTERSECTSSPHEROID") {
            static R: std::sync::OnceLock<Expr> = std::sync::OnceLock::new();
            return Some(Bound {
                name: "ST_INTERSECTSSPHEROID",
                args,
                limit: R.get_or_init(|| Expr::BoundValue(Value::Double(0.00001))),
                inclusive: true,
            });
        }
        if (name.eq_ignore_ascii_case("ST_DWITHIN")
            || name.eq_ignore_ascii_case("ST_DWITHINSPHEROID"))
            && args.len() == 3
            && (scalar(&args[2]) || expr_column_name(&args[2]).is_some())
        {
            return Some(Bound {
                name: if name.eq_ignore_ascii_case("ST_DWITHIN") {
                    "ST_DWITHIN"
                } else {
                    "ST_DWITHINSPHEROID"
                },
                args: &args[..2],
                limit: &args[2],
                inclusive: true,
            });
        }
    }
    let Expr::Binary { left, op, right } = expr else {
        return None;
    };
    let (call, limit) = match op {
        BinaryOp::Lt | BinaryOp::LtEq => (left, right),
        BinaryOp::Gt | BinaryOp::GtEq => (right, left),
        _ => return None,
    };
    let Expr::Function { name, args, .. } = call.as_ref() else {
        return None;
    };
    if (!scalar(limit) && expr_column_name(limit).is_none())
        || !(name.eq_ignore_ascii_case("ST_DISTANCE")
            || name.eq_ignore_ascii_case("ST_DISTANCESPHEROID"))
        || args.len() != 2
    {
        return None;
    }
    Some(Bound {
        name: if name.eq_ignore_ascii_case("ST_DISTANCE") {
            "ST_DISTANCE"
        } else {
            "ST_DISTANCESPHEROID"
        },
        args,
        limit,
        inclusive: matches!(op, BinaryOp::LtEq | BinaryOp::GtEq),
    })
}

pub(crate) fn comparison(expr: &Expr) -> Option<(&str, &Expr, &Expr, bool)> {
    let bound = bound(expr)?;
    if bound.name.ends_with("SPHEROID") || !scalar(bound.limit) {
        return None;
    }
    let (column, center) = operands(bound.args)?;
    Some((column, center, bound.limit, bound.inclusive))
}

/// ON conjuncts that reference only the inner input may have been pushed
/// into its scan. Re-evaluating these on a subset of rows must not suppress
/// diagnostics or change the number of evaluations of a volatile expression.
pub(crate) fn safe_inner_filter(table: &TableSchema, expr: &Expr) -> bool {
    let Expr::Binary { left, op, right } = expr else {
        return false;
    };
    if *op == BinaryOp::And {
        return safe_inner_filter(table, left) && safe_inner_filter(table, right);
    }
    if !matches!(
        op,
        BinaryOp::Eq
            | BinaryOp::NotEq
            | BinaryOp::Gt
            | BinaryOp::GtEq
            | BinaryOp::Lt
            | BinaryOp::LtEq
    ) {
        return false;
    }
    let integer = |arg: &Expr| {
        if let Some(index) = expr_column_name(arg).and_then(|name| table.column_index(name).ok()) {
            let col = &table.columns[index];
            return col.data_type.is_integer() && col.generated_expr.is_none();
        }
        matches!(arg, Expr::Placeholder(i) if index_comparison_param_is_integer_domain(*i))
            || integer_literal_i128(arg).is_some()
            || matches!(arg, Expr::BoundValue(Value::Int(_) | Value::UInt(_)))
    };
    integer(left) && integer(right)
}

pub(crate) fn geographic_window(
    table: &TableSchema,
    index: &IndexSchema,
    center: &Expr,
    limit: &Expr,
) -> Option<crate::engine::geo::SearchWindow> {
    bind_geographic(table, index, center, limit).map(|(_, _, window)| window)
}

pub(crate) fn bind_geographic(
    table: &TableSchema,
    index: &IndexSchema,
    center: &Expr,
    limit: &Expr,
) -> Option<(Geom, f64, crate::engine::geo::SearchWindow)> {
    let v = crate::engine::expr::eval_expr_legacy(center, table, &[]).ok()?;
    let g = geom_value(&v, "ST_DWITHINSPHEROID").ok()?;
    if g.srid != 4326 {
        return None;
    }
    let col = &table.columns[table.column_index(index.columns.first()?).ok()?];
    let curved = !matches!(
        col.data_type,
        DataTypeKind::Geometry {
            subtype: crate::storage::schema::GeometrySubtype::Point,
            ..
        }
    );
    let r = radius(table, limit)?;
    let window = crate::engine::geo::SearchWindow::geographic(&g.geom, r, curved)?;
    Some((g.geom, r, window))
}

pub(super) fn range<'a>(
    db: &Database,
    table: &'a TableSchema,
    expr: &Expr,
    hints: &ScanHints<'_>,
) -> Option<(&'a IndexSchema, SpatialProbe, f64)> {
    let distance = bound(expr)?;
    if !scalar(distance.limit) {
        return None;
    }
    let (column, center) = operands(distance.args)?;
    let (limit, inclusive) = (distance.limit, distance.inclusive);
    let geographic = distance.name.ends_with("SPHEROID");
    if geographic {
        let meta = &table.columns[table.column_index(column).ok()?];
        if meta.nullable
            || !matches!(
                meta.data_type,
                DataTypeKind::Geometry {
                    srid: Some(4326),
                    ..
                }
            )
        {
            return None;
        }
    }
    let index = find_spatial_index_for_column(table, column, hints)?;
    if !geographic {
        planar_srid(table, column)?;
    }
    if index.predicate.is_some() {
        return None;
    }
    let fraction = if expr_has_placeholder(center) || expr_has_placeholder(limit) {
        // The execution-time key may differ from the planning-time peek.
        0.01
    } else {
        let bounds = crate::engine::expr::with_suppressed_expression_warnings(|| {
            if geographic {
                geographic_window(table, index, center, limit).map(|q| q.bounds)
            } else {
                bind_radius(table, index, center, limit).map(|v| v.2)
            }
        })?;
        // A seam-crossing query covers two intervals in stored longitude.
        // Sample a bounded number of trees and weight by partition size.
        let leaves = if table.is_partitioned() {
            table.storage_ids()
        } else {
            vec![table.id]
        };
        let count = leaves.len().min(4);
        let mut total = 0.;
        let mut weight = 0.;
        for i in 0..count {
            let id = leaves[i * leaves.len() / count];
            let rows = table
                .stats
                .partition_stats
                .get(&id)
                .map_or(1., |s| s.row_count.max(1) as f64);
            let sample = |b| {
                db.spatial_estimate_fraction(id, &index.name, b)
                    .unwrap_or(0.1)
            };
            let mut fraction = sample(bounds);
            if geographic && (bounds.miny < -180. || bounds.maxy > 180.) {
                let shift = if bounds.miny < -180. { 360. } else { -360. };
                fraction += sample(Mbr::new(
                    bounds.minx,
                    bounds.miny + shift,
                    bounds.maxx,
                    bounds.maxy + shift,
                ));
            }
            total += rows * fraction.min(1.);
            weight += rows;
        }
        if weight > 0. {
            total / weight
        } else {
            0.1
        }
    };
    Some((
        index,
        SpatialProbe::Radius {
            geographic,
            center: center.clone(),
            radius: Box::new(limit.clone()),
            inclusive,
        },
        fraction,
    ))
}

// Prefer an ordered alternative for a lone indexed range unless forced.
fn references_column(e: &Expr, column: &str) -> bool {
    if let Expr::Binary { left, right, .. } = e {
        references_column(left, column) || references_column(right, column)
    } else {
        expr_column_name(e).is_some_and(|n| n.eq_ignore_ascii_case(column))
    }
}
fn has_equality(e: &Expr) -> bool {
    match e {
        Expr::Binary {
            op: BinaryOp::Eq, ..
        } => true,
        Expr::Binary {
            op: BinaryOp::And,
            left,
            right,
        } => has_equality(left) || has_equality(right),
        _ => false,
    }
}
pub(super) fn nearest(
    db: &Database,
    table: &PlanTable,
    select: &Select,
    hints: &ScanHints<'_>,
    filter: Option<&Expr>,
) -> Option<PhysicalPlan> {
    use crate::engine::cbo::{operator_cost, CboContext};
    let k = hints.limit_with_offset?;
    let order = select.order_by.first()?;
    if !order.asc
        || k == 0
        || k > topk_max_heap_from_env()
        || select.distinct
        || select.sql_calc_found_rows
        || select.for_update
        || select.lock_clause.is_some()
        || table.sample.is_some()
        || table.system_time.is_some()
        || select.selection.is_some() != filter.is_some()
        || filter.is_some_and(|f| {
            !safe_inner_filter(&table.schema, f)
                || (!has_equality(f)
                    && !hints
                        .index_hints
                        .iter()
                        .any(|hint| matches!(hint.hint_type, IndexHintType::Force))
                    && !table.schema.is_partitioned()
                    && table.schema.indexes.iter().any(|i| {
                        i.index_type.eq_ignore_ascii_case("BTREE")
                            && i.columns.first().is_some_and(|n| references_column(f, n))
                    }))
        })
        || !select.joins.is_empty()
        || select.from.len() != 1
        || !hints.fulltext_matches.is_empty()
        || table.schema.row_security.enabled
        || select.order_by[1..].iter().any(|o| {
            expr_column_name(resolve_order_alias(&o.expr, &select.projection))
                .is_none_or(|name| table.schema.column_index(name).is_err())
        })
    {
        return None;
    }
    let (column, center, geographic) =
        arguments(resolve_order_alias(&order.expr, &select.projection))?;
    if geographic {
        let col = &table.schema.columns[table.schema.column_index(column).ok()?];
        if col.nullable
            || !matches!(
                col.data_type,
                DataTypeKind::Geometry {
                    srid: Some(4326),
                    ..
                }
            )
        {
            return None;
        }
    } else {
        planar_srid(&table.schema, column)?;
    }
    let index = find_spatial_index_for_column(&table.schema, column, hints)?;
    if index.predicate.is_some()
        || !index_allowed_by_hints(&index.name, hints.index_hints, IndexHintScope::OrderBy)
    {
        return None;
    }
    // Do not discard rows before evaluating side effects or diagnostics in
    // computed projection expressions. The distance itself may be projected.
    let key = resolve_order_alias(&order.expr, &select.projection);
    for item in &select.projection {
        let SelectItem::Expr { expr, .. } = item else {
            continue;
        };
        if expr_column_name(expr).is_some() || scalar(expr) || expr_semantically_eq(expr, key) {
            continue;
        }
        // Projection folding can replace POINT(...) by a geometry value
        // after the ORDER BY alias has already been expanded. A validated,
        // immutable probe on the same column is also safe to project.
        // Never treat a planning-time placeholder peek as a fixed point.
        let (projected, probe, metric) = arguments(expr)?;
        if metric != geographic
            || !projected.eq_ignore_ascii_case(column)
            || !matches!(probe, Expr::BoundValue(Value::Geometry(_)))
            || self::probe(&table.schema, index, probe, geographic).is_none()
        {
            return None;
        }
    }
    // A scalar integer secondary key has an exact total order. Other
    // expressions, NULL placements and collations keep all distance ties.
    let tie_key = select.order_by.get(1).and_then(|order| {
        let name = expr_column_name(resolve_order_alias(&order.expr, &select.projection))?;
        let pos = table.schema.column_index(name).ok()?;
        let col = &table.schema.columns[pos];
        (col.data_type.is_integer()
            && !col.nullable
            && !col.unsigned
            && col.generated_expr.is_none())
        .then_some((pos, order.asc))
    });
    let total = table.schema.stats.row_count as f64;
    // Account for both the discovery pass and exact reranking. Avoid
    // exchanging a short sequential scan for repeated tree descents.
    let fanout = if table.schema.is_partitioned() {
        table.schema.storage_ids().len().max(1)
    } else {
        1
    };
    let candidates = (k as f64 * 8.).max(32.) * fanout as f64;
    if candidates >= total {
        return None;
    }
    let width = operator_cost::estimated_row_width(&table.schema);
    let pages = operator_cost::estimated_heap_pages(total, width);
    let cost = operator_cost::index_lookup(&CboContext::from_db(db), 2., candidates, pages, width);
    Some(PhysicalPlan::SpatialScan {
        table: table.clone(),
        index: index.clone(),
        filter: filter.cloned(),
        query_probe: SpatialProbe::Nearest {
            tie_key,
            center: center.clone(),
            k,
            offset: limit_usize(select.offset.as_ref()).unwrap_or(0),
            binding: limit_binding_of(select),
        },
        estimated_rows: candidates,
        access_rows: candidates,
        cost,
        possible_keys: vec![index.name.clone()],
        hint_note: None,
        projected_columns: None,
    })
}
