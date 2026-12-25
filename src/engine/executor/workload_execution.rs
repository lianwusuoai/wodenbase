//! Cost preparation shared by protocol admission and embedded execution.
//! Preparation never reads user rows, opens a transaction, or runs a routine.
use super::*;
use crate::util::workload::{self, Priority, Ticket};

/// These sources cannot enter the prepared physical planner directly.
/// A join against a derived table needs binding, and the simple derived
/// flattener also rejects an inner block with another derived source.
/// Execution can still merge them after validating the original scopes.
pub(crate) fn needs_derived_binding(select: &Select) -> bool {
    select.joins.iter().any(|j| j.derived.is_some())
        || select
            .derived
            .as_ref()
            .and_then(|q| q.as_select())
            .is_some_and(|inner| {
                inner.derived.is_some() || inner.joins.iter().any(|j| j.derived.is_some())
            })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DerivedSource {
    ExactText,
    FilterTemplate,
    Prepared,
}

#[derive(Debug)]
pub struct PreparedExecution {
    pub cost: Option<f64>,
    pub fallback: Option<&'static str>,
    pub ticket: Arc<Ticket>,
    pub timeout_ms: Option<u64>,
    pub admission_started: Instant,
    pub(crate) sql: String,
    pub(crate) original_source: parking_lot::Mutex<Option<Arc<Statement>>>,
    pub(crate) select: Option<Arc<crate::engine::api::PreparedSelectMemo>>,
    // A text-template ticket may be adopted only by the same qualified
    // syntax. Literal dispatch must never execute its unbound operator tree.
    pub(super) qualified_join: Option<Arc<Statement>>,
    select_bindings: Option<SelectAdmissionBindings>,
    // Single-use input decoded from this exact SQL during text admission.
    // Prepared parameters never populate this field.
    text_probe: Option<Box<AdmittedProbe>>,
    pub(crate) uncached: Option<(
        Arc<crate::engine::api::PreparedSelectTemplate>,
        Arc<crate::engine::cache::CompiledSelectPlan>,
    )>,
    epoch: u64,
    cbo_epoch: u64,
    authorization_generation: u64,
    security_epoch: u64,
    deps: Vec<crate::engine::cache::PlanDep>,
    _charge: mem_budget::ControlledMemoryCharge,
    _deps_charge: Option<mem_budget::ControlledMemoryCharge>,
}

#[derive(Debug)]
struct AdmittedProbe {
    vector: parking_lot::Mutex<Option<crate::vector::VectorValue>>,
    _charge: mem_budget::ControlledMemoryCharge,
}

impl AdmittedProbe {
    fn capture(sql: &str, mut params: Vec<Value>) -> Option<Box<Self>> {
        if sql.len() <= TEXT_DML_SHAPE_MAX_BYTES || params.len() != 1 {
            return None;
        }
        let Value::Vector(vector) = params.pop()? else {
            return None;
        };
        let charge = mem_budget::ControlledMemoryCharge::try_new_optional(
            mem_budget::ControlledMemoryCategory::ProtocolTransient,
            std::mem::size_of::<Self>() + vector.payload.capacity(),
        )?;
        Some(Box::new(Self {
            vector: parking_lot::Mutex::new(Some(vector)),
            _charge: charge,
        }))
    }
}

#[derive(Debug)]
struct SelectAdmissionBindings {
    catalog_epoch: u64,
    // Encodes both the value and its signed/unsigned SQL domain.
    integers: smallvec::SmallVec<[i128; 4]>,
}

impl SelectAdmissionBindings {
    fn integer(value: &Value) -> Option<i128> {
        match value {
            Value::Int(value) => Some(i128::from(*value)),
            Value::UInt(value) => Some((1_i128 << 64) + i128::from(*value)),
            _ => None,
        }
    }

    fn capture(catalog_epoch: u64, params: &[Value]) -> Option<Self> {
        let mut integers = smallvec::SmallVec::new();
        if params.len() > integers.inline_size() {
            return None;
        }
        for value in params {
            integers.push(Self::integer(value)?);
        }
        Some(Self {
            catalog_epoch,
            integers,
        })
    }

    fn matches(&self, db: &Database, params: &[Value]) -> bool {
        self.catalog_epoch == db.catalog_publication_epoch()
            && self.integers.len() == params.len()
            && self
                .integers
                .iter()
                .zip(params)
                .all(|(&retained, value)| Self::integer(value) == Some(retained))
    }
}

#[derive(Debug)]
pub(crate) struct PrepareMemo {
    source: Arc<Statement>,
    select: Arc<crate::engine::api::PreparedSelectMemo>,
    sql: Arc<str>,
    params: Vec<Value>,
    _charge: mem_budget::ControlledMemoryCharge,
    _params_charge: mem_budget::ControlledMemoryCharge,
}

impl PreparedExecution {
    pub(crate) fn costed_single_table(&self) -> bool {
        self.cost.is_some() && self.deps.len() == 1
    }

    pub(super) fn take_text_probe(&self, sql: &str) -> Option<crate::vector::VectorValue> {
        let probe = self.text_probe.as_ref()?;
        if self.sql != sql {
            return None;
        }
        probe.vector.lock().take()
    }

    pub(super) fn matches_select_bindings(
        &self,
        db: &Database,
        sql: &str,
        memo: &Arc<crate::engine::api::PreparedSelectMemo>,
        params: &[Value],
    ) -> bool {
        self.select_bindings.as_ref().is_some_and(|bindings| {
            self.select
                .as_ref()
                .is_some_and(|select| Arc::ptr_eq(select, memo))
                && self.sql == sql
                && bindings.matches(db, params)
        })
    }

    pub fn is_current(&self, engine: &StorageQueryEngine) -> bool {
        // Fallbacks retain no executable access path. The ordinary dispatcher
        // binds them after admission; their own DDL cache invalidation must
        // not turn ANALYZE/DDL into an artificial need-reprepare failure.
        if self.cost.is_none() && self.select.is_none() && self.uncached.is_none() {
            return true;
        }
        self.epoch == engine.plan_cache.current_epoch()
            && self.authorization_generation == crate::engine::auth::authorization_generation()
            && self.security_epoch == engine.db.row_security_catalog_snapshot().epoch
            && (self.deps.is_empty() || select::plan_deps_match_catalog(&engine.db, &self.deps))
            && self.cbo_epoch == crate::engine::cbo::cbo_epoch()
            && self.uncached.as_ref().is_none_or(|(template, compiled)| {
                select::plan_deps_match_catalog(&engine.db, &template.deps)
                    && select::plan_object_deps_match_catalog(&engine.db, &template.object_deps)
                    && compiled.access_cost_current(&engine.db)
            })
            && self.select.as_ref().is_none_or(|memo| {
                select::plan_deps_match_catalog(&engine.db, &memo.compiled.deps)
                    && select::plan_object_deps_match_catalog(
                        &engine.db,
                        &memo.compiled.object_deps,
                    )
                    && memo.compiled.access_cost_current(&engine.db)
            })
    }

    pub fn json(&self) -> serde_json::Value {
        serde_json::json!({ "priority": self.ticket.priority.name(), "estimated_cost": self.cost,
            "fallback_reason": self.fallback, "progress_bypass": self.ticket.bypass })
    }
}

pub(super) fn transaction_progress(session: &SessionContext) -> bool {
    (session.current_txn.is_some() && !session.read_only_txn)
        || session.xa_branch.is_some()
        || session.has_explicit_table_locks()
}

impl StorageQueryEngine {
    pub(super) fn admit_prepared_transaction_progress(
        &self,
        session: &mut SessionContext,
        sql: &str,
        parsed: &Statement,
    ) -> Result<bool, QueryError> {
        if session.workload.is_some()
            || !transaction_progress(session)
            || !workload::config().enabled
            || crate::engine::cbo::trace::optimizer_trace_setting_enabled(
                &session.sysvars.optimizer_trace,
            )
        {
            return Ok(false);
        }
        let started = Instant::now();
        let mut prepared = self.prepare_transaction_progress(session, sql, parsed)?;
        Arc::get_mut(&mut prepared).unwrap().admission_started = started;
        session.workload = Some(prepared);
        session.workload_external = true;
        Ok(true)
    }

    fn prepare_transaction_progress(
        &self,
        session: &mut SessionContext,
        sql: &str,
        parsed: &Statement,
    ) -> Result<Arc<PreparedExecution>, QueryError> {
        let mut prepared = self.workload_envelope(
            session,
            sql,
            None,
            Some("transaction_progress_bypass"),
            None,
        )?;
        Arc::get_mut(&mut prepared).unwrap().timeout_ms =
            dispatch::query_deadline_ms(parsed, session);
        Ok(prepared)
    }

    pub(super) fn try_prepare_workload_from_select_memo(
        &self,
        session: &mut SessionContext,
        sql: &str,
        params: &[Value],
        memo: &Arc<crate::engine::api::PreparedSelectMemo>,
    ) -> Result<Option<Arc<PreparedExecution>>, QueryError> {
        let Some(cost) = memo.workload_cost else {
            return Ok(None);
        };
        // Stamp before validation. A catalog publication between admission
        // and execution must force a fresh parameter selectivity check.
        let catalog_epoch = self.db.catalog_publication_epoch();
        if !workload::config().enabled
            || transaction_progress(session)
            || !self.plan_cache_enabled
            || session.sysvars.wb_skip_corrupt_pages
            || !session.temp_tables.is_empty()
            || crate::engine::cbo::trace::optimizer_trace_setting_enabled(
                &session.sysvars.optimizer_trace,
            )
            || !compiled_select::memo_matches_execution(
                &self.db,
                memo,
                self.plan_cache.current_epoch(),
                session,
                params,
                &mut None,
            )
        {
            return Ok(None);
        }
        // Retain the handle's validated plan and dependencies through admission.
        // Execution still validates the plan and acquires its metadata locks.
        let mut prepared =
            self.workload_envelope(session, sql, Some(cost), None, Some(Arc::clone(memo)))?;
        if memo.selectivity_vector_dependency.get() == Some(&false) {
            Arc::get_mut(&mut prepared).unwrap().select_bindings =
                SelectAdmissionBindings::capture(catalog_epoch, params);
        }
        Ok(Some(prepared))
    }

    pub(super) fn try_prepare_workload_from_locking_memo(
        &self,
        session: &mut SessionContext,
        sql: &str,
        params: &[Value],
        memo: &crate::engine::api::PreparedDmlPlan,
    ) -> Result<Option<Arc<PreparedExecution>>, QueryError> {
        if memo.locking_point_read.is_none()
            || memo.rls_bound
            || !workload::config().enabled
            || !self.plan_cache_enabled
            || transaction_progress(session)
            || !session.temp_tables.is_empty()
            || crate::engine::cbo::trace::optimizer_trace_setting_enabled(
                &session.sysvars.optimizer_trace,
            )
        {
            return Ok(None);
        }
        let point = crate::engine::params::with_params_slice(params, || {
            prepared_dml::memo_is_valid(&self.db, memo, session, self.plan_cache.current_epoch())
                .then(|| prepared_dml::bound_locking_point_read(memo))
                .flatten()
        });
        let Some(point) = point else {
            return Ok(None);
        };
        let cost = estimate_locking_point_cost(&self.db, &point.table);
        let mut prepared = self.workload_envelope(session, sql, Some(cost), None, None)?;
        let prepared_mut = Arc::get_mut(&mut prepared).unwrap();
        prepared_mut._deps_charge = Some(mem_budget::ControlledMemoryCharge::try_new(
            mem_budget::ControlledMemoryCategory::ProtocolTransient,
            std::mem::size_of::<crate::engine::cache::PlanDep>(),
        )?);
        prepared_mut.deps = vec![(
            Arc::clone(&memo.table_key),
            memo.table_id,
            memo.table_schema_version,
        )];
        prepared_mut.timeout_ms = dispatch::query_deadline_ms(memo.statement.as_ref(), session);
        Ok(Some(prepared))
    }

    fn workload_cached_text_statement(
        &self,
        session: &SessionContext,
        sql: &str,
    ) -> Option<(Arc<Statement>, Vec<Value>, Arc<str>)> {
        // Tableless SELECTs have no physical template. Prefer their exact
        // parse cache instead of probing an inapplicable parameterized shape.
        // This conservative byte check only chooses a cache route; statements
        // with FROM inside a literal still use the ordinary parser/planner.
        if select_keyword_prefix(sql)
            && !sql
                .as_bytes()
                .windows(4)
                .any(|word| word.eq_ignore_ascii_case(b"FROM"))
        {
            return None;
        }
        self.cached_text_statement(session, sql)
    }

    // Only a previously bound join can supply a complete physical cost.
    // A cache miss keeps conservative admission without invoking the planner.
    fn cached_join_admission(
        &self,
        session: &mut SessionContext,
        sql: &str,
    ) -> Result<Option<Arc<PreparedExecution>>, QueryError> {
        let Some(shape) = session.derived_text.as_ref() else {
            return Ok(None);
        };
        let bits = crate::engine::api::parse_temporal_sql_mode_bits(&session.sql_mode);
        let Some((template, params, key)) = shape.join_binding(sql, bits) else {
            return Ok(None);
        };
        let Some(qualified) = self.cached_qualified_text(session, &Arc::downgrade(&template))
        else {
            return Ok(None);
        };
        crate::engine::params::with_auto_params_slice(&params, || {
            let previous = session.workload_spare.as_ref().and_then(|last| {
                last.qualified_join
                    .as_ref()
                    .filter(|q| Arc::ptr_eq(q, &qualified))?;
                last.select.clone()
            });
            let Some(memo) = previous.or_else(|| {
                self.prepare_shortcuts.lookup(
                    &self.db,
                    self.plan_cache.current_epoch(),
                    session,
                    &key,
                    &qualified,
                )
            }) else {
                return Ok(None);
            };
            let mut ticket =
                self.try_prepare_workload_from_select_memo(session, sql, &params, &memo)?;
            if let Some(ticket) = &mut ticket {
                Arc::get_mut(ticket).unwrap().qualified_join = Some(qualified);
            }
            Ok(ticket)
        })
    }

    fn derived_select_admission(
        &self,
        session: &mut SessionContext,
        sql: &str,
        source: &Arc<Statement>,
        kind: DerivedSource,
    ) -> Result<Option<Arc<PreparedExecution>>, QueryError> {
        let Statement::Select(select) = source.as_ref() else {
            return Ok(None);
        };
        if !needs_derived_binding(select)
            || !((kind != DerivedSource::Prepared || select.derived.is_some())
                && tx::can_use_read_only_select(session, select)
                || select::extremum_join::candidate(select)
                    && tx::can_use_prepared_read(session, tx::select_has_locking_read(select)))
            || transaction_progress(session)
            || crate::engine::ai::sql::statement_has_ai(source)
            || crate::engine::http::statement_has_http(source)
            || self.sql_may_call_http(sql)
        {
            return Ok(None);
        }
        if kind != DerivedSource::Prepared
            && self.plan_cache_enabled
            && session.temp_tables.is_empty()
            && !session.sysvars.wb_skip_corrupt_pages
            && crate::engine::auto_param::AutoParameterizeMode::from_env()
                != crate::engine::auto_param::AutoParameterizeMode::Off
        {
            if let Some(mut prepared) = self.cached_join_admission(session, sql)? {
                let execution = Arc::get_mut(&mut prepared).unwrap();
                execution.timeout_ms = dispatch::query_deadline_ms(source, session);
                if kind == DerivedSource::ExactText {
                    *execution.original_source.get_mut() = Some(Arc::clone(source));
                }
                return Ok(Some(prepared));
            }
        }
        // Client bindings are not active yet. Never use a previous binding
        // to prove a single endpoint or retain it in the admission ticket.
        let endpoint = if kind == DerivedSource::ExactText {
            select::extremum_join::endpoint_table(&self.db, session, select)
        } else {
            None
        };
        let cost = endpoint
            .as_ref()
            .map(|table| estimate_locking_point_cost(&self.db, table));
        let mut prepared = self.workload_envelope(session, sql, cost, None, None)?;
        let execution = Arc::get_mut(&mut prepared).unwrap();
        if let Some(table) = endpoint {
            let dep = table_plan_dep(&table);
            execution._deps_charge = Some(mem_budget::ControlledMemoryCharge::try_new(
                mem_budget::ControlledMemoryCategory::ProtocolTransient,
                std::mem::size_of_val(&dep),
            )?);
            execution.deps = vec![dep];
        }
        execution.timeout_ms = dispatch::query_deadline_ms(source, session);
        if kind == DerivedSource::ExactText {
            *execution.original_source.get_mut() = Some(Arc::clone(source));
        }
        Ok(Some(prepared))
    }

    pub(super) fn try_prepare_workload_execution(
        &self,
        session: &mut SessionContext,
        sql: &str,
        parsed: Option<&Arc<Statement>>,
        params: &[Value],
    ) -> Result<Option<Arc<PreparedExecution>>, QueryError> {
        if !workload::config().enabled {
            return Ok(None);
        }
        if classify_simple_txn_control(sql).is_some() {
            return Ok(Some(self.workload_envelope(
                session,
                sql,
                Some(0.0),
                None,
                None,
            )?));
        }
        if crate::engine::cbo::trace::optimizer_trace_setting_enabled(
            &session.sysvars.optimizer_trace,
        ) {
            return Ok(Some(self.workload_envelope(
                session,
                sql,
                None,
                Some("instrumented_statement"),
                None,
            )?));
        }
        if sql.len() <= 256 && crate::mysql::session::is_simple_session_set_sql(sql) {
            // Match the protocol's existing inline eligibility. Plain session
            // assignments need neither a physical plan nor a planning worker.
            return self
                .workload_envelope(session, sql, Some(0.0), None, None)
                .map(Some);
        }
        if let Some(parsed) = parsed.filter(|_| transaction_progress(session)) {
            // Admission already knows the class. Let the prepared executor
            // validate and bind its own memo once, using the live parameters.
            return self
                .prepare_transaction_progress(session, sql, parsed)
                .map(Some);
        }
        if let Some(source) = parsed {
            if let Some(execution) =
                self.derived_select_admission(session, sql, source, DerivedSource::Prepared)?
            {
                return Ok(Some(execution));
            }
        }
        let mode = crate::engine::api::parse_temporal_sql_mode_bits(&session.sql_mode);
        if let Some((source, parser_mode, epoch, cost)) = &session.workload_constant {
            if source.as_ref() == sql
                && *parser_mode == mode
                && *epoch == crate::engine::cbo::cbo_epoch()
                && !sql.contains("/*+")
            {
                let cost = *cost;
                let mut prepared = self.workload_envelope(session, sql, Some(cost), None, None)?;
                Arc::get_mut(&mut prepared).unwrap().timeout_ms =
                    Some(session.sysvars.max_execution_time_ms);
                return Ok(Some(prepared));
            }
        }
        if parsed.is_none()
            && params.is_empty()
            && select_keyword_prefix(sql)
            && sql.len() <= TEXT_DML_SHAPE_MAX_BYTES
            && memchr::memchr_iter(b'(', sql.as_bytes())
                .any(|i| select_keyword_prefix(&sql[i + 1..]))
        {
            // Share only parser-proven syntax. Qualification, privileges,
            // parameter tiers and dependencies remain execution-local checks.
            if !session
                .derived_text
                .as_ref()
                .is_some_and(|shape| shape.values(sql, mode).is_some())
            {
                let recent = self
                    .recent_join_text
                    .try_lock()
                    .and_then(|slot| slot.clone());
                if let Some(shape) = recent.filter(|shape| shape.values(sql, mode).is_some()) {
                    session.derived_text = Some(shape);
                }
            }
            let key = crate::engine::cache::ParsedStatementKey::new(sql, mode);
            let source = self
                .statement_cache
                .get(&key)
                .map(|s| (s, DerivedSource::ExactText))
                .or_else(|| {
                    let shape = session.derived_text.as_ref()?;
                    if shape.join_shape.is_some() {
                        // Admission needs only the read class and deadline.
                        // Never publish an unbound template as literal SQL or
                        // fill the shared statement cache with one AST per value.
                        shape.values(sql, mode)?;
                        return Some((Arc::clone(&shape.template), DerivedSource::FilterTemplate));
                    }
                    let rebound = shape.bind(sql, mode)?;
                    Some((
                        self.statement_cache.insert(key, Arc::new(rebound)),
                        DerivedSource::ExactText,
                    ))
                });
            if let Some((source, kind)) = source {
                if let Some(execution) =
                    self.derived_select_admission(session, sql, &source, kind)?
                {
                    self.db.record_select_parse_cache_hit();
                    return Ok(Some(execution));
                }
            }
        }
        if let Some((memo, probe)) = self.reusable_workload_select(session, sql, parsed, params) {
            let mut prepared =
                self.workload_envelope(session, sql, memo.workload_cost, None, Some(memo))?;
            Arc::get_mut(&mut prepared).unwrap().text_probe = probe;
            return Ok(Some(prepared));
        }
        // The only long, parameterized read accepted by the text scanner
        // is a non-locking table probe. After a plan miss it cannot use the
        // inline constant or locking-point estimators below. Let the planning
        // worker bind the input once and transfer it to the executor.
        if parsed.is_none() && sql.len() > TEXT_DML_SHAPE_MAX_BYTES && select_keyword_prefix(sql) {
            return Ok(None);
        }
        let candidate;
        let mut candidate_params = None;
        let input = if let Some(parsed) = parsed {
            Some(parsed)
        } else if let Some((source, params, _)) = self.workload_cached_text_statement(session, sql)
        {
            candidate = source;
            candidate_params = Some(params);
            Some(&candidate)
        } else if sql.len() <= 256 {
            let Ok(parsed) = self.parse_cached_statement(session, sql) else {
                return Ok(None);
            };
            candidate = parsed;
            Some(&candidate)
        } else {
            None
        };
        if let Some(source) = input {
            if crate::engine::ai::sql::statement_has_ai(source)
                || crate::engine::http::statement_has_http(source)
            {
                return Ok(None);
            }
            let can_cost_inline = match source.as_ref() {
                Statement::Insert(_) | Statement::Update(_) | Statement::Delete(_) => true,
                Statement::Select(select) => {
                    select.from.is_empty()
                        || (select.for_update && !statement_refs_temp_table(session, source))
                }
                _ => false,
            };
            if can_cost_inline {
                let params = candidate_params.as_deref().unwrap_or(params);
                let mut qualified = (**source).clone();
                if qualify_statement_tables(&self.db, session, &mut qualified).is_ok() {
                    let estimate =
                        crate::engine::params::with_params_slice(params, || match &qualified {
                            Statement::Select(select) if select.for_update => {
                                locking_point_cost(&self.db, select).map(|estimate| {
                                    estimate
                                        .map(|(table, cost)| (cost, vec![table_plan_dep(&table)]))
                                })
                            }
                            _ => estimate_statement_cost(&self.db, &qualified).map(|estimate| {
                                estimate.map(|cost| (cost, statement_deps(&self.db, &qualified)))
                            }),
                        })
                        .ok()
                        .flatten();
                    if let Some((cost, deps)) = estimate {
                        if matches!(source.as_ref(), Statement::Select(select) if select.from.is_empty())
                        {
                            session.workload_constant =
                                Some((Arc::from(sql), mode, crate::engine::cbo::cbo_epoch(), cost));
                        }
                        let mut prepared =
                            self.workload_envelope(session, sql, Some(cost), None, None)?;
                        let charge = mem_budget::ControlledMemoryCharge::try_new(
                            mem_budget::ControlledMemoryCategory::ProtocolTransient,
                            deps.capacity() * std::mem::size_of::<crate::engine::cache::PlanDep>(),
                        )?;
                        let prepared_mut = Arc::get_mut(&mut prepared).unwrap();
                        if parsed.is_none() && candidate_params.as_ref().is_none_or(Vec::is_empty) {
                            *prepared_mut.original_source.get_mut() = Some(Arc::clone(source));
                        }
                        prepared_mut.timeout_ms =
                            dispatch::query_deadline_ms(source.as_ref(), session);
                        prepared_mut.deps = deps;
                        prepared_mut._deps_charge = Some(charge);
                        return Ok(Some(prepared));
                    }
                }
            }
        }
        Ok(None)
    }

    fn reusable_workload_select(
        &self,
        session: &SessionContext,
        sql: &str,
        parsed: Option<&Arc<Statement>>,
        params: &[Value],
    ) -> Option<(
        Arc<crate::engine::api::PreparedSelectMemo>,
        Option<Box<AdmittedProbe>>,
    )> {
        let Some(cached) = session.workload_memo.as_ref() else {
            return None;
        };
        let mut text = None;
        let (source, params) = if let Some(parsed) = parsed {
            (parsed, params)
        } else if cached.sql.as_ref() == sql {
            (&cached.source, cached.params.as_slice())
        } else {
            text = self.workload_cached_text_statement(session, sql);
            let Some((source, params, _)) = &text else {
                return None;
            };
            (source, params.as_slice())
        };
        if !Arc::ptr_eq(source, &cached.source) {
            return None;
        }
        let memo = compiled_select::reusable_memo(
            &self.db,
            &cached.select,
            self.plan_cache.current_epoch(),
            session,
            params,
        );
        let Some(memo) = memo else { return None };
        let probe = text.and_then(|(_, params, _)| AdmittedProbe::capture(sql, params));
        Some((memo, probe))
    }

    fn workload_envelope(
        &self,
        session: &mut SessionContext,
        sql: &str,
        cost: Option<f64>,
        fallback: Option<&'static str>,
        select: Option<Arc<crate::engine::api::PreparedSelectMemo>>,
    ) -> Result<Arc<PreparedExecution>, QueryError> {
        let cost = cost.filter(|cost| cost.is_finite() && *cost >= 0.0);
        let fallback = fallback.or_else(|| cost.is_none().then_some("complete_cost_unavailable"));
        let progress = transaction_progress(session) || classify_simple_txn_control(sql).is_some();
        let priority = if progress {
            Priority::High
        } else {
            workload::config().classify(cost)
        };
        if let Some(handle) = &session.cancel_handle {
            handle.session_handle_ref().set_workload_priority(priority);
        }
        // Pure progress and fallback tickets do not reference executable
        // metadata. They must not acquire catalog snapshots on every use.
        let (epoch, cbo_epoch, authorization_generation, security_epoch) =
            if cost.is_some() || select.is_some() {
                (
                    self.plan_cache.current_epoch(),
                    crate::engine::cbo::cbo_epoch(),
                    crate::engine::auth::authorization_generation(),
                    self.db.row_security_catalog_snapshot().epoch,
                )
            } else {
                (0, 0, 0, 0)
            };
        if let Some(mut prepared) = session.workload_spare.take() {
            if let Some(value) = Arc::get_mut(&mut prepared) {
                if let Some(ticket) = Arc::get_mut(&mut value.ticket) {
                    if ticket.reset(priority, progress, session.current_cancel_token().cloned()) {
                        let required = std::mem::size_of::<PreparedExecution>()
                            + std::mem::size_of::<Ticket>()
                            + sql.len();
                        if required > value._charge.bytes() {
                            value._charge.try_grow(required - value._charge.bytes())?;
                        }
                        *value.original_source.get_mut() = None;
                        value.cost = cost;
                        value.fallback = fallback;
                        value.sql.clear();
                        value.sql.reserve_exact(sql.len());
                        value.sql.push_str(sql);
                        value.select = select;
                        value.qualified_join = None;
                        value.select_bindings = None;
                        value.text_probe = None;
                        value.uncached = None;
                        value.deps = Vec::new();
                        value._deps_charge = None;
                        value.timeout_ms = value.select.as_ref().map(|memo| {
                            dispatch::select_deadline_ms(&memo.presentation_select, session)
                        });
                        value.admission_started = Instant::now();
                        value.epoch = epoch;
                        value.cbo_epoch = cbo_epoch;
                        value.authorization_generation = authorization_generation;
                        value.security_epoch = security_epoch;
                        return Ok(prepared);
                    }
                }
            }
        }
        Ok(Arc::new(PreparedExecution {
            cost,
            fallback,
            ticket: Ticket::cancellable(
                priority,
                progress,
                session.current_cancel_token().cloned(),
            ),
            timeout_ms: select
                .as_ref()
                .map(|memo| dispatch::select_deadline_ms(&memo.presentation_select, session)),
            admission_started: Instant::now(),
            sql: sql.to_owned(),
            original_source: parking_lot::Mutex::new(None),
            select,
            qualified_join: None,
            select_bindings: None,
            text_probe: None,
            uncached: None,
            epoch,
            cbo_epoch,
            authorization_generation,
            security_epoch,
            deps: Vec::new(),
            _charge: execution_charge(sql, &[], classify_simple_txn_control(sql).is_some())?,
            _deps_charge: None,
        }))
    }

    pub(super) fn prepare_workload_execution(
        &self,
        session: &mut SessionContext,
        sql: &str,
        parsed: Option<&Arc<Statement>>,
        params: &[Value],
    ) -> Result<Option<Arc<PreparedExecution>>, QueryError> {
        if !workload::config().enabled || workload::current().is_some() {
            return Ok(None);
        }
        session.check_cancelled()?;
        let _cancel = crate::engine::cancel::install_session_cancel_context(session);
        if crate::engine::cbo::trace::optimizer_trace_setting_enabled(
            &session.sysvars.optimizer_trace,
        ) {
            return Ok(Some(self.workload_envelope(
                session,
                sql,
                None,
                Some("instrumented_statement"),
                None,
            )?));
        }
        if classify_simple_txn_control(sql).is_some()
            || (sql.len() <= 256 && crate::mysql::session::is_simple_session_set_sql(sql))
        {
            return self
                .workload_envelope(session, sql, Some(0.0), None, None)
                .map(Some);
        }
        let _rls = crate::engine::rls::EvaluationScope::enter_statement(&self.db);
        let _group_concat =
            select::aggregate::enter_group_concat_max_len(session.group_concat_max_len);
        let _reclaim = mem_budget::ReclaimDatabaseScope::enter(&self.db);
        let _mode = crate::parser::ParserSqlModeGuard::activate_effective_session(
            crate::engine::api::parse_temporal_sql_mode_bits(&session.sql_mode),
        );
        let _warnings = crate::engine::api::StatementWarningSinkScope::enter();
        let mut owned_params = None;
        let source = match parsed {
            Some(parsed) => Arc::clone(parsed),
            None => {
                if let Some((source, params, _)) = self.workload_cached_text_statement(session, sql)
                {
                    owned_params = Some(params);
                    source
                } else {
                    // The text-DML executor consumes large literal payloads.
                    // Caching admission's copy keeps another Arc alive, forcing
                    // execution to clone every row/string instead of moving it.
                    // Keep the same envelope as the reusable DML shape path;
                    // small texts and prepared inputs retain their cache route.
                    let parsed =
                        if sql.len() > TEXT_DML_SHAPE_MAX_BYTES && bulk_dml_keyword_prefix(sql) {
                            parse_statement(sql)
                                .map(Arc::new)
                                .map_err(parse_error_to_query_error)
                        } else {
                            self.parse_cached_statement(session, sql)
                        };
                    match parsed {
                        Ok(statement) => statement,
                        Err(_) => {
                            return Ok(Some(self.workload_envelope(
                                session,
                                sql,
                                None,
                                Some("unparsed_statement"),
                                None,
                            )?));
                        }
                    }
                }
            }
        };
        if parsed.is_none() && params.is_empty() && owned_params.is_none() {
            if let Some(execution) =
                self.derived_select_admission(session, sql, &source, DerivedSource::ExactText)?
            {
                let bits = crate::engine::api::parse_temporal_sql_mode_bits(&session.sql_mode);
                if let Some(shape) = DerivedText::compile(sql, &source, bits).or_else(|| {
                    (self.plan_cache_enabled
                        && crate::engine::auto_param::AutoParameterizeMode::from_env()
                            != crate::engine::auto_param::AutoParameterizeMode::Off)
                        .then(|| DerivedText::compile_join(sql, &source, bits))
                        .flatten()
                }) {
                    if shape.join_shape.is_some() {
                        if let Some(mut slot) = self.recent_join_text.try_lock() {
                            let previous = slot.replace(Arc::clone(&shape));
                            drop(slot);
                            drop(previous);
                        }
                    }
                    session.derived_text = Some(shape);
                }
                return Ok(Some(execution));
            }
        }
        let mut bound = params;
        let _deadline = dispatch::query_deadline_ms(source.as_ref(), session)
            .filter(|ms| *ms > 0)
            .and_then(|ms| {
                crate::engine::cancel::install_query_deadline(Duration::from_millis(ms))
            });
        if let Some(params) = &owned_params {
            bound = params;
        }
        let progress = transaction_progress(session) || is_progress_statement(&source);
        let mut deps = Vec::new();
        let mut cost = None;
        let mut fallback = None;
        let mut memo = None;
        let mut memo_source = Arc::clone(&source);
        let mut uncached = None;
        let mut literal_values = false;
        let memo_params;
        if is_progress_statement(&source) {
            cost = Some(0.0);
        } else if let Some((insert_cost, insert_deps)) =
            literal_insert_cost(&self.db, session, &source)
        {
            cost = Some(insert_cost);
            deps = insert_deps;
            literal_values = true;
        } else {
            let cached = session.workload_memo.as_ref().filter(|memo| {
                matches!(source.as_ref(), Statement::Select(_))
                    && Arc::ptr_eq(&memo.source, &source)
            });
            if let Some(cached) = cached {
                memo = compiled_select::reusable_memo(
                    &self.db,
                    &cached.select,
                    self.plan_cache.current_epoch(),
                    session,
                    bound,
                );
            }
            if memo.is_some() {
                memo_params = retained_bindings(bound);
            } else {
                let mut statement = (*source).clone();
                // Text statements use the same automatic parameterization as
                // their ordinary execution path. Prepared inputs are already
                // numbered and must retain the client's bindings.
                let auto;
                let published_params;
                if parsed.is_none() && owned_params.as_ref().is_none_or(Vec::is_empty) {
                    let mode = if !self.plan_cache_enabled {
                        crate::engine::auto_param::AutoParameterizeMode::Off
                    } else {
                        auto_param_mode_for_statement(
                            &self.db,
                            session,
                            &statement,
                            crate::engine::auto_param::AutoParameterizeMode::from_env(),
                        )
                    };
                    auto = crate::engine::auto_param::auto_parameterize(mode, &mut statement);
                    bound = &auto.params;
                    let mut published_vehicle = false;
                    if self.plan_cache_enabled
                        && auto.fingerprint.is_some()
                        && matches!(statement, Statement::Select(_))
                    {
                        // Preparation must publish the same parser-proven text
                        // vehicle as execution. A cached literal AST otherwise
                        // diverts COM_QUERY into one compiled plan per value.
                        if let Some((published, bindings)) =
                            self.cache_text_statement_shape(session, sql, &statement, &auto)
                        {
                            statement = (*published).clone();
                            // The text vehicle can omit synthetic IN padding.
                            published_params = bindings;
                            bound = &published_params;
                            memo_source = published;
                            published_vehicle = true;
                        }
                    }
                    if !published_vehicle
                        && !auto.params.is_empty()
                        && matches!(statement, Statement::Select(_))
                    {
                        // The protocol has an exact, zero-bind literal vehicle.
                        // A partial rewrite (for example LIMIT alone) cannot
                        // be adopted with that vehicle's empty parameter list.
                        statement = (*source).clone();
                        bound = &[];
                    }
                }
                memo_params = retained_bindings(bound);
                if qualify_statement_tables(&self.db, session, &mut statement).is_ok() {
                    deps = statement_deps(&self.db, &statement);
                    let _tuning =
                        tuning::enter(tuning::ExecutorTuningSnapshot::capture_for_session(
                            session.sysvars.wb_parallel_degree,
                        ));
                    let _zone_map = crate::storage::schema::ZoneMapOptimizerScope::install(
                        !session.sysvars.optimizer_switch.contains("zone_map=off"),
                    );
                    self.attach_expression_registry(session);
                    crate::engine::expr::with_session_expr_info(session, || {
                        // Text execution injects this proven ORDER/LIMIT bound
                        // before its plan-cache lookup. Prepare that same AST.
                        if parsed.is_none() {
                            if let Statement::Select(select) = &mut statement {
                                dispatch::apply_sql_select_limit(session, select);
                                if let Some(table) = select.table.clone() {
                                    let _ = select::inject_order_limit_lower_bound(
                                        &self.db, select, &table,
                                    );
                                }
                            }
                        }
                        if matches!(&statement, Statement::Select(_))
                            && self.plan_cache_enabled
                            && !crate::engine::ai::sql::statement_has_ai(&statement)
                            && !crate::engine::http::statement_has_http(&statement)
                        {
                            memo = compiled_select::compile_prepared_select_from_memo(
                                &self.db,
                                session,
                                &statement,
                                bound,
                                &self.plan_cache,
                                None,
                            )
                            .map(Arc::new);
                        }
                        if !self.plan_cache_enabled && matches!(&statement, Statement::Select(_)) {
                            if let Some((template, compiled)) =
                                compiled_select::compile_uncached_prepared_select(
                                    &self.db,
                                    session,
                                    &Arc::new(statement.clone()),
                                    bound,
                                    self.plan_cache.current_epoch(),
                                )
                            {
                                cost = Some(planner::plan_cost(&compiled.physical).total);
                                uncached = Some((template, Arc::new(compiled)));
                            }
                        }
                        if memo.is_none() {
                            if let Statement::Insert(insert) = &statement {
                                if triggers::table_has_insert_triggers(&self.db, &insert.table) {
                                    return;
                                }
                                if let crate::parser::InsertSource::Query(
                                    crate::parser::QueryExpr::Select(input),
                                ) = &insert.source
                                {
                                    memo = compiled_select::compile_prepared_select_from_memo(
                                        &self.db,
                                        session,
                                        &Arc::new(Statement::Select((**input).clone())),
                                        bound,
                                        &self.plan_cache,
                                        None,
                                    )
                                    .map(Arc::new);
                                    if let Some(input) = &memo {
                                        if let Ok(table) = self.db.table(&insert.table) {
                                            cost = Some(
                                                planner::plan_cost(&input.compiled.physical).total
                                                    + write_cost(
                                                        &table,
                                                        planner::estimated_rows(
                                                            &input.compiled.physical,
                                                        ),
                                                    ),
                                            );
                                        }
                                    }
                                }
                            }
                        }
                        if memo.is_none()
                            && uncached.is_none()
                            && !matches!(&statement, Statement::Select(select)
                                if select.for_update && statement_refs_temp_table(session, &source))
                        {
                            cost = crate::engine::params::with_params_slice(bound, || {
                                estimate_statement_cost(&self.db, &statement)
                            })
                            .ok()
                            .flatten();
                        }
                    });
                }
            }
            if let Some(select) = &memo {
                if select.workload_cost.is_none() {
                    cost = None;
                    fallback = Some("unresolved_subquery_cost");
                } else {
                    cost = cost.or(select.workload_cost);
                }
                if matches!(source.as_ref(), Statement::Select(_)) {
                    if let Some((memo_params, params_charge)) = memo_params {
                        let bytes = std::mem::size_of::<PrepareMemo>() + sql.len();
                        if let Some(charge) = mem_budget::ControlledMemoryCharge::try_new_optional(
                            mem_budget::ControlledMemoryCategory::DerivedCache,
                            bytes,
                        ) {
                            session.workload_memo = Some(Arc::new(PrepareMemo {
                                source: Arc::clone(&memo_source),
                                select: Arc::clone(select),
                                sql: Arc::from(sql),
                                params: memo_params,
                                _charge: charge,
                                _params_charge: params_charge,
                            }));
                        }
                    }
                }
            }
            if cost.is_none() {
                fallback = Some("complete_cost_unavailable");
            }
        }
        if uncached
            .as_ref()
            .is_some_and(|(template, _)| select_has_residual_subqueries(&template.select))
        {
            cost = None;
            fallback = Some("unresolved_subquery_cost");
        }
        let priority = if progress {
            Priority::High
        } else {
            workload::config().classify(cost)
        };
        let mut execution = Arc::new(PreparedExecution {
            cost,
            fallback,
            ticket: Ticket::cancellable(
                priority,
                progress,
                session.current_cancel_token().cloned(),
            ),
            timeout_ms: dispatch::query_deadline_ms(source.as_ref(), session),
            admission_started: Instant::now(),
            sql: sql.to_owned(),
            original_source: parking_lot::Mutex::new(
                (parsed.is_none() && owned_params.as_ref().is_none_or(Vec::is_empty))
                    .then(|| Arc::clone(&source)),
            ),
            select: memo,
            qualified_join: None,
            select_bindings: None,
            text_probe: owned_params.and_then(|params| AdmittedProbe::capture(sql, params)),
            uncached,
            epoch: self.plan_cache.current_epoch(),
            cbo_epoch: crate::engine::cbo::cbo_epoch(),
            authorization_generation: crate::engine::auth::authorization_generation(),
            security_epoch: self.db.row_security_catalog_snapshot().epoch,
            _charge: execution_charge(sql, &deps, is_progress_statement(source.as_ref()))?,
            _deps_charge: None,
            deps,
        });
        // The borrowed costing proof also excludes all executable expression
        // nodes. Keep catalog-aware hidden dependencies on the ordinary route.
        if (!literal_values
            && (crate::engine::ai::sql::statement_has_ai(&source)
                || crate::engine::http::statement_has_http(&source)))
            || self.sql_may_call_http(sql)
        {
            // Network/provider concurrency is governed by its independent
            // coordinator budget; waiting RPCs must not consume CPU admission.
            Arc::get_mut(&mut Arc::get_mut(&mut execution).unwrap().ticket)
                .unwrap()
                .external_io = true;
        }
        if let Some(handle) = &session.cancel_handle {
            handle.session_handle_ref().set_workload_priority(priority);
        }
        Ok(Some(execution))
    }
}

pub(super) fn select_has_residual_subqueries(select: &Select) -> bool {
    struct Queries(usize);
    impl crate::parser::visit::AstVisitor for Queries {
        fn enter_select(&mut self, _: &Select) {
            self.0 += 1;
        }
    }
    let mut queries = Queries(0);
    crate::parser::visit::visit_select(&mut queries, select);
    queries.0 > 1
}

fn execution_charge(
    sql: &str,
    deps: &[crate::engine::cache::PlanDep],
    progress: bool,
) -> Result<mem_budget::ControlledMemoryCharge, QueryError> {
    let bytes = std::mem::size_of::<PreparedExecution>()
        + std::mem::size_of::<Ticket>()
        + sql.len()
        + deps.len() * std::mem::size_of::<crate::engine::cache::PlanDep>() * 2;
    let reserve = || {
        mem_budget::ControlledMemoryCharge::try_new(
            mem_budget::ControlledMemoryCategory::ProtocolTransient,
            bytes,
        )
    };
    if progress {
        mem_budget::with_critical_memory_reservations(reserve)
    } else {
        reserve()
    }
}

fn retained_bindings(params: &[Value]) -> Option<(Vec<Value>, mem_budget::ControlledMemoryCharge)> {
    let charge = mem_budget::ControlledMemoryCharge::try_new_optional(
        mem_budget::ControlledMemoryCategory::DerivedCache,
        mem_budget::estimate_row_bytes(params),
    )?;
    Some((params.to_vec(), charge))
}

pub(super) fn take_source_for_sql(session: &SessionContext, sql: &str) -> Option<Arc<Statement>> {
    let execution = session
        .workload
        .as_ref()
        .filter(|execution| execution.sql == sql)?;
    execution.original_source.lock().take()
}
pub(super) fn parsed_for_sql(session: &SessionContext, sql: &str) -> Option<Statement> {
    let source = take_source_for_sql(session, sql)?;
    Some(Arc::try_unwrap(source).unwrap_or_else(|source| (*source).clone()))
}

fn statement_deps(db: &Arc<Database>, statement: &Statement) -> Vec<crate::engine::cache::PlanDep> {
    dispatch::collect_statement_table_uses(statement)
        .into_iter()
        .filter_map(|usage| {
            db.table(&usage.table)
                .ok()
                // Session-local DML is rebound by dispatch after admission.
                // Its schema cannot be validated against the persistent catalog.
                .filter(|table| !crate::storage::is_temp_table_id(table.id))
                .map(|table| table_plan_dep(&table))
        })
        .collect()
}

/// Literal VALUES have no expression dependencies or hidden producers. Cost
/// them from their borrowed row count and qualified target, without cloning
/// the payload just to qualify names and discover that every value is scalar.
/// Execution still binds the original source and performs all ordinary checks.
pub(super) fn literal_insert_cost(
    db: &Arc<Database>,
    session: &SessionContext,
    source: &Statement,
) -> Option<(f64, Vec<crate::engine::cache::PlanDep>)> {
    let Statement::Insert(insert) = source else {
        return None;
    };
    if insert.on_duplicate_key_update.is_some()
        || insert.returning.is_some()
        || insert.view_check_predicate.is_some()
        || insert.view_replace_predicate.is_some()
        || !insert.query_hints.is_empty()
    {
        return None;
    }
    let InsertSource::Values(rows) = &insert.source else {
        return None;
    };
    if !rows.iter().flatten().all(|value| match value {
        Expr::Literal(_) | Expr::BoundValue(_) => true,
        Expr::Unary {
            op: UnaryOp::Neg,
            expr,
        } => matches!(expr.as_ref(), Expr::Literal(_)),
        _ => false,
    }) {
        return None;
    }
    let target = qualify_table_name(session, &insert.table);
    if triggers::table_has_insert_triggers(db, &target) {
        return None;
    }
    let table = db.table(&target).ok()?;
    let cost = write_cost(&table, rows.len() as f64);
    if !cost.is_finite() || cost < 0.0 {
        return None;
    }
    let deps = if crate::storage::is_temp_table_id(table.id) {
        Vec::new()
    } else {
        vec![table_plan_dep(&table)]
    };
    Some((cost, deps))
}

fn table_plan_dep(table: &TableSchema) -> crate::engine::cache::PlanDep {
    (
        Arc::from(crate::storage::naming::table_key(&table.database, &table.name).as_str()),
        table.id,
        table.schema_version,
    )
}

fn is_progress_statement(statement: &Statement) -> bool {
    matches!(
        statement,
        Statement::Commit { .. }
            | Statement::Rollback { .. }
            | Statement::Begin { .. }
            | Statement::XaCommit { .. }
            | Statement::XaRollback { .. }
            | Statement::XaPrepare { .. }
            | Statement::XaEnd { .. }
            | Statement::Kill { .. }
            | Statement::ShowProcesslist { .. }
            | Statement::RollbackToSavepoint(_)
            | Statement::ReleaseSavepoint(_)
    )
}

thread_local! { static PREPARED: std::cell::RefCell<Option<Arc<PreparedExecution>>> = const { std::cell::RefCell::new(None) }; }
struct PreparedScope(Option<Arc<PreparedExecution>>);
impl Drop for PreparedScope {
    fn drop(&mut self) {
        PREPARED.with(|slot| *slot.borrow_mut() = self.0.take());
    }
}
pub(super) fn compiled_for_select(
    select: &Select,
) -> Option<Arc<crate::engine::cache::CompiledSelectPlan>> {
    PREPARED.with(|slot| {
        let slot = slot.borrow();
        let prepared = slot.as_ref()?;
        if let Some((template, compiled)) = &prepared.uncached {
            return (template.select.as_ref() == select).then(|| Arc::clone(compiled));
        }
        if prepared.qualified_join.is_some() {
            return None;
        }
        let memo = prepared.select.as_ref()?;
        (memo.presentation_select.as_ref() == select).then(|| Arc::clone(&memo.compiled))
    })
}

pub(super) struct ExecutionGuard {
    ticket: Option<Arc<Ticket>>,
    _permit: Option<workload::Permit>,
    _scope: Option<workload::Scope>,
    _prepared: Option<PreparedScope>,
    _deadline: Option<crate::engine::cancel::StatementDeadlineGuard>,
}

pub(super) fn try_begin_point_update_batch(
    session: &SessionContext,
    cost: impl FnOnce() -> Option<f64>,
) -> Option<ExecutionGuard> {
    if !workload::config().enabled || workload::current().is_some() {
        return Some(ExecutionGuard::idle());
    }
    let bypass = transaction_progress(session);
    let priority = if bypass {
        Priority::High
    } else {
        workload::config().classify(cost())
    };
    ExecutionGuard::try_begin(session, priority, bypass)
}

pub(super) fn begin_known(
    engine: &StorageQueryEngine,
    session: &mut SessionContext,
    sql: &str,
    cost: f64,
) -> Result<ExecutionGuard, QueryError> {
    begin_with_cost(engine, session, sql, Some(cost))
}

pub(super) fn begin(
    engine: &StorageQueryEngine,
    session: &mut SessionContext,
    sql: &str,
) -> Result<ExecutionGuard, QueryError> {
    begin_with_cost(engine, session, sql, None)
}

fn begin_with_cost(
    engine: &StorageQueryEngine,
    session: &mut SessionContext,
    sql: &str,
    known_cost: Option<f64>,
) -> Result<ExecutionGuard, QueryError> {
    if !workload::config().enabled
        || workload::current().is_some()
        || (sql.contains(';')
            && has_non_trailing_statement_separator_with_mode(
                sql,
                crate::sql_lex::SqlLexMode::from_parser_bits(
                    crate::engine::api::parse_temporal_sql_mode_bits(&session.sql_mode),
                ),
            ))
    {
        return Ok(ExecutionGuard::idle());
    }
    // The adapter holds the lease for the entire command. A compiled attempt
    // may decline or retry on a worker after its execution guard has dropped.
    // Reuse the original ticket and deadline until the adapter releases them:
    // requesting another slot here can wait forever on our own lease.
    let externally_admitted = session.workload_external
        && session
            .workload
            .as_ref()
            .is_some_and(|execution| execution.sql == sql);
    if !externally_admitted {
        session.workload_external = false;
        session.workload_spare = session
            .workload
            .take()
            .or_else(|| session.workload_spare.take());
    }
    let prepared_here = if externally_admitted {
        None
    } else if known_cost.is_some() {
        Some(engine.workload_envelope(session, sql, known_cost, None, None)?)
    } else {
        let params = crate::engine::params::snapshot_current_params().unwrap_or_default();
        if !params.is_empty() {
            match engine.prepare_cached(session, sql, params.len()) {
                Ok(parsed) => {
                    engine.prepare_workload_execution(session, sql, Some(&parsed), &params)?
                }
                Err(_) => engine.prepare_workload_execution(session, sql, None, &params)?,
            }
        } else {
            engine.prepare_workload_execution(session, sql, None, &params)?
        }
    };
    let execution = if externally_admitted {
        session.workload.as_ref()
    } else {
        prepared_here.as_ref()
    };
    let ticket = execution.map(|execution| Arc::clone(&execution.ticket));
    let permit = ticket
        .as_ref()
        .filter(|_| !externally_admitted)
        .map(|ticket| {
            ticket.acquire_sync(|| {
                session.check_cancelled()?;
                if execution.is_some_and(|execution| {
                    execution.timeout_ms.is_some_and(|ms| {
                        ms > 0 && execution.admission_started.elapsed() >= Duration::from_millis(ms)
                    })
                }) {
                    return Err(crate::engine::cancel::execution_time_exceeded_error());
                }
                Ok(())
            })
        })
        .transpose()?
        .flatten();
    let deadline = if let Some(prepared) =
        execution.filter(|prepared| prepared.timeout_ms.is_some_and(|ms| ms > 0))
    {
        let remaining = Duration::from_millis(prepared.timeout_ms.unwrap())
            .checked_sub(prepared.admission_started.elapsed())
            .filter(|remaining| !remaining.is_zero())
            .ok_or_else(crate::engine::cancel::execution_time_exceeded_error)?;
        crate::engine::cancel::install_query_deadline(remaining)
    } else {
        None
    };
    // Admission owns the scheduling ticket and deadline. If dependencies
    // changed while it waited or before dispatch, discard its cached plans
    // and let the ordinary executor rebind before opening data or evaluating
    // expressions. Keep the lease throughout and avoid replaying any work.
    let prepared_scope = execution
        .filter(|execution| {
            (execution.select.is_some() || execution.uncached.is_some())
                && execution.is_current(engine)
        })
        .map(|execution| {
            PreparedScope(PREPARED.with(|slot| slot.borrow_mut().replace(Arc::clone(execution))))
        });
    if !externally_admitted {
        session.workload = prepared_here;
    }
    let scope = workload::enter(ticket.clone());
    Ok(ExecutionGuard {
        ticket,
        _permit: permit,
        _scope: Some(scope),
        _prepared: prepared_scope,
        _deadline: deadline,
    })
}

impl ExecutionGuard {
    fn idle() -> Self {
        Self {
            ticket: None,
            _permit: None,
            _scope: None,
            _prepared: None,
            _deadline: None,
        }
    }

    pub(super) fn finish(&self, result: &mut Result<QueryResponse, QueryError>) {
        if let Some(ticket) = &self.ticket {
            match result {
                Ok(response) => wrap_response(response, ticket),
                // Internal retries still owe one terminal event for the
                // final attempt, which may itself be cancelled.
                Err(error)
                    if crate::storage::is_lock_would_block_error(error)
                        || crate::storage::is_lock_wait_pending_error(error) => {}
                Err(error) => ticket.finish(matches!(error.code(), 1317 | 3024)),
            }
        }
    }

    pub(super) fn try_begin(
        session: &SessionContext,
        priority: Priority,
        bypass: bool,
    ) -> Option<Self> {
        let (ticket, permit) =
            Ticket::try_admit(priority, bypass, session.current_cancel_token().cloned())?;
        if let Some(handle) = &session.cancel_handle {
            handle.session_handle_ref().set_workload_priority(priority);
        }
        let scope = workload::enter(Some(Arc::clone(&ticket)));
        Some(Self {
            ticket: Some(ticket),
            _permit: permit,
            _scope: Some(scope),
            _prepared: None,
            _deadline: None,
        })
    }

    /// A pre-execution MDL/reprepare retry continues under the same lease.
    /// There is no selected plan to carry into the general dispatcher.
    pub(super) fn carry_inline_read_retry(
        &mut self,
        session: &mut SessionContext,
        sql: &str,
    ) -> Result<(), QueryError> {
        let charge = execution_charge(sql, &[], false)?;
        session.workload = Some(Arc::new(PreparedExecution {
            cost: None,
            fallback: None,
            ticket: self.ticket.take().expect("inline read ticket"),
            timeout_ms: None,
            admission_started: Instant::now(),
            sql: sql.to_owned(),
            original_source: parking_lot::Mutex::new(None),
            select: None,
            qualified_join: None,
            select_bindings: None,
            text_probe: None,
            uncached: None,
            epoch: 0,
            cbo_epoch: 0,
            authorization_generation: 0,
            security_epoch: 0,
            deps: Vec::new(),
            _charge: charge,
            _deps_charge: None,
        }));
        session.workload_external = true;
        Ok(())
    }

    pub(super) fn take_inline_permit(&mut self) -> Option<workload::Permit> {
        self._permit.take()
    }
}

/// Bound simple COLUMNS identity probes without treating arbitrary
/// information_schema queries as cheap. The source still checks visibility
/// and the SQL engine rechecks every predicate.
fn columns_probe_cost(db: &Database, select: &Select) -> Option<f64> {
    let [source] = select.from.as_slice() else {
        return None;
    };
    if !source
        .name
        .eq_ignore_ascii_case("information_schema.columns")
        || source.generate_series.is_some()
        || source.graph_table.is_some()
        || source.system_time.is_some()
        || source.sample.is_some()
        || select.derived.is_some()
        || !select.joins.is_empty()
        || select.distinct
        || select.lock_clause.is_some()
        || !select.group_by.is_empty()
        || select.having.is_some()
        || !select.order_by.is_empty()
        || select.sql_calc_found_rows
        || !select.named_windows.is_empty()
        || !(1..=5).contains(&select.projection.len())
    {
        return None;
    }
    fn identity(expr: &Expr) -> bool {
        let Expr::Identifier(name) = expr else {
            return false;
        };
        [
            "table_schema",
            "table_name",
            "column_name",
            "ordinal_position",
        ]
        .iter()
        .any(|k| name.eq_ignore_ascii_case(k))
    }
    if !select
        .projection
        .iter()
        .all(|item| matches!(item, SelectItem::Expr { expr, .. } if identity(expr)))
    {
        return None;
    }
    fn text(e: &Expr) -> bool {
        match e {
            Expr::Literal(Literal::String(s)) => s.len() <= 64,
            Expr::BoundValue(v) => crate::types::value_str(v).is_some_and(|s| s.len() <= 64),
            Expr::Placeholder(i) => crate::engine::params::current_param(*i)
                .as_ref()
                .and_then(crate::types::value_str)
                .is_some_and(|s| s.len() <= 64),
            _ => false,
        }
    }
    fn narrow(e: &Expr, depth: usize) -> bool {
        match e {
            Expr::Binary {
                left,
                op: BinaryOp::And,
                right,
            } if depth < 2 => narrow(left, depth + 1) && narrow(right, depth + 1),
            Expr::Binary {
                left,
                op: BinaryOp::Eq,
                right,
            } => identity(left) && text(right),
            Expr::InList {
                expr,
                list,
                negated: false,
            } => {
                matches!(&**expr, Expr::Identifier(name) if name.eq_ignore_ascii_case("column_name"))
                    && (1..=16).contains(&list.len())
                    && list.iter().all(text)
            }
            _ => false,
        }
    }
    let filter = select.selection.as_ref()?;
    if !narrow(filter, 0) {
        return None;
    }
    let request = select::diagnostic_scan_request(Some(filter));
    let schema = request.table_schema.as_deref()?;
    if let Some(name) = request.table_name.as_deref() {
        // Only immutable system definitions have a known width at admission.
        let def = crate::engine::information_schema::find_system_table(schema, name)?;
        return Some(def.columns.len() as f64 + 1.0);
    }
    if !schema.eq_ignore_ascii_case("mysql")
        || (request.column_name.is_none() && request.column_candidates.is_empty())
    {
        return None;
    }
    // The mysql schema may also contain user-defined tables and views.
    // Only price the static inventory when that really bounds the work.
    // Account for scanning the header snapshot, without loading descriptors.
    let catalog = db.catalog_read().ok()?;
    let headers = catalog.tables.len().saturating_add(catalog.views.len());
    if headers > 4096
        || catalog
            .tables
            .values()
            .any(|t| t.database.eq_ignore_ascii_case(schema))
        || catalog
            .views
            .values()
            .any(|v| v.database.eq_ignore_ascii_case(schema))
    {
        return None;
    }
    drop(catalog);
    let width: usize = crate::engine::mysql_schema::MYSQL_DEFS
        .iter()
        .map(|t| t.columns.len())
        .sum();
    Some((headers + width * request.column_candidates.len().max(1)) as f64)
}

/// Cost direct-storage statements that do not use a SELECT PhysicalPlan.
pub(super) fn estimate_statement_cost(
    db: &Arc<Database>,
    statement: &Statement,
) -> Result<Option<f64>, QueryError> {
    if crate::mysql::session::statement_contains_blocking_function(statement) {
        return Ok(None);
    }
    let functions = crate::parser::collect_statement_function_names(statement);
    if functions
        .iter()
        .any(|name| !crate::engine::cbo::function_cost::is_known_builtin_function(name))
    {
        return Ok(None);
    }
    if matches!(statement, Statement::Update(_) | Statement::Delete(_)) {
        struct Nested(bool);
        impl crate::parser::visit::AstVisitor for Nested {
            fn enter_select(&mut self, _: &Select) {
                self.0 = true;
            }
        }
        let mut nested = Nested(false);
        crate::parser::visit::visit_statement(&mut nested, statement);
        if nested.0 {
            return Ok(None);
        }
    }
    let result = match statement {
        Statement::Insert(insert) => {
            if triggers::table_has_insert_triggers(db, &insert.table) {
                return Ok(None);
            }
            let table = db.table(&insert.table)?;
            match &insert.source {
                crate::parser::InsertSource::Values(rows) => {
                    Some(write_cost(&table, rows.len() as f64))
                }
                _ => None,
            }
        }
        Statement::Update(update) if update.joins.is_empty() => {
            if triggers::table_has_update_triggers(db, &update.table) {
                return Ok(None);
            }
            let table = db.table(&update.table)?;
            mutation_cost(db, &table, update.selection.as_ref(), update.limit.as_ref())?
        }
        Statement::Delete(delete) if delete.joins.is_empty() => {
            if triggers::table_has_delete_triggers(db, &delete.table) {
                return Ok(None);
            }
            let table = db.table(&delete.table)?;
            mutation_cost(db, &table, delete.selection.as_ref(), delete.limit.as_ref())?
        }
        Statement::Select(select) if select.for_update => {
            locking_point_cost(db, select)?.map(|(_, cost)| cost)
        }
        Statement::Select(select) if select.from.is_empty() && select.derived.is_none() => {
            // A scalar subquery can hide an arbitrarily large scan. Such a
            // statement needs the complete graph and takes the fallback lane.
            // The namespace collector above deduplicates names. Charge
            // every invocation here, including repeated and nested calls.
            struct ScalarCost {
                selects: usize,
                calls: f64,
            }
            impl crate::parser::visit::AstVisitor for ScalarCost {
                fn enter_select(&mut self, _: &Select) {
                    self.selects += 1;
                }
                fn enter_expr(&mut self, expr: &crate::parser::Expr) {
                    if let crate::parser::Expr::Function { name, .. } = expr {
                        self.calls += crate::engine::cbo::function_call_cost(name);
                    }
                }
            }
            let mut cost = ScalarCost {
                selects: 0,
                calls: 0.0,
            };
            crate::parser::visit::visit_statement(&mut cost, statement);
            (cost.selects <= 1).then_some(1.0 + cost.calls)
        }
        Statement::Select(select) => columns_probe_cost(db, select),
        Statement::ShowStatus { .. }
        | Statement::ShowEngineWbStatus
        | Statement::ShowWbMemory
        | Statement::ShowEngines
        | Statement::ShowVariables { .. }
        | Statement::Describe { .. }
        | Statement::UseDatabase(_)
        | Statement::SetNames { .. }
        | Statement::SetAutocommit(_) => Some(0.0),
        _ => None,
    };
    Ok(result.filter(|cost| cost.is_finite() && *cost >= 0.0))
}

fn locking_point_cost(
    db: &Arc<Database>,
    select: &Select,
) -> Result<Option<(Arc<TableSchema>, f64)>, QueryError> {
    let Some(name) = select
        .table
        .as_deref()
        .filter(|name| !select::is_system_table_query(name))
    else {
        return Ok(None);
    };
    let table = db.table(name)?;
    if !prepared_dml::is_bounded_locking_point_read(&table, select) {
        return Ok(None);
    }
    let cost = estimate_locking_point_cost(db, &table);
    Ok(Some((table, cost)))
}

fn estimate_locking_point_cost(db: &Arc<Database>, table: &TableSchema) -> f64 {
    let rows =
        planner::estimate_table_population(table, db.table_live_row_delta(table.id), 0).max(1.0);
    let ctx = crate::engine::cbo::CboContext::from_db(db);
    let width = crate::engine::cbo::operator_cost::estimated_row_width(table);
    let pages = crate::engine::cbo::operator_cost::estimated_heap_pages(rows, width);
    let height = crate::engine::cbo::operator_cost::estimated_btree_height(rows);
    let cost = crate::engine::cbo::operator_cost::index_lookup(&ctx, height, 1.0, pages, width);
    // Include the projected read and possible second probe after the lock.
    2.0 * cost.total
}

pub(super) fn write_cost(table: &TableSchema, rows: f64) -> f64 {
    let model = crate::engine::cbo::cbo_consts().snapshot();
    let width = crate::engine::cbo::operator_cost::estimated_row_width(table);
    let indexes = table.indexes.len() as f64;
    rows * (model.cpu_tuple_cost + indexes * (model.cpu_index_tuple_cost + model.mem_page_cost))
        + rows * width / crate::engine::cbo::PAGE_SIZE_BYTES as f64 * model.seq_page_cost * 2.0
}

fn mutation_cost(
    db: &Arc<Database>,
    table: &Arc<TableSchema>,
    predicate: Option<&Expr>,
    limit: Option<&crate::parser::LimitValue>,
) -> Result<Option<f64>, QueryError> {
    let rows =
        planner::estimate_table_population(table, db.table_live_row_delta(table.id), 0).max(1.0);
    let width = crate::engine::cbo::operator_cost::estimated_row_width(table);
    let pages = crate::engine::cbo::operator_cost::estimated_heap_pages(rows, width).max(1.0);
    let ctx = crate::engine::cbo::CboContext::from_db(db);
    let matched = predicate.map_or(rows, |predicate| {
        planner::estimate_filter_rows(table, predicate, rows)
    });
    let access = predicate.and_then(|predicate| indexes::plan_write_candidates(table, predicate));
    let mut affected = matched;
    let access_cost = match access {
        Some(indexes::WriteCandidateAccess::Single(
            index,
            EngineIndexAccess::Lookup {
                exact: true,
                ref key,
            },
        )) if index.unique && !key.contains_null() => {
            affected = 1.0;
            crate::engine::cbo::operator_cost::index_lookup(
                &ctx,
                crate::engine::cbo::operator_cost::estimated_btree_height(rows),
                1.0,
                pages,
                width,
            )
            .total
        }
        Some(_) => {
            crate::engine::cbo::operator_cost::index_lookup(
                &ctx,
                crate::engine::cbo::operator_cost::estimated_btree_height(rows),
                matched,
                pages,
                width,
            )
            .total
        }
        None => {
            crate::engine::cbo::operator_cost::seq_scan(
                &ctx,
                pages,
                rows,
                matched,
                width,
                ctx.model.cpu_operator_cost,
            )
            .total
        }
    };
    if let Some(limit) = limit {
        crate::engine::params::validate_limit(Some(limit))?;
        affected = affected.min(super::select::limit_value_or_max(Some(limit))? as f64);
    }
    Ok(Some(access_cost + write_cost(table, affected)))
}

/// A cursor is inactive between pulls. Its shared identity survives FETCH;
/// each active pull borrows any existing producer lease or acquires one.
#[derive(Debug)]
struct ScheduledCursor {
    cursor: Box<dyn crate::engine::api::ResultCursor>,
    ticket: Arc<Ticket>,
    _execution: Option<Arc<PreparedExecution>>,
    remaining: Option<Arc<std::sync::atomic::AtomicUsize>>,
    ended: bool,
}

impl ScheduledCursor {
    fn end(&mut self, cancelled: bool) {
        if std::mem::replace(&mut self.ended, true) {
            return;
        }
        let last = self
            .remaining
            .as_ref()
            .is_none_or(|n| n.fetch_sub(1, AtomicOrdering::AcqRel) == 1);
        if cancelled || last {
            self.ticket.finish(cancelled);
        }
    }
}

impl Drop for ScheduledCursor {
    fn drop(&mut self) {
        // The session may retain the ticket for reuse after the cursor dies.
        self.end(true);
    }
}

impl crate::engine::api::ResultCursor for ScheduledCursor {
    fn flush_first_row(&self) -> bool {
        self.cursor.flush_first_row()
    }

    fn workload_ticket(&self) -> Option<Arc<Ticket>> {
        Some(Arc::clone(&self.ticket))
    }

    fn external_http_io(&self) -> bool {
        self.cursor.external_http_io()
    }
    fn external_io(&self) -> bool {
        self.cursor.external_io()
    }
    fn external_batch_rows(&self) -> usize {
        self.cursor.external_batch_rows()
    }
    fn next_row(&mut self) -> Result<Option<Vec<Value>>, QueryError> {
        let _permit = self
            .ticket
            .acquire_sync(crate::engine::cancel::check_cancelled)?;
        let _scope = workload::enter(Some(Arc::clone(&self.ticket)));
        let result = self.cursor.next_row();
        if !matches!(result, Ok(Some(_))) {
            self.end(result.is_err());
        }
        result
    }
    fn next_chunk(&mut self) -> Result<Option<crate::engine::api::ResultChunk>, QueryError> {
        let _permit = self
            .ticket
            .acquire_sync(crate::engine::cancel::check_cancelled)?;
        let _scope = workload::enter(Some(Arc::clone(&self.ticket)));
        let result = self.cursor.next_chunk();
        if !matches!(result, Ok(Some(_))) {
            self.end(result.is_err());
        }
        result
    }
    fn take_warnings(&mut self) -> crate::engine::api::SqlWarnings {
        self.cursor.take_warnings()
    }
}

/// Parsed COM_QUERY and prepared fallback routes can return a cursor without
/// passing through ExecutionGuard::finish. Attach its owner without retaining the
/// execution permit. An already scheduled result must not be wrapped twice.
pub(crate) fn wrap_response(response: &mut QueryResponse, ticket: &Arc<Ticket>) {
    fn count(response: &QueryResponse) -> usize {
        match response {
            QueryResponse::StreamingResultSet(_) => 1,
            QueryResponse::MultiResult(parts) => parts.iter().map(count).sum(),
            _ => 0,
        }
    }
    fn attach(
        response: &mut QueryResponse,
        ticket: &Arc<Ticket>,
        remaining: Option<&Arc<std::sync::atomic::AtomicUsize>>,
    ) {
        match response {
            QueryResponse::StreamingResultSet(result) => {
                if result
                    .cursor
                    .workload_ticket()
                    .is_some_and(|owner| Arc::ptr_eq(&owner, ticket))
                {
                    return;
                }
                let cursor = std::mem::replace(
                    &mut result.cursor,
                    Box::new(crate::engine::api::VecResultCursor::new(Vec::new())),
                );
                result.cursor = Box::new(ScheduledCursor {
                    cursor,
                    ticket: Arc::clone(ticket),
                    _execution: PREPARED.with(|slot| slot.borrow().clone()),
                    remaining: remaining.cloned(),
                    ended: false,
                });
            }
            QueryResponse::MultiResult(results) => {
                for result in results {
                    attach(result, ticket, remaining);
                }
            }
            _ => {}
        }
    }
    match count(response) {
        0 => ticket.finish(false),
        1 => attach(response, ticket, None),
        n => attach(
            response,
            ticket,
            Some(&Arc::new(std::sync::atomic::AtomicUsize::new(n))),
        ),
    }
}

#[cfg(test)]
mod completion_tests {
    use super::*;
    use crate::engine::api::{StreamingResultSet, VecResultCursor};

    fn stream() -> QueryResponse {
        QueryResponse::StreamingResultSet(StreamingResultSet {
            columns: vec![],
            found_rows: None,
            cursor: Box::new(VecResultCursor::new(vec![vec![Value::Int(1)]])),
        })
    }

    #[test]
    fn inline_retry_does_not_complete_a_subsequently_cancelled_statement() {
        let before = workload::global().status(Priority::Low);
        let mut guard = ExecutionGuard::idle();
        guard.ticket = Some(Ticket::new(Priority::Low, false));
        guard.finish(&mut Err(crate::storage::lock_would_block_error()));
        guard.finish(&mut Err(crate::engine::cancel::interrupted_error()));
        drop(guard);
        let after = workload::global().status(Priority::Low);
        assert_eq!(after.completed, before.completed);
        assert_eq!(after.cancelled, before.cancelled + 1);
    }

    #[test]
    fn multi_result_waits_for_every_stream_even_after_materialized_parts() {
        let before = workload::global().status(Priority::Low);
        let ticket = Ticket::new(Priority::Low, false);
        let mut response = QueryResponse::MultiResult(vec![QueryResponse::Ok, stream(), stream()]);
        wrap_response(&mut response, &ticket);
        wrap_response(&mut response, &ticket);
        let QueryResponse::MultiResult(mut results) = response else {
            unreachable!()
        };
        results.pop().unwrap().materialize().unwrap();
        assert_eq!(
            workload::global().status(Priority::Low).completed,
            before.completed
        );
        results.pop().unwrap().materialize().unwrap();
        drop(ticket);
        let after = workload::global().status(Priority::Low);
        assert_eq!(after.completed, before.completed + 1);
        assert_eq!(after.cancelled, before.cancelled);
        assert_eq!(after.active, before.active);
    }

    #[test]
    fn unfinished_stream_cancels_once_while_ticket_is_still_retained() {
        let before = workload::global().status(Priority::Low);
        let ticket = Ticket::new(Priority::Low, false);
        let mut response = stream();
        wrap_response(&mut response, &ticket);
        drop(response);
        assert_eq!(
            workload::global().status(Priority::Low).cancelled,
            before.cancelled + 1
        );
        drop(ticket);
        assert_eq!(
            workload::global().status(Priority::Low).cancelled,
            before.cancelled + 1
        );
    }
}

// Equality templates restore equal-width ASCII literals for endpoint
// selection. Filter templates retain placeholders for physical execution.
// Both preserve all syntax outside the parser-proven payload ranges.
#[derive(Clone, Copy)]
enum FilterValue<'a> {
    Text(&'a str),
    Days(i64),
}

#[derive(Debug)]
pub(crate) struct DerivedText {
    mode: u16,
    sql: Arc<str>,
    slots: Vec<std::ops::Range<usize>>,
    template: Arc<Statement>,
    join_shape: Option<Arc<str>>,
    affinity: Option<crate::util::blocking_pool::Affinity>,
    _charge: mem_budget::ControlledMemoryCharge,
}

impl DerivedText {
    fn compile(sql: &str, source: &Statement, mode: u16) -> Option<Arc<Self>> {
        if sql.len() > TEXT_DML_SHAPE_MAX_BYTES
            || !sql.is_ascii()
            || sql.contains(['?', '\\', '"', '`', '#', '/', ';'])
            || sql.contains("--")
            || source_syntax_warning_scan_required(sql, mode)
            || !matches!(source,Statement::Select(s) if select::extremum_join::candidate(s))
        {
            return None;
        }
        let mut positions = sql.match_indices('\'').map(|(i, _)| i);
        let mut text = String::new();
        let mut slots = Vec::new();
        let mut last = 0;
        while let Some(start) = positions.next() {
            let end = positions.next()?;
            if !sql[last..start].trim_end().ends_with('=') || slots.len() >= 16 {
                return None;
            }
            slots.push(start + 1..end);
            text.push_str(&sql[last..start]);
            text.push('?');
            last = end + 1;
        }
        if slots.is_empty() {
            return None;
        }
        text.push_str(&sql[last..]);
        let template = parse_statement(&text).ok()?;
        Self::publish(sql, source, mode, slots, template, None)
    }

    // Leading wildcards cannot contribute a B-tree prefix. Calendar
    // differences retain their original expression and statement clock.
    // Require a round trip through the parser before publishing a template.
    fn compile_join(sql: &str, source: &Statement, mode: u16) -> Option<Arc<Self>> {
        use crate::sql_lex::{segments, SqlLexMode, SqlSegmentKind};
        if sql.len() > TEXT_DML_SHAPE_MAX_BYTES
            || sql.contains(['?', '@', '\\'])
            || source_syntax_warning_scan_required(sql, mode)
            || !matches!(source, Statement::Select(s) if crate::planner_decorrelate::derived::join_merge_candidate(s))
        {
            return None;
        }
        let mut candidates = Vec::new();
        for segment in segments(
            sql,
            SqlLexMode::from_parser_bits(mode),
            crate::parser::MYSQL_VERSION_ID,
        ) {
            let segment = segment.ok()?;
            let part = sql.get(segment.range.clone())?;
            match segment.kind {
                SqlSegmentKind::Code if !part.contains(';') => {
                    // Collect plain unsigned decimal tokens next to range
                    // operators. The AST below decides which ones may vary.
                    for (pos, _) in part.match_indices(['<', '>']) {
                        let tail = &part[pos + 1..];
                        let tail = tail.strip_prefix('=').unwrap_or(tail).trim_start();
                        let n = tail.bytes().take_while(u8::is_ascii_digit).count();
                        if n != 0 && tail[n..].starts_with([' ', '\t', '\r', '\n', ')']) {
                            let start = segment.range.end - tail.len();
                            candidates.push(start..start + n);
                            if candidates.len() > 16 {
                                return None;
                            }
                        }
                    }
                }
                SqlSegmentKind::Quoted { quote: b'\'' } if part.starts_with("'%") => {
                    if candidates.len() == 16
                        || !sql.as_bytes()[..segment.range.start]
                            .last()?
                            .is_ascii_whitespace()
                    {
                        return None;
                    }
                    candidates.push(segment.range);
                }
                SqlSegmentKind::Quoted { .. } => {}
                _ => return None,
            }
        }
        if candidates.is_empty() {
            return None;
        }
        let parse = |ranges: &[std::ops::Range<usize>]| {
            let mut shape = String::with_capacity(sql.len());
            let mut last = 0;
            for range in ranges {
                shape.push_str(sql.get(last..range.start)?);
                shape.push('?');
                last = range.end;
            }
            shape.push_str(&sql[last..]);
            let ast = parse_statement(&shape).ok()?;
            Some((shape, ast))
        };
        let (mut shape, mut template) = parse(&candidates)?;
        let Statement::Select(s) = &template else {
            return None;
        };
        let block = s
            .derived
            .as_ref()
            .and_then(|query| query.as_select())
            .unwrap_or(s);
        // Never parameterize projected literals, unrelated comparisons,
        // function arguments, or an ESCAPE character.
        fn check(expr: &Expr, strings: u32, seen: &mut u32) {
            match expr {
                Expr::Binary {
                    left,
                    op: BinaryOp::And | BinaryOp::Or,
                    right,
                } => {
                    check(left, strings, seen);
                    check(right, strings, seen);
                }
                Expr::Like {
                    expr,
                    pattern,
                    escape_char: None | Some('\\'),
                    ..
                } if matches!(expr.as_ref(), Expr::CompoundIdentifier(_)) => {
                    if let Expr::Placeholder(i @ 0..=15) = pattern.as_ref() {
                        *seen |= strings & (1 << *i);
                    }
                }
                Expr::Binary { left, op, right } => {
                    if let Some(test) =
                        crate::planner::date_filter::comparison_shape(left, *op, right)
                    {
                        if let Expr::Placeholder(i @ 0..=15) = test.bound {
                            *seen |= !strings & (1 << *i);
                        }
                    }
                }
                _ => {}
            }
        }
        let mut seen = 0;
        let strings = candidates
            .iter()
            .enumerate()
            .fold(0u32, |bits, (i, range)| {
                bits | (u32::from(sql.as_bytes()[range.start] == b'\'') << i)
            });
        check(block.selection.as_ref()?, strings, &mut seen);
        if seen == 0 {
            return None;
        }
        if seen != (1 << candidates.len()) - 1 {
            let mut i = 0;
            candidates.retain(|_| {
                i += 1;
                seen & (1 << (i - 1)) != 0
            });
            (shape, template) = parse(&candidates)?;
        }
        for range in &mut candidates {
            if sql.as_bytes()[range.start] == b'\'' {
                range.start += 1;
                range.end -= 1;
            }
        }
        Self::publish(
            sql,
            source,
            mode,
            candidates,
            template,
            Some(Arc::from(shape)),
        )
    }

    fn publish(
        sql: &str,
        source: &Statement,
        mode: u16,
        slots: Vec<std::ops::Range<usize>>,
        template: Statement,
        join_shape: Option<Arc<str>>,
    ) -> Option<Arc<Self>> {
        let bytes = std::mem::size_of::<Self>()
            + std::mem::size_of::<Statement>()
            + join_shape.as_ref().map_or(0, |shape| shape.len())
            + format!("{template:?}").capacity()
            + sql.len()
            + slots.capacity() * std::mem::size_of::<std::ops::Range<usize>>();
        let _charge = mem_budget::ControlledMemoryCharge::try_new_optional(
            mem_budget::ControlledMemoryCategory::DerivedCache,
            bytes,
        )?;
        let memo = Arc::new(Self {
            mode,
            sql: Arc::from(sql),
            slots,
            template: Arc::new(template),
            affinity: join_shape
                .as_ref()
                .and_then(|_| crate::util::blocking_pool::Affinity::configured()),
            join_shape,
            _charge,
        });
        (memo.bind(sql, mode)? == *source).then_some(memo)
    }

    fn values<'a>(
        &self,
        sql: &'a str,
        mode: u16,
    ) -> Option<smallvec::SmallVec<[FilterValue<'a>; 4]>> {
        if self.mode != mode || sql.len() > TEXT_DML_SHAPE_MAX_BYTES {
            return None;
        }
        let mut values = smallvec::SmallVec::new();
        let mut last = 0;
        let mut rest = sql;
        for slot in &self.slots {
            rest = rest.strip_prefix(&self.sql[last..slot.start])?;
            if self.sql.as_bytes()[slot.start - 1] != b'\'' {
                let n = rest.bytes().take_while(u8::is_ascii_digit).count();
                if n == 0 || n > 19 || (n > 1 && rest.starts_with('0')) {
                    return None;
                }
                values.push(FilterValue::Days(rest[..n].parse().ok()?));
                rest = &rest[n..];
                last = slot.end;
                continue;
            }
            let value = rest.get(..rest.find('\'')?)?;
            if self.join_shape.is_some() {
                if !value.starts_with('%') || value.contains(['\\', '\0']) {
                    return None;
                }
            } else if value.len() != slot.len()
                || !value
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'_')
            {
                return None;
            }
            values.push(FilterValue::Text(value));
            rest = &rest[value.len()..];
            last = slot.end;
        }
        (rest == &self.sql[last..]).then_some(values)
    }

    // A soft preference only: the pool can wake another worker when
    // the last executor of this shape is busy or has already exited.
    pub(crate) fn affinity_for(
        &self,
        shape: &Arc<str>,
    ) -> Option<&crate::util::blocking_pool::Affinity> {
        Arc::ptr_eq(self.join_shape.as_ref()?, shape).then_some(self.affinity.as_ref()?)
    }

    pub(super) fn source_for(&self, parsed: &Statement) -> Option<std::sync::Weak<Statement>> {
        (self.join_shape.is_some() && std::ptr::eq(self.template.as_ref(), parsed))
            .then(|| Arc::downgrade(&self.template))
    }

    pub(crate) fn join_binding(
        &self,
        sql: &str,
        mode: u16,
    ) -> Option<(Arc<Statement>, Vec<Value>, Arc<str>)> {
        let shape = self.join_shape.as_ref()?;
        let values = self
            .values(sql, mode)?
            .into_iter()
            .map(|v| match v {
                FilterValue::Text(s) => Value::String(s.into()),
                FilterValue::Days(days) => Value::Int(days),
            })
            .collect();
        Some((Arc::clone(&self.template), values, Arc::clone(shape)))
    }

    fn bind(&self, sql: &str, mode: u16) -> Option<Statement> {
        let values = self.values(sql, mode)?;
        struct Bind<'a> {
            values: &'a [FilterValue<'a>],
            seen: u32,
        }
        impl crate::parser::visit::AstVisitorMut for Bind<'_> {
            fn enter_expr(&mut self, e: &mut Expr) {
                if let Expr::Placeholder(i) = e {
                    if let Some(value) = self.values.get(*i) {
                        self.seen |= 1 << *i;
                        *e = Expr::Literal(match value {
                            FilterValue::Text(s) => crate::parser::Literal::String((*s).to_owned()),
                            FilterValue::Days(days) => crate::parser::Literal::Int(*days),
                        });
                    }
                }
            }
        }
        let mut bound = (*self.template).clone();
        let mut bind = Bind {
            values: &values,
            seen: 0,
        };
        crate::parser::visit::visit_statement_mut(&mut bind, &mut bound);
        (bind.seen == (1 << self.slots.len()) - 1).then_some(bound)
    }
}
