//! Depth-first table cursor. Keep the current input and path, never a
//! materialized list of output values or a JSON copy of geometry bytes.
use super::*;
use crate::engine::executor::mem_budget::ScopedCharge;
use crate::engine::executor::memory_footprint::AllocatedBytes;
use Geom::*;

pub(crate) struct DumpRows {
    op: &'static str,
    srid: u32,
    stack: Vec<std::vec::IntoIter<Geom>>,
    path: Vec<usize>,
    line: Option<(Vec<Coord>, usize)>,
    _charge: ScopedCharge,
}

impl DumpRows {
    pub(crate) fn new(op: &'static str, value: Value) -> Result<Self, QueryError> {
        let mut charge = ScopedCharge::new(0);
        let mut stack = vec![];
        let mut srid = 0;
        if !matches!(value, Value::Null) {
            charge.add_non_spillable(
                value
                    .allocated_bytes()
                    .saturating_mul(10)
                    .saturating_add(4096),
            )?;
            let g = geom_value(&value, op)?;
            srid = g.srid;
            if op == "ST_DUMPRINGS" && !matches!(g.geom, Polygon(_)) {
                return Err(invalid_gis_data(op));
            }
            stack.push(vec![g.geom].into_iter());
        }
        Ok(Self {
            op,
            srid,
            stack,
            path: vec![],
            line: None,
            _charge: charge,
        })
    }
    fn emit(&self, g: Geom) -> Result<Option<Vec<Value>>, QueryError> {
        let path = crate::engine::json::from_serde(&serde_json::json!(self.path));
        Ok(Some(vec![
            Value::Json(path),
            geom_to_value(Geometry::new(self.srid, g))?,
        ]))
    }
    pub(crate) fn next(&mut self) -> Result<Option<Vec<Value>>, QueryError> {
        loop {
            crate::engine::cancel::check_cancelled()?;
            if let Some((line, i)) = &mut self.line {
                let segment = self.op == "ST_DUMPSEGMENTS";
                if *i + usize::from(segment) < line.len() {
                    let g = if segment {
                        LineString(line[*i..=*i + 1].to_vec())
                    } else {
                        Point(line[*i])
                    };
                    *i += 1;
                    self.path.push(*i);
                    let row = self.emit(g);
                    self.path.pop();
                    return row;
                }
                self.line = None;
            }
            let Some(frame) = self.stack.last_mut() else {
                return Ok(None);
            };
            let Some(g) = frame.next() else {
                self.stack.pop();
                self.path.pop();
                continue;
            };
            if let Some(last) = self.path.last_mut() {
                *last += 1;
            }
            if g.is_empty() {
                continue;
            }
            if matches!(
                self.op,
                "ST_SUBDIVIDEROWS" | "ST_SQUAREGRID" | "ST_HEXAGONGRID"
            ) && self.stack.len() == 2
            {
                return self.emit(g);
            }
            if g.type_code() > 3 {
                self.stack.push(planar::parts(g).into_iter());
                self.path.push(0);
                continue;
            }
            match (self.op, g) {
                ("ST_DUMP", g) => return self.emit(g),
                ("ST_DUMPRINGS", Polygon(r)) => {
                    self.stack.push(
                        r.into_iter()
                            .map(LineString)
                            .collect::<Vec<_>>()
                            .into_iter(),
                    );
                    self.path.push(0);
                }
                ("ST_DUMPRINGS", LineString(r)) => {
                    self.path[0] -= 1;
                    let row = self.emit(Polygon(vec![r]));
                    self.path[0] += 1;
                    return row;
                }
                (_, Polygon(r)) => {
                    self.stack.push(
                        r.into_iter()
                            .map(LineString)
                            .collect::<Vec<_>>()
                            .into_iter(),
                    );
                    self.path.push(0);
                }
                (_, LineString(l)) => self.line = Some((l, 0)),
                ("ST_DUMPPOINTS", Point(p)) => self.line = Some((vec![p], 0)),
                _ => {}
            }
        }
    }
}
