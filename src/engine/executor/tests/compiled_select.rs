//! Differential + behavioural tests for the prepared-handle compiled SELECT
//! memo (`crate::engine::executor::compiled_select`). The cached path
//! must produce byte-identical results to the legacy clone+dispatch
//! prepared path, reuse a single compiled plan across executes, recompile
//! after DDL, and decline (fall back) for shapes it does not model.

use super::*;
use crate::engine::api::{PreparedSelectMemoState, QueryEngine};

#[test]
fn prepared_prefix_scalar_aggregate_uses_existing_fused_kernel() {
    let dir = tempfile::tempdir_in("/tmp/mydb").unwrap();
    let engine = open_test_engine(dir.path());
    engine.execute("CREATE TABLE prefix_agg(tenant INT, id INT, amount DECIMAL(18,4), PRIMARY KEY(tenant,id))").unwrap();
    engine
        .execute("INSERT INTO prefix_agg VALUES(1,1,1.2500),(1,2,NULL),(1,3,-0.1250),(2,1,NULL)")
        .unwrap();
    let sql = "SELECT SUM(amount) FROM prefix_agg WHERE tenant=?";
    let mut session = SessionContext::default();
    let parsed = engine.prepare_cached(&mut session, sql, 1).unwrap();
    let mut state = PreparedSelectMemoState::default();
    for tenant in [1, 2, 3, 1] {
        let params = [Value::Int(tenant)];
        let response = compiled(&engine, &mut session, &mut state, &parsed, sql, &params)
            .unwrap()
            .unwrap();
        assert!(
            matches!(response, QueryResponse::ResultSet(_)),
            "small prefix aggregate should finish without a streaming worker"
        );
        let expected = crate::engine::executor::vec::config::with_vec_mode(
            crate::engine::executor::vec::config::VecMode::On,
            || rows_of(legacy(&engine, &mut session, &parsed, sql, &params).unwrap()),
        );
        assert_eq!(rows_of(response), expected);
        let PreparedSelectMemoState::Ready(memo) = &state else {
            panic!("expected compiled aggregate");
        };
        assert!(
            matches!(
                memo.compiled.executable.as_ref(),
                crate::engine::cache::CompiledOperator::StreamingIndexPrefixSum
            ),
            "prefix aggregate did not reuse the fused kernel: {:?}",
            memo.compiled.executable
        );
    }
}

#[test]
fn prefix_scalar_aggregate_rechecks_mvcc_keys_and_finalization() {
    let dir = tempfile::tempdir_in("/tmp/mydb").unwrap();
    let engine = open_test_engine(dir.path());
    engine.execute("CREATE TABLE prefix_versions(tenant INT,id INT,amount DECIMAL(18,4),PRIMARY KEY(tenant,id))").unwrap();
    engine
        .execute(
            "INSERT INTO prefix_versions VALUES(1,1,1.2500),(1,2,NULL),(1,3,-0.1250),(2,1,NULL)",
        )
        .unwrap();
    let mut reader = SessionContext::default();
    let mut writer = SessionContext::default();
    engine.execute_with_session(&mut reader, "BEGIN").unwrap();
    let queries = [
        "SELECT SUM(amount) FROM prefix_versions WHERE tenant=?",
        "SELECT AVG(amount) FROM prefix_versions WHERE tenant=? AND id>1",
        "SELECT COUNT(amount) FROM prefix_versions WHERE tenant=?",
        "SELECT MIN(amount) FROM prefix_versions WHERE tenant=?",
        "SELECT MAX(amount) FROM prefix_versions WHERE tenant=?",
        "SELECT SUM(amount) FROM prefix_versions WHERE tenant=? LIMIT 0",
        "SELECT SUM(amount) FROM prefix_versions WHERE tenant=? LIMIT 1 OFFSET 1",
        "SELECT COUNT(DISTINCT amount) FROM prefix_versions WHERE tenant=?",
    ];
    let plans = queries
        .iter()
        .map(|sql| engine.prepare_cached(&mut reader, sql, 1).unwrap())
        .collect::<Vec<_>>();
    let mut states = (0..queries.len())
        .map(|_| PreparedSelectMemoState::default())
        .collect::<Vec<_>>();
    for phase in 0..4 {
        match phase {
            1 => {
                engine.execute_with_session(&mut writer, "BEGIN").unwrap();
                engine
                    .execute_with_session(
                        &mut writer,
                        "UPDATE prefix_versions SET tenant=9,amount=99 WHERE tenant=1 AND id=1",
                    )
                    .unwrap();
                engine
                    .execute_with_session(
                        &mut writer,
                        "DELETE FROM prefix_versions WHERE tenant=1 AND id=3",
                    )
                    .unwrap();
            }
            2 => {
                engine
                    .execute_with_session(&mut writer, "ROLLBACK")
                    .unwrap();
            }
            3 => {
                engine
                    .execute("ALTER TABLE prefix_versions ADD COLUMN extra INT DEFAULT 7")
                    .unwrap();
            }
            _ => {}
        }
        for (i, sql) in queries.iter().enumerate() {
            let params = [Value::Int(1)];
            let actual = rows_of(
                compiled(
                    &engine,
                    &mut reader,
                    &mut states[i],
                    &plans[i],
                    sql,
                    &params,
                )
                .unwrap()
                .unwrap(),
            );
            let expected = crate::engine::executor::vec::config::with_vec_mode(
                crate::engine::executor::vec::config::VecMode::On,
                || rows_of(legacy(&engine, &mut reader, &plans[i], sql, &params).unwrap()),
            );
            assert_eq!(actual, expected, "phase={phase}, {sql}");
        }
        if phase == 2 {
            engine.execute_with_session(&mut reader, "COMMIT").unwrap();
        }
    }
}

#[test]
fn prefix_sum_streams_a_growing_prefix_under_an_old_small_plan() {
    let dir = tempfile::tempdir_in("/tmp/mydb").unwrap();
    let engine = open_test_engine(dir.path());
    engine.execute("CREATE TABLE prefix_growth(tenant INT,id INT,amount DECIMAL(18,4),PRIMARY KEY(tenant,id))").unwrap();
    engine
        .execute("INSERT INTO prefix_growth VALUES(1,1,1.0000),(1,2,NULL)")
        .unwrap();
    let sql = "SELECT SUM(amount) FROM prefix_growth WHERE tenant=?";
    let mut session = SessionContext::default();
    let parsed = engine.prepare_cached(&mut session, sql, 1).unwrap();
    let mut state = PreparedSelectMemoState::default();
    compiled(
        &engine,
        &mut session,
        &mut state,
        &parsed,
        sql,
        &[Value::Int(1)],
    )
    .unwrap()
    .unwrap();
    let PreparedSelectMemoState::Ready(memo) = &state else {
        panic!("expected memo")
    };
    let cached = Arc::clone(&memo.compiled);
    let select = Arc::clone(&memo.presentation_select);
    assert!(matches!(
        cached.executable.as_ref(),
        crate::engine::cache::CompiledOperator::StreamingIndexPrefixSum
    ));
    // Reverse insertion makes the physical RowId order differ from key order
    // in every chunk. Preserve the old small plan while growing its input.
    for batch in (0..16).rev() {
        let values = (0..256)
            .rev()
            .map(|n| format!("(1,{},2.0000)", 3 + batch * 256 + n))
            .collect::<Vec<_>>()
            .join(",");
        engine
            .execute(&format!("INSERT INTO prefix_growth VALUES {values}"))
            .unwrap();
    }
    let db = engine.db_handle();
    let (txn, _snapshot) =
        db.read_only_statement_view_with_guard(crate::storage::IsolationLevel::ReadCommitted, None);
    let before = crate::engine::executor::mem_budget::controlled_memory_snapshot().2[1];
    let actual = crate::engine::params::with_params(vec![Value::Int(1)], || {
        crate::engine::executor::select::simple::execute_streaming_prefix_sum(
            db,
            txn,
            &select,
            &cached.physical,
        )
    })
    .unwrap()
    .unwrap();
    assert_eq!(actual.rows[0][0].to_display_string(), "8193.0000");
    assert_eq!(
        crate::engine::executor::mem_budget::controlled_memory_snapshot().2[1],
        before,
        "cursor/sort scratch must be released after the operation"
    );
    let expected = crate::engine::executor::vec::config::with_vec_mode(
        crate::engine::executor::vec::config::VecMode::On,
        || {
            rows_of(
                engine
                    .execute("SELECT SUM(amount) FROM prefix_growth WHERE tenant=1")
                    .unwrap(),
            )
        },
    );
    assert_eq!(actual.rows, expected);
}

fn rows_of(resp: QueryResponse) -> Vec<Vec<Value>> {
    match resp.materialize().expect("compiled SELECT materializes") {
        QueryResponse::ResultSet(rs) => rs.rows,
        other => panic!("expected a result set, got {other:?}"),
    }
}

/// Run `sql`+`params` through the compile-once compiled path.
fn compiled(
    engine: &StorageQueryEngine,
    session: &mut SessionContext,
    state: &mut PreparedSelectMemoState,
    parsed: &std::sync::Arc<Statement>,
    sql: &str,
    params: &[Value],
) -> Option<Result<QueryResponse, QueryError>> {
    engine.execute_prepared_select(session, state, parsed, sql, params)
}

/// Run the same prepared statement through the legacy clone+dispatch path
/// (with the bind parameters installed in the thread-local context), as the
/// differential oracle.
fn legacy(
    engine: &StorageQueryEngine,
    session: &mut SessionContext,
    parsed: &std::sync::Arc<Statement>,
    sql: &str,
    params: &[Value],
) -> Result<QueryResponse, QueryError> {
    crate::engine::params::with_params(params.to_vec(), || {
        engine
            .execute_prepared_statement(session, sql, (**parsed).clone())
            .expect("legacy prepared path ran")
    })
    .and_then(QueryResponse::materialize)
}

#[test]
fn prepared_compact_ranges_rebind_bounds_across_domains_and_pending_writes() {
    let dir = tempfile::tempdir_in("/tmp/mydb").unwrap();
    let engine = open_test_engine(dir.path());
    engine
        .execute("CREATE TABLE range_bindings(id BIGINT PRIMARY KEY, n BIGINT NULL, c VARCHAR(20), UNIQUE KEY n_index(n))")
        .unwrap();
    let values = (-160..160)
        .map(|id| {
            format!(
                "({id},{},'value{}')",
                if id % 7 == 0 {
                    "NULL".into()
                } else {
                    id.to_string()
                },
                id % 13
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    engine
        .execute(&format!("INSERT INTO range_bindings VALUES {values}"))
        .unwrap();
    engine.execute("ANALYZE TABLE range_bindings").unwrap();
    let mut writer = SessionContext::default();
    engine.execute_with_session(&mut writer, "BEGIN").unwrap();
    engine
        .execute_with_session(
            &mut writer,
            "UPDATE range_bindings SET id=500,n=999 WHERE id=50",
        )
        .unwrap();
    engine
        .execute_with_session(&mut writer, "UPDATE range_bindings SET n=200 WHERE id=7")
        .unwrap();
    let mut reader = SessionContext::default();
    for sql in [
        "SELECT id,c FROM range_bindings FORCE INDEX(PRIMARY) WHERE id BETWEEN ? AND ?",
        "SELECT c FROM range_bindings FORCE INDEX(PRIMARY) WHERE id BETWEEN ? AND ? ORDER BY c",
        "SELECT DISTINCT c FROM range_bindings FORCE INDEX(PRIMARY) WHERE id BETWEEN ? AND ? ORDER BY c",
        "SELECT id,n FROM range_bindings FORCE INDEX(PRIMARY) WHERE id BETWEEN ? AND ? AND n NOT BETWEEN -20 AND 20 ORDER BY id",
        "SELECT id,c FROM range_bindings FORCE INDEX(n_index) WHERE n BETWEEN ? AND ? ORDER BY id",
    ] {
        let parsed = engine.prepare_cached(&mut reader, sql, 2).unwrap();
        let mut state = PreparedSelectMemoState::default();
        let mut used_compact = false;
        for params in [
            [Value::Int(-100), Value::Int(100)],
            [Value::Int(-100), Value::Int(300)],
            [Value::Int(-120), Value::Int(-30)],
            [Value::Int(90), Value::Int(-90)],
            [Value::UInt(0), Value::UInt(u64::MAX)],
            [Value::String("-70".into()), Value::String("70".into())],
            [Value::Float(-60.5), Value::Float(60.5)],
            [Value::Null, Value::Int(100)],
            [Value::Int(-100), Value::Null],
            [Value::Int(i64::MIN), Value::Int(i64::MAX)],
            [Value::Int(-100), Value::Int(100)],
        ] {
            let response = crate::engine::api::with_shared_result_metadata(|| compiled(&engine, &mut reader, &mut state, &parsed, sql, &params)).unwrap().unwrap();
            used_compact |= matches!(response, QueryResponse::SharedResultSet(_));
            let actual = rows_of(response);
            let expected = rows_of(legacy(&engine, &mut reader, &parsed, sql, &params).unwrap());
            assert_eq!(actual, expected, "{sql}, {params:?}");
        }
        assert!(used_compact, "the protocol's compact range route must run: {sql}");
    }
    engine
        .execute_with_session(&mut writer, "ROLLBACK")
        .unwrap();
    assert_eq!(
        rows_of(
            engine
                .execute("SELECT id,n FROM range_bindings WHERE id=50")
                .unwrap()
        ),
        vec![vec![Value::Int(50), Value::Int(50)]]
    );
}

#[test]
fn prepared_compact_unsigned_ranges_keep_full_width_integer_bounds() {
    let dir = tempfile::tempdir_in("/tmp/mydb").unwrap();
    let engine = open_test_engine(dir.path());
    engine
        .execute("CREATE TABLE unsigned_ranges(id BIGINT UNSIGNED PRIMARY KEY, payload INT NULL)")
        .unwrap();
    let values = (u64::MAX - 127..=u64::MAX)
        .map(|id| format!("({id},42)"))
        .collect::<Vec<_>>()
        .join(",");
    engine
        .execute(&format!(
            "INSERT INTO unsigned_ranges VALUES (0,NULL),{values}"
        ))
        .unwrap();
    let mut writer = SessionContext::default();
    engine.execute_with_session(&mut writer, "BEGIN").unwrap();
    engine
        .execute_with_session(
            &mut writer,
            "UPDATE unsigned_ranges SET id=1 WHERE id=18446744073709551615",
        )
        .unwrap();
    let sql =
        "SELECT id,payload FROM unsigned_ranges FORCE INDEX(PRIMARY) WHERE id BETWEEN ? AND ? ORDER BY id";
    let mut reader = SessionContext::default();
    let parsed = engine.prepare_cached(&mut reader, sql, 2).unwrap();
    let mut state = PreparedSelectMemoState::default();
    let mut used_compact = false;
    for params in [
        [Value::UInt(u64::MAX - 127), Value::UInt(u64::MAX)],
        [Value::Int(i64::MIN), Value::UInt(u64::MAX)],
        [Value::UInt(u64::MAX - 99), Value::UInt(u64::MAX - 1)],
        [Value::UInt(u64::MAX), Value::UInt(0)],
        [Value::Null, Value::UInt(u64::MAX)],
    ] {
        let response = crate::engine::api::with_shared_result_metadata(|| {
            compiled(&engine, &mut reader, &mut state, &parsed, sql, &params)
        })
        .unwrap()
        .unwrap();
        used_compact |= matches!(response, QueryResponse::SharedResultSet(_));
        let actual = rows_of(response);
        let expected = rows_of(legacy(&engine, &mut reader, &parsed, sql, &params).unwrap());
        assert_eq!(actual, expected, "{params:?}");
    }
    assert!(
        used_compact,
        "the protocol's compact unsigned range route must run"
    );
    engine
        .execute_with_session(&mut writer, "ROLLBACK")
        .unwrap();
}

#[test]
fn prepared_zone_map_costing_keeps_runtime_parameters_after_recompile() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    engine
        .execute("CREATE TABLE zone_params (id INT PRIMARY KEY, c CHAR(120), pad CHAR(200)) ZONE_SIZE=64K")
        .unwrap();
    for base in (0..1024).step_by(128) {
        let values = (base..base + 128)
            .map(|id| format!("({id},'{id:08}','{}')", "x".repeat(200)))
            .collect::<Vec<_>>()
            .join(",");
        engine
            .execute(&format!("INSERT INTO zone_params VALUES {values}"))
            .unwrap();
    }
    engine.execute("ANALYZE TABLE zone_params").unwrap();
    let mut session = SessionContext::default();
    let sql = "SELECT * FROM zone_params WHERE c=?";
    let parsed = engine.prepare_cached(&mut session, sql, 1).unwrap();
    let mut state = PreparedSelectMemoState::default();

    for invalidate in [false, true] {
        if invalidate {
            engine.execute("ANALYZE TABLE zone_params").unwrap();
        }
        for (value, expected_id) in [
            ("abc", None),
            ("00000000", Some(0)),
            ("00001023", Some(1023)),
            ("abce", None),
        ] {
            let candidates_before = zone_candidate_generations(&engine);
            let rows = rows_of(
                compiled(
                    &engine,
                    &mut session,
                    &mut state,
                    &parsed,
                    sql,
                    &[Value::String(value.into())],
                )
                .expect("compiled parameterized scan")
                .unwrap(),
            );
            assert_eq!(rows.len(), usize::from(expected_id.is_some()), "{value}");
            if let Some(id) = expected_id {
                assert_eq!(rows[0][0], Value::Int(id));
            }
            assert!(
                zone_candidate_generations(&engine) > candidates_before,
                "compiled scan must execute Zone Map candidates for {value}"
            );
            if let PreparedSelectMemoState::Ready(memo) = &state {
                assert!(
                    memo.compiled.physical.any(|node| match node {
                        crate::planner::PhysicalPlan::ZoneMapScan {
                            filter: Some(filter),
                            ..
                        }
                        | crate::planner::PhysicalPlan::ParallelZoneMapScan {
                            filter: Some(filter),
                            ..
                        } => {
                            crate::parser::visit::any_expr(filter, |expr| {
                                matches!(expr, Expr::Placeholder(_))
                            })
                        }
                        _ => false,
                    }),
                    "cached Zone Map filter must retain placeholders"
                );
            } else {
                assert!(matches!(state, PreparedSelectMemoState::Uncached(_)));
            }
        }
    }
}

fn zone_candidate_generations(engine: &StorageQueryEngine) -> u64 {
    engine
        .db_for_tests()
        .zone_map_status_rows()
        .into_iter()
        .find(|(name, _)| *name == "zone_map_candidate_generations")
        .unwrap()
        .1
        .parse()
        .unwrap()
}

#[test]
fn uncached_prepared_zone_map_costing_keeps_runtime_parameters_after_recompile() {
    with_test_env(&[("WB_PLAN_CACHE", Some("off"))], || {
        prepared_zone_map_costing_keeps_runtime_parameters_after_recompile();
    });
}

#[test]
fn prepared_zone_map_costing_handles_compound_predicates_and_value_domains() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    engine.execute("CREATE TABLE zone_domains (n INT, s VARCHAR(32), b VARBINARY(32), d DECIMAL(10,2), dt DATE, pad CHAR(200)) ZONE_SIZE=64K").unwrap();
    for base in (0..1024).step_by(128) {
        let values = (base..base + 128)
            .map(|id| {
                format!(
                    "({id},'{id:08}','{id:08}',{id}.25,'2026-10-14','{}')",
                    "x".repeat(200)
                )
            })
            .collect::<Vec<_>>()
            .join(",");
        engine
            .execute(&format!("INSERT INTO zone_domains VALUES {values}"))
            .unwrap();
    }
    engine.execute("ANALYZE TABLE zone_domains").unwrap();
    let string = |v: &str| Value::String(v.into());
    let cases = [
        ("n = ?", vec![Value::Int(-1)], vec![Value::Int(17)]),
        (
            "n BETWEEN ? AND ?",
            vec![Value::Int(-3), Value::Int(-1)],
            vec![Value::Int(17), Value::Int(19)],
        ),
        (
            "n IN (?, ?)",
            vec![Value::Int(-3), Value::Int(-1)],
            vec![Value::Int(17), Value::Int(19)],
        ),
        (
            "n = ? OR n = ?",
            vec![Value::Int(-3), Value::Int(-1)],
            vec![Value::Int(17), Value::Int(19)],
        ),
        ("n = ? + 1", vec![Value::Int(-3)], vec![Value::Int(17)]),
        (
            "s = CONCAT(?, ?)",
            vec![string("abs"), string("ent")],
            vec![string("0000"), string("0017")],
        ),
        (
            "s LIKE ?",
            vec![string("absent%")],
            vec![string("0000001%")],
        ),
        (
            "b = ?",
            vec![Value::Bytes(b"absent".to_vec())],
            vec![Value::Bytes(b"00000017".to_vec())],
        ),
        (
            "d = ?",
            vec![Value::Decimal("-1.25".into())],
            vec![Value::Decimal("17.25".into())],
        ),
        (
            "dt = ?",
            vec![Value::Date(
                crate::storage::parse_date_to_days_bytes(b"2025-01-01").unwrap(),
            )],
            vec![Value::Date(
                crate::storage::parse_date_to_days_bytes(b"2026-10-14").unwrap(),
            )],
        ),
        ("s <=> ?", vec![Value::Null], vec![string("00000017")]),
    ];
    let mut session = SessionContext::default();
    for (predicate, missing, present) in cases {
        let sql = format!("SELECT n FROM zone_domains WHERE {predicate} ORDER BY n");
        let parsed = engine
            .prepare_cached(&mut session, &sql, missing.len())
            .unwrap();
        let mut state = PreparedSelectMemoState::default();
        let oracle_sql = format!("SELECT /*+ NO_ZONE_MAP(zone_domains) */ n FROM zone_domains WHERE {predicate} ORDER BY n");
        let oracle = engine
            .prepare_cached(&mut session, &oracle_sql, missing.len())
            .unwrap();
        for (index, params) in [missing.clone(), present, missing].into_iter().enumerate() {
            let before = zone_candidate_generations(&engine);
            let actual = rows_of(
                compiled(&engine, &mut session, &mut state, &parsed, &sql, &params)
                    .unwrap()
                    .unwrap(),
            );
            if index == 0 {
                assert!(actual.is_empty(), "{predicate}");
                assert!(
                    zone_candidate_generations(&engine) > before,
                    "missing bindings must use Zone Map: {predicate}"
                );
            }
            assert_eq!(
                actual,
                rows_of(legacy(&engine, &mut session, &oracle, &oracle_sql, &params).unwrap()),
                "{predicate}: {params:?}"
            );
        }
    }
}

#[test]
fn repeatable_read_prepared_snapshot_pins_undo_between_statements() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    engine.database().set_undo_retention_ms(0).unwrap();
    engine
        .execute("CREATE TABLE t (id INT PRIMARY KEY, v INT)")
        .unwrap();
    engine.execute("INSERT INTO t VALUES (1, 10)").unwrap();

    let sql = "SELECT v FROM t WHERE id = ?";
    let mut reader = SessionContext::default();
    engine
        .execute_with_session(
            &mut reader,
            "SET SESSION transaction_isolation = 'REPEATABLE-READ'",
        )
        .unwrap();
    engine
        .execute_with_session(&mut reader, "START TRANSACTION")
        .unwrap();
    let parsed = engine.prepare_cached(&mut reader, sql, 1).unwrap();
    let mut state = PreparedSelectMemoState::default();

    let first = compiled(
        &engine,
        &mut reader,
        &mut state,
        &parsed,
        sql,
        &[Value::Int(1)],
    )
    .expect("eligible prepared read takes the compiled path")
    .unwrap();
    assert_eq!(rows_of(first), vec![vec![Value::Int(10)]]);
    assert_eq!(
        engine.database().active_snapshot_count(),
        1,
        "RR snapshot must remain registered after the first statement"
    );

    engine.execute("UPDATE t SET v = 20 WHERE id = 1").unwrap();
    // Purge indexes records by millisecond timestamp using an exclusive upper
    // bound. Move beyond the writer's bucket so retention=0 is deterministic.
    std::thread::sleep(Duration::from_millis(2));
    engine.database().purge_obsolete_undo();
    assert!(
        engine.database().storage_status().undo_records >= 1,
        "the transaction-wide snapshot must retain the before-image"
    );

    let second = compiled(
        &engine,
        &mut reader,
        &mut state,
        &parsed,
        sql,
        &[Value::Int(1)],
    )
    .expect("eligible prepared read takes the compiled path")
    .unwrap();
    assert_eq!(
        rows_of(second),
        vec![vec![Value::Int(10)]],
        "the second RR read must reconstruct the transaction's original row"
    );

    engine.execute_with_session(&mut reader, "COMMIT").unwrap();
    assert_eq!(engine.database().active_snapshot_count(), 0);
    engine.database().purge_obsolete_undo();
    assert_eq!(engine.database().storage_status().undo_records, 0);
}

#[test]
fn autocommit_compiled_select_keeps_snapshot_registered_until_execution_finishes() {
    let dir = tempfile::tempdir().unwrap();
    let engine = std::sync::Arc::new(open_test_engine(dir.path()));
    engine
        .execute("CREATE TABLE t (id INT PRIMARY KEY, v INT)")
        .unwrap();
    engine.execute("INSERT INTO t VALUES (1, 10)").unwrap();

    let sql = "SELECT v, SLEEP(0.4) FROM t WHERE id = ?";
    let mut session = SessionContext::default();
    let parsed = engine.prepare_cached(&mut session, sql, 1).unwrap();
    let mut state = PreparedSelectMemoState::default();
    let first = compiled(
        &engine,
        &mut session,
        &mut state,
        &parsed,
        sql,
        &[Value::Int(1)],
    )
    .expect("eligible prepared read takes the compiled path")
    .unwrap()
    .materialize()
    .unwrap();
    assert_eq!(rows_of(first), vec![vec![Value::Int(10), Value::Int(0)]]);
    assert!(matches!(state, PreparedSelectMemoState::Ready(_)));

    let worker_engine = std::sync::Arc::clone(&engine);
    let worker_parsed = std::sync::Arc::clone(&parsed);
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        let mut worker_session = SessionContext::default();
        let mut worker_state = state;
        started_tx.send(()).unwrap();
        compiled(
            &worker_engine,
            &mut worker_session,
            &mut worker_state,
            &worker_parsed,
            sql,
            &[Value::Int(1)],
        )
        .expect("memo remains eligible")
        .and_then(QueryResponse::materialize)
    });
    started_rx.recv().unwrap();

    let deadline = std::time::Instant::now() + Duration::from_millis(250);
    let mut observed_registered_snapshot = false;
    while std::time::Instant::now() < deadline {
        if engine.database().active_snapshot_count() > 0 {
            observed_registered_snapshot = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(
        observed_registered_snapshot,
        "compiled prepared execution must publish its fixed snapshot for purge"
    );
    let response = worker.join().unwrap().unwrap();
    assert_eq!(rows_of(response), vec![vec![Value::Int(10), Value::Int(0)]]);
    assert_eq!(
        engine.database().active_snapshot_count(),
        0,
        "statement and streaming-worker guards must both release at completion"
    );
}

#[test]
fn compiled_path_matches_legacy_across_params_and_reuses_one_plan() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    engine
        .execute("CREATE TABLE t (id INT PRIMARY KEY, k INT, v VARCHAR(32))")
        .unwrap();
    engine
        .execute("INSERT INTO t VALUES (1,10,'a'),(2,20,'b'),(3,30,'c'),(4,40,'d'),(5,50,'e')")
        .unwrap();

    let sql = "SELECT id, k, v FROM t WHERE id = ?";
    let mut session = SessionContext::default();
    let parsed = engine.prepare_cached(&mut session, sql, 1).unwrap();
    let mut state = PreparedSelectMemoState::default();

    for id in [1i64, 3, 2, 5, 4, 1, 999] {
        let params = vec![Value::Int(id)];
        let fast_rows = rows_of(
            compiled(&engine, &mut session, &mut state, &parsed, sql, &params)
                .expect("eligible read takes the compiled path")
                .unwrap(),
        );
        let legacy_rows = rows_of(legacy(&engine, &mut session, &parsed, sql, &params).unwrap());
        assert_eq!(fast_rows, legacy_rows, "id={id}");
    }

    assert!(
        matches!(state, PreparedSelectMemoState::Ready(_)),
        "memo should be Ready"
    );
    let status = engine.db_for_tests().storage_status();
    assert_eq!(status.prepared_plan_compiles, 1, "compiled exactly once");
    assert_eq!(status.prepared_plan_reuses, 6, "six prepared L0 memo hits");
}

#[test]
fn prepared_string_param_uses_full_composite_index_prefix() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    engine
        .execute(
            "CREATE TABLE customers (\
             c_w_id INT NOT NULL, c_d_id INT NOT NULL, c_id INT NOT NULL, \
             c_last VARCHAR(32), c_first VARCHAR(32), \
             PRIMARY KEY (c_w_id, c_d_id, c_id), \
             INDEX by_last (c_w_id, c_d_id, c_last, c_first))",
        )
        .unwrap();
    let mut values = String::new();
    for id in 1..=3_000i64 {
        if id > 1 {
            values.push(',');
        }
        let last = if id == 229 || id == 1_202 {
            "TARGET"
        } else {
            "OTHER"
        };
        values.push_str(&format!("(1,1,{id},'{last}','F{id:04}')"));
    }
    engine
        .execute(&format!("INSERT INTO customers VALUES {values}"))
        .unwrap();
    engine.execute("ANALYZE TABLE customers").unwrap();

    let sql = "SELECT c_id FROM customers \
               WHERE c_w_id = ? AND c_d_id = ? AND c_last = ? ORDER BY c_first";
    let mut session = SessionContext::default();
    let parsed = engine.prepare_cached(&mut session, sql, 3).unwrap();
    let mut state = PreparedSelectMemoState::default();
    let before = crate::engine::expr_program::expr_program_stats().program_eval_rows;
    let response = compiled(
        &engine,
        &mut session,
        &mut state,
        &parsed,
        sql,
        &[Value::Int(1), Value::Int(1), Value::String("TARGET".into())],
    )
    .expect("eligible prepared read takes the compiled path")
    .unwrap();
    assert_eq!(
        rows_of(response),
        vec![vec![Value::Int(229)], vec![Value::Int(1_202)]]
    );
    let after = crate::engine::expr_program::expr_program_stats().program_eval_rows;
    let PreparedSelectMemoState::Ready(memo) = state else {
        panic!("prepared SELECT memo was not compiled");
    };
    let mut saw_full_prefix = false;
    memo.compiled.physical.any(|node| {
        if let crate::planner::PhysicalPlan::IndexLookup { index, key, .. } = node {
            saw_full_prefix = index.name == "by_last" && key.0.len() == 3;
        }
        saw_full_prefix
    });
    assert!(
        saw_full_prefix,
        "string-domain placeholder must use all three constrained index parts: {:?}",
        memo.compiled.physical
    );
    assert!(
        after.saturating_sub(before) <= 32,
        "full string prefix lookup must not residual-filter all 3000 rows: delta={}, plan={:?}",
        after.saturating_sub(before),
        memo.compiled.physical
    );
}

#[test]
fn prepared_character_comparison_replans_when_param_domain_changes() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    engine
        .execute("CREATE TABLE codes (id INT PRIMARY KEY, code VARCHAR(16), INDEX code_idx(code))")
        .unwrap();
    engine
        .execute("INSERT INTO codes VALUES (1,'01'),(2,'1'),(3,'x')")
        .unwrap();

    let sql = "SELECT id FROM codes WHERE code = ? ORDER BY id";
    let mut session = SessionContext::default();
    let parsed = engine.prepare_cached(&mut session, sql, 1).unwrap();
    let mut state = PreparedSelectMemoState::default();

    let string_rows = rows_of(
        compiled(
            &engine,
            &mut session,
            &mut state,
            &parsed,
            sql,
            &[Value::String("1".into())],
        )
        .expect("string execute is eligible")
        .unwrap(),
    );
    assert_eq!(string_rows, vec![vec![Value::Int(2)]]);
    let compiles_after_string = engine
        .db_for_tests()
        .storage_status()
        .prepared_plan_compiles;

    // MySQL compares a character column numerically when the other operand
    // is numeric, so both '01' and '1' match. Reusing the string-domain point
    // probe here would silently lose id=1; the parameter signature must make
    // this EXECUTE choose a new, numeric-domain-safe plan.
    let numeric_rows = rows_of(
        compiled(
            &engine,
            &mut session,
            &mut state,
            &parsed,
            sql,
            &[Value::Int(1)],
        )
        .expect("numeric execute is eligible")
        .unwrap(),
    );
    assert_eq!(numeric_rows, vec![vec![Value::Int(1)], vec![Value::Int(2)]]);
    assert!(
        engine
            .db_for_tests()
            .storage_status()
            .prepared_plan_compiles
            > compiles_after_string,
        "changing the parameter comparison domain must recompile the memo"
    );
}

#[test]
fn prepared_wildcard_point_lookup_uses_compiled_projection() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    engine.execute("CREATE TABLE wildcard_point (id VARCHAR(32) PRIMARY KEY, n INT, payload TEXT, hidden INT INVISIBLE)").unwrap();
    engine.execute("INSERT INTO wildcard_point (id,n,payload,hidden) VALUES ('Alpha',7,'value',42),('Beta',NULL,NULL,99)").unwrap();
    for sql in [
        "SELECT * FROM wildcard_point WHERE id = ?",
        "SELECT p.* FROM wildcard_point AS p WHERE p.id = ?",
        "SELECT p.*, p.n AS again, p.hidden FROM wildcard_point AS p WHERE p.id = ?",
    ] {
        let mut session = SessionContext::default();
        let parsed = engine.prepare_cached(&mut session, sql, 1).unwrap();
        let mut state = PreparedSelectMemoState::default();
        for key in ["Alpha", "Beta", "absent", "alpha"] {
            let params = [Value::String(key.into())];
            let actual = compiled(&engine, &mut session, &mut state, &parsed, sql, &params)
                .unwrap()
                .unwrap()
                .materialize()
                .unwrap();
            let expected = legacy(&engine, &mut session, &parsed, sql, &params).unwrap();
            let (QueryResponse::ResultSet(actual), QueryResponse::ResultSet(expected)) =
                (actual, expected)
            else {
                panic!("result sets expected")
            };
            assert_eq!(actual.rows, expected.rows, "{sql}: {key}");
            assert_eq!(actual.columns, expected.columns, "metadata: {sql}");
            let repeated = sql.contains("again");
            let names = actual
                .columns
                .iter()
                .map(|column| column.name.as_str())
                .collect::<Vec<_>>();
            assert_eq!(
                names,
                if repeated {
                    vec!["id", "n", "payload", "again", "hidden"]
                } else {
                    vec!["id", "n", "payload"]
                }
            );
            let mut expected_row = match key {
                "Alpha" | "alpha" => vec![
                    Value::String("Alpha".into()),
                    Value::Int(7),
                    Value::String("value".into()),
                ],
                "Beta" => vec![Value::String("Beta".into()), Value::Null, Value::Null],
                _ => {
                    assert!(actual.rows.is_empty());
                    continue;
                }
            };
            if repeated {
                expected_row.push(expected_row[1].clone());
                expected_row.push(Value::Int(if key == "Beta" { 99 } else { 42 }));
            }
            assert_eq!(actual.rows, vec![expected_row]);
        }
        let PreparedSelectMemoState::Ready(memo) = state else {
            panic!("compiled memo expected")
        };
        assert!(
            matches!(
                memo.compiled.executable.as_ref(),
                crate::engine::cache::CompiledOperator::ProjectedUniquePointLookup(_)
            ),
            "wildcard point lookup must reuse the compiled projection: {:?}",
            memo.compiled.executable
        );
    }
}

#[test]
fn wildcard_point_snapshot_survives_concurrent_key_repair_rollback() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    engine
        .execute("CREATE TABLE repair_race (id INT PRIMARY KEY, payload TEXT)")
        .unwrap();
    engine
        .execute("INSERT INTO repair_race VALUES (1,'original')")
        .unwrap();
    let mut reader = SessionContext::default();
    engine
        .execute_with_session(
            &mut reader,
            "SET SESSION TRANSACTION ISOLATION LEVEL REPEATABLE READ",
        )
        .unwrap();
    engine.execute_with_session(&mut reader, "BEGIN").unwrap();
    let sql = "SELECT * FROM repair_race WHERE id=?";
    let parsed = engine.prepare_cached(&mut reader, sql, 1).unwrap();
    let mut state = PreparedSelectMemoState::default();
    let expected = rows_of(
        compiled(
            &engine,
            &mut reader,
            &mut state,
            &parsed,
            sql,
            &[Value::Int(1)],
        )
        .unwrap()
        .unwrap(),
    );
    assert_eq!(
        expected,
        vec![vec![Value::Int(1), Value::String("original".into())]]
    );
    let barrier = std::sync::Barrier::new(2);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let mut writer = SessionContext::default();
            barrier.wait();
            for round in 0..400 {
                engine.execute_with_session(&mut writer, "BEGIN").unwrap();
                let mutation = if round % 2 == 0 {
                    "UPDATE repair_race SET id=2,payload='new' WHERE id=1"
                } else {
                    "DELETE FROM repair_race WHERE id=1"
                };
                engine.execute_with_session(&mut writer, mutation).unwrap();
                engine
                    .execute_with_session(&mut writer, "ROLLBACK")
                    .unwrap();
            }
        });
        barrier.wait();
        for _ in 0..800 {
            for key in [1, 2] {
                let actual = rows_of(
                    compiled(
                        &engine,
                        &mut reader,
                        &mut state,
                        &parsed,
                        sql,
                        &[Value::Int(key)],
                    )
                    .unwrap()
                    .unwrap(),
                );
                if key == 1 {
                    assert_eq!(actual, expected);
                } else {
                    assert!(actual.is_empty());
                }
            }
        }
    });
    engine
        .execute_with_session(&mut reader, "ROLLBACK")
        .unwrap();
}

#[test]
fn prepared_wildcard_point_lookup_types_and_schema_changes() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    engine.execute("CREATE TABLE wildcard_types (id INT PRIMARY KEY, n INT, d DECIMAL(12,2), f DOUBLE, c CHAR(8), b VARBINARY(20), j JSON, dt DATETIME, v INT GENERATED ALWAYS AS (n+1) VIRTUAL, s INT GENERATED ALWAYS AS (n+2) STORED)").unwrap();
    engine.execute("INSERT INTO wildcard_types (id,n,d,f,c,b,j,dt) VALUES (1,7,12.34,1.5,'abc',X'00FF','{\"a\":1}','2026-09-24 12:34:56')").unwrap();
    let sql = "SELECT * FROM wildcard_types WHERE id=?";
    let mut session = SessionContext::default();
    let parsed = engine.prepare_cached(&mut session, sql, 1).unwrap();
    let mut state = PreparedSelectMemoState::default();
    for ddl in [
        None,
        Some("ALTER TABLE wildcard_types ADD COLUMN added INT NOT NULL DEFAULT 23 FIRST"),
        Some("ALTER TABLE wildcard_types DROP COLUMN f"),
        Some("ALTER TABLE wildcard_types MODIFY COLUMN c CHAR(8) AFTER id"),
    ] {
        if let Some(ddl) = ddl {
            engine.execute(ddl).unwrap();
        }
        let params = [Value::Int(1)];
        let actual = compiled(&engine, &mut session, &mut state, &parsed, sql, &params)
            .unwrap()
            .unwrap()
            .materialize()
            .unwrap();
        let expected = legacy(&engine, &mut session, &parsed, sql, &params).unwrap();
        let (QueryResponse::ResultSet(actual), QueryResponse::ResultSet(expected)) =
            (actual, expected)
        else {
            panic!("result sets expected")
        };
        assert_eq!(actual.rows, expected.rows, "{ddl:?}");
        assert_eq!(actual.columns, expected.columns, "metadata: {ddl:?}");
        for (name, value) in [("v", "8"), ("s", "9")] {
            let index = actual.columns.iter().position(|c| c.name == name).unwrap();
            assert_eq!(actual.rows[0][index].to_display_string(), value);
        }
    }
}

#[test]
fn prepared_primary_key_point_select_compiles_projected_lookup_operator() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    engine
        .execute(
            "CREATE TABLE point_lookup_t (\
             id INT PRIMARY KEY, \
             k INT NOT NULL, \
             c CHAR(120) NOT NULL, \
             pad CHAR(60) NOT NULL, \
             KEY k_1 (k))",
        )
        .unwrap();
    engine
        .execute("INSERT INTO point_lookup_t VALUES (1, 7, 'value', 'pad')")
        .unwrap();

    let sql = "SELECT c FROM point_lookup_t WHERE id = ?";
    let mut session = SessionContext::default();
    let parsed = engine.prepare_cached(&mut session, sql, 1).unwrap();
    let mut state = PreparedSelectMemoState::default();
    let response = compiled(
        &engine,
        &mut session,
        &mut state,
        &parsed,
        sql,
        &[Value::Int(1)],
    )
    .expect("eligible prepared read takes the compiled path")
    .unwrap();
    assert!(
        matches!(&response, QueryResponse::ResultSet(_)),
        "compiled unique point lookup must finish in its fused result kernel, not a streaming worker"
    );
    assert_eq!(rows_of(response), vec![vec![Value::String("value".into())]]);

    let PreparedSelectMemoState::Ready(memo) = state else {
        panic!("prepared SELECT memo was not compiled");
    };
    let crate::engine::cache::CompiledOperator::ProjectedUniquePointLookup(operator) =
        memo.compiled.executable.as_ref()
    else {
        panic!(
            "primary-key equality should lower to the compiled projected point lookup, got {:?}",
            memo.compiled.executable
        );
    };
    assert!(
        operator.projection.decode_plan.has_fast_steps(),
        "compiled point lookup must retain codec-specialized decode steps"
    );
    assert_eq!(operator.projection.columns.as_ref(), &[2]);
    assert_eq!(
        operator.key_projection.as_ref().unwrap().columns.as_ref(),
        &[2, 0],
        "only a visibility repair should require the extra key column"
    );
}

#[test]
fn bounded_unique_point_join_avoids_top_level_stream_worker() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    engine
        .execute("CREATE TABLE point_left (id INT PRIMARY KEY, v INT NOT NULL)")
        .unwrap();
    engine
        .execute("CREATE TABLE point_right (id INT PRIMARY KEY, v INT NOT NULL)")
        .unwrap();
    engine
        .execute("INSERT INTO point_left VALUES (1, 10), (2, 20)")
        .unwrap();
    engine
        .execute("INSERT INTO point_right VALUES (1, 100), (2, 200)")
        .unwrap();

    let sql = "SELECT l.v, r.v FROM point_left l JOIN point_right r ON r.id = l.id \
               WHERE l.id = 1 AND r.id = 1";
    let response = engine.execute(sql).unwrap();
    assert!(
        matches!(&response, QueryResponse::ResultSet(_)),
        "a statically bounded unique-point join must execute inline"
    );
    assert_eq!(
        rows_of(response),
        vec![vec![Value::Int(10), Value::Int(100)]]
    );

    let forced = engine.execute_streaming_for_test(sql).unwrap();
    assert!(
        matches!(&forced, QueryResponse::StreamingResultSet(_)),
        "the explicit streaming test scope must still override the bounded-result optimization"
    );
    assert_eq!(rows_of(forced), vec![vec![Value::Int(10), Value::Int(100)]]);
}

#[test]
fn prepared_ordered_distinct_range_uses_projected_range_operator() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    engine
        .execute("CREATE TABLE range_t (id INT PRIMARY KEY, c VARCHAR(32), pad VARCHAR(64))")
        .unwrap();
    engine
        .execute(
            "INSERT INTO range_t VALUES \
             (1,'beta','x'),(2,'Alpha','y'),(3,'BETA','z'),(4,'delta','w')",
        )
        .unwrap();

    for sql in [
        "SELECT c FROM range_t WHERE id BETWEEN ? AND ? ORDER BY c",
        "SELECT DISTINCT c FROM range_t WHERE id BETWEEN ? AND ? ORDER BY c",
    ] {
        let mut session = SessionContext::default();
        let parsed = engine.prepare_cached(&mut session, sql, 2).unwrap();
        let mut state = PreparedSelectMemoState::default();
        let params = [Value::Int(1), Value::Int(4)];
        let fast_rows = rows_of(
            compiled(&engine, &mut session, &mut state, &parsed, sql, &params)
                .expect("eligible prepared range takes the compiled path")
                .unwrap(),
        );
        let legacy_rows = rows_of(legacy(&engine, &mut session, &parsed, sql, &params).unwrap());
        assert_eq!(fast_rows, legacy_rows, "compiled result differs for {sql}");

        let PreparedSelectMemoState::Ready(memo) = state else {
            panic!("prepared range SELECT memo was not compiled");
        };
        assert!(
            matches!(
                memo.compiled.executable.as_ref(),
                crate::engine::cache::CompiledOperator::ProjectedIndexRangeOrMultiLookup
            ),
            "ORDER BY / DISTINCT wrappers must preserve projected range classification: {:?}",
            memo.compiled.executable
        );
    }
}

#[test]
fn prepared_unique_integer_range_uses_runtime_cardinality_proof() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    engine
        .execute("CREATE TABLE range_bound_t (id BIGINT PRIMARY KEY, c VARCHAR(32))")
        .unwrap();
    engine
        .execute("INSERT INTO range_bound_t VALUES (1,'a'),(100,'b'),(10000,'c')")
        .unwrap();

    let sql = "SELECT c FROM range_bound_t WHERE id BETWEEN ? AND ? ORDER BY c";
    let mut session = SessionContext::default();
    let parsed = engine.prepare_cached(&mut session, sql, 2).unwrap();
    let mut state = PreparedSelectMemoState::default();
    let params = [Value::Int(1), Value::Int(100)];
    let response = compiled(&engine, &mut session, &mut state, &parsed, sql, &params)
        .expect("eligible prepared range takes the compiled path")
        .unwrap();
    assert!(
        matches!(&response, QueryResponse::ResultSet(_)),
        "a unique integer interval bounded to one batch must execute synchronously"
    );
    assert_eq!(
        rows_of(response),
        vec![
            vec![Value::String("a".into())],
            vec![Value::String("b".into())]
        ]
    );

    let PreparedSelectMemoState::Ready(memo) = state else {
        panic!("prepared range SELECT memo was not compiled");
    };
    crate::engine::params::with_params(vec![Value::Int(1), Value::Int(100)], || {
        assert!(
            crate::engine::executor::select::simple::runtime_unique_range_fits_batch(
                &memo.compiled.physical,
                crate::engine::executor::vec::DEFAULT_BATCH_ROWS,
            )
            .unwrap(),
            "resolved inclusive unique range has a semantic 100-row upper bound"
        );
    });
    crate::engine::params::with_params(
        vec![
            Value::Int(1),
            Value::Int(crate::engine::executor::vec::DEFAULT_BATCH_ROWS as i64 + 1),
        ],
        || {
            assert!(
                !crate::engine::executor::select::simple::runtime_unique_range_fits_batch(
                    &memo.compiled.physical,
                    crate::engine::executor::vec::DEFAULT_BATCH_ROWS,
                )
                .unwrap(),
                "wide parameter intervals must retain the streaming path"
            );
        },
    );
}

#[test]
fn text_auto_param_and_prepared_placeholder_share_compiled_plan() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    engine
        .execute("CREATE TABLE shared_t (id INT PRIMARY KEY, v VARCHAR(16))")
        .unwrap();
    engine
        .execute("INSERT INTO shared_t VALUES (1,'a'),(2,'b')")
        .unwrap();

    let QueryResponse::ResultSet(text_rows) = engine
        .execute("SELECT id, v FROM shared_t WHERE id = 1")
        .unwrap()
        .materialize()
        .unwrap()
    else {
        panic!("expected text result set");
    };
    assert_eq!(text_rows.rows.len(), 1);
    let after_text = engine.db_for_tests().storage_status();

    let sql = "SELECT id, v FROM shared_t WHERE id = ?";
    let mut session = SessionContext::default();
    let parsed = engine.prepare_cached(&mut session, sql, 1).unwrap();
    let mut state = PreparedSelectMemoState::default();
    let response = compiled(
        &engine,
        &mut session,
        &mut state,
        &parsed,
        sql,
        &[Value::Int(2)],
    )
    .expect("prepared SELECT is compiled")
    .unwrap();
    let prepared_rows = rows_of(response);
    assert_eq!(prepared_rows.len(), 1);
    assert_eq!(prepared_rows[0][0], Value::Int(2));

    let after_prepared = engine.db_for_tests().storage_status();
    assert_eq!(
        after_prepared.select_operator_compiles, after_text.select_operator_compiles,
        "prepared placeholder must reuse the text auto-param compiled operator"
    );
    assert!(
        after_prepared.select_compiled_plan_hits > after_text.select_compiled_plan_hits,
        "prepared L0 compilation should hit the shared compiled-plan cache"
    );
}

#[test]
fn compiled_path_count_star_unqualified_in_non_default_database() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    let mut session = SessionContext::default();
    engine
        .execute_with_session(&mut session, "CREATE DATABASE shop")
        .unwrap();
    engine
        .execute_with_session(&mut session, "USE shop")
        .unwrap();
    engine
        .execute_with_session(
            &mut session,
            "CREATE TABLE orders (id INT PRIMARY KEY, total INT)",
        )
        .unwrap();
    for i in 1..=5i64 {
        engine
            .execute_with_session(
                &mut session,
                &format!("INSERT INTO orders VALUES ({i}, {})", i * 10),
            )
            .unwrap();
    }

    // Prepare the *unqualified* COUNT(*) while the session's default
    // database is `shop` (not the catalog default `test`). The prepared
    // AST is qualified to `shop.orders` at prepare time; the compiled path
    // must count the same 5 rows the legacy path sees.
    let sql = "SELECT COUNT(*) FROM orders";
    let parsed = engine.prepare_cached(&mut session, sql, 0).unwrap();
    let mut state = PreparedSelectMemoState::default();

    let fast_rows = rows_of(
        compiled(&engine, &mut session, &mut state, &parsed, sql, &[])
            .expect("eligible read takes the compiled path")
            .unwrap(),
    );
    let legacy_rows = rows_of(legacy(&engine, &mut session, &parsed, sql, &[]).unwrap());
    assert_eq!(legacy_rows, vec![vec![Value::Int(5)]], "legacy COUNT(*)");
    assert_eq!(
        fast_rows, legacy_rows,
        "compiled-path COUNT(*) must match legacy"
    );
}

#[test]
fn compiled_path_matches_legacy_for_varied_where_shapes() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    engine
        .execute("CREATE TABLE s (id INT PRIMARY KEY, k INT, label VARCHAR(16))")
        .unwrap();
    engine.execute("CREATE INDEX idx_k ON s(k)").unwrap();
    for i in 1..=20i64 {
        engine
            .execute(&format!(
                "INSERT INTO s VALUES ({i}, {}, 'r{i}')",
                (i * 7) % 11
            ))
            .unwrap();
    }

    // Each shape is exercised through its own memo; results must match the
    // legacy path for several parameter sets.
    let cases: &[(&str, usize, Vec<Vec<Value>>)] = &[
        (
            "SELECT id, k FROM s WHERE id = ? ORDER BY id",
            1,
            vec![vec![Value::Int(4)], vec![Value::Int(17)]],
        ),
        (
            "SELECT id FROM s WHERE k > ? ORDER BY id",
            1,
            vec![vec![Value::Int(3)], vec![Value::Int(7)]],
        ),
        (
            "SELECT id FROM s WHERE k BETWEEN ? AND ? ORDER BY id",
            2,
            vec![vec![Value::Int(2), Value::Int(5)]],
        ),
        (
            "SELECT id, label FROM s WHERE id IN (?, ?, ?) ORDER BY id",
            3,
            vec![vec![Value::Int(1), Value::Int(9), Value::Int(15)]],
        ),
    ];

    for (sql, n, param_sets) in cases {
        let mut session = SessionContext::default();
        let parsed = engine.prepare_cached(&mut session, sql, *n).unwrap();
        let mut state = PreparedSelectMemoState::default();
        for params in param_sets {
            let fast_res = compiled(&engine, &mut session, &mut state, &parsed, sql, params)
                .expect("eligible read takes the compiled path")
                .unwrap();
            let legacy_res = legacy(&engine, &mut session, &parsed, sql, params).unwrap();
            assert_eq!(
                rows_of(fast_res),
                rows_of(legacy_res),
                "sql={sql} params={params:?}"
            );
        }
    }
}

#[test]
fn compiled_path_matches_legacy_for_sysbench_read_write_range_shapes() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    engine
        .execute(
            "CREATE TABLE sbtest1 (\
             id INT PRIMARY KEY, \
             k INT NOT NULL, \
             c CHAR(120) NOT NULL, \
             pad CHAR(60) NOT NULL, \
             KEY k_1 (k))",
        )
        .unwrap();
    for i in 1..=40i64 {
        let c = if i % 4 == 0 {
            "dup"
        } else if i % 4 == 1 {
            "z"
        } else if i % 4 == 2 {
            "a"
        } else {
            "m"
        };
        engine
            .execute(&format!(
                "INSERT INTO sbtest1 VALUES ({i}, {}, '{c}', 'pad')",
                i % 7
            ))
            .unwrap();
    }
    let cases: &[(&str, usize, Vec<Vec<Value>>)] = &[
        (
            "SELECT c FROM sbtest1 WHERE id BETWEEN ? AND ?",
            2,
            vec![vec![Value::Int(3), Value::Int(18)]],
        ),
        (
            "SELECT c FROM sbtest1 WHERE id BETWEEN ? AND ? ORDER BY c",
            2,
            vec![vec![Value::Int(3), Value::Int(18)]],
        ),
        (
            "SELECT DISTINCT c FROM sbtest1 WHERE id BETWEEN ? AND ? ORDER BY c",
            2,
            vec![vec![Value::Int(3), Value::Int(18)]],
        ),
        (
            "SELECT SUM(k) FROM sbtest1 WHERE id BETWEEN ? AND ?",
            2,
            vec![
                vec![Value::Int(3), Value::Int(18)],
                vec![Value::Int(100), Value::Int(120)],
            ],
        ),
    ];

    for (sql, param_count, param_sets) in cases {
        let mut session = SessionContext::default();
        let parsed = engine
            .prepare_cached(&mut session, sql, *param_count)
            .unwrap();
        let mut state = PreparedSelectMemoState::default();
        for params in param_sets {
            let response = compiled(&engine, &mut session, &mut state, &parsed, sql, params)
                .expect("eligible read takes the compiled path")
                .unwrap();
            assert!(
                matches!(&response, QueryResponse::ResultSet(_)),
                "a one-batch prepared range must finish in the fused kernel: {sql}"
            );
            let fast_rows = rows_of(response);
            let legacy_rows = rows_of(legacy(&engine, &mut session, &parsed, sql, params).unwrap());
            assert_eq!(fast_rows, legacy_rows, "sql={sql} params={params:?}");
        }
        let PreparedSelectMemoState::Ready(memo) = state else {
            panic!("prepared range SELECT memo was not compiled: {sql}");
        };
        assert!(
            matches!(
                memo.compiled.executable.as_ref(),
                crate::engine::cache::CompiledOperator::ProjectedIndexRangeOrMultiLookup
            ),
            "sysbench range shape must retain the fused range classification: {sql}: {:?}",
            memo.compiled.executable
        );
    }
}

#[test]
fn compiled_path_recompiles_after_ddl_and_stays_correct() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    engine
        .execute("CREATE TABLE d (id INT PRIMARY KEY, a INT)")
        .unwrap();
    for i in 1..=10i64 {
        engine
            .execute(&format!("INSERT INTO d VALUES ({i}, {})", i * 100))
            .unwrap();
    }

    let sql = "SELECT id FROM d WHERE a = ?";
    let mut session = SessionContext::default();
    let parsed = engine.prepare_cached(&mut session, sql, 1).unwrap();
    let mut state = PreparedSelectMemoState::default();
    let p = vec![Value::Int(300)];

    let before = rows_of(
        compiled(&engine, &mut session, &mut state, &parsed, sql, &p)
            .unwrap()
            .unwrap(),
    );
    assert_eq!(
        rows_of(legacy(&engine, &mut session, &parsed, sql, &p).unwrap()),
        before
    );
    assert_eq!(
        engine
            .db_for_tests()
            .storage_status()
            .prepared_plan_compiles,
        1
    );

    // Building an index on the filtered column changes the optimal plan
    // (SeqScan+filter -> IndexLookup) and bumps the table schema version, so
    // the cached plan's deps no longer match and the memo must be recompiled.
    // The AST is unchanged, so the same prepared handle is reused.
    engine.execute("CREATE INDEX idx_a ON d(a)").unwrap();

    let after = rows_of(
        compiled(&engine, &mut session, &mut state, &parsed, sql, &p)
            .expect("still eligible")
            .unwrap(),
    );
    assert_eq!(
        after, before,
        "recompiled plan returns the same rows as before the DDL"
    );
    assert_eq!(
        rows_of(legacy(&engine, &mut session, &parsed, sql, &p).unwrap()),
        after
    );
    assert!(
        engine
            .db_for_tests()
            .storage_status()
            .prepared_plan_compiles
            >= 2,
        "schema change must force a recompile"
    );
}

#[test]
fn compiled_path_in_current_transaction_sees_own_uncommitted_writes() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    engine
        .execute("CREATE TABLE txr (id INT PRIMARY KEY, v INT)")
        .unwrap();
    engine.execute("INSERT INTO txr VALUES (1, 10)").unwrap();

    let sql = "SELECT v FROM txr WHERE id = ?";
    let mut session = SessionContext::default();
    let parsed = engine.prepare_cached(&mut session, sql, 1).unwrap();
    let mut state = PreparedSelectMemoState::default();
    let params = vec![Value::Int(1)];

    engine.execute_with_session(&mut session, "BEGIN").unwrap();
    engine
        .execute_with_session(&mut session, "UPDATE txr SET v = 20 WHERE id = 1")
        .unwrap();
    assert!(
        session.current_txn.is_some(),
        "the prepared read must exercise the current-txn path"
    );

    let fast_rows = rows_of(
        compiled(&engine, &mut session, &mut state, &parsed, sql, &params)
            .expect("non-locking read in a write transaction takes the compiled path")
            .unwrap(),
    );
    assert_eq!(fast_rows, vec![vec![Value::Int(20)]]);
    assert!(
        matches!(state, PreparedSelectMemoState::Ready(_)),
        "memo should remain usable in the write transaction"
    );
    assert_eq!(
        engine.db_for_tests().storage_status().prepared_plan_reuses,
        0,
        "first execution compiles the handle memo; it is not an L0 reuse"
    );

    engine
        .execute_with_session(&mut session, "ROLLBACK")
        .unwrap();
    let mut oracle = SessionContext::default();
    let legacy_rows = rows_of(legacy(&engine, &mut oracle, &parsed, sql, &params).unwrap());
    assert_eq!(legacy_rows, vec![vec![Value::Int(10)]]);
}

#[test]
fn compiled_path_rechecks_residual_against_visible_version_during_index_key_update() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    engine
        .execute("CREATE TABLE ixr (id INT PRIMARY KEY, k INT, v VARCHAR(8), KEY idx_k(k))")
        .unwrap();
    engine
        .execute("INSERT INTO ixr VALUES (1, 1, 'old')")
        .unwrap();

    let sql = "SELECT v FROM ixr WHERE k BETWEEN ? AND ?";
    let mut session = SessionContext::default();
    let parsed = engine.prepare_cached(&mut session, sql, 2).unwrap();
    let mut state = PreparedSelectMemoState::default();

    engine.execute_with_session(&mut session, "BEGIN").unwrap();
    engine
        .execute_with_session(&mut session, "UPDATE ixr SET k = 100 WHERE id = 1")
        .unwrap();

    let old_key_params = vec![Value::Int(1), Value::Int(1)];
    let new_key_params = vec![Value::Int(100), Value::Int(100)];
    let old_key_rows = rows_of(
        compiled(
            &engine,
            &mut session,
            &mut state,
            &parsed,
            sql,
            &old_key_params,
        )
        .expect("eligible read takes the compiled path")
        .unwrap(),
    );
    let new_key_rows = rows_of(
        compiled(
            &engine,
            &mut session,
            &mut state,
            &parsed,
            sql,
            &new_key_params,
        )
        .expect("eligible read takes the compiled path")
        .unwrap(),
    );
    assert_eq!(old_key_rows, Vec::<Vec<Value>>::new());
    assert_eq!(new_key_rows, vec![vec![Value::String("old".into())]]);

    let legacy_old = rows_of(legacy(&engine, &mut session, &parsed, sql, &old_key_params).unwrap());
    let legacy_new = rows_of(legacy(&engine, &mut session, &parsed, sql, &new_key_params).unwrap());
    assert_eq!(legacy_old, old_key_rows);
    assert_eq!(legacy_new, new_key_rows);

    engine
        .execute_with_session(&mut session, "ROLLBACK")
        .unwrap();
}

#[test]
fn compiled_path_declines_ineligible_statements() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    engine
        .execute("CREATE TABLE w (id INT PRIMARY KEY, v INT)")
        .unwrap();
    engine.execute("INSERT INTO w VALUES (1, 1)").unwrap();

    // FOR UPDATE takes row locks -> not a read-only compiled path.
    let sql = "SELECT * FROM w WHERE id = ? FOR UPDATE";
    let mut session = SessionContext::default();
    let parsed = engine.prepare_cached(&mut session, sql, 1).unwrap();
    let mut state = PreparedSelectMemoState::default();
    let out = compiled(
        &engine,
        &mut session,
        &mut state,
        &parsed,
        sql,
        &[Value::Int(1)],
    );
    assert!(
        out.is_none(),
        "FOR UPDATE must fall back to the legacy path"
    );
    assert!(
        matches!(state, PreparedSelectMemoState::Ineligible),
        "ineligibility should be memoized"
    );
    // A second execute short-circuits without recompiling.
    assert!(compiled(
        &engine,
        &mut session,
        &mut state,
        &parsed,
        sql,
        &[Value::Int(1)]
    )
    .is_none());
    assert_eq!(
        engine
            .db_for_tests()
            .storage_status()
            .prepared_plan_compiles,
        0,
        "ineligible statements are never compiled"
    );
}

#[test]
fn prepared_exact_range_count_keeps_index_aggregate() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    engine
        .execute("CREATE TABLE exact_count (id BIGINT UNSIGNED PRIMARY KEY)")
        .unwrap();
    engine
        .execute("INSERT INTO exact_count VALUES (1),(2),(3)")
        .unwrap();
    let sql = "SELECT COUNT(*) FROM exact_count FORCE INDEX(PRIMARY) WHERE 1=1 AND id>=? AND id<?";
    let mut session = SessionContext::default();
    let parsed = engine.prepare_cached(&mut session, sql, 2).unwrap();
    let mut state = PreparedSelectMemoState::default();
    for (low, high, count) in [(1, 3, 2), (2, 4, 2)] {
        let response = compiled(
            &engine,
            &mut session,
            &mut state,
            &parsed,
            sql,
            &[Value::Int(low), Value::Int(high)],
        )
        .unwrap()
        .unwrap();
        assert_eq!(rows_of(response), vec![vec![Value::Int(count)]]);
        let PreparedSelectMemoState::Ready(memo) = &state else {
            panic!("expected compiled memo")
        };
        assert!(
            format!("{:?}", memo.compiled.physical).contains("IndexAggregate"),
            "{:?}",
            memo.compiled.physical
        );
    }
}

#[test]
fn projected_unique_point_rechecks_visible_keys_and_reuses_parameters() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    engine.execute("CREATE TABLE compact_point (id INT PRIMARY KEY, code VARCHAR(32) UNIQUE, amount DECIMAL(12,2), spare TEXT)").unwrap();
    engine
        .execute(
            "INSERT INTO compact_point VALUES (1,'Alpha',1.25,'payload'),(2,'beta',NULL,'other')",
        )
        .unwrap();
    let mut reader = SessionContext::default();
    engine
        .execute_with_session(
            &mut reader,
            "SET SESSION TRANSACTION ISOLATION LEVEL REPEATABLE READ",
        )
        .unwrap();
    engine.execute_with_session(&mut reader, "BEGIN").unwrap();
    engine
        .execute_with_session(&mut reader, "SELECT * FROM compact_point")
        .unwrap()
        .materialize()
        .unwrap();
    let mut writer = SessionContext::default();
    engine.execute_with_session(&mut writer, "BEGIN").unwrap();
    engine
        .execute_with_session(
            &mut writer,
            "UPDATE compact_point SET id=3,code='gamma',amount=99 WHERE id=1",
        )
        .unwrap();
    engine
        .execute_with_session(
            &mut writer,
            "INSERT INTO compact_point VALUES (1,'Alpha',88,'replacement')",
        )
        .unwrap();
    for sql in [
        "SELECT amount,code,amount FROM compact_point WHERE id=?",
        "SELECT code,amount,code FROM compact_point WHERE code=?",
        "SELECT * FROM compact_point WHERE id=?",
        "SELECT * FROM compact_point WHERE code=?",
    ] {
        let parsed = engine.prepare_cached(&mut reader, sql, 1).unwrap();
        let mut state = PreparedSelectMemoState::default();
        let params = if sql.ends_with("id=?") {
            vec![
                Value::Int(1),
                Value::Int(3),
                Value::Int(2),
                Value::Null,
                Value::Int(1),
            ]
        } else {
            vec![
                Value::String("Alpha".into()),
                Value::String("gamma".into()),
                Value::String("beta".into()),
                Value::Null,
                Value::String("Alpha".into()),
            ]
        };
        for value in params {
            let actual = rows_of(
                compiled(
                    &engine,
                    &mut reader,
                    &mut state,
                    &parsed,
                    sql,
                    &[value.clone()],
                )
                .unwrap()
                .unwrap(),
            );
            // An explicit expected row count checks the invisible new-key
            // case independently of other executor routes.
            let missing = matches!(&value, Value::Null | Value::Int(3))
                || value == Value::String("gamma".into());
            assert_eq!(actual.len(), usize::from(!missing), "{sql}: {value:?}");
            assert_eq!(
                actual,
                rows_of(legacy(&engine, &mut reader, &parsed, sql, &[value]).unwrap())
            );
        }
    }
    engine.execute_with_session(&mut writer, "COMMIT").unwrap();
    assert_eq!(
        rows_of(
            engine
                .execute_with_session(&mut reader, "SELECT amount FROM compact_point WHERE id=1")
                .unwrap()
        )[0][0]
            .to_display_string(),
        "1.25"
    );
    engine
        .execute_with_session(&mut reader, "ROLLBACK")
        .unwrap();
    assert_eq!(
        rows_of(
            engine
                .execute("SELECT amount FROM compact_point WHERE id=1")
                .unwrap()
        )[0][0]
            .to_display_string(),
        "88.00"
    );
}

#[test]
fn unique_point_repair_proof_is_scoped_to_its_index() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    engine
        .execute("CREATE TABLE repair_scope (id INT PRIMARY KEY, code VARCHAR(32) UNIQUE)")
        .unwrap();
    engine
        .execute("INSERT INTO repair_scope VALUES (1,'old')")
        .unwrap();
    let mut writer = SessionContext::default();
    engine.execute_with_session(&mut writer, "BEGIN").unwrap();
    engine
        .execute_with_session(&mut writer, "UPDATE repair_scope SET code='new' WHERE id=1")
        .unwrap();
    let db = engine.database();
    let table = db.table("test.repair_scope").unwrap();
    let primary = table.indexes.iter().find(|index| index.primary).unwrap();
    let (view, _guard) =
        db.read_only_statement_view_with_guard(crate::storage::IsolationLevel::ReadCommitted, None);
    let candidate = db
        .read_unique_index_candidate(
            &table,
            primary,
            crate::storage::IndexKey::from(vec![crate::storage::KeyPart::Int(1)]),
            view,
            |row_id, recheck| {
                assert!(
                    recheck.is_none(),
                    "an unrelated secondary-key repair must not widen the primary-key projection"
                );
                Ok(Some(row_id))
            },
        )
        .unwrap();
    assert!(candidate.is_some());
    engine
        .execute_with_session(&mut writer, "ROLLBACK")
        .unwrap();
}

#[test]
fn low_frequency_text_cache_keeps_selectivity_variants() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    engine
        .execute("CREATE TABLE cache_skew (id INT PRIMARY KEY, v INT, KEY kv(v))")
        .unwrap();
    engine.execute("INSERT INTO cache_skew SELECT n, CASE WHEN n<4 THEN 0 ELSE 1 END FROM generate_series(0,4095) gs(n)").unwrap();
    engine.execute("ANALYZE TABLE cache_skew").unwrap();
    let initial = engine.plan_cache().stats().size;
    for (value, expected) in [(0, 4), (1, 4092), (0, 4), (1, 4092)] {
        let rows = rows_of(
            engine
                .execute(&format!("SELECT COUNT(*) FROM cache_skew WHERE v={value}"))
                .unwrap(),
        );
        assert_eq!(
            crate::storage::value_to_string(&rows[0][0]),
            expected.to_string()
        );
    }
    assert_eq!(engine.plan_cache().stats().size, initial + 2);
    let variants: Vec<_> = engine
        .plan_cache()
        .snapshot()
        .into_iter()
        .filter(|e| e.sql.contains(":s0="))
        .collect();
    assert_eq!(variants.len(), 2);
    assert!(variants.iter().all(|e| e.hits >= 1));
}

#[test]
fn low_frequency_prepared_memo_reuses_only_matching_selectivity_tier() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    engine
        .execute("CREATE TABLE memo_skew (id INT PRIMARY KEY, v INT, KEY kv(v))")
        .unwrap();
    engine
        .execute("INSERT INTO memo_skew VALUES (1,0),(2,1),(3,1),(4,1),(5,1),(6,1),(7,1),(8,1)")
        .unwrap();
    engine.execute("ANALYZE TABLE memo_skew").unwrap();
    let mut session = SessionContext::default();
    let sql = "SELECT COUNT(*) FROM memo_skew WHERE v=?";
    let parsed = engine.prepare_cached(&mut session, sql, 1).unwrap();
    let mut state = PreparedSelectMemoState::default();
    let mut plans = Vec::new();
    for (value, expected) in [(0, 1), (1, 7), (0, 1)] {
        let rows = rows_of(
            compiled(
                &engine,
                &mut session,
                &mut state,
                &parsed,
                sql,
                &[Value::Int(value)],
            )
            .unwrap()
            .unwrap(),
        );
        assert_eq!(
            crate::storage::value_to_string(&rows[0][0]),
            expected.to_string()
        );
        let PreparedSelectMemoState::Ready(memo) = &state else {
            panic!("compiled memo");
        };
        plans.push(memo.compiled.clone());
    }
    assert!(!std::sync::Arc::ptr_eq(&plans[0], &plans[1]));
    assert!(std::sync::Arc::ptr_eq(&plans[0], &plans[2]));
}

#[test]
fn scalar_point_plan_reuses_operator_and_rebinds_scalar_results() {
    let dir = tempfile::tempdir_in("/tmp/mydb").unwrap();
    let engine = open_test_engine(dir.path());
    for sql in [
        "CREATE TABLE scalar_point_rows (tenant INT,id INT,v INT,PRIMARY KEY(tenant,id))",
        "CREATE TABLE scalar_point_limit (id INT PRIMARY KEY,n INT)",
        "INSERT INTO scalar_point_rows VALUES (1,1,10),(1,2,20),(1,3,30)",
        "INSERT INTO scalar_point_limit VALUES (1,1),(2,3)",
    ] {
        engine.execute(sql).unwrap();
    }
    let sql="SELECT v FROM scalar_point_rows WHERE tenant=? AND id=(SELECT n FROM scalar_point_limit WHERE id=?)";
    let mut session = SessionContext::default();
    let parsed = engine.prepare_cached(&mut session, sql, 2).unwrap();
    let mut state = PreparedSelectMemoState::default();
    assert_eq!(
        rows_of(
            compiled(
                &engine,
                &mut session,
                &mut state,
                &parsed,
                sql,
                &[Value::Int(1), Value::Int(1)]
            )
            .unwrap()
            .unwrap()
        ),
        vec![vec![Value::Int(10)]]
    );
    let PreparedSelectMemoState::Ready(memo) = &state else {
        panic!("memo")
    };
    let point = Arc::clone(
        &memo
            .compiled
            .runtime_scalar_point
            .get()
            .unwrap()
            .as_ref()
            .unwrap()
            .compiled,
    );
    engine
        .execute("UPDATE scalar_point_limit SET n=2 WHERE id=1")
        .unwrap();
    assert_eq!(
        rows_of(
            compiled(
                &engine,
                &mut session,
                &mut state,
                &parsed,
                sql,
                &[Value::Int(1), Value::Int(1)]
            )
            .unwrap()
            .unwrap()
        ),
        vec![vec![Value::Int(20)]]
    );
    let PreparedSelectMemoState::Ready(memo) = &state else {
        panic!("memo")
    };
    assert!(Arc::ptr_eq(
        &point,
        &memo
            .compiled
            .runtime_scalar_point
            .get()
            .unwrap()
            .as_ref()
            .unwrap()
            .compiled
    ));
    engine
        .execute("UPDATE scalar_point_limit SET n=NULL WHERE id=1")
        .unwrap();
    assert!(rows_of(
        compiled(
            &engine,
            &mut session,
            &mut state,
            &parsed,
            sql,
            &[Value::Int(1), Value::Int(1)]
        )
        .unwrap()
        .unwrap()
    )
    .is_empty());
    assert_eq!(
        rows_of(
            compiled(
                &engine,
                &mut session,
                &mut state,
                &parsed,
                sql,
                &[Value::Int(1), Value::Int(2)]
            )
            .unwrap()
            .unwrap()
        ),
        vec![vec![Value::Int(30)]]
    );
    engine
        .execute("ALTER TABLE scalar_point_rows ADD COLUMN extra INT DEFAULT 7")
        .unwrap();
    assert_eq!(
        rows_of(
            compiled(
                &engine,
                &mut session,
                &mut state,
                &parsed,
                sql,
                &[Value::Int(1), Value::Int(2)]
            )
            .unwrap()
            .unwrap()
        ),
        vec![vec![Value::Int(30)]]
    );
    engine
        .execute("ALTER TABLE scalar_point_limit MODIFY COLUMN n BIGINT")
        .unwrap();
    assert_eq!(
        rows_of(
            compiled(
                &engine,
                &mut session,
                &mut state,
                &parsed,
                sql,
                &[Value::Int(1), Value::Int(2)]
            )
            .unwrap()
            .unwrap()
        ),
        vec![vec![Value::Int(30)]]
    );
}

#[test]
fn scalar_point_numeric_boundaries_match_apply_oracle() {
    let dir = tempfile::tempdir_in("/tmp/mydb").unwrap();
    let engine = open_test_engine(dir.path());
    for sql in [
        "CREATE TABLE scalar_decimal_rows (tenant INT,id DECIMAL(20,2),PRIMARY KEY(tenant,id))",
        "CREATE TABLE scalar_decimal_limit (id INT PRIMARY KEY,n DECIMAL(20,3))",
        "INSERT INTO scalar_decimal_rows VALUES(1,1.00),(1,1.01)",
        "INSERT INTO scalar_decimal_limit VALUES(1,1.004)",
        "CREATE TABLE scalar_float_rows (tenant INT,id FLOAT,PRIMARY KEY(tenant,id))",
        "CREATE TABLE scalar_float_limit (id INT PRIMARY KEY,n DOUBLE)",
        "INSERT INTO scalar_float_rows VALUES(1,0.1),(1,1.0)",
        "INSERT INTO scalar_float_limit VALUES(1,0.1)",
        "CREATE TABLE scalar_wide_rows (tenant INT,id DECIMAL(20,0),PRIMARY KEY(tenant,id))",
        "CREATE TABLE scalar_wide_limit (id INT PRIMARY KEY,n DOUBLE)",
        "INSERT INTO scalar_wide_rows VALUES(1,9007199254740992),(1,9007199254740993)",
        "INSERT INTO scalar_wide_limit VALUES(1,9007199254740992)",
    ] {
        engine.execute(sql).unwrap();
    }
    for kind in ["decimal", "float", "wide"] {
        let sql=format!("SELECT id FROM scalar_{kind}_rows WHERE tenant=? AND id=(SELECT n FROM scalar_{kind}_limit WHERE id=?)");
        let oracle=format!("SELECT id FROM scalar_{kind}_rows WHERE tenant=1 AND id=(SELECT n FROM scalar_{kind}_limit WHERE id=1)");
        let mut session = SessionContext::default();
        let parsed = engine.prepare_cached(&mut session, &sql, 2).unwrap();
        let mut state = PreparedSelectMemoState::default();
        for value in ["1.004", "1.000", "1.006"] {
            if kind == "decimal" {
                engine
                    .execute(&format!(
                        "UPDATE scalar_decimal_limit SET n={value} WHERE id=1"
                    ))
                    .unwrap();
            }
            let expected = rows_of(engine.execute(&oracle).unwrap());
            let actual = rows_of(
                compiled(
                    &engine,
                    &mut session,
                    &mut state,
                    &parsed,
                    &sql,
                    &[Value::Int(1), Value::Int(1)],
                )
                .unwrap()
                .unwrap(),
            );
            assert_eq!(actual, expected, "{kind}, {value}");
        }
    }
}

#[test]
fn prepared_unique_pair_projects_and_rebinds_under_mvcc() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    engine.execute("CREATE TABLE catalog_pair (region INT, id INT, note VARCHAR(64), amount DECIMAL(8,2), PRIMARY KEY (region,id))").unwrap();
    engine
        .execute("CREATE TABLE regions_pair (code INT PRIMARY KEY, label VARCHAR(30))")
        .unwrap();
    engine
        .execute("INSERT INTO catalog_pair VALUES (1,1,'x',1.50),(2,1,NULL,3.50),(3,2,'z',NULL)")
        .unwrap();
    engine
        .execute("INSERT INTO regions_pair VALUES (1,'north'),(2,'south')")
        .unwrap();
    let sql = "SELECT a.amount, b.label AS title, a.note, b.label FROM catalog_pair a JOIN regions_pair b ON b.code=a.region WHERE a.region=? AND a.id=?";
    let mut session = SessionContext::default();
    let parsed = engine.prepare_cached(&mut session, sql, 2).unwrap();
    let mut state = PreparedSelectMemoState::default();
    let mut writer = SessionContext::default();
    engine.execute_with_session(&mut writer, "BEGIN").unwrap();
    engine
        .execute_with_session(&mut writer, "UPDATE regions_pair SET code=4 WHERE code=1")
        .unwrap();
    for params in [
        [Value::Int(1), Value::Int(1)],
        [Value::Int(2), Value::Int(1)],
        [Value::Int(3), Value::Int(2)],
        [Value::Int(2), Value::Int(3)],
        [Value::Null, Value::Int(1)],
        [Value::Int(1), Value::Int(1)],
    ] {
        let actual = crate::engine::api::with_shared_result_metadata(|| {
            compiled(&engine, &mut session, &mut state, &parsed, sql, &params)
                .unwrap()
                .unwrap()
        });
        if params == [Value::Int(1), Value::Int(1)] {
            assert!(matches!(actual, QueryResponse::SharedResultSet(_)));
        }
        let expected = legacy(&engine, &mut session, &parsed, sql, &params).unwrap();
        let (QueryResponse::ResultSet(actual), QueryResponse::ResultSet(expected)) =
            (actual.materialize().unwrap(), expected)
        else {
            panic!("expected two result sets");
        };
        assert_eq!(actual.rows, expected.rows);
        assert_eq!(actual.columns, expected.columns);
        if params == [Value::Int(1), Value::Int(1)] {
            assert_eq!(actual.rows.len(), 1);
            assert_eq!(crate::types::value_str(&actual.rows[0][1]), Some("north"));
            assert_eq!(actual.rows[0][3], actual.rows[0][1]);
        }
    }
    let PreparedSelectMemoState::Ready(ref mut ready) = state else {
        panic!("missing join memo")
    };
    // Match the protocol boundary after the previous command's response.
    session.workload_spare = session.workload.take();
    let mut permit = None;
    let direct = {
        let _catalog = engine.db.catalog_admission().try_read().unwrap();
        crate::engine::api::with_shared_result_metadata(|| {
            engine.try_execute_prepared_select_inline(
                &mut session,
                ready,
                &parsed,
                sql,
                &[Value::Int(1), Value::Int(1)],
                &mut permit,
            )
        })
        .expect("bounded join should run under immediate admission")
        .unwrap()
    };
    assert!(matches!(direct, QueryResponse::SharedResultSet(_)));
    assert_eq!(rows_of(direct).len(), 1);
    drop(permit);
    engine
        .execute_with_session(&mut writer, "ROLLBACK")
        .unwrap();
    let PreparedSelectMemoState::Ready(memo) = state else {
        panic!("expected a cached plan");
    };
    assert!(
        matches!(
            memo.compiled.executable.as_ref(),
            crate::engine::cache::CompiledOperator::ProjectedPointJoin(_)
        ),
        "expected compiled point join, got {:?}",
        memo.compiled.executable
    );
}

#[test]
fn prepared_unique_pair_rechecks_join_keys_and_declines_residuals() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    engine
        .execute("CREATE TABLE single_l (id INT PRIMARY KEY, k INT, v INT)")
        .unwrap();
    engine
        .execute("CREATE TABLE single_r (id INT PRIMARY KEY, k INT, v INT)")
        .unwrap();
    engine
        .execute("INSERT INTO single_l VALUES (1,2,10),(2,4,20),(3,NULL,30)")
        .unwrap();
    engine
        .execute("INSERT INTO single_r VALUES (1,2,11),(2,7,21),(3,NULL,31)")
        .unwrap();
    let mut session = SessionContext::default();
    for (on, eligible) in [
        ("l.k=r.k", true),
        ("l.k=r.k AND l.v>r.v", false),
        ("l.k<=>r.k", false),
    ] {
        let sql = format!("SELECT /*+ HASH_JOIN(l, r) */ l.v AS val, r.v FROM single_l l JOIN single_r r ON {on} WHERE l.id=? AND r.id=?");
        let parsed = engine.prepare_cached(&mut session, &sql, 2).unwrap();
        let mut state = PreparedSelectMemoState::default();
        for id in 1..=3 {
            let params = [Value::Int(id), Value::Int(id)];
            let result = crate::engine::api::with_shared_result_metadata(|| {
                compiled(&engine, &mut session, &mut state, &parsed, &sql, &params)
                    .unwrap()
                    .unwrap()
            });
            let expected = legacy(&engine, &mut session, &parsed, &sql, &params).unwrap();
            assert_eq!(rows_of(result), rows_of(expected), "{on} id={id}");
            let PreparedSelectMemoState::Ready(ref memo) = state else {
                panic!("expected memo")
            };
            assert_eq!(
                matches!(
                    memo.compiled.executable.as_ref(),
                    crate::engine::cache::CompiledOperator::ProjectedPointJoin(_)
                ),
                eligible,
                "{on}"
            );
        }
    }
}

#[test]
fn small_qualified_join_reuses_native_projection_and_matches_streaming() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    let mut session = SessionContext::default();
    for sql in [
        "CREATE TABLE jobs(id INT PRIMARY KEY, tag VARCHAR(24), slot INT, note VARCHAR(24), hidden INT INVISIBLE)",
        "CREATE TABLE flags(tag VARCHAR(24), slot INT, flag INT, UNIQUE KEY pair_key(tag,slot))",
        "INSERT INTO jobs(id,tag,slot,note) VALUES (1,'Alpha',1,NULL),(2,'Alpha',2,'other'),(3,'Beta',1,'off'),(4,'Alpha',NULL,NULL)",
        "INSERT INTO flags VALUES ('Alpha',1,1),('Alpha',2,NULL),('Beta',1,0),('X',1,1),('Y',2,1)",
        "ANALYZE TABLE jobs", "ANALYZE TABLE flags",
    ] {
        engine.execute(sql).unwrap();
    }
    for (tag, expected) in [
        ("Alpha", true),
        ("missing", false),
        ("Beta", false),
        ("Alpha", true),
    ] {
        let sql = format!("SELECT j.* FROM jobs j LEFT JOIN flags f ON j.tag=f.tag AND j.slot=f.slot WHERE j.tag='{tag}' AND !ISNULL(f.flag) AND f.flag<>0");
        let response = QueryEngine::execute(&engine, &mut session, &sql).unwrap();
        let QueryResponse::ResultSet(actual) = response else {
            panic!("small qualified projection should complete without a worker");
        };
        let reference = engine.execute_streaming_for_test(&sql).unwrap();
        assert!(matches!(reference, QueryResponse::StreamingResultSet(_)));
        let QueryResponse::ResultSet(reference) = reference.materialize().unwrap() else {
            unreachable!()
        };
        assert_eq!(actual.columns, reference.columns);
        assert_eq!(actual.rows, reference.rows);
        assert_eq!(actual.columns.len(), 4);
        assert_eq!(actual.rows.len(), usize::from(expected));
        if expected {
            assert_eq!(actual.rows[0][0], Value::Int(1));
            assert_eq!(actual.rows[0][3], Value::Null);
        }
    }
}

#[test]
fn small_qualified_probe_reverts_to_streaming_on_underestimate() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    let mut session = SessionContext::default();
    engine
        .execute("CREATE TABLE items(id INT PRIMARY KEY, bucket INT)")
        .unwrap();
    engine.execute("INSERT INTO items VALUES (0,0)").unwrap();
    engine.execute("ANALYZE TABLE items").unwrap();
    let sql = "SELECT i.* FROM items i WHERE i.bucket=0";
    let small = QueryEngine::execute(&engine, &mut session, sql).unwrap();
    assert!(matches!(&small, QueryResponse::ResultSet(_)));
    assert_eq!(rows_of(small).len(), 1);
    let values = (1..=320)
        .map(|id| format!("({id},0)"))
        .collect::<Vec<_>>()
        .join(",");
    engine
        .execute(&format!("INSERT INTO items VALUES {values}"))
        .unwrap();
    let response = QueryEngine::execute(&engine, &mut session, sql).unwrap();
    assert!(matches!(response, QueryResponse::StreamingResultSet(_)));
    let mut rows = rows_of(response);
    rows.sort_by_key(|row| {
        if let Value::Int(id) = row[0] {
            id
        } else {
            unreachable!()
        }
    });
    assert_eq!(
        rows,
        (0..=320)
            .map(|i| vec![Value::Int(i), Value::Int(0)])
            .collect::<Vec<_>>()
    );
}

#[test]
fn small_qualified_outer_join_preserves_nullable_metadata_on_miss_and_hit() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    let mut session = SessionContext::default();
    engine
        .execute("CREATE TABLE queue_jobs (k INT, active INT)")
        .unwrap();
    engine
        .execute("CREATE TABLE owners (id INT PRIMARY KEY, label VARCHAR(8) NOT NULL)")
        .unwrap();
    engine
        .execute("INSERT INTO queue_jobs VALUES (1,1),(9,2)")
        .unwrap();
    engine
        .execute("INSERT INTO owners VALUES (1,'a'),(2,'b'),(3,'c')")
        .unwrap();
    let not_null = crate::mysql::protocol::NOT_NULL_FLAG;
    for (key, expected) in [(2, Value::Null), (1, Value::Int(1)), (2, Value::Null)] {
        let sql = format!(
            "SELECT r.* FROM queue_jobs q LEFT JOIN owners r ON r.id=q.k WHERE q.active={key}"
        );
        let QueryResponse::ResultSet(actual) =
            QueryEngine::execute(&engine, &mut session, &sql).unwrap()
        else {
            panic!("expected a synchronous outer join");
        };
        let QueryResponse::ResultSet(reference) = engine
            .execute_streaming_for_test(&sql)
            .unwrap()
            .materialize()
            .unwrap()
        else {
            unreachable!()
        };
        assert_eq!(actual.columns, reference.columns);
        assert_eq!(actual.rows, reference.rows);
        assert_eq!(actual.rows.len(), 1);
        assert_eq!(actual.rows[0][0], expected);
        assert!(actual
            .columns
            .iter()
            .all(|c| c.source.flags & not_null == 0));
    }
    let QueryResponse::ResultSet(base) = engine
        .execute("SELECT o.* FROM owners o WHERE o.id=1")
        .unwrap()
        .materialize()
        .unwrap()
    else {
        unreachable!()
    };
    assert!(base.columns.iter().all(|c| c.source.flags & not_null != 0));
}

#[test]
fn quoted_text_select_rebinds_utf8_preserves_constants_and_warnings() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    let mut session = SessionContext::default();
    engine
        .execute("CREATE TABLE names(id INT PRIMARY KEY, tag VARCHAR(32), info VARCHAR(12))")
        .unwrap();
    engine
        .execute("INSERT INTO names VALUES(1,'甲','on'),(2,'β!','ok'),(3,'乙',NULL),(4,'a','off')")
        .unwrap();
    let first =
        "SELECT id FROM names WHERE tag='甲' AND (1 = 0 OR (!ISNULL(info) AND info != 'off'))";
    let sql_for = |name: &str| first.replace("甲", name);
    assert_eq!(
        rows_of(engine.execute_with_session(&mut session, first).unwrap()).len(),
        1
    );
    assert_eq!(session.warnings.len(), 1);
    let (parsed, _, shape) = engine
        .cached_text_statement(&session, first)
        .expect("string-only template");
    assert!(shape.contains("1 = 0"));
    let qualified = std::sync::Arc::new(
        engine
            .prepare_statement_template(&mut session, first, (*parsed).clone())
            .unwrap(),
    );
    let mut state = PreparedSelectMemoState::default();
    for (name, expected) in [
        ("未匹配", None),
        ("β!", Some(2)),
        ("乙", None),
        ("a", None),
        ("甲", Some(1)),
    ] {
        let sql = sql_for(name);
        let (source, params, rebound) = engine.cached_text_statement(&session, &sql).unwrap();
        assert!(std::sync::Arc::ptr_eq(&source, &parsed));
        assert_eq!(shape, rebound);
        assert_eq!(
            params,
            vec![
                Value::String(name.to_owned()),
                Value::String("off".to_owned())
            ]
        );
        let expected = expected
            .map(|id| vec![vec![Value::Int(id)]])
            .unwrap_or_default();
        let actual = crate::engine::params::with_auto_params_slice(&params, || {
            compiled(&engine, &mut session, &mut state, &qualified, &sql, &params)
        })
        .expect("compiled text select")
        .unwrap();
        assert_eq!(rows_of(actual), expected);
        assert_eq!(session.warnings.len(), 1);
        let fallback = engine
            .execute_parsed_with_params(&mut session, &sql, source, params, rebound)
            .unwrap();
        assert_eq!(rows_of(fallback), expected);
        assert_eq!(session.warnings.len(), 1);
    }
    let changed = first.replace("1 = 0", "1 = 1").replace("甲", "乙");
    assert!(engine.cached_text_statement(&session, &changed).is_none());
    assert_eq!(
        rows_of(engine.execute_with_session(&mut session, &changed).unwrap()),
        vec![vec![Value::Int(3)]]
    );
    for bad in [
        "'甲''乙'",
        "'甲\\'乙'",
        "_binary'甲'",
        "N'甲'",
        "'甲' /*x*/",
        "'甲' '乙'",
        "'甲",
        "?",
    ] {
        assert!(
            engine
                .cached_text_statement(&session, &first.replace("'甲'", bad))
                .is_none(),
            "{bad}"
        );
    }
    session.sql_mode = "NO_BACKSLASH_ESCAPES".to_string();
    assert!(engine.cached_text_statement(&session, first).is_none());
}

#[test]
fn dict_kernel_text_in_rebinds_each_list_and_trailing_values() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    let mut session = SessionContext::default();
    engine
        .execute("CREATE TABLE tags(id INT PRIMARY KEY, tag VARCHAR(32), flag VARCHAR(8))")
        .unwrap();
    engine
        .execute("INSERT INTO tags VALUES(1,'甲','a'),(2,'乙','b'),(3,'z','c'),(4,NULL,'c')")
        .unwrap();
    let first = "SELECT id FROM tags WHERE tag IN ('x','x','甲') AND flag NOT IN ('x','y','y','y','b') AND flag != 'z' ORDER BY id";
    assert_eq!(
        rows_of(engine.execute_with_session(&mut session, first).unwrap()),
        vec![vec![Value::Int(1)]]
    );
    let (parsed, _, _) = engine
        .cached_text_statement(&session, first)
        .expect("verified exact arity");
    let qualified = std::sync::Arc::new(
        engine
            .prepare_statement_template(&mut session, first, (*parsed).clone())
            .unwrap(),
    );
    let mut state = PreparedSelectMemoState::default();
    for (last, excluded, tail, expected) in [
        ("乙", "a", "c", Some(2)),
        ("甲", "a", "b", None),
        ("z", "a", "c", None),
        ("z", "a", "b", Some(3)),
    ] {
        let sql = format!("SELECT id FROM tags WHERE tag IN ('x','x','{last}') AND flag NOT IN ('x','y','y','y','{excluded}') AND flag != '{tail}' ORDER BY id");
        let (source, params, shape) = engine.cached_text_statement(&session, &sql).unwrap();
        assert!(std::sync::Arc::ptr_eq(&source, &parsed));
        assert_eq!(params.len(), 9);
        let actual = crate::engine::params::with_auto_params_slice(&params, || {
            compiled(&engine, &mut session, &mut state, &qualified, &sql, &params)
        })
        .unwrap()
        .unwrap();
        let rows = expected
            .map(|id| vec![vec![Value::Int(id)]])
            .unwrap_or_default();
        assert_eq!(rows_of(actual), rows);
        assert_eq!(
            rows_of(
                engine
                    .execute_parsed_with_params(&mut session, &sql, source, params, shape)
                    .unwrap()
            ),
            rows
        );
    }
    let null = first.replace("'b')", "NULL)");
    assert!(rows_of(engine.execute_with_session(&mut session, &null).unwrap()).is_empty());
}

#[test]
fn dict_kernel_text_in_preserves_limit_slots_and_arity_bound() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    let mut session = SessionContext::default();
    engine
        .execute("CREATE TABLE ints(id INT PRIMARY KEY)")
        .unwrap();
    engine
        .execute("INSERT INTO ints VALUES(1),(2),(3)")
        .unwrap();
    for n in [3, 4, 11, 63, 64, 65] {
        let list = (1..=n).map(|v| v.to_string()).collect::<Vec<_>>().join(",");
        let sql = format!("SELECT id FROM ints WHERE id IN ({list}) ORDER BY id LIMIT 2 OFFSET 1");
        let expected = rows_of(engine.execute_with_session(&mut session, &sql).unwrap());
        assert_eq!(expected, vec![vec![Value::Int(2)], vec![Value::Int(3)]]);
        let cached = engine.cached_text_statement(&session, &sql);
        if n > 64 {
            // A literal-only fallback may be cached by exact SQL, but the
            // oversized list must not publish a shared parameter template.
            assert!(cached.is_none_or(|(_, params, _)| params.is_empty()));
            let changed = sql.replace("(1,2,3,", "(1,0,3,");
            assert_eq!(
                rows_of(engine.execute_with_session(&mut session, &changed).unwrap()),
                vec![vec![Value::Int(3)]]
            );
            continue;
        }
        let (source, params, shape) = cached.unwrap_or_else(|| panic!("arity {n}"));
        assert_eq!(params.len(), n + 2);
        assert_eq!(
            rows_of(
                engine
                    .execute_parsed_with_params(&mut session, &sql, source, params, shape)
                    .unwrap()
            ),
            expected
        );
    }
}

#[test]
fn dict_kernel_selectivity_rechecks_changed_values_and_catalog() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    let mut session = SessionContext::default();
    engine
        .execute("CREATE TABLE freq(id INT PRIMARY KEY, v VARCHAR(32), KEY kv(v))")
        .unwrap();
    engine
        .execute("INSERT INTO freq VALUES(1,'rare'),(2,'x'),(3,'x'),(4,'x'),(5,NULL)")
        .unwrap();
    engine.execute("ANALYZE TABLE freq").unwrap();
    let sql = "SELECT id FROM freq WHERE v=? ORDER BY id";
    let parsed = engine.prepare_cached(&mut session, sql, 1).unwrap();
    let mut state = PreparedSelectMemoState::default();
    let rare = Value::String("rare".into());
    let hot = Value::String("x".into());
    let first = compiled(
        &engine,
        &mut session,
        &mut state,
        &parsed,
        sql,
        std::slice::from_ref(&rare),
    )
    .unwrap()
    .unwrap();
    assert_eq!(rows_of(first), vec![vec![Value::Int(1)]]);
    let PreparedSelectMemoState::Ready(memo) = &state else {
        panic!("prepared memo")
    };
    engine.remember_direct_select(&std::sync::Arc::from(sql), &parsed, memo, 4096);
    let fresh = engine
        .try_prepare_direct_select(&mut SessionContext::default(), sql, 1, None)
        .unwrap()
        .unwrap()
        .initial_memo
        .unwrap();
    let validate = |memo: &crate::engine::api::PreparedSelectMemo, value: &Value| {
        let mut suffix = None;
        let valid = crate::engine::executor::compiled_select::memo_matches_execution(
            engine.db_for_tests(),
            memo,
            engine.plan_cache().current_epoch(),
            &session,
            std::slice::from_ref(value),
            &mut suffix,
        );
        (valid, suffix.is_some())
    };
    assert_eq!(validate(&fresh, &hot), (false, true));
    assert!(fresh.selectivity_sample.get().is_none());
    assert_eq!(validate(&fresh, &rare), (true, true));
    assert_eq!(validate(&fresh, &rare), (true, false));
    assert_eq!(validate(&fresh, &hot), (false, true));
    let check = |value: &Value| validate(memo, value);
    assert_eq!(check(&rare), (true, false));
    assert_eq!(check(&hot), (false, true));
    assert!(!check(&Value::Int(1)).0);
    engine
        .execute("UPDATE freq SET v='rare' WHERE id IN (2,3,4)")
        .unwrap();
    engine.execute("ANALYZE TABLE freq").unwrap();
    assert!(!check(&rare).0);
    for value in [rare, hot, Value::Null, Value::String("z".repeat(4096))] {
        let values = [value];
        let expected = rows_of(legacy(&engine, &mut session, &parsed, sql, &values).unwrap());
        let response = compiled(&engine, &mut session, &mut state, &parsed, sql, &values)
            .unwrap()
            .unwrap();
        assert_eq!(rows_of(response), expected);
        if matches!(&values[0], Value::String(v) if v.len() > 2048) {
            let mut fresh = PreparedSelectMemoState::default();
            let response = compiled(&engine, &mut session, &mut fresh, &parsed, sql, &values)
                .unwrap()
                .unwrap();
            assert_eq!(rows_of(response), expected);
            let PreparedSelectMemoState::Ready(memo) = fresh else {
                panic!("prepared memo")
            };
            assert!(matches!(memo.selectivity_sample.get(), Some(None)));
        }
    }
}

#[test]
fn reprepare_select_guards_catalog_temporary_tables_and_settings() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    let mut session = SessionContext::default();
    engine
        .execute("CREATE TABLE rprep (id INT PRIMARY KEY, tag VARCHAR(16))")
        .unwrap();
    engine
        .execute("INSERT INTO rprep VALUES (1,'x'),(2,'y')")
        .unwrap();
    let sql = "SELECT id AS k,tag FROM rprep WHERE tag=? ORDER BY id LIMIT ?";
    let parsed = engine.prepare_cached(&mut session, sql, 2).unwrap();
    let mut state = PreparedSelectMemoState::default();
    let values = [Value::String("x".into()), Value::UInt(1)];
    let result = compiled(&engine, &mut session, &mut state, &parsed, sql, &values)
        .unwrap()
        .unwrap();
    assert_eq!(rows_of(result).len(), 1);
    let PreparedSelectMemoState::Ready(memo) = state else {
        panic!("expected memo")
    };
    let expected = engine
        .describe_prepared_statement(&mut session, sql)
        .unwrap();
    let fresh = engine
        .try_prepare_direct_select(&mut session, sql, 2, None)
        .unwrap()
        .unwrap();
    assert_eq!(fresh.parsed, parsed);
    assert_eq!(fresh.columns, expected);
    let bad = engine
        .try_prepare_direct_select(&mut session, sql, 1, None)
        .unwrap()
        .err()
        .unwrap();
    assert_eq!(
        bad,
        engine.prepare_cached(&mut session, sql, 1).unwrap_err()
    );
    let reopen = |session: &mut SessionContext| {
        engine.try_prepare_direct_select(session, sql, 2, Some(&memo))
    };
    assert_eq!(reopen(&mut session).unwrap().unwrap().columns, expected);
    let limit = session.sysvars.sql_select_limit;
    session.sysvars.sql_select_limit = 3;
    assert!(reopen(&mut session).is_none());
    session.sysvars.sql_select_limit = limit;
    engine
        .execute_with_session(
            &mut session,
            "CREATE TEMPORARY TABLE rprep(id INT, tag INT)",
        )
        .unwrap();
    assert!(reopen(&mut session).is_none());
    engine
        .execute_with_session(&mut session, "DROP TEMPORARY TABLE rprep")
        .unwrap();
    engine
        .execute("ALTER TABLE rprep ADD COLUMN other INT")
        .unwrap();
    assert!(reopen(&mut session).is_none());
}

#[test]
fn reprepare_select_declines_dynamic_or_unbounded_metadata() {
    for sql in [
        "SELECT * FROM t",
        "SELECT ? FROM t",
        "SELECT f(id) FROM t",
        "SELECT id FROM t WHERE id IN (SELECT id FROM u)",
        "SELECT id FROM t FOR UPDATE",
        "SELECT id FROM t JOIN u ON t.k=u.k",
        "SELECT id FROM t WHERE tag=@@sql_mode",
        "SELECT id FROM t WHERE k=ABS(?)",
        "SELECT id FROM t WHERE k=1 ORDER BY f(k)",
    ] {
        let stmt = crate::parser::parse_statement(sql).unwrap();
        assert!(
            crate::engine::executor::direct_prepare_select_bytes(&stmt).is_none(),
            "{sql}"
        );
    }
    let list = vec!["?"; 257].join(",");
    let stmt =
        crate::parser::parse_statement(&format!("SELECT id FROM t WHERE id IN ({list})")).unwrap();
    assert!(crate::engine::executor::direct_prepare_select_bytes(&stmt).is_none());
}

#[test]
fn reprepare_select_fresh_connection_only_borrows_the_physical_plan() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    engine
        .execute("CREATE TABLE fresh_ps (id INT PRIMARY KEY, tag VARCHAR(16))")
        .unwrap();
    engine
        .execute("INSERT INTO fresh_ps VALUES (1,'x'),(2,'y')")
        .unwrap();
    let sql = "SELECT id FROM fresh_ps WHERE tag=?";
    let mut a = SessionContext::default();
    let parsed = engine.prepare_cached(&mut a, sql, 1).unwrap();
    let mut state = PreparedSelectMemoState::default();
    let first = compiled(
        &engine,
        &mut a,
        &mut state,
        &parsed,
        sql,
        &[Value::String("x".into())],
    )
    .unwrap()
    .unwrap();
    let PreparedSelectMemoState::Ready(memo) = state else {
        panic!("expected plan")
    };
    engine.remember_direct_select(&std::sync::Arc::from(sql), &parsed, &memo, 4096);
    let mut b = SessionContext::default();
    let open = |s: &mut SessionContext| {
        engine
            .try_prepare_direct_select(s, sql, 1, None)
            .unwrap()
            .unwrap()
            .initial_memo
    };
    let fresh = open(&mut b).expect("shortcut");
    assert!(!std::sync::Arc::ptr_eq(&memo, &fresh));
    assert!(std::sync::Arc::ptr_eq(&memo.compiled, &fresh.compiled));
    assert!(fresh.selectivity_sample.get().is_none());
    assert!(fresh.alternates.lock().is_empty());
    assert_eq!(
        fresh
            .authorized_auth_epoch
            .load(std::sync::atomic::Ordering::Relaxed),
        0
    );
    let mut other = PreparedSelectMemoState::Ready(fresh);
    let values = [Value::String("y".into())];
    let second = compiled(&engine, &mut b, &mut other, &parsed, sql, &values)
        .unwrap()
        .unwrap();
    let expected = legacy(&engine, &mut b, &parsed, sql, &values).unwrap();
    let rows = rows_of(second);
    assert_ne!(rows_of(first), rows);
    assert_eq!(rows, rows_of(expected));
    b.sysvars.sql_select_limit = 4;
    assert!(open(&mut b).is_none());
    engine
        .execute("ALTER TABLE fresh_ps ADD COLUMN extra INT")
        .unwrap();
    assert!(open(&mut a).is_none());
}

#[test]
fn merged_join_rebinds_patterns_and_invalidates_discarded_columns() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    let mut session = SessionContext::default();
    engine
        .execute("CREATE TABLE driver(k INT, label VARCHAR(20))")
        .unwrap();
    engine
        .execute("CREATE TABLE detail(k INT, tag INT, extra INT, KEY ix(k,tag))")
        .unwrap();
    engine
        .execute("INSERT INTO driver VALUES (1,'west'),(2,NULL),(3,'east')")
        .unwrap();
    engine
        .execute("INSERT INTO detail VALUES (1,1,5),(1,1,6),(2,1,7),(3,NULL,8)")
        .unwrap();
    let sql = "SELECT COUNT(1) FROM (SELECT d.k, v.extra FROM driver d
        LEFT JOIN (SELECT * FROM detail WHERE tag=1) v ON d.k=v.k
        WHERE d.label LIKE ? ORDER BY d.k) x";
    let parsed = engine.prepare_cached(&mut session, sql, 1).unwrap();
    let mut state = PreparedSelectMemoState::default();
    let mut first = None;
    for (value, expected) in [("%es%", 2), ("%as%", 1), ("%absent%", 0), ("%st%", 3)] {
        let params = [Value::String(value.into())];
        let result = compiled(&engine, &mut session, &mut state, &parsed, sql, &params)
            .expect("merged join should use a compiled plan")
            .unwrap();
        assert_eq!(rows_of(result), vec![vec![Value::Int(expected)]]);
        let PreparedSelectMemoState::Ready(memo) = &state else {
            panic!()
        };
        assert!(Arc::ptr_eq(
            first.get_or_insert_with(|| Arc::clone(&memo.compiled)),
            &memo.compiled
        ));
    }
    let params = [Value::Null];
    assert_eq!(
        rows_of(
            compiled(&engine, &mut session, &mut state, &parsed, sql, &params)
                .unwrap()
                .unwrap()
        ),
        vec![vec![Value::Int(0)]]
    );
    engine
        .execute("ALTER TABLE detail DROP COLUMN extra")
        .unwrap();
    let params = [Value::String("%es%".into())];
    assert!(compiled(&engine, &mut session, &mut state, &parsed, sql, &params).is_none());
    assert!(legacy(&engine, &mut session, &parsed, sql, &params)
        .unwrap_err()
        .is(crate::error::catalog::ER_BAD_FIELD_ERROR));
}

#[test]
fn merged_join_authorizes_discarded_input_columns_on_every_grant_change() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    for sql in [
        "CREATE TABLE driving(id INT, detail INT)",
        "CREATE TABLE lookup_table(id INT, tag INT)",
        "INSERT INTO driving VALUES(1,23)",
        "INSERT INTO lookup_table VALUES(1,1)",
        "CREATE USER 'reader'@'%' IDENTIFIED BY 'pw'",
        "GRANT SELECT(id) ON test.driving TO 'reader'@'%'",
        "GRANT SELECT ON test.lookup_table TO 'reader'@'%'",
    ] {
        engine.execute(sql).unwrap();
    }
    let sql = "SELECT COUNT(*) FROM (SELECT a.detail FROM test.driving a
        JOIN (SELECT * FROM test.lookup_table WHERE tag=1) b ON a.id=b.id) q";
    let parsed = Arc::new(crate::parser::parse_statement(sql).unwrap());
    let mut session = SessionContext::default();
    session.user = "reader".into();
    session.login_user = session.user.clone();
    session.authenticated_as = crate::engine::auth::AccountKey::new("reader", "%");
    session.auth_epoch = engine.db.auth_catalog().epoch;
    let mut state = PreparedSelectMemoState::default();
    let mut execute = || {
        compiled(&engine, &mut session, &mut state, &parsed, sql, &[])
            .expect("expected a merged physical join")
    };
    assert_eq!(execute().unwrap_err().code(), 1143);
    engine
        .execute("GRANT SELECT(detail) ON test.driving TO 'reader'@'%'")
        .unwrap();
    assert_eq!(rows_of(execute().unwrap()), vec![vec![Value::Int(1)]]);
    engine
        .execute("REVOKE SELECT(detail) ON test.driving FROM 'reader'@'%'")
        .unwrap();
    assert_eq!(execute().unwrap_err().code(), 1143);
}

#[test]
fn merged_join_exact_text_revalidates_shortcut_on_new_connections() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    engine
        .execute("CREATE TABLE keys_a(id INT, name VARCHAR(10))")
        .unwrap();
    engine
        .execute("CREATE TABLE keys_b(id INT, k INT)")
        .unwrap();
    engine
        .execute("INSERT INTO keys_a VALUES (1,'north'), (2,'south')")
        .unwrap();
    let sql = "SELECT COUNT(*) FROM (SELECT a.id, b.k FROM keys_a a
      LEFT JOIN (SELECT * FROM keys_b WHERE k=4) b ON b.id=a.id
      WHERE a.name LIKE '%or%') j";
    let mut first = SessionContext::default();
    let parsed = engine.prepare_cached(&mut first, sql, 0).unwrap();
    let read = |session: &mut SessionContext| {
        let mut state = PreparedSelectMemoState::default();
        let rows = crate::engine::params::with_auto_params_slice(&[], || {
            rows_of(
                compiled(&engine, session, &mut state, &parsed, sql, &[])
                    .unwrap()
                    .unwrap(),
            )
        });
        let PreparedSelectMemoState::Ready(memo) = state else {
            panic!()
        };
        (rows, memo)
    };
    let (rows, old) = read(&mut first);
    assert_eq!(rows, vec![vec![Value::Int(1)]]);
    let mut other = SessionContext::default();
    let lookup = || {
        engine.prepare_shortcuts.lookup(
            &engine.db,
            engine.plan_cache.current_epoch(),
            &SessionContext::default(),
            sql,
            &parsed,
        )
    };
    assert!(lookup().is_some());
    engine
        .execute("INSERT INTO keys_b VALUES (1,4),(1,4)")
        .unwrap();
    let (rows, fresh) = read(&mut other);
    assert_eq!(rows, vec![vec![Value::Int(2)]]);
    assert!(!Arc::ptr_eq(&old, &fresh));
    assert!(Arc::ptr_eq(&old.compiled, &fresh.compiled));
    engine.execute("ALTER TABLE keys_b DROP COLUMN k").unwrap();
    assert!(lookup().is_none());
}

#[test]
fn merged_join_date_ranges_rebind_across_sessions() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    for sql in [
        "CREATE TABLE events(id INT PRIMARY KEY, created DATE, label VARCHAR(20))",
        "CREATE TABLE tags(id INT, k INT, KEY ix(id,k))",
        "INSERT INTO events VALUES (1,CURDATE(),'red'),(2,DATE_SUB(CURDATE(), INTERVAL 9 DAY),'blue'),(3,NULL,'red')",
        "INSERT INTO tags VALUES (1,1),(1,1),(2,2),(3,1)",
    ] {
        engine.execute(sql).unwrap();
    }
    let sql = "SELECT COUNT(1) FROM (SELECT e.id, IF(t.k > 0, 1, 0) AS flag FROM events e
        LEFT JOIN (SELECT * FROM tags WHERE k=1) t ON e.id=t.id
        WHERE DATEDIFF(NOW(),e.created) <= 60 AND e.label LIKE '%e%') x";
    let mut first = SessionContext::default();
    engine
        .prepare_execution(&mut first, sql, None, &[])
        .unwrap()
        .unwrap();
    let shape = first.derived_text.clone().unwrap();
    let mode = crate::engine::api::parse_temporal_sql_mode_bits(&first.sql_mode);
    let mut plan = None;
    let mut qualified = None;
    for (days, pattern, expected) in [
        (60, "%e%", 3),
        (0, "%e%", 2),
        (8, "%blue%", 0),
        (999, "%blue%", 1),
    ] {
        let query = sql
            .replace("<= 60", &format!("<= {days}"))
            .replace("%e%", pattern);
        let mut session = SessionContext::default();
        let ticket = engine
            .try_prepare_execution(&mut session, &query, None, &[])
            .unwrap()
            .unwrap();
        if plan.is_some() {
            assert!(ticket.cost.is_some());
            assert_eq!(
                ticket.ticket.priority,
                crate::util::workload::config().classify(ticket.cost)
            );
            assert!(Arc::ptr_eq(
                ticket.qualified_join.as_ref().unwrap(),
                qualified.as_ref().unwrap()
            ));
        }
        assert!(Arc::ptr_eq(&shape, session.derived_text.as_ref().unwrap()));
        let (template, params, key) = shape.join_binding(&query, mode).unwrap();
        assert_eq!(params, [Value::Int(days), Value::String(pattern.into())]);
        let parsed = engine
            .prepare_text_template(&mut session, &query, &template)
            .unwrap();
        assert!(Arc::ptr_eq(
            qualified.get_or_insert_with(|| Arc::clone(&parsed)),
            &parsed
        ));
        let mut state = PreparedSelectMemoState::default();
        let result = crate::engine::perf_events::with_statement_digest_sql_override(key, || {
            crate::engine::params::with_auto_params_slice(&params, || {
                compiled(&engine, &mut session, &mut state, &parsed, &query, &params)
                    .unwrap()
                    .unwrap()
            })
        });
        assert_eq!(rows_of(result), vec![vec![Value::Int(expected)]]);
        let PreparedSelectMemoState::Ready(memo) = state else {
            panic!()
        };
        assert!(Arc::ptr_eq(
            plan.get_or_insert_with(|| Arc::clone(&memo.compiled)),
            &memo.compiled
        ));
    }
    for value in [
        "-1",
        "1.0",
        "5e0",
        "01",
        "9223372036854775808",
        "NULL",
        "0 OR TRUE",
        "1/**/",
    ] {
        assert!(shape
            .join_binding(&sql.replace("60", value), mode)
            .is_none());
    }
    assert!(shape
        .join_binding(&sql.replace("k > 0", "k > 7"), mode)
        .is_none());
    let (template, _, _) = shape.join_binding(sql, mode).unwrap();
    let qualified = qualified.unwrap();
    engine
        .execute("ALTER TABLE events ADD COLUMN extra INT")
        .unwrap();
    let changed = engine
        .prepare_text_template(&mut first, sql, &template)
        .unwrap();
    assert!(!Arc::ptr_eq(&qualified, &changed));
    let mut other = SessionContext::default();
    other.current_database = "elsewhere".into();
    other.derived_text = Some(Arc::clone(&shape));
    let different = engine
        .prepare_text_template(&mut other, sql, &template)
        .unwrap();
    assert_ne!(different, changed);
    let date_only = sql.replace(" AND e.label LIKE '%e%'", "");
    engine
        .prepare_execution(&mut first, &date_only, None, &[])
        .unwrap()
        .unwrap();
    let (_, params, _) = first
        .derived_text
        .unwrap()
        .join_binding(&date_only.replace("60", "100"), mode)
        .unwrap();
    assert_eq!(params, [Value::Int(100)]);
}
