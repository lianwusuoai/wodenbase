use super::*;

struct Fixture {
    engine: StorageQueryEngine,
    session: SessionContext,
    _dir: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir_in(crate::util::file::test_temp_dir()).unwrap();
        let engine = open_test_engine(dir.path());
        Self {
            engine,
            session: SessionContext::default(),
            _dir: dir,
        }
    }

    fn run(&mut self, sql: &str) -> QueryResponse {
        crate::engine::api::with_shared_result_metadata(|| {
            support::execute_materialized(&self.engine, &mut self.session, sql)
        })
        .unwrap_or_else(|error| panic!("{sql}: {error:?}"))
    }

    fn check(&mut self, sql: &str, expected: &[&str]) {
        let actual: Vec<_> = support::result_rows(self.run(sql))
            .iter()
            .map(|row| {
                row.iter()
                    .map(Value::to_display_string)
                    .collect::<Vec<_>>()
                    .join("|")
            })
            .collect();
        assert_eq!(actual, expected, "{sql}");
    }
}

#[test]
fn temporal_decimal_cast_preserves_microseconds_and_sign() {
    let mut f = Fixture::new();
    f.run("CREATE TABLE temporal_values(id INT PRIMARY KEY,d DATETIME(6),t TIME(6))");
    f.run("INSERT INTO temporal_values VALUES(1,'2024-06-30 00:00:00.500000','-00:00:00.500001'),(2,'2024-06-30 12:34:56.123456','838:59:58.999999'),(3,NULL,NULL)");
    f.check(
        "SELECT CAST(d AS DECIMAL(30,6)),CAST(t AS DECIMAL(20,6)) FROM temporal_values ORDER BY id",
        &[
            "20240630000000.500000|-0.500001",
            "20240630123456.123456|8385958.999999",
            "NULL|NULL",
        ],
    );
    f.check(
        "SELECT id FROM temporal_values WHERE CAST(d AS DECIMAL(30,6))=20240630000000.500000",
        &["1"],
    );
    f.check("SELECT CAST(CAST('2024-06-30 00:00:00.500000' AS DATETIME(6)) AS DECIMAL(30,0)),CAST(CAST('-00:00:00.5' AS TIME(6)) AS DECIMAL(10,0))", &["20240630000001|-1"]);
    f.run("SET time_zone='+08:00'");
    f.run("CREATE TABLE timestamp_values(t TIMESTAMP(6))");
    f.run("INSERT INTO timestamp_values VALUES('2024-06-30 00:00:00.123456')");
    f.check(
        "SELECT CAST(t AS DECIMAL(30,6)) FROM timestamp_values",
        &["20240630000000.123456"],
    );
}

#[test]
fn float_decimal_cast_and_assignment_keep_the_widened_value() {
    let mut f = Fixture::new();
    f.run("CREATE TABLE floats(id INT PRIMARY KEY,f FLOAT)");
    f.run("INSERT INTO floats VALUES(1,0.1),(2,-0.1),(3,NULL)");
    f.check(
        "SELECT CAST(f AS DECIMAL(20,10)) FROM floats ORDER BY id",
        &["0.1000000015", "-0.1000000015", "NULL"],
    );
    f.check(
        "SELECT id FROM floats WHERE CAST(f AS DECIMAL(20,10))=0.1000000015",
        &["1"],
    );
    f.run("CREATE TABLE decimal_values(id INT PRIMARY KEY,d DECIMAL(20,10),KEY by_d(d))");
    f.run("INSERT INTO decimal_values SELECT id,f FROM floats");
    f.check(
        "SELECT id,d FROM decimal_values WHERE d=0.1000000015",
        &["1|0.1000000015"],
    );
    f.run("UPDATE decimal_values SET d=(SELECT f FROM floats WHERE id=2) WHERE id=1");
    f.check(
        "SELECT d FROM decimal_values WHERE id=1",
        &["-0.1000000015"],
    );
}

#[test]
fn fractional_date_arithmetic_keeps_numeric_temporal_semantics() {
    let mut f = Fixture::new();
    f.run("CREATE TABLE dates(s VARCHAR(40))");
    f.run("INSERT INTO dates VALUES('2024-06-30 00:00:00.5'),(NULL)");
    for expression in [
        "DATE_ADD(s,INTERVAL 1 MICROSECOND)",
        "DATE_SUB(s,INTERVAL -1 MICROSECOND)",
        "ADDDATE(s,INTERVAL 1 MICROSECOND)",
        "SUBDATE(s,INTERVAL -1 MICROSECOND)",
        "TIMESTAMPADD(MICROSECOND,1,s)",
    ] {
        f.check(
            &format!("SELECT CAST({expression} AS DECIMAL(30,6)) FROM dates ORDER BY s"),
            &["NULL", "20240630000000.500001"],
        );
        f.check(
            &format!("SELECT COUNT(*) FROM dates WHERE {expression}+0=20240630000000.5"),
            &["1"],
        );
    }
    f.check(
        "SELECT CAST(DATE_ADD('2024-06-30 00:00:00.5',INTERVAL 1 MICROSECOND) AS DECIMAL(30,6))",
        &["20240630000000.500001"],
    );
    f.check("SELECT DATE_ADD('2024-06-30 00:00:00.5',INTERVAL 1 MICROSECOND)+0=20240630000000.5,TIMESTAMPADD(MICROSECOND,1,'2024-06-30 00:00:00.5')+0=20240630000000.5", &["1|1"]);
    for expression in [
        "DATE_ADD('2024-06-30 00:00:00.5',INTERVAL 1 MICROSECOND)",
        "TIMESTAMPADD(MICROSECOND,1,'2024-06-30 00:00:00.5')",
    ] {
        f.check(
            &format!("SELECT CAST({expression} AS DECIMAL(30,6)),{expression}+0=20240630000000.5"),
            &["20240630000000.500001|1"],
        );
    }
    f.check("SELECT CONCAT(DATE_ADD('2024-06-30 00:00:00.5',INTERVAL 1 MICROSECOND)),CAST(DATE_ADD('2024-06-30 00:00:00.5',INTERVAL 1 MICROSECOND) AS CHAR)", &["2024-06-30 00:00:00.500001|2024-06-30 00:00:00.500001"]);
    f.run("PREPARE p FROM 'SELECT CAST(DATE_ADD(?,INTERVAL 1 MICROSECOND) AS DECIMAL(30,6))'");
    f.run("SET @s='2024-06-30 00:00:00.5'");
    f.check("EXECUTE p USING @s", &["20240630000000.500001"]);
}

#[test]
fn division_guard_digits_remain_available_at_numeric_boundaries() {
    let mut f = Fixture::new();
    f.check(
        "SELECT CAST(1/3 AS DECIMAL(10,8)),1/3=0.3333,1/3*3",
        &["0.33333333|0|1.0000"],
    );
}

#[test]
fn graph_table_string_seeds_accept_shared_compiled_results() {
    let mut f = Fixture::new();
    for sql in [
        "CREATE GRAPH routes ANY PROPERTY GRAPH",
        "SESSION SET GRAPH routes",
        "INSERT (a:Station {code:'A'}),(b:Station {code:'B'}),(a)-[:LINK]->(b)",
        "CREATE TABLE requests(pos INT PRIMARY KEY,station VARCHAR(10))",
        "INSERT INTO requests VALUES(1,'A'),(2,'B')",
    ] {
        f.run(sql);
    }
    for seed in [
        "SELECT pos,station FROM requests WHERE pos=1",
        "SELECT pos,station FROM requests ORDER BY pos LIMIT 1",
        "SELECT station FROM requests WHERE pos=1",
    ] {
        for _ in 0..3 {
            f.run(seed);
        }
        for suffix in ["", " ORDER BY destination", " ORDER BY destination LIMIT 1"] {
            let sql = format!("SELECT destination FROM GRAPH_TABLE(routes FOR s IN TABLE ({seed}) MATCH (:Station {{code:s.station}})-[:LINK]->(n:Station) COLUMNS(CAST(n.code AS STRING) AS destination)) g{suffix}");
            for _ in 0..3 {
                f.check(&sql, &["B"]);
            }
        }
    }
}

#[test]
fn explicit_charsets_pad_each_char_argument_to_its_code_unit() {
    let mut f = Fixture::new();
    f.check("SELECT CHAR(65 USING utf16),CHAR(256,65 USING utf16),CHAR(0x00410042 USING utf16),CHAR(65 USING utf32),CHAR(0x1F600 USING utf32),CHAR(0xD83DDE00 USING utf16),HEX(CHAR(0 USING utf16)),CHAR(NULL,65 USING utf16),CHAR(0xD800 USING utf16) IS NULL", &["A|ĀA|AB|A|😀|😀|0000|A|1"]);
    f.run("CREATE TABLE chars(n INT)");
    f.run("INSERT INTO chars VALUES(65),(66),(NULL)");
    f.check(
        "SELECT CHAR(n,67 USING utf16),CHAR(n USING utf32) FROM chars ORDER BY n",
        &["C|", "AC|A", "BC|B"],
    );
    f.run("PREPARE chars FROM 'SELECT CHAR(?,65 USING utf16)'");
    f.run("SET @n=256");
    f.check("EXECUTE chars USING @n", &["ĀA"]);
}

#[test]
fn year_zero_week_numbers_use_the_mysql_calendar_on_every_path() {
    let mut f = Fixture::new();
    for expression in ["'0000-01-01'", "d"] {
        if expression == "d" {
            f.run("CREATE TABLE week_dates(d DATE)");
            f.run("INSERT INTO week_dates VALUES('0000-01-01')");
        }
        let from = if expression == "d" {
            " FROM week_dates"
        } else {
            ""
        };
        f.check(&format!("SELECT YEARWEEK({expression}),WEEK({expression},0),WEEK({expression},1),YEARWEEK({expression},1){from}"), &["1|1|0|4294967248"]);
    }
    f.check("SELECT YEARWEEK('0000-12-31'),YEARWEEK('0001-01-01'),YEARWEEK('2000-01-01'),YEARWEEK('2024-12-31',3)", &["53|53|199952|202501"]);
}

#[test]
fn column_identifiers_reject_empty_names_without_catalog_side_effects() {
    let mut f = Fixture::new();
    f.run("CREATE TABLE named_columns(id INT)");
    for sql in [
        "CREATE TABLE empty_name(`` INT)",
        "CREATE TABLE empty_ctas AS SELECT 1 AS ``",
        "ALTER TABLE named_columns ADD COLUMN `` INT",
        "ALTER TABLE named_columns CHANGE id `` INT",
        "ALTER TABLE named_columns RENAME COLUMN id TO ``",
    ] {
        let error = support::execute_materialized(&f.engine, &mut f.session, sql).unwrap_err();
        assert_eq!(error.code(), 1166, "{sql}: {error}");
    }
    f.run("INSERT INTO named_columns VALUES(1)");
    f.check("SELECT id FROM named_columns", &["1"]);
}

#[test]
fn restore_rejects_unsupported_quoted_dots_before_mutating_entry() {
    let mut f = Fixture::new();
    f.run("CREATE TABLE restore_source(id INT PRIMARY KEY)");
    f.run("INSERT INTO restore_source VALUES(1)");
    f.run("DROP TABLE restore_source");
    let entry = f
        .engine
        .db
        .recyclebin_entries()
        .unwrap()
        .pop()
        .unwrap()
        .name();
    let result = support::execute_materialized(
        &f.engine,
        &mut f.session,
        &format!("RESTORE TABLE {entry} TO `target.with.dot`"),
    );
    assert_eq!(result.unwrap_err().code(), 1064);
    assert_eq!(f.engine.db.recyclebin_entries().unwrap().len(), 1);
    f.run(&format!("RESTORE TABLE {entry} TO supported_target"));
    f.check("SELECT id FROM supported_target", &["1"]);
}

fn persistent_audit_config() -> crate::storage::StorageConfig {
    let mut config = memory_test_storage_config();
    config.durability = crate::storage::DurabilityMode::Strict;
    config
}

fn open_persistent_audit_engine(path: &std::path::Path) -> StorageQueryEngine {
    StorageQueryEngine::open_with_storage_config_without_background_workers(
        path,
        persistent_audit_config(),
    )
    .unwrap()
}

#[test]
fn affected_expression_schemas_reopen_without_format_markers() {
    for (sql, insert) in [
        ("CREATE TABLE t(f FLOAT,KEY ix ((CAST(f AS DECIMAL(20,10)))))", "INSERT INTO t VALUES(0.1)"),
        ("CREATE TABLE t(f FLOAT,g DECIMAL(20,10) GENERATED ALWAYS AS(CAST(f AS DECIMAL(20,10))) STORED)", "INSERT INTO t(f) VALUES(0.1)"),
        ("CREATE TABLE t(f FLOAT,g DECIMAL(20,10) GENERATED ALWAYS AS(f) STORED)", "INSERT INTO t(f) VALUES(0.1)"),
        ("CREATE TABLE t(f FLOAT,CHECK(CAST(f AS DECIMAL(20,10))>0))", "INSERT INTO t VALUES(0.1)"),
        ("CREATE TABLE t(n INT,g VARCHAR(20) GENERATED ALWAYS AS(CHAR(n USING utf16)) STORED)", "INSERT INTO t(n) VALUES(65)"),
        ("CREATE TABLE t(d DATE,g INT GENERATED ALWAYS AS(YEARWEEK(d)) STORED)", "INSERT INTO t(d) VALUES('2024-01-01')"),
    ] {
        let dir = tempfile::tempdir_in(crate::util::file::test_temp_dir()).unwrap();
        let engine = open_persistent_audit_engine(dir.path());
        engine.execute(sql).unwrap();
        engine.execute(insert).unwrap();
        engine.shutdown().unwrap();
        drop(engine);
        for _ in 0..2 {
            let engine = open_persistent_audit_engine(dir.path());
            assert_eq!(support::result_rows(engine.execute("SELECT * FROM t").unwrap()).len(), 1);
            engine.shutdown().unwrap();
            assert!(!dir.path().join("system/wal-durability.v1").exists());
        }
    }
}

#[test]
fn new_functional_keys_survive_restart_without_upgrade_marker() {
    let dir = tempfile::tempdir_in(crate::util::file::test_temp_dir()).unwrap();
    let engine = open_persistent_audit_engine(dir.path());
    engine
        .execute("CREATE TABLE t(id INT PRIMARY KEY,f FLOAT,KEY(f))")
        .unwrap();
    engine.execute("INSERT INTO t VALUES(1,0.1)").unwrap();
    engine.shutdown().unwrap();
    drop(engine);
    let engine = open_persistent_audit_engine(dir.path());
    engine
        .execute("CREATE INDEX by_cast ON t((CAST(f AS DECIMAL(20,10))))")
        .unwrap();
    engine.shutdown().unwrap();
    drop(engine);
    let engine = open_persistent_audit_engine(dir.path());
    assert_eq!(support::result_rows(engine.execute("SELECT id FROM t FORCE INDEX(by_cast) WHERE CAST(f AS DECIMAL(20,10))=0.1000000015").unwrap()), vec![vec![Value::Int(1)]]);
}
