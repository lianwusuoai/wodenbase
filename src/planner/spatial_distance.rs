//! Conservative R-tree windows for planar point distance. Keep the original
//! filter and TopK above the scan. A probe is never a cached parameter value.
use super::*;
use crate::engine::geo::{
    sql::geom_value,
    srs::{find, SrsKind},
    types::{Coord, Geom},
    Mbr,
};

fn scalar(expr: &Expr) -> bool {
    matches!(
        expr,
        Expr::Literal(_) | Expr::BoundValue(_) | Expr::Placeholder(_)
    )
}

pub(crate) fn arguments(expr: &Expr) -> Option<(&str, &Expr)> {
    let Expr::Function { name, args, .. } = expr else {
        return None;
    };
    if !name.eq_ignore_ascii_case("ST_DISTANCE") || args.len() != 2 {
        return None;
    }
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
            "POINT" | "ST_GEOMFROMTEXT" | "ST_POINTFROMTEXT" | "ST_GEOMFROMWKB" | "ST_POINTFROMWKB"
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

// Only a validated point in the indexed column's fixed planar SRS is a
// distance key. Invalid/NULL operands go back to the original expression,
// which also preserves deferred errors for empty inputs.
pub(crate) fn point(table: &TableSchema, index: &IndexSchema, expr: &Expr) -> Option<Coord> {
    let srid = planar_srid(table, index.columns.first()?)?;
    let value = crate::engine::expr::eval_expr_legacy(expr, table, &[]).ok()?;
    let geometry = geom_value(&value, "ST_DISTANCE").ok()?;
    let Geom::Point(p) = geometry.geom else {
        return None;
    };
    (srid == geometry.srid && p.x.is_finite() && p.y.is_finite()).then_some(p)
}

fn radius(table: &TableSchema, expr: &Expr) -> Option<f64> {
    let value = crate::engine::expr::eval_expr_legacy(expr, table, &[]).ok()?;
    if !matches!(
        value,
        Value::Int(_)
            | Value::UInt(_)
            | Value::Float(_)
            | Value::Double(_)
            | Value::Decimal(_)
            | Value::DecimalCompact(..)
    ) {
        return None;
    }
    let r = crate::engine::expr::numeric(&value).ok()?;
    (r.is_finite() && r >= 0.).then_some(r)
}

pub(crate) fn window(p: Coord, r: f64) -> Option<Mbr> {
    // Enclose the circle, with slack for rounded differences, segment
    // projection and cancellation in center +/- radius. Never round inward.
    let scale = p.x.abs().max(p.y.abs()).max(r).max(f64::MIN_POSITIVE);
    let pad = scale * (32. * f64::EPSILON);
    let lo = |x: f64| (x - r - pad).next_down();
    let hi = |x: f64| (x + r + pad).next_up();
    let bounds = [lo(p.x), lo(p.y), hi(p.x), hi(p.y)];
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
) -> Option<(Coord, f64, Mbr)> {
    let p = point(table, index, center)?;
    let r = radius(table, limit)?;
    Some((p, r, window(p, r)?))
}

pub(crate) fn comparison(expr: &Expr) -> Option<(&str, &Expr, &Expr, bool)> {
    let Expr::Binary { left, op, right } = expr else {
        return None;
    };
    let (call, limit) = match op {
        BinaryOp::Lt | BinaryOp::LtEq => (left, right),
        BinaryOp::Gt | BinaryOp::GtEq => (right, left),
        _ => return None,
    };
    if !scalar(limit) {
        return None;
    }
    let (column, center) = arguments(call)?;
    Some((
        column,
        center,
        limit,
        matches!(op, BinaryOp::LtEq | BinaryOp::GtEq),
    ))
}

pub(super) fn range<'a>(
    db: &Database,
    table: &'a TableSchema,
    expr: &Expr,
    hints: &ScanHints<'_>,
) -> Option<(&'a IndexSchema, SpatialProbe, f64)> {
    let (column, center, limit, inclusive) = comparison(expr)?;
    let index = find_spatial_index_for_column(table, column, hints)?;
    planar_srid(table, column)?;
    if index.predicate.is_some() {
        return None;
    }
    let fraction =
        if expr_has_placeholder(center) || expr_has_placeholder(limit) || table.is_partitioned() {
            // The execution-time key may differ from the planning-time peek.
            0.01
        } else {
            let (_, _, bounds) = crate::engine::expr::with_suppressed_expression_warnings(|| {
                bind_radius(table, index, center, limit)
            })?;
            db.spatial_estimate_fraction(table.id, &index.name, bounds)
                .unwrap_or(0.1)
        };
    Some((
        index,
        SpatialProbe::Radius {
            center: center.clone(),
            radius: Box::new(limit.clone()),
            inclusive,
        },
        fraction,
    ))
}

pub(super) fn nearest(
    db: &Database,
    table: &PlanTable,
    select: &Select,
    hints: &ScanHints<'_>,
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
        || table.schema.is_partitioned()
        || select.selection.is_some()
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
    let (column, center) = arguments(resolve_order_alias(&order.expr, &select.projection))?;
    planar_srid(&table.schema, column)?;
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
        // immutable point on the same column is also safe to project.
        // Never treat a planning-time placeholder peek as a fixed point.
        let (projected, probe) = arguments(expr)?;
        if !projected.eq_ignore_ascii_case(column)
            || !matches!(probe, Expr::BoundValue(Value::Geometry(_)))
            || point(&table.schema, index, probe).is_none()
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
    let candidates = (k as f64 * 8.).max(32.);
    if candidates >= total {
        return None;
    }
    let width = operator_cost::estimated_row_width(&table.schema);
    let pages = operator_cost::estimated_heap_pages(total, width);
    let cost = operator_cost::index_lookup(&CboContext::from_db(db), 2., candidates, pages, width);
    Some(PhysicalPlan::SpatialScan {
        table: table.clone(),
        index: index.clone(),
        filter: None,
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
