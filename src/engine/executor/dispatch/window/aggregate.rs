//! Scalar window aggregates with statically dispatched row updates.
use super::{
    eval_expr_against_columns, expr_column_position, frame_position_excluded, WindowFrameRange,
};
use crate::engine::executor::select::aggregate::{
    accumulate_numeric_state, finalize_avg_value, numeric_state_to_value, NumericAggState,
};
use crate::engine::executor::vec::window::WindowFn;
use crate::engine::expr::compare_values;
use crate::parser::Expr;
use crate::storage::error;
use crate::types::{Column, QueryError, Value};

pub(super) trait WindowAggregate: Default {
    const COUNT_STAR: bool = false;
    const FLOAT_SLIDE: Option<WindowFn> = None;
    fn update(&mut self, value: Value) -> Result<(), QueryError>;
    fn value(&self) -> Value;
    fn finish(self) -> Value {
        self.value()
    }
}

pub(super) fn prefix_values<A: WindowAggregate>(
    values: impl IntoIterator<Item = Value>,
) -> Result<Vec<Value>, QueryError> {
    let values = values.into_iter();
    let mut result = Vec::with_capacity(values.size_hint().0);
    let mut state = A::default();
    for (position, value) in values.enumerate() {
        if position % 256 == 0 {
            crate::engine::cancel::check_cancelled()?;
        }
        state.update(value)?;
        result.push(state.value());
    }
    Ok(result)
}

#[derive(Default)]
pub(super) struct Count<const STAR: bool>(u64);
impl<const STAR: bool> WindowAggregate for Count<STAR> {
    const COUNT_STAR: bool = STAR;
    #[inline]
    fn update(&mut self, value: Value) -> Result<(), QueryError> {
        if STAR || !matches!(value, Value::Null) {
            self.0 += 1;
        }
        Ok(())
    }
    fn value(&self) -> Value {
        Value::Int(self.0 as i64)
    }
}

#[derive(Default)]
pub(super) struct Numeric<const AVERAGE: bool> {
    state: NumericAggState,
    count: u64,
}
impl<const AVERAGE: bool> WindowAggregate for Numeric<AVERAGE> {
    const FLOAT_SLIDE: Option<WindowFn> = Some(if AVERAGE {
        WindowFn::Avg
    } else {
        WindowFn::Sum
    });
    #[inline]
    fn update(&mut self, value: Value) -> Result<(), QueryError> {
        if !matches!(value, Value::Null) {
            accumulate_numeric_state(&mut self.state, &value)?;
            self.count += 1;
        }
        Ok(())
    }
    fn value(&self) -> Value {
        if AVERAGE {
            finalize_avg_value(&self.state, self.count)
        } else {
            numeric_state_to_value(&self.state)
        }
    }
}

#[derive(Default)]
pub(super) struct Extremum<const MAXIMUM: bool>(Option<Value>);
impl<const MAXIMUM: bool> WindowAggregate for Extremum<MAXIMUM> {
    #[inline]
    fn update(&mut self, value: Value) -> Result<(), QueryError> {
        if !matches!(value, Value::Null)
            && self.0.as_ref().is_none_or(|previous| {
                let order = compare_values(&value, previous).unwrap_or(std::cmp::Ordering::Equal);
                if MAXIMUM {
                    order.is_gt()
                } else {
                    order.is_lt()
                }
            })
        {
            self.0 = Some(value);
        }
        Ok(())
    }
    fn value(&self) -> Value {
        self.0.clone().unwrap_or(Value::Null)
    }
    fn finish(self) -> Value {
        self.0.unwrap_or(Value::Null)
    }
}

/// Bind identifier lookup once; retain the expression evaluator for other
/// expressions and malformed rows so their diagnostics remain unchanged.
struct Argument<'a> {
    expr: &'a Expr,
    columns: &'a [Column],
    position: Option<usize>,
}
impl<'a> Argument<'a> {
    fn new(expr: &'a Expr, columns: &'a [Column]) -> Self {
        Self {
            expr,
            columns,
            position: expr_column_position(expr, columns),
        }
    }
    #[inline]
    fn value(&self, row: &[Value]) -> Result<Value, QueryError> {
        if let Some(value) = self.position.and_then(|position| row.get(position)) {
            Ok(value.clone())
        } else {
            eval_expr_against_columns(self.expr, self.columns, row)
        }
    }
}

/// Row access and frame traversal are independent of the aggregate operation.
/// Each method is monomorphized; no enum or virtual call enters the row loop.
pub(super) struct PartitionInput<'a> {
    pub(super) partition: &'a [usize],
    pub(super) columns: &'a [Column],
    pub(super) rows: &'a [Vec<Value>],
}
// Only expressions with no side effects, string conversion, floating
// arithmetic or division can be evaluated once per participating row.
fn exact_argument(expr: &Expr, columns: &[Column]) -> bool {
    use crate::parser::{BinaryOp, Literal};
    use crate::types::ColumnType;
    match expr {
        Expr::Identifier(_) | Expr::CompoundIdentifier(_) => expr_column_position(expr, columns)
            .and_then(|i| columns.get(i))
            .is_some_and(|col| {
                matches!(
                    col.column_type,
                    ColumnType::Tiny
                        | ColumnType::Short
                        | ColumnType::MediumInt
                        | ColumnType::Long
                        | ColumnType::LongLong
                        | ColumnType::Decimal { .. }
                )
            }),
        Expr::Literal(Literal::Null | Literal::Int(_) | Literal::UInt(_)) => true,
        Expr::Placeholder(i) => crate::engine::params::with_current_param(*i, |v| {
            matches!(v, Some(Value::Null | Value::Int(_) | Value::UInt(_)))
        }),
        Expr::Binary {
            left,
            op: BinaryOp::Add | BinaryOp::Sub | BinaryOp::Mul,
            right,
        } => exact_argument(left, columns) && exact_argument(right, columns),
        _ => false,
    }
}

/// Only nonempty, contiguous frames with nondecreasing bounds can
/// reuse a running state without reintroducing an already removed row.
pub(super) fn can_slide(ranges: &[WindowFrameRange]) -> bool {
    let mut previous = (0, 0);
    for frame in ranges {
        if frame.start > frame.end {
            continue;
        }
        if frame.start < previous.0
            || frame.end < previous.1
            || !matches!(frame.exclusion, super::WindowFrameExclusion::NoOthers)
        {
            return false;
        }
        previous = (frame.start, frame.end);
    }
    true
}

impl PartitionInput<'_> {
    pub(super) fn try_sliding(
        &self,
        name: &str,
        arg: &Expr,
        ranges: &[WindowFrameRange],
        result: &mut [Value],
    ) -> Result<bool, QueryError> {
        use crate::engine::executor::select::aggregate::exact_decimal_parts;
        use crate::engine::executor::{mem_budget, vec::window};
        let Some(func) = super::map_window_name_to_vec(name) else {
            return Ok(false);
        };
        let float = matches!(func, WindowFn::Sum | WindowFn::Avg)
            && !crate::engine::expr::windowing_use_high_precision()
            && expr_column_position(arg, self.columns)
                .and_then(|pos| self.columns.get(pos))
                .is_some_and(|col| {
                    matches!(
                        col.column_type,
                        crate::types::ColumnType::Float | crate::types::ColumnType::Double
                    )
                });
        if !(float || exact_argument(arg, self.columns)) || !can_slide(ranges) {
            return Ok(false);
        }
        let mut charge = mem_budget::ScopedCharge::new(0);
        let bytes = self
            .partition
            .len()
            .saturating_mul(2 * std::mem::size_of::<Value>() + 2 * std::mem::size_of::<usize>());
        if !charge.add_within(bytes, charge.remaining()) {
            return Ok(false);
        }
        let mut values = vec![Value::Null; self.partition.len()];
        let argument = Argument::new(arg, self.columns);
        let mut scale = None;
        let mut next = 0;
        // Visit the union of the frames in first-use order. Rows skipped by
        // both bounds must not produce e.g. an arithmetic overflow.
        for frame in ranges {
            if frame.start > frame.end {
                continue;
            }
            next = next.max(frame.start);
            while next <= frame.end {
                if next % 256 == 0 {
                    crate::engine::cancel::check_cancelled()?;
                }
                let value = argument.value(&self.rows[self.partition[next]])?;
                if float {
                    if !matches!(value, Value::Null | Value::Float(_) | Value::Double(_)) {
                        return Ok(false);
                    }
                } else if !matches!(value, Value::Null) {
                    if !matches!(
                        value,
                        Value::Int(_) | Value::UInt(_) | Value::DecimalCompact(..)
                    ) {
                        return Ok(false);
                    }
                    let Some((_, s)) = exact_decimal_parts(&value) else {
                        return Ok(false);
                    };
                    if *scale.get_or_insert(s) != s {
                        return Ok(false);
                    }
                }
                values[next] = value;
                next += 1;
            }
        }
        let out = window::sliding_aggregate(func, &values, |i| (ranges[i].start, ranges[i].end))?;
        for (&index, value) in self.partition.iter().zip(out) {
            result[index] = value;
        }
        Ok(true)
    }

    pub(super) fn whole<A: WindowAggregate>(&self, arg: &Expr) -> Result<Value, QueryError> {
        let mut state = A::default();
        let argument = Argument::new(arg, self.columns);
        for (pos, &row_idx) in self.partition.iter().enumerate() {
            if pos % 256 == 0 {
                crate::engine::cancel::check_cancelled()?;
            }
            state.update(argument.value(&self.rows[row_idx])?)?;
        }
        Ok(state.finish())
    }

    pub(super) fn prefix<A: WindowAggregate>(
        &self,
        args: &[Expr],
        ranges: &[WindowFrameRange],
        result: &mut [Value],
    ) -> Result<(), QueryError> {
        let mut state = A::default();
        let argument = args.first().map(|arg| Argument::new(arg, self.columns));
        let mut next = 0;
        for (pos, &row_idx) in self.partition.iter().enumerate() {
            if pos % 256 == 0 {
                crate::engine::cancel::check_cancelled()?;
            }
            while next <= ranges[pos].end {
                if next % 256 == 0 {
                    crate::engine::cancel::check_cancelled()?;
                }
                let value = if A::COUNT_STAR {
                    Value::Int(1)
                } else {
                    let argument = argument.as_ref().ok_or_else(|| {
                        error(
                            crate::error::catalog::ER_WRONG_ARGUMENTS,
                            "window aggregate requires an argument",
                        )
                    })?;
                    argument.value(&self.rows[self.partition[next]])?
                };
                state.update(value)?;
                next += 1;
            }
            result[row_idx] = state.value();
        }
        Ok(())
    }

    pub(super) fn frames<A: WindowAggregate>(
        &self,
        arg: Option<&Expr>,
        ranges: &[WindowFrameRange],
        result: &mut [Value],
    ) -> Result<(), QueryError> {
        let argument = arg.map(|arg| Argument::new(arg, self.columns));
        for (pos, &row_idx) in self.partition.iter().enumerate() {
            if pos % 256 == 0 {
                crate::engine::cancel::check_cancelled()?;
            }
            let range = ranges[pos];
            if A::COUNT_STAR {
                result[row_idx] = Value::Int(range.included_len() as i64);
                continue;
            }
            let mut state = A::default();
            for frame_pos in range.start..=range.end {
                if frame_pos % 256 == 0 {
                    crate::engine::cancel::check_cancelled()?;
                }
                if frame_position_excluded(&range, frame_pos) {
                    continue;
                }
                let value = argument
                    .as_ref()
                    .expect("window aggregate argument checked")
                    .value(&self.rows[self.partition[frame_pos]])?;
                state.update(value)?;
            }
            result[row_idx] = state.finish();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::{BinaryOp, Literal};
    use crate::types::ColumnType;

    #[test]
    fn window_argument_binding_preserves_lookup_expressions_and_errors() {
        let columns = ["v", "V"].map(|name| Column {
            name: name.into(),
            column_type: ColumnType::LongLong,
            ..Column::default()
        });
        for expr in [
            Expr::Identifier("V".into()),
            Expr::CompoundIdentifier(vec!["t".into(), "v".into()]),
            Expr::Identifier("missing".into()),
            Expr::Literal(Literal::Int(42)),
            Expr::Binary {
                left: Box::new(Expr::Identifier("v".into())),
                op: BinaryOp::Add,
                right: Box::new(Expr::Literal(Literal::Int(1))),
            },
        ] {
            let bound = Argument::new(&expr, &columns);
            for row in [
                vec![Value::Int(-7), Value::Int(100)],
                vec![Value::Null, Value::Int(100)],
            ] {
                let normalize = |result: Result<Value, QueryError>| {
                    result.map_err(|error| (error.code(), error.message().to_owned()))
                };
                assert_eq!(
                    normalize(bound.value(&row)),
                    normalize(eval_expr_against_columns(&expr, &columns, &row))
                );
            }
        }
        // Only the identifier shortcut accepts short rows; the general
        // expression evaluator requires the schema and row widths to agree.
        let expr = Expr::Identifier("v".into());
        let bound_error = Argument::new(&expr, &columns).value(&[]).unwrap_err();
        let original_error = eval_expr_against_columns(&expr, &columns, &[]).unwrap_err();
        assert_eq!(bound_error.code(), original_error.code());
        assert_eq!(bound_error.message(), original_error.message());
    }
}

// A two-stack aggregate queue. The consumed part of the input buffer
// holds suffixes, so the moving frame needs no second partition buffer.
// Each entry enters the back once and is transferred to the front at most once.
pub(super) fn sliding_bits(
    mode: &'static str,
    width: Option<usize>,
    values: &mut [Value],
    frames: &[WindowFrameRange],
    mut emit: impl FnMut(usize, Value) -> Result<(), QueryError>,
) -> Result<bool, QueryError> {
    use crate::engine::cancel::check_cancelled;
    use crate::engine::expr::BitAggregateState;
    if frames.last().is_none_or(|r| r.start == 0) {
        return Ok(false);
    }
    let mut domain = None;
    let mut last = (0, 0);
    for (i, (frame, v)) in frames.iter().zip(values.iter()).enumerate() {
        if i % 256 == 0 {
            check_cancelled()?;
        }
        if !matches!(frame.exclusion, super::WindowFrameExclusion::NoOthers) {
            return Ok(false);
        }
        if frame.start <= frame.end {
            if frame.start < last.0 || frame.end < last.1 {
                return Ok(false);
            }
            last = (frame.start, frame.end);
        }
        // Decline before mutation. Width errors are meaningful only for
        // values that actually meet, and conversions may publish warnings.
        let lane = match v {
            Value::Null => continue,
            Value::Int(_) | Value::UInt(_) => None,
            Value::Bytes(b) if b.len() <= 511 => Some(b.len()),
            _ => return Ok(false),
        };
        if *domain.get_or_insert(lane) != lane {
            return Ok(false);
        }
    }
    let empty = || BitAggregateState::new_with_binary_width(mode, width);
    let mut back = empty();
    let (mut front, mut split, mut end) = (0, 0, 0);
    for (pos, r) in frames.iter().enumerate() {
        if pos % 256 == 0 {
            check_cancelled()?;
        }
        if r.start > r.end {
            emit(pos, empty().finish()?)?;
            continue;
        }
        if r.start > split {
            let mut suffix = empty();
            for i in (r.start..end).rev() {
                if i % 256 == 0 {
                    check_cancelled()?;
                }
                if !matches!(values[i], Value::Null) {
                    suffix.update(&values[i])?;
                    values[i] = suffix.clone().finish()?;
                }
            }
            back = empty();
            end = end.max(r.start);
            split = end;
        }
        front = front.max(r.start);
        while front < split && matches!(values[front], Value::Null) {
            if front % 256 == 0 {
                check_cancelled()?;
            }
            front += 1;
        }
        while end <= r.end {
            if end % 256 == 0 {
                check_cancelled()?;
            }
            back.update(&values[end])?;
            end += 1;
        }
        let mut output = back.clone();
        if front < split {
            output.update(&values[front])?;
        }
        emit(pos, output.finish()?)?;
    }
    Ok(true)
}
