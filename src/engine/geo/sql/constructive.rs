//! Planar operations use the same topology conversion and SRID validation as
//! the predicates. Do not send geographic coordinates to a Euclidean kernel.
use super::*;
use crate::engine::executor::mem_budget::ScopedCharge;
use crate::engine::geo::relate::topology_geometry;
use geo::algorithm::buffer::{BufferStyle, LineCap, LineJoin};
use geo::{BooleanOps, Buffer, Centroid, Intersects, MultiPolygon};

fn empty() -> Geom {
    Geom::GeometryCollection(Vec::new())
}
fn coord(c: geo::Coord) -> Coord {
    Coord { x: c.x, y: c.y }
}
pub(super) fn points(mut v: Vec<Coord>) -> Geom {
    v.sort_unstable_by(|a, b| {
        a.x.partial_cmp(&b.x)
            .unwrap()
            .then(a.y.partial_cmp(&b.y).unwrap())
    });
    v.dedup();
    match v.len() {
        0 => empty(),
        1 => Geom::Point(v[0]),
        _ => Geom::MultiPoint(v),
    }
}
fn lines(mut v: Vec<Vec<Coord>>) -> Geom {
    match v.len() {
        0 => empty(),
        1 => Geom::LineString(v.pop().unwrap()),
        _ => Geom::MultiLineString(v),
    }
}
fn polygons(v: MultiPolygon) -> Geom {
    let mut rings: Vec<_> =
        v.0.into_iter()
            .map(|p| {
                let (outer, holes) = p.into_inner();
                std::iter::once(outer)
                    .chain(holes)
                    .map(|r| r.0.into_iter().map(coord).collect())
                    .collect()
            })
            .collect();
    match rings.len() {
        0 => empty(),
        1 => Geom::Polygon(rings.pop().unwrap()),
        _ => Geom::MultiPolygon(rings),
    }
}
fn combine(a: Geom, b: Geom) -> Geom {
    if a.is_empty() {
        b
    } else if b.is_empty() {
        a
    } else {
        Geom::GeometryCollection(vec![a, b])
    }
}
fn unsupported(name: &str) -> QueryError {
    geo_err(
        crate::error::catalog::ER_NOT_IMPLEMENTED_FOR_CARTESIAN_SRS,
        format!("{name} does not support these geometry types"),
    )
}
pub(super) fn vertex_count(g: &Geom) -> usize {
    let mut count = 0;
    g.for_each_coord(&mut |_| count += 1);
    count
}
pub(super) fn check_vertices(name: &str, n: usize) -> Result<(), QueryError> {
    if n > 1_048_576 {
        return Err(geo_err(
            crate::error::catalog::ER_DATA_OUT_OF_RANGE,
            format!("{name} exceeds the overlay workspace limit"),
        ));
    }
    Ok(())
}
pub(super) fn reserve(name: &str, n: usize) -> Result<ScopedCharge, QueryError> {
    crate::engine::cancel::check_cancelled()?;
    check_vertices(name, n)?;
    let mut charge = ScopedCharge::new(0);
    charge.add_non_spillable(4096 + n * 256)?;
    Ok(charge)
}
fn as_polygons(g: &Geom) -> Option<MultiPolygon> {
    match topology_geometry(g) {
        geo::Geometry::Polygon(p) => Some(MultiPolygon(vec![p])),
        geo::Geometry::MultiPolygon(ps) => Some(ps),
        _ => None,
    }
}
fn as_lines(g: &Geom) -> Option<geo::MultiLineString> {
    match topology_geometry(g) {
        geo::Geometry::LineString(p) => Some(geo::MultiLineString(vec![p])),
        geo::Geometry::MultiLineString(ps) => Some(ps),
        _ => None,
    }
}
// Separate isolated points from components whose closure is unchanged
// when removing a finite set. Apply point-set algebra only to the former.
fn collection_point_overlay(name: &str, p: &Geom, collection: &Geom) -> Geom {
    fn partition(g: &Geom, isolated: &mut Vec<Coord>, rest: &mut Vec<Geom>) {
        match g {
            Geom::Point(c) => isolated.push(*c),
            Geom::MultiPoint(v) => isolated.extend_from_slice(v),
            Geom::GeometryCollection(v) => {
                for part in v {
                    partition(part, isolated, rest);
                }
            }
            _ if !g.is_empty() => rest.push(g.clone()),
            _ => {}
        }
    }
    let mut isolated = Vec::new();
    let mut rest = Vec::new();
    partition(collection, &mut isolated, &mut rest);
    let higher = match rest.len() {
        1 => rest.pop().unwrap(),
        _ => Geom::GeometryCollection(rest),
    };
    let cover = topology_geometry(&higher);
    let outside = |c: &Coord| !cover.intersects(&geo::Point::new(c.x, c.y));
    isolated.retain(outside);
    let query = Geom::MultiPoint(p.all_coords().into_iter().filter(outside).collect());
    let remaining = point_overlay(name, &Geom::MultiPoint(isolated), &query, false);
    combine(higher, remaining)
}

fn point_overlay(name: &str, p: &Geom, g: &Geom, reversed: bool) -> Geom {
    if matches!(g, Geom::GeometryCollection(_))
        && (name == "ST_SYMDIFFERENCE" || (name == "ST_DIFFERENCE" && reversed))
    {
        return collection_point_overlay(name, p, g);
    }
    let a = p.all_coords();
    let b = topology_geometry(g);
    let covered = |pt: &Coord| b.intersects(&geo::Point::new(pt.x, pt.y));
    let point_set = matches!(g, Geom::Point(_) | Geom::MultiPoint(_));
    match name {
        "ST_INTERSECTION" => points(a.into_iter().filter(covered).collect()),
        "ST_DIFFERENCE" if reversed => g.clone(),
        "ST_DIFFERENCE" => points(a.into_iter().filter(|c| !covered(c)).collect()),
        _ if point_set => {
            let mut all = a;
            all.extend(g.all_coords());
            if name == "ST_SYMDIFFERENCE" {
                let first = topology_geometry(p);
                all.retain(|c| !covered(c) || !first.intersects(&geo::Point::new(c.x, c.y)));
            }
            points(all)
        }
        _ => combine(
            g.clone(),
            points(a.into_iter().filter(|c| !covered(c)).collect()),
        ),
    }
}

// Boolean polygon clipping drops shared edges and isolated point contacts.
// Collect the lower-dimensional components separately.
fn contacts(a: &Geom, b: &Geom, area: Geom) -> Result<Geom, QueryError> {
    use geo::line_intersection::{line_intersection, LineIntersection};
    fn edges(g: &Geom) -> Vec<geo::Line> {
        let mut out = Vec::new();
        let mut append = |ring: &[Coord]| {
            out.extend(
                ring.windows(2)
                    .map(|p| geo::Line::new((p[0].x, p[0].y), (p[1].x, p[1].y))),
            );
        };
        match g {
            Geom::LineString(l) => append(l),
            Geom::MultiLineString(ls) | Geom::Polygon(ls) => ls.iter().for_each(|l| append(l)),
            Geom::MultiPolygon(ps) => ps.iter().flatten().for_each(|l| append(l)),
            _ => {}
        }
        out
    }
    let left = edges(a);
    let right = edges(b);
    let cover = topology_geometry(&area);
    let mut vertices = Vec::new();
    let mut segments = Vec::new();
    let mut pairs = 0usize;
    for x in left {
        for &y in &right {
            if pairs % 4096 == 0 {
                crate::engine::cancel::check_cancelled()?;
            }
            pairs += 1;
            match line_intersection(x, y) {
                Some(LineIntersection::SinglePoint {
                    intersection: c, ..
                }) if !cover.intersects(&c) => vertices.push(coord(c)),
                Some(LineIntersection::Collinear { intersection: l })
                    if !cover.intersects(&l.centroid()) =>
                {
                    segments.push(vec![coord(l.start), coord(l.end)]);
                }
                _ => {}
            }
        }
    }
    let shared = lines(segments);
    if !shared.is_empty() {
        let edges = topology_geometry(&shared);
        vertices.retain(|v| !edges.intersects(&geo::Point::new(v.x, v.y)));
    }
    Ok(combine(area, combine(shared, points(vertices))))
}

// Removing isolated crossings from a line leaves its closure unchanged.
// Only collinear intervals remove length. Keep their original endpoints to
// avoid interpolating across large coordinates or introducing small gaps.
fn subtract_lines(
    input: &geo::MultiLineString,
    mask: &geo::MultiLineString,
) -> Result<Vec<Vec<Coord>>, QueryError> {
    use geo::line_intersection::{line_intersection, LineIntersection};
    let mut result = Vec::new();
    let mut covered = Vec::new();
    for path in &input.0 {
        let mut current = Vec::new();
        for (i, edge) in path.lines().enumerate() {
            if i % 64 == 0 {
                crate::engine::cancel::check_cancelled()?;
            }
            if edge.start == edge.end {
                continue;
            }
            let x_axis = (edge.end.x - edge.start.x).abs() >= (edge.end.y - edge.start.y).abs();
            let axis = |c: geo::Coord| if x_axis { c.x } else { c.y };
            let forward = axis(edge.start) < axis(edge.end);
            let position = |c| if forward { axis(c) } else { -axis(c) };
            covered.clear();
            for other in mask.0.iter().flat_map(|l| l.lines()) {
                if let Some(LineIntersection::Collinear { intersection }) =
                    line_intersection(edge, other)
                {
                    let (a, b) = (intersection.start, intersection.end);
                    covered.push(if position(a) < position(b) {
                        (a, b)
                    } else {
                        (b, a)
                    });
                }
            }
            covered.sort_unstable_by(|a, b| position(a.0).total_cmp(&position(b.0)));
            let mut cursor = edge.start;
            for &(start, end) in &covered {
                if position(end) <= position(cursor) {
                    continue;
                }
                if position(start) > position(cursor) {
                    if current.is_empty() {
                        current.push(coord(cursor));
                    }
                    current.push(coord(start));
                }
                if !current.is_empty() {
                    result.push(std::mem::take(&mut current));
                }
                cursor = end;
            }
            if position(cursor) < position(edge.end) {
                if current.is_empty() {
                    current.push(coord(cursor));
                }
                current.push(coord(edge.end));
            }
        }
        if !current.is_empty() {
            result.push(current);
        }
    }
    Ok(result)
}

fn overlay(name: &str, a: &Geom, b: &Geom) -> Result<Geom, QueryError> {
    if a.is_empty() || b.is_empty() {
        return Ok(match name {
            "ST_INTERSECTION" => empty(),
            "ST_DIFFERENCE" => a.clone(),
            _ => {
                if a.is_empty() {
                    b.clone()
                } else {
                    a.clone()
                }
            }
        });
    }
    if matches!(a, Geom::Point(_) | Geom::MultiPoint(_)) {
        return Ok(point_overlay(name, a, b, false));
    }
    if matches!(b, Geom::Point(_) | Geom::MultiPoint(_)) {
        return Ok(point_overlay(name, b, a, true));
    }
    if let (Some(x), Some(y)) = (as_polygons(a), as_polygons(b)) {
        return Ok(match name {
            "ST_UNION" => polygons(x.union(&y)),
            "ST_DIFFERENCE" => polygons(x.difference(&y)),
            "ST_SYMDIFFERENCE" => polygons(x.xor(&y)),
            _ => {
                return contacts(a, b, polygons(x.intersection(&y)));
            }
        });
    }
    for (p, l, reversed) in [(a, b, false), (b, a, true)] {
        if let (Some(poly), Some(line)) = (as_polygons(p), as_lines(l)) {
            if name == "ST_DIFFERENCE" && !reversed {
                return Ok(p.clone());
            }
            let inside = name == "ST_INTERSECTION";
            let clipped = lines(
                poly.clip(&line, !inside)
                    .0
                    .into_iter()
                    .map(|s| s.0.into_iter().map(coord).collect())
                    .collect(),
            );
            return if inside {
                contacts(p, l, clipped)
            } else if name == "ST_DIFFERENCE" {
                Ok(clipped)
            } else {
                Ok(combine(p.clone(), clipped))
            };
        }
    }
    if let (Some(x), Some(y)) = (as_lines(a), as_lines(b)) {
        if name == "ST_INTERSECTION" {
            return contacts(a, b, empty());
        }
        let mut pieces = if name == "ST_UNION" {
            x.0.iter()
                .map(|l| l.0.iter().copied().map(coord).collect())
                .collect()
        } else {
            subtract_lines(&x, &y)?
        };
        if name != "ST_DIFFERENCE" {
            pieces.extend(subtract_lines(&y, &x)?);
        }
        return Ok(lines(pieces));
    }
    Err(unsupported(name))
}

fn buffer(name: &str, g: &Geom, values: &[Value]) -> Result<Geom, QueryError> {
    let invalid = || buffer_strategy_arguments_error(name);
    let d = as_f64(&values[1])?;
    let dim = g.dimension();
    if !d.is_finite() || (d < 0.0 && dim != Some(2)) {
        return Err(invalid());
    }
    if matches!(g, Geom::GeometryCollection(_)) && !g.is_empty() {
        return Err(unsupported(name));
    }
    let mut opts = [None; 3];
    let mut steps = 32usize;
    for v in &values[2..] {
        let Value::Bytes(bytes) = v else {
            return Err(invalid());
        };
        if bytes.len() != 12 {
            return Err(invalid());
        }
        let kind = u32::from_le_bytes(bytes[..4].try_into().unwrap());
        let n = f64::from_le_bytes(bytes[4..].try_into().unwrap());
        let idx = match kind {
            1 | 2 if dim == Some(1) => 0,
            3 | 4 if matches!(dim, Some(1 | 2)) => 1,
            5 | 6 if dim == Some(0) => 2,
            _ => return Err(invalid()),
        };
        if opts[idx].is_some() || !n.is_finite() {
            return Err(invalid());
        }
        match kind {
            2 | 6 if n == 0.0 => {}
            4 if n > 0.0 => {}
            1 | 3 | 5 if n >= 1. && n <= 65536. && n.fract() == 0. => steps = steps.max(n as usize),
            _ => return Err(invalid()),
        }
        opts[idx] = Some((kind, n));
    }
    if d == 0.0 || g.is_empty() {
        return Ok(g.clone());
    }
    let _charge = reserve(name, vertex_count(g).saturating_mul(steps))?;
    let angle = |n: f64| std::f64::consts::TAU / n.max(3.);
    let cap = match opts[0].or(opts[2]) {
        Some((2, _)) => LineCap::Butt,
        Some((6, _)) => LineCap::Square,
        Some((_, n)) => LineCap::Round(angle(n)),
        _ => LineCap::Round(angle(32.)),
    };
    let join = match opts[1] {
        Some((4, n)) => LineJoin::Miter(2.0 * (1.0 / n.max(1.0)).asin()),
        Some((_, n)) => LineJoin::Round(angle(n)),
        _ => LineJoin::Round(angle(32.)),
    };
    let style = BufferStyle::new(d).line_cap(cap).line_join(join);
    Ok(polygons(topology_geometry(g).buffer_with_style(style)))
}

pub(super) fn evaluate(name: &str, values: &[Value]) -> Result<Value, QueryError> {
    check_range(name, values, 2, if name == "ST_BUFFER" { 5 } else { 3 })?;
    let a = geom_value(&values[0], name)?;
    let b = if name == "ST_BUFFER" {
        None
    } else {
        Some(geom_value(&values[1], name)?)
    };
    let n = vertex_count(&a.geom);
    let m = b.as_ref().map_or(0, |v| vertex_count(&v.geom));
    let _charge = reserve(
        name,
        n.saturating_add(m).saturating_add(n.saturating_mul(m)),
    )?;
    if let Some(b) = &b {
        if a.srid != b.srid {
            return Err(srid_mismatch(name, a.srid, b.srid));
        }
    }
    require_planar(name, &a)?;
    if !is_valid(&a.geom) || b.as_ref().is_some_and(|g| !is_valid(&g.geom)) {
        return Err(invalid_gis_data(name));
    }
    let geom = if let Some(b) = b {
        if values.len() == 3 {
            let grid = as_f64(&values[2])?;
            if !grid.is_finite() || grid <= 0. {
                return Err(invalid_gis_data(name));
            }
            native::grid_overlay(name, &a.geom, &b.geom, grid)?
        } else if native::geos_enabled() {
            native::operate(name, &a.geom, Some(&b.geom))?
        } else {
            overlay(name, &a.geom, &b.geom)?
        }
    } else {
        buffer(name, &a.geom, values)?
    };
    crate::engine::cancel::check_cancelled()?;
    if !geom.is_empty() && !is_valid(&geom) {
        return Err(invalid_gis_data(name));
    }
    geom_to_value(Geometry::new(a.srid, geom))
}
