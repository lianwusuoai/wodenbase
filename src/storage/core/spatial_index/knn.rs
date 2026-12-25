//! Best-first R-tree walk. An entry at depth zero is a heap address.
//! Positive levels encode a page's expected level plus one.
use super::*;
use std::cmp::Reverse;
use std::collections::BinaryHeap;
use wodenbase_geo::Coord;

type Entry = Reverse<(u64, u16, u64)>;

pub(crate) struct SpatialKnnCursor {
    cursor: SpatialCursor,
    point: Coord,
    may_have_empty: bool,
    frontier: BinaryHeap<Entry>,
    local: crate::engine::executor::mem_budget::ScopedCharge,
}

impl SpatialKnnCursor {
    pub(in crate::storage::core) fn new(
        mut cursor: SpatialCursor,
        point: Coord,
        may_have_empty: bool,
    ) -> Self {
        let (root, level) = cursor.stack.pop().expect("fresh spatial cursor");
        Self {
            cursor,
            point,
            may_have_empty,
            frontier: BinaryHeap::from([Reverse((0, level + 1, root))]),
            local: SpatialCandidates::repair_budget(),
        }
    }

    /// The caller may only lower the cutoff, and only using visible,
    /// distinct rows with exact distances. Never drop a boundary tie.
    pub(crate) fn next(&mut self, cutoff: f64) -> Result<Option<RowId>, QueryError> {
        if let Some(row) = self.cursor.leaf.next() {
            return Ok(Some(unpack(row.pointer)));
        }
        while let Some(Reverse((lower, depth, pointer))) = self.frontier.pop() {
            if f64::from_bits(lower) > cutoff {
                return Ok(None);
            }
            if depth == 0 {
                return Ok(Some(unpack(pointer)));
            }
            crate::engine::cancel::check_cancelled()?;
            let level = depth - 1;
            let mut node = self.cursor.read_node(pointer, level).map_err(|err| {
                if err.is(crate::error::catalog::ER_INDEX_CORRUPT) {
                    self.cursor._handle.fence_persistent_corruption(err)
                } else {
                    err
                }
            })?;
            // A zero lower bound is already minimal. Drain these rows
            // directly from the decoded leaf instead of queuing each tie.
            let mut zeros = 0;
            for i in 0..node.items.len() {
                let item = node.items[i];
                let bound = lower_bound(self.point, item.mbr, level, self.may_have_empty);
                if level == 0 && bound == 0. {
                    node.items[zeros] = item;
                    zeros += 1;
                    continue;
                }
                if bound > cutoff {
                    continue;
                }
                if self.frontier.len() == self.frontier.capacity() {
                    let extra = self.frontier.capacity().max(CAPACITY);
                    let bytes = extra * std::mem::size_of::<Entry>();
                    self.local.add_non_spillable(bytes)?;
                    self.cursor._charge.try_grow(bytes)?;
                    self.frontier.try_reserve_exact(extra).map_err(|_| {
                        crate::error::catalog::ER_OUTOFMEMORY
                            .error("spatial KNN frontier allocation failed")
                    })?;
                }
                // Nonnegative finite doubles have the same order as their bits.
                self.frontier
                    .push(Reverse((bound.to_bits(), level, item.pointer)));
            }
            if zeros != 0 {
                node.items.truncate(zeros);
                self.cursor.leaf = node.items.into_iter();
                return Ok(self.cursor.leaf.next().map(|item| unpack(item.pointer)));
            }
        }
        Ok(None)
    }
}

#[inline]
fn lower_bound(p: Coord, m: Mbr, level: u16, may_have_empty: bool) -> f64 {
    // Empty geometries have a zero envelope at the origin and sort as
    // NULL first. Also visit every ancestor that could contain such a leaf.
    if may_have_empty
        && m.minx <= 0.
        && m.maxx >= 0.
        && m.miny <= 0.
        && m.maxy >= 0.
        && (level != 0 || (m.minx == m.maxx && m.miny == m.maxy))
    {
        return 0.;
    }
    let dx = (m.minx - p.x).max(p.x - m.maxx).max(0.);
    let dy = (m.miny - p.y).max(p.y - m.maxy).max(0.);
    let squared = dx * dx + dy * dy;
    if squared == 0. {
        return 0.;
    }
    let d = if squared.is_normal() {
        squared.sqrt()
    } else {
        dx.hypot(dy)
    };
    // Round outwards, allowing for coordinate cancellation in the exact
    // point/segment projection. Never prune on an overflowing estimate.
    if !d.is_finite() {
        return 0.;
    }
    let pad = p.x.abs().max(p.y.abs()).max(d).max(f64::MIN_POSITIVE) * (64. * f64::EPSILON);
    (d - pad).next_down().max(0.)
}
