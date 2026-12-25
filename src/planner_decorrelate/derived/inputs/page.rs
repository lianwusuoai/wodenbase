//! Bound a materialized driver below an unordered chain of LEFT JOINs.
//! Each driver row contributes at least one result, even when a lookup
//! has no match. Keep the outer window because a lookup may fan out.

mod extreme;
use super::*;
use crate::parser::{LimitValue, Literal, TableRef};
use crate::storage::TxnView;
use crate::storage::{DataTypeKind, ParamTarget as Domain};
use crate::types::Value;

type Columns = HashMap<String, Domain>;
type Scope = HashMap<String, Columns>;

fn ordinary(s: &Select) -> bool {
    s.order_by.is_empty() && ordinary_block(s)
}

pub(super) fn ordinary_block(s: &Select) -> bool {
    s.from.len() == 1
        && s.values.is_none()
        && s.json_table.is_none()
        && !s.no_merge
        && !s.straight_join
        && !s.distinct
        && !s.sql_calc_found_rows
        && s.rls_security_context.is_none()
        && s.rls_expression_settings.is_none()
        && s.lock_clause.is_none()
        && !s.for_update
        && s.named_windows.is_empty()
        && s.query_hints.is_empty()
        && s.hint_warnings.is_empty()
        && s.having.is_none()
        && s.grouping_sets.is_empty()
        && s.group_by_modifier == crate::parser::GroupByModifier::None
        && s.joins
            .iter()
            .all(|j| !j.lateral && !j.straight && !j.natural && j.using_columns.is_empty())
        && s.from
            .iter()
            .chain(s.joins.iter().map(|j| &j.table))
            .all(|t| {
                !t.has_table_function()
                    && t.name != "$nested_join_preserve"
                    && t.system_time.is_none()
                    && t.sample.is_none()
                    && t.column_aliases.is_empty()
                    && t.partitions.is_empty()
                    && t.index_hints.is_empty()
            })
        && !visit::select_body_contains_subquery(s)
}

pub(super) fn field(expr: &Expr) -> Option<(String, String)> {
    let Expr::CompoundIdentifier(parts) = expr else {
        return None;
    };
    let [owner, col] = parts.as_slice() else {
        return None;
    };
    Some((owner.to_ascii_lowercase(), col.to_ascii_lowercase()))
}

fn domain(scope: &Scope, expr: &Expr) -> Option<Domain> {
    if let Expr::Identifier(col) = expr {
        if scope.len() == 1 {
            return scope
                .values()
                .next()?
                .get(&col.to_ascii_lowercase())
                .copied();
        }
    }
    let (owner, col) = field(expr)?;
    scope.get(&owner)?.get(&col).copied()
}

pub(super) fn literal(expr: &Expr) -> Option<Domain> {
    let value = |v: &Value| match v {
        Value::Int(_) | Value::UInt(_) => Some(Domain::Int),
        Value::String(_) | Value::SmallString(_) => Some(Domain::String),
        Value::DateTime(_) => Some(Domain::DateTime),
        Value::Date(_) => Some(Domain::Date),
        _ => None,
    };
    match expr {
        Expr::Literal(Literal::Int(_) | Literal::UInt(_)) => Some(Domain::Int),
        Expr::Literal(Literal::String(_)) => Some(Domain::String),
        Expr::BoundValue(v) => value(v),
        Expr::Placeholder(i) => crate::engine::params::with_current_param(*i, |v| value(v?)),
        Expr::Function {
            name,
            args,
            distinct: false,
        } if name.eq_ignore_ascii_case("STR_TO_DATE") => {
            let [Expr::Literal(Literal::String(s)), Expr::Literal(Literal::String(fmt))] =
                args.as_slice()
            else {
                return None;
            };
            value(&crate::engine::expr::str_to_date_native(s, fmt)?)
        }
        _ => None,
    }
}

// Reject coercions that can turn a skipped row into a lost warning or error.
// CHAR and VARCHAR can share a comparison for filtering, but elimination
// below additionally requires identical domains on both sides of each key.
fn comparison(scope: &Scope, a: &Expr, b: &Expr) -> bool {
    let (Some(x), Some(y)) = (
        domain(scope, a).or_else(|| literal(a)),
        domain(scope, b).or_else(|| literal(b)),
    ) else {
        return false;
    };
    use Domain::*;
    match (x, y) {
        (Int | UInt, Int | UInt)
        | (CollatedString { .. } | CollatedCharString { .. }, String)
        | (String, CollatedString { .. } | CollatedCharString { .. }) => true,
        (
            CollatedString { collation_id: l } | CollatedCharString { collation_id: l },
            CollatedString { collation_id: r } | CollatedCharString { collation_id: r },
        ) => l == r,
        _ => x == y,
    }
}

pub(super) fn safe_filter(scope: &Scope, expr: &Expr) -> bool {
    match expr {
        Expr::Binary {
            left,
            op: BinaryOp::And,
            right,
        } => safe_filter(scope, left) && safe_filter(scope, right),
        Expr::Binary { left, op, right } if crate::parser::boolean::is_comparison!(*op) => {
            comparison(scope, left, right)
        }
        Expr::Function {
            name,
            args,
            distinct: false,
        } if name.eq_ignore_ascii_case("ISNULL") => {
            matches!(args.as_slice(), [arg] if domain(scope, arg).is_some())
        }
        Expr::IsNull(arg) | Expr::IsNotNull(arg) => {
            domain(scope, arg).is_some_and(|d| !matches!(d, Domain::Date | Domain::DateTime))
        }
        _ => false,
    }
}

struct Source {
    columns: Columns,
    keys: Vec<Vec<String>>,
}

// Derive keys from the actual relation, never from NDV or a cost estimate.
fn source(db: &Database, table: &TableRef, derived: Option<&SubQuery>) -> Option<Source> {
    use DataTypeKind as T;
    let body = match derived {
        None => None,
        Some(SubQuery::Select(s))
            if ordinary(s)
                && s.derived.is_none()
                && s.joins.is_empty()
                && s.limit.is_none()
                && s.offset.is_none() =>
        {
            Some(s.as_ref())
        }
        _ => return None,
    };
    let base = body.map_or(table, |s| &s.from[0]);
    if crate::engine::executor::cte::lookup_cte(&base.name).is_some() {
        return None;
    }
    let schema = db.table(&base.name).ok()?;
    if schema.system || schema.row_security.enabled || schema.partitioning.is_some() {
        return None;
    }
    let mut columns = Columns::new();
    for (_, c) in schema.iter_select_columns() {
        if c.generated_expr.is_some() && !c.generated_stored {
            return None;
        }
        if c.data_type.is_integer()
            || matches!(
                c.data_type,
                T::Char { .. } | T::VarChar { .. } | T::Text { .. } | T::Date | T::DateTime { .. }
            )
        {
            columns.insert(
                c.name.to_ascii_lowercase(),
                Domain::for_column_with_collation(
                    &c.data_type,
                    c.unsigned,
                    c.collation.as_deref().or(Some(&schema.collation)),
                ),
            );
        }
    }
    if let Some(s) = body {
        if let Some(filter) = &s.selection {
            let local = Scope::from([(base.optimizer_hint_name().to_ascii_lowercase(), columns)]);
            if !safe_filter(&local, filter) {
                return None;
            }
            columns = local.into_values().next()?;
        }
        if s.group_by.is_empty() {
            if !matches!(
                s.projection.as_slice(),
                [SelectItem::Wildcard | SelectItem::QualifiedWildcard(_)]
            ) {
                return None;
            }
            return Some(Source {
                columns,
                keys: vec![],
            });
        }
        // A derived read performs its own primary-definition check. Do not
        // elide that read on a table with a replacement primary definition.
        if schema.primary_definition_scn != 0 {
            return None;
        }
        return grouped_source(s, base, &columns);
    }
    let keys = schema
        .iter_queryable_indexes()
        .filter(|i| {
            i.unique
                && i.predicate.is_none()
                && !i.has_prefix_columns()
                && !i.has_expression_parts()
                && !i.has_multi_valued_parts()
        })
        .map(|i| i.columns.iter().map(|c| c.to_ascii_lowercase()).collect())
        .collect();
    Some(Source { columns, keys })
}

fn grouped_source(s: &Select, base: &TableRef, columns: &Columns) -> Option<Source> {
    // A bare grouping identifier may name an output alias. Only
    // accept actual base columns from the local source.
    let local_column = |expr: &Expr| {
        if !matches!(expr, Expr::Identifier(_))
            && !field(expr)
                .is_some_and(|(owner, _)| owner.eq_ignore_ascii_case(base.optimizer_hint_name()))
        {
            return None;
        }
        let col = direct_column_name(expr)?;
        columns.contains_key(&col).then_some(col)
    };
    let mut group = s
        .group_by
        .iter()
        .map(local_column)
        .collect::<Option<HashSet<_>>>()?;
    let mut outputs = Columns::new();
    let mut key = Vec::new();
    for item in &s.projection {
        let SelectItem::Expr { expr, .. } = item else {
            return None;
        };
        let name = output_name(item)?;
        // GROUP BY binds a bare name to the input column first. A different
        // expression with the same output alias also emits warning 1052.
        // Keep that grouped read so normal resolution publishes the warning.
        if s.group_by
            .iter()
            .any(|key| matches!(key, Expr::Identifier(id) if name.eq_ignore_ascii_case(id)))
            && local_column(expr).as_ref() != Some(&name)
        {
            return None;
        }
        let col = match expr {
            Expr::Function {
                name,
                args,
                distinct: false,
            } if name.eq_ignore_ascii_case("MAX") || name.eq_ignore_ascii_case("MIN") => {
                let [arg] = args.as_slice() else { return None };
                local_column(arg)?
            }
            _ => {
                let c = local_column(expr)?;
                if !group.remove(&c) {
                    return None;
                }
                key.push(name.clone());
                c
            }
        };
        if outputs.insert(name, *columns.get(&col)?).is_some() {
            return None;
        }
    }
    if !group.is_empty() || key.is_empty() {
        return None;
    }
    Some(Source {
        columns: outputs,
        keys: vec![key],
    })
}

fn covered(scope: &Scope, alias: &str, keys: &[Vec<String>], condition: &Expr) -> bool {
    if keys.is_empty() {
        return false;
    }
    let mut terms = vec![];
    crate::parser::boolean::collect_expr_conjuncts(condition, &mut terms);
    let mut matched = HashSet::new();
    for term in terms {
        let Expr::Binary {
            left,
            op: BinaryOp::Eq,
            right,
        } = term
        else {
            return false;
        };
        let (Some((l, lc)), Some((r, rc))) = (field(left), field(right)) else {
            return false;
        };
        if (l == alias) == (r == alias)
            || domain(scope, left).is_none_or(|d| Some(d) != domain(scope, right))
        {
            return false;
        }
        matched.insert(if l == alias { lc } else { rc });
    }
    keys.iter()
        .any(|k| !k.is_empty() && k.iter().all(|c| matched.contains(c)))
}

pub(super) fn mark(required: &mut Required, expr: &Expr) {
    use visit::AstVisitor;
    visit::inspect_value_expr(
        expr,
        |node| {
            required.enter_expr(node);
            true
        },
        |_| {},
    );
}

// Shared by the page bound and unbounded wildcard pruning. Validate the
// producers and join expressions even when none of their fields are returned.
pub(super) fn join_scope(db: &Database, inner: &Select) -> Option<Scope> {
    let mut scope = Scope::new();
    let base = &inner.from[0];
    scope.insert(
        base.optimizer_hint_name().to_ascii_lowercase(),
        source(db, base, inner.derived.as_ref())?.columns,
    );
    for join in &inner.joins {
        let input = source(db, &join.table, join.derived.as_ref())?;
        let name = join.table.optimizer_hint_name().to_ascii_lowercase();
        if scope.insert(name, input.columns).is_some() {
            return None;
        }
        if join
            .condition
            .as_ref()
            .is_some_and(|on| !safe_filter(&scope, on))
        {
            return None;
        }
    }
    if inner
        .selection
        .as_ref()
        .is_some_and(|expr| !safe_filter(&scope, expr))
    {
        return None;
    }
    Some(scope)
}

struct PageDriver {
    inner: Select,
    removable: Vec<bool>,
    extreme: Option<extreme::Proof>,
    residual: Option<Expr>,
}

fn page_driver(db: &Database, outer: &Select) -> Option<PageDriver> {
    let inner = outer.derived.as_ref()?.as_select()?;
    let mut required_joins = outer
        .joins
        .iter()
        .filter(|j| j.join_type == JoinType::Inner && j.derived.is_none());
    let retain_filter = required_joins.next().is_some();
    if !retain_filter && outer.joins.iter().any(|j| j.join_type == JoinType::Inner) {
        return None;
    }
    // Reject unrelated inner joins before expanding wildcards or loading schemas.
    if retain_filter
        && (required_joins.next().is_some()
            || outer.selection.is_none()
            || inner.joins.len() != 1
            || inner.joins[0].derived.is_none())
    {
        return None;
    }
    if !ordinary(outer)
        || !ordinary(inner)
        || !outer.group_by.is_empty()
        || !inner.group_by.is_empty()
        || inner.limit.is_some()
        || inner.offset.is_some()
        || !outer
            .joins
            .iter()
            .all(|j| matches!(j.join_type, JoinType::Left | JoinType::Inner))
        || !inner
            .joins
            .iter()
            .all(|j| matches!(j.join_type, JoinType::Inner | JoinType::Cross))
        || planner::select_has_aggregate(db, outer)
        || planner::select_has_aggregate(db, inner)
    {
        return None;
    }
    let alias = outer.from[0].optimizer_hint_name().to_ascii_lowercase();
    let mut required = Required::default();
    for item in &outer.projection {
        match item {
            SelectItem::Expr { expr, .. } if repeatable_aggregate_filter(expr) => {
                mark(&mut required, expr)
            }
            SelectItem::QualifiedWildcard(q) => {
                required.all.insert(q.to_ascii_lowercase());
            }
            _ => return None,
        }
    }
    let scope = join_scope(db, inner)?;
    let mut inner = inner.clone();
    planner::freeze_select_wildcards(db, &mut inner).ok()?;
    let map = build_alias_map(&inner)?;
    if map.len() != inner.projection.len() {
        return None;
    }
    let outputs = map
        .iter()
        .filter_map(|(name, expr)| Some((name.clone(), domain(&scope, expr)?)))
        .collect();
    let mut outer_scope = Scope::from([(alias.clone(), outputs)]);
    if let Some(filter) = &outer.selection {
        if visit::any_expr(filter, |node| matches!(node, Expr::Identifier(_))) {
            return None;
        }
        if !retain_filter {
            if !safe_filter(&outer_scope, filter) {
                return None;
            }
            let moved = rewrite_for_pushdown(filter, &alias, &map)?;
            inner.selection =
                combine_conjuncts(inner.selection.take().into_iter().chain([moved]).collect());
        }
    }
    let mut removable = Vec::with_capacity(outer.joins.len());
    for join in &outer.joins {
        let name = join.table.optimizer_hint_name().to_ascii_lowercase();
        let input = source(db, &join.table, join.derived.as_ref())?;
        if outer_scope.insert(name.clone(), input.columns).is_some() {
            return None;
        }
        let on = join.condition.as_ref()?;
        if !safe_filter(&outer_scope, on) {
            return None;
        }
        removable.push(covered(&outer_scope, &name, &input.keys, on));
    }
    let mut consumed = None;
    let (extreme, residual) = if retain_filter {
        let mut filter = outer.selection.clone()?;
        let mut refs = Required::default();
        mark(&mut refs, &filter);
        // A comparison with an aggregate rejects the NULL-extended row
        // even if generic normalization left a derived LEFT JOIN intact.
        let mut membership = None;
        if let Some(idx) = outer.joins.iter().position(|j| {
            j.derived.is_some()
                && refs
                    .qualified
                    .contains_key(&j.table.optimizer_hint_name().to_ascii_lowercase())
        }) {
            let (semi, remaining) = extreme::membership(db, outer, &required, &removable, idx)?;
            membership = Some((idx, semi));
            consumed = Some(idx);
            filter = remaining;
        }
        mark(&mut required, &filter);
        let guard = extreme::rewrite(
            db,
            outer,
            &outer_scope,
            &removable,
            &mut inner,
            membership,
            &filter,
        )?;
        (Some(guard), Some(filter))
    } else {
        (None, None)
    };
    // Walk backwards so later ON clauses keep their dependencies. Only
    // ordinary '=' over a complete, compatible key proves at most one match.
    for (index, (join, remove)) in outer.joins.iter().zip(&mut removable).enumerate().rev() {
        let name = join.table.optimizer_hint_name().to_ascii_lowercase();
        *remove &= (join.join_type == JoinType::Left || Some(index) == consumed)
            && required.bare.is_empty()
            && !required.all.contains(&name)
            && !required.qualified.contains_key(&name);
        if !*remove {
            mark(&mut required, join.condition.as_ref()?);
        }
    }
    if consumed.is_some_and(|i| !removable[i]) {
        return None;
    }
    if !required.all.contains(&alias) {
        reduce_projection(&mut inner.projection, &alias, &required);
    }
    // Rebind the moved filter before changing anything in the caller.
    planner::validate_select_column_references(db, &inner).ok()?;
    Some(PageDriver {
        inner,
        removable,
        extreme,
        residual,
    })
}

// Only the generated witness edge is constrained. Verify the alternative
// actually uses an index and can plausibly finish before the full scan.
// The outer block and all caller-supplied hints are left untouched.
fn prefer_bounded_probes(
    db: &Database,
    inner: &mut Select,
    original: &planner::PhysicalPlan,
    proof: &extreme::Proof,
    rows: usize,
) -> bool {
    let Some(witness) = inner.joins.iter().find(|j| j.join_type == JoinType::Anti) else {
        return false;
    };
    inner.query_hints.push(crate::parser::QueryHint::IndexNlj {
        tables: vec![witness.table.optimizer_hint_name().to_owned()],
    });
    let Ok(alternative) = planner::plan_select(db, inner) else {
        return false;
    };
    if !proof.accepts(&alternative.physical) {
        return false;
    }
    // Use the join estimate before LIMIT caps it. Hash startup cannot be
    // amortized over a fractional scan. Keep its full cost as the ceiling.
    planner::plan_any(&alternative.physical, &mut |node| {
        let planner::PhysicalPlan::IndexNestedLoopJoin {
            join_type: JoinType::Anti,
            estimated_rows,
            cost,
            ..
        } = node
        else {
            return false;
        };
        *estimated_rows > rows as f64
            && crate::engine::cbo::operator_cost::limit(cost, *estimated_rows, rows as f64, 0.0)
                .weighted_total()
                < planner::plan_cost_total(original)
    })
}

pub(crate) fn bound_left_join_driver(
    db: &Database,
    select: &mut Select,
    txn: Option<TxnView>,
    refresh_stats: bool,
) -> Result<Option<SubQuery>, crate::types::QueryError> {
    if select.limit.is_none()
        || select.joins.is_empty()
        || select.derived.is_none()
        || !planner::decorrelate_enabled_external()
    {
        return Ok(None);
    }
    let Some(limit) = planner::limit_usize(select.limit.as_ref()) else {
        return Ok(None);
    };
    let offset = match &select.offset {
        None => 0,
        Some(v) => match planner::limit_usize(Some(v)) {
            Some(n) => n,
            None => return Ok(None),
        },
    };
    let Some(rows) = limit.checked_add(offset) else {
        return Ok(None);
    };
    if limit == 0 || rows > crate::engine::executor::vec::batch::DEFAULT_BATCH_ROWS {
        return Ok(None);
    }
    let Some(PageDriver {
        mut inner,
        removable,
        extreme,
        residual,
    }) = page_driver(db, select)
    else {
        return Ok(None);
    };
    inner.limit = Some(LimitValue::Rows(rows));
    if let Some(proof) = extreme {
        // Plain EXPLAIN cannot inspect values. Skip the speculative plan.
        if proof.numeric_guard.is_some() && txn.is_none() {
            return Ok(None);
        }
        // Match the statistics used when the derived block is subsequently
        // planned. In particular EXPLAIN refreshes stale inputs, which can
        // switch a proposed range probe to a hash build.
        if refresh_stats {
            db.refresh_stale_stats_for_tables(
                inner
                    .from
                    .iter()
                    .chain(inner.joins.iter().map(|j| &j.table))
                    .map(|t| t.name.as_str()),
            )?;
        }
        // The new join predicates have not gone through normalization yet.
        let Ok(candidate) = planner::plan_select(db, &inner) else {
            return Ok(None);
        };
        if !proof.accepts(&candidate.physical) {
            let large_build = planner::plan_any(&candidate.physical, &mut |node| {
                matches!(node, planner::PhysicalPlan::HashJoin {
                    join_type: JoinType::Anti, right, ..
                } if planner::estimated_rows(right)
                    > crate::engine::executor::vec::batch::DEFAULT_BATCH_ROWS as f64)
            });
            if !large_build
                || !prefer_bounded_probes(db, &mut inner, &candidate.physical, &proof, rows)
            {
                return Ok(None);
            }
        }
        if let (Some(name), Some(view)) = (proof.numeric_guard, txn) {
            let Some(schema) = grouped::schema(db, &inner.from[0]) else {
                return Ok(None);
            };
            if !extreme::clean_numeric_column(db, view, &schema, &name)? {
                return Ok(None);
            }
        }
    }
    let mut mask = removable.into_iter();
    select.joins.retain(|_| mask.next() == Some(false));
    let retain_filter = residual.is_some();
    select.selection = residual;
    let original = select.derived.replace(SubQuery::Select(Box::new(inner)));
    // Replacing the grouped join also changes the scan alias. Its original
    // projection still defines the client-visible column origins.
    Ok(original.filter(|_| retain_filter))
}

// A grouped producer can have unrelated optional lookups on either side.
// Only base relations supply uniqueness proofs here. Unknown domains (in
// particular derived columns) must never compare equal by lack of evidence.
pub(super) fn prune_unused_lookups(db: &Database, s: &mut Select) {
    if !s
        .joins
        .iter()
        .any(|j| j.join_type == JoinType::Left && j.derived.is_none())
        || !ordinary(s)
        || s.merged_output.is_some()
        || !s.group_by.is_empty()
        || s.limit.is_some()
        || s.offset.is_some()
        || !s
            .joins
            .iter()
            .all(|j| matches!(j.join_type, JoinType::Left | JoinType::Inner))
    {
        return;
    }
    let mut required = Required::default();
    for item in &s.projection {
        let SelectItem::Expr { expr, .. } = item else {
            return;
        };
        if direct_column_name(expr).is_none() {
            return;
        }
        mark(&mut required, expr);
    }
    if let Some(filter) = &s.selection {
        mark(&mut required, filter);
    }

    let mut scope = Scope::new();
    let mut removable = Vec::with_capacity(s.joins.len());
    for (table, derived, on) in std::iter::once((&s.from[0], s.derived.as_ref(), None)).chain(
        s.joins
            .iter()
            .map(|j| (&j.table, j.derived.as_ref(), Some(j))),
    ) {
        let name = table.optimizer_hint_name().to_ascii_lowercase();
        let input = source(db, table, derived);
        let (columns, keys) = input.map(|i| (i.columns, i.keys)).unwrap_or_default();
        if scope.insert(name.clone(), columns).is_some() {
            return;
        }
        if let Some(join) = on {
            removable.push(
                join.join_type == JoinType::Left
                    && derived.is_none()
                    && join
                        .condition
                        .as_ref()
                        .is_some_and(|expr| covered(&scope, &name, &keys, expr)),
            );
        }
    }
    for (join, remove) in s.joins.iter().zip(&mut removable).rev() {
        let name = join.table.optimizer_hint_name().to_ascii_lowercase();
        *remove = *remove
            && !required.qualified.contains_key(&name)
            && grouped::schema(db, &join.table).is_some_and(|schema| {
                schema.primary_definition_scn == 0
                    && required
                        .bare
                        .iter()
                        .all(|c| schema.live_column(c).is_none() && c != "_rowid")
            });
        if !*remove {
            if let Some(on) = &join.condition {
                mark(&mut required, on);
            }
        }
    }
    let mut mask = removable.into_iter();
    s.joins.retain(|_| mask.next() == Some(false));
}
