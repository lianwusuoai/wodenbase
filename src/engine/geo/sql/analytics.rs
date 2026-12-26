//! Planar clustering and coverage analysis. Window positions remain tied
//! to the input rows, even when a member is itself a multi-geometry.
use super::*;
use crate::engine::cancel::check_cancelled;
use Geom::*;

fn number(op: &str, v: &Value) -> Result<f64, QueryError> {
    let x = as_f64(v)?;
    if x.is_finite() && x >= 0. {
        Ok(x)
    } else {
        Err(invalid_gis_data(op))
    }
}
fn count(op: &str, v: &Value) -> Result<u32, QueryError> {
    let x = number(op, v)?;
    if x.fract() != 0. || x > u32::MAX as f64 {
        return Err(invalid_gis_data(op));
    }
    Ok(x as u32)
}
fn require_work(n: usize) -> Result<(), QueryError> {
    if n > 50_000_000 {
        return Err(geo_err(
            crate::error::catalog::ER_DATA_OUT_OF_RANGE,
            "Spatial clustering work limit exceeded",
        ));
    }
    check_cancelled()
}

fn kmeans(op: &str, parts: &[Geom], params: &[Value]) -> Result<Vec<Option<usize>>, QueryError> {
    let k = count(op, &params[0])? as usize;
    let max = params
        .get(1)
        .map(|v| number(op, v))
        .transpose()?
        .unwrap_or(f64::INFINITY);
    if k == 0 || max == 0. {
        return Err(invalid_gis_data(op));
    }
    let points = parts
        .iter()
        .map(|g| algo::centroid(g).ok_or_else(|| invalid_gis_data(op)))
        .collect::<Result<Vec<_>, _>>()?;
    if points.is_empty() {
        return Ok(vec![]);
    }
    let n = points.len();
    let mut labels = vec![None; n];
    let mut centers = vec![points[0]];
    let mut nearest = vec![f64::INFINITY; n];
    let mut work = 0usize;
    let dist = |a: Coord, b: Coord| (a.x - b.x).hypot(a.y - b.y);
    // Deterministic farthest-first initialization, then Lloyd iterations.
    while centers.len() < k.min(n) {
        work = work.saturating_add(n);
        require_work(work)?;
        let mut far = 0;
        for (i, p) in points.iter().enumerate() {
            nearest[i] = nearest[i].min(dist(*p, *centers.last().unwrap()));
            if nearest[i] > nearest[far] {
                far = i;
            }
        }
        if nearest[far] == 0. {
            break;
        }
        centers.push(points[far]);
    }
    for _ in 0..512 {
        work = work.saturating_add(n.saturating_mul(centers.len()));
        require_work(work)?;
        let mut totals = vec![(0., 0., 0usize); centers.len()];
        let mut far = (0., 0);
        let mut moved = false;
        for (i, &p) in points.iter().enumerate() {
            let (mut id, mut d) = (0, f64::INFINITY);
            for (j, &c) in centers.iter().enumerate() {
                let v = dist(c, p);
                if v < d {
                    d = v;
                    id = j;
                }
            }
            if !d.is_finite() {
                return Err(invalid_gis_data(op));
            }
            if d > far.0 {
                far = (d, i);
            }
            moved |= labels[i] != Some(id);
            labels[i] = Some(id);
            let (x, y, m) = &mut totals[id];
            *x += p.x;
            *y += p.y;
            *m += 1;
        }
        if !moved {
            if far.0 <= max {
                return Ok(labels);
            }
            centers.push(points[far.1]);
        }
        for (c, (x, y, m)) in centers.iter_mut().zip(totals) {
            if m > 0 {
                *c = Coord {
                    x: x / m as f64,
                    y: y / m as f64,
                };
            }
        }
    }
    Err(invalid_gis_data(op))
}
fn labels(op: &str, g: &Geom, params: &[Value]) -> Result<Vec<Option<usize>>, QueryError> {
    let GeometryCollection(parts) = g else {
        return Err(invalid_gis_data(op));
    };
    let n = parts.len();
    match op {
        "ST_CLUSTERKMEANS" => kmeans(op, parts, params),
        "ST_CLUSTERRELATEWIN" => {
            let pattern = text_of(&params[0]);
            if pattern.len() != 9 || !pattern.bytes().all(|b| b"FT*012".contains(&b)) {
                return Err(invalid_gis_data(op));
            }
            require_work(n.saturating_mul(n))?;
            let mut parent: Vec<_> = (0..n).collect();
            fn root(p: &mut [usize], mut i: usize) -> usize {
                while i != p[i] {
                    p[i] = p[p[i]];
                    i = p[i];
                }
                i
            }
            for (i, a) in parts.iter().enumerate() {
                check_cancelled()?;
                for (j, b) in parts[..i].iter().enumerate() {
                    let x = root(&mut parent, i);
                    let y = root(&mut parent, j);
                    if x == y {
                        continue;
                    }
                    let eq = extensions::relation(
                        "ST_RELATE",
                        &Geometry::new(0, b.clone()),
                        &Geometry::new(0, a.clone()),
                        Some(&params[0]),
                    )?;
                    if matches!(eq, Value::Int(1)) {
                        parent[x] = y;
                    }
                }
            }
            let mut ids = std::collections::HashMap::new();
            Ok((0..n)
                .map(|i| {
                    let next = ids.len();
                    Some(*ids.entry(root(&mut parent, i)).or_insert(next))
                })
                .collect())
        }
        _ => {
            let (eps, min) = cluster_args(op, params)?;
            if min as usize > n {
                return Ok(vec![None; n]);
            }
            native::clusters(g, eps, min, n)
        }
    }
}

pub(crate) fn coverage_union(srid: u32, parts: Vec<Geom>) -> Result<Value, QueryError> {
    let op = "ST_COVERAGEUNION";
    let g = Geometry::new(srid, GeometryCollection(parts));
    require_planar(op, &g)?;
    let _charge = constructive::reserve(op, constructive::vertex_count(&g.geom))?;
    coverage_value(op, &g, &[])
}

fn coverage_value(op: &str, g: &Geometry, p: &[Value]) -> Result<Value, QueryError> {
    match coverage(op, g, p)? {
        None => Ok(Value::Null),
        Some(geom) => geom_to_value(Geometry::new(g.srid, geom)),
    }
}

// A closed, non-degenerate axis-aligned rectangle is simple by construction.
// Keep the original area check and use full validation for every other ring.
fn valid_face(g: &Geom) -> bool {
    if let Polygon(rings) = g {
        if let [r] = rings.as_slice() {
            if let [a, b, c, d, e] = r.as_slice() {
                if a == e
                    && a.x != c.x
                    && a.y != c.y
                    && ((a.x == b.x && b.y == c.y && c.x == d.x && d.y == a.y)
                        || (a.y == b.y && b.x == c.x && c.y == d.y && d.x == a.x))
                {
                    return ring_ok(r);
                }
            }
        }
    }
    is_valid(g)
}
fn coverage(op: &str, g: &Geometry, p: &[Value]) -> Result<Option<Geom>, QueryError> {
    let GeometryCollection(parts) = &g.geom else {
        return Err(invalid_gis_data(op));
    };
    if parts
        .iter()
        .any(|x| !matches!(x, Polygon(_) | MultiPolygon(_)) || x.is_empty() || !valid_face(x))
    {
        return Err(invalid_gis_data(op));
    }
    let t = p.first().map(|v| number(op, v)).transpose()?.unwrap_or(0.);
    let flag = match op {
        "ST_COVERAGEEDGES" => {
            if t > 2. || t.fract() != 0. {
                return Err(invalid_gis_data(op));
            }
            t as i32
        }
        "ST_COVERAGESIMPLIFY" => match p.get(1).map(|v| count(op, v)).transpose()?.unwrap_or(1) {
            0 => 1,
            1 => 0,
            _ => return Err(invalid_gis_data(op)),
        },
        "ST_COVERAGECLEAN" => {
            let snap = p.get(1).map(as_f64).transpose()?.unwrap_or(-1.);
            if !snap.is_finite() || (snap < 0. && snap != -1.) {
                return Err(invalid_gis_data(op));
            }
            let mode = match p
                .get(2)
                .map(text_of)
                .unwrap_or_default()
                .to_ascii_uppercase()
                .as_str()
            {
                "" if p.len() < 3 => 0,
                "MERGE_LONGEST_BORDER" => 0,
                "MERGE_MAX_AREA" => 1,
                "MERGE_MIN_AREA" => 2,
                "MERGE_MIN_INDEX" => 3,
                _ => return Err(invalid_gis_data(op)),
            };
            return native::clean(&g.geom, t, snap, mode).map(Some);
        }
        _ => 0,
    };
    native::coverage(op, &g.geom, t, flag)
}
pub(super) fn evaluate(op: &str, v: &[Value]) -> Result<Value, QueryError> {
    let mut g = geom_value(&v[0], op)?;
    require_planar(op, &g)?;
    let _charge = constructive::reserve(op, constructive::vertex_count(&g.geom))?;
    let p = &v[1..];
    if op.starts_with("ST_COVERAGE") || op.starts_with("ST_CLUSTER") {
        let parts = planar::parts(g.geom);
        if parts.iter().any(Geom::is_empty) {
            return Err(invalid_gis_data(op));
        }
        g.geom = GeometryCollection(parts);
        if op.starts_with("ST_COVERAGE") {
            return coverage_value(op, &g, p);
        }
        let ids = labels(op, &g.geom, p)?;
        if matches!(op, "ST_CLUSTERWITHIN" | "ST_CLUSTERINTERSECTING") {
            let mut groups = Vec::<Vec<Geom>>::new();
            for (id, member) in ids.into_iter().zip(planar::parts(g.geom)) {
                let i = id.ok_or_else(|| invalid_gis_data(op))?;
                if groups.len() <= i {
                    groups.resize_with(i + 1, Vec::new);
                }
                groups[i].push(member);
            }
            return geom_to_value(Geometry::new(
                g.srid,
                GeometryCollection(groups.into_iter().map(GeometryCollection).collect()),
            ));
        }
        return Ok(Value::Json(crate::engine::json::from_serde(
            &serde_json::json!(ids),
        )));
    }
    let blade = p.first().map(|x| geom_value(x, op)).transpose()?;
    if let Some(b) = &blade {
        if b.srid != g.srid {
            return Err(srid_mismatch(op, g.srid, b.srid));
        }
    }
    let _extra = blade
        .as_ref()
        .map(|x| constructive::reserve(op, constructive::vertex_count(&x.geom)))
        .transpose()?;
    native::advanced(op, &g, blade.as_ref().map(|b| &b.geom), 0., 0)
}

fn cluster_args(op: &str, params: &[Value]) -> Result<(f64, u32), QueryError> {
    let eps = params
        .first()
        .map(|v| number(op, v))
        .transpose()?
        .unwrap_or(0.);
    let min = params
        .get(1)
        .map(|v| count(op, v))
        .transpose()?
        .unwrap_or(1);
    Ok((eps, min.max(1)))
}

// Canonical SRID 0 points are already in GEOS input axes. Assemble a
// collection directly after validating every member. Reject the fast path
// as a whole on other encodings so diagnostics and row positions are stable.
fn point_window(
    op: &str,
    values: &[std::borrow::Cow<'_, Value>],
    params: &[Value],
    out: &mut [Value],
) -> Result<bool, QueryError> {
    let mut n = 0;
    for (i, v) in values.iter().enumerate() {
        if i % 1024 == 0 {
            check_cancelled()?;
        }
        match v.as_ref() {
            Value::Null => continue,
            Value::Geometry(bytes)
                if matches!(super::super::canonical_point(bytes), Some((0, _))) =>
            {
                n += 1
            }
            _ => return Ok(false),
        }
    }
    if n == 0 {
        return Ok(true);
    }
    let _charge = constructive::reserve(op, n)?;
    let (eps, min) = cluster_args(op, params)?;
    if min as usize > n {
        return Ok(true);
    }
    let ids = native::clusters_wkb(
        || {
            let mut bytes = Vec::with_capacity(9 + n * 21);
            bytes.push(1);
            bytes.extend_from_slice(&WKB_GEOMETRYCOLLECTION.to_le_bytes());
            bytes.extend_from_slice(&(n as u32).to_le_bytes());
            for v in values {
                if let Value::Geometry(b) = v.as_ref() {
                    bytes.extend_from_slice(&b[4..]);
                }
            }
            bytes
        },
        eps,
        min,
        n,
    )?;
    let slots = out
        .iter_mut()
        .zip(values)
        .filter(|(_, v)| !matches!(v.as_ref(), Value::Null));
    for ((slot, _), id) in slots.zip(ids) {
        if let Some(k) = id {
            *slot = Value::Int(k as i64);
        }
    }
    Ok(true)
}

pub(crate) fn window_values(
    op: &str,
    values: Vec<std::borrow::Cow<'_, Value>>,
    params: &[Value],
) -> Result<Vec<Value>, QueryError> {
    let spec = function_spec(op).ok_or_else(|| invalid_gis_data(op))?;
    if !(spec.min_args as usize..=spec.max_args as usize).contains(&(params.len() + 1)) {
        return Err(wrong_count(op));
    }
    let mut out = vec![Value::Null; values.len()];
    if params.iter().any(|v| matches!(v, Value::Null)) {
        return Ok(out);
    }
    if matches!(
        op,
        "ST_CLUSTERDBSCAN" | "ST_CLUSTERWITHINWIN" | "ST_CLUSTERINTERSECTINGWIN"
    ) && point_window(op, &values, params, &mut out)?
    {
        return Ok(out);
    }
    let mut parts = Vec::with_capacity(values.len());
    let mut rows = Vec::with_capacity(values.len());
    let mut srid = None;
    for (i, v) in values.into_iter().enumerate() {
        if matches!(v.as_ref(), Value::Null) {
            continue;
        }
        let g = geom_value(&v, op)?;
        require_planar(op, &g)?;
        if let Some(old) = srid {
            if old != g.srid {
                return Err(srid_mismatch(op, old, g.srid));
            }
        }
        srid = Some(g.srid);
        if !g.geom.is_empty() {
            parts.push(g.geom);
            rows.push(i);
        }
    }
    if rows.is_empty() {
        return Ok(out);
    }
    let g = Geometry::new(srid.unwrap(), GeometryCollection(parts));
    let _charge = constructive::reserve(op, constructive::vertex_count(&g.geom))?;
    if op.starts_with("ST_CLUSTER") {
        for (i, id) in rows.into_iter().zip(labels(op, &g.geom, params)?) {
            if let Some(k) = id {
                out[i] = Value::Int(k as i64);
            }
        }
    } else {
        if let Some(result) = coverage(op, &g, params)? {
            let parts = planar::parts(result);
            if parts.len() != rows.len() {
                return Err(invalid_gis_data(op));
            }
            for (i, part) in rows.into_iter().zip(parts) {
                if !part.is_empty() {
                    out[i] = geom_to_value(Geometry::new(g.srid, part))?;
                }
            }
        }
    }
    Ok(out)
}
