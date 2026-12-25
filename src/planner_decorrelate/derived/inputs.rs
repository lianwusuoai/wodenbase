//! Reduce materialized projections before the producer runs.
//! A physical CteScan projection alone is too late to avoid decoding the rows.
use super::*;
use crate::parser::visit;
use crate::planner;

pub(super) mod grouped;
pub(super) mod merge;
pub(super) mod page;

/// Bare references are retained on every candidate (including references
/// that might be output aliases). Qualified references belong to one input.
#[derive(Default)]
struct Required {
    bare: HashSet<String>,
    qualified: HashMap<String, HashSet<String>>,
    all: HashSet<String>,
}

impl visit::AstVisitor for Required {
    fn walk_query_children(&self, _: &SubQuery) -> bool {
        false
    }

    fn enter_expr(&mut self, expr: &Expr) {
        match expr {
            Expr::Identifier(name) | Expr::Default(Some(name)) => {
                self.bare.insert(name.to_ascii_lowercase());
            }
            Expr::CompoundIdentifier(parts) | Expr::DefaultQualified(parts) if parts.len() >= 2 => {
                self.qualified
                    .entry(parts[parts.len() - 2].to_ascii_lowercase())
                    .or_default()
                    .insert(parts[parts.len() - 1].to_ascii_lowercase());
            }
            _ => {}
        }
    }
}

fn eligible(inner: &Select) -> bool {
    if !inner.joins.is_empty() {
        // Expand only direct wildcard outputs. A computed output, a grouping
        // boundary or a null-extending join needs its own safety proof.
        return matches!(
            inner.projection.as_slice(),
            [SelectItem::QualifiedWildcard(_) | SelectItem::Wildcard]
        ) && !inner.inlined_cte
            && inner.merged_output.is_none()
            && inner.group_by.is_empty()
            && inner.order_by.is_empty()
            && inner.limit.is_none()
            && inner.offset.is_none()
            && inner
                .joins
                .iter()
                .all(|j| matches!(j.join_type, JoinType::Inner | JoinType::Cross))
            && page::ordinary_block(inner);
    }
    inner.from.len() == 1
        && inner.derived.is_none()
        && inner.values.is_none()
        && inner.json_table.is_none()
        && inner.group_by.is_empty()
        && inner.grouping_sets.is_empty()
        && inner.group_by_modifier == crate::parser::GroupByModifier::None
        && inner.order_by.is_empty()
        && inner.lock_clause.is_none()
        && !inner.sql_calc_found_rows
        && inner.rls_security_context.is_none()
        && inner.rls_expression_settings.is_none()
        && derived_pushdown_safe(inner)
        && !inner.from[0].has_table_function()
        && inner.from[0].system_time.is_none()
        && inner.from[0].sample.is_none()
        && inner
            .selection
            .as_ref()
            .is_none_or(repeatable_aggregate_filter)
        && inner.projection.iter().all(|item| match item {
            SelectItem::Expr { expr, .. } => {
                matches!(expr, Expr::Identifier(_) | Expr::CompoundIdentifier(_))
            }
            _ => true,
        })
}

fn output_name(item: &SelectItem) -> Option<String> {
    let SelectItem::Expr { expr, alias } = item else {
        return None;
    };
    alias
        .as_ref()
        .map(|a| a.to_ascii_lowercase())
        .or_else(|| direct_column_name(expr))
}

// A WHERE test on a NOT NULL temporal base column may be rewritten
// to a zero-date comparison. The derived value has ordinary NULL semantics.
fn can_move_filter(db: &Database, inner: &Select, filter: &Expr) -> bool {
    if !repeatable_aggregate_filter(filter) || expr_has_aggregate(filter) {
        return false;
    }
    let mut references_column = false;
    let unsafe_null_test = visit::any_expr(filter, |node| {
        if let Expr::IsNull(value) = node {
            if let Some(name) = planner::expr_column_name(value) {
                let Ok(schema) = db.table(&inner.from[0].name) else {
                    return true;
                };
                return schema.live_column(name).is_none_or(|column| {
                    !column.nullable
                        && matches!(
                            column.data_type,
                            crate::storage::DataTypeKind::Date
                                | crate::storage::DataTypeKind::DateTime { .. }
                        )
                });
            }
        }
        references_column |= matches!(node, Expr::Identifier(_) | Expr::CompoundIdentifier(_));
        false
    });
    references_column && !unsafe_null_test
}

fn reduce_projection(items: &mut Vec<SelectItem>, alias: &str, required: &Required) {
    let qualified = required.qualified.get(alias);
    let needed = |item: &SelectItem| {
        output_name(item).is_none_or(|name| {
            required.bare.contains(&name) || qualified.is_some_and(|q| q.contains(&name))
        })
    };
    // COUNT(*) and constant consumers still need a non-empty row carrier.
    if items.iter().any(needed) {
        items.retain(needed);
    } else {
        items.truncate(1);
    }
}

// When the consumer exposes every column and has no predicate, there
// is no reason to bind and expand a potentially very wide wildcard.
fn needs_rewrite(select: &Select) -> bool {
    if select.selection.is_some() {
        return true;
    }
    if select
        .projection
        .iter()
        .any(|item| matches!(item, SelectItem::Wildcard))
    {
        return false;
    }
    let sources = std::iter::once((&select.from[0], select.derived.as_ref())).chain(
        select
            .joins
            .iter()
            .map(|join| (&join.table, join.derived.as_ref())),
    );
    for (table, sub) in sources {
        let Some(inner) = sub.and_then(SubQuery::as_select) else {
            continue;
        };
        if matches!(inner.projection.as_slice(), [SelectItem::Expr { .. }]) {
            continue;
        }
        let alias = table.alias.as_ref().unwrap_or(&table.name);
        if !select.projection.iter().any(|item|
            matches!(item, SelectItem::QualifiedWildcard(q) if q.eq_ignore_ascii_case(alias))) {
            return true;
        }
    }
    false
}

pub(super) fn optimize(db: &Database, select: &mut Select) -> usize {
    if select.from.len() != 1
        || select.for_update
        || select.lock_clause.is_some()
        || select.rls_security_context.is_some()
        || select.rls_expression_settings.is_some()
        || !needs_rewrite(select)
        || !select
            .derived
            .iter()
            .chain(select.joins.iter().filter_map(|j| j.derived.as_ref()))
            .filter_map(SubQuery::as_select)
            .any(eligible)
        || select
            .joins
            .iter()
            .any(|j| j.lateral || j.natural || !j.using_columns.is_empty())
        || visit::select_body_contains_subquery(select)
    {
        return 0;
    }
    // EXPLAIN can reach this pass before binding. Dropping an invalid
    // column or moving an ambiguous predicate must never hide an error.
    if planner::validate_select_column_references(db, select).is_err() {
        return 0;
    }

    let safe = planner::where_pushdown_safe_tables(select, select.joins.len() + 1);
    let mut predicates = Vec::new();
    if let Some(filter) = select.selection.take() {
        split_conjuncts(filter, &mut predicates);
    }
    let original = predicates.len();
    let mut candidates = Vec::new();
    for (idx, (table, sub)) in std::iter::once((&select.from[0], &mut select.derived))
        .chain(select.joins.iter_mut().map(|j| (&j.table, &mut j.derived)))
        .enumerate()
    {
        let Some(inner) = sub
            .as_mut()
            .and_then(SubQuery::as_select_mut)
            .filter(|inner| eligible(inner))
        else {
            continue;
        };
        if !table.column_aliases.is_empty() || table.name == "$nested_join_preserve" {
            continue;
        }
        let joined = if inner.joins.is_empty() {
            None
        } else {
            let Some(scope) = page::join_scope(db, inner) else {
                continue;
            };
            Some(scope)
        };
        let mut expanded = None;
        let producer = if inner
            .projection
            .iter()
            .any(|item| !matches!(item, SelectItem::Expr { .. }))
        {
            let mut bound = inner.clone();
            if planner::freeze_select_wildcards(db, &mut bound).is_err() {
                continue;
            }
            expanded.insert(bound)
        } else {
            &*inner
        };
        let Some(map) = build_alias_map(producer) else {
            continue;
        };
        if map.len() != producer.projection.len() {
            continue;
        }
        let projection = expanded.map_or_else(|| inner.projection.clone(), |s| s.projection);
        let alias = table
            .alias
            .as_ref()
            .unwrap_or(&table.name)
            .to_ascii_lowercase();
        if safe[idx] && !predicates.is_empty() {
            let mut moved = Vec::new();
            let mut blocked = false;
            predicates.retain(|expr| {
                if blocked {
                    return true;
                }
                let movable =
                    rewrite_for_pushdown(expr, &alias, &map).filter(|rewritten| match &joined {
                        Some(scope) => page::safe_filter(scope, rewritten),
                        None => can_move_filter(db, inner, rewritten),
                    });
                if let Some(rewritten) = movable {
                    moved.push(rewritten);
                    false
                } else {
                    // Only move a safe prefix through a join. A later test
                    // could suppress warnings from this residual by rejecting
                    // rows before it runs, even if that later test is safe.
                    blocked = joined.is_some();
                    true
                }
            });
            // Keep the source order and a balanced tree even for long AND lists.
            if !moved.is_empty() {
                if let Some(previous) = inner.selection.take() {
                    moved.insert(0, previous);
                }
                inner.selection = combine_conjuncts(moved);
            }
        }
        candidates.push((idx, alias, projection));
    }
    let pushed = original - predicates.len();
    select.selection = combine_conjuncts(predicates);
    if candidates.is_empty() {
        return pushed;
    }
    let mut required = Required::default();
    for item in &select.projection {
        match item {
            SelectItem::Wildcard => return pushed,
            SelectItem::QualifiedWildcard(q) => {
                required.all.insert(q.to_ascii_lowercase());
            }
            _ => {}
        }
    }
    visit::visit_select(&mut required, select);
    let single_input = select.joins.is_empty();
    for (idx, alias, mut items) in candidates {
        if required.all.contains(&alias) {
            continue;
        }
        let width = items.len();
        reduce_projection(&mut items, &alias, &required);
        if items.is_empty() || items.len() == width {
            continue;
        }
        let source = if idx == 0 {
            &mut select.derived
        } else {
            &mut select.joins[idx - 1].derived
        };
        if let Some(inner) = source.as_mut().and_then(SubQuery::as_select_mut) {
            // An expanded projection must not expose previously rejected
            // filters to the generic pushdown pass on a later visit.
            if inner
                .projection
                .iter()
                .any(|item| !matches!(item, SelectItem::Expr { .. }))
            {
                inner.pruned_join_wildcard = !inner.joins.is_empty();
                // Preserve the existing scalar flattening boundary. A join
                // consumer already rules out scalar substitution.
                inner.no_merge |= inner.joins.is_empty() || single_input;
            }
            inner.projection = items;
        }
    }
    pushed
}
