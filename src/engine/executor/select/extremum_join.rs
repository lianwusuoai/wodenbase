//! Fuse an equality join to a grouped MIN/MAX of the same relation.
//!
//! If the join supplies every group key and the same constant prefix, the
//! matching rows are exactly the tied winners of one bounded index scan.
//! A restriction on the extremum column itself also holds for every winner.
//! No assumption of uniqueness is made about the winning rows.
pub(super) mod grouped;

use super::*;
use crate::parser::{BinaryOp, GroupByModifier, Join, JoinType, TableRef};
use crate::storage::schema::{
    DataTypeKind, IndexBound, IndexKey, IndexSchema, KeyPart, TableSchema,
};
use std::collections::{BTreeMap, HashSet};

const MAX_CANDIDATES: usize = 256;
const MAX_BYTES: usize = 2 << 20;
// Bound speculative copies while comparing repeated prefix parameters.
const MAX_PREFIX_BYTES: usize = 64 * 1024;

fn plain(s: &Select) -> bool {
    s.from.len() == 1
        && s.derived.is_none()
        && s.limit.is_none()
        && s.offset.is_none()
        && !s.distinct
        && !s.for_update
        && s.lock_clause.is_none()
        && !s.sql_calc_found_rows
        && !s.no_merge
        && !s.straight_join
        && !s.inlined_cte
        && s.merged_output.is_none()
        && s.rls_security_context.is_none()
        && s.rls_expression_settings.is_none()
        && s.values.is_none()
        && s.json_table.is_none()
        && s.having.is_none()
        && s.grouping_sets.is_empty()
        && s.group_by_modifier == GroupByModifier::None
        && s.named_windows.is_empty()
        && s.order_by.is_empty()
        && s.query_hints.is_empty()
        && s.hint_warnings.is_empty()
        && s.joins
            .iter()
            .all(|j| !j.lateral && !j.natural && !j.straight && j.using_columns.is_empty())
        && s.from
            .iter()
            .chain(s.joins.iter().map(|j| &j.table))
            .all(|t| {
                t.system_time.is_none()
                    && t.sample.is_none()
                    && t.generate_series.is_none()
                    && t.graph_table.is_none()
                    && t.partitions.is_empty()
                    && t.index_hints.is_empty()
                    && t.column_aliases.is_empty()
                    && !super::super::cte::has_cte(&t.name)
            })
}

fn alias(t: &TableRef) -> &str {
    t.alias
        .as_deref()
        .unwrap_or_else(|| t.name.rsplit('.').next().unwrap())
}

fn name<'a>(expr: &'a Expr, table: &TableRef, bare: bool) -> Option<&'a str> {
    match expr {
        Expr::Identifier(n) if bare => Some(n),
        Expr::CompoundIdentifier(parts)
            if parts.len() == 2 && parts[0].eq_ignore_ascii_case(alias(table)) =>
        {
            Some(&parts[1])
        }
        _ => None,
    }
}

fn terms<'a>(e: &'a Expr, out: &mut Vec<(&'a Expr, BinaryOp, &'a Expr)>) -> Option<()> {
    let Expr::Binary { left, op, right } = e else {
        return None;
    };
    if *op == BinaryOp::And {
        terms(left, out)?;
        terms(right, out)?;
    } else {
        out.push((left, *op, right));
    }
    Some(())
}

// Client bindings have connection character-set provenance. Only accept
// values that can be compared in the indexed column's domain without
// implicit conversions. Leave conversion errors and warnings to dispatch.
// Never treat a correlated column appended to a binding as a constant.
fn literal(e: &Expr, table: &TableSchema, column: usize) -> Option<Value> {
    match e {
        Expr::Literal(_) => planner::expr_literal_value(e),
        Expr::Placeholder(i) if crate::engine::params::auto_parameterized_active() => {
            crate::engine::params::current_param(*i)
        }
        Expr::Placeholder(i) if crate::engine::params::user_parameter_active(*i) => {
            crate::engine::params::with_current_param(*i, |param| {
                let value = param?;
                let col = &table.columns[column];
                match value {
                    Value::Int(_) if integer(table, column) => Some(value.clone()),
                    Value::UInt(v) if integer(table, column) => {
                        i64::try_from(*v).ok().map(Value::Int)
                    }
                    Value::String(_) | Value::SmallString(_)
                        if matches!(col.data_type, DataTypeKind::VarChar { .. }) =>
                    {
                        let text = crate::types::value_str(value)?;
                        let id =
                            crate::engine::expr_program::resolve_column_collation_id(table, col)?;
                        let collation = crate::charset::resolve_collation_id_checked(id).ok()?;
                        if text.len() > MAX_PREFIX_BYTES || collation.charset == "binary" {
                            return None;
                        }
                        if !text.is_ascii() {
                            crate::charset::validate_text_for_charset(collation.charset, text)
                                .ok()?;
                        }
                        Some(Value::String(text.to_owned()))
                    }
                    _ => None,
                }
            })
        }
        _ => None,
    }
}

fn integer(t: &TableSchema, i: usize) -> bool {
    !t.columns[i].unsigned
        && matches!(
            t.columns[i].data_type,
            DataTypeKind::TinyInt
                | DataTypeKind::SmallInt
                | DataTypeKind::MediumInt
                | DataTypeKind::Int
                | DataTypeKind::BigInt
        )
}

fn key_column(t: &TableSchema, i: usize) -> bool {
    integer(t, i) || matches!(t.columns[i].data_type, DataTypeKind::VarChar { .. })
}

fn key(t: &TableSchema, i: usize, v: &Value) -> KeyPart {
    let c = &t.columns[i];
    KeyPart::from_column_value_with_collation(v, &c.data_type, c.collation.as_deref())
}

fn ordered_by_rank(t: &TableSchema, ix: &IndexSchema, spec: &Winners) -> bool {
    ix.columns
        .get(1)
        .is_some_and(|n| n.eq_ignore_ascii_case(&t.columns[spec.first.column].name))
        && ix.column_direction(1) == crate::storage::schema::IndexColumnDirection::Asc
}

fn index<'a>(t: &'a TableSchema, spec: &Winners) -> Option<&'a IndexSchema> {
    let prefix = spec.prefix;
    t.iter_queryable_indexes()
        .filter(|ix| {
            ix.visible
                && ix.predicate.is_none()
                && ix.index_type.eq_ignore_ascii_case("BTREE")
                && ix.key_parts_are_exact(ix.columns.len())
                && ix.key_expressions.iter().all(Option::is_none)
                && ix
                    .columns
                    .first()
                    .is_some_and(|c| c.eq_ignore_ascii_case(&t.columns[prefix].name))
        })
        .min_by_key(|ix| (!ordered_by_rank(t, ix, spec), ix.columns.len()))
}

fn base(db: &Database, t: &TableRef) -> Option<Arc<TableSchema>> {
    let schema = db.table(&t.name).ok()?;
    (!schema.is_partitioned()
        && !schema.row_security.enabled
        && schema.columns.iter().all(|c| c.generated_expr.is_none()))
    .then_some(schema)
}

#[derive(PartialEq, Debug)]
struct Rank {
    column: usize,
    max: bool,
}

fn rank(e: &Expr, t: &TableSchema, source: &TableRef, bare: bool) -> Option<Rank> {
    let Expr::Function {
        name: fun,
        args,
        distinct: false,
    } = e
    else {
        return None;
    };
    let [arg] = args.as_slice() else { return None };
    let column = t.find_column_index(name(arg, source, bare)?)?;
    let max = fun.eq_ignore_ascii_case("max");
    (integer(t, column) && (max || fun.eq_ignore_ascii_case("min"))).then_some(Rank { column, max })
}

#[derive(PartialEq, Debug)]
struct Winners {
    prefix: usize,
    value: Value,
    group: Vec<usize>,
    first: Rank,
    bound: Option<(BinaryOp, i64)>,
}

// Prove that both sides have the same domain. In particular, never infer
// equality from two parameter positions without comparing their live values.
fn winners<'a>(
    s: &'a Select,
    t: &TableSchema,
    j: &'a Join,
) -> Option<(Winners, Option<(usize, &'a Select)>)> {
    let child = j.derived.as_ref()?.as_select()?;
    if !plain(child)
        || !child.joins.is_empty()
        || child.from[0].name != s.from[0].name
        || !matches!(j.join_type, JoinType::Inner | JoinType::Cross)
    {
        return None;
    }
    let src = &child.from[0];
    let col = |e: &Expr| t.find_column_index(name(e, src, true)?);
    let mut group = Vec::new();
    for e in &child.group_by {
        let i = col(e)?;
        if !key_column(t, i) || group.contains(&i) {
            return None;
        }
        group.push(i);
    }
    let mut predicates = Vec::new();
    terms(child.selection.as_ref()?, &mut predicates)?;
    let (mut prefix, mut bound) = (None, None);
    for (lhs, op, rhs) in predicates {
        let i = col(lhs)?;
        match (op, literal(rhs, t, i)?) {
            (BinaryOp::Eq, v @ Value::String(_))
                if prefix.is_none()
                    && matches!(t.columns[i].data_type, DataTypeKind::VarChar { .. }) =>
            {
                prefix = Some((i, v))
            }
            (BinaryOp::Eq, v @ Value::Int(_)) if prefix.is_none() && integer(t, i) => {
                prefix = Some((i, v))
            }
            (BinaryOp::LtEq | BinaryOp::Lt | BinaryOp::GtEq | BinaryOp::Gt, Value::Int(v))
                if bound.is_none() =>
            {
                bound = Some((i, op, v))
            }
            _ => return None,
        }
    }
    let (prefix, value) = prefix?;
    let mut agg = None;
    let mut outputs = Vec::new();
    for item in &child.projection {
        let SelectItem::Expr { expr, alias } = item else {
            return None;
        };
        let (label, i) = if let Some(r) = rank(expr, t, src, true) {
            let i = r.column;
            if agg.replace(r).is_some() {
                return None;
            }
            let label = alias.as_deref()?;
            if group
                .iter()
                .any(|&g| t.columns[g].name.eq_ignore_ascii_case(label))
            {
                return None;
            }
            (label, i)
        } else {
            let i = col(expr)?;
            if !group.contains(&i) && i != prefix {
                return None;
            }
            (name(expr, src, true)?, i)
        };
        // Exclude GROUP BY alias resolution and ambiguous output names.
        if alias
            .as_ref()
            .is_some_and(|a| !a.eq_ignore_ascii_case(label))
            || outputs
                .iter()
                .any(|(n, _): &(&str, usize)| n.eq_ignore_ascii_case(label))
        {
            return None;
        }
        outputs.push((label, i));
    }
    let first = agg?;
    if first.column == prefix
        || group.contains(&first.column)
        || bound.is_some_and(|(i, _, _)| i != first.column)
    {
        return None;
    }
    let mut conditions = Vec::new();
    for e in j.condition.iter().chain(s.selection.iter()) {
        terms(e, &mut conditions)?;
    }
    let mut matched = Vec::new();
    let mut second = None;
    for (l, op, r) in conditions {
        if op != BinaryOp::Eq {
            return None;
        }
        let (n, rhs) = if let Some(n) = name(l, &s.from[0], false) {
            (n, r)
        } else {
            (name(r, &s.from[0], false)?, l)
        };
        let i = t.find_column_index(n)?;
        if let Some(out) = name(rhs, &j.table, false) {
            if !outputs
                .iter()
                .any(|(label, k)| *k == i && label.eq_ignore_ascii_case(out))
            {
                return None;
            }
        } else if let Expr::Subquery(sub) = rhs {
            if second.replace((i, sub.as_ref())).is_some() {
                return None;
            }
            continue;
        } else if i != prefix || literal(rhs, t, i)? != value {
            return None;
        }
        matched.push(i);
    }
    if !matched.contains(&prefix)
        || !matched.contains(&first.column)
        || group.iter().any(|i| !matched.contains(i))
    {
        return None;
    }
    Some((
        Winners {
            prefix,
            value,
            group,
            first,
            bound: bound.map(|(_, op, v)| (op, v)),
        },
        second,
    ))
}

// A unique LEFT probe neither filters nor multiplies winners. Resolve all
// key positions in index order and memoize only within this read view.
struct Lookup {
    table: Arc<TableSchema>,
    index: usize,
    columns: Vec<(usize, usize)>,
}

fn lookup(db: &Database, s: &Select, t: &TableSchema, j: &Join) -> Option<Lookup> {
    if j.derived.is_some() || j.join_type != JoinType::Left {
        return None;
    }
    let table = base(db, &j.table)?;
    let mut predicates = Vec::new();
    terms(j.condition.as_ref()?, &mut predicates)?;
    let mut pairs = Vec::new();
    for (l, op, r) in predicates {
        if op != BinaryOp::Eq {
            return None;
        }
        let a = t.find_column_index(name(l, &s.from[0], false)?)?;
        let b = table.find_column_index(name(r, &j.table, false)?)?;
        let (x, y) = (&t.columns[a], &table.columns[b]);
        if !key_column(t, a)
            || x.data_type != y.data_type
            || x.unsigned != y.unsigned
            || x.collation != y.collation
        {
            return None;
        }
        pairs.push((a, b));
    }
    let ix = table.iter_queryable_indexes().find(|ix| {
        ix.unique
            && ix.visible
            && ix.predicate.is_none()
            && ix.index_type.eq_ignore_ascii_case("BTREE")
            && ix.key_parts_are_exact(ix.columns.len())
            && ix.key_expressions.iter().all(Option::is_none)
            && ix.columns.len() == pairs.len()
            && ix.columns.iter().all(|n| {
                pairs
                    .iter()
                    .any(|(_, b)| table.columns[*b].name.eq_ignore_ascii_case(n))
            })
    })?;
    let columns = ix
        .columns
        .iter()
        .map(|n| {
            pairs
                .iter()
                .copied()
                .find(|(_, b)| table.columns[*b].name.eq_ignore_ascii_case(n))
        })
        .collect::<Option<Vec<_>>>()?;
    let index = table.indexes.iter().position(|i| std::ptr::eq(i, ix))?;
    Some(Lookup {
        table,
        index,
        columns,
    })
}

// The descriptor carries no keys, data or privilege decisions. Rebind every
// column and check its label even on hits. Weak identity guards instant DDL
// and does not pin the old schema across connections or table replacement.
#[derive(Debug)]
pub(crate) struct Projection {
    source: std::sync::Weak<TableSchema>,
    alias: Option<String>,
    indices: Vec<(bool, usize)>,
    columns: Arc<[Column]>,
    endpoint: Option<Endpoint>,
    _memory: mem_budget::ControlledMemoryCharge,
}

// A single physical location for a unique, unbounded endpoint. Never
// share it across snapshots or table incarnations. No heap values survive
// execution. A failed MVCC/key recheck simply repeats the index descent.
#[derive(Debug)]
struct Endpoint {
    scn: u64,
    prefix: usize,
    value: Value,
    rank: usize,
    max: bool,
    id: crate::storage::RowId,
}

struct Plan {
    source: Arc<TableSchema>,
    winners: Winners,
    second: Option<Rank>,
    lookup: Option<Lookup>,
    projection: Vec<(bool, usize)>,
    columns: Arc<[Column]>,
}

fn bind(db: &Database, s: &Select, cache: &mut Option<Arc<Projection>>) -> Option<Plan> {
    if !plain(s) || !s.group_by.is_empty() {
        return None;
    }
    let (left, j) = match s.joins.as_slice() {
        [j] => (None, j),
        [l, j] if l.join_type == JoinType::Left => (Some(l), j),
        [j, l] if l.join_type == JoinType::Left => (Some(l), j),
        _ => return None,
    };
    let source = base(db, &s.from[0])?;
    let (spec, sub) = winners(s, &source, j)?;

    let second = if let Some((i, inner)) = sub {
        // MAX(b) over the same set of rows attaining MAX(a). A NULL b
        // must not cause us to select a row from a lower a instead.
        if !spec.group.is_empty()
            || !plain(inner)
            || !inner.group_by.is_empty()
            || inner.from[0].name != s.from[0].name
        {
            return None;
        }
        let [join] = inner.joins.as_slice() else {
            return None;
        };
        let [SelectItem::Expr { expr, .. }] = inner.projection.as_slice() else {
            return None;
        };
        let rank = rank(expr, &source, &inner.from[0], false)?;
        let (other, nested) = winners(inner, &source, join)?;
        if i != rank.column || other != spec || nested.is_some() {
            return None;
        }
        Some(rank)
    } else {
        None
    };
    let lookup = match left {
        Some(l) => Some(lookup(db, s, &source, l)?),
        None => None,
    };
    let mut projection = Vec::new();
    let mut labels = Vec::new();
    for item in &s.projection {
        let (rhs, field) =
            match item {
                SelectItem::QualifiedWildcard(a) if a.eq_ignore_ascii_case(alias(&s.from[0])) => {
                    (false, None)
                }
                SelectItem::Expr { expr, alias: label } => {
                    let (rhs, n) =
                        if let Some(n) = name(expr, &s.from[0], false) {
                            (false, n)
                        } else if let Expr::Identifier(n) = expr {
                            // Never bind a bare reference that the derived relation
                            // or the nullable side could also supply.
                            if left.is_some()
                                || j.derived.as_ref()?.as_select()?.projection.iter().any(|p| {
                                    match p {
                                        SelectItem::Expr { alias: Some(a), .. } => {
                                            n.eq_ignore_ascii_case(a)
                                        }
                                        _ => true,
                                    }
                                })
                            {
                                return None;
                            }
                            (false, n.as_str())
                        } else {
                            (true, name(expr, &left?.table, false)?)
                        };
                    (rhs, Some((n, label.as_deref().unwrap_or(n))))
                }
                _ => return None,
            };
        let table = if rhs {
            &*lookup.as_ref()?.table
        } else {
            &*source
        };
        if let Some((n, label)) = field {
            projection.push((rhs, table.find_column_index(n)?));
            labels.push(label);
        } else {
            for (i, c) in source.iter_select_columns() {
                projection.push((false, i));
                labels.push(c.name.as_str());
            }
        }
    }
    let alias = &s.from[0].alias;
    let cached = cache.as_ref().filter(|p| {
        left.is_none()
            && std::ptr::eq(p.source.as_ptr(), Arc::as_ptr(&source))
            && p.alias == *alias
            && projection == p.indices
            && p.columns
                .iter()
                .map(|c| c.name.as_str())
                .eq(labels.iter().copied())
    });
    let columns = if let Some(cached) = cached {
        Arc::clone(&cached.columns)
    } else {
        let mut columns = Vec::with_capacity(projection.len());
        for (&(rhs, i), label) in projection.iter().zip(labels) {
            let (table, reference) = if rhs {
                (&*lookup.as_ref()?.table, &left?.table)
            } else {
                (&*source, &s.from[0])
            };
            let mut meta = table.wire_column_source_with_alias(i, reference.alias.as_deref());
            if rhs {
                meta.flags &= !crate::mysql::protocol::NOT_NULL_FLAG;
            }
            columns.push(Column {
                name: label.into(),
                source: meta,
                column_type: table.result_type(i),
            });
        }
        let columns: Arc<[Column]> = columns.into();
        if left.is_none() {
            let bytes = columns
                .iter()
                .map(|c| {
                    std::mem::size_of::<Column>()
                        + 64
                        + c.name.len()
                        + c.source.schema.len()
                        + c.source.table.len()
                        + c.source.org_table.len()
                        + c.source.org_name.len()
                })
                .sum::<usize>()
                + std::mem::size_of::<Projection>()
                + 128
                + alias.as_ref().map_or(0, String::len);
            if let Some(_memory) = mem_budget::ControlledMemoryCharge::try_new_optional(
                mem_budget::ControlledMemoryCategory::DerivedCache,
                bytes,
            ) {
                *cache = Some(Arc::new(Projection {
                    source: Arc::downgrade(&source),
                    alias: alias.clone(),
                    indices: projection.clone(),
                    endpoint: None,
                    columns: Arc::clone(&columns),
                    _memory,
                }));
            }
        }
        columns
    };
    Some(Plan {
        source,
        winners: spec,
        second,
        lookup,
        projection,
        columns,
    })
}

type Row = Vec<Value>;

// Bound the speculation even for a very skewed prefix. Recheck the key on
// each visible heap version, including candidates supplied by undo repair.
fn probe(
    db: &Arc<Database>,
    txn: TxnView,
    t: &TableSchema,
    ix: &IndexSchema,
    cols: &[usize],
    search: IndexKey,
    spec: Option<&Winners>,
    mut cache: Option<&mut Projection>,
    charge: &mut mem_budget::ScopedCharge,
) -> Result<Option<Vec<Row>>, QueryError> {
    db.check_index_read_view(t, ix, txn)?;
    let b = IndexBound {
        key: search.clone(),
        inclusive: true,
    };
    let mut low = b.clone();
    let mut high = b;
    if let Some(w) = spec.filter(|w| ordered_by_rank(t, ix, w)) {
        if let Some((op, v)) = w.bound {
            let endpoint = if matches!(op, BinaryOp::Lt | BinaryOp::LtEq) {
                &mut high
            } else {
                &mut low
            };
            endpoint.key.0.push(KeyPart::Int(v));
            endpoint.inclusive = matches!(op, BinaryOp::LtEq | BinaryOp::GtEq);
        }
        // A non-NULL endpoint of a unique (prefix, rank) key cannot tie.
        // The first physical entry might be NULL or retired. Unless its
        // visible version proves the same key, retry the ordinary scan.
        if ix.unique && ix.columns.len() == 2 && w.group.is_empty() {
            let reusable = txn.txn_id == 0
                && w.bound.is_none()
                && crate::types::value_str(&w.value).is_none_or(|v| v.len() <= 128);
            if reusable {
                if let Some(hint) = cache
                    .as_deref()
                    .and_then(|p| p.endpoint.as_ref())
                    .filter(|h| {
                        h.scn == txn.snapshot_scn
                            && h.prefix == w.prefix
                            && h.value == w.value
                            && h.rank == w.first.column
                            && h.max == w.first.max
                    })
                {
                    if let Some(row) = db.read_row(t, hint.id, txn)? {
                        if key(t, w.prefix, &row.values[w.prefix]) == search.0[0]
                            && w.first.score(&row.values).is_some()
                            && charge
                                .add_within(mem_budget::estimate_row_bytes(&row.values), MAX_BYTES)
                        {
                            return Ok(Some(vec![row.values]));
                        }
                    }
                }
            }
            let bounds = (Some(low.clone()), Some(high.clone()));
            let entry = if w.first.max {
                db.range_index_snapshot_reverse_cursor(t, ix, bounds.0, bounds.1, txn)?
                    .next_chunk(1)?
            } else {
                db.range_index_snapshot_cursor(t, ix, bounds.0, bounds.1, txn)?
                    .next_chunk(1)?
            };
            let Some((candidate, id)) = entry.first() else {
                return Ok(Some(Vec::new()));
            };
            if !candidate.0.contains(&KeyPart::Null) {
                if let Some(row) = db.read_row(t, *id, txn)? {
                    if t.index_key(ix, &row.values)? == *candidate
                        && candidate.0.starts_with(&search.0)
                        && charge.add_within(mem_budget::estimate_row_bytes(&row.values), MAX_BYTES)
                    {
                        if let Some(cache) = cache.take().filter(|_| reusable) {
                            cache.endpoint = Some(Endpoint {
                                scn: txn.snapshot_scn,
                                prefix: w.prefix,
                                value: w.value.clone(),
                                rank: w.first.column,
                                max: w.first.max,
                                id: *id,
                            });
                        }
                        return Ok(Some(vec![row.values]));
                    }
                }
            }
        }
    }
    // The connection task may only attempt one unique endpoint. A NULL
    // or retired entry must never turn into a range scan on that task.
    if crate::storage::lock_waits_nonblocking() {
        return Err(crate::storage::lock_would_block_error());
    }
    let mut cursor = db.range_index_snapshot_cursor(t, ix, Some(low), Some(high), txn)?;
    let mut rows = Vec::new();
    let mut seen = HashSet::new();
    loop {
        crate::engine::cancel::check_cancelled()?;
        let ids = cursor.next_chunk_row_ids(MAX_CANDIDATES + 1)?;
        if ids.is_empty() {
            break;
        }
        if seen.len() + ids.len() > MAX_CANDIDATES {
            return Ok(None);
        }
        let heap = db.cached_heap_handle(t.id)?;
        for batch in ids.chunks(16) {
            for row in db.read_rows_many_with_handle(&heap, t, batch, txn)? {
                if !seen.insert(row.row_id) {
                    continue;
                }
                if cols
                    .iter()
                    .zip(&search.0)
                    .all(|(&i, v)| key(t, i, &row.values[i]) == *v)
                {
                    if !charge
                        .add_within(mem_budget::estimate_row_bytes(&row.values) + 128, MAX_BYTES)
                    {
                        return Ok(None);
                    }
                    rows.push(row.values);
                }
            }
        }
    }
    Ok(Some(rows))
}

impl Rank {
    fn score(&self, row: &Row) -> Option<i128> {
        let Value::Int(n) = row[self.column] else {
            return None;
        };
        Some(if self.max { n as i128 } else { -(n as i128) })
    }
}

impl Winners {
    fn select(&self, t: &TableSchema, rows: Vec<Row>, second: Option<&Rank>) -> Vec<Row> {
        let mut groups = BTreeMap::new();
        for row in rows {
            let Some(score) = self.first.score(&row) else {
                continue;
            };
            if let Some((op, v)) = self.bound {
                let n = if self.first.max { score } else { -score };
                let v = v as i128;
                if !match op {
                    BinaryOp::Gt => n > v,
                    BinaryOp::GtEq => n >= v,
                    BinaryOp::Lt => n < v,
                    BinaryOp::LtEq => n <= v,
                    _ => unreachable!(),
                } {
                    continue;
                }
            }
            if self.group.iter().any(|&i| row[i] == Value::Null) {
                continue;
            }
            let group: Vec<_> = self.group.iter().map(|&i| key(t, i, &row[i])).collect();
            let rank = (score, second.and_then(|r| r.score(&row)));
            let (best, ties) = groups.entry(group).or_insert_with(|| (rank, Vec::new()));
            if rank > *best {
                *best = rank;
                ties.clear()
            }
            if rank == *best && (second.is_none() || rank.1.is_some()) {
                ties.push(row)
            }
        }
        groups.into_values().flat_map(|(_, v)| v).collect()
    }
}

pub(in crate::engine::executor) fn execute(
    db: &Arc<Database>,
    txn: TxnView,
    s: &Select,
    cache: &mut Option<Arc<Projection>>,
) -> Result<Option<QueryResponse>, QueryError> {
    if !s.joins.iter().any(|j| j.derived.is_some())
        || !matches!(
            txn.isolation,
            crate::storage::IsolationLevel::ReadCommitted
                | crate::storage::IsolationLevel::RepeatableRead
        )
        || txn.dirty_read
        || txn.historical
        || force_streaming_response_active()
        || crate::engine::expr::session_join_size_limit().is_some()
    {
        return Ok(None);
    }
    let _scope = crate::storage::read_schema::ReadSchemaScope::enter(Some(txn.snapshot_scn));
    let Some(plan) = bind(db, s, cache) else {
        return Ok(None);
    };
    let mut charge = mem_budget::ScopedCharge::tracked();
    crate::engine::cancel::check_cancelled()?;
    let t = &plan.source;
    let i = plan.winners.prefix;
    let Some(ix) = index(t, &plan.winners) else {
        return Ok(None);
    };
    let bound = IndexKey::from(vec![key(t, i, &plan.winners.value)]);
    let Some(rows) = probe(
        db,
        txn,
        t,
        ix,
        &[i],
        bound,
        Some(&plan.winners),
        cache
            .as_mut()
            .and_then(Arc::get_mut)
            .filter(|p| std::ptr::eq(p.source.as_ptr(), Arc::as_ptr(t))),
        &mut charge,
    )?
    else {
        return Ok(None);
    };
    let mut result = crate::engine::api::SharedResultSet {
        columns: plan.columns,
        rows: Vec::new(),
        memory: Default::default(),
    };
    let mut memo = BTreeMap::new();
    for row in plan.winners.select(t, rows, plan.second.as_ref()) {
        let right = if let Some(l) = &plan.lookup {
            let k = IndexKey::from(
                l.columns
                    .iter()
                    .map(|&(a, _)| key(t, a, &row[a]))
                    .collect::<Vec<_>>(),
            );
            if k.0.contains(&KeyPart::Null) {
                None
            } else {
                let entry = match memo.entry(k) {
                    std::collections::btree_map::Entry::Occupied(e) => e.into_mut(),
                    std::collections::btree_map::Entry::Vacant(e) => {
                        let cols = l.columns.iter().map(|&(_, b)| b).collect::<Vec<_>>();
                        let Some(mut found) = probe(
                            db,
                            txn,
                            &l.table,
                            &l.table.indexes[l.index],
                            &cols,
                            e.key().clone(),
                            None,
                            None,
                            &mut charge,
                        )?
                        else {
                            return Ok(None);
                        };
                        if found.len() > 1 {
                            return Ok(None);
                        }
                        e.insert(found.pop())
                    }
                };
                entry.as_ref()
            }
        } else {
            None
        };
        let values = plan
            .projection
            .iter()
            .map(|&(rhs, i)| {
                if rhs {
                    right.map_or(Value::Null, |r| r[i].clone())
                } else {
                    row[i].clone()
                }
            })
            .collect::<Row>();
        if !charge.add_within(mem_budget::estimate_row_bytes(&values), MAX_BYTES) {
            return Ok(None);
        }
        result.rows.push(values);
    }
    Ok(Some(QueryResponse::SharedResultSet(result)))
}

// This is only a dispatch hint. Qualification, authorization, MDL and the
// complete eligibility proof still run for every text execution. No literal
// extraction or plan-cache fingerprint is needed for the bounded operator.
pub(in crate::engine::executor) fn candidate(s: &Select) -> bool {
    (1..=2).contains(&s.joins.len())
        && plain(s)
        && s.group_by.is_empty()
        && s.projection.iter().all(|p| {
            matches!(
                p,
                SelectItem::Expr {
                    expr: Expr::Identifier(_) | Expr::CompoundIdentifier(_),
                    ..
                } | SelectItem::QualifiedWildcard(_)
            )
        })
        && s.joins.iter().any(|j| {
            j.derived
                .as_ref()
                .and_then(|d| d.as_select())
                .is_some_and(|a| {
                    plain(a)
                        && a.joins.is_empty()
                        && a.from[0].name == s.from[0].name
                        && a.selection.is_some()
                        && a.projection.iter().any(|p| {
                            matches!(p,SelectItem::Expr{expr:Expr::Function{name,..},..}
            if name.eq_ignore_ascii_case("max") || name.eq_ignore_ascii_case("min"))
                        })
                })
        })
}

/// Proof for scheduling, independent of the data. Only one ordinary table,
/// one unique endpoint and direct column projection can qualify. The
/// dispatcher repeats binding under MDL and defers any fallback to a worker.
pub(in crate::engine::executor) fn endpoint_table(
    db: &Database,
    session: &SessionContext,
    s: &Select,
) -> Option<Arc<TableSchema>> {
    let [join] = s.joins.as_slice() else {
        return None;
    };
    if join.derived.is_none()
        || !candidate(s)
        || !session.temp_tables.is_empty()
        || !session.sysvars.sql_big_selects
        || session.sysvars.sql_select_limit != u64::MAX
        || session.sysvars.wb_skip_corrupt_pages
        || session.has_explicit_table_locks()
        || session.account_limits.max_questions != 0
        || session.current_database.is_empty()
        || !super::super::tx::can_use_read_only_select(session, s)
        || session.effective_isolation() == crate::storage::IsolationLevel::ReadUncommitted
        || s.projection.len() > 256
    {
        return None;
    }
    let table = db.resident_read_table(&super::super::qualification::table_lookup_key(
        session,
        &s.from[0].name,
    ))?;
    if table.is_partitioned()
        || table.row_security.enabled
        || table.columns.iter().any(|c| c.generated_expr.is_some())
    {
        return None;
    }
    let (spec, second) = winners(s, &table, join)?;
    if second.is_some() || !spec.group.is_empty() || spec.bound.is_some() {
        return None;
    }
    let ix = index(&table, &spec)?;
    (ix.unique && ix.columns.len() == 2 && ordered_by_rank(&table, ix, &spec)).then_some(table)
}
