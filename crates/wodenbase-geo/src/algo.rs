//! Planar geometric algorithms: area, length, distance (planar + spherical),
//! centroid, envelope, convex hull, plus the point-in-polygon and
//! segment-intersection primitives shared with the topological-relation
//! engine in [`super::relate`].
//!
//! Incidence and hull predicates use adaptive robust orientation so translating
//! or scaling coordinates cannot change their topology.

use super::types::*;
use geo::kernels::{Kernel, Orientation, RobustKernel};

// ---------------------------------------------------------------------------
// Low-level primitives
// ---------------------------------------------------------------------------

/// Where a point sits relative to a polygon-with-holes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Containment {
    Inside,
    Boundary,
    Outside,
}

#[inline]
fn coord_dist(a: Coord, b: Coord) -> f64 {
    (a.x - b.x).hypot(a.y - b.y)
}

#[inline]
fn orientation(a: Coord, b: Coord, c: Coord) -> Orientation {
    RobustKernel::orient2d(
        geo::Coord { x: a.x, y: a.y },
        geo::Coord { x: b.x, y: b.y },
        geo::Coord { x: c.x, y: c.y },
    )
}

/// True when `p` lies on the closed segment `a`–`b`.
pub fn on_segment(p: Coord, a: Coord, b: Coord) -> bool {
    p.x >= a.x.min(b.x)
        && p.x <= a.x.max(b.x)
        && p.y >= a.y.min(b.y)
        && p.y <= a.y.max(b.y)
        && orientation(a, b, p) == Orientation::Collinear
}

/// Proper or improper intersection test for two closed segments.
pub fn segments_intersect(a: Coord, b: Coord, c: Coord, d: Coord) -> bool {
    let ab_c = orientation(a, b, c);
    let ab_d = orientation(a, b, d);
    let cd_a = orientation(c, d, a);
    let cd_b = orientation(c, d, b);
    (ab_c != Orientation::Collinear
        && ab_d != Orientation::Collinear
        && ab_c != ab_d
        && cd_a != Orientation::Collinear
        && cd_b != Orientation::Collinear
        && cd_a != cd_b)
        || on_segment(a, c, d)
        || on_segment(b, c, d)
        || on_segment(c, a, b)
        || on_segment(d, a, b)
}

pub fn point_in_polygon(point: Coord, rings: &[Vec<Coord>]) -> Containment {
    let Some(exterior) = rings.first() else {
        return Containment::Outside;
    };
    let position = ring_point_position(exterior, point);
    if position != Containment::Inside {
        return position;
    }
    for hole in &rings[1..] {
        match ring_point_position(hole, point) {
            Containment::Inside => return Containment::Outside,
            Containment::Boundary => return Containment::Boundary,
            Containment::Outside => {}
        }
    }
    Containment::Inside
}

/// Robust winding-number classification without ray-intersection division.
/// Half-open crossings count shared vertices once; collinear edges retain
/// exact boundary semantics at every coordinate scale and ring orientation.
fn ring_point_position(ring: &[Coord], point: Coord) -> Containment {
    let mut winding = 0i64;
    for (&a, &b) in ring
        .iter()
        .zip(ring.iter().cycle().skip(1))
        .take(ring.len())
    {
        if a.y <= point.y {
            if b.y >= point.y {
                let orientation = orientation(a, b, point);
                if orientation == Orientation::CounterClockwise && b.y != point.y {
                    winding += 1;
                } else if orientation == Orientation::Collinear
                    && point.x >= a.x.min(b.x)
                    && point.x <= a.x.max(b.x)
                {
                    return Containment::Boundary;
                }
            }
        } else if b.y <= point.y {
            let orientation = orientation(a, b, point);
            if orientation == Orientation::Clockwise {
                winding -= 1;
            } else if orientation == Orientation::Collinear
                && point.x >= a.x.min(b.x)
                && point.x <= a.x.max(b.x)
            {
                return Containment::Boundary;
            }
        }
    }
    if winding == 0 {
        Containment::Outside
    } else {
        Containment::Inside
    }
}

// ---------------------------------------------------------------------------
// Area / length
// ---------------------------------------------------------------------------

fn ring_signed_area(ring: &[Coord]) -> f64 {
    let n = ring.len();
    if n < 3 {
        return 0.0;
    }
    let mut sum = 0.0;
    let mut j = n - 1;
    for i in 0..n {
        sum += (ring[j].x - ring[0].x) * (ring[i].y - ring[0].y)
            - (ring[i].x - ring[0].x) * (ring[j].y - ring[0].y);
        j = i;
    }
    sum / 2.0
}

fn polygon_area(rings: &[Vec<Coord>]) -> f64 {
    if rings.is_empty() {
        return 0.0;
    }
    let mut a = ring_signed_area(&rings[0]).abs();
    for hole in &rings[1..] {
        a -= ring_signed_area(hole).abs();
    }
    if a.is_finite() {
        a.max(0.0)
    } else {
        a
    }
}

/// MySQL `ST_Area`: total surface area (0 for non-areal geometry).
pub fn area(geom: &Geom) -> f64 {
    match geom {
        Geom::Polygon(rings) => polygon_area(rings),
        Geom::MultiPolygon(ps) => ps.iter().map(|p| polygon_area(p)).fold(0.0, |a, b| a + b),
        Geom::GeometryCollection(gs) => gs.iter().map(area).fold(0.0, |a, b| a + b),
        _ => 0.0,
    }
}

fn line_length(cs: &[Coord]) -> f64 {
    cs.windows(2).map(|w| coord_dist(w[0], w[1])).sum()
}

/// Total length of all linear components (used by `ST_Length`; the expr layer
/// applies MySQL's NULL-for-non-line rule).
pub fn length(geom: &Geom) -> f64 {
    match geom {
        Geom::LineString(cs) => line_length(cs),
        Geom::MultiLineString(ls) => ls.iter().map(|l| line_length(l)).fold(0.0, |a, b| a + b),
        Geom::GeometryCollection(gs) => gs.iter().map(length).fold(0.0, |a, b| a + b),
        _ => 0.0,
    }
}

// ---------------------------------------------------------------------------
// Distance (planar + spherical)
// ---------------------------------------------------------------------------

enum Prim {
    P(Coord),
    S(Coord, Coord),
}

use std::ops::ControlFlow;

/// Visit in boundary order. Polygon rings include their closing edge even
/// when supplied without a repeated first coordinate.
fn visit_prims<B>(geom: &Geom, emit: &mut impl FnMut(Prim) -> ControlFlow<B>) -> ControlFlow<B> {
    match geom {
        Geom::Point(c) => emit(Prim::P(*c)),
        Geom::MultiPoint(ps) => ps.iter().try_for_each(|c| emit(Prim::P(*c))),
        Geom::LineString(cs) => visit_line(cs, false, emit),
        Geom::MultiLineString(ls) => ls.iter().try_for_each(|l| visit_line(l, false, emit)),
        Geom::Polygon(rings) => rings.iter().try_for_each(|r| visit_line(r, true, emit)),
        Geom::MultiPolygon(ps) => ps
            .iter()
            .flatten()
            .try_for_each(|r| visit_line(r, true, emit)),
        Geom::GeometryCollection(gs) => gs.iter().try_for_each(|g| visit_prims(g, emit)),
    }
}

fn visit_line<B>(
    cs: &[Coord],
    close: bool,
    emit: &mut impl FnMut(Prim) -> ControlFlow<B>,
) -> ControlFlow<B> {
    if let [p] = cs {
        return emit(Prim::P(*p));
    }
    for w in cs.windows(2) {
        emit(Prim::S(w[0], w[1]))?;
    }
    if close && !cs.is_empty() {
        emit(Prim::S(cs[cs.len() - 1], cs[0]))?;
    }
    ControlFlow::Continue(())
}

fn point_seg_dist(p: Coord, a: Coord, b: Coord) -> f64 {
    if on_segment(p, a, b) {
        return 0.0;
    }
    let length = coord_dist(a, b);
    if length == 0.0 {
        return coord_dist(p, a);
    }
    if !length.is_finite() {
        let scale =
            p.x.abs()
                .max(p.y.abs())
                .max(a.x.abs())
                .max(a.y.abs())
                .max(b.x.abs())
                .max(b.y.abs());
        let normalized = |c: Coord| Coord {
            x: c.x / scale,
            y: c.y / scale,
        };
        return point_seg_dist(normalized(p), normalized(a), normalized(b)) * scale;
    }
    let ux = (b.x - a.x) / length;
    let uy = (b.y - a.y) / length;
    let along = ((p.x - a.x) / length) * ux + ((p.y - a.y) / length) * uy;
    if along <= 0.0 {
        return coord_dist(p, a);
    }
    if along >= 1.0 {
        return coord_dist(p, b);
    }
    coord_dist(
        p,
        Coord {
            x: a.x * (1.0 - along) + b.x * along,
            y: a.y * (1.0 - along) + b.y * along,
        },
    )
}

fn prim_dist(x: &Prim, y: &Prim) -> f64 {
    match (x, y) {
        (Prim::P(p), Prim::P(q)) => coord_dist(*p, *q),
        (Prim::P(p), Prim::S(a, b)) | (Prim::S(a, b), Prim::P(p)) => point_seg_dist(*p, *a, *b),
        (Prim::S(a, b), Prim::S(c, d)) => {
            if segments_intersect(*a, *b, *c, *d) {
                0.0
            } else {
                point_seg_dist(*a, *c, *d)
                    .min(point_seg_dist(*b, *c, *d))
                    .min(point_seg_dist(*c, *a, *b))
                    .min(point_seg_dist(*d, *a, *b))
            }
        }
    }
}

/// True when `geom` has any areal component covering `pt`.
fn covers_point(geom: &Geom, pt: Coord) -> bool {
    match geom {
        Geom::Polygon(rings) => point_in_polygon(pt, rings) != Containment::Outside,
        Geom::MultiPolygon(ps) => ps
            .iter()
            .any(|p| point_in_polygon(pt, p) != Containment::Outside),
        Geom::GeometryCollection(gs) => gs.iter().any(|g| covers_point(g, pt)),
        _ => false,
    }
}

fn covers_component_start(area: &Geom, geometry: &Geom) -> bool {
    let line_start = |line: &[Coord]| line.first().is_some_and(|point| covers_point(area, *point));
    match geometry {
        Geom::Point(point) => covers_point(area, *point),
        Geom::LineString(line) => line_start(line),
        Geom::Polygon(rings) => rings.first().is_some_and(|ring| line_start(ring)),
        Geom::MultiPoint(points) => points.iter().any(|point| covers_point(area, *point)),
        Geom::MultiLineString(lines) => lines.iter().any(|line| line_start(line)),
        Geom::MultiPolygon(polygons) => polygons
            .iter()
            .any(|rings| rings.first().is_some_and(|ring| line_start(ring))),
        Geom::GeometryCollection(geometries) => geometries
            .iter()
            .any(|geometry| covers_component_start(area, geometry)),
    }
}

/// MySQL `ST_Distance`: minimum planar distance, `None` if either geometry is
/// empty.
pub fn distance(a: &Geom, b: &Geom) -> Option<f64> {
    distance_checked(a, b, || Ok::<_, std::convert::Infallible>(())).unwrap()
}

pub fn distance_checked<E>(
    a: &Geom,
    b: &Geom,
    mut check: impl FnMut() -> Result<(), E>,
) -> Result<Option<f64>, E> {
    // Stream the left operand and revisit only the right. A point on
    // either side needs no primitive buffer, including for nested collections.
    let (left, right) = if matches!(a, Geom::Point(_)) {
        (b, a)
    } else {
        (a, b)
    };
    let mut buffer = Vec::new();
    let point;
    let primitives = if let Geom::Point(p) = right {
        point = Prim::P(*p);
        std::slice::from_ref(&point)
    } else {
        let _ = visit_prims(right, &mut |p| {
            buffer.push(p);
            ControlFlow::<()>::Continue(())
        });
        if buffer.is_empty() {
            return Ok(None);
        }
        buffer.as_slice()
    };
    let mut best = f64::INFINITY;
    let mut work = 0usize;
    let result = visit_prims(left, &mut |x| {
        for y in primitives {
            if work % 4096 == 0 {
                if let Err(error) = check() {
                    return ControlFlow::Break(Err(error));
                }
            }
            work += 1;
            let d = prim_dist(&x, y);
            if d < best {
                best = d;
            }
            if best == 0.0 {
                return ControlFlow::Break(Ok(Some(0.0)));
            }
        }
        ControlFlow::Continue(())
    });
    if let ControlFlow::Break(result) = result {
        return result;
    }
    if work == 0 {
        return Ok(None);
    }
    // Full containment (one inside the other's interior, boundaries disjoint).
    // Every disconnected component can lie inside an areal component.
    // Boundaries are disjoint, so one point per connected component suffices.
    if covers_component_start(b, a) || covers_component_start(a, b) {
        return Ok(Some(0.0));
    }
    Ok(Some(best))
}

/// Test a finite nonnegative planar distance without materializing primitive
/// pairs. Unlike minimum distance, any witness within the limit suffices.
/// Empty geometries have no witness. Containment can give distance zero even
/// when every pair of boundary segments is farther apart than the limit.
pub fn dwithin_checked<E>(
    a: &Geom,
    b: &Geom,
    radius: f64,
    mut check: impl FnMut() -> Result<(), E>,
) -> Result<bool, E> {
    // Avoid revisiting a collection made entirely of empty children
    // for every primitive on the other side.
    if b.is_empty() {
        return Ok(false);
    }
    let mut work = 0usize;
    let result = visit_prims(a, &mut |x| {
        visit_prims(b, &mut |y| {
            if work % 4096 == 0 {
                if let Err(error) = check() {
                    return ControlFlow::Break(Err(error));
                }
            }
            work += 1;
            if prim_dist(&x, &y) <= radius {
                return ControlFlow::Break(Ok(true));
            }
            ControlFlow::Continue(())
        })
    });
    if let ControlFlow::Break(result) = result {
        return result;
    }
    Ok(work != 0 && (covers_component_start(b, a) || covers_component_start(a, b)))
}

/// Earth radius MySQL uses by default for `ST_Distance_Sphere` (metres).
pub const DEFAULT_SPHERE_RADIUS: f64 = 6_370_986.0;

fn haversine(p: Coord, q: Coord, radius: f64) -> f64 {
    let phi1 = p.y.to_radians();
    let phi2 = q.y.to_radians();
    let dphi = (q.y - p.y).to_radians();
    let dlmb = (q.x - p.x).to_radians();
    let a = (dphi / 2.0).sin().powi(2) + phi1.cos() * phi2.cos() * (dlmb / 2.0).sin().powi(2);
    let c = 2.0 * a.sqrt().atan2((1.0 - a).max(0.0).sqrt());
    radius * c
}

fn sphere_points(geom: &Geom, out: &mut Vec<Coord>) -> bool {
    match geom {
        Geom::Point(c) => {
            out.push(*c);
            true
        }
        Geom::MultiPoint(ps) => {
            out.extend_from_slice(ps);
            true
        }
        _ => false,
    }
}

/// MySQL `ST_Distance_Sphere`: great-circle distance between (multi)points in
/// degrees lon/lat. `None` for unsupported geometry types or empty input.
pub fn distance_sphere(a: &Geom, b: &Geom, radius: f64) -> Option<f64> {
    distance_sphere_checked(a, b, radius, || Ok::<_, std::convert::Infallible>(())).unwrap()
}

pub fn distance_sphere_checked<E>(
    a: &Geom,
    b: &Geom,
    radius: f64,
    mut check: impl FnMut() -> Result<(), E>,
) -> Result<Option<f64>, E> {
    let mut pa = Vec::new();
    let mut pb = Vec::new();
    if !sphere_points(a, &mut pa) || !sphere_points(b, &mut pb) {
        return Ok(None);
    }
    if pa.is_empty() || pb.is_empty() {
        return Ok(None);
    }
    let mut best = f64::INFINITY;
    let mut work = 0usize;
    for p in &pa {
        for q in &pb {
            if work % 4096 == 0 {
                check()?;
            }
            work += 1;
            best = best.min(haversine(*p, *q, radius));
        }
    }
    Ok(Some(best))
}

// ---------------------------------------------------------------------------
// Centroid
// ---------------------------------------------------------------------------

fn polygon_centroid(rings: &[Vec<Coord>]) -> Option<(Coord, f64)> {
    if rings.is_empty() {
        return None;
    }
    let mut cx = 0.0;
    let mut cy = 0.0;
    let mut area_sum = 0.0;
    for (idx, ring) in rings.iter().enumerate() {
        let a = ring_signed_area(ring);
        let (rx, ry) = ring_centroid_raw(ring);
        // Exterior adds, holes subtract.
        let sign = if idx == 0 { 1.0 } else { -1.0 };
        cx += sign * rx * a.abs();
        cy += sign * ry * a.abs();
        area_sum += sign * a.abs();
    }
    if area_sum == 0.0 {
        return None;
    }
    Some((
        Coord {
            x: cx / area_sum,
            y: cy / area_sum,
        },
        area_sum,
    ))
}

/// Centroid of a single ring. Uses the shoelace cross-term `s = Σ(x_j·y_i −
/// x_i·y_j)` for both the weighting and the area so the sign convention stays
/// internally consistent (`A = s/2`, so `C = Σ(coord_j+coord_i)·f / (3·s)`).
fn ring_centroid_raw(ring: &[Coord]) -> (f64, f64) {
    let n = ring.len();
    if n < 3 {
        // Degenerate: average of vertices.
        let (sx, sy) = ring
            .iter()
            .fold((0.0, 0.0), |(sx, sy), c| (sx + c.x, sy + c.y));
        let k = n.max(1) as f64;
        return (sx / k, sy / k);
    }
    let mut cx = 0.0;
    let mut cy = 0.0;
    let mut s = 0.0;
    let mut j = n - 1;
    for i in 0..n {
        let ax = ring[j].x - ring[0].x;
        let ay = ring[j].y - ring[0].y;
        let bx = ring[i].x - ring[0].x;
        let by = ring[i].y - ring[0].y;
        let f = ax * by - bx * ay;
        cx += (ax + bx) * f;
        cy += (ay + by) * f;
        s += f;
        j = i;
    }
    if s == 0.0 {
        let (sx, sy) = ring
            .iter()
            .fold((0.0, 0.0), |(sx, sy), c| (sx + c.x, sy + c.y));
        return (sx / n as f64, sy / n as f64);
    }
    (ring[0].x + cx / (3.0 * s), ring[0].y + cy / (3.0 * s))
}

/// MySQL `ST_Centroid`: area-weighted for areal geometry, else length-weighted
/// for linear, else the vertex average for point sets. `None` if empty.
pub fn centroid(geom: &Geom) -> Option<Coord> {
    // Prefer the highest present dimension.
    let mut areal = Vec::new();
    collect_polygons(geom, &mut areal);
    if !areal.is_empty() {
        let mut cx = 0.0;
        let mut cy = 0.0;
        let mut wsum = 0.0;
        for rings in &areal {
            if let Some((c, w)) = polygon_centroid(rings) {
                cx += c.x * w;
                cy += c.y * w;
                wsum += w;
            }
        }
        if wsum != 0.0 {
            return Some(Coord {
                x: cx / wsum,
                y: cy / wsum,
            });
        }
    }
    // Linear: length-weighted midpoint average.
    let mut lines = Vec::new();
    collect_lines(geom, &mut lines);
    if lines.iter().any(|l| l.len() >= 2) {
        let mut cx = 0.0;
        let mut cy = 0.0;
        let mut wsum = 0.0;
        for l in &lines {
            for w in l.windows(2) {
                let len = coord_dist(w[0], w[1]);
                cx += (w[0].x + w[1].x) / 2.0 * len;
                cy += (w[0].y + w[1].y) / 2.0 * len;
                wsum += len;
            }
        }
        if wsum > 0.0 {
            return Some(Coord {
                x: cx / wsum,
                y: cy / wsum,
            });
        }
    }
    // Points: vertex average.
    let coords = geom.all_coords();
    if coords.is_empty() {
        return None;
    }
    let (sx, sy) = coords
        .iter()
        .fold((0.0, 0.0), |(sx, sy), c| (sx + c.x, sy + c.y));
    Some(Coord {
        x: sx / coords.len() as f64,
        y: sy / coords.len() as f64,
    })
}

fn collect_polygons(geom: &Geom, out: &mut Vec<Vec<Vec<Coord>>>) {
    match geom {
        Geom::Polygon(rings) => out.push(rings.clone()),
        Geom::MultiPolygon(ps) => out.extend(ps.iter().cloned()),
        Geom::GeometryCollection(gs) => gs.iter().for_each(|g| collect_polygons(g, out)),
        _ => {}
    }
}

fn collect_lines(geom: &Geom, out: &mut Vec<Vec<Coord>>) {
    match geom {
        Geom::LineString(cs) => out.push(cs.clone()),
        Geom::MultiLineString(ls) => out.extend(ls.iter().cloned()),
        Geom::GeometryCollection(gs) => gs.iter().for_each(|g| collect_lines(g, out)),
        _ => {}
    }
}

// ---------------------------------------------------------------------------
// Envelope / convex hull
// ---------------------------------------------------------------------------

/// MySQL `ST_Envelope`: the MBR as a geometry. Point → POINT, axis-aligned
/// degenerate line → LINESTRING, otherwise a closed rectangle POLYGON.
pub fn envelope(geom: &Geom) -> Option<Geom> {
    let m = geom.mbr()?;
    let degenerate_x = m.maxx == m.minx;
    let degenerate_y = m.maxy == m.miny;
    if degenerate_x && degenerate_y {
        Some(Geom::Point(Coord {
            x: m.minx,
            y: m.miny,
        }))
    } else if degenerate_x || degenerate_y {
        Some(Geom::LineString(vec![
            Coord {
                x: m.minx,
                y: m.miny,
            },
            Coord {
                x: m.maxx,
                y: m.maxy,
            },
        ]))
    } else {
        Some(Geom::Polygon(vec![vec![
            Coord {
                x: m.minx,
                y: m.miny,
            },
            Coord {
                x: m.maxx,
                y: m.miny,
            },
            Coord {
                x: m.maxx,
                y: m.maxy,
            },
            Coord {
                x: m.minx,
                y: m.maxy,
            },
            Coord {
                x: m.minx,
                y: m.miny,
            },
        ]]))
    }
}

/// MySQL `ST_ConvexHull`: Andrew's monotone chain over all vertices. Returns a
/// POLYGON, or a degenerate POINT / LINESTRING when all points are coincident
/// or collinear. `None` if empty.
pub fn convex_hull(geom: &Geom) -> Option<Geom> {
    let mut pts = geom.all_coords();
    if pts.is_empty() {
        return None;
    }
    pts.sort_by(|a, b| {
        a.x.partial_cmp(&b.x)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(a.y.partial_cmp(&b.y).unwrap_or(std::cmp::Ordering::Equal))
    });
    pts.dedup();
    if pts.len() == 1 {
        return Some(Geom::Point(pts[0]));
    }
    // Build lower and upper hulls.
    let mut hull: Vec<Coord> = Vec::with_capacity(pts.len() + 1);
    for &p in &pts {
        while hull.len() >= 2
            && orientation(hull[hull.len() - 2], hull[hull.len() - 1], p)
                != Orientation::CounterClockwise
        {
            hull.pop();
        }
        hull.push(p);
    }
    let lower_len = hull.len() + 1;
    for &p in pts.iter().rev().skip(1) {
        while hull.len() >= lower_len
            && orientation(hull[hull.len() - 2], hull[hull.len() - 1], p)
                != Orientation::CounterClockwise
        {
            hull.pop();
        }
        hull.push(p);
    }
    hull.pop(); // last == first

    if hull.len() <= 1 {
        return Some(Geom::Point(pts[0]));
    }
    if hull.len() == 2 {
        return Some(Geom::LineString(vec![hull[0], hull[1]]));
    }
    // Detect all-collinear (monotone chain collapses to a line both ways).
    let collinear = pts
        .iter()
        .all(|&p| orientation(pts[0], pts[pts.len() - 1], p) == Orientation::Collinear);
    if collinear {
        return Some(Geom::LineString(vec![pts[0], pts[pts.len() - 1]]));
    }
    let mut ring = hull;
    ring.push(ring[0]); // close
    Some(Geom::Polygon(vec![ring]))
}
