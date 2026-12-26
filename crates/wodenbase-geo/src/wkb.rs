//! WKB (Well-Known Binary) codec and the MySQL internal storage format
//! (`SRID(4, little-endian) + WKB`).
//!
//! Reads accept either byte order (NDR/little-endian or XDR/big-endian) and
//! each nested geometry inside a multi/collection carries its own byte-order
//! byte, per the OGC spec. Writes always emit little-endian (NDR), which is
//! what MySQL `ST_AsBinary` produces. Only 2-D geometries are supported; an
//! ISO Z/M or EWKB SRID-flagged type code is rejected with a clear error.

use crate::{CodecError, Error, ErrorKind};

use super::geo_err;
use super::types::*;

/// Read a value in the MySQL internal format: 4-byte little-endian SRID
/// followed by standard WKB.
pub fn read_geometry<E>(
    buf: &[u8],
    axis_swap: impl FnOnce(u32) -> Result<bool, E>,
) -> Result<Geometry, CodecError<E>> {
    if buf.len() < 4 {
        return Err(invalid_gis("internal geometry shorter than SRID prefix").into());
    }
    let srid = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]);
    // Convert axes while decoding, including nested WKB of either endian.
    // Defer a context error until the input has passed structural validation.
    let swap = axis_swap(srid);
    let mut r = Reader {
        buf,
        swap: matches!(swap, Ok(true)),
        pos: 4,
        depth: 0,
        ewkb: None,
    };
    let geom = r.read_geom()?;
    if r.pos != buf.len() {
        return Err(invalid_gis("trailing bytes").into());
    }
    super::validate_shape(&geom)?;
    swap.map_err(CodecError::Context)?;
    Ok(Geometry { srid, geom })
}

/// Serialize to the MySQL internal format (SRID prefix + NDR WKB).
pub fn write_geometry<E>(
    g: &Geometry,
    axis_swap: impl FnOnce(u32) -> Result<bool, E>,
) -> Result<Vec<u8>, CodecError<E>> {
    super::validate_shape(&g.geom)?;
    let mut out = Vec::with_capacity(4 + 64);
    out.extend_from_slice(&g.srid.to_le_bytes());
    write_geom_axes(
        &mut out,
        &g.geom,
        axis_swap(g.srid).map_err(CodecError::Context)?,
    );
    Ok(out)
}

/// Read bare WKB (no SRID prefix) — `ST_GeomFromWKB` input.
pub fn read_wkb(buf: &[u8]) -> Result<Geom, Error> {
    let mut r = Reader {
        buf,
        pos: 0,
        swap: false,
        depth: 0,
        ewkb: None,
    };
    let geom = r.read_geom()?;
    if r.pos != buf.len() {
        return Err(invalid_gis("trailing bytes"));
    }
    super::validate_shape(&geom)?;
    Ok(geom)
}

/// Serialize bare WKB (no SRID prefix), little-endian — `ST_AsBinary` output.
pub fn write_wkb(geom: &Geom) -> Vec<u8> {
    let mut out = Vec::with_capacity(64);
    write_geom(&mut out, geom);
    out
}

fn invalid_gis(detail: &str) -> Error {
    geo_err(
        ErrorKind::InvalidGisData,
        format!("Invalid GIS data provided ({detail})."),
    )
}

pub(crate) const MAX_DEPTH: u32 = 32;

struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
    swap: bool,
    depth: u32,
    ewkb: Option<u32>,
}

impl<'a> Reader<'a> {
    fn u8(&mut self) -> Result<u8, Error> {
        let b = *self
            .buf
            .get(self.pos)
            .ok_or_else(|| invalid_gis("truncated WKB"))?;
        self.pos += 1;
        Ok(b)
    }

    fn u32(&mut self, le: bool) -> Result<u32, Error> {
        let end = self.pos + 4;
        let slice = self
            .buf
            .get(self.pos..end)
            .ok_or_else(|| invalid_gis("truncated WKB integer"))?;
        let arr = [slice[0], slice[1], slice[2], slice[3]];
        self.pos = end;
        Ok(if le {
            u32::from_le_bytes(arr)
        } else {
            u32::from_be_bytes(arr)
        })
    }

    fn f64(&mut self, le: bool) -> Result<f64, Error> {
        let end = self.pos + 8;
        let slice = self
            .buf
            .get(self.pos..end)
            .ok_or_else(|| invalid_gis("truncated WKB double"))?;
        let mut arr = [0u8; 8];
        arr.copy_from_slice(slice);
        self.pos = end;
        let value = if le {
            f64::from_le_bytes(arr)
        } else {
            f64::from_be_bytes(arr)
        };
        if !value.is_finite() {
            return Err(invalid_gis("non-finite coordinate"));
        }
        Ok(value)
    }

    fn coord(&mut self, le: bool) -> Result<Coord, Error> {
        let x = self.f64(le)?;
        let y = self.f64(le)?;
        Ok(if self.swap {
            Coord { x: y, y: x }
        } else {
            Coord { x, y }
        })
    }

    /// Read a `count`-prefixed ring/point list.
    fn coord_seq(&mut self, le: bool) -> Result<Vec<Coord>, Error> {
        let n = self.u32(le)? as usize;
        // Guard against a corrupt length claiming more coords than the
        // buffer could possibly hold (16 bytes each).
        if n.saturating_mul(16) > self.buf.len() {
            return Err(invalid_gis("WKB coordinate count exceeds buffer"));
        }
        let mut out = Vec::with_capacity(n);
        for _ in 0..n {
            out.push(self.coord(le)?);
        }
        Ok(out)
    }

    fn rings(&mut self, le: bool) -> Result<Vec<Vec<Coord>>, Error> {
        let n = self.u32(le)? as usize;
        if n.saturating_mul(4) > self.buf.len() {
            return Err(invalid_gis("WKB ring count exceeds buffer"));
        }
        let mut out = Vec::with_capacity(n);
        for _ in 0..n {
            out.push(self.coord_seq(le)?);
        }
        Ok(out)
    }

    fn read_geom(&mut self) -> Result<Geom, Error> {
        if self.depth > MAX_DEPTH {
            return Err(invalid_gis("WKB nesting too deep"));
        }
        let order = self.u8()?;
        let le = match order {
            0 => false,
            1 => true,
            _ => return Err(invalid_gis("bad WKB byte order")),
        };
        let mut raw = self.u32(le)?;
        if raw & 0x2000_0000 != 0 && self.ewkb.is_some() {
            let srid = self.u32(le)?;
            if self.depth != 0 && self.ewkb != Some(srid) {
                return Err(invalid_gis("conflicting nested EWKB SRID"));
            }
            self.ewkb = Some(srid);
            raw &= !0x2000_0000;
        }
        // Reject ISO Z/M (>= 1000) and EWKB flag bits (Z=0x80000000,
        // M=0x40000000, SRID=0x20000000) — only 2-D is supported.
        if raw & 0xE000_0000 != 0 || raw >= 1000 {
            return Err(invalid_gis("only 2-D geometries are supported"));
        }
        match raw {
            WKB_POINT => Ok(Geom::Point(self.coord(le)?)),
            WKB_LINESTRING => Ok(Geom::LineString(self.coord_seq(le)?)),
            WKB_POLYGON => Ok(Geom::Polygon(self.rings(le)?)),
            WKB_MULTIPOINT => {
                let n = self.count(le)?;
                let mut out = Vec::with_capacity(n);
                for _ in 0..n {
                    match self.read_sub()? {
                        Geom::Point(c) => out.push(c),
                        _ => return Err(invalid_gis("MULTIPOINT member is not a POINT")),
                    }
                }
                Ok(Geom::MultiPoint(out))
            }
            WKB_MULTILINESTRING => {
                let n = self.count(le)?;
                let mut out = Vec::with_capacity(n);
                for _ in 0..n {
                    match self.read_sub()? {
                        Geom::LineString(cs) => out.push(cs),
                        _ => return Err(invalid_gis("MULTILINESTRING member is not a LINESTRING")),
                    }
                }
                Ok(Geom::MultiLineString(out))
            }
            WKB_MULTIPOLYGON => {
                let n = self.count(le)?;
                let mut out = Vec::with_capacity(n);
                for _ in 0..n {
                    match self.read_sub()? {
                        Geom::Polygon(rings) => out.push(rings),
                        _ => return Err(invalid_gis("MULTIPOLYGON member is not a POLYGON")),
                    }
                }
                Ok(Geom::MultiPolygon(out))
            }
            WKB_GEOMETRYCOLLECTION => {
                let n = self.count(le)?;
                let mut out = Vec::with_capacity(n);
                for _ in 0..n {
                    out.push(self.read_sub()?);
                }
                Ok(Geom::GeometryCollection(out))
            }
            _ => Err(invalid_gis("unknown WKB geometry type")),
        }
    }

    /// Read an element-count u32, bounded so a corrupt length can't trigger a
    /// huge allocation (each sub-geometry is at least 9 bytes).
    fn count(&mut self, le: bool) -> Result<usize, Error> {
        let n = self.u32(le)? as usize;
        if n.saturating_mul(9) > self.buf.len() {
            return Err(invalid_gis("WKB element count exceeds buffer"));
        }
        Ok(n)
    }

    fn read_sub(&mut self) -> Result<Geom, Error> {
        self.depth += 1;
        let g = self.read_geom();
        self.depth -= 1;
        g
    }
}

// --- writers (always little-endian / NDR) ---

/// External 2D EWKB only. Never enable extension flags in the storage reader.
pub fn read_ewkb(buf: &[u8]) -> Result<Geometry, Error> {
    let mut r = Reader {
        buf,
        pos: 0,
        swap: false,
        depth: 0,
        ewkb: Some(0),
    };
    let geom = r.read_geom()?;
    if r.pos != buf.len() {
        return Err(invalid_gis("trailing EWKB bytes"));
    }
    super::validate_shape(&geom)?;
    Ok(Geometry::new(r.ewkb.unwrap_or_default(), geom))
}

pub fn write_ewkb(g: &Geometry, little: bool) -> Vec<u8> {
    let mut out = Vec::new();
    Writer {
        out: &mut out,
        little,
        swap: false,
    }
    .geometry(&g.geom, g.srid);
    out
}

pub fn write_geom(out: &mut Vec<u8>, geom: &Geom) {
    write_geom_axes(out, geom, false);
}

fn write_geom_axes(out: &mut Vec<u8>, geom: &Geom, swap: bool) {
    Writer {
        out,
        little: true,
        swap,
    }
    .geometry(geom, 0);
}

struct Writer<'a> {
    out: &'a mut Vec<u8>,
    little: bool,
    swap: bool,
}

impl Writer<'_> {
    fn integer(&mut self, v: u32) {
        let bytes = if self.little {
            v.to_le_bytes()
        } else {
            v.to_be_bytes()
        };
        self.out.extend_from_slice(&bytes);
    }
    fn coord(&mut self, c: Coord) {
        let pair = if self.swap { [c.y, c.x] } else { [c.x, c.y] };
        for v in pair {
            let bytes = if self.little {
                v.to_le_bytes()
            } else {
                v.to_be_bytes()
            };
            self.out.extend_from_slice(&bytes);
        }
    }
    fn line(&mut self, cs: &[Coord]) {
        self.integer(cs.len() as u32);
        for c in cs {
            self.coord(*c);
        }
    }
    fn polygon(&mut self, rings: &[Vec<Coord>]) {
        self.integer(rings.len() as u32);
        for r in rings {
            self.line(r);
        }
    }
    fn header(&mut self, kind: u32, srid: u32) {
        self.out.push(u8::from(self.little));
        if srid == 0 {
            self.integer(kind);
        } else {
            self.integer(kind | 0x2000_0000);
            self.integer(srid);
        }
    }
    fn geometry(&mut self, geom: &Geom, srid: u32) {
        self.header(geom.type_code(), srid);
        match geom {
            Geom::Point(c) => self.coord(*c),
            Geom::LineString(cs) => self.line(cs),
            Geom::Polygon(rings) => self.polygon(rings),
            Geom::MultiPoint(ps) => {
                self.integer(ps.len() as u32);
                for c in ps {
                    self.header(WKB_POINT, 0);
                    self.coord(*c);
                }
            }
            Geom::MultiLineString(ls) => {
                self.integer(ls.len() as u32);
                for l in ls {
                    self.header(WKB_LINESTRING, 0);
                    self.line(l);
                }
            }
            Geom::MultiPolygon(ps) => {
                self.integer(ps.len() as u32);
                for p in ps {
                    self.header(WKB_POLYGON, 0);
                    self.polygon(p);
                }
            }
            Geom::GeometryCollection(gs) => {
                self.integer(gs.len() as u32);
                for g in gs {
                    self.geometry(g, 0);
                }
            }
        }
    }
}
