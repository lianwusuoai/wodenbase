//! Versioned Chinese segmentation. Token ordinals are posting offsets only.
//! Phrase matching uses non-overlapping source spans on the visible row.
use super::*;
use crate::engine::cancel::check_cancelled;
use crate::engine::executor::mem_budget::{
    ControlledMemoryCategory, ControlledMemoryCharge, ScopedCharge,
};
use crate::error::catalog::{ER_GET_ERRNO, ER_OUTOFMEMORY};

// Bump on any change to dictionary, HMM, token ordering, filtering or segmentation.
pub(crate) const JIEBA_VERSION: u32 = 1;
const DICT_GZ: &[u8] = include_bytes!("../../../../assets/jieba_dict.txt.gz");
const DICT_SHA256: &str = "94f0781f24cee3b85cb256684c29654991e0a822db128dcf9dade2b7c3c8606a";
const MAX_RUN: usize = 65_536;
const LOAD_BYTES: usize = 128 << 20;
const RESIDENT_BYTES: usize = 80 << 20;
const SCRATCH_PER_CHAR: usize = 320;

struct Dictionary {
    engine: jieba_rs::Jieba,
    _lease: ControlledMemoryCharge,
}

fn jieba_instance() -> Result<&'static jieba_rs::Jieba, QueryError> {
    static DICT: OnceLock<Dictionary> = OnceLock::new();
    static INIT: std::sync::Mutex<()> = std::sync::Mutex::new(());
    if let Some(dict) = DICT.get() {
        return Ok(&dict.engine);
    }
    // Serialize cold starts. A failed reservation must not poison future queries.
    let _guard = INIT.lock().unwrap_or_else(|e| e.into_inner());
    check_cancelled()?;
    if let Some(dict) = DICT.get() {
        return Ok(&dict.engine);
    }
    // Loading builds a dynamic trie and a temporary list of parsed entries.
    let mut lease =
        ControlledMemoryCharge::try_new(ControlledMemoryCategory::SystemMetadata, LOAD_BYTES)?;
    use sha2::{Digest, Sha256};
    if format!("{:x}", Sha256::digest(DICT_GZ)) != DICT_SHA256 {
        return Err(ER_GET_ERRNO.error("Jieba v1 dictionary fingerprint mismatch"));
    }
    let mut reader = std::io::BufReader::new(flate2::read::GzDecoder::new(DICT_GZ));
    let engine = jieba_rs::Jieba::with_dict(&mut reader)
        .map_err(|e| ER_GET_ERRNO.error(format!("Cannot load embedded Jieba dictionary: {e}")))?;
    lease.shrink(LOAD_BYTES - RESIDENT_BYTES);
    Ok(&DICT
        .get_or_init(|| Dictionary {
            engine,
            _lease: lease,
        })
        .engine)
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
        let flow = if mode != ScanMode::Index || reason.is_none() {
            visit(word, pos, word_start, end_at, reason)?
        } else {
            ControlFlow::Continue(())
        };
        word.clear();
        *word_len = 0;
        Ok(flow)
    };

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
        let engine = jieba_instance()?;
        check_cancelled()?;
        let segmentation = if mode == ScanMode::Primary {
            jieba_rs::TokenizeMode::Default
        } else {
            jieba_rs::TokenizeMode::Search
        };
        let mut tokens = engine.tokenize(cjk_run, segmentation, true);
        check_cancelled()?;
        tokens.sort_unstable_by_key(|t| (t.start, t.end));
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
            let normalized: std::borrow::Cow<'_, str> = if cfg.preserve_case {
                std::borrow::Cow::Borrowed(tok.word)
            } else {
                std::borrow::Cow::Owned(tok.word.chars().flat_map(char::to_lowercase).collect())
            };
            let pos = next_token_offset(extent)?;
            let reason = if tok_len > cfg.max_token_size {
                Some("long_word")
            } else if is_stopword(cfg, &normalized) {
                Some("stopword")
            } else {
                None
            };
            if mode != ScanMode::Index || reason.is_none() {
                flow = visit(
                    &normalized,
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
