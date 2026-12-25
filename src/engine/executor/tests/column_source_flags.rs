//! Verify that catalog-derived column attributes (NOT_NULL / PRI_KEY /
//! UNSIGNED / ENUM_FLAG / SET_FLAG / AUTO_INCREMENT / declared length)
//! reach the wire `Column.source` on a `SELECT *` round-trip.
//!
//! Path: `CREATE TABLE` → `TableSchema::wire_column_source` →
//! `ColMeta.source` → `empty_result_columns` → `ResultSet.columns[i].source`.

use super::*;

fn columns_of(engine: &StorageQueryEngine, sql: &str) -> Vec<crate::types::Column> {
    match engine.execute(sql).unwrap() {
        QueryResponse::ResultSet(rs) => rs.columns,
        other => panic!("expected ResultSet, got {other:?}"),
    }
}

#[test]
fn select_star_carries_not_null_and_pri_key_flags() {
    use crate::mysql::protocol::{NOT_NULL_FLAG, PRI_KEY_FLAG};
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    engine
        .execute("CREATE TABLE t (id INT PRIMARY KEY, name VARCHAR(20) NOT NULL, opt INT)")
        .unwrap();
    engine.execute("INSERT INTO t VALUES (1, 'a', 10)").unwrap();
    let cols = columns_of(&engine, "SELECT * FROM t");
    let by_name: std::collections::HashMap<&str, u16> = cols
        .iter()
        .map(|c| (c.name.as_str(), c.source.flags))
        .collect();
    let id_flags = *by_name.get("id").expect("id column missing");
    assert!(
        id_flags & PRI_KEY_FLAG != 0,
        "PRI_KEY_FLAG missing on id (flags={:#x})",
        id_flags
    );
    assert!(
        id_flags & NOT_NULL_FLAG != 0,
        "NOT_NULL_FLAG missing on id (flags={:#x})",
        id_flags
    );
    let name_flags = *by_name.get("name").expect("name column missing");
    assert!(
        name_flags & NOT_NULL_FLAG != 0,
        "NOT_NULL_FLAG missing on name"
    );
    assert!(
        name_flags & PRI_KEY_FLAG == 0,
        "name must not be marked PRI_KEY"
    );
    let opt_flags = *by_name.get("opt").expect("opt column missing");
    assert!(
        opt_flags & NOT_NULL_FLAG == 0,
        "nullable opt must not carry NOT_NULL_FLAG"
    );
}

#[test]
fn select_star_carries_unsigned_and_auto_increment() {
    use crate::mysql::protocol::{AUTO_INCREMENT_FLAG, UNSIGNED_FLAG};
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    engine
        .execute("CREATE TABLE t (id BIGINT UNSIGNED AUTO_INCREMENT PRIMARY KEY)")
        .unwrap();
    let cols = columns_of(&engine, "SELECT * FROM t");
    assert_eq!(cols.len(), 1);
    let f = cols[0].source.flags;
    assert!(f & UNSIGNED_FLAG != 0, "UNSIGNED_FLAG missing (f={:#x})", f);
    assert!(
        f & AUTO_INCREMENT_FLAG != 0,
        "AUTO_INCREMENT_FLAG missing (f={:#x})",
        f
    );
}

#[test]
fn select_star_carries_enum_and_set_flag() {
    use crate::mysql::protocol::{ENUM_FLAG, SET_FLAG};
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    engine
        .execute(
            "CREATE TABLE t (\
              priority ENUM('low','medium','high') NOT NULL DEFAULT 'low', \
              perms SET('r','w','x') NOT NULL DEFAULT 'r')",
        )
        .unwrap();
    let cols = columns_of(&engine, "SELECT * FROM t");
    let by_name: std::collections::HashMap<&str, u16> = cols
        .iter()
        .map(|c| (c.name.as_str(), c.source.flags))
        .collect();
    let p = *by_name.get("priority").unwrap();
    assert!(p & ENUM_FLAG != 0, "ENUM_FLAG missing on enum (f={:#x})", p);
    let s = *by_name.get("perms").unwrap();
    assert!(s & SET_FLAG != 0, "SET_FLAG missing on set (f={:#x})", s);
}

#[test]
fn select_star_carries_declared_string_length_in_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    engine
        .execute("CREATE TABLE t (a VARCHAR(50), b CHAR(8), c VARCHAR(255))")
        .unwrap();
    let cols = columns_of(&engine, "SELECT * FROM t");
    let by_name: std::collections::HashMap<&str, Option<u32>> = cols
        .iter()
        .map(|c| (c.name.as_str(), c.source.length))
        .collect();
    assert_eq!(by_name.get("a").copied().flatten(), Some(200));
    assert_eq!(by_name.get("b").copied().flatten(), Some(32));
    assert_eq!(by_name.get("c").copied().flatten(), Some(1020));
}

#[test]
fn select_star_carries_org_table_and_org_name() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    engine
        .execute("CREATE TABLE customers (id INT PRIMARY KEY, name VARCHAR(20))")
        .unwrap();
    let cols = columns_of(&engine, "SELECT id AS pk, name FROM customers");
    let by_name: std::collections::HashMap<&str, (&str, &str)> = cols
        .iter()
        .map(|c| {
            (
                c.name.as_str(),
                (c.source.org_table.as_str(), c.source.org_name.as_str()),
            )
        })
        .collect();
    // `pk` is an alias for `id`; org_name should still be the real catalog
    // identifier `id`. JDBC's `getColumnName` reads org_name; `getColumnLabel`
    // reads the alias.
    assert_eq!(
        by_name.get("pk").copied(),
        Some(("customers", "id")),
        "aliased column must keep org_table/org_name pointing at the real catalog row"
    );
    assert_eq!(by_name.get("name").copied(), Some(("customers", "name")));
}

// Compare the actual two-byte ColumnDefinition41 flags. libmysqlclient adds
// NUM_FLAG to its decoded field descriptors, hiding an extra wire bit.
fn packet_flags(columns: &[crate::types::Column]) -> Vec<u16> {
    columns
        .iter()
        .map(|column| {
            let bytes = crate::mysql::protocol::column_definition_packet_full(
                &column.name,
                column.column_type,
                &column.source,
            );
            let tail = &bytes[bytes.len() - 12..];
            u16::from_le_bytes([tail[7], tail[8]])
        })
        .collect()
}

#[test]
fn mysql_field_flags_cover_key_members_and_rebind_after_ddl() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    engine
        .execute(
            "CREATE TABLE measurements (
        id INT AUTO_INCREMENT PRIMARY KEY, series VARCHAR(40), seq INT,
        category INT, other_id BIGINT UNSIGNED, label VARCHAR(16),
        UNIQUE KEY pair_key(series,seq), KEY another(series), KEY mixed(category,seq) INVISIBLE,
        UNIQUE KEY standalone(other_id), INDEX by_label((LOWER(label))))",
        )
        .unwrap();
    let sql = "SELECT m.id AS pk,m.series,m.seq,m.category,m.other_id,m.label FROM measurements m";
    let mut session = SessionContext::default();
    let mut check = |expected: &[u16]| {
        let metadata = engine
            .describe_prepared_statement(&mut session, sql)
            .unwrap();
        assert_eq!(packet_flags(&metadata), expected);
        assert_eq!(packet_flags(&columns_of(&engine, sql)), expected);
    };
    // MySQL 8.0.46: both key positions have PART_KEY (0x4000), only
    // the first carries MULTIPLE_KEY, and expression inputs are not keys.
    check(&[0x4203, 0x4008, 0x4000, 0x4008, 0x4024, 0]);
    engine
        .execute("ALTER TABLE measurements DROP INDEX pair_key")
        .unwrap();
    check(&[0x4203, 0x4008, 0x4000, 0x4008, 0x4024, 0]);
    engine
        .execute("ALTER TABLE measurements DROP INDEX mixed")
        .unwrap();
    check(&[0x4203, 0x4008, 0, 0, 0x4024, 0]);
}

#[test]
fn mysql_field_flags_distinguish_catalog_domains_and_expressions() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    engine
        .execute(
            "CREATE TABLE domains (
        a TINYINT, b SMALLINT, c MEDIUMINT, d INT, e BIGINT, f FLOAT, g DOUBLE,
        h DECIMAL(10,2), i INT UNSIGNED, j BIT(3), k YEAR, l VARBINARY(12),
        m DATE, n TIME(3), o DATETIME(6), p TIMESTAMP NULL,
        q TIMESTAMP(3) NULL DEFAULT CURRENT_TIMESTAMP(3),
        r TIMESTAMP NULL ON UPDATE CURRENT_TIMESTAMP, s DATETIME NULL ON UPDATE CURRENT_TIMESTAMP)",
        )
        .unwrap();
    let expected = [
        0, 0, 0, 0, 0, 0, 0, 0, 0x20, 0x20, 0x60, 0x80, 0x80, 0x80, 0x80, 0x80, 0x480, 0x2480, 0x80,
    ];
    let sql = "SELECT * FROM domains";
    let mut session = SessionContext::default();
    assert_eq!(
        packet_flags(
            &engine
                .describe_prepared_statement(&mut session, sql)
                .unwrap()
        ),
        expected
    );
    assert_eq!(packet_flags(&columns_of(&engine, sql)), expected);
    engine
        .execute("INSERT INTO domains(a,i) VALUES(7,42)")
        .unwrap();
    assert_eq!(packet_flags(&columns_of(&engine, sql)), expected);
    assert_eq!(
        packet_flags(&columns_of(&engine, "SELECT MIN(a), MAX(i) FROM domains")),
        [0x80, 0xa0]
    );
}

#[test]
fn mysql_field_flags_preserve_origins_only_across_merged_projections() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    engine.execute("CREATE TABLE coords (x INT NOT NULL,y INT NOT NULL,z INT, PRIMARY KEY (x,y), KEY secondary (z,y))").unwrap();
    engine.execute("INSERT INTO coords VALUES (1,2,3)").unwrap();
    let keys = [0x5003, 0x5003, 0x4008];
    for (sql, expected) in [
        ("SELECT x,y,z FROM coords", keys),
        ("SELECT t.* FROM (SELECT x,y,z FROM coords) t", keys),
        (
            "SELECT t.* FROM (SELECT x,y,z FROM coords LIMIT 1) t",
            [0x1001, 0x1001, 0],
        ),
        (
            "SELECT r.x,r.y,r.z FROM coords l LEFT JOIN coords r ON l.x=r.y",
            [0x5002, 0x5002, 0x4008],
        ),
    ] {
        assert_eq!(packet_flags(&columns_of(&engine, sql)), expected, "{sql}");
    }
    assert_eq!(
        packet_flags(&columns_of(&engine, "SELECT MAX(x), MIN(z) FROM coords")),
        [0x80, 0x80]
    );
}

#[test]
fn mysql_field_flags_distinguish_temporal_extrema_from_materialized_fields() {
    use crate::mysql::protocol::column_definition_packet_full_with_fallback;
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    engine.execute("CREATE TABLE samples (d DATE, dt DATETIME(3), ts TIMESTAMP(6) NULL, t TIME(5), y YEAR, z INT UNSIGNED ZEROFILL)").unwrap();
    engine
        .execute("INSERT INTO samples VALUES (NULL,NULL,NULL,NULL,NULL,NULL)")
        .unwrap();
    let sql = "SELECT MIN(d),MAX(dt),MAX(ts),MIN(t),MIN(y),MAX(z) FROM samples";
    let mut session = SessionContext::default();
    for columns in [
        engine
            .describe_prepared_statement(&mut session, sql)
            .unwrap(),
        columns_of(&engine, sql),
    ] {
        assert_eq!(packet_flags(&columns), [0, 0, 0, 0, 0xa0, 0xa0]);
        for (fallback, charset, width) in [(255, 255, 4), (8, 8, 1), (63, 63, 1), (0, 8, 1)] {
            for (column, length) in columns.iter().zip([10, 23, 26, 16]) {
                let packet = column_definition_packet_full_with_fallback(
                    &column.name,
                    column.column_type,
                    &column.source,
                    fallback,
                );
                let tail = &packet[packet.len() - 12..];
                assert_eq!(u16::from_le_bytes(tail[0..2].try_into().unwrap()), charset);
                assert_eq!(
                    u32::from_le_bytes(tail[2..6].try_into().unwrap()),
                    length * width
                );
                assert_eq!(u16::from_le_bytes(tail[7..9].try_into().unwrap()), 0);
            }
        }
    }
    let derived = format!("SELECT * FROM ({sql}) a");
    assert_eq!(
        packet_flags(&columns_of(&engine, &derived)),
        [0x80, 0x80, 0x80, 0x80, 0x60, 0x60]
    );
}
