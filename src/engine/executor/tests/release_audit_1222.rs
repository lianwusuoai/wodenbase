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
        support::execute_materialized(&self.engine, &mut self.session, sql)
            .unwrap_or_else(|e| panic!("{sql}: {e:?}"))
    }
    fn check(&mut self, sql: &str, expected: &[&str]) {
        let actual: Vec<_> = support::result_rows(self.run(sql))
            .iter()
            .map(|r| {
                r.iter()
                    .map(Value::to_display_string)
                    .collect::<Vec<_>>()
                    .join("|")
            })
            .collect();
        assert_eq!(actual, expected, "{sql}");
    }
    fn fails(&mut self, sql: &str) {
        assert!(
            support::execute_materialized(&self.engine, &mut self.session, sql).is_err(),
            "{sql}"
        );
    }
}
#[test]
fn select_all_preserves_duplicates() {
    let mut f = Fixture::new();
    f.run("CREATE TABLE t(a INT)");
    f.run("INSERT INTO t VALUES(10),(10),(20)");
    for sql in [
        "SELECT ALL a FROM t ORDER BY a",
        "SELECT * FROM (SELECT ALL a FROM t) d ORDER BY a",
    ] {
        f.check(sql, &["10", "10", "20"]);
    }
    f.run("CREATE VIEW v AS SELECT ALL a FROM t");
    f.check("SELECT * FROM v ORDER BY a", &["10", "10", "20"]);
}
#[test]
fn ctes_shadow_system_relations() {
    let mut f = Fixture::new();
    for (db, name) in [
        ("mysql", "user"),
        ("mysql", "c"),
        ("performance_schema", "threads"),
        ("information_schema", "c"),
        ("sys", "version"),
    ] {
        f.run(&format!("USE {db}"));
        f.check(
            &format!("WITH {name} AS (SELECT 1 AS a) SELECT * FROM {name}"),
            &["1"],
        );
        f.check(
            &format!("WITH {name} AS (SELECT 1 AS a) SELECT * FROM (SELECT * FROM {name}) d"),
            &["1"],
        );
    }
}
#[test]
fn derived_join_size_limits_resolve_relations() {
    let mut f = Fixture::new();
    f.run("CREATE TABLE t(a INT)");
    f.run("INSERT INTO t VALUES(1),(2)");
    f.run("SET sql_big_selects=OFF");
    for sql in [
        "SELECT t.a FROM t JOIN (SELECT a FROM t) d ON t.a=d.a ORDER BY t.a",
        "WITH q AS (SELECT a FROM t) SELECT t.a FROM t JOIN q ON t.a=q.a ORDER BY t.a",
    ] {
        f.check(sql, &["1", "2"]);
    }
    f.run("SET max_join_size=1");
    f.fails("SELECT * FROM (SELECT a FROM t LIMIT 2) d");
}
#[test]
fn strict_temporal_expressions_are_atomic() {
    let mut f = Fixture::new();
    f.run("SET sql_mode='STRICT_TRANS_TABLES'");
    f.run("CREATE TABLE t(id INT PRIMARY KEY,s VARCHAR(40),d DATE)");
    f.run("INSERT INTO t VALUES(1,'2026-01-02','2026-05-06'),(2,'invalid','2026-05-06')");
    for expr in ["CAST(s AS DATE)", "DATE(s)", "STR_TO_DATE(s,'%Y-%m-%d')"] {
        f.fails(&format!("UPDATE t SET d={expr}"));
        f.check("SELECT d FROM t ORDER BY id", &["2026-05-06", "2026-05-06"]);
    }
    f.fails("INSERT INTO t VALUES(3,NULL,CAST('invalid' AS DATE))");
    f.check("SELECT COUNT(*) FROM t", &["2"]);
    f.run("CREATE TABLE sink(d DATE)");
    f.fails("INSERT INTO sink SELECT CAST(s AS DATE) FROM t ORDER BY id");
    f.check("SELECT COUNT(*) FROM sink", &["0"]);
    f.run("CREATE TABLE generated(s VARCHAR(40),d DATE GENERATED ALWAYS AS (DATE(s)) STORED)");
    f.fails("INSERT INTO generated(s) VALUES('invalid')");
    f.check("SELECT COUNT(*) FROM generated", &["0"]);
    f.check("SELECT DATE('invalid')", &["NULL"]);
}
#[test]
fn strict_year_and_empty_decimal_rejected() {
    let mut f = Fixture::new();
    f.run("SET sql_mode='STRICT_TRANS_TABLES'");
    f.run("CREATE TABLE y(y YEAR)");
    f.run("CREATE TABLE d(d DECIMAL(10,2))");
    f.fails("INSERT INTO y VALUES('2026-01-05 10:20:30')");
    for value in ["''", "' '"] {
        f.fails(&format!("INSERT INTO d VALUES({value})"));
    }
    f.check("SELECT COUNT(*) FROM y", &["0"]);
    f.check("SELECT COUNT(*) FROM d", &["0"]);
    f.run("INSERT INTO y VALUES(2026),(NULL)");
    f.run("INSERT INTO d VALUES('0'),(NULL)");
}
#[test]
fn series_views_have_queryable_columns() {
    let mut f = Fixture::new();
    f.run("CREATE VIEW v AS SELECT * FROM generate_series(1,3)");
    f.check("SELECT * FROM v", &["1", "2", "3"]);
}
#[test]
fn literal_view_columns_keep_names() {
    let mut f = Fixture::new();
    f.run("CREATE VIEW v AS SELECT 1,2");
    f.check("SELECT `1`,`2` FROM v", &["1|2"]);
}
#[test]
fn wide_joins_reject_excess_sources_before_planning() {
    for n in [129, 185, 256] {
        let sql = format!(
            "SELECT a0.id FROM {}",
            (0..n)
                .map(|i| format!("(SELECT 1 AS id) a{i}"))
                .collect::<Vec<_>>()
                .join(" JOIN ")
        );
        assert!(crate::parser::parse_statement(&sql).is_err(), "{n}");
    }
    for n in [127, 128] {
        let sql = format!(
            "SELECT 1 FROM {}",
            (0..n)
                .map(|i| format!("t a{i}"))
                .collect::<Vec<_>>()
                .join(" JOIN ")
        );
        assert!(crate::parser::parse_statement(&sql).is_ok());
    }
}
#[test]
#[cfg(unix)]
fn new_data_directory_is_private() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir_in(crate::util::file::test_temp_dir()).unwrap();
    let path = dir.path().join("new-data");
    let _engine = open_test_engine(&path);
    assert_eq!(
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777,
        0o700
    );
}
#[test]
fn binary_parse_cache_does_not_supply_text_literal_templates() {
    let mut f = Fixture::new();
    let parsed = QueryEngine::prepare_cached(&f.engine, &mut f.session, "SELECT ?", 1).unwrap();
    crate::engine::params::with_params_slice(&[Value::Int(5)], || {
        QueryEngine::execute_prepared_statement(
            &f.engine,
            &mut f.session,
            "SELECT ?",
            (*parsed).clone(),
        )
        .unwrap()
        .unwrap()
        .materialize()
        .unwrap();
    });
    for sql in ["SELECT 1", "SELECT 2"] {
        let QueryResponse::ResultSet(result) = f.run(sql) else {
            panic!()
        };
        assert_eq!(result.columns[0].name, sql.strip_prefix("SELECT ").unwrap());
    }
}
#[test]
fn admitted_commit_survives_ordinary_storage_memory_pressure() {
    std::env::set_var("WB_WAL_TXN_BUFFER", "1");
    let dir = tempfile::tempdir_in(crate::util::file::test_temp_dir()).unwrap();
    let engine = open_relaxed_test_engine(dir.path());
    let mut f = Fixture {
        engine,
        session: SessionContext::default(),
        _dir: dir,
    };
    f.run("CREATE TABLE t(a INT PRIMARY KEY, s VARCHAR(10000))");
    f.run("BEGIN");
    f.run("INSERT INTO t VALUES(1,REPEAT('x',8000))");
    let committed = mem_budget::with_test_ordinary_storage_pressure(|| {
        assert!(mem_budget::ControlledMemoryCharge::try_new(
            mem_budget::ControlledMemoryCategory::StorageScratch,
            140
        )
        .is_err());
        let result = support::execute_materialized(&f.engine, &mut f.session, "COMMIT");
        f.engine.db_handle().ensure_operational().unwrap();
        if let Err(error) = &result {
            assert!(error.is(crate::error::catalog::ER_OUTOFMEMORY));
        }
        result.is_ok()
    });
    // A refused pre-decision allocation can be retried or rolled back safely.
    f.run("ROLLBACK");
    f.run("INSERT INTO t VALUES(2,'still operational')");
    let path = f._dir.path().to_path_buf();
    f.engine.shutdown().unwrap();
    drop(f.engine);
    let engine = open_relaxed_test_engine(&path);
    let mut session = SessionContext::default();
    let rows = support::result_rows(
        support::execute_materialized(&engine, &mut session, "SELECT a FROM t ORDER BY a").unwrap(),
    );
    assert_eq!(rows.last(), Some(&vec![Value::Int(2)]));
    assert_eq!(rows.len(), if committed { 2 } else { 1 });
    if committed {
        assert_eq!(rows[0], vec![Value::Int(1)]);
    }
}
#[test]
fn tuple_membership_preserves_nulls_collations_and_numeric_domains() {
    let mut f = Fixture::new();
    f.run("CREATE TABLE rhs(a INT,b VARCHAR(20) COLLATE utf8mb4_general_ci)");
    f.run("INSERT INTO rhs VALUES(1,'Alpha'),(2,NULL),(NULL,'Beta'),(3,'Gamma')");
    for syntax in ["IN", "= ANY"] {
        for (left, expected) in [
            ("(1,'alpha')", "1"),
            ("(2,'x')", "NULL"),
            ("(4,'x')", "0"),
            ("(NULL,'Beta')", "NULL"),
            ("(NULL,'x')", "NULL"),
        ] {
            f.check(
                &format!("SELECT {left} {syntax} (SELECT a,b FROM rhs)"),
                &[expected],
            );
        }
    }
    f.run("CREATE TABLE nums(a DECIMAL(30,3),b BIGINT UNSIGNED)");
    f.run("INSERT INTO nums VALUES(9007199254740993.125,18446744073709551615),(2,3),(NULL,4)");
    f.check(
        "SELECT (9007199254740993.125,18446744073709551615) IN (SELECT a,b FROM nums)",
        &["1"],
    );
    f.check(
        "SELECT (9007199254740993.126,18446744073709551615) IN (SELECT a,b FROM nums)",
        &["0"],
    );
    f.check(
        "SELECT a FROM nums n WHERE (a,b) IN (SELECT a,b FROM nums r WHERE r.b=n.b) ORDER BY a",
        &["2.000", "9007199254740993.125"],
    );
}

#[test]
fn legacy_qualified_series_view_body_remains_queryable() {
    let mut f = Fixture::new();
    let sql = "SELECT generate_series.generate_series FROM generate_series(1,3)";
    let Statement::Select(mut select) = crate::parser::parse_statement(sql).unwrap() else {
        panic!()
    };
    select.from[0].name = "test.generate_series".to_string();
    select.table = Some("test.generate_series".to_string());
    let response = QueryEngine::execute_prepared_statement(
        &f.engine,
        &mut f.session,
        sql,
        Statement::Select(select),
    )
    .unwrap()
    .unwrap()
    .materialize()
    .unwrap();
    assert_eq!(
        support::result_rows(response),
        vec![
            vec![Value::Int(1)],
            vec![Value::Int(2)],
            vec![Value::Int(3)]
        ]
    );
}
