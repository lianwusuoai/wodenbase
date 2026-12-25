//! Posting access for current indexes and visible-heap correctness oracles.

use super::*;
use crate::engine::executor::mem_budget::{estimate_row_bytes, ScopedCharge};
use crate::storage::fulltext::{FtPosting, FtPostingBatch, Tokenizer};

/// Query-local ordinals use RowId's ordered representation only inside the
/// heap oracle. They never reach storage and cannot alias partition-local ids.
pub(super) fn heap_document_id(ordinal: usize) -> Result<RowId, QueryError> {
    let page = u32::try_from(ordinal >> 16).map_err(|_| {
        crate::engine::executor::mem_budget::allocation_error("FULLTEXT document ordinal overflow")
    })?;
    Ok(RowId::new(page, ordinal as u16))
}

pub(super) fn heap_document_offset(id: RowId) -> usize {
    ((id.page_id as usize) << 16) | id.slot_id as usize
}

pub(super) fn collect_heap_documents(
    db: &Arc<Database>,
    table: &PlanTable,
    txn: TxnView,
) -> Result<(Vec<Vec<Value>>, ScopedCharge), QueryError> {
    // Corpus statistics and document identities must not depend on a WHERE
    // clause's partition pruning. Residual predicates run after matching.
    let _pruning = match &table.explicit_partition_storage_ids {
        Some(ids) => crate::engine::executor::partition_router::push_pruned_partitions(ids.clone()),
        None => crate::engine::executor::partition_router::suspend_pruned_partitions(),
    };
    let mut rows = Vec::new();
    let mut charge = ScopedCharge::new(0);
    db.scan_rows_ordered_streaming_with_refs(
        &db.storage_key_for_table(&table.schema),
        txn,
        |identity, values| {
            crate::engine::cancel::check_cancelled()?;
            heap_document_id(rows.len())?;
            // Include Vec growth headroom before retaining each visible document.
            charge.add_non_spillable(estimate_row_bytes(values).saturating_mul(2))?;
            let mut values = values.to_vec();
            crate::storage::rowid::append_value(&table.schema, identity, &mut values)?;
            rows.push(values);
            Ok(())
        },
    )?;
    Ok((rows, charge))
}

/// Stable two-pass relevance feedback. Use the 20 best first-pass
/// documents. Each occurrence votes its document's BM25 score. Resolve
/// document ties by snapshot identity and term ties by normalized bytes.
/// Never feed collation keys to the tokenizer a second time.
#[allow(clippy::too_many_arguments)]
pub(super) fn feedback_terms(
    db: &Arc<Database>,
    txn: TxnView,
    table: &PlanTable,
    index: &IndexSchema,
    rows: Option<&[Vec<Value>]>,
    tokenizer: &dyn Tokenizer,
    query: &str,
    candidates: &mut [RowId],
    scores: &AhHashMap<RowId, f64>,
    retained: &mut ScopedCharge,
) -> Result<Vec<String>, QueryError> {
    const DOCUMENTS: usize = 20;
    const TERMS: usize = 32;
    let order = |a: &RowId, b: &RowId| scores[b].total_cmp(&scores[a]).then_with(|| a.cmp(b));
    let selected = if candidates.len() > DOCUMENTS {
        candidates.select_nth_unstable_by(DOCUMENTS, order).0
    } else {
        candidates
    };
    selected.sort_unstable_by(order);
    let original: AhHashSet<_> = tokenizer.query_tokens(query)?.into_iter().collect();
    let columns = index
        .columns
        .iter()
        .map(|c| table.schema.column_index(c))
        .collect::<Result<Vec<_>, _>>()?;
    let mut scratch = ScopedCharge::new(0);
    let mut weights: AhHashMap<String, f64> = ah_hash_map();
    for &id in selected.iter() {
        crate::engine::cancel::check_cancelled()?;
        let stored;
        let mut row_charge = ScopedCharge::new(0);
        let values = if let Some(rows) = rows {
            &rows[heap_document_offset(id)]
        } else {
            stored = db.read_row(&table.schema, id, txn)?.ok_or_else(|| {
                crate::error::catalog::ER_GET_ERRNO
                    .error("FULLTEXT feedback document is unavailable")
            })?;
            row_charge.add_non_spillable(estimate_row_bytes(&stored.values))?;
            &stored.values
        };
        let score = scores[&id];
        for &column in &columns {
            let Some(text) = values
                .get(column)
                .and_then(crate::storage::fulltext::posting_text)
            else {
                continue;
            };
            tokenizer.visit_positioned_tokens(&text, &mut |term, position| {
                if position & 1023 == 0 {
                    crate::engine::cancel::check_cancelled()?;
                }
                if !original.contains(term.as_ref()) {
                    if let Some(weight) = weights.get_mut(term.as_ref()) {
                        *weight += score;
                    } else {
                        scratch.add_non_spillable(192 + term.len())?;
                        weights.insert(term.into_owned(), score);
                    }
                }
                Ok(())
            })?;
        }
    }
    let mut ranked: Vec<_> = weights.into_iter().collect();
    let rank =
        |a: &(String, f64), b: &(String, f64)| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0));
    if ranked.len() > TERMS {
        ranked.select_nth_unstable_by(TERMS, rank);
        ranked.truncate(TERMS);
    }
    ranked.sort_unstable_by(rank);
    retained.add_non_spillable(ranked.iter().map(|(term, _)| 128 + 3 * term.len()).sum())?;
    Ok(ranked.into_iter().map(|(term, _)| term).collect())
}

pub(super) struct FtSearchSource<'a> {
    db: &'a Arc<Database>,
    txn: TxnView,
    table: &'a PlanTable,
    index: &'a IndexSchema,
    heap_rows: Option<&'a [Vec<Value>]>,
    postings: AhHashMap<String, FtPostingBatch>,
    pub(super) corpus: Option<(f64, f64)>,
    pub(super) charge: ScopedCharge,
}

impl<'a> FtSearchSource<'a> {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(
        db: &'a Arc<Database>,
        txn: TxnView,
        table: &'a PlanTable,
        index: &'a IndexSchema,
        heap_rows: Option<&'a [Vec<Value>]>,
        tokenizer: &dyn Tokenizer,
        query: &str,
        mode: crate::parser::FtMode,
        extra: &[String],
    ) -> Result<Self, QueryError> {
        use crate::storage::fulltext::boolean::{parse_boolean_query, Matcher};
        let mut source = Self {
            db,
            txn,
            table,
            index,
            heap_rows,
            postings: ah_hash_map(),
            corpus: None,
            charge: ScopedCharge::new(0),
        };
        let Some(rows) = heap_rows else {
            return Ok(source);
        };
        let mut tokens = ah_hash_set();
        let mut prefixes = Vec::new();
        match mode {
            crate::parser::FtMode::NaturalLanguage | crate::parser::FtMode::QueryExpansion => {
                tokens.extend(tokenizer.query_tokens(query)?);
                tokens.extend(extra.iter().cloned());
            }
            crate::parser::FtMode::Boolean => {
                for clause in parse_boolean_query(query, tokenizer)? {
                    match clause.matcher {
                        Matcher::Term(terms)
                        | Matcher::Phrase(terms)
                        | Matcher::FilteredPhrase { terms, .. } => tokens.extend(terms),
                        Matcher::Prefix(prefix) => prefixes.push(prefix),
                        Matcher::JiebaPhrase { terms, prefix, .. } => {
                            tokens.extend(terms);
                            prefixes.extend(prefix);
                        }
                    }
                }
            }
        }
        // An excluded partial-index document need not fit into a B-tree
        // separator. Count all its words, retaining only query terms.
        // Positions are verified on the visible text, one column at a time.
        let columns = index
            .columns
            .iter()
            .map(|name| table.schema.column_index(name))
            .collect::<Result<Vec<_>, _>>()?;
        source
            .charge
            .add_non_spillable(rows.len().saturating_mul(8))?;
        let mut lengths = Vec::with_capacity(rows.len());
        let mut sum_len = 0u64;
        for (ordinal, values) in rows.iter().enumerate() {
            crate::engine::cancel::check_cancelled()?;
            let row_id = heap_document_id(ordinal)?;
            let mut length = 0u64;
            for &column in &columns {
                let Some(text) = values
                    .get(column)
                    .and_then(crate::storage::fulltext::posting_text)
                else {
                    continue;
                };
                tokenizer.visit_positioned_tokens(&text, &mut |term, _| {
                    length = length.checked_add(1).ok_or_else(|| {
                        crate::error::catalog::ER_DATA_OUT_OF_RANGE
                            .error("FULLTEXT document length overflow")
                    })?;
                    if length & 4095 == 0 {
                        crate::engine::cancel::check_cancelled()?;
                    }
                    if !tokens.contains(term.as_ref())
                        && !prefixes
                            .iter()
                            .any(|prefix| tokenizer.matches_prefix(&term, prefix))
                    {
                        return Ok(());
                    }
                    let batch = if let Some(batch) = source.postings.get_mut(term.as_ref()) {
                        batch
                    } else {
                        source
                            .charge
                            .add_non_spillable(256 + term.len().saturating_mul(2))?;
                        source.postings.entry(term.into_owned()).or_default()
                    };
                    if let Some(last) = batch.postings.last_mut().filter(|p| p.row_id == row_id) {
                        last.tf += 1;
                    } else {
                        source.charge.add_non_spillable(192)?;
                        batch.postings.push(FtPosting {
                            row_id,
                            doc_len: 0,
                            tf: 1,
                            pos_start: 0,
                            pos_len: 0,
                        });
                    }
                    Ok(())
                })?;
            }
            lengths.push(length);
            sum_len = sum_len.checked_add(length).ok_or_else(|| {
                crate::error::catalog::ER_DATA_OUT_OF_RANGE.error("FULLTEXT corpus length overflow")
            })?;
        }
        for batch in source.postings.values_mut() {
            for posting in &mut batch.postings {
                posting.doc_len = lengths[heap_document_offset(posting.row_id)];
            }
        }
        let avg = sum_len as f64 / rows.len().max(1) as f64;
        source.corpus = Some((rows.len() as f64, if avg > 0.0 { avg } else { 1.0 }));
        Ok(source)
    }

    pub(super) fn scan_token(
        &mut self,
        token: &str,
        positions: bool,
    ) -> Result<FtPostingBatch, QueryError> {
        if self.heap_rows.is_some() {
            return Ok(self
                .postings
                .get(token)
                .map(|batch| copy_batch(batch, positions))
                .unwrap_or_default());
        }
        self.db.fulltext_scan_token(
            &self.table.schema,
            self.index,
            token,
            positions,
            self.txn,
            &mut self.charge,
        )
    }

    pub(super) fn scan_ids(&mut self, token: &str) -> Result<Vec<RowId>, QueryError> {
        if self.heap_rows.is_some() {
            return Ok(self
                .postings
                .get(token)
                .map(|batch| {
                    batch
                        .postings
                        .iter()
                        .map(|posting| posting.row_id)
                        .collect()
                })
                .unwrap_or_default());
        }
        self.db.fulltext_scan_token_ids(
            &self.table.schema,
            self.index,
            token,
            self.txn,
            &mut self.charge,
        )
    }

    pub(super) fn scan_prefix(
        &mut self,
        tokenizer: &dyn Tokenizer,
        prefix: &str,
    ) -> Result<Vec<(String, FtPostingBatch)>, QueryError> {
        if self.heap_rows.is_some() {
            let mut groups: Vec<_> = self
                .postings
                .iter()
                .filter(|(token, _)| tokenizer.matches_prefix(token, prefix))
                .map(|(token, batch)| (token.clone(), copy_batch(batch, false)))
                .collect();
            groups.sort_unstable_by(|left, right| left.0.cmp(&right.0));
            return Ok(groups);
        }
        let probe = tokenizer.prefix_levels(prefix)[0];
        let mut groups = self.db.fulltext_scan_prefix(
            &self.table.schema,
            self.index,
            probe,
            self.txn,
            &mut self.charge,
        )?;
        if probe != prefix {
            groups.retain(|(token, _)| tokenizer.matches_prefix(token, prefix));
        }
        Ok(groups)
    }

    pub(super) fn contains_jieba_phrase(
        &self,
        id: RowId,
        tokenizer: &dyn Tokenizer,
        columns: &[String],
        words: &[String],
        prefix: Option<&str>,
    ) -> Result<bool, QueryError> {
        crate::engine::cancel::check_cancelled()?;
        let stored;
        let mut charge = ScopedCharge::tracked();
        let values = if let Some(rows) = self.heap_rows {
            &rows[heap_document_offset(id)]
        } else {
            let Some(row) = self.db.read_row(&self.table.schema, id, self.txn)? else {
                return Ok(false);
            };
            stored = row;
            charge.add_non_spillable(estimate_row_bytes(&stored.values))?;
            &stored.values
        };
        for column in columns {
            let idx = self.table.schema.column_index(column)?;
            if let Some(text) = values
                .get(idx)
                .and_then(crate::storage::fulltext::posting_text)
            {
                if super::fulltext_jieba::phrase(tokenizer, &text, words, prefix)? {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    pub(super) fn contains_phrase(
        &self,
        id: RowId,
        tokenizer: &dyn Tokenizer,
        columns: &[String],
        tokens: &[String],
    ) -> Result<bool, QueryError> {
        if let Some(rows) = self.heap_rows {
            return super::scan::fulltext_row_contains_phrase(
                tokenizer,
                &self.table.schema,
                columns,
                &rows[heap_document_offset(id)],
                tokens,
            );
        }
        match self.db.read_row(&self.table.schema, id, self.txn)? {
            Some(row) => super::scan::fulltext_row_contains_phrase(
                tokenizer,
                &self.table.schema,
                columns,
                &row.values,
                tokens,
            ),
            None => Ok(false),
        }
    }
}

fn copy_batch(batch: &FtPostingBatch, positions: bool) -> FtPostingBatch {
    if positions {
        return batch.clone();
    }
    FtPostingBatch {
        postings: batch
            .postings
            .iter()
            .map(|posting| FtPosting {
                pos_start: 0,
                pos_len: 0,
                ..*posting
            })
            .collect(),
        positions_arena: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::executor::mem_budget::{with_query_budget, MemBudget};

    #[test]
    fn fulltext_heap_oracle_releases_admission_on_error_and_success() {
        let dir = tempfile::tempdir_in(crate::util::file::test_temp_dir()).unwrap();
        let engine = crate::engine::StorageQueryEngine::open(dir.path()).unwrap();
        engine
            .execute("CREATE TABLE budget_ft(id INT PRIMARY KEY,body TEXT,FULLTEXT KEY ft(body))")
            .unwrap();
        engine
            .execute("INSERT INTO budget_ft VALUES(1,'alpha beta gamma')")
            .unwrap();
        let db = engine.database();
        let schema = db.table("budget_ft").unwrap();
        let table = PlanTable::new(schema.id, schema, None);
        let txn = db.begin_txn().unwrap();
        let tiny = Arc::new(MemBudget::new(1));
        with_query_budget(tiny.clone(), || {
            let error = collect_heap_documents(db, &table, txn).err().unwrap();
            assert_eq!(error.code(), 1037);
            assert_eq!(tiny.used(), 0);
        });
        let budget = Arc::new(MemBudget::new(1 << 20));
        with_query_budget(budget.clone(), || {
            let (rows, charge) = collect_heap_documents(db, &table, txn).unwrap();
            assert_eq!(rows.len(), 1);
            assert!(budget.used() > 0);
            drop((rows, charge));
            assert_eq!(budget.used(), 0);
        });
        let index = table
            .schema
            .indexes
            .iter()
            .find(|i| i.name == "ft")
            .unwrap();
        let tokenizer =
            crate::storage::fulltext::build_tokenizer_from_meta(index.fulltext.as_ref().unwrap());
        let term = tokenizer.normalize_word("alpha");
        let prefix = tokenizer.normalize_word("al");
        with_query_budget(tiny.clone(), || {
            let mut charge = ScopedCharge::new(0);
            assert_eq!(
                db.fulltext_scan_token_ids(&table.schema, index, &term, txn, &mut charge)
                    .unwrap_err()
                    .code(),
                1037
            );
            assert_eq!(
                db.fulltext_scan_token(&table.schema, index, &term, true, txn, &mut charge)
                    .err()
                    .unwrap()
                    .code(),
                1037
            );
            assert_eq!(
                db.fulltext_scan_prefix(&table.schema, index, &prefix, txn, &mut charge)
                    .err()
                    .unwrap()
                    .code(),
                1037
            );
            assert_eq!(tiny.used(), 0);
        });
        with_query_budget(budget.clone(), || {
            let mut charge = ScopedCharge::new(0);
            let rows = db
                .fulltext_scan_prefix(&table.schema, index, &prefix, txn, &mut charge)
                .unwrap();
            assert_eq!(rows.len(), 1);
            assert!(budget.used() > 0);
            drop((rows, charge));
            assert_eq!(budget.used(), 0);
        });
        db.rollback_txn(txn.txn_id).unwrap();
        for ordinal in [0, 65535, 65536, 65537, u32::MAX as usize] {
            assert_eq!(
                heap_document_offset(heap_document_id(ordinal).unwrap()),
                ordinal
            );
        }
    }
}
