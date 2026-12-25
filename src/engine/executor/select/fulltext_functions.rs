//! Statement-local bindings for index-aware diagnostics and field scoring.
//! The frame owns no locks. A score uses the SELECT's existing read view.
use super::super::*;
use crate::engine::executor::mem_budget::ScopedCharge;
use crate::storage::fulltext::{self, bm25, tokenizer, Tokenizer};
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

thread_local! {
    static ENABLED: Cell<usize> = const { Cell::new(0) };
    static FRAME: RefCell<Option<Rc<Frame>>> = const { RefCell::new(None) };
}

pub(crate) fn is_function(name: &str) -> bool {
    [
        "FT_TOKENS",
        "FT_TOKEN_TRACE",
        "FT_HIGHLIGHT",
        "FT_EXPLAIN",
        "BM25F",
    ]
    .iter()
    .any(|f| name.eq_ignore_ascii_case(f))
}
pub(in crate::engine::executor) fn statement_uses_functions(stmt: &Statement) -> bool {
    use crate::parser::visit::{visit_statement, AstVisitor};
    #[derive(Default)]
    struct Calls(bool);
    impl AstVisitor for Calls {
        fn enter_expr(&mut self, expr: &Expr) {
            if let Expr::Function { name, .. } = expr {
                self.0 |= is_function(name);
            }
        }
    }
    let mut calls = Calls::default();
    visit_statement(&mut calls, stmt);
    calls.0
}

pub(super) fn active() -> bool {
    ENABLED.with(|x| x.get() != 0)
}
pub(in crate::engine::executor) struct Enable;
pub(in crate::engine::executor) fn enable() -> Enable {
    ENABLED.with(|x| x.set(x.get() + 1));
    Enable
}
impl Drop for Enable {
    fn drop(&mut self) {
        ENABLED.with(|x| x.set(x.get() - 1));
    }
}
pub(super) struct Scope(Option<Rc<Frame>>);
impl Drop for Scope {
    fn drop(&mut self) {
        FRAME.with(|f| f.replace(self.0.take()));
    }
}

struct Frame {
    db: Arc<Database>,
    txn: TxnView,
    table: Arc<TableSchema>,
    partitions: Option<Vec<u64>>,
    bindings: Vec<Binding>,
}
struct Binding {
    fields: Vec<String>,
    index: IndexSchema,
    tokenizer: Box<dyn Tokenizer>,
    // A single cached query per argument list bounds the retained state.
    stats: RefCell<Option<Rc<Stats>>>,
}
struct Stats {
    query: String,
    terms: Vec<String>,
    ids: HashMap<String, usize>,
    documents: u64,
    df: Vec<u64>,
    lengths: Vec<u64>,
    _charge: ScopedCharge,
}
fn invalid(msg: &str) -> QueryError {
    crate::error::catalog::ER_WRONG_ARGUMENTS.error(msg)
}
fn unsupported(msg: &str) -> QueryError {
    crate::error::catalog::ER_NOT_SUPPORTED_YET.error(msg)
}
fn column(expr: &Expr) -> Option<&str> {
    match expr {
        Expr::Identifier(name) => Some(name),
        Expr::CompoundIdentifier(parts) => parts.last().map(String::as_str),
        _ => None,
    }
}
fn fields(name: &str, args: &[Expr]) -> Result<Vec<String>, QueryError> {
    let mut fields = Vec::new();
    let mut add = |arg: &Expr| -> Result<(), QueryError> {
        let col = column(arg).ok_or_else(|| invalid("Expected an indexed text column"))?;
        if fields.iter().any(|n: &String| n.eq_ignore_ascii_case(col)) {
            return Err(invalid("Duplicate FULLTEXT field"));
        }
        fields.push(col.to_ascii_lowercase());
        Ok(())
    };
    match name {
        "FT_EXPLAIN" if args.len() >= 2 => {
            for arg in &args[..args.len() - 1] {
                add(arg)?;
            }
        }
        "BM25F" if args.len() >= 5 && args.len() % 2 == 1 => {
            for arg in args[1..].iter().step_by(2) {
                add(arg)?;
            }
        }
        "FT_TOKENS" | "FT_TOKEN_TRACE" if (1..=3).contains(&args.len()) => {
            if column(&args[0]).is_some() {
                if args.len() > 2 {
                    return Err(invalid("Expected an indexed column and an optional sample"));
                }
                add(&args[0])?;
            }
        }
        "FT_HIGHLIGHT" if (2..=3).contains(&args.len()) => add(&args[0])?,
        _ => {
            return Err(crate::error::catalog::ER_WRONG_PARAMCOUNT_TO_NATIVE_FCT
                .error(format!("Incorrect parameters for {name}")))
        }
    }
    Ok(fields)
}

pub(super) fn bind(
    db: &Arc<Database>,
    txn: TxnView,
    stmt: &Select,
) -> Result<Option<Scope>, QueryError> {
    if !active() {
        return Ok(None);
    }
    use crate::parser::visit::{visit_select, AstVisitor};
    #[derive(Default)]
    struct Calls {
        depth: usize,
        calls: Vec<(String, Vec<Expr>)>,
    }
    impl AstVisitor for Calls {
        fn enter_select(&mut self, _: &Select) {
            self.depth += 1;
        }
        fn exit_select(&mut self, _: &Select) {
            self.depth -= 1;
        }
        fn walk_select_children(&self, _: &Select) -> bool {
            self.depth <= 1
        }
        fn enter_expr(&mut self, e: &Expr) {
            if let Expr::Function { name, args, .. } = e {
                if self.depth <= 1 && is_function(name) {
                    self.calls.push((name.to_ascii_uppercase(), args.clone()));
                }
            }
        }
    }
    let mut calls = Calls::default();
    visit_select(&mut calls, stmt);
    let mut frame: Option<Frame> = None;
    for (name, args) in calls.calls {
        let cols = fields(&name, &args)?;
        if cols.is_empty() {
            continue;
        }
        let [source] = stmt.from.as_slice() else {
            return Err(unsupported(
                "Indexed FULLTEXT functions require a single base table",
            ));
        };
        if !stmt.joins.is_empty() || stmt.derived.is_some() || source.system_time.is_some() {
            return Err(unsupported(
                "Indexed FULLTEXT functions require one base-table snapshot",
            ));
        }
        let ranking = matches!(name.as_str(), "BM25F" | "FT_EXPLAIN");
        if frame.is_none() {
            frame = Some(Frame {
                db: db.clone(),
                txn,
                table: db.table(&source.name)?,
                partitions: super::super::partition_clause::resolve_partition_clause(
                    db,
                    &source.name,
                    &source.partitions,
                )?,
                bindings: Vec::new(),
            });
        }
        let f = frame.as_mut().unwrap();
        if ranking
            && (f.table.row_security.enabled || stmt.for_update || stmt.lock_clause.is_some())
        {
            return Err(unsupported(
                "FULLTEXT corpus functions require a consistent read without row security",
            ));
        }
        let index = crate::planner::find_matching_fulltext_index(&f.table, &cols)
            .or_else(|| {
                if ranking {
                    return None;
                }
                f.table.iter_public_indexes().find(|i| {
                    i.is_fulltext()
                        && i.columns
                            .iter()
                            .any(|col| col.eq_ignore_ascii_case(&cols[0]))
                        && f.table.index_hint_name_available(&i.name)
                })
            })
            .ok_or_else(|| {
                crate::error::catalog::ER_FT_MATCHING_KEY_NOT_FOUND
                    .error("Can't find FULLTEXT index matching the column list")
            })?;
        if f.bindings.iter().any(|b| b.fields == cols) {
            continue;
        }
        let tokenizer = fulltext::build_tokenizer_from_meta(index.fulltext.as_ref().unwrap());
        f.bindings.push(Binding {
            fields: cols,
            index: index.clone(),
            tokenizer,
            stats: RefCell::new(None),
        });
    }
    Ok(Some(Scope(
        FRAME.with(|cell| cell.replace(frame.map(Rc::new))),
    )))
}

fn json_value(value: serde_json::Value) -> Value {
    Value::Json(crate::engine::json::from_serde(&value))
}
fn text(value: &Value) -> Result<std::borrow::Cow<'_, str>, QueryError> {
    fulltext::posting_text(value).ok_or_else(|| invalid("Expected FULLTEXT text"))
}
fn natural_terms(
    tokenizer: &dyn Tokenizer,
    query: &str,
    charge: &mut ScopedCharge,
) -> Result<(Vec<String>, HashMap<String, usize>), QueryError> {
    let mut terms = Vec::new();
    let mut ids = HashMap::new();
    tokenizer.visit_query_tokens(query, &mut |term, pos| {
        if pos & 4095 == 0 {
            crate::engine::cancel::check_cancelled()?;
        }
        if !ids.contains_key(term.as_ref()) {
            charge.add_non_spillable(192 + 2 * term.len())?;
            ids.insert(term.to_string(), terms.len());
            terms.push(term.into_owned());
        }
        Ok(())
    })?;
    Ok((terms, ids))
}

fn corpus(frame: &Frame, binding: &Binding, query: &str) -> Result<Rc<Stats>, QueryError> {
    if let Some(stats) = binding.stats.borrow().as_ref().filter(|s| s.query == query) {
        return Ok(stats.clone());
    }
    let mut charge = ScopedCharge::new(0);
    charge.add_non_spillable(query.len() + 128 + binding.fields.len() * 64)?;
    let tokenizer = &*binding.tokenizer;
    let (terms, ids) = natural_terms(tokenizer, query, &mut charge)?;
    let mut stats = Stats {
        query: query.to_owned(),
        documents: 0,
        df: vec![0; terms.len()],
        lengths: vec![0; binding.fields.len()],
        terms,
        ids,
        _charge: charge,
    };
    let db = &frame.db;
    let table = &frame.table;
    let txn = frame.txn;
    let _all = super::super::partition_router::suspend_pruned_partitions();
    if binding.fields.len() == 1 && db.fulltext_index_covers_snapshot(&binding.index, txn)? {
        let c = db.fulltext_corpus_statistics(
            txn,
            table,
            &binding.index,
            &stats.terms,
            frame.partitions.as_deref(),
        )?;
        stats.documents = c.documents;
        stats.lengths[0] = c.total_tokens;
        for (i, term) in stats.terms.iter().enumerate() {
            stats.df[i] = c.frequencies.get(term).copied().unwrap_or(0);
        }
    } else {
        // A composite posting stores the sum of field lengths. A single
        // streaming pass provides exact per-field means and union df, even
        // for rows outside a partial index. No corpus rows are retained.
        let indices = binding
            .fields
            .iter()
            .map(|n| table.column_index(n))
            .collect::<Result<Vec<_>, _>>()?;
        let mut seen = vec![0u64; stats.terms.len()];
        db.scan_rows_ordered_streaming_with_refs(
            &db.storage_key_for_table(table),
            txn,
            |row, values| {
                if frame
                    .partitions
                    .as_ref()
                    .is_some_and(|ids| !ids.contains(&row.storage_id))
                {
                    return Ok(());
                }
                crate::engine::cancel::check_cancelled()?;
                stats.documents += 1;
                for (i, idx) in indices.iter().enumerate() {
                    if let Some(s) = values.get(*idx).and_then(fulltext::posting_text) {
                        tokenizer.visit_positioned_tokens(&s, &mut |term, pos| {
                            if pos & 4095 == 4095 {
                                crate::engine::cancel::check_cancelled()?;
                            }
                            stats.lengths[i] = stats.lengths[i]
                                .checked_add(1)
                                .ok_or_else(|| invalid("FULLTEXT field length overflow"))?;
                            if let Some(&j) = stats.ids.get(term.as_ref()) {
                                if seen[j] != stats.documents {
                                    seen[j] = stats.documents;
                                    stats.df[j] += 1;
                                }
                            }
                            Ok(())
                        })?;
                    }
                }
                Ok(())
            },
        )?;
    }
    let stats = Rc::new(stats);
    binding.stats.replace(Some(stats.clone()));
    Ok(stats)
}

fn score(frame: &Frame, b: &Binding, name: &str, values: &[Value]) -> Result<Value, QueryError> {
    let weighted = name == "BM25F";
    let q = if weighted {
        &values[0]
    } else {
        values.last().unwrap()
    };
    if matches!(q, Value::Null) {
        return Ok(Value::Null);
    }
    let mut weights = Vec::new();
    if weighted {
        for v in values[2..].iter().step_by(2) {
            if matches!(v, Value::Null) {
                return Ok(Value::Null);
            }
            let w = v
                .to_display_string()
                .parse::<f64>()
                .ok()
                .filter(|w| w.is_finite() && *w >= 0.0)
                .ok_or_else(|| invalid("BM25F requires finite non-negative weights"))?;
            weights.push(w);
        }
        if weights.iter().all(|w| *w == 0.0) {
            return Err(invalid("BM25F requires at least one positive weight"));
        }
    }
    let s = corpus(frame, b, &text(q)?)?;
    let params = bm25::global_params();
    let mut budget = ScopedCharge::new(0);
    budget.add_non_spillable(
        s.terms
            .len()
            .saturating_mul(if weighted { 32 } else { 1536 }),
    )?;
    let mut tf = vec![0u64; s.terms.len()];
    let mut combined = vec![0.0; s.terms.len()];
    let mut length = 0u64;
    for i in 0..b.fields.len() {
        let v = &values[if weighted { 1 + 2 * i } else { i }];
        let Some(source) = fulltext::posting_text(v) else {
            continue;
        };
        let mut n = 0u64;
        tf.fill(0);
        b.tokenizer
            .visit_positioned_tokens(&source, &mut |term, _| {
                n += 1;
                if n & 4095 == 0 {
                    crate::engine::cancel::check_cancelled()?;
                }
                if let Some(&id) = s.ids.get(term.as_ref()) {
                    tf[id] += 1;
                }
                Ok(())
            })?;
        length += n;
        if weighted {
            if n == 0 || weights[i] == 0.0 {
                continue;
            }
            if s.lengths[i] == 0 || s.documents == 0 {
                return Err(invalid("Inconsistent FULLTEXT field length"));
            }
            let avg = s.lengths[i] as f64 / s.documents as f64;
            let norm = 1.0 - params.b + params.b * n as f64 / avg;
            for (sum, count) in combined.iter_mut().zip(&tf) {
                *sum += weights[i] * (*count as f64) / norm;
            }
        } else {
            for (sum, count) in combined.iter_mut().zip(&tf) {
                *sum += *count as f64;
            }
        }
    }
    let avg = s.lengths.iter().map(|n| *n as f64).sum::<f64>() / s.documents.max(1) as f64;
    let mut total = 0.0;
    let mut details = Vec::new();
    for (i, &count) in combined.iter().enumerate() {
        if s.df[i] > s.documents || !count.is_finite() {
            return Err(invalid("Invalid FULLTEXT frequency or weight overflow"));
        }
        let idf = bm25::idf(s.documents as f64, s.df[i] as f64);
        let value = if weighted {
            // The weighted frequency already includes field normalization.
            bm25::term_score(idf, count, 1.0, 1.0, params)
        } else {
            bm25::term_score(
                idf,
                count,
                length as f64,
                if avg > 0.0 { avg } else { 1.0 },
                params,
            )
        };
        total += value;
        if !weighted {
            budget.add_non_spillable(s.terms[i].len().saturating_mul(4))?;
            details.push(json!({
                "term": s.terms[i], "tf": count as u64, "df": s.df[i],
                "idf": idf, "score": value,
            }));
        }
    }
    if !total.is_finite() {
        return Err(invalid("FULLTEXT score overflow"));
    }
    if weighted {
        return Ok(Value::Double(total));
    }
    Ok(json_value(json!({
        "index": b.index.name, "documents": s.documents,
        "length": length, "avgdl": avg, "k1": params.k1, "b": params.b,
        "score": total, "terms": details,
    })))
}

fn preview(
    meta: &crate::storage::FulltextMeta,
    source: &str,
    trace: bool,
) -> Result<Value, QueryError> {
    // Start offsets are monotone (including nested jieba search sub-words whose
    // end offsets can step backwards). Advance one streaming start cursor and
    // slice `end - start` Unicode scalars from it to avoid a full offset array.
    let mut start_chars = source.chars();
    let mut left = 0usize;
    let mut result = Vec::new();
    let mut budget = ScopedCharge::new(0);
    tokenizer::visit_token_spans(meta, source, trace, |key, pos, start, end, reason| {
        if pos & 4095 == 0 {
            crate::engine::cancel::check_cancelled()?;
        }
        while left < start {
            start_chars.next();
            left += 1;
        }
        let tail = start_chars.as_str();
        let span_bytes = tail
            .char_indices()
            .nth(end - start)
            .map_or(tail.len(), |(idx, _)| idx);
        let raw = &tail[..span_bytes];
        budget.add_non_spillable(1792 + 4 * (raw.len() + key.len()))?;
        let mut entry = json!({
            "text": raw, "key": key, "position": pos, "start": start, "end": end,
        });
        if trace {
            entry["reason"] = json!(reason.unwrap_or("indexed"));
            if reason.is_some() {
                entry["key"] = serde_json::Value::Null;
                entry["position"] = serde_json::Value::Null;
            }
        }
        result.push(entry);
        Ok(())
    })?;
    Ok(json_value(serde_json::Value::Array(result)))
}

fn highlight(b: &Binding, values: &[Value]) -> Result<Value, QueryError> {
    if values.iter().any(|v| matches!(v, Value::Null)) {
        return Ok(Value::Null);
    }
    let source = text(&values[0])?;
    let query = text(&values[1])?;
    let context = values
        .get(2)
        .map(|v| {
            v.to_display_string()
                .parse::<usize>()
                .map_err(|_| invalid("FT_HIGHLIGHT context must be a non-negative integer"))
        })
        .transpose()?;
    let mut budget = ScopedCharge::new(0);
    let (_, terms) = natural_terms(&*b.tokenizer, &query, &mut budget)?;
    let mut ranges = Vec::<(usize, usize)>::new();
    tokenizer::visit_token_spans(
        b.index.fulltext.as_ref().unwrap(),
        &source,
        false,
        |word, pos, start, end, _| {
            if pos & 4095 == 0 {
                crate::engine::cancel::check_cancelled()?;
            }
            if terms.contains_key(word) {
                if let Some(tail) = ranges.last_mut().filter(|p| p.1 >= start) {
                    tail.1 = tail.1.max(end);
                } else {
                    budget.add_non_spillable(48)?;
                    ranges.push((start, end));
                }
            }
            Ok(())
        },
    )?;
    let (from, to) = match (context, ranges.first()) {
        (Some(n), Some(&(a, z))) => (a.saturating_sub(n), z.saturating_add(n)),
        (Some(n), None) => (0, n),
        _ => (0, usize::MAX),
    };
    let mut out = String::new();
    let mut i = 0;
    let mut marked = false;
    if from > 0 {
        out.push('…');
    }
    let mut clipped = false;
    let mut admitted = 0;
    for (at, ch) in source.chars().enumerate() {
        if at < from {
            continue;
        }
        if at >= to {
            clipped = true;
            break;
        }
        if out.len() + 32 > admitted {
            budget.add_non_spillable(8192)?;
            admitted += 4096;
        }
        while i < ranges.len() && ranges[i].1 <= at {
            i += 1;
        }
        let hit = i < ranges.len() && ranges[i].0 <= at;
        if hit != marked {
            out.push_str(if hit { "<mark>" } else { "</mark>" });
            marked = hit;
        }
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    if marked {
        out.push_str("</mark>");
    }
    if clipped {
        out.push('…');
    }
    Ok(Value::String(out))
}

pub(crate) fn evaluate(name: &str, args: &[Expr], values: &[Value]) -> Result<Value, QueryError> {
    let cols = fields(name, args)?;
    if cols.is_empty() {
        if values.iter().any(|v| matches!(v, Value::Null)) {
            return Ok(Value::Null);
        }
        let mut meta = crate::storage::FulltextMeta::default();
        if let Some(parser) = values.get(1) {
            meta.parser = match parser.to_display_string().to_ascii_lowercase().as_str() {
                "default" => String::new(),
                "mixed" => "mixed".into(),
                "ngram" => "ngram".into(),
                "jieba" => "jieba".into(),
                _ => return Err(invalid("Unknown FT_TOKENS parser")),
            };
        }
        if let Some(n) = values.get(2) {
            meta.ngram_size = Some(
                n.to_display_string()
                    .parse::<u32>()
                    .ok()
                    .filter(|n| *n != 0 && matches!(meta.parser.as_str(), "ngram" | "mixed"))
                    .ok_or_else(|| invalid("Invalid FT_TOKENS ngram size"))?,
            );
        }
        return preview(&meta, &text(&values[0])?, name == "FT_TOKEN_TRACE");
    }
    let f = FRAME
        .with(|cell| cell.borrow().clone())
        .ok_or_else(|| unsupported("Indexed FULLTEXT functions require a bound SELECT"))?;
    let binding = f
        .bindings
        .iter()
        .find(|b| b.fields == cols)
        .ok_or_else(|| invalid("Missing FULLTEXT field binding"))?;
    match name {
        "BM25F" | "FT_EXPLAIN" => score(&f, binding, name, values),
        "FT_HIGHLIGHT" => highlight(binding, values),
        _ => {
            if values.len() > 2 {
                return Err(invalid(
                    "FT_TOKENS(column[, sample]) requires at most two arguments",
                ));
            }
            let v = values.last().unwrap();
            if matches!(v, Value::Null) {
                return Ok(Value::Null);
            }
            preview(
                binding.index.fulltext.as_ref().unwrap(),
                &text(v)?,
                name == "FT_TOKEN_TRACE",
            )
        }
    }
}
