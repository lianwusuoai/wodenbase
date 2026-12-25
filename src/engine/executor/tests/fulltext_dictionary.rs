use super::*;
use crate::engine::api::QueryEngine;

const REBUILD: &str = "ALTER TABLE t ALTER INDEX ft REBUILD WITH (dictionary='industrial'), ALGORITHM=INPLACE, LOCK=NONE";

fn rows(e: &StorageQueryEngine, sql: &str) -> Vec<Vec<String>> {
    let QueryResponse::ResultSet(rs) = e
        .execute(sql)
        .unwrap_or_else(|err| panic!("{sql}: {err}"))
        .materialize()
        .unwrap()
    else {
        panic!("expected rows: {sql}")
    };
    rs.rows
        .iter()
        .map(|row| row.iter().map(Value::to_display_string).collect())
        .collect()
}
fn ids(e: &StorageQueryEngine, table: &str, q: &str) -> Vec<String> {
    rows(
        e,
        &format!("SELECT id FROM {table} WHERE MATCH(body) AGAINST('{q}') ORDER BY id"),
    )
    .into_iter()
    .map(|r| r[0].clone())
    .collect()
}
fn meta(e: &StorageQueryEngine, table: &str) -> crate::storage::FulltextMeta {
    let t = e.database().table(table).unwrap();
    t.indexes
        .iter()
        .find(|i| i.name == "ft")
        .unwrap()
        .fulltext
        .clone()
        .unwrap()
}
fn version(e: &StorageQueryEngine) -> String {
    meta(e, "t").dictionary_revision().version.clone()
}
fn check(e: &StorageQueryEngine) {
    let checked = rows(e, "CHECK TABLE t EXTENDED");
    assert_eq!(checked[0][3], "OK", "{checked:?}");
}
fn oracle(e: &StorageQueryEngine) {
    let db = e.database();
    let tx = db.begin_read_only_txn().unwrap();
    super::fulltext_incremental::assert_corpora(e, "test.t", tx);
    db.rollback_txn(tx.txn_id).unwrap();
    check(e);
}
fn setup(e: &StorageQueryEngine, partition: &str) {
    e.execute(&format!("CREATE TABLE t(id INT PRIMARY KEY,body TEXT,active INT DEFAULT 1, FULLTEXT ft(body) WITH PARSER jieba WITH (query_mode='primary')){partition}")).unwrap();
    e.execute("INSERT INTO t(id,body) VALUES(1,'电机过热'),(2,'电机'),(3,'过热'),(4,'电机 过热')")
        .unwrap();
}
fn restore(e: &StorageQueryEngine, hash: &str) {
    e.execute(&format!(
        "ALTER TABLE t ALTER INDEX ft REBUILD WITH (dictionary_version='{hash}'), LOCK=NONE"
    ))
    .unwrap();
}

#[test]
fn jieba_dictionary_versions_replay_reopen_and_rollback() {
    let dir = tempfile::tempdir_in(crate::util::file::test_temp_dir()).unwrap();
    let (base, industrial, custom);
    {
        let e = open_strict_test_engine(dir.path());
        setup(&e, "");
        base = version(&e);
        let schema = e.database().table("t").unwrap();
        let old = meta(&e, "t");
        assert_eq!(ids(&e, "t", "电机过热"), ["1", "2", "3", "4"]);
        let plan = rows(&e, &format!("EXPLAIN {REBUILD}"));
        assert_eq!(plan[0][1], "INDEX_BUILD");
        assert_eq!(plan[0][2], "INPLACE");
        assert_eq!(version(&e), base);
        e.execute(REBUILD).unwrap();
        let current = e.database().table("t").unwrap();
        assert_eq!(schema.id, current.id);
        assert_eq!(schema.active_generation, current.active_generation);
        assert_ne!(meta(&e, "t").corpus_id, old.corpus_id);
        industrial = version(&e);
        assert_ne!(base, industrial);
        assert_eq!(
            industrial,
            "798c3e844d67f94a597be4665d8c62c9089f0bf6dcbd03cdd7aaef42284b1f87"
        );
        assert_eq!(ids(&e, "t", "电机过热"), ["1"]);
        assert_eq!(ids(&e, "t", "电机"), ["1", "2", "4"]);
        oracle(&e);
        e.execute("ALTER TABLE t ALTER INDEX `ft` REBUILD WITH (user_dictionary='智能装配单元 电机过热:0', dictionary='industrial'), LOCK=NONE").unwrap();
        custom = version(&e);
        assert_ne!(custom, industrial);
        assert_eq!(
            custom,
            "f2888225b4797f439e3066d52ca090380259c65bb743d4c918c47f3bcf2f970c"
        );
        assert_eq!(ids(&e, "t", "电机过热"), ["1", "2", "3", "4"]);
        e.execute("SET GLOBAL innodb_ft_aux_table='test/t/ft'")
            .unwrap();
        let config = rows(
            &e,
            "SELECT `KEY`,`VALUE` FROM information_schema.INNODB_FT_CONFIG",
        );
        e.execute("SET GLOBAL innodb_ft_aux_table=''").unwrap();
        for (key, val) in [
            ("dictionary_version", &custom),
            ("dictionary_previous_1", &industrial),
            ("dictionary_previous_2", &base),
        ] {
            assert!(
                config.iter().any(|r| r[0] == key && r[1] == *val),
                "{config:?}"
            );
        }
        let ddl = rows(&e, "SHOW CREATE TABLE t")[0][1].clone();
        assert!(
            ddl.contains("user_dictionary='智能装配单元:100000 电机过热:0'"),
            "{ddl}"
        );
        assert!(ddl.contains(&custom));
        e.execute(&ddl.replacen("`t`", "`replayed`", 1)).unwrap();
        assert_eq!(meta(&e, "replayed"), meta(&e, "t"));
        assert!(e
            .execute(
                &ddl.replacen("`t`", "`bad_pin`", 1)
                    .replace(&custom, &industrial)
            )
            .is_err());
        e.shutdown().unwrap();
    }
    let e = open_strict_test_engine(dir.path());
    assert_eq!(version(&e), custom);
    restore(&e, &industrial);
    assert_eq!(ids(&e, "t", "电机过热"), ["1"]);
    restore(&e, &base);
    assert_eq!(ids(&e, "t", "电机过热"), ["1", "2", "3", "4"]);
    restore(&e, &custom);
    assert_eq!(version(&e), custom);
    oracle(&e);
}

#[test]
fn jieba_dictionary_frequency_isolated_indexes_and_prepared_queries() {
    let dir = tempfile::tempdir_in(crate::util::file::test_temp_dir()).unwrap();
    let e = open_strict_test_engine(dir.path());
    for (name, freq) in [("t", 1), ("highfreq", 500000)] {
        e.execute(&format!(
            "CREATE TABLE {name}(id INT PRIMARY KEY,body TEXT)"
        ))
        .unwrap();
        e.execute(&format!(
            "INSERT INTO {name} VALUES(1,'伺服电机驱动轴'),(2,'伺服电机'),(3,'驱动轴')"
        ))
        .unwrap();
        e.execute(&format!("CREATE FULLTEXT INDEX ft ON {name}(body) WITH PARSER jieba WITH (dictionary='industrial', user_dictionary='伺服电机驱动轴:{freq}', query_mode='primary', positions=0)")).unwrap();
    }
    assert_eq!(ids(&e, "t", "伺服电机驱动轴"), ["1", "2", "3"]);
    assert_eq!(ids(&e, "highfreq", "伺服电机驱动轴"), ["1"]);
    let mut s = SessionContext::default();
    let sql = "SELECT id FROM t WHERE MATCH(body) AGAINST(?) ORDER BY id LIMIT 10";
    let plan = e.prepare_cached(&mut s, sql, 1).unwrap();
    let prepared = |session: &mut SessionContext| {
        let result = crate::engine::params::with_params(
            vec![Value::String("伺服电机驱动轴".into())],
            || {
                e.execute_prepared_statement(session, sql, (*plan).clone())
                    .unwrap()
            },
        )
        .unwrap();
        let QueryResponse::ResultSet(rs) = result.materialize().unwrap() else {
            panic!()
        };
        rs.rows.len()
    };
    assert_eq!(prepared(&mut s), 3);
    let low = version(&e);
    e.execute("ALTER TABLE t ALTER INDEX ft REBUILD WITH (dictionary='industrial',user_dictionary='伺服电机驱动轴:500000'), LOCK=NONE").unwrap();
    assert_eq!(prepared(&mut s), 1);
    assert_eq!(
        version(&e),
        meta(&e, "highfreq").dictionary_revision().version
    );
    let r=rows(&e,"SELECT FT_TOKENS(body),FT_TOKEN_TRACE(body),FT_HIGHLIGHT(body,'伺服电机驱动轴'),FT_EXPLAIN(body,'伺服电机驱动轴') FROM t WHERE id=1");
    assert!(
        r[0][0].contains("\"伺服电机驱动轴\"") && r[0][1].contains("\"伺服电机驱动轴\""),
        "{r:?}"
    );
    assert_eq!(r[0][2], "<mark>伺服电机驱动轴</mark>");
    let details: serde_json::Value = serde_json::from_str(&r[0][3]).unwrap();
    assert_eq!(details["terms"][0]["df"], 1);
    assert_eq!(
        rows(
            &e,
            "SELECT id FROM t WHERE MATCH(body) AGAINST('\"伺服电机驱动轴\"' IN BOOLEAN MODE)"
        )
        .len(),
        1
    );
    restore(&e, &low);
    assert_eq!(prepared(&mut s), 3);
    assert_eq!(ids(&e, "highfreq", "伺服电机驱动轴"), ["1"]);
    oracle(&e);
}

#[test]
fn jieba_dictionary_invalid_ddl_preserves_active_tree() {
    let dir = tempfile::tempdir_in(crate::util::file::test_temp_dir()).unwrap();
    let e = open_strict_test_engine(dir.path());
    setup(&e, "");
    let v = version(&e);
    for opts in [
        "dictionary='missing'",
        "dictionary=1",
        "dictionary='industrial',dictionary='default'",
        "user_dictionary=''",
        "user_dictionary='驱动轴:1 驱动轴:2'",
        "user_dictionary='电机:-1'",
        "user_dictionary='电机:1000001'",
        "user_dictionary='粤B12345'",
        "user_dictionary='电机:1:2'",
        "dictionary_version='unknown'",
    ] {
        for sql in [
            format!("CREATE FULLTEXT INDEX bad ON t(body) WITH PARSER jieba WITH ({opts})"),
            format!("ALTER TABLE t ALTER INDEX ft REBUILD WITH ({opts})"),
        ] {
            assert!(e.execute(&sql).is_err(), "{sql}");
        }
    }
    for parser in ["", " WITH PARSER mixed", " WITH PARSER ngram"] {
        assert!(e
            .execute(&format!(
                "CREATE FULLTEXT INDEX bad ON t(body){parser} WITH (dictionary='industrial')"
            ))
            .is_err());
    }
    e.execute("CREATE INDEX ordinary ON t(active)").unwrap();
    for sql in [
        "ALTER TABLE t ALTER INDEX ordinary REBUILD WITH (dictionary='industrial')",
        "ALTER TABLE t ALTER INDEX missing REBUILD WITH (dictionary='industrial')",
        "ALTER TABLE t ALTER INDEX ft REBUILD WITH (dictionary='industrial'),ALGORITHM=COPY",
        "ALTER TABLE t ALTER INDEX ft REBUILD WITH (dictionary='industrial'),LOCK=SHARED",
        "ALTER TABLE t ALTER INDEX ft REBUILD WITH (dictionary='industrial'),DROP INDEX ordinary",
        "ALTER TABLE t ALTER INDEX ft REBUILD WITH (query_mode='primary')",
        "ALTER TABLE t ALTER INDEX ft REBUILD WITH (dictionary_version='0000000000000000000000000000000000000000000000000000000000000000')",
    ]{assert!(e.execute(sql).is_err(),"{sql}");}
    assert_eq!(v, version(&e));
    assert_eq!(ids(&e, "t", "电机过热"), ["1", "2", "3", "4"]);
    oracle(&e);
}

#[test]
fn jieba_dictionary_rebuild_concurrent_replay_cancel_and_partition() {
    for (part, cancel) in [
        ("", true),
        ("", false),
        (" PARTITION BY HASH(id) PARTITIONS 2", false),
    ] {
        let dir = tempfile::tempdir_in(crate::util::file::test_temp_dir()).unwrap();
        let e = Arc::new(open_strict_test_engine(dir.path()));
        setup(&e, part);
        let original = version(&e);
        let hook = e.database().install_ddl_backfill_test_hook();
        let worker = e.clone();
        let ddl = std::thread::spawn(move || {
            let mut session = SessionContext::default();
            session.connection_id = 53310;
            worker.execute_with_session(&mut session, REBUILD)
        });
        let reached = hook.wait_until_reached(Duration::from_secs(10));
        let mut writer = SessionContext::default();
        writer.connection_id = 53311;
        writer.sysvars.lock_wait_timeout = Some(0);
        let writes = [
            "BEGIN",
            "UPDATE t SET body='电机过热' WHERE id=2",
            "DELETE FROM t WHERE id=3",
            "INSERT INTO t(id,body) VALUES(5,'电机过热')",
            "SAVEPOINT s",
            "DELETE FROM t WHERE id=5",
            "ROLLBACK TO s",
            "COMMIT",
        ]
        .map(|sql| e.execute_with_session(&mut writer, sql));
        let during = e.execute_with_session(
            &mut writer,
            "SELECT id FROM t WHERE MATCH(body) AGAINST('电机过热') ORDER BY id",
        );
        let cancelled = if cancel {
            e.database()
                .alter_copy_job_snapshots()
                .into_iter()
                .find(|job| job.table == "t")
                .map(|j| e.database().cancel_ddl_job(j.job_id))
        } else {
            None
        };
        hook.release();
        let result = ddl.join().unwrap();
        assert!(reached, "{result:?}");
        for write in writes {
            write.unwrap();
        }
        let QueryResponse::ResultSet(rs) = during.unwrap().materialize().unwrap() else {
            panic!()
        };
        assert_eq!(rs.rows.len(), 4, "read must use the old public tokenizer");
        let expected = if cancel {
            cancelled.unwrap().unwrap();
            assert_eq!(result.unwrap_err().code(), 1317);
            assert_eq!(original, version(&e));
            vec!["1", "2", "4", "5"]
        } else {
            result.unwrap();
            assert_ne!(original, version(&e));
            vec!["1", "2", "5"]
        };
        assert_eq!(ids(&e, "t", "电机过热"), expected);
        check(&e);
        if part.is_empty() {
            oracle(&e);
        }
        e.shutdown().unwrap();
        drop(e);
        let e = open_strict_test_engine(dir.path());
        assert_eq!(ids(&e, "t", "电机过热"), expected);
        check(&e);
    }
}

#[test]
fn jieba_dictionary_crash_child() {
    let Some(dir) = std::env::var_os("WB_TEST_JIEBA_REBUILD_DIR") else {
        return;
    };
    let e = open_strict_test_engine(std::path::Path::new(&dir));
    setup(&e, "");
    e.checkpoint().unwrap();
    let phase = std::env::var("WB_TEST_JIEBA_REBUILD_PHASE")
        .unwrap()
        .parse()
        .unwrap();
    e.database()
        .set_fulltext_retirement_crash_point_for_test(phase);
    e.execute(REBUILD).unwrap();
    panic!("expected crash hook");
}

#[test]
fn jieba_dictionary_crash_before_and_after_publication() {
    for phase in ["1", "2"] {
        let dir = tempfile::tempdir_in(crate::util::file::test_temp_dir()).unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "engine::executor::tests::fulltext_dictionary::jieba_dictionary_crash_child",
                "--nocapture",
            ])
            .env("WB_TEST_JIEBA_REBUILD_DIR", dir.path())
            .env("WB_TEST_JIEBA_REBUILD_PHASE", phase)
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(86),
            "{phase}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let e = open_strict_test_engine(dir.path());
        if phase == "1" {
            assert_eq!(ids(&e, "t", "电机过热"), ["1", "2", "3", "4"]);
        } else {
            assert_eq!(ids(&e, "t", "电机过热"), ["1"]);
        }
        oracle(&e);
    }
}

#[test]
fn jieba_dictionary_partial_multi_column_large_overlay_and_online_restart() {
    let dir = tempfile::tempdir_in(crate::util::file::test_temp_dir()).unwrap();
    let e = open_strict_test_engine(dir.path());
    let words = (0..220)
        .map(|i| {
            format!(
                "{}智能装配单元测试:10000",
                char::from_u32(0x4e00 + i).unwrap()
            )
        })
        .collect::<Vec<_>>()
        .join(" ");
    assert!(words.len() > 6000);
    e.execute("CREATE TABLE t(id INT PRIMARY KEY,body TEXT,title TEXT,active INT)")
        .unwrap();
    e.execute("INSERT INTO t VALUES(1,'电机过热','上海',1),(2,'电机','上海',1),(3,'电机过热','上海',0),(4,'过热','电机',1)").unwrap();
    e.execute(&format!("ALTER TABLE t ADD FULLTEXT ft(body,title) WITH PARSER jieba WITH (query_mode='primary', user_dictionary='{words}',stopword_list='上海',positions=0) WHERE active=1")).unwrap();
    let old = version(&e);
    e.execute(&format!("ALTER TABLE t ALTER INDEX ft REBUILD WITH (dictionary='industrial',user_dictionary='{words}'),LOCK=NONE")).unwrap();
    let new = version(&e);
    assert_ne!(new, old);
    let checked = |e: &StorageQueryEngine| {
        let get = |clause: &str, q: &str| {
            rows(
                e,
                &format!(
                    "SELECT id FROM t WHERE {clause} MATCH(body,title) AGAINST('{q}') ORDER BY id"
                ),
            )
        };
        assert_eq!(get("active=1 AND", "电机过热"), [["1"]]);
        assert_eq!(get("", "电机过热"), [["1"], ["3"]]);
        assert!(get("", "上海").is_empty());
        oracle(e);
    };
    checked(&e);
    e.shutdown().unwrap();
    drop(e);
    let e = open_strict_test_engine(dir.path());
    assert_eq!(new, version(&e));
    checked(&e);
    restore(&e, &old);
    assert_eq!(
        rows(
            &e,
            "SELECT id FROM t WHERE active=1 AND MATCH(body,title) AGAINST('电机过热') ORDER BY id"
        ),
        [["1"], ["2"], ["4"]]
    );
    oracle(&e);
}

#[test]
fn jieba_dictionary_plain_rebuild_preserves_original_order_and_shared_corpus() {
    let dir = tempfile::tempdir_in(crate::util::file::test_temp_dir()).unwrap();
    let e = open_strict_test_engine(dir.path());
    e.execute("CREATE TABLE t(id INT PRIMARY KEY,body TEXT,active INT, FULLTEXT ft(body) WITH PARSER jieba WITH (dictionary='industrial'), FULLTEXT sibling(body) WITH PARSER jieba WITH (dictionary='industrial') WHERE active=1)").unwrap();
    e.execute("INSERT INTO t VALUES(1,'电机过热',1),(2,'电机',0),(3,'其他',1)")
        .unwrap();
    let original = e.database().table("t").unwrap();
    let targets = |t: &crate::storage::TableSchema| {
        t.indexes
            .iter()
            .filter(|i| i.is_fulltext())
            .map(|i| {
                (
                    i.name.clone(),
                    i.index_id,
                    i.fulltext.as_ref().unwrap().corpus_id,
                )
            })
            .collect::<Vec<_>>()
    };
    let before = targets(&original);
    assert_eq!(before[0].2, before[1].2);
    let old = version(&e);
    let rebuild = "ALTER TABLE t ALTER INDEX ft REBUILD,LOCK=NONE";
    assert_eq!(rows(&e, &format!("EXPLAIN {rebuild}"))[0][1], "INDEX_BUILD");
    e.execute(rebuild).unwrap();
    let after = targets(&e.database().table("t").unwrap());
    assert_eq!(after[0].0, "ft");
    assert_ne!(before[0].1, after[0].1);
    assert_eq!(before[0].2, after[0].2);
    assert_eq!(before[1], after[1]);
    assert_eq!(version(&e), old);
    assert!(meta(&e, "t").jieba_dictionary.unwrap().previous.is_empty());
    oracle(&e);
    e.execute("ALTER TABLE t ALTER INDEX ft REBUILD WITH (dictionary='default')")
        .unwrap();
    let changed = targets(&e.database().table("t").unwrap());
    assert_eq!(changed[1], before[1]);
    assert_ne!(changed[0].2, before[0].2);
    e.execute("UPDATE t SET active=1,body='电机过热' WHERE id=2")
        .unwrap();
    oracle(&e);
    restore(&e, &old);
    let final_indexes = targets(&e.database().table("t").unwrap());
    assert_eq!(final_indexes[0].2, final_indexes[1].2);
    oracle(&e);
}

#[test]
fn jieba_dictionary_parallel_queries_keep_versions_isolated() {
    let dir = tempfile::tempdir_in(crate::util::file::test_temp_dir()).unwrap();
    let e = Arc::new(open_strict_test_engine(dir.path()));
    setup(&e, "");
    e.execute("CREATE TABLE other_ft(id INT PRIMARY KEY,body TEXT, FULLTEXT ft(body) WITH PARSER jieba WITH (query_mode='primary',dictionary='industrial'))").unwrap();
    e.execute("INSERT INTO other_ft SELECT id,body FROM t")
        .unwrap();
    std::thread::scope(|scope| {
        for (offset, table) in ["t", "other_ft", "t", "other_ft"].into_iter().enumerate() {
            let e = e.clone();
            scope.spawn(move || {
                let mut session = SessionContext::default();
                session.connection_id = 54000 + offset as u32;
                let sql = format!(
                    "SELECT id FROM {table} WHERE MATCH(body) AGAINST('电机过热') ORDER BY id"
                );
                for _ in 0..10 {
                    let QueryResponse::ResultSet(r) = e
                        .execute_with_session(&mut session, &sql)
                        .unwrap()
                        .materialize()
                        .unwrap()
                    else {
                        panic!()
                    };
                    assert_eq!(r.rows.len(), if table == "t" { 4 } else { 1 });
                }
            });
        }
    });
}

// More than two baseline transactions within a single overflow document.
// Distinct row ids or page counts alone cannot bound the number of locks.
fn setup_large_vocabulary(e: &StorageQueryEngine) {
    setup(e, "");
    let words = (0..4500)
        .map(|i| format!("r{i:07}"))
        .collect::<Vec<_>>()
        .join(" ");
    e.execute(&format!(
        "INSERT INTO t(id,body) VALUES(5,'{words} r0000000')"
    ))
    .unwrap();
}

#[test]
fn jieba_dictionary_baseline_cancel_with_committed_and_pending_batches() {
    let dir = tempfile::tempdir_in(crate::util::file::test_temp_dir()).unwrap();
    let e = Arc::new(open_strict_test_engine(dir.path()));
    setup_large_vocabulary(&e);
    let original = version(&e);
    let hook = e.database().install_fulltext_copy_statistics_test_hook();
    let worker = e.clone();
    let ddl = std::thread::spawn(move || {
        let mut session = SessionContext::default();
        session.connection_id = 53410;
        worker.execute_with_session(&mut session, REBUILD)
    });
    let reached = hook.wait_until_reached(Duration::from_secs(30));
    let mut writer = SessionContext::default();
    writer.connection_id = 53411;
    writer.sysvars.lock_wait_timeout = Some(0);
    let write = e.execute_with_session(
        &mut writer,
        "INSERT INTO t(id,body) VALUES(6,'电机过热 r0000000 r0004499')",
    );
    let during = version(&e);
    let cancelled = e
        .database()
        .alter_copy_job_snapshots()
        .into_iter()
        .find(|job| job.table == "t" && job.state == "INDEX_BUILD")
        .map(|job| e.database().cancel_ddl_job(job.job_id));
    hook.release();
    let result = ddl.join().unwrap();
    assert!(reached, "{result:?}");
    write.unwrap();
    assert_eq!(during, original);
    cancelled.unwrap().unwrap();
    assert_eq!(result.unwrap_err().code(), 1317);
    assert_eq!(version(&e), original);
    assert_eq!(ids(&e, "t", "电机过热"), ["1", "2", "3", "4", "6"]);
    oracle(&e);
    e.shutdown().unwrap();
    drop(e);
    let e = open_strict_test_engine(dir.path());
    assert_eq!(version(&e), original);
    e.execute(REBUILD).unwrap();
    assert_ne!(version(&e), original);
    assert_eq!(ids(&e, "t", "电机过热"), ["1", "6"]);
    assert_eq!(ids(&e, "t", "r0004499"), ["5", "6"]);
    oracle(&e);
}

#[test]
fn jieba_dictionary_baseline_mvcc_fallback_spans_batches() {
    let dir = tempfile::tempdir_in(crate::util::file::test_temp_dir()).unwrap();
    let e = Arc::new(open_strict_test_engine(dir.path()));
    setup_large_vocabulary(&e);
    let hook = e.database().install_ddl_backfill_test_hook();
    let worker = e.clone();
    let ddl = std::thread::spawn(move || {
        let mut session = SessionContext::default();
        session.connection_id = 53412;
        worker.execute_with_session(&mut session, REBUILD)
    });
    let reached = hook.wait_until_reached(Duration::from_secs(30));
    // Force the stats scan to follow undo on the same page as the LOB.
    let update = e.execute("UPDATE t SET body='电机过热 r0000000 r0004499' WHERE id=2");
    hook.release();
    let result = ddl.join().unwrap();
    assert!(reached, "{result:?}");
    update.unwrap();
    result.unwrap();
    assert_eq!(ids(&e, "t", "r0000000"), ["2", "5"]);
    assert_eq!(ids(&e, "t", "电机过热"), ["1", "2"]);
    oracle(&e);
}

#[test]
fn jieba_dictionary_baseline_crash_child() {
    let Some(dir) = std::env::var_os("WB_TEST_JIEBA_BATCH_DIR") else {
        return;
    };
    let e = open_strict_test_engine(std::path::Path::new(&dir));
    setup_large_vocabulary(&e);
    e.checkpoint().unwrap();
    e.execute(REBUILD).unwrap();
    panic!("expected an intermediate baseline commit");
}

#[test]
fn jieba_dictionary_baseline_crash_after_first_commit_then_retry() {
    let dir = tempfile::tempdir_in(crate::util::file::test_temp_dir()).unwrap();
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "engine::executor::tests::fulltext_dictionary::jieba_dictionary_baseline_crash_child",
            "--nocapture",
        ])
        .env("WB_TEST_JIEBA_BATCH_DIR", dir.path())
        .env("WB_FT_TEST_CRASH_AFTER_BASELINE_BATCH", "1")
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(88),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let e = open_strict_test_engine(dir.path());
    assert_eq!(ids(&e, "t", "电机过热"), ["1", "2", "3", "4"]);
    oracle(&e);
    e.execute(REBUILD).unwrap();
    assert_eq!(ids(&e, "t", "电机过热"), ["1"]);
    oracle(&e);
    e.shutdown().unwrap();
    drop(e);
    let e = open_strict_test_engine(dir.path());
    assert_eq!(ids(&e, "t", "r0004499"), ["5"]);
    oracle(&e);
}
