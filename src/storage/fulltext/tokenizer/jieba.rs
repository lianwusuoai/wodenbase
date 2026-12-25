//! Versioned Chinese segmentation. Token ordinals are posting offsets only.
//! Phrase matching uses non-overlapping source spans on the visible row.
use super::*;
use crate::engine::cancel::check_cancelled;
use crate::engine::executor::mem_budget::{
    ControlledMemoryCategory, ControlledMemoryCharge, ScopedCharge,
};
use crate::error::catalog::{ER_GET_ERRNO, ER_OUTOFMEMORY};
use crate::storage::fulltext::dictionary::BASE_SHA256;
use crate::storage::JiebaRevision;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

// Bump on any change to dictionary, HMM, token ordering, filtering or segmentation.
pub(crate) const JIEBA_VERSION: u32 = 1;
// Same Search postings as v1, but primary words for natural and plain boolean queries.
pub(crate) const JIEBA_PRIMARY_VERSION: u32 = 2;
// These versions require a validated, content-addressed index dictionary.
pub(crate) const JIEBA_DICTIONARY_VERSION: u32 = 3;
pub(crate) const JIEBA_PRIMARY_DICTIONARY_VERSION: u32 = 4;
const DICT_GZ: &[u8] = include_bytes!("../../../../assets/jieba_dict.txt.gz");
const MAX_RUN: usize = 65_536;
const LOAD_BYTES: usize = 96 << 20;
const RESIDENT_BYTES: usize = 80 << 20;
const SCRATCH_PER_CHAR: usize = 320;

struct Dictionary {
    engine: jieba_rs::Jieba,
    _lease: ControlledMemoryCharge,
}

// Cache only completed immutable instances. Cold builds serialize without
// blocking readers of already hot revisions; eviction never invalidates a cut.
type Cache = VecDeque<(Arc<JiebaRevision>, Arc<Dictionary>)>;
static DICTIONARIES: Mutex<Cache> = Mutex::new(VecDeque::new());

fn cached(rev: &JiebaRevision) -> Option<Arc<Dictionary>> {
    let mut cache = DICTIONARIES.lock().unwrap_or_else(|e| e.into_inner());
    let pos = cache.iter().position(|(r, _)| r.version == rev.version)?;
    let hit = cache.remove(pos)?;
    let dict = hit.1.clone();
    cache.push_back(hit);
    Some(dict)
}

fn jieba_instance(rev: &Arc<JiebaRevision>) -> Result<Arc<Dictionary>, QueryError> {
    static INIT: Mutex<()> = Mutex::new(());
    if let Some(dict) = cached(rev) {
        return Ok(dict);
    }
    let _guard = INIT.lock().unwrap_or_else(|e| e.into_inner());
    check_cancelled()?;
    if let Some(dict) = cached(rev) {
        return Ok(dict);
    }
    let category = ControlledMemoryCategory::SystemMetadata;
    let mut lease = loop {
        if let Some(lease) = ControlledMemoryCharge::try_new_optional(category, LOAD_BYTES) {
            break lease;
        }
        let evicted = {
            let mut cache = DICTIONARIES.lock().unwrap_or_else(|e| e.into_inner());
            let idle = cache.iter().position(|(_, d)| Arc::strong_count(d) == 1);
            idle.and_then(|i| cache.remove(i))
        };
        if evicted.is_none() {
            break ControlledMemoryCharge::try_new(category, LOAD_BYTES)?;
        }
    };
    use sha2::{Digest, Sha256};
    if format!("{:x}", Sha256::digest(DICT_GZ)) != BASE_SHA256 {
        return Err(ER_GET_ERRNO.error("Jieba v1 dictionary fingerprint mismatch"));
    }
    // with_dict stages two boxed strings per entry before building the trie.
    // The pinned dictionary always has exactly three fields. Stream it in file
    // order with explicit frequencies, preserving duplicate-word semantics.
    use std::io::BufRead;
    let mut reader =
        std::io::BufReader::with_capacity(65536, flate2::read::GzDecoder::new(DICT_GZ));
    let mut engine = jieba_rs::Jieba::empty();
    let mut line = String::new();
    let mut count = 0usize;
    loop {
        line.clear();
        if reader.read_line(&mut line).map_err(|e| {
            ER_GET_ERRNO.error(format!("Cannot load embedded Jieba dictionary: {e}"))
        })? == 0
        {
            break;
        }
        if count & 4095 == 0 {
            check_cancelled()?;
        }
        let mut fields = line.split_ascii_whitespace();
        let (Some(word), Some(freq), Some(tag), None) = (
            fields.next(),
            fields.next().and_then(|v| v.parse::<usize>().ok()),
            fields.next(),
            fields.next(),
        ) else {
            return Err(ER_GET_ERRNO.error("Invalid embedded Jieba entry"));
        };
        engine.add_word(word, Some(freq), Some(tag));
        count += 1;
    }
    rev.apply(&mut engine)?;
    check_cancelled()?;
    lease.shrink(LOAD_BYTES - RESIDENT_BYTES);
    let dictionary = Arc::new(Dictionary {
        engine,
        _lease: lease,
    });
    let evicted = {
        let mut cache = DICTIONARIES.lock().unwrap_or_else(|e| e.into_inner());
        cache.push_back((rev.clone(), dictionary.clone()));
        if cache.len() > 3 {
            // Prefer an idle revision over one in use by an online rebuild.
            let victim = cache
                .iter()
                .position(|(_, d)| Arc::strong_count(d) == 1)
                .unwrap_or(0);
            cache.remove(victim)
        } else {
            None
        }
    };
    drop(evicted);
    Ok(dictionary)
}

/// Require both editions to fit before private write capture starts. In
/// particular, the first concurrent INSERT must not build the candidate trie.
pub(crate) fn prepare_jieba_rebuild(
    old: &crate::storage::FulltextMeta,
    new: &crate::storage::FulltextMeta,
) -> Result<impl Send, QueryError> {
    let source = jieba_instance(old.dictionary_revision())?;
    let target = jieba_instance(new.dictionary_revision())?;
    Ok((source, target))
}

// Reserve before growing either accumulator. Retain capacity and its charge
// across runs, releasing both together at the end of this stream.
fn append(buf: &mut String, ch: char, lease: &mut ScopedCharge) -> Result<(), QueryError> {
    let required = buf.len() + ch.len_utf8();
    if required > buf.capacity() {
        let capacity = buf.capacity().saturating_mul(2).max(32).max(required);
        let previous = buf.capacity();
        lease.add_non_spillable(capacity)?;
        buf.try_reserve_exact(capacity - buf.len())
            .map_err(|_| ER_OUTOFMEMORY.error("Jieba input buffer allocation failed"))?;
        lease.release_bytes(previous);
    }
    buf.push(ch);
    Ok(())
}

pub(crate) struct JiebaWord {
    pub key: String,
    pub indexed: bool,
}

// Query words use the primary segmentation. Search-mode subwords are
// alternative paths through a document, never mandatory extra phrase slots.
pub(crate) fn jieba_words(
    tokenizer: &dyn Tokenizer,
    text: &str,
) -> Result<Vec<JiebaWord>, QueryError> {
    let mut words = Vec::new();
    let mut retained = ScopedCharge::tracked();
    let cfg = tokenizer
        .jieba_config()
        .ok_or_else(|| ER_GET_ERRNO.error("Missing Jieba configuration"))?;
    let _ = scan_jieba_spans(
        cfg,
        &mut |sink| sink(text.as_bytes()),
        ScanMode::Primary,
        |word, _, _, _, reason| {
            let key = tokenizer.normalize_word(word);
            retained.add_non_spillable(64 + key.capacity())?;
            words.push(JiebaWord {
                key,
                indexed: reason.is_none(),
            });
            Ok(ControlFlow::Continue(()))
        },
    )?;
    Ok(words)
}

#[derive(Clone, Copy)]
pub(crate) struct JiebaSpan {
    pub start: usize,
    pub end: usize,
    pub group: usize,
    pub indexed: bool,
}

// Compress punctuation gaps only. Every primary word covers its own subwords;
// equal starts are sorted shortest first, and all spans of a group overlap
// its primary word. Filtered words still occupy their original range.
pub(crate) fn visit_jieba_spans(
    tokenizer: &dyn Tokenizer,
    text: &str,
    mut visit: impl FnMut(&str, JiebaSpan) -> Result<ControlFlow<()>, QueryError>,
) -> Result<bool, QueryError> {
    let cfg = tokenizer
        .jieba_config()
        .ok_or_else(|| ER_GET_ERRNO.error("Missing Jieba configuration"))?;
    let (mut through, mut skipped, mut group) = (0, 0, 0);
    let (_, flow) = scan_jieba_spans(
        cfg,
        &mut |sink| sink(text.as_bytes()),
        ScanMode::Raw,
        |word, _, start, end, reason| {
            if start >= through {
                skipped += start - through;
                group += 1;
            }
            through = through.max(end);
            visit(
                &tokenizer.normalize_word(word),
                JiebaSpan {
                    start: start - skipped,
                    end: end - skipped,
                    group,
                    indexed: reason.is_none(),
                },
            )
        },
    )?;
    Ok(flow.is_break())
}

pub(super) struct JiebaTokenizer {
    pub(super) cfg: TokenizerConfig,
}

pub(super) fn scan_jieba_spans(
    cfg: &TokenizerConfig,
    input: &mut ChunkSource<'_>,
    mode: ScanMode,
    mut visit: impl FnMut(
        &str,
        u64,
        usize,
        usize,
        Option<&'static str>,
    ) -> Result<ControlFlow<()>, QueryError>,
) -> Result<(u64, ControlFlow<()>), QueryError> {
    check_cancelled()?;
    let mut buffers = ScopedCharge::tracked();
    // One high-water reservation per stream also covers repeated paragraph cuts.
    let mut scratch = buffers.sibling();
    let mut word = String::new();
    let mut word_len = 0usize;
    let mut word_start = 0usize;
    let mut cjk_run = String::new();
    let mut cjk_start = 0usize;
    let mut at = 0usize;
    let mut extent = 0u64;

    type Visitor<'a> = dyn FnMut(&str, u64, usize, usize, Option<&'static str>) -> Result<ControlFlow<()>, QueryError>
        + 'a;
    let flush_word = |word: &mut String,
                      word_len: &mut usize,
                      word_start: usize,
                      end_at: usize,
                      extent: &mut u64,
                      visit: &mut Visitor<'_>|
     -> Result<ControlFlow<()>, QueryError> {
        if *word_len == 0 {
            return Ok(ControlFlow::Continue(()));
        }
        let pos = next_token_offset(extent)?;
        let reason = if *word_len < cfg.min_token_size {
            Some("short_word")
        } else if *word_len > cfg.max_token_size {
            Some("long_word")
        } else if is_stopword(cfg, word) {
            Some("stopword")
        } else {
            None
        };
        let flow = if !matches!(mode, ScanMode::Index | ScanMode::PrimaryQuery) || reason.is_none()
        {
            visit(word, pos, word_start, end_at, reason)?
        } else {
            ControlFlow::Continue(())
        };
        word.clear();
        *word_len = 0;
        Ok(flow)
    };

    let mut dictionary = None;
    let mut flush_cjk = |cjk_run: &mut String,
                         cjk_start: usize,
                         extent: &mut u64,
                         visit: &mut Visitor<'_>|
     -> Result<ControlFlow<()>, QueryError> {
        if cjk_run.is_empty() {
            return Ok(ControlFlow::Continue(()));
        }
        check_cancelled()?;
        // Search emits at most two subgrams per scalar. Allow vector
        // doubling, route/character/HMM scratch and normalization headroom.
        // The dependency cannot yield mid-cut, hence the independent run cap.
        let required = 1024 + SCRATCH_PER_CHAR * cjk_run.chars().count();
        scratch.add_non_spillable(required.saturating_sub(scratch.charged()))?;
        let dict = match &dictionary {
            Some(dict) => dict,
            None => dictionary.insert(jieba_instance(
                cfg.dictionary
                    .as_ref()
                    .unwrap_or_else(|| JiebaRevision::base()),
            )?),
        };
        let engine = &dict.engine;
        check_cancelled()?;
        let segmentation = if matches!(mode, ScanMode::Primary | ScanMode::PrimaryQuery) {
            jieba_rs::TokenizeMode::Default
        } else {
            jieba_rs::TokenizeMode::Search
        };
        let mut tokens = engine.tokenize(cjk_run, segmentation, true);
        check_cancelled()?;
        if segmentation == jieba_rs::TokenizeMode::Search
            && !tokens.is_sorted_by_key(|t| (t.start, t.end))
        {
            tokens.sort_unstable_by_key(|t| (t.start, t.end));
        }
        check_cancelled()?;
        let mut flow = ControlFlow::Continue(());
        for (i, tok) in tokens.into_iter().enumerate() {
            if i & 1023 == 0 {
                check_cancelled()?;
            }
            let tok_len = tok.end.saturating_sub(tok.start);
            if tok_len == 0 {
                continue;
            }
            // All scalars accepted by cjk() are uncased. This is a slice of
            // the current run, valid until the callback returns.
            let normalized = tok.word;
            let pos = next_token_offset(extent)?;
            let reason = if tok_len > cfg.max_token_size {
                Some("long_word")
            } else if is_stopword(cfg, normalized) {
                Some("stopword")
            } else {
                None
            };
            if !matches!(mode, ScanMode::Index | ScanMode::PrimaryQuery) || reason.is_none() {
                flow = visit(
                    normalized,
                    pos,
                    cjk_start + tok.start,
                    cjk_start + tok.end,
                    reason,
                )?;
                if flow.is_break() {
                    break;
                }
            }
        }
        cjk_run.clear();
        Ok(flow)
    };

    let mut flow = ControlFlow::Continue(());
    visit_utf8_chunks(input, |text| {
        for ch in text.chars() {
            if flow.is_break() {
                break;
            }
            if at & 1023 == 0 {
                check_cancelled()?;
            }
            let is_cjk = ch.is_alphanumeric() && cjk(ch);
            let is_mark = word_len != 0 && unicode_normalization::char::is_combining_mark(ch);
            let is_ordinary = !is_cjk && (ch.is_alphanumeric() || ch == '_' || is_mark);

            if !is_ordinary && word_len != 0 {
                flow = flush_word(
                    &mut word,
                    &mut word_len,
                    word_start,
                    at,
                    &mut extent,
                    &mut visit,
                )?;
                if flow.is_break() {
                    break;
                }
            }
            if !is_cjk && !cjk_run.is_empty() {
                flow = flush_cjk(&mut cjk_run, cjk_start, &mut extent, &mut visit)?;
                if flow.is_break() {
                    break;
                }
            }
            if is_cjk {
                if cjk_run.is_empty() {
                    cjk_start = at;
                }
                if at - cjk_start >= MAX_RUN {
                    return Err(crate::error::catalog::ER_DATA_TOO_LONG
                        .error("Jieba continuous CJK run exceeds 65536 Unicode characters"));
                }
                append(&mut cjk_run, ch, &mut buffers)?;
            } else if is_ordinary {
                if word_len == 0 {
                    word_start = at;
                }
                if cfg.preserve_case {
                    word_len += 1;
                    if matches!(mode, ScanMode::Raw | ScanMode::Primary)
                        || word_len <= cfg.max_token_size
                    {
                        append(&mut word, ch, &mut buffers)?;
                    }
                } else {
                    for unit in ch.to_lowercase() {
                        word_len += 1;
                        if matches!(mode, ScanMode::Raw | ScanMode::Primary)
                            || word_len <= cfg.max_token_size
                        {
                            append(&mut word, unit, &mut buffers)?;
                        }
                    }
                }
            }
            at += 1;
        }
        Ok(())
    })?;
    if flow.is_continue() && word_len != 0 {
        flow = flush_word(
            &mut word,
            &mut word_len,
            word_start,
            at,
            &mut extent,
            &mut visit,
        )?;
    }
    if flow.is_continue() && !cjk_run.is_empty() {
        flow = flush_cjk(&mut cjk_run, cjk_start, &mut extent, &mut visit)?;
    }
    Ok((extent, flow))
}

impl Tokenizer for JiebaTokenizer {
    fn jieba_config(&self) -> Option<&TokenizerConfig> {
        Some(&self.cfg)
    }
    fn parser_name(&self) -> &'static str {
        "jieba"
    }
    fn normalize_word(&self, word: &str) -> String {
        if self.cfg.preserve_case {
            word.to_owned()
        } else {
            word.chars().flat_map(char::to_lowercase).collect()
        }
    }
    fn visit_raw_tokens(
        &self,
        text: &str,
        visit: &mut dyn FnMut(&str) -> ControlFlow<()>,
    ) -> Result<ControlFlow<()>, QueryError> {
        scan_jieba_spans(
            &self.cfg,
            &mut |sink| sink(text.as_bytes()),
            ScanMode::Raw,
            |word, _, _, _, _| Ok(visit(word)),
        )
        .map(|(_, flow)| flow)
    }
    fn visit_positioned_tokens<'a>(
        &self,
        text: &'a str,
        visit: &mut dyn FnMut(std::borrow::Cow<'a, str>, u64) -> Result<(), QueryError>,
    ) -> Result<u64, QueryError> {
        self.visit_indexed_chunks(&mut |sink| sink(text.as_bytes()), &mut |word, pos| {
            visit(std::borrow::Cow::Owned(word.to_owned()), pos)
        })
    }
    fn visit_indexed_chunks(
        &self,
        input: &mut ChunkSource<'_>,
        visit: &mut TermVisitor<'_>,
    ) -> Result<u64, QueryError> {
        Ok(
            scan_jieba_spans(&self.cfg, input, ScanMode::Index, |word, pos, _, _, _| {
                visit(word, pos)?;
                Ok(ControlFlow::Continue(()))
            })?
            .0,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::executor::mem_budget::{with_query_budget, MemBudget};
    use std::sync::Arc;

    #[test]
    fn jieba_cjk_scratch_is_admitted_before_cut_and_released() {
        let tokenizer = build_tokenizer("jieba", None);
        let sample = "中华人民共和国".repeat(512);
        let small = Arc::new(MemBudget::new(64 << 10));
        let mut emitted = 0;
        let err = with_query_budget(small.clone(), || {
            tokenizer.visit_indexed_chunks(
                &mut |push| sample.as_bytes().chunks(137).try_for_each(push),
                &mut |_, _| {
                    emitted += 1;
                    Ok(())
                },
            )
        })
        .unwrap_err();
        assert_eq!(err.code(), 1037);
        assert_eq!(emitted, 0);
        assert_eq!(small.used(), 0);
        let admitted = Arc::new(MemBudget::new(2 << 20));
        with_query_budget(admitted.clone(), || {
            let _ = tokenizer
                .visit_raw_tokens(&sample, &mut |_| ControlFlow::Break(()))
                .unwrap();
        });
        assert!(admitted.peak_used() >= sample.chars().count() * 320);
        assert_eq!(admitted.used(), 0);
    }

    #[test]
    fn jieba_run_limit_respects_unicode_and_chunk_boundaries() {
        let tokenizer = build_tokenizer("jieba", None);
        let run = "中".repeat(MAX_RUN);
        let mut total = 0;
        tokenizer
            .visit_indexed_chunks(
                &mut |push| {
                    run.as_bytes().chunks(8192).try_for_each(&mut *push)?;
                    push("，中".as_bytes())
                },
                &mut |_, _| {
                    total += 1;
                    Ok(())
                },
            )
            .unwrap();
        assert!(total > 1);
        let err = tokenizer
            .visit_indexed_chunks(
                &mut |push| {
                    push(run.as_bytes())?;
                    push("中".as_bytes())
                },
                &mut |_, _| panic!("oversized run must fail before emission"),
            )
            .unwrap_err();
        assert_eq!(err.code(), 1406);
        assert_eq!(
            tokenizer.raw_tokens(&(run + "中")).unwrap_err().code(),
            1406
        );
    }

    #[test]
    fn jieba_cancel_while_accumulating_or_emitting() {
        let tokenizer = build_tokenizer("jieba", None);
        for during_emission in [false, true] {
            let cancellation = crate::engine::cancel::CancellationSnapshot::capture().fork_local();
            let _scope = cancellation.enter();
            let data = "中华人民共和国".repeat(1024);
            let mut seen = 0;
            let err = tokenizer
                .visit_indexed_chunks(
                    &mut |push| {
                        push(data.as_bytes())?;
                        if !during_emission {
                            cancellation.cancel_local();
                        }
                        push(data.as_bytes())
                    },
                    &mut |_, _| {
                        seen += 1;
                        cancellation.cancel_local();
                        Ok(())
                    },
                )
                .unwrap_err();
            assert_eq!(err.code(), 1317);
            assert_eq!(seen, if during_emission { 1024 } else { 0 });
        }
    }
}

#[cfg(test)]
mod compatibility {
    use super::*;

    #[test]
    fn jieba_streamed_dictionary_matches_v1_loader() {
        use std::io::{BufRead, BufReader};
        let open = || BufReader::new(flate2::read::GzDecoder::new(DICT_GZ));
        let old = jieba_rs::Jieba::with_dict(&mut open()).unwrap();
        let new = jieba_instance(JiebaRevision::base()).unwrap();
        // Compare word boundaries, subgrams and byte/scalar offsets, including
        // combinations not separated by dictionary entry boundaries.
        let mut samples = vec![
            "伺服电机驱动轴".to_owned(),
            "中华人民共和国北京大学".to_owned(),
            "南京市长江大桥".to_owned(),
            "龘龖𠀀かな한글".to_owned(),
        ];
        let mut combined = String::new();
        for line in open().lines().step_by(137) {
            let line = line.unwrap();
            combined.push_str(line.split_whitespace().next().unwrap());
            if combined.len() >= 96 {
                samples.push(std::mem::take(&mut combined));
            }
        }
        samples.push(combined);
        for sample in samples {
            for mode in [
                jieba_rs::TokenizeMode::Default,
                jieba_rs::TokenizeMode::Search,
            ] {
                assert_eq!(
                    old.tokenize(&sample, mode, true),
                    new.engine.tokenize(&sample, mode, true),
                    "{sample}"
                );
            }
        }
    }

    #[test]
    fn jieba_primary_query_preserves_filtered_gaps_and_index_subwords() {
        let mut meta = crate::storage::FulltextMeta {
            parser: "jieba".into(),
            tokenizer_version: Some(JIEBA_PRIMARY_VERSION),
            max_token_size: Some(4),
            ..Default::default()
        };
        let t = build_tokenizer_from_meta(&meta);
        assert_eq!(
            t.query_tokens("北京大学 the ABCDEF B123 粤").unwrap(),
            ["北京大学", "b123", "粤"]
        );
        assert_eq!(
            t.tokenize("北京大学").unwrap(),
            ["北京", "北京大学", "大学"]
        );
        let mut slots = Vec::new();
        t.visit_query_tokens("北京大学 the ABCDEF B123 粤", &mut |_, pos| {
            slots.push(pos);
            Ok(())
        })
        .unwrap();
        assert_eq!(slots, [0, 3, 4]);
        meta.max_token_size = Some(3);
        let t = build_tokenizer_from_meta(&meta);
        assert!(t.query_tokens("北京大学").unwrap().is_empty());
        assert_eq!(t.tokenize("北京大学").unwrap(), ["北京", "大学"]);
        assert_eq!(
            t.query_tokens(&"中".repeat(MAX_RUN + 1))
                .unwrap_err()
                .code(),
            1406
        );
    }
}
