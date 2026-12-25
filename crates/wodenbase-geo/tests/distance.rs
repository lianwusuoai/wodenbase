use wodenbase_geo::{
    algo::{distance, distance_checked},
    parse_wkt, Coord, Geom,
};

#[test]
fn planar_distance_handles_nested_components_holes_and_empty_inputs() {
    let shape = parse_wkt("GEOMETRYCOLLECTION(MULTIPOINT((20 0),(21 1)),GEOMETRYCOLLECTION(MULTILINESTRING((30 0,30 6)),MULTIPOLYGON(((0 0,10 0,10 10,0 10,0 0),(2 2,2 8,8 8,8 2,2 2)))))").unwrap();
    for (wkt, expected) in [
        ("POINT(1 1)", Some(0.0)),
        ("POINT(5 5)", Some(3.0)),
        ("POINT(30 4)", Some(0.0)),
        ("POINT(21 2)", Some(1.0)),
        ("LINESTRING(4 3,6 3)", Some(1.0)),
        ("MULTIPOINT((25 0),(0 0))", Some(0.0)),
        ("GEOMETRYCOLLECTION EMPTY", None),
    ] {
        let other = parse_wkt(wkt).unwrap();
        assert_eq!(distance(&shape, &other), expected, "{wkt}");
        assert_eq!(distance(&other, &shape), expected, "{wkt}");
    }
}

#[test]
fn planar_distance_checks_cancellation_and_stops_at_zero() {
    let point = Geom::Point(Coord { x: 0., y: 0. });
    let mut points = vec![Coord { x: 1., y: 1. }; 4097];
    for first in [1., 0.] {
        points[0] = Coord { x: first, y: first };
        let mut checks = 0;
        let result = distance_checked(&point, &Geom::MultiPoint(points.clone()), || {
            checks += 1;
            if checks == 2 {
                Err("cancelled")
            } else {
                Ok(())
            }
        });
        assert_eq!(
            result,
            if first == 0. {
                Ok(Some(0.))
            } else {
                Err("cancelled")
            }
        );
    }
}
