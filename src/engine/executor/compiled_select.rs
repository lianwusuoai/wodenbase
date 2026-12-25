//! Shared compiled SELECT artifacts and prepared-handle L0 memo execution.
//!
//! Background (sysbench `oltp_point_select` bottleneck B): every
//! COM_STMT_EXECUTE used to deep-clone the prepared AST twice (once in the
//! session command loop, once inside the lock-wait retry loop), clone the
//! whole `SessionContext` for expression-eval info, and re-run the planner.
//! Profiling showed the planner itself is negligible for point selects
//! (~0.3–0.5% of on-CPU) — the real waste is the per-execute allocation
//! churn from those clones. This module removes all of it: the first
//! execute compiles a reusable [`PreparedSelectMemo`] (held on the
//! `PreparedStatement`), and subsequent executes borrow it, bind the
//! parameters late (placeholders survive in the plan as `KeyPart::Param`),
//! and run the physical executor directly — no AST clone, no session
//! clone, no re-planning.
//!
//! The compiled runner is *differentially identical* to the generic
//! per-execute planner: it normalizes + plans exactly the same `Select`,
//! executes via the same [`execute_physical_select`] the shared plan cache
//! uses, and validates the memo against the same `(epoch, deps)` contract,
//! so a DDL that would change the plan invalidates the memo. Anything not
//! provably equivalent (writes, FOR UPDATE, derived/CTE/system/temp
//! tables, window functions, partition clauses) is rejected at compile
//! time and uses the statement-specific execution vehicle.

use std::sync::atomic::Ordering;
use std::sync::Arc;

use crate::engine::api::{
    PreparedSelectMemo, PreparedSelectTemplate, QueryResponse, SessionContext,
};
use crate::engine::cache::PreparedPlanSemantics;
use crate::engine::executor::dispatch::{
    acquire_prepared_select_mdl, authorize_prepared_statement_with_epoch,
    prepared_required_privileges, prepared_statement_mdl_requests, select_has_window_functions,
    statement_refs_temp_table,
};
use crate::engine::executor::select::{
    collect_plan_deps, execute_compiled_select, is_system_table_query, plan_deps_match_catalog,
    plan_object_deps_match_catalog, prepare_select_for_planning,
};
use crate::parser::{Select, Statement};
use crate::storage::{Database, TxnView};
use crate::types::QueryError;

/// Structural eligibility: only the SELECT shapes that `execute_select`
/// routes straight to the planner + [`execute_physical_select`] are
/// candidates. Everything `execute_select` special-cases *before* the
/// plan-cache branch (VALUES / JSON_TABLE / derived / CTE-join / system /
/// const / partition-clause) or that needs a different execution vehicle
/// (FOR UPDATE, window functions) is excluded, so the compiled path
/// can never diverge from the generic dispatcher's executor choice.
pub(super) fn eligible_select(statement: &Statement) -> Option<std::borrow::Cow<'_, Select>> {
    let Statement::Select(select) = statement else {
        return None;
    };
    let bind_join = super::workload_execution::needs_derived_binding(select);
    if bind_join && !crate::planner_decorrelate::derived::join_merge_candidate(select) {
        return None;
    }
    // Historical reads need statement preflight and retained snapshot guards.
    if super::temporal::select_has_system_time(select) {
        return None;
    }
    struct MetadataAggregate {
        aggregate: bool,
        metadata: bool,
        bound_count_test: bool,
        fulltext_functions: bool,
    }
    impl crate::parser::visit::AstVisitor for MetadataAggregate {
        fn enter_expr(&mut self, expr: &crate::parser::Expr) {
            use crate::parser::{BinaryOp, Expr, SelectItem};
            if let Expr::Binary { left, op, right } = expr {
                let subquery = match (left.as_ref(), op, right.as_ref()) {
                    (
                        Expr::Subquery(select),
                        BinaryOp::Gt | BinaryOp::GtEq,
                        Expr::Placeholder(_),
                    )
                    | (
                        Expr::Placeholder(_),
                        BinaryOp::Lt | BinaryOp::LtEq,
                        Expr::Subquery(select),
                    ) => Some(select),
                    _ => None,
                };
                self.bound_count_test |= subquery.is_some_and(|select| {
                    select.group_by.is_empty() && select.grouping_sets.is_empty()
                        && select.having.is_none() && !select.distinct
                        && select.limit.is_none() && select.offset.is_none()
                        && matches!(select.projection.as_slice(), [SelectItem::Expr {
                            expr: Expr::Function { name, args, distinct: false }, ..
                        }] if name.eq_ignore_ascii_case("COUNT") && matches!(args.as_slice(), [Expr::Wildcard]))
                });
            }
            if let crate::parser::Expr::Function { name, .. } = expr {
                self.fulltext_functions |= super::select::fulltext_functions::is_function(name);
                self.aggregate |= name.eq_ignore_ascii_case("GROUP_CONCAT");
                self.metadata |= name.eq_ignore_ascii_case("COLLATION")
                    || name.eq_ignore_ascii_case("CHARSET")
                    || name.eq_ignore_ascii_case("COERCIBILITY");
            }
        }
    }
    let mut metadata = MetadataAggregate {
        aggregate: false,
        metadata: false,
        bound_count_test: false,
        fulltext_functions: false,
    };
    crate::parser::visit::visit_statement(&mut metadata, statement);
    // Text auto-parameterization and binary EXECUTE both use this path.
    // Index-aware functions need the dispatcher and the SELECT read view
    // to bind their tokenizer and corpus for each execution.
    if metadata.fulltext_functions {
        return None;
    }
    // COUNT comparisons can normalize into EXISTS only for particular bound
    // thresholds. Use dispatch's parameter-bound normalization and shared plan
    // cache rather than retaining that rewrite in a parameter-independent memo.
    if (metadata.aggregate && metadata.metadata) || metadata.bound_count_test {
        return None;
    }
    if super::graph::statement_has_table(statement) {
        return None;
    }
    // Preserve the unmerged scopes until prepare_select_for_planning
    // has validated even the expressions removed by projection pruning.
    if bind_join {
        return Some(std::borrow::Cow::Borrowed(select));
    }
    // A derived table that execution would merge into its outer query is
    // compiled in merged form, so semantic preparation and planning happen
    // once per handle instead of on every EXECUTE.
    if select.derived.is_some() {
        let flat = super::select::try_flatten_simple_derived_select(select)?;
        return eligible_base_select(&flat)
            .is_some()
            .then(|| std::borrow::Cow::Owned(flat));
    }
    eligible_base_select(select).map(std::borrow::Cow::Borrowed)
}

fn eligible_base_select(select: &Select) -> Option<&Select> {
    if super::select::generate_series::needs_runtime_description(select) {
        return None;
    }
    // A physical SELECT requires at least one primary source here. Join trees
    // are supported by the same compiled-plan cache and executor.
    if select.from.len() != 1 {
        return None;
    }
    let primary = select.from.first()?;
    // An explicit `PARTITION (...)` clause needs pruning that
    // `execute_select` installs before the planner — not modeled here.
    // (A `FROM (subquery)` derived source surfaces as `select.derived`,
    // excluded below.)
    if !primary.partitions.is_empty() {
        return None;
    }
    // Must resolve to a concrete table name (rules out `SELECT 1`, which
    // `execute_select` sends to `execute_const_select`).
    if select.table.is_none() {
        return None;
    }
    // Reads only: FOR UPDATE / FOR SHARE / LOCK take row locks and need the
    // lock-wait retry loop + transactional view, not the read-only view.
    if super::tx::select_has_locking_read(select) {
        return None;
    }
    // SQL_CALC_FOUND_ROWS needs dispatch to count the unlimited input before
    // applying the user's window. A cached physical LIMIT cannot provide it.
    if select.sql_calc_found_rows
        || select.values.is_some()
        || select.json_table.is_some()
        || select.derived.is_some()
    {
        return None;
    }
    if select_has_window_functions(select) {
        return None;
    }
    Some(select)
}

/// Build the reusable semantic half of a prepared SELECT while returning the
/// first freshly costed physical artifact for immediate execution.  The
/// artifact is intentionally not stored in [`PreparedSelectTemplate`].
pub(super) fn compile_uncached_prepared_select(
    db: &Arc<Database>,
    session: &SessionContext,
    parsed: &Arc<Statement>,
    params: &[crate::types::Value],
    epoch: u64,
) -> Option<(
    Arc<PreparedSelectTemplate>,
    crate::engine::cache::CompiledSelectPlan,
)> {
    let _objects = crate::engine::cache::PlanObjectDepsScope::enter();
    let select = eligible_select(parsed)?;
    // Without a shared plan, use the ordinary materialization dispatcher.
    if super::workload_execution::needs_derived_binding(&select) {
        return None;
    }
    if super::routines::statement_references_stored_function(db, session, parsed) {
        return None;
    }
    if statement_refs_temp_table(session, parsed) {
        return None;
    }
    let table_name = select.table.as_deref()?;
    if is_system_table_query(table_name) || db.table(table_name).is_err() {
        return None;
    }

    let mut normalized = select.into_owned();
    super::dispatch::apply_sql_select_limit(session, &mut normalized);
    prepare_select_for_planning(db, &mut normalized).ok()?;
    let normalized = Arc::new(normalized);
    let physical = Arc::new(
        crate::planner::with_planning_params(params, || {
            crate::planner::plan_prepared_physical_select(db, &normalized)
        })
        .ok()?,
    );
    let deps = collect_plan_deps(&physical);
    let object_deps = crate::engine::cache::current_plan_object_deps();
    let semantic_statement = Statement::Select((*normalized).clone());
    let required_privileges: Arc<[crate::engine::auth::RequiredPrivilege]> =
        prepared_required_privileges(session, &semantic_statement).into();
    let mdl_requests: Arc<[crate::storage::MdlRequest]> =
        prepared_statement_mdl_requests(db, session, &semantic_statement).into();

    // The debug representation conservatively covers every owned textual AST
    // payload and node delimiter.  Add the concrete vector capacities retained
    // beside it.  The reservation is optional: under pressure this optimization
    // is skipped rather than exceeding the unified memory target.
    let ast_shape_bytes = format!("{normalized:?}").capacity();
    let reserved_bytes = ast_shape_bytes
        .saturating_add(std::mem::size_of::<PreparedSelectTemplate>())
        .saturating_add(deps.len() * std::mem::size_of::<crate::engine::cache::PlanDep>())
        .saturating_add(object_deps.len() * std::mem::size_of::<crate::engine::cache::ObjectDep>())
        .saturating_add(
            required_privileges.len()
                * std::mem::size_of::<crate::engine::auth::RequiredPrivilege>(),
        )
        .saturating_add(mdl_requests.len() * std::mem::size_of::<crate::storage::MdlRequest>())
        .saturating_add(session.sysvars.optimizer_switch.len());
    let memory_charge =
        crate::engine::executor::mem_budget::ControlledMemoryCharge::try_new_optional(
            crate::engine::executor::mem_budget::ControlledMemoryCategory::DerivedCache,
            reserved_bytes,
        )?;
    let template = Arc::new(PreparedSelectTemplate {
        select: Arc::clone(&normalized),
        has_locking_read: super::tx::select_has_locking_read(&normalized),
        deps,
        object_deps,
        semantics: PreparedPlanSemantics::capture(db, session),
        required_privileges,
        mdl_requests,
        authorization_account: session.authenticated_as.clone(),
        authorized_auth_epoch: std::sync::atomic::AtomicU64::new(0),
        _memory_charge: memory_charge,
    });
    // Operator lowering also proves that deferred index-key casts are exact.
    // Publish bindings only after physical planning; the proof depends on the
    // comparison domains tracked by the prepared memo's cache signature.
    let compiled = crate::engine::params::with_params_slice(params, || {
        crate::engine::cache::CompiledSelectPlan::new(
            normalized,
            physical,
            smallvec::SmallVec::new(),
            smallvec::SmallVec::new(),
            epoch,
        )
    });
    db.record_prepared_plan_compile();
    db.record_select_operator_compile();
    Some((template, compiled))
}

pub(super) fn uncached_template_is_valid(
    db: &Database,
    template: &PreparedSelectTemplate,
    session: &SessionContext,
) -> bool {
    template.semantics.matches_session(db, session)
        && plan_deps_match_catalog(db, &template.deps)
        && plan_object_deps_match_catalog(db, &template.object_deps)
}

/// Re-cost and compile an access path from a normalized template.  No result
/// from this function is retained by the prepared handle.
pub(super) fn compile_uncached_physical_select(
    db: &Arc<Database>,
    template: &PreparedSelectTemplate,
    params: &[crate::types::Value],
    epoch: u64,
) -> Result<crate::engine::cache::CompiledSelectPlan, QueryError> {
    let physical = Arc::new(crate::planner::with_planning_params(params, || {
        crate::planner::plan_prepared_physical_select(db, &template.select)
    })?);
    db.record_prepared_plan_compile();
    db.record_select_operator_compile();
    Ok(crate::engine::params::with_params_slice(params, || {
        crate::engine::cache::CompiledSelectPlan::new(
            Arc::clone(&template.select),
            physical,
            smallvec::SmallVec::new(),
            smallvec::SmallVec::new(),
            epoch,
        )
    }))
}

/// Compile a reusable plan for an eligible prepared SELECT. Returns `None`
/// when the statement needs another execution vehicle (the caller caches this as
/// `Ineligible` so it isn't re-attempted) or cannot be planned right now.
///
/// `epoch` is the engine plan-cache epoch snapshot stamped into the memo;
/// the caller compares it on every reuse so any DDL invalidates the plan.
#[cfg(test)]
pub(super) fn compile_prepared_select(
    db: &Arc<Database>,
    session: &SessionContext,
    parsed: &Arc<Statement>,
    params: &[crate::types::Value],
    plan_cache: &crate::engine::cache::PlanCache,
) -> Option<PreparedSelectMemo> {
    compile_prepared_select_from_memo(db, session, parsed, params, plan_cache, None)
}

pub(super) fn compile_prepared_select_from_memo(
    db: &Arc<Database>,
    session: &SessionContext,
    parsed: &Statement,
    params: &[crate::types::Value],
    plan_cache: &crate::engine::cache::PlanCache,
    previous: Option<&PreparedSelectMemo>,
) -> Option<PreparedSelectMemo> {
    let _objects = crate::engine::cache::PlanObjectDepsScope::enter();
    let previous = previous.filter(|memo| {
        memo_catalog_is_valid(db, memo, plan_cache.current_epoch())
            && memo.semantics.matches_session(db, session)
            && memo.authorization_account == session.authenticated_as
    });
    let (normalized, structural_fingerprint) = if let Some(previous) = previous {
        // Semantic preparation is parameter-independent (also used by the
        // cache-off template). Only the physical choice changes with a tier.
        // Retain current LIMIT validation, normally done during preparation.
        crate::engine::params::validate_limit(previous.presentation_select.limit.as_ref()).ok()?;
        crate::engine::params::validate_limit(previous.presentation_select.offset.as_ref()).ok()?;
        (
            Arc::clone(&previous.presentation_select),
            Arc::clone(&previous.structural_fingerprint),
        )
    } else {
        let select = eligible_select(parsed)?;
        if super::routines::statement_references_stored_function(db, session, parsed) {
            return None;
        }
        // Temp tables get re-qualified per execute; keep them out of the
        // cross-session compiled cache (matches `should_use_shared_plan_cache`).
        if statement_refs_temp_table(session, parsed) {
            return None;
        }
        let merging = super::workload_execution::needs_derived_binding(&select);
        if !merging {
            let table_name = select.table.as_deref()?;
            if is_system_table_query(table_name) {
                return None;
            }
            // Unexpanded views require the ordinary dispatcher.
            db.table(table_name).ok()?;
        }
        let mut normalized = select.into_owned();
        super::dispatch::apply_sql_select_limit(session, &mut normalized);
        prepare_select_for_planning(db, &mut normalized).ok()?;
        if merging {
            eligible_base_select(&normalized)?;
            if !crate::planner_decorrelate::derived::merged_base_join(db, &normalized) {
                return None;
            }
        }
        let fingerprint = crate::engine::auto_param::structural_fingerprint(&normalized);
        (Arc::new(normalized), Arc::<str>::from(fingerprint))
    };
    let catalog_epoch = db.catalog_publication_epoch();
    let selectivity_vector_dependency = std::sync::OnceLock::new();
    let selectivity = crate::planner::parameter_selectivity_signature_memoized(
        db,
        &normalized,
        params,
        &selectivity_vector_dependency,
    );
    let mut parameter_plan_signature =
        crate::engine::auto_param::parameter_plan_signature(&normalized, params);
    let mut typed_fingerprint = structural_fingerprint.to_string();
    typed_fingerprint.push(':');
    typed_fingerprint.push_str(&parameter_plan_signature);
    typed_fingerprint.push_str(&selectivity);
    let key = crate::engine::cache::StatementKey {
        sql: Arc::from(typed_fingerprint),
        database: Arc::from(session.current_database.as_str()),
        semantics: super::plan_semantics(db, session),
    };
    let compiled = if let Some(compiled) = plan_cache.get_select_with_plan_validation(
        &key,
        &normalized,
        |deps, objects| {
            plan_deps_match_catalog(db, deps) && plan_object_deps_match_catalog(db, objects)
        },
        |compiled| compiled.access_cost_current(db),
    ) {
        db.record_select_compiled_plan_hit();
        compiled
    } else {
        // Character-column equality is only index-semantic when the bound
        // parameter is in the string comparison domain. The planning scope
        // also supplies values to Zone Map costing, without exposing them to
        // general constant folding or replacing deferred execution bounds.
        let physical = Arc::new(
            crate::planner::with_planning_params(params, || {
                crate::planner::plan_prepared_physical_select(db, &normalized)
            })
            .ok()?,
        );
        let deps = collect_plan_deps(&physical);
        let objects = previous
            .map_or_else(crate::engine::cache::current_plan_object_deps, |memo| {
                memo.compiled.object_deps.clone()
            });
        db.record_prepared_plan_compile();
        db.record_select_operator_compile();
        crate::engine::params::with_params_slice(params, || {
            plan_cache.insert(key, Arc::clone(&normalized), physical, deps, objects)
        })
    };
    // A plan that elided an entire input cannot validate that input's
    // original column references after DDL. Keep it on normal dispatch.
    if matches!(parsed, Statement::Select(s) if super::workload_execution::needs_derived_binding(s))
    {
        for table in normalized
            .from
            .iter()
            .chain(normalized.joins.iter().map(|join| &join.table))
        {
            let schema = db.table(&table.name).ok()?;
            if !compiled
                .deps
                .iter()
                .any(|(_, id, version)| *id == schema.id && *version == schema.schema_version)
            {
                return None;
            }
        }
    }
    if let Some(previous) = previous {
        compiled.initialize_execution_envelope(
            previous.compiled.required_privileges().into(),
            previous.compiled.mdl_requests().into(),
        );
    } else {
        let statement = Statement::Select((*normalized).clone());
        let required_privileges = prepared_required_privileges(session, &statement);
        let mdl_requests = prepared_statement_mdl_requests(db, session, &statement);
        compiled.initialize_execution_envelope(required_privileges.into(), mdl_requests.into());
    }
    let mut selectivity_sample = None;
    if !has_parameter_independent_cardinality(&compiled) {
        // Vector crossover also depends on session search settings.
        if !selectivity.is_empty() && selectivity_vector_dependency.get() == Some(&false) {
            selectivity_sample =
                capture_selectivity_sample(catalog_epoch, parameter_plan_signature.len(), params);
        }
        parameter_plan_signature.push_str(&selectivity);
    }
    let workload_cost = (!super::workload_execution::select_has_residual_subqueries(&normalized))
        .then(|| crate::planner::plan_cost(&compiled.physical).total);
    Some(PreparedSelectMemo {
        semantics: PreparedPlanSemantics::capture(db, session),
        compiled,
        has_locking_read: super::tx::select_has_locking_read(&normalized),
        workload_cost,
        presentation_select: normalized,
        structural_fingerprint,
        parameter_plan_signature: Arc::from(parameter_plan_signature),
        authorization_account: session.authenticated_as.clone(),
        authorized_auth_epoch: std::sync::atomic::AtomicU64::new(0),
        alternates: parking_lot::Mutex::new(Vec::new()),
        selectivity_static: std::sync::OnceLock::new(),
        selectivity_sample: std::sync::OnceLock::from(selectivity_sample),
        selectivity_vector_dependency,
    })
}

/// Per-engine shortcuts to *existing* shared physical plans. A slot owns no
/// parameter values, sample, authorization decision or mutable handle state.
/// A weak reference lets ordinary plan eviction reclaim the operator tree.
#[derive(Default)]
pub(super) struct PrepareShortcuts {
    slots: [parking_lot::Mutex<Option<Arc<PrepareShortcut>>>; 16],
}

struct PrepareShortcut {
    sql: Arc<str>,
    parsed: Arc<Statement>,
    semantics: PreparedPlanSemantics,
    compiled: std::sync::Weak<crate::engine::cache::CompiledSelectPlan>,
    presentation: Arc<Select>,
    cost: Option<f64>,
    fingerprint: Arc<str>,
    signature: Arc<str>,
    static_selectivity: std::sync::OnceLock<bool>,
    _charge: super::mem_budget::ControlledMemoryCharge,
}

impl PrepareShortcuts {
    fn slot(&self, sql: &str) -> &parking_lot::Mutex<Option<Arc<PrepareShortcut>>> {
        use std::hash::Hasher;
        let mut hash = ahash::AHasher::default();
        hash.write(sql.as_bytes());
        &self.slots[hash.finish() as usize % self.slots.len()]
    }

    pub(super) fn remember(
        &self,
        sql: &Arc<str>,
        parsed: &Arc<Statement>,
        memo: &PreparedSelectMemo,
        bytes: usize,
    ) {
        use super::mem_budget::{ControlledMemoryCategory, ControlledMemoryCharge};
        if memo.has_locking_read || memo.compiled.replan_partial_indexes {
            return;
        }
        let slot = self.slot(sql);
        let Some(current) = slot.try_lock() else {
            return;
        };
        if current.as_ref().is_some_and(|old| {
            old.compiled.as_ptr() == Arc::as_ptr(&memo.compiled)
                && old.sql == *sql
                && old.signature == memo.parameter_plan_signature
        }) {
            return;
        }
        drop(current);
        // Never reclaim memory or drop an evicted entry under the slot lock.
        let Some(charge) = ControlledMemoryCharge::try_new_optional(
            ControlledMemoryCategory::DerivedCache,
            bytes
                + std::mem::size_of::<PrepareShortcut>()
                + memo.structural_fingerprint.len()
                + memo.parameter_plan_signature.len(),
        ) else {
            return;
        };
        let entry = Arc::new(PrepareShortcut {
            sql: Arc::clone(sql),
            parsed: Arc::clone(parsed),
            semantics: memo.semantics.clone(),
            compiled: Arc::downgrade(&memo.compiled),
            presentation: Arc::clone(&memo.presentation_select),
            cost: memo.workload_cost,
            fingerprint: Arc::clone(&memo.structural_fingerprint),
            signature: Arc::clone(&memo.parameter_plan_signature),
            static_selectivity: memo.selectivity_static.clone(),
            _charge: charge,
        });
        if let Some(mut current) = slot.try_lock() {
            let old = current.replace(entry);
            drop(current);
            drop(old);
        }
    }

    pub(super) fn lookup(
        &self,
        db: &Database,
        epoch: u64,
        session: &SessionContext,
        sql: &str,
        parsed: &Statement,
    ) -> Option<Arc<PreparedSelectMemo>> {
        let entry = self.slot(sql).try_lock()?.clone()?;
        // The identity inside semantics includes account, roles, RLS policy
        // and auth epoch. The qualified AST also pins database and aliases.
        if entry.sql.as_ref() != sql
            || (!std::ptr::eq(entry.parsed.as_ref(), parsed) && entry.parsed.as_ref() != parsed)
            || !entry.semantics.matches_session(db, session)
        {
            return None;
        }
        let memo = PreparedSelectMemo {
            semantics: entry.semantics.clone(),
            compiled: entry.compiled.upgrade()?,
            presentation_select: Arc::clone(&entry.presentation),
            has_locking_read: false,
            workload_cost: entry.cost,
            structural_fingerprint: Arc::clone(&entry.fingerprint),
            parameter_plan_signature: Arc::clone(&entry.signature),
            authorization_account: session.authenticated_as.clone(),
            authorized_auth_epoch: Default::default(),
            alternates: Default::default(),
            selectivity_static: Default::default(),
            selectivity_sample: Default::default(),
            selectivity_vector_dependency: Default::default(),
        };
        if !memo_catalog_is_valid(db, &memo, epoch) {
            return None;
        }
        // Only the descriptor-dependent proof is shared. Actual bindings
        // and their selectivity samples stay private to the new handle.
        if crate::engine::params::auto_parameterized_active() {
            let fixed = entry.static_selectivity.get_or_init(|| {
                crate::planner::parameter_selectivity_is_static(db, &entry.presentation)
            });
            let _ = memo.selectivity_static.set(*fixed);
        }
        Some(Arc::new(memo))
    }
}

/// Alternate memos retained per prepared handle.
const MAX_ALTERNATE_MEMOS: usize = 3;

/// Make `memo` the active memo of its handle, keeping `previous` (and the
/// alternates it carried) available for a later switch back.
pub(super) fn adopt_previous_memo(memo: &PreparedSelectMemo, previous: &Arc<PreparedSelectMemo>) {
    let mut carried = std::mem::take(&mut *previous.alternates.lock());
    carried.insert(0, Arc::clone(previous));
    carried.truncate(MAX_ALTERNATE_MEMOS);
    *memo.alternates.lock() = carried;
}

/// A still-valid memo of this handle for `params`: the active one, or an
/// alternate compiled for the current parameter tier (which then becomes
/// active). `None` means the caller must compile.
///
/// Prepared statements are per-session handles, but the memo epoch is the
/// same process-wide statement/plan-cache epoch bumped before DDL executes,
/// so a mismatch forces recompile. Engine-internal tests can execute DDL
/// without the MySQL session invalidation hook, so an equal epoch still checks
/// the single eligible base table by catalog key/version. That remains O(1)
/// and avoids a whole-catalog clone/table-id scan on every execute.
pub(super) fn reusable_memo(
    db: &Database,
    rp: &Arc<PreparedSelectMemo>,
    current_epoch: u64,
    session: &SessionContext,
    params: &[crate::types::Value],
) -> Option<Arc<PreparedSelectMemo>> {
    let mut selectivity = None;
    let valid = |memo: &PreparedSelectMemo, selectivity: &mut Option<String>| {
        memo_matches_execution(db, memo, current_epoch, session, params, selectivity)
    };
    if valid(rp, &mut selectivity) {
        return Some(Arc::clone(rp));
    }
    let mut alternates = rp.alternates.lock();
    let position = alternates
        .iter()
        .position(|memo| valid(memo, &mut selectivity))?;
    let chosen = alternates.remove(position);
    drop(alternates);
    adopt_previous_memo(&chosen, rp);
    Some(chosen)
}

/// Check the current memo without changing the handle's alternate plans.
pub(super) fn memo_matches_execution(
    db: &Database,
    memo: &PreparedSelectMemo,
    current_epoch: u64,
    session: &SessionContext,
    params: &[crate::types::Value],
    selectivity: &mut Option<String>,
) -> bool {
    memo_is_current(db, memo, current_epoch, session)
        && current_parameter_signature_matches(db, memo, params, selectivity)
}

pub(super) fn memo_is_current(
    db: &Database,
    memo: &PreparedSelectMemo,
    current_epoch: u64,
    session: &SessionContext,
) -> bool {
    !memo.compiled.replan_partial_indexes
        && memo.semantics.matches_session(db, session)
        && memo_catalog_is_valid(db, memo, current_epoch)
}

/// Keep at most one small input per memo. Decline floating-point and
/// complex values whose equality may not imply identical cost inputs.
fn capture_selectivity_sample(
    catalog_epoch: u64,
    suffix_start: usize,
    params: &[crate::types::Value],
) -> Option<Box<crate::engine::api::SelectivitySample>> {
    use super::mem_budget;
    use crate::engine::api::SelectivitySample;
    use crate::types::Value;
    const MAX_BYTES: usize = 2048;
    if params.len() > MAX_BYTES / std::mem::size_of::<Value>()
        || !params.iter().all(|v| {
            matches!(
                v,
                Value::Null
                    | Value::Int(_)
                    | Value::UInt(_)
                    | Value::String(_)
                    | Value::SmallString(_)
            )
        })
    {
        return None;
    }
    let bytes = mem_budget::estimate_row_bytes(params)
        .saturating_add(std::mem::size_of::<SelectivitySample>());
    if bytes > MAX_BYTES {
        return None;
    }
    let charge = mem_budget::ControlledMemoryCharge::try_new_optional(
        mem_budget::ControlledMemoryCategory::DerivedCache,
        bytes,
    )?;
    Some(Box::new(SelectivitySample {
        catalog_epoch,
        suffix_start,
        bindings: params.to_vec(),
        _charge: charge,
    }))
}

/// The signature `memo` would record for `params`. The selectivity tier is
/// computed at most once per EXECUTE and shared by every candidate memo.
fn current_parameter_signature_matches(
    db: &Database,
    memo: &PreparedSelectMemo,
    params: &[crate::types::Value],
    selectivity: &mut Option<String>,
) -> bool {
    // Catalog and session guards have already passed. Reuse only the
    // selectivity tier, still checking domain and LIMIT/OFFSET classes.
    let sample = memo.selectivity_sample.get();
    let epoch = db.catalog_publication_epoch();
    let suffix = if let Some(sample) = sample
        .and_then(Option::as_ref)
        .filter(|sample| sample.catalog_epoch == epoch && sample.bindings == params)
    {
        &memo.parameter_plan_signature[sample.suffix_start..]
    } else if has_parameter_independent_cardinality(&memo.compiled)
        || *memo.selectivity_static.get_or_init(|| {
            crate::planner::parameter_selectivity_is_static(db, &memo.presentation_select)
        })
    {
        ""
    } else {
        selectivity
            .get_or_insert_with(|| {
                crate::planner::parameter_selectivity_signature_memoized(
                    db,
                    &memo.presentation_select,
                    params,
                    &memo.selectivity_vector_dependency,
                )
            })
            .as_str()
    };
    let matches = crate::engine::auto_param::parameter_plan_signature_matches(
        &memo.presentation_select,
        params,
        &memo.parameter_plan_signature,
        suffix,
    );
    // Only the first matching execution of a detached plan can populate
    // its local sample. A rejected binding must never seed this shortcut.
    if matches
        && sample.is_none()
        && !suffix.is_empty()
        && memo.selectivity_vector_dependency.get() == Some(&false)
    {
        let start = memo.parameter_plan_signature.len() - suffix.len();
        let _ = memo
            .selectivity_sample
            .set(capture_selectivity_sample(epoch, start, params));
    }
    matches
}

/// A unique probe or a residual-free range with a fixed ordered row goal
/// already bounds the useful work. Keep the parameter-domain and LIMIT/OFFSET
/// guards while reusing the chosen access path across selectivity tiers.
fn has_parameter_independent_cardinality(
    compiled: &crate::engine::cache::CompiledSelectPlan,
) -> bool {
    matches!(
        compiled.executable.as_ref(),
        crate::engine::cache::CompiledOperator::ProjectedUniquePointLookup(_)
    ) || compiled
        .compact_range
        .as_ref()
        .is_some_and(|recipe| recipe.stable_row_goal)
}

fn memo_catalog_is_valid(db: &Database, rp: &PreparedSelectMemo, current_epoch: u64) -> bool {
    rp.compiled.epoch == current_epoch
        && rp.compiled.cbo_epoch == crate::engine::cbo::cbo_epoch()
        && plan_deps_match_catalog(db, &rp.compiled.deps)
        && plan_object_deps_match_catalog(db, &rp.compiled.object_deps)
        && rp.compiled.access_cost_current(db)
}

/// Execute a validated [`PreparedSelectMemo`]. Mirrors
/// `execute_mdl_protected_statement` + the `Statement::Select` dispatch arm's
/// autocommit read-only branch: authorize, acquire statement MDL, take a
/// read-only statement view, run the physical plan, release MDL. The caller
/// has already installed the bind parameters and session expr-info context.
///
/// Takes `&SessionContext` only — every step on this path reads the session
/// immutably, which is what lets the caller avoid a `session.clone()`.
pub(super) fn run_compiled_select(
    db: &Arc<Database>,
    session: &SessionContext,
    rp: &PreparedSelectMemo,
    source: &Statement,
    txn: TxnView,
    connection_id: u64,
) -> Result<QueryResponse, QueryError> {
    let _row_lock_timeout =
        super::tx::select_lock_wait_timeout_guard(session, &rp.presentation_select);
    let select = &rp.presentation_select;
    authorize_prepared_select(db, session, rp, source)?;
    run_checked_compiled_select(
        db,
        session,
        select,
        &rp.compiled,
        txn,
        connection_id,
        rp.compiled.mdl_requests(),
        &rp.compiled.deps,
        &rp.compiled.object_deps,
    )
}

/// Execute one freshly planned artifact through the cached semantic envelope.
/// MDL and authorization remain live checks on every execution exactly as on
/// the shared-plan path.
pub(super) fn run_uncached_compiled_select(
    db: &Arc<Database>,
    session: &SessionContext,
    template: &PreparedSelectTemplate,
    compiled: &crate::engine::cache::CompiledSelectPlan,
    txn: TxnView,
    connection_id: u64,
) -> Result<QueryResponse, QueryError> {
    let _row_lock_timeout = super::tx::select_lock_wait_timeout_guard(session, &template.select);
    authorize_prepared_template(db, session, template)?;
    run_checked_compiled_select(
        db,
        session,
        &template.select,
        compiled,
        txn,
        connection_id,
        &template.mdl_requests,
        &template.deps,
        &template.object_deps,
    )
}

/// Authorization and timeout scope belong to the caller; both artifacts
/// acquire MDL before checking dependencies or charging a question.
#[inline]
fn run_checked_compiled_select(
    db: &Arc<Database>,
    session: &SessionContext,
    select: &Select,
    compiled: &crate::engine::cache::CompiledSelectPlan,
    txn: TxnView,
    connection_id: u64,
    mdl_requests: &[crate::storage::MdlRequest],
    deps: &[crate::engine::cache::PlanDep],
    object_deps: &[crate::engine::cache::ObjectDep],
) -> Result<QueryResponse, QueryError> {
    let mdl_guard = acquire_prepared_select_mdl(db, session, select, mdl_requests)?;
    let mdl_scope = super::stream_mdl::StatementScope::enter(db, connection_id);
    let result = if !plan_deps_match_catalog(db, deps)
        || !plan_object_deps_match_catalog(db, object_deps)
    {
        Err(crate::storage::error(
            crate::error::catalog::ER_NEED_REPREPARE,
            "table definition changed before compiled SELECT acquired metadata locks",
        ))
    } else {
        charge_prepared_select_question(session).and_then(|()| {
            for check in &compiled.charset_parameters {
                check.validate()?;
            }

            if compiled.access_cost_current(db) {
                return execute_compiled_select(db, txn, select, compiled);
            }
            // A lock wait can outlive the access-cost mode captured
            // by the prepared memo. Re-plan once under the granted
            // MDL, retaining the current parameter scope and semantic
            // envelope. Cost churn must not become a reprepare error.
            let physical = Arc::new(crate::engine::params::with_current_params(|params, _| {
                crate::planner::with_planning_params(params.unwrap_or(&[]), || {
                    crate::planner::plan_prepared_physical_select(db, select)
                })
            })?);
            let current = crate::engine::cache::CompiledSelectPlan::new(
                Arc::new(select.clone()),
                physical,
                smallvec::SmallVec::new(),
                smallvec::SmallVec::new(),
                compiled.epoch,
            );
            db.record_prepared_plan_compile();
            db.record_select_operator_compile();
            execute_compiled_select(db, txn, select, &current)
        })
    };
    // Preserve transaction-duration tickets, atomic fast grants and the
    // ticketed statement-duration release policy carried by the guard.
    super::stream_mdl::finish(db, connection_id, mdl_guard, result, mdl_scope.outermost())
}

// Charge only after MDL/dependency validation: the protocol retries pending
// locks and stale plans, and those pre-execution attempts must not charge twice.
fn charge_prepared_select_question(session: &SessionContext) -> Result<(), QueryError> {
    if session.internal_system_session {
        return Ok(());
    }
    crate::engine::auth::charge_question(
        &session.authenticated_as,
        session.account_limits.max_questions,
    )
}

fn authorize_prepared_template(
    db: &Arc<Database>,
    session: &SessionContext,
    template: &PreparedSelectTemplate,
) -> Result<(), QueryError> {
    if super::dispatch::prepared_auth_cache_allowed(session)
        && template.authorization_account == session.authenticated_as
    {
        db.ensure_operational()?;
        let current_epoch = crate::engine::auth::authorization_generation();
        if current_epoch != 0
            && template.authorized_auth_epoch.load(Ordering::Acquire) == current_epoch
        {
            return Ok(());
        }
    }
    let authorized_epoch = authorize_prepared_statement_with_epoch(
        db,
        session,
        &Statement::Select((*template.select).clone()),
        &template.required_privileges,
    )?;
    if super::dispatch::prepared_auth_cache_allowed(session)
        && template.authorization_account == session.authenticated_as
    {
        template
            .authorized_auth_epoch
            .store(authorized_epoch, Ordering::Release);
    }
    Ok(())
}

fn authorize_prepared_select(
    db: &Arc<Database>,
    session: &SessionContext,
    rp: &PreparedSelectMemo,
    source: &Statement,
) -> Result<(), QueryError> {
    if super::dispatch::prepared_auth_cache_allowed(session)
        && rp.authorization_account == session.authenticated_as
    {
        db.ensure_operational()?;
        let current_epoch = crate::engine::auth::authorization_generation();
        if current_epoch != 0 && rp.authorized_auth_epoch.load(Ordering::Acquire) == current_epoch {
            return Ok(());
        }
    }

    // Column grants must cover the original projection, including any
    // columns discarded while merging a derived input.
    let presentation;
    let statement = if matches!(source, Statement::Select(s) if super::workload_execution::needs_derived_binding(s))
    {
        source
    } else {
        presentation = Statement::Select((*rp.presentation_select).clone());
        &presentation
    };
    let authorized_epoch = authorize_prepared_statement_with_epoch(
        db,
        session,
        statement,
        rp.compiled.required_privileges(),
    )?;
    if super::dispatch::prepared_auth_cache_allowed(session)
        && rp.authorization_account == session.authenticated_as
    {
        rp.authorized_auth_epoch
            .store(authorized_epoch, Ordering::Release);
    }
    Ok(())
}
