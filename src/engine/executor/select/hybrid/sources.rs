//! Plan each branch using descriptors. Materialize its private sources only
//! while that branch is active, using the same bindings for ANALYZE.
use super::*;
use crate::engine::executor::cte;
use crate::parser::TableRef;

pub(super) fn branch_limit(query: &QueryExpr) -> Result<usize, QueryError> {
    let select = query
        .leftmost_select()
        .ok_or_else(|| invalid("expected ordered SELECT"))?;
    if super::super::limit_value_or_zero(select.offset.as_ref())? != 0 {
        return Err(
            crate::error::catalog::ER_NOT_SUPPORTED_YET.error("RRF branch OFFSET must be zero")
        );
    }
    super::super::limit_value_or_zero(select.limit.as_ref())
}

pub(in crate::engine::executor) fn execute_response(
    db: &Arc<Database>,
    txn: TxnView,
    rrf: &RrfFusion,
    registry: &SessionRegistry,
) -> Result<QueryResponse, QueryError> {
    let _scoring = super::super::fulltext_context::ensure();
    for branch in &rrf.branches {
        reject_unproven_routines(db, &branch.query)?;
    }
    let plan = Arc::new(plan_fusion(db, rrf)?);
    super::super::with_session_registry(registry.clone(), || {
        let context = super::super::execution_context::ExecutionContext::capture(txn);
        if let Some(result) = super::super::vec_bridge::try_stream_native_plan(
            db.clone(),
            txn,
            Arc::clone(&plan),
            context,
        )? {
            return Ok(QueryResponse::StreamingResultSet(result));
        }
        let (columns, rows) =
            super::super::plan::execute_plan_to_columns_and_values(db, txn, &plan)?;
        Ok(QueryResponse::ResultSet(ResultSet::new(columns, rows)))
    })
}

pub(in crate::engine::executor::select) fn plan_fusion(
    db: &Database,
    rrf: &RrfFusion,
) -> Result<PhysicalPlan, QueryError> {
    crate::planner::plan_query_physical(db, crate::parser::QueryRef::Rrf(rrf))?
        .ok_or_else(|| invalid("could not plan fusion"))
}

/// Keep the original derived queries in the fusion spec, but expose their
/// typed stubs as independent CTE scans to the physical child planner. Both
/// phases use the same internal names, without matching ASTs by traversal order.
pub(crate) fn plan_branch(db: &Database, select: &mut Select) -> Result<PhysicalPlan, QueryError> {
    if select.derived.is_none() && select.joins.iter().all(|join| join.derived.is_none()) {
        return Ok(crate::planner::plan_select(db, select)?.physical);
    }
    let mut stubs = std::collections::HashMap::new();
    let mut bind = |table: &mut TableRef, query: &QueryExpr| -> Result<(), QueryError> {
        let mut columns = super::super::describe_subquery_columns(db, query)?;
        crate::planner::apply_derived_column_aliases(
            table,
            columns.iter_mut().map(|c| &mut c.name),
        )?;
        table.alias.get_or_insert_with(|| table.name.clone());
        table.name = cte::next_inline_derived_name();
        stubs.insert(
            table.name.clone(),
            Arc::new(crate::engine::api::CteResult::materialized(
                columns,
                Vec::new(),
            )),
        );
        Ok(())
    };
    if let Some(query) = &select.derived {
        let table = select
            .from
            .first_mut()
            .ok_or_else(|| invalid("derived input has no relation"))?;
        bind(table, query)?;
        select.table = Some(table.name.clone());
    }
    for join in &mut select.joins {
        if let Some(query) = &join.derived {
            bind(&mut join.table, query)?;
        }
    }
    let mut physical = select.clone();
    if physical.derived.take().is_some() {
        physical.from[0].column_aliases.clear();
    }
    for join in &mut physical.joins {
        if join.derived.take().is_some() {
            join.table.column_aliases.clear();
        }
    }
    cte::with_cte_registry_extended(stubs, || {
        Ok(crate::planner::plan_select(db, &physical)?.physical)
    })
}

pub(super) fn with_branch_scope<R>(
    db: &Arc<Database>,
    txn: TxnView,
    query: &QueryExpr,
    body: impl FnOnce(&Select) -> Result<R, QueryError>,
) -> Result<R, QueryError> {
    match query {
        QueryExpr::Select(select) => {
            let _partitions = if select.from.len() == 1 && select.joins.is_empty() {
                crate::engine::executor::partition_clause::resolve_partition_clause(
                    db,
                    &select.from[0].name,
                    &select.from[0].partitions,
                )?
                .map(crate::engine::executor::partition_router::push_pruned_partitions)
            } else {
                None
            };
            if select.derived.is_none() && select.joins.iter().all(|join| join.derived.is_none()) {
                return body(select);
            }
            let registry =
                super::super::current_session_registry().unwrap_or_else(SessionRegistry::new);
            let mut spools = std::collections::HashMap::new();
            let mut materialize = |table: &TableRef,
                                   derived: &QueryExpr|
             -> Result<(), QueryError> {
                let mut response = crate::engine::executor::dispatch::execute_subquery_response(
                    db, txn, derived, &registry,
                )?;
                super::super::rename_derived_response(
                    table,
                    derived,
                    &select.query_hints,
                    &mut response,
                )?;
                let result = super::super::materialize_response_with_spill(
                    response,
                    db.data_dir().to_path_buf(),
                )?;
                spools.insert(table.name.clone(), Arc::new(result));
                Ok(())
            };
            if let Some(derived) = &select.derived {
                materialize(&select.from[0], derived)?;
            }
            for join in &select.joins {
                if let Some(derived) = &join.derived {
                    materialize(&join.table, derived)?;
                }
            }
            cte::with_cte_registry_extended(spools, || body(select))
        }
        QueryExpr::WithCte(with) => {
            let registry =
                super::super::current_session_registry().unwrap_or_else(SessionRegistry::new);
            let results = cte::materialize_ctes_in_view(db, txn, &with.ctes, &registry)?;
            cte::with_cte_registry_extended(results, || {
                with_branch_scope(db, txn, &with.body, body)
            })
        }
        _ => Err(crate::error::catalog::ER_NOT_SUPPORTED_YET.error("unsupported RRF branch")),
    }
}

fn reject_unproven_routines(db: &Database, query: &QueryExpr) -> Result<(), QueryError> {
    if !db.has_stored_functions() {
        return Ok(());
    }
    struct Check<'a> {
        db: &'a Database,
        database: String,
        found: bool,
    }
    impl crate::parser::visit::AstVisitor for Check<'_> {
        fn enter_expr(&mut self, expr: &Expr) {
            if let Expr::Function { name, .. } = expr {
                if (name.contains('.')
                    || !crate::engine::cbo::function_cost::is_known_builtin_function(name))
                    && self
                        .db
                        .routine_definition(
                            &self.database,
                            crate::storage::RoutineKindSchema::Function,
                            name,
                        )
                        .is_some()
                {
                    self.found = true;
                }
            }
        }
    }
    let database = crate::engine::expr::current_session_context_snapshot()
        .map(|session| session.current_database)
        .unwrap_or_else(|| crate::storage::DEFAULT_DATABASE.into());
    let mut check = Check {
        db,
        database,
        found: false,
    };
    crate::parser::visit::visit_query(&mut check, query);
    if check.found {
        Err(crate::error::catalog::ER_NOT_SUPPORTED_YET
            .error("RRF stored-function inputs require a proven side-effect-free body"))
    } else {
        Ok(())
    }
}
