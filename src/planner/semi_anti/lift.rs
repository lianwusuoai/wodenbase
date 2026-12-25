//! Prepare a correlated EXISTS body for lifting across a query-block boundary.
//! Bind against the original scopes, before assigning any new table aliases.
use super::*;
use std::borrow::Cow;

fn sources(select: &Select) -> impl Iterator<Item = &TableRef> {
    select
        .from
        .iter()
        .chain(select.joins.iter().map(|j| &j.table))
}

fn shadows(outer: &Select, t: &TableRef) -> bool {
    outer_uses_table(outer, &t.name, t.alias.as_deref())
}

pub(super) fn contains_shadowed_exists(outer: &Select, expr: &Expr) -> bool {
    crate::parser::visit::any_expr(expr, |node| match node {
        Expr::Exists { subquery, .. } | Expr::Subquery(subquery) => {
            sources(subquery).any(|t| shadows(outer, t))
        }
        _ => false,
    })
}

/// Only the collision path needs another binding pass. A failed rewrite
/// leaves the original subquery intact for ordinary correlated evaluation.
pub(super) fn exists_body<'a>(
    db: &Database,
    outer: &Select,
    inner: &'a Select,
) -> Option<Cow<'a, Select>> {
    if !sources(inner).any(|t| shadows(outer, t)) {
        return Some(Cow::Borrowed(inner));
    }
    if outer.rls_security_context.is_some()
        || outer.rls_expression_settings.is_some()
        || outer.lock_clause.is_some()
        || outer.for_update
        || outer.joins.iter().any(|j| {
            j.lateral
                || j.condition
                    .as_ref()
                    .is_some_and(expr_has_volatile_evaluation)
        })
        || sources(outer).any(|t| t.name == "$nested_join_preserve")
        || inner.from.len() != 1
        || inner.selection.is_none()
        || !subquery_body_is_decorrelatable(inner)
        || inner.lock_clause.is_some()
        || inner.straight_join
        || inner.sql_calc_found_rows
        || inner.rls_security_context.is_some()
        || inner.rls_expression_settings.is_some()
        || !inner.query_hints.is_empty()
        || !outer.query_hints.is_empty()
        || inner
            .joins
            .iter()
            .any(|j| j.straight || j.natural || !j.using_columns.is_empty())
        || sources(inner)
            .any(|t| t.has_table_function() || t.sample.is_some() || t.system_time.is_some())
    {
        return None;
    }

    let parent = build_column_scope(db, outer, None).ok()?;
    let local = build_column_scope(db, inner, Some(&parent)).ok()?;
    if local.tables.len() != 1 + inner.joins.len() {
        return None;
    }
    validate_select_in_column_scope(db, inner, &local).ok()?;

    let mut body = inner.clone();
    let names = rename_sources(outer, &mut body)?;
    let bind = |expr: &mut Expr| bind_columns(expr, &local, &parent, &names);
    for item in &mut body.projection {
        match item {
            // Apply may evaluate the projection. Dropping an expression that
            // can warn or fail is observable even when only existence matters.
            SelectItem::Expr { expr, .. } => match expr {
                Expr::Identifier(_) | Expr::CompoundIdentifier(_) => bind(expr)?,
                Expr::Literal(_) | Expr::BoundValue(_) => {}
                _ => return None,
            },
            SelectItem::QualifiedWildcard(q) => {
                let i = local.tables.iter().position(|t| t.matches_name(q))?;
                *q = names[i].clone();
            }
            SelectItem::Wildcard => {}
        }
    }
    for condition in body.joins.iter_mut().filter_map(|j| j.condition.as_mut()) {
        bind(condition)?;
    }
    bind(body.selection.as_mut()?)?;
    let predicate = body.selection.as_ref()?;
    let column_type = |alias: Option<&str>, name: &str| {
        let alias = alias?;
        if let Some(i) = names.iter().position(|n| n.eq_ignore_ascii_case(alias)) {
            source_column_type(db, inner, &local, i, name)
        } else {
            let i = parent
                .tables
                .iter()
                .position(|t| t.visible && t.matches_name(alias))?;
            source_column_type(db, outer, &parent, i, name)
        }
    };
    for filter in
        std::iter::once(predicate).chain(body.joins.iter().filter_map(|j| j.condition.as_ref()))
    {
        if !predicate_safe_to_reorder(filter, &column_type) {
            return None;
        }
    }
    // A non-correlated EXISTS may already be evaluated once. Avoid replacing
    // that or a non-equality probe with a potentially quadratic join.
    let local_column = |expr: &Expr| match expr {
        Expr::CompoundIdentifier(parts) if parts.len() == 2 => {
            Some(names.iter().any(|n| n.eq_ignore_ascii_case(&parts[0])))
        }
        _ => None,
    };
    let keyed = expr_conjuncts(predicate).into_iter().any(|term| {
        let Expr::Binary {
            left,
            op: BinaryOp::Eq,
            right,
        } = term
        else {
            return false;
        };
        matches!((local_column(left),local_column(right)),(Some(a),Some(b)) if a != b)
    });
    keyed.then_some(Cow::Owned(body))
}

fn rename_sources(outer: &Select, body: &mut Select) -> Option<Vec<String>> {
    // Include earlier invisible semi/anti inputs, unaliased qualified tables
    // and every sibling. A generated name must never capture another source.
    let mut used = HashSet::new();
    for source in sources(body) {
        if !used.insert(source.optimizer_hint_name().to_ascii_lowercase()) {
            return None;
        }
    }
    for t in sources(outer).chain(sources(body)) {
        used.insert(t.optimizer_hint_name().to_ascii_lowercase());
        used.insert(t.name.rsplit('.').next()?.to_ascii_lowercase());
    }
    let mut next = 0usize;
    for t in body
        .from
        .iter_mut()
        .chain(body.joins.iter_mut().map(|j| &mut j.table))
    {
        if shadows(outer, t) {
            loop {
                let candidate = format!("__sj_src_{next}");
                next += 1;
                if used.insert(candidate.clone()) {
                    t.alias = Some(candidate);
                    break;
                }
            }
        }
    }
    Some(
        sources(body)
            .map(|t| t.optimizer_hint_name().to_owned())
            .collect(),
    )
}

/// Map by original relation position. In particular, a bare name belongs
/// to the nearest scope that defines it, even if both tables have that column.
fn bind_columns(
    expr: &mut Expr,
    local: &ColumnScope<'_>,
    parent: &ColumnScope<'_>,
    names: &[String],
) -> Option<()> {
    if !expr_is_deterministic(expr) || has_aggregate_expr(expr) {
        return None;
    }
    crate::parser::visit::try_rewrite_value_expr(expr, |node| {
        let (qualifier, column) = match node {
            Expr::Identifier(name) => (None, name.as_str()),
            Expr::CompoundIdentifier(parts) => match parts.as_slice() {
                [q, name] => (Some(q.as_str()), name.as_str()),
                // Do not erase database qualification or guess its scope.
                _ => return Err(()),
            },
            Expr::Default(_)
            | Expr::DefaultQualified(_)
            | Expr::GroupKeyRef { .. }
            | Expr::Grouping(_) => return Err(()),
            _ => return Ok(true),
        };
        let mut owners =
            local.tables.iter().enumerate().filter(|(_, t)| {
                qualifier.is_none_or(|q| t.matches_name(q)) && t.has_column(column)
            });
        let owner = if let Some((i, _)) = owners.next() {
            if owners.next().is_some() {
                return Err(());
            }
            names[i].clone()
        } else {
            // A name hidden by a local qualifier, an ambiguous reference
            // or a reference to a more distant ancestor stays on Apply.
            if qualifier.is_some_and(|q| local.matching_tables(q).next().is_some()) {
                return Err(());
            }
            let mut matches = parent.tables.iter().filter(|t| {
                t.visible && qualifier.is_none_or(|q| t.matches_name(q)) && t.has_column(column)
            });
            let t = matches.next().ok_or(())?;
            if matches.next().is_some() {
                return Err(());
            }
            t.alias
                .as_deref()
                .unwrap_or_else(|| t.name.rsplit('.').next().unwrap_or(&t.name))
                .to_owned()
        };
        *node = Expr::CompoundIdentifier(vec![owner, column.to_owned()]);
        Ok(false)
    })
    .ok()
}

/// Resolve only referenced slots. A derived name (including an explicit
/// column alias list) identifies a position, not a base catalog table.
fn source_column_type(
    db: &Database,
    block: &Select,
    scope: &ColumnScope<'_>,
    index: usize,
    name: &str,
) -> Option<ColumnType> {
    let table = scope.tables.get(index)?;
    if let Some(schema) = &table.base_schema {
        return Some(schema.live_column(name)?.data_type.column_type());
    }
    let slot = table
        .columns()
        .iter()
        .position(|c| c.eq_ignore_ascii_case(name))?;
    let (source, derived) = if index == 0 {
        (block.from.first()?, block.derived.as_ref())
    } else {
        let join = block.joins.get(index - 1)?;
        (&join.table, join.derived.as_ref())
    };
    if let Some(derived) = derived {
        // Do not recursively plan a join or nested query for this proof.
        let select = derived.as_select()?;
        if select.derived.is_some()
            || !select.joins.is_empty()
            || select.from.len() != 1
            || select.from[0].has_table_function()
            || crate::parser::visit::select_body_contains_subquery(select)
        {
            return None;
        }
        let columns = crate::engine::executor::select::describe_select_columns(db, select).ok()?;
        return Some(columns.get(slot)?.column_type);
    }
    let cte = crate::engine::executor::cte::lookup_cte(&source.name)?;
    Some(cte.columns.get(slot)?.column_type)
}
