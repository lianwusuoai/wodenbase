//! Bounded run merge for disjunctive posting lists. Term ordinal is part
//! of the sort key so floating-point addition matches the in-memory path.
//! Neither heap values nor arbitrary SQL expressions enter the spill file.
use super::super::analyze_stats::{self, FulltextStats};
use super::super::grace::SpillTmpDir;
use super::*;
use crate::engine::executor::mem_budget::ScopedCharge;
use crate::engine::executor::spill_quota::{
    query_error_from_io, remove_spill_file, TrackedSpillReader, TrackedSpillWriter,
};
use crate::storage::fulltext::{self, bm25};
use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::io::{Read, Write};
use std::path::PathBuf;

const FAN_IN: usize = 8;
const BUFFER: usize = 8192;
const MAX_RUN: usize = 4 * 1024 * 1024;
type Record = (RowId, u32, u64);

fn io_error(e: std::io::Error) -> QueryError {
    query_error_from_io(&e).unwrap_or_else(|| {
        crate::error::catalog::ER_GET_ERRNO.error(format!("FULLTEXT score spill: {e}"))
    })
}
fn invalid() -> QueryError {
    crate::error::catalog::ER_GET_ERRNO.error("Invalid FULLTEXT score spill")
}
fn write(w: &mut TrackedSpillWriter, (row, term, score): Record) -> Result<(), QueryError> {
    let mut bytes = [0u8; 18];
    bytes[..4].copy_from_slice(&row.page_id.to_le_bytes());
    bytes[4..6].copy_from_slice(&row.slot_id.to_le_bytes());
    bytes[6..10].copy_from_slice(&term.to_le_bytes());
    bytes[10..].copy_from_slice(&score.to_le_bytes());
    w.write_all(&bytes).map_err(io_error)
}
fn read(r: &mut TrackedSpillReader) -> Result<Option<Record>, QueryError> {
    let mut bytes = [0u8; 18];
    if r.read(&mut bytes[..1]).map_err(io_error)? == 0 {
        return Ok(None);
    }
    r.read_exact(&mut bytes[1..]).map_err(io_error)?;
    let row = RowId::new(
        u32::from_le_bytes(bytes[..4].try_into().unwrap()),
        u16::from_le_bytes(bytes[4..6].try_into().unwrap()),
    );
    let term = u32::from_le_bytes(bytes[6..10].try_into().unwrap());
    let score = u64::from_le_bytes(bytes[10..].try_into().unwrap());
    if !f64::from_bits(score).is_finite() {
        return Err(invalid());
    }
    Ok(Some((row, term, score)))
}
struct Merge {
    files: Vec<TrackedSpillReader>,
    heap: BinaryHeap<Reverse<(Record, usize)>>,
}
impl Merge {
    fn new(dir: &SpillTmpDir, paths: &[PathBuf]) -> Result<Self, QueryError> {
        let mut files = Vec::new();
        let mut heap = BinaryHeap::new();
        for path in paths {
            let mut file = TrackedSpillReader::open(path, dir.charger(), BUFFER)?;
            if let Some(record) = read(&mut file)? {
                heap.push(Reverse((record, files.len())));
            }
            files.push(file);
        }
        Ok(Self { files, heap })
    }
    fn next(&mut self) -> Result<Option<Record>, QueryError> {
        let Some(Reverse((record, i))) = self.heap.pop() else {
            return Ok(None);
        };
        if let Some(next) = read(&mut self.files[i])? {
            if next < record {
                return Err(invalid());
            }
            self.heap.push(Reverse((next, i)));
        }
        Ok(Some(record))
    }
}
struct Runs {
    dir: SpillTmpDir,
    next: u64,
    levels: Vec<Vec<PathBuf>>,
    chunk: Vec<Record>,
    max: usize,
    written: u64,
}
impl Runs {
    fn writer(&mut self) -> Result<(PathBuf, TrackedSpillWriter), QueryError> {
        let path = self.dir.path().join(format!("ft-{}", self.next));
        self.next += 1;
        let writer = TrackedSpillWriter::create_new(&path, self.dir.charger(), BUFFER)?;
        Ok((path, writer))
    }
    fn flush(&mut self) -> Result<(), QueryError> {
        if self.chunk.is_empty() {
            return Ok(());
        }
        crate::engine::cancel::check_cancelled()?;
        self.chunk.sort_unstable();
        let (mut path, mut writer) = self.writer()?;
        for item in self.chunk.drain(..) {
            write(&mut writer, item)?;
        }
        self.written += writer.finish()?;
        let mut level = 0;
        loop {
            if self.levels.len() == level {
                self.levels.push(Vec::new());
            }
            self.levels[level].push(path);
            if self.levels[level].len() < FAN_IN {
                return Ok(());
            }
            let batch = std::mem::take(&mut self.levels[level]);
            path = self.compact(batch)?;
            level += 1;
        }
    }
    fn compact(&mut self, paths: Vec<PathBuf>) -> Result<PathBuf, QueryError> {
        let (path, mut writer) = self.writer()?;
        let mut merge = Merge::new(&self.dir, &paths)?;
        let mut count = 0usize;
        while let Some(record) = merge.next()? {
            if count & 4095 == 0 {
                crate::engine::cancel::check_cancelled()?;
            }
            write(&mut writer, record)?;
            count += 1;
        }
        self.written += writer.finish()?;
        drop(merge);
        for old in paths {
            remove_spill_file(&old, &self.dir.charger())?;
        }
        Ok(path)
    }
    fn finish(
        mut self,
        plan_key: Option<PlanNodeId>,
        postings: u64,
    ) -> Result<Spilled, QueryError> {
        self.flush()?;
        self.chunk = Vec::new();
        let mut paths = std::mem::take(&mut self.levels)
            .into_iter()
            .flatten()
            .collect::<Vec<_>>();
        while paths.len() > FAN_IN {
            let batch = paths.split_off(paths.len() - FAN_IN);
            paths.push(self.compact(batch)?);
        }
        let merge = Merge::new(&self.dir, &paths)?;
        if let Some(key) = plan_key {
            analyze_stats::add_fulltext_stats(
                key,
                FulltextStats {
                    spill_bytes: self.written,
                    ..Default::default()
                },
            );
        }
        Ok(Spilled {
            merge,
            _dir: self.dir,
            plan_key,
            remaining: postings,
        })
    }
}
pub(super) struct Spilled {
    merge: Merge,
    _dir: SpillTmpDir,
    plan_key: Option<PlanNodeId>,
    remaining: u64,
}
impl Spilled {
    pub(super) fn batch(&mut self, runtime: &mut FtMatchRuntime) -> Result<Vec<RowId>, QueryError> {
        crate::engine::cancel::check_cancelled()?;
        runtime.scores.clear();
        let mut ids = Vec::with_capacity(super::fulltext_stream::FULLTEXT_BATCH_ROWS);
        while ids.len() < super::fulltext_stream::FULLTEXT_BATCH_ROWS {
            let Some((id, mut term, v)) = self.merge.next()? else {
                if self.remaining != 0 {
                    return Err(invalid());
                }
                break;
            };
            self.remaining = self.remaining.checked_sub(1).ok_or_else(invalid)?;
            let mut sum = f64::from_bits(v);
            while self
                .merge
                .heap
                .peek()
                .is_some_and(|Reverse(((next, _, _), _))| *next == id)
            {
                let (_, n, v) = self.merge.next()?.ok_or_else(invalid)?;
                if term >= n {
                    return Err(invalid());
                }
                if n & 4095 == 0 {
                    crate::engine::cancel::check_cancelled()?;
                }
                term = n;
                sum += f64::from_bits(v);
                self.remaining = self.remaining.checked_sub(1).ok_or_else(invalid)?;
            }
            ids.push(id);
            if runtime.need_score {
                runtime.scores.insert(id, sum);
            }
        }
        if let Some(key) = self.plan_key {
            analyze_stats::add_fulltext_stats(
                key,
                FulltextStats {
                    candidates: ids.len() as u64,
                    ..Default::default()
                },
            );
        }
        Ok(ids)
    }
}

// The common path avoids even a second tokenization. Inspect exact counter
// cardinalities only if this table could put pressure on the work area.
#[allow(clippy::too_many_arguments)]
pub(super) fn try_open(
    db: &Arc<Database>,
    txn: TxnView,
    table: &PlanTable,
    logical: &PlanTable,
    index: &IndexSchema,
    query: &str,
    param: Option<usize>,
    fingerprint: u64,
    scoring: bool,
    plan_key: Option<PlanNodeId>,
) -> Result<Option<(Spilled, FtMatchRuntime)>, QueryError> {
    let mut charge = ScopedCharge::new(0);
    let budget = (charge.remaining() / 2).min(64 << 20);
    let per_hit = if scoring { 192 } else { 32 };
    let rows = crate::planner::table_row_estimate(db, logical)? as usize;
    let bound;
    let query = if param.is_some() {
        bound = resolve_fulltext_query(query, param)?;
        bound.as_str()
    } else {
        query
    };
    if rows
        .saturating_mul(per_hit)
        .saturating_mul(query.len().max(1))
        <= budget
        || !db.fulltext_index_covers_snapshot(index, txn)?
    {
        return Ok(None);
    }
    let meta = index.fulltext.as_ref().ok_or_else(invalid)?;
    let tokenizer = fulltext::build_tokenizer_from_meta(meta);
    let mut terms = Vec::new();
    let mut unique = ah_hash_set();
    tokenizer.visit_query_tokens(query, &mut |term, _| {
        if !unique.contains(term.as_ref()) {
            charge.add_non_spillable(256 + 4 * term.len())?;
            unique.insert(term.to_string());
            terms.push(term.into_owned());
        }
        Ok(())
    })?;
    drop(unique);
    if terms.is_empty() || rows.saturating_mul(per_hit).saturating_mul(terms.len()) <= budget {
        return Ok(None);
    }
    let corpus =
        super::super::fulltext_context::corpus_statistics(db, txn, logical, index, &terms)?;
    let hits = terms.iter().fold(0usize, |n, term| {
        n.saturating_add(corpus.frequencies.get(term).copied().unwrap_or_default() as usize)
    });
    if hits.saturating_mul(per_hit) <= budget {
        return Ok(None);
    }
    let avg = corpus.total_tokens as f64 / corpus.documents.max(1) as f64;
    if avg <= 0.0 {
        return Err(invalid());
    }
    let grant = (charge.remaining() / 4).min(MAX_RUN);
    let max = grant / std::mem::size_of::<Record>();
    if max < 16 {
        return Err(crate::engine::executor::mem_budget::allocation_error(
            "FULLTEXT spill work area too small",
        ));
    }
    let mut work = charge.sibling();
    work.add_non_spillable(grant)?;
    charge.add_non_spillable(64 * 1024)?;
    let mut runs = Runs {
        dir: SpillTmpDir::create_kind(db.data_dir(), "sort")?,
        next: 0,
        levels: Vec::new(),
        chunk: Vec::with_capacity(max),
        max,
        written: 0,
    };
    let mut postings = 0u64;
    let mut scoring_terms = 0;
    let params = bm25::global_params();
    for (ordinal, term) in terms.iter().enumerate() {
        let ordinal = u32::try_from(ordinal).map_err(|_| invalid())?;
        let df = corpus.frequencies.get(term).copied().unwrap_or(0);
        if df > corpus.documents {
            return Err(invalid());
        }
        let idf = bm25::idf(corpus.documents as f64, df as f64);
        let start = postings;
        let bounds = fulltext::boolean::posting_bounds(term, true);
        db.visit_visible_fulltext(&table.schema, index, txn, bounds, |key, id| {
            let Some(crate::storage::KeyPart::Bytes(bytes)) = key.0.get(1) else {
                return Err(invalid());
            };
            let score = if scoring {
                let (length, tf) = fulltext::payload::FtPayload::decode_scoring_only(
                    bytes,
                    fulltext::payload::stored_positions(index),
                )?;
                bm25::term_score(idf, tf as f64, length as f64, avg, params)
            } else {
                0.0
            };
            runs.chunk.push((id, ordinal, score.to_bits()));
            postings += 1;
            if runs.chunk.len() >= runs.max {
                runs.flush()?;
            }
            Ok(())
        })?;
        if postings != start && scoring {
            scoring_terms += 1;
        }
    }
    let spilled = runs.finish(plan_key, postings)?;
    let scored_postings = if scoring { postings } else { 0 };
    if let Some(key) = plan_key {
        analyze_stats::add_fulltext_stats(
            key,
            FulltextStats {
                path: "posting_spill",
                statistics: "counters",
                scoring_terms,
                scored_postings,
                reserved_bytes: (charge.charged() + work.charged()) as u64,
                ..Default::default()
            },
        );
    }
    Ok(Some((
        spilled,
        FtMatchRuntime {
            fingerprint,
            restrict: true,
            need_score: scoring,
            candidates: Vec::new(),
            scores: ah_hash_map(),
            source_charge: charge,
            scoring_terms,
            scored_postings,
        },
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::executor::mem_budget::{with_query_budget, MemBudget};

    #[test]
    fn fulltext_spill_multirun_exact_scores_and_early_close_release_quota() {
        let dir = tempfile::tempdir_in(crate::util::file::test_temp_dir()).unwrap();
        let e = crate::engine::StorageQueryEngine::open(dir.path()).unwrap();
        e.execute("CREATE TABLE fto(id INT PRIMARY KEY,b TEXT,FULLTEXT ft(b))")
            .unwrap();
        for start in (0..2400).step_by(200) {
            let data = (start..start + 200)
                .map(|i| {
                    format!(
                        "({i},'alpha beta {}')",
                        if i % 3 == 0 { "alpha delta" } else { "gamma" }
                    )
                })
                .collect::<Vec<_>>()
                .join(",");
            e.execute(&format!("INSERT INTO fto VALUES {data}"))
                .unwrap();
        }
        let db = e.database();
        let schema = db.table("fto").unwrap();
        let mut table = PlanTable::new(schema.id, schema, None);
        table.live_row_delta = db.table_live_row_delta(table.schema.id);
        let index = table
            .schema
            .indexes
            .iter()
            .find(|i| i.is_fulltext())
            .unwrap();
        let txn = db.begin_txn().unwrap();
        let q = "alpha beta gamma delta alpha";
        let oracle = build_fulltext_match_runtime(
            db,
            txn,
            &table,
            &table,
            index,
            crate::parser::FtMode::NaturalLanguage,
            q,
            None,
            &index.columns,
            1,
            true,
            true,
            None,
        )
        .unwrap();
        assert_eq!(oracle.scores.len(), 2400);
        for complete in [false, true] {
            let budget = Arc::new(MemBudget::new(320 * 1024));
            with_query_budget(budget.clone(), || {
                let (mut stream, mut runtime) =
                    try_open(db, txn, &table, &table, index, q, None, 1, true, None)
                        .unwrap()
                        .unwrap();
                assert!(budget.spill_bytes() > 0);
                let mut output = Vec::new();
                loop {
                    let chunk = stream.batch(&mut runtime).unwrap();
                    if chunk.is_empty() {
                        break;
                    }
                    for id in chunk {
                        assert_eq!(runtime.scores[&id].to_bits(), oracle.scores[&id].to_bits());
                        output.push(id);
                    }
                    if !complete {
                        break;
                    }
                }
                if complete {
                    assert_eq!(output, oracle.candidates);
                }
                drop((stream, runtime));
                assert_eq!(budget.used(), 0);
                assert_eq!(budget.spill_bytes(), 0);
            });
        }
        db.rollback_txn(txn.txn_id).unwrap();
    }
}
