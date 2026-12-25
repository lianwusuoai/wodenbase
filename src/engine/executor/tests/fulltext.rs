use super::*;

#[test]
fn fulltext_boolean_scores_agree_with_membership_in_scalar_contexts() {
    let dir = tempfile::tempdir_in(crate::util::file::test_temp_dir()).unwrap();
    let engine = open_test_engine(dir.path());
    engine
        .execute("CREATE TABLE bool_scores(id INT PRIMARY KEY,body TEXT,FULLTEXT KEY ft(body))")
        .unwrap();
    engine.execute("INSERT INTO bool_scores VALUES(1,'alpha beta'),(2,'beta alpha'),(3,'alpha gamma'),(4,'beta gamma'),(5,'unrelated text'),(6,NULL),(7,'')").unwrap();
    for (query, expected) in [
        ("+alpha +beta", vec!["1", "2"]),
        ("+alpha -beta", vec!["3"]),
        ("\"alpha beta\"", vec!["1"]),
        ("+alpha \"beta gamma\"", vec!["1", "2", "3"]),
        ("alpha*", vec!["1", "2", "3"]),
        ("-alpha", vec![]),
    ] {
        let expr = format!("MATCH(body) AGAINST('{query}' IN BOOLEAN MODE)");
        for predicate in [
            expr.clone(),
            format!("{expr} > 0"),
            format!("NOT ({expr} = 0)"),
        ] {
            let sql = format!("SELECT id FROM bool_scores WHERE {predicate} ORDER BY id");
            assert_eq!(first_col(exec_set(&engine, &sql)), expected, "{sql}");
        }
        let result = exec_set(
            &engine,
            &format!("SELECT id,{expr} AS score FROM bool_scores ORDER BY id"),
        );
        for row in result.rows {
            let id = row[0].to_display_string();
            let score: f64 = row[1].to_display_string().parse().unwrap();
            assert_eq!(
                score > 0.0,
                expected.contains(&id.as_str()),
                "{query}: {row:?}"
            );
        }
    }
}

#[test]
fn fulltext_boolean_rejects_hidden_operators_and_malformed_operands() {
    let dir = tempfile::tempdir_in(crate::util::file::test_temp_dir()).unwrap();
    let engine = docs_engine(dir.path());
    for query in [
        "+(database",
        "+>>database",
        "database)",
        "database@2",
        "++database",
        "+-database",
        "+",
    ] {
        let sql =
            format!("SELECT id FROM docs WHERE MATCH(body) AGAINST('{query}' IN BOOLEAN MODE)");
        let err = engine.execute(&sql).expect_err(&sql);
        assert!([1064, 1235].contains(&err.code()), "{sql}: {err}");
    }
}

#[test]
fn fulltext_partition_documents_keep_distinct_local_row_ids() {
    let dir = tempfile::tempdir_in(crate::util::file::test_temp_dir()).unwrap();
    let engine = open_test_engine(dir.path());
    engine.execute("CREATE TABLE part_ft(id INT PRIMARY KEY,body TEXT,FULLTEXT KEY ft(body)) PARTITION BY HASH(id) PARTITIONS 2").unwrap();
    engine.execute("INSERT INTO part_ft VALUES(1,'alpha beta'),(2,'beta gamma'),(3,'alpha gamma'),(4,'alpha beta')").unwrap();
    for (query, expected) in [
        ("alpha", vec!["1", "3", "4"]),
        ("+alpha -beta", vec!["3"]),
        ("\"alpha beta\"", vec!["1", "4"]),
        ("alp*", vec!["1", "3", "4"]),
    ] {
        let sql = format!("SELECT id FROM part_ft WHERE MATCH(body) AGAINST('{query}' IN BOOLEAN MODE) ORDER BY id");
        assert_eq!(first_col(exec_set(&engine, &sql)), expected, "{sql}");
    }
    assert_eq!(
        first_col(exec_set(
            &engine,
            "SELECT id FROM part_ft WHERE id=4 AND MATCH(body) AGAINST('alpha')"
        )),
        vec!["4"]
    );
    engine
        .execute("CREATE TABLE plain_ft(id INT PRIMARY KEY,body TEXT,FULLTEXT KEY ft(body))")
        .unwrap();
    engine.execute("INSERT INTO plain_ft VALUES(1,'alpha beta'),(2,'beta gamma'),(3,'alpha gamma'),(4,'alpha beta')").unwrap();
    engine.execute("ANALYZE TABLE plain_ft,part_ft").unwrap();
    assert_eq!(
        first_col(exec_set(
            &engine,
            "SELECT id FROM part_ft PARTITION(p0) WHERE MATCH(body) AGAINST('alpha') ORDER BY id"
        )),
        vec!["4"]
    );
    assert_eq!(
        first_col(exec_set(
            &engine,
            "SELECT id FROM part_ft PARTITION(p1) WHERE MATCH(body) AGAINST('alpha') ORDER BY id"
        )),
        vec!["1", "3"]
    );
    for query in [
        "alpha",
        "+alpha -beta",
        "\"alpha beta\"",
        "alp*",
        "\"alpha beta\" beta*",
    ] {
        let expr = format!("MATCH(body) AGAINST('{query}' IN BOOLEAN MODE)");
        for predicate in [
            "1=1".to_string(),
            format!("{expr}>0"),
            format!("{expr}=0"),
            format!("{expr} OR id=2"),
            format!("{expr} AND id=4"),
        ] {
            let get = |table| {
                rows_to_strings(exec_set(
                    &engine,
                    &format!("SELECT id,{expr} FROM {table} WHERE {predicate} ORDER BY id"),
                ))
            };
            assert_eq!(get("part_ft"), get("plain_ft"), "{query}: {predicate}");
        }
    }
}

#[test]
fn fulltext_historical_queries_use_visible_document_tokens() {
    let dir = tempfile::tempdir_in(crate::util::file::test_temp_dir()).unwrap();
    let engine = open_strict_ft_engine(dir.path());
    engine
        .execute("CREATE TABLE history_ft(id INT PRIMARY KEY,body TEXT,FULLTEXT KEY ft(body))")
        .unwrap();
    engine
        .execute("INSERT INTO history_ft VALUES(1,'alpha beta'),(2,'beta gamma')")
        .unwrap();
    engine.execute("ANALYZE TABLE history_ft").unwrap();
    let expected_scores = rows_to_strings(exec_set(
        &engine,
        "SELECT id,MATCH(body) AGAINST('alpha') FROM history_ft ORDER BY id",
    ));
    std::thread::sleep(Duration::from_millis(2));
    let boundary = chrono::Local::now()
        .format("%Y-%m-%d %H:%M:%S%.6f")
        .to_string();
    std::thread::sleep(Duration::from_millis(2));
    engine
        .execute("UPDATE history_ft SET body='delta gamma' WHERE id=1")
        .unwrap();
    engine.execute("DELETE FROM history_ft WHERE id=2").unwrap();
    engine
        .execute("INSERT INTO history_ft VALUES(3,'alpha beta')")
        .unwrap();
    drop(engine);
    let engine = open_strict_ft_engine(dir.path());
    for (query, expected) in [
        ("alpha", vec!["1"]),
        ("\"alpha beta\"", vec!["1"]),
        ("+beta -alpha", vec!["2"]),
        ("del*", vec![]),
    ] {
        let sql = format!("SELECT id FROM history_ft FOR SYSTEM_TIME AS OF '{boundary}' WHERE MATCH(body) AGAINST('{query}' IN BOOLEAN MODE) ORDER BY id");
        assert_eq!(first_col(exec_set(&engine, &sql)), expected, "{sql}");
    }
    assert_eq!(rows_to_strings(exec_set(&engine,&format!("SELECT id,MATCH(body) AGAINST('alpha') FROM history_ft FOR SYSTEM_TIME AS OF '{boundary}' ORDER BY id"))),expected_scores);
    assert_eq!(first_col(exec_set(&engine,&format!("SELECT id FROM history_ft FOR SYSTEM_TIME AS OF '{boundary}' WHERE id=1 AND MATCH(body) AGAINST('alpha')"))),vec!["1"]);
}

#[test]
fn fulltext_payload_settings_are_part_of_the_persisted_index_definition() {
    use crate::storage::fulltext::payload::FtPayload;
    use crate::storage::{IndexKey, KeyPart};
    let dir = tempfile::tempdir_in(crate::util::file::test_temp_dir()).unwrap();
    let engine = open_test_engine(dir.path());
    engine
        .execute("CREATE TABLE payload_ft(a TEXT,b TEXT,FULLTEXT KEY ft(a,b))")
        .unwrap();
    let table = engine.db_for_tests().table("payload_ft").unwrap();
    let mut index = table
        .indexes
        .iter()
        .find(|index| index.is_fulltext())
        .unwrap()
        .clone();
    let values = vec![Value::String("alpha".into()), Value::String("beta".into())];
    for (positions, gap) in [(false, 7), (true, 7), (true, 0)] {
        // Deserialize options so this regression also fails before the fields exist.
        let mut meta = serde_json::to_value(index.fulltext.as_ref().unwrap()).unwrap();
        meta["positions"] = positions.into();
        meta["position_gap"] = gap.into();
        index.fulltext = Some(serde_json::from_value(meta).unwrap());
        let keys = table.fulltext_index_keys(&index, &values).unwrap();
        let IndexKey(parts) = keys
            .iter()
            .find(|key| key.0.first() == Some(&KeyPart::String("beta".into())))
            .unwrap();
        let KeyPart::Bytes(bytes) = &parts[1] else {
            panic!("missing payload")
        };
        let payload = FtPayload::decode(bytes, positions).unwrap();
        assert_eq!(payload.doc_len, 2);
        assert_eq!(
            payload.positions,
            if positions {
                vec![1 + gap.max(1) as u64]
            } else {
                vec![]
            }
        );
    }
}

#[test]
fn fulltext_oversized_terms_reject_before_btree_publication() {
    let dir = tempfile::tempdir_in(crate::util::file::test_temp_dir()).unwrap();
    {
        let engine = open_strict_ft_engine(dir.path());
        engine
            .execute("CREATE TABLE healthy(id INT PRIMARY KEY)")
            .unwrap();
        engine.execute("INSERT INTO healthy VALUES(1)").unwrap();
        engine
            .execute("CREATE TABLE ft_page(id INT PRIMARY KEY, body TEXT, FULLTEXT ft(body) WITH (max_token_size=9000))")
            .unwrap();
        engine
            .execute("CREATE TABLE ft_build(id INT PRIMARY KEY, body TEXT)")
            .unwrap();
        engine
            .execute("INSERT INTO ft_page VALUES(1,'xyz quartz'),(2,'xyz')")
            .unwrap();
        engine
            .execute("INSERT INTO ft_build VALUES(1,REPEAT('x',6000))")
            .unwrap();
        // The normalized term itself is over the limit even with no position data.
        for sql in [
            "INSERT INTO ft_page VALUES(3,REPEAT('x',6000))",
            "UPDATE ft_page SET body=REPEAT('x',6500) WHERE id=2",
            "INSERT INTO ft_page VALUES(3,'xyz quartz'),(4,REPEAT('x',6000))",
            "CREATE FULLTEXT INDEX ft ON ft_build(body) WITH (max_token_size=9000)",
        ] {
            let error = engine.execute(sql).unwrap_err();
            assert_eq!(error.code(), 1118, "{sql}: {error}");
            assert_eq!(
                first_col(exec_set(&engine, "SELECT COUNT(*) FROM healthy")),
                vec!["1"]
            );
            assert_eq!(
                first_col(exec_set(&engine, "SELECT COUNT(*) FROM ft_page")),
                vec!["2"]
            );
        }
        engine.execute("UPDATE healthy SET id=2").unwrap();
    }
    let engine = open_strict_ft_engine(dir.path());
    assert_eq!(
        first_col(exec_set(&engine, "SELECT id FROM healthy")),
        vec!["2"]
    );
    assert_eq!(
        first_col(exec_set(
            &engine,
            "SELECT id FROM ft_page WHERE MATCH(body) AGAINST('xyz') ORDER BY id"
        )),
        vec!["1", "2"]
    );
    assert_eq!(
        first_col(exec_set(&engine, "SELECT OCTET_LENGTH(body) FROM ft_build")),
        vec!["6000"]
    );
}

#[test]
fn fulltext_segmented_positions_build_rollback_reopen() {
    let dir = tempfile::tempdir_in(crate::util::file::test_temp_dir()).unwrap();
    {
        let e = open_strict_ft_engine(dir.path());
        e.execute("CREATE TABLE ft_seg(id INT PRIMARY KEY, body LONGTEXT)")
            .unwrap();
        e.execute("INSERT INTO ft_seg VALUES (1,CONCAT(REPEAT('xyz ',70000),'quartz')),(2,CONCAT(REPEAT('xyz ',16263),'extra quartz'))").unwrap();
        e.execute("CREATE FULLTEXT INDEX ft ON ft_seg(body)")
            .unwrap();
        e.execute("INSERT INTO ft_seg VALUES(3,CONCAT(REPEAT('xyz ',16370),'quartz'))")
            .unwrap();
        let mut s = SessionContext::default();
        for q in [
            "BEGIN",
            "UPDATE ft_seg SET body='abc' WHERE id=1",
            "DELETE FROM ft_seg WHERE id=3",
            "ROLLBACK",
        ] {
            e.execute_with_session(&mut s, q).unwrap();
        }
        let table = e.database().table("ft_seg").unwrap();
        let index = table.indexes.iter().find(|i| i.is_fulltext()).unwrap();
        let physical = e
            .database()
            .fulltext_diagnostic_postings(&table, index)
            .unwrap();
        assert_eq!(physical.iter().filter(|p| p.word == "xyz").count(), 3);
        assert!(physical
            .iter()
            .any(|p| p.word == "xyz" && p.positions.len() == 70000 && p.positions[69999] == 69999));
        e.database().check_fulltext_contents(&table).unwrap();
    }
    let e = open_strict_ft_engine(dir.path());
    for (q, expected) in [
        (r#""xyz quartz""#, vec!["1", "3"]),
        ("xy*", vec!["1", "2", "3"]),
        ("xyz", vec!["1", "2", "3"]),
    ] {
        let sql = format!(
            "SELECT id FROM ft_seg WHERE MATCH(body) AGAINST('{q}' IN BOOLEAN MODE) ORDER BY id"
        );
        assert_eq!(first_col(exec_set(&e, &sql)), expected);
    }
    e.execute("UPDATE ft_seg SET body='abc' WHERE id=1")
        .unwrap();
    e.database()
        .check_fulltext_contents(&e.database().table("ft_seg").unwrap())
        .unwrap();
}

#[test]
fn fulltext_large_count_only_lob_rollback_and_reopen() {
    let dir = tempfile::tempdir_in(crate::util::file::test_temp_dir()).unwrap();
    {
        let engine = open_strict_ft_engine(dir.path());
        engine
            .execute("CREATE TABLE ft_lob(id INT PRIMARY KEY, body LONGTEXT, FULLTEXT ft(body))")
            .unwrap();
        let table = engine.database().table("ft_lob").unwrap();
        let mut index = table
            .indexes
            .iter()
            .find(|index| index.is_fulltext())
            .unwrap()
            .clone();
        index.index_id = 0;
        index.fulltext.as_mut().unwrap().positions = Some(false);
        engine.execute("DROP INDEX ft ON ft_lob").unwrap();
        engine.database().add_index("ft_lob", index).unwrap();
        engine
            .execute("INSERT INTO ft_lob VALUES (1,REPEAT('alpha ',200000))")
            .unwrap();
        let mut session = SessionContext::default();
        for sql in [
            "START TRANSACTION",
            "UPDATE ft_lob SET body=REPEAT('quartz ',200000) WHERE id=1",
            "ROLLBACK",
        ] {
            engine.execute_with_session(&mut session, sql).unwrap();
        }
    }
    let engine = open_strict_ft_engine(dir.path());
    assert_eq!(
        first_col(exec_set(&engine, "SELECT OCTET_LENGTH(body) FROM ft_lob")),
        vec!["1200000"]
    );
    assert_eq!(
        first_col(exec_set(
            &engine,
            "SELECT id FROM ft_lob WHERE MATCH(body) AGAINST('alpha')"
        )),
        vec!["1"]
    );
    assert!(first_col(exec_set(
        &engine,
        "SELECT id FROM ft_lob WHERE MATCH(body) AGAINST('quartz')"
    ))
    .is_empty());
}

#[test]
fn fulltext_positions_cross_u32_in_writes_backfill_and_restart() {
    let dir = tempfile::tempdir_in(crate::util::file::test_temp_dir()).unwrap();
    let engine = open_strict_ft_engine(dir.path());
    for (name, backfill) in [("wide_write", false), ("wide_build", true)] {
        engine
            .execute(&format!(
                "CREATE TABLE {name}(id INT PRIMARY KEY,a TEXT,b TEXT,FULLTEXT KEY ft(a,b))"
            ))
            .unwrap();
        let table = engine.database().table(name).unwrap();
        let mut index = table
            .indexes
            .iter()
            .find(|index| index.is_fulltext())
            .unwrap()
            .clone();
        index.index_id = 0;
        let meta = index.fulltext.as_mut().unwrap();
        meta.position_gap = Some(u32::MAX);
        meta.positions = Some(true);
        engine.execute(&format!("DROP INDEX ft ON {name}")).unwrap();
        if backfill {
            engine
                .execute(&format!("INSERT INTO {name} VALUES(1,'alpha','beta beta')"))
                .unwrap();
        }
        engine.database().add_index(name, index).unwrap();
        if !backfill {
            engine
                .execute(&format!(
                    "INSERT INTO {name} VALUES(1,'alpha','beta delta')"
                ))
                .unwrap();
            engine
                .execute(&format!("UPDATE {name} SET b='beta beta' WHERE id=1"))
                .unwrap();
        }
    }
    drop(engine);
    let engine = open_strict_ft_engine(dir.path());
    for name in ["wide_write", "wide_build"] {
        for (phrase, expected) in [("beta beta", vec!["1"]), ("alpha beta", vec![])] {
            assert_eq!(
                first_col(exec_set(
                    &engine,
                    &format!(
                "SELECT id FROM {name} WHERE MATCH(a,b) AGAINST('\"{phrase}\"' IN BOOLEAN MODE)"
            )
                )),
                expected
            );
        }
        let table = engine.database().table(name).unwrap();
        let index = table
            .indexes
            .iter()
            .find(|index| index.is_fulltext())
            .unwrap();
        let rows = engine
            .database()
            .fulltext_diagnostic_postings(&table, index)
            .unwrap();
        let beta = rows.iter().find(|posting| posting.word == "beta").unwrap();
        assert_eq!(beta.positions, vec![1 << 32, (1 << 32) + 1]);
    }
}

#[test]
fn fulltext_shared_phrase_postings_match_with_and_without_positions_after_restart() {
    let dir = tempfile::tempdir_in(crate::util::file::test_temp_dir()).unwrap();
    {
        let engine = open_strict_ft_engine(dir.path());
        for (name, positions) in [("with_pos", true), ("without_pos", false)] {
            engine.execute(&format!("CREATE TABLE {name}(id INT PRIMARY KEY,title TEXT,body TEXT,FULLTEXT KEY ft(title,body))")).unwrap();
            let table = engine.database().table(name).unwrap();
            let mut index = table
                .indexes
                .iter()
                .find(|index| index.is_fulltext())
                .unwrap()
                .clone();
            index.fulltext.as_mut().unwrap().positions = Some(positions);
            index.fulltext.as_mut().unwrap().position_gap = Some(7);
            index.index_id = 0;
            engine.execute(&format!("DROP INDEX ft ON {name}")).unwrap();
            engine.database().add_index(name, index).unwrap();
            engine.execute(&format!("INSERT INTO {name} VALUES(1,'alpha beta alpha','gamma'),(2,'alpha','beta alpha'),(3,NULL,'beta gamma'),(4,'alpha alpha beta','gamma'),(5,'unrelated',NULL)")).unwrap();
            engine.execute(&format!("ANALYZE TABLE {name}")).unwrap();
        }
    }
    let engine = open_strict_ft_engine(dir.path());
    for query in [
        "\"alpha beta\"",
        "\"alpha alpha beta\"",
        "alp* \"alpha beta\"",
        "\"alpha beta\" alp*",
        "+alpha -\"beta alpha\"",
        "\"alpha beta\" \"beta alpha\"",
        "+\"alpha beta\" +\"beta alpha\"",
    ] {
        let search = format!("MATCH(title,body) AGAINST('{query}' IN BOOLEAN MODE)");
        let get = |table| {
            rows_to_strings(exec_set(
                &engine,
                &format!("SELECT id,{search} FROM {table} ORDER BY id"),
            ))
        };
        assert_eq!(get("with_pos"), get("without_pos"), "{query}");
    }
    for name in ["with_pos", "without_pos"] {
        assert_eq!(first_col(exec_set(&engine,&format!("SELECT id FROM {name} WHERE MATCH(title,body) AGAINST('\"alpha beta\"' IN BOOLEAN MODE) ORDER BY id"))),vec!["1","4"]);
        let meta = engine
            .database()
            .table(name)
            .unwrap()
            .indexes
            .iter()
            .find(|index| index.is_fulltext())
            .unwrap()
            .fulltext
            .clone()
            .unwrap();
        assert_eq!(meta.positions, Some(name == "with_pos"));
        assert_eq!(meta.position_gap, Some(7));
    }
}

#[test]
fn fulltext_vector_order_keeps_match_scores_in_every_scalar_context() {
    let dir = tempfile::tempdir_in(crate::util::file::test_temp_dir()).unwrap();
    let engine = open_test_engine(dir.path());
    engine.execute("CREATE TABLE hybrid_match (id INT PRIMARY KEY, body TEXT, v VECTOR(2) NOT NULL, FULLTEXT KEY ft(body))").unwrap();
    engine.execute("INSERT INTO hybrid_match VALUES (1,'database systems','[0,0]'),(2,'unrelated topic','[1,0]'),(3,'database archive','[2,0]')").unwrap();
    engine
        .execute("CREATE INDEX hv ON hybrid_match(v) USING HNSW")
        .unwrap();
    for hint in ["", "/*+ HNSW_EF(64) */", "/*+ NO_VECTOR_INDEX */"] {
        for (predicate, expected) in [
            ("MATCH(body) AGAINST('database')", vec![1, 3]),
            ("NOT MATCH(body) AGAINST('database')", vec![2]),
            ("MATCH(body) AGAINST('database') OR id=2", vec![1, 2, 3]),
        ] {
            let sql = format!("SELECT {hint} id, MATCH(body) AGAINST('database') AS score FROM hybrid_match WHERE {predicate} ORDER BY L2_DISTANCE(v,TO_VECTOR('[0,0]')) LIMIT 3");
            let result = exec_set(&engine, &sql);
            assert_eq!(
                result
                    .rows
                    .iter()
                    .map(|row| row[0].clone())
                    .collect::<Vec<_>>(),
                expected.into_iter().map(Value::Int).collect::<Vec<_>>(),
                "{sql}"
            );
        }
        let sql = format!("SELECT {hint} id, MATCH(body) AGAINST('database') AS score FROM hybrid_match ORDER BY L2_DISTANCE(v,TO_VECTOR('[0,0]')) LIMIT 3");
        let result = exec_set(&engine, &sql);
        assert_eq!(result.rows.len(), 3, "{sql}");
        assert_eq!(result.rows[1][1], Value::Double(0.0), "{sql}");
    }
}

#[test]
fn fulltext_repairs_certify_partial_updates_prefixes_and_phrases() {
    let dir = tempfile::tempdir_in(crate::util::file::test_temp_dir()).unwrap();
    let engine = open_test_engine(dir.path());
    engine
        .execute("CREATE TABLE ft_versions(id INT PRIMARY KEY,body TEXT,FULLTEXT KEY ft(body))")
        .unwrap();
    engine.execute("INSERT INTO ft_versions VALUES(1,'database systems archive'),(2,'database journal history')").unwrap();
    let mut reader = SessionContext::default();
    engine
        .execute_with_session(
            &mut reader,
            "SET SESSION TRANSACTION ISOLATION LEVEL REPEATABLE READ",
        )
        .unwrap();
    engine.execute_with_session(&mut reader, "BEGIN").unwrap();
    engine
        .execute_with_session(&mut reader, "SELECT body FROM ft_versions ORDER BY id")
        .unwrap();
    // Replacing two equally long tokens preserves the database posting. Its
    // eventual retirement must not attribute its creation to this update.
    engine
        .execute("UPDATE ft_versions SET body='database pending content' WHERE id=1")
        .unwrap();
    let mut writer = SessionContext::default();
    engine.execute_with_session(&mut writer, "BEGIN").unwrap();
    engine
        .execute_with_session(
            &mut writer,
            "UPDATE ft_versions SET body='transient pending content' WHERE id=1",
        )
        .unwrap();
    for predicate in [
        "'database'",
        "'+data*' IN BOOLEAN MODE",
        "'\"database systems\"' IN BOOLEAN MODE",
        "'+systems +archive' IN BOOLEAN MODE",
    ] {
        let sql = format!(
            "SELECT id FROM ft_versions WHERE MATCH(body) AGAINST({predicate}) ORDER BY id"
        );
        let QueryResponse::ResultSet(result) =
            engine.execute_with_session(&mut reader, &sql).unwrap()
        else {
            panic!("expected rows")
        };
        let expected = if predicate.contains("systems") {
            vec![vec![Value::Int(1)]]
        } else {
            vec![vec![Value::Int(1)], vec![Value::Int(2)]]
        };
        assert_eq!(result.rows, expected, "{sql}");
    }
    assert!(exec_set(
        &engine,
        "SELECT id FROM ft_versions WHERE MATCH(body) AGAINST('transient')"
    )
    .rows
    .is_empty());
    engine
        .execute_with_session(&mut writer, "SAVEPOINT middle")
        .unwrap();
    engine
        .execute_with_session(
            &mut writer,
            "UPDATE ft_versions SET body='second hidden words' WHERE id=1",
        )
        .unwrap();
    for action in ["ROLLBACK TO SAVEPOINT middle", "ROLLBACK"] {
        engine.execute_with_session(&mut writer, action).unwrap();
        assert!(exec_set(
            &engine,
            "SELECT id FROM ft_versions WHERE MATCH(body) AGAINST('hidden transient')"
        )
        .rows
        .is_empty());
        let QueryResponse::ResultSet(result) = engine.execute_with_session(&mut reader, "SELECT id FROM ft_versions WHERE MATCH(body) AGAINST('+systems +archive' IN BOOLEAN MODE)").unwrap() else {panic!("expected rows")};
        assert_eq!(result.rows, vec![vec![Value::Int(1)]]);
    }
    engine.execute_with_session(&mut reader, "COMMIT").unwrap();
    assert!(exec_set(
        &engine,
        "SELECT id FROM ft_versions WHERE MATCH(body) AGAINST('systems archive')"
    )
    .rows
    .is_empty());
}

#[test]
fn fulltext_comment_ddl_roundtrip_and_auto_increment_validation() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    let sql = "CREATE TABLE `mysql_struct_test2` (\
        `id` bigint unsigned NOT NULL AUTO_INCREMENT,\
        `char_col` char(3) CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_bin DEFAULT 'ab',\
        FULLTEXT KEY `idx_fulltext` (`char_col`) COMMENT '全文索引'\
        ) ENGINE=InnoDB AUTO_INCREMENT=16 DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_0900_ai_ci";
    let err = engine.execute(sql).unwrap_err();
    assert_eq!(err.code(), 1075, "{}", err.message());
    let valid = sql.replace("FULLTEXT KEY", "PRIMARY KEY (`id`), FULLTEXT KEY");
    engine.execute(&valid).unwrap();
    engine
        .execute("INSERT INTO mysql_struct_test2 () VALUES ()")
        .unwrap();
    let rows = rows_to_strings(exec_set(
        &engine,
        "SELECT id, char_col FROM mysql_struct_test2",
    ));
    assert_eq!(rows, vec![vec!["16".to_string(), "ab".to_string()]]);
    let ddl =
        rows_to_strings(exec_set(&engine, "SHOW CREATE TABLE mysql_struct_test2"))[0][1].clone();
    assert!(ddl.contains("COMMENT '全文索引'"), "{ddl}");
    assert!(ddl.contains("utf8mb4_0900_bin"), "{ddl}");
    engine
        .execute(&ddl.replace("`mysql_struct_test2`", "`fulltext_comment_copy`"))
        .unwrap();
    let indexes = exec_set(&engine, "SHOW INDEX FROM fulltext_comment_copy");
    assert!(indexes
        .rows
        .iter()
        .any(|row| row.contains(&Value::String("全文索引".into()))));
    engine.execute("ALTER TABLE fulltext_comment_copy ADD FULLTEXT KEY ft2 (char_col) COMMENT '第二个索引' WITH PARSER ngram").unwrap();
    let ddl =
        rows_to_strings(exec_set(&engine, "SHOW CREATE TABLE fulltext_comment_copy"))[0][1].clone();
    assert!(ddl.contains("COMMENT '第二个索引'"), "{ddl}");
    engine
        .execute(&ddl.replace("`fulltext_comment_copy`", "`fulltext_comment_copy2`"))
        .unwrap();
}

fn rows_to_strings(rs: ResultSet) -> Vec<Vec<String>> {
    rs.rows
        .into_iter()
        .map(|row| {
            row.into_iter()
                .map(|v| match v {
                    Value::Null => "NULL".to_string(),
                    Value::String(s) => s,
                    other => other.to_display_string(),
                })
                .collect()
        })
        .collect()
}

fn exec_set(engine: &StorageQueryEngine, sql: &str) -> ResultSet {
    let QueryResponse::ResultSet(rs) = engine.execute(sql).unwrap().materialize().unwrap() else {
        panic!("expected result set for {sql}");
    };
    rs
}

/// Column-0 values of a result set, in row order.
fn first_col(rs: ResultSet) -> Vec<String> {
    rows_to_strings(rs)
        .into_iter()
        .map(|mut row| row.remove(0))
        .collect()
}

fn docs_engine(dir: &std::path::Path) -> StorageQueryEngine {
    let engine = open_test_engine(dir);
    engine
        .execute("CREATE TABLE docs (id INT PRIMARY KEY, body TEXT, FULLTEXT KEY ft (body))")
        .unwrap();
    engine
        .execute("INSERT INTO docs VALUES (1, 'database systems database tuning')")
        .unwrap();
    engine
        .execute("INSERT INTO docs VALUES (2, 'database design')")
        .unwrap();
    engine
        .execute("INSERT INTO docs VALUES (3, 'distributed consensus protocols')")
        .unwrap();
    engine
}

#[test]
fn natural_language_match_returns_only_matching_rows() {
    let dir = tempfile::tempdir().unwrap();
    let engine = docs_engine(dir.path());
    // Rows 1 and 2 contain "database"; row 3 does not.
    let rs = exec_set(
        &engine,
        "SELECT id FROM docs WHERE MATCH(body) AGAINST('database') ORDER BY id",
    );
    assert_eq!(first_col(rs), vec!["1".to_string(), "2".to_string()]);
}

#[test]
fn fulltext_boolean_contexts_and_multiple_match_fingerprints_are_exact() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    engine
        .execute(
            "CREATE TABLE ft_ctx (id INT PRIMARY KEY, body TEXT, title TEXT, tag VARCHAR(16), \
             FULLTEXT KEY ft_body(body), FULLTEXT KEY ft_title(title))",
        )
        .unwrap();
    engine
        .execute(
            "INSERT INTO ft_ctx VALUES \
             (1,'database internals','storage guide','no'),\
             (2,'other topic','database guide','keep'),\
             (3,'database tuning','other title','no'),\
             (4,'unrelated words','misc notes','keep')",
        )
        .unwrap();

    assert_eq!(
        first_col(exec_set(
            &engine,
            "SELECT id FROM ft_ctx WHERE MATCH(body) AGAINST('database') \
             OR tag='keep' ORDER BY id"
        )),
        vec!["1", "2", "3", "4"]
    );
    assert_eq!(
        first_col(exec_set(
            &engine,
            "SELECT id FROM ft_ctx WHERE MATCH(body) AGAINST('database') = 0 ORDER BY id"
        )),
        vec!["2", "4"]
    );
    assert_eq!(
        first_col(exec_set(
            &engine,
            "SELECT id FROM ft_ctx WHERE NOT MATCH(body) AGAINST('database') ORDER BY id"
        )),
        vec!["2", "4"]
    );
    assert_eq!(
        first_col(exec_set(
            &engine,
            "SELECT id FROM ft_ctx WHERE MATCH(body) AGAINST('database') \
             AND MATCH(title) AGAINST('guide') ORDER BY id"
        )),
        vec!["1"]
    );
    assert_eq!(
        first_col(exec_set(
            &engine,
            "SELECT id FROM ft_ctx WHERE MATCH(body) AGAINST('database') \
             OR MATCH(title) AGAINST('guide') ORDER BY id"
        )),
        vec!["1", "2", "3"]
    );

    let projected = rows_to_strings(exec_set(
        &engine,
        "SELECT id, MATCH(body) AGAINST('database') AS b, \
         MATCH(title) AGAINST('guide') AS t FROM ft_ctx ORDER BY id",
    ));
    assert_eq!(projected.len(), 4);
    assert!(projected[0][1].parse::<f64>().unwrap() > 0.0);
    assert!(projected[0][2].parse::<f64>().unwrap() > 0.0);
    assert_eq!(projected[3][1].parse::<f64>().unwrap(), 0.0);
    assert_eq!(projected[3][2].parse::<f64>().unwrap(), 0.0);

    assert_eq!(
        first_col(exec_set(
            &engine,
            "SELECT id FROM ft_ctx WHERE MATCH(body) AGAINST('database') AND id=1",
        )),
        vec!["1"]
    );
    let base_explain = rows_to_strings(exec_set(
        &engine,
        "EXPLAIN FORMAT=TREE SELECT id FROM ft_ctx \
         WHERE MATCH(body) AGAINST('database') AND id=1",
    ))
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" ");
    assert!(
        base_explain.contains("FULLTEXT + B-tree candidates"),
        "ordinary selective conjunct should contribute candidates: {base_explain}"
    );
}

#[test]
fn prepared_against_parameter_is_bound_per_execute() {
    use crate::engine::api::QueryEngine;

    let dir = tempfile::tempdir().unwrap();
    let engine = docs_engine(dir.path());
    let mut session = SessionContext::default();
    let sql = "SELECT id FROM docs WHERE MATCH(body) AGAINST(?) ORDER BY id";
    let planned = engine.prepare_cached(&mut session, sql, 1).unwrap();
    for (query, expected) in [
        ("database", vec!["1", "2"]),
        ("consensus", vec!["3"]),
        ("missing", vec![]),
    ] {
        let result =
            crate::engine::params::with_params(vec![Value::String(query.to_string())], || {
                engine
                    .execute_prepared_statement(&mut session, sql, (*planned).clone())
                    .expect("prepared MATCH")
            })
            .unwrap();
        let QueryResponse::ResultSet(result) = result.materialize().unwrap() else {
            panic!("expected result set")
        };
        assert_eq!(first_col(result), expected, "query={query}");
    }
}

#[test]
fn analyze_collects_fulltext_document_and_token_df_stats() {
    let dir = tempfile::tempdir().unwrap();
    let engine = docs_engine(dir.path());
    engine.execute("ANALYZE TABLE docs").unwrap();
    let table = engine.db_for_tests().table("docs").unwrap();
    let stats = table
        .stats
        .indexes
        .get("ft")
        .and_then(|stats| stats.fulltext.as_ref())
        .expect("FULLTEXT stats after ANALYZE");
    assert_eq!(stats.doc_count, 3);
    assert!(stats.avg_token_count > 0.0);
    assert_eq!(
        stats
            .token_df_top
            .iter()
            .find(|entry| entry.token == "database")
            .map(|entry| entry.document_count),
        Some(2)
    );
}

#[test]
fn natural_language_ranks_higher_term_frequency_first() {
    let dir = tempfile::tempdir().unwrap();
    let engine = docs_engine(dir.path());
    // Both rows match "database"; row 1 has it twice → higher BM25 score.
    let rs = exec_set(
        &engine,
        "SELECT id FROM docs WHERE MATCH(body) AGAINST('database') \
         ORDER BY MATCH(body) AGAINST('database') DESC",
    );
    assert_eq!(first_col(rs), vec!["1".to_string(), "2".to_string()]);
}

#[test]
fn natural_language_rarer_term_lifts_rank() {
    let dir = tempfile::tempdir().unwrap();
    let engine = docs_engine(dir.path());
    // Row 2 matches both "database" and the rarer "design"; row 1 only
    // "database". Matching the rarer term should rank row 2 first.
    let rs = exec_set(
        &engine,
        "SELECT id FROM docs WHERE MATCH(body) AGAINST('database design') \
         ORDER BY MATCH(body) AGAINST('database design') DESC",
    );
    assert_eq!(first_col(rs), vec!["2".to_string(), "1".to_string()]);
}

#[test]
fn order_by_relevance_alias_matches_raw_expr() {
    let dir = tempfile::tempdir().unwrap();
    let engine = docs_engine(dir.path());
    // Blueprint smoke shape: relevance aliased in SELECT, ORDER BY the alias.
    let rs = exec_set(
        &engine,
        "SELECT id, MATCH(body) AGAINST('database design') AS score FROM docs \
         WHERE MATCH(body) AGAINST('database design') ORDER BY score DESC",
    );
    assert_eq!(first_col(rs), vec!["2".to_string(), "1".to_string()]);
}

#[test]
fn select_relevance_score_is_positive_for_matches() {
    let dir = tempfile::tempdir().unwrap();
    let engine = docs_engine(dir.path());
    let rs = exec_set(
        &engine,
        "SELECT id, MATCH(body) AGAINST('database') AS score FROM docs \
         WHERE MATCH(body) AGAINST('database') ORDER BY id",
    );
    let rows = rows_to_strings(rs);
    assert_eq!(rows.len(), 2);
    for row in &rows {
        let score: f64 = row[1].parse().unwrap();
        assert!(score > 0.0, "expected positive relevance, got {}", row[1]);
    }
}

#[test]
fn match_is_case_insensitive() {
    let dir = tempfile::tempdir().unwrap();
    let engine = docs_engine(dir.path());
    // Upper-case query must still match lower-cased indexed tokens.
    let rs = exec_set(
        &engine,
        "SELECT id FROM docs WHERE MATCH(body) AGAINST('DATABASE') ORDER BY id",
    );
    assert_eq!(first_col(rs), vec!["1".to_string(), "2".to_string()]);
}

#[test]
fn match_no_corpus_hit_returns_empty() {
    let dir = tempfile::tempdir().unwrap();
    let engine = docs_engine(dir.path());
    let rs = exec_set(
        &engine,
        "SELECT id FROM docs WHERE MATCH(body) AGAINST('nonexistentword')",
    );
    assert!(first_col(rs).is_empty());
}

#[test]
fn match_without_fulltext_index_errors_1191() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    engine
        .execute("CREATE TABLE plain (id INT PRIMARY KEY, body TEXT)")
        .unwrap();
    engine
        .execute("INSERT INTO plain VALUES (1, 'hello world')")
        .unwrap();
    let err = engine
        .execute("SELECT id FROM plain WHERE MATCH(body) AGAINST('hello')")
        .unwrap_err();
    assert_eq!(err.code(), 1191, "expected MySQL error 1191, got {err:?}");
}

#[test]
fn select_star_excludes_relevance_pseudo_column() {
    let dir = tempfile::tempdir().unwrap();
    let engine = docs_engine(dir.path());
    let rs = exec_set(
        &engine,
        "SELECT * FROM docs WHERE MATCH(body) AGAINST('database') ORDER BY id",
    );
    // Only the two declared columns (id, body) — no hidden score column.
    assert_eq!(rs.columns.len(), 2, "columns: {:?}", rs.columns);
    for col in &rs.columns {
        assert!(
            !col.name.starts_with("__ft_score_"),
            "score pseudo-column leaked into SELECT *: {}",
            col.name
        );
    }
    let rows = rows_to_strings(rs);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].len(), 2);
}

#[test]
fn explain_shows_fulltext_scan() {
    let dir = tempfile::tempdir().unwrap();
    let engine = docs_engine(dir.path());
    let rs = exec_set(
        &engine,
        "EXPLAIN SELECT id FROM docs WHERE MATCH(body) AGAINST('database')",
    );
    let dump = rows_to_strings(rs)
        .into_iter()
        .map(|r| r.join(" | "))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        dump.contains("fulltext"),
        "EXPLAIN should report a fulltext access type, got:\n{dump}"
    );
}

#[test]
fn ngram_chinese_natural_language_matches() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    engine
        .execute(
            "CREATE TABLE zh (id INT PRIMARY KEY, body TEXT, \
             FULLTEXT KEY ft (body) WITH PARSER ngram)",
        )
        .unwrap();
    engine
        .execute("INSERT INTO zh VALUES (1, '数据库全文检索')")
        .unwrap();
    engine
        .execute("INSERT INTO zh VALUES (2, '全文索引很快')")
        .unwrap();
    engine
        .execute("INSERT INTO zh VALUES (3, '分布式系统')")
        .unwrap();
    // Both rows 1 and 2 contain the full-text two-character ngram; row 3 does not.
    let rs = exec_set(
        &engine,
        "SELECT id FROM zh WHERE MATCH(body) AGAINST('全文') ORDER BY id",
    );
    assert_eq!(first_col(rs), vec!["1".to_string(), "2".to_string()]);
}

#[test]
fn ngram_fulltext_safely_prefilters_unanchored_like() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    engine
        .execute(
            "CREATE TABLE like_ngram (id INT PRIMARY KEY, \
             body VARCHAR(128) COLLATE utf8mb4_bin, \
             FULLTEXT KEY ft_body(body) WITH PARSER ngram)",
        )
        .unwrap();
    engine
        .execute(
            "INSERT INTO like_ngram VALUES \
             (1,'高性能中文数据库'),(2,'中文全文检索'),(3,'分布式系统'),\
             (4,'prefix foo suffix'),(5,'FOO only'),(6,'literal ab_cd 中文'),\
             (7,'中文 data 系统')",
        )
        .unwrap();

    let accelerated = exec_set(
        &engine,
        "SELECT id FROM like_ngram WHERE body LIKE '%中文%' ORDER BY id",
    );
    assert_eq!(first_col(accelerated), vec!["1", "2", "6", "7"]);
    assert_eq!(
        first_col(exec_set(
            &engine,
            "SELECT id FROM like_ngram WHERE body LIKE '%中文%系统%' ORDER BY id",
        )),
        vec!["7"],
        "grams from separate literal segments may be intersected but never crossed"
    );
    assert_eq!(
        first_col(exec_set(
            &engine,
            "SELECT id FROM like_ngram WHERE body LIKE '%foo%' ORDER BY id",
        )),
        vec!["4"],
        "binary collation keeps LIKE case-sensitive"
    );
    assert_eq!(
        first_col(exec_set(
            &engine,
            "SELECT id FROM like_ngram WHERE body LIKE '%ab!_cd%' ESCAPE '!' ORDER BY id",
        )),
        vec!["6"],
        "escaped wildcard is literal and short-token fallback stays exact"
    );
    let explain = rows_to_strings(exec_set(
        &engine,
        "EXPLAIN SELECT id FROM like_ngram WHERE body LIKE '%中文%'",
    ))
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" ");
    assert!(
        explain.contains("LIKE ngram prefilter"),
        "expected ngram LIKE access, got {explain}"
    );

    // The convenience `engine.execute()` creates a fresh session per call;
    // keep one session here so the SESSION optimizer switch is observable by
    // both execution and the following EXPLAIN.
    let mut session = SessionContext::default();
    engine
        .execute_with_session(
            &mut session,
            "SET optimizer_switch='like_ngram_prefilter=off'",
        )
        .unwrap();
    let QueryResponse::ResultSet(oracle) = engine
        .execute_with_session(
            &mut session,
            "SELECT id FROM like_ngram WHERE body LIKE '%中文%' ORDER BY id",
        )
        .unwrap()
    else {
        panic!("expected result set");
    };
    assert_eq!(first_col(oracle), vec!["1", "2", "6", "7"]);
    let QueryResponse::ResultSet(disabled) = engine
        .execute_with_session(
            &mut session,
            "EXPLAIN SELECT id FROM like_ngram WHERE body LIKE '%中文%'",
        )
        .unwrap()
    else {
        panic!("expected EXPLAIN result set");
    };
    let disabled = rows_to_strings(disabled)
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        !disabled.contains("LIKE ngram prefilter"),
        "disabled switch must replan without ngram: {disabled}"
    );
}

#[test]
fn prepared_ngram_like_reclassifies_tokens_and_safely_falls_back() {
    use crate::engine::api::QueryEngine;

    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    engine
        .execute(
            "CREATE TABLE like_ngram_ps (id INT PRIMARY KEY, \
             body VARCHAR(128) COLLATE utf8mb4_bin, \
             FULLTEXT KEY ft_body(body) WITH PARSER ngram)",
        )
        .unwrap();
    engine
        .execute(
            "INSERT INTO like_ngram_ps VALUES \
             (1,'分布式中文数据库'),(2,'中文全文索引'),(3,'分布式系统'),(4,'other')",
        )
        .unwrap();
    let mut session = SessionContext::default();
    let sql = "SELECT id FROM like_ngram_ps WHERE body LIKE ? ORDER BY id";
    let planned = engine.prepare_cached(&mut session, sql, 1).unwrap();
    for (pattern, expected) in [
        ("%中文%", vec!["1", "2"]),
        ("%系统%", vec!["3"]),
        // Shorter than the configured gram: no posting may be used, so the
        // runtime template must fall back to a complete residual scan.
        ("%中%", vec!["1", "2"]),
        ("中文%", vec!["2"]),
    ] {
        let response =
            crate::engine::params::with_params(vec![Value::String(pattern.to_string())], || {
                engine
                    .execute_prepared_statement(&mut session, sql, (*planned).clone())
                    .expect("prepared ngram LIKE")
            })
            .unwrap();
        let QueryResponse::ResultSet(result) = response.materialize().unwrap() else {
            panic!("expected result set");
        };
        assert_eq!(first_col(result), expected, "pattern={pattern}");
    }
}

#[test]
fn accent_insensitive_latin_ngram_like_falls_back_without_false_negatives() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    engine
        .execute(
            "CREATE TABLE like_ai (id INT PRIMARY KEY, \
             body VARCHAR(128) COLLATE utf8mb4_0900_ai_ci, \
             FULLTEXT KEY ft_body(body) WITH PARSER ngram)",
        )
        .unwrap();
    engine
        .execute("INSERT INTO like_ai VALUES (1,'café foo'),(2,'CAFE FOO'),(3,'other')")
        .unwrap();
    assert_eq!(
        first_col(exec_set(
            &engine,
            "SELECT id FROM like_ai WHERE body LIKE '%cafe%' ORDER BY id"
        )),
        vec!["1", "2"]
    );
    let explain = rows_to_strings(exec_set(
        &engine,
        "EXPLAIN SELECT id FROM like_ai WHERE body LIKE '%cafe%'",
    ))
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" ");
    assert!(
        !explain.contains("LIKE ngram prefilter"),
        "AI Latin grams are not representation-safe: {explain}"
    );
}

#[test]
fn show_create_table_renders_fulltext_key() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    engine
        .execute(
            "CREATE TABLE docs (id INT PRIMARY KEY, body TEXT, title TEXT, \
             FULLTEXT KEY ft (body), FULLTEXT KEY ftz (title) WITH PARSER ngram)",
        )
        .unwrap();
    let rs = exec_set(&engine, "SHOW CREATE TABLE docs");
    let ddl = rows_to_strings(rs)[0][1].clone();
    assert!(
        ddl.contains("FULLTEXT KEY `ft` (`body`)"),
        "missing default FULLTEXT key, got:\n{ddl}"
    );
    assert!(
        ddl.contains("FULLTEXT KEY `ftz` (`title`) WITH PARSER `ngram`"),
        "missing ngram FULLTEXT key, got:\n{ddl}"
    );
    // The default-parser key must not gain a spurious WITH PARSER clause.
    assert!(
        !ddl.contains("(`body`) WITH PARSER"),
        "default key should not emit WITH PARSER, got:\n{ddl}"
    );
}

#[test]
fn update_maintains_inverted_index() {
    let dir = tempfile::tempdir().unwrap();
    let engine = docs_engine(dir.path());
    // Row 1 starts as 'database systems database tuning'. Replace it so the
    // old tokens disappear and a new token appears.
    engine
        .execute("UPDATE docs SET body = 'kubernetes orchestration' WHERE id = 1")
        .unwrap();
    // 'database' must no longer match row 1 (only row 2 retains it).
    let rs = exec_set(
        &engine,
        "SELECT id FROM docs WHERE MATCH(body) AGAINST('database') ORDER BY id",
    );
    assert_eq!(first_col(rs), vec!["2".to_string()]);
    // The freshly-inserted token must now match row 1.
    let rs = exec_set(
        &engine,
        "SELECT id FROM docs WHERE MATCH(body) AGAINST('kubernetes')",
    );
    assert_eq!(first_col(rs), vec!["1".to_string()]);
}

#[test]
fn standalone_create_fulltext_index_ngram_matches_and_persists() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    engine
        .execute("CREATE TABLE zh (id INT PRIMARY KEY, body TEXT)")
        .unwrap();
    // The standalone DDL must persist the ngram tokenizer, same as the
    // inline FULLTEXT KEY / ALTER TABLE ADD FULLTEXT paths.
    engine
        .execute("CREATE FULLTEXT INDEX ft ON zh (body) WITH PARSER ngram")
        .unwrap();
    engine
        .execute("INSERT INTO zh VALUES (1, '数据库全文检索')")
        .unwrap();
    engine
        .execute("INSERT INTO zh VALUES (2, '全文索引很快')")
        .unwrap();
    engine
        .execute("INSERT INTO zh VALUES (3, '分布式系统')")
        .unwrap();
    // The full-text two-character ngram matches rows 1 and 2, but not row 3; only the ngram
    // tokenizer splits CJK this way; the default tokenizer would not match.
    let rs = exec_set(
        &engine,
        "SELECT id FROM zh WHERE MATCH(body) AGAINST('全文') ORDER BY id",
    );
    assert_eq!(first_col(rs), vec!["1".to_string(), "2".to_string()]);
    // SHOW CREATE TABLE must render the parser so the DDL round-trips.
    let rs = exec_set(&engine, "SHOW CREATE TABLE zh");
    let ddl = rows_to_strings(rs)[0][1].clone();
    assert!(
        ddl.contains("FULLTEXT KEY `ft` (`body`) WITH PARSER `ngram`"),
        "missing ngram FULLTEXT key, got:\n{ddl}"
    );
}

#[test]
fn standalone_create_fulltext_index_default_parser_omits_with_parser() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    engine
        .execute("CREATE TABLE docs (id INT PRIMARY KEY, body TEXT)")
        .unwrap();
    engine
        .execute("CREATE FULLTEXT INDEX ft ON docs (body)")
        .unwrap();
    engine
        .execute("INSERT INTO docs VALUES (1, 'database systems')")
        .unwrap();
    engine
        .execute("INSERT INTO docs VALUES (2, 'distributed consensus')")
        .unwrap();
    let rs = exec_set(
        &engine,
        "SELECT id FROM docs WHERE MATCH(body) AGAINST('database')",
    );
    assert_eq!(first_col(rs), vec!["1".to_string()]);
    // A default-parser FULLTEXT index must not gain a spurious WITH PARSER.
    let rs = exec_set(&engine, "SHOW CREATE TABLE docs");
    let ddl = rows_to_strings(rs)[0][1].clone();
    assert!(
        ddl.contains("FULLTEXT KEY `ft` (`body`)"),
        "missing FULLTEXT key, got:\n{ddl}"
    );
    assert!(
        !ddl.contains("WITH PARSER"),
        "default-parser key should not emit WITH PARSER, got:\n{ddl}"
    );
}

#[test]
fn standalone_create_fulltext_index_ngram_survives_restart() {
    // The `WITH PARSER ngram` choice picked via standalone CREATE FULLTEXT
    // INDEX must persist through the data dictionary, just like the inline
    // path (see `ngram_parser_survives_restart`).
    let dir = tempfile::tempdir().unwrap();
    {
        let engine = open_strict_test_engine(dir.path());
        engine
            .execute("CREATE TABLE zh (id INT PRIMARY KEY, body TEXT)")
            .unwrap();
        engine
            .execute("CREATE FULLTEXT INDEX ft ON zh (body) WITH PARSER ngram")
            .unwrap();
        engine
            .execute("INSERT INTO zh VALUES (1, '数据库全文检索')")
            .unwrap();
        engine
            .execute("INSERT INTO zh VALUES (2, '分布式系统')")
            .unwrap();
    }
    // Reopen: catalog is rebuilt from the dictionary heaps.
    let engine = open_strict_test_engine(dir.path());
    let QueryResponse::ResultSet(rs) = engine
        .execute("SELECT id FROM zh WHERE MATCH(body) AGAINST('全文')")
        .unwrap()
    else {
        panic!("expected result set");
    };
    assert_eq!(first_col(rs), vec!["1".to_string()]);
}

#[test]
fn ngram_parser_survives_restart() {
    // The `WITH PARSER ngram` choice must persist through the data
    // dictionary, otherwise a CJK index silently reverts to the default
    // tokenizer on reopen and stops matching.
    let dir = tempfile::tempdir().unwrap();
    {
        let engine = open_strict_test_engine(dir.path());
        engine
            .execute(
                "CREATE TABLE zh (id INT PRIMARY KEY, body TEXT, \
                 FULLTEXT KEY ft (body) WITH PARSER ngram)",
            )
            .unwrap();
        engine
            .execute("INSERT INTO zh VALUES (1, '数据库全文检索')")
            .unwrap();
        engine
            .execute("INSERT INTO zh VALUES (2, '分布式系统')")
            .unwrap();
    }
    // Reopen: catalog is rebuilt from the dictionary heaps.
    let engine = open_strict_test_engine(dir.path());
    let QueryResponse::ResultSet(rs) = engine
        .execute("SELECT id FROM zh WHERE MATCH(body) AGAINST('全文')")
        .unwrap()
    else {
        panic!("expected result set");
    };
    assert_eq!(first_col(rs), vec!["1".to_string()]);
}

#[test]
fn boolean_must_and_must_not() {
    let dir = tempfile::tempdir().unwrap();
    let engine = docs_engine(dir.path());
    // Row 1 'database systems database tuning' has database, not design.
    // Row 2 'database design' has both → excluded by -design.
    let rs = exec_set(
        &engine,
        "SELECT id FROM docs WHERE MATCH(body) AGAINST('+database -design' IN BOOLEAN MODE)",
    );
    assert_eq!(first_col(rs), vec!["1".to_string()]);
}

#[test]
fn boolean_phrase_requires_adjacency() {
    let dir = tempfile::tempdir().unwrap();
    let engine = docs_engine(dir.path());
    // Only row 2 has the tokens "database" and "design" adjacent and in
    // order; row 1 has both tokens but not adjacent.
    let rs = exec_set(
        &engine,
        "SELECT id FROM docs WHERE MATCH(body) AGAINST('\"database design\"' IN BOOLEAN MODE)",
    );
    assert_eq!(first_col(rs), vec!["2".to_string()]);
}

#[test]
fn boolean_prefix_wildcard() {
    let dir = tempfile::tempdir().unwrap();
    let engine = docs_engine(dir.path());
    // "data*" matches the indexed token "database" (rows 1 and 2).
    let rs = exec_set(
        &engine,
        "SELECT id FROM docs WHERE MATCH(body) AGAINST('data*' IN BOOLEAN MODE) ORDER BY id",
    );
    assert_eq!(first_col(rs), vec!["1".to_string(), "2".to_string()]);
}

#[test]
fn fulltext_prefix_limit_deduplicates_expansions_and_rebinds_queries() {
    use crate::engine::api::QueryEngine;

    let dir = tempfile::tempdir_in(crate::util::file::test_temp_dir()).unwrap();
    let engine = open_test_engine(dir.path());
    engine.execute("CREATE TABLE prefix_pull(id INT PRIMARY KEY,body TEXT,amount DECIMAL(12,2),FULLTEXT KEY ft(body))").unwrap();
    let values = (0..677)
        .map(|id| {
            let body = match id % 7 {
                0 => "NULL",
                1 => "'unrelated zulu'",
                2 => "'ÁLPHA alphabet alpine'",
                _ => "'alpha alphanumeric alpine alpha'",
            };
            format!("({id},{body},{id}.25)")
        })
        .collect::<Vec<_>>()
        .join(",");
    engine
        .execute(&format!("INSERT INTO prefix_pull VALUES {values}"))
        .unwrap();
    let expected = (0..677)
        .filter(|id| id % 7 >= 2)
        .map(|id| id.to_string())
        .collect::<std::collections::BTreeSet<_>>();
    for query in ["alp*", "+alp*"] {
        let base = format!("SELECT id,amount FROM prefix_pull WHERE MATCH(body) AGAINST('{query}' IN BOOLEAN MODE)");
        let complete = exec_set(&engine, &format!("{base} LIMIT 10000"));
        let ids = complete
            .rows
            .iter()
            .map(|row| row[0].to_display_string())
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(ids, expected);
        assert_eq!(
            complete.rows.len(),
            expected.len(),
            "one row per document across expanded terms"
        );
        for (offset, limit) in [(0, 1), (17, 20), (251, 31), (1000, 5)] {
            let result = exec_set(&engine, &format!("{base} LIMIT {limit} OFFSET {offset}"));
            assert_eq!(
                result.rows,
                complete
                    .rows
                    .iter()
                    .skip(offset)
                    .take(limit)
                    .cloned()
                    .collect::<Vec<_>>()
            );
        }
    }
    let sql = "SELECT id FROM prefix_pull WHERE MATCH(body) AGAINST(? IN BOOLEAN MODE) LIMIT ?";
    let mut session = SessionContext::default();
    let planned = engine.prepare_cached(&mut session, sql, 2).unwrap();
    for (query, limit, count) in [
        ("alp*", 1, 1),
        ("alp*", 600, expected.len()),
        ("missing*", 20, 0),
        ("+alp* -alpine", 600, 0),
        ("alp*", 20, 20),
    ] {
        let result = crate::engine::params::with_params(
            vec![Value::String(query.into()), Value::Int(limit)],
            || {
                engine
                    .execute_prepared_statement(&mut session, sql, (*planned).clone())
                    .unwrap()
                    .and_then(QueryResponse::materialize)
            },
        )
        .unwrap();
        let QueryResponse::ResultSet(result) = result else {
            panic!("expected rows")
        };
        assert_eq!(result.rows.len(), count, "query={query} limit={limit}");
    }
}

#[test]
fn fulltext_prefix_limit_preserves_snapshot_and_rollback_visibility() {
    let dir = tempfile::tempdir_in(crate::util::file::test_temp_dir()).unwrap();
    let engine = open_test_engine(dir.path());
    engine
        .execute("CREATE TABLE prefix_versions(id INT PRIMARY KEY,body TEXT,FULLTEXT KEY ft(body))")
        .unwrap();
    engine.execute("INSERT INTO prefix_versions VALUES(1,'alpha alphabet alpine'),(2,'alphabet alpha'),(3,'other words')").unwrap();
    let query = "SELECT id FROM prefix_versions WHERE MATCH(body) AGAINST('alp*' IN BOOLEAN MODE) LIMIT 100";
    let ids = |session: &mut SessionContext| {
        let QueryResponse::ResultSet(rows) = engine
            .execute_with_session(session, query)
            .unwrap()
            .materialize()
            .unwrap()
        else {
            panic!("expected rows")
        };
        let mut ids = first_col(rows);
        ids.sort();
        ids
    };
    let mut reader = SessionContext::default();
    engine
        .execute_with_session(
            &mut reader,
            "SET SESSION TRANSACTION ISOLATION LEVEL REPEATABLE READ",
        )
        .unwrap();
    engine.execute_with_session(&mut reader, "BEGIN").unwrap();
    assert_eq!(ids(&mut reader), ["1", "2"]);
    engine
        .execute("UPDATE prefix_versions SET body='other words' WHERE id=1")
        .unwrap();
    let mut writer = SessionContext::default();
    engine.execute_with_session(&mut writer, "BEGIN").unwrap();
    engine
        .execute_with_session(
            &mut writer,
            "UPDATE prefix_versions SET body='alpha alphabet alpine alpha' WHERE id=2",
        )
        .unwrap();
    engine
        .execute_with_session(
            &mut writer,
            "UPDATE prefix_versions SET body='alpine alpha' WHERE id=3",
        )
        .unwrap();
    assert_eq!(ids(&mut reader), ["1", "2"]);
    assert_eq!(ids(&mut SessionContext::default()), ["2"]);
    assert_eq!(ids(&mut writer), ["2", "3"]);
    engine
        .execute_with_session(&mut writer, "ROLLBACK")
        .unwrap();
    assert_eq!(ids(&mut reader), ["1", "2"]);
    assert_eq!(ids(&mut SessionContext::default()), ["2"]);
    engine.execute_with_session(&mut reader, "COMMIT").unwrap();
    assert_eq!(ids(&mut reader), ["2"]);
}

#[test]
fn boolean_must_not_alone_is_empty() {
    let dir = tempfile::tempdir().unwrap();
    let engine = docs_engine(dir.path());
    // A query with only a negative term and no positives matches nothing
    // (MySQL semantics): no Must/Should set to subtract from.
    let rs = exec_set(
        &engine,
        "SELECT id FROM docs WHERE MATCH(body) AGAINST('-database' IN BOOLEAN MODE)",
    );
    assert!(first_col(rs).is_empty());
}

#[test]
fn boolean_ngram_chinese() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    engine
        .execute(
            "CREATE TABLE zh (id INT PRIMARY KEY, body TEXT, \
             FULLTEXT KEY ft (body) WITH PARSER ngram)",
        )
        .unwrap();
    engine
        .execute("INSERT INTO zh VALUES (1, '数据库全文检索')")
        .unwrap();
    engine
        .execute("INSERT INTO zh VALUES (2, '全文索引很快')")
        .unwrap();
    engine
        .execute("INSERT INTO zh VALUES (3, '分布式系统')")
        .unwrap();
    // The required positive full-text ngram appears in rows 1 and 2.
    let rs = exec_set(
        &engine,
        "SELECT id FROM zh WHERE MATCH(body) AGAINST('+全文' IN BOOLEAN MODE) ORDER BY id",
    );
    assert_eq!(first_col(rs), vec!["1".to_string(), "2".to_string()]);
    // Require the full-text ngram and exclude the index ngram from row 2; only row 1 matches.
    let rs = exec_set(
        &engine,
        "SELECT id FROM zh WHERE MATCH(body) AGAINST('+全文 -索引' IN BOOLEAN MODE)",
    );
    assert_eq!(first_col(rs), vec!["1".to_string()]);
}

#[test]
fn phrase_does_not_match_across_columns() {
    // Posting positions carry an inter-column gap, so a phrase cannot match
    // tokens that straddle two indexed columns. Row 1 splits "alpha"/"beta"
    // across (title, body); row 2 has them adjacent within `title`.
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    engine
        .execute(
            "CREATE TABLE t (id INT PRIMARY KEY, title TEXT, body TEXT, \
             FULLTEXT KEY ft (title, body))",
        )
        .unwrap();
    engine
        .execute("INSERT INTO t VALUES (1, 'alpha', 'beta gamma')")
        .unwrap();
    engine
        .execute("INSERT INTO t VALUES (2, 'alpha beta', 'gamma')")
        .unwrap();
    // Phrase "alpha beta": only row 2 has them adjacent in one column.
    let rs = exec_set(
        &engine,
        "SELECT id FROM t WHERE MATCH(title, body) AGAINST('\"alpha beta\"' IN BOOLEAN MODE) \
         ORDER BY id",
    );
    assert_eq!(first_col(rs), vec!["2".to_string()]);
    // Both terms present (no adjacency) → both rows, across columns.
    let rs = exec_set(
        &engine,
        "SELECT id FROM t WHERE MATCH(title, body) AGAINST('+alpha +beta' IN BOOLEAN MODE) \
         ORDER BY id",
    );
    assert_eq!(first_col(rs), vec!["1".to_string(), "2".to_string()]);
}

#[test]
fn phrase_with_repeated_tokens_uses_positions() {
    // Repeated tokens exercise the persisted-position phrase match: "bar foo"
    // is adjacent in both rows; "baz foo" is adjacent in neither.
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    engine
        .execute("CREATE TABLE p (id INT PRIMARY KEY, body TEXT, FULLTEXT KEY ft (body))")
        .unwrap();
    engine
        .execute("INSERT INTO p VALUES (1, 'foo bar foo bar baz')")
        .unwrap();
    engine
        .execute("INSERT INTO p VALUES (2, 'baz bar foo')")
        .unwrap();
    let rs = exec_set(
        &engine,
        "SELECT id FROM p WHERE MATCH(body) AGAINST('\"bar foo\"' IN BOOLEAN MODE) ORDER BY id",
    );
    assert_eq!(first_col(rs), vec!["1".to_string(), "2".to_string()]);
    let rs = exec_set(
        &engine,
        "SELECT id FROM p WHERE MATCH(body) AGAINST('\"baz foo\"' IN BOOLEAN MODE)",
    );
    assert!(first_col(rs).is_empty());
}

/// Strict-durability engine so index backfill exercises the on-disk
/// (production) build path rather than the Memory-mode rebuild.
fn open_strict_ft_engine(dir: &std::path::Path) -> StorageQueryEngine {
    StorageQueryEngine::open_with_storage_config(
        dir,
        StorageConfig {
            durability: crate::storage::DurabilityMode::Strict,
            checkpoint_interval: std::time::Duration::from_millis(60_000),
            checkpoint_wal_bytes: 64 * 1024 * 1024,
            lock_wait: std::time::Duration::from_millis(1_000),
            group_commit_window: std::time::Duration::from_micros(0),
            wal_segment_bytes: 64 * 1024 * 1024,
            buffer_pool_pages: 512,
            buffer_pool_io_threads: 1,
            buffer_pool_prefetch_pages: 0,
            undo_retention: std::time::Duration::from_millis(60_000),
            heap_update_reserve_bytes: 2048,
            startup_validation: crate::storage::StartupValidationMode::Off,
            startup_validate_indexes: false,
        },
    )
    .unwrap()
}

/// Regression for S6 (alter-table-review-2026-07): `ALTER TABLE … ADD
/// FULLTEXT` used to be rejected as Unsupported — the parser dropped
/// `FulltextOrSpatial` to the catch-all, and `apply_fulltext_parsers`' ALTER
/// branch was dead code. It must now build the inverted index from the
/// existing rows and answer MATCH queries. (Strict durability: the Memory
/// backend has a separate, pre-existing fulltext-rebuild gap.)
#[test]
fn alter_table_add_fulltext_builds_and_matches() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_strict_ft_engine(dir.path());
    engine
        .execute("CREATE TABLE docs (id INT PRIMARY KEY, body TEXT)")
        .unwrap();
    engine
        .execute("INSERT INTO docs VALUES (1, 'database systems database tuning')")
        .unwrap();
    engine
        .execute("INSERT INTO docs VALUES (2, 'database design')")
        .unwrap();
    engine
        .execute("INSERT INTO docs VALUES (3, 'distributed consensus protocols')")
        .unwrap();

    // The formerly-unsupported ALTER path.
    engine
        .execute("ALTER TABLE docs ADD FULLTEXT ft (body)")
        .unwrap();

    // SHOW CREATE must round-trip the FULLTEXT key.
    let create = rows_to_strings(exec_set(&engine, "SHOW CREATE TABLE docs"));
    assert!(
        create[0][1].to_uppercase().contains("FULLTEXT"),
        "SHOW CREATE must include the FULLTEXT key: {}",
        create[0][1]
    );

    // The index must have been built from the pre-existing rows.
    let rs = exec_set(
        &engine,
        "SELECT id FROM docs WHERE MATCH(body) AGAINST('database') ORDER BY id",
    );
    assert_eq!(first_col(rs), vec!["1".to_string(), "2".to_string()]);
}

/// Regression for S6: `ALTER TABLE … ADD SPATIAL` must build the R-tree over
/// existing geometry rows (also previously rejected as Unsupported).
#[test]
fn alter_table_add_spatial_builds_index() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_strict_ft_engine(dir.path());
    engine
        .execute("CREATE TABLE g (id INT PRIMARY KEY, geom GEOMETRY NOT NULL)")
        .unwrap();
    engine
        .execute("INSERT INTO g VALUES (1, ST_GeomFromText('POINT(1 1)'))")
        .unwrap();
    engine
        .execute("INSERT INTO g VALUES (2, ST_GeomFromText('POINT(9 9)'))")
        .unwrap();
    // Formerly Unsupported; must now succeed and round-trip.
    engine
        .execute("ALTER TABLE g ADD SPATIAL INDEX sp (geom)")
        .unwrap();
    let create = rows_to_strings(exec_set(&engine, "SHOW CREATE TABLE g"));
    assert!(
        create[0][1].to_uppercase().contains("SPATIAL"),
        "SHOW CREATE must include the SPATIAL key: {}",
        create[0][1]
    );
    // A window query using the spatial index returns the point inside it.
    let rs = exec_set(
        &engine,
        "SELECT id FROM g WHERE MBRContains(ST_GeomFromText('POLYGON((0 0, 0 2, 2 2, 2 0, 0 0))'), geom)",
    );
    assert_eq!(first_col(rs), vec!["1".to_string()]);
}

// ---------------------------------------------------------------------------
// P2 regression: gaps found by the 2026-07 review.
// ---------------------------------------------------------------------------

/// End-to-end DELETE maintenance: after a row is removed, MATCH must stop
/// returning it. Storage-layer coverage exists
/// (`fulltext_insert_delete_maintains_inverted_index`) but the SQL surface
/// had no test — a regression that only broke transaction/visibility glue
/// could slip through.
#[test]
fn delete_removes_row_from_match() {
    let dir = tempfile::tempdir().unwrap();
    let engine = docs_engine(dir.path());
    // Baseline: rows 1 and 2 match "database".
    let rs = exec_set(
        &engine,
        "SELECT id FROM docs WHERE MATCH(body) AGAINST('database') ORDER BY id",
    );
    assert_eq!(first_col(rs), vec!["1".to_string(), "2".to_string()]);

    engine.execute("DELETE FROM docs WHERE id = 1").unwrap();

    let rs = exec_set(
        &engine,
        "SELECT id FROM docs WHERE MATCH(body) AGAINST('database') ORDER BY id",
    );
    assert_eq!(first_col(rs), vec!["2".to_string()]);

    // Deleting the last remaining match must make the query return empty.
    engine.execute("DELETE FROM docs WHERE id = 2").unwrap();
    let rs = exec_set(
        &engine,
        "SELECT id FROM docs WHERE MATCH(body) AGAINST('database')",
    );
    assert_eq!(first_col(rs), Vec::<String>::new());
}

/// Stopwords are transparently filtered on the build side; on the query
/// side the same tokenizer must strip them too — otherwise `MATCH('the')`
/// would try to look up an absent token and return empty as if the term
/// were rare, misleading users. Verifies query-side stopword filtering
/// yields "no clauses → no rows" (MySQL semantics for stopword-only
/// queries in natural language mode).
#[test]
fn natural_language_stopwords_are_filtered_end_to_end() {
    let dir = tempfile::tempdir().unwrap();
    let engine = docs_engine(dir.path());
    // "the" is in the default MySQL stopword list — a query of only
    // stopwords should return zero rows.
    let rs = exec_set(
        &engine,
        "SELECT id FROM docs WHERE MATCH(body) AGAINST('the')",
    );
    assert_eq!(first_col(rs), Vec::<String>::new());
    // Mixed query: "the database" should behave as if "database" alone.
    let rs = exec_set(
        &engine,
        "SELECT id FROM docs WHERE MATCH(body) AGAINST('the database') ORDER BY id",
    );
    assert_eq!(first_col(rs), vec!["1".to_string(), "2".to_string()]);
}

#[test]
fn fulltext_weighted_groups_and_proximity_obey_membership() {
    let dir = tempfile::tempdir_in(crate::util::file::test_temp_dir()).unwrap();
    let e = open_test_engine(dir.path());
    e.execute("CREATE TABLE weighted(id INT PRIMARY KEY,a TEXT,b TEXT,FULLTEXT ft(a,b) WITH (positions=0))").unwrap();
    e.execute("INSERT INTO weighted VALUES (1,'alpha beta','gamma'),(2,'alpha the beta',''),(3,'beta alpha alpha',NULL),(4,NULL,'gamma'),(5,'alpha','beta'),(6,'delta',NULL)").unwrap();
    for (query, expected) in [
        ("+(alpha gamma) -beta", vec!["4"]),
        (
            "+((alpha beta) gamma) -delta",
            vec!["1", "2", "3", "4", "5"],
        ),
        ("+(+alpha +be*) -gamma", vec!["2", "3", "5"]),
        ("-((alpha) beta)", vec![]),
        ("\"alpha beta\"@2", vec!["1", "3"]),
        ("\"alpha beta\" @3", vec!["1", "2", "3"]),
        ("\"alpha alpha\"@2", vec!["3"]),
        ("alpha ~alpha", vec!["1", "2", "3", "5"]),
        ("~gamma", vec![]),
    ] {
        let expr = format!("MATCH(a,b) AGAINST('{query}' IN BOOLEAN MODE)");
        for filter in [expr.clone(), format!("{expr}<>0")] {
            let sql = format!("SELECT id FROM weighted WHERE {filter} ORDER BY id");
            assert_eq!(first_col(exec_set(&e, &sql)), expected, "{sql}");
        }
        let scalar = rows_to_strings(exec_set(
            &e,
            &format!("SELECT id,{expr} FROM weighted ORDER BY id"),
        ));
        for row in scalar {
            let score = row[1].parse::<f64>().unwrap();
            assert_eq!(
                score != 0.0,
                expected.contains(&row[0].as_str()),
                "{expr} {row:?}"
            );
        }
    }
    let scores = rows_to_strings(exec_set(&e,"SELECT MATCH(a,b) AGAINST('alpha' IN BOOLEAN MODE), MATCH(a,b) AGAINST('+>alpha' IN BOOLEAN MODE), MATCH(a,b) AGAINST('<(alpha)' IN BOOLEAN MODE), MATCH(a,b) AGAINST('~alpha' IN BOOLEAN MODE) FROM weighted WHERE id=1"));
    let v = scores[0]
        .iter()
        .map(|s| s.parse::<f64>().unwrap())
        .collect::<Vec<_>>();
    assert!(v[0] > 0.0);
    assert!((v[1] - v[0] * 1.5).abs() < 1e-12);
    assert!((v[2] - v[0] * 0.5).abs() < 1e-12);
    assert_eq!(v[3], 0.0);
}

/// P1-B: prefix `word*` hits must participate in BM25. Previously
/// `score` was 0 for any row matched only through a prefix expansion,
/// because prefix tokens were never added to `positive_tokens`. Now
/// the concrete tokens the wildcard expands to feed BM25 like a
/// regular Term, so a matched row scores strictly greater than 0.
#[test]
fn boolean_prefix_wildcard_scores_matched_rows() {
    let dir = tempfile::tempdir().unwrap();
    let engine = docs_engine(dir.path());
    let rs = exec_set(
        &engine,
        "SELECT id, MATCH(body) AGAINST('data*' IN BOOLEAN MODE) AS s \
         FROM docs \
         WHERE MATCH(body) AGAINST('data*' IN BOOLEAN MODE) \
         ORDER BY id",
    );
    let rows = rows_to_strings(rs);
    assert_eq!(rows.len(), 2, "expected 2 rows, got {rows:?}");
    for row in &rows {
        let score: f64 = row[1].parse().unwrap_or_else(|_| {
            panic!("score column not numeric in {row:?}");
        });
        assert!(
            score > 0.0,
            "prefix-only match must score > 0, row {row:?} scored {score}"
        );
    }
}

/// P0-A: the tokenizer config in effect at CREATE time must be captured
/// in the index, so that changing WB_FT_* between restarts can never
/// silently break searches over historical postings. We can't easily
/// change env inside a test, but we can verify queries still work after
/// a close/reopen — the load path uses the persisted meta.
#[test]
fn fulltext_meta_snapshot_survives_restart() {
    let dir = tempfile::tempdir().unwrap();
    {
        let engine = open_strict_ft_engine(dir.path());
        engine
            .execute("CREATE TABLE t (id INT PRIMARY KEY, body TEXT, FULLTEXT KEY ft (body))")
            .unwrap();
        engine
            .execute("INSERT INTO t VALUES (1, 'database systems tuning')")
            .unwrap();
    }
    // Reopen and query — the index meta comes back from disk; the query
    // tokenizer is built from that meta and must reproduce the same tokens.
    let engine = open_strict_ft_engine(dir.path());
    let rs = exec_set(
        &engine,
        "SELECT id FROM t WHERE MATCH(body) AGAINST('tuning')",
    );
    assert_eq!(first_col(rs), vec!["1".to_string()]);
}

/// Multi-column FULLTEXT natural-language: matched-set must be
/// independent of source column, and both columns' contributions
/// factor into scoring. Complements `phrase_does_not_match_across_columns`
/// which only exercises phrase-cross-column negatives.
#[test]
fn natural_language_multicolumn_ranks_hits_in_both() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    engine
        .execute(
            "CREATE TABLE d (\
             id INT PRIMARY KEY, title TEXT, body TEXT, \
             FULLTEXT KEY ft (title, body))",
        )
        .unwrap();
    engine
        .execute("INSERT INTO d VALUES (1, 'database concepts', 'introduction to storage')")
        .unwrap();
    // Row 2 has the query token in body, not title — still must match.
    engine
        .execute("INSERT INTO d VALUES (2, 'introduction', 'a database internals guide')")
        .unwrap();
    engine
        .execute("INSERT INTO d VALUES (3, 'graph theory', 'consensus protocols')")
        .unwrap();
    let rs = exec_set(
        &engine,
        "SELECT id FROM d WHERE MATCH(title, body) AGAINST('database') ORDER BY id",
    );
    assert_eq!(first_col(rs), vec!["1".to_string(), "2".to_string()]);
}

#[test]
fn fulltext_audit_ngram_boundaries_and_zero_score() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    engine.execute("CREATE TABLE ng(id INT PRIMARY KEY, body TEXT, FULLTEXT KEY ft(body) WITH PARSER ngram)").unwrap();
    engine.execute("INSERT INTO ng VALUES(1,'数据库'),(2,'数据 据库'),(3,'数据，据库'),(4,'无关文本'),(5,'数据库数据库'),(6,'数据 无关 据库'),(7,'据库 数据')").unwrap();
    for term in ["+数据库", "数据库", "\"数据库\""] {
        let rows = exec_set(
            &engine,
            &format!(
                "SELECT id FROM ng WHERE MATCH(body) AGAINST('{term}' IN BOOLEAN MODE) ORDER BY id"
            ),
        );
        assert_eq!(first_col(rows), vec!["1", "2", "3", "5"], "{term}");
    }
    let rows = exec_set(
        &engine,
        "SELECT id FROM ng WHERE MATCH(body) AGAINST('+数据 -数据库' IN BOOLEAN MODE) ORDER BY id",
    );
    assert_eq!(first_col(rows), vec!["6", "7"]);
    engine
        .execute("INSERT INTO ng VALUES(8,'哈哈'),(9,'哈哈哈')")
        .unwrap();
    assert_eq!(
        first_col(exec_set(
            &engine,
            "SELECT id FROM ng WHERE MATCH(body) AGAINST('+哈哈哈' IN BOOLEAN MODE)"
        )),
        vec!["9"]
    );
    let rows = exec_set(
        &engine,
        "SELECT MATCH(body) AGAINST('数据库') FROM ng WHERE id=4",
    );
    assert_eq!(rows.columns[0].column_type, ColumnType::Double);
    match rows.rows[0][0] {
        Value::Double(score) => assert_eq!(score.to_bits(), 0),
        ref other => panic!("{other:?}"),
    }
}

#[test]
fn fulltext_audit_ddl_rejects_ignored_options() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_test_engine(dir.path());
    engine
        .execute("CREATE TABLE docs(id INT PRIMARY KEY, body TEXT)")
        .unwrap();
    for option in ["(body) WITH PARSER bogus"] {
        for sql in [
            format!("CREATE TABLE bad(body TEXT,FULLTEXT KEY ft{option})"),
            format!("CREATE FULLTEXT INDEX ft ON docs{option}"),
            format!("ALTER TABLE docs ADD FULLTEXT KEY ft{option}"),
        ] {
            let err = engine.execute(&sql).unwrap_err();
            assert_eq!(err.code(), 1128, "{sql}: {err:?}");
            assert!(err.message().contains("bogus"), "{sql}: {err:?}");
        }
    }
    engine
        .execute("CREATE FULLTEXT INDEX ft ON docs(body) WITH PARSER NGRAM")
        .unwrap();
}

#[test]
fn fulltext_small_limit_bounds_heap_reads_after_matching() {
    let dir = tempfile::tempdir_in(crate::util::file::test_temp_dir()).unwrap();
    let engine = open_test_engine(dir.path());
    engine
        .execute("CREATE TABLE ft_limit(id INT PRIMARY KEY,body TEXT,FULLTEXT KEY ft(body))")
        .unwrap();
    let values = (0..2049)
        .map(|id| format!("({id},'alpha beta gamma')"))
        .collect::<Vec<_>>()
        .join(",");
    engine
        .execute(&format!("INSERT INTO ft_limit VALUES {values}"))
        .unwrap();
    let mut session = SessionContext::default();
    let sql = "SELECT id FROM ft_limit WHERE MATCH(body) AGAINST('alpha') LIMIT 5 OFFSET 7";
    let response = engine.execute_with_session(&mut session, sql).unwrap();
    let QueryResponse::ResultSet(result) = response.materialize().unwrap() else {
        panic!("expected result set");
    };
    assert_eq!(result.rows.len(), 5);
    // Statement completion transfers the thread counter into PFS history.
    let QueryResponse::ResultSet(events) = engine
        .execute_with_session(&mut session, &format!("SELECT ROWS_EXAMINED FROM performance_schema.events_statements_history WHERE SQL_TEXT = '{escaped}'", escaped = sql.replace('\'', "''")))
        .unwrap()
        .materialize()
        .unwrap()
    else {
        panic!("expected statement history");
    };
    assert_eq!(events.rows.len(), 1);
    let examined = events.rows[0][0]
        .to_display_string()
        .parse::<u64>()
        .unwrap();
    // Posting membership still scans all matches; a small unordered LIMIT
    // must not fetch every matching heap row before its first output.
    assert!(
        examined > 0 && examined <= 512,
        "heap rows read: {examined}"
    );
}

#[test]
fn fulltext_stream_windows_preserve_filters_scores_and_column_types() {
    let dir = tempfile::tempdir_in(crate::util::file::test_temp_dir()).unwrap();
    let engine = open_test_engine(dir.path());
    engine.execute("CREATE TABLE ft_windows(id INT PRIMARY KEY,body TEXT,amount DECIMAL(12,2),day DATE,extra JSON,FULLTEXT KEY ft(body))").unwrap();
    let values = (0..777)
        .map(|id| {
            let body = if id % 3 == 0 {
                "alpha beta alpha"
            } else {
                "alpha gamma"
            };
            format!("({id},'{body}',{id}.25,'2026-10-26','{{\"id\":{id}}}')")
        })
        .collect::<Vec<_>>()
        .join(",");
    engine
        .execute(&format!("INSERT INTO ft_windows VALUES {values}"))
        .unwrap();
    engine.execute("ANALYZE TABLE ft_windows").unwrap();
    for search in ["alpha", "+alpha -beta", "\"alpha beta\"", "alp*"] {
        let expression = format!("MATCH(body) AGAINST('{search}' IN BOOLEAN MODE)");
        for predicate in [
            format!("{expression} AND id>=260 AND id%2=0"),
            format!("{expression} OR id=1"),
            format!("{expression} AND MATCH(body) AGAINST('gamma')"),
        ] {
            for order in ["id DESC", "score DESC,id", "amount,day,id"] {
                let sql = format!("SELECT id,amount,day,extra,{expression} AS score FROM ft_windows WHERE {predicate} ORDER BY {order}");
                let complete = rows_to_strings(exec_set(&engine, &sql));
                for (offset, limit) in [(0, 1), (17, 20), (251, 31), (1000, 5)] {
                    let limited = format!("{sql} LIMIT {limit} OFFSET {offset}");
                    let expected = complete
                        .iter()
                        .skip(offset)
                        .take(limit)
                        .cloned()
                        .collect::<Vec<_>>();
                    assert_eq!(
                        rows_to_strings(exec_set(&engine, &limited)),
                        expected,
                        "{limited}"
                    );
                }
            }
        }
    }
}

#[test]
fn fulltext_audit_20261109_dml_and_join_scores() {
    let dir = tempfile::tempdir_in(crate::util::file::test_temp_dir()).unwrap();
    let engine = open_test_engine(dir.path());
    engine
        .execute(
            "CREATE TABLE audit_ft(id INT PRIMARY KEY,grp INT,body TEXT,FULLTEXT KEY ft(body))",
        )
        .unwrap();
    engine.execute("INSERT INTO audit_ft VALUES(1,1,'alpha target'),(2,1,'beta gamma'),(3,2,'alpha beta delta')").unwrap();
    engine
        .execute("CREATE TABLE audit_groups(id INT PRIMARY KEY)")
        .unwrap();
    engine
        .execute("INSERT INTO audit_groups VALUES(1),(2)")
        .unwrap();
    for hint in ["", "/*+ HASH_JOIN(c,g) */", "/*+ NL_JOIN(c,g) */"] {
        let result = exec_set(&engine, &format!("SELECT {hint} c.id,MATCH(c.body) AGAINST('alpha') score FROM audit_ft c JOIN audit_groups g ON c.grp=g.id ORDER BY c.id"));
        assert_eq!(result.rows.len(), 3);
        assert!(crate::engine::expr::numeric(&result.rows[0][1]).unwrap() > 0.0);
        assert_eq!(
            crate::engine::expr::numeric(&result.rows[1][1]).unwrap(),
            0.0
        );
        assert!(crate::engine::expr::numeric(&result.rows[2][1]).unwrap() > 0.0);
    }
    let ordered = exec_set(&engine, "SELECT c.id FROM audit_ft c JOIN audit_groups g ON c.grp=g.id ORDER BY MATCH(c.body) AGAINST('alpha') DESC,c.id");
    assert_eq!(ordered.rows.last().unwrap()[0], Value::Int(2));
    let mut session = SessionContext::default();
    engine
        .execute_with_session(&mut session, "START TRANSACTION")
        .unwrap();
    engine
        .execute_with_session(
            &mut session,
            "UPDATE audit_ft SET body='changed document' WHERE MATCH(body) AGAINST('gamma')",
        )
        .unwrap();
    let QueryResponse::ResultSet(changed) = engine
        .execute_with_session(
            &mut session,
            "SELECT id FROM audit_ft WHERE MATCH(body) AGAINST('changed')",
        )
        .unwrap()
    else {
        panic!("expected matches");
    };
    assert_eq!(changed.rows, vec![vec![Value::Int(2)]]);
    engine
        .execute_with_session(
            &mut session,
            "DELETE FROM audit_ft WHERE MATCH(body) AGAINST('delta') > 0",
        )
        .unwrap();
    let QueryResponse::ResultSet(result) = engine
        .execute_with_session(&mut session, "SELECT COUNT(*) FROM audit_ft")
        .unwrap()
    else {
        panic!("expected result");
    };
    assert_eq!(result.rows[0][0].to_display_string(), "2");
    engine
        .execute_with_session(&mut session, "ROLLBACK")
        .unwrap();
    assert_eq!(
        first_col(exec_set(
            &engine,
            "SELECT id FROM audit_ft WHERE MATCH(body) AGAINST('delta')"
        )),
        vec!["3"]
    );
    assert_eq!(first_col(exec_set(&engine, "SELECT /*+ ZONE_MAP(audit_ft) */ COUNT(*) FROM audit_ft WHERE MATCH(body) AGAINST('alpha') AND grp=1")), vec!["1"]);
}

#[test]
fn fulltext_audit_20261109_all_indexes_are_diagnosable() {
    let dir = tempfile::tempdir_in(crate::util::file::test_temp_dir()).unwrap();
    let engine = open_test_engine(dir.path());
    engine.execute("CREATE TABLE audit_aux(id INT PRIMARY KEY,a TEXT,b TEXT,FULLTEXT KEY ft1(a),FULLTEXT KEY ft2(b))").unwrap();
    engine
        .execute("INSERT INTO audit_aux VALUES(1,'alphaaaa','betaaaaa')")
        .unwrap();
    engine
        .execute("SET GLOBAL innodb_ft_aux_table='test/audit_aux'")
        .unwrap();
    assert_eq!(
        first_col(exec_set(
            &engine,
            "SELECT DISTINCT WORD FROM information_schema.INNODB_FT_INDEX_TABLE ORDER BY WORD"
        )),
        vec!["alphaaaa", "betaaaaa"]
    );
    engine
        .execute("SET GLOBAL innodb_ft_aux_table='test/audit_aux/ft2'")
        .unwrap();
    assert_eq!(
        first_col(exec_set(
            &engine,
            "SELECT DISTINCT WORD FROM information_schema.INNODB_FT_INDEX_TABLE"
        )),
        vec!["betaaaaa"]
    );
    engine.execute("SET GLOBAL innodb_ft_aux_table=''").unwrap();
}

#[test]
fn fulltext_scalar_dml_never_uses_postings_as_scalar_keys() {
    let dir = tempfile::tempdir_in(crate::util::file::test_temp_dir()).unwrap();
    let e = open_test_engine(dir.path());
    for (i, indexes) in [
        "FULLTEXT ft(b)",
        "FULLTEXT ft(b), KEY scalar_b(b)",
        "KEY scalar_b(b), FULLTEXT ft(b)",
        "FULLTEXT ft(b) WITH PARSER ngram",
    ]
    .iter()
    .enumerate()
    {
        let t = format!("scalar{i}");
        e.execute(&format!(
            "CREATE TABLE {t}(id INT PRIMARY KEY,b VARCHAR(128),v INT,{indexes})"
        ))
        .unwrap();
        e.execute(&format!(
            "INSERT INTO {t} VALUES (1,'alpha beta',0),(2,'al',0),(3,NULL,0),(4,'beta',0)"
        ))
        .unwrap();
        for (predicate, expected) in [
            ("b='alpha beta'", vec!["1"]),
            ("b IS NULL", vec!["3"]),
            ("b LIKE 'al%'", vec!["1", "2"]),
            ("b >= 'beta'", vec!["4"]),
        ] {
            let sql = format!("SELECT id FROM {t} WHERE {predicate} ORDER BY id FOR UPDATE");
            assert_eq!(first_col(exec_set(&e, &sql)), expected, "{sql}");
        }
        e.execute(&format!("UPDATE {t} SET v=1 WHERE b LIKE 'al%'"))
            .unwrap();
        e.execute(&format!("DELETE FROM {t} WHERE b IS NULL"))
            .unwrap();
        assert_eq!(
            first_col(exec_set(&e, &format!("SELECT v FROM {t} ORDER BY id"))),
            ["1", "1", "0"]
        );
    }
}

#[test]
fn fulltext_partition_locked_scope_and_score_match_plain_read() {
    let dir = tempfile::tempdir_in(crate::util::file::test_temp_dir()).unwrap();
    let e = open_test_engine(dir.path());
    e.execute("CREATE TABLE scope_ft(id INT PRIMARY KEY, b TEXT, FULLTEXT ft(b)) PARTITION BY HASH(id) PARTITIONS 2").unwrap();
    e.execute("INSERT INTO scope_ft VALUES(1,'alpha'),(2,'alpha'),(3,'alpha'),(4,'beta')")
        .unwrap();
    let q = "SELECT id,MATCH(b) AGAINST('alpha') FROM scope_ft PARTITION(p0) WHERE MATCH(b) AGAINST('alpha') ORDER BY id";
    let expected = rows_to_strings(exec_set(&e, q));
    assert_eq!(expected.len(), 1);
    assert_eq!(expected[0][0], "2");
    assert!((expected[0][1].parse::<f64>().unwrap() - 2f64.ln()).abs() < 1e-10);
    for suffix in ["FOR UPDATE", "FOR SHARE", "LIMIT 1 FOR UPDATE"] {
        assert_eq!(
            rows_to_strings(exec_set(&e, &format!("{q} {suffix}"))),
            expected
        );
        assert_eq!(
            first_col(exec_set(
                &e,
                &format!("SELECT id FROM scope_ft PARTITION(p0) ORDER BY id {suffix}")
            ))[0],
            "2"
        );
    }
}

#[test]
fn fulltext_sparse_corpus_keeps_fractional_mean_length() {
    let dir = tempfile::tempdir_in(crate::util::file::test_temp_dir()).unwrap();
    let e = open_test_engine(dir.path());
    e.execute("CREATE TABLE sparse_ft(id INT PRIMARY KEY,b TEXT,FULLTEXT ft(b))")
        .unwrap();
    e.execute("INSERT INTO sparse_ft VALUES(1,'alpha'),(2,NULL),(3,''),(4,'the')")
        .unwrap();
    let score = first_col(exec_set(
        &e,
        "SELECT MATCH(b) AGAINST('alpha') FROM sparse_ft WHERE id=1",
    ))[0]
        .parse::<f64>()
        .unwrap();
    let expected = (10.0f64 / 3.0).ln() * 2.2 / (1.0 + 1.2 * (0.25 + 0.75 * 4.0));
    assert!((score - expected).abs() < 1e-10, "{score} vs {expected}");
}

#[test]
fn fulltext_normalized_counter_terms_survive_restart_without_truncation() {
    let dir = tempfile::tempdir_in(crate::util::file::test_temp_dir()).unwrap();
    {
        let e = open_strict_ft_engine(dir.path());
        e.execute("CREATE TABLE long_ft(id INT PRIMARY KEY,b TEXT COLLATE utf8mb4_0900_ai_ci,FULLTEXT ft(b))").unwrap();
        e.execute(
            "INSERT INTO long_ft VALUES(1,REPEAT('文',64)),(2,REPEAT('文',65)),(3,REPEAT('文',84))",
        )
        .unwrap();
    }
    let e = open_strict_ft_engine(dir.path());
    for n in [64, 65, 84] {
        let expr = format!("MATCH(b) AGAINST('{}')", "文".repeat(n));
        let scores = first_col(exec_set(
            &e,
            &format!("SELECT {expr} FROM long_ft WHERE {expr}"),
        ));
        assert_eq!(scores.len(), 1);
        assert!((scores[0].parse::<f64>().unwrap() - (8.0f64 / 3.0).ln()).abs() < 1e-10);
    }
}

#[test]
fn fulltext_boolean_tail_weight_equivalence_and_short_circuit_errors() {
    let dir = tempfile::tempdir_in(crate::util::file::test_temp_dir()).unwrap();
    let e = open_test_engine(dir.path());
    e.execute(
        "CREATE TABLE tails(id INT PRIMARY KEY,b TEXT COLLATE utf8mb4_0900_ai_ci,FULLTEXT ft(b))",
    )
    .unwrap();
    e.execute("INSERT INTO tails VALUES(1,'cat the'),(2,'cat dog'),(3,'cat'),(4,'cat the day'),(5,'thé'),(6,'the cat')").unwrap();
    for (query, expected) in [
        ("\"cat the\"", vec!["1", "4"]),
        ("\"cat no\"", vec![]),
        ("+cat -\"cat the\"", vec!["2", "3", "6"]),
        ("the", vec![]),
        ("thé", vec![]),
    ] {
        let sql = format!(
            "SELECT id FROM tails WHERE MATCH(b) AGAINST('{query}' IN BOOLEAN MODE) ORDER BY id"
        );
        assert_eq!(first_col(exec_set(&e, &sql)), expected, "{query}");
    }
    for tail in ["", " LIMIT 0", " AND 0=1"] {
        let sql =
            format!("SELECT id FROM tails WHERE MATCH(b) AGAINST('(+alpha' IN BOOLEAN MODE){tail}");
        assert_eq!(e.execute(&sql).unwrap_err().code(), 1064, "{sql}");
    }
}

#[test]
fn fulltext_ddl_rejects_direction_and_mixed_collations() {
    let dir = tempfile::tempdir_in(crate::util::file::test_temp_dir()).unwrap();
    let e = open_test_engine(dir.path());
    let cols = "id INT PRIMARY KEY,a TEXT COLLATE utf8mb4_0900_ai_ci,b TEXT COLLATE utf8mb4_bin";
    e.execute(&format!("CREATE TABLE defs({cols})")).unwrap();
    for direction in ["ASC", "DESC"] {
        for sql in [
            format!("CREATE TABLE bad_def({cols}, FULLTEXT ft(a {direction}))"),
            format!("ALTER TABLE defs ADD FULLTEXT ft(a {direction})"),
            format!("CREATE FULLTEXT INDEX ft ON defs(a {direction})"),
        ] {
            assert_eq!(e.execute(&sql).unwrap_err().code(), 1221, "{sql}");
        }
    }
    for sql in [
        format!("CREATE TABLE mixed({cols},FULLTEXT ft(a,b))"),
        "ALTER TABLE defs ADD FULLTEXT ft(b,a)".to_string(),
        "CREATE FULLTEXT INDEX ft ON defs(a,b)".to_string(),
    ] {
        assert_eq!(e.execute(&sql).unwrap_err().code(), 1283, "{sql}");
    }
    e.execute("ALTER TABLE defs ADD FULLTEXT ft(a)").unwrap();
}

#[test]
fn fulltext_equivalent_hints_outer_operands_assignments_and_lock_aliases() {
    let dir = tempfile::tempdir_in(crate::util::file::test_temp_dir()).unwrap();
    let e = open_test_engine(dir.path());
    e.execute("CREATE TABLE scopes(id INT PRIMARY KEY,b TEXT,v INT DEFAULT 0,FULLTEXT f1(b),FULLTEXT f2(b))").unwrap();
    e.execute(
        "INSERT INTO scopes(id,b) VALUES(1,'alpha beta'),(2,'gamma'),(3,'123 alpha'),(4,NULL)",
    )
    .unwrap();
    for hint in ["FORCE INDEX(f2)", "IGNORE INDEX(f1)"] {
        for lock in ["", " FOR UPDATE"] {
            let sql = format!("SELECT id FROM scopes {hint} WHERE MATCH(b) AGAINST('alpha' IN BOOLEAN MODE) ORDER BY id{lock}");
            assert_eq!(first_col(exec_set(&e, &sql)), ["1", "3"], "{sql}");
        }
    }
    let expr = "MATCH(b) AGAINST('alpha')";
    assert_eq!(
        first_col(exec_set(
            &e,
            &format!("SELECT id FROM scopes WHERE ({expr}>0) IN (SELECT 1) ORDER BY id")
        )),
        ["1", "3"]
    );
    e.execute(&format!("UPDATE scopes SET v={expr}>0")).unwrap();
    assert_eq!(
        first_col(exec_set(&e, "SELECT v FROM scopes ORDER BY id")),
        ["1", "0", "1", "0"]
    );
    let query = format!("SELECT id,{expr} AS score FROM scopes WHERE {expr} ORDER BY score DESC,id LIMIT 1 FOR UPDATE");
    assert_eq!(first_col(exec_set(&e, &query)), ["1"]);
}

#[test]
fn fulltext_fallback_counts_oversize_unindexed_document_without_encoding_it() {
    let dir = tempfile::tempdir_in(crate::util::file::test_temp_dir()).unwrap();
    let e = open_test_engine(dir.path());
    e.execute(
        "CREATE TABLE residual(id INT PRIMARY KEY,b LONGTEXT,v INT,FULLTEXT ft(b) WHERE v=1)",
    )
    .unwrap();
    e.execute("INSERT INTO residual VALUES(1,'alpha',1),(2,REPEAT('gamma ',10000),0)")
        .unwrap();
    for (predicate, expected) in [
        ("MATCH(b) AGAINST('alpha')", "1"),
        ("v=1 AND MATCH(b) AGAINST('alpha')", "1"),
        ("MATCH(b) AGAINST('\"gamma gamma\"' IN BOOLEAN MODE)", "2"),
    ] {
        for suffix in ["", " FOR UPDATE"] {
            let sql = format!("SELECT id FROM residual WHERE {predicate}{suffix}");
            assert_eq!(first_col(exec_set(&e, &sql)), [expected], "{sql}");
        }
    }
}

#[test]
fn fulltext_partition_retirements_keep_same_local_ids_and_unchanged_terms() {
    let dir = tempfile::tempdir_in(crate::util::file::test_temp_dir()).unwrap();
    let engine = open_test_engine(dir.path());
    engine.execute("CREATE TABLE ft_move(id INT PRIMARY KEY,body TEXT,FULLTEXT ft(body)) PARTITION BY HASH(id) PARTITIONS 2").unwrap();
    engine
        .execute(
            "INSERT INTO ft_move VALUES(1,'alpha alpine'),(2,'alpha alpine'),(3,NULL),(4,'other')",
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
    let select = |session: &mut SessionContext, term: &str| {
        let expr = format!("MATCH(body) AGAINST('{term}' IN BOOLEAN MODE)");
        let sql = format!("SELECT id,{expr} FROM ft_move WHERE {expr} ORDER BY id");
        let QueryResponse::ResultSet(result) = engine.execute_with_session(session, &sql).unwrap()
        else {
            panic!("expected rows")
        };
        result.rows
    };
    let queries = ["al*", "alpine", "alpha", "\"alpha alpine\""];
    let expected = queries.map(|q| select(&mut reader, q));
    assert!(expected.iter().all(|rows| rows.len() == 2));
    let mut writer = SessionContext::default();
    for action in ["ROLLBACK", "COMMIT"] {
        for sql in [
            "BEGIN",
            "UPDATE ft_move SET body='alpha river' WHERE id=1",
            "DELETE FROM ft_move WHERE id=2",
            "UPDATE ft_move SET body='alpine' WHERE id=3",
        ] {
            engine.execute_with_session(&mut writer, sql).unwrap();
        }
        assert_eq!(queries.map(|q| select(&mut reader, q)), expected);
        assert_eq!(
            queries.map(|q| select(&mut SessionContext::default(), q)),
            expected
        );
        assert_eq!(
            first_col(exec_set(
                &engine,
                "SELECT id FROM ft_move WHERE MATCH(body) AGAINST('alpine') LIMIT 8"
            ))
            .len(),
            2
        );
        assert_eq!(
            rows_to_strings(exec_set(&engine, "CHECK TABLE ft_move EXTENDED"))[0][3],
            "OK"
        );
        engine.execute_with_session(&mut writer, action).unwrap();
        assert_eq!(queries.map(|q| select(&mut reader, q)), expected);
    }
    engine.execute_with_session(&mut reader, "COMMIT").unwrap();
    let current = select(&mut reader, "alpine");
    assert_eq!(current.len(), 1);
    assert_eq!(current[0][0], Value::Int(3));
}

#[test]
fn fulltext_partition_stream_uses_logical_frequencies_and_distinct_local_ids() {
    let dir = tempfile::tempdir_in(crate::util::file::test_temp_dir()).unwrap();
    let e = open_test_engine(dir.path());
    for (t, part) in [
        ("flat", ""),
        ("leaves", " PARTITION BY HASH(id) PARTITIONS 4"),
    ] {
        e.execute(&format!(
            "CREATE TABLE {t}(id INT PRIMARY KEY,b TEXT,FULLTEXT ft(b)){part}"
        ))
        .unwrap();
        e.execute(&format!("INSERT INTO {t} VALUES(1,'alpha'),(2,'alpha beta'),(3,'alpine beta'),(4,'alpha alpha'),(5,'beta'),(6,'alpha beta'),(7,'alpha'),(8,NULL)")).unwrap();
    }
    for term in [
        "'alpha'",
        "'al*' IN BOOLEAN MODE",
        "'+alpha +beta' IN BOOLEAN MODE",
        "'\"alpha beta\"' IN BOOLEAN MODE",
    ] {
        let query = |table| {
            format!("SELECT id,MATCH(b) AGAINST({term}) FROM {table} WHERE MATCH(b) AGAINST({term}) ORDER BY id")
        };
        let plain = rows_to_strings(exec_set(&e, &query("flat")));
        assert!(!plain.is_empty());
        assert_eq!(
            rows_to_strings(exec_set(&e, &query("leaves"))),
            plain,
            "{term}"
        );
    }
    for mode in ["", " IN BOOLEAN MODE"] {
        let sql = format!("SELECT id FROM leaves WHERE MATCH(b) AGAINST('alpha'{mode}) LIMIT 12");
        let mut ids = first_col(exec_set(&e, &sql));
        ids.sort();
        assert_eq!(ids, ["1", "2", "4", "6", "7"]);
    }
}

#[test]
fn fulltext_extended_check_and_analyze_report_actual_paths() {
    let dir = tempfile::tempdir_in(crate::util::file::test_temp_dir()).unwrap();
    let e = open_test_engine(dir.path());
    for (t, suffix, path) in [
        ("fx_plain", "", "postings"),
        (
            "fx_leaf",
            " PARTITION BY HASH(id) PARTITIONS 2",
            "partition_postings",
        ),
    ] {
        e.execute(&format!(
            "CREATE TABLE {t}(id INT PRIMARY KEY,b TEXT,FULLTEXT ft(b)){suffix}"
        ))
        .unwrap();
        e.execute(&format!(
            "INSERT INTO {t} VALUES(1,'alpha beta'),(2,'alpha'),(3,NULL)"
        ))
        .unwrap();
        let checked = rows_to_strings(exec_set(&e, &format!("CHECK TABLE {t} EXTENDED")));
        assert_eq!(checked[0][3], "OK", "{checked:?}");
        let sql = format!("EXPLAIN ANALYZE SELECT id,MATCH(b) AGAINST('alpha') AS score FROM {t} WHERE MATCH(b) AGAINST('alpha') ORDER BY score DESC");
        let text = first_col(exec_set(&e, &sql)).join(" ");
        for field in [
            format!("ft_path={path}"),
            "ft_statistics=counters".into(),
            "ft_candidates=2".into(),
            "ft_scored_postings=2".into(),
        ] {
            assert!(text.contains(&field), "{field}: {text}");
        }
    }
}

#[test]
fn fulltext_index_options_replay_and_restart() {
    let dir = tempfile::tempdir_in(crate::util::file::test_temp_dir()).unwrap();
    {
        let e = open_strict_ft_engine(dir.path());
        e.execute("CREATE TABLE ft_cfg(id INT PRIMARY KEY,a TEXT, b TEXT,c TEXT,FULLTEXT fa(a) WITH (min_token_size=2,max_token_size=8,positions=0,stopword_list='skip omit'))").unwrap();
        e.execute("CREATE FULLTEXT INDEX fb ON ft_cfg(b) WITH PARSER ngram WITH (ngram_size=3,stopwords=off)").unwrap();
        e.execute("ALTER TABLE ft_cfg ADD FULLTEXT fc(c) WITH (min_token_size=2,positions=1,position_gap=9,stopwords=0)").unwrap();
        let text = rows_to_strings(exec_set(&e, "SHOW CREATE TABLE ft_cfg"))[0][1].clone();
        assert!(
            text.contains("stopword_list='omit skip'")
                && text.contains("ngram_size=3")
                && text.contains("position_gap=9"),
            "{text}"
        );
        e.execute(&text.replace("ft_cfg", "ft_copy")).unwrap();
        for t in ["ft_cfg", "ft_copy"] {
            e.execute(&format!("INSERT INTO {t} VALUES(1,'aa skip café the','abcd','the cc'),(2,'omit verylongtoken','abc','dd')")).unwrap();
        }
        for options in [
            "positions=2",
            "position_gap=0",
            "min_token_size=9,max_token_size=3",
            "stopwords=0,stopword_list='skip'",
            "ngram_size=3",
            "min_token_size=1,min_token_size=2",
            "unknown=4",
        ] {
            let sql = format!("CREATE FULLTEXT INDEX bad ON ft_cfg(a) WITH ({options})");
            assert_eq!(e.execute(&sql).unwrap_err().code(), 1064, "{sql}");
        }
    }
    let e = open_strict_ft_engine(dir.path());
    for t in ["ft_cfg", "ft_copy"] {
        for (column, query, expected) in [
            ("a", "aa", vec!["1"]),
            ("a", "the", vec!["1"]),
            ("a", "skip", vec![]),
            ("a", "OMIT", vec![]),
            ("a", "verylongtoken", vec![]),
            ("b", "ab", vec![]),
            ("b", "abc", vec!["1", "2"]),
            ("c", "the", vec!["1"]),
        ] {
            let sql =
                format!("SELECT id FROM {t} WHERE MATCH({column}) AGAINST('{query}') ORDER BY id");
            assert_eq!(first_col(exec_set(&e, &sql)), expected, "{sql}");
        }
        let checked = rows_to_strings(exec_set(&e, &format!("CHECK TABLE {t} EXTENDED")));
        assert_eq!(checked[0][3], "OK", "{checked:?}");
    }
}

#[test]
fn fulltext_mixed_preview_highlight_and_explanation() {
    let dir = tempfile::tempdir_in(crate::util::file::test_temp_dir()).unwrap();
    let e = open_strict_ft_engine(dir.path());
    e.execute("CREATE TABLE mixft (id INT PRIMARY KEY, b TEXT, FULLTEXT ft(b) WITH PARSER mixed WITH (min_token_size=2,ngram_size=2,stopwords=0))").unwrap();
    e.execute(
        "INSERT INTO mixft VALUES(1,'Rust数据库<&>Rust'),(2,'Rust数据杂库'),(3,NULL),(4,'other')",
    )
    .unwrap();
    drop(e);
    let e = open_strict_ft_engine(dir.path());
    assert_eq!(
        first_col(exec_set(
            &e,
            r#"SELECT id FROM mixft WHERE MATCH(b) AGAINST('+Rust +数据库' IN BOOLEAN MODE) ORDER BY id"#
        )),
        vec!["1"]
    );
    assert_eq!(
        first_col(exec_set(
            &e,
            "SELECT FT_HIGHLIGHT(b,'数据库 rust') FROM mixft WHERE id=1"
        )),
        vec!["<mark>Rust数据库</mark>&lt;&amp;&gt;<mark>Rust</mark>"]
    );
    assert_eq!(
        first_col(exec_set(
            &e,
            "SELECT FT_HIGHLIGHT(b,'数据库',1) FROM mixft WHERE id=1"
        )),
        vec!["…t<mark>数据库</mark>&lt;…"]
    );
    let preview = exec_set(
        &e,
        "SELECT FT_TOKENS(b), FT_EXPLAIN(b,'rust rust'), MATCH(b) AGAINST('rust') FROM mixft ORDER BY id",
    );
    let as_json =
        |v: &Value| serde_json::from_str::<serde_json::Value>(&v.to_display_string()).unwrap();
    let tokens = as_json(&preview.rows[0][0]);
    assert_eq!(tokens[2]["text"], "据库");
    assert_eq!(tokens[2]["start"], 5);
    assert_eq!(tokens[2]["end"], 7);
    let detail = as_json(&preview.rows[0][1]);
    assert_eq!(detail["terms"][0]["tf"], 2);
    assert_eq!(detail["terms"][0]["df"], 2);
    assert_eq!(detail["documents"], 4);
    for row in preview.rows {
        let score = as_json(&row[1])["score"].as_f64().unwrap();
        let reference = row[2].to_display_string().parse::<f64>().unwrap();
        assert!((score - reference).abs() < 1e-9, "{score} {reference}");
    }
    assert!(matches!(
        exec_set(&e, "SELECT FT_TOKENS(NULL)").rows[0][0],
        Value::Null
    ));
    let inspected = exec_set(&e, "SELECT FT_TOKEN_TRACE('the 中 AI 编程','mixed',2)");
    let inspect = as_json(&inspected.rows[0][0]);
    assert_eq!(inspect[0]["reason"], "stopword");
    assert_eq!(inspect[1]["reason"], "short_ngram");
    assert_eq!(inspect[2]["reason"], "short_word");
    assert_eq!(inspect[3]["reason"], "indexed");
    let sample = exec_set(&e, "SELECT FT_TOKENS('Rust数据库','mixed',2)");
    assert_eq!(as_json(&sample.rows[0][0])[1]["text"], "数据");
}

#[test]
fn fulltext_bm25f_uses_per_field_means_and_union_df() {
    let dir = tempfile::tempdir_in(crate::util::file::test_temp_dir()).unwrap();
    let e = open_test_engine(dir.path());
    e.execute("CREATE TABLE docsft(id INT PRIMARY KEY,t TEXT,b TEXT,FULLTEXT ft(t,b))")
        .unwrap();
    e.execute("INSERT INTO docsft VALUES(1,'rust','rust rust extra'),(2,NULL,'rust'),(3,'extra extra',NULL)").unwrap();
    let rows = exec_set(
        &e,
        "SELECT id,BM25F('rust',t,2,b,1) AS s FROM docsft ORDER BY s DESC,id",
    );
    let idf = (1.0_f64 + 1.5 / 2.5).ln();
    let p = crate::storage::fulltext::bm25::global_params();
    let normalized = 2.0 + 2.0 / (1.0 - p.b + p.b * 3.0 / (4.0 / 3.0));
    let expected = idf * (1.0 + p.k1) * normalized / (normalized + p.k1);
    let actual = rows.rows[0][1].to_display_string().parse::<f64>().unwrap();
    assert!((actual - expected).abs() < 1e-10, "{actual} {expected}");
    assert_eq!(first_col(rows), vec!["1", "2", "3"]);
    for sql in [
        "SELECT BM25F('rust',t,-1,b,1) FROM docsft",
        "SELECT BM25F('rust',t,1,t,1) FROM docsft",
        "SELECT FT_TOKENS('abc','mixed',0)",
    ] {
        assert!(e.execute(sql).is_err(), "{sql}");
    }
}

#[test]
fn fulltext_ranked_window_matches_complete_sort_and_checks_residuals() {
    let dir = tempfile::tempdir_in(crate::util::file::test_temp_dir()).unwrap();
    let e = open_test_engine(dir.path());
    for (name, ddl) in [
        ("ftrank", ""),
        ("ftrankp", " PARTITION BY HASH(id) PARTITIONS 3"),
    ] {
        e.execute(&format!(
            "CREATE TABLE {name}(id INT PRIMARY KEY, tag INT, b TEXT, FULLTEXT ft(b)){ddl}"
        ))
        .unwrap();
        let data = (0..150)
            .map(|id| format!("({id},{},'{} beta')", id % 4, "alpha ".repeat(id % 10 + 1)))
            .collect::<Vec<_>>()
            .join(",");
        e.execute(&format!("INSERT INTO {name} VALUES {data}"))
            .unwrap();
        for condition in [
            "",
            " AND tag=2",
            " AND id>=80 AND tag<2",
            " AND MATCH(b) AGAINST('beta')",
        ] {
            for order in ["s DESC,id DESC", "s ASC,id", "s DESC"] {
                let sql = format!("SELECT id,MATCH(b) AGAINST('alpha') AS s FROM {name} WHERE MATCH(b) AGAINST('alpha'){condition} ORDER BY {order}");
                let reference = rows_to_strings(exec_set(&e, &sql));
                for off in [0, 3, 14, 148] {
                    let limited = format!("{sql} LIMIT 5 OFFSET {off}");
                    let actual = rows_to_strings(exec_set(&e, &limited));
                    let wanted = reference
                        .iter()
                        .skip(off)
                        .take(5)
                        .cloned()
                        .collect::<Vec<_>>();
                    if order == "s DESC" {
                        assert_eq!(
                            actual.iter().map(|r| &r[1]).collect::<Vec<_>>(),
                            wanted.iter().map(|r| &r[1]).collect::<Vec<_>>(),
                            "{limited}"
                        );
                    } else {
                        assert_eq!(actual, wanted, "{limited}");
                    }
                }
            }
        }
    }
    let q = "EXPLAIN ANALYZE SELECT id,MATCH(b) AGAINST('alpha') AS s FROM ftrank WHERE MATCH(b) AGAINST('alpha') ORDER BY s DESC LIMIT 5";
    let trace = first_col(exec_set(&e, q)).join(" ");
    assert!(
        ["ft_rank_goal=5", "ft_rank_rows=5"]
            .iter()
            .all(|expected| trace.split_whitespace().any(|metric| metric == *expected)),
        "{trace}"
    );
    e.execute("UPDATE ftrank SET b='alpha alpha gamma' WHERE tag=1")
        .unwrap();
    e.execute("DELETE FROM ftrank WHERE tag=2").unwrap();
    e.database()
        .check_fulltext_contents(&e.database().table("ftrank").unwrap())
        .unwrap();
}

#[test]
fn fulltext_residual_rank_crosses_windows_and_finishes_ties() {
    let dir = tempfile::tempdir_in(crate::util::file::test_temp_dir()).unwrap();
    let e = open_test_engine(dir.path());
    e.execute("CREATE TABLE peers(id INT PRIMARY KEY, tag INT, b TEXT, FULLTEXT ft(b))")
        .unwrap();
    let data = (0..1800)
        .map(|id| format!("({id},{},'alpha beta')", id % 90))
        .collect::<Vec<_>>()
        .join(",");
    e.execute(&format!("INSERT INTO peers VALUES {data}"))
        .unwrap();
    let sql = "SELECT id,MATCH(b) AGAINST('alpha') AS s FROM peers
               WHERE MATCH(b) AGAINST('alpha') AND tag=0 ORDER BY s DESC,id DESC";
    let query = format!("{sql} LIMIT 3 OFFSET 2");
    let explain = format!("EXPLAIN ANALYZE {query}");
    assert_eq!(first_col(exec_set(&e, &query)), ["1530", "1440", "1350"]);
    let plan = first_col(exec_set(&e, &explain)).join(" ");
    assert!(
        plan.contains("ft_path=postings") && !plan.contains("ft_rank_goal="),
        "{plan}"
    );

    // The extra document has a lower score. The other 1,800 peers
    // now straddle multiple ranked windows before the filter runs.
    e.execute("INSERT INTO peers VALUES (1800,1,'alpha beta beta')")
        .unwrap();
    let plan = first_col(exec_set(&e, &explain)).join(" ");
    assert!(plan.contains("ft_rank_goal=5 "), "{plan}");
    let actual = first_col(exec_set(&e, &query));
    assert_eq!(actual, ["1530", "1440", "1350"]);
    let few = first_col(exec_set(&e, &format!("{sql} LIMIT 5 OFFSET 19")));
    assert_eq!(few, ["0"]);
}

#[test]
fn fulltext_prepared_diagnostics_rebind_to_point_lookup() {
    use crate::engine::api::PreparedSelectMemoState;
    let dir = tempfile::tempdir_in(crate::util::file::test_temp_dir()).unwrap();
    let e = open_test_engine(dir.path());
    e.execute("CREATE TABLE prepft(id INT PRIMARY KEY,b TEXT,FULLTEXT ft(b))")
        .unwrap();
    e.execute("INSERT INTO prepft VALUES(1,'alpha'),(2,'beta beta')")
        .unwrap();
    let mut session = SessionContext::default();
    let sql = "SELECT FT_TOKENS(b), FT_HIGHLIGHT(b,?), FT_EXPLAIN(b,?) FROM prepft WHERE id=?";
    let parsed = e.prepare_cached(&mut session, sql, 3).unwrap();
    let mut state = PreparedSelectMemoState::default();
    for (id, term, hits) in [(1, "alpha", 1), (2, "beta", 2), (1, "beta", 0)] {
        let params = vec![
            Value::String(term.into()),
            Value::String(term.into()),
            Value::Int(id),
        ];
        let response = e
            .execute_prepared_select(&mut session, &mut state, &parsed, sql, &params)
            .unwrap_or_else(|| {
                crate::engine::params::with_params(params, || {
                    e.execute_prepared_statement(&mut session, sql, (*parsed).clone())
                        .unwrap()
                })
            })
            .unwrap()
            .materialize()
            .unwrap();
        let QueryResponse::ResultSet(result) = response else {
            panic!("expected a prepared result set")
        };
        let row = &result.rows[0];
        let json =
            |v: &Value| serde_json::from_str::<serde_json::Value>(&v.to_display_string()).unwrap();
        assert_eq!(json(&row[0]).as_array().unwrap().len(), id as usize);
        assert_eq!(row[1].to_display_string().matches("<mark>").count(), hits);
        assert_eq!(json(&row[2])["terms"][0]["tf"], hits);
    }
}

#[test]
fn fulltext_grouped_having_and_locking_join_scores_remain_bound() {
    let dir = tempfile::tempdir_in(crate::util::file::test_temp_dir()).unwrap();
    let e = open_test_engine(dir.path());
    e.execute("CREATE TABLE groupsft(id INT PRIMARY KEY,g INT,b TEXT,FULLTEXT ft(b))")
        .unwrap();
    e.execute("INSERT INTO groupsft VALUES (1,1,'alpha beta'),(2,1,'gamma'),(3,2,'alpha'),(4,3,NULL),(5,3,'alpha')").unwrap();
    let base = "MATCH(b) AGAINST('alpha')";
    let q = |having: &str| {
        rows_to_strings(exec_set(
            &e,
            &format!("SELECT b,COUNT(*) FROM groupsft GROUP BY b HAVING {having} ORDER BY b"),
        ))
    };
    assert_eq!(q(base), q(&format!("MAX({base})")));
    assert_eq!(q(base).len(), 2);
    for sql in [
        "SELECT m.id,t.id FROM groupsft m JOIN groupsft t ON m.g=t.g WHERE MATCH(m.b) AGAINST('alpha') ORDER BY m.id,t.id",
        "SELECT m.id,t.id,MATCH(m.b) AGAINST('alpha') s,MATCH(t.b) AGAINST('gamma') v FROM groupsft m JOIN groupsft t ON m.g=t.g ORDER BY s DESC,v DESC,m.id,t.id",
        "SELECT m.id,t.id,MATCH(m.b) AGAINST('alpha') s FROM groupsft m LEFT JOIN groupsft t ON m.id=t.id+1 ORDER BY m.id",
    ]{
        let reference = rows_to_strings(exec_set(&e,sql));
        assert!(!reference.is_empty());
        for clause in ["FOR UPDATE","FOR SHARE","FOR UPDATE OF m"]{
            assert_eq!(rows_to_strings(exec_set(&e,&format!("{sql} {clause}"))),reference,"{sql} {clause}");
        }
    }
}

#[test]
fn fulltext_jieba_parser_search_boolean_diagnostics_and_reopen() {
    let dir = tempfile::tempdir_in(crate::util::file::test_temp_dir()).unwrap();
    {
        let e = open_strict_ft_engine(dir.path());
        // Reject ngram_size on jieba parser.
        assert!(
            e.execute(
                "CREATE TABLE bad_j (id INT PRIMARY KEY, s TEXT, FULLTEXT ft (s) WITH PARSER jieba WITH (ngram_size=2))"
            )
            .is_err()
        );
        // Reject 3rd ngram_size arg on FT_TOKENS(..., 'jieba', 2).
        assert!(e.execute("SELECT FT_TOKENS('测试', 'jieba', 2)").is_err());

        e.execute(
            "CREATE TABLE parts (id INT PRIMARY KEY, body TEXT NOT NULL, FULLTEXT KEY ft_body (body) WITH PARSER jieba)",
        )
        .unwrap();
        e.execute(
            "INSERT INTO parts VALUES \
             (1, '内六角圆柱头螺栓 M8 304不锈钢'), \
             (2, '深沟球轴承 SKF-6308 电机主轴 温升过快'), \
             (3, '伺服电机驱动轴 45号钢调质处理'), \
             (4, '汽车底盘车架 粤B12345 焊缝连锡虚焊'), \
             (5, '单独的 轴 字测试')",
        )
        .unwrap();

        let create = rows_to_strings(exec_set(&e, "SHOW CREATE TABLE parts"));
        assert!(
            create[0][1].contains("WITH PARSER `jieba`"),
            "unexpected SHOW CREATE TABLE: {}",
            create[0][1]
        );
        // Round-trip SHOW CREATE TABLE output by replaying it under a new table name.
        let rt_ddl = create[0][1].replacen("`parts`", "`parts_rt`", 1);
        e.execute(&rt_ddl).unwrap();
        e.execute("INSERT INTO parts_rt VALUES (1, '伺服电机驱动轴')")
            .unwrap();
        assert_eq!(
            first_col(exec_set(
                &e,
                "SELECT id FROM parts_rt WHERE MATCH(body) AGAINST('轴')",
            )),
            vec!["1".to_string()]
        );

        // Single-char CJK query hits standalone/suffix '轴' without dropping to short_word.
        let axis = first_col(exec_set(
            &e,
            "SELECT id FROM parts WHERE MATCH(body) AGAINST('轴') ORDER BY id",
        ));
        assert_eq!(axis, vec!["3".to_string(), "5".to_string()]);

        // Multi-char query '主轴' stays precise (zero 1-gram false positives on '驱动轴').
        let spindle = first_col(exec_set(
            &e,
            "SELECT id FROM parts WHERE MATCH(body) AGAINST('主轴') ORDER BY id",
        ));
        assert_eq!(spindle, vec!["2".to_string()]);

        // This sample has no competing rows sharing either token of a code.
        let code = first_col(exec_set(
            &e,
            "SELECT id FROM parts WHERE MATCH(body) AGAINST('SKF-6308') ORDER BY id",
        ));
        assert_eq!(code, vec!["2".to_string()]);
        let plate = first_col(exec_set(
            &e,
            "SELECT id FROM parts WHERE MATCH(body) AGAINST('粤B12345') ORDER BY id",
        ));
        assert_eq!(plate, vec!["4".to_string()]);

        // Boolean conjunction over segmented Chinese compound query.
        let bolt = first_col(exec_set(
            &e,
            "SELECT id FROM parts WHERE MATCH(body) AGAINST('+内六角螺栓' IN BOOLEAN MODE) ORDER BY id",
        ));
        assert_eq!(bolt, vec!["1".to_string()]);

        // Standalone FT_TOKENS & FT_TOKEN_TRACE (including nested overlapping sub-words!).
        for sample in ["内六角圆柱头螺栓 SKF-6308 驱动轴", "中华人民共和国"] {
            for func in ["FT_TOKENS", "FT_TOKEN_TRACE"] {
                let tok_json =
                    first_col(exec_set(&e, &format!("SELECT {func}('{sample}', 'jieba')")));
                let toks: serde_json::Value = serde_json::from_str(&tok_json[0]).unwrap();
                let arr = toks.as_array().unwrap();
                assert!(!arr.is_empty());
                for item in arr {
                    let s = item["start"].as_u64().unwrap() as usize;
                    let end = item["end"].as_u64().unwrap() as usize;
                    let expected: String = sample.chars().skip(s).take(end - s).collect();
                    assert_eq!(
                        item["text"].as_str().unwrap(),
                        expected,
                        "{func}({sample}) span [{s},{end}) mismatch: {item}"
                    );
                }
            }
        }

        // Verify FT_TOKEN_TRACE reports short_word, stopword, and indexed reasons accurately.
        let trace_json = first_col(exec_set(
            &e,
            "SELECT FT_TOKEN_TRACE('a the SKF-6308 驱动轴', 'jieba')",
        ));
        let trace_arr: serde_json::Value = serde_json::from_str(&trace_json[0]).unwrap();
        let reasons: Vec<(&str, &str)> = trace_arr
            .as_array()
            .unwrap()
            .iter()
            .map(|x| (x["text"].as_str().unwrap(), x["reason"].as_str().unwrap()))
            .collect();
        assert_eq!(
            reasons,
            vec![
                ("a", "short_word"),
                ("the", "stopword"),
                ("SKF", "indexed"),
                ("6308", "indexed"),
                ("驱动", "indexed"),
                ("轴", "indexed"),
            ]
        );

        // Custom Chinese stopword_list + case-sensitive collation support.
        e.execute(
            "CREATE TABLE parts_cs (id INT PRIMARY KEY, body TEXT CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_as_cs NOT NULL, \
             FULLTEXT KEY ft_cs (body) WITH PARSER jieba WITH (stopwords=1, stopword_list='测试'))",
        )
        .unwrap();
        e.execute("INSERT INTO parts_cs VALUES (1, '测试 驱动轴 SKF'), (2, '驱动轴 skf')")
            .unwrap();
        assert!(first_col(exec_set(
            &e,
            "SELECT id FROM parts_cs WHERE MATCH(body) AGAINST('测试')",
        ))
        .is_empty());
        assert_eq!(
            first_col(exec_set(
                &e,
                "SELECT id FROM parts_cs WHERE MATCH(body) AGAINST('SKF')",
            )),
            vec!["1".to_string()]
        );

        let hl = first_col(exec_set(
            &e,
            "SELECT FT_HIGHLIGHT(body, 'SKF-6308 主轴', 20) FROM parts WHERE id = 2 AND MATCH(body) AGAINST('SKF-6308 主轴')",
        ));
        assert!(hl[0].contains("<mark>SKF</mark>"), "got {}", hl[0]);
        assert!(hl[0].contains("<mark>主轴</mark>"), "got {}", hl[0]);
    }

    // Reopen from disk to verify persisted FulltextMeta catalog validation for parser='jieba'.
    let e2 = open_strict_ft_engine(dir.path());
    let after = first_col(exec_set(
        &e2,
        "SELECT id FROM parts WHERE MATCH(body) AGAINST('轴') ORDER BY id",
    ));
    assert_eq!(after, vec!["3".to_string(), "5".to_string()]);
}

#[test]
fn fulltext_jieba_span_membership_and_compound_prefix() {
    let dir = tempfile::tempdir_in(crate::util::file::test_temp_dir()).unwrap();
    let e = open_strict_ft_engine(dir.path());
    for positions in [0, 1] {
        for (suffix, predicate) in [("all", ""), ("partial", " WHERE active=1")] {
            let table = format!("j{positions}_{suffix}");
            e.execute(&format!("CREATE TABLE {table}(id INT PRIMARY KEY, body TEXT, active INT, FULLTEXT ft(body) WITH PARSER jieba WITH (positions={positions}){predicate})")).unwrap();
            e.execute(&format!(
                "INSERT INTO {table} VALUES
                (1,'中华人民共和国',0),(2,'华人 人民',1),(3,'北京大学',0),(4,'北京 大学',1),
                (5,'大学 北京',1),(6,'北京 the 大学',0),(7,'北京 北京',1),
                (8,'粤B12345',0),(9,'京B12345',1),(10,'粤C12345',1),
                (11,'粤 北京 B12345',1),(12,'B12345 粤',1),(13,'粤B12',1),
                (14,'北京大学 北京',0),(15,'粤B12345 北京',1),(16,NULL,1)"
            ))
            .unwrap();
            e.execute(&format!("ANALYZE TABLE {table}")).unwrap();
            for (query, ids) in [
                (r#""华人 人民""#, vec![2]),
                (r#""华人 人民"@2"#, vec![2]),
                (r#""中华人民共和国""#, vec![1]),
                (r#""中华人民共和国"@1"#, vec![1]),
                (r#""北京 大学""#, vec![3, 4, 14]),
                (r#""北京 大学"@1"#, vec![]),
                (r#""北京 大学"@2"#, vec![3, 4, 5, 14]),
                (r#""北京 大学"@3"#, vec![3, 4, 5, 6, 14]),
                (r#""北京 the 大学""#, vec![6]),
                (r#""北京 北京"@2"#, vec![7, 14]),
                (r#""北京大学 北京"@2"#, vec![14]),
                (r#""北京大学 北京""#, vec![14]),
                ("粤B123*", vec![8, 15]),
                ("粤B1*", vec![8, 13, 15]),
                ("+粤B123* +北京", vec![15]),
                ("+北京 -粤B123*", vec![3, 4, 5, 6, 7, 11, 14]),
                ("粤B123* 华人", vec![1, 2, 8, 15]),
                ("+(粤B123* 华人)", vec![1, 2, 8, 15]),
            ] {
                let expr = format!("MATCH(body) AGAINST('{query}' IN BOOLEAN MODE)");
                let expected: Vec<_> = ids.iter().map(ToString::to_string).collect();
                for condition in [expr.clone(), format!("({expr}) > 0")] {
                    let sql = format!("SELECT id FROM {table} WHERE {condition} ORDER BY id");
                    assert_eq!(first_col(exec_set(&e, &sql)), expected, "{sql}");
                }
            }
        }
    }
}

#[test]
fn fulltext_jieba_mixed_codes_distinguish_natural_and_boolean_search() {
    let dir = tempfile::tempdir_in(crate::util::file::test_temp_dir()).unwrap();
    let e = open_strict_ft_engine(dir.path());
    e.execute(
        "CREATE TABLE codes(id INT PRIMARY KEY, body TEXT, FULLTEXT ft(body) WITH PARSER jieba)",
    )
    .unwrap();
    e.execute("INSERT INTO codes VALUES(1,'SKF-6308'),(2,'SKF-6208'),(3,'ABC-6308'),(4,'粤B12345'),(5,'粤A12345'),(6,'京B12345'),(7,'主轴'),(8,'轴承'),(9,'驱动轴'),(10,'轴'),(11,'变速器'),(12,'变速箱')").unwrap();
    for (query, expected) in [
        ("'SKF-6308'", vec!["1", "2", "3"]),
        ("'\"SKF-6308\"' IN BOOLEAN MODE", vec!["1"]),
        ("'粤B12345'", vec!["4", "5", "6"]),
        ("'粤B12345' IN BOOLEAN MODE", vec!["4"]),
        ("'轴'", vec!["9", "10"]),
        ("'主轴'", vec!["7"]),
        ("'变速箱'", vec!["11", "12"]),
        ("'变速箱' IN BOOLEAN MODE", vec!["12"]),
    ] {
        let sql = format!("SELECT id FROM codes WHERE MATCH(body) AGAINST({query}) ORDER BY id");
        assert_eq!(first_col(exec_set(&e, &sql)), expected, "{sql}");
    }
}

#[test]
fn fulltext_jieba_parallel_build_dml_rollback_and_reopen() {
    let dir = tempfile::tempdir_in(crate::util::file::test_temp_dir()).unwrap();
    let ids = |e: &StorageQueryEngine, query: &str| {
        let sql = format!(
            "SELECT id FROM parts WHERE MATCH(a,b) AGAINST('{query}' IN BOOLEAN MODE) ORDER BY id"
        );
        first_col(exec_set(e, &sql))
    };
    {
        let e = open_strict_ft_engine(dir.path());
        e.execute("CREATE TABLE parts(id INT PRIMARY KEY,a LONGTEXT,b TEXT)")
            .unwrap();
        e.execute("INSERT INTO parts VALUES(1,'北京','大学'),(2,'北京大学','粤B12345'),(3,'中华人民共和国','主轴')").unwrap();
        let large = "测试 北京大学 ".repeat(1600);
        e.execute(&format!("INSERT INTO parts VALUES(4,'{large}','长文本')"))
            .unwrap();
        e.execute("CREATE /*+ PARALLEL(2) */ FULLTEXT INDEX ft ON parts(a,b) WITH PARSER jieba")
            .unwrap();
        assert_eq!(ids(&e, "\"北京 大学\""), ["2", "4"]);
        assert_eq!(ids(&e, "\"北京 大学\"@100"), ["2", "4"]);
        let mut writer = crate::engine::api::SessionContext::default();
        for sql in [
            "BEGIN",
            "UPDATE parts SET a='华人 人民' WHERE id=2",
            "SAVEPOINT s",
            "DELETE FROM parts WHERE id=3",
            "ROLLBACK TO SAVEPOINT s",
            "ROLLBACK",
        ] {
            e.execute_with_session(&mut writer, sql).unwrap();
        }
        assert_eq!(ids(&e, "\"北京 大学\""), ["2", "4"]);
        assert_eq!(ids(&e, "主轴"), ["3"]);
        e.execute("UPDATE parts SET a='华人 人民', b='京B12345' WHERE id=2")
            .unwrap();
        e.execute("DELETE FROM parts WHERE id=3").unwrap();
        e.execute("INSERT INTO parts VALUES(5,'北京大学','粤B12346')")
            .unwrap();
        assert_eq!(ids(&e, "粤B123*"), ["5"]);
        assert_eq!(ids(&e, "\"华人 人民\""), ["2"]);
        let checked = rows_to_strings(exec_set(&e, "CHECK TABLE parts EXTENDED"));
        assert_eq!(checked[0][3], "OK", "{checked:?}");
    }
    let e = open_strict_ft_engine(dir.path());
    assert_eq!(ids(&e, "\"北京 大学\""), ["4", "5"]);
    assert_eq!(ids(&e, "粤B123*"), ["5"]);
    assert!(ids(&e, "主轴").is_empty());
    let checked = rows_to_strings(exec_set(&e, "CHECK TABLE parts EXTENDED"));
    assert_eq!(checked[0][3], "OK", "{checked:?}");
}

#[test]
fn fulltext_jieba_limit_fails_atomically() {
    let dir = tempfile::tempdir_in(crate::util::file::test_temp_dir()).unwrap();
    let e = open_strict_ft_engine(dir.path());
    e.execute(
        "CREATE TABLE limits_j(id INT PRIMARY KEY,b LONGTEXT,FULLTEXT ft(b) WITH PARSER jieba)",
    )
    .unwrap();
    let huge = "中".repeat(65537);
    for sql in [
        format!("INSERT INTO limits_j VALUES(1,'北京大学'),(2,'{huge}')"),
        format!("SELECT FT_TOKENS('{huge}','jieba')"),
        format!("SELECT id FROM limits_j WHERE MATCH(b) AGAINST('{huge}')"),
    ] {
        let err = e
            .execute(&sql)
            .and_then(QueryResponse::materialize)
            .unwrap_err();
        assert_eq!(err.code(), 1406, "{err}");
    }
    assert_eq!(
        first_col(exec_set(&e, "SELECT COUNT(*) FROM limits_j")),
        ["0"]
    );
    e.execute("INSERT INTO limits_j VALUES(1,'北京大学')")
        .unwrap();
    assert_eq!(
        first_col(exec_set(
            &e,
            "SELECT id FROM limits_j WHERE MATCH(b) AGAINST('北京')"
        )),
        ["1"]
    );
}

#[test]
fn fulltext_jieba_prepared_partition_phrases_and_prefixes() {
    use crate::engine::api::QueryEngine;
    let dir = tempfile::tempdir_in(crate::util::file::test_temp_dir()).unwrap();
    let e = open_strict_ft_engine(dir.path());
    e.execute("CREATE TABLE jparts(id INT PRIMARY KEY, body TEXT CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_as_cs, FULLTEXT ft(body) WITH PARSER jieba WITH (stopword_list='测试')) PARTITION BY HASH(id) PARTITIONS 2").unwrap();
    e.execute("INSERT INTO jparts VALUES(1,'北京 测试 大学 粤B12345'),(2,'北京大学 粤b12345'),(3,'北京 大学'),(4,'北京 上海 大学')").unwrap();
    let mut session = SessionContext::default();
    let sql =
        "SELECT id FROM jparts WHERE MATCH(body) AGAINST(? IN BOOLEAN MODE) ORDER BY id LIMIT 5";
    let planned = e.prepare_cached(&mut session, sql, 1).unwrap();
    for (query, expected) in [
        ("B12*", vec!["1"]),
        ("b12*", vec!["2"]),
        ("粤B12*", vec!["1"]),
        ("粤b12*", vec!["2"]),
        ("\"北京 测试 大学\"", vec!["1"]),
        ("\"北京 大学\"", vec!["2", "3"]),
        ("\"北京 大学\"@2", vec!["2", "3"]),
        ("\"北京 大学\"@3", vec!["1", "2", "3", "4"]),
        ("测试", vec![]),
        ("+北京 -粤b12*", vec!["1", "3", "4"]),
    ] {
        let result =
            crate::engine::params::with_params(vec![Value::String(query.to_string())], || {
                e.execute_prepared_statement(&mut session, sql, (*planned).clone())
                    .unwrap()
            })
            .unwrap();
        let QueryResponse::ResultSet(result) = result.materialize().unwrap() else {
            panic!("expected result set")
        };
        assert_eq!(first_col(result), expected, "query={query}");
    }
}

#[test]
fn fulltext_jieba_primary_reduces_expansions_without_changing_postings() {
    let dir = tempfile::tempdir_in(crate::util::file::test_temp_dir()).unwrap();
    let e = open_strict_ft_engine(dir.path());
    for (name, parser) in [
        ("bad_default", "WITH (query_mode='primary')"),
        ("bad_mixed", "WITH PARSER mixed WITH (query_mode='primary')"),
        ("bad_gram", "WITH PARSER ngram WITH (query_mode='search')"),
        ("bad_name", "WITH PARSER jieba WITH (query_mode='exact')"),
        ("bad_type", "WITH PARSER jieba WITH (query_mode=1)"),
        (
            "bad_dup",
            "WITH PARSER jieba WITH (query_mode='primary', query_mode='search')",
        ),
    ] {
        assert!(
            e.execute(&format!(
                "CREATE TABLE {name}(b TEXT,FULLTEXT ft(b) {parser})"
            ))
            .is_err(),
            "{parser}"
        );
    }
    e.execute("CREATE TABLE legacy_j(id INT PRIMARY KEY,b TEXT,FULLTEXT ft(b) WITH PARSER jieba WITH (query_mode='search'))").unwrap();
    e.execute("CREATE TABLE precise_j(id INT PRIMARY KEY,b TEXT)")
        .unwrap();
    e.execute(
        "CREATE FULLTEXT INDEX ft ON precise_j(b) WITH PARSER jieba WITH (query_mode='PRIMARY')",
    )
    .unwrap();
    let ddl = rows_to_strings(exec_set(&e, "SHOW CREATE TABLE precise_j"))[0][1].clone();
    assert!(ddl.contains("query_mode='primary'"), "{ddl}");
    e.execute(&ddl.replacen("`precise_j`", "`replay_j`", 1))
        .unwrap();
    for name in ["legacy_j", "precise_j", "replay_j"] {
        e.execute(&format!("INSERT INTO {name} VALUES(1,'变速箱'),(2,'变速器'),(3,'变速'),(4,'北京大学'),(5,'北京 大学'),(6,'其他'),(7,'北京')")).unwrap();
        e.execute(&format!("ANALYZE TABLE {name}")).unwrap();
    }
    drop(e);
    let e = open_strict_ft_engine(dir.path());
    let tokens = |name: &str| {
        first_col(exec_set(
            &e,
            &format!("SELECT FT_TOKENS(b) FROM {name} ORDER BY id"),
        ))
    };
    let query = |name: &str, term: &str| {
        first_col(exec_set(
            &e,
            &format!("SELECT id FROM {name} WHERE MATCH(b) AGAINST({term}) ORDER BY id"),
        ))
    };
    assert_eq!(query("legacy_j", "'变速箱'"), ["1", "2", "3"]);
    for name in ["precise_j", "replay_j"] {
        assert_eq!(tokens(name), tokens("legacy_j"));
        assert_eq!(query(name, "'变速箱'"), ["1"]);
        assert_eq!(query(name, "'变速'"), ["1", "2", "3"]);
        assert_eq!(query(name, "'变速箱 北京大学'"), ["1", "4"]);
        assert_eq!(query(name, "'北京大学'"), ["4"]);
        assert_eq!(query(name, "'\"北京 大学\"' IN BOOLEAN MODE"), ["4", "5"]);
        assert_eq!(query(name, "'北京大学' IN BOOLEAN MODE"), ["4"]);
        assert_eq!(query(name, "'北京*' IN BOOLEAN MODE"), ["4", "5", "7"]);
        let highlight = first_col(exec_set(
            &e,
            &format!("SELECT FT_HIGHLIGHT(b,'变速箱') FROM {name} WHERE id<=2 ORDER BY id"),
        ));
        assert_eq!(highlight, ["<mark>变速箱</mark>", "变速器"]);
        let result=exec_set(&e,&format!("SELECT id,FT_EXPLAIN(b,'变速箱'),MATCH(b) AGAINST('变速箱') FROM {name} ORDER BY id"));
        for row in result.rows {
            let explanation: serde_json::Value =
                serde_json::from_str(&row[1].to_display_string()).unwrap();
            let score = row[2].to_display_string().parse::<f64>().unwrap();
            assert_eq!(explanation["terms"].as_array().unwrap().len(), 1);
            assert!((explanation["score"].as_f64().unwrap() - score).abs() < 1e-9);
            assert_eq!(score > 0., row[0].to_display_string() == "1");
        }
        e.execute(&format!("UPDATE {name} SET b='变速箱 北京大学' WHERE id=2"))
            .unwrap();
        e.execute(&format!("DELETE FROM {name} WHERE id=1"))
            .unwrap();
        assert_eq!(query(name, "'变速箱'"), ["2"]);
        assert_eq!(
            rows_to_strings(exec_set(&e, &format!("CHECK TABLE {name} EXTENDED")))[0][3],
            "OK"
        );
    }
}

#[test]
fn fulltext_jieba_primary_heap_prepared_and_collation() {
    use crate::engine::api::QueryEngine;
    let dir = tempfile::tempdir_in(crate::util::file::test_temp_dir()).unwrap();
    let e = open_strict_ft_engine(dir.path());
    e.execute("CREATE TABLE qj(id INT PRIMARY KEY,b TEXT CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_as_cs,active INT)").unwrap();
    e.execute("INSERT INTO qj VALUES(1,'北京大学 SKF',0),(2,'北京 skf',1),(3,'上海市',1),(4,'上海',1),(5,'粤B12345',1)").unwrap();
    e.execute("ALTER TABLE qj ADD FULLTEXT ft(b) WITH PARSER jieba WITH (query_mode='primary',positions=0,stopword_list='上海市') WHERE active=1").unwrap();
    let mut session = SessionContext::default();
    let sql = "SELECT id FROM qj WHERE MATCH(b) AGAINST(?) ORDER BY id LIMIT 5";
    let planned = e.prepare_cached(&mut session, sql, 1).unwrap();
    for (query, expected) in [
        ("北京大学", vec!["1"]),
        ("北京", vec!["1", "2"]),
        ("上海市", vec![]),
        ("SKF", vec!["1"]),
        ("skf", vec!["2"]),
        ("粤", vec!["5"]),
        ("AI", vec![]),
        ("北京大学", vec!["1"]),
    ] {
        let result = crate::engine::params::with_params(vec![Value::String(query.into())], || {
            e.execute_prepared_statement(&mut session, sql, (*planned).clone())
                .unwrap()
        })
        .unwrap();
        let QueryResponse::ResultSet(set) = result.materialize().unwrap() else {
            panic!("expected result")
        };
        assert_eq!(first_col(set), expected, "{query}");
    }
    assert!(first_col(exec_set(
        &e,
        "SELECT id FROM qj WHERE active=1 AND MATCH(b) AGAINST('北京大学') LIMIT 1"
    ))
    .is_empty());
    assert!(first_col(exec_set(
        &e,
        "SELECT id FROM qj WHERE MATCH(b) AGAINST('上海市' WITH QUERY EXPANSION)"
    ))
    .is_empty());
}

#[test]
fn fulltext_jieba_primary_bm25f_and_disabled_positions() {
    let dir = tempfile::tempdir_in(crate::util::file::test_temp_dir()).unwrap();
    let e = open_strict_ft_engine(dir.path());
    e.execute("CREATE TABLE primary_fields(id INT PRIMARY KEY,t TEXT,b TEXT,FULLTEXT ft(t,b) WITH PARSER jieba WITH (query_mode='primary',positions=0))").unwrap();
    e.execute("INSERT INTO primary_fields VALUES(1,'北京大学','招生'),(2,'北京','大学'),(3,'其他','北京大学'),(4,'大学','文档')").unwrap();
    let scores=exec_set(&e,"SELECT id,BM25F('北京大学',t,2,b,1),MATCH(t,b) AGAINST('北京大学') FROM primary_fields ORDER BY id");
    for row in scores.rows {
        let positive = matches!(row[0], Value::Int(1 | 3));
        for score in &row[1..] {
            assert_eq!(
                score.to_display_string().parse::<f64>().unwrap() > 0.0,
                positive,
                "{row:?}"
            );
        }
    }
    for query in [r#""北京 大学""#, r#""北京 大学"@2"#] {
        let sql=format!("SELECT id FROM primary_fields WHERE MATCH(t,b) AGAINST('{query}' IN BOOLEAN MODE) ORDER BY id");
        assert_eq!(first_col(exec_set(&e, &sql)), ["1", "3"]);
    }
}
