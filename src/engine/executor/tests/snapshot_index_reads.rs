//! Compare access paths against the same snapshot while keys change hands.
use super::support::{execute_materialized, result_rows};
use super::*;
use crate::engine::executor::select::plan::INLJ_PROBE_BLOOM_BUILDS;
use crate::engine::executor::vec::config::{with_vec_mode, VecMode};
use std::sync::atomic::Ordering;

fn fixture() -> (tempfile::TempDir, StorageQueryEngine) {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    engine
        .execute(
            "CREATE TABLE items(id INT PRIMARY KEY, code VARCHAR(16) NOT NULL, \
             n INT NOT NULL, bucket INT NOT NULL, payload INT, UNIQUE KEY by_code(code,n), \
             KEY by_bucket(bucket,id), KEY by_group(n,bucket,id))",
        )
        .unwrap();
    engine
        .execute("CREATE TABLE requests(id INT PRIMARY KEY, code VARCHAR(16) NOT NULL)")
        .unwrap();
    engine
        .execute("CREATE TABLE buckets(b INT PRIMARY KEY)")
        .unwrap();
    engine
        .execute("INSERT INTO buckets VALUES (0),(1)")
        .unwrap();
    let items = (1..=300)
        .map(|i| format!("({i},'k{i}',1,1,{i})"))
        .collect::<Vec<_>>()
        .join(",");
    engine
        .execute(&format!("INSERT INTO items VALUES {items}"))
        .unwrap();
    engine
        .execute("INSERT INTO requests SELECT id,code FROM items")
        .unwrap();
    engine
        .execute("ANALYZE TABLE items, requests, buckets")
        .unwrap();
    (dir, engine)
}

fn read(engine: &StorageQueryEngine, session: &mut SessionContext, sql: &str) -> Vec<Vec<Value>> {
    result_rows(execute_materialized(engine, session, sql).unwrap())
}

fn snapshot(engine: &StorageQueryEngine, sql: &str, path: &str) -> SessionContext {
    let mut reader = SessionContext::default();
    let plan = read(engine, &mut reader, &format!("EXPLAIN FORMAT=TREE {sql}"));
    assert!(format!("{plan:?}").contains(path), "{plan:?}");
    engine
        .execute_with_session(
            &mut reader,
            "SET SESSION TRANSACTION ISOLATION LEVEL REPEATABLE READ",
        )
        .unwrap();
    engine
        .execute_with_session(&mut reader, "START TRANSACTION WITH CONSISTENT SNAPSHOT")
        .unwrap();
    reader
}

fn moved_bucket(sql: &str, path: &str, count: usize) {
    for mode in [VecMode::Off, VecMode::On] {
        let (_dir, engine) = fixture();
        with_vec_mode(mode, || {
            let mut rr = snapshot(&engine, sql, path);
            let mut writer = SessionContext::default();
            let mut rc = SessionContext::default();
            let expected = read(&engine, &mut rr, sql);
            assert_eq!(expected.len(), count);
            for end in ["ROLLBACK", "COMMIT"] {
                engine.execute_with_session(&mut writer, "BEGIN").unwrap();
                engine
                    .execute_with_session(&mut writer, "UPDATE items SET bucket=0 WHERE id=3")
                    .unwrap();
                assert_eq!(read(&engine, &mut rc, sql), expected, "uncommitted key");
                engine.execute_with_session(&mut writer, end).unwrap();
                assert_eq!(
                    read(&engine, &mut rr, sql),
                    expected,
                    "snapshot after {end}"
                );
            }
            let mut current = expected.clone();
            let changed = current
                .iter_mut()
                .find(|row| row[0] == Value::Int(3))
                .unwrap();
            assert_eq!(changed[1], Value::Int(1));
            changed[1] = Value::Int(0);
            assert_eq!(read(&engine, &mut rc, sql), current);
        });
    }
}

#[test]
fn snapshot_covering_in() {
    moved_bucket(
        "SELECT id,bucket FROM items FORCE INDEX(by_bucket) WHERE bucket IN (0,1,1) AND id=3",
        "Index multi lookup",
        1,
    );
}

#[test]
fn snapshot_covering_subquery() {
    moved_bucket(
        "SELECT id,bucket FROM items FORCE INDEX(by_group) \
         WHERE n=1 AND id<=10 AND bucket IN (SELECT b FROM buckets) ORDER BY id",
        "with IN subquery",
        10,
    );
}

#[test]
fn snapshot_join_key_transfer() {
    let (_dir, engine) = fixture();
    let sql = "SELECT i.id,i.payload FROM items i JOIN requests r ON i.code=r.code WHERE r.id=3";
    let mut rr = snapshot(&engine, sql, "Index nested loop join");
    let original = vec![vec![Value::Int(3), Value::Int(3)]];
    assert_eq!(read(&engine, &mut rr, sql), original);
    engine
        .execute("UPDATE items SET code='gone' WHERE id=3")
        .unwrap();
    engine
        .execute("UPDATE items SET code='k3' WHERE id=4")
        .unwrap();
    assert_eq!(read(&engine, &mut rr, sql), original);
    assert_eq!(
        read(&engine, &mut SessionContext::default(), sql),
        vec![vec![Value::Int(4), Value::Int(4)]]
    );
    engine
        .execute("DELETE FROM items WHERE id IN (3,4)")
        .unwrap();
    assert_eq!(read(&engine, &mut rr, sql), original);
}

#[test]
fn snapshot_batched_join_retired_prefix() {
    let _guard = test_env_lock();
    with_test_env(
        &[
            ("WB_INLJ_BATCH_MIN_LEFT_ROWS", Some("8")),
            ("WB_INLJ_OUTER_PARALLEL_THRESHOLD", Some("100000")),
            ("WB_INLJ_PROBE_BLOOM", Some("on")),
            ("WB_INLJ_PROBE_BLOOM_MIN_KEYS", Some("8")),
        ],
        || {
            let (_dir, engine) = fixture();
            let sql = "SELECT /*+ NO_HASH_JOIN(r,i) */ r.id,i.payload \
                       FROM requests r STRAIGHT_JOIN items i FORCE INDEX(by_code) \
                       ON i.code=r.code WHERE r.id<=32 ORDER BY r.id";
            let mut rr = snapshot(&engine, sql, "Index nested loop join");
            let before = INLJ_PROBE_BLOOM_BUILDS.load(Ordering::Relaxed);
            let expected = read(&engine, &mut rr, sql);
            assert_eq!(expected.len(), 32);
            assert!(INLJ_PROBE_BLOOM_BUILDS.load(Ordering::Relaxed) > before);
            engine
                .execute("DELETE FROM items WHERE id BETWEEN 2 AND 8")
                .unwrap();
            assert_eq!(read(&engine, &mut rr, sql), expected);
        },
    );
}

#[test]
fn snapshot_partition_local_keys_survive_moves() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    engine
        .execute(
            "CREATE TABLE part_items(id INT PRIMARY KEY, s INT, KEY k(s,id)) \
         PARTITION BY RANGE(id) (PARTITION p0 VALUES LESS THAN(10), \
         PARTITION p1 VALUES LESS THAN(20))",
        )
        .unwrap();
    engine
        .execute("INSERT INTO part_items VALUES (1,1),(11,1)")
        .unwrap();
    let sql = "SELECT id,s FROM part_items FORCE INDEX(k) WHERE s IN (0,1) AND id=11";
    let mut rr = snapshot(&engine, sql, "Index multi lookup");
    let original = vec![vec![Value::Int(11), Value::Int(1)]];
    assert_eq!(read(&engine, &mut rr, sql), original);
    // Both partitions start with the same physical row ID.
    for id in [11, 1] {
        engine
            .execute(&format!("UPDATE part_items SET s=0 WHERE id={id}"))
            .unwrap();
        assert_eq!(read(&engine, &mut rr, sql), original);
        assert_eq!(
            read(
                &engine,
                &mut rr,
                "SELECT id,s FROM part_items FORCE INDEX(k) WHERE s IN (0,1) ORDER BY id"
            ),
            vec![
                vec![Value::Int(1), Value::Int(1)],
                vec![Value::Int(11), Value::Int(1)]
            ]
        );
    }
}
