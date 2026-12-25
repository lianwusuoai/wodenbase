//! Necessary conditions for statement-clock date differences. The clock
//! remains an expression in the plan, including on prepared-plan cache hits.
use super::*;

pub(crate) struct DateComparison<'a> {
    pub column: &'a Expr,
    pub clock: &'a Expr,
    pub clock_first: bool,
    pub op: BinaryOp,
    pub bound: &'a Expr,
}

fn calendar_clock(expr: &Expr) -> bool {
    if matches!(expr, Expr::BoundValue(Value::Date(_) | Value::DateTime(_))) {
        return true;
    }
    let Expr::Function {
        name,
        args,
        distinct: false,
    } = expr
    else {
        return false;
    };
    let date = ["CURDATE", "CURRENT_DATE", "UTC_DATE"]
        .iter()
        .any(|n| name.eq_ignore_ascii_case(n));
    if date {
        return args.is_empty();
    }
    [
        "NOW",
        "CURRENT_TIMESTAMP",
        "LOCALTIMESTAMP",
        "LOCALTIME",
        "UTC_TIMESTAMP",
    ]
    .iter()
    .any(|n| name.eq_ignore_ascii_case(n))
        && matches!(args.as_slice(), [] | [Expr::Literal(Literal::Int(0..=6))])
}

pub(crate) fn comparison_shape<'a>(
    left: &'a Expr,
    op: BinaryOp,
    right: &'a Expr,
) -> Option<DateComparison<'a>> {
    if !matches!(
        op,
        BinaryOp::Eq
            | BinaryOp::NotEq
            | BinaryOp::Gt
            | BinaryOp::GtEq
            | BinaryOp::Lt
            | BinaryOp::LtEq
    ) {
        return None;
    }
    let (expr, op, bound) = if matches!(left, Expr::Function { .. }) {
        (left, op, right)
    } else {
        (right, crate::engine::expr::flip_cmp(op), left)
    };
    let Expr::Function {
        name,
        args,
        distinct: false,
    } = expr
    else {
        return None;
    };
    if !name.eq_ignore_ascii_case("DATEDIFF") {
        return None;
    }
    let [a, b] = args.as_slice() else { return None };
    let clock_first = calendar_clock(a);
    let (clock, column) = if clock_first {
        (a, b)
    } else if calendar_clock(b) {
        (b, a)
    } else {
        return None;
    };
    if !matches!(column, Expr::Identifier(_) | Expr::CompoundIdentifier(_)) {
        return None;
    }
    Some(DateComparison {
        column,
        clock,
        clock_first,
        op,
        bound,
    })
}

pub(crate) fn comparison<'a>(
    left: &'a Expr,
    op: BinaryOp,
    right: &'a Expr,
) -> Option<DateComparison<'a>> {
    let test = comparison_shape(left, op, right)?;
    match test.bound {
        Expr::Literal(Literal::Int(_) | Literal::UInt(_))
        | Expr::BoundValue(Value::Int(_) | Value::UInt(_)) => (),
        Expr::Placeholder(i)
            if crate::engine::params::with_current_param(*i, |v| {
                matches!(v, Some(Value::Int(_) | Value::UInt(_)))
            }) =>
        {
            ()
        }
        _ => return None,
    }
    Some(test)
}

// Preserve the original residual for diagnostics and final truth. In
// particular a zero date must reach the original evaluation site, where a
// later join may discard or duplicate it. Never apply this to a nullable
// side of an outer join, or move a test across another volatile expression.
pub(super) fn prefilter(
    db: &Database,
    select: &Select,
    tables: &[PlanTable],
    residuals: &[Expr],
    base: &mut [Option<Expr>],
) {
    if select.joins.is_empty() || select.for_update || select.lock_clause.is_some() {
        return;
    }
    let [predicate] = residuals else { return };
    let Expr::Binary { left, op, right } = predicate else {
        return;
    };
    let Some(test) = comparison(left, *op, right) else {
        return;
    };
    if select.joins.iter().any(|j| {
        j.lateral
            || j.condition.as_ref().is_some_and(|on| {
                crate::parser::visit::any_expr(on, |expr| match expr {
                    Expr::Binary { op, .. } => {
                        !matches!(op, BinaryOp::And | BinaryOp::Or)
                            && !crate::parser::boolean::is_comparison!(*op)
                    }
                    Expr::CompoundIdentifier(_)
                    | Expr::Identifier(_)
                    | Expr::Literal(_)
                    | Expr::BoundValue(_)
                    | Expr::Placeholder(_) => false,
                    _ => true,
                })
            })
    }) {
        return;
    }
    let Some(name) = expr_column_name(test.column) else {
        return;
    };
    let mut owners = tables
        .iter()
        .enumerate()
        .filter(|(_, t)| expr_can_resolve_in_table(db, test.column, t));
    let Some((index, table)) = owners.next() else {
        return;
    };
    if owners.next().is_some()
        || !where_pushdown_safe_tables(select, tables.len())[index]
        || table.schema.row_security.enabled
    {
        return;
    }
    let Some(col) = table.schema.live_column(name) else {
        return;
    };
    if !matches!(
        col.data_type,
        DataTypeKind::Date | DataTypeKind::DateTime { .. }
    ) {
        return;
    }
    let guard = Expr::Function {
        name: CALENDAR_EXCEPTION.into(),
        args: vec![test.column.clone()],
        distinct: false,
    };
    add_base_predicate(
        base,
        index,
        Expr::Binary {
            left: Box::new(guard),
            op: BinaryOp::Or,
            right: Box::new(predicate.clone()),
        },
    );
}

// Calendar-invalid dates and the zero sentinel are represented in the
// same typed lane as ordinary dates. SQL comparison orders tagged dates by
// their components, so a comparison with a sentinel cannot identify them.
pub(crate) const CALENDAR_EXCEPTION: &str = "__WB_CALENDAR_EXCEPTION";
pub(crate) fn calendar_day(value: &Value) -> Option<i64> {
    match value {
        Value::Date(days)
            if *days != crate::types::ZERO_DATE
                && crate::types::decode_tagged_date(*days).is_none() =>
        {
            Some(i64::from(*days))
        }
        Value::DateTime(micros) if crate::types::datetime_micros_in_calendar_range(*micros) => {
            Some(micros.div_euclid(86_400_000_000))
        }
        _ => None,
    }
}

pub(crate) fn guarded_comparison<'a>(
    guard: &Expr,
    predicate: &'a Expr,
) -> Option<DateComparison<'a>> {
    let Expr::Function {
        name,
        args,
        distinct: false,
    } = guard
    else {
        return None;
    };
    if name != CALENDAR_EXCEPTION {
        return None;
    }
    let Expr::Binary { left, op, right } = predicate else {
        return None;
    };
    let test = comparison(left, *op, right)?;
    matches!(args.as_slice(), [col] if col==test.column).then_some(test)
}

// The index lookup plan belongs to one stream, unlike the cached
// PhysicalPlan. Resolve the statement clock here so all probe chunks and
// workers use one session-zone conversion and one frozen instant.
pub(crate) fn bind_probe_clock(residual: &mut Expr) {
    crate::parser::visit::rewrite_value_expr(residual, |expr| {
        let Expr::Binary {
            op: BinaryOp::Or,
            left,
            right,
        } = expr
        else {
            return true;
        };
        if guarded_comparison(left, right).is_none() {
            return true;
        }
        crate::parser::visit::rewrite_value_expr(right, |child| {
            if matches!(child, Expr::Function { .. }) && calendar_clock(child) {
                if let Ok(value @ (Value::Date(_) | Value::DateTime(_))) =
                    crate::engine::expr::eval_const(child)
                {
                    *child = Expr::BoundValue(value);
                }
                return false;
            }
            true
        });
        false
    });
}
