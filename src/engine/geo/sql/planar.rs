//! Two-dimensional exchange, collection editing and linear referencing.
use super::*;
use Geom::*;

pub(super) fn external_axes(g: &mut Geometry) -> Result<(), QueryError> {
    if super::super::internal_axis_swap(g.srid)? {
        g.geom
            .for_each_coord_mut(&mut |p| std::mem::swap(&mut p.x, &mut p.y));
    }
    Ok(())
}

fn import(op: &str, v: &Value) -> Result<Value, QueryError> {
    let mut g = if op == "ST_GEOMFROMEWKB" {
        let bytes = super::super::geometry_input_bytes(v, op)?;
        wodenbase_geo::wkb::read_ewkb(&bytes).map_err(super::super::query_error)?
    } else {
        let text = text_of(v);
        let (srid, body) = match text.trim().split_once(';') {
            Some((prefix, body)) => {
                let (key, value) = prefix.split_once('=').ok_or_else(|| invalid_gis_data(op))?;
                if !key.trim().eq_ignore_ascii_case("SRID") {
                    return Err(invalid_gis_data(op));
                }
                (
                    value
                        .trim()
                        .parse::<u32>()
                        .map_err(|_| invalid_gis_data(op))?,
                    body,
                )
            }
            None => (0, text.trim()),
        };
        Geometry::new(srid, parse_wkt(body)?)
    };
    external_axes(&mut g)?;
    geom_to_value(g)
}

fn export(op: &str, mut g: Geometry, order: Option<&Value>) -> Result<Value, QueryError> {
    external_axes(&mut g)?;
    if op == "ST_ASEWKT" {
        let text = write_wkt(&g.geom);
        return Ok(Value::String(if g.srid == 0 {
            text
        } else {
            format!("SRID={};{text}", g.srid)
        }));
    }
    let le = match order
        .map(text_of)
        .map(|s| s.to_ascii_uppercase())
        .as_deref()
    {
        None | Some("NDR") => true,
        Some("XDR") => false,
        _ => return Err(invalid_gis_data(op)),
    };
    let bytes = wodenbase_geo::wkb::write_ewkb(&g, le);
    if op == "ST_ASEWKB" {
        return Ok(Value::Bytes(bytes));
    }
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write;
        write!(s, "{b:02X}").unwrap();
    }
    Ok(Value::String(s))
}

pub(super) fn parts(g: Geom) -> Vec<Geom> {
    match g {
        MultiPoint(v) => v.into_iter().map(Point).collect(),
        MultiLineString(v) => v.into_iter().map(LineString).collect(),
        MultiPolygon(v) => v.into_iter().map(Polygon).collect(),
        GeometryCollection(v) => v,
        other => vec![other],
    }
}

#[derive(Default)]
struct Group {
    points: Vec<Coord>,
    lines: Vec<Vec<Coord>>,
    polygons: Vec<Vec<Vec<Coord>>>,
}

impl Group {
    fn add(&mut self, g: Geom) {
        if g.is_empty() {
            return;
        }
        match g {
            Point(p) => self.points.push(p),
            LineString(l) => self.lines.push(l),
            Polygon(p) => self.polygons.push(p),
            MultiPoint(v) => self.points.extend(v),
            MultiLineString(v) => self.lines.extend(v),
            MultiPolygon(v) => self.polygons.extend(v),
            GeometryCollection(v) => {
                for child in v {
                    self.add(child)
                }
            }
        }
    }
    fn finish(self, kind: Option<i64>) -> Geom {
        let mut out = vec![];
        for (i, part) in [
            MultiPoint(self.points),
            MultiLineString(self.lines),
            MultiPolygon(self.polygons),
        ]
        .into_iter()
        .enumerate()
        {
            if kind == Some(i as i64 + 1) {
                return part;
            }
            if !part.is_empty() {
                out.push(if part.num_geometries() == 1 {
                    parts(part).pop().unwrap()
                } else {
                    part
                });
            }
        }
        if out.len() == 1 {
            out.pop().unwrap()
        } else {
            GeometryCollection(out)
        }
    }
}

fn collection(op: &str, g: Geom, arg: Option<&Value>) -> Result<Geom, QueryError> {
    if op == "ST_FORCECOLLECTION" {
        return Ok(GeometryCollection(parts(g)));
    }
    let simple = g.type_code() <= 3;
    if op == "ST_COLLECTIONEXTRACT" && arg.is_none() && g.is_empty() {
        return Ok(g);
    }
    if op == "ST_COLLECTIONHOMOGENIZE" && simple {
        return Ok(g);
    }
    if op == "ST_MULTI" {
        return Ok(match g {
            Point(p) => MultiPoint(vec![p]),
            LineString(v) => MultiLineString(if v.is_empty() { vec![] } else { vec![v] }),
            Polygon(v) => MultiPolygon(if v.is_empty() { vec![] } else { vec![v] }),
            other => other,
        });
    }
    let kind = if op == "ST_COLLECTIONEXTRACT" {
        let k = arg
            .map(as_i64)
            .transpose()?
            .unwrap_or_else(|| g.dimension().unwrap_or(2) as i64 + 1);
        if !(1..=3).contains(&k) {
            return Err(invalid_gis_data(op));
        }
        if simple {
            return Ok(if g.type_code() as i64 == k {
                g
            } else {
                match k {
                    2 => LineString(vec![]),
                    3 => Polygon(vec![]),
                    _ => MultiPoint(vec![]),
                }
            });
        }
        Some(k)
    } else {
        None
    };
    let mut group = Group::default();
    group.add(g);
    Ok(group.finish(kind))
}

fn reverse(g: &mut Geom) {
    match g {
        LineString(v) => v.reverse(),
        Polygon(v) | MultiLineString(v) => v.iter_mut().for_each(|r| r.reverse()),
        MultiPolygon(v) => v.iter_mut().flatten().for_each(|r| r.reverse()),
        GeometryCollection(v) => v.iter_mut().for_each(reverse),
        _ => {}
    }
}

fn rings(g: &Geom, f: &mut impl FnMut(&[Coord])) {
    match g {
        Polygon(v) => {
            for r in v {
                f(r)
            }
        }
        MultiPolygon(v) => {
            for r in v.iter().flatten() {
                f(r)
            }
        }
        GeometryCollection(v) => {
            for p in v {
                rings(p, f)
            }
        }
        _ => {}
    }
}

fn boundary(g: Geom) -> Geom {
    match g {
        Point(_) | MultiPoint(_) => MultiPoint(vec![]),
        LineString(v) => MultiPoint(if v.first() == v.last() {
            vec![]
        } else {
            vec![v[0], *v.last().unwrap()]
        }),
        MultiLineString(v) => {
            let mut ends = vec![];
            for l in v {
                if let (Some(a), Some(b)) = (l.first(), l.last()) {
                    ends.extend([*a, *b]);
                }
            }
            ends.sort_unstable_by(|a, b| {
                a.x.partial_cmp(&b.x)
                    .unwrap()
                    .then_with(|| a.y.partial_cmp(&b.y).unwrap())
            });
            MultiPoint(
                ends.chunk_by(|a, b| a == b)
                    .filter(|v| v.len() % 2 == 1)
                    .map(|v| v[0])
                    .collect(),
            )
        }
        Polygon(mut v) if v.len() == 1 => LineString(v.pop().unwrap()),
        Polygon(v) => MultiLineString(v),
        MultiPolygon(v) => MultiLineString(v.into_iter().flatten().collect()),
        GeometryCollection(v) => GeometryCollection(v.into_iter().map(boundary).collect()),
    }
}

pub(super) fn eval(op: &str, v: &[Value]) -> Result<Value, QueryError> {
    if matches!(op, "ST_GEOMFROMEWKT" | "ST_GEOMFROMEWKB") {
        return import(op, &v[0]);
    }
    let mut a = geom_value(&v[0], op)?;
    let bad = || invalid_gis_data(op);
    let n = constructive::vertex_count(&a.geom);
    match op {
        "ST_ASEWKT" | "ST_ASEWKB" | "ST_ASHEXEWKB" => return export(op, a, v.get(1)),
        "ST_NDIMS" | "ST_COORDDIM" => return Ok(Value::Int(2)),
        "ST_NPOINTS" => return Ok(Value::Int(n as i64)),
        "ST_NRINGS" => {
            let mut count = 0;
            rings(&a.geom, &mut |_| count += 1);
            return Ok(Value::Int(count));
        }
        "ST_ISCOLLECTION" => return Ok(Value::Int((a.geom.type_code() > 3) as i64)),
        "ST_MULTI"
        | "ST_FORCECOLLECTION"
        | "ST_COLLECTIONEXTRACT"
        | "ST_COLLECTIONHOMOGENIZE"
        | "ST_REVERSE" => {}
        _ => require_planar(op, &a)?,
    }
    let mut charge = constructive::reserve(op, n)?;
    let other = || -> Result<Geom, QueryError> {
        let b = geom_value(&v[1], op)?;
        if a.srid != b.srid {
            return Err(srid_mismatch(op, a.srid, b.srid));
        }
        Ok(b.geom)
    };
    let number =
        |i: usize| as_f64(&v[i]).and_then(|x| if x.is_finite() { Ok(x) } else { Err(bad()) });
    let geom = match op {
        "ST_ISRING" => {
            if !matches!(a.geom, LineString(_)) {
                return Err(bad());
            }
            return Ok(Value::Int(
                (is_closed(&a.geom) && is_simple(&a.geom)?) as i64,
            ));
        }
        "ST_PERIMETER" => {
            let mut sum = 0.;
            rings(&a.geom, &mut |r| {
                for pair in r.windows(2) {
                    sum += coord_distance(pair[0], pair[1])
                }
            });
            return Ok(Value::Double(sum));
        }
        "ST_BOUNDARY" => boundary(a.geom),
        "ST_REVERSE" => {
            reverse(&mut a.geom);
            a.geom
        }
        "ST_MULTI" | "ST_FORCECOLLECTION" | "ST_COLLECTIONEXTRACT" | "ST_COLLECTIONHOMOGENIZE" => {
            collection(op, a.geom, v.get(1))?
        }
        "ST_POINTONSURFACE" => {
            use geo::InteriorPoint;
            let Some(p) = super::super::relate::topology_geometry(&a.geom).interior_point() else {
                return Ok(Value::Null);
            };
            Point(Coord { x: p.x(), y: p.y() })
        }
        "ST_MAKEPOLYGON" => match a.geom {
            LineString(l) if l.len() >= 4 && l.first() == l.last() => Polygon(vec![l]),
            _ => return Err(bad()),
        },
        "ST_PROJECT" => {
            let Point(p) = a.geom else { return Err(bad()) };
            let (d, t) = (number(1)?, number(2)?);
            Point(Coord {
                x: p.x + d * t.sin(),
                y: p.y + d * t.cos(),
            })
        }
        "ST_LINELOCATEPOINT" | "ST_AZIMUTH" | "ST_MAKELINE" | "ST_SNAP" | "ST_SHORTESTLINE"
        | "ST_CLOSESTPOINT" => {
            let b = other()?;
            let m = constructive::vertex_count(&b);
            constructive::check_vertices(op, n + m)?;
            charge.add_non_spillable(m * 256)?;
            match op {
                "ST_MAKELINE" => {
                    let mut line = vec![];
                    for g in [a.geom, b] {
                        match g {
                            Point(p) => line.push(p),
                            MultiPoint(v) => line.extend(v),
                            LineString(mut v) => {
                                if !line.is_empty() && line.last() == v.first() {
                                    line.pop();
                                }
                                line.append(&mut v)
                            }
                            _ => return Err(bad()),
                        }
                    }
                    if line.len() < 2 {
                        return Err(bad());
                    }
                    LineString(line)
                }
                "ST_AZIMUTH" => {
                    let (Point(p), Point(q)) = (a.geom, b) else {
                        return Err(bad());
                    };
                    if p == q {
                        return Ok(Value::Null);
                    }
                    return Ok(Value::Double(
                        (q.x - p.x)
                            .atan2(q.y - p.y)
                            .rem_euclid(std::f64::consts::TAU),
                    ));
                }
                "ST_LINELOCATEPOINT" => {
                    let (LineString(l), Point(p)) = (a.geom, b) else {
                        return Err(bad());
                    };
                    if l.is_empty() {
                        return Ok(Value::Null);
                    }
                    return Ok(Value::Double(locate(&l, p)?));
                }
                _ => {
                    return native::advanced(
                        op,
                        &a,
                        Some(&b),
                        if op == "ST_SNAP" { number(2)? } else { 0. },
                        0,
                    )
                }
            }
        }
        "ST_LINESUBSTRING" => {
            let LineString(l) = a.geom else {
                return Err(bad());
            };
            let (lo, hi) = (number(1)?, number(2)?);
            if lo < 0. || hi > 1. || lo > hi {
                return Err(bad());
            }
            if l.is_empty() {
                return Ok(Value::Null);
            }
            substring(&l, lo, hi)?
        }
        "ST_SEGMENTIZE" => {
            let step = number(1)?;
            if step <= 0. {
                return Err(bad());
            }
            let mut total = n;
            edit_lines(&mut a.geom, &mut |line, _| {
                let mut out = Vec::new();
                for w in line.windows(2) {
                    let steps = ((dist(w[0], w[1]) / step).ceil() as usize).max(1);
                    total = total.saturating_add(steps - 1);
                    constructive::check_vertices(op, total)?;
                    if steps > 1 {
                        charge.add_non_spillable((steps - 1) * 64)?;
                    }
                    for i in 0..steps {
                        if i % 1024 == 0 {
                            crate::engine::cancel::check_cancelled()?;
                        }
                        out.push(interp(w[0], w[1], i as f64 / steps as f64));
                    }
                }
                if let Some(p) = line.last() {
                    out.push(*p);
                }
                *line = out;
                Ok(())
            })?;
            a.geom
        }
        "ST_SNAPTOGRID" => {
            let step = number(1)?;
            if step <= 0. {
                return Err(bad());
            }
            a.geom.for_each_coord_mut(&mut |p| {
                p.x = (p.x / step).round_ties_even() * step;
                p.y = (p.y / step).round_ties_even() * step;
            });
            edit_lines(&mut a.geom, &mut |l, ring| {
                l.dedup();
                if l.len() < if ring { 4 } else { 2 } {
                    l.clear();
                }
                Ok(())
            })?;
            if a.geom.is_empty() {
                return Ok(Value::Null);
            }
            a.geom
        }
        "ST_ISVALIDDETAIL" | "ST_ISSIMPLEDETAIL" | "ST_LINEMERGE" | "ST_ISVALIDREASON" => {
            let flag = v.get(1).map(as_i64).transpose()?.unwrap_or(0);
            if !(0..=1).contains(&flag) {
                return Err(bad());
            }
            return native::advanced(op, &a, None, 0., flag as i32);
        }
        _ => return native::advanced(op, &a, None, if v.len() > 1 { number(1)? } else { 0. }, 0),
    };
    geom_to_value(Geometry::new(a.srid, geom))
}

fn dist(p: Coord, q: Coord) -> f64 {
    (p.x - q.x).hypot(p.y - q.y)
}
fn interp(p: Coord, q: Coord, t: f64) -> Coord {
    if t == 0. {
        p
    } else if t == 1. {
        q
    } else {
        Coord {
            x: p.x + (q.x - p.x) * t,
            y: p.y + (q.y - p.y) * t,
        }
    }
}
fn locate(line: &[Coord], p: Coord) -> Result<f64, QueryError> {
    let (mut best, mut at, mut total) = (f64::INFINITY, 0., 0.);
    for w in line.windows(2) {
        let (a, b) = (w[0], w[1]);
        let len = dist(a, b);
        if len == 0. {
            continue;
        }
        let t = (((p.x - a.x) * ((b.x - a.x) / len) + (p.y - a.y) * ((b.y - a.y) / len)) / len)
            .clamp(0., 1.);
        let d = dist(p, interp(a, b, t));
        if d < best {
            best = d;
            at = total + t * len;
        }
        total += len;
    }
    if !total.is_finite() {
        return Err(invalid_gis_data("ST_LineLocatePoint"));
    }
    Ok(if total == 0. { 0. } else { at / total })
}
fn substring(line: &[Coord], lo: f64, hi: f64) -> Result<Geom, QueryError> {
    let total: f64 = line.windows(2).map(|w| dist(w[0], w[1])).sum();
    if !total.is_finite() {
        return Err(invalid_gis_data("ST_LineSubstring"));
    }
    if total == 0. {
        return Ok(Point(line[0]));
    }
    let (start, end) = (total * lo, total * hi);
    let mut pos = 0.;
    let mut out = vec![];
    for w in line.windows(2) {
        let len = dist(w[0], w[1]);
        if len == 0. {
            continue;
        }
        let next = pos + len;
        if next >= start {
            if out.is_empty() {
                out.push(interp(w[0], w[1], ((start - pos) / len).clamp(0., 1.)));
            }
            if next >= end {
                if start != end {
                    out.push(if next == end {
                        w[1]
                    } else {
                        interp(w[0], w[1], (end - pos) / len)
                    });
                }
                break;
            }
            if next > start {
                out.push(w[1]);
            }
        }
        pos = next;
    }
    Ok(if out.len() == 1 {
        Point(out[0])
    } else {
        LineString(out)
    })
}
fn edit_lines(
    g: &mut Geom,
    f: &mut impl FnMut(&mut Vec<Coord>, bool) -> Result<(), QueryError>,
) -> Result<(), QueryError> {
    let mut polygon = |rings: &mut Vec<Vec<Coord>>| -> Result<(), QueryError> {
        for line in rings.iter_mut() {
            f(line, true)?;
        }
        if rings.first().is_some_and(Vec::is_empty) {
            rings.clear();
        }
        rings.retain(|r| !r.is_empty());
        Ok(())
    };
    match g {
        LineString(l) => f(l, false)?,
        Polygon(v) => polygon(v)?,
        MultiLineString(v) => {
            for line in v.iter_mut() {
                f(line, false)?;
            }
            v.retain(|l| !l.is_empty());
        }
        MultiPolygon(v) => {
            for p in v.iter_mut() {
                polygon(p)?;
            }
            v.retain(|p| !p.is_empty());
        }
        GeometryCollection(v) => {
            for p in v.iter_mut() {
                edit_lines(p, f)?;
            }
            v.retain(|p| !p.is_empty());
        }
        _ => {}
    }
    Ok(())
}
