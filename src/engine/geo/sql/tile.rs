//! XYZ envelopes, planar grids and vector tile v2 encoding.
use super::*;
use crate::engine::cancel::check_cancelled;
use serde_json::{json, Value as Json};
use std::collections::HashMap;
use Geom::*;

fn bad() -> QueryError {
    invalid_gis_data("tile or grid")
}
fn bounded(v: &Value, min: i32, max: i32) -> Result<i32, QueryError> {
    let n = as_f64(v)?;
    if n.fract() != 0. || n < min as f64 || n > max as f64 {
        return Err(bad());
    }
    Ok(n as i32)
}
fn rect(x: f64, y: f64, r: f64, t: f64) -> Geom {
    Polygon(vec![vec![
        Coord { x, y },
        Coord { x, y: t },
        Coord { x: r, y: t },
        Coord { x: r, y },
        Coord { x, y },
    ]])
}
fn envelope(v: &[Value]) -> Result<Value, QueryError> {
    let z = bounded(&v[0], 0, 30)?;
    let n = 1i32 << z;
    let x = bounded(&v[1], 0, n - 1)? as f64;
    let y = bounded(&v[2], 0, n - 1)? as f64;
    let a = 20_037_508.342_789_244;
    let (m, srid) = if let Some(world) = v.get(3) {
        let world = geom_value(world, "ST_TileEnvelope")?;
        require_planar("ST_TileEnvelope", &world)?;
        (world.geom.mbr().ok_or_else(bad)?, world.srid)
    } else {
        (wodenbase_geo::Mbr::new(-a, -a, a, a), 3857)
    };
    let margin = v.get(4).map(as_f64).transpose()?.unwrap_or(0.);
    let dx = (m.maxx - m.minx) / n as f64;
    let dy = (m.maxy - m.miny) / n as f64;
    if dx <= 0. || dy <= 0. || !margin.is_finite() || margin <= -0.5 {
        return Err(bad());
    }
    let l = (m.minx + dx * (x - margin)).max(m.minx);
    let r = (m.minx + dx * (x + 1. + margin)).min(m.maxx);
    geom_to_value(Geometry::new(
        srid,
        rect(
            l,
            (m.maxy - dy * (y + 1. + margin)).max(m.miny),
            r,
            (m.maxy - dy * (y - margin)).min(m.maxy),
        ),
    ))
}

fn cell(hex: bool, size: f64, i: i32, j: i32, o: Coord) -> Geom {
    let x = i as f64;
    let y = j as f64;
    if !hex {
        return rect(
            o.x + size * x,
            o.y + size * y,
            o.x + size * (x + 1.),
            o.y + size * (y + 1.),
        );
    }
    let h = 3f64.sqrt() * 0.5;
    let y = 2. * y + (i & 1) as f64;
    Polygon(vec![[
        (-1., 0.),
        (-0.5, -1.),
        (0.5, -1.),
        (1., 0.),
        (0.5, 1.),
        (-0.5, 1.),
        (-1., 0.),
    ]
    .into_iter()
    .map(|(dx, dy)| Coord {
        x: o.x + size * (1.5 * x + dx),
        y: o.y + size * h * (y + dy),
    })
    .collect()])
}
fn grid(op: &str, v: &[Value]) -> Result<Value, QueryError> {
    let hex = op.starts_with("ST_HEX");
    let size = as_f64(&v[0])?;
    if !size.is_finite() || size <= 0. {
        return Err(bad());
    }
    let zero = Coord { x: 0., y: 0. };
    if !op.ends_with("GRID") {
        let (origin, srid) = if let Some(o) = v.get(3) {
            let g = geom_value(o, op)?;
            require_planar(op, &g)?;
            let Point(p) = g.geom else { return Err(bad()) };
            (p, g.srid)
        } else {
            (zero, 0)
        };
        return geom_to_value(Geometry::new(
            srid,
            cell(
                hex,
                size,
                bounded(&v[1], i32::MIN, i32::MAX)?,
                bounded(&v[2], i32::MIN, i32::MAX)?,
                origin,
            ),
        ));
    }
    let bounds = geom_value(&v[1], op)?;
    require_planar(op, &bounds)?;
    let Some(m) = bounds.geom.mbr() else {
        return geom_to_value(Geometry::new(bounds.srid, GeometryCollection(vec![])));
    };
    let interval = |a: f64, b: f64| -> Result<_, QueryError> {
        if !a.is_finite() || !b.is_finite() || a < i32::MIN as f64 || b > i32::MAX as f64 {
            return Err(bad());
        }
        Ok(a as i32..=b as i32)
    };
    let xs = if hex {
        interval(
            ((m.minx / size - 1.) / 1.5).ceil(),
            ((m.maxx / size + 1.) / 1.5).floor(),
        )?
    } else {
        interval((m.minx / size).floor(), (m.maxx / size).floor())?
    };
    let ys = |odd: i32| {
        if hex {
            let scale = size * 3f64.sqrt();
            interval(
                (m.miny / scale + 0.5 - odd as f64 * 0.5).floor(),
                (m.maxy / scale + 0.5 - odd as f64 * 0.5).floor(),
            )
        } else {
            interval((m.miny / size).floor(), (m.maxy / size).floor())
        }
    };
    let n = xs
        .size_hint()
        .0
        .saturating_mul(ys(0)?.size_hint().0.max(ys(1)?.size_hint().0));
    let _charge = constructive::reserve(op, n.saturating_mul(if hex { 7 } else { 5 }))?;
    let mut cells = Vec::with_capacity(n);
    for i in xs {
        for j in ys(i & 1)? {
            if cells.len() % 256 == 0 {
                check_cancelled()?;
            }
            cells.push(cell(hex, size, i, j, zero));
        }
    }
    geom_to_value(Geometry::new(bounds.srid, GeometryCollection(cells)))
}

fn extent(v: Option<&Value>) -> Result<i32, QueryError> {
    v.map(|x| bounded(x, 1, 1 << 24)).unwrap_or(Ok(4096))
}
fn convert(v: &[Value]) -> Result<Value, QueryError> {
    let op = "ST_AsMVTGeom";
    let mut a = geom_value(&v[0], op)?;
    let b = geom_value(&v[1], op)?;
    if a.srid != b.srid {
        return Err(srid_mismatch(op, a.srid, b.srid));
    }
    require_planar(op, &a)?;
    let m = b.geom.mbr().ok_or_else(bad)?;
    let e = extent(v.get(2))? as f64;
    let pad = v
        .get(3)
        .map(|x| bounded(x, 0, 1 << 24))
        .transpose()?
        .unwrap_or(256) as f64;
    let clip = v.get(4).map(|x| bounded(x, 0, 1)).transpose()?.unwrap_or(1) != 0;
    let dx = m.maxx - m.minx;
    let dy = m.maxy - m.miny;
    if dx <= 0. || dy <= 0. || !dx.is_finite() || !dy.is_finite() {
        return Err(bad());
    }
    let _charge = constructive::reserve(op, constructive::vertex_count(&a.geom))?;
    a.geom.for_each_coord_mut(&mut |p| {
        p.x = (p.x - m.minx) * e / dx;
        p.y = (m.maxy - p.y) * e / dy;
    });
    let Some(m) = a.geom.mbr() else {
        return Ok(Value::Null);
    };
    if ![m.minx, m.maxx, m.miny, m.maxy]
        .iter()
        .all(|x| x.is_finite())
    {
        return Err(bad());
    }
    if clip {
        let border = wodenbase_geo::Mbr::new(-pad, -pad, e + pad, e + pad);
        if !border.intersects(&m) {
            return Ok(Value::Null);
        }
        if !border.contains(&m) {
            a.geom = native::operate(
                "ST_INTERSECTION",
                &a.geom,
                Some(&rect(-pad, -pad, e + pad, e + pad)),
            )?;
        }
    }
    if let Point(p) = &mut a.geom {
        p.x = p.x.round_ties_even();
        p.y = p.y.round_ties_even();
        return geom_to_value(a);
    }
    let rounded = native::advanced("ST_REDUCEPRECISION", &a, None, 1., 0)?;
    let g = geom_value(&rounded, op)?;
    if g.geom.is_empty() {
        return Ok(Value::Null);
    }
    if matches!(g.geom, GeometryCollection(_)) {
        return planar::eval("ST_COLLECTIONEXTRACT", &[rounded]);
    }
    Ok(rounded)
}

pub(super) fn evaluate(op: &str, v: &[Value]) -> Result<Value, QueryError> {
    match op {
        "ST_TILEENVELOPE" => envelope(v),
        "ST_ASMVTGEOM" => convert(v),
        "ST_MVTFEATURE" => feature(v),
        "ST_ASMVT" if v.len() == 1 => encode(&v[0]),
        "ST_ASMVT" => Err(wrong_count(op)),
        _ => grid(op, v),
    }
}

// Vector tile v2 uses a shared delta cursor across the paths of a feature.
// Polygon exterior rings wind clockwise in the downward-positive Y axis.
type Pixel = (i32, i32);
fn pixel(p: Coord) -> Result<Pixel, QueryError> {
    if p.x.abs() > 1e9 || p.y.abs() > 1e9 || p.x.fract() != 0. || p.y.fract() != 0. {
        return Err(bad());
    }
    Ok((p.x as i32, p.y as i32))
}
fn zigzag(x: i64) -> u64 {
    ((x << 1) ^ (x >> 63)) as u64
}
#[derive(Default)]
struct Commands {
    cursor: Pixel,
    words: Vec<u32>,
}
impl Commands {
    fn delta(&mut self, p: Pixel) {
        self.words.push(zigzag((p.0 - self.cursor.0) as i64) as u32);
        self.words.push(zigzag((p.1 - self.cursor.1) as i64) as u32);
        self.cursor = p;
    }
    fn path(&mut self, line: &[Coord], hole: Option<bool>) -> Result<(), QueryError> {
        check_cancelled()?;
        let mut pts = line
            .iter()
            .copied()
            .map(pixel)
            .collect::<Result<Vec<_>, _>>()?;
        pts.dedup();
        if let Some(inner) = hole {
            if pts.len() < 4 || pts.first() != pts.last() {
                return Err(bad());
            }
            let area = pts
                .windows(2)
                .map(|p| p[0].0 as i128 * p[1].1 as i128 - p[1].0 as i128 * p[0].1 as i128)
                .sum::<i128>();
            if area == 0 {
                return Err(bad());
            }
            if (area < 0) != inner {
                pts.reverse();
            }
            pts.pop();
        }
        if pts.len() < 2 {
            return Err(bad());
        }
        self.words.push(9);
        self.delta(pts[0]);
        self.words.push(((pts.len() as u32 - 1) << 3) | 2);
        for &p in &pts[1..] {
            self.delta(p);
        }
        if hole.is_some() {
            self.words.push(15);
        }
        Ok(())
    }
    fn poly(&mut self, rings: &[Vec<Coord>]) -> Result<(), QueryError> {
        for (i, r) in rings.iter().enumerate() {
            self.path(r, Some(i != 0))?;
        }
        Ok(())
    }
    fn geometry(&mut self, g: &Geom) -> Result<i32, QueryError> {
        Ok(match g {
            Point(c) => {
                self.words.push(9);
                self.delta(pixel(*c)?);
                1
            }
            MultiPoint(ps) => {
                self.words.push((ps.len() as u32) << 3 | 1);
                for &p in ps {
                    self.delta(pixel(p)?);
                }
                1
            }
            LineString(l) => {
                self.path(l, None)?;
                2
            }
            MultiLineString(ls) => {
                for l in ls {
                    self.path(l, None)?;
                }
                2
            }
            Polygon(p) => {
                self.poly(p)?;
                3
            }
            MultiPolygon(ps) => {
                for p in ps {
                    self.poly(p)?;
                }
                3
            }
            _ => return Err(bad()),
        })
    }
}

struct Feature {
    name: String,
    extent: i32,
    id: Option<u64>,
    attrs: Json,
    kind: i32,
    commands: Vec<u32>,
}

fn prepare_feature(geometry: &Value, args: &[Value]) -> Result<Option<Feature>, QueryError> {
    if matches!(geometry, Value::Null) {
        return Ok(None);
    }
    let point = match geometry {
        Value::Geometry(v) => super::super::canonical_point(v),
        _ => None,
    };
    let g = if let Some((0, p)) = point {
        Geometry::new(0, Geom::Point(p))
    } else {
        let g = geom_value(geometry, "ST_AsMVT")?;
        require_planar("ST_AsMVT", &g)?;
        g
    };
    if g.geom.is_empty() {
        return Ok(None);
    }
    let _charge = constructive::reserve("ST_AsMVT", constructive::vertex_count(&g.geom))?;
    let name = args
        .first()
        .map(text_of)
        .unwrap_or_else(|| "default".into());
    if name.is_empty() || matches!(args.first(), Some(Value::Null)) {
        return Err(bad());
    }
    let extent = extent(args.get(1))?;
    let id = match args.get(2) {
        None | Some(Value::Null) => None,
        Some(Value::UInt(i)) => Some(*i),
        Some(Value::Int(i)) => u64::try_from(*i).ok(),
        Some(x) => Some(text_of(x).parse::<u64>().map_err(|_| bad())?),
    };
    let attrs = match args.get(3) {
        None | Some(Value::Null) => json!({}),
        Some(Value::Json(j)) => crate::engine::json::to_serde(j)?,
        Some(x) => serde_json::from_str(&text_of(x)).map_err(|_| bad())?,
    };
    if !attrs.is_object() {
        return Err(bad());
    }
    let mut cmd = Commands::default();
    let kind = cmd.geometry(&g.geom)?;
    Ok(Some(Feature {
        name,
        extent,
        id,
        attrs,
        kind,
        commands: cmd.words,
    }))
}

fn feature(v: &[Value]) -> Result<Value, QueryError> {
    let Some(f) = prepare_feature(&v[0], &v[1..])? else {
        return Ok(Value::Null);
    };
    let j = json!([f.name, f.extent, f.id, f.attrs, f.kind, f.commands]);
    Ok(Value::Json(crate::engine::json::from_serde(&j)))
}

fn varint(mut n: u64, out: &mut Vec<u8>) {
    while n >= 128 {
        out.push(n as u8 | 128);
        n >>= 7;
    }
    out.push(n as u8);
}
fn bytes(tag: u8, data: &[u8], out: &mut Vec<u8>) {
    out.push(tag << 3 | 2);
    varint(data.len() as u64, out);
    out.extend_from_slice(data);
}
fn integer(tag: u8, n: u64, out: &mut Vec<u8>) {
    out.push(tag << 3);
    varint(n, out);
}
fn attribute(value: &Json) -> Result<Vec<u8>, QueryError> {
    let mut out = vec![];
    match value {
        Json::Bool(v) => integer(7, *v as u64, &mut out),
        Json::String(s) => bytes(1, s.as_bytes(), &mut out),
        Json::Number(n) => {
            if let Some(i) = n.as_u64() {
                integer(5, i, &mut out)
            } else if let Some(i) = n.as_i64() {
                integer(6, zigzag(i), &mut out)
            } else {
                out.push(25);
                out.extend_from_slice(&n.as_f64().ok_or_else(bad)?.to_le_bytes())
            }
        }
        _ => return Err(bad()),
    }
    Ok(out)
}
// Each group owns a binary command stream and two dictionaries. Keep tag
// IDs separate until finalization so merging a partial aggregate only
// remaps IDs and never decodes or requantizes geometry.
#[derive(Clone, Default)]
pub(crate) struct TileLayer {
    config: Option<(String, i32)>,
    keys: HashMap<String, usize>,
    values: HashMap<Vec<u8>, usize>,
    dict_bytes: usize,
    bodies: Vec<u8>,
    tags: Vec<(usize, usize)>,
    ends: Vec<(usize, usize)>,
}

impl TileLayer {
    fn set_layer(&mut self, name: String, extent: i32) -> Result<(), QueryError> {
        if let Some((prev, size)) = &self.config {
            if prev != &name || *size != extent {
                return Err(bad());
            }
        } else {
            self.config = Some((name, extent));
        }
        Ok(())
    }

    fn key(&mut self, key: &str) -> usize {
        if let Some(&id) = self.keys.get(key) {
            return id;
        }
        let id = self.keys.len();
        self.dict_bytes += key.len();
        self.keys.insert(key.to_owned(), id);
        id
    }

    fn value(&mut self, value: Vec<u8>) -> usize {
        let next = self.values.len();
        *self.values.entry(value).or_insert_with_key(|v| {
            self.dict_bytes += v.capacity();
            next
        })
    }

    pub(crate) fn push(&mut self, geom: &Value, args: &[Value]) -> Result<(), QueryError> {
        let Some(f) = prepare_feature(geom, args)? else {
            return Ok(());
        };
        self.append(f)
    }

    fn append(&mut self, f: Feature) -> Result<(), QueryError> {
        self.set_layer(f.name, f.extent)?;
        for (key, val) in f.attrs.as_object().ok_or_else(bad)? {
            if !val.is_null() {
                let k = self.key(key);
                let v = self.value(attribute(val)?);
                self.tags.push((k, v));
            }
        }
        if let Some(id) = f.id {
            integer(1, id, &mut self.bodies);
        }
        integer(3, f.kind as u64, &mut self.bodies);
        // Reserve the length field, moving the payload only when needed.
        self.bodies.push(4 << 3 | 2);
        let pos = self.bodies.len();
        self.bodies.push(0);
        for word in f.commands {
            varint(word as u64, &mut self.bodies);
        }
        let n = self.bodies.len() - pos - 1;
        if n < 128 {
            self.bodies[pos] = n as u8;
        } else {
            let extra = (usize::BITS - n.leading_zeros() - 1) as usize / 7;
            let end = self.bodies.len();
            self.bodies.resize(end + extra, 0);
            self.bodies.copy_within(pos + 1..end, pos + 1 + extra);
            let mut len = n;
            for byte in &mut self.bodies[pos..=pos + extra] {
                *byte = if len >= 128 {
                    len as u8 | 128
                } else {
                    len as u8
                };
                len >>= 7;
            }
        }
        self.ends.push((self.bodies.len(), self.tags.len()));
        Ok(())
    }

    pub(crate) fn merge(&mut self, other: Self) -> Result<(), QueryError> {
        let Some((name, extent)) = other.config else {
            return Ok(());
        };
        self.set_layer(name, extent)?;
        let mut keys = vec![0; other.keys.len()];
        let mut vals = vec![0; other.values.len()];
        for (s, i) in other.keys {
            keys[i] = self.key(&s);
        }
        for (s, i) in other.values {
            vals[i] = self.value(s);
        }
        let (base, tag_base) = (self.bodies.len(), self.tags.len());
        self.bodies.extend(other.bodies);
        self.tags
            .extend(other.tags.into_iter().map(|(k, v)| (keys[k], vals[v])));
        self.ends.extend(
            other
                .ends
                .into_iter()
                .map(|(b, t)| (base + b, tag_base + t)),
        );
        Ok(())
    }

    pub(crate) fn heap_bytes(&self) -> usize {
        self.dict_bytes
            + self.config.as_ref().map_or(0, |c| c.0.capacity())
            + self.bodies.capacity()
            + (self.tags.capacity() + self.ends.capacity()) * std::mem::size_of::<(usize, usize)>()
            + (self.keys.capacity() + self.values.capacity()) * 48
    }

    pub(crate) fn finish(self) -> Result<Value, QueryError> {
        let Some((name, extent)) = self.config else {
            return Ok(Value::Bytes(vec![]));
        };
        let mut charge = crate::engine::executor::mem_budget::ScopedCharge::new(0);
        charge.add_non_spillable(
            self.bodies
                .len()
                .saturating_add(self.dict_bytes)
                .saturating_add(self.tags.len().saturating_mul(20))
                .saturating_add(self.ends.len().saturating_mul(12))
                .saturating_add((self.keys.len() + self.values.len()).saturating_mul(32))
                .saturating_add(name.len())
                .saturating_mul(3),
        )?;
        let mut layer = Vec::with_capacity(self.bodies.len());
        integer(15, 2, &mut layer);
        bytes(1, name.as_bytes(), &mut layer);
        integer(5, extent as u64, &mut layer);
        let mut keys = vec![""; self.keys.len()];
        for (key, &id) in &self.keys {
            keys[id] = key;
        }
        for key in keys {
            bytes(3, key.as_bytes(), &mut layer);
        }
        let mut vals = vec![&[][..]; self.values.len()];
        for (value, &id) in &self.values {
            vals[id] = value;
        }
        for value in vals {
            bytes(4, value, &mut layer);
        }
        let (mut start, mut tag_start) = (0, 0);
        let mut tags = Vec::new();
        let mut body = Vec::new();
        for (end, tag_end) in self.ends {
            check_cancelled()?;
            body.clear();
            body.extend_from_slice(&self.bodies[start..end]);
            if tag_end != tag_start {
                tags.clear();
                for &(k, v) in &self.tags[tag_start..tag_end] {
                    varint(k as u64, &mut tags);
                    varint(v as u64, &mut tags);
                }
                bytes(2, &tags, &mut body);
            }
            bytes(2, &body, &mut layer);
            (start, tag_start) = (end, tag_end);
        }
        let mut out = Vec::with_capacity(layer.len() + 12);
        bytes(3, &layer, &mut out);
        Ok(Value::Bytes(out))
    }
}

// Keep the scalar adapter for older lowered expressions in stored metadata.
fn encode(v: &Value) -> Result<Value, QueryError> {
    let Value::Json(raw) = v else {
        return if matches!(v, Value::Null) {
            Ok(Value::Bytes(vec![]))
        } else {
            Err(bad())
        };
    };
    let mut scratch = crate::engine::executor::mem_budget::ScopedCharge::new(0);
    scratch.add_non_spillable(raw.len().saturating_mul(16))?;
    let data = crate::engine::json::to_serde(raw)?;
    let mut layer = TileLayer::default();
    for row in data.as_array().ok_or_else(bad)? {
        check_cancelled()?;
        if !row.is_null() {
            let (name, extent, id, attrs, kind, commands) =
                serde_json::from_value(row.clone()).map_err(|_| bad())?;
            layer.append(Feature {
                name,
                extent,
                id,
                attrs,
                kind,
                commands,
            })?;
        }
    }
    layer.finish()
}
