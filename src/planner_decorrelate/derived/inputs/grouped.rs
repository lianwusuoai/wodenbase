//! Narrow grouped derived inputs and restrict complete groups by a necessary
//! join-key domain. The consumer keeps all its predicates and joins.
use super::*;
use crate::parser::{GroupByModifier, TableRef};
use crate::storage::{DataTypeKind, ParamTarget, TableSchema};

fn plain(s: &Select) -> bool {
    s.from.len() == 1
        && s.joins.is_empty()
        && s.values.is_none()
        && s.json_table.is_none()
        && !s.sql_calc_found_rows
        && s.lock_clause.is_none()
        && !s.no_merge
        && s.grouping_sets.is_empty()
        && s.group_by_modifier == GroupByModifier::None
        && s.rls_security_context.is_none()
        && s.rls_expression_settings.is_none()
        && s.query_hints.is_empty()
        && s.hint_warnings.is_empty()
        && derived_pushdown_safe(s)
        && !visit::select_body_contains_subquery(s)
        && ordinary_table(&s.from[0])
}

fn ordinary_table(table: &TableRef) -> bool {
    !table.has_table_function()
        && table.name != "$nested_join_preserve"
        && table.system_time.is_none()
        && table.sample.is_none()
        && table.column_aliases.is_empty()
        && table.index_hints.is_empty()
        && table.partitions.is_empty()
}

fn passthrough(s: &Select) -> bool {
    plain(s)
        && s.derived.is_none()
        && s.group_by.is_empty()
        && matches!(
            s.projection.as_slice(),
            [SelectItem::Wildcard | SelectItem::QualifiedWildcard(_)]
        )
        && s.order_by
            .iter()
            .all(|o| direct_column_name(&o.expr).is_some())
}

fn candidate(s: &Select) -> bool {
    !s.group_by.is_empty()
        && s.order_by.is_empty()
        && plain(s)
        && s.group_by.iter().all(|g| direct_column_name(g).is_some())
        && s.derived
            .as_ref()
            .is_none_or(|q| q.as_select().is_some_and(passthrough))
}

// Avoid removing expressions that can produce diagnostics or visible effects.
// In particular, SUM of an arbitrary expression is not a disposable column.
pub(super) fn simple_output(item: &SelectItem, schema: &TableSchema) -> bool {
    let SelectItem::Expr { expr, .. } = item else {
        return false;
    };
    if planner::is_count_star_expr(expr) {
        return true;
    }
    match expr {
        Expr::Function {
            name,
            args,
            distinct: false,
        } if name.eq_ignore_ascii_case("SUM") || name.eq_ignore_ascii_case("AVG") => {
            matches!(args.as_slice(), [arg] if direct_column_name(arg)
                .and_then(|n|schema.live_column(&n)).is_some_and(|c|c.data_type.is_integer()))
        }
        Expr::Function {
            name,
            args,
            distinct: false,
        } if ["MIN", "MAX", "COUNT"]
            .iter()
            .any(|f| name.eq_ignore_ascii_case(f)) =>
        {
            matches!(args.as_slice(), [arg] if direct_column_name(arg).is_some())
        }
        _ => direct_column_name(expr).is_some(),
    }
}

fn bind(db: &Database, inner: &Select) -> Option<Select> {
    let input = inner
        .derived
        .as_ref()
        .and_then(SubQuery::as_select)
        .unwrap_or(inner);
    let base = schema(db, &input.from[0])?;
    let mut bound = inner.clone();
    planner::freeze_select_wildcards(db, &mut bound).ok()?;
    let mut names = HashSet::new();
    if !bound
        .projection
        .iter()
        .all(|p| simple_output(p, &base) && output_name(p).is_some_and(|n| names.insert(n)))
    {
        return None;
    }
    // Resolve aliases before narrowing, but do not discard an output used
    // as a GROUP BY alias. Ordinals and computed grouping keys are excluded.
    planner::resolve_group_by_refs(db, &mut bound);
    if bound.group_by != inner.group_by
        || planner::validate_select_column_references(db, &bound).is_err()
        || (crate::engine::expr::session_only_full_group_by()
            && planner::check_only_full_group_by(db, &bound).is_err())
    {
        return None;
    }
    Some(bound)
}

type Field = (String, String);

pub(super) fn schema(db: &Database, table: &TableRef) -> Option<std::sync::Arc<TableSchema>> {
    if !ordinary_table(table) || crate::engine::executor::cte::lookup_cte(&table.name).is_some() {
        return None;
    }
    let s = db.table(&table.name).ok()?;
    if s.system
        || s.row_security.enabled
        || s.is_partitioned()
        || s.iter_select_columns()
            .any(|(_, c)| c.generated_expr.is_some() && !c.generated_stored)
    {
        return None;
    }
    Some(s)
}

fn key_domain(s: &TableSchema, col: &str) -> Option<ParamTarget> {
    let c = s.live_column(col)?;
    if !c.data_type.is_integer()
        && !matches!(
            c.data_type,
            DataTypeKind::Char { .. }
                | DataTypeKind::VarChar { .. }
                | DataTypeKind::Date
                | DataTypeKind::DateTime { .. }
        )
    {
        return None;
    }
    Some(ParamTarget::for_column_with_collation(
        &c.data_type,
        c.unsigned,
        c.collation.as_deref().or(Some(&s.collation)),
    ))
}

fn equality(term: &Expr) -> Option<(Field, Field)> {
    let Expr::Binary {
        left,
        op: BinaryOp::Eq,
        right,
    } = term
    else {
        return None;
    };
    Some((page::field(left)?, page::field(right)?))
}

fn local_filter(schema: &TableSchema, alias: &str, term: &Expr) -> Option<Expr> {
    // Only copy safe single-source comparisons. Keep the outer residual,
    // including DATE_FORMAT, so the key scan never duplicates its warnings.
    let Expr::Binary { left, op, right } = term else {
        return None;
    };
    if !matches!(
        op,
        BinaryOp::Eq | BinaryOp::Gt | BinaryOp::GtEq | BinaryOp::Lt | BinaryOp::LtEq
    ) {
        return None;
    }
    let mut refs = Required::default();
    page::mark(&mut refs, term);
    if !refs.bare.is_empty() || refs.qualified.len() != 1 || !refs.qualified.contains_key(alias) {
        return None;
    }
    if let Some(bounds) = planner::index_bounds::calendar_day_bounds(schema, term) {
        if let Some((value, inclusive)) = bounds.high {
            return Some(Expr::Binary {
                left: Box::new(Expr::Identifier(bounds.column.name.clone())),
                op: if inclusive {
                    BinaryOp::LtEq
                } else {
                    BinaryOp::Lt
                },
                right: Box::new(Expr::BoundValue(value)),
            });
        }
        let (calendar, special) = bounds.btree_split()?;
        return Some(Expr::Binary {
            left: Box::new(calendar),
            op: BinaryOp::Or,
            right: Box::new(special),
        });
    }
    let ((_, col), literal) = page::field(left)
        .zip(page::literal(right))
        .or_else(|| page::field(right).zip(page::literal(left)))?;
    let domain = key_domain(schema, &col)?;
    if domain == literal
        || matches!(
            (domain, literal),
            (
                ParamTarget::Int | ParamTarget::UInt,
                ParamTarget::Int | ParamTarget::UInt
            ) | (
                ParamTarget::CollatedString { .. } | ParamTarget::CollatedCharString { .. },
                ParamTarget::String
            )
        )
    {
        Some(term.clone())
    } else {
        None
    }
}

// A filtered driving table may constrain the join key directly or via a
// mandatory equality earlier in the join tree. Never follow an optional ON
// edge. Require identical domains at every step, including collation.
fn keyset(
    db: &Database,
    outer: &Select,
    pos: usize,
    peer: &Field,
    domain: ParamTarget,
    target_rows: u64,
) -> Option<Select> {
    let prefix = &outer.joins[..pos];
    if prefix.iter().any(|j| {
        !matches!(
            j.join_type,
            JoinType::Inner | JoinType::Left | JoinType::Cross
        )
    }) {
        return None;
    }
    let mut terms = Vec::new();
    crate::parser::boolean::collect_expr_conjuncts(outer.selection.as_ref()?, &mut terms);
    let mut keys = vec![peer.clone()];
    for join in prefix.iter().filter(|j| j.join_type == JoinType::Inner) {
        let Some(on) = &join.condition else { continue };
        let mut conjuncts = Vec::new();
        crate::parser::boolean::collect_expr_conjuncts(on, &mut conjuncts);
        for (a, b) in conjuncts.into_iter().filter_map(equality) {
            if &a == peer {
                keys.push(b);
            } else if &b == peer {
                keys.push(a);
            }
        }
    }
    let mut best = None;
    let mut best_rows = f64::INFINITY;
    let mut anchor = false;
    for (table, sub, mandatory) in std::iter::once((&outer.from[0], outer.derived.as_ref(), true))
        .chain(
            prefix
                .iter()
                .map(|j| (&j.table, j.derived.as_ref(), j.join_type == JoinType::Inner)),
        )
    {
        let alias = table.optimizer_hint_name().to_ascii_lowercase();
        for (owner, col) in keys.iter().filter(|(owner, _)| *owner == alias) {
            let base = match sub {
                None => table,
                Some(SubQuery::Select(s)) if passthrough(s) && table.column_aliases.is_empty() => {
                    &s.from[0]
                }
                _ => continue,
            };
            let Some(s) = schema(db, base) else { continue };
            if key_domain(&s, col) != Some(domain) {
                continue;
            }
            anchor |= owner == &peer.0 && col == &peer.1;
            if !mandatory || sub.is_some() {
                continue;
            }
            let Some(filter) = combine_conjuncts(
                terms
                    .iter()
                    .filter_map(|t| local_filter(&s, &alias, t))
                    .collect(),
            ) else {
                continue;
            };
            let rows = s.stats.row_count.max(1) as f64;
            let estimate = planner::estimate_filter_rows(&s, &filter, rows);
            // Bound duplicated scans and keyset materialization. The existing
            // IN planner still costs index probes against a filtered scan.
            if rows > 4.0 * target_rows.max(1) as f64
                || estimate >= best_rows
                || estimate > 0.5 * target_rows.max(1) as f64
                || estimate * 128.0
                    > crate::engine::cbo::BASELINE_QUERY_MEM_BUDGET_BYTES as f64 / 8.0
            {
                continue;
            }
            best_rows = estimate;
            best = Some(Select {
                projection: vec![SelectItem::Expr {
                    expr: Expr::CompoundIdentifier(vec![alias.clone(), col.clone()]),
                    alias: None,
                }],
                table: Some(table.name.clone()),
                from: vec![table.clone()],
                selection: Some(filter),
                ..Select::default()
            });
        }
    }
    best.filter(|_| anchor)
}

pub(super) fn safe_selection(s: &Select, schema: &TableSchema) -> bool {
    let Some(filter) = &s.selection else {
        return true;
    };
    let columns = schema
        .iter_select_columns()
        .filter_map(|(_, c)| Some((c.name.to_ascii_lowercase(), key_domain(schema, &c.name)?)))
        .collect();
    page::safe_filter(
        &HashMap::from([(
            s.from[0].optimizer_hint_name().to_ascii_lowercase(),
            columns,
        )]),
        filter,
    )
}

fn restrict(db: &Database, outer: &Select, pos: usize, inner: &mut Select) -> Option<()> {
    let join = &outer.joins[pos];
    if !matches!(join.join_type, JoinType::Left | JoinType::Inner)
        || outer.straight_join
        || !outer.query_hints.is_empty()
    {
        return None;
    }
    let alias = join.table.optimizer_hint_name();
    let mut terms = Vec::new();
    crate::parser::boolean::collect_expr_conjuncts(join.condition.as_ref()?, &mut terms);
    let map = build_alias_map(inner)?;
    let input = match &inner.derived {
        None => &*inner,
        Some(q) if inner.selection.is_none() => q.as_select()?,
        _ => return None,
    };
    let s = schema(db, &input.from[0])?;
    if !safe_selection(input, &s) {
        return None;
    }
    for (a, b) in terms.into_iter().filter_map(equality) {
        let (name, peer) = if a.0.eq_ignore_ascii_case(alias) {
            (a.1, b)
        } else if b.0.eq_ignore_ascii_case(alias) {
            (b.1, a)
        } else {
            continue;
        };
        let Some(key) = map.get(&name).and_then(direct_column_name) else {
            continue;
        };
        let Some(domain) = key_domain(&s, &key) else {
            continue;
        };
        let Some(source) = keyset(db, outer, pos, &peer, domain, s.stats.row_count) else {
            continue;
        };
        let target = if let Some(q) = inner.derived.as_mut() {
            q.as_select_mut()?
        } else {
            inner
        };
        let predicate = Expr::InSubquery {
            expr: Box::new(Expr::Identifier(key)),
            subquery: Box::new(source),
            negated: false,
        };
        target.selection = combine_conjuncts(
            target
                .selection
                .take()
                .into_iter()
                .chain([predicate])
                .collect(),
        );
        return Some(());
    }
    None
}

// The lower wildcard is still a separate producer when the grouping
// block is prepared. Its ORDER BY (or a synthesized membership predicate)
// can prevent the ordinary projection pass from reaching it. Bind the
// original grouping block first, then retain its keys too. Do not expose
// an outer filter to flattening across a new base-table boundary.
fn narrow_passthrough(db: &Database, grouped: &mut Select) {
    if grouped.derived.is_none() || grouped.selection.is_some() {
        return;
    }
    let mut required = Required::default();
    visit::visit_select(&mut required, grouped);
    let alias = grouped.from[0].optimizer_hint_name().to_ascii_lowercase();
    let Some(input) = grouped.derived.as_mut().and_then(SubQuery::as_select_mut) else {
        return;
    };
    let mut bound = input.clone();
    if planner::freeze_select_wildcards(db, &mut bound).is_err() {
        return;
    }
    let width = bound.projection.len();
    reduce_projection(&mut bound.projection, &alias, &required);
    if bound.projection.len() < width {
        input.projection = bound.projection;
    }
}

/// Run on a bound, normalized block before the ordinary derived-table pass
/// changes the shape of its inputs. A second read of the driving relation
/// requires a consistent statement snapshot.
pub(crate) fn optimize(db: &Database, outer: &mut Select) {
    if outer.from.len() != 1
        || outer.for_update
        || outer.lock_clause.is_some()
        || outer.rls_security_context.is_some()
        || outer.rls_expression_settings.is_some()
        || !outer
            .derived
            .iter()
            .chain(outer.joins.iter().filter_map(|j| j.derived.as_ref()))
            .filter_map(SubQuery::as_select)
            .any(candidate)
        || outer
            .joins
            .iter()
            .any(|j| j.lateral || j.natural || !j.using_columns.is_empty())
        || visit::select_body_contains_subquery(outer)
        || outer
            .selection
            .iter()
            .chain(outer.joins.iter().filter_map(|j| j.condition.as_ref()))
            .any(planner::expr_has_volatile_evaluation)
    {
        return;
    }
    page::prune_unused_lookups(db, outer);
    let mut required = Required::default();
    for item in &outer.projection {
        if let SelectItem::QualifiedWildcard(q) = item {
            required.all.insert(q.to_ascii_lowercase());
        }
    }
    visit::visit_select(&mut required, outer);
    for index in 0..=outer.joins.len() {
        let (table, sub) = if index == 0 {
            (&outer.from[0], outer.derived.as_ref())
        } else {
            let j = &outer.joins[index - 1];
            (&j.table, j.derived.as_ref())
        };
        let Some(inner) = sub.and_then(SubQuery::as_select).filter(|s| candidate(s)) else {
            continue;
        };
        if !ordinary_table(table) {
            continue;
        }
        let Some(mut bound) = bind(db, inner) else {
            continue;
        };
        let alias = table.optimizer_hint_name().to_ascii_lowercase();
        let width = bound.projection.len();
        if !required.all.contains(&alias)
            && !outer
                .projection
                .iter()
                .any(|p| matches!(p, SelectItem::Wildcard))
        {
            reduce_projection(&mut bound.projection, &alias, &required);
        }
        let filtered = index > 0 && restrict(db, outer, index - 1, &mut bound).is_some();
        if !filtered && width == bound.projection.len() {
            continue;
        }
        narrow_passthrough(db, &mut bound);
        let dest = if index == 0 {
            &mut outer.derived
        } else {
            &mut outer.joins[index - 1].derived
        };
        *dest = Some(SubQuery::Select(Box::new(bound)));
    }
}
