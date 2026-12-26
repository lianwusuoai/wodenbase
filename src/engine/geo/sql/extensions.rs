//! Planar DE-9IM predicates and explicitly metre-based WGS84 operations.
use super::*;
use crate::engine::geo::relate::topology_geometry;
use geo::{coordinate_position::CoordPos, dimensions::Dimensions, Relate};
use geographiclib_rs::{Geodesic, InverseGeodesic, PolygonArea, Winding};

fn pattern(name: &str, matrix: &str, spec: &str) -> Result<Value, QueryError> {
    if matrix.len() != 9
        || spec.len() != 9
        || !matrix.bytes().all(|b| b"F012".contains(&b))
        || !spec.bytes().all(|b| b"FT*012".contains(&b))
    {
        return Err(geo_err(
            crate::error::catalog::ER_GIS_INVALID_DATA,
            format!("{name} requires a nine-character DE-9IM matrix and pattern"),
        ));
    }
    Ok(Value::Int(
        matrix
            .bytes()
            .zip(spec.bytes())
            .all(|(m, s)| s == b'*' || s == m || s == b'T' && m != b'F') as i64,
    ))
}

pub(super) fn relation(
    op: &str,
    a: &Geometry,
    b: &Geometry,
    spec: Option<&Value>,
) -> Result<Value, QueryError> {
    if a.srid != b.srid {
        return Err(srid_mismatch(op, a.srid, b.srid));
    }
    require_planar(op, a)?;
    if op != "ST_RELATE" && (a.geom.is_empty() || b.geom.is_empty()) {
        return Ok(Value::Int(0));
    }
    let _charge = constructive::reserve(
        op,
        constructive::vertex_count(&a.geom) + constructive::vertex_count(&b.geom),
    )?;
    let matrix = topology_geometry(&a.geom).relate(&topology_geometry(&b.geom));
    crate::engine::cancel::check_cancelled()?;
    let yes = match op {
        "ST_COVERS" => matrix.is_covers(),
        "ST_COVEREDBY" => matrix.is_coveredby(),
        "ST_CONTAINSPROPERLY" => matrix.matches("T**FF*FF*").unwrap(),
        _ => {
            let positions = [CoordPos::Inside, CoordPos::OnBoundary, CoordPos::Outside];
            let mut s = String::with_capacity(9);
            for i in positions {
                for j in positions {
                    s.push(match matrix.get(i, j) {
                        Dimensions::Empty => 'F',
                        Dimensions::ZeroDimensional => '0',
                        Dimensions::OneDimensional => '1',
                        Dimensions::TwoDimensional => '2',
                    });
                }
            }
            return match spec {
                None => Ok(Value::String(s)),
                Some(p) => pattern(op, &s, &text_of(p)),
            };
        }
    };
    Ok(Value::Int(yes as i64))
}

pub(super) fn relate(op: &str, v: &[Value]) -> Result<Value, QueryError> {
    if op == "ST_RELATEMATCH" {
        return pattern(op, &text_of(&v[0]), &text_of(&v[1]));
    }
    relation(
        op,
        &geom_value(&v[0], op)?,
        &geom_value(&v[1], op)?,
        v.get(2),
    )
}

fn ellipsoid() -> &'static Geodesic {
    static WGS84: std::sync::OnceLock<Geodesic> = std::sync::OnceLock::new();
    WGS84.get_or_init(Geodesic::wgs84)
}

fn distance(a: Coord, b: Coord) -> f64 {
    ellipsoid().inverse(a.x, a.y, b.x, b.y)
}

fn geodesic_length(coords: &[Coord]) -> Result<f64, QueryError> {
    let mut sum = 0.;
    for (i, p) in coords.windows(2).enumerate() {
        if i % 256 == 0 {
            crate::engine::cancel::check_cancelled()?;
        }
        sum += distance(p[0], p[1]);
    }
    Ok(sum)
}

fn measure(g: &Geom, area: bool) -> Result<f64, QueryError> {
    let polygon = |rings: &[Vec<Coord>]| -> Result<f64, QueryError> {
        let mut sum = 0.;
        for (i, ring) in rings.iter().enumerate() {
            let mut acc = PolygonArea::new(ellipsoid(), Winding::CounterClockwise);
            for (j, p) in ring.iter().enumerate() {
                if j % 256 == 0 {
                    crate::engine::cancel::check_cancelled()?;
                }
                acc.add_point(p.x, p.y);
            }
            let a = acc.compute(true).1.abs();
            sum += if i == 0 { a } else { -a };
        }
        Ok(sum)
    };
    match g {
        Geom::LineString(p) if !area => geodesic_length(p),
        Geom::MultiLineString(ps) if !area => ps.iter().map(|p| geodesic_length(p)).sum(),
        Geom::Polygon(p) if area => polygon(p),
        Geom::MultiPolygon(ps) if area => ps.iter().map(|p| polygon(p)).sum(),
        Geom::GeometryCollection(parts) => parts.iter().map(|p| measure(p, area)).sum(),
        _ => Ok(0.),
    }
}
pub(super) fn spheroid(op: &str, v: &[Value]) -> Result<Value, QueryError> {
    let a = geom_value(&v[0], op)?;
    if a.srid != 4326 {
        return Err(geo_err(
            crate::error::catalog::ER_WRONG_ARGUMENTS,
            format!("{op} requires SRID 4326"),
        ));
    }
    if v.len() == 1 {
        return Ok(Value::Double(measure(&a.geom, op == "ST_AREASPHEROID")?));
    }
    let b = geom_value(&v[1], op)?;
    if b.srid != 4326 {
        return Err(srid_mismatch(op, a.srid, b.srid));
    }
    let radius = v.get(2).map(as_f64).transpose()?;
    if radius.is_some_and(|r| !r.is_finite() || r < 0.) {
        return Err(geo_err(
            crate::error::catalog::ER_DATA_OUT_OF_RANGE,
            format!("{op} requires a finite nonnegative distance"),
        ));
    }
    if a.geom.is_empty() || b.geom.is_empty() {
        return Ok(if radius.is_some() {
            Value::Int(0)
        } else {
            Value::Null
        });
    }
    let d = geography::minimum(&a.geom, &b.geom, radius)?;
    Ok(match radius {
        Some(r) => Value::Int(i64::from(d <= r)),
        None => Value::Double(d),
    })
}

pub(super) mod geography;
