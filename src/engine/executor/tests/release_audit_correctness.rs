use super::support::{query_one_row, result_rows};
use super::*;

fn temp_dir() -> tempfile::TempDir {
    tempfile::tempdir_in(crate::util::file::test_temp_dir()).unwrap()
}

#[test]
fn release_audit_float_div_preserves_promoted_operands() {
    let dir = temp_dir();
    let engine = open_test_engine(dir.path());
    for (n, divisor, expected) in [
        ("-2147483648", "3", -715827882),
        ("2147483647", "3", 715827882),
        ("1e18", "3", 333333328102249800),
        ("-2147483648", "-3", 715827882),
        ("16777217", "3", 5592405),
        ("0", "3", 0),
    ] {
        assert_eq!(
            query_one_row(&engine, &format!("SELECT CAST({n} AS FLOAT) DIV {divisor}")),
            vec![Value::Int(expected)]
        );
    }
    assert_eq!(
        query_one_row(&engine, "SELECT 2147483620 DIV CAST(2147483648 AS FLOAT)"),
        vec![Value::Int(0)]
    );
    engine
        .execute("CREATE TABLE fd(id INT PRIMARY KEY, f FLOAT)")
        .unwrap();
    engine
        .execute("INSERT INTO fd VALUES (1,-2147483648),(2,2147483647),(3,NULL)")
        .unwrap();
    for mode in ["auto", "off", "on"] {
        let _mode = crate::util::env::scoped_vars(&[("WB_VECTORIZED", Some(mode))]);
        let rows = result_rows(
            engine
                .execute("SELECT f DIV 3, f DIV -3 FROM fd ORDER BY id")
                .unwrap(),
        );
        assert_eq!(
            rows,
            vec![
                vec![Value::Int(-715827882), Value::Int(715827882)],
                vec![Value::Int(715827882), Value::Int(-715827882)],
                vec![Value::Null, Value::Null]
            ]
        );
    }
    let mut session = SessionContext::default();
    engine
        .execute_with_session(
            &mut session,
            "PREPARE fd_ps FROM 'SELECT f DIV ? FROM fd ORDER BY id'",
        )
        .unwrap();
    engine
        .execute_with_session(&mut session, "SET @d=3")
        .unwrap();
    assert_eq!(
        result_rows(
            engine
                .execute_with_session(&mut session, "EXECUTE fd_ps USING @d")
                .unwrap()
        ),
        vec![
            vec![Value::Int(-715827882)],
            vec![Value::Int(715827882)],
            vec![Value::Null]
        ]
    );
    assert_eq!(
        result_rows(
            engine
                .execute_with_session(
                    &mut session,
                    "SELECT CAST(1 AS FLOAT) DIV 0, NULL DIV CAST(3 AS FLOAT)"
                )
                .unwrap()
        ),
        vec![vec![Value::Null, Value::Null]]
    );
    let warnings = result_rows(
        engine
            .execute_with_session(&mut session, "SHOW WARNINGS")
            .unwrap(),
    );
    assert_eq!(warnings.len(), 1);
    assert_eq!(warnings[0][1], Value::Int(1365));
}

#[test]
fn release_audit_strict_rejects_nosync_startup_and_runtime() {
    let dir = temp_dir();
    let mut config = memory_test_storage_config();
    config.durability = crate::storage::DurabilityMode::Strict;
    {
        let _env = crate::util::env::scoped_vars(&[("WB_WAL_SYNC_METHOD", Some("nosync"))]);
        let result = Database::open_with_config(dir.path().join("rejected"), config.clone());
        assert!(result.is_err(), "strict startup must reject nosync");
        let err = result.err().unwrap();
        assert!(
            err.message().contains("nosync") && err.message().contains("strict"),
            "{err:?}"
        );
    }
    let _env = crate::util::env::scoped_vars(&[("WB_WAL_SYNC_METHOD", Some("fsync"))]);
    let engine = StorageQueryEngine::open_with_storage_config_without_background_workers(
        dir.path().join("strict"),
        config,
    )
    .unwrap();
    let mut session = SessionContext::default();
    let err = engine
        .execute_with_session(&mut session, "SET GLOBAL wb_wal_sync_method='nosync'")
        .unwrap_err();
    assert_eq!(err.code(), 1231);
    assert_eq!(
        query_one_row(&engine, "SELECT @@GLOBAL.wb_wal_sync_method"),
        vec![Value::String("fsync".into())]
    );
    engine
        .execute("CREATE TABLE durable(id INT PRIMARY KEY)")
        .unwrap();
    engine.execute("INSERT INTO durable VALUES(1)").unwrap();
    drop(engine);
    let engine = StorageQueryEngine::open_with_storage_config_without_background_workers(
        dir.path().join("strict"),
        {
            let mut c = memory_test_storage_config();
            c.durability = crate::storage::DurabilityMode::Strict;
            c
        },
    )
    .unwrap();
    assert_eq!(
        query_one_row(&engine, "SELECT COUNT(*) FROM durable"),
        vec![Value::Int(1)]
    );
}

#[test]
fn release_audit_date_character_input_requires_complete_fields() {
    let dir = temp_dir();
    let engine = open_test_engine(dir.path());
    let mut s = SessionContext::default();
    engine
        .execute_with_session(
            &mut s,
            "SET sql_mode='STRICT_TRANS_TABLES,NO_ZERO_DATE,NO_ZERO_IN_DATE'",
        )
        .unwrap();
    engine
        .execute("CREATE TABLE dc(id INT PRIMARY KEY,d DATE)")
        .unwrap();
    for input in [
        "'127'",
        "'101'",
        "'123'",
        "'12'",
        "'1'",
        "' 127 '",
        "'+127'",
        "'127.0'",
        "CAST('127' AS BINARY)",
        "CONCAT('1','27')",
    ] {
        let err = engine
            .execute_with_session(&mut s, &format!("INSERT INTO dc VALUES(1,{input})"))
            .unwrap_err();
        assert_eq!(err.code(), 1292, "{input}: {err:?}");
    }
    assert_eq!(
        query_one_row(&engine, "SELECT COUNT(*) FROM dc"),
        vec![Value::Int(0)]
    );
    engine
        .execute_with_session(
            &mut s,
            "INSERT INTO dc VALUES(1,127),(2,'000127'),(3,'20240101'),(4,'240101'),(5,NULL)",
        )
        .unwrap();
    assert_eq!(
        query_one_row(&engine, "SELECT CAST(d AS CHAR) FROM dc WHERE id=1"),
        vec![Value::String("2000-01-27".into())]
    );
    engine
        .execute_with_session(&mut s, "INSERT INTO dc VALUES(8,'00127')")
        .unwrap();
    assert_eq!(
        query_one_row(&engine, "SELECT CAST(d AS CHAR) FROM dc WHERE id=8"),
        vec![Value::String("2000-12-07".into())]
    );
    engine
        .execute_with_session(&mut s, "PREPARE date_ps FROM 'INSERT INTO dc VALUES(6,?)'")
        .unwrap();
    engine
        .execute_with_session(&mut s, "SET @bad='127'")
        .unwrap();
    assert_eq!(
        engine
            .execute_with_session(&mut s, "EXECUTE date_ps USING @bad")
            .unwrap_err()
            .code(),
        1292
    );
    assert_eq!(
        engine
            .execute_with_session(&mut s, "UPDATE dc SET d='127' WHERE id=1")
            .unwrap_err()
            .code(),
        1292
    );
    engine
        .execute("CREATE TABLE date_source(v VARCHAR(8))")
        .unwrap();
    engine
        .execute("INSERT INTO date_source VALUES('127')")
        .unwrap();
    assert_eq!(
        engine
            .execute_with_session(&mut s, "INSERT INTO dc SELECT 9,v FROM date_source")
            .unwrap_err()
            .code(),
        1292
    );
    assert_eq!(
        engine
            .execute_with_session(&mut s, "ALTER TABLE date_source MODIFY v DATE")
            .unwrap_err()
            .code(),
        1292
    );
    engine
        .execute_with_session(&mut s, "INSERT IGNORE INTO dc VALUES(10,'127')")
        .unwrap();
    let ignored = result_rows(
        engine
            .execute_with_session(&mut s, "SHOW WARNINGS")
            .unwrap(),
    );
    assert_eq!(ignored.len(), 1);
    assert_eq!(ignored[0][1], Value::Int(1292));
    assert_eq!(
        query_one_row(&engine, "SELECT CAST(d AS CHAR) FROM dc WHERE id=10"),
        vec![Value::String("0000-00-00".into())]
    );
    engine
        .execute_with_session(&mut s, "SET sql_mode='NO_ZERO_DATE,NO_ZERO_IN_DATE'")
        .unwrap();
    engine
        .execute_with_session(&mut s, "INSERT INTO dc VALUES(7,'127')")
        .unwrap();
    let warnings = result_rows(
        engine
            .execute_with_session(&mut s, "SHOW WARNINGS")
            .unwrap(),
    );
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert_eq!(warnings[0][1], Value::Int(1292));
    assert_eq!(
        query_one_row(&engine, "SELECT CAST(d AS CHAR) FROM dc WHERE id=7"),
        vec![Value::String("0000-00-00".into())]
    );
}

#[test]
fn release_audit_year_function_does_not_emit_type_warning() {
    let dir = temp_dir();
    let engine = open_test_engine(dir.path());
    let mut s = SessionContext::default();
    for sql in [
        "CREATE TABLE yr(d DATE) PARTITION BY RANGE(YEAR(d)) (PARTITION p VALUES LESS THAN MAXVALUE)",
        "CREATE TABLE yg(d DATE, y INT GENERATED ALWAYS AS (YEAR(d)) STORED)",
        "CREATE TABLE yd(d DATE, y INT GENERATED ALWAYS AS (YEAR(4)) VIRTUAL)",
    ] {
        engine.execute_with_session(&mut s,sql).unwrap();
        assert!(result_rows(engine.execute_with_session(&mut s,"SHOW WARNINGS").unwrap()).is_empty(),"{sql}");
    }
    engine
        .execute_with_session(&mut s, "CREATE TABLE yt(y YEAR(4))")
        .unwrap();
    let warnings = result_rows(
        engine
            .execute_with_session(&mut s, "SHOW WARNINGS")
            .unwrap(),
    );
    assert_eq!(warnings.len(), 1);
    assert_eq!(warnings[0][1], Value::Int(1287));
}

#[test]
fn release_audit_fk_panic_rollback_retry_preserves_references() {
    for (action, sql, expected) in [
        (
            "ON DELETE CASCADE",
            "DELETE FROM fp WHERE id=1",
            Value::Int(0),
        ),
        (
            "ON DELETE SET NULL",
            "DELETE FROM fp WHERE id=1",
            Value::Int(1),
        ),
        (
            "ON UPDATE CASCADE",
            "UPDATE fp SET id=2 WHERE id=1",
            Value::Int(1),
        ),
        (
            "ON UPDATE SET NULL",
            "UPDATE fp SET id=2 WHERE id=1",
            Value::Int(1),
        ),
    ] {
        let dir = temp_dir();
        let engine = open_test_engine(dir.path());
        engine
            .execute("CREATE TABLE fp(id INT PRIMARY KEY)")
            .unwrap();
        engine.execute(&format!("CREATE TABLE fc(id INT PRIMARY KEY,pid INT,CONSTRAINT fk FOREIGN KEY(pid) REFERENCES fp(id) {action})")).unwrap();
        engine.execute("INSERT INTO fp VALUES(1)").unwrap();
        engine.execute("INSERT INTO fc VALUES(10,1)").unwrap();
        let mut s = SessionContext::default();
        engine.execute_with_session(&mut s, "BEGIN").unwrap();
        crate::storage::fk_panic_next_visit_for_test();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            engine.execute_with_session(&mut s, sql)
        }));
        assert!(result.is_err(), "{action}");
        engine.close_session(&mut s).unwrap();
        assert_eq!(
            query_one_row(&engine, "SELECT COUNT(*) FROM fp"),
            vec![Value::Int(1)]
        );
        assert_eq!(
            query_one_row(&engine, "SELECT pid FROM fc"),
            vec![Value::Int(1)]
        );
        engine.execute(sql).unwrap();
        assert_eq!(
            crate::storage::fk_visited_len(),
            0,
            "panic leaked visited state: {action}"
        );
        assert_eq!(
            query_one_row(&engine, "SELECT COUNT(*) FROM fc"),
            vec![expected]
        );
        assert_eq!(query_one_row(&engine,"SELECT COUNT(*) FROM fc LEFT JOIN fp ON fc.pid=fp.id WHERE fc.pid IS NOT NULL AND fp.id IS NULL"),vec![Value::Int(0)],"{action}");
    }
}

#[test]
fn release_audit_nosync_policy_covers_all_live_databases() {
    let dir = temp_dir();
    let _env = crate::util::env::scoped_vars(&[("WB_WAL_SYNC_METHOD", Some("fsync"))]);
    let mut strict_config = memory_test_storage_config();
    strict_config.durability = crate::storage::DurabilityMode::Strict;
    let strict = Database::open_with_config(dir.path().join("strict"), strict_config).unwrap();
    let mut relaxed_config = memory_test_storage_config();
    relaxed_config.durability = crate::storage::DurabilityMode::Relaxed;
    let relaxed = StorageQueryEngine::open_with_storage_config_without_background_workers(
        dir.path().join("relaxed"),
        relaxed_config.clone(),
    )
    .unwrap();
    assert_eq!(
        relaxed
            .execute("SET GLOBAL wb_wal_sync_method='nosync'")
            .unwrap_err()
            .code(),
        1231
    );
    {
        let _env = crate::util::env::scoped_vars(&[("WB_WAL_SYNC_METHOD", Some("nosync"))]);
        assert!(
            Database::open_with_config(dir.path().join("blocked"), relaxed_config.clone()).is_err()
        );
    }
    drop(strict);
    relaxed
        .execute("SET GLOBAL wb_wal_sync_method='nosync'")
        .unwrap();
    assert_eq!(
        query_one_row(&relaxed, "SELECT @@GLOBAL.wb_wal_sync_method"),
        vec![Value::String("nosync".into())]
    );
    relaxed
        .execute("SET GLOBAL wb_wal_sync_method='fsync'")
        .unwrap();
}

#[test]
fn release_audit_load_date_character_validation_and_atomicity() {
    for degree in ["1", "2"] {
        let _env = crate::util::env::scoped_vars(&[("WB_PARALLEL_DEGREE", Some(degree))]);
        let dir = temp_dir();
        let mut config = memory_test_storage_config();
        config.durability = crate::storage::DurabilityMode::Strict;
        let engine = StorageQueryEngine::open_with_storage_config_without_background_workers(
            dir.path().join("db"),
            config,
        )
        .unwrap();
        crate::engine::sysvar::builtin::query::allow_test_server_files();
        let mut session = SessionContext::default();
        engine
            .execute_with_session(
                &mut session,
                "SET sql_mode='STRICT_TRANS_TABLES,NO_ZERO_DATE,NO_ZERO_IN_DATE'",
            )
            .unwrap();
        engine.execute("CREATE TABLE loaded(d DATE)").unwrap();
        let file = dir.path().join("dates.tsv");
        std::fs::write(&file, format!("{}127\n", "2024-01-01\n".repeat(4096))).unwrap();
        let sql = format!("LOAD DATA INFILE '{}' INTO TABLE loaded", file.display());
        assert_eq!(
            engine
                .execute_with_session(&mut session, &sql)
                .unwrap_err()
                .code(),
            1292,
            "degree={degree}"
        );
        assert_eq!(
            query_one_row(&engine, "SELECT COUNT(*) FROM loaded"),
            vec![Value::Int(0)],
            "failed LOAD must roll back every row"
        );
        std::fs::write(&file, "000127\n00127\n20240101\n\\N\n").unwrap();
        engine.execute_with_session(&mut session, &sql).unwrap();
        assert_eq!(
            result_rows(
                engine
                    .execute("SELECT CAST(d AS CHAR) FROM loaded ORDER BY d")
                    .unwrap()
            ),
            vec![
                vec![Value::Null],
                vec![Value::String("2000-01-27".into())],
                vec![Value::String("2000-12-07".into())],
                vec![Value::String("2024-01-01".into())]
            ]
        );
    }
}
