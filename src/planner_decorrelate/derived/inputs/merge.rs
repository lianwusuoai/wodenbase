//! Merge identity projections into an ordinary join block after name binding.
//! Preserve the original null-extension boundary and all parameter positions.
use super::*;
use crate::engine::executor::select::validate_single_base_select_exprs;
use crate::parser::{boolean::collect_expr_conjuncts, MergedOutput, TableRef};
use crate::storage::{DataTypeKind, TableSchema};
use std::sync::Arc;

fn ordinary(s: &Select) -> bool {
    page::ordinary_block(s)
        && !s.inlined_cte
        && s.merged_output.is_none()
        && s.group_by.is_empty()
        && s.joins
            .iter()
            .all(|j| matches!(j.join_type, JoinType::Inner | JoinType::Left))
}

// Keep the whitelist small: in particular no assignment, stored function,
// arithmetic, cast, aggregate, window or nested scope can be discarded.
fn scalar(e: &Expr, filter: bool) -> bool {
    !visit::any_expr(e, |node| !match node {
        Expr::CompoundIdentifier(parts) => parts.len() == 2,
        Expr::Identifier(_) => filter,
        Expr::Literal(_)
        | Expr::Placeholder(_)
        | Expr::BoundValue(_)
        | Expr::IsNull(_)
        | Expr::IsNotNull(_)
        | Expr::Case { .. } => true,
        Expr::Binary { op, .. } => matches!(
            op,
            BinaryOp::And
                | BinaryOp::Or
                | BinaryOp::Eq
                | BinaryOp::NotEq
                | BinaryOp::Lt
                | BinaryOp::LtEq
                | BinaryOp::Gt
                | BinaryOp::GtEq
        ),
        Expr::Function {
            name,
            args,
            distinct: false,
        } => match name.to_ascii_uppercase().as_str() {
            "IF" => args.len() == 3,
            "INSTR" => args.len() == 2,
            "DATE_FORMAT" | "STR_TO_DATE" => filter && args.len() == 2,
            _ => false,
        },
        _ => false,
    })
}

fn count_input(s: &Select) -> Option<&Select> {
    let [SelectItem::Expr {
        expr:
            Expr::Function {
                name,
                args,
                distinct: false,
            },
        ..
    }] = s.projection.as_slice()
    else {
        return None;
    };
    if !name.eq_ignore_ascii_case("count")
        || !matches!(
            args.as_slice(),
            [Expr::Wildcard | Expr::Literal(_) | Expr::Placeholder(_) | Expr::BoundValue(_)]
        )
        || !s.joins.is_empty()
        || s.selection.is_some()
        || !s.order_by.is_empty()
        || s.limit.is_some()
        || s.offset.is_some()
    {
        return None;
    }
    let inner = s.derived.as_ref()?.as_select()?;
    if !ordinary(inner)
        || inner.limit.is_some()
        || inner.offset.is_some()
        || !inner
            .order_by
            .iter()
            .all(|o| page::field(&o.expr).is_some())
        || !inner
            .projection
            .iter()
            .all(|p| matches!(p, SelectItem::Expr{expr,..} if scalar(expr,false)))
    {
        return None;
    }
    Some(inner)
}

fn qualify(expr: &mut Expr, owner: &str) {
    match expr {
        Expr::Identifier(name) => {
            *expr = Expr::CompoundIdentifier(vec![owner.into(), std::mem::take(name)])
        }
        Expr::CompoundIdentifier(parts) => parts[0] = owner.into(),
        _ => visit::for_each_expr_child_mut(expr, |child| qualify(child, owner)),
    }
}

fn append(target: &mut Option<Expr>, predicate: Expr) {
    *target = Some(match target.take() {
        Some(left) => Expr::Binary {
            left: Box::new(left),
            op: BinaryOp::And,
            right: Box::new(predicate),
        },
        None => predicate,
    });
}

fn merge_source(
    db: &Database,
    table: &mut TableRef,
    query: &mut Option<SubQuery>,
    predicate: &mut Option<Expr>,
    projection: &mut [SelectItem],
    outputs: &mut Vec<MergedOutput>,
) -> Option<()> {
    let Some(q) = query else { return Some(()) };
    let s = q.as_select()?;
    if !ordinary(s)
        || !s.joins.is_empty()
        || s.derived.is_some()
        || !s.order_by.is_empty()
        || s.limit.is_some()
        || s.offset.is_some()
        || s.selection.as_ref().is_some_and(|e| !scalar(e, true))
        || planner::validate_select_column_references(db, s).is_err()
        || validate_single_base_select_exprs(db, s).is_err()
    {
        return None;
    }
    let base = &s.from[0];
    let schema = grouped::schema(db, base)?;
    let owner = table.alias.as_ref()?;
    let mut names = HashMap::new();
    let star = matches!(s.projection.as_slice(), [SelectItem::Wildcard])
        || matches!(s.projection.as_slice(), [SelectItem::QualifiedWildcard(t)] if t.eq_ignore_ascii_case(base.optimizer_hint_name()));
    if !star {
        for item in &s.projection {
            let SelectItem::Expr { expr, alias } = item else {
                return None;
            };
            let name = planner::expr_column_name(expr)?;
            if direct_column_name(expr).is_none()
                || alias.as_ref().is_some_and(|a| a != name)
                || names.insert(name.to_ascii_lowercase(), name).is_some()
            {
                return None;
            }
        }
    }
    let mut slots = Vec::new();
    for (index, item) in projection.iter_mut().enumerate() {
        if let SelectItem::Expr {
            expr: Expr::CompoundIdentifier(parts),
            alias,
        } = item
        {
            if parts[0].eq_ignore_ascii_case(owner) {
                // A wildcard publishes catalog spelling. An explicit projection
                // publishes the spelling of its own column reference.
                let name = if star {
                    schema.live_column(&parts[1])?.name.as_str()
                } else {
                    *names.get(&parts[1].to_ascii_lowercase())?
                };
                alias.get_or_insert_with(|| name.to_owned());
                slots.push((index, Arc::from(name)));
            }
        }
    }
    if !slots.is_empty() {
        outputs.push(MergedOutput {
            table: owner.clone(),
            inner_table: Some(base.optimizer_hint_name().to_owned()),
            publish: true,
            slots,
        });
    }
    if let Some(mut filter) = s.selection.clone() {
        qualify(&mut filter, owner);
        append(predicate, filter);
    }
    table.name.clone_from(&base.name);
    *query = None;
    Some(())
}

fn local(s: &Select) -> bool {
    struct Qualified(bool);
    impl visit::AstVisitor for Qualified {
        fn walk_query_children(&self, _: &SubQuery) -> bool {
            false
        }
        fn enter_expr(&mut self, e: &Expr) {
            self.0 &= match e {
                Expr::CompoundIdentifier(parts) => parts.len() == 2,
                Expr::Identifier(_)
                | Expr::Default(_)
                | Expr::DefaultQualified(_)
                | Expr::WindowFunction { .. }
                | Expr::UserVariable(_)
                | Expr::SystemVariable { .. } => false,
                // Inspect each function independently. A statement clock
                // is stable across the merged block, even in a nested call.
                Expr::Function { name, .. } => {
                    !crate::parser::is_aggregate_function(name)
                        && (name.eq_ignore_ascii_case("NOW")
                            || name.eq_ignore_ascii_case("CURRENT_TIMESTAMP")
                            || planner::expr_is_deterministic(&Expr::Function {
                                name: name.clone(),
                                args: Vec::new(),
                                distinct: false,
                            }))
                }
                _ => true,
            }
        }
    }
    let mut check = Qualified(true);
    visit::visit_select(&mut check, s);
    check.0
        && s.projection
            .iter()
            .all(|p| matches!(p, SelectItem::Expr { .. }))
}

// Discard a computed COUNT input only when its comparisons do not
// depend on string-to-number conversion. Resolve against the merged
// sources so that a derived qualifier still identifies its original type.
fn disposable(db: &Database, flat: &Select, items: &[SelectItem]) -> bool {
    use crate::storage::ParamTarget;
    let domain = |e: &Expr| -> Option<ParamTarget> {
        if let Some((owner, name)) = page::field(e) {
            let t = flat
                .from
                .iter()
                .chain(flat.joins.iter().map(|j| &j.table))
                .find(|t| t.optimizer_hint_name().eq_ignore_ascii_case(&owner))?;
            let schema = grouped::schema(db, t)?;
            let col = schema.live_column(&name)?;
            return if col.data_type.is_integer() {
                Some(ParamTarget::Int)
            } else if matches!(
                col.data_type,
                DataTypeKind::VarChar { .. } | DataTypeKind::Char { .. }
            ) {
                Some(ParamTarget::String)
            } else {
                None
            };
        }
        if matches!(e,Expr::Function{name,..} if name.eq_ignore_ascii_case("instr")) {
            return Some(ParamTarget::Int);
        }
        page::literal(e)
    };
    let condition = |e: &Expr| {
        matches!(
            e,
            Expr::Binary { .. } | Expr::IsNull(_) | Expr::IsNotNull(_)
        )
    };
    let mut names = HashSet::new();
    items.iter().all(|p| {
        let SelectItem::Expr { expr, .. } = p else {
            return false;
        };
        output_name(p).is_some_and(|name| names.insert(name))
            && !visit::any_expr(expr, |e| match e {
                Expr::Binary {
                    op: BinaryOp::And | BinaryOp::Or,
                    left,
                    right,
                } => !condition(left) || !condition(right),
                Expr::Binary { left, right, .. } => {
                    domain(left).is_none_or(|a| Some(a) != domain(right))
                }
                Expr::Function { name, args, .. } if name.eq_ignore_ascii_case("instr") => {
                    args.iter().any(|a| domain(a) != Some(ParamTarget::String))
                }
                Expr::Function { args, .. } => !args.first().is_some_and(condition),
                Expr::Case {
                    operand,
                    conditions,
                    ..
                } => operand.is_some() || !conditions.iter().all(condition),
                _ => false,
            })
    })
}

/// Cheap structural gate only. The executable template must still pass
/// normal binding and prove that every producer became a base relation.
pub(crate) fn join_merge_candidate(stmt: &Select) -> bool {
    if !ordinary(stmt) {
        return false;
    }
    let source = count_input(stmt).unwrap_or(stmt);
    !source.joins.is_empty() && local(source)
}

pub(crate) fn merged_base_join(db: &Database, stmt: &Select) -> bool {
    !stmt.joins.is_empty()
        && stmt.derived.is_none()
        && stmt.joins.iter().all(|join| join.derived.is_none())
        && stmt
            .from
            .iter()
            .chain(stmt.joins.iter().map(|join| &join.table))
            .all(|table| grouped::schema(db, table).is_some())
}

pub(crate) fn merge_join_inputs(db: &Database, stmt: &mut Select) {
    if (stmt.derived.is_none() && !stmt.joins.iter().any(|j| j.derived.is_some()))
        || !ordinary(stmt)
    {
        return;
    }
    let count = count_input(stmt);
    let source = count.unwrap_or(stmt);
    if source.joins.is_empty()
        || !local(source)
        || (count.is_some() && planner::validate_select_column_references(db, source).is_err())
    {
        return;
    }
    let mut flat = source.clone();
    if count.is_some() {
        flat.projection.clone_from(&stmt.projection);
        flat.order_by.clear();
    }
    let mut outputs = Vec::new();
    if merge_source(
        db,
        &mut flat.from[0],
        &mut flat.derived,
        &mut flat.selection,
        &mut flat.projection,
        &mut outputs,
    )
    .is_none()
    {
        return;
    }
    flat.table = Some(flat.from[0].name.clone());
    for join in &mut flat.joins {
        if merge_source(
            db,
            &mut join.table,
            &mut join.derived,
            &mut join.condition,
            &mut flat.projection,
            &mut outputs,
        )
        .is_none()
        {
            return;
        }
    }
    if count.is_some()
        && (!disposable(db, &flat, &source.projection)
            || validate_single_base_select_exprs(db, &flat).is_err())
    {
        return;
    }
    if !outputs.is_empty() {
        flat.merged_output = Some(outputs.into());
    }
    propagate(db, &mut flat);
    *stmt = flat;
}

// Only propagate driver constraints forward through ordinary equality.
// On LEFT JOIN the inferred predicate belongs to ON, never WHERE.
fn propagate(db: &Database, s: &mut Select) {
    let Some(filter) = &s.selection else { return };
    let mut terms = Vec::new();
    collect_expr_conjuncts(filter, &mut terms);
    let mut known = HashMap::new();
    for e in terms {
        if let Expr::Binary {
            left,
            op: BinaryOp::Eq,
            right,
        } = e
        {
            for (key, v) in [(left, right), (right, left)] {
                if let Some(field) = page::field(key) {
                    if field
                        .0
                        .eq_ignore_ascii_case(s.from[0].optimizer_hint_name())
                        && matches!(
                            **v,
                            Expr::Literal(_) | Expr::Placeholder(_) | Expr::BoundValue(_)
                        )
                    {
                        known.insert(field, v.as_ref());
                    }
                }
            }
        }
    }
    if known.is_empty() {
        return;
    }
    let mut scope = HashMap::new();
    for t in s.from.iter().chain(s.joins.iter().map(|j| &j.table)) {
        let Some(schema) = grouped::schema(db, t) else {
            return;
        };
        scope.insert(t.optimizer_hint_name().to_ascii_lowercase(), schema);
    }
    for j in &mut s.joins {
        let Some(on) = &j.condition else { continue };
        let mut terms = Vec::new();
        collect_expr_conjuncts(on, &mut terms);
        let mut extra = Vec::new();
        for e in terms {
            if let Expr::Binary {
                left,
                op: BinaryOp::Eq,
                right,
            } = e
            {
                for (a, b) in [(left, right), (right, left)] {
                    let (Some(x), Some(y)) = (page::field(a), page::field(b)) else {
                        continue;
                    };
                    if !y.0.eq_ignore_ascii_case(j.table.optimizer_hint_name())
                        || known.contains_key(&y)
                    {
                        continue;
                    }
                    let Some(&v) = known.get(&x) else { continue };
                    if compatible(&scope, &x, &y) {
                        known.insert(y, v);
                        extra.push(Expr::Binary {
                            left: b.clone(),
                            op: BinaryOp::Eq,
                            right: Box::new(v.clone()),
                        });
                    }
                }
            }
        }
        for e in extra {
            append(&mut j.condition, e);
        }
    }
}

type Field = (String, String);
fn compatible(scope: &HashMap<String, Arc<TableSchema>>, a: &Field, b: &Field) -> bool {
    let col = |f: &Field| {
        let t = scope.get(&f.0)?;
        let c = t.live_column(&f.1)?;
        Some((
            &c.data_type,
            c.unsigned,
            c.collation.as_ref().unwrap_or(&t.collation),
        ))
    };
    matches!((col(a),col(b)),(Some(l),Some(r)) if l==r &&
        (l.0.is_integer() || matches!(l.0,DataTypeKind::VarChar{..}|DataTypeKind::Char{..})))
}

pub(crate) fn can_skip_producer(db: &Database, s: &Select) -> bool {
    if !page::ordinary_block(s)
        || s.derived.is_some()
        || s.limit.is_some()
        || s.offset.is_some()
        || !s.order_by.is_empty()
        || s.inlined_cte
        || !s.group_by.iter().all(|e| direct_column_name(e).is_some())
    {
        return false;
    }
    let Some(schema) = grouped::schema(db, &s.from[0]) else {
        return false;
    };
    if !s.joins.is_empty() {
        // Do not hide a snapshot/definition error, a bad alias or a
        // warning-producing computed expression behind an empty driver.
        return schema.primary_definition_scn == 0
            && s.group_by.is_empty()
            && s.joins.iter().all(|j| {
                matches!(
                    j.join_type,
                    JoinType::Inner | JoinType::Left | JoinType::Cross
                ) && (if let Some(sub) = &j.derived {
                    sub.as_select()
                        .is_some_and(|q| q.joins.is_empty() && can_skip_producer(db, q))
                } else {
                    grouped::schema(db, &j.table).is_some_and(|t| t.primary_definition_scn == 0)
                })
            })
            && s.projection.iter().all(|p| match p {
                SelectItem::Expr { expr, .. } => direct_column_name(expr).is_some(),
                SelectItem::Wildcard | SelectItem::QualifiedWildcard(_) => true,
            })
            && page::join_scope(db, s).is_some()
            && planner::validate_select_column_references(db, s).is_ok();
    }
    schema.primary_definition_scn == 0
        && grouped::safe_selection(s, &schema)
        && s.projection.iter().all(|p| {
            matches!(p, SelectItem::Wildcard | SelectItem::QualifiedWildcard(_))
                || grouped::simple_output(p, &schema)
        })
}
