//! End-to-end tests for the MySQL-8.0-compatible spatial (GEOMETRY) data
//! type and the ST_* / MBR* function suite. Exercises the whole pillar
//! through the SQL engine: type parsing, internal `SRID + WKB` storage
//! round-trip, the function library evaluated over stored columns, and the
//! SPATIAL R-tree index.

use super::support::query_rows as rows;
use super::*;
use crate::types::ColumnType;

fn cell(engine: &StorageQueryEngine, sql: &str) -> String {
    let r = rows(engine, sql);
    assert_eq!(r.len(), 1, "expected exactly one row for `{sql}`");
    assert_eq!(r[0].len(), 1, "expected exactly one column for `{sql}`");
    r[0][0].to_display_string()
}

fn column_types(engine: &StorageQueryEngine, sql: &str) -> Vec<ColumnType> {
    match engine.execute(sql).unwrap() {
        QueryResponse::ResultSet(rs) => rs.columns.iter().map(|c| c.column_type).collect(),
        other => panic!("expected a result set for `{sql}`, got {other:?}"),
    }
}

#[test]
fn geometry_subtypes_parse_and_describe() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    engine
        .execute(
            "CREATE TABLE g (
                id INT PRIMARY KEY,
                geom GEOMETRY,
                pt POINT,
                ls LINESTRING,
                poly POLYGON,
                mp MULTIPOINT,
                mls MULTILINESTRING,
                mpoly MULTIPOLYGON,
                gc GEOMETRYCOLLECTION
            )",
        )
        .unwrap();

    // DESCRIBE echoes the declared subtype name (MySQL behaviour).
    let described: Vec<(String, String)> = rows(&engine, "DESCRIBE g")
        .into_iter()
        .map(|r| (r[0].to_display_string(), r[1].to_display_string()))
        .collect();
    let type_of = |name: &str| {
        described
            .iter()
            .find(|(c, _)| c == name)
            .map(|(_, t)| t.clone())
            .unwrap_or_default()
    };
    assert_eq!(type_of("geom"), "geometry");
    assert_eq!(type_of("pt"), "point");
    assert_eq!(type_of("ls"), "linestring");
    assert_eq!(type_of("poly"), "polygon");
    assert_eq!(type_of("mp"), "multipoint");
    assert_eq!(type_of("mls"), "multilinestring");
    assert_eq!(type_of("mpoly"), "multipolygon");
    assert_eq!(type_of("gc"), "geometrycollection");

    // Every geometry column advertises the GEOMETRY wire type.
    assert_eq!(
        column_types(&engine, "SELECT geom, pt, poly FROM g"),
        vec![
            ColumnType::Geometry,
            ColumnType::Geometry,
            ColumnType::Geometry
        ]
    );
}

#[test]
fn spatial_limit_is_pull_bounded_and_preserves_offset_and_blocking_results() {
    use crate::engine::executor::vec::config::{with_vec_mode, VecMode};
    let dir = tempfile::tempdir_in(crate::util::file::test_temp_dir()).unwrap();
    let engine = open_test_engine(dir.path());
    engine.execute("CREATE TABLE limit_geo(id INT PRIMARY KEY,g POINT NOT NULL SRID 0,s VARCHAR(20),d DECIMAL(12,3),SPATIAL KEY sp(g))").unwrap();
    engine.execute("INSERT INTO limit_geo SELECT n,POINT(MOD(n,100),FLOOR(n/100)),IF(MOD(n,7)=0,NULL,CONCAT('value',n)),n/8 FROM generate_series(0,3999) s(n)").unwrap();
    let predicate =
        "MBRIntersects(g,ST_GeomFromText('POLYGON((20.1 -1,40.1 -1,40.1 50,20.1 50,20.1 -1))'))";
    let projection = "id,s,d,ST_AsText(g)";
    let full = rows(
        &engine,
        &format!(
            "SELECT {projection} FROM limit_geo IGNORE INDEX(sp) WHERE {predicate} ORDER BY id"
        ),
    );
    for hint in ["FORCE INDEX(sp)", "IGNORE INDEX(sp)"] {
        for mode in [VecMode::Auto, VecMode::On, VecMode::Off] {
            with_vec_mode(mode, || {
                for (limit, offset) in [(0, 0), (1, 0), (7, 5), (31, 40), (100, 750)] {
                    let sql = format!("SELECT {projection} FROM limit_geo {hint} WHERE {predicate} ORDER BY id LIMIT {limit} OFFSET {offset}");
                    let expected = full
                        .iter()
                        .skip(offset)
                        .take(limit)
                        .cloned()
                        .collect::<Vec<_>>();
                    assert_eq!(rows(&engine, &sql), expected, "{sql}: {mode:?}");
                    let sql = format!("SELECT {projection} FROM limit_geo {hint} WHERE {predicate} LIMIT {limit} OFFSET {offset}");
                    let actual = rows(&engine, &sql);
                    assert_eq!(actual.len(), limit.min(full.len().saturating_sub(offset)));
                    assert!(
                        actual.iter().all(|row| full.contains(row)),
                        "{sql}: {mode:?}"
                    );
                }
                assert_eq!(
                    cell(
                        &engine,
                        &format!("SELECT COUNT(*) FROM limit_geo {hint} WHERE {predicate} LIMIT 1")
                    ),
                    full.len().to_string()
                );
            });
        }
    }
    with_vec_mode(VecMode::On, || {
        let scan = super::explain_analyze_tree(
            &engine,
            &format!(
                "SELECT id FROM limit_geo IGNORE INDEX(sp) WHERE {predicate} LIMIT 7 OFFSET 5"
            ),
        );
        let evaluated = scan
            .split_whitespace()
            .filter_map(|word| word.strip_prefix("scalar_rows="))
            .filter_map(|value| value.parse::<usize>().ok())
            .sum::<usize>();
        assert!(
            evaluated < 1000,
            "a small LIMIT must not fill a throughput batch: {scan}"
        );
        let index = super::explain_analyze_tree(
            &engine,
            &format!("SELECT id FROM limit_geo FORCE INDEX(sp) WHERE {predicate} LIMIT 7 OFFSET 5"),
        );
        assert!(
            index.contains("conversion_rows=12"),
            "the lazy spatial adapter must retain the LIMIT window: {index}"
        );
    });
}

#[test]
fn geometry_column_requires_an_explicit_constructor() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    engine
        .execute("CREATE TABLE g (id INT PRIMARY KEY, geom GEOMETRY)")
        .unwrap();
    // MySQL does not implicitly interpret text or binary strings as geometry.
    let text_err = engine
        .execute("INSERT INTO g VALUES (1, 'POINT(3 4)')")
        .unwrap_err();
    assert_eq!(text_err.code(), 1416);
    let wkb_err = engine
        .execute(
            "INSERT INTO g VALUES \
             (2, ST_AsWKB(ST_GeomFromText('POINT(3 4)')))",
        )
        .unwrap_err();
    assert_eq!(wkb_err.code(), 1416);

    engine
        .execute("INSERT INTO g VALUES (3, ST_GeomFromText('POINT(3 4)'))")
        .unwrap();
    // ST_AsText renders the stored internal geometry back to WKT.
    assert_eq!(
        cell(&engine, "SELECT ST_AsText(geom) FROM g WHERE id = 3"),
        "POINT(3 4)"
    );
    assert_eq!(
        cell(&engine, "SELECT ST_GeometryType(geom) FROM g WHERE id = 3"),
        "POINT"
    );
}

#[test]
fn geometry_column_srid_round_trips_through_ddl_and_metadata() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    engine
        .execute(
            "CREATE TABLE g (
                id INT PRIMARY KEY,
                geom GEOMETRY NOT NULL SRID 4326
            )",
        )
        .unwrap();

    let create = rows(&engine, "SHOW CREATE TABLE g");
    let ddl = create[0][1].to_display_string();
    assert!(ddl.contains("`geom` geometry NOT NULL SRID 4326"), "{ddl}");
    assert_eq!(
        cell(
            &engine,
            "SELECT SRS_ID FROM information_schema.st_geometry_columns \
             WHERE TABLE_NAME = 'g' AND COLUMN_NAME = 'geom'"
        ),
        "4326"
    );

    let err = engine
        .execute("INSERT INTO g VALUES (1, ST_GeomFromText('POINT(1 2)', 0))")
        .unwrap_err();
    assert_eq!(err.code(), 3643);
    engine
        .execute("INSERT INTO g VALUES (2, ST_GeomFromText('POINT(1 2)', 4326))")
        .unwrap();
}

#[test]
fn mysql8046_srs_and_unit_catalogs_are_complete() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    assert_eq!(
        cell(
            &engine,
            "SELECT COUNT(*) FROM information_schema.st_spatial_reference_systems"
        ),
        "5152"
    );
    assert_eq!(
        cell(
            &engine,
            "SELECT COUNT(*) FROM information_schema.st_units_of_measure"
        ),
        "47"
    );
    assert_eq!(
        cell(
            &engine,
            "SELECT SRS_NAME FROM information_schema.st_spatial_reference_systems \
             WHERE SRS_ID = 4326"
        ),
        "WGS 84"
    );

    let err = engine
        .execute("SELECT ST_GeomFromText('POINT(1 2)', 99999)")
        .unwrap_err();
    assert_eq!(err.code(), 3548);
}

#[test]
fn spatial_index_requires_explicit_not_null_and_srid_for_planning() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    let err = engine
        .execute("CREATE TABLE bad (g GEOMETRY, SPATIAL INDEX(g))")
        .unwrap_err();
    assert_eq!(err.code(), 1252);

    engine
        .execute("CREATE TABLE unrestricted (g GEOMETRY NOT NULL, SPATIAL INDEX(g))")
        .unwrap();
    engine
        .execute(
            "CREATE TABLE restricted (
                g GEOMETRY NOT NULL SRID 0,
                SPATIAL INDEX(g)
            )",
        )
        .unwrap();
    let predicate = "MBRIntersects(g, ST_GeomFromText('POLYGON((0 0,2 0,2 2,0 2,0 0))'))";
    let unrestricted = rows(
        &engine,
        &format!("EXPLAIN SELECT * FROM unrestricted WHERE {predicate}"),
    );
    assert!(
        !unrestricted.iter().flatten().any(|v| v
            .to_display_string()
            .to_ascii_lowercase()
            .contains("spatial")),
        "{unrestricted:?}"
    );
    let restricted = rows(
        &engine,
        &format!("EXPLAIN SELECT * FROM restricted WHERE {predicate}"),
    );
    assert!(
        restricted.iter().flatten().any(|v| v
            .to_display_string()
            .to_ascii_lowercase()
            .contains("spatial")),
        "{restricted:?}"
    );
}

#[test]
fn spatial_index_prepared_probe_rebinds_without_replanning() {
    use crate::engine::api::QueryEngine as _;
    use crate::engine::params::with_params;

    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    engine
        .execute(
            "CREATE TABLE places (
                id INT PRIMARY KEY,
                g GEOMETRY NOT NULL SRID 0,
                SPATIAL INDEX(g)
            )",
        )
        .unwrap();
    engine
        .execute(
            "INSERT INTO places VALUES
             (1, Point(1,1)), (2, Point(10,10)), (3, Point(20,20))",
        )
        .unwrap();

    let sql = "SELECT id FROM places
               WHERE MBRIntersects(g, ST_GeomFromText(?))
               ORDER BY id";
    let mut session = SessionContext::system_default();
    let prepared = engine.prepare_cached(&mut session, sql, 1).unwrap();
    let execute = |session: &mut SessionContext, wkt: &str| {
        let response = with_params(vec![Value::String(wkt.to_string())], || {
            engine
                .execute_prepared_statement(session, sql, (*prepared).clone())
                .expect("prepared spatial SELECT")
        })
        .unwrap();
        match response.materialize().unwrap() {
            QueryResponse::ResultSet(result) => result
                .rows
                .into_iter()
                .map(|row| row[0].to_display_string())
                .collect::<Vec<_>>(),
            other => panic!("expected result set, got {other:?}"),
        }
    };
    assert_eq!(
        execute(&mut session, "POLYGON((0 0,2 0,2 2,0 2,0 0))"),
        vec!["1"]
    );
    assert_eq!(
        execute(&mut session, "POLYGON((9 9,11 9,11 11,9 11,9 9))"),
        vec!["2"]
    );
}

#[test]
fn contains_prepared_rebinding_preserves_boundaries_holes_nulls_and_point_sets() {
    use crate::engine::api::QueryEngine as _;
    use crate::engine::executor::vec::config::{with_vec_mode, VecMode};
    use crate::engine::params::with_params;
    let dir = tempfile::tempdir_in(crate::util::file::test_temp_dir()).unwrap();
    let engine = open_test_engine(dir.path());
    engine
        .execute("CREATE TABLE contains_args(id INT PRIMARY KEY,g GEOMETRY SRID 0)")
        .unwrap();
    engine.execute("INSERT INTO contains_args VALUES(1,POINT(0,0)),(2,POINT(1,1)),(3,POINT(3,3)),(4,ST_GeomFromText('MULTIPOINT(0 0,1 1)')),(5,ST_GeomFromText('MULTIPOINT(0 0,4 0)')),(6,NULL),(7,POINT(8,8))").unwrap();
    let sql = "SELECT id,ST_Contains(ST_GeomFromText(?),g),ST_Within(g,ST_GeomFromText(?)) FROM contains_args ORDER BY id";
    for mode in [VecMode::Auto, VecMode::On, VecMode::Off] {
        let mut session = SessionContext::system_default();
        let parsed = engine.prepare_cached(&mut session, sql, 2).unwrap();
        for (wkt, expected) in [
            ("POLYGON((0 0,4 0,4 4,0 4,0 0))", [0, 1, 1, 1, 0, -1, 0]),
            (
                "POLYGON((0 0,6 0,6 6,0 6,0 0),(2 2,4 2,4 4,2 4,2 2))",
                [0, 1, 0, 1, 0, -1, 0],
            ),
            ("LINESTRING(0 0,4 4)", [0, 1, 1, 1, 0, -1, 0]),
            ("POINT(1 1)", [0, 1, 0, 0, 0, -1, 0]),
            (
                "GEOMETRYCOLLECTION(POLYGON((0 0,2 0,2 4,0 4,0 0)),POLYGON((2 0,4 0,4 4,2 4,2 0)))",
                [0, 1, 1, 1, 0, -1, 0],
            ),
        ] {
            let response = with_vec_mode(mode, || {
                with_params(
                    vec![Value::String(wkt.into()), Value::String(wkt.into())],
                    || {
                        engine
                            .execute_prepared_statement(&mut session, sql, (*parsed).clone())
                            .unwrap()
                    },
                )
            })
            .unwrap()
            .materialize()
            .unwrap();
            let QueryResponse::ResultSet(result) = response else {
                panic!("expected result set")
            };
            let expected = expected
                .into_iter()
                .enumerate()
                .map(|(id, value)| {
                    let value = if value < 0 {
                        Value::Null
                    } else {
                        Value::Int(value)
                    };
                    vec![Value::Int(id as i64 + 1), value.clone(), value]
                })
                .collect::<Vec<_>>();
            assert_eq!(result.rows, expected, "{mode:?}: {wkt}");
        }
    }
}

#[test]
fn typed_column_rejects_wrong_subtype() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    engine
        .execute("CREATE TABLE g (id INT PRIMARY KEY, pt POINT)")
        .unwrap();
    // A POLYGON cannot be stored in a POINT column.
    let err =
        engine.execute("INSERT INTO g VALUES (1, ST_GeomFromText('POLYGON((0 0,1 0,1 1,0 0))'))");
    assert!(err.is_err(), "expected subtype violation, got {err:?}");
}

/// One-row scalar from a constant `SELECT` (no table needed).
fn scalar(engine: &StorageQueryEngine, expr: &str) -> String {
    cell(engine, &format!("SELECT {expr}"))
}

#[test]
fn constructors_and_format() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());

    // WKT round-trip across types.
    assert_eq!(
        scalar(
            &engine,
            "ST_AsText(ST_GeomFromText('LINESTRING(0 0,1 1,2 2)'))"
        ),
        "LINESTRING(0 0,1 1,2 2)"
    );
    assert_eq!(
        scalar(
            &engine,
            "ST_AsText(ST_PolygonFromText('POLYGON((0 0,4 0,4 4,0 4,0 0))'))"
        ),
        "POLYGON((0 0,4 0,4 4,0 4,0 0))"
    );
    // MySQL exposes Point(), not ST_Point().
    assert_eq!(scalar(&engine, "ST_AsText(Point(3, 4))"), "POINT(3 4)");
    assert_eq!(
        engine.execute("SELECT ST_Point(3, 4)").unwrap_err().code(),
        1305
    );
    // WKB round-trip: text -> WKB -> geometry -> text.
    assert_eq!(
        scalar(
            &engine,
            "ST_AsText(ST_GeomFromWKB(ST_AsBinary(ST_GeomFromText('POINT(1 2)'))))"
        ),
        "POINT(1 2)"
    );
    // Generic byte consumers see MySQL's internal SRID+WKB representation,
    // not the WKT display form.
    let linestring = "ST_GeomFromText('LINESTRING(-1 -1, 1 -1, -1 -1, -1 1, 1 1)')";
    assert_eq!(
        scalar(&engine, &format!("HEX({linestring})")),
        "00000000010200000005000000000000000000F0BF000000000000F0BF\
         000000000000F03F000000000000F0BF000000000000F0BF000000000000F0BF\
         000000000000F0BF000000000000F03F000000000000F03F000000000000F03F"
            .replace(' ', "")
    );
    assert_eq!(
        scalar(&engine, &format!("CRC32({linestring})")),
        "2439882226"
    );
    let mut mixed_session = SessionContext::default();
    engine
        .execute_with_session(&mut mixed_session, "SET @mixed_text = 'abc'")
        .unwrap();
    engine
        .execute_with_session(
            &mut mixed_session,
            "SET @mixed_geom = \
             ST_GeomFromText('POLYGON((0 0,1 0,1 1,0 0))')",
        )
        .unwrap();
    let QueryResponse::ResultSet(mixed_result) = engine
        .execute_with_session(&mut mixed_session, "SELECT @mixed_text > @mixed_geom")
        .unwrap()
    else {
        panic!("expected mixed geometry comparison result");
    };
    assert_eq!(mixed_result.rows, vec![vec![Value::Int(1)]]);
    // GeoJSON round-trip.
    assert_eq!(
        scalar(
            &engine,
            "ST_AsText(ST_GeomFromGeoJSON('{\"type\":\"Point\",\"coordinates\":[5,6]}'))"
        ),
        "POINT(6 5)"
    );
    // ST_AsGeoJSON yields a JSON document.
    assert_eq!(
        scalar(&engine, "ST_AsGeoJSON(ST_GeomFromText('POINT(1 2)'))"),
        r#"{"type": "Point", "coordinates": [1.0, 2.0]}"#
    );
    // Typed constructor enforces the geometry type.
    assert!(engine
        .execute("SELECT ST_PointFromText('LINESTRING(0 0,1 1)')")
        .is_err());
}

#[test]
fn spatial_function_result_metadata_matches_mysql() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());

    assert_eq!(
        column_types(
            &engine,
            "SELECT ST_X(Point(1,2)), ST_Y(Point(1,2)), ST_SRID(Point(1,2))"
        ),
        vec![ColumnType::Double, ColumnType::Double, ColumnType::LongLong]
    );
    assert_eq!(
        column_types(
            &engine,
            "SELECT ST_X(Point(1,2),3), ST_SRID(Point(1,2),4326)"
        ),
        vec![ColumnType::Geometry, ColumnType::Geometry]
    );
    assert_eq!(
        column_types(&engine, "SELECT ST_AsText(Point(1,2))"),
        vec![ColumnType::Blob]
    );
    assert_eq!(
        column_types(&engine, "SELECT ST_Collect(Point(1,2))"),
        vec![ColumnType::Geometry]
    );
}

#[test]
fn st_collect_aggregate_preserves_srid_and_narrows_type() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    engine
        .execute("CREATE TABLE g (id INT PRIMARY KEY, p GEOMETRY SRID 0)")
        .unwrap();
    engine
        .execute(
            "INSERT INTO g VALUES
             (1, Point(1,2)), (2, Point(3,4)), (3, Point(1,2)), (4, NULL)",
        )
        .unwrap();
    assert_eq!(
        cell(
            &engine,
            "SELECT ST_GeometryType(ST_Collect(DISTINCT p)) FROM g"
        ),
        "MULTIPOINT"
    );
    assert_eq!(
        cell(
            &engine,
            "SELECT ST_NumGeometries(ST_Collect(DISTINCT p)) FROM g"
        ),
        "2"
    );
    assert_eq!(cell(&engine, "SELECT ST_SRID(ST_Collect(p)) FROM g"), "0");
}

#[test]
fn properties_and_accessors() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    let ls = "ST_GeomFromText('LINESTRING(0 0,1 1,2 2)')";
    let poly = "ST_GeomFromText('POLYGON((0 0,4 0,4 4,0 4,0 0),(1 1,2 1,2 2,1 2,1 1))')";

    assert_eq!(
        scalar(&engine, &format!("ST_GeometryType({poly})")),
        "POLYGON"
    );
    assert_eq!(scalar(&engine, &format!("ST_Dimension({poly})")), "2");
    assert_eq!(scalar(&engine, &format!("ST_IsEmpty({ls})")), "0");
    assert_eq!(
        scalar(&engine, "ST_IsEmpty(ST_GeomFromText('LINESTRING EMPTY'))"),
        "1"
    );
    assert_eq!(scalar(&engine, &format!("ST_NumPoints({ls})")), "3");
    assert_eq!(
        scalar(&engine, &format!("ST_AsText(ST_StartPoint({ls}))")),
        "POINT(0 0)"
    );
    assert_eq!(
        scalar(&engine, &format!("ST_AsText(ST_EndPoint({ls}))")),
        "POINT(2 2)"
    );
    assert_eq!(
        scalar(&engine, &format!("ST_AsText(ST_PointN({ls}, 2))")),
        "POINT(1 1)"
    );
    assert_eq!(
        scalar(&engine, &format!("ST_NumInteriorRings({poly})")),
        "1"
    );
    assert_eq!(
        scalar(&engine, &format!("ST_AsText(ST_ExteriorRing({poly}))")),
        "LINESTRING(0 0,4 0,4 4,0 4,0 0)"
    );
    assert_eq!(
        scalar(&engine, &format!("ST_AsText(ST_InteriorRingN({poly}, 1))")),
        "LINESTRING(1 1,2 1,2 2,1 2,1 1)"
    );
    // Point coordinate accessors.
    assert_eq!(scalar(&engine, "ST_X(Point(3, 4))"), "3");
    assert_eq!(scalar(&engine, "ST_Y(Point(3, 4))"), "4");
    assert_eq!(
        scalar(&engine, "ST_AsText(ST_X(Point(3, 4), 9))"),
        "POINT(9 4)"
    );
    // Multi geometry navigation.
    let mp = "ST_GeomFromText('MULTIPOINT(0 0,1 1,2 2)')";
    assert_eq!(scalar(&engine, &format!("ST_NumGeometries({mp})")), "3");
    assert_eq!(
        scalar(&engine, &format!("ST_AsText(ST_GeometryN({mp}, 2))")),
        "POINT(1 1)"
    );
    // Closedness.
    assert_eq!(
        scalar(
            &engine,
            "ST_IsClosed(ST_GeomFromText('LINESTRING(0 0,1 0,1 1,0 0)'))"
        ),
        "1"
    );
    assert_eq!(
        scalar(
            &engine,
            "ST_IsClosed(ST_GeomFromText('LINESTRING(0 0,1 1)'))"
        ),
        "0"
    );
    assert_eq!(scalar(&engine, "ST_IsClosed(Point(0,0))"), "NULL");
}

#[test]
fn measurement_and_construction() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    let poly = "ST_GeomFromText('POLYGON((0 0,4 0,4 4,0 4,0 0))')";

    assert_eq!(scalar(&engine, &format!("ST_Area({poly})")), "16");
    assert_eq!(
        scalar(
            &engine,
            "ST_Length(ST_GeomFromText('LINESTRING(0 0,3 0,3 4)'))"
        ),
        "7"
    );
    assert_eq!(scalar(&engine, "ST_Distance(Point(0,0), Point(3,4))"), "5");
    assert_eq!(
        scalar(&engine, &format!("ST_AsText(ST_Centroid({poly}))")),
        "POINT(2 2)"
    );
    assert_eq!(
        scalar(&engine, &format!("ST_AsText(ST_Envelope({poly}))")),
        "POLYGON((0 0,4 0,4 4,0 4,0 0))"
    );
    assert_eq!(
        scalar(
            &engine,
            "ST_Area(ST_ConvexHull(ST_GeomFromText('MULTIPOINT(0 0,1 0,1 1,0 1,0.5 0.5)')))"
        ),
        "1"
    );
    // Spherical distance ~1 deg lon at equator ≈ 111 km.
    let d: f64 = scalar(
        &engine,
        "ST_Distance_Sphere(ST_GeomFromText('POINT(0 0)'), ST_GeomFromText('POINT(1 0)'))",
    )
    .parse()
    .unwrap();
    assert!((d - 111_195.0).abs() < 500.0, "got {d}");
}

#[test]
fn geographic_measurements_fail_explicitly_without_a_geodesic_kernel() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    for sql in [
        "SELECT ST_Distance(
            ST_GeomFromText('POINT(0 0)',4326),
            ST_GeomFromText('POINT(0 1)',4326),
            'kilometre'
        )",
        "SELECT ST_Length(
            ST_GeomFromText('LINESTRING(0 0,0 1)',4326),
            'kilometre'
        )",
        "SELECT ST_Area(ST_GeomFromText(
            'POLYGON((0 0,1 0,1 1,0 1,0 0))',
            4326
        ))",
    ] {
        let err = engine.execute(sql).unwrap_err();
        assert_eq!(err.code(), 3618, "{sql}: {err}");
        assert_eq!(err.sql_state(), "22S00", "{sql}: {err}");
    }

    let unknown_length = engine
        .execute("SELECT ST_Distance(Point(0,0),Point(1,1),'foot')")
        .unwrap_err();
    assert_eq!(unknown_length.code(), 3882);
    assert_eq!(unknown_length.sql_state(), "SU001");
}

#[test]
fn predicates_mbr_and_topological() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    let poly = "ST_GeomFromText('POLYGON((0 0,4 0,4 4,0 4,0 0))')";

    // Exact topological predicates.
    assert_eq!(
        scalar(&engine, &format!("ST_Contains({poly}, Point(2,2))")),
        "1"
    );
    assert_eq!(
        scalar(&engine, &format!("ST_Contains({poly}, Point(2,0))")),
        "0",
        "a boundary point is not contained"
    );
    assert_eq!(
        scalar(&engine, &format!("ST_Within(Point(2,2), {poly})")),
        "1"
    );
    assert_eq!(
        scalar(&engine, &format!("ST_Disjoint({poly}, Point(9,9))")),
        "1"
    );
    assert_eq!(
        scalar(
            &engine,
            "ST_Intersects(ST_GeomFromText('LINESTRING(0 0,4 4)'), ST_GeomFromText('LINESTRING(0 4,4 0)'))"
        ),
        "1"
    );

    // MBR predicates (bounding-box based, exact).
    assert_eq!(
        scalar(&engine, &format!("MBRContains({poly}, Point(2,2))")),
        "1"
    );
    assert_eq!(
        scalar(&engine, &format!("MBRWithin(Point(2,2), {poly})")),
        "1"
    );
    assert_eq!(
        scalar(&engine, &format!("MBRIntersects({poly}, Point(9,9))")),
        "0"
    );
    assert_eq!(
        scalar(&engine, &format!("MBRDisjoint({poly}, Point(9,9))")),
        "1"
    );
}

#[test]
fn srid_round_trips_through_column() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    engine
        .execute("CREATE TABLE g (id INT PRIMARY KEY, geom GEOMETRY)")
        .unwrap();
    engine
        .execute("INSERT INTO g VALUES (1, ST_GeomFromText('POINT(13 52)', 4326))")
        .unwrap();
    assert_eq!(
        cell(&engine, "SELECT ST_SRID(geom) FROM g WHERE id = 1"),
        "4326"
    );
    assert_eq!(
        cell(&engine, "SELECT ST_AsText(geom) FROM g WHERE id = 1"),
        "POINT(13 52)"
    );
    // ST_SRID(g, srid) sets the SRID.
    assert_eq!(
        cell(
            &engine,
            "SELECT ST_SRID(ST_SRID(geom, 0)) FROM g WHERE id = 1"
        ),
        "0"
    );
}

#[test]
fn planar_constructive_ops_and_buffer_tokens() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    let left = "ST_GeomFromText('POLYGON((0 0,2 0,2 2,0 2,0 0))')";
    let right = "ST_GeomFromText('POLYGON((1 1,3 1,3 3,1 3,1 1))')";
    for (function, expected) in [
        ("ST_Union", "7"),
        ("ST_Intersection", "1"),
        ("ST_Difference", "3"),
        ("ST_SymDifference", "6"),
    ] {
        assert_eq!(
            scalar(&engine, &format!("ST_Area({function}({left},{right}))")),
            expected
        );
    }
    assert_eq!(
        scalar(
            &engine,
            "ST_NumPoints(ST_ExteriorRing(ST_Buffer(Point(0,0),1)))"
        ),
        "33"
    );
    let left = "ST_GeomFromText('LINESTRING(0 0,3 0)')";
    let right = "ST_GeomFromText('LINESTRING(4 0,2 0)')";
    for (function, expected) in [
        ("ST_Union", "4"),
        ("ST_Intersection", "1"),
        ("ST_Difference", "2"),
        ("ST_SymDifference", "3"),
    ] {
        assert_eq!(
            scalar(&engine, &format!("ST_Length({function}({left},{right}))")),
            expected
        );
    }
    for sql in [
        "SELECT ST_Buffer(ST_SRID(Point(0,0),4326),1)",
        "SELECT ST_Intersection(ST_SRID(Point(1,1),4326),ST_SRID(Point(0,0),4326))",
    ] {
        assert_eq!(engine.execute(sql).unwrap_err().code(), 3618);
    }
    // MySQL's buffer strategy token is a stable 12-byte little-endian
    // binary string: u32 strategy id followed by the f64 parameter.
    assert_eq!(
        scalar(&engine, "HEX(ST_Buffer_Strategy('point_circle', 32))"),
        "050000000000000000004040"
    );
    assert_eq!(
        scalar(&engine, "HEX(ST_Buffer_Strategy('end_flat'))"),
        "020000000000000000000000"
    );
}

#[test]
fn spatial_index_ddl_dml_and_metadata() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    engine
        .execute(
            "CREATE TABLE places (id INT PRIMARY KEY, loc GEOMETRY NOT NULL, SPATIAL INDEX(loc))",
        )
        .unwrap();
    // INSERT maintains the spatial index (stored as an MBR B-tree).
    for i in 0..20 {
        engine
            .execute(&format!(
                "INSERT INTO places VALUES ({i}, ST_GeomFromText('POINT({i} {i})'))"
            ))
            .unwrap();
    }

    // SHOW INDEX advertises the SPATIAL index type.
    let show = rows(&engine, "SHOW INDEX FROM places");
    let has_spatial = show.iter().any(|r| {
        r.iter()
            .any(|c| c.to_display_string().eq_ignore_ascii_case("SPATIAL"))
    });
    assert!(
        has_spatial,
        "SHOW INDEX should list the SPATIAL index: {show:?}"
    );

    // information_schema.statistics reflects INDEX_TYPE = SPATIAL.
    let stat = cell(
        &engine,
        "SELECT INDEX_TYPE FROM information_schema.statistics \
         WHERE TABLE_NAME = 'places' AND COLUMN_NAME = 'loc'",
    );
    assert_eq!(stat.to_ascii_uppercase(), "SPATIAL");

    // Contains excludes boundary points; Covers includes all four points.
    let cnt = cell(
        &engine,
        "SELECT COUNT(*) FROM places \
         WHERE MBRContains(ST_GeomFromText('POLYGON((2 2,5 2,5 5,2 5,2 2))'), loc)",
    );
    assert_eq!(cnt, "2");
    assert_eq!(cell(&engine,"SELECT COUNT(*) FROM places WHERE MBRCovers(ST_GeomFromText('POLYGON((2 2,5 2,5 5,2 5,2 2))'),loc)"),"4");

    // DELETE then re-query stays correct (index entry removed too).
    engine.execute("DELETE FROM places WHERE id = 3").unwrap();
    let cnt2 = cell(
        &engine,
        "SELECT COUNT(*) FROM places \
         WHERE MBRContains(ST_GeomFromText('POLYGON((2 2,5 2,5 5,2 5,2 2))'), loc)",
    );
    assert_eq!(cnt2, "1");

    // DROP the index.
    engine.execute("DROP INDEX loc ON places").unwrap();
}

#[test]
fn spatial_index_drives_query_and_matches_full_scan() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    engine
        .execute(
            "CREATE TABLE places (
                id INT PRIMARY KEY,
                loc GEOMETRY NOT NULL SRID 0,
                SPATIAL INDEX(loc)
            )",
        )
        .unwrap();
    // A 15×15 grid of points.
    for x in 0..15 {
        for y in 0..15 {
            let id = x * 15 + y;
            engine
                .execute(&format!(
                    "INSERT INTO places VALUES ({id}, ST_GeomFromText('POINT({x} {y})'))"
                ))
                .unwrap();
        }
    }

    // Window query driven by the spatial index. Contains excludes boundary
    // points, so x,y in {4,5,6} yields nine rows; Covers yields 25.
    let q = "SELECT id FROM places \
             WHERE MBRContains(ST_GeomFromText('POLYGON((3 3,7 3,7 7,3 7,3 3))'), loc) \
             ORDER BY id";
    let got = rows(&engine, q);
    assert_eq!(got.len(), 9, "indexed spatial query row count");
    assert_eq!(
        rows(&engine, &q.replace("MBRContains", "MBRCovers")).len(),
        25
    );

    // EXPLAIN confirms the spatial index is chosen.
    let explained = rows(&engine, &format!("EXPLAIN {q}"));
    let mentions_spatial = explained.iter().flatten().any(|c| {
        let s = c.to_display_string().to_ascii_lowercase();
        s.contains("spatial")
    });
    assert!(
        mentions_spatial,
        "EXPLAIN should show the spatial index: {explained:?}"
    );

    // ST_Contains (exact topological) over the index agrees with the count
    // obtained by a non-indexed scan of the same predicate on a twin table.
    let exact = "SELECT COUNT(*) FROM places \
                 WHERE ST_Contains(ST_GeomFromText('POLYGON((3 3,7 3,7 7,3 7,3 3))'), loc)";
    // Points strictly inside the polygon (boundary excluded): x,y ∈ {4,5,6} ⇒ 9.
    assert_eq!(cell(&engine, exact), "9");

    // A window matching nothing returns no rows (and does not error).
    let empty = rows(
        &engine,
        "SELECT id FROM places \
         WHERE MBRIntersects(ST_GeomFromText('POLYGON((100 100,101 100,101 101,100 101,100 100))'), loc)",
    );
    assert!(empty.is_empty());
}

#[test]
fn geometry_group_by_and_order_by() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    engine
        .execute("CREATE TABLE g (id INT PRIMARY KEY, p POINT NOT NULL)")
        .unwrap();
    for (id, wkt) in [
        (1, "POINT(2 2)"),
        (2, "POINT(1 1)"),
        (3, "POINT(2 2)"),
        (4, "POINT(3 3)"),
    ] {
        engine
            .execute(&format!(
                "INSERT INTO g VALUES ({id}, ST_GeomFromText('{wkt}'))"
            ))
            .unwrap();
    }
    // GROUP BY a geometry column: the two identical POINT(2 2) rows collapse
    // into one group (grouping keys on the internal byte form). 3 groups with
    // counts {1, 1, 2}.
    let mut counts: Vec<i64> = rows(&engine, "SELECT COUNT(*) FROM g GROUP BY p")
        .iter()
        .map(|r| r[0].to_display_string().parse().unwrap())
        .collect();
    counts.sort();
    assert_eq!(
        counts,
        vec![1, 1, 2],
        "GROUP BY geometry groups identical points"
    );

    // ORDER BY a geometry column is deterministic — it orders by the internal
    // binary form (like MySQL, not by coordinates). The order is stable across
    // runs and the two identical points sort adjacently.
    let order_of = |e: &StorageQueryEngine| -> Vec<String> {
        rows(e, "SELECT id FROM g ORDER BY p, id")
            .iter()
            .map(|r| r[0].to_display_string())
            .collect()
    };
    let o1 = order_of(&engine);
    let o2 = order_of(&engine);
    assert_eq!(o1, o2, "ORDER BY geometry is deterministic");
    assert_eq!(o1.len(), 4);
    let pos1 = o1.iter().position(|x| x == "1").unwrap() as i64;
    let pos3 = o1.iter().position(|x| x == "3").unwrap() as i64;
    assert_eq!((pos1 - pos3).abs(), 1, "identical points sort adjacently");
}

#[test]
fn srid_mismatch_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    let r = engine.execute(
        "SELECT ST_Distance(ST_GeomFromText('POINT(0 0)', 4326), ST_GeomFromText('POINT(1 1)', 0))",
    );
    assert!(r.is_err(), "SRID mismatch should error, got {r:?}");
}

#[test]
fn spatial_index_partition_queries_rollback_and_restart() {
    std::fs::create_dir_all("/tmp/mydb").unwrap();
    let dir = tempfile::tempdir_in("/tmp/mydb").unwrap();
    {
        let engine = StorageQueryEngine::open(dir.path()).unwrap();
        engine.execute("CREATE TABLE persistent_places(id INT PRIMARY KEY, g POINT NOT NULL SRID 0, SPATIAL KEY sp(g)) PARTITION BY RANGE(id) (PARTITION p0 VALUES LESS THAN(10), PARTITION p1 VALUES LESS THAN MAXVALUE)").unwrap();
        engine.execute("INSERT INTO persistent_places VALUES(1,ST_GeomFromText('POINT(1 1)')),(11,ST_GeomFromText('POINT(1 1)')),(12,ST_GeomFromText('POINT(20 20)'))").unwrap();
        let filter = "MBRIntersects(g,ST_GeomFromText('POLYGON((0 0,3 0,3 3,0 3,0 0))'))";
        assert_eq!(
            cell(
                &engine,
                &format!("SELECT COUNT(*) FROM persistent_places WHERE {filter}")
            ),
            "2"
        );
        assert_eq!(
            cell(
                &engine,
                &format!("SELECT COUNT(*) FROM persistent_places WHERE id<10 AND {filter}")
            ),
            "1"
        );
        let indexed = rows(
            &engine,
            &format!("SELECT id FROM persistent_places FORCE INDEX(sp) WHERE {filter} ORDER BY id"),
        );
        let scanned = rows(
            &engine,
            &format!(
                "SELECT id FROM persistent_places IGNORE INDEX(sp) WHERE {filter} ORDER BY id"
            ),
        );
        assert_eq!(indexed, scanned);
        let mut session = SessionContext::system_default();
        engine.execute_with_session(&mut session, "BEGIN").unwrap();
        engine
            .execute_with_session(
                &mut session,
                "UPDATE persistent_places SET g=ST_GeomFromText('POINT(100 100)') WHERE id=1",
            )
            .unwrap();
        engine
            .execute_with_session(&mut session, "ROLLBACK")
            .unwrap();
        assert_eq!(
            cell(
                &engine,
                &format!("SELECT COUNT(*) FROM persistent_places WHERE {filter}")
            ),
            "2"
        );
    }
    let engine = StorageQueryEngine::open(dir.path()).unwrap();
    assert_eq!(cell(&engine,"SELECT COUNT(*) FROM persistent_places WHERE MBRIntersects(g,ST_GeomFromText('POINT(1 1)'))"),"2");
    engine
        .execute("UPDATE persistent_places SET id=2 WHERE id=11")
        .unwrap();
    assert_eq!(cell(&engine,"SELECT COUNT(*) FROM persistent_places WHERE id<10 AND MBRIntersects(g,ST_GeomFromText('POINT(1 1)'))"),"2");
}

#[test]
fn spatial_index_persistent_ddl_lifecycle() {
    std::fs::create_dir_all("/tmp/mydb").unwrap();
    let dir = tempfile::tempdir_in("/tmp/mydb").unwrap();
    let engine = open_test_engine(dir.path());
    engine
        .execute("CREATE TABLE spatial_ddl(id INT PRIMARY KEY,g POINT NOT NULL SRID 0)")
        .unwrap();
    for id in 0..600 {
        engine
            .execute(&format!(
                "INSERT INTO spatial_ddl VALUES({id},ST_GeomFromText('POINT({id} {id})'))"
            ))
            .unwrap();
    }
    engine
        .execute("ALTER TABLE spatial_ddl ADD SPATIAL INDEX sp(g)")
        .unwrap();
    engine
        .execute("ALTER TABLE spatial_ddl RENAME INDEX sp TO renamed")
        .unwrap();
    assert_eq!(cell(&engine,"SELECT COUNT(*) FROM spatial_ddl FORCE INDEX(renamed) WHERE MBRIntersects(g,ST_GeomFromText('POINT(7 7)'))"),"1");
    engine.execute("OPTIMIZE TABLE spatial_ddl").unwrap();
    assert_eq!(
        cell(
            &engine,
            "SELECT COUNT(*) FROM spatial_ddl WHERE MBRIntersects(g,ST_GeomFromText('POINT(7 7)'))"
        ),
        "1"
    );
    engine.execute("TRUNCATE TABLE spatial_ddl").unwrap();
    engine
        .execute("INSERT INTO spatial_ddl VALUES(1,ST_GeomFromText('POINT(1 1)'))")
        .unwrap();
    assert_eq!(
        cell(
            &engine,
            "SELECT COUNT(*) FROM spatial_ddl WHERE MBRIntersects(g,ST_GeomFromText('POINT(1 1)'))"
        ),
        "1"
    );
    engine.execute("DROP INDEX renamed ON spatial_ddl").unwrap();
    engine
        .execute("CREATE SPATIAL INDEX replacement ON spatial_ddl(g)")
        .unwrap();
    assert_eq!(
        cell(
            &engine,
            "SELECT COUNT(*) FROM spatial_ddl WHERE MBRIntersects(g,ST_GeomFromText('POINT(1 1)'))"
        ),
        "1"
    );
}

#[test]
fn spatial_index_partition_old_snapshot_keeps_physical_identity() {
    std::fs::create_dir_all("/tmp/mydb").unwrap();
    let dir = tempfile::tempdir_in("/tmp/mydb").unwrap();
    let engine = open_test_engine(dir.path());
    engine.execute("CREATE TABLE spatial_snapshot(id INT PRIMARY KEY,g POINT NOT NULL SRID 0,SPATIAL KEY sp(g)) PARTITION BY RANGE(id) (PARTITION a VALUES LESS THAN(10),PARTITION b VALUES LESS THAN MAXVALUE)").unwrap();
    engine.execute("INSERT INTO spatial_snapshot VALUES(1,ST_GeomFromText('POINT(1 1)')),(11,ST_GeomFromText('POINT(1 1)'))").unwrap();
    let mut reader = SessionContext::system_default();
    reader.connection_id = 99101;
    let mut writer = SessionContext::system_default();
    writer.connection_id = 99102;
    engine
        .execute_with_session(
            &mut reader,
            "SET SESSION TRANSACTION ISOLATION LEVEL REPEATABLE READ",
        )
        .unwrap();
    engine
        .execute_with_session(&mut reader, "START TRANSACTION WITH CONSISTENT SNAPSHOT")
        .unwrap();
    let query="SELECT id FROM spatial_snapshot FORCE INDEX(sp) WHERE MBRIntersects(g,ST_GeomFromText('POINT(1 1)')) ORDER BY id";
    let QueryResponse::ResultSet(expected) = engine
        .execute_with_session(&mut reader, query)
        .unwrap()
        .materialize()
        .unwrap()
    else {
        panic!("rows")
    };
    engine
        .execute_with_session(
            &mut writer,
            "UPDATE spatial_snapshot SET g=ST_GeomFromText('POINT(99 99)') WHERE id=1",
        )
        .unwrap();
    let QueryResponse::ResultSet(actual) = engine
        .execute_with_session(&mut reader, query)
        .unwrap()
        .materialize()
        .unwrap()
    else {
        panic!("rows")
    };
    assert_eq!(actual.rows, expected.rows);
    engine
        .execute_with_session(&mut writer, "DELETE FROM spatial_snapshot WHERE id=11")
        .unwrap();
    let QueryResponse::ResultSet(actual) = engine
        .execute_with_session(&mut reader, query)
        .unwrap()
        .materialize()
        .unwrap()
    else {
        panic!("rows")
    };
    assert_eq!(actual.rows, expected.rows);
    engine.execute_with_session(&mut reader, "COMMIT").unwrap();
}

#[test]
fn spatial_index_temporary_and_partition_ddl() {
    std::fs::create_dir_all("/tmp/mydb").unwrap();
    let dir = tempfile::tempdir_in("/tmp/mydb").unwrap();
    let engine = open_test_engine(dir.path());
    let mut session = SessionContext::system_default();
    for sql in ["CREATE TEMPORARY TABLE spatial_tmp(id INT PRIMARY KEY,g POINT NOT NULL SRID 0,SPATIAL KEY sp(g))","INSERT INTO spatial_tmp VALUES(1,ST_GeomFromText('POINT(1 1)'))","TRUNCATE TABLE spatial_tmp","INSERT INTO spatial_tmp VALUES(2,ST_GeomFromText('POINT(1 1)'))"] {engine.execute_with_session(&mut session,sql).unwrap();}
    let QueryResponse::ResultSet(rs) = engine
        .execute_with_session(
            &mut session,
            "SELECT id FROM spatial_tmp WHERE MBRIntersects(g,ST_GeomFromText('POINT(1 1)'))",
        )
        .unwrap()
        .materialize()
        .unwrap()
    else {
        panic!("rows")
    };
    assert_eq!(rs.rows, vec![vec![Value::Int(2)]]);
    for sql in [
        "ALTER TABLE spatial_tmp DROP INDEX sp",
        "ALTER TABLE spatial_tmp ADD SPATIAL INDEX sp(g)",
        "ALTER TABLE spatial_tmp RENAME INDEX sp TO renamed",
    ] {
        engine.execute_with_session(&mut session, sql).unwrap();
    }
    let QueryResponse::ResultSet(rs)=engine.execute_with_session(&mut session,"SELECT id FROM spatial_tmp FORCE INDEX(renamed) WHERE MBRIntersects(g,ST_GeomFromText('POINT(1 1)'))").unwrap().materialize().unwrap() else {panic!("rows")};
    assert_eq!(rs.rows, vec![vec![Value::Int(2)]]);
    engine.execute("CREATE TABLE spatial_parts(id INT PRIMARY KEY,g POINT NOT NULL SRID 0,SPATIAL KEY sp(g)) PARTITION BY RANGE(id) (PARTITION a VALUES LESS THAN(10),PARTITION b VALUES LESS THAN MAXVALUE)").unwrap();
    engine.execute("INSERT INTO spatial_parts VALUES(1,ST_GeomFromText('POINT(1 1)')),(11,ST_GeomFromText('POINT(1 1)'))").unwrap();
    engine
        .execute("ALTER TABLE spatial_parts TRUNCATE PARTITION a")
        .unwrap();
    engine
        .execute("INSERT INTO spatial_parts VALUES(2,ST_GeomFromText('POINT(1 1)'))")
        .unwrap();
    assert_eq!(cell(&engine,"SELECT COUNT(*) FROM spatial_parts WHERE MBRIntersects(g,ST_GeomFromText('POINT(1 1)'))"),"2");
    engine
        .execute("ALTER TABLE spatial_parts CHECK PARTITION ALL")
        .unwrap();
}

#[test]
fn spatial_audit_20261109_ddl_metadata_and_geographic_errors() {
    let dir = tempfile::tempdir_in(crate::util::file::test_temp_dir()).unwrap();
    let engine = open_test_engine(dir.path());
    engine
        .execute("CREATE TABLE audit_geo(id INT PRIMARY KEY,g POINT NOT NULL SRID 0,KEY sg(g))")
        .unwrap();
    engine
        .execute("INSERT INTO audit_geo VALUES(1,POINT(1,1)),(2,POINT(2,2))")
        .unwrap();
    let indexes = rows(&engine, "SHOW INDEX FROM audit_geo");
    let spatial = indexes
        .iter()
        .find(|row| row[2] == Value::String("sg".into()))
        .unwrap();
    assert_eq!(spatial[5], Value::String("A".into()));
    assert_eq!(spatial[7], Value::Int(32));
    assert_eq!(spatial[10], Value::String("SPATIAL".into()));
    for sql in [
        "ALTER TABLE audit_geo MODIFY g POINT NULL SRID 0",
        "ALTER TABLE audit_geo CHANGE g g2 POINT NULL SRID 0",
    ] {
        assert_eq!(engine.execute(sql).unwrap_err().code(), 1252, "{sql}");
    }
    let plan = rows(
        &engine,
        "EXPLAIN FORMAT=TREE SELECT id FROM audit_geo WHERE id=1 AND MBRIntersects(g,POINT(1,1))",
    )[0][0]
        .to_display_string();
    assert!(
        plan.contains("PRIMARY") && !plan.contains("Spatial index scan"),
        "{plan}"
    );
    engine
        .execute("ALTER TABLE audit_geo ALTER INDEX sg INVISIBLE")
        .unwrap();
    assert_eq!(
        engine
            .execute("SELECT id FROM audit_geo FORCE INDEX(sg)")
            .unwrap_err()
            .code(),
        1176
    );
    let mut session = SessionContext::default();
    for (name, column) in [
        ("temp_geo", "g POINT NOT NULL SRID 0"),
        ("temp_blob", "b BLOB"),
    ] {
        engine
            .execute_with_session(
                &mut session,
                &format!("CREATE TEMPORARY TABLE {name}(id INT PRIMARY KEY,{column})"),
            )
            .unwrap();
        let QueryResponse::ResultSet(result) = engine
            .execute_with_session(&mut session, &format!("CHECK TABLE {name}"))
            .unwrap()
        else {
            panic!("expected check");
        };
        let check = result.rows;
        assert_eq!(check[0][3], Value::String("OK".into()), "{check:?}");
    }
    let err = engine.execute("SELECT MBRIntersects(ST_GeomFromText('LINESTRING(10 170,10 -170)',4326),ST_GeomFromText('POINT(10 0)',4326))").unwrap_err();
    assert!(err.message().contains("geographic"), "{err}");
}

#[test]
fn spatial_audit_20261109_probe_diagnostics_match_residual() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    engine.execute("CREATE TABLE probe_diag(id INT PRIMARY KEY,g POINT NOT NULL SRID 0, SPATIAL KEY sg(g))").unwrap();
    engine
        .execute("INSERT INTO probe_diag VALUES(1,POINT(1,1))")
        .unwrap();
    for predicate in [
        "MBRContains(1,g)",
        "MBRContains(ST_GeomFromText('POINT(1 1)',4326),g)",
        "MBRContains(g,ST_GeomFromText('POINT(1 1)',4326))",
    ] {
        let a = engine
            .execute(&format!(
                "SELECT id FROM probe_diag FORCE INDEX(sg) WHERE {predicate}"
            ))
            .unwrap_err();
        let b = engine
            .execute(&format!(
                "SELECT id FROM probe_diag IGNORE INDEX(sg) WHERE {predicate}"
            ))
            .unwrap_err();
        assert_eq!(
            (a.code(), a.message()),
            (b.code(), b.message()),
            "{predicate}"
        );
    }
}

#[test]
fn spatial_audit_20261109_geographic_nonpoint_probe_cannot_hide_errors() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    engine.execute("CREATE TABLE geo_probe(id INT PRIMARY KEY,g POINT NOT NULL SRID 4326,SPATIAL KEY sg(g))").unwrap();
    engine
        .execute("INSERT INTO geo_probe VALUES(1,ST_GeomFromText('POINT(65 45)',4326))")
        .unwrap();
    let mut session = SessionContext::default();
    engine
        .execute_with_session(
            &mut session,
            "SET @window=ST_GeomFromText('LINESTRING(60 0,60 90)',4326)",
        )
        .unwrap();
    for index in ["FORCE INDEX(sg)", "IGNORE INDEX(sg)"] {
        for probe in ["ST_GeomFromText('LINESTRING(60 0,60 90)',4326)", "@window"] {
            let err = engine
                .execute_with_session(
                    &mut session,
                    &format!("SELECT id FROM geo_probe {index} WHERE MBRIntersects(g,{probe})"),
                )
                .unwrap_err();
            assert_eq!(err.code(), 3618, "{index}: {probe}");
        }
    }
}

#[test]
fn spatial_regression_probe_validation_and_geographic_dimensions() {
    let dir = tempfile::tempdir().unwrap();
    let e = open_test_engine(dir.path());
    e.execute("CREATE TABLE g(id INT PRIMARY KEY,p POINT NOT NULL SRID 4326,SPATIAL INDEX sp(p))")
        .unwrap();
    e.execute("INSERT INTO g VALUES(1,ST_GeomFromText('POINT(0 0)',4326))")
        .unwrap();
    let line = "ST_GeomFromText('LINESTRING(0 0,2 2)',4326)";
    let mp = "ST_GeomFromText('MULTIPOINT(0 179,0 -179)',4326)";
    for hint in ["IGNORE INDEX(sp)", "FORCE INDEX(sp)"] {
        for args in ["p,{}", "{},p"] {
            for (v, code) in [
                ("E6100000010100000000000000000000000000000000005940", 3732),
                ("E6100000010100000000000000000069400000000000000000", 3731),
            ] {
                let probe = args.replace("{}", &format!("UNHEX('{v}')"));
                for pred in ["ST_Intersects", "MBRIntersects"] {
                    let err = e
                        .execute(&format!("SELECT id FROM g {hint} WHERE {pred}({probe})"))
                        .unwrap_err();
                    assert_eq!(err.code(), code);
                    assert_eq!(
                        err.sql_state(),
                        if code == 3732 { "22S03" } else { "22S02" }
                    );
                }
            }
        }
        for pred in [
            format!("ST_Overlaps(p,{line})"),
            format!("ST_Crosses({line},p)"),
            format!("ST_Intersects(p,{mp})"),
        ] {
            assert!(rows(&e, &format!("SELECT id FROM g {hint} WHERE {pred}")).is_empty());
        }
        for window in [
            mp,
            "ST_GeomFromText('GEOMETRYCOLLECTION(POINT(0 179),POINT(0 -179))',4326)",
        ] {
            assert_eq!(
                e.execute(&format!(
                    "SELECT id FROM g {hint} WHERE MBRIntersects(p,{window})"
                ))
                .unwrap_err()
                .code(),
                3618
            );
        }
    }
}

#[test]
fn spatial_regression_geometry_producers_round_trip() {
    let dir = tempfile::tempdir().unwrap();
    let e = open_test_engine(dir.path());
    for expr in ["LineString(Point(1,1))","Polygon(LineString(Point(1,1),Point(1,2),Point(2,2),Point(2,3)))","MultiLineString(ST_GeomFromText('LINESTRING EMPTY'))",
        "ST_GeomFromText(CONCAT(REPEAT('GEOMETRYCOLLECTION(',32),'MULTIPOINT(1 2)',REPEAT(')',32)))"] {
        assert_eq!(e.execute(&format!("SELECT HEX({expr})")).unwrap_err().code(),3037,"{expr}");
    }
    for shape in ["LINESTRING EMPTY", "POLYGON EMPTY"] {
        let g = format!("ST_Collect(DISTINCT ST_GeomFromText('{shape}'))");
        for roundtrip in [
            format!("ST_GeomFromText(ST_AsText({g}))"),
            format!("ST_GeomFromWKB(ST_AsWKB({g}))"),
        ] {
            assert_eq!(
                cell(
                    &e,
                    &format!("SELECT ST_AsText(ST_GeometryN({roundtrip},1))")
                ),
                shape
            );
        }
    }
}

#[test]
fn spatial_regression_mixed_dimension_overlay() {
    let dir = tempfile::tempdir().unwrap();
    let e = open_test_engine(dir.path());
    let gc = "ST_GeomFromText('GEOMETRYCOLLECTION(POINT(1 1),LINESTRING(2 2,3 3))')";
    for f in ["ST_Difference", "ST_SymDifference"] {
        assert_eq!(
            cell(
                &e,
                &format!(
                    "SELECT ST_Equals({f}({gc},POINT(1,1)),ST_GeomFromText('LINESTRING(2 2,3 3)'))"
                )
            ),
            "1"
        );
    }
    let b = "ST_GeomFromText('POLYGON((1 1,4 1,4 3,1 3,1 1))')";
    for (wkt, y) in [
        ("MULTILINESTRING((0 2,3 2),(4 1,5 0))", "1"),
        (
            "MULTIPOLYGON(((0 0,2 0,2 2,0 2,0 0)),((4 0,6 0,6 2,4 2,4 0)))",
            "1.5",
        ),
    ] {
        let a = format!("ST_GeomFromText('{wkt}')");
        for args in [format!("{a},{b}"), format!("{b},{a}")] {
            for p in [format!("4,{y}"), "1.5,2".to_string()] {
                assert_eq!(
                    cell(
                        &e,
                        &format!("SELECT ST_Intersects(ST_Intersection({args}),POINT({p}))")
                    ),
                    "1"
                );
            }
        }
    }
}

#[test]
fn spatial_regression_geojson_and_degenerate_interpolation() {
    let dir = tempfile::tempdir().unwrap();
    let e = open_test_engine(dir.path());
    for option in 2..=4 {
        for extra in ["null", "{}", "\"test\""] {
            let sql = format!(
                r#"SELECT ST_GeomFromGeoJSON('{{"type":"Point","coordinates":[1,2,3,{extra}]}}',{option})"#
            );
            assert_eq!(e.execute(&sql).unwrap_err().code(), 3071);
        }
        assert_eq!(
            cell(
                &e,
                &format!(
                    r#"SELECT ST_AsText(ST_GeomFromGeoJSON('{{"type":"Point","coordinates":[1,2,3]}}',{option}))"#
                )
            ),
            "POINT(2 1)"
        );
    }
    let line = "ST_GeomFromText('LINESTRING(1 1,1 1)')";
    for (f, n) in [
        ("ST_LineInterpolatePoint", "-1"),
        ("ST_LineInterpolatePoints", "-1"),
        ("ST_LineInterpolatePoints", "0"),
        ("ST_LineInterpolatePoints", "-0.0"),
        ("ST_LineInterpolatePoints", "1.01"),
        ("ST_PointAtDistance", "1"),
    ] {
        assert_eq!(
            e.execute(&format!("SELECT {f}({line},{n})"))
                .unwrap_err()
                .code(),
            1690
        );
    }
    for fraction in ["0.5", "1"] {
        assert_eq!(
            cell(
                &e,
                &format!("SELECT ST_AsText(ST_LineInterpolatePoints({line},{fraction}))")
            ),
            "MULTIPOINT(1 1)"
        );
    }
    assert_eq!(
        cell(
            &e,
            &format!("SELECT ST_AsText(ST_PointAtDistance({line},-0.0))")
        ),
        "POINT(1 1)"
    );
    assert_eq!(
        cell(
            &e,
            &format!("SELECT ST_AsText(ST_LineInterpolatePoint({line},0.5))")
        ),
        "POINT(1 1)"
    );
}

#[test]
fn spatial_regression_conjunct_costing_and_empty_probe() {
    let dir = tempfile::tempdir().unwrap();
    let e = open_test_engine(dir.path());
    e.execute("CREATE TABLE grid(id INT PRIMARY KEY,p POINT NOT NULL SRID 0,SPATIAL INDEX sp(p))")
        .unwrap();
    e.execute(
        "INSERT INTO grid SELECT n,POINT(MOD(n,64),FLOOR(n/64)) FROM generate_series(0,4095) s(n)",
    )
    .unwrap();
    e.execute("ANALYZE TABLE grid").unwrap();
    let broad = "MBRIntersects(p,ST_MakeEnvelope(POINT(-1,-1),POINT(64,64)))";
    let selective = "ST_Equals(p,POINT(7,0))";
    for predicate in [
        format!("{broad} AND {selective}"),
        format!("{selective} AND {broad}"),
    ] {
        let query = format!("SELECT id FROM grid WHERE {predicate}");
        let plan = cell(&e, &format!("EXPLAIN FORMAT=TREE {query}"));
        assert!(
            plan.contains("Spatial index scan") && plan.contains("window: (7.000000"),
            "{plan}"
        );
        assert_eq!(cell(&e, &query), "7");
    }
    assert_eq!(
        cell(
            &e,
            "SELECT COUNT(*) FROM grid FORCE INDEX(sp) WHERE ST_Equals(p,GeometryCollection())"
        ),
        "0"
    );
    e.execute("CREATE TABLE shapes(g GEOMETRY NOT NULL SRID 0, SPATIAL KEY sp(g))")
        .unwrap();
    e.execute("INSERT INTO shapes VALUES(GeometryCollection()),(ST_GeomFromText('LINESTRING EMPTY')),(POINT(0,0)),(ST_GeomFromText('LINESTRING(0 0,10 10)'))").unwrap();
    assert_eq!(
        cell(
            &e,
            "SELECT COUNT(*) FROM shapes FORCE INDEX(sp) WHERE ST_Equals(g,GeometryCollection())"
        ),
        "2"
    );
    assert_eq!(cell(&e,"SELECT COUNT(*) FROM shapes FORCE INDEX(sp) WHERE ST_Intersects(g,POINT(0,0)) AND ST_Intersects(g,POINT(10,10))"),"1");
}

#[test]
fn spatial_regression_collect_frames_distinct_and_binary() {
    let dir = tempfile::tempdir().unwrap();
    let e = open_test_engine(dir.path());
    e.execute("CREATE TABLE c(id INT PRIMARY KEY,g GEOMETRY)")
        .unwrap();
    e.execute("INSERT INTO c VALUES(1,NULL),(2,ST_GeomFromText('LINESTRING(0 0,1 1)')),(3,ST_GeomFromText('LINESTRING(1 1,0 0)')),(4,ST_GeomFromText('LINESTRING(0 1,1 0)'))").unwrap();
    assert_eq!(
        cell(&e, "SELECT ST_NumGeometries(ST_Collect(DISTINCT g)) FROM c"),
        "2"
    );
    assert_eq!(cell(&e,"SELECT ST_AsText(ST_Collect(UNHEX('000000000101000000000000000000F03F0000000000000040')))"),"MULTIPOINT(1 2)");
    assert_eq!(
        column_types(&e, "SELECT ST_Collect(g) OVER () FROM c"),
        vec![ColumnType::Geometry]
    );
    let result=rows(&e,"SELECT ST_NumGeometries(ST_Collect(g) OVER ()),ST_NumGeometries(ST_Collect(DISTINCT g) OVER (ORDER BY id ROWS BETWEEN 1 PRECEDING AND CURRENT ROW)) FROM c ORDER BY id");
    assert_eq!(
        result,
        vec![
            vec![Value::Int(3), Value::Null],
            vec![Value::Int(3), Value::Int(1)],
            vec![Value::Int(3), Value::Int(1)],
            vec![Value::Int(3), Value::Int(2)]
        ]
    );
    e.execute("INSERT INTO c VALUES(5,ST_GeomFromText('POINT(1 2)',4326))")
        .unwrap();
    for sql in [
        "SELECT ST_Collect(g) FROM c",
        "SELECT ST_Collect(g) OVER() FROM c",
    ] {
        assert_eq!(e.execute(sql).unwrap_err().code(), 3033);
    }
}

#[test]
fn spatial_regression_measurement_and_option_diagnostics() {
    let dir = tempfile::tempdir().unwrap();
    let e = open_test_engine(dir.path());
    for (expr, code, state) in [
        ("ST_Area(POINT(0,0))", 3516, "22S01"),
        ("ST_Area(GeometryCollection())", 3516, "22S01"),
        (
            "ST_Distance_Sphere(POINT(-180,0),POINT(0,0))",
            3616,
            "22S02",
        ),
        ("ST_Distance_Sphere(POINT(1,91),POINT(0,0))", 3617, "22S03"),
        ("ST_LongFromGeoHash('')", 1411, "HY000"),
        ("ST_AsText(POINT(0,0),'wrong=arg')", 3558, "22023"),
        ("ST_AsWKT(POINT(0,0),'axis-order=xx')", 3559, "22023"),
        ("ST_AsBinary(POINT(0,0),'a')", 3560, "22023"),
        (
            "ST_AsWKB(POINT(0,0),'axis-order=srid-defined,axis-order=lat-long')",
            3564,
            "22023",
        ),
    ] {
        let error = e.execute(&format!("SELECT {expr}")).unwrap_err();
        assert_eq!(error.code(), code, "{expr}: {error}");
        assert_eq!(error.sql_state(), state);
    }
    assert_eq!(
        rows(
            &e,
            "SELECT ST_Area(NULL),ST_Length(GeometryCollection(LineString(Point(0,0),Point(1,1))))"
        ),
        vec![vec![Value::Null, Value::Null]]
    );
    assert_eq!(cell(&e,"SELECT ST_SRID(ST_MakeEnvelope(ST_GeomFromText('POINT(0 0)',3857),ST_GeomFromText('POINT(1 2)',3857)))"),"0");
    assert_eq!(
        cell(
            &e,
            "SELECT ST_AsText(ST_GeomFromText('POINT(1 2)',4326),'AXIS-ORDER = long-lat')"
        ),
        "POINT(2 1)"
    );
}

#[test]
fn spatial_regression_empty_tables_and_typed_empty_multipolygon() {
    let dir = tempfile::tempdir().unwrap();
    let e = open_test_engine(dir.path());
    e.execute(
        "CREATE TABLE diag(id INT PRIMARY KEY,p POINT NOT NULL SRID 4326, SPATIAL KEY sp(p))",
    )
    .unwrap();
    for hint in ["FORCE INDEX(sp)", "IGNORE INDEX(sp)"] {
        for value in [
            "POINT(1,2)",
            "UNHEX('E6100000010100000000000000000000000000000000005940')",
        ] {
            assert!(rows(
                &e,
                &format!("SELECT id FROM diag {hint} WHERE MBRIntersects(p,{value})")
            )
            .is_empty());
        }
    }
    e.execute("INSERT INTO diag VALUES (1,ST_GeomFromText('POINT(30 30)',4326))")
        .unwrap();
    for hint in ["FORCE INDEX(sp)", "IGNORE INDEX(sp)"] {
        assert!(rows(
            &e,
            &format!("SELECT id FROM diag {hint} WHERE id=5 AND MBRIntersects(p,POINT(1,2))")
        )
        .is_empty());
    }
    for g in [
        "MultiPolygon(ST_GeomFromText('POLYGON EMPTY'))",
        "ST_GeomFromText('MULTIPOLYGON(())')",
    ] {
        assert_eq!(
            cell(
                &e,
                &format!("SELECT ST_AsText(ST_GeomFromText(ST_AsText({g})))")
            ),
            "MULTIPOLYGON(EMPTY)"
        );
    }
}

#[test]
fn spatial_regression_skew_and_partition_projection() {
    let dir = tempfile::tempdir().unwrap();
    let e = open_test_engine(dir.path());
    e.execute("CREATE TABLE skew(id INT PRIMARY KEY,g POINT NOT NULL SRID 0)")
        .unwrap();
    e.execute("INSERT INTO skew SELECT n,IF(MOD(n,4)=0,POINT(MOD(n,100),MOD(n*23,101)),POINT(50,50)) FROM generate_series(0,4095) s(n)").unwrap();
    e.execute("CREATE SPATIAL INDEX sg ON skew(g)").unwrap();
    e.execute("ANALYZE TABLE skew").unwrap();
    for (y, expected, spatial) in [(50, 3072, false), (51, 0, true)] {
        let sql = format!("SELECT id FROM skew WHERE MBRIntersects(g,POINT(50,{y}))");
        let plan = cell(&e, &format!("EXPLAIN FORMAT=TREE {sql}"));
        assert_eq!(plan.contains("Spatial index scan"), spatial, "{plan}");
        assert_eq!(rows(&e, &sql).len(), expected);
    }
    e.execute("CREATE TABLE features(id INT PRIMARY KEY,unused TEXT, p POINT NOT NULL SRID 0, tag INT,SPATIAL INDEX sg(p)) PARTITION BY RANGE(id) (PARTITION a VALUES LESS THAN(5), PARTITION b VALUES LESS THAN MAXVALUE)").unwrap();
    e.execute("INSERT INTO features VALUES (1,REPEAT('a',10000),POINT(1,2),5),(9,REPEAT('b',10000),POINT(1,2),7),(10,NULL,POINT(1,3),8)").unwrap();
    let query =
        "SELECT tag,id FROM features FORCE INDEX(sg) WHERE ST_Equals(p,POINT(1,2)) ORDER BY id";
    assert_eq!(
        rows(&e, query),
        vec![
            vec![Value::Int(5), Value::Int(1)],
            vec![Value::Int(7), Value::Int(9)]
        ]
    );
}

#[test]
fn spatial_regression_frechet_preserves_endpoints_and_axis_symmetry() {
    let dir = tempfile::tempdir().unwrap();
    let e = open_test_engine(dir.path());
    for (left, right, expected) in [
        ("0 0,1 0,2 0", "0 0,2 0", "1"),
        ("0 0,3 4", "3 4,0 0", "5"),
        ("0 0,1 1,1 1,2 0", "0 0,1 1,2 0", "0"),
        ("0 0,1 0,2 0", "0 0,1 3,2 0", "3"),
    ] {
        for (a, b) in [(left, right), (right, left)] {
            let sql = format!("SELECT ST_FrechetDistance(ST_GeomFromText('LINESTRING({a})'),ST_GeomFromText('LINESTRING({b})'))");
            assert_eq!(cell(&e, &sql), expected, "{sql}");
        }
    }
}

#[test]
fn spatial_join_probes_both_sides_and_rechecks_each_outer_geometry() {
    let dir = tempfile::tempdir().unwrap();
    let e = open_test_engine(dir.path());
    e.execute("CREATE TABLE places(id INT PRIMARY KEY,p POINT NOT NULL SRID 0,SPATIAL KEY sp(p))")
        .unwrap();
    e.execute("INSERT INTO places SELECT n,POINT(MOD(n,64),FLOOR(n/64)) FROM generate_series(0,4095) s(n)").unwrap();
    e.execute("ANALYZE TABLE places").unwrap();
    e.execute("CREATE TABLE areas(k INT PRIMARY KEY,g GEOMETRY)")
        .unwrap();
    e.execute("INSERT INTO areas VALUES (1,ST_GeomFromText('POLYGON((0 0,4 0,0 4,0 0))')),(2,POINT(2,2)),(3,NULL),(4,POINT(-1,-1)),(5,POINT(2,2))").unwrap();
    e.execute("ANALYZE TABLE areas").unwrap();
    for (from, predicate, expected) in [
        ("places a JOIN areas b", "ST_Intersects(a.p,b.g)", "17"),
        ("areas b JOIN places a", "ST_Contains(b.g,a.p)", "5"),
        ("areas b JOIN places a", "MBRIntersects(b.g,a.p)", "27"),
        (
            "places a JOIN areas b",
            "ST_Within(a.p,b.g) AND a.id+b.k>100",
            "3",
        ),
        ("areas b LEFT JOIN places a", "ST_Intersects(b.g,a.p)", "19"),
        (
            "places a RIGHT JOIN areas b",
            "ST_Intersects(a.p,b.g)",
            "19",
        ),
    ] {
        let sql = format!("SELECT COUNT(*) FROM {from} ON {predicate}");
        let plan = cell(&e, &format!("EXPLAIN FORMAT=TREE {sql}"));
        assert!(
            plan.contains("Spatial index scan") && plan.contains("outer column"),
            "{plan}"
        );
        assert_eq!(cell(&e, &sql), expected, "{sql}");
        let reference = sql.replace("places a", "places a IGNORE INDEX(sp)");
        assert!(
            !cell(&e, &format!("EXPLAIN FORMAT=TREE {reference}")).contains("Spatial index scan")
        );
        assert_eq!(cell(&e, &reference), expected, "{reference}");
    }
    let sql = "SELECT a.id,z.k FROM places a JOIN (SELECT 8 k,POINT(1,0) g UNION ALL SELECT 9,POINT(3,1)) z ON ST_Intersects(a.p,z.g) ORDER BY z.k DESC";
    assert!(cell(&e, &format!("EXPLAIN FORMAT=TREE {sql}")).contains("outer column"));
    assert_eq!(
        rows(&e, sql),
        vec![
            vec![Value::Int(67), Value::Int(9)],
            vec![Value::Int(1), Value::Int(8)]
        ]
    );
}

#[test]
fn spatial_join_empty_null_srid_and_outer_residual() {
    use crate::engine::executor::vec::config::{with_vec_mode, VecMode};
    let dir = tempfile::tempdir().unwrap();
    let e = open_test_engine(dir.path());
    e.execute(
        "CREATE TABLE sj_inner(id INT PRIMARY KEY, g GEOMETRY NOT NULL SRID 0, SPATIAL KEY sg(g))",
    )
    .unwrap();
    e.execute("CREATE TABLE sj_outer(k INT PRIMARY KEY, h GEOMETRY)")
        .unwrap();
    e.execute("INSERT INTO sj_outer VALUES(1,ST_GeomFromText('POINT(1 1)',4326))")
        .unwrap();
    let sql = "SELECT COUNT(*) FROM sj_outer o JOIN sj_inner i ON ST_Intersects(o.h,i.g)";
    // A bad window cannot raise an error until there is an actual pair.
    assert_eq!(cell(&e, sql), "0");
    e.execute("INSERT INTO sj_inner VALUES(1,POINT(0,0)),(2,GeometryCollection()),(3,POINT(3,3))")
        .unwrap();
    let reference = sql.replace("sj_inner i", "sj_inner i IGNORE INDEX(sg)");
    let a = e.execute(sql).unwrap_err();
    let b = e.execute(&reference).unwrap_err();
    assert_eq!((a.code(), a.message()), (b.code(), b.message()));
    e.execute("DELETE FROM sj_outer").unwrap();
    e.execute("INSERT INTO sj_outer VALUES (1,GeometryCollection()),(2,NULL),(3,ST_GeomFromText('POLYGON((2 2,3 2,3 3,2 3,2 2))'))").unwrap();
    for mode in [VecMode::Auto, VecMode::On, VecMode::Off] {
        with_vec_mode(mode, || {
            assert_eq!(
                cell(
                    &e,
                    "SELECT i.id FROM sj_outer o JOIN sj_inner i ON ST_Equals(i.g,o.h) LIMIT 1"
                ),
                "2"
            );
            let sql = "SELECT o.k,i.id FROM sj_outer o LEFT JOIN sj_inner i ON ST_Contains(o.h,i.g) ORDER BY o.k";
            // The last MBR hits a boundary point, which fails exact containment.
            assert_eq!(
                rows(&e, sql),
                (1..=3)
                    .map(|k| vec![Value::Int(k), Value::Null])
                    .collect::<Vec<_>>()
            );
            let disjoint =
                "SELECT COUNT(*) FROM sj_outer o JOIN sj_inner i ON ST_Disjoint(i.g,o.h)";
            assert!(!cell(&e, &format!("EXPLAIN FORMAT=TREE {disjoint}")).contains("outer column"));
            assert_eq!(cell(&e, disjoint), "1");
        });
    }
}

#[test]
fn spatial_join_partition_snapshot_and_rollback() {
    let dir = tempfile::tempdir().unwrap();
    let e = open_test_engine(dir.path());
    e.execute("CREATE TABLE sj_parts(id INT PRIMARY KEY,g POINT NOT NULL SRID 0,SPATIAL KEY sp(g)) PARTITION BY RANGE(id) (PARTITION p0 VALUES LESS THAN(10),PARTITION p1 VALUES LESS THAN MAXVALUE)").unwrap();
    e.execute("INSERT INTO sj_parts VALUES (1,POINT(1,1)),(11,POINT(1,1))")
        .unwrap();
    e.execute("CREATE TABLE sj_queries(h POINT)").unwrap();
    e.execute("INSERT INTO sj_queries VALUES (POINT(1,1)),(POINT(1,1))")
        .unwrap();
    let sql = "SELECT COUNT(*) FROM sj_parts p JOIN sj_queries q ON MBRIntersects(p.g,q.h)";
    assert!(cell(&e, &format!("EXPLAIN FORMAT=TREE {sql}")).contains("outer column"));
    let mut reader = SessionContext::system_default();
    reader.connection_id = 99103;
    let count = |reader: &mut SessionContext| {
        let QueryResponse::ResultSet(rs) = e
            .execute_with_session(reader, sql)
            .unwrap()
            .materialize()
            .unwrap()
        else {
            panic!("rows")
        };
        rs.rows[0][0].to_display_string()
    };
    e.execute_with_session(&mut reader, "BEGIN").unwrap();
    e.execute_with_session(&mut reader, "UPDATE sj_parts SET g=POINT(4,4) WHERE id=1")
        .unwrap();
    assert_eq!(count(&mut reader), "2");
    e.execute_with_session(&mut reader, "ROLLBACK").unwrap();
    assert_eq!(count(&mut reader), "4");
    e.execute_with_session(
        &mut reader,
        "SET SESSION TRANSACTION ISOLATION LEVEL REPEATABLE READ",
    )
    .unwrap();
    e.execute_with_session(&mut reader, "START TRANSACTION WITH CONSISTENT SNAPSHOT")
        .unwrap();
    e.execute("UPDATE sj_parts SET g=POINT(4,4) WHERE id=1")
        .unwrap();
    e.execute("DELETE FROM sj_parts WHERE id=11").unwrap();
    assert_eq!(count(&mut reader), "4");
    e.execute_with_session(&mut reader, "COMMIT").unwrap();
    assert_eq!(count(&mut reader), "0");
}

#[test]
fn spatial_join_batches_preserve_duplicate_windows_projection_and_boundary() {
    use crate::engine::executor::vec::config::{with_vec_mode, VecMode};
    let dir = tempfile::tempdir().unwrap();
    let e = open_test_engine(dir.path());
    e.execute("CREATE TABLE pts(id INT PRIMARY KEY, label VARCHAR(30), g POINT NOT NULL SRID 0, SPATIAL KEY sp(g))").unwrap();
    e.execute("INSERT INTO pts SELECT n,IF(MOD(n,7)=0,NULL,CONCAT('pt',n)),POINT(MOD(n,96),FLOOR(n/96)) FROM generate_series(0,9215) s(n)").unwrap();
    e.execute("ANALYZE TABLE pts").unwrap();
    e.execute("CREATE TABLE zones(k INT PRIMARY KEY,b GEOMETRY,tag VARCHAR(30))")
        .unwrap();
    // Deliberately repeat the same window and cover more than one heap batch.
    e.execute("INSERT INTO zones VALUES (1,ST_GeomFromText('POLYGON((0 0,95 0,0 95,0 0))'),'a'),(2,NULL,'b'),(3,ST_GeomFromText('POLYGON((0 0,95 0,0 95,0 0))'),NULL)").unwrap();
    e.execute("ANALYZE TABLE zones").unwrap();
    let sql = "SELECT p.id,z.k,p.label,z.tag,ST_X(p.g),ST_Y(p.g) FROM pts p JOIN zones z ON ST_Intersects(p.g,z.b) ORDER BY z.k,p.id";
    let reference = sql.replace("pts p", "pts p IGNORE INDEX(sp)");
    let expected = rows(&e, &reference);
    assert_eq!(expected.len(), 96 * 97);
    let reverse = sql
        .replace("pts p JOIN zones z", "zones z JOIN pts p")
        .replace("p.g,z.b", "z.b,p.g");
    with_vec_mode(VecMode::On, || {
        for query in [sql, &reverse] {
            let tree = cell(&e, &format!("EXPLAIN FORMAT=TREE {query}"));
            assert!(tree.contains("outer column"), "{tree}");
            assert_eq!(rows(&e, query), expected);
        }
        assert_eq!(
            cell(
                &e,
                "SELECT COUNT(*) FROM pts p JOIN zones z ON ST_Within(p.g,z.b)"
            ),
            (93 * 94).to_string()
        );
        assert_eq!(
            cell(
                &e,
                "SELECT COUNT(*) FROM pts p JOIN zones z ON MBRIntersects(p.g,z.b)"
            ),
            (2 * 9216).to_string()
        );
    });
}

#[test]
fn spatial_batch_scan_matches_full_scan_for_all_geometry_families() {
    use crate::engine::executor::vec::config::{with_vec_mode, VecMode};
    let dir = tempfile::tempdir().unwrap();
    let e = open_test_engine(dir.path());
    let shapes = [
        "POINT(1 1)",
        "LINESTRING(1 1,7 7)",
        "POLYGON((0 0,6 0,6 6,0 6,0 0),(1 1,1 3,3 3,3 1,1 1))",
        "MULTIPOINT((1 1),(7 7))",
        "MULTILINESTRING((0 1,1 0),(6 7,7 6))",
        "MULTIPOLYGON(((0 0,1 0,0 1,0 0)),((6 6,7 6,6 7,6 6)))",
        "GEOMETRYCOLLECTION(POINT(1 1),LINESTRING(6 6,7 7))",
        "GEOMETRYCOLLECTION EMPTY",
    ];
    e.execute("CREATE TABLE mixed(id INT PRIMARY KEY, tag VARCHAR(16), g GEOMETRY NOT NULL SRID 0, SPATIAL KEY sp(g))").unwrap();
    for (id, wkt) in shapes.iter().enumerate() {
        e.execute(&format!("INSERT INTO mixed VALUES ({id},NULL,ST_GeomFromText('{wkt}')),({},'repeat',ST_GeomFromText('{wkt}'))",id+10)).unwrap();
    }
    let square = "ST_GeomFromText('POLYGON((0 0,4 0,4 4,0 4,0 0))')";
    for predicate in [
        format!("ST_Intersects(g,{square})"),
        format!("ST_Contains({square},g)"),
        format!("ST_Within(g,{square})"),
        format!("MBRIntersects({square},g)"),
        format!("ST_Intersects(g,{square}) AND tag IS NULL"),
        "ST_Intersects(g,POINT(2,2))".into(),
        "ST_Equals(g,ST_GeomFromText('GEOMETRYCOLLECTION EMPTY'))".into(),
    ] {
        let sql = format!(
            "SELECT id,ST_AsBinary(g),tag FROM mixed FORCE INDEX(sp) WHERE {predicate} ORDER BY id"
        );
        let expected = with_vec_mode(VecMode::Off, || {
            rows(&e, &sql.replace("FORCE INDEX", "IGNORE INDEX"))
        });
        with_vec_mode(VecMode::On, || {
            assert_eq!(rows(&e, &sql), expected, "{predicate}");
            assert_eq!(
                cell(
                    &e,
                    &format!("SELECT COUNT(*) FROM mixed FORCE INDEX(sp) WHERE {predicate}")
                ),
                expected.len().to_string(),
                "{predicate}"
            );
        });
    }
}

#[test]
fn spatial_distance_range_and_topk_keep_exact_results_and_ties() {
    use crate::engine::executor::vec::config::{with_vec_mode, VecMode};
    let dir = tempfile::tempdir().unwrap();
    let e = open_test_engine(dir.path());
    e.execute("CREATE TABLE distance_test(id INT PRIMARY KEY, g GEOMETRY NOT NULL SRID 0,SPATIAL KEY sp(g))").unwrap();
    e.execute("INSERT INTO distance_test SELECT n,POINT(100+MOD(n,32),100+FLOOR(n/32)) FROM generate_series(1,1024) s(n)").unwrap();
    // A false positive in the square, ties on the circle, a hole, and
    // disconnected components whose envelope contains the probe.
    e.execute("INSERT INTO distance_test VALUES (2001,POINT(3,4)),(2002,POINT(4,3)),(2003,POINT(5,5)),(2004,ST_GeomFromText('MULTIPOINT((-9 -9),(9 9))')),(2005,ST_GeomFromText('POLYGON((-8 -8,8 -8,8 8,-8 8,-8 -8),(-2 -2,-2 2,2 2,2 -2,-2 -2))')),(2006,ST_GeomFromText('LINESTRING(-7 0,7 0)'))").unwrap();
    e.execute("ANALYZE TABLE distance_test").unwrap();
    let dist = "ST_Distance(g,POINT(0,0))";
    let range =
        format!("SELECT id FROM distance_test FORCE INDEX(sp) WHERE {dist} <= 5 ORDER BY id");
    let top = format!(
        "SELECT id FROM distance_test FORCE INDEX(sp) ORDER BY {dist},id DESC LIMIT 2 OFFSET 1"
    );
    for (sql, expected) in [(&range, "distance radius"), (&top, "R-tree KNN")] {
        let plan = cell(&e, &format!("EXPLAIN FORMAT=TREE {sql}"));
        assert!(plan.contains(expected), "{plan}");
    }
    assert_eq!(rows(&e, &range).len(), 4);
    let check = |sql: &str| {
        let reference = with_vec_mode(VecMode::Off, || {
            rows(&e, &sql.replace("FORCE INDEX", "IGNORE INDEX"))
        });
        for mode in [VecMode::On, VecMode::Off] {
            with_vec_mode(mode, || assert_eq!(rows(&e, sql), reference, "{sql}"));
        }
    };
    check(&top);
    check(&range);
    for condition in [
        "ST_Distance(g,POINT(0,0)) < 5",
        "5 >= ST_Distance(POINT(0,0),g)",
        "5.0 > ST_Distance(g,POINT(0,0))",
        "ST_Distance(g,POINT(0,0)) <= 0",
        "ST_Distance(g,POINT(0,0)) <= NULL",
        "ST_Distance(g,POINT(0,0)) <= 5 AND id<>2002",
        "MBRIntersects(g,POINT(7,0)) AND ST_Distance(g,POINT(-7,0)) <= 0",
        "5 >= ST_Distance(POINT(0,0),g) AND MBRIntersects(POINT(4,3),g)",
        "MBRIntersects(g,POINT(0,0)) AND ST_Distance(g,POINT(0,0)) < 2",
    ] {
        check(&format!(
            "SELECT id FROM distance_test FORCE INDEX(sp) WHERE {condition} ORDER BY id"
        ));
    }
    check("SELECT id,ST_Distance(g,POINT(116,116)) AS d FROM distance_test FORCE INDEX(sp) ORDER BY d,id LIMIT 12");
    check("SELECT id FROM distance_test FORCE INDEX(sp) ORDER BY ST_Distance(g,POINT(1e6,1e6)),id LIMIT 5");
    e.execute(
        "INSERT INTO distance_test VALUES (2007,ST_GeomFromText('GEOMETRYCOLLECTION EMPTY'))",
    )
    .unwrap();
    check("SELECT id FROM distance_test FORCE INDEX(sp) ORDER BY ST_Distance(g,POINT(116,116)),id LIMIT 3");
    check("SELECT id FROM distance_test FORCE INDEX(sp) WHERE ST_Distance(g,POINT(116,116))<=3 ORDER BY id");
    for suffix in [
        "ORDER BY ST_Distance(g,POINT(0,0)) DESC LIMIT 1",
        "WHERE id>100 ORDER BY ST_Distance(g,POINT(0,0)) LIMIT 1",
        "ORDER BY ST_Distance(g,POINT(0,0))",
    ] {
        let plan = cell(
            &e,
            &format!("EXPLAIN FORMAT=TREE SELECT id FROM distance_test {suffix}"),
        );
        assert!(!plan.contains("R-tree KNN"), "{plan}");
    }
}

#[test]
fn spatial_distance_prefix_observes_snapshot_and_rollback() {
    let dir = tempfile::tempdir().unwrap();
    let e = open_test_engine(dir.path());
    e.execute("CREATE TABLE distance_mvcc(id INT PRIMARY KEY, g POINT NOT NULL SRID 0, SPATIAL KEY sp(g))").unwrap();
    e.execute("INSERT INTO distance_mvcc SELECT n,POINT(n,0) FROM generate_series(1,512) s(n)")
        .unwrap();
    e.execute("ANALYZE TABLE distance_mvcc").unwrap();
    let mut reader = SessionContext::system_default();
    reader.connection_id = 99713;
    let nearest = "SELECT id FROM distance_mvcc ORDER BY ST_Distance(g,POINT(40,0)),id LIMIT 1";
    let within =
        "SELECT id FROM distance_mvcc FORCE INDEX(sp) WHERE ST_Distance(g,POINT(40,0)) <= 0";
    let corridor = "SELECT id FROM distance_mvcc FORCE INDEX(sp) WHERE ST_DWithin(g,ST_GeomFromText('LINESTRING(40 1,40 2)'),1)";
    let ids = |reader: &mut SessionContext, sql: &str| {
        let QueryResponse::ResultSet(rs) = e
            .execute_with_session(reader, sql)
            .unwrap()
            .materialize()
            .unwrap()
        else {
            panic!("rows")
        };
        rs.rows
            .into_iter()
            .map(|r| r[0].to_display_string())
            .collect::<Vec<_>>()
    };
    e.execute_with_session(&mut reader, "BEGIN").unwrap();
    e.execute_with_session(
        &mut reader,
        "UPDATE distance_mvcc SET g=POINT(999,999) WHERE id=40",
    )
    .unwrap();
    assert_eq!(ids(&mut reader, nearest), ["39"]);
    assert!(ids(&mut reader, within).is_empty());
    assert!(ids(&mut reader, corridor).is_empty());
    e.execute_with_session(&mut reader, "ROLLBACK").unwrap();
    e.execute_with_session(
        &mut reader,
        "SET SESSION TRANSACTION ISOLATION LEVEL REPEATABLE READ",
    )
    .unwrap();
    e.execute_with_session(&mut reader, "START TRANSACTION WITH CONSISTENT SNAPSHOT")
        .unwrap();
    e.execute("UPDATE distance_mvcc SET g=POINT(999,999) WHERE id=40")
        .unwrap();
    e.execute("DELETE FROM distance_mvcc WHERE id=39").unwrap();
    assert_eq!(ids(&mut reader, nearest), ["40"]);
    assert_eq!(ids(&mut reader, within), ["40"]);
    assert_eq!(ids(&mut reader, corridor), ["40"]);
    e.execute_with_session(&mut reader, "COMMIT").unwrap();
    assert_eq!(ids(&mut reader, nearest), ["41"]);
    assert!(ids(&mut reader, within).is_empty());
    assert!(ids(&mut reader, corridor).is_empty());
}

#[test]
fn spatial_knn_frontier_orders_across_pages_and_keeps_cutoff_ties() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    engine
        .execute("CREATE TABLE frontier(id INT PRIMARY KEY,g POINT NOT NULL SRID 0)")
        .unwrap();
    engine
        .execute("INSERT INTO frontier SELECT n,POINT(4096-n,0) FROM generate_series(1,4096) s(n)")
        .unwrap();
    engine
        .execute("CREATE SPATIAL INDEX sp ON frontier(g)")
        .unwrap();
    let db = engine.db_for_tests();
    let table = db.table("test.frontier").unwrap();
    let index = table.indexes.iter().find(|i| i.name == "sp").unwrap();
    let txn = db.begin_txn().unwrap();
    let mut walk = db
        .spatial_knn_cursor(
            &table,
            index,
            wodenbase_geo::Mbr::new(2048., 0., 2048., 0.),
            false,
            txn,
        )
        .unwrap();
    let mut distances = Vec::new();
    let mut cutoff = f64::INFINITY;
    while let Some(id) = walk.next(cutoff).unwrap() {
        let row = db.read_row(&table, id, txn).unwrap().unwrap();
        let value = row.values[0].to_display_string().parse::<i32>().unwrap();
        distances.push((value - 2048).abs());
        if distances.len() == 2 {
            cutoff = 3.;
        }
    }
    assert_eq!(distances, [0, 1, 1, 2, 2, 3, 3]);
    drop(walk);
    db.rollback_txn(txn.txn_id).unwrap();
}

#[test]
fn spatial_knn_exact_rerank_handles_deceptive_bounds_empty_and_late_ties() {
    use crate::engine::executor::vec::config::{with_vec_mode, VecMode};
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    engine
        .execute("CREATE TABLE ranked(id INT PRIMARY KEY, g GEOMETRY NOT NULL SRID 0)")
        .unwrap();
    // The first batch has a zero lower bound but a large exact distance.
    engine.execute("INSERT INTO ranked SELECT n,ST_GeomFromText('MULTIPOINT((1 1),(1999 1999))') FROM generate_series(1,600) s(n)").unwrap();
    engine
        .execute("INSERT INTO ranked SELECT n,POINT(1003,1004) FROM generate_series(601,1200) s(n)")
        .unwrap();
    engine
        .execute("INSERT INTO ranked SELECT n,POINT(n,2000) FROM generate_series(1201,4000) s(n)")
        .unwrap();
    engine.execute("INSERT INTO ranked VALUES(4001,POINT(1000,1000)),(4002,ST_GeomFromText('GEOMETRYCOLLECTION EMPTY')),(4003,POINT(1000,1005))").unwrap();
    engine
        .execute("CREATE SPATIAL INDEX sp ON ranked(g)")
        .unwrap();
    engine.execute("ANALYZE TABLE ranked").unwrap();
    for suffix in [
        "LIMIT 1",
        "LIMIT 5",
        "LIMIT 3 OFFSET 4",
        "LIMIT 20 OFFSET 130",
    ] {
        let q = format!("SELECT id,ST_Distance(g,POINT(1000,1000)) AS d FROM ranked FORCE INDEX(sp) ORDER BY d,id DESC {suffix}");
        let plan = cell(&engine, &format!("EXPLAIN FORMAT=TREE {q}"));
        assert!(plan.contains("R-tree KNN"), "{plan}");
        let reference = rows(&engine, &q.replace("FORCE INDEX", "IGNORE INDEX"));
        for mode in [VecMode::Off, VecMode::On] {
            with_vec_mode(mode, || assert_eq!(rows(&engine, &q), reference, "{q}"));
        }
    }
}

#[test]
fn spatial_knn_tie_prefix_preserves_remaining_keys_and_signed_extremes() {
    let dir = tempfile::tempdir().unwrap();
    let e = open_test_engine(dir.path());
    e.execute("CREATE TABLE tie_prefix(id INT PRIMARY KEY, a BIGINT NOT NULL, b INT, g POINT NOT NULL SRID 0, SPATIAL KEY sp(g))").unwrap();
    e.execute("INSERT INTO tie_prefix SELECT n,MOD(n,3)-1,NULL,POINT(10,10) FROM generate_series(1,800) s(n)").unwrap();
    e.execute("INSERT INTO tie_prefix VALUES (801,-9223372036854775808,3,POINT(10,10)),(802,9223372036854775807,1,POINT(10,10))").unwrap();
    e.execute("ANALYZE TABLE tie_prefix").unwrap();
    for order in ["a,id DESC", "a DESC,id", "b,id DESC", "a DESC,b,id DESC"] {
        let q = format!("SELECT id FROM tie_prefix FORCE INDEX(sp) ORDER BY ST_Distance(g,POINT(10,10)),{order} LIMIT 12");
        assert!(cell(&e, &format!("EXPLAIN FORMAT=TREE {q}")).contains("R-tree KNN"));
        assert_eq!(
            rows(&e, &q),
            rows(&e, &q.replace("FORCE INDEX", "IGNORE INDEX")),
            "{q}"
        );
    }
}

#[test]
fn spatial_knn_reuses_ranked_rows_for_both_topk_executors() {
    use crate::engine::executor::vec::config::{with_vec_mode, VecMode};
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    engine.execute("CREATE TABLE winners(id BIGINT PRIMARY KEY, note VARCHAR(64), g POINT NOT NULL SRID 0)").unwrap();
    // Unique distances make the work count independent of tie order. The
    // physical order differs from distance order and spans many heap pages.
    engine.execute("INSERT INTO winners SELECT n,IF(MOD(n,7)=0,NULL,CONCAT('row-',n)),POINT(MOD(n*37,10007),1) FROM generate_series(1,10000) s(n)").unwrap();
    engine
        .execute("CREATE SPATIAL INDEX sp ON winners(g)")
        .unwrap();
    engine.execute("ANALYZE TABLE winners").unwrap();
    for (projection, order, window, k) in [
        ("id", "ST_Distance(g,POINT(0,1)),id", "100", 100),
        (
            "note,id,g",
            "ST_Distance(POINT(0,1),g),id DESC",
            "1000",
            1000,
        ),
        ("id,note", "ST_Distance(g,POINT(0,1))", "83 OFFSET 17", 100),
    ] {
        let sql = format!(
            "SELECT {projection} FROM winners FORCE INDEX(sp) ORDER BY {order} LIMIT {window}"
        );
        let reference = rows(&engine, &sql.replace("FORCE INDEX", "IGNORE INDEX"));
        for mode in [VecMode::Off, VecMode::On] {
            with_vec_mode(mode, || {
                assert_eq!(rows(&engine, &sql), reference, "{sql}");
                let plan = cell(&engine, &format!("EXPLAIN ANALYZE FORMAT=JSON {sql}"));
                assert!(
                    plan.contains(&format!(r#""heap_rows_fetched": {k},"#)),
                    "{plan}"
                );
            });
        }
    }
}

#[test]
fn spatial_dwithin_validates_inputs_and_preserves_empty_vs_null() {
    let dir = tempfile::tempdir().unwrap();
    let e = open_test_engine(dir.path());
    let query = "SELECT ST_DWithin(POINT(3,4),POINT(0,0),5)";
    assert_eq!(column_types(&e, query), [ColumnType::LongLong]);
    assert_eq!(cell(&e, query), "1");
    for (args, expected) in [
        ("POINT(3,4),POINT(0,0),4.999", "0"),
        (
            "ST_GeomFromText('GEOMETRYCOLLECTION EMPTY'),POINT(0,0),9",
            "0",
        ),
        ("POINT(0,0),ST_GeomFromText('LINESTRING EMPTY'),0", "0"),
        (
            "ST_GeomFromText('POINT(0 0)',3857),ST_GeomFromText('POINT(0 1)',3857),1",
            "1",
        ),
    ] {
        assert_eq!(cell(&e, &format!("SELECT ST_DWithin({args})")), expected);
    }
    for args in [
        "NULL,POINT(0,0),-1",
        "POINT(0,0),NULL,0",
        "POINT(0,0),POINT(0,0),NULL",
    ] {
        assert_eq!(cell(&e, &format!("SELECT ST_DWithin({args}) IS NULL")), "1");
    }
    for (args, code) in [
        ("POINT(0,0),POINT(1,1),-0.1", 1690),
        ("POINT(0,0),ST_GeomFromText('POINT(1 1)',3857),1", 3033),
        (
            "ST_GeomFromText('POINT(0 0)',4326),ST_GeomFromText('POINT(1 1)',4326),1",
            3618,
        ),
        ("POINT(0,0),POINT(1,1)", 1582),
        ("POINT(0,0),POINT(1,1),2,1", 1582),
    ] {
        let err = e
            .execute(&format!("SELECT ST_DWithin({args})"))
            .unwrap_err();
        assert_eq!(err.code(), code, "{args}: {err:?}");
    }
}

#[test]
fn spatial_dwithin_nonpoint_windows_and_joins_match_scan() {
    use crate::engine::executor::vec::config::{with_vec_mode, VecMode};
    let dir = tempfile::tempdir().unwrap();
    let e = open_test_engine(dir.path());
    e.execute(
        "CREATE TABLE features(id INT PRIMARY KEY,g GEOMETRY NOT NULL SRID 0,SPATIAL KEY sp(g))",
    )
    .unwrap();
    e.execute("INSERT INTO features SELECT n,POINT(1000+n,80) FROM generate_series(1,1024) s(n)")
        .unwrap();
    e.execute(
        "INSERT INTO features VALUES
        (2001,POINT(3,4)),(2002,POINT(14,4)),(2003,POINT(15,5)),
        (2004,ST_GeomFromText('GEOMETRYCOLLECTION EMPTY')),
        (2005,ST_GeomFromText('MULTIPOINT((-10 0),(10 0))')),
        (2006,ST_GeomFromText('LINESTRING(12 -3,12 3)')),
        (2007,ST_GeomFromText('POLYGON((-5 -5,5 -5,5 5,-5 5,-5 -5),(-2 -2,-2 2,2 2,2 -2,-2 -2))'))",
    )
    .unwrap();
    e.execute("ANALYZE TABLE features").unwrap();
    e.execute("CREATE TABLE drivers(k INT PRIMARY KEY,p GEOMETRY SRID 0)")
        .unwrap();
    e.execute("INSERT INTO drivers VALUES (1,POINT(0,0)),(2,NULL),(3,ST_GeomFromText('LINESTRING(0 0,10 0)')),(4,POINT(0,0)),(5,ST_GeomFromText('GEOMETRYCOLLECTION EMPTY'))").unwrap();
    e.execute("ANALYZE TABLE drivers").unwrap();
    let check = |sql: &str, marker: &str| {
        let plan = cell(&e, &format!("EXPLAIN FORMAT=TREE {sql}"));
        assert!(plan.contains(marker), "{sql}: {plan}");
        let reference = with_vec_mode(VecMode::Off, || {
            rows(
                &e,
                &sql.replace("features f", "features f IGNORE INDEX(sp)"),
            )
        });
        for mode in [VecMode::Off, VecMode::On] {
            with_vec_mode(mode, || assert_eq!(rows(&e, sql), reference, "{sql}"));
        }
    };
    for pred in [
        "ST_DWithin(g,POINT(0,0),5)",
        "ST_DWithin(ST_GeomFromText('LINESTRING(0 0,10 0)'),g,5)",
        "ST_DWithin(g,ST_GeomFromText('MULTIPOINT((-9 0),(9 0))'),1) AND id<>2005",
        "ST_DWithin(g,ST_GeomFromText('POLYGON((-1 -1,1 -1,1 1,-1 1,-1 -1))'),0)",
        "ST_Distance(g,ST_GeomFromText('LINESTRING(0 0,10 0)')) < 5",
        "5 >= ST_Distance(ST_GeomFromText('LINESTRING(0 0,10 0)'),g)",
    ] {
        check(
            &format!("SELECT id FROM features f WHERE {pred} ORDER BY id"),
            "distance radius",
        );
    }
    check("SELECT id FROM features f WHERE MBRIntersects(g,POINT(-10,0)) AND ST_DWithin(g,POINT(10,0),0) ORDER BY id","Spatial index scan");
    for hint in ["FORCE", "IGNORE"] {
        let sql = format!("SELECT COUNT(*) FROM features {hint} INDEX(sp) WHERE ST_DWithin(g,POINT(0,0),-1) AND MBRIntersects(g,POINT(-999,-999))");
        assert_eq!(e.execute(&sql).unwrap_err().code(), 1690, "{sql}");
    }
    for from in [
        "drivers d JOIN features f ON ST_DWithin(d.p,f.g,5)",
        "drivers d LEFT JOIN features f ON ST_DWithin(f.g,d.p,5) AND f.id + d.k > 2005",
        "features f JOIN drivers d ON ST_DWithin(f.g,d.p,0)",
        "features f JOIN drivers d ON ST_Distance(f.g,d.p)<5",
        "drivers d JOIN features f ON 5>=ST_Distance(d.p,f.g)",
        "drivers d LEFT JOIN features f ON ST_DWithin(f.g,d.p,5) AND f.id<>2005",
        "features f RIGHT JOIN drivers d ON ST_DWithin(d.p,f.g,2)",
    ] {
        check(
            &format!("SELECT d.k,f.id FROM {from} ORDER BY d.k,f.id"),
            "outer column",
        );
    }
}

#[test]
fn spatial_dwithin_prepared_rebinds_geometry_and_radius() {
    use crate::engine::api::QueryEngine as _;
    use crate::engine::params::with_params;
    let dir = tempfile::tempdir().unwrap();
    let e = open_test_engine(dir.path());
    e.execute("CREATE TABLE pts(id INT PRIMARY KEY,g POINT NOT NULL SRID 0,SPATIAL KEY sp(g))")
        .unwrap();
    e.execute("INSERT INTO pts SELECT n,POINT(n,0) FROM generate_series(1,512) s(n)")
        .unwrap();
    e.execute("ANALYZE TABLE pts").unwrap();
    let sql =
        "SELECT id FROM pts FORCE INDEX(sp) WHERE ST_DWithin(g,ST_GeomFromText(?),?) ORDER BY id";
    let mut session = SessionContext::system_default();
    let prepared = e.prepare_cached(&mut session, sql, 2).unwrap();
    let mut run = |wkt: &str, radius: Value| {
        with_params(vec![Value::String(wkt.into()), radius], || {
            let result = e
                .execute_prepared_statement(&mut session, sql, (*prepared).clone())
                .unwrap()?;
            let QueryResponse::ResultSet(rs) = result.materialize()? else {
                panic!("rows")
            };
            Ok::<_, crate::types::QueryError>(
                rs.rows
                    .into_iter()
                    .map(|r| r[0].to_display_string())
                    .collect::<Vec<_>>(),
            )
        })
    };
    assert_eq!(run("POINT(4 0)", Value::Int(0)).unwrap(), ["4"]);
    assert_eq!(
        run("LINESTRING(10 1,12 1)", Value::Double(1.)).unwrap(),
        ["10", "11", "12"]
    );
    assert!(run("POINT(4 0)", Value::Null).unwrap().is_empty());
    assert_eq!(run("POINT(4 0)", Value::Int(-1)).unwrap_err().code(), 1690);
    assert_eq!(
        run("POINT(400 0)", Value::Int(1)).unwrap(),
        ["399", "400", "401"]
    );
}

#[test]
fn spatial_coverage_relation_and_spheroid_contracts() {
    let dir = tempfile::tempdir().unwrap();
    let e = open_test_engine(dir.path());
    let poly = "ST_GeomFromText('POLYGON((0 0,6 0,6 6,0 6,0 0),(2 2,2 4,4 4,4 2,2 2))')";
    for (expr,want) in [
        (format!("ST_Covers({poly},POINT(2,3))"),"1"),
        (format!("ST_CoveredBy(POINT(0,0),{poly})"),"1"),
        (format!("ST_Covers({poly},POINT(3,3))"),"0"),
        (format!("ST_ContainsProperly({poly},POINT(0,1))"),"0"),
        (format!("ST_Covers({poly},ST_GeomFromText('GEOMETRYCOLLECTION EMPTY'))"),"0"),
        ("ST_Relate(POINT(0,0),POINT(0,0))".into(),"0FFFFFFF2"),
        ("ST_Relate(POINT(0,0),POINT(1,0),'FF*FF****')".into(),"1"),
        ("ST_RelateMatch('0FFFFFFF2','T********')".into(),"1"),
        ("ST_Covers(NULL,POINT(0,1)) IS NULL".into(),"1"),
        ("ST_DistanceSpheroid(ST_GeomFromText('POINT(0 0)',4326),ST_GeomFromText('POINT(0 1)',4326)) BETWEEN 111319.49 AND 111319.50".into(),"1"),
        ("ST_AreaSpheroid(ST_GeomFromText('POLYGON((0 0,0 1,1 1,1 0,0 0))',4326)) BETWEEN 12308778360 AND 12308778362".into(),"1"),
        ("ST_LengthSpheroid(ST_GeomFromText('LINESTRING(0 0,1 0)',4326)) BETWEEN 110574 AND 110575".into(),"1"),
        ("ST_NumGeometries(ST_Subdivide(ST_GeomFromText('LINESTRING(0 0,1 0,2 0,3 0,4 0,5 0)'),5))".into(),"2"),
    ]{assert_eq!(cell(&e,&format!("SELECT {expr}")),want,"{expr}");}
    assert_eq!(
        column_types(
            &e,
            "SELECT ST_Relate(POINT(0,0),POINT(0,0)),ST_Relate(POINT(0,0),POINT(0,0),'T********')"
        ),
        [ColumnType::VarString, ColumnType::LongLong]
    );
    for expr in ["ST_Relate(POINT(0,0),POINT(0,0),'x')","ST_DistanceSpheroid(POINT(0,0),POINT(0,1))","ST_DWithinSpheroid(ST_GeomFromText('POINT(0 0)',4326),ST_GeomFromText('POINT(0 0)',4326),-1)","ST_Covers(POINT(0,0),ST_GeomFromText('POINT(0 0)',3857))","ST_Subdivide(POINT(1,1),4)"]{
        assert!(e.execute(&format!("SELECT {expr}")).is_err(),"{expr}");
    }
}

#[test]
fn spatial_filtered_shape_knn_and_dynamic_join() {
    use crate::engine::executor::vec::config::{with_vec_mode, VecMode};
    let dir = tempfile::tempdir().unwrap();
    let e = open_test_engine(dir.path());
    e.execute("CREATE TABLE targets(id INT PRIMARY KEY,tag INT,g GEOMETRY NOT NULL SRID 0,SPATIAL KEY sp(g))").unwrap();
    e.execute("INSERT INTO targets SELECT n,MOD(n,7),POINT(n,0) FROM generate_series(1,1024) s(n)")
        .unwrap();
    e.execute("INSERT INTO targets VALUES (1050,NULL,POINT(26,0)),(1051,1,ST_GeomFromText('LINESTRING(21 -2,25 4)'))").unwrap();
    e.execute("ANALYZE TABLE targets").unwrap();
    e.execute("CREATE TABLE drivers(k INT PRIMARY KEY,p GEOMETRY SRID 0,r DOUBLE)")
        .unwrap();
    e.execute("INSERT INTO drivers VALUES (1,POINT(10,0),0),(2,POINT(1024,0),5),(3,ST_GeomFromText('LINESTRING(20 0,23 0)'),1.1),(4,POINT(33,0),NULL)").unwrap();
    e.execute("ANALYZE TABLE drivers").unwrap();
    for (sql,marker) in [
        ("SELECT id FROM targets t WHERE tag=1 AND id>15 ORDER BY ST_Distance(g,ST_GeomFromText('LINESTRING(20 0,27 0)')),id LIMIT 4 OFFSET 1","R-tree KNN"),
        ("SELECT id FROM targets t ORDER BY ST_Distance(ST_GeomFromText('POLYGON((20 -1,28 -1,28 1,20 1,20 -1))'),g),id DESC LIMIT 5","R-tree KNN"),
        ("SELECT id FROM targets t WHERE ST_CoveredBy(g,ST_GeomFromText('LINESTRING(21 0,25 0)')) ORDER BY id","Spatial index scan"),
        ("SELECT d.k,t.id FROM drivers d JOIN targets t ON ST_DWithin(t.g,d.p,d.r) ORDER BY d.k,t.id","outer column"),
        ("SELECT d.k,t.id FROM drivers d LEFT JOIN targets t ON ST_Distance(d.p,t.g)<d.r AND t.tag=1 ORDER BY d.k,t.id","outer column"),
        ("SELECT d.k,n.id FROM drivers d JOIN LATERAL (SELECT id FROM targets t ORDER BY ST_Distance(g,d.p),id LIMIT 1) n ON TRUE ORDER BY d.k",""),
    ]{
        let plan=cell(&e,&format!("EXPLAIN FORMAT=TREE {sql}"));
        assert!(plan.contains(marker),"{sql} {plan}");
        let expected=with_vec_mode(VecMode::Off,||rows(&e,&sql.replace("targets t","targets t IGNORE INDEX(sp)")));
        for mode in [VecMode::Off,VecMode::On]{with_vec_mode(mode,||assert_eq!(rows(&e,sql),expected,"{sql}"));}
    }
    assert_eq!(
        cell(&e, "SELECT ST_Area(ST_Extent(g)) FROM targets"),
        "6138"
    );
}

#[test]
fn spatial_geographic_index_preserves_seam_and_pole_neighbors() {
    let dir = tempfile::tempdir().unwrap();
    let e = open_test_engine(dir.path());
    e.execute("CREATE TABLE gps(id INT PRIMARY KEY,g POINT NOT NULL SRID 4326,SPATIAL KEY sp(g))")
        .unwrap();
    e.execute("INSERT INTO gps SELECT n,ST_GeomFromText('POINT(50 10)',4326) FROM generate_series(1,512) s(n)").unwrap();
    e.execute("INSERT INTO gps VALUES (601,ST_GeomFromText('POINT(0 -179.99)',4326)),(602,ST_GeomFromText('POINT(89.99 180)',4326)),(603,ST_GeomFromText('POINT(0 179.99)',4326))").unwrap();
    e.execute("ANALYZE TABLE gps").unwrap();
    for (center, r, count) in [
        ("0 179.99", 3000, 2),
        ("89.99 0", 3000, 1),
        ("0 179.99", 0, 1),
    ] {
        let sql=format!("SELECT id FROM gps FORCE INDEX(sp) WHERE ST_DWithinSpheroid(g,ST_GeomFromText('POINT({center})',4326),{r}) ORDER BY id");
        let plan = cell(&e, &format!("EXPLAIN FORMAT=TREE {sql}"));
        assert!(plan.contains("WGS84"), "{plan}");
        let actual = rows(&e, &sql);
        assert_eq!(actual.len(), count);
        assert_eq!(actual, rows(&e, &sql.replace("FORCE", "IGNORE")));
    }
}

#[test]
fn spatial_optional_engines_preserve_srid_and_group_semantics() {
    let dir = tempfile::tempdir().unwrap();
    let e = open_test_engine(dir.path());
    let transform = "ST_Transform(ST_GeomFromText('POINT(0 3)',4326),32631)";
    if std::env::var_os("WB_PROJ_LIBRARY").is_some() {
        assert_eq!(cell(&e, &format!("SELECT ST_SRID({transform})")), "32631");
        assert_eq!(
            cell(&e, &format!("SELECT ABS(ST_X({transform})-500000)<0.001")),
            "1"
        );
        assert_eq!(cell(&e,&format!("SELECT ST_DistanceSpheroid(ST_Transform({transform},4326),ST_GeomFromText('POINT(0 3)',4326))<0.001")),"1");
    } else {
        assert_eq!(
            e.execute(&format!("SELECT {transform}"))
                .unwrap_err()
                .code(),
            3741
        );
    }
    let repair = "ST_MakeValid(ST_GeomFromText('POLYGON((0 0,2 2,0 2,2 0,0 0))',3857))";
    e.execute("CREATE TABLE shapes(k INT,g GEOMETRY)").unwrap();
    e.execute("INSERT INTO shapes VALUES (1,POINT(1,1)),(1,NULL),(1,POINT(1,1)),(2,NULL)")
        .unwrap();
    assert_eq!(
        cell(&e, "SELECT ST_Extent(g) IS NULL FROM shapes WHERE k=2"),
        "1"
    );
    assert_eq!(
        cell(&e, "SELECT ST_Union(g) IS NULL FROM shapes WHERE k=2"),
        "1"
    );
    assert!(e
        .execute("SELECT ST_Extent(DISTINCT g) FROM shapes")
        .is_err());
    assert!(e.execute("SELECT ST_Union(g) OVER() FROM shapes").is_err());
    if std::env::var_os("WB_GEOS_LIBRARY").is_some() {
        for (func, expected) in [("ST_IsValid", "1"), ("ST_SRID", "3857"), ("ST_Area", "2")] {
            assert_eq!(cell(&e, &format!("SELECT {func}({repair})")), expected);
        }
        assert_eq!(
            cell(
                &e,
                "SELECT ST_NumGeometries(ST_Union(g)) FROM shapes WHERE k=1"
            ),
            "1"
        );
        let shape = "ST_GeomFromText('POLYGON((0 0,6 0,6 6,0 6,0 0),(2 2,2 4,4 4,4 2,2 2))')";
        assert_eq!(
            cell(
                &e,
                &format!("SELECT ST_Equals(ST_UnaryUnion(ST_Subdivide({shape},5)),{shape})")
            ),
            "1"
        );
        assert_eq!(cell(&e,"SELECT ST_NumGeometries(ST_Intersection(ST_GeomFromText('GEOMETRYCOLLECTION(POINT(1 1),LINESTRING(0 2,3 2))'),ST_GeomFromText('POLYGON((0 0,2 0,2 3,0 3,0 0))')))"),"2");
    } else {
        for expr in [
            format!("SELECT {repair}"),
            "SELECT ST_Union(g) FROM shapes".into(),
        ] {
            assert!(e
                .execute(&expr)
                .unwrap_err()
                .message()
                .contains("WB_GEOS_LIBRARY"));
        }
    }
}

#[test]
fn spatial_coverage_rejects_geographic_even_on_disjoint_probes() {
    let dir = tempfile::tempdir().unwrap();
    let e = open_test_engine(dir.path());
    e.execute("CREATE TABLE sites(g POINT NOT NULL SRID 4326, SPATIAL KEY sp(g))")
        .unwrap();
    e.execute("INSERT INTO sites SELECT ST_GeomFromText('POINT(1 1)',4326) FROM generate_series(1,128) s(n)").unwrap();
    e.execute("ANALYZE TABLE sites").unwrap();
    for hint in ["FORCE", "IGNORE"] {
        let sql=format!("SELECT COUNT(*) FROM sites {hint} INDEX(sp) WHERE ST_Covers(g,ST_GeomFromText('POINT(40 40)',4326))");
        assert_eq!(e.execute(&sql).unwrap_err().code(), 3618);
    }
}

#[test]
fn spatial_wgs84_arc_intersection_containment_and_holes() {
    let dir = tempfile::tempdir().unwrap();
    let e = open_test_engine(dir.path());
    let w = |s: &str| format!("ST_GeomFromText('{s}',4326)");
    let polygon = "POLYGON((0 0,0 6,6 6,6 0,0 0),(2 2,4 2,4 4,2 4,2 2))";
    for (a, b, want) in [
        ("POINT(1 1)", polygon, true),
        ("POINT(3 3)", polygon, false),
        ("LINESTRING(3 2.5,3 3.5)", polygon, false),
        ("LINESTRING(-1 3,7 3)", polygon, true),
        ("LINESTRING(0 170,0 -170)", "LINESTRING(-5 180,5 180)", true),
        ("POINT(0 180)", "LINESTRING(0 170,0 -170)", true),
        (
            "POINT(0 179)",
            "POLYGON((-9 170,-9 -170,9 -170,9 170,-9 170))",
            true,
        ),
        (
            "POINT(0 0)",
            "POLYGON((-9 170,-9 -170,9 -170,9 170,-9 170))",
            false,
        ),
        (
            "POINT(90 0)",
            "POLYGON((85 -120,85 0,85 120,85 -120))",
            true,
        ),
        (
            "POINT(-90 0)",
            "POLYGON((85 -120,85 0,85 120,85 -120))",
            false,
        ),
        (
            "GEOMETRYCOLLECTION(POINT(20 10),LINESTRING(0 0,0 1))",
            "MULTILINESTRING((-1 0,1 0),(2 2,2 3))",
            true,
        ),
        (
            "MULTIPOLYGON(((0 0,0 1,1 1,1 0,0 0)))",
            "MULTIPOINT((0 0),(10 20))",
            true,
        ),
        ("LINESTRING(2 3,2 3)", "POINT(2 3)", true),
    ] {
        for (a, b) in [(a, b), (b, a)] {
            let args = format!("{},{}", w(a), w(b));
            for expr in [
                format!("ST_DWithinSpheroid({args},0)"),
                format!("ST_DistanceSpheroid({args})=0"),
            ] {
                assert_eq!(
                    cell(&e, &format!("SELECT {expr}")),
                    if want { "1" } else { "0" },
                    "{expr}"
                );
            }
        }
    }
    for (a, b, meters) in [
        ("POINT(61 0)", "LINESTRING(60 -45,60 45)", 757228.52761771),
        ("POINT(0 1)", "LINESTRING(0 0,2 2)", 78473.78439628),
    ] {
        let d = cell(
            &e,
            &format!("SELECT ST_DistanceSpheroid({},{})", w(a), w(b)),
        )
        .parse::<f64>()
        .unwrap();
        assert!((d - meters).abs() < 0.001, "{a} {b} {d}");
    }
    let empty = w("GEOMETRYCOLLECTION EMPTY");
    let pt = w("POINT(1 1)");
    assert_eq!(
        cell(
            &e,
            &format!("SELECT ST_DistanceSpheroid({empty},{pt}) IS NULL")
        ),
        "1"
    );
    assert_eq!(
        cell(&e, &format!("SELECT ST_DWithinSpheroid({empty},{pt},0)")),
        "0"
    );
    assert!(e
        .execute(&format!(
            "SELECT ST_DistanceSpheroid({pt},{})",
            w("LINESTRING(0 0,0 180)")
        ))
        .is_err());
}

#[test]
fn spatial_wgs84_nonpoint_window_knn_join_and_retired_arc() {
    use crate::engine::executor::vec::config::{with_vec_mode, VecMode};
    let dir = tempfile::tempdir().unwrap();
    let e = open_test_engine(dir.path());
    e.execute(
        "CREATE TABLE world(id INT PRIMARY KEY,g GEOMETRY NOT NULL SRID 4326,SPATIAL KEY sp(g))",
    )
    .unwrap();
    e.execute("INSERT INTO world SELECT n,ST_GeomFromText('POINT(12 5)',4326) FROM generate_series(1,1024) s(n)").unwrap();
    e.execute("INSERT INTO world VALUES(2001,ST_GeomFromText('LINESTRING(60 -45,60 45)',4326)),(2002,ST_GeomFromText('LINESTRING(0 179,0 -179)',4326)),(2003,ST_GeomFromText('POINT(67.792346 0)',4326)),(2004,ST_GeomFromText('POLYGON((-5 175,-5 -175,5 -175,5 175,-5 175))',4326))").unwrap();
    e.execute("ANALYZE TABLE world").unwrap();
    let arc = "ST_GeomFromText('LINESTRING(60 -45,60 45)',4326)";
    let pt = "ST_GeomFromText('POINT(67.792346 0)',4326)";
    let seam = "ST_GeomFromText('LINESTRING(-1 180,1 180)',4326)";
    let near = format!(
        "SELECT id FROM world FORCE INDEX(sp) WHERE ST_DWithinSpheroid(g,{pt},1) ORDER BY id"
    );
    assert_eq!(rows(&e, &near).len(), 2);
    for (sql,marker) in [
        (near.clone(),"WGS84"),
        (format!("SELECT id FROM world FORCE INDEX(sp) WHERE 1>ST_DistanceSpheroid({arc},g) ORDER BY id"),"WGS84"),
        (format!("SELECT id FROM world FORCE INDEX(sp) WHERE ST_DWithinSpheroid(g,{seam},0) ORDER BY id"),"WGS84"),
        (format!("SELECT id FROM world FORCE INDEX(sp) ORDER BY ST_DistanceSpheroid({arc},g),id LIMIT 2"),"R-tree KNN"),
        (format!("SELECT id FROM world FORCE INDEX(sp) ORDER BY ST_DistanceSpheroid(g,{seam}),id LIMIT 2"),"R-tree KNN"),
    ]{
        let plan=cell(&e,&format!("EXPLAIN FORMAT=TREE {sql}"));
        assert!(plan.contains(marker),"{plan}");
        let expected=rows(&e,&sql.replace("FORCE","IGNORE"));
        for mode in [VecMode::Off,VecMode::On]{with_vec_mode(mode,||assert_eq!(rows(&e,&sql),expected,"{sql}"));}
    }
    e.execute("CREATE TABLE geo_driver(k INT PRIMARY KEY,p GEOMETRY SRID 4326,r DOUBLE)")
        .unwrap();
    e.execute(&format!(
        "INSERT INTO geo_driver VALUES (1,{pt},1),(2,{seam},0),(3,NULL,100),(4,{pt},NULL)"
    ))
    .unwrap();
    e.execute("ANALYZE TABLE geo_driver").unwrap();
    for expr in [
        "ST_DWithinSpheroid(w.g,d.p,d.r)",
        "ST_DistanceSpheroid(d.p,w.g)<=d.r",
    ] {
        let sql = format!(
            "SELECT d.k,w.id FROM geo_driver d LEFT JOIN world w ON {expr} ORDER BY d.k,w.id"
        );
        let plan = cell(&e, &format!("EXPLAIN FORMAT=TREE {sql}"));
        assert!(plan.contains("outer column"), "{plan}");
        let hits = rows(&e, &sql);
        assert_eq!(hits.len(), 6);
        assert_eq!(
            hits,
            rows(&e, &sql.replace("world w", "world w IGNORE INDEX(sp)"))
        );
    }
    let mut writer = SessionContext::system_default();
    writer.connection_id = 11358;
    e.execute_with_session(&mut writer, "BEGIN").unwrap();
    e.execute_with_session(&mut writer, "DELETE FROM world WHERE id=2001")
        .unwrap();
    assert_eq!(rows(&e, &near).len(), 2);
    e.execute_with_session(&mut writer, "ROLLBACK").unwrap();
    assert_eq!(rows(&e, &near).len(), 2);
}

#[test]
fn spatial_exchange_and_linear_reference_contracts() {
    let dir = tempfile::tempdir().unwrap();
    let e = open_test_engine(dir.path());
    let p = "ST_GeomFromEWKT('SRID=4326;POINT(120 30)')";
    for order in ["NDR", "XDR"] {
        let sql = format!("SELECT ST_Longitude(ST_GeomFromEWKB(ST_AsEWKB({p},'{order}')))");
        assert_eq!(cell(&e, &sql), "120");
    }
    assert_eq!(
        column_types(
            &e,
            &format!("SELECT ST_AsEWKB({p}),ST_AsEWKT({p}),ST_NPoints({p}),ST_Multi({p})")
        ),
        vec![
            ColumnType::Blob,
            ColumnType::Blob,
            ColumnType::LongLong,
            ColumnType::Geometry
        ]
    );
    let l = "ST_GeomFromText('LINESTRING(0 0,0 0,3 0,3 4)')";
    assert_eq!(
        cell(
            &e,
            &format!("SELECT ST_Length(ST_LineSubstring({l},0.25,0.75))")
        ),
        "3.5"
    );
    assert_eq!(
        cell(
            &e,
            &format!("SELECT ST_LineLocatePoint({l},ST_LineSubstring({l},0.5,0.5))")
        ),
        "0.5"
    );
    assert_eq!(cell(&e,"SELECT ST_NPoints(ST_Boundary(ST_GeomFromText('MULTILINESTRING((0 0,1 0),(1 0,2 0))')))"),"2");
    assert_eq!(cell(&e,"SELECT ST_Perimeter(ST_GeomFromText('POLYGON((0 0,5 0,5 5,0 5,0 0),(1 1,2 1,2 2,1 2,1 1))'))"),"24");
    for expr in [
        "ST_GeomFromEWKT('SRID=-1;POINT(1 2)')",
        "ST_GeomFromEWKT('POINT Z(0 1 2)')",
        "ST_AsEWKB(POINT(1,2),'bad')",
        "ST_MakeLine(POINT(0,0),ST_SRID(POINT(0,0),3857))",
        "ST_Segmentize(ST_GeomFromText('LINESTRING(0 0,2 0)'),0.000000001)",
        "ST_LineSubstring(ST_GeomFromText('LINESTRING(0 0,2 0)'),0.6,0.4)",
    ] {
        assert!(e.execute(&format!("SELECT {expr}")).is_err(), "{expr}");
    }
}
#[test]
fn spatial_dump_paths_lateral_and_aggregate_batches() {
    let dir = tempfile::tempdir().unwrap();
    let e = open_test_engine(dir.path());
    e.execute("CREATE TABLE paths(id INT PRIMARY KEY,g GEOMETRY)")
        .unwrap();
    e.execute("INSERT INTO paths VALUES (1,ST_GeomFromText('LINESTRING(0 0,3 0,3 4)')),(2,NULL),(3,ST_GeomFromText('GEOMETRYCOLLECTION EMPTY'))").unwrap();
    let got=rows(&e,"SELECT t.id, ST_X(d.geom) FROM paths t LEFT JOIN LATERAL ST_DumpPoints(t.g) d ON 1=1 ORDER BY t.id,ST_Y(d.geom),ST_X(d.geom)");
    assert_eq!(got.len(), 5);
    assert_eq!(got[0][1].to_display_string(), "0");
    assert!(matches!(got[3][1], Value::Null) && matches!(got[4][1], Value::Null));
    assert_eq!(
        cell(
            &e,
            "SELECT SUM(ST_Length(d.geom)) FROM paths t JOIN ST_DumpSegments(t.g) d ON 1=1"
        ),
        "7"
    );
    assert_eq!(cell(&e,"SELECT COUNT(*) FROM ST_Dump(ST_GeomFromText('GEOMETRYCOLLECTION(POINT(1 1),MULTIPOINT((1 2),(3 4)))')) d"),"3");
    assert_eq!(
        cell(
            &e,
            "SELECT ST_Area(ST_Extent(POINT(n,n))) FROM generate_series(1,201) s(n)"
        ),
        "40000"
    );
    if std::env::var_os("WB_GEOS_LIBRARY").is_some() {
        assert_eq!(
            cell(
                &e,
                "SELECT ST_NPoints(ST_Union(POINT(MOD(n,7),0))) FROM generate_series(1,201) s(n)"
            ),
            "7"
        );
    }
}

#[test]
fn spatial_geographic_batch_left_join_keeps_unmatched_and_nulls() {
    let dir = tempfile::tempdir().unwrap();
    let e = open_test_engine(dir.path());
    for sql in [
        "CREATE TABLE probes(k INT PRIMARY KEY,p GEOMETRY SRID 4326,r INT)",
        "CREATE TABLE places(id INT PRIMARY KEY,g GEOMETRY NOT NULL SRID 4326, SPATIAL KEY sp(g))",
        "INSERT INTO places SELECT n,ST_GeomFromEWKT('SRID=4326;POINT(80 30)') FROM generate_series(1,900) s(n)",
        "INSERT INTO places VALUES(901,ST_GeomFromEWKT('SRID=4326;POINT(0 0)'))",
        "INSERT INTO probes VALUES (1,ST_GeomFromEWKT('SRID=4326;LINESTRING(-1 0,1 0)'),0),(2,NULL,10),(3,ST_GeomFromEWKT('SRID=4326;POINT(0 0)'),NULL),(4,ST_GeomFromEWKT('SRID=4326;POINT(4 4)'),1),(5,ST_GeomFromEWKT('SRID=4326;GEOMETRYCOLLECTION EMPTY'),1)",
        "ANALYZE TABLE places"
    ]{e.execute(sql).unwrap();}
    let sql="SELECT d.k,w.id FROM probes d LEFT JOIN places w FORCE INDEX(sp) ON ST_DWithinSpheroid(w.g,d.p,d.r) ORDER BY d.k,w.id";
    let got = rows(&e, sql);
    assert_eq!(got, rows(&e, &sql.replace("FORCE", "IGNORE")));
    assert_eq!(got.len(), 5);
    assert_eq!(got[0][1].to_display_string(), "901");
    assert!(got[1..].iter().all(|r| matches!(r[1], Value::Null)));
    assert_eq!(cell(&e,"SELECT COUNT(*) FROM places FORCE INDEX(sp) WHERE ST_DistanceSpheroid(g,ST_GeomFromEWKT('SRID=4326;POINT(0 0)'))<0"),"0");
}

#[test]
fn spatial_dump_budget_failure_and_partial_consumption_release_memory() {
    use crate::engine::executor::mem_budget::{with_query_budget, MemBudget};
    use crate::engine::geo::sql::DumpRows;
    use std::sync::Arc;

    let line = crate::engine::geo::parse_wkt("LINESTRING(0 0,2 2,3 4)").unwrap();
    let raw = crate::engine::geo::write_geometry(&wodenbase_geo::Geometry::new(0, line)).unwrap();
    for limit in [1, 8192] {
        let budget = Arc::new(MemBudget::new(limit));
        with_query_budget(budget.clone(), || {
            let cursor = DumpRows::new("ST_DUMPPOINTS", Value::Geometry(raw.clone()));
            if limit == 1 {
                assert!(cursor.is_err());
            } else {
                let mut cursor = cursor.unwrap();
                assert!(cursor.next().unwrap().is_some());
                assert!(budget.used() > 0);
            }
        });
        assert_eq!(budget.used(), 0);
    }
}

#[test]
fn spatial_spheroid_radius_bounds_preserve_exact_ties() {
    use crate::engine::geo::{parse_wkt, sql::GeographyProbe};
    // Coordinates here use the internal latitude/longitude ordering.
    let shapes = [
        "POINT(0 0)",
        "POINT(0.000000001 0)",
        "POINT(0 179.9999999)",
        "POINT(90 33)",
        "POINT(-89.9999 -170)",
        "MULTIPOINT((1 1),(80 45))",
        "LINESTRING(60 179,60 -179)",
        "POLYGON((70 -120,70 0,70 120,70 -120))",
        "GEOMETRYCOLLECTION(POINT(30 30),LINESTRING(1 2,3 4))",
    ]
    .map(|s| parse_wkt(s).unwrap());
    for b in &shapes {
        let mut probe = GeographyProbe::new(b);
        for a in &shapes {
            let distance = probe.distance(a).unwrap().unwrap();
            assert!(distance.is_finite());
            for r in [
                0.,
                distance.next_down().max(0.),
                distance,
                distance.next_up(),
                distance * 0.95,
                distance * 1.05,
                21_000_000.,
            ] {
                assert_eq!(probe.within(a, r, true).unwrap(), distance <= r);
                assert_eq!(probe.within(a, r, false).unwrap(), distance < r);
            }
        }
    }
}

#[test]
fn spatial_point_union_preserves_distinct_coordinates_and_singletons() {
    if std::env::var_os("WB_GEOS_LIBRARY").is_none() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let e = open_test_engine(dir.path());
    assert_eq!(
        cell(
            &e,
            "SELECT ST_AsText(ST_Union(POINT(3,7))) FROM generate_series(1,257) s(n)"
        ),
        "POINT(3 7)"
    );
    assert_eq!(cell(&e,"SELECT ST_NPoints(ST_Union(ST_GeomFromText('MULTIPOINT((0 0),(-0 0),(0.0000000001 0),(1 1))'))) FROM generate_series(1,257) s(n)"),"3");
    assert_eq!(cell(&e,"SELECT ST_Length(ST_Union(ST_GeomFromText('LINESTRING(0 0,3 4)'))) FROM generate_series(1,129) s(n)"),"5");
}

#[test]
fn spatial_partition_filtered_knn_keeps_physical_identity_and_ties() {
    use crate::engine::executor::vec::config::{with_vec_mode, VecMode};
    let dir = tempfile::tempdir().unwrap();
    let e = open_test_engine(dir.path());
    for cmd in [
        "CREATE TABLE k_parts(id INT PRIMARY KEY,tag INT,g POINT NOT NULL SRID 0,SPATIAL KEY sp(g)) PARTITION BY RANGE(id) (PARTITION a VALUES LESS THAN(513),PARTITION b VALUES LESS THAN MAXVALUE)",
        "INSERT INTO k_parts SELECT n,MOD(n,9),POINT(MOD(n,32),0) FROM generate_series(1,1024) s(n)",
        "ANALYZE TABLE k_parts"
    ]{e.execute(cmd).unwrap();}
    for predicate in ["", "WHERE tag>=2 AND tag<8", "WHERE tag=4", "WHERE id>600"] {
        let q=format!("SELECT id FROM k_parts FORCE INDEX(sp) {predicate} ORDER BY ST_Distance(g,POINT(1,0)),tag,id DESC LIMIT 7 OFFSET 3");
        let plan = cell(&e, &format!("EXPLAIN FORMAT=TREE {q}"));
        assert!(plan.contains("R-tree KNN"), "{plan}");
        let expected = rows(&e, &q.replace("FORCE", "IGNORE"));
        assert_eq!(expected.len(), 7);
        for mode in [VecMode::Off, VecMode::Auto] {
            with_vec_mode(mode, || assert_eq!(rows(&e, &q), expected));
        }
    }
}

#[test]
fn spatial_mixed_secondary_update_compensation_savepoint() {
    let dir = tempfile::tempdir().unwrap();
    let e = open_test_engine(dir.path());
    use super::support::{execute_materialized, result_rows};
    let mut session = SessionContext::system_default();
    for cmd in [
        "CREATE TABLE mix(id INT PRIMARY KEY,k INT,g POINT NOT NULL SRID 0,KEY ik(k),SPATIAL KEY sp(g))",
        "INSERT INTO mix SELECT n,MOD(n,11),POINT(n,0) FROM generate_series(1,2500) s(n)",
        "ANALYZE TABLE mix","BEGIN",
        "UPDATE mix SET k=22,g=POINT(0,0) WHERE id<=1200",
        "SAVEPOINT marker",
        "UPDATE mix SET k=NULL,g=POINT(7,9) WHERE id<=2300",
        "UPDATE mix SET k=24,g=POINT(8,10) WHERE id<=1300",
        "DELETE FROM mix WHERE id BETWEEN 1100 AND 2200",
        "ROLLBACK TO SAVEPOINT marker",
    ] {
        execute_materialized(&e, &mut session, cmd).unwrap();
    }
    let verify = |session: &mut SessionContext, n: usize| {
        let mut read = |sql: &str| result_rows(execute_materialized(&e, session, sql).unwrap());
        for (index, filter) in [("ik", "k=22"), ("sp", "ST_DWithin(g,POINT(0,0),0)")] {
            let q = format!("SELECT id FROM mix FORCE INDEX({index}) WHERE {filter} ORDER BY id");
            let got = read(&q);
            assert_eq!(got.len(), n);
            assert_eq!(got, read(&q.replace("FORCE", "IGNORE")));
        }
    };
    verify(&mut session, 1200);
    execute_materialized(&e, &mut session, "ROLLBACK").unwrap();
    verify(&mut session, 0);
    assert_eq!(
        cell(
            &e,
            "SELECT COUNT(*) FROM mix WHERE k=MOD(id,11) AND ST_X(g)=id"
        ),
        "2500"
    );
    assert_eq!(rows(&e, "CHECK TABLE mix")[0][3].to_display_string(), "OK");
}

#[test]
fn spatial_wgs84_topology_distances_and_local_domain() {
    let dir = tempfile::tempdir().unwrap();
    let e = open_test_engine(dir.path());
    let w = |s: &str| format!("ST_GeomFromEWKT('SRID=4326;{s}')");
    let a = w("POLYGON((170 -5,-170 -5,-170 5,170 5,170 -5))");
    for (p, yes) in [
        ("POINT(179 0)", "1"),
        ("POINT(166 0)", "0"),
        ("POINT(170 -5)", "1"),
    ] {
        for expr in [
            format!("ST_CoversSpheroid({a},{})", w(p)),
            format!("ST_CoveredBySpheroid({},{a})", w(p)),
            format!("ST_IntersectsSpheroid({a},{})", w(p)),
        ] {
            assert_eq!(cell(&e, &format!("SELECT {expr}")), yes, "{expr}");
        }
    }
    assert_eq!(
        cell(&e, &format!("SELECT ST_PerimeterSpheroid({a})>4000000")),
        "1"
    );
    assert_eq!(
        cell(
            &e,
            &format!("SELECT ST_PerimeterSpheroid({})", w("LINESTRING(0 0,1 1)"))
        ),
        "0"
    );
    assert!(e
        .execute(&format!("SELECT ST_BufferSpheroid({a},10)"))
        .is_err());
    assert!(e
        .execute("SELECT ST_IntersectsSpheroid(POINT(0,0),POINT(0,0))")
        .is_err());
    assert_eq!(
        cell(&e, "SELECT ST_IntersectsSpheroid(NULL,NULL) IS NULL"),
        "1"
    );
}

#[test]
fn spatial_tile_grid_and_window_semantics() {
    let dir = tempfile::tempdir().unwrap();
    let e = open_test_engine(dir.path());
    assert_eq!(
        cell(
            &e,
            "SELECT ST_Area(ST_TileEnvelope(1,0,0,ST_MakeEnvelope(0,0,8,8),0.125))"
        ),
        "20.25"
    );
    assert_eq!(cell(&e, "SELECT ST_SRID(ST_TileEnvelope(2,1,2))"), "3857");
    assert_eq!(
        cell(
            &e,
            "SELECT ST_AsText(ST_AsMVTGeom(POINT(1,2),ST_MakeEnvelope(0,0,4,4)))"
        ),
        "POINT(1024 2048)"
    );
    assert_eq!(
        cell(
            &e,
            "SELECT COUNT(*) FROM ST_HexagonGrid(1,ST_MakeEnvelope(0,0,2,2)) h"
        ),
        "6"
    );
    assert_eq!(
        cell(
            &e,
            "SELECT COUNT(*) FROM ST_SquareGrid(1,ST_MakeEnvelope(0,0,2,2)) h"
        ),
        "9"
    );
    assert_eq!(
        cell(
            &e,
            "SELECT ST_AsMVTGeom(POINT(5,5),ST_MakeEnvelope(0,0,1,1)) IS NULL"
        ),
        "1"
    );
    for arg in [
        "ST_TileEnvelope(2,4,1)",
        "ST_TileEnvelope(32,0,0)",
        "ST_Square(-1,0,0)",
        "ST_SquareGrid(0.00001,ST_MakeEnvelope(0,0,4,4))",
    ] {
        assert!(e.execute(&format!("SELECT {arg}")).is_err(), "{arg}");
    }
    e.execute("CREATE TABLE samples(id INT PRIMARY KEY,tag INT,g POINT SRID 0)")
        .unwrap();
    e.execute("INSERT INTO samples VALUES (1,0,POINT(1,0)),(2,0,POINT(2,0)),(3,0,POINT(30,0)),(4,1,POINT(1,0)),(5,1,NULL)").unwrap();
    let q="SELECT id,ST_ClusterKMeans(g,2) OVER(PARTITION BY tag ORDER BY id) FROM samples ORDER BY id";
    let got = rows(&e, q);
    assert_eq!(got[0][1], got[1][1]);
    assert_ne!(got[0][1], got[2][1]);
    assert_eq!(got[3][1], Value::Int(0));
    assert_eq!(got[4][1], Value::Null);
    assert_eq!(
        cell(
            &e,
            "SELECT OCTET_LENGTH(ST_AsMVT(g,'tile',4096,id,JSON_OBJECT('tag',tag)))>0 FROM samples"
        ),
        "1"
    );
    assert_eq!(
        cell(
            &e,
            "SELECT OCTET_LENGTH(ST_AsMVT(g)) FROM samples WHERE id<0"
        ),
        "0"
    );
}

#[test]
fn spatial_partition_knn_bound_skips_far_rows_without_losing_late_ties() {
    let dir = tempfile::tempdir().unwrap();
    let e = open_test_engine(dir.path());
    for sql in [
        "CREATE TABLE ranked_parts(id INT PRIMARY KEY, tag INT, g GEOMETRY NOT NULL SRID 0, SPATIAL KEY sp(g)) PARTITION BY RANGE(id) (PARTITION a VALUES LESS THAN (513), PARTITION b VALUES LESS THAN (1025), PARTITION c VALUES LESS THAN (1537), PARTITION d VALUES LESS THAN MAXVALUE)",
        "INSERT INTO ranked_parts SELECT n,MOD(n,5),POINT(n,100) FROM generate_series(1,2048) s(n)",
        "UPDATE ranked_parts SET g=POINT(100,100) WHERE id<=8 OR id>=2030",
        "UPDATE ranked_parts SET g=ST_GeomFromText('GEOMETRYCOLLECTION EMPTY') WHERE id=1700",
        "ANALYZE TABLE ranked_parts",
    ] {e.execute(sql).unwrap();}
    for suffix in ["id DESC", "tag ASC,id DESC"] {
        for pred in ["", "WHERE tag>=2", "WHERE tag=4 AND id>500", "WHERE tag=99"] {
            let sql=format!("SELECT id FROM ranked_parts FORCE INDEX(sp) {pred} ORDER BY ST_Distance(g,POINT(100,100)),{suffix} LIMIT 5 OFFSET 2");
            assert!(cell(&e, &format!("EXPLAIN FORMAT=TREE {sql}")).contains("R-tree KNN"));
            assert_eq!(
                rows(&e, &sql),
                rows(&e, &sql.replace("FORCE", "IGNORE")),
                "{sql}"
            );
        }
    }
    assert_eq!(cell(&e,"SELECT id FROM ranked_parts FORCE INDEX(sp) ORDER BY ST_Distance(g,POINT(100,100)),id DESC LIMIT 1"),"1700");
}

#[test]
fn spatial_native_tile_merge_and_group_arguments() {
    use crate::engine::executor::vec::config::{with_vec_mode, VecMode};
    use crate::engine::geo::sql::TileLayer;
    let dir = tempfile::tempdir().unwrap();
    let e = open_test_engine(dir.path());
    let cells = rows(
        &e,
        "SELECT POINT(n,0),JSON_OBJECT('tag',MOD(n,3)) FROM generate_series(1,100) s(n)",
    );
    let mut serial = TileLayer::default();
    let mut partial = TileLayer::default();
    let mut tail = TileLayer::default();
    for (i, r) in cells.iter().enumerate() {
        let params = [
            Value::String("town".into()),
            Value::Int(2048),
            Value::Int(i as i64),
            r[1].clone(),
        ];
        serial.push(&r[0], &params).unwrap();
        let target = if i < 2 { &mut partial } else { &mut tail };
        target.push(&r[0], &params).unwrap();
    }
    partial.merge(tail).unwrap();
    assert_eq!(serial.finish().unwrap(), partial.finish().unwrap());
    e.execute("CREATE TABLE tiledata(id INT PRIMARY KEY,layer_id INT,g POINT SRID 0)")
        .unwrap();
    e.execute("INSERT INTO tiledata VALUES(1,1,POINT(1,0)),(2,1,NULL),(3,2,POINT(2,0)),(4,3,NULL)")
        .unwrap();
    for mode in [VecMode::Off, VecMode::Auto] {
        with_vec_mode(mode, || {
            let sql="SELECT layer_id,ST_AsMVT(g,CONCAT('x',layer_id),2048,id,JSON_OBJECT('tag',layer_id)) FROM tiledata GROUP BY layer_id ORDER BY layer_id";
            let result = rows(&e, sql);
            assert_eq!(result.len(), 3);
            for (i, id) in [(0, 1), (1, 3)] {
                let layer = i + 1;
                let expected=rows(&e,&format!("SELECT ST_AsMVT(POINT({layer},0),'x{layer}',2048,{id},JSON_OBJECT('tag',{layer}))"));
                assert_eq!(result[i][1], expected[0][0]);
            }
            assert_eq!(result[2][1], Value::Bytes(vec![]));
            assert!(e
                .execute("SELECT ST_AsMVT(g,CONCAT('x',layer_id)) FROM tiledata")
                .is_err());
        });
    }
}

#[test]
fn spatial_heap_run_same_size_updates_and_delete_savepoint() {
    use super::support::{execute_materialized, result_rows};
    let dir = tempfile::tempdir().unwrap();
    let open = || {
        let mut config = memory_test_storage_config();
        config.durability = crate::storage::DurabilityMode::Strict;
        StorageQueryEngine::open_with_storage_config_without_background_workers(dir.path(), config)
            .unwrap()
    };
    let e = open();
    let counts = || {
        crate::storage::TEST_INLINE_RUN_ROWS
            .each_ref()
            .map(|x| x.load(std::sync::atomic::Ordering::Relaxed))
    };
    let mut session = SessionContext::system_default();
    for sql in [
        "CREATE TABLE run_edits(id INT PRIMARY KEY,k INT, label VARCHAR(64), KEY ik(k))",
        "INSERT INTO run_edits SELECT n,MOD(n,13),'abc' FROM generate_series(1,1600) s(n)",
        "BEGIN",
        "UPDATE run_edits SET k=k+1 WHERE MOD(id,3)<>0",
        "ROLLBACK",
    ] {
        execute_materialized(&e, &mut session, sql).unwrap();
    }
    // Rollback leaves compact headers interleaved with reserved slots.
    let initial = counts();
    for sql in [
        "BEGIN",
        "UPDATE run_edits SET label='xyz',k=k+20 WHERE id<=1100",
        "SAVEPOINT here",
        "DELETE FROM run_edits WHERE id<=1350",
        "ROLLBACK TO SAVEPOINT here",
    ] {
        execute_materialized(&e, &mut session, sql).unwrap();
    }
    if std::env::var_os("WB_WAL_TXN_BUFFER").is_none() {
        let applied = counts();
        if crate::planner::default_parallel_degree() > 1 {
            assert!(applied[0] > initial[0], "no batched updates");
        }
        assert!(applied[1] > initial[1], "no batched deletes");
    }
    let read = "SELECT id FROM run_edits FORCE INDEX(ik) WHERE k>=20 AND label='xyz' ORDER BY id";
    let r = result_rows(execute_materialized(&e, &mut session, read).unwrap());
    assert_eq!(r.len(), 1100);
    execute_materialized(&e, &mut session, "COMMIT").unwrap();
    drop(e);
    let reopened = open();
    assert_eq!(rows(&reopened, read), r);
    assert_eq!(rows(&reopened, &read.replace("FORCE", "IGNORE")), r);
    assert_eq!(cell(&reopened, "SELECT COUNT(*) FROM run_edits"), "1600");
    assert_eq!(
        rows(&reopened, "CHECK TABLE run_edits")[0][3].to_display_string(),
        "OK"
    );
}
