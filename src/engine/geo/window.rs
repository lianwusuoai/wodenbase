//! Query-only interpretation of the persisted vertex MBR. Coordinates in
//! EPSG:4326 are latitude, longitude. Planar scans retain raw comparisons.
use super::{types::Geom, Mbr};

#[derive(Clone, Copy, Debug)]
pub(crate) struct SearchWindow {
    pub bounds: Mbr,
    curved: bool,
    wrap: bool,
}
impl From<Mbr> for SearchWindow {
    fn from(bounds: Mbr) -> Self {
        Self {
            bounds,
            curved: false,
            wrap: false,
        }
    }
}

const WORLD: Mbr = Mbr {
    minx: -90.,
    miny: -180.,
    maxx: 90.,
    maxy: 180.,
};
const PAD: f64 = 1e-9;

// On a minor arc a direction is a positive linear combination of its
// endpoints. Project the horizontal components onto the central meridian.
// For width < 180 degrees each projection retains at least cos(width/2)
// of its length. This also bounds the enclosed smaller polygon region.
fn curved_cover(mut m: Mbr) -> Mbr {
    if m.minx == m.maxx && m.miny == m.maxy {
        return m;
    }
    let width = m.maxy - m.miny;
    if width >= 180. - PAD {
        return WORLD;
    }
    if width > 0. && m.minx.abs().max(m.maxx.abs()) < 90. {
        let factor = (0.5 * width).to_radians().cos();
        let cap = |lat: f64| lat.to_radians().tan().atan2(factor).to_degrees();
        if m.minx < 0. {
            m.minx = cap(m.minx);
        }
        if m.maxx > 0. {
            m.maxx = cap(m.maxx);
        }
    } else if m.minx <= -90. || m.maxx >= 90. {
        // The longitude of a pole is arbitrary.
        return WORLD;
    }
    m
}
impl SearchWindow {
    pub fn geographic(g: &Geom, r: f64, curved: bool) -> Option<Self> {
        let mut m = g.mbr()?;
        if m.maxy - m.miny >= 180. - PAD {
            // Recover a narrow interval for a probe crossing the seam when
            // all its vertices fit in one open hemisphere of longitudes.
            let mut lo = f64::INFINITY;
            let mut hi = f64::NEG_INFINITY;
            g.for_each_coord(&mut |p| {
                let y = p.y.rem_euclid(360.);
                lo = lo.min(y);
                hi = hi.max(y);
            });
            if hi - lo < m.maxy - m.miny {
                m.miny = lo;
                m.maxy = hi;
            }
        }
        let cover = curved_cover(m);
        // WGS84 meridional and prime vertical radii exceed 6300 km.
        let delta = (r / 6_300_000.).to_degrees() + PAD;
        let max_lat = cover.minx.abs().max(cover.maxx.abs()) + delta;
        let lon = if max_lat >= 90. {
            180.
        } else {
            delta / max_lat.to_radians().cos()
        };
        let (mut lo, mut hi) = (cover.miny - lon, cover.maxy + lon);
        if hi - lo >= 360. {
            lo = -180.;
            hi = 180.;
        } else if lo > 180. {
            lo -= 360.;
            hi -= 360.;
        }
        Some(Self {
            bounds: Mbr::new(
                (cover.minx - delta).max(-90.),
                lo,
                (cover.maxx + delta).min(90.),
                hi,
            ),
            curved,
            wrap: lo < -180. || hi > 180.,
        })
    }
    #[inline]
    pub fn intersects(self, m: Mbr) -> bool {
        if !self.curved && !self.wrap {
            return m.intersects(&self.bounds);
        }
        let q = self.bounds;
        if self.curved && (m.maxy - m.miny >= 180. - PAD || m.minx <= -90. || m.maxx >= 90.) {
            return true;
        }
        let same = m.maxy >= q.miny && m.miny <= q.maxy;
        if !same && !(self.wrap && (m.maxy >= q.miny + 360. || m.miny <= q.maxy - 360.)) {
            return false;
        }
        if m.maxx >= q.minx && m.minx <= q.maxx {
            return true;
        }
        if !self.curved || m.miny == m.maxy {
            return false;
        }
        let cover = curved_cover(m);
        cover.maxx >= q.minx && cover.minx <= q.maxx
    }
}

// For narrow longitude spans avoid trigonometry on every leaf entry.
// If c = cos(width/2), the maximum shift of atan(tan(lat)/c) is
// bounded by integral_c^1 1/(2t) dt <= (1-c)/(2c). Use c >= 1-x²/2.
// Wider entries still need the precise cover to avoid excessive overlap.
fn knn_cover(mut m: Mbr) -> Mbr {
    let width = m.maxy - m.miny;
    if width > 5. || m.minx <= -90. || m.maxx >= 90. {
        return curved_cover(m);
    }
    if width > 0. {
        let x = (width * 0.5).to_radians();
        let shift = (x * x / (4. - 2. * x * x)).to_degrees() + PAD;
        if m.minx < 0. {
            m.minx = (m.minx - shift).max(-90.);
        }
        if m.maxx > 0. {
            m.maxx = (m.maxx + shift).min(90.);
        }
    }
    m
}

// Lower partial sum of the alternating sine series on [0, pi/2].
// The final millimetre margin also covers floating-point roundoff.
#[inline]
fn sin_lower(x: f64) -> f64 {
    let t = x * x;
    x * (1. + t * (-1. / 6. + t * (1. / 120. - t / 5040.)))
}

impl SearchWindow {
    /// Bound both haversine terms separately. The arc is at least
    /// 2*(s + s^3/6 + 3s^5/40) for s = sin(arc/2), and is also at least
    /// the latitude gap. All terms are monotone on the required interval.
    #[inline]
    pub fn geographic_lower_bound(self, item: Mbr, cutoff: f64) -> Option<f64> {
        if !self.curved {
            return None;
        }
        let m = knn_cover(item);
        let p = self.bounds;
        let dx = (p.minx - m.maxx).max(m.minx - p.maxx).max(0.).to_radians();
        const R: f64 = 6_300_000.;
        if R * dx - 0.001 > cutoff {
            return Some(R * dx - 0.001);
        }
        let gap = |shift: f64| {
            (p.miny - m.maxy - shift)
                .max(m.miny + shift - p.maxy)
                .max(0.)
        };
        let dy = gap(0.).min(gap(-360.)).min(gap(360.));
        if dy == 0. {
            return Some((R * dx - 0.001).max(0.));
        }
        let cos = |b: Mbr| sin_lower((90. - b.minx.abs().max(b.maxx.abs())).max(0.).to_radians());
        let hav = |rad: f64| sin_lower(rad * 0.5).powi(2);
        let h = hav(dx) + cos(p) * cos(m) * hav(dy.to_radians());
        let arc = 2. * h.sqrt() * (1. + h * (1. / 6. + h * (3. / 40.)));
        Some((R * dx.max(arc) - 0.001).max(0.))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use geographiclib_rs::{Geodesic, InverseGeodesic};
    use wodenbase_geo::Coord;

    #[test]
    fn spatial_wgs84_knn_bound_preserves_short_arcs_and_polar_cutoffs() {
        let ellipsoid = Geodesic::wgs84();
        let latitudes = [-90., -89.999, -70., -1., 0., 1., 60., 89.999, 90.];
        for lat in latitudes {
            for width in [0., 1e-8, 0.1, 4.99999, 5., 5.00001, 90., 179.99, 180., 359.] {
                let m = Mbr::new(lat, -width / 2., lat, width / 2.);
                let safe = knn_cover(m);
                let reference = curved_cover(m);
                assert!(safe.contains(&reference));
                for x in latitudes {
                    for y in [-179.999, -90., 0., 90., 180.] {
                        let probe = Geom::Point(Coord { x, y });
                        let window = SearchWindow::geographic(&probe, 0., true).unwrap();
                        for lon in [m.miny, m.maxy] {
                            let exact: f64 = ellipsoid.inverse(x, y, lat, lon);
                            for cutoff in [0., 1., exact, f64::INFINITY] {
                                let d = window.geographic_lower_bound(m, cutoff).unwrap();
                                assert!(d >= 0. && d <= exact, "{m:?} to {probe:?}: {d} > {exact}");
                            }
                        }
                    }
                }
            }
        }
    }
}
