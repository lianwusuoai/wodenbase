use super::*;

fn dir() -> tempfile::TempDir {
    std::fs::create_dir_all("/tmp/mydb").unwrap();
    tempfile::tempdir_in("/tmp/mydb").unwrap()
}

fn result(engine: &StorageQueryEngine, sql: &str) -> Vec<Vec<Value>> {
    let QueryResponse::ResultSet(rows) = engine.execute(sql).unwrap() else {
        panic!("{sql}")
    };
    rows.rows
}

#[test]
fn index_metadata_preserves_declared_column_case() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_strict_test_engine(dir.path());
    engine
        .execute(
            "CREATE TABLE key_case (
                ID INT NOT NULL, TenantID INT NOT NULL, Code VARCHAR(32) NOT NULL,
                FullName VARCHAR(64), lower_col INT,
                PRIMARY KEY (ID, TenantID) USING BTREE, UNIQUE KEY uq (Code),
                KEY ix (FullName(8), lower_col)
            )",
        )
        .unwrap();
    engine
        .execute("ALTER TABLE key_case ADD UNIQUE KEY ux (tenantid, ID)")
        .unwrap();
    engine.shutdown().unwrap();
    drop(engine);

    let engine = open_strict_test_engine(dir.path());
    let names = |sql: &str, pos: usize| {
        result(&engine, sql)
            .into_iter()
            .map(|row| row[pos].to_display_string())
            .collect::<Vec<_>>()
    };
    let declared = ["ID", "TenantID", "Code", "FullName", "lower_col"];
    assert_eq!(names("SHOW FULL COLUMNS FROM key_case", 0), declared);
    assert_eq!(
        names(
            "SELECT COLUMN_NAME FROM information_schema.COLUMNS
             WHERE TABLE_SCHEMA='test' AND TABLE_NAME='key_case' ORDER BY ORDINAL_POSITION",
            0,
        ),
        declared
    );
    for command in ["INDEX", "INDEXES", "KEYS"] {
        for (key, expected) in [
            ("PRIMARY", &["ID", "TenantID"][..]),
            ("uq", &["Code"][..]),
            ("ix", &["FullName", "lower_col"][..]),
            ("ux", &["TenantID", "ID"][..]),
        ] {
            let sql = format!("SHOW {command} FROM key_case WHERE Key_name = '{key}'");
            assert_eq!(names(&sql, 4), expected, "{sql}");
        }
    }
    let all_parts = [
        "FullName",
        "lower_col",
        "ID",
        "TenantID",
        "Code",
        "TenantID",
        "ID",
    ];
    assert_eq!(
        names(
            "SELECT COLUMN_NAME FROM information_schema.STATISTICS
             WHERE TABLE_SCHEMA='test' AND TABLE_NAME='key_case' ORDER BY INDEX_NAME, SEQ_IN_INDEX",
            0,
        ),
        all_parts
    );
    assert_eq!(
        names(
            "SELECT COLUMN_NAME FROM information_schema.KEY_COLUMN_USAGE
             WHERE TABLE_SCHEMA='test' AND TABLE_NAME='key_case'
             ORDER BY CONSTRAINT_NAME, ORDINAL_POSITION",
            0,
        ),
        ["ID", "TenantID", "Code", "TenantID", "ID"]
    );
    assert_eq!(
        names(
            "SELECT f.NAME FROM information_schema.INNODB_FIELDS f
             JOIN information_schema.INNODB_INDEXES i ON i.INDEX_ID=f.INDEX_ID
             JOIN information_schema.INNODB_TABLES t ON t.TABLE_ID=i.TABLE_ID
             WHERE t.NAME='test/key_case' ORDER BY i.NAME, f.POS",
            0,
        ),
        all_parts
    );
}

#[test]
fn metadata_audit_trigger_cold_descriptor() {
    let dir = dir();
    let engine = open_strict_test_engine(dir.path());
    engine
        .execute("CREATE TABLE parent(id INT PRIMARY KEY)")
        .unwrap();
    engine.execute("INSERT INTO parent VALUES(1)").unwrap();
    engine.execute("CREATE TABLE t(id INT PRIMARY KEY AUTO_INCREMENT, p INT, v DECIMAL(10,2), g INT AS (p+1) STORED, KEY vi(v), CONSTRAINT ck CHECK(v>=0), CONSTRAINT fk FOREIGN KEY(p) REFERENCES parent(id))").unwrap();
    engine.execute("INSERT INTO t(p,v) VALUES(1,2.5)").unwrap();
    let definition = result(&engine, "SHOW CREATE TABLE t");
    let data = result(&engine, "SELECT * FROM t");
    drop(engine);
    for sql in [
        "CREATE TRIGGER tr AFTER INSERT ON t FOR EACH ROW SET @x=1",
        "DROP TRIGGER tr",
    ] {
        let engine = open_strict_test_engine(dir.path());
        engine.database().set_catalog_cache_mb(0);
        let version = engine.database().table("test.t").unwrap().schema_version;
        engine
            .database()
            .force_cold_online_descriptor_for_test("test.t");
        engine.execute(sql).unwrap();
        assert_eq!(result(&engine, "SHOW CREATE TABLE t"), definition);
        assert_eq!(result(&engine, "SELECT * FROM t"), data);
        assert_eq!(
            engine.database().table("test.t").unwrap().schema_version,
            version + 1
        );
        drop(engine);
        let engine = open_strict_test_engine(dir.path());
        assert_eq!(result(&engine, "SHOW CREATE TABLE t"), definition);
        assert_eq!(result(&engine, "SELECT * FROM t"), data);
        assert_eq!(
            engine.database().table("test.t").unwrap().schema_version,
            version + 1
        );
    }
}

#[test]
fn metadata_audit_relation_namespace() {
    let dir = dir();
    let engine = open_strict_test_engine(dir.path());
    engine.execute("CREATE SEQUENCE s START 100").unwrap();
    for sql in [
        "CREATE VIEW s AS SELECT 1 AS v",
        "CREATE OR REPLACE VIEW s AS SELECT 1 AS v",
        "CREATE VIEW IF NOT EXISTS s AS SELECT 1 AS v",
    ] {
        assert_eq!(engine.execute(sql).unwrap_err().code(), 1050, "{sql}");
    }
    assert_eq!(
        result(&engine, "SELECT NEXTVAL('test.s')")[0][0].to_display_string(),
        "100"
    );
    engine.execute("DROP SEQUENCE s").unwrap();
    engine.execute("CREATE VIEW s AS SELECT 1 AS v").unwrap();
    assert_eq!(
        engine.execute("CREATE SEQUENCE s").unwrap_err().code(),
        1050
    );
}

#[test]
fn metadata_audit_event_rename() {
    let dir = dir();
    let engine = open_strict_test_engine(dir.path());
    engine
        .execute("CREATE EVENT ev ON SCHEDULE EVERY 1 HOUR DISABLE DO SELECT 1")
        .unwrap();
    let before = engine.database().event_definition("test", "ev").unwrap();
    assert_eq!(
        engine
            .execute("ALTER EVENT ev RENAME TO ghost.ev2")
            .unwrap_err()
            .code(),
        1049
    );
    assert_eq!(
        engine
            .database()
            .event_definition("test", "ev")
            .unwrap()
            .schema_version,
        before.schema_version
    );
    engine.execute("CREATE DATABASE dest").unwrap();
    engine
        .execute("CREATE EVENT dest.ev2 ON SCHEDULE EVERY 1 HOUR DISABLE DO SELECT 2")
        .unwrap();
    assert_eq!(
        engine
            .execute("ALTER EVENT ev RENAME TO dest.ev2")
            .unwrap_err()
            .code(),
        1537
    );
    engine.execute("ALTER EVENT ev RENAME TO dest.ev3").unwrap();
    drop(engine);
    let engine = open_strict_test_engine(dir.path());
    assert!(engine.database().event_definition("test", "ev").is_none());
    assert_eq!(
        engine
            .database()
            .event_definition("dest", "ev3")
            .unwrap()
            .schema_version,
        before.schema_version + 1
    );
}

#[test]
fn metadata_audit_commit_failure_fail_stops() {
    let dir = dir();
    let engine = open_strict_test_engine(dir.path());
    engine
        .execute("CREATE TABLE t(id INT PRIMARY KEY)")
        .unwrap();
    engine.execute("INSERT INTO t VALUES(1)").unwrap();
    engine.database().fail_next_catalog_commit_for_test();
    assert!(engine
        .execute("CREATE VIEW v AS SELECT * FROM t")
        .unwrap_err()
        .message()
        .contains("injected catalog commit failure"));
    for sql in [
        "SELECT * FROM t",
        "INSERT INTO t VALUES(2)",
        "CREATE DATABASE failed",
    ] {
        assert_eq!(engine.execute(sql).unwrap_err().code(), 1053, "{sql}");
    }
    drop(engine);
    let engine = open_strict_test_engine(dir.path());
    assert_eq!(
        result(&engine, "SELECT * FROM t"),
        vec![vec![Value::Int(1)]]
    );
    assert!(engine.execute("SELECT * FROM v").is_err());
}

#[test]
fn metadata_audit_event_runtime_state() {
    let dir = dir();
    let engine = open_strict_test_engine(dir.path());
    engine
        .execute("CREATE EVENT ev ON SCHEDULE EVERY 1 HOUR DISABLE DO SELECT 1")
        .unwrap();
    let version = engine
        .database()
        .event_definition("test", "ev")
        .unwrap()
        .schema_version;
    let recorded = engine
        .database()
        .record_event_run("test", "ev", version, 12345)
        .unwrap()
        .unwrap();
    assert_eq!(recorded.last_executed_ms, 12345);
    assert_eq!(recorded.schema_version, version);
    engine
        .database()
        .set_event_status("test", "ev", crate::storage::EventStatusSchema::Enabled)
        .unwrap();
    drop(engine);
    let engine = open_strict_test_engine(dir.path());
    let event = engine.database().event_definition("test", "ev").unwrap();
    assert_eq!(event.last_executed_ms, 12345);
    assert_eq!(event.schema_version, version);
    assert_eq!(event.status, crate::storage::EventStatusSchema::Enabled);
    engine.execute("ALTER EVENT ev DISABLE").unwrap();
    assert_eq!(
        engine
            .database()
            .event_definition("test", "ev")
            .unwrap()
            .schema_version,
        version + 1
    );
}

#[test]
fn metadata_audit_explicit_view_rebind_and_names() {
    let dir = dir();
    let engine = open_strict_test_engine(dir.path());
    engine.execute("CREATE DATABASE MyCaseDb").unwrap();
    engine.execute("CREATE TABLE MyCaseDb.Bt(a INT)").unwrap();
    engine
        .execute("CREATE VIEW v AS SELECT a FROM MyCaseDb.Bt")
        .unwrap();
    engine.execute("DROP TABLE MyCaseDb.Bt").unwrap();
    engine.execute("CREATE TABLE mycasedb.bt(a INT)").unwrap();
    engine.execute("INSERT INTO MYCASEDB.BT VALUES(7)").unwrap();
    assert_eq!(
        result(&engine, "SELECT * FROM v"),
        vec![vec![Value::Int(7)]]
    );
    drop(engine);
    let engine = open_strict_test_engine(dir.path());
    assert_eq!(
        result(&engine, "SELECT * FROM v"),
        vec![vec![Value::Int(7)]]
    );
    engine
        .execute("CREATE OR REPLACE VIEW v AS SELECT a FROM MyCaseDb.Bt")
        .unwrap();
    assert_eq!(
        result(&engine, "SELECT * FROM v"),
        vec![vec![Value::Int(7)]]
    );
    assert_eq!(
        result(&engine, "SELECT @@global.lower_case_table_names")[0][0].to_display_string(),
        "1"
    );
    assert_eq!(
        result(
            &engine,
            "SELECT SCHEMA_NAME FROM information_schema.SCHEMATA WHERE SCHEMA_NAME='mycasedb'"
        ),
        vec![vec![Value::String("mycasedb".into())]]
    );
}

#[test]
fn metadata_audit_trigger_version_survives_eviction() {
    let dir = dir();
    let engine = open_strict_test_engine(dir.path());
    engine
        .execute("CREATE TABLE t(id INT PRIMARY KEY, v INT) PARTITION BY HASH(id) PARTITIONS 2")
        .unwrap();
    engine.execute("INSERT INTO t VALUES(1,7),(2,8)").unwrap();
    let data = result(&engine, "SELECT * FROM t ORDER BY id");
    let definition = result(&engine, "SHOW CREATE TABLE t");
    let mut version = engine.database().table("test.t").unwrap().schema_version;
    for cache in [0, 1] {
        engine.database().set_catalog_cache_mb(cache);
        for n in 0..3 {
            for sql in [
                format!("CREATE TRIGGER tr{n} AFTER INSERT ON t FOR EACH ROW SET @x=1"),
                format!("DROP TRIGGER tr{n}"),
            ] {
                engine
                    .database()
                    .force_cold_online_descriptor_for_test("test.t");
                engine.execute(&sql).unwrap();
                version += 1;
                assert_eq!(
                    engine.database().table("test.t").unwrap().schema_version,
                    version
                );
                assert_eq!(result(&engine, "SHOW CREATE TABLE t"), definition);
                assert_eq!(result(&engine, "SELECT * FROM t ORDER BY id"), data);
            }
        }
    }
    drop(engine);
    let engine = open_strict_test_engine(dir.path());
    assert_eq!(
        engine.database().table("test.t").unwrap().schema_version,
        version
    );
    assert_eq!(result(&engine, "SHOW CREATE TABLE t"), definition);
    assert_eq!(result(&engine, "SELECT * FROM t ORDER BY id"), data);
}

#[test]
fn metadata_cold_projection_equivalence() {
    let dir = dir();
    let e = open_strict_test_engine(dir.path());
    e.database().set_catalog_cache_mb(0);
    for sql in ["CREATE TABLE p(id INT PRIMARY KEY)", "CREATE TABLE c(id INT AUTO_INCREMENT PRIMARY KEY, j INT, KEY ij(j), CONSTRAINT cf FOREIGN KEY(j) REFERENCES p(id))","INSERT INTO c(j) VALUES(NULL),(NULL)","ANALYZE TABLE c UPDATE HISTOGRAM ON id WITH 4 BUCKETS"] {
        e.execute(sql).unwrap();
    }
    e.database().force_cold_online_descriptor_for_test("test.c");
    let broad = result(&e,"SELECT auto_increment,index_length FROM information_schema.tables WHERE table_schema='test' AND table_name LIKE 'c'");
    assert_eq!(broad, result(&e,"SELECT auto_increment,index_length FROM information_schema.tables WHERE table_schema='test' AND table_name='c'"));
    assert_eq!(broad[0][0].to_display_string(), "3");
    for (table, n) in [
        ("columns_extensions", 3),
        ("table_constraints_extensions", 3),
        ("innodb_columns", 3),
        ("innodb_indexes", 3),
        ("innodb_fields", 3),
        ("innodb_foreign", 1),
        ("innodb_foreign_cols", 1),
    ] {
        let predicate = match table {
            "columns_extensions" => " WHERE table_schema='test'",
            "table_constraints_extensions" => " WHERE constraint_schema='test'",
            _ => "",
        };
        assert_eq!(
            result(
                &e,
                &format!("SELECT * FROM information_schema.{table}{predicate}")
            )
            .len(),
            n,
            "{table}"
        );
    }
    assert_eq!(
        result(
            &e,
            "SELECT has_histogram FROM information_schema.wb_stats_health WHERE table_name='c'"
        )[0][0]
            .to_display_string(),
        "1"
    );
}

#[test]
fn metadata_typed_name_predicates() {
    let dir = dir();
    let e = open_strict_test_engine(dir.path());
    e.execute("CREATE TABLE `01` (`01` INT PRIMARY KEY)")
        .unwrap();
    e.execute("CREATE TABLE `1` (id INT PRIMARY KEY)").unwrap();
    for (predicate, n) in [
        ("table_name=1", 2),
        ("1=table_name", 2),
        ("table_name='01'", 1),
        ("table_name=NULL", 0),
        ("table_name='01' AND table_name=1", 1),
    ] {
        assert_eq!(result(&e,&format!("SELECT table_name FROM information_schema.tables WHERE table_schema='test' AND {predicate}")).len(),n,"{predicate}");
    }
    assert_eq!(result(&e,"SELECT column_name FROM information_schema.columns WHERE table_schema='test' AND column_name=1").len(),1);
}

#[test]
fn metadata_mysql_status_and_system_keys() {
    let dir = dir();
    let e = open_strict_test_engine(dir.path());
    e.execute("CREATE TABLE mysql.local_md(id INT)").unwrap();
    assert_eq!(
        result(&e, "SHOW TABLE STATUS FROM mysql LIKE 'local_md'").len(),
        1
    );
    for t in [
        "TABLE_CONSTRAINTS",
        "KEY_COLUMN_USAGE",
        "PARTITIONS",
        "TABLES_EXTENSIONS",
    ] {
        assert_eq!(result(&e,&format!("SELECT * FROM information_schema.{t} WHERE table_schema='sys' AND table_name='sys_config'")).len(),1,"{t}");
    }
}

#[test]
fn metadata_savepoint_counters() {
    let dir = dir();
    let e = open_strict_test_engine(dir.path());
    let mut s = SessionContext::default();
    for sql in [
        "START TRANSACTION",
        "SAVEPOINT a",
        "SAVEPOINT b",
        "ROLLBACK TO b",
        "RELEASE SAVEPOINT b",
    ] {
        e.execute_with_session(&mut s, sql).unwrap();
    }
    assert!(e
        .execute_with_session(&mut s, "RELEASE SAVEPOINT b")
        .is_err());
    let QueryResponse::ResultSet(r)=e.execute_with_session(&mut s,"SELECT number_of_savepoints,number_of_rollback_to_savepoint,number_of_release_savepoint FROM performance_schema.events_transactions_current").unwrap() else {panic!()};
    assert!(
        r.rows.iter().any(
            |row| row.iter().map(Value::to_display_string).collect::<Vec<_>>() == ["2", "1", "1"]
        ),
        "{:?}",
        r.rows
    );
    e.execute_with_session(&mut s, "ROLLBACK").unwrap();
}

#[test]
fn metadata_sys_native_sources_and_diagnostics() {
    let dir = dir();
    let e = open_strict_test_engine(dir.path());
    e.execute("CREATE TABLE counter_md(id BIGINT UNSIGNED AUTO_INCREMENT PRIMARY KEY)")
        .unwrap();
    e.execute("INSERT INTO counter_md VALUES(NULL)").unwrap();
    let auto=result(&e,"SELECT auto_increment, max_value FROM sys.schema_auto_increment_columns WHERE table_name='counter_md'");
    assert_eq!(auto[0][0].to_display_string(), "2");
    assert_eq!(auto[0][1].to_display_string(), u64::MAX.to_string());
    assert!(!result(&e, "SELECT * FROM sys.memory_global_by_current_bytes").is_empty());
    assert_eq!(
        result(&e, "SELECT * FROM sys.`x$memory_global_total`").len(),
        1
    );
    assert_eq!(
        e.execute("SHOW CREATE VIEW sys.metrics")
            .unwrap_err()
            .code(),
        1235
    );
    assert_eq!(result(&e,"SELECT view_definition FROM information_schema.views WHERE table_schema='sys' AND table_name='metrics'")[0][0],Value::Null);
    assert_eq!(
        result(&e, "SELECT sys.ps_is_thread_instrumented(NULL)")[0][0],
        Value::Null
    );
    assert_eq!(
        result(&e, "SELECT sys.ps_is_thread_instrumented(4294967294)")[0][0].to_display_string(),
        "UNKNOWN"
    );
    assert_eq!(
        e.execute("SELECT sys.ps_is_account_enabled('u')")
            .unwrap_err()
            .code(),
        1318
    );
    assert_eq!(
        e.execute("SELECT sys.ps_is_consumer_enabled('nonexistent')")
            .unwrap_err()
            .code(),
        3047
    );
    assert_eq!(result(&e,"SELECT character_set_name FROM information_schema.columns WHERE table_schema='mysql' AND table_name='columns_priv' AND column_name='Host'")[0][0].to_display_string(),"ascii");
}

#[test]
fn metadata_sys_retired_connections_reset_independently() {
    use crate::engine::session_registry::{ConnectionDimension::*, SessionRegistry};
    let registry = SessionRegistry::new();
    let handle = registry.register(19, "a".into(), "localhost".into(), "test".into());
    registry.unregister(19);
    drop(handle);
    assert_eq!(registry.retired_connection_snapshots(Account).len(), 1);
    for (name, dim) in [("accounts", Account), ("hosts", Host), ("users", User)] {
        assert_eq!(
            registry.retired_connection_snapshots(dim)[0].total_connections,
            1
        );
        crate::engine::perf_schema::truncate(name, &registry, "root", "localhost").unwrap();
        assert!(registry.retired_connection_snapshots(dim).is_empty());
    }
}

#[test]
fn metadata_sys_setup_reports() {
    let dir = dir();
    let e = open_strict_test_engine(dir.path());
    for state in ["enabled", "disabled"] {
        for (suffix, n) in [
            ("(1,1)", 7),
            ("(0,0)", 5),
            ("_consumers()", 2),
            ("_instruments()", 2),
        ] {
            let sql = format!("CALL sys.ps_setup_show_{state}{suffix}");
            let QueryResponse::MultiResult(sets) = e.execute(&sql).unwrap() else {
                panic!("{sql}")
            };
            assert_eq!(sets.len(), n, "{sql}");
            assert!(matches!(sets.last(), Some(QueryResponse::Ok)));
        }
        assert_eq!(
            e.execute(&format!("CALL sys.ps_setup_show_{state}()"))
                .unwrap_err()
                .code(),
            1318
        );
    }
}

#[test]
fn metadata_audit_wire_fields_are_registered() {
    use crate::engine::information_schema::{system_field, system_table_definitions};
    let mut matched = 0;
    for def in system_table_definitions().filter(|d| !d.hidden) {
        for col in def.columns {
            if system_field(def.schema, def.name, col.name).is_some() {
                matched += 1;
            }
        }
    }
    assert_eq!(matched, 3530);
}

#[test]
fn metadata_audit_exact_count_and_table_projection() {
    let dir = dir();
    let engine = open_strict_test_engine(dir.path());
    engine
        .execute("CREATE TABLE broad_md (a INT, b INT, c INT, PRIMARY KEY (a,b), KEY bc(b,c))")
        .unwrap();
    engine
        .execute("CREATE VIEW v_md AS SELECT a FROM broad_md")
        .unwrap();
    engine
        .database()
        .force_cold_online_descriptor_for_test("test.broad_md");
    for (schema, name, n) in [
        ("test", "broad_md", 4),
        ("test", "v_md", 0),
        ("sys", "sys_config", 1),
    ] {
        let from=format!("FROM information_schema.statistics WHERE table_schema='{schema}' AND table_name='{name}'");
        assert_eq!(
            result(&engine, &format!("SELECT count(*) {from}"))[0][0].to_display_string(),
            n.to_string()
        );
        assert_eq!(
            result(&engine, &format!("SELECT index_name {from}")).len(),
            n
        );
    }
    for suffix in [
        "ORDER BY table_name LIMIT 1 OFFSET 1",
        "AND table_type='VIEW' LIMIT 1",
        "AND engine IS NOT NULL LIMIT 1",
    ] {
        let from = format!("FROM information_schema.tables WHERE table_schema='test' {suffix}");
        let narrow = result(&engine, &format!("SELECT table_name {from}"));
        let wide = result(&engine, &format!("SELECT * {from}"));
        assert_eq!(wide.len(), 1);
        assert_eq!(narrow, vec![vec![wide[0][2].clone()]]);
    }
}

#[test]
fn metadata_audit_variables_projection() {
    use crate::engine::session_registry::SessionRegistry;
    let registry = SessionRegistry::new();
    let handle = registry.register(57, "user".into(), "local".into(), "test".into());
    handle.publish_pfs_variable("group_concat_max_len", "8192".into());
    handle.publish_pfs_variable("autocommit", "ON".into());
    let expected = vec![(
        57,
        vec![("group_concat_max_len".to_string(), "8192".to_string())],
    )];
    assert_eq!(
        registry.variable_snapshots(Some(57), None, Some("GROUP_CONCAT_MAX_LEN")),
        expected
    );
    assert!(registry
        .variable_snapshots(Some(57), Some(57), None)
        .is_empty());
    assert!(registry.variable_snapshots(Some(58), None, None).is_empty());
}

#[test]
fn metadata_audit_index_coverage_is_directional() {
    let dir = dir();
    let engine = open_strict_test_engine(dir.path());
    engine.execute("CREATE TABLE cover_md (a INT,b INT,c INT,KEY ka(a),KEY kab(a,b),KEY kba(b,a),KEY kc(c),UNIQUE KEY ua(a,c))").unwrap();
    let rows = result(
        &engine,
        "SELECT redundant_index_name FROM sys.schema_redundant_indexes WHERE table_name='cover_md'",
    );
    assert_eq!(rows, vec![vec![Value::String("ka".into())]]);
    assert_eq!(
        result(
            &engine,
            "SELECT index_name FROM sys.`x$schema_flattened_keys` WHERE table_name='cover_md'"
        )
        .len(),
        5
    );
}

#[test]
fn metadata_audit_tables_cross_batch_filter_and_offset() {
    let dir = dir();
    let e = open_strict_test_engine(dir.path());
    let from = "FROM information_schema.tables WHERE table_schema='information_schema'";
    let all = result(&e, &format!("SELECT table_name {from}"));
    assert_eq!(all.len(), 107);
    assert_eq!(
        result(&e, &format!("SELECT table_name {from} LIMIT 5 OFFSET 63")),
        all[63..68]
    );
    let last = all.last().unwrap()[0].to_display_string();
    assert_eq!(
        result(
            &e,
            &format!("SELECT table_name {from} AND table_name LIKE '{last}' LIMIT 1")
        ),
        all[106..]
    );
    let wide = result(&e, &format!("SELECT * {from} ORDER BY table_name"));
    let narrow = result(
        &e,
        &format!("SELECT table_name {from} ORDER BY table_name LIMIT 20 OFFSET 75"),
    );
    assert_eq!(
        narrow,
        wide[75..95]
            .iter()
            .map(|r| vec![r[2].clone()])
            .collect::<Vec<_>>()
    );
}

#[test]
fn metadata_clean_restart_committed_estimates() {
    let dir = dir();
    for round in 0..4 {
        let e = open_strict_test_engine(dir.path());
        if round == 0 {
            e.execute("CREATE TABLE md_live(id INT PRIMARY KEY)")
                .unwrap();
            e.execute("INSERT INTO md_live VALUES(1),(2)").unwrap();
            let mut s = SessionContext::default();
            for sql in ["BEGIN", "INSERT INTO md_live VALUES(3)", "ROLLBACK"] {
                e.execute_with_session(&mut s, sql).unwrap();
            }
        }
        if round == 1 {
            assert_eq!(
                result(&e, "SHOW TABLE STATUS LIKE 'md_live'")[0][4].to_display_string(),
                "2"
            );
            e.execute("ANALYZE TABLE md_live").unwrap();
            e.execute("DELETE FROM md_live WHERE id=2").unwrap();
        }
        let expected = if round == 0 { "2" } else { "1" };
        for source in ["tables", "partitions"] {
            assert_eq!(result(&e,&format!("SELECT table_rows FROM information_schema.{source} WHERE table_schema='test' AND table_name='md_live'"))[0][0].to_display_string(),expected,"round {round}");
        }
        assert_eq!(
            result(&e, "SELECT COUNT(*) FROM md_live")[0][0].to_display_string(),
            expected
        );
        e.shutdown().unwrap();
    }
}

#[test]
fn metadata_transaction_history_and_reset() {
    let dir = dir();
    let e = open_strict_test_engine(dir.path());
    let mut s = SessionContext::default();
    s.connection_id = 8127;
    for sql in ["UPDATE performance_schema.setup_consumers SET enabled='YES' WHERE name LIKE 'events_transactions%'",
        "START TRANSACTION","SAVEPOINT a","ROLLBACK TO a","RELEASE SAVEPOINT a","COMMIT",
        "START TRANSACTION READ ONLY","ROLLBACK"] {
        e.execute_with_session(&mut s,sql).unwrap();
    }
    for name in [
        "events_transactions_history",
        "events_transactions_history_long",
    ] {
        let rows=result(&e,&format!("SELECT state,access_mode,number_of_savepoints,number_of_rollback_to_savepoint,number_of_release_savepoint FROM performance_schema.{name} WHERE thread_id=8127 ORDER BY event_id"));
        let strings = rows
            .iter()
            .map(|r| r.iter().map(Value::to_display_string).collect::<Vec<_>>())
            .collect::<Vec<_>>();
        assert_eq!(
            strings,
            [
                ["COMMITTED", "READ WRITE", "1", "1", "1"],
                ["ROLLED BACK", "READ ONLY", "0", "0", "0"]
            ]
        );
    }
    let sql="SELECT count_star,count_read_write,count_read_only FROM performance_schema.events_transactions_summary_by_thread_by_event_name WHERE thread_id=8127";
    assert_eq!(
        result(&e, sql)[0]
            .iter()
            .map(Value::to_display_string)
            .collect::<Vec<_>>(),
        ["2", "1", "1"]
    );
    e.execute("TRUNCATE performance_schema.events_transactions_history")
        .unwrap();
    assert!(result(
        &e,
        "SELECT * FROM performance_schema.events_transactions_history WHERE thread_id=8127"
    )
    .is_empty());
    assert_eq!(result(&e,"SELECT * FROM performance_schema.events_transactions_history_long WHERE thread_id=8127").len(),2);
    e.execute("TRUNCATE performance_schema.events_transactions_summary_by_thread_by_event_name")
        .unwrap();
    assert!(result(&e, sql).is_empty());
}

#[test]
fn metadata_columns_wide_offset_and_residual() {
    let dir = dir();
    let e = open_strict_test_engine(dir.path());
    let defs = (0..145)
        .map(|i| format!("col_{i:03} INT"))
        .collect::<Vec<_>>()
        .join(",");
    e.execute(&format!("CREATE TABLE md_wide({defs})")).unwrap();
    e.execute("CREATE VIEW md_v AS SELECT col_003,col_119 FROM md_wide")
        .unwrap();
    let rows=result(&e,"SELECT column_name,ordinal_position FROM information_schema.columns WHERE table_schema='test' AND table_name LIKE 'md_w%' AND ordinal_position>3 ORDER BY ordinal_position LIMIT 70 OFFSET 64");
    assert_eq!(rows.len(), 70);
    for (i, row) in rows.iter().enumerate() {
        assert_eq!(row[0].to_display_string(), format!("col_{:03}", i + 67));
        assert_eq!(row[1].to_display_string(), (i + 68).to_string());
    }
    assert_eq!(result(&e,"SELECT table_name FROM information_schema.columns WHERE table_schema='test' AND column_name='col_119' ORDER BY table_name").len(),2);
    assert_eq!(result(&e,"SELECT * FROM information_schema.columns WHERE table_schema='test' AND table_name LIKE 'md_%'").len(),147);
}

#[test]
fn metadata_retained_memory_scope_and_release() {
    let r = crate::engine::session_registry::SessionRegistry::new();
    let a = r.register(91, "alice".into(), "localhost:3001".into(), "test".into());
    let b = r.register(92, "alice".into(), "localhost:3002".into(), "test".into());
    a.set_sql_prepared_memory_bytes(512);
    b.set_sql_prepared_memory_bytes(128);
    a.set_sql_prepared_memory_bytes(64);
    let rows = |scope| r.retained.rows(scope).unwrap();
    assert_eq!(rows("thread").len(), 2);
    for scope in ["host", "user", "account"] {
        let row = &rows(scope)[0];
        let l = row.len();
        assert_eq!(row[l - 2], Value::Int(192));
        assert_eq!(row[l - 1], Value::Int(640));
    }
    r.retained.reset("host");
    assert_eq!(rows("host")[0][11], Value::Int(192));
    assert_eq!(rows("user")[0][11], Value::Int(640));
    r.unregister(91);
    assert_eq!(rows("thread").len(), 1);
    assert_eq!(rows("user")[0][10], Value::Int(128));
    r.unregister(92);
    assert!(rows("thread").is_empty());
    assert_eq!(rows("user")[0][10], Value::Int(0));
    r.retained.reset("user");
    assert!(rows("user").is_empty());
}

#[test]
fn metadata_stage_producers_and_disconnect() {
    use crate::engine::session_registry::{ProcessState, SessionRegistry};
    let dir = dir();
    let e = open_strict_test_engine(dir.path());
    e.execute("UPDATE performance_schema.setup_instruments SET enabled='YES',timed='YES' WHERE name='stage/sql/executing'").unwrap();
    e.execute("UPDATE performance_schema.setup_consumers SET enabled='YES' WHERE name LIKE 'events_stages%'").unwrap();
    let registry = SessionRegistry::new();
    let h = registry.register(913, "uStage".into(), "localhost".into(), "test".into());
    h.mark_busy("Query", None, "test");
    let stage = h.enter_stage(ProcessState::Executing);
    let check = |table: &str| {
        result(&e,&format!("SELECT * FROM performance_schema.events_stages_{table} WHERE thread_id=913 AND event_name='stage/sql/executing'")).len()
    };
    assert_eq!(check("current"), 1);
    drop(stage);
    h.mark_idle("test");
    assert_eq!(check("current"), 0);
    assert_eq!(check("history"), 1);
    assert_eq!(check("history_long"), 1);
    assert_eq!(check("summary_by_thread_by_event_name"), 1);
    registry.unregister(913);
    assert_eq!(check("history"), 0);
    assert_eq!(check("history_long"), 1);
    assert_eq!(check("summary_by_thread_by_event_name"), 0);
    assert_eq!(
        result(
            &e,
            "SELECT total FROM sys.`x$user_summary_by_stages` WHERE user='uStage'"
        )[0][0]
            .to_display_string(),
        "1"
    );
}

#[test]
fn metadata_setup_owner_and_restore() {
    use crate::engine::perf_setup as setup;
    let dir = dir();
    let e = open_strict_test_engine(dir.path());
    let mut a = SessionContext::default();
    let mut b = SessionContext::default();
    a.connection_id = 234;
    b.connection_id = 235;
    e.execute_with_session(&mut a, "CALL sys.ps_setup_save(0)")
        .unwrap();
    assert_eq!(
        e.execute_with_session(&mut b, "CALL sys.ps_setup_save(0)")
            .unwrap_err()
            .code(),
        1644
    );
    assert_eq!(
        e.execute_with_session(&mut b, "CALL sys.ps_setup_reload_saved()")
            .unwrap_err()
            .code(),
        1644
    );
    e.execute_with_session(&mut a,"UPDATE performance_schema.setup_consumers SET enabled='NO' WHERE name='events_transactions_history'").unwrap();
    e.execute_with_session(
        &mut a,
        "UPDATE performance_schema.setup_instruments SET enabled='NO' WHERE name='transaction'",
    )
    .unwrap();
    assert_eq!(setup::activity_mask(true) & 2, 0);
    assert!(!setup::instrument_enabled("transaction"));
    e.execute_with_session(&mut a, "CALL sys.ps_setup_reload_saved()")
        .unwrap();
    assert_eq!(setup::activity_mask(true) & 2, 2);
    assert!(setup::instrument_enabled("transaction"));
    e.execute_with_session(&mut b, "CALL sys.ps_setup_save(0)")
        .unwrap();
    e.reset_session(&mut b).unwrap();
    e.execute_with_session(&mut a, "CALL sys.ps_setup_save(0)")
        .unwrap();
    e.execute_with_session(&mut a, "CALL sys.ps_setup_reset_to_default(0)")
        .unwrap();
    for call in [
        "ps_setup_save()",
        "ps_setup_reload_saved(1)",
        "ps_setup_enable_thread()",
        "ps_setup_disable_thread()",
        "ps_setup_reset_to_default()",
    ] {
        assert_eq!(
            e.execute(&format!("CALL sys.{call}")).unwrap_err().code(),
            1318
        );
    }
}

#[test]
fn metadata_registered_index_preserves_all_shapes() {
    use crate::engine::information_schema::{find_system_table, system_table_definitions};
    for d in system_table_definitions() {
        let hit = find_system_table(&d.schema.to_ascii_uppercase(), &d.name.to_ascii_lowercase())
            .unwrap();
        assert!(std::ptr::eq(d, hit), "{}.{}", d.schema, d.name);
    }
}

#[test]
fn metadata_help_catalog_links_topics_and_categories() {
    let dir = dir();
    let e = open_strict_test_engine(dir.path());
    let sql="SELECT t.name,t.description,t.url,c.name FROM mysql.help_topic t JOIN mysql.help_category c ON t.help_category_id=c.help_category_id JOIN mysql.help_relation r ON t.help_topic_id=r.help_topic_id JOIN mysql.help_keyword k ON k.help_keyword_id=r.help_keyword_id WHERE k.name='ABS'";
    let rows = result(&e, sql);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0][0].to_display_string(), "ABS");
    assert!(rows[0][1].to_display_string().contains("absolute value"));
    assert!(rows[0][2].to_display_string().ends_with("/abs.md"));
    assert!(rows[0][3].to_display_string().starts_with("function /"));
    assert_eq!(
        result(
            &e,
            "SELECT name FROM mysql.help_topic WHERE name IN ('INSERT','INSERT()')"
        )
        .len(),
        2
    );
}

#[test]
fn metadata_activity_status_agrees_with_performance_schema() {
    let dir = dir();
    let e = open_strict_test_engine(dir.path());
    for name in [
        "Wb_performance_schema_activity_lost",
        "Wb_performance_schema_activity_overwritten",
        "Wb_performance_schema_retained_lost",
    ] {
        let show = result(&e, &format!("SHOW GLOBAL STATUS LIKE '{name}'"));
        let pfs = result(&e, &format!(
            "SELECT variable_name, variable_value FROM performance_schema.global_status WHERE variable_name='{name}'"
        ));
        assert_eq!(show.len(), 1, "{name}");
        assert_eq!(show, pfs, "{name}");
    }
}

#[test]
fn native_metadata_usage_and_program_windows() {
    let temp = dir();
    let e = open_strict_test_engine(temp.path());
    for sql in [
        "CREATE TABLE md_window (id INT PRIMARY KEY,n INT,KEY idx_n(n))",
        "INSERT INTO md_window VALUES (1,10),(2,20)",
        "CREATE PROCEDURE md_p() SELECT 37",
        "CALL md_p()",
        "CALL md_p()",
    ] {
        e.execute(sql).unwrap();
    }
    let stats=result(&e,"SELECT count_star,sum_errors FROM performance_schema.events_statements_summary_by_program WHERE object_name='md_p'");
    assert_eq!(stats.len(), 1);
    assert_eq!(stats[0][0].to_display_string(), "2");
    assert_eq!(stats[0][1].to_display_string(), "0");
    e.execute("TRUNCATE TABLE performance_schema.events_statements_summary_by_program")
        .unwrap();
    assert!(result(&e,"SELECT * FROM performance_schema.events_statements_summary_by_program WHERE object_name='md_p'").is_empty());
    e.execute("TRUNCATE TABLE performance_schema.table_io_waits_summary_by_index_usage")
        .unwrap();
    let unused="SELECT index_name FROM sys.schema_unused_indexes WHERE object_schema='test' AND object_name='md_window'";
    assert_eq!(result(&e, unused)[0][0].to_display_string(), "idx_n");
    assert_eq!(
        result(
            &e,
            "SELECT id FROM md_window FORCE INDEX (idx_n) WHERE n=10"
        )
        .len(),
        1
    );
    assert!(result(&e, unused).is_empty());
    assert_eq!(result(&e,"SELECT object_name FROM performance_schema.objects_summary_global_by_type WHERE object_name='md_window'").len(),1);
}

#[test]
fn metadata_session_profiling_is_bounded_and_private() {
    let temp = dir();
    let e = open_strict_test_engine(temp.path());
    let mut session = SessionContext::default();
    let mut run = |sql: &str| {
        e.execute_with_session(&mut session, sql)
            .unwrap()
            .materialize()
            .unwrap()
    };
    run("SET SESSION profiling_history_size=2");
    run("SET SESSION profiling=1");
    run("SELECT 11");
    run("SELECT 12");
    run("SELECT 13");
    let QueryResponse::ResultSet(list) = run("SHOW PROFILES") else {
        panic!()
    };
    assert_eq!(list.rows.len(), 2);
    assert!(list.rows[1][2].to_display_string().contains("13"));
    let id = list.rows[1][0].to_display_string();
    let QueryResponse::ResultSet(sample) = run(&format!("SHOW PROFILE FOR QUERY {id} LIMIT 1"))
    else {
        panic!()
    };
    assert_eq!(sample.rows.len(), 1);
    let QueryResponse::ResultSet(rows) = run(&format!(
        "SELECT seq,state,cpu_user FROM information_schema.profiling WHERE query_id={id}"
    )) else {
        panic!()
    };
    assert_eq!(rows.rows.len(), 1);
    assert_eq!(rows.rows[0][2], Value::Null);
    assert!(result(&e, "SELECT * FROM information_schema.profiling").is_empty());
    run("SET SESSION profiling_history_size=0");
    let QueryResponse::ResultSet(list) = run("SHOW PROFILES") else {
        panic!()
    };
    assert!(list.rows.is_empty());
}

fn restart_fk_fixture() -> tempfile::TempDir {
    std::fs::create_dir_all("/tmp/mydb/restart-metadata-fix").unwrap();
    let dir = tempfile::tempdir_in("/tmp/mydb/restart-metadata-fix").unwrap();
    let engine = open_strict_test_engine(dir.path());
    for sql in [
        "CREATE TABLE md_parent(id INT PRIMARY KEY AUTO_INCREMENT, v INT, KEY vi(v), CONSTRAINT ck CHECK(v>=0)) COMMENT='parent metadata'",
        "CREATE TABLE md_child(id INT PRIMARY KEY, pid INT, CONSTRAINT md_fk FOREIGN KEY(pid) REFERENCES md_parent(id) ON DELETE CASCADE ON UPDATE CASCADE)",
        "INSERT INTO md_parent VALUES(1,10)",
        "INSERT INTO md_child VALUES(1,1),(2,NULL)",
    ] {
        engine.execute(sql).unwrap();
    }
    engine.shutdown().unwrap();
    dir
}

#[test]
fn metadata_restart_show_full_tables_with_foreign_keys() {
    let dir = restart_fk_fixture();
    for round in 0..3 {
        let engine = open_strict_test_engine(dir.path());
        let before = engine.database().catalog().tables["test.md_parent"].clone();
        assert!(before.columns.is_empty(), "fixture must start cold");
        let rows = result(&engine, "SHOW FULL TABLES");
        let parent = rows
            .iter()
            .find(|r| r[0] == Value::String("md_parent".into()))
            .unwrap();
        assert_eq!(parent[1], Value::String("BASE TABLE".into()));
        assert_eq!(parent[2], Value::Int(1));
        assert_eq!(parent[6], Value::String("parent metadata".into()));
        let after = engine.database().table("test.md_parent").unwrap();
        assert_eq!(after.schema_version, before.schema_version, "round {round}");
        assert_eq!(after.system_time_epoch_us, before.system_time_epoch_us);
        assert_eq!(after.fk_referenced_by.len(), 1);
        assert_eq!(result(&engine, "SHOW FULL TABLES"), rows);
        engine.shutdown().unwrap();
    }
}

#[test]
fn metadata_restart_related_queries_with_foreign_keys() {
    let dir = restart_fk_fixture();
    // Each query gets a separate reopen: a successful earlier query must not
    // warm the descriptor and mask a failure in another metadata surface.
    let queries = [
        "SHOW TABLES",
        "SHOW TABLE STATUS LIKE 'md_parent'",
        "SHOW COLUMNS FROM md_parent",
        "SHOW INDEX FROM md_parent",
        "SHOW CREATE TABLE md_parent",
        "SELECT table_name,table_comment FROM information_schema.tables WHERE table_schema='test' ORDER BY table_name",
        "SELECT table_name,table_comment FROM information_schema.tables WHERE table_schema='test' AND table_name='md_parent'",
        "SELECT table_name,column_name,is_nullable FROM information_schema.columns WHERE table_schema='test' ORDER BY table_name,ordinal_position",
        "SELECT column_name FROM information_schema.columns WHERE table_schema='test' AND table_name='md_parent' ORDER BY ordinal_position",
        "SELECT table_name,index_name,column_name FROM information_schema.statistics WHERE table_schema='test' ORDER BY table_name,index_name,seq_in_index",
        "SELECT index_name,column_name FROM information_schema.statistics WHERE table_schema='test' AND table_name='md_parent' ORDER BY index_name,seq_in_index",
        "SELECT COUNT(*) FROM information_schema.statistics WHERE table_schema='test' AND table_name='md_parent'",
        "SELECT table_name,constraint_name,constraint_type FROM information_schema.table_constraints WHERE table_schema='test' ORDER BY table_name,constraint_name",
        "SELECT table_name,column_name,referenced_table_name FROM information_schema.key_column_usage WHERE table_schema='test' ORDER BY table_name,constraint_name,ordinal_position",
        "SELECT constraint_name,update_rule,delete_rule FROM information_schema.referential_constraints WHERE constraint_schema='test'",
        "SELECT constraint_name,check_clause FROM information_schema.check_constraints WHERE constraint_schema='test'",
        "SELECT table_name,partition_name FROM information_schema.partitions WHERE table_schema='test' ORDER BY table_name",
        "SELECT * FROM information_schema.columns_extensions WHERE table_schema='test' ORDER BY table_name,column_name",
        "SELECT * FROM information_schema.table_constraints_extensions WHERE constraint_schema='test' ORDER BY table_name,constraint_name",
        "SELECT * FROM information_schema.st_geometry_columns WHERE table_schema='test'",
        "SELECT name FROM information_schema.innodb_tables WHERE name LIKE 'test/md_%' ORDER BY name",
        "SELECT name FROM information_schema.innodb_columns ORDER BY table_id,pos",
        "SELECT * FROM information_schema.innodb_virtual ORDER BY table_id,pos",
        "SELECT name FROM information_schema.innodb_indexes ORDER BY table_id,name",
        "SELECT name FROM information_schema.innodb_fields ORDER BY index_id,pos",
        "SELECT id FROM information_schema.innodb_foreign ORDER BY id",
        "SELECT id,for_col_name,ref_col_name FROM information_schema.innodb_foreign_cols ORDER BY id,pos",
        "SELECT name FROM information_schema.innodb_tablespaces ORDER BY name",
        "SELECT name FROM information_schema.innodb_tablestats ORDER BY name",
        "SELECT table_name FROM information_schema.files WHERE table_schema='test' ORDER BY table_name,file_name",
        "SELECT * FROM information_schema.innodb_cached_indexes ORDER BY index_id",
        "SELECT table_name FROM information_schema.wb_stats_health WHERE table_schema='test' ORDER BY table_name",
        "SELECT * FROM information_schema.wb_vector_indexes WHERE table_schema='test'",
        "SELECT table_name,index_name FROM information_schema.wb_indexes WHERE table_schema='test' ORDER BY table_name,index_name",
        "SELECT db,object_type,count FROM sys.schema_object_overview WHERE db='test' ORDER BY object_type",
        "SELECT table_name,column_name FROM sys.schema_auto_increment_columns WHERE table_schema='test'",
        "SELECT table_name,index_name FROM sys.`x$schema_flattened_keys` WHERE table_schema='test' ORDER BY table_name,index_name",
        "SELECT * FROM sys.schema_redundant_indexes WHERE table_schema='test'",
        "SELECT object_name,index_name FROM sys.schema_unused_indexes WHERE object_schema='test' ORDER BY object_name,index_name",
        "SELECT object_name FROM sys.innodb_buffer_stats_by_table WHERE object_schema='test' ORDER BY object_name",
    ];
    let mut failures = Vec::new();
    for sql in queries {
        let engine = open_strict_test_engine(dir.path());
        let before = engine.database().catalog().tables["test.md_parent"].clone();
        assert!(before.columns.is_empty(), "fixture must start cold: {sql}");
        match engine.execute(sql) {
            Err(error) => failures.push(format!("{sql}: {error}")),
            Ok(QueryResponse::ResultSet(rows)) => {
                // The explicit projections contain stable definition values;
                // storage statistics and buffer residency can change on read.
                if !sql.starts_with("SHOW TABLE STATUS")
                    && !sql.contains("buffer_stats")
                    && !sql.contains("cached_indexes")
                {
                    assert_eq!(rows.rows, result(&engine, sql), "cold/warm: {sql}");
                }
            }
            Ok(other) => panic!("expected rows for {sql}: {other:?}"),
        }
        let after = engine.database().table("test.md_parent").unwrap();
        if (after.schema_version, after.system_time_epoch_us)
            != (before.schema_version, before.system_time_epoch_us)
        {
            failures.push(format!(
                "{sql}: loading changed definition version or historical boundary"
            ));
        }
        engine.shutdown().unwrap();
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn metadata_restart_composite_and_self_foreign_keys_preserve_versions_and_actions() {
    std::fs::create_dir_all("/tmp/mydb/restart-metadata-fix").unwrap();
    let dir = tempfile::tempdir_in("/tmp/mydb/restart-metadata-fix").unwrap();
    {
        let engine = open_strict_test_engine(dir.path());
        for sql in [
            "CREATE TABLE p(a INT,b VARCHAR(20),PRIMARY KEY(a,b))",
            "CREATE TABLE c(id INT PRIMARY KEY,a INT,b VARCHAR(20),CONSTRAINT fk FOREIGN KEY(a,b) REFERENCES p(a,b) ON UPDATE CASCADE ON DELETE SET NULL)",
            "CREATE TABLE tree(id INT PRIMARY KEY,pid INT,CONSTRAINT self_fk FOREIGN KEY(pid) REFERENCES tree(id) ON DELETE CASCADE)",
            "INSERT INTO p VALUES(1,'one')",
            "INSERT INTO c VALUES(1,1,'one'),(2,NULL,'absent')",
            "INSERT INTO tree VALUES(1,NULL),(2,1)",
        ] {
            engine.execute(sql).unwrap();
        }
        engine.shutdown().unwrap();
    }
    let engine = open_strict_test_engine(dir.path());
    let catalog = engine.database().catalog();
    // Both initial page-in and repeated cache misses must be read-only with
    // respect to definition revisions and historical schema boundaries.
    engine.database().set_catalog_cache_mb(0);
    for _ in 0..3 {
        for key in ["test.p", "test.c", "test.tree"] {
            let before = &catalog.tables[key];
            assert!(before.columns.is_empty());
            let loaded = engine.database().metadata_descriptor(before).unwrap();
            assert_eq!(loaded.schema_version, before.schema_version, "{key}");
            assert_eq!(
                loaded.system_time_epoch_us, before.system_time_epoch_us,
                "{key}"
            );
        }
    }
    assert_eq!(
        engine
            .execute("INSERT INTO c VALUES(3,9,'missing')")
            .unwrap_err()
            .code(),
        1452
    );
    let mut session = SessionContext::default();
    for sql in ["BEGIN", "UPDATE p SET a=2,b='two' WHERE a=1", "ROLLBACK"] {
        engine.execute_with_session(&mut session, sql).unwrap();
    }
    assert_eq!(
        result(&engine, "SELECT a,b FROM c WHERE id=1"),
        vec![vec![Value::Int(1), Value::String("one".into())]]
    );
    engine
        .execute("UPDATE p SET a=2,b='two' WHERE a=1")
        .unwrap();
    assert_eq!(
        result(&engine, "SELECT a,b FROM c WHERE id=1"),
        vec![vec![Value::Int(2), Value::String("two".into())]]
    );
    engine.execute("DELETE FROM p WHERE a=2").unwrap();
    assert_eq!(
        result(&engine, "SELECT a,b FROM c WHERE id=1"),
        vec![vec![Value::Null, Value::Null]]
    );
    assert_eq!(
        result(&engine, "SELECT a,b FROM c WHERE id=2"),
        vec![vec![Value::Null, Value::String("absent".into())]]
    );
    engine.execute("DELETE FROM tree WHERE id=1").unwrap();
    assert_eq!(
        result(&engine, "SELECT COUNT(*) FROM tree"),
        vec![vec![Value::Int(0)]]
    );
    engine.shutdown().unwrap();
    let engine = open_strict_test_engine(dir.path());
    assert_eq!(
        result(&engine, "SELECT a,b FROM c WHERE id=1"),
        vec![vec![Value::Null, Value::Null]]
    );
    assert_eq!(
        result(&engine, "SELECT COUNT(*) FROM tree"),
        vec![vec![Value::Int(0)]]
    );
}

#[test]
fn metadata_fk_ddl_still_invalidates_parent_definition() {
    std::fs::create_dir_all("/tmp/mydb/restart-metadata-fix").unwrap();
    let dir = tempfile::tempdir_in("/tmp/mydb/restart-metadata-fix").unwrap();
    let engine = open_strict_test_engine(dir.path());
    engine
        .execute("CREATE TABLE p(id INT PRIMARY KEY)")
        .unwrap();
    engine.execute("INSERT INTO p VALUES(1),(2)").unwrap();
    let mut session = SessionContext::default();
    for sql in [
        "PREPARE d FROM 'DELETE FROM p WHERE id=?'",
        "SET @id=1",
        "EXECUTE d USING @id",
    ] {
        engine.execute_with_session(&mut session, sql).unwrap();
    }
    let before = engine.database().table("test.p").unwrap();
    engine.execute("CREATE TABLE c(id INT PRIMARY KEY,pid INT,FOREIGN KEY(pid) REFERENCES p(id) ON DELETE CASCADE)").unwrap();
    let after = engine.database().table("test.p").unwrap();
    assert!(after.schema_version > before.schema_version);
    assert_eq!(after.fk_referenced_by.len(), 1);
    engine.execute("INSERT INTO c VALUES(1,2)").unwrap();
    for sql in ["SET @id=2", "EXECUTE d USING @id"] {
        engine.execute_with_session(&mut session, sql).unwrap();
    }
    assert_eq!(
        result(&engine, "SELECT COUNT(*) FROM c"),
        vec![vec![Value::Int(0)]]
    );
    let before_drop = engine.database().table("test.p").unwrap();
    engine.execute("DROP TABLE c").unwrap();
    let after_drop = engine.database().table("test.p").unwrap();
    assert!(after_drop.schema_version > before_drop.schema_version);
    assert!(after_drop.fk_referenced_by.is_empty());
}

#[test]
fn metadata_restart_stale_header_still_rejects_concurrent_ddl() {
    let dir = restart_fk_fixture();
    let engine = open_strict_test_engine(dir.path());
    let before = engine.database().catalog().tables["test.md_parent"].clone();
    assert!(before.columns.is_empty());
    engine
        .execute("ALTER TABLE md_parent ADD COLUMN extra INT")
        .unwrap();
    assert_eq!(
        engine
            .database()
            .metadata_descriptor(&before)
            .unwrap_err()
            .code(),
        1412
    );
}
