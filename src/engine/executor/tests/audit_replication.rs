use super::*;

fn rows(e: &StorageQueryEngine, sql: &str) -> Vec<Vec<Value>> {
    let QueryResponse::ResultSet(result) = e.execute(sql).unwrap().materialize().unwrap() else {
        panic!("expected rows");
    };
    result.rows
}

fn assert_metadata(e: &StorageQueryEngine, published: bool) {
    let t = e.database().table("test.t").unwrap();
    let v = &t.columns[t.column_index("v").unwrap()];
    assert_eq!(v.nullable, !published);
    assert_eq!(v.default, Some(Value::Int(if published { 7 } else { 3 })));
    assert_eq!(t.comment, if published { "published" } else { "" });
    assert_eq!(
        t.columns[t.column_index("body").unwrap()].invisible,
        published
    );
    assert_eq!(
        t.indexes.iter().find(|i| i.name == "vi").unwrap().visible,
        !published
    );
    assert_eq!(t.check_constraints.len(), usize::from(published));
}

const MIXED: &str = "ALTER TABLE t MODIFY v INT NOT NULL,ALTER COLUMN v SET DEFAULT 7,ALTER COLUMN body SET INVISIBLE,ALTER INDEX vi INVISIBLE,ADD CONSTRAINT positive CHECK(v>0),COMMENT='published',LOCK=NONE";

fn setup(e: &StorageQueryEngine, partition: &str) {
    e.execute(&format!("CREATE TABLE t(id INT PRIMARY KEY,v INT DEFAULT 3,body TEXT,INDEX vi(v),FULLTEXT ft(body)){partition}")).unwrap();
    e.execute("INSERT INTO t VALUES(1,10,'quartz amber'),(2,20,'ruby quartz')")
        .unwrap();
}

fn run_compound_replication(partition: &str) {
    let dir = tempfile::tempdir_in(crate::util::file::test_temp_dir()).unwrap();
    let source = open_strict_test_engine(dir.path());
    setup(&source, partition);
    assert_metadata(&source, false);
    source.checkpoint().unwrap();
    let rd = tempfile::tempdir_in(crate::util::file::test_temp_dir()).unwrap();
    crate::util::file::copy_fixture_tree(dir.path(), rd.path()).unwrap();
    let mut role = crate::repl::role::RoleState::new_standalone();
    role.role = crate::repl::role::Role::Replica;
    crate::repl::role::save(rd.path(), &role).unwrap();
    let replica = open_strict_test_engine(rd.path());
    let stale = replica.database().table("test.t").unwrap();
    let db = source.database_for_replication();
    let start = db.wal_log().lock().next_lsn();
    source.execute(MIXED).unwrap();
    source
        .execute("UPDATE t SET v=12,body='quartz violet' WHERE id=1")
        .unwrap();
    let log = db.wal_log();
    let safe = log.lock().next_lsn() - 1;
    crate::wal::LogManager::sync_durable_to(&log, safe).unwrap();
    let target = replica.database_for_replication().clone();
    let mut applier = crate::repl::replica::applier::Applier::with_database(
        rd.path(),
        target.wal_log(),
        target.clone(),
        crate::repl::replica::progress::ReplicaProgress::default(),
    );
    let mut reader = crate::wal::WalReader::open(&log, start).unwrap();
    while let Some(chunk) = reader.next_chunk(safe, 1 << 20).unwrap() {
        applier.apply_chunk(&chunk, &role.node_uuid, 1).unwrap();
    }
    assert_metadata(&replica, true);
    assert_eq!(
        rows(&replica, "SELECT id,v,body FROM t ORDER BY id"),
        rows(&source, "SELECT id,v,body FROM t ORDER BY id")
    );
    target.set_physical_replica_mode(false).unwrap();
    let txn = target.begin_txn().unwrap();
    let write = target.insert_bound_primary_test_row(
        txn,
        &stale,
        vec![Value::Int(99), Value::Null, Value::String("stale".into())],
    );
    target.rollback_txn(txn.txn_id).unwrap();
    let err = write.unwrap_err();
    assert_eq!(err.code(), 1412, "{partition}: {err:?}");
    drop(applier);
    drop(target);
    drop(replica);
    let replica = open_strict_cold_metadata_engine(rd.path());
    assert_metadata(&replica, true);
    assert_eq!(
        rows(&replica, "SELECT id,v FROM t ORDER BY id"),
        rows(&source, "SELECT id,v FROM t ORDER BY id")
    );
}

#[test]
fn compound_validation_native_replica_replays_complete_definition_and_write_floor() {
    run_compound_replication(" PARTITION BY HASH(id) PARTITIONS 2");
}

#[test]
fn compound_validation_native_replica_rejects_stale_ordinary_table_binding() {
    run_compound_replication("");
}
