//! Geography edges follow the shorter great-circle arc. Determine contacts
//! and closest locations in 3D, then measure their separation on WGS84.
use super::*;
use crate::engine::cancel::check_cancelled;
use std::f64::consts::PI;

const EPS: f64 = 32. * f64::EPSILON;

#[derive(Clone, Copy)]
struct V(f64, f64, f64);
impl V {
    fn from(c: Coord) -> Self {
        let (s, t) = c.x.to_radians().sin_cos();
        let (y, x) = c.y.to_radians().sin_cos();
        Self(t * x, t * y, s)
    }
    fn coord(self) -> Coord {
        Coord {
            x: self.2.atan2(self.0.hypot(self.1)).to_degrees(),
            y: self.1.atan2(self.0).to_degrees(),
        }
    }
    fn dot(self, b: Self) -> f64 {
        self.0 * b.0 + self.1 * b.1 + self.2 * b.2
    }
    fn cross(self, b: Self) -> Self {
        Self(
            self.1 * b.2 - self.2 * b.1,
            self.2 * b.0 - self.0 * b.2,
            self.0 * b.1 - self.1 * b.0,
        )
    }
    fn scale(self, k: f64) -> Self {
        Self(self.0 * k, self.1 * k, self.2 * k)
    }
    fn minus(self, b: Self) -> Self {
        Self(self.0 - b.0, self.1 - b.1, self.2 - b.2)
    }
    fn norm(self) -> f64 {
        self.dot(self).sqrt()
    }
    fn unit(self) -> Option<Self> {
        let n = self.norm();
        (n > EPS).then(|| self.scale(1. / n))
    }
}

#[derive(Clone, Copy)]
struct Edge {
    a: V,
    b: V,
    n: Option<V>,
}
impl Edge {
    fn point(c: Coord) -> Self {
        let a = V::from(c);
        Self { a, b: a, n: None }
    }
    fn between(a: V, b: V) -> Result<Self, QueryError> {
        // Difference before cross product reduces cancellation on short edges.
        let n = a.cross(b.minus(a)).unit();
        if n.is_none() && a.dot(b) < 0. {
            return Err(geo_err(
                crate::error::catalog::ER_GIS_INVALID_DATA,
                "Antipodal endpoints do not define a unique geography edge".to_owned(),
            ));
        }
        Ok(Self { a, b, n })
    }
    fn on_arc(&self, p: V, n: V) -> bool {
        self.a.cross(p).dot(n) >= -EPS && p.cross(self.b).dot(n) >= -EPS
    }
    fn meets(&self, other: &Self) -> bool {
        let (Some(n), Some(m)) = (self.n, other.n) else {
            return false;
        };
        let Some(p) = n.cross(m).unit() else {
            return false;
        };
        [p, p.scale(-1.)]
            .into_iter()
            .any(|x| self.on_arc(x, n) && other.on_arc(x, m))
    }
    fn closest(&self, p: V) -> V {
        let Some(n) = self.n else {
            return self.a;
        };
        if let Some(q) = p.minus(n.scale(p.dot(n))).unit() {
            if self.on_arc(q, n) {
                return q;
            }
        }
        if p.minus(self.a).norm() <= p.minus(self.b).norm() {
            self.a
        } else {
            self.b
        }
    }
}

// Edges of each ring are contiguous. Record the smaller region's orientation
// to distinguish the two opposite windings of a pole and its antipode.
struct Ring {
    start: usize,
    end: usize,
    coords: smallvec::SmallVec<[Coord; 5]>,
    positive: std::sync::OnceLock<bool>,
}
impl Ring {
    fn contains(&self, edges: &[Edge], p: V) -> Result<bool, QueryError> {
        let mut sum = 0.;
        for (i, e) in edges[self.start..self.end].iter().enumerate() {
            if i % 256 == 0 {
                check_cancelled()?;
            }
            let a = p.cross(e.a);
            let b = p.cross(e.b);
            sum += p.dot(a.cross(b)).atan2(a.dot(b));
        }
        // Orientation only distinguishes a winding from its antipode.
        // Most probes wind around neither, so avoid all ellipsoid inverses
        // in that case. Keep the original coordinates for exact tie behavior.
        if sum.abs() <= PI {
            return Ok(false);
        }
        let positive = if let Some(&cached) = self.positive.get() {
            cached
        } else {
            let mut area = PolygonArea::new(ellipsoid(), Winding::CounterClockwise);
            for (i, c) in self.coords.iter().enumerate() {
                if i % 256 == 0 {
                    check_cancelled()?;
                }
                area.add_point(c.x, c.y);
            }
            *self.positive.get_or_init(|| area.compute(true).1 > 0.)
        };
        Ok(if positive { sum > PI } else { sum < -PI })
    }
}

#[derive(Default)]
struct Shape {
    edges: smallvec::SmallVec<[Edge; 4]>,
    rings: smallvec::SmallVec<[Ring; 1]>,
    polygons: smallvec::SmallVec<[std::ops::Range<usize>; 1]>,
    // One witness per connected component suffices after testing crossings.
    witnesses: smallvec::SmallVec<[V; 2]>,
}
impl Shape {
    fn point(&mut self, p: Coord) {
        let e = Edge::point(p);
        self.witnesses.push(e.a);
        self.edges.push(e);
    }
    fn line(&mut self, coords: &[Coord], ring: bool, hole: bool) -> Result<(), QueryError> {
        let Some(&first) = coords.first() else {
            return Ok(());
        };
        let mut prev = V::from(first);
        if !hole {
            self.witnesses.push(prev);
        }
        let start = self.edges.len();
        for (i, &c) in coords[1..].iter().enumerate() {
            if i % 256 == 0 {
                check_cancelled()?;
            }
            let b = V::from(c);
            self.edges.push(Edge::between(prev, b)?);
            prev = b;
        }
        if ring {
            self.rings.push(Ring {
                start,
                end: self.edges.len(),
                coords: smallvec::SmallVec::from_slice(coords),
                positive: Default::default(),
            });
        }
        Ok(())
    }
    fn polygon(&mut self, rings: &[Vec<Coord>]) -> Result<(), QueryError> {
        let start = self.rings.len();
        for (i, r) in rings.iter().enumerate() {
            self.line(r, true, i > 0)?;
        }
        if self.rings.len() > start {
            self.polygons.push(start..self.rings.len());
        }
        Ok(())
    }
    fn add(&mut self, g: &Geom) -> Result<(), QueryError> {
        check_cancelled()?;
        match g {
            Geom::Point(c) => self.point(*c),
            Geom::MultiPoint(cs) => {
                for (i, c) in cs.iter().enumerate() {
                    if i % 256 == 0 {
                        check_cancelled()?;
                    }
                    self.point(*c);
                }
            }
            Geom::LineString(l) => self.line(l, false, false)?,
            Geom::MultiLineString(ls) => {
                for l in ls {
                    self.line(l, false, false)?;
                }
            }
            Geom::Polygon(r) => self.polygon(r)?,
            Geom::MultiPolygon(ps) => {
                for p in ps {
                    self.polygon(p)?;
                }
            }
            Geom::GeometryCollection(gs) => {
                for g in gs {
                    self.add(g)?;
                }
            }
        }
        Ok(())
    }
    fn covers_any(&self, witnesses: &[V]) -> Result<bool, QueryError> {
        for range in &self.polygons {
            let rings = &self.rings[range.clone()];
            'point: for &p in witnesses {
                if !rings[0].contains(&self.edges, p)? {
                    continue;
                }
                for hole in &rings[1..] {
                    if hole.contains(&self.edges, p)? {
                        continue 'point;
                    }
                }
                return Ok(true);
            }
        }
        Ok(false)
    }
}

pub(in crate::engine::geo::sql) fn minimum(
    a: &Geom,
    b: &Geom,
    limit: Option<f64>,
) -> Result<f64, QueryError> {
    minimum_impl(a, b, limit, None, false)
}

/// A query-local probe. Prepare lazily so empty rows still short-circuit
/// and discrete point sets keep their original coordinates and tie rules.
pub(crate) struct GeographyProbe<'a> {
    geom: std::borrow::Cow<'a, Geom>,
    prepared: Prepared,
}
type Prepared = Option<(
    Shape,
    usize,
    crate::engine::executor::mem_budget::ScopedCharge,
)>;

impl<'a> GeographyProbe<'a> {
    pub(crate) fn new(geom: &'a Geom) -> Self {
        Self {
            geom: std::borrow::Cow::Borrowed(geom),
            prepared: None,
        }
    }

    pub(crate) fn owned(g: Geom) -> Self {
        Self {
            geom: std::borrow::Cow::Owned(g),
            prepared: None,
        }
    }
    pub(crate) fn within(
        &mut self,
        candidate: &Geom,
        r: f64,
        inclusive: bool,
    ) -> Result<bool, QueryError> {
        if candidate.is_empty() || self.geom.is_empty() {
            return Ok(false);
        }
        let d = minimum_impl(
            candidate,
            &self.geom,
            Some(if inclusive { r } else { r.next_down() }),
            Some(&mut self.prepared),
            false,
        )?;
        Ok(if inclusive { d <= r } else { d < r })
    }
    pub(crate) fn distance(&mut self, candidate: &Geom) -> Result<Option<f64>, QueryError> {
        if candidate.is_empty() || self.geom.is_empty() {
            return Ok(None);
        }
        minimum_impl(candidate, &self.geom, None, Some(&mut self.prepared), false).map(Some)
    }
}

// On WGS84 both principal radii of curvature lie inside [6.3, 6.41]
// million metres. Integrating the metric bounds along paths also bounds
// the inverse geodesic between the two selected locations. Only use this
// for a predicate, with a millimetre guard for floating-point roundoff.
// atan2 stays well conditioned near both coincident and antipodal pairs.
fn decisive_bound(p: V, q: V, limit: f64) -> Option<f64> {
    let angle = p.cross(q).norm().atan2(p.dot(q));
    let lower = angle * 6_300_000. - 0.001;
    let upper = angle * 6_410_000. + 0.001;
    if lower > limit {
        Some(lower)
    } else if upper < limit {
        Some(upper)
    } else {
        None
    }
}

fn discrete_distance(a: Coord, b: Coord, limit: Option<f64>) -> f64 {
    limit
        .and_then(|r| decisive_bound(V::from(a), V::from(b), r))
        .unwrap_or_else(|| distance(a, b))
}

fn minimum_impl(
    a: &Geom,
    b: &Geom,
    limit: Option<f64>,
    cache: Option<&mut Prepared>,
    sphere: bool,
) -> Result<f64, QueryError> {
    let discrete = |a: Coord, b: Coord| {
        if sphere {
            spherical(V::from(a), V::from(b))
        } else {
            discrete_distance(a, b, limit)
        }
    };
    if let (Geom::Point(x), Geom::Point(y)) = (a, b) {
        return Ok(discrete(*x, *y));
    }
    // Preserve the exact minimum over discrete point sets, including the
    // original coordinates (a 3D round trip would perturb radius ties).
    fn points(g: &Geom) -> Option<&[Coord]> {
        match g {
            Geom::Point(c) => Some(std::slice::from_ref(c)),
            Geom::MultiPoint(ps) => Some(ps),
            _ => None,
        }
    }
    if let (Some(left), Some(right)) = (points(a), points(b)) {
        let mut best = f64::INFINITY;
        for p in left {
            for (i, q) in right.iter().enumerate() {
                if i % 256 == 0 {
                    check_cancelled()?;
                }
                best = best.min(discrete(*p, *q));
                if best <= limit.unwrap_or(0.) {
                    return Ok(best);
                }
            }
        }
        return Ok(best);
    }
    let count = constructive::vertex_count(a);
    let probe_count = cache
        .as_ref()
        .and_then(|c| c.as_ref())
        .map_or_else(|| constructive::vertex_count(b), |(_, n, _)| *n);
    let mut left = Shape::default();
    let mut local = Shape::default();
    let _charge;
    let right = if let Some(cache) = cache {
        // Enforce the same combined vertex ceiling as an uncached pair.
        constructive::check_vertices("ST_DISTANCESPHEROID", count + probe_count)?;
        _charge = constructive::reserve("ST_DISTANCESPHEROID", count)?;
        left.add(a)?;
        if cache.is_none() {
            let held = constructive::reserve("ST_DISTANCESPHEROID", probe_count)?;
            local.add(b)?;
            *cache = Some((local, probe_count, held));
        }
        &cache.as_ref().unwrap().0
    } else {
        _charge = constructive::reserve("ST_DISTANCESPHEROID", count + probe_count)?;
        left.add(a)?;
        local.add(b)?;
        &local
    };
    if left.covers_any(&right.witnesses)? || right.covers_any(&left.witnesses)? {
        return Ok(0.);
    }
    // Geography selects the closest locations on the minor arcs before
    // the spheroid inverse. Comparing metre distances at each projection
    // would select a different edge in nearly equidistant holes.
    let mut closest = None;
    let mut best = f64::INFINITY;
    let mut work = 0usize;
    for x in &left.edges {
        for y in &right.edges {
            work += 1;
            if work % 256 == 0 {
                check_cancelled()?;
            }
            if x.meets(y) {
                return Ok(0.);
            }
            // Non-crossing minor arcs have a closest pair at an endpoint
            // and its projection on the other arc (possibly another endpoint).
            let mut consider = |p: V, e: &Edge| {
                let q = e.closest(p);
                let chord = p.minus(q).norm();
                if chord < best {
                    best = chord;
                    closest = Some((p, q));
                }
            };
            consider(x.a, y);
            if x.n.is_some() && y.n.is_some() {
                consider(x.b, y);
                consider(y.a, x);
                consider(y.b, x);
            } else if x.n.is_some() {
                consider(y.a, x);
            }
            if best <= EPS {
                return Ok(0.);
            }
        }
    }
    let (p, q) = closest.ok_or_else(|| invalid_gis_data("ST_DISTANCESPHEROID"))?;
    if sphere {
        return Ok(spherical(p, q));
    }
    if let Some(d) = limit.and_then(|r| decisive_bound(p, q, r)) {
        return Ok(d);
    }
    Ok(distance(p.coord(), q.coord()))
}

fn spherical(p: V, q: V) -> f64 {
    p.cross(q).norm().atan2(p.dot(q)) * 6_371_008.771_415_059
}

// A gnomonic projection maps minor arcs to line segments. Restrict both
// operands to the same open hemisphere, away from its singular horizon.
fn covers(mut a: Geometry, mut b: Geometry) -> Result<Value, QueryError> {
    // Points can be tested directly, even on a hole edge or across the horizon.
    let points = match &b.geom {
        Geom::Point(p) => Some(std::slice::from_ref(p)),
        Geom::MultiPoint(ps) => Some(ps.as_slice()),
        _ => None,
    };
    if let Some(ps) = points {
        let mut shape = Shape::default();
        shape.add(&a.geom)?;
        for &c in ps {
            check_cancelled()?;
            let p = V::from(c);
            if !shape.covers_any(&[p])?
                && !shape
                    .edges
                    .iter()
                    .any(|e| p.minus(e.closest(p)).norm() <= EPS)
            {
                return Ok(Value::Int(0));
            }
        }
        return Ok(Value::Int(1));
    }
    let mut sum = V(0., 0., 0.);
    for g in [&a, &b] {
        g.geom.for_each_coord(&mut |c| {
            let p = V::from(c);
            sum = sum.minus(p.scale(-1.));
        });
    }
    let unsupported = || {
        geo_err(
            crate::error::catalog::ER_NOT_IMPLEMENTED_FOR_GEOGRAPHIC_SRS,
            "Geographic coverage requires a common open hemisphere",
        )
    };
    let center = sum.unit().ok_or_else(unsupported)?;
    let axis = if center.2.abs() < 0.8 {
        V(0., 0., 1.)
    } else {
        V(1., 0., 0.)
    };
    let east = axis.cross(center).unit().ok_or_else(unsupported)?;
    let north = center.cross(east);
    for g in [&mut a, &mut b] {
        let mut outside = false;
        g.geom.for_each_coord_mut(&mut |c| {
            let p = V::from(*c);
            let d = p.dot(center);
            if d < 1e-7 {
                outside = true;
                return;
            }
            c.x = p.dot(east) / d;
            c.y = p.dot(north) / d;
        });
        if outside {
            return Err(unsupported());
        }
        g.srid = 0;
    }
    relation("ST_COVERS", &a, &b, None)
}

fn perimeter(g: &Geom) -> Result<f64, QueryError> {
    match g {
        Geom::Polygon(rings) => rings.iter().map(|r| geodesic_length(r)).sum(),
        Geom::MultiPolygon(polys) => polys.iter().flatten().map(|r| geodesic_length(r)).sum(),
        Geom::GeometryCollection(gs) => gs.iter().map(perimeter).sum(),
        _ => Ok(0.),
    }
}
pub(in crate::engine::geo::sql) fn geographic(op: &str, v: &[Value]) -> Result<Value, QueryError> {
    let mut a = geom_value(&v[0], op)?;
    if a.srid != 4326 {
        return Err(geo_err(
            crate::error::catalog::ER_WRONG_ARGUMENTS,
            format!("{op} requires SRID 4326"),
        ));
    }
    if op == "ST_PERIMETERSPHEROID" {
        return Ok(Value::Double(perimeter(&a.geom)?));
    }
    let mut b = if op == "ST_BUFFERSPHEROID" {
        None
    } else {
        Some(geom_value(&v[1], op)?)
    };
    if let Some(other) = &b {
        if other.srid != 4326 {
            return Err(srid_mismatch(op, a.srid, other.srid));
        }
        if a.geom.is_empty() || other.geom.is_empty() {
            return if op == "ST_INTERSECTIONSPHEROID" {
                geom_to_value(Geometry::new(4326, Geom::GeometryCollection(vec![])))
            } else {
                Ok(Value::Int(0))
            };
        }
        if op == "ST_INTERSECTSSPHEROID" {
            return Ok(Value::Int(
                (minimum_impl(&a.geom, &other.geom, Some(1e-5), None, true)? <= 1e-5) as i64,
            ));
        }
    }
    let _charge = constructive::reserve(
        op,
        constructive::vertex_count(&a.geom)
            + b.as_ref()
                .map_or(0, |x| constructive::vertex_count(&x.geom)),
    )?;
    if matches!(op, "ST_COVERSSPHEROID" | "ST_COVEREDBYSPHEROID") {
        let b = b.unwrap();
        return if op == "ST_COVERSSPHEROID" {
            covers(a, b)
        } else {
            covers(b, a)
        };
    }
    let distance = if b.is_none() { as_f64(&v[1])? } else { 0. };
    let segments = v.get(2).map(as_i64).transpose()?.unwrap_or(8);
    if !distance.is_finite() || distance.abs() > 100_000. || !(1..=256).contains(&segments) {
        return Err(invalid_gis_data(op));
    }
    let Some(mut m) = a.geom.mbr() else {
        return geom_to_value(a);
    };
    if let Some(other) = b.as_ref().and_then(|g| g.geom.mbr()) {
        m = m.union(&other);
    }
    if m.minx < -80. || m.maxx > 84. || m.maxy - m.miny > 6. || m.maxx - m.minx > 8. {
        return Err(geo_err(
            crate::error::catalog::ER_NOT_IMPLEMENTED_FOR_GEOGRAPHIC_SRS,
            format!("{op} requires a compact UTM domain"),
        ));
    }
    let zone = (((m.miny.midpoint(m.maxy) + 180.) / 6.).floor() as u32).min(59) + 1;
    let epsg = if m.minx + m.maxx >= 0. {
        32600 + zone
    } else {
        32700 + zone
    };
    native::local_projection(&mut a, epsg, false)?;
    a.srid = 0;
    if let Some(mut other) = b.take() {
        native::local_projection(&mut other, epsg, false)?;
        a.geom = native::operate("ST_INTERSECTION", &a.geom, Some(&other.geom))?;
    } else {
        let _scratch = constructive::reserve(
            op,
            constructive::vertex_count(&a.geom).saturating_mul(segments as usize * 4 + 4),
        )?;
        a = geom_value(
            &native::advanced(op, &a, None, distance, segments as i32)?,
            op,
        )?;
    }
    native::local_projection(&mut a, epsg, true)?;
    a.srid = 4326;
    if a.geom.mbr().is_some_and(|m| m.maxy - m.miny > 180.) {
        return Err(invalid_gis_data(op));
    }
    geom_to_value(a)
}
