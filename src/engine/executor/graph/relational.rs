//! Conservative optimizations shared by the row and batch graph sources.
use super::*;
use crate::parser::{BinaryOp, Literal};

pub(crate) const MAX_IN_KEYS: usize = 128;

/// Locate a candidate key for costing and execution. Execution must still
/// prove the column types in the actual read view and keep the SQL filter.
pub(crate) fn filter_key<'a, 'b>(
    p: &'a Program,
    filter: &'b Expr,
    columns: &[Column],
) -> Option<(&'a str, &'b [Expr])> {
    let [Clause::Match {
        patterns,
        optional: false,
        predicate: None,
    }] = p.clauses.as_slice()
    else {
        return None;
    };
    let [pattern] = patterns.as_slice() else {
        return None;
    };
    let result = p.result.as_ref()?;
    if result.limit.is_some()
        || !result.order.is_empty()
        || result.distinct
        || !pattern.steps.is_empty()
        || pattern.shortest
        || pattern.path.is_some()
        || !pattern.start.properties.is_empty()
        || pattern.start.predicate.is_some()
        || pattern.start.labels.is_empty()
    {
        return None;
    }
    let name = pattern.start.variable.as_deref()?;
    let field = |expr: &Expr| {
        let column = match expr {
            Expr::Identifier(n) => n,
            Expr::CompoundIdentifier(parts) if parts.len() == 2 => &parts[1],
            _ => return None,
        };
        let mut property = None;
        for ((item, _), def) in result.items.iter().zip(columns) {
            match item {
                Expression::Cast(inner, Cast::Int64) => {
                    let Expression::Property(var, key) = inner.as_ref() else {
                        return None;
                    };
                    if var != name {
                        return None;
                    }
                    if def.name.eq_ignore_ascii_case(column) {
                        property = Some(key.as_str());
                    }
                }
                Expression::Property(..) | Expression::ElementId(_) => (),
                _ => return None,
            }
        }
        property
    };
    match filter {
        Expr::Binary {
            left,
            op: BinaryOp::Eq,
            right,
        } => field(left)
            .map(|key| (key, std::slice::from_ref(right.as_ref())))
            .or_else(|| field(right).map(|key| (key, std::slice::from_ref(left.as_ref())))),
        Expr::InList {
            expr,
            list,
            negated: false,
        } if !list.is_empty() && list.len() <= MAX_IN_KEYS => Some((field(expr)?, list)),
        _ => None,
    }
}

fn int_key(value: &Expr) -> Option<i64> {
    match value {
        Expr::Literal(Literal::Int(n)) | Expr::BoundValue(Value::Int(n)) => Some(*n),
        Expr::Literal(Literal::UInt(n)) | Expr::BoundValue(Value::UInt(n)) => {
            i64::try_from(*n).ok()
        }
        Expr::Placeholder(i) => match crate::engine::params::current_param(*i) {
            Some(Value::Int(n)) => Some(n),
            Some(Value::UInt(n)) => i64::try_from(n).ok(),
            _ => None,
        },
        _ => None,
    }
}

pub(super) fn indexed_filter(
    store: &mut storage::GraphStore<'_>,
    p: &Program,
    filter: Option<&Expr>,
    columns: &[Column],
) -> Result<Option<Program>, QueryError> {
    let Some((field, values)) = filter.and_then(|f| filter_key(p, f, columns)) else {
        return Ok(None);
    };
    let Clause::Match { patterns, .. } = &p.clauses[0] else {
        unreachable!()
    };
    let start = &patterns[0].start;
    let probe = serde_json::Value::from(0);
    for (expr, _) in &p.result.as_ref().unwrap().items {
        if let Expression::Cast(inner, Cast::Int64) = expr {
            let Expression::Property(_, key) = inner.as_ref() else {
                unreachable!()
            };
            if store.seek_rank(&start.labels, key, &probe)? == 0 {
                return Ok(None);
            }
        }
    }
    if values.len() > 1
        && (start.labels.len() != 1 || store.seek_rank(&start.labels, field, &probe)? != 2)
    {
        return Ok(None);
    }
    let Some(values) = values.iter().map(int_key).collect::<Option<Vec<_>>>() else {
        return Ok(None);
    };
    let mut seek = p.clone();
    let Clause::Match { patterns, .. } = &mut seek.clauses[0] else {
        unreachable!()
    };
    let root = &mut patterns[0].start;
    let mut atom = |v: &i64| {
        let slot = seek.atoms.len();
        seek.atoms.push(Expr::Literal(Literal::Int(*v)));
        Expression::Atom(slot)
    };
    if let [one] = values.as_slice() {
        root.properties.push((field.to_owned(), atom(one)));
    } else {
        let needle = Expression::Property(root.variable.clone().unwrap(), field.to_owned());
        root.predicate = Some(Expression::In(
            Box::new(needle),
            values.iter().map(atom).collect(),
        ));
    }
    Ok(Some(seek))
}

/// A seed SELECT is independent of graph bindings and runs once per source
/// opening. The caller already owns the enclosing SQL statement's read view.
pub(super) fn seed_rows<'p>(
    store: &mut storage::GraphStore<'_>,
    name: &'p str,
    query: &crate::parser::Select,
) -> Result<Vec<values::Bindings<'p>>, QueryError> {
    let (db, _) = store.projection_source();
    let registry = super::super::select::current_session_registry()
        .unwrap_or_else(crate::engine::session_registry::SessionRegistry::new);
    let response = super::super::select::execute_select(db, store.txn, query.clone(), &registry)?;
    // Compiled point/range kernels may return shared metadata, and general
    // SELECTs may stream. Preserve exact values and all response reservations.
    let QueryResponse::ResultSet(result) = response.materialize_preserving_precision()? else {
        return Err(invalid("GRAPH_TABLE seed SELECT must return a result set"));
    };
    for column in &result.columns {
        if matches!(
            column.column_type,
            ColumnType::Geometry | ColumnType::Vector
        ) {
            return Err(invalid(format!(
                "TABLE seed column '{}' has unsupported type {:?}",
                column.name, column.column_type
            )));
        }
    }
    // The SELECT's result and converted bindings coexist during conversion.
    let mut materialized = super::super::mem_budget::ScopedCharge::new(0);
    materialized.add(
        result
            .rows
            .capacity()
            .saturating_mul(std::mem::size_of::<Vec<Value>>()),
    )?;
    for fields in &result.rows {
        materialized.add(super::super::mem_budget::estimate_row_bytes(fields))?;
    }
    let mut rows = Vec::new();
    for fields in result.rows {
        crate::engine::cancel::check_cancelled()?;
        if fields.len() != result.columns.len() {
            return Err(invalid("Unexpected GRAPH_TABLE seed column count"));
        }
        let mut object = serde_json::Map::new();
        for (column, value) in result.columns.iter().zip(fields) {
            let scalar = match value {
                Value::Json(v) => {
                    let item = crate::engine::json::to_serde(&v)?;
                    if item.is_object() || item.is_array() {
                        return Err(invalid(format!(
                            "TABLE seed column '{}' must be scalar",
                            column.name
                        )));
                    }
                    item
                }
                // Graph numbers cannot represent arbitrary exact decimals.
                // Preserve their textual scale and use canonical temporal
                // text. Internal TIMESTAMP values denote UTC instants.
                Value::Decimal(_)
                | Value::DecimalCompact(..)
                | Value::Decimal128(..)
                | Value::DecimalWide(_)
                | Value::Date(_)
                | Value::DateTime(_)
                | Value::Time(_)
                | Value::Year(_)
                | Value::Timestamp(_) => serde_json::Value::String(value.to_display_string()),
                value => values::scalar(value).map_err(|e| {
                    e.map_message(|msg| format!("TABLE seed column '{}': {msg}", column.name))
                })?,
            };
            if object.insert(column.name.clone(), scalar).is_some() {
                return Err(invalid("Duplicate TABLE seed field"));
            }
        }
        let mut row = values::Bindings::new();
        row.insert(
            name,
            values::Bound::Scalar(serde_json::Value::Object(object)),
        );
        matching::reserve_binding(store, &row)?;
        rows.push(row);
    }
    Ok(rows)
}
