//! Reuse a finer grouping to annotate its rows with a coarser MIN/MAX.
//! The original left producer still chooses the representative of each
//! group (including under permissive GROUP BY) and enforces grouping rules.
use super::*;
use crate::engine::api::{CteResult, ResultMemory};

struct Annotation {
    schema: Arc<TableSchema>,
    group: usize,
    group_slot: usize,
    value_slot: usize,
    max: bool,
}

// Only collapse identical, conversion-free restrictions. Parameter numbers
// are unrelated across blocks, so compare the values of this execution.
fn restriction(s: &Select, t: &TableSchema) -> Option<(usize, Value)> {
    let Expr::Binary {
        left,
        op: BinaryOp::Eq,
        right,
    } = s.selection.as_ref()?
    else {
        return None;
    };
    let i = t.find_column_index(name(left, &s.from[0], true)?)?;
    let value = literal(right, t, i)?;
    match &value {
        Value::Int(_) if integer(t, i) => (),
        Value::String(_) | Value::SmallString(_)
            if matches!(t.columns[i].data_type, DataTypeKind::VarChar { .. }) =>
        {
            ()
        }
        _ => return None,
    }
    Some((i, value))
}

fn bind_annotation(
    db: &Database,
    s: &Select,
    left: &Select,
    columns: &[Column],
) -> Option<Annotation> {
    let [join] = s.joins.as_slice() else {
        return None;
    };
    let right = join.derived.as_ref()?.as_select()?;
    if join.join_type != JoinType::Left
        || s.selection.is_some()
        || !s.group_by.is_empty()
        || !plain(s)
        || !plain(left)
        || !plain(right)
        || !left.joins.is_empty()
        || !right.joins.is_empty()
        || left.from[0].name != right.from[0].name
        || !matches!(left.projection.as_slice(), [SelectItem::Wildcard])
    {
        return None;
    }
    let t = base(db, &left.from[0])?;
    if t.system || restriction(left, &t)? != restriction(right, &t)? {
        return None;
    }
    let [key_expr] = right.group_by.as_slice() else {
        return None;
    };
    let [SelectItem::Expr {
        expr: key_out,
        alias: None,
    }, SelectItem::Expr {
        expr: aggregate,
        alias: Some(output),
    }] = right.projection.as_slice()
    else {
        return None;
    };
    let group = t.find_column_index(name(key_expr, &right.from[0], true)?)?;
    if !key_column(&t, group) || t.find_column_index(name(key_out, &right.from[0], true)?)? != group
    {
        return None;
    }
    let measure = rank(aggregate, &t, &right.from[0], true)?;
    // Removing duplicates preserves the extremum only if each left group
    // has a single join key AND a single aggregate argument.
    let mut keys = Vec::new();
    for e in &left.group_by {
        keys.push(t.find_column_index(name(e, &left.from[0], true)?)?);
    }
    if !keys.contains(&group) || !keys.contains(&measure.column) {
        return None;
    }
    let [SelectItem::QualifiedWildcard(owner), SelectItem::Expr { expr, .. }] =
        s.projection.as_slice()
    else {
        return None;
    };
    if !owner.eq_ignore_ascii_case(alias(&s.from[0]))
        || !name(expr, &join.table, false)?.eq_ignore_ascii_case(output)
    {
        return None;
    }
    let Expr::Binary {
        left: a,
        op: BinaryOp::Eq,
        right: b,
    } = join.condition.as_ref()?
    else {
        return None;
    };
    let group_name = &t.columns[group].name;
    let pair = |a, b| {
        name(a, &s.from[0], false).is_some_and(|n| n.eq_ignore_ascii_case(group_name))
            && name(b, &join.table, false).is_some_and(|n| n.eq_ignore_ascii_case(group_name))
    };
    if !pair(a, b) && !pair(b, a) {
        return None;
    }
    let slot = |i: usize| {
        columns
            .iter()
            .position(|c| c.name.eq_ignore_ascii_case(&t.columns[i].name))
    };
    Some(Annotation {
        group_slot: slot(group)?,
        value_slot: slot(measure.column)?,
        schema: t,
        group,
        max: measure.max,
    })
}

pub(in crate::engine::executor::select) fn try_annotate(
    db: &Arc<Database>,
    txn: TxnView,
    s: &Select,
    derived: &SubQuery,
    driver: &CteResult,
) -> Result<Option<QueryResponse>, QueryError> {
    if s.joins.len() != 1
        || driver.spill.is_some()
        || driver.store.nrows() > MAX_CANDIDATES
        || txn.dirty_read
        || txn.historical
        || !matches!(
            txn.isolation,
            crate::storage::IsolationLevel::ReadCommitted
                | crate::storage::IsolationLevel::RepeatableRead
        )
        || crate::engine::expr::session_join_size_limit().is_some()
        || !planner::decorrelate_enabled_external()
    {
        return Ok(None);
    }
    let Some(spec) = derived
        .as_select()
        .and_then(|l| bind_annotation(db, s, l, &driver.columns))
    else {
        return Ok(None);
    };
    let join = &s.joins[0];
    let rhs = join.derived.as_ref().unwrap();
    prepare_select_for_planning(db, &mut rhs.as_select().unwrap().clone())?;
    let mut right = describe_subquery_columns(db, rhs)?;
    publish_derived_columns(&join.table, rhs, &s.query_hints, &mut right)?;
    let mut fields = Vec::new();
    for (source, columns) in [(&s.from[0], &driver.columns), (&join.table, &right)] {
        fields.extend(columns.iter().map(|col| ColMeta {
            table: source.name.clone(),
            alias: source.alias.clone(),
            column: col.name.clone(),
            column_type: col.column_type,
            source: col.source.clone(),
            invisible: false,
        }));
    }
    plan::mark_outer_join_fields(&mut fields, driver.columns.len(), &join.join_type);
    let columns = plan::empty_result_columns_from_fields(s, fields)?;
    let mut charge = mem_budget::ScopedCharge::tracked();
    let mut rows = Vec::new();
    let mut extrema = BTreeMap::<KeyPart, i64>::new();
    for i in 0..driver.store.nrows() {
        crate::engine::cancel::check_cancelled()?;
        let Some(row) = driver.store.copy_row(i)? else {
            return Ok(None);
        };
        let bytes = mem_budget::estimate_row_bytes(&row);
        if !charge.add_within(bytes.saturating_mul(2).saturating_add(256), MAX_BYTES) {
            return Ok(None);
        }
        if !matches!(row[spec.group_slot], Value::Null) {
            match row[spec.value_slot] {
                Value::Int(v) => {
                    let k = key(&spec.schema, spec.group, &row[spec.group_slot]);
                    let best = extrema.entry(k).or_insert(v);
                    *best = if spec.max { v.max(*best) } else { v.min(*best) };
                }
                Value::Null => (),
                _ => return Ok(None),
            }
        }
        rows.push(row);
    }
    for row in &mut rows {
        // Ordinary '=' never matches the NULL key. Missing extrema
        // (including an all-NULL argument group) also yield SQL NULL.
        let k = key(&spec.schema, spec.group, &row[spec.group_slot]);
        row.push(extrema.get(&k).copied().map_or(Value::Null, Value::Int));
    }
    Ok(Some(QueryResponse::ResultSet(ResultSet {
        columns,
        rows,
        memory: ResultMemory::precharged(charge),
    })))
}
