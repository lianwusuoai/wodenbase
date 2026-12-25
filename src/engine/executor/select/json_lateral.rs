//! Statement-local execution of implicitly lateral JSON_TABLE sources.
use super::super::mem_budget::ScopedCharge;
use super::*;
use crate::engine::api::{ResultChunk, ResultCursor, SqlWarnings, StreamingResultSet};
use crate::parser::JoinType;

// Only the parser's column-preserving charset wrappers are eligible. In
// particular, an arbitrary expression under COLLATE may have side effects.
fn is_domain_column(item: &SelectItem) -> bool {
    let SelectItem::Expr {
        expr,
        alias: Some(alias),
    } = item
    else {
        return false;
    };
    let mut value = expr;
    for function in ["COLLATE", "CONVERT_USING"] {
        if let Expr::Function {
            name,
            args,
            distinct: false,
        } = value
        {
            if name == function && matches!(args.as_slice(), [_, Expr::Literal(Literal::String(_))])
            {
                value = &args[0];
            }
        }
    }
    matches!(value, Expr::Identifier(name) if name == alias)
}

/// The parser emits a wildcard scan, optionally inside a non-mergeable
/// character-domain projection. Never unwrap an arbitrary lateral SELECT.
fn source(derived: &SubQuery) -> Option<&JsonTableSource> {
    let body = derived.as_select()?;
    let scan = if body.json_table.is_some() {
        body
    } else {
        if !body.no_merge
            || body.from.len() != 1
            || !body.joins.is_empty()
            || body.selection.is_some()
            || !body.group_by.is_empty()
            || body.having.is_some()
            || !body.order_by.is_empty()
            || body.limit.is_some()
            || body.offset.is_some()
            || body.distinct
            || body.for_update
            || body.lock_clause.is_some()
            || body.rls_security_context.is_some()
            || body.rls_expression_settings.is_some()
            || body.projection.is_empty()
            || !body.projection.iter().all(is_domain_column)
        {
            return None;
        }
        body.derived.as_ref()?.as_select()?
    };
    let source = scan.json_table.as_ref()?;
    (matches!(scan.projection.as_slice(), [SelectItem::Wildcard])
        && scan.selection.is_none()
        && planner::expr_is_deterministic(&source.expr))
    .then_some(source)
}

/// Move whole AND terms only. The left input survives INNER/CROSS/LEFT
/// without null-extension. Keep volatile expressions and mixed scopes on
/// the ordinary path, and never split a disjunction across the join.
pub(super) fn take_scan_filter(db: &Database, stmt: &mut Select) -> Option<Expr> {
    let filter = stmt.selection.as_ref()?;
    let [table] = stmt.from.as_slice() else {
        return None;
    };
    if !stmt.joins.first().is_some_and(|join| join.lateral)
        || stmt.derived.is_some()
        || stmt.pruned_join_wildcard
        || stmt.rls_security_context.is_some()
        || stmt.rls_expression_settings.is_some()
        || table.has_table_function()
        || table.system_time.is_some()
        || table.sample.is_some()
        || is_system_table_query(&table.name)
        || super::super::cte::has_cte(&table.name)
        || !planner::expr_is_deterministic(filter)
    {
        return None;
    }
    let schema = db.table(&table.name).ok()?;
    let alias = table
        .alias
        .as_deref()
        .unwrap_or_else(|| table.name.rsplit('.').next().unwrap_or(&table.name));
    let mut right_names = Vec::new();
    for join in &stmt.joins {
        if !join.lateral
            || !matches!(
                join.join_type,
                JoinType::Inner | JoinType::Cross | JoinType::Left
            )
            || join.natural
            || !join.using_columns.is_empty()
            || join
                .condition
                .as_ref()
                .is_some_and(|on| !planner::expr_is_deterministic(on))
            || join
                .table
                .alias
                .as_deref()
                .unwrap_or(&join.table.name)
                .eq_ignore_ascii_case(alias)
        {
            return None;
        }
        let json = source(join.derived.as_ref()?)?;
        planner::json_table_column_names(&json.columns, &mut right_names);
    }
    let mut terms = Vec::new();
    collect_top_level_and(filter, &mut terms);
    let (pushed, residual): (Vec<_>, Vec<_>) = terms.into_iter().cloned().partition(|term| {
        crate::parser::visit::try_inspect_value_expr(term, |node| {
            let ok = match node {
                Expr::Identifier(name) => {
                    schema.column_index(name).is_ok()
                        && !right_names.iter().any(|n| n.eq_ignore_ascii_case(name))
                }
                Expr::CompoundIdentifier(parts) => matches!(parts.as_slice(), [q, name]
                    if q.eq_ignore_ascii_case(alias) && schema.column_index(name).is_ok()),
                Expr::Literal(_)
                | Expr::BoundValue(_)
                | Expr::Placeholder(_)
                | Expr::Unary { .. }
                | Expr::Binary { .. }
                | Expr::IsNull(_)
                | Expr::IsNotNull(_)
                | Expr::InList { .. }
                | Expr::Between { .. }
                | Expr::Like { .. }
                | Expr::Case { .. } => true,
                Expr::Function { name, .. } => !planner::is_aggregate_function(name),
                _ => false,
            };
            ok.then_some(true).ok_or(())
        })
        .is_ok()
    });
    let pushed = planner::combine_conjuncts(pushed)?;
    stmt.selection = planner::combine_conjuncts(residual);
    Some(pushed)
}

/// A final, non-aggregating join can write these outputs without ever
/// materializing the (often much larger) concatenated row. Bind against the
/// normal joined schema, including aliases and ambiguity checks.
struct OutputField {
    index: usize,
    if_null: Option<(Value, crate::engine::expr_type::ExprType)>,
}

fn utf8_collated_field(expr: &Expr) -> Option<&Expr> {
    let Expr::Function {
        name,
        args,
        distinct: false,
    } = expr
    else {
        return None;
    };
    let [field, Expr::Literal(Literal::String(collation))] = args.as_slice() else {
        return None;
    };
    (name.eq_ignore_ascii_case("COLLATE")
        && crate::charset::resolve_collation(collation).ok()?.charset == "utf8mb4")
        .then_some(field)
}

// Only these declarations always produce String or NULL, including for
// DEFAULT and EXISTS. Binary and other charset conversions must still run.
fn string_column(column: &JsonTableColumnDef) -> bool {
    use crate::parser::DataType;
    matches!(
        column,
        JsonTableColumnDef::Named {
            data_type: DataType::Char(_) | DataType::VarChar(_),
            ..
        }
    )
}

fn identity_projection(items: &[SelectItem], columns: &[JsonTableColumnDef]) -> bool {
    items.len() == columns.len()
        && items.iter().zip(columns).all(|(item, column)| {
            let name = match column {
                JsonTableColumnDef::Named { name, .. }
                | JsonTableColumnDef::Ordinality { name } => name,
                JsonTableColumnDef::Nested { .. } => return false,
            };
            let SelectItem::Expr { expr, .. } = item else {
                return false;
            };
            let field = if string_column(column) {
                utf8_collated_field(expr).unwrap_or(expr)
            } else {
                expr
            };
            matches!(field, Expr::Identifier(id) if id == name)
        })
}

fn bind_output(
    items: &[SelectItem],
    left: &PlanRow,
    right: &MaterializedSource,
    raw_columns: &[JsonTableColumnDef],
) -> Option<Vec<OutputField>> {
    let mut fields: Vec<_> = left
        .fields
        .iter()
        .map(|field| PlanField {
            meta: field.meta.clone(),
            value: Value::Null,
        })
        .collect();
    fields.extend(null_right_fields(right));
    let sample = PlanRow::from_fields(fields);
    let mut output = Vec::with_capacity(items.len());
    for item in items {
        let SelectItem::Expr { expr, .. } = item else {
            // Mirror the materialized join's wildcard order and alias rules.
            for (index, field) in sample.fields.iter().enumerate() {
                if let SelectItem::QualifiedWildcard(qualifier) = item {
                    if !field
                        .alias
                        .as_deref()
                        .is_some_and(|alias| alias.eq_ignore_ascii_case(qualifier))
                    {
                        continue;
                    }
                }
                output.push(OutputField {
                    index,
                    if_null: None,
                });
            }
            continue;
        };
        let collated = utf8_collated_field(expr);
        let (field, if_null) = match expr {
            Expr::Function {
                name,
                args,
                distinct: false,
            } if name.eq_ignore_ascii_case("IFNULL") => {
                let [field, Expr::Literal(default)] = args.as_slice() else {
                    return None;
                };
                use crate::engine::expr_type::{aggregate_branch_types, ExprTypeKind};
                let domain = aggregate_branch_types(
                    plan::plan_bound_expr_type(field, &sample),
                    plan::plan_bound_expr_type(&args[1], &sample),
                );
                // Numeric IFNULL uses the ordinary result coercion. Text
                // and temporal domains have additional formatting rules.
                if !matches!(
                    domain.kind,
                    ExprTypeKind::Integer { .. }
                        | ExprTypeKind::Decimal { .. }
                        | ExprTypeKind::Float { .. }
                ) {
                    return None;
                }
                (
                    field,
                    Some((crate::engine::expr::literal_value(default), domain)),
                )
            }
            _ => (collated.unwrap_or(expr), None),
        };
        let (qualifier, name) = match field {
            Expr::Identifier(name) => (None, name),
            Expr::CompoundIdentifier(parts) => {
                (parts.iter().rev().nth(1).map(String::as_str), parts.last()?)
            }
            _ => return None,
        };
        let index = sample
            .schema
            .resolve_index(&sample.fields, qualifier, name)
            .ok()?;
        if collated.is_some()
            && !string_column(raw_columns.get(index.checked_sub(left.fields.len())?)?)
        {
            return None;
        }
        output.push(OutputField { index, if_null });
    }
    Some(output)
}

fn project_output(fields: &[OutputField], left: &PlanRow, right: &[Value]) -> Vec<Value> {
    fields
        .iter()
        .map(|field| {
            let value = if field.index < left.fields.len() {
                &left.fields[field.index].value
            } else {
                &right[field.index - left.fields.len()]
            };
            match (value, &field.if_null) {
                (Value::Null, Some((default, _))) => default.clone(),
                _ => value.clone(),
            }
        })
        .collect()
}

fn emit_output(
    fields: &[OutputField],
    left: &PlanRow,
    right: &[Value],
    rows: &mut Vec<Vec<Value>>,
    charge: &mut super::super::mem_budget::ScopedCharge,
) -> Result<(), QueryError> {
    let row = project_output(fields, left, right);
    charge.add_non_spillable(super::super::mem_budget::estimate_row_bytes(&row))?;
    rows.push(row);
    Ok(())
}

pub(super) struct JsonLateral<'a> {
    source: &'a JsonTableSource,
    document: CompiledPlanExpr,
    projection: Option<(PlanProjectionProgram, PlanRow)>,
    metadata: MaterializedSource,
}

impl<'a> JsonLateral<'a> {
    pub(super) fn prepare(
        db: &Database,
        table: &TableRef,
        derived: &'a SubQuery,
        sample: &PlanRow,
    ) -> Result<Option<Self>, QueryError> {
        let Some(source) = source(derived) else {
            return Ok(None);
        };
        let body = derived.as_select().unwrap();
        let mut columns = describe_subquery_columns(db, derived)?;
        publish_derived_columns(table, derived, &[], &mut columns)?;
        let alias = table.alias.clone().unwrap_or_else(|| table.name.clone());
        let metadata = MaterializedSource {
            alias: alias.clone(),
            table_name: alias,
            columns,
            rows: SourceRows::Owned(Vec::new()),
        };
        // Evaluate the original projection on the raw typed fields, including
        // CONVERT_USING for non-UTF8 charsets. Its metadata is described above
        // through the same derived boundary used for empty inputs and PREPARE.
        let projection = if let Some(scan) = &body.derived {
            validate_select_static_collations(body)?;
            if identity_projection(&body.projection, &source.columns) {
                None
            } else {
                let mut raw = describe_subquery_columns(db, scan)?;
                publish_derived_columns(&body.from[0], scan, &[], &mut raw)?;
                let input = MaterializedSource {
                    alias: body.from[0]
                        .alias
                        .clone()
                        .unwrap_or_else(|| body.from[0].name.clone()),
                    table_name: body.from[0].name.clone(),
                    columns: raw,
                    rows: SourceRows::Owned(Vec::new()),
                };
                let row = null_plan_row_for_sources(&[input]);
                let program = PlanProjectionProgram::compile_once(&row, &body.projection);
                Some((program, row))
            }
        } else {
            None
        };
        Ok(Some(Self {
            source,
            document: CompiledPlanExpr::compile_once(
                &source.expr,
                &input_schema_for_plan_row(sample),
            ),
            projection,
            metadata,
        }))
    }

    fn output_fields(&self, items: &[SelectItem], left: &PlanRow) -> Option<Vec<OutputField>> {
        let raw = if self.projection.is_none()
            && !self
                .source
                .columns
                .iter()
                .any(|column| matches!(column, JsonTableColumnDef::Nested { .. }))
        {
            self.source.columns.as_slice()
        } else {
            &[]
        };
        bind_output(items, left, &self.metadata, raw)
    }

    pub(super) fn join(
        mut self,
        rows: Vec<PlanRow>,
        kind: JoinType,
        condition: Option<&Expr>,
        charge: &mut super::super::mem_budget::ScopedCharge,
        terminal: Option<(&[SelectItem], &mut Vec<Vec<Value>>)>,
    ) -> Result<(Vec<PlanRow>, MaterializedSource), QueryError> {
        let metas = intern_source_metas(&self.metadata, &self.metadata.table_name);
        let mut terminal = terminal
            .and_then(|(items, output)| Some((self.output_fields(items, &rows[0])?, output)));
        let mut out = Vec::new();
        for mut left in rows {
            crate::engine::cancel::check_cancelled()?;
            let mut cursor = JsonTableRows::from_value(self.source, self.document.eval(&left)?)?;
            let mut matched = false;
            let mut consumed = 0;
            while let Some(mut values) = cursor.next(self.source)? {
                consumed += 1;
                if let Some((program, input)) = &mut self.projection {
                    for (field, value) in input.fields.iter_mut().zip(values) {
                        field.value = value;
                    }
                    values = program.project_row_values_with_capacity(input, metas.len())?;
                }
                if let Some((fields, output)) = &mut terminal {
                    emit_output(fields, &left, &values, output, charge)?;
                    matched = true;
                    continue;
                }
                let mut fields = Vec::with_capacity(left.fields.len() + metas.len());
                // A rejected LEFT JOIN candidate may still need a null-extended
                // row. Otherwise the final flat match can take the input values.
                if (condition.is_none() || kind != JoinType::Left || matched)
                    && cursor.level.parent.is_none()
                    && cursor.level.matches.len() == 0
                    && cursor.level.payload.is_empty()
                {
                    fields.append(&mut left.fields);
                } else {
                    fields.extend_from_slice(&left.fields);
                }
                fields.extend(
                    metas
                        .iter()
                        .cloned()
                        .zip(values)
                        .map(|(meta, value)| PlanField { meta, value }),
                );
                let joined = PlanRow::from_fields(fields);
                if let Some(on) = condition {
                    if !eval::eval_plan_bool(on, &joined)? {
                        continue;
                    }
                }
                matched = true;
                push_join_row(charge, &mut out, joined)?;
            }
            generate_series::record_invocation(consumed);
            if !matched && kind == JoinType::Left {
                if let Some((fields, output)) = &mut terminal {
                    emit_output(
                        fields,
                        &left,
                        &vec![Value::Null; metas.len()],
                        output,
                        charge,
                    )?;
                    continue;
                }
                let mut fields = left.fields;
                fields.extend(null_right_fields(&self.metadata));
                push_join_row(charge, &mut out, PlanRow::from_fields(fields))?;
            }
        }
        if let Some((fields, output)) = terminal {
            // Defer conversions until all documents have been evaluated, just
            // like ordinary projection. Preserve row and warning order.
            let conversions: Vec<_> = fields
                .iter()
                .enumerate()
                .filter_map(|(i, f)| f.if_null.as_ref().map(|(_, domain)| (i, *domain)))
                .collect();
            if !conversions.is_empty() {
                for row in output {
                    crate::engine::cancel::check_cancelled()?;
                    for &(i, domain) in &conversions {
                        let value = std::mem::replace(&mut row[i], Value::Null);
                        row[i] = crate::engine::expr::coerce_result_to_expr_type(value, domain)?;
                    }
                }
            }
        }
        Ok((out, self.metadata))
    }
}

// A pull adapter, not a second producer. The child retains its own scan
// snapshot and backpressure, including when a UNION ALL branch is dormant.
pub(super) fn can_stream(stmt: &Select, table: &TableRef) -> bool {
    let [join] = stmt.joins.as_slice() else {
        return false;
    };
    join.lateral
        && matches!(
            join.join_type,
            JoinType::Inner | JoinType::Cross | JoinType::Left
        )
        && join.derived.as_ref().and_then(source).is_some()
        && !join.natural
        && join.using_columns.is_empty()
        && join
            .condition
            .as_ref()
            .is_none_or(planner::expr_is_deterministic)
        && stmt.from.len() == 1
        && stmt.derived.is_none()
        && !table.has_table_function()
        && table.system_time.is_none()
        && table.sample.is_none()
        && !is_system_table_query(&table.name)
        && !super::super::cte::has_cte(&table.name)
        && !stmt.pruned_join_wildcard
        && stmt.rls_security_context.is_none()
        && stmt.rls_expression_settings.is_none()
        && !stmt.distinct
        && stmt.group_by.is_empty()
        && stmt.having.is_none()
        && stmt.order_by.is_empty()
        && stmt.limit.is_none()
        && stmt.offset.is_none()
        && stmt.selection.is_none()
        && !stmt.sql_calc_found_rows
        && !super::super::tx::select_has_locking_read(stmt)
        && !planner::connection_thread_execution_required()
        && !stream::on_stream_worker()
}

pub(super) enum Open {
    Stream(StreamingResultSet),
    Materialized(MaterializedSource),
}

pub(super) fn open(
    db: &Arc<Database>,
    txn: TxnView,
    stmt: &Select,
    table: &TableRef,
    response: QueryResponse,
) -> Result<Open, QueryError> {
    let columns = match &response {
        QueryResponse::ResultSet(rs) => rs.columns.clone(),
        QueryResponse::SharedResultSet(rs) => rs.columns.to_vec(),
        QueryResponse::StreamingResultSet(rs) => rs.columns.clone(),
        _ => {
            return Err(crate::error::catalog::ER_NOT_SUPPORTED_YET
                .error("expected a SELECT source for lateral join"))
        }
    };
    let mut primary = MaterializedSource {
        alias: table
            .alias
            .clone()
            .unwrap_or_else(|| table.name.rsplit('.').next().unwrap().to_owned()),
        table_name: table.name.clone(),
        columns,
        rows: SourceRows::Owned(Vec::new()),
    };
    let join = &stmt.joins[0];
    let left = null_plan_row_for_sources(std::slice::from_ref(&primary));
    let json = JsonLateral::prepare(db, &join.table, join.derived.as_ref().unwrap(), &left)?
        .expect("checked JSON_TABLE shape");
    let fields = json.output_fields(&stmt.projection, &left);
    let Some(fields) = fields.filter(|_| json.projection.is_none()) else {
        // The scan was opened for its real result schema. Never run it again
        // when a projection requires the ordinary materializing executor.
        let QueryResponse::ResultSet(rs) = response.materialize()? else {
            unreachable!()
        };
        primary.columns = rs.columns;
        primary.rows = SourceRows::Owned(rs.rows);
        return Ok(Open::Materialized(primary));
    };
    let (_, input) = super::super::dispatch::response_into_cursor(response)?;
    let right = null_right_fields(&json.metadata);
    let columns = join_output_columns(stmt, &[primary, json.metadata], None)?;
    let context = execution_context::ExecutionContext::capture(txn)
        .fork_worker_cancellation()
        .fork_cursor_warnings();
    let memory = ScopedCharge::for_budget(Some(context.budget().clone()));
    let state = Expansion {
        input,
        document: json.document,
        source: json.source.clone(),
        condition: join.condition.clone(),
        outer: join.join_type == JoinType::Left,
        left,
        right,
        fields,
        active: None,
        matched: false,
        consumed: 0,
        left_memory: memory.sibling(),
    };
    Ok(Open::Stream(StreamingResultSet {
        columns,
        found_rows: None,
        cursor: Box::new(LateralCursor {
            db: db.clone(),
            context,
            state,
            rows: Vec::new().into_iter(),
            memory,
            batch_rows: stream::stream_batch_rows(),
            first: true,
            done: false,
            pending_error: None,
        }),
    }))
}

struct Expansion {
    input: Box<dyn ResultCursor>,
    document: CompiledPlanExpr,
    source: JsonTableSource,
    condition: Option<Expr>,
    outer: bool,
    left: PlanRow,
    right: Vec<PlanField>,
    fields: Vec<OutputField>,
    active: Option<JsonTableRows>,
    matched: bool,
    consumed: u64,
    left_memory: ScopedCharge,
}

impl Expansion {
    fn next(&mut self) -> Result<Option<Vec<Value>>, QueryError> {
        loop {
            crate::engine::cancel::check_cancelled()?;
            if self.active.is_none() {
                let Some(row) = self.input.next_row()? else {
                    return Ok(None);
                };
                self.left_memory
                    .cover(super::super::mem_budget::estimate_row_bytes(&row))?;
                debug_assert_eq!(row.len(), self.left.fields.len());
                for (field, value) in self.left.fields.iter_mut().zip(row) {
                    field.value = value;
                }
                self.active = Some(JsonTableRows::from_value(
                    &self.source,
                    self.document.eval(&self.left)?,
                )?);
                self.consumed = 0;
                self.matched = false;
            }
            let values = self.active.as_mut().unwrap().next(&self.source)?;
            let null_extend = values.is_none();
            if null_extend {
                self.active = None;
                generate_series::record_invocation(self.consumed);
                if self.matched || !self.outer {
                    continue;
                }
            } else {
                self.consumed += 1;
            }
            let values = values.unwrap_or_else(|| vec![Value::Null; self.right.len()]);
            let row = if let Some(on) = &self.condition {
                // ON sees both inputs. Restore the left-only shape before
                // evaluating the next document, even after a rejected row.
                let width = self.left.fields.len();
                self.left
                    .fields
                    .extend(
                        self.right
                            .iter()
                            .zip(values)
                            .map(|(field, value)| PlanField {
                                meta: field.meta.clone(),
                                value,
                            }),
                    );
                let passes = null_extend || eval::eval_plan_bool(on, &self.left)?;
                let row = passes.then(|| project_output(&self.fields, &self.left, &[]));
                self.left.fields.truncate(width);
                let Some(row) = row else { continue };
                row
            } else {
                project_output(&self.fields, &self.left, &values)
            };
            self.matched = true;
            return Ok(Some(row));
        }
    }
}

struct LateralCursor {
    db: Arc<Database>,
    context: execution_context::ExecutionContext,
    state: Expansion,
    rows: std::vec::IntoIter<Vec<Value>>,
    memory: ScopedCharge,
    batch_rows: usize,
    first: bool,
    done: bool,
    pending_error: Option<QueryError>,
}

impl std::fmt::Debug for LateralCursor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LateralCursor")
            .field("buffered", &self.rows.len())
            .finish_non_exhaustive()
    }
}

impl LateralCursor {
    fn ensure_batch(&mut self) -> Result<(), QueryError> {
        self.context
            .cancellation()
            .check()
            .map_err(|err| self.context.budget().terminal_oom().unwrap_or(err))?;
        if self.rows.len() != 0 {
            return Ok(());
        }
        self.rows = Vec::new().into_iter();
        self.memory.release_bytes(self.memory.charged());
        if let Some(err) = self.pending_error.take() {
            return Err(err);
        }
        if self.done {
            return Ok(());
        }
        // Restore parameters, SQL mode, diagnostics and cancellation once per
        // bounded pull. Don't wait for a full batch to return the first row.
        let limit = if self.first { 1 } else { self.batch_rows };
        self.first = false;
        let mut rows = Vec::new();
        let result = self.context.run(&self.db, || -> Result<(), QueryError> {
            use crate::engine::executor::memory_footprint::AllocatedBytes;
            loop {
                let Some(mut row) = self.state.next()? else {
                    self.done = true;
                    break;
                };
                for (field, value) in self.state.fields.iter().zip(&mut row) {
                    if let Some((_, domain)) = &field.if_null {
                        *value = crate::engine::expr::coerce_result_to_expr_type(
                            std::mem::replace(value, Value::Null),
                            *domain,
                        )?;
                    }
                }
                let bytes = row.allocated_bytes();
                self.memory.push_owned(&mut rows, row, bytes)?;
                if rows.len() >= limit || self.memory.charged() >= stream::STREAM_BATCH_BYTES {
                    break;
                }
            }
            Ok(())
        });
        if let Err(err) = result {
            self.done = true;
            let err = self.context.terminal_error(err);
            if rows.is_empty() || self.context.budget().terminal_oom().is_some() {
                return Err(err);
            }
            self.pending_error = Some(err);
        }
        self.rows = rows.into_iter();
        Ok(())
    }
}

impl ResultCursor for LateralCursor {
    fn flush_first_row(&self) -> bool {
        true
    }

    fn next_row(&mut self) -> Result<Option<Vec<Value>>, QueryError> {
        self.ensure_batch()?;
        Ok(self.rows.next())
    }

    fn next_chunk(&mut self) -> Result<Option<ResultChunk>, QueryError> {
        self.ensure_batch()?;
        if self.rows.len() == 0 {
            return Ok(None);
        }
        // As in PlanStreamCursor, the charge stays here until the next pull.
        Ok(Some(ResultChunk::Rows(
            std::mem::take(&mut self.rows).collect(),
        )))
    }

    fn take_warnings(&mut self) -> SqlWarnings {
        let mut warnings = self.state.input.take_warnings();
        warnings.append(&mut self.context.warning_sink().lock());
        warnings
    }
}
