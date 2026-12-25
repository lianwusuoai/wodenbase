//! Scoring and matching of grouped boolean expressions.
use super::*;
use crate::engine::executor::mem_budget::ScopedCharge;
use crate::storage::fulltext::{
    boolean::Occur,
    expression::{Clause, Operand},
    Tokenizer,
};
use std::collections::VecDeque;
use std::ops::ControlFlow;

pub(super) struct Eval<'a> {
    pub db: &'a Arc<Database>,
    pub txn: TxnView,
    pub table: &'a PlanTable,
    pub corpus_table: &'a PlanTable,
    pub index: &'a IndexSchema,
    pub tokenizer: &'a dyn Tokenizer,
    pub columns: &'a [String],
    pub heap_rows: Option<&'a [Vec<Value>]>,
}

impl Eval<'_> {
    pub(super) fn group(
        &self,
        clauses: &[Clause<'_>],
        fingerprint: u64,
        restrict: bool,
        need_score: bool,
    ) -> Result<FtMatchRuntime, QueryError> {
        // Soft negation adjusts relevance only for positive candidates.
        // Apply it after positive optional terms, independent of text order.
        let required = clauses.iter().any(|c| c.occur == Occur::Must);
        let mut candidates = Vec::new();
        let mut scores: AhHashMap<RowId, f64> = ah_hash_map();
        let mut charge = ScopedCharge::new(0);
        let mut term_count = 0;
        let mut postings = 0;
        let mut first = true;
        for (occur, negative) in [
            (Occur::Must, false),
            (Occur::Should, false),
            (Occur::Should, true),
            (Occur::MustNot, false),
        ] {
            for clause in clauses
                .iter()
                .filter(|c| c.occur == occur && (c.weight < 0.0) == negative)
            {
                if negative && required {
                    continue;
                }
                crate::engine::cancel::check_cancelled()?;
                let mut part = match &clause.operand {
                    Operand::Group(inner) => self.group(inner, fingerprint, false, true)?,
                    Operand::Leaf(word) => {
                        self.leaf(word, crate::parser::FtMode::Boolean, fingerprint)?
                    }
                    Operand::Near(phrase, distance) => {
                        let mut hits =
                            self.leaf(phrase, crate::parser::FtMode::NaturalLanguage, fingerprint)?;
                        let words = if self.tokenizer.jieba_config().is_some() {
                            crate::storage::fulltext::tokenizer::jieba_words(
                                self.tokenizer,
                                phrase,
                            )?
                            .into_iter()
                            .map(|word| word.key)
                            .collect()
                        } else {
                            self.tokenizer.raw_tokens(phrase)?
                        };
                        let mut window = Window::new(words, *distance)?;
                        let mut kept = 0;
                        for i in 0..hits.candidates.len() {
                            let row = hits.candidates[i];
                            if self.near(row, &mut window)? {
                                hits.candidates[kept] = row;
                                kept += 1;
                            } else {
                                hits.scores.remove(&row);
                            }
                        }
                        hits.candidates.truncate(kept);
                        hits
                    }
                };
                term_count += part.scoring_terms;
                postings += part.scored_postings;
                charge.absorb(&mut part.source_charge);
                match occur {
                    Occur::MustNot => scores.retain(|id, _| !part.scores.contains_key(id)),
                    Occur::Must if !first => scores.retain(|id, score| {
                        if let Some(value) = part.scores.get(id) {
                            *score += clause.weight * value;
                            true
                        } else {
                            false
                        }
                    }),
                    Occur::Should if negative => {
                        for (id, value) in part.scores {
                            if let Some(score) = scores.get_mut(&id) {
                                *score += value - 1.0;
                            }
                        }
                    }
                    Occur::Should if required => {
                        for (id, value) in part.scores {
                            if let Some(score) = scores.get_mut(&id) {
                                *score += clause.weight * value;
                            }
                        }
                    }
                    _ => {
                        for (id, value) in part.scores {
                            *scores.entry(id).or_insert(0.0) += clause.weight * value;
                        }
                    }
                }
                first = false;
            }
        }
        scores.retain(|_, value| *value != 0.0);
        candidates.extend(scores.keys().copied());
        candidates.sort_unstable();
        if !need_score {
            scores = ah_hash_map();
        }
        Ok(FtMatchRuntime {
            fingerprint,
            restrict,
            need_score,
            candidates,
            scores,
            source_charge: charge,
            scoring_terms: term_count,
            scored_postings: postings,
        })
    }

    fn leaf(
        &self,
        text: &str,
        mode: crate::parser::FtMode,
        fingerprint: u64,
    ) -> Result<FtMatchRuntime, QueryError> {
        super::scan::build_fulltext_match_runtime(
            self.db,
            self.txn,
            self.table,
            self.corpus_table,
            self.index,
            mode,
            text,
            None,
            self.columns,
            fingerprint,
            false,
            true,
            self.heap_rows,
        )
    }

    fn near(&self, id: RowId, window: &mut Window) -> Result<bool, QueryError> {
        crate::engine::cancel::check_cancelled()?;
        let stored;
        let mut charge = ScopedCharge::new(0);
        let row = if let Some(rows) = self.heap_rows {
            &rows[super::fulltext_source::heap_document_offset(id)]
        } else {
            let Some(row) = self.db.read_row(&self.table.schema, id, self.txn)? else {
                return Ok(false);
            };
            stored = row;
            charge.add_non_spillable(crate::engine::executor::mem_budget::estimate_row_bytes(
                &stored.values,
            ))?;
            &stored.values
        };
        for column in self.columns {
            let column = self.table.schema.column_index(column)?;
            let Some(text) = row
                .get(column)
                .and_then(crate::storage::fulltext::posting_text)
            else {
                continue;
            };
            if window.found(self.tokenizer, &text)? {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

// Retain at most the requested multiplicity of each word. Tokens separated
// by a column boundary never share a window, irrespective of position_gap.
struct Window {
    terms: AhHashMap<String, (usize, VecDeque<u64>)>,
    width: u64,
}

impl Window {
    fn new(terms: Vec<String>, width: u32) -> Result<Self, QueryError> {
        if terms.len() > 256 {
            return Err(crate::error::catalog::ER_NOT_SUPPORTED_YET
                .error("FULLTEXT proximity supports up to 256 words"));
        }
        let mut window = Self {
            terms: ah_hash_map(),
            width: u64::from(width),
        };
        for term in terms {
            window.terms.entry(term).or_default().0 += 1;
        }
        Ok(window)
    }

    fn found(&mut self, tokenizer: &dyn Tokenizer, text: &str) -> Result<bool, QueryError> {
        if tokenizer.jieba_config().is_some() {
            return super::fulltext_jieba::near(
                tokenizer,
                text,
                self.terms
                    .iter()
                    .map(|(key, (count, _))| (key.as_str(), *count)),
                self.width,
            );
        }
        for (_, offsets) in self.terms.values_mut() {
            offsets.clear();
        }
        let mut offset = 0u64;
        let mut stopped = None;
        let result = tokenizer.visit_raw_tokens(text, &mut |term| {
            offset += 1;
            if offset & 4095 == 0 {
                if let Err(err) = crate::engine::cancel::check_cancelled() {
                    stopped = Some(err);
                    return ControlFlow::Break(());
                }
            }
            if let Some((count, offsets)) = self.terms.get_mut(term) {
                if offsets.len() == *count {
                    offsets.pop_front();
                }
                offsets.push_back(offset);
                if self
                    .terms
                    .values()
                    .all(|(n, q)| q.len() == *n && offset - q[0] < self.width)
                {
                    return ControlFlow::Break(());
                }
            }
            ControlFlow::Continue(())
        })?;
        if let Some(error) = stopped {
            return Err(error);
        }
        Ok(result.is_break())
    }
}
