//! Value navigation and duplicate elimination over the same partition/frame
//! boundaries as the ordinary window kernels.
use super::*;
use crate::engine::executor::{mem_budget::ScopedCharge, memory_footprint::AllocatedBytes};
use crate::engine::expr::ValueKey;
use std::mem::size_of;

impl PartitionInput<'_> {
    fn evaluate_once(
        &self,
        arg: &Expr,
        charge: &mut ScopedCharge,
    ) -> Result<Vec<Value>, QueryError> {
        charge.add_non_spillable(self.partition.len().saturating_mul(size_of::<Value>()))?;
        let mut values = Vec::with_capacity(self.partition.len());
        for (i, &row) in self.partition.iter().enumerate() {
            if i % 256 == 0 {
                crate::engine::cancel::check_cancelled()?;
            }
            let v = eval_expr_against_columns(arg, self.columns, &self.rows[row])?;
            charge.add_with_workspace(v.allocated_bytes())?;
            values.push(v);
        }
        Ok(values)
    }

    pub(super) fn navigate(
        &self,
        name: &str,
        args: &[Expr],
        frames: &[WindowFrameRange],
        result: &mut [Value],
        payload: &mut ScopedCharge,
    ) -> Result<(), QueryError> {
        let invalid = || {
            crate::error::catalog::ER_WRONG_ARGUMENTS
                .error(format!("Incorrect arguments to {name}"))
        };
        let arg = args.first().ok_or_else(invalid)?;
        let offset = match name {
            "LEAD" | "LAG" => args.get(1).map(window_const_i64).transpose()?.unwrap_or(1),
            "NTH_VALUE" => window_const_i64(args.get(1).ok_or_else(invalid)?)?,
            _ => 1,
        };
        if offset < 0 || (name == "NTH_VALUE" && offset == 0) {
            return Err(invalid());
        }
        let offset = usize::try_from(offset).unwrap_or(usize::MAX);
        let mut charge = ScopedCharge::new(0);
        let values = self.evaluate_once(arg, &mut charge)?;
        charge.add_non_spillable(values.len().saturating_mul(size_of::<usize>()))?;
        let mut positions = Vec::with_capacity(values.len());
        positions.extend(
            values
                .iter()
                .enumerate()
                .filter_map(|(p, v)| (!matches!(v, Value::Null)).then_some(p)),
        );
        for (p, &row) in self.partition.iter().enumerate() {
            if p % 256 == 0 {
                crate::engine::cancel::check_cancelled()?;
            }
            let target = match name {
                "LEAD" | "LAG" if offset == 0 => Some(p),
                "LEAD" => positions
                    .get(
                        positions
                            .partition_point(|&i| i <= p)
                            .saturating_add(offset - 1),
                    )
                    .copied(),
                "LAG" => positions
                    .partition_point(|&i| i < p)
                    .checked_sub(offset)
                    .map(|i| positions[i]),
                _ => {
                    let frame = &frames[p];
                    let lo = positions.partition_point(|&i| i < frame.start);
                    let hi = positions.partition_point(|&i| i <= frame.end);
                    let slice = positions.get(lo..hi).unwrap_or_default();
                    if matches!(frame.exclusion, WindowFrameExclusion::NoOthers) {
                        if name == "LAST_VALUE" {
                            slice.last()
                        } else {
                            slice.get(offset - 1)
                        }
                    } else {
                        let mut iter = slice
                            .iter()
                            .filter(|&&i| !frame_position_excluded(frame, i));
                        if name == "LAST_VALUE" {
                            iter.next_back()
                        } else {
                            iter.nth(offset - 1)
                        }
                    }
                    .copied()
                }
            };
            let value = match target {
                Some(i) => values[i].clone(),
                None if args.len() > 2 => {
                    eval_expr_against_columns(&args[2], self.columns, &self.rows[row])?
                }
                None => Value::Null,
            };
            payload.add_with_workspace(value.allocated_bytes())?;
            result[row] = value;
        }
        Ok(())
    }

    pub(super) fn cached_frames<A: aggregate::WindowAggregate>(
        &self,
        arg: &Expr,
        frames: &[WindowFrameRange],
        result: &mut [Value],
        payload: &mut ScopedCharge,
        distinct: bool,
    ) -> Result<(), QueryError> {
        let mut charge = ScopedCharge::new(0);
        let values = self.evaluate_once(arg, &mut charge)?;
        // Reuse the evaluated operands, including volatile expressions.
        // Fall back without evaluating them again when the workspace is full.
        if let Some(func) = A::FLOAT_SLIDE {
            use crate::engine::executor::vec::window;
            if !distinct
                && !crate::engine::expr::windowing_use_high_precision()
                && aggregate::can_slide(frames)
                && window::float_partition(&values)
                && charge.add_within(
                    values.len().saturating_mul(size_of::<Value>()),
                    charge.remaining(),
                )
            {
                let out =
                    window::sliding_aggregate(func, &values, |i| (frames[i].start, frames[i].end))?;
                for (&row, value) in self.partition.iter().zip(out) {
                    result[row] = value;
                }
                return Ok(());
            }
        }
        let collation =
            crate::engine::expr::expr_collation(arg, &synthetic_set_op_schema(self.columns))
                .map(|c| c.collation_id);
        let mut keys = Vec::new();
        let mut seen = hashbrown::HashSet::new();
        if distinct {
            // Keep only borrowed keys in the frame set. Reserve for the largest
            // possible frame before allocating the hash table.
            let max = frames
                .iter()
                .map(WindowFrameRange::included_len)
                .max()
                .unwrap_or(0);
            charge.add_non_spillable(
                values
                    .len()
                    .saturating_mul(size_of::<ValueKey>())
                    .saturating_add(
                        max.saturating_mul(3 * size_of::<usize>())
                            .saturating_add(128),
                    ),
            )?;
            keys.reserve_exact(values.len());
            seen.reserve(max);
            for (i, v) in values.iter().enumerate() {
                if i % 256 == 0 {
                    crate::engine::cancel::check_cancelled()?;
                }
                let key = ValueKey::from_with_source_collation(v, collation, collation)?;
                charge.add_with_workspace(key.allocated_bytes())?;
                keys.push(key);
            }
        }
        let mut state = A::default();
        let mut previous = None;
        for (p, &row) in self.partition.iter().enumerate() {
            if p % 256 == 0 {
                crate::engine::cancel::check_cancelled()?;
            }
            let f = &frames[p];
            let start = match previous {
                Some((lo, hi))
                    if f.start == lo
                        && f.end >= hi
                        && matches!(f.exclusion, WindowFrameExclusion::NoOthers) =>
                {
                    hi + 1
                }
                _ => {
                    state = A::default();
                    seen.clear();
                    f.start
                }
            };
            for i in start..=f.end {
                if i % 256 == 0 {
                    crate::engine::cancel::check_cancelled()?;
                }
                if frame_position_excluded(f, i)
                    || matches!(values[i], Value::Null)
                    || (distinct && !seen.insert(&keys[i]))
                {
                    continue;
                }
                state.update(values[i].clone())?;
            }
            previous = Some((f.start, f.end));
            let value = state.value();
            payload.add_with_workspace(value.allocated_bytes())?;
            result[row] = value;
        }
        Ok(())
    }
}
