// The released catalog has no expression-kernel version. Validate affected
// persisted values and keys against the recovered rows on each open, without
// marking the directory or rejecting schemas just for using these functions.
impl Database {
    fn validate_release_expressions(&self) -> Result<(), QueryError> {
        // Inspect one descriptor at a time without populating the live
        // catalog cache or changing which tables start cold.
        let mut after = String::new();
        loop {
            let next = self
                .catalog_read()?
                .tables
                .range((
                    std::ops::Bound::Excluded(after.clone()),
                    std::ops::Bound::Unbounded,
                ))
                .find(|(_, table)| !table.system)
                .map(|(key, header)| (key.clone(), Arc::clone(header)));
            let Some((key, header)) = next else { break };
            let table = if header.columns.is_empty() {
                self.decode_table_descriptor_rows(header.id)?.ok_or_else(|| {
                    error(crate::error::catalog::ER_GET_ERRNO,
                        format!("missing table descriptor during expression validation for {key}"))
                })?
            } else {
                header
            };
            let mut generated = Vec::new();
            let mut checks = Vec::new();
            let mut verify_keys = false;
            for (i, column) in table.columns.iter().enumerate() {
                if let Some(sql) = &column.generated_expr {
                    if release_expression_changed(sql)?
                        || matches!(column.data_type, DataTypeKind::Decimal { .. })
                            && column.generated_column_names.iter().any(|name| {
                                table.column_index(name).is_ok_and(|index| {
                                    matches!(table.columns[index].data_type, DataTypeKind::Float { .. })
                                })
                            })
                    {
                        generated.push(i);
                    }
                }
            }
            for index in table.iter_public_indexes() {
                for expression in index.key_expressions.iter().flatten() {
                    verify_keys |= release_expression_changed(&expression.expr_sql)?;
                }
                if let Some(predicate) = &index.predicate {
                    verify_keys |= release_expression_changed(&predicate.expr_sql)?;
                }
            }
            for check in &table.check_constraints {
                if check.enforced && release_expression_changed(&check.expr)? {
                    checks.push(check);
                }
            }
            if let Some(partition) = &table.partitioning {
                if !partition.expr_sql.is_empty() {
                    verify_keys |= release_expression_changed(&partition.expr_sql)?;
                }
                if let Some(sub) = &partition.subpartitioning {
                    if !sub.expr_sql.is_empty() {
                        verify_keys |= release_expression_changed(&sub.expr_sql)?;
                    }
                }
            }
            let mismatch = |object: &str| error(crate::error::catalog::ER_GET_ERRNO,
                format!("physical upgrade requires expression migration for {}.{} ({object}). Preserve this directory and use the original binary to rebuild affected objects or export base rows. See docs/changing-versions.md", table.database, table.name));
            if !generated.is_empty() || !checks.is_empty() {
                let snapshot = StorageReadSnapshot::new(self);
                for sid in table.storage_ids() {
                    let pages = self.with_heap_read(sid, |heap| heap.page_count())?;
                    for page in 0..pages {
                        crate::engine::cancel::check_cancelled()?;
                        for mut row in self.scan_rows_storage_range(&table, sid, snapshot.txn, page, page + 1)? {
                            Self::pad_full_row_to_schema(&mut row.values, &table);
                            for &i in &generated {
                                if generated_column_value(&table, i, &row.values)? != row.values[i] {
                                    return Err(mismatch(&table.columns[i].name));
                                }
                            }
                            for check in &checks {
                                if !check_constraint_passes(&table, check, &row.values)? {
                                    return Err(mismatch(&check.name));
                                }
                            }
                        }
                    }
                }
            }
            if verify_keys || !generated.is_empty() {
                self.check_storage_contents(&table, &table.storage_ids(), false, false)
                    .map_err(|err| err.map_message(|message| format!(
                        "persisted expression migration check for {}.{} failed: {message}. Preserve the directory and see docs/changing-versions.md",
                        table.database, table.name)))?;
            }
            after = key;
        }
        Ok(())
    }
}

fn release_expression_changed(sql: &str) -> Result<bool, QueryError> {
    let expr = crate::parser::parse_catalog_expr(sql).map_err(|err| {
        error(
            crate::error::catalog::ER_GET_ERRNO,
            format!("cannot validate persisted expression upgrade: {err}"),
        )
    })?;
    Ok(crate::parser::visit::try_for_each_expr(&expr, |expr| {
        if let crate::parser::Expr::Function { name, args, .. } = expr {
            let changed = match name.to_ascii_uppercase().as_str() {
                "CAST" => matches!(args.get(1), Some(crate::parser::Expr::Literal(crate::parser::Literal::String(target))) if target.eq_ignore_ascii_case("DECIMAL")),
                "DATE_ADD" | "DATE_SUB" | "ADDDATE" | "SUBDATE" | "TIMESTAMPADD" | "YEARWEEK" => true,
                "CHAR_USING" => matches!(args.get(1), Some(crate::parser::Expr::Literal(crate::parser::Literal::String(charset))) if matches!(charset.to_ascii_lowercase().as_str(), "ucs2" | "utf16" | "utf16le" | "utf32")),
                _ => false,
            };
            if changed { return Err(()); }
        }
        Ok(true)
    }).is_err())
}
