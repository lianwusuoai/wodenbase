//! Regression: inline derived tables in JOIN positions must take the CBO
//! planner path (a `CteScan` leaf joined via hash / index-nested-loop), not
//! the index-blind in-memory nested-loop fallback.
//!
//! Before the `bridge_join_derived_to_ctes` fix, any query whose join list
//! held an inline `(SELECT ...)` routed to `execute_select_with_cte_joins`,
//! which fully materialised every base table and joined with naive nested
//! loops — no index access, no join reordering. Comma-joined against a large
//! fact table this is catastrophic (TPC-DS Q8: 3.7 s vs ~0.12 s for the same
//! query written with a `WITH` CTE). The derived alias was also unresolvable
//! during `EXPLAIN FORMAT=TREE` (1146 "table '<alias>' does not exist").
//!
//! These tests pin both halves: the result matches the equivalent base-table
//! join (the oracle), and the plan now shows a `CteScan` joined by a real
//! join operator instead of erroring.

use super::*;

fn rows_of(response: QueryResponse) -> Vec<Vec<Value>> {
    match response {
        QueryResponse::ResultSet(r) => r.rows,
        other => panic!("expected result set, got {other:?}"),
    }
}

/// `dd` (date-like dim), `fact` (indexed on the dim key), `addr` (zip source).
/// Mirrors TPC-DS Q8: a fact table comma-joined with a dim and a derived
/// table, where the derived joins on a `SUBSTR` expression key.
fn setup() -> Vec<&'static str> {
    vec![
        "CREATE TABLE dd (d_id INT PRIMARY KEY, yr INT)",
        "CREATE TABLE fact (f_id INT PRIMARY KEY, d_id INT, zip VARCHAR(5), amt INT)",
        "CREATE INDEX idx_fact_d ON fact (d_id)",
        "CREATE TABLE addr (a_id INT PRIMARY KEY, zip VARCHAR(5), flag CHAR(1))",
        // dim: only yr=2000 (d_id=1) qualifies; d_id=2 is yr=1999.
        "INSERT INTO dd VALUES (1, 2000), (2, 1999)",
        // facts: 1,2,3 are in the 2000 dim; 4 is in the 1999 dim (filtered out).
        "INSERT INTO fact VALUES (1, 1, '37845', 10), (2, 1, '37999', 20), \
         (3, 1, '65000', 5), (4, 2, '37111', 99)",
        // addr: flag='Y' keeps prefixes 37 and 65; the 'N' row is filtered out.
        "INSERT INTO addr VALUES (1, '37000', 'Y'), (2, '65111', 'N'), (3, '65222', 'Y')",
        // A materialised equivalent of the derived body, used as the oracle.
        "CREATE TABLE addr_y AS SELECT zip FROM addr WHERE flag = 'Y'",
    ]
}

const DERIVED_QUERY: &str = "SELECT f.zip, SUM(f.amt) AS s \
     FROM fact f, dd, (SELECT zip FROM addr WHERE flag = 'Y') v \
     WHERE f.d_id = dd.d_id AND dd.yr = 2000 \
       AND SUBSTR(f.zip, 1, 2) = SUBSTR(v.zip, 1, 2) \
     GROUP BY f.zip ORDER BY f.zip";

const REAL_TABLE_QUERY: &str = "SELECT f.zip, SUM(f.amt) AS s \
     FROM fact f, dd, addr_y v \
     WHERE f.d_id = dd.d_id AND dd.yr = 2000 \
       AND SUBSTR(f.zip, 1, 2) = SUBSTR(v.zip, 1, 2) \
     GROUP BY f.zip ORDER BY f.zip";

#[test]
fn derived_in_comma_join_matches_base_table_oracle() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    for s in setup() {
        engine.execute(s).unwrap();
    }

    let derived = rows_of(engine.execute(DERIVED_QUERY).unwrap());
    let oracle = rows_of(engine.execute(REAL_TABLE_QUERY).unwrap());

    // Same answer as the equivalent base-table join.
    assert_eq!(
        derived, oracle,
        "derived-in-join diverged from base-table join"
    );

    // And the concrete expected rows (zip groups in the 2000 dim, prefixes
    // matched against the flag='Y' zips): 37845→10, 37999→20, 65000→5.
    assert_eq!(derived.len(), 3, "rows: {derived:?}");
    let zips: Vec<&str> = derived
        .iter()
        .map(|r| crate::types::value_str(&r[0]).expect("zip should be a string value"))
        .collect();
    assert_eq!(zips, ["37845", "37999", "65000"]);
}

#[test]
fn derived_in_plain_equi_join_matches_oracle() {
    // The plain `key = key` derived join shape (no SUBSTR) — the worst case
    // for the old in-memory path. Verifies it too goes through the planner
    // and returns the indexed-join result.
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    for s in setup() {
        engine.execute(s).unwrap();
    }

    let derived = rows_of(
        engine
            .execute(
                "SELECT f.zip, f.amt FROM fact f, (SELECT d_id FROM dd WHERE yr = 2000) v \
                 WHERE f.d_id = v.d_id ORDER BY f.zip",
            )
            .unwrap(),
    );
    let oracle = rows_of(
        engine
            .execute(
                "SELECT f.zip, f.amt FROM fact f JOIN dd ON f.d_id = dd.d_id \
                 WHERE dd.yr = 2000 ORDER BY f.zip",
            )
            .unwrap(),
    );
    assert_eq!(derived, oracle);
    assert_eq!(derived.len(), 3, "rows: {derived:?}");
}

#[test]
fn explain_tree_lowers_join_derived_to_cte_scan() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    for s in setup() {
        engine.execute(s).unwrap();
    }

    // Previously this raised 1146 ("table 'v' does not exist"); now it plans.
    let QueryResponse::ResultSet(result) = engine
        .execute(&format!("EXPLAIN FORMAT=TREE {DERIVED_QUERY}"))
        .unwrap()
    else {
        panic!("expected explain result set");
    };
    let tree = match &result.rows[0][0] {
        Value::String(text) => text.clone(),
        other => panic!("expected tree text, got {other:?}"),
    };

    // The derived table is a CteScan leaf...
    assert!(
        tree.contains("CTE scan"),
        "derived table should lower to a CTE scan, got:\n{tree}"
    );
    // ...joined by a real join operator (hash / nested-loop), proving the
    // query went through the CBO planner rather than the in-memory fallback.
    assert!(
        tree.contains("Hash join") || tree.contains("nested loop join"),
        "plan should use a CBO join operator, got:\n{tree}"
    );
    // The substr equi-predicate is recognised as a join key on the derived
    // side (the in-memory fallback could not express this — it would degrade
    // to a post-filtered cartesian).
    assert!(
        tree.contains("keys: SUBSTRING(f.zip,1,2)=SUBSTRING(v.zip,1,2)")
            || tree.contains("keys: SUBSTRING(v.zip,1,2)=SUBSTRING(f.zip,1,2)"),
        "derived table should join on the substr key, got:\n{tree}"
    );
}

fn shared_group_query(left: &str, right: &str) -> String {
    format!("SELECT m.g,d.k,d.revenue,m.ave FROM (SELECT g,AVG(revenue) ave FROM ({left}) a GROUP BY g) m JOIN ({right}) d ON m.g=d.g WHERE d.revenue <= m.ave ORDER BY m.g,d.k")
}

#[test]
fn repeated_grouped_derived_shares_one_statement_spool_and_survives_spill() {
    use crate::engine::executor::select::SHARED_DERIVED_AGGREGATE_HITS;
    use std::sync::atomic::Ordering::Relaxed;
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    engine
        .execute("CREATE TABLE shared_fact (g INT,k INT,v DECIMAL(18,2),bucket INT)")
        .unwrap();
    engine.execute("INSERT INTO shared_fact SELECT MOD(n,8),MOD(n,29),CASE WHEN MOD(n,11)=0 THEN NULL ELSE MOD(n,53) END,MOD(n,3) FROM generate_series(0,1199) gs(n)").unwrap();
    let leaf =
        "SELECT g,k,SUM(v) revenue FROM shared_fact WHERE bucket BETWEEN 1 AND 1+1 GROUP BY g,k";
    let sql = shared_group_query(leaf, leaf);
    let rows = |sql: &str| rows_of(engine.execute(sql).unwrap().materialize().unwrap());
    let expected =
        crate::util::env::with_vars(&[("WB_SHARED_DERIVED_AGGREGATE", Some("off"))], || {
            rows(&sql)
        });
    for spill in ["0", "64"] {
        crate::util::env::with_vars(&[("WB_CTE_SPILL_THRESHOLD_MB", Some(spill))], || {
            let before = SHARED_DERIVED_AGGREGATE_HITS.load(Relaxed);
            assert_eq!(rows(&sql), expected);
            assert_eq!(
                SHARED_DERIVED_AGGREGATE_HITS.load(Relaxed) - before,
                1,
                "expected a single shared producer"
            );
            let plan = rows(&format!("EXPLAIN ANALYZE {sql}"))[0][0].to_display_string();
            assert!(plan.contains("__wb_shared_agg_"), "{plan}");
        });
    }
    // Re-execution after a write must not reuse an earlier statement's data.
    engine
        .execute("INSERT INTO shared_fact VALUES (0,1,999.99,1)")
        .unwrap();
    let expected =
        crate::util::env::with_vars(&[("WB_SHARED_DERIVED_AGGREGATE", Some("off"))], || {
            rows(&sql)
        });
    assert_eq!(rows(&sql), expected);
}

#[test]
fn shared_aggregate_parameters_compare_values_not_placeholder_positions() {
    use crate::engine::executor::select::SHARED_DERIVED_AGGREGATE_HITS;
    use std::sync::atomic::Ordering::Relaxed;
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    let mut session = SessionContext::default();
    engine
        .execute("CREATE TABLE shared_params (g INT,k INT,v INT,bucket INT)")
        .unwrap();
    engine.execute("INSERT INTO shared_params VALUES (1,1,10,1),(1,2,30,1),(1,1,90,2),(1,2,20,2),(2,1,NULL,1)").unwrap();
    engine
        .execute_with_session(
            &mut session,
            &format!(
                "PREPARE shared_stmt FROM '{}'",
                shared_group_query(
                    "SELECT g,k,SUM(v) revenue FROM shared_params WHERE bucket=? GROUP BY g,k",
                    "SELECT g,k,SUM(v) revenue FROM shared_params WHERE bucket=? GROUP BY g,k"
                )
            ),
        )
        .unwrap();
    for (left, right) in [(1, 1), (1, 2), (2, 2), (2, 1), (1, 1)] {
        engine
            .execute_with_session(&mut session, &format!("SET @l={left},@r={right}"))
            .unwrap();
        let before = SHARED_DERIVED_AGGREGATE_HITS.load(Relaxed);
        let actual = rows_of(
            engine
                .execute_with_session(&mut session, "EXECUTE shared_stmt USING @l,@r")
                .unwrap()
                .materialize()
                .unwrap(),
        );
        assert_eq!(
            SHARED_DERIVED_AGGREGATE_HITS.load(Relaxed) - before,
            u64::from(left == right)
        );
        let sql = shared_group_query(
            &format!(
                "SELECT g,k,SUM(v) revenue FROM shared_params WHERE bucket={left} GROUP BY g,k"
            ),
            &format!(
                "SELECT g,k,SUM(v) revenue FROM shared_params WHERE bucket={right} GROUP BY g,k"
            ),
        );
        let expected =
            crate::util::env::with_vars(&[("WB_SHARED_DERIVED_AGGREGATE", Some("off"))], || {
                rows_of(engine.execute(&sql).unwrap().materialize().unwrap())
            });
        assert_eq!(actual, expected);
    }
}

#[test]
fn shared_aggregate_rejects_warning_producing_arguments_and_volatile_scopes() {
    use crate::engine::executor::select::SHARED_DERIVED_AGGREGATE_HITS;
    use std::sync::atomic::Ordering::Relaxed;
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    engine
        .execute("CREATE TABLE unsafe_shared (g INT,k INT,v VARCHAR(20))")
        .unwrap();
    engine
        .execute("INSERT INTO unsafe_shared VALUES (1,1,'bad'),(1,2,'3')")
        .unwrap();
    for leaf in [
        "SELECT g,k,SUM(v) revenue FROM unsafe_shared GROUP BY g,k",
        "SELECT g,k,SUM(RAND()) revenue FROM unsafe_shared GROUP BY g,k",
        "SELECT g,k,COUNT(*) revenue FROM unsafe_shared GROUP BY g,k LIMIT 1",
        "SELECT g,k,SUM(CAST(v AS SIGNED)) revenue FROM unsafe_shared GROUP BY g,k",
    ] {
        let sql = shared_group_query(leaf, leaf);
        let before = SHARED_DERIVED_AGGREGATE_HITS.load(Relaxed);
        let _ = engine.execute(&sql);
        assert_eq!(SHARED_DERIVED_AGGREGATE_HITS.load(Relaxed), before, "{sql}");
    }
}

#[test]
fn shared_aggregate_preserves_exact_types_nulls_aliases_and_transaction_writes() {
    use crate::engine::executor::select::SHARED_DERIVED_AGGREGATE_HITS;
    use std::sync::atomic::Ordering::Relaxed;
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    let mut session = SessionContext::default();
    engine
        .execute("CREATE TABLE share_types (g DATE,k BIGINT UNSIGNED,v DECIMAL(36,4))")
        .unwrap();
    engine.execute("INSERT INTO share_types VALUES ('2024-01-01',18446744073709551615,1.2500),('2024-01-01',18446744073709551615,NULL),(NULL,0,-2),(NULL,0,2),('2024-01-02',NULL,123456789012345678901234567890.1250),('2024-01-03',7,NULL)").unwrap();
    let leaf = "SELECT g,k,COUNT(*) n,COUNT(v) nn,SUM(v) s,AVG(v) a,MIN(v) lo,MAX(v) hi FROM share_types GROUP BY g,k";
    let sql = format!("SELECT __wb_shared_agg_0.g,__wb_shared_agg_0.k,__wb_shared_agg_0.n,b.nn,__wb_shared_agg_0.s,b.a,__wb_shared_agg_0.lo,b.hi FROM ({leaf}) __wb_shared_agg_0 JOIN ({leaf}) b ON __wb_shared_agg_0.g<=>b.g AND __wb_shared_agg_0.k<=>b.k ORDER BY __wb_shared_agg_0.g,__wb_shared_agg_0.k");
    let mut run = |enabled| {
        crate::util::env::with_vars(&[("WB_SHARED_DERIVED_AGGREGATE", Some(enabled))], || {
            rows_of(
                engine
                    .execute_with_session(&mut session, &sql)
                    .unwrap()
                    .materialize()
                    .unwrap(),
            )
        })
    };
    let before = SHARED_DERIVED_AGGREGATE_HITS.load(Relaxed);
    let initial = run("on");
    assert_eq!(SHARED_DERIVED_AGGREGATE_HITS.load(Relaxed) - before, 1);
    assert_eq!(initial, run("off"));
    let plan = rows_of(
        engine
            .execute(&format!("EXPLAIN FORMAT=TREE {sql}"))
            .unwrap(),
    )[0][0]
        .to_display_string();
    assert!(
        plan.contains("__wb_shared_agg_1"),
        "generated name collided with an SQL alias: {plan}"
    );
    engine.execute_with_session(&mut session, "BEGIN").unwrap();
    engine
        .execute_with_session(
            &mut session,
            "INSERT INTO share_types VALUES ('2024-01-01',18446744073709551615,100)",
        )
        .unwrap();
    let updated = rows_of(
        engine
            .execute_with_session(&mut session, &sql)
            .unwrap()
            .materialize()
            .unwrap(),
    );
    assert_ne!(updated, initial);
    let expected =
        crate::util::env::with_vars(&[("WB_SHARED_DERIVED_AGGREGATE", Some("off"))], || {
            rows_of(
                engine
                    .execute_with_session(&mut session, &sql)
                    .unwrap()
                    .materialize()
                    .unwrap(),
            )
        });
    assert_eq!(updated, expected);
    engine
        .execute_with_session(&mut session, "ROLLBACK")
        .unwrap();
    assert_eq!(
        rows_of(
            engine
                .execute_with_session(&mut session, &sql)
                .unwrap()
                .materialize()
                .unwrap()
        ),
        initial
    );
}

#[test]
fn scalar_aggregates_share_scan_with_independent_filters_and_nulls() {
    use crate::engine::executor::select::SHARED_DERIVED_AGGREGATE_HITS;
    use std::sync::atomic::Ordering::Relaxed;
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    engine
        .execute("CREATE TABLE scalar_fact (k INT, v DECIMAL(12,2))")
        .unwrap();
    engine
        .execute("INSERT INTO scalar_fact VALUES (1,10),(1,NULL),(2,20),(NULL,30),(3,-2)")
        .unwrap();
    for sql in [
        "SELECT CASE WHEN (SELECT COUNT(*) FROM scalar_fact WHERE k BETWEEN 1 AND 2)>0 THEN (SELECT AVG(v) FROM scalar_fact WHERE k=1) ELSE (SELECT AVG(v) FROM scalar_fact WHERE k=2) END a, (SELECT SUM(v) FROM scalar_fact WHERE k IS NULL) b, (SELECT COUNT(v) FROM scalar_fact WHERE k>9) c, (SELECT MIN(v) FROM scalar_fact WHERE k>9) d",
        "SELECT (SELECT COUNT(*) FROM scalar_fact WHERE k>9) a,(SELECT SUM(v) FROM scalar_fact WHERE k>9) b,(SELECT AVG(v) FROM scalar_fact WHERE k>9) c",
        "SELECT (SELECT COUNT(*) FROM scalar_fact) a,(SELECT MAX(v) FROM scalar_fact) b FROM scalar_fact WHERE k=1",
    ] {
        let run = |enabled| crate::util::env::with_vars(&[("WB_SHARED_SCALAR_AGGREGATE", Some(enabled))], || engine.execute(sql).unwrap().materialize().unwrap());
        let expected = run("off");
        let before = SHARED_DERIVED_AGGREGATE_HITS.load(Relaxed);
        let actual = run("on");
        assert_eq!(SHARED_DERIVED_AGGREGATE_HITS.load(Relaxed)-before,1,"{sql}");
        let QueryResponse::ResultSet(expected) = expected else { panic!() };
        let QueryResponse::ResultSet(actual) = actual else { panic!() };
        assert_eq!(actual.rows,expected.rows,"{sql}");
        assert_eq!(actual.columns,expected.columns,"{sql}");
    }
    for sql in [
        "SELECT (SELECT COUNT(*) FROM scalar_fact) a,(SELECT MAX(v) FROM scalar_fact) b FROM scalar_fact WHERE k>999",
        "SELECT (SELECT COUNT(*) FROM scalar_fact) a,(SELECT MAX(v) FROM scalar_fact) b FROM scalar_fact LIMIT 0",
    ] {
        let before = SHARED_DERIVED_AGGREGATE_HITS.load(Relaxed);
        let actual = engine.execute(sql).unwrap().materialize().unwrap();
        assert!(rows_of(actual).is_empty());
        assert_eq!(SHARED_DERIVED_AGGREGATE_HITS.load(Relaxed), before);
    }
    engine.execute("DELETE FROM scalar_fact").unwrap();
    let sql = "SELECT (SELECT COUNT(*) FROM scalar_fact) a,(SELECT AVG(v) FROM scalar_fact) b";
    let actual = rows_of(engine.execute(sql).unwrap().materialize().unwrap());
    assert_eq!(actual, vec![vec![Value::Int(0), Value::Null]]);
}

#[test]
fn scalar_aggregate_sharing_rejects_correlations_diagnostics_and_index_paths() {
    use crate::engine::executor::select::SHARED_DERIVED_AGGREGATE_HITS;
    use std::sync::atomic::Ordering::Relaxed;
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    engine
        .execute("CREATE TABLE scalar_guard (k INT PRIMARY KEY, v VARCHAR(20))")
        .unwrap();
    engine
        .execute("INSERT INTO scalar_guard VALUES (1,'12'),(2,'34')")
        .unwrap();
    for sql in [
        "SELECT (SELECT COUNT(*) FROM scalar_guard WHERE k=1),(SELECT COUNT(*) FROM scalar_guard WHERE k=2)",
        "SELECT (SELECT SUM(v) FROM scalar_guard),(SELECT AVG(v) FROM scalar_guard)",
        "SELECT (SELECT COUNT(*) FROM scalar_guard s WHERE s.k=o.k),(SELECT COUNT(*) FROM scalar_guard s WHERE s.k>o.k) FROM scalar_guard o",
        "SELECT (SELECT COUNT(*) FROM scalar_guard LIMIT 0),(SELECT COUNT(*) FROM scalar_guard)",
    ] {
        let before=SHARED_DERIVED_AGGREGATE_HITS.load(Relaxed);
        engine.execute(sql).unwrap().materialize().unwrap();
        assert_eq!(SHARED_DERIVED_AGGREGATE_HITS.load(Relaxed),before,"{sql}");
    }
}

#[test]
fn derived_join_key_estimates_cover_all_parts_and_keep_duplicate_matches() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    for sql in [
        "CREATE TABLE events (k INT, seq INT, v INT, UNIQUE KEY uq(k,seq))",
        "INSERT INTO events SELECT n DIV 4, n % 4, n FROM generate_series(0,3999) gs(n)",
        "INSERT INTO events VALUES (NULL,1,3),(NULL,1,7),(1,NULL,2),(1,NULL,5)",
        "ANALYZE TABLE events",
    ] {
        engine.execute(sql).unwrap();
    }
    let run = |sql: &str| rows_of(engine.execute(sql).unwrap().materialize().unwrap());
    let estimate = |sql: &str| {
        let plan = run(&format!("EXPLAIN FORMAT=TREE {sql}"))[0][0].to_display_string();
        let join = plan
            .lines()
            .find(|l| l.contains(" join "))
            .unwrap_or_else(|| panic!("{plan}"));
        join.split("rows=")
            .nth(1)
            .unwrap()
            .split(')')
            .next()
            .unwrap()
            .parse::<usize>()
            .unwrap()
    };
    let grouped = "SELECT a.v FROM (SELECT * FROM events) a JOIN
        (SELECT k AS g, MAX(seq) AS s FROM events GROUP BY k) b ON a.k=b.g";
    assert_eq!(run(grouped).len(), 4002);
    assert!(
        estimate(grouped) <= 4004,
        "grouped input must not multiply the other input"
    );
    let full = "SELECT a.v FROM (SELECT k,MOD(v,4) AS step,v FROM events) a JOIN
        (SELECT seq AS n, k AS g FROM events) b ON a.k=b.g AND a.step=b.n";
    assert_eq!(run(full).len(), 4002);
    assert!(
        estimate(full) <= 4004,
        "a projected unique tuple cannot multiply matches"
    );
    let partial = full.replace(" AND a.step=b.n", "");
    assert_eq!(run(&partial).len(), 16020);
    assert!(estimate(&partial) > 4004);
}

#[test]
fn wide_scan_mixed_predicate_skips_false_prefix_before_scalar_evaluation() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    let run = |sql: &str| rows_of(engine.execute(sql).unwrap().materialize().unwrap());
    engine.execute("CREATE TABLE readings (k INT, tag VARCHAR(10), d DATETIME, a INT,b INT,c INT,e INT,f INT,g INT,h INT,i INT,j INT,l INT)").unwrap();
    engine.execute("INSERT INTO readings(k,tag,d,a) SELECT n, IF(n%100=0,'Hit','skip'), '2025-01-02',n FROM generate_series(1,4000) gs(n)").unwrap();
    engine
        .execute("INSERT INTO readings(k,tag,d) VALUES (4001,NULL,NULL),(4002,'hit',NULL)")
        .unwrap();
    engine.execute("ANALYZE TABLE readings").unwrap();
    let sql =
        "SELECT * FROM readings WHERE !ISNULL(k) AND tag='hit' AND DATEDIFF(NOW(),d) IS NOT NULL";
    let rows = run(sql);
    assert_eq!(rows.len(), 40);
    assert!(rows.iter().all(|r| r[0] == r[3] && r.len() == 13));
    let plan = run(&format!("EXPLAIN ANALYZE {sql}"))[0][0].to_display_string();
    let fallback: usize = plan
        .split("fallback_expression_rows=")
        .nth(1)
        .and_then(|s| s.split(|c: char| !c.is_ascii_digit()).next()?.parse().ok())
        .unwrap_or_else(|| panic!("{plan}"));
    assert!((40..400).contains(&fallback), "{plan}");

    // UNKNOWN still evaluates the next term. A later cheap test must
    // never suppress diagnostics from an earlier scalar expression.
    for (predicate, expected) in [
        ("tag='hit' AND 1/(k-4001)>0", 0),
        ("1/(k-1)>0 AND tag='hit'", 40),
    ] {
        let mut session = SessionContext::default();
        let mut read =
            |q: &str| support::result_rows(engine.execute_with_session(&mut session, q).unwrap());
        let q =
            format!("SELECT * FROM readings WHERE {predicate} AND DATEDIFF(NOW(),d) IS NOT NULL");
        assert_eq!(read(&q).len(), expected);
        let warnings = read("SHOW WARNINGS");
        assert_eq!(warnings.len(), 1, "{q}");
        assert_eq!(warnings[0][1].to_display_string(), "1365");
    }
}

const PAGE: &str = "SELECT page.label, d.title FROM
    (SELECT x.* FROM (SELECT * FROM measurements) x,
      (SELECT k, MAX(rev) AS latest FROM measurements GROUP BY k) g
      WHERE x.k=g.k AND x.rev=g.latest) page
    LEFT JOIN (SELECT k, MAX(rev) AS high FROM measurements GROUP BY k) unused ON page.k=unused.k
    LEFT JOIN lookup_u u ON u.k=page.k AND page.rev=u.rev
    LEFT JOIN labels d ON page.k=d.k
    WHERE page.flag IS NULL AND page.k >= 1 LIMIT 0, 2";

#[test]
fn limited_left_join_prunes_only_proven_keys_and_bounds_derived_rows() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    for sql in [
        "CREATE TABLE measurements(k INT,rev INT,label VARCHAR(16),flag INT, payload TEXT, UNIQUE(k,rev))",
        "INSERT INTO measurements VALUES (1,1,'old',NULL,'x'),(1,2,'excluded',1,'x'),(2,1,'a',NULL,'x'),(3,1,'b',NULL,'x'),(4,1,'c',NULL,'x'),(NULL,1,'nullkey',NULL,'x'),(5,NULL,'nullrev',NULL,'x')",
        "CREATE TABLE lookup_u(k INT,rev INT,UNIQUE(k,rev))",
        "INSERT INTO lookup_u VALUES (2,1),(2,2),(NULL,1),(NULL,1)",
        "CREATE TABLE labels(k INT,title VARCHAR(12))",
        "INSERT INTO labels VALUES (2,'A'),(2,'B'),(3,'C')",
    ] {
        engine.execute(sql).unwrap();
    }
    let run = |q: &str| rows_of(engine.execute(q).unwrap().materialize().unwrap());
    let plan = |q: &str| run(&format!("EXPLAIN ANALYZE {q}"))[0][0].to_display_string();
    let rows = run(PAGE);
    assert_eq!(rows.len(), 2);
    assert!(rows
        .iter()
        .all(|r| matches!(r[0].to_display_string().as_str(), "a" | "b" | "c")));
    let p = plan(PAGE);
    assert!(p.matches("Limit 2").count() >= 2, "{p}");
    assert!(!p.contains("<unused>") && !p.contains("on u "), "{p}");
    let partial = PAGE.replace(" AND page.rev=u.rev", "");
    assert!(plan(&partial).contains("on u "), "partial unique key");
    let referenced = PAGE.replace("d.title", "unused.high, u.rev, d.title");
    assert!(plan(&referenced).contains("<unused>"));
    let filtered = PAGE.replace("page.k >= 1", "d.title='C'");
    assert_eq!(run(&filtered).len(), 1);
    assert_eq!(run(&filtered)[0][0].to_display_string(), "b");
    assert_eq!(plan(&filtered).matches("Limit 2").count(), 1);
    let ordered = PAGE.replace("LIMIT 0, 2", "ORDER BY page.k DESC LIMIT 0, 2");
    let rows = run(&ordered);
    assert_eq!(rows[0][0].to_display_string(), "c");
    assert!(matches!(rows[0][1], Value::Null));

    // Cover the whole result so neither scan order nor hash build side matters.
    // The excluded latest revision must never resurrect the older row.
    let full = PAGE.replace("LIMIT 0, 2", "LIMIT 10");
    let mut actual = run(&full);
    actual.sort_by_key(|r| (r[0].to_display_string(), r[1].to_display_string()));
    assert_eq!(
        actual,
        vec![
            vec![Value::String("a".into()), Value::String("A".into())],
            vec![Value::String("a".into()), Value::String("B".into())],
            vec![Value::String("b".into()), Value::String("C".into())],
            vec![Value::String("c".into()), Value::Null],
        ]
    );
    assert_eq!(run(&partial.replace("LIMIT 0, 2", "LIMIT 10")).len(), 6);
    let dependent = full.replace("ON page.k=d.k", "ON u.k=d.k");
    assert!(plan(&dependent).contains("on u "));
    assert_eq!(
        run(&dependent)
            .iter()
            .filter(|r| r[1] == Value::Null)
            .count(),
        2
    );
    let partial_group = full.replace(
        "measurements GROUP BY k) unused",
        "measurements GROUP BY k,rev) unused",
    );
    assert!(plan(&partial_group).contains("<unused>"));
    // The label column can go away, but its non-unique join must still
    // contribute two copies of 'a'.
    assert_eq!(run(&full.replace(", d.title", "")).len(), 4);
    let skip = PAGE.replace("LIMIT 0, 2", "LIMIT 2, 2");
    assert_eq!(run(&skip).len(), 2);
    assert!(plan(&skip).contains("Limit 4"));
    for q in [
        PAGE.replace("SELECT page.label", "SELECT DISTINCT page.label"),
        PAGE.replace("SELECT page.label", "SELECT SQL_CALC_FOUND_ROWS page.label"),
        PAGE.replace("page.label, d.title", "ROW_NUMBER() OVER (ORDER BY page.k)"),
        PAGE.replace("page.label, d.title", "COUNT(*)"),
        PAGE.replace("page.label, d.title", "*"),
        PAGE.replace("page.label", "RAND()"),
        PAGE.replace("page.k >= 1", "1 / page.k > 0"),
        PAGE.replace("x.rev=g.latest)", "x.rev=g.latest LIMIT 5)"),
    ] {
        let plan = plan(&q);
        assert!(plan.contains("<unused>"), "{q} {plan}");
    }

    let mut session = SessionContext::default();
    let parameterized = PAGE.replace("LIMIT 0, 2", "LIMIT ?, ?");
    engine
        .execute_with_session(
            &mut session,
            &format!("PREPARE page_stmt FROM '{parameterized}'"),
        )
        .unwrap();
    for (offset, count, expected) in [(0, 1, 1), (1, 3, 3), (2, 3, 2), (4, 2, 0), (0, 4, 4)] {
        engine
            .execute_with_session(&mut session, &format!("SET @o={offset}, @n={count}"))
            .unwrap();
        let response = engine
            .execute_with_session(&mut session, "EXECUTE page_stmt USING @o,@n")
            .unwrap();
        assert_eq!(rows_of(response.materialize().unwrap()).len(), expected);
    }
}

#[test]
fn limited_left_join_respects_null_safe_equality_and_typed_filters() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    for sql in [
        "CREATE TABLE events(k VARCHAR(8), rev INT, flag CHAR(1), ts DATETIME)",
        "INSERT INTO events VALUES ('x',1,NULL,'2024-03-01'), ('X',2,NULL,'2024-02-01'), ('y',1,NULL,'2024-04-01'), ('z',2,'1','2024-04-02')",
        "CREATE TABLE tags(k CHAR(1) UNIQUE, title VARCHAR(10))",
        "INSERT INTO tags VALUES (NULL,'first'),(NULL,'second')",
    ] {
        engine.execute(sql).unwrap();
    }
    let run = |q: &str| rows_of(engine.execute(q).unwrap().materialize().unwrap());
    let plan = |q: &str| run(&format!("EXPLAIN ANALYZE {q}"))[0][0].to_display_string();
    let q = "SELECT e.k, DATE_FORMAT(e.ts,'%Y'), CONCAT_WS(' ',e.k,e.flag)
        FROM (SELECT a.* FROM (SELECT * FROM events WHERE 1=1) a,
                (SELECT MAX(b.rev) AS rev,b.k FROM events b GROUP BY b.k) g
              WHERE a.k=g.k AND a.rev=g.rev) e
        LEFT JOIN (SELECT k,MIN(rev) AS low FROM events GROUP BY k) redundant ON e.k=redundant.k
        LEFT JOIN tags t ON t.k <=> e.flag
        WHERE 1=1 AND ISNULL(e.flag) AND e.ts >= STR_TO_DATE('2024-03-01 00:00:00','%Y-%m-%d %H:%i:%s') LIMIT 0,8";
    let p = plan(q);
    assert!(
        p.matches("Limit 8").count() >= 2 && !p.contains("<redundant>"),
        "{p}"
    );
    let rows = run(q);
    assert_eq!(rows.len(), 2);
    assert!(rows
        .iter()
        .all(|r| r[0].to_display_string() == "y" && r[1].to_display_string() == "2024"));
    assert_eq!(run(&q.replace("<=>", "=")).len(), 1);
}

#[test]
fn shared_derived_alias_binds_columns_before_join_rewrites() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    let mut s = SessionContext::default();
    let mut run = |sql: &str| support::execute_materialized(&engine, &mut s, sql);
    for q in [
        "CREATE TABLE items (id INT, score INT)",
        "CREATE TABLE weights (k INT, factor INT)",
        "INSERT INTO items VALUES (1,40),(2,30),(3,20)",
        "INSERT INTO weights VALUES (1,5),(2,6),(2,7)",
    ] {
        run(q).unwrap();
    }
    let q = "SELECT x.id,x.factor FROM items x LEFT JOIN
        (SELECT * FROM weights) x ON x.id=x.k
        WHERE x.score>=20 ORDER BY x.score DESC,x.factor LIMIT 10";
    let expected = vec![
        vec![Value::Int(1), Value::Int(5)],
        vec![Value::Int(2), Value::Int(6)],
        vec![Value::Int(2), Value::Int(7)],
        vec![Value::Int(3), Value::Null],
    ];
    assert_eq!(rows_of(run(q).unwrap()), expected);
    run(&format!("EXPLAIN ANALYZE {q}")).unwrap();
    run(&format!("PREPARE p FROM '{}'", q.replace(">=20", ">=?"))).unwrap();
    run("SET @v=20").unwrap();
    assert_eq!(rows_of(run("EXECUTE p USING @v").unwrap()), expected);
    run("SET @v=40").unwrap();
    assert_eq!(rows_of(run("EXECUTE p USING @v").unwrap()), expected[..1]);
    let reverse = "SELECT x.id,x.factor FROM (SELECT k,factor FROM weights) x
        JOIN items x ON x.k=x.id ORDER BY x.id,x.factor";
    assert_eq!(rows_of(run(reverse).unwrap()), expected[..3]);
    for (sql, code) in [
        (
            "SELECT x.id FROM items x, (SELECT k AS id FROM weights) x",
            1052,
        ),
        (
            "SELECT id FROM items x, (SELECT k AS id FROM weights) x",
            1052,
        ),
        (
            "SELECT 1 FROM items x, (SELECT k AS id FROM weights) x WHERE x.id=1",
            1052,
        ),
        (
            "SELECT 1 FROM items x JOIN (SELECT k AS id FROM weights) x ON x.id=1",
            1052,
        ),
        (
            "SELECT x.no_such FROM items x, (SELECT k FROM weights) x",
            1054,
        ),
        ("SELECT 1 FROM items x, weights x", 1066),
        ("SELECT 1 FROM (SELECT 1 a) x, (SELECT 2 b) x", 1066),
    ] {
        assert_eq!(run(sql).unwrap_err().code(), code, "{sql}");
    }
}

#[test]
fn shared_derived_alias_preserves_source_order_and_scope() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    let mut s = SessionContext::default();
    let mut run = |sql: &str| support::execute_materialized(&engine, &mut s, sql);
    for sql in [
        "CREATE TABLE left_keys (k INT)",
        "CREATE TABLE local_keys (k INT)",
        "INSERT INTO local_keys VALUES (1),(2)",
        "CREATE TABLE right_keys (v INT)",
        "INSERT INTO left_keys VALUES (1),(2)",
        "INSERT INTO right_keys VALUES (1),(2)",
    ] {
        run(sql).unwrap();
    }

    for sql in [
        "SELECT x.* FROM left_keys x JOIN (SELECT v FROM right_keys) x ON x.k=x.v ORDER BY x.k",
        "SELECT * FROM left_keys x JOIN (SELECT v FROM right_keys) x ON x.k=x.v ORDER BY x.k",
        "SELECT x.k,x.v FROM left_keys x JOIN (SELECT * FROM right_keys) x(v) ON x.k=x.v ORDER BY x.k",
        "SELECT x.k,x.v FROM left_keys x JOIN (SELECT 1 v UNION ALL SELECT 2) x ON x.k=x.v ORDER BY x.k",
        "SELECT x.k,x.v FROM left_keys x JOIN (SELECT v FROM right_keys) x ON x.k=x.v GROUP BY x.k,x.v HAVING x.v>0 ORDER BY x.k",
        "SELECT x.k,x.v FROM left_keys x JOIN (SELECT v FROM right_keys) x ON x.k=x.v WHERE EXISTS(SELECT 1 FROM local_keys x WHERE x.k=x.v) ORDER BY x.k",
        "WITH d AS (SELECT v FROM right_keys) SELECT x.k,x.v FROM left_keys x JOIN d x ON x.k=x.v ORDER BY x.k",
    ] {
        let result=run(sql).unwrap_or_else(|e| panic!("{sql}: {e:?}"));
        assert_eq!(rows_of(result),vec![vec![Value::Int(1),Value::Int(1)],vec![Value::Int(2),Value::Int(2)]],"{sql}");
    }

    // A later table with a second k cannot make the earlier ON ambiguous.
    let q = "SELECT x.v FROM left_keys x JOIN right_keys y ON x.k=y.v
        JOIN (SELECT 3 k, 9 v) x ON y.v=2";
    assert_eq!(rows_of(run(q).unwrap()), vec![vec![Value::Int(9)]]);
    // Joining on a key does not collapse qualified stars on a LEFT JOIN.
    let q = "SELECT x.* FROM left_keys x LEFT JOIN (SELECT 1 k,9 v) x USING(k) ORDER BY 1";
    assert_eq!(
        rows_of(run(q).unwrap()),
        vec![
            vec![Value::Int(1), Value::Int(1), Value::Int(9)],
            vec![Value::Int(2), Value::Null, Value::Null]
        ]
    );
    let q = "SELECT x.k,x.v,__wb_derived_1.v FROM left_keys x
        JOIN (SELECT 7 v) x ON x.k=2 JOIN right_keys __wb_derived_1 ON __wb_derived_1.v=1";
    assert_eq!(
        rows_of(run(q).unwrap()),
        vec![vec![Value::Int(2), Value::Int(7), Value::Int(1)]]
    );
    for (sql, code) in [
        (
            "SELECT x.k FROM left_keys x, (SELECT 1 v) x WHERE __wb_derived_1.v=1",
            1054,
        ),
        (
            "WITH d AS (SELECT 1 k) SELECT 1 FROM d x,(SELECT 2 v) x",
            1066,
        ),
        (
            "SELECT x.k FROM left_keys x, (SELECT 1 v) x, right_keys x",
            1066,
        ),
        (
            "SELECT x.k FROM left_keys x, (SELECT 1 v) x, (SELECT 2 a) x",
            1066,
        ),
    ] {
        assert_eq!(run(sql).unwrap_err().code(), code, "{sql}");
    }
}

#[test]
fn shared_derived_alias_nested_groups_and_result_sources() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    let mut session = SessionContext::default();
    let mut run = |sql: &str| {
        support::execute_materialized(&engine, &mut session, sql)
            .unwrap_or_else(|err| panic!("{sql}: {err:?}"))
    };
    for q in [
        "CREATE TABLE left_keys (k INT)",
        "CREATE TABLE right_keys (v INT)",
        "INSERT INTO left_keys VALUES (1),(2)",
        "INSERT INTO right_keys VALUES (1),(2)",
    ] {
        run(q);
    }
    for q in [
        "SELECT x.k,x.v FROM left_keys x LEFT JOIN ((SELECT 42 v) x JOIN right_keys y ON y.v=1) ON x.v>10 ORDER BY x.k",
        "SELECT x.k,x.v FROM left_keys x LEFT JOIN (SELECT 42 v) x ON x.k>=1 ORDER BY x.k",
        "SELECT x.k,(SELECT x.v) AS vv FROM left_keys x JOIN (SELECT 42 v) x ON x.k>=1 ORDER BY x.k",
    ] {
        let QueryResponse::ResultSet(result)=run(q) else {panic!("{q}")};
        assert_eq!(result.rows,vec![vec![Value::Int(1),Value::Int(42)],vec![Value::Int(2),Value::Int(42)]],"{q}");
        assert!(result.columns.iter().all(|c| c.source.table=="x"),"{q}: {:?}",result.columns);
    }
    let q="SELECT x.k,x.v,ROW_NUMBER() OVER (ORDER BY x.v) AS n FROM left_keys x JOIN (SELECT v FROM right_keys) x ON x.k=x.v ORDER BY x.k";
    let QueryResponse::ResultSet(result) = run(q) else {
        panic!("{q}")
    };
    assert_eq!(result.columns[1].source.table, "x");
    assert_eq!(result.rows.len(), 2);
    assert_eq!(result.rows[1][2].to_display_string(), "2");
    let q = "SELECT x.k,k,x.* FROM left_keys x LEFT JOIN (SELECT 1 k,42 v) x USING(k) ORDER BY 2";
    assert_eq!(
        rows_of(run(q)),
        vec![
            vec![
                Value::Int(1),
                Value::Int(1),
                Value::Int(1),
                Value::Int(1),
                Value::Int(42)
            ],
            vec![
                Value::Null,
                Value::Int(2),
                Value::Int(2),
                Value::Null,
                Value::Null
            ]
        ]
    );
}

#[test]
fn shared_derived_alias_right_join_star_and_nested_cte() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    let mut session = SessionContext::default();
    let mut run = |sql: &str| {
        support::execute_materialized(&engine, &mut session, sql)
            .unwrap_or_else(|err| panic!("{sql}: {err:?}"))
    };
    run("CREATE TABLE samples(k INT)");
    run("INSERT INTO samples VALUES (1),(2)");

    let q = "SELECT x.k,k,x.* FROM samples x RIGHT JOIN (SELECT 3 k,2 v) x USING(k)";
    let QueryResponse::ResultSet(result) = run(q) else {
        panic!("{q}")
    };
    assert_eq!(
        result.rows,
        vec![vec![
            Value::Null,
            Value::Int(3),
            Value::Int(3),
            Value::Int(2),
            Value::Null
        ]]
    );
    assert!(
        result.columns.iter().all(|c| c.source.table == "x"),
        "{:?}",
        result.columns
    );
    // Bare and qualified wildcards have different ordering on RIGHT JOIN.
    for (wildcard, expected) in [
        ("*", vec![Value::Null, Value::Int(3)]),
        ("x.*", vec![Value::Int(3), Value::Null]),
    ] {
        let q = format!("SELECT {wildcard} FROM samples x RIGHT JOIN (SELECT 3 v) x ON x.k=x.v");
        assert_eq!(rows_of(run(&q)), vec![expected]);
    }

    let q = "SELECT x.k,x.v FROM samples x JOIN (SELECT 42 v) x ON x.k=1
             WHERE EXISTS(WITH matching AS (SELECT 1 k)
                 SELECT 1 FROM matching WHERE matching.k=x.v-41)";
    assert_eq!(rows_of(run(q)), vec![vec![Value::Int(1), Value::Int(42)]]);
    assert!(rows_of(run(&q.replace("x.v-41", "x.v-40"))).is_empty());
}

#[test]
fn derived_join_string_prefix_access_and_explain() {
    use crate::engine::status_counters::{SessionCounter, SessionStatus};
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    engine.execute("CREATE TABLE revisions(id INT PRIMARY KEY, item VARCHAR(16), kind VARCHAR(8), rev INT, KEY by_item(item,kind,rev))").unwrap();
    let values = (0..2000)
        .map(|id| format!("({id},'P{}','A',{})", id / 5, id % 5))
        .collect::<Vec<_>>()
        .join(",");
    engine
        .execute(&format!(
            "INSERT INTO revisions VALUES {values},(2000,'P7','A',NULL),(2001,'P7','B',3)"
        ))
        .unwrap();
    engine.execute("ANALYZE TABLE revisions").unwrap();
    let status = SessionStatus::new_untracked();
    let mut session = SessionContext {
        status: Some(status.clone()),
        ..Default::default()
    };
    engine.execute_with_session(&mut session, "PREPARE revisions_ps FROM 'SELECT r.id FROM revisions r JOIN (SELECT MAX(rev) last_rev FROM revisions WHERE item=? AND kind=?) d ON r.rev=d.last_rev WHERE r.item=? AND r.kind=?'").unwrap();
    for (item, expected) in [
        ("'P7'", Some(39)),
        ("'P50'", Some(254)),
        ("NULL", None),
        ("'P7'", Some(39)),
    ] {
        engine
            .execute_with_session(&mut session, &format!("SET @item={item},@kind='A'"))
            .unwrap();
        status.reset();
        let rows = rows_of(
            support::execute_materialized(
                &engine,
                &mut session,
                "EXECUTE revisions_ps USING @item,@kind,@item,@kind",
            )
            .unwrap(),
        );
        assert_eq!(
            rows,
            expected
                .into_iter()
                .map(|id| vec![Value::Int(id)])
                .collect::<Vec<_>>()
        );
        let reads = status.snapshot().value(SessionCounter::HandlerReadRndNext);
        assert!(reads <= 8, "{reads} sequential reads for prepared {item}");
    }
    for hint in ["", "FORCE INDEX(by_item)"] {
        for (item, expected) in [("P7", Some(38)), ("P50", Some(253)), ("missing", None)] {
            let sql = format!("SELECT r.id FROM revisions r {hint}, (SELECT MAX(m.rev) last_rev FROM revisions m WHERE m.item='{item}' AND m.kind='A' AND m.rev<=3) d WHERE r.item='{item}' AND r.rev=d.last_rev AND r.kind='A'");
            status.reset();
            let rows = rows_of(support::execute_materialized(&engine, &mut session, &sql).unwrap());
            assert_eq!(
                rows,
                expected
                    .into_iter()
                    .map(|id| vec![Value::Int(id)])
                    .collect::<Vec<_>>()
            );
            let reads = status.snapshot().value(SessionCounter::HandlerReadRndNext);
            assert!(reads <= 8, "{reads} sequential reads: {sql}");
        }
        for join in [
            "JOIN (SELECT 1 z) d ON 1=1",
            "JOIN (SELECT MAX(rev) z FROM revisions WHERE item='P7' AND kind='A') d ON r.rev=d.z",
        ] {
            let sql = format!(
                "SELECT r.id FROM revisions r {hint} {join} WHERE r.item='P7' AND r.kind='A'"
            );
            let plan = rows_of(engine.execute(&format!("EXPLAIN {sql}")).unwrap());
            assert!(
                plan.iter().any(|row| row[2] == Value::String("r".into())
                    && row[6] == Value::String("by_item".into())
                    && row[4] == Value::String("ref".into())),
                "{sql}: {plan:?}"
            );
        }
    }
    // Join reordering must not reintroduce an index excluded by the user.
    for (hint, allowed) in [
        ("IGNORE INDEX(by_item)", false),
        ("IGNORE INDEX FOR JOIN(by_item)", false),
        ("USE INDEX(PRIMARY)", false),
        ("IGNORE INDEX FOR ORDER BY(by_item)", true),
    ] {
        let sql = format!("SELECT r.id FROM revisions r {hint} JOIN (SELECT MAX(rev) z FROM revisions WHERE item='P7' AND kind='A') d ON r.rev=d.z WHERE r.item='P7' AND r.kind='A'");
        let plan = rows_of(engine.execute(&format!("EXPLAIN {sql}")).unwrap());
        let access = plan
            .iter()
            .find(|row| row[2] == Value::String("r".into()))
            .unwrap();
        assert_eq!(
            access[6] == Value::String("by_item".into()),
            allowed,
            "{sql}: {plan:?}"
        );
        assert_eq!(
            rows_of(support::execute_materialized(&engine, &mut session, &sql).unwrap()),
            vec![vec![Value::Int(39)]],
            "{sql}"
        );
    }
}

#[test]
fn statement_clock_date_filter_limits_join_probes_and_rebinds() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    let mut session = SessionContext::default();
    let mut run = |sql: &str| {
        support::execute_materialized(&engine, &mut session, sql)
            .unwrap_or_else(|err| panic!("{sql}: {err:?}"))
    };
    for sql in [
        "SET time_zone='+00:00'",
        "SET timestamp=1706832000",
        "CREATE TABLE roots (id INT PRIMARY KEY, tag INT)",
        "CREATE TABLE visits (id INT UNIQUE, stamp DATETIME, flag INT, x INT)",
        "CREATE TABLE descr (k INT, v INT)",
        "INSERT INTO roots VALUES (1,1),(2,2),(3,3),(4,4),(5,5),(6,6)",
        "INSERT INTO visits VALUES (1,'2024-01-31 23:59:59',NULL,1),(2,'2024-02-01 00:00:00',NULL,1),(3,'2024-02-03 00:00:00',NULL,1),(4,NULL,NULL,1),(5,'2024-02-02 08:00:00',1,1)",
        "INSERT INTO descr VALUES(2,9),(2,8),(3,7),(4,6)",
    ] {run(sql);}
    let q = "SELECT a.id,d.v FROM roots a LEFT JOIN visits b ON a.id=b.id
        LEFT JOIN (SELECT k,v FROM descr WHERE v>=7) d ON b.id=d.k
        WHERE b.x>0 AND ISNULL(b.flag) AND DATEDIFF(NOW(),b.stamp)<=1 ORDER BY a.id,d.v LIMIT 10";
    let pair = |a, b| vec![Value::Int(a), Value::Int(b)];
    let initial = vec![pair(2, 8), pair(2, 9), pair(3, 7)];
    assert_eq!(rows_of(run(q)), initial);
    let plan = rows_of(run(&format!("EXPLAIN ANALYZE {q}")))[0][0].to_display_string();
    // There are four eligible input rows before the date test. Only two
    // should reach the final join, one of which matches two dimension rows.
    let first_join = plan
        .lines()
        .find(|line| line.contains("-> Index nested loop join "))
        .unwrap_or_else(|| panic!("{plan}"));
    assert!(first_join.contains(" rows=2 loops=1"), "{plan}");
    for filter in [
        "1>=DATEDIFF(CURRENT_TIMESTAMP(3),b.stamp)",
        "DATEDIFF(b.stamp,CURDATE())>=-1",
    ] {
        assert_eq!(
            rows_of(run(&q.replace("DATEDIFF(NOW(),b.stamp)<=1", filter))),
            initial
        );
    }
    run(&format!("PREPARE p FROM '{}'", q.replace("<=1", "<=?")));
    run("SET @days=1");
    assert_eq!(rows_of(run("EXECUTE p USING @days")), initial);
    run("SET timestamp=1706918400");
    assert_eq!(rows_of(run(q)), vec![pair(3, 7)]);
    assert_eq!(rows_of(run("EXECUTE p USING @days")), vec![pair(3, 7)]);
    run("SET @days=2");
    assert_eq!(rows_of(run("EXECUTE p USING @days")), initial);
    // Same cardinality and descriptor, different producer values.
    run("UPDATE descr SET v=11 WHERE v=7");
    assert_eq!(rows_of(run(q)), vec![pair(3, 11)]);
    run("SET time_zone='-01:00'");
    assert_eq!(rows_of(run(q)), vec![pair(2, 8), pair(2, 9), pair(3, 11)]);
    run("INSERT INTO descr VALUES (3,12)");
    assert_eq!(
        rows_of(run(q)),
        vec![pair(2, 8), pair(2, 9), pair(3, 11), pair(3, 12)]
    );
}

#[test]
fn statement_clock_date_filter_preserves_diagnostics_and_outer_rows() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    let mut session = SessionContext::default();
    let mut run = |sql: &str| {
        engine
            .execute_with_session(&mut session, sql)
            .unwrap_or_else(|err| panic!("{sql}: {err:?}"))
    };
    for sql in [
        "SET time_zone='+00:00'", "SET timestamp=1706832000", "SET sql_mode='ALLOW_INVALID_DATES'",
        "CREATE TABLE samples(id INT, d DATETIME)", "CREATE TABLE matches(id INT)",
        "INSERT INTO samples VALUES(1,'2024-02-01'),(2,'0000-00-00'),(3,'2023-02-31'),(4,NULL),(5,'2023-00-01')",
        "INSERT INTO matches VALUES(1),(2),(2),(3),(3),(3),(4)"
    ] {run(sql);}
    let q =
        "SELECT s.id FROM samples s LEFT JOIN matches m ON s.id=m.id WHERE DATEDIFF(NOW(),s.d)<=1 ORDER BY s.id";
    assert_eq!(rows_of(run(q)), vec![vec![Value::Int(1)]]);
    let warnings = rows_of(run("SHOW WARNINGS"));
    assert_eq!(warnings.len(), 6, "{warnings:?}");
    assert!(warnings
        .iter()
        .all(|row| row[1].to_display_string() == "1292"));
    let reversed="SELECT m.id FROM matches m LEFT JOIN samples s ON s.id=m.id WHERE DATEDIFF(NOW(),s.d)<=1 OR s.d IS NULL ORDER BY m.id";
    assert_eq!(
        rows_of(run(reversed)),
        vec![vec![Value::Int(1)], vec![Value::Int(4)]]
    );
    for f in [
        "DATEDIFF(SYSDATE(),s.d)<=1",
        "DATEDIFF(NOW(),s.d)<=RAND()",
        "DATEDIFF(NOW(),s.d) <=> NULL",
    ] {
        let query = q.replace("DATEDIFF(NOW(),s.d)<=1", f);
        let plan = rows_of(run(&format!("EXPLAIN ANALYZE {query}")))[0][0].to_display_string();
        assert!(!plan.contains("__WB_CALENDAR_EXCEPTION"), "{plan}");
    }
}

#[test]
fn extremum_join_ties_nulls_and_rebinding() {
    let dir = tempfile::tempdir().unwrap();
    let e = open_test_engine(dir.path());
    e.execute("CREATE TABLE scores (id INT PRIMARY KEY, team VARCHAR(20), points INT, seq INT, KEY k(team,seq))").unwrap();
    e.execute("INSERT INTO scores VALUES (1,'A',3,8),(2,'A',4,1),(3,'A',4,2),(4,'A',4,2),(5,'B',5,NULL),(6,'B',1,4),(7,'C',NULL,8)").unwrap();
    let select = |sql: &str| {
        let mut rows = rows_of(e.execute(sql).unwrap());
        rows.sort_by_key(|r| match r[0] {
            Value::Int(i) => i,
            _ => panic!(),
        });
        rows
    };
    let domain = " FROM scores r, (SELECT MAX(m.points) AS z FROM scores m WHERE m.team='A') d WHERE r.team='A' AND r.points=d.z";
    let tied = format!("SELECT id{domain}");
    let last = format!("{tied} AND r.seq=(SELECT MAX(r.seq){domain})");
    let ids = |x: &[i64]| x.iter().map(|i| vec![Value::Int(*i)]).collect::<Vec<_>>();
    let before = e.db_for_tests().storage_status().select_operator_compiles;
    assert_eq!(select(&tied), ids(&[2, 3, 4]));
    assert_eq!(select(&last), ids(&[3, 4]));
    assert_eq!(select(&last.replace("'A'", "'B'")), ids(&[]));
    assert_eq!(select(&tied.replace("'A'", "'C'")), ids(&[]));
    assert_eq!(select(&last.replace("'A'", "'D'")), ids(&[]));
    assert_eq!(select(&tied.replace("MAX", "MIN")), ids(&[1]));
    assert_eq!(
        before,
        e.db_for_tests().storage_status().select_operator_compiles
    );
    assert!(explain_analyze_tree(&e, &last).contains("Bounded index extremum join"));
    let explain = rows_of(e.execute(&format!("EXPLAIN {last}")).unwrap());
    assert!(explain
        .iter()
        .any(|r| r[1] == Value::String("SUBQUERY".into())));
    e.execute("UPDATE scores SET points=9 WHERE id=1").unwrap();
    assert_eq!(select(&last), ids(&[1]));
    // Different domains cannot share a winner, even for the same table.
    assert_eq!(select(&tied.replacen("'A'", "'B'", 1)), ids(&[]));
    assert_eq!(select(&format!("{tied} AND r.id=3")), ids(&[]));
}

#[test]
fn extremum_join_prepared_rechecks_each_domain() {
    use crate::engine::api::QueryEngine;
    let dir = tempfile::tempdir().unwrap();
    let e = open_test_engine(dir.path());
    e.execute("CREATE TABLE scores (id INT PRIMARY KEY, team VARCHAR(20), points INT, seq INT, KEY k(team,seq))").unwrap();
    e.execute("INSERT INTO scores VALUES (1,'甲',3,8),(2,'甲',4,1),(3,'甲',4,2),(4,'甲',4,2),(5,'B',5,NULL),(6,'B',1,4),(7,'C',NULL,8),(8,'D',7,9)").unwrap();
    let domain = " FROM scores r, (SELECT MAX(m.points) AS z FROM scores m WHERE m.team=?) d WHERE r.team=? AND r.points=d.z";
    let sql = format!("SELECT id{domain} AND r.seq=(SELECT MAX(r.seq){domain})");
    let mut session = SessionContext::default();
    let parsed = e.prepare_cached(&mut session, &sql, 4).unwrap();
    let run = |session: &mut SessionContext, values: Vec<Value>| {
        let result = crate::engine::params::with_params(values, || {
            e.execute_prepared_statement(session, &sql, (*parsed).clone())
                .unwrap()
                .and_then(QueryResponse::materialize)
        })
        .unwrap();
        let mut ids = rows_of(result)
            .into_iter()
            .map(|r| match r[0] {
                Value::Int(id) => id,
                _ => panic!(),
            })
            .collect::<Vec<_>>();
        ids.sort_unstable();
        ids
    };
    let key = |s: &str| Value::String(s.to_owned());
    let before = e.db_for_tests().storage_status().select_operator_compiles;
    assert_eq!(run(&mut session, vec![key("甲"); 4]), [3, 4]);
    e.execute_with_session(&mut session, "SET autocommit=0")
        .unwrap();
    for s in ["B", "C", "missing"] {
        assert!(run(&mut session, vec![key(s); 4]).is_empty());
    }
    assert_eq!(run(&mut session, vec![key("D"); 4]), [8]);
    assert_eq!(
        before,
        e.db_for_tests().storage_status().select_operator_compiles
    );
    // Rebinding just one occurrence must invalidate the common domain.
    for i in 0..4 {
        let mut values = vec![key("甲"); 4];
        values[i] = key("D");
        assert!(run(&mut session, values).is_empty(), "parameter {i}");
    }
    assert!(run(&mut session, vec![Value::Null; 4]).is_empty());
    assert!(e.db_for_tests().storage_status().select_operator_compiles > before);
    assert_eq!(run(&mut session, vec![key("甲"); 4]), [3, 4]);
    e.execute_with_session(&mut session, "ROLLBACK").unwrap();
}

#[test]
fn extremum_join_prepared_integer_prefix_and_range() {
    use crate::engine::api::QueryEngine;
    let dir = tempfile::tempdir().unwrap();
    let e = open_test_engine(dir.path());
    e.execute("CREATE TABLE ranks (id INT PRIMARY KEY, k INT, rev BIGINT, UNIQUE KEY uq(k,rev))")
        .unwrap();
    e.execute("INSERT INTO ranks VALUES (1,7,-5),(2,7,0),(3,7,10),(4,8,2)")
        .unwrap();
    let sql = "SELECT r.id FROM ranks r JOIN (SELECT MAX(rev) AS mx FROM ranks WHERE k=? AND rev<=?) d ON r.rev=d.mx WHERE r.k=?";
    let mut session = SessionContext::default();
    let parsed = e.prepare_cached(&mut session, sql, 3).unwrap();
    let mut run = |key: Value, bound: Value| {
        rows_of(
            crate::engine::params::with_params(vec![key.clone(), bound, key], || {
                e.execute_prepared_statement(&mut session, sql, (*parsed).clone())
                    .unwrap()
                    .and_then(QueryResponse::materialize)
            })
            .unwrap(),
        )
    };
    let before = e.db_for_tests().storage_status().select_operator_compiles;
    assert_eq!(
        run(Value::UInt(7), Value::Int(-1)),
        vec![vec![Value::Int(1)]]
    );
    assert_eq!(
        run(Value::Int(7), Value::UInt(0)),
        vec![vec![Value::Int(2)]]
    );
    assert_eq!(
        run(Value::Int(7), Value::Int(i64::MAX)),
        vec![vec![Value::Int(3)]]
    );
    assert!(run(Value::Int(8), Value::Int(1)).is_empty());
    assert_eq!(
        before,
        e.db_for_tests().storage_status().select_operator_compiles
    );
    // Numeric text needs the general comparison semantics.
    assert_eq!(
        run(Value::String("07".into()), Value::Int(10)),
        vec![vec![Value::Int(3)]]
    );
    assert!(e.db_for_tests().storage_status().select_operator_compiles > before);
}

#[test]
fn extremum_join_transaction_snapshot_and_own_writes() {
    for isolation in ["READ COMMITTED", "REPEATABLE READ"] {
        let dir = tempfile::tempdir().unwrap();
        let e = open_test_engine(dir.path());
        e.execute(
            "CREATE TABLE versions (id INT PRIMARY KEY, team INT, rev INT, UNIQUE KEY k(team,rev))",
        )
        .unwrap();
        e.execute("INSERT INTO versions VALUES (1,7,5),(2,7,4)")
            .unwrap();
        let sql="SELECT id FROM versions r, (SELECT MIN(rev) AS z FROM versions WHERE team=7) d WHERE r.team=7 AND r.rev=d.z";
        let mut reader = SessionContext::default();
        let mut run = |s: &str| e.execute_with_session(&mut reader, s).unwrap();
        let id = |r| rows_of(r)[0][0].clone();
        run(&format!(
            "SET SESSION TRANSACTION ISOLATION LEVEL {isolation}"
        ));
        run("START TRANSACTION READ ONLY");
        let before = e.db_for_tests().storage_status().select_operator_compiles;
        assert_eq!(id(run(sql)), Value::Int(2));
        e.execute("INSERT INTO versions VALUES (3,7,3)").unwrap();
        let expected = if isolation == "READ COMMITTED" { 3 } else { 2 };
        assert_eq!(id(run(sql)), Value::Int(expected));
        assert_eq!(
            before,
            e.db_for_tests().storage_status().select_operator_compiles
        );
        run("COMMIT");
        run("BEGIN");
        assert_eq!(id(run(sql)), Value::Int(3));
        run("INSERT INTO versions VALUES (4,7,2)");
        let before = e.db_for_tests().storage_status().select_operator_compiles;
        assert_eq!(id(run(sql)), Value::Int(4));
        assert_eq!(
            before,
            e.db_for_tests().storage_status().select_operator_compiles
        );
        let plan = rows_of(run(&format!("EXPLAIN ANALYZE {sql}")))[0][0].to_display_string();
        assert!(plan.contains("Bounded index extremum join"), "{plan}");
        run("SAVEPOINT sp");
        run("UPDATE versions SET rev=1 WHERE id=1");
        assert_eq!(id(run(sql)), Value::Int(1));
        run("DELETE FROM versions WHERE id=1");
        assert_eq!(id(run(sql)), Value::Int(4));
        run("ROLLBACK TO SAVEPOINT sp");
        assert_eq!(id(run(sql)), Value::Int(4));
        run("ROLLBACK");
        assert_eq!(id(run(sql)), Value::Int(3));
    }
}

#[test]
fn extremum_join_grouped_with_optional_lookup() {
    let dir = tempfile::tempdir().unwrap();
    let e = open_test_engine(dir.path());
    e.execute("CREATE TABLE entries (id INT PRIMARY KEY, series INT, rev INT, category VARCHAR(10), KEY k(series,rev,category))").unwrap();
    e.execute(
        "CREATE TABLE notes (series INT, rev INT, note INT NOT NULL, UNIQUE KEY k(series,rev))",
    )
    .unwrap();
    e.execute("INSERT INTO entries VALUES (1,7,1,'a'),(2,7,2,'a'),(3,7,3,'a'),(4,7,1,'b'),(5,7,1,NULL),(6,7,NULL,'x'),(7,8,2,'a')").unwrap();
    e.execute("INSERT INTO notes VALUES (7,2,42)").unwrap();
    let sql="SELECT n.note, e.* FROM entries e LEFT JOIN notes n ON e.rev=n.rev AND e.series=n.series
      INNER JOIN (SELECT MAX(rev) AS top_rev, category, series FROM entries WHERE series=7 AND rev<=2 GROUP BY category) p
      ON e.series=p.series AND e.rev=p.top_rev AND e.category=p.category";
    let before = e.db_for_tests().storage_status().select_operator_compiles;
    let mut rows = rows_of(e.execute(sql).unwrap());
    assert_eq!(
        before,
        e.db_for_tests().storage_status().select_operator_compiles
    );
    rows.sort_by_key(|r| r[1] == Value::Int(4));
    assert_eq!(
        rows,
        vec![
            vec![
                Value::Int(42),
                Value::Int(2),
                Value::Int(7),
                Value::Int(2),
                Value::String("a".into())
            ],
            vec![
                Value::Null,
                Value::Int(4),
                Value::Int(7),
                Value::Int(1),
                Value::String("b".into())
            ],
        ]
    );
    assert!(e.execute(&sql.replace("e.*", "e.unknown_column")).is_err());
}

#[test]
fn extremum_join_unique_endpoint_and_skew_fallback() {
    let dir = tempfile::tempdir().unwrap();
    let e = open_test_engine(dir.path());
    e.execute("CREATE TABLE events (id INT PRIMARY KEY, k INT, seq INT, UNIQUE KEY uq(k,seq))")
        .unwrap();
    e.execute("INSERT INTO events VALUES (1,2,NULL),(2,2,8),(3,2,-5),(4,3,100),(5,1,0)")
        .unwrap();
    let q="SELECT id FROM events r JOIN (SELECT MAX(seq) AS peak FROM events WHERE k=2) d ON r.seq=d.peak WHERE r.k=2";
    assert_eq!(rows_of(e.execute(q).unwrap()), vec![vec![Value::Int(2)]]);
    assert_eq!(
        rows_of(e.execute(&q.replace("MAX", "MIN")).unwrap()),
        vec![vec![Value::Int(3)]]
    );
    assert!(explain_analyze_tree(&e, q).contains("Bounded index extremum join"));
    e.execute("INSERT INTO events SELECT n+10, 2, n+100 FROM generate_series(1,300) g(n)")
        .unwrap();
    assert_eq!(rows_of(e.execute(q).unwrap()), vec![vec![Value::Int(310)]]);
    let skew = q.replace("MAX(seq)", "MAX(id)").replace("r.seq", "r.id");
    assert!(!explain_analyze_tree(&e, &skew).contains("Bounded index extremum join"));
    assert_eq!(
        rows_of(e.execute(&skew).unwrap()),
        vec![vec![Value::Int(310)]]
    );
}

#[test]
fn extremum_join_endpoint_hint_follows_snapshot_and_key() {
    let dir = tempfile::tempdir().unwrap();
    let e = open_test_engine(dir.path());
    let mut ctx = SessionContext::default();
    e.execute("CREATE TABLE ranks (id INT PRIMARY KEY, k INT, rev INT, UNIQUE KEY uq(k, rev))")
        .unwrap();
    e.execute("INSERT INTO ranks VALUES (1,2,1),(2,2,3),(3,4,1)")
        .unwrap();
    let sql="SELECT r.id FROM ranks r, (SELECT MAX(rev) AS mx FROM ranks WHERE k=2) d WHERE r.k=2 AND r.rev=d.mx";
    let mut check = |sql: &str, id| {
        let rows = rows_of(e.execute_with_session(&mut ctx, sql).unwrap());
        assert_eq!(rows, vec![vec![Value::Int(id)]]);
    };
    check(sql, 2);
    check(sql, 2);
    check(&sql.replace("MAX", "MIN"), 1);
    check(&sql.replace("k=2", "k=4"), 3);
    check(sql, 2);
    e.execute("INSERT INTO ranks VALUES (4,2,7)").unwrap();
    check(sql, 4);
    e.execute("DELETE FROM ranks WHERE id=4").unwrap();
    check(sql, 2);
}

#[test]
fn grouped_join_prunes_unused_fields_and_filters_before_aggregation() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    for stmt in [
        "CREATE TABLE events (k INT, tag INT)",
        "INSERT INTO events VALUES (1,7),(1,7),(2,7),(3,2),(NULL,7)",
        "CREATE TABLE history (k INT, n INT, pad VARCHAR(128), KEY by_k(k))",
        "INSERT INTO history SELECT n, n, 'wide' FROM generate_series(1,5000) g(n)",
        "INSERT INTO history VALUES (1,9,'later'), (NULL,19,'missing')",
        "ANALYZE TABLE history",
        "ANALYZE TABLE events",
    ] {
        engine.execute(stmt).unwrap();
    }
    let sql = "SELECT e.k, h.top_n FROM events e LEFT JOIN
        (SELECT k AS key_col, MAX(n) AS top_n, MIN(n) AS unused FROM history
         WHERE n > 0 GROUP BY k) h ON h.key_col=e.k WHERE e.tag=7 ORDER BY e.k";
    let run = |s: &str| rows_of(engine.execute(s).unwrap().materialize().unwrap());
    assert_eq!(
        run(sql),
        run("SELECT k, CASE WHEN k=1 THEN 9 ELSE k END FROM events WHERE tag=7 ORDER BY k")
    );
    let plan = run(&format!("EXPLAIN {sql}"))
        .into_iter()
        .flatten()
        .map(|v| v.to_display_string())
        .collect::<Vec<_>>()
        .join(" ");
    assert!(plan.contains("Accumulators: 1 agg"), "{plan}");
    assert!(plan.contains("IN subquery lookup"), "{plan}");
}

#[test]
fn grouped_wildcard_keeps_validation_and_filters_only_complete_groups() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    for sql in [
        "CREATE TABLE orders_src(k VARCHAR(16), enabled INT)",
        "CREATE TABLE log_src(k VARCHAR(16), event_time DATETIME)",
        "CREATE TABLE measurements_src(k VARCHAR(16), n INT, pad TEXT, KEY k_idx(k))",
        "INSERT INTO orders_src VALUES ('Ab',1),('cd',1),('zz',1),('ef',0)",
        "INSERT INTO log_src VALUES ('aB','2025-01-10'),('cd','2024-12-31'),('ZZ','2025-01-12')",
        "INSERT INTO measurements_src SELECT CONCAT('key',n), n, 'unused' FROM generate_series(1,4000) g(n)",
        "INSERT INTO measurements_src VALUES('ab',3,'p'),('AB',3,'q'),('cd',7,'r')",
        "ANALYZE TABLE measurements_src","ANALYZE TABLE log_src",
    ]{engine.execute(sql).unwrap();}
    let sql="SELECT x.k,g.n FROM (SELECT * FROM orders_src WHERE enabled = 1) x
        LEFT JOIN log_src l ON x.k=l.k
        LEFT JOIN (SELECT * FROM (SELECT * FROM measurements_src ORDER BY n DESC) a GROUP BY k) g ON g.k=x.k
        WHERE DATE_FORMAT(l.event_time,'%Y-%m-%d') >= STR_TO_DATE('2025-01-01','%Y-%m-%d')
          AND DATE_FORMAT(l.event_time,'%Y-%m-%d') <= STR_TO_DATE('2025-01-31','%Y-%m-%d')
        ORDER BY x.k";
    assert_eq!(
        engine
            .execute(&sql.replace("x.k,g.n", "x.k"))
            .unwrap_err()
            .code(),
        1055
    );
    let mut session = SessionContext::default();
    let mut run = |s: &str| {
        engine
            .execute_with_session(&mut session, s)
            .unwrap()
            .materialize()
            .unwrap()
    };
    run("SET sql_mode=''");
    let rows = rows_of(run(sql));
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0][1], Value::Int(3));
    assert_eq!(rows[1][1], Value::Null);
    let plan = rows_of(run(&format!("EXPLAIN ANALYZE {sql}")))[0][0].to_display_string();
    assert!(plan.contains("k_idx"), "{plan}");
    run("INSERT INTO measurements_src VALUES ('zz',8,'new')");
    assert_eq!(rows_of(run(sql))[1][1], Value::Int(8));
}

#[test]
fn grouped_join_respects_aliases_nulls_and_unsafe_boundaries() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    for sql in [
        "CREATE TABLE dims(k INT, chosen INT)",
        "INSERT INTO dims VALUES(1,0),(2,1),(3,1),(NULL,1)",
        "CREATE TABLE samples_by_key(k INT,v INT, KEY k_idx(k))",
        "INSERT INTO samples_by_key VALUES (1,1),(2,2),(2,4),(NULL,10)",
        "ANALYZE TABLE dims",
        "ANALYZE TABLE samples_by_key",
    ] {
        engine.execute(sql).unwrap();
    }
    let read = |sql: &str| rows_of(engine.execute(sql).unwrap().materialize().unwrap());
    let q="SELECT d.k,g.n FROM dims d LEFT JOIN (SELECT k,MAX(v) n FROM samples_by_key GROUP BY k) g ON g.k=d.k WHERE d.chosen=1 ORDER BY d.k";
    let null_safe = read(&q.replace("g.k=d.k", "g.k <=> d.k"));
    assert_eq!(null_safe[0], vec![Value::Null, Value::Int(10)]);
    assert_eq!(
        read(&q.replace("GROUP BY k", "GROUP BY k ORDER BY k DESC LIMIT 1"))[1][1],
        Value::Int(4)
    );
    assert!(
        read(&q.replace("GROUP BY k", "GROUP BY k ORDER BY k ASC LIMIT 1"))
            .iter()
            .all(|r| r[1] == Value::Null)
    );
    let wide = read(
        &q.replace("d.k,g.n", "g.*")
            .replace("MAX(v) n", "MAX(v) n,MIN(v) m"),
    );
    assert_eq!(wide[1], vec![Value::Int(2), Value::Int(4), Value::Int(2)]);
    let alias = q
        .replace("k,MAX(v) n", "k AS bucket,MAX(v) n")
        .replace("GROUP BY k", "GROUP BY bucket")
        .replace("g.k=d.k", "g.bucket=d.k");
    assert_eq!(read(q), read(&alias));
    let invalid = q.replace("MAX(v) n", "MAX(v) n,MIN(missing) m");
    assert_eq!(engine.execute(&invalid).unwrap_err().code(), 1054);
    let err = q.replace("MAX(v) n", "MAX(v) n,v");
    assert_eq!(engine.execute(&err).unwrap_err().code(), 1055);
    let optional = "SELECT d.k,g.n FROM dims d LEFT JOIN dims o ON o.k=d.k AND o.chosen=1
       LEFT JOIN (SELECT k,MAX(v) n FROM samples_by_key GROUP BY k) g ON g.k=d.k
       WHERE o.chosen IS NULL ORDER BY d.k";
    assert_eq!(read(optional)[1], vec![Value::Int(1), Value::Int(1)]);
}

#[test]
fn grouped_key_filter_preserves_multiplicity_and_snapshot_for_prepared_reads() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    let mut session = SessionContext::default();
    let mut run = |sql: &str| {
        engine
            .execute_with_session(&mut session, sql)
            .unwrap_or_else(|err| panic!("{sql}: {err:?}"))
            .materialize()
            .unwrap()
    };
    for stmt in [
        "CREATE TABLE picked (k INT, batch INT)",
        "CREATE TABLE metrics (k INT, cat INT, v INT, KEY by_key(k))",
        "INSERT INTO picked VALUES (1,1),(1,1),(1,2),(2,2),(4,2),(NULL,1)",
        "INSERT INTO metrics SELECT n, 1, n FROM generate_series(100,2100) g(n)",
        "INSERT INTO metrics VALUES (1,1,2),(1,1,3),(1,2,NULL),(2,1,10),(NULL,1,40)",
        "ANALYZE TABLE metrics",
        "ANALYZE TABLE picked",
        "PREPARE grouped_read FROM 'SELECT p.k, g.cat, g.cnt, g.amount FROM picked p
          LEFT JOIN (SELECT k,cat,COUNT(*) AS cnt,SUM(v) AS amount,MAX(v) AS ignored
          FROM metrics GROUP BY k,cat) g ON p.k=g.k WHERE p.batch=? ORDER BY p.k,g.cat'",
        "SET @b=1",
    ] {
        run(stmt);
    }
    let execute = "EXECUTE grouped_read USING @b";
    let first = rows_of(run(execute));
    assert_eq!(first.len(), 5, "{first:?}");
    assert!(first[0].iter().all(|v| v == &Value::Null));
    assert_eq!(first[1], first[2]);
    assert_eq!(first[1][2].to_display_string(), "2");
    assert_eq!(first[1][3].to_display_string(), "5");
    assert_eq!(first[3][3], Value::Null);
    run("SET @b=2");
    let second = rows_of(run(execute));
    assert_eq!(second.len(), 4);
    assert_eq!(second[2][3].to_display_string(), "10");
    assert_eq!(second[3][3], Value::Null);
    run("BEGIN");
    run("INSERT INTO picked VALUES(3,2)");
    run("INSERT INTO metrics VALUES(3,2,11)");
    assert_eq!(rows_of(run(execute))[3][3].to_display_string(), "11");
    run("ROLLBACK");
    assert_eq!(rows_of(run(execute)), second);
}

#[test]
fn prepare_join_metadata_avoids_costing_and_matches_physical_binding() {
    use crate::engine::cbo::trace;
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    engine.execute("CREATE TABLE observations (id BIGINT UNSIGNED PRIMARY KEY, region VARCHAR(20), seq INT, rank_no INT, amount DECIMAL(12,3), details VARCHAR(30) INVISIBLE, KEY k(region,seq))").unwrap();
    let mut session = SessionContext::default();
    let connection = u32::MAX - 1223;
    let _trace = trace::activate(connection, true);
    let domain = " FROM observations r, (SELECT MAX(m.rank_no) AS peak FROM observations m WHERE m.region=?) d WHERE r.region=? AND r.rank_no=d.peak";
    for projection in [
        "id,region,seq,rank_no,amount,r.ID AS k,r.region,r.seq,r.rank_no,d.peak AS high",
        "r.*,d.*",
        "r.id, d.peak",
    ] {
        let sql = format!("SELECT {projection}{domain} AND r.seq=(SELECT MAX(r.seq){domain})");
        let mut describe = |s: &str| {
            trace::begin(s);
            let columns = engine.describe_prepared_statement(&mut session, s).unwrap();
            trace::complete_statement();
            let events = trace::rows()[0][1].to_display_string();
            // Both paths emit plan_selected. Only the planner publishes a
            // cost and physical properties. Require a complete trace too.
            assert!(events.contains("plan_selected"), "{events}");
            (columns, events.contains("physical_properties"))
        };
        let (fast, planned) = describe(&sql);
        // An ordering clause requires the full binder. It cannot affect
        // output type, nullability, display name or catalog provenance.
        let (reference, costed) = describe(&format!("{sql} ORDER BY r.id"));
        assert!(costed, "missing physical-plan control");
        assert_eq!(fast, reference, "{projection}");
        assert!(
            !planned,
            "metadata-only projection was costed: {projection}"
        );
    }
    trace::clear_connection(connection);
}

#[test]
fn prepare_join_metadata_rebinds_schema_and_preserves_name_errors() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    engine.execute("CREATE TABLE events (id INT PRIMARY KEY, k INT, payload VARCHAR(10), hidden_value INT INVISIBLE)").unwrap();
    let mut session = SessionContext::default();
    let mut describe = |s: &str| engine.describe_prepared_statement(&mut session, s);
    let source =
        " FROM events r JOIN (SELECT k,MIN(id) AS low_id FROM events GROUP BY k) d ON r.k=d.k";
    let query = format!("SELECT r.*, r.hidden_value AS extra, d.low_id{source}");
    let columns = describe(&query).unwrap();
    assert_eq!(
        columns.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(),
        ["id", "k", "payload", "extra", "low_id"]
    );
    let general = describe(&format!("{query} ORDER BY r.id")).unwrap();
    assert_eq!(columns, general);
    for bad in [
        format!("SELECT k{source}"),
        format!("SELECT r.absent{source}"),
        format!("SELECT events.id{source}"),
        format!("SELECT d.low_id{source} WHERE r.k=(SELECT MAX(absent) FROM events)"),
        format!("SELECT r.id{}", source.replace("d.k", "d.absent")),
    ] {
        let err = describe(&bad).unwrap_err();
        let general = describe(&format!("{bad} ORDER BY r.id")).unwrap_err();
        assert_eq!(err.to_string(), general.to_string(), "{bad}");
    }
    engine
        .execute("ALTER TABLE events ADD COLUMN fresh BIGINT")
        .unwrap();
    let refreshed = describe(&query).unwrap();
    assert_eq!(refreshed.len(), columns.len() + 1);
    assert_eq!(refreshed[3].name, "fresh");
    assert_eq!(
        refreshed,
        describe(&format!("{query} ORDER BY r.id")).unwrap()
    );
}

#[test]
fn derived_join_merge_preserves_null_extension_duplicates_and_rebinding() {
    let dir = tempfile::tempdir().unwrap();
    let e = open_test_engine(dir.path());
    for sql in [
        "CREATE TABLE origin(id INT PRIMARY KEY,k INT)",
        "CREATE TABLE detail(id INT PRIMARY KEY,k INT,kind INT)",
        "INSERT INTO origin VALUES(1,1),(2,2),(3,NULL),(4,1)",
        "INSERT INTO detail VALUES(5,1,1),(6,1,1),(7,2,2),(8,NULL,1)",
    ] {
        e.execute(sql).unwrap();
    }
    let sql="SELECT d.id,x.id AS ref_id FROM (SELECT * FROM origin WHERE k=?) d LEFT JOIN (SELECT b.id,b.k FROM detail b WHERE kind=?) x ON d.k=x.k ORDER BY d.id,x.id";
    let mut session = SessionContext::default();
    e.execute_with_session(&mut session, &format!("PREPARE p FROM '{sql}'"))
        .unwrap();
    for (k, kind) in [("1", 1), ("2", 1), ("NULL", 2), ("2", 2), ("1", 1)] {
        e.execute_with_session(&mut session, &format!("SET @k={k},@kind={kind}"))
            .unwrap();
        let rows = rows_of(
            support::execute_materialized(&e, &mut session, "EXECUTE p USING @k,@kind").unwrap(),
        );
        let expected=rows_of(e.execute(&format!("SELECT d.id,x.id AS ref_id FROM origin d LEFT JOIN detail x ON d.k=x.k AND x.kind={kind} WHERE d.k={k} ORDER BY d.id,x.id")).unwrap());
        assert_eq!(rows, expected);
    }
    let q = sql.replacen('?', "1", 2);
    let QueryResponse::ResultSet(r) = e.execute(&q).unwrap() else {
        panic!()
    };
    assert_eq!(r.rows.len(), 4);
    assert_eq!(r.columns[0].source.table, "d");
    assert_eq!(r.columns[1].source.table, "x");
    assert_eq!(r.columns[1].name, "ref_id");
    let crate::parser::Statement::Select(mut plan) = crate::parser::parse_statement(
        &q.replace("FROM origin", "FROM test.origin")
            .replace("FROM detail", "FROM test.detail"),
    )
    .unwrap() else {
        panic!()
    };
    crate::engine::executor::select::prepare_select_for_planning(e.db_for_tests(), &mut plan)
        .unwrap();
    assert!(
        plan.derived.is_none() && plan.joins[0].derived.is_none(),
        "{plan:?}"
    );
    let mut terms = vec![];
    crate::parser::boolean::collect_expr_conjuncts(
        plan.joins[0].condition.as_ref().unwrap(),
        &mut terms,
    );
    assert_eq!(terms.len(), 3, "{terms:?}");
    assert!(e
        .execute("SELECT x.kind FROM origin d LEFT JOIN (SELECT b.k FROM detail b) x ON d.k=x.k")
        .is_err());
}

#[test]
fn derived_join_count_respects_cardinality_and_boundaries() {
    let dir = tempfile::tempdir().unwrap();
    let e = open_test_engine(dir.path());
    for sql in [
        "CREATE TABLE lhs(k INT)",
        "CREATE TABLE rhs(k INT,flag INT)",
        "INSERT INTO lhs VALUES(1),(2),(NULL)",
        "INSERT INTO rhs VALUES(1,1),(1,1),(2,0),(NULL,1)",
    ] {
        e.execute(sql).unwrap();
    }
    let block="SELECT l.k,IF(d.flag=1,1,0) AS present FROM lhs l LEFT JOIN (SELECT * FROM rhs WHERE flag=1) d ON l.k=d.k ORDER BY l.k";
    for (input, n) in [
        (block.to_owned(), 4),
        (format!("{block} LIMIT 2"), 2),
        (block.replace("SELECT l.k", "SELECT DISTINCT l.k"), 3),
        (block.replace("flag=1)", "flag=1 LIMIT 1)"), 3),
    ] {
        let sql = format!("SELECT COUNT(1) AS total FROM ({input}) z");
        assert_eq!(
            rows_of(e.execute(&sql).unwrap()),
            vec![vec![Value::Int(n)]],
            "{sql}"
        );
    }
    let sql = format!("SELECT COUNT(*) FROM ({block}) z")
        .replace("FROM lhs", "FROM test.lhs")
        .replace("FROM rhs", "FROM test.rhs");
    let crate::parser::Statement::Select(mut plan) = crate::parser::parse_statement(&sql).unwrap()
    else {
        panic!()
    };
    crate::engine::executor::select::prepare_select_for_planning(e.db_for_tests(), &mut plan)
        .unwrap();
    assert!(
        plan.derived.is_none() && plan.order_by.is_empty() && plan.joins.len() == 1,
        "{plan:?}"
    );
    assert!(e
        .execute(&format!(
            "SELECT COUNT(*) FROM ({}) z",
            block.replace("d.flag", "d.absent")
        ))
        .is_err());
}

#[test]
fn derived_join_empty_driver_skips_grouped_scan_but_validates_columns() {
    use crate::engine::status_counters::{SessionCounter, SessionStatus};
    let dir = tempfile::tempdir().unwrap();
    let e = open_test_engine(dir.path());
    for sql in ["CREATE TABLE lhs(k INT)", "CREATE TABLE rhs(k INT,v INT)"] {
        e.execute(sql).unwrap();
    }
    e.execute(&format!(
        "INSERT INTO rhs VALUES {}",
        (0..512)
            .map(|n| format!("(1,{n})"))
            .collect::<Vec<_>>()
            .join(",")
    ))
    .unwrap();
    let sql="SELECT l.k,r.mv FROM (SELECT k FROM lhs GROUP BY k) l LEFT JOIN (SELECT k,MAX(v) mv FROM rhs GROUP BY k) r ON l.k=r.k";
    let status = SessionStatus::new_untracked();
    let mut session = SessionContext {
        status: Some(status.clone()),
        ..Default::default()
    };
    let read = |session: &mut SessionContext| {
        rows_of(support::execute_materialized(&e, session, sql).unwrap())
    };
    assert!(read(&mut session).is_empty());
    assert!(status.snapshot().value(SessionCounter::HandlerReadRndNext) < 512);
    assert!(e
        .execute(&sql.replace("MAX(v)", "MAX(unknown_col)"))
        .is_err());
    e.execute("INSERT INTO lhs VALUES(1),(2)").unwrap();
    let rows = read(&mut session);
    assert_eq!(rows.len(), 2);
    assert!(rows.contains(&vec![Value::Int(1), Value::Int(511)]));
    assert!(rows.contains(&vec![Value::Int(2), Value::Null]));
}

#[test]
fn derived_join_guards_collation_hints_and_diagnostics() {
    let dir = tempfile::tempdir().unwrap();
    let e = open_test_engine(dir.path());
    e.execute("CREATE TABLE a(k VARCHAR(20) COLLATE utf8mb4_bin)")
        .unwrap();
    e.execute("CREATE TABLE b(k VARCHAR(20) COLLATE utf8mb4_0900_ai_ci, n INT)")
        .unwrap();
    let prepare = |sql: &str| {
        let crate::parser::Statement::Select(mut plan) =
            crate::parser::parse_statement(sql).unwrap()
        else {
            panic!()
        };
        crate::engine::executor::select::prepare_select_for_planning(e.db_for_tests(), &mut plan)
            .unwrap();
        plan
    };
    let base="SELECT x.k FROM (SELECT * FROM test.a WHERE k='one') x LEFT JOIN (SELECT * FROM test.b WHERE n=1) y ON x.k=y.k";
    let plan = prepare(base);
    assert!(plan.derived.is_none() && plan.joins[0].derived.is_none());
    let mut terms = vec![];
    crate::parser::boolean::collect_expr_conjuncts(
        plan.joins[0].condition.as_ref().unwrap(),
        &mut terms,
    );
    assert_eq!(terms.len(), 2, "{terms:?}");
    for q in [
        base.replacen("SELECT", "SELECT /*+ NO_MERGE(y) */", 1),
        base.replace("n=1", "n=1 ORDER BY k LIMIT 2"),
        base.replace("n=1", "RAND()>0.25"),
    ] {
        assert!(prepare(&q).joins[0].derived.is_some(), "{q}");
    }
    for projection in ["1/y.n", "IF(y.k=1,1,0)", "RAND()"] {
        let q=format!("SELECT COUNT(1) FROM (SELECT {projection} AS v FROM test.a x LEFT JOIN (SELECT * FROM test.b) y ON x.k=y.k ORDER BY x.k) d");
        assert!(prepare(&q).derived.is_some(), "{q}");
    }
}

#[test]
fn derived_correlated_lookup_preserves_scalar_errors_and_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let e = open_test_engine(dir.path());
    for sql in [
        "CREATE TABLE probes(k VARCHAR(16))",
        "CREATE TABLE entries(id INT PRIMARY KEY,grp INT,k VARCHAR(16),rank_no INT,KEY by_grp(grp),KEY by_k(k))",
        "INSERT INTO probes VALUES ('a'),('b'),('C'),(NULL),('a')",
        "INSERT INTO entries VALUES(1,1,'a',5),(2,1,'b',8),(3,2,'a',9),(4,1,NULL,12)"
    ] { e.execute(sql).unwrap(); }
    let rows = (0..2400)
        .map(|i| format!("({}, {}, 'unused', 0)", i + 5, i / 4 + 3))
        .collect::<Vec<_>>()
        .join(",");
    e.execute(&format!("INSERT INTO entries VALUES {rows}"))
        .unwrap();
    e.execute("ANALYZE TABLE entries").unwrap();
    let sql = "SELECT (SELECT rank_no FROM entries d WHERE d.grp=1 AND p.k=d.k) AS r
        FROM (SELECT k FROM probes GROUP BY k) p ORDER BY p.k";
    let mut session = SessionContext::default();
    let read = |session: &mut SessionContext| {
        rows_of(support::execute_materialized(&e, session, sql).unwrap())
    };
    let before = vec![
        vec![Value::Null],
        vec![Value::Int(5)],
        vec![Value::Int(8)],
        vec![Value::Null],
    ];
    let probes = &crate::engine::executor::select::simple::BOUNDED_CORRELATED_PROBES;
    let start = probes.load(std::sync::atomic::Ordering::Relaxed);
    assert_eq!(read(&mut session), before);
    assert!(probes.load(std::sync::atomic::Ordering::Relaxed) > start);
    assert!(
        crate::engine::executor::select::simple::BOUNDED_CORRELATED_INTERSECTIONS
            .load(std::sync::atomic::Ordering::Relaxed)
            > 0
    );
    e.execute_with_session(&mut session, "BEGIN").unwrap();
    e.execute_with_session(&mut session, "UPDATE entries SET rank_no=10 WHERE id=1")
        .unwrap();
    assert_eq!(read(&mut session)[1], vec![Value::Int(10)]);
    e.execute_with_session(&mut session, "INSERT INTO entries VALUES (9999,1,'a',7)")
        .unwrap();
    let err = support::execute_materialized(&e, &mut session, sql).unwrap_err();
    assert_eq!(err.code(), 1242);
    e.execute_with_session(&mut session, "ROLLBACK").unwrap();
    assert_eq!(read(&mut session), before);

    // Exceed the candidate budget with non-matching entries. The probe
    // must replay on the normal path rather than truncate the result.
    let skew = (0..300)
        .map(|i| format!("({},2,'other',0)", 3000 + i))
        .collect::<Vec<_>>()
        .join(",");
    e.execute(&format!(
        "INSERT INTO entries VALUES {skew},(4000,2,'b',43)"
    ))
    .unwrap();
    let over = sql.replace("grp=1", "grp=2");
    let result = rows_of(support::execute_materialized(&e, &mut session, &over).unwrap());
    assert_eq!(result[2], vec![Value::Int(43)]);
}

#[test]
fn derived_left_join_binding_preserves_fields_without_physical_search() {
    use crate::engine::cbo::trace;
    use crate::engine::executor::select::describe_select_columns;
    use crate::mysql::protocol::{NOT_NULL_FLAG, UNSIGNED_FLAG};
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    engine.execute("CREATE TABLE readings (k INT PRIMARY KEY, v BIGINT UNSIGNED NOT NULL, extra INT INVISIBLE)").unwrap();
    let db = engine.db_for_tests();
    let connection = u32::MAX - 2219;
    let _trace = trace::activate(connection, true);
    let parse = |sql: &str| {
        let crate::parser::Statement::Select(stmt) = crate::parser::parse_statement(sql).unwrap()
        else {
            panic!("select")
        };
        stmt
    };
    for left in ["test.readings", "(SELECT * FROM test.readings)"] {
        let sql = format!("SELECT l.*, r.v AS matched FROM {left} l LEFT JOIN (SELECT k,v FROM test.readings WHERE v>0) r ON l.k=r.k");
        trace::begin(&sql);
        let fields = describe_select_columns(db, &parse(&sql)).unwrap();
        trace::complete_statement();
        let events = trace::rows()[0][1].to_display_string();
        assert_eq!(fields.len(), 3);
        assert_ne!(fields[1].source.flags & NOT_NULL_FLAG, 0);
        assert_eq!(fields[2].source.flags & NOT_NULL_FLAG, 0);
        assert_ne!(fields[2].source.flags & UNSIGNED_FLAG, 0);
        assert!(
            events.contains("plan_selected") && !events.contains("physical_properties"),
            "{events}"
        );
        let error =
            describe_select_columns(db, &parse(&sql.replace("r.k", "r.missing"))).unwrap_err();
        assert_eq!(error.code(), 1054);
    }
    for (filter, nullable) in [
        ("r.v > 0", false),
        ("r.k IS NULL", true),
        ("l.k > 0 OR r.v > 0", true),
    ] {
        let sql = format!("SELECT r.k, d.v FROM test.readings l LEFT JOIN test.readings r ON l.k=r.k LEFT JOIN (SELECT k,v FROM test.readings) d ON r.k=d.k WHERE {filter}");
        let fields = describe_select_columns(db, &parse(&sql)).unwrap();
        assert_eq!(
            fields[0].source.flags & NOT_NULL_FLAG == 0,
            nullable,
            "{sql}"
        );
        assert_eq!(fields[1].source.flags & NOT_NULL_FLAG, 0, "{sql}");
    }
    engine
        .execute("ALTER TABLE readings ADD COLUMN retired INT")
        .unwrap();
    engine
        .execute("ALTER TABLE readings DROP COLUMN retired")
        .unwrap();
    engine
        .execute("ALTER TABLE readings ADD COLUMN head_col INT FIRST")
        .unwrap();
    let stmt =
        parse("SELECT l.*,r.*,r.extra FROM test.readings l LEFT JOIN test.readings r ON l.k=r.k");
    let fields = describe_select_columns(db, &stmt).unwrap();
    assert_eq!(
        fields
            .iter()
            .map(|field| field.name.as_str())
            .collect::<Vec<_>>(),
        ["head_col", "k", "v", "head_col", "k", "v", "extra"]
    );
    trace::clear_connection(connection);
}

#[test]
fn grouped_derived_extremum_reuses_finer_groups_and_rechecks_parameters() {
    use crate::engine::status_counters::{SessionCounter, SessionStatus};
    let dir = tempfile::tempdir().unwrap();
    let e = open_test_engine(dir.path());
    let status = SessionStatus::new_untracked();
    let mut session = SessionContext {
        status: Some(status.clone()),
        ..Default::default()
    };
    let mut run =
        |sql: &str| rows_of(support::execute_materialized(&e, &mut session, sql).unwrap());
    e.execute(
        "CREATE TABLE measurements(bucket INT, k VARCHAR(12) COLLATE utf8mb4_0900_ai_ci, v INT)",
    )
    .unwrap();
    e.execute("INSERT INTO measurements VALUES (1,'a',-2),(1,'A',3),(1,'A',3),(1,'b',NULL),(1,NULL,8),(2,'a',42)").unwrap();
    let sql="SELECT l.*,r.peak FROM (SELECT * FROM measurements WHERE bucket=1 GROUP BY bucket,k,v) l LEFT JOIN (SELECT k,MAX(v) AS peak FROM measurements WHERE bucket=1 GROUP BY k) r ON r.k=l.k";
    let rows = run(sql);
    assert_eq!(rows.len(), 4);
    for row in &rows {
        assert_eq!(
            row[3],
            if row[1] == Value::Null || row[2] == Value::Null {
                Value::Null
            } else {
                Value::Int(3)
            },
            "{row:?}"
        );
    }
    assert_eq!(status.snapshot().value(SessionCounter::CreatedTmpTables), 1);
    let minimum = run(&sql.replace("MAX(v)", "MIN(v)"));
    assert_eq!(minimum.iter().filter(|r| r[3] == Value::Int(-2)).count(), 2);
    let mut run = |sql: &str| support::execute_materialized(&e, &mut session, sql).unwrap();
    run(&format!(
        "PREPARE q FROM '{}'",
        sql.replace("bucket=1", "bucket=?")
    ));
    for (other, expected) in [(1, 3), (2, 42), (1, 3)] {
        run(&format!("SET @a=1,@b={other}"));
        let rows = rows_of(run("EXECUTE q USING @a,@b"));
        assert_eq!(rows.len(), 4);
        assert_eq!(
            rows.iter().filter(|r| r[3] == Value::Int(expected)).count(),
            2
        );
    }
    run("BEGIN");
    run("INSERT INTO measurements VALUES (1,'a',50)");
    assert_eq!(
        rows_of(run(sql))
            .iter()
            .filter(|r| r[3] == Value::Int(50))
            .count(),
        3
    );
    run("ROLLBACK");
    assert_eq!(rows_of(run(sql)), rows);
}

#[test]
fn grouped_join_skips_only_unused_unique_lookups() {
    let dir = tempfile::tempdir().unwrap();
    let e = open_test_engine(dir.path());
    for stmt in [
        "CREATE TABLE facts(k INT, part INT, flag INT)",
        "CREATE TABLE dim(k INT, part INT, tag INT, UNIQUE KEY uk(k,part))",
        "CREATE TABLE detail(k INT, score INT)",
        "INSERT INTO facts VALUES(1,1,1),(1,2,1),(2,NULL,1),(3,1,1),(4,1,0)",
        "INSERT INTO dim VALUES(1,1,6),(1,2,7),(2,NULL,8),(2,NULL,9)",
        "INSERT INTO detail VALUES(1,8),(1,9),(2,3)",
    ] {
        e.execute(stmt).unwrap();
    }
    let sql = "SELECT f.k,f.part,g.mx FROM facts f
        LEFT JOIN dim d ON d.part=f.part AND f.k=d.k
        LEFT JOIN dim x ON d.k=x.k AND x.part=d.part
        LEFT JOIN (SELECT k,MAX(score) mx FROM detail GROUP BY k) g ON f.k=g.k
        WHERE flag=1";
    let run = |s: &str| rows_of(e.execute(s).unwrap().materialize().unwrap());
    let tables = |s: &str| {
        run(&format!("EXPLAIN {s}"))
            .into_iter()
            .map(|row| row[2].to_display_string())
            .collect::<Vec<_>>()
    };
    let mut rows = run(sql);
    rows.sort_by_key(|row| (row[0].to_display_string(), row[1].to_display_string()));
    assert_eq!(
        rows,
        vec![
            vec![Value::Int(1), Value::Int(1), Value::Int(9)],
            vec![Value::Int(1), Value::Int(2), Value::Int(9)],
            vec![Value::Int(2), Value::Null, Value::Int(3)],
            vec![Value::Int(3), Value::Int(1), Value::Null],
        ]
    );
    let plan = tables(sql);
    assert!(!plan.iter().any(|t| t == "d" || t == "x"), "{plan:?}");
    let partial = sql.replace("d.part=f.part AND ", "");
    assert_eq!(run(&partial).len(), 7);
    assert!(tables(&partial).iter().any(|t| t == "d"));
    let filtered = sql.replace("flag=1", "x.tag=6");
    assert_eq!(run(&filtered).len(), 1);
    assert!(tables(&filtered).iter().any(|t| t == "d"));
    assert_eq!(
        e.execute(&sql.replace("flag=1", "tag=6"))
            .unwrap_err()
            .code(),
        1052
    );
    let null_safe = sql.replace("d.part=f.part", "d.part<=>f.part");
    assert_eq!(run(&null_safe).len(), 5);
    assert!(tables(&null_safe).iter().any(|t| t == "d"));
    let single = sql.replace("LEFT JOIN dim x ON d.k=x.k AND x.part=d.part", "");
    assert_eq!(run(&single.replace("flag=1", "tag=7")).len(), 1);
    assert!(tables(&single.replace("f.part,g.mx", "d.tag,g.mx"))
        .iter()
        .any(|t| t == "d"));
    assert_eq!(
        run(&sql
            .replace("f.k=g.k", "x.k=g.k")
            .replace("flag=1", "flag=1 AND g.mx IS NULL"))
        .len(),
        2
    );
}

#[test]
fn grouped_join_narrows_ordered_wildcard_input() {
    let dir = tempfile::tempdir().unwrap();
    let e = open_test_engine(dir.path());
    for stmt in [
        "CREATE TABLE driver(k INT)",
        "CREATE TABLE observations(id INT PRIMARY KEY,k INT,v INT,extra TEXT)",
        "INSERT INTO driver VALUES(1),(2),(3)",
        "INSERT INTO observations VALUES(1,1,4,'a'),(2,1,7,'b'),(3,2,NULL,'c')",
    ] {
        e.execute(stmt).unwrap();
    }
    let sql = "SELECT f.k,g.v FROM driver f LEFT JOIN
        (SELECT * FROM (SELECT * FROM observations ORDER BY id DESC) a GROUP BY k) g
        ON g.k=f.k ORDER BY f.k";
    assert_eq!(e.execute(sql).unwrap_err().code(), 1055);
    let mut session = SessionContext::default();
    let mut run = |s: &str| support::execute_materialized(&e, &mut session, s);
    run("SET sql_mode=''").unwrap();
    let expected = rows_of(
        run(&sql.replace(
            "SELECT * FROM observations ORDER BY id DESC",
            "SELECT k,v FROM observations",
        ))
        .unwrap(),
    );
    assert_eq!(rows_of(run(sql).unwrap()), expected);
    assert_eq!(expected[0][1], Value::Int(4));
    assert_eq!(expected[1][1], Value::Null);
    assert_eq!(expected[2][1], Value::Null);
    assert_eq!(
        run(&sql.replace("id DESC", "missing DESC"))
            .unwrap_err()
            .code(),
        1054
    );
    assert_eq!(
        rows_of(run(&sql.replace("id DESC", "id DESC LIMIT 2")).unwrap())[0][1],
        Value::Int(7)
    );
    let plan = rows_of(run(&format!("EXPLAIN {sql}")).unwrap());
    assert!(
        !plan.iter().any(|r| r[2].to_display_string() == "a"),
        "{plan:?}"
    );
}

const EXTREME_PAGE: &str = "SELECT e.k,e.rev,l.title,d.name,DATE_FORMAT(e.ts,'%Y') FROM
 (SELECT a.* FROM (SELECT * FROM events WHERE 1=1) a,
  (SELECT MAX(b.rev) AS top_rev,b.k FROM events b GROUP BY b.k) g
  WHERE a.k=g.k AND a.rev=g.top_rev) e
 LEFT JOIN (SELECT k,MAX(rev) AS high FROM events GROUP BY k) unused ON e.k=unused.k
 LEFT JOIN info l ON e.k=l.k AND e.rev=l.rev
 LEFT JOIN tags d ON l.title=d.title
 WHERE 1=1 AND !ISNULL(l.title) AND l.title!='' AND e.flag=0
 AND e.ts>=STR_TO_DATE('2024-01-01 00:00:00','%Y-%m-%d %H:%i:%s') LIMIT 1,2";

#[test]
fn filtered_extreme_page_checks_membership_before_limit() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    for sql in [
        "CREATE TABLE events(k VARCHAR(8),rev INT,flag CHAR(1),ts DATETIME DEFAULT '2024-01-02',KEY(k,rev))",
        "INSERT INTO events(k,rev,flag) VALUES ('a',1,'0'),('A',2,'1'),('b',1,'0'),('c',1,'0'),('d',1,'0'),('d',1,'0'),('e',1,''),('f',NULL,'0'),(NULL,1,'0')",
        "CREATE TABLE info(k VARCHAR(8),rev INT,title VARCHAR(8),UNIQUE(k,rev))",
        "INSERT INTO info VALUES ('a',1,'old'),('A',2,'new'),('c',1,''),('d',1,'two'),('e',1,'one')",
        "CREATE TABLE tags(title VARCHAR(8), name VARCHAR(8))",
        "INSERT INTO tags VALUES ('two','x'),('two','y')",
    ] {
engine.execute(sql).unwrap();
}
    let run = |q: &str| rows_of(engine.execute(q).unwrap().materialize().unwrap());
    let plan = |q: &str| run(&format!("EXPLAIN ANALYZE {q}"))[0][0].to_display_string();
    let q = EXTREME_PAGE;
    let p = plan(q);
    assert!(
        p.contains("Limit 3") && p.contains("anti join") && !p.contains("<unused>"),
        "{p}"
    );
    assert_eq!(run(q).len(), 2);
    let full = q.replace("LIMIT 1,2", "LIMIT 12");
    let columns = |sql: &str| {
        let QueryResponse::ResultSet(result) = engine.execute(sql).unwrap().materialize().unwrap()
        else {
            panic!("expected result")
        };
        result.columns
    };
    for sql in [
        full.clone(),
        full.replace("(SELECT * FROM events WHERE 1=1) a", "events a"),
    ] {
        assert_eq!(columns(&sql), columns(&sql.replace("LIMIT 12", "")));
    }
    let mut actual = run(&full);
    let mut expected = run(&full.replace("LIMIT 12", ""));
    assert_eq!(actual.len(), 5);
    for rows in [&mut actual, &mut expected] {
        rows.sort_by_key(|r| format!("{r:?}"));
    }
    assert_eq!(actual, expected);

    let reversed = full
        .replace("a.k=g.k AND a.rev=g.top_rev", "g.top_rev=a.rev AND g.k=a.k")
        .replace("MAX(b.rev)", "MIN(b.rev)");
    assert!(plan(&reversed).contains("anti join"));
    let rows = run(&reversed);
    assert_eq!(rows.len(), 6);
    assert!(rows.iter().any(|r| r[2].to_display_string() == "old"));

    for fallback in [
        q.replace(" AND e.rev=l.rev", ""),
        q.replace("!ISNULL(l.title) AND l.title!=''", "l.title IS NULL"),
        q.replace("a.rev=g.top_rev", "a.rev<=>g.top_rev"),
        q.replace("GROUP BY b.k", "WHERE b.rev=1 GROUP BY b.k"),
        q.replace("a.k=g.k", "a.k=g.k AND a.rev>0"),
        q.replace("LIMIT 1,2", "ORDER BY e.rev LIMIT 1,2"),
        q.replace("e.flag=0", "e.flag=0 AND d.name='x'"),
    ] {
        let p = plan(&fallback);
        assert!(!p.contains("Limit 3 "), "{fallback}: {p}");
    }
    let mut session = SessionContext::default();
    let mut query = |sql: &str| {
        engine
            .execute_with_session(&mut session, sql)
            .unwrap()
            .materialize()
            .unwrap()
    };
    let parameterized = q.replace("LIMIT 1,2", "LIMIT ?,?").replace("'", "''");
    query(&format!("PREPARE filtered_page FROM '{parameterized}'"));
    for (offset, size, count) in [(0, 1, 1), (4, 2, 1), (5, 2, 0), (0, 8, 5)] {
        query(&format!("SET @o={offset}, @n={size}"));
        assert_eq!(
            rows_of(query("EXECUTE filtered_page USING @o,@n")).len(),
            count
        );
    }
    query("START TRANSACTION");
    query("INSERT INTO events(k,rev,flag) VALUES ('d',2,'0')");
    assert_eq!(rows_of(query(&full)).len(), 1);
    query("ROLLBACK");
    assert_eq!(rows_of(query(&full)).len(), 5);

    // A lossy value late in the scan must still take the diagnostic path.
    engine
        .execute("UPDATE events SET flag='x' WHERE k='e'")
        .unwrap();
    assert!(!plan(q).contains("anti join"));
    assert_eq!(rows_of(query(&full)).len(), 5);
    let warnings = rows_of(query("SHOW WARNINGS"));
    assert!(
        warnings
            .iter()
            .any(|row| row[1].to_display_string() == "1292"),
        "{warnings:?}"
    );
}

#[test]
fn extreme_page_preserves_ambiguous_group_warning() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    let mut session = SessionContext::default();
    let mut exec = |sql: &str| {
        engine
            .execute_with_session(&mut session, sql)
            .unwrap()
            .materialize()
            .unwrap()
    };
    for sql in [
        "CREATE TABLE entries(k INT, rev INT, KEY(k, rev))",
        "CREATE TABLE details(k INT UNIQUE, tag INT)",
        "INSERT INTO entries VALUES (1,1),(1,2),(2,1),(NULL,2),(3,NULL),(4,1)",
        "INSERT INTO details VALUES (1,1),(2,1),(3,1),(4,1)",
    ] {
        exec(sql);
    }
    let q = "SELECT p.k, p.rev FROM (SELECT x.* FROM entries x JOIN
        (SELECT k AS grp, MAX(rev) AS k FROM entries GROUP BY k) g
        ON x.k=g.grp AND x.rev=g.k) p
        JOIN details d ON p.k=d.k WHERE d.tag=1";
    let mut expected = rows_of(exec(q));
    let warnings = rows_of(exec("SHOW WARNINGS"));
    assert_eq!(warnings[0][1], Value::Int(1052));
    let mut actual = rows_of(exec(&format!("{q} LIMIT 10")));
    assert_eq!(rows_of(exec("SHOW WARNINGS")), warnings);
    for rows in [&mut actual, &mut expected] {
        rows.sort_by_key(|r| r[0].to_display_string());
    }
    assert_eq!(actual, expected);
}

#[test]
fn extreme_page_keeps_grouping_for_skewed_hash_build() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    let exec = |s: &str| engine.execute(s).unwrap().materialize().unwrap();
    exec("CREATE TABLE entries(k INT, rev INT, flag INT, UNIQUE(k, rev))");
    exec("CREATE TABLE details(k INT UNIQUE, tag INT)");
    exec("INSERT INTO details VALUES (1,1),(2,1)");
    let values = (1..=1024)
        .map(|n| format!("(1,{n},1)"))
        .collect::<Vec<_>>()
        .join(",");
    exec(&format!(
        "INSERT INTO entries VALUES (1,NULL,1),(2,1,1),{values}"
    ));
    exec("ANALYZE TABLE entries");
    let q = "SELECT p.k, p.rev FROM (SELECT x.* FROM entries x JOIN
        (SELECT k AS grp, MAX(rev) AS toprev FROM entries GROUP BY k) g
        ON x.k=g.grp AND x.rev=g.toprev) p
        JOIN details d ON p.k=d.k WHERE d.tag=1 AND p.flag=1 LIMIT 10";
    let plan = rows_of(exec(&format!("EXPLAIN ANALYZE {q}")))[0][0].to_display_string();
    assert!(!plan.contains("Hash anti join"), "{plan}");
    let mut actual = rows_of(exec(q));
    actual.sort_by_key(|r| r[0].to_display_string());
    assert_eq!(
        actual,
        vec![
            vec![Value::Int(1), Value::Int(1024)],
            vec![Value::Int(2), Value::Int(1)]
        ]
    );
}

#[test]
fn extreme_page_index_probe_stops_at_first_visible_witness() {
    use crate::engine::status_counters::{SessionCounter, SessionStatus};
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    let exec = |s: &str| engine.execute(s).unwrap().materialize().unwrap();
    exec("CREATE TABLE entries(k INT, rev INT, flag INT, UNIQUE(k, rev))");
    exec("CREATE TABLE details(k INT, rev INT, tag INT, UNIQUE(k, rev))");
    let values = (1..=512)
        .map(|n| format!("(1,{n},1)"))
        .collect::<Vec<_>>()
        .join(",");
    exec(&format!(
        "INSERT INTO entries VALUES (1,NULL,1),(2,1,1),(3,900,0),{values}"
    ));
    exec(&format!("INSERT INTO details VALUES (2,1,1),{values}"));
    for i in 0..10 {
        let more = (1..=1000)
            .map(|n| format!("({},1,0)", 2 + i * 1000 + n))
            .collect::<Vec<_>>()
            .join(",");
        exec(&format!("INSERT INTO entries VALUES {more}"));
        exec(&format!("INSERT INTO details VALUES {more}"));
    }
    exec("ANALYZE TABLE entries");
    exec("ANALYZE TABLE details");
    let q = "SELECT p.k, p.rev FROM (SELECT x.* FROM entries x JOIN
        (SELECT k AS grp, MAX(rev) AS toprev FROM entries GROUP BY k) g
        ON x.k=g.grp AND x.rev=g.toprev) p
        JOIN details d ON p.k=d.k AND p.rev=d.rev WHERE d.tag=1 AND p.flag=1 LIMIT 10";
    let plan = rows_of(exec(&format!("EXPLAIN ANALYZE {q}")))[0][0].to_display_string();
    assert!(plan.contains("Index nested loop anti join"), "{plan}");
    let status = SessionStatus::new_untracked();
    let mut session = SessionContext {
        status: Some(status.clone()),
        ..Default::default()
    };
    let mut run = |s: &str| support::execute_materialized(&engine, &mut session, s).unwrap();
    let check = |response, rev| {
        let mut rows = rows_of(response);
        rows.sort_by_key(|r| r[0].to_display_string());
        assert_eq!(
            rows,
            vec![
                vec![Value::Int(1), Value::Int(rev)],
                vec![Value::Int(2), Value::Int(1)]
            ]
        );
    };
    run("SET SESSION TRANSACTION ISOLATION LEVEL REPEATABLE READ");
    run("START TRANSACTION READ ONLY");
    check(run(q), 512);
    // Collecting every suffix takes over 130k heap reads on this group.
    let reads = status.snapshot().value(SessionCounter::HandlerReadRnd);
    assert!(reads > 0 && reads < 512 * 8, "random reads: {reads}");
    check(run(&q.replace("MAX(rev)", "MIN(rev)")), 1);
    // A newer key inside the probe range is not a witness in this view.
    exec("UPDATE entries SET k=1 WHERE k=3 AND rev=900");
    check(run(q), 512);
    exec("UPDATE entries SET k=3 WHERE k=1 AND rev=900");
    // The old maximum must still disqualify 511 in this snapshot after
    // its index entry moves. The next statement after COMMIT sees 511.
    exec("UPDATE entries SET rev=0 WHERE k=1 AND rev=512");
    check(run(q), 512);
    run("COMMIT");
    check(run(q), 511);
}

#[test]
fn extremum_page_repeated_comparisons_and_group_membership() {
    let dir = tempfile::tempdir().unwrap();
    let e = open_test_engine(dir.path());
    for sql in [
        "CREATE TABLE events(k INT,rev INT,flag CHAR(2),score INT,ts DATETIME DEFAULT '2024-02-02',KEY(k,rev))",
        "CREATE TABLE info(k INT,rev INT,title VARCHAR(16),UNIQUE(k,rev))",
        "CREATE TABLE tags(title VARCHAR(16),name VARCHAR(8))",
        "INSERT INTO events(k,rev,flag,score) VALUES(1,1,'2',7),(1,2,'2',0),(2,1,'2',NULL),(3,1,'',9),(4,1,'2',8),(4,2,'1',6),(5,1,NULL,9),(6,1,'3',4),(6,1,'3',5)",
        "INSERT INTO info VALUES(1,2,'A'),(2,1,'B'),(3,1,'C'),(4,1,'D'),(4,2,'E'),(5,1,'F'),(6,1,'G')",
        "INSERT INTO tags VALUES('A','x'),('A','y')",
    ] { e.execute(sql).unwrap(); }
    let run = |q: &str| rows_of(e.execute(q).unwrap().materialize().unwrap());
    let plan = |q: &str| run(&format!("EXPLAIN ANALYZE {q}"))[0][0].to_display_string();
    let base = EXTREME_PAGE
        .replace("e.flag=0", "e.flag<>0 AND e.flag<>1")
        .replace("MAX(rev) AS high", "MAX(score) AS high, MIN(rev) AS low")
        .replace("LIMIT 1,2", "LIMIT 10");
    let extra = base.replace("WHERE 1=1 AND !", "WHERE unused.high>5 AND 1=1 AND !");
    for (q, n) in [(&base, 5), (&extra, 2)] {
        let p = plan(q);
        assert!(p.contains("anti join") && !p.contains("<unused>"), "{p}");
        let mut got = run(q);
        let mut expected = run(&q.replace("LIMIT 10", ""));
        for rows in [&mut got, &mut expected] {
            rows.sort_by_key(|r| format!("{r:?}"));
        }
        assert_eq!(got, expected);
        assert_eq!(got.len(), n);
    }
    for q in [
        extra.replace("high>5", "high<5"),
        extra.replace("SELECT e.k", "SELECT unused.low,e.k"),
        extra.replace("MAX(score)", "SUM(score)"),
    ] {
        assert!(!plan(&q).contains("anti join"), "{q}");
    }
    e.execute("UPDATE events SET flag='x' WHERE k=2").unwrap();
    assert!(!plan(&base).contains("anti join"));
}

#[test]
fn materialized_group_concat_field_metadata() {
    let dir = tempfile::tempdir().unwrap();
    let e = open_test_engine(dir.path());
    let mut session = SessionContext::default();
    let mut run = |q: &str| support::execute_materialized(&e, &mut session, q).unwrap();
    run("CREATE TABLE words(k INT,v VARCHAR(10) CHARACTER SET utf8mb4)");
    run("INSERT INTO words VALUES(1,'A'),(1,'B')");
    for limit in [512, 513, 1024] {
        run(&format!("SET group_concat_max_len={limit}"));
        for arg in ["v", "CAST(v AS BINARY)"] {
            let inner = format!("SELECT GROUP_CONCAT({arg} ORDER BY v) x FROM words GROUP BY k");
            for (q, derived) in [
                (inner.clone(), false),
                (format!("SELECT d.x FROM ({inner}) d"), true),
                (format!("WITH d AS ({inner}) SELECT x FROM d"), true),
            ] {
                let QueryResponse::ResultSet(r) = run(&q) else {
                    panic!()
                };
                let f = &r.columns[0].source;
                assert_eq!(f.decimals, Some(if derived { 0 } else { 31 }), "{q} {f:?}");
                assert_eq!(
                    f.length,
                    Some(limit * if arg == "v" { 4 } else { 1 }),
                    "{q} {f:?}"
                );
                if limit > 512 {
                    assert_eq!(
                        f.wire_type,
                        Some(if derived { 252 } else { 251 }),
                        "{q} {f:?}"
                    );
                    assert_eq!(
                        f.flags & crate::mysql::protocol::BLOB_FLAG != 0,
                        derived,
                        "{q} {f:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn empty_driver_joined_producer_keeps_binding_and_side_effects() {
    let dir = tempfile::tempdir().unwrap();
    let e = open_test_engine(dir.path());
    let mut session = SessionContext::default();
    let mut run = |q: &str| support::execute_materialized(&e, &mut session, q);
    run("CREATE TABLE sample(k INT,v INT)").unwrap();
    run("INSERT INTO sample VALUES (1,2),(1,4),(1,4),(2,8)").unwrap();
    let s = "SELECT c.k,t.v FROM (SELECT k,COUNT(*) n FROM sample WHERE k>9 GROUP BY k) c
        LEFT JOIN (SELECT a.* FROM sample a JOIN (SELECT k,MAX(v) mx FROM sample GROUP BY k) b
                   ON a.k=b.k AND a.v=b.mx) t ON c.k=t.k";
    assert!(rows_of(run(s).unwrap()).is_empty());
    let plan = rows_of(run(&format!("EXPLAIN ANALYZE {s}")).unwrap())[0][0].to_display_string();
    assert!(
        !plan
            .lines()
            .any(|l| l.contains("scan on a ") && l.contains("rows=4 loops=1")),
        "{plan}"
    );
    assert_eq!(rows_of(run(&s.replace("k>9", "k>0")).unwrap()).len(), 3);
    assert_eq!(
        run(&s.replace("a.v=b.mx", "a.bad=b.mx"))
            .unwrap_err()
            .code(),
        1054
    );
    let warning = s.replace("a.*", "a.k, 1/(a.v-a.v) AS v");
    assert!(rows_of(run(&warning).unwrap()).is_empty());
    assert!(!rows_of(run("SHOW WARNINGS").unwrap()).is_empty());
}
