//! Full-text index tokenizer.
//!
//! The inverted index reuses the B-tree: the tokenizer splits a row of text into tokens, each encoded
//! into an index key (`KeyPart::String(token)`) that with the row's row_id forms an inverted item.
//! **The indexing side and the query side must use the same tokenizer and the same normalization
//! rules**, otherwise matches are missed (false negatives). Normalization follows the persisted column collation.
//!
//! Default words, ngrams, mixed-script windows and Jieba dictionary segmentation
//! share the same fallible streaming interface for DDL, DML and queries.

mod jieba;
pub(crate) use jieba::{
    jieba_words, prepare_jieba_rebuild, visit_jieba_spans, JiebaSpan, JIEBA_DICTIONARY_VERSION,
    JIEBA_PRIMARY_DICTIONARY_VERSION, JIEBA_PRIMARY_VERSION, JIEBA_VERSION,
};
use jieba::{scan_jieba_spans, JiebaTokenizer};

use crate::util::env::process_bool as parse_env_bool;
use std::collections::HashSet;
use std::ops::ControlFlow;
use std::sync::OnceLock;

/// MySQL InnoDB's default English stopword list (`information_schema.INNODB_FT_DEFAULT_STOPWORD`).
const DEFAULT_STOPWORDS: &[&str] = &[
    "a", "about", "an", "are", "as", "at", "be", "by", "com", "de", "en", "for", "from", "how",
    "i", "in", "is", "it", "la", "of", "on", "or", "that", "the", "this", "to", "was", "what",
    "when", "where", "who", "will", "with", "und", "www",
];

/// The built-in English stopword list, exposed for
/// `information_schema.innodb_ft_default_stopword`.
pub(crate) fn default_stopwords() -> &'static [&'static str] {
    DEFAULT_STOPWORDS
}

fn stopword_set() -> &'static HashSet<&'static str> {
    static SET: OnceLock<HashSet<&'static str>> = OnceLock::new();
    SET.get_or_init(|| DEFAULT_STOPWORDS.iter().copied().collect())
}

/// Tokenizer configuration. Global defaults come from the `WB_FT_*` environment variables (process-level, cached on first access);
/// some fields (e.g. `ngram_size`) can be overridden per index by index metadata.
#[derive(Debug, Clone)]
pub struct TokenizerConfig {
    /// Minimum token length (in characters) kept by the default tokenizer. MySQL `innodb_ft_min_token_size`.
    pub min_token_size: usize,
    /// Maximum token length kept by the default tokenizer. MySQL `innodb_ft_max_token_size`.
    pub max_token_size: usize,
    /// Window size of the ngram tokenizer. MySQL `ngram_token_size`.
    pub ngram_size: usize,
    /// Whether default stopword filtering is enabled.
    pub use_stopwords: bool,
    pub preserve_case: bool,
    stopword_weights: Option<(u16, std::sync::Arc<HashSet<Vec<u8>>>)>,
    custom_stopwords: bool,
    primary_query: bool,
    dictionary: Option<std::sync::Arc<crate::storage::JiebaRevision>>,
}

impl TokenizerConfig {
    /// Read a configuration from the `WB_FT_*` environment variables (bypassing the global cache, for easy test overrides).
    pub fn from_env() -> Self {
        TokenizerConfig {
            min_token_size: parse_env_usize("WB_FT_MIN_TOKEN_SIZE", 3).max(1),
            max_token_size: parse_env_usize("WB_FT_MAX_TOKEN_SIZE", 84).max(1),
            ngram_size: parse_env_usize("WB_FT_NGRAM_SIZE", 2).max(1),
            use_stopwords: parse_env_bool("WB_FT_STOPWORDS", true),
            preserve_case: false,
            stopword_weights: None,
            custom_stopwords: false,
            primary_query: false,
            dictionary: None,
        }
    }
}

/// Process-level global default configuration (`WB_FT_*`, cached on first access).
pub fn global_config() -> &'static TokenizerConfig {
    static CFG: OnceLock<TokenizerConfig> = OnceLock::new();
    CFG.get_or_init(TokenizerConfig::from_env)
}

/// Validate the persisted widths before opening any database, including
/// embedded engines that bypass the server configuration parser.
pub(crate) fn validate_defaults() -> Result<(), QueryError> {
    let get = |key: &str, default: u32| match std::env::var(key) {
        Err(std::env::VarError::NotPresent) => Ok(default),
        raw => raw
            .ok()
            .and_then(|s| s.trim().parse::<u32>().ok())
            .filter(|n| *n > 0)
            .ok_or_else(|| {
                crate::error::catalog::ER_WRONG_VALUE_FOR_VAR
                    .error(format!("{key} must be an integer in 1..=4294967295"))
            }),
    };
    let min = get("WB_FT_MIN_TOKEN_SIZE", 3)?;
    let max = get("WB_FT_MAX_TOKEN_SIZE", 84)?;
    get("WB_FT_NGRAM_SIZE", 2)?;
    get("WB_FT_POSITION_GAP", 100)?;
    if min > max {
        return Err(crate::error::catalog::ER_WRONG_VALUE_FOR_VAR
            .error("WB_FT_MIN_TOKEN_SIZE must not exceed WB_FT_MAX_TOKEN_SIZE"));
    }
    Ok(())
}

fn parse_env_usize(key: &str, default: usize) -> usize {
    std::env::var(key)
        .ok()
        .and_then(|v| v.trim().parse::<u32>().ok().map(|n| n as usize))
        .unwrap_or(default)
}

/// Full-text tokenizer. `tokenize` returns a **normalized (lowercased) and filtered** token sequence,
/// **preserving duplicates and order**: duplicates feed document-length / term-frequency statistics; the indexing side deduplicates before writing inverted items.
pub trait Tokenizer: Send + Sync {
    /// Fixed character width of an ngram index, when applicable.
    fn ngram_size(&self) -> Option<usize> {
        None
    }
    /// Normalize an unfiltered prefix without applying token-size limits.
    fn normalize_word(&self, word: &str) -> String {
        word.chars().flat_map(char::to_lowercase).collect()
    }
    fn jieba_config(&self) -> Option<&TokenizerConfig> {
        None
    }

    /// A range on the first level supplies candidates. Multi-level
    /// collations must also check every remaining level before scoring.
    fn prefix_levels<'a>(&self, key: &'a str) -> [&'a str; 3] {
        [key, "", ""]
    }
    fn matches_prefix(&self, token: &str, prefix: &str) -> bool {
        self.prefix_levels(token)
            .into_iter()
            .zip(self.prefix_levels(prefix))
            .all(|(value, part)| value.starts_with(part))
    }

    /// Query terms may be a subset of the indexed Search terms. All document
    /// paths (including DML, statistics and feedback) use the original stream.
    fn visit_query_tokens<'a>(
        &self,
        text: &'a str,
        visit: &mut dyn FnMut(std::borrow::Cow<'a, str>, u64) -> Result<(), QueryError>,
    ) -> Result<u64, QueryError> {
        let Some(cfg) = self.jieba_config().filter(|cfg| cfg.primary_query) else {
            return self.visit_positioned_tokens(text, visit);
        };
        Ok(scan_jieba_spans(
            cfg,
            &mut |sink| sink(text.as_bytes()),
            ScanMode::PrimaryQuery,
            |word, pos, _, _, _| {
                visit(std::borrow::Cow::Owned(self.normalize_word(word)), pos)?;
                Ok(ControlFlow::Continue(()))
            },
        )?
        .0)
    }

    fn query_tokens(&self, text: &str) -> Result<Vec<String>, QueryError> {
        self.collect_tokens(text, true)
    }
    fn tokenize(&self, text: &str) -> Result<Vec<String>, QueryError> {
        self.collect_tokens(text, false)
    }
    fn collect_tokens(&self, text: &str, query: bool) -> Result<Vec<String>, QueryError> {
        let mut tokens = Vec::new();
        let mut retained = self
            .jieba_config()
            .map(|_| crate::engine::executor::mem_budget::ScopedCharge::tracked());
        let mut collect = |term: std::borrow::Cow<'_, str>, _| {
            if let Some(charge) = &mut retained {
                charge.add_non_spillable(48 + term.len())?;
            }
            tokens.push(term.into_owned());
            Ok(())
        };
        if query {
            self.visit_query_tokens(text, &mut collect)?;
        } else {
            self.visit_positioned_tokens(text, &mut collect)?;
        }
        Ok(tokens)
    }
    /// Unfiltered words for exact phrase verification.
    fn raw_tokens(&self, text: &str) -> Result<Vec<String>, QueryError> {
        let mut tokens = Vec::new();
        let _ = self.visit_raw_tokens(text, &mut |token| {
            tokens.push(token.to_owned());
            ControlFlow::Continue(())
        })?;
        Ok(tokens)
    }
    fn visit_raw_tokens(
        &self,
        text: &str,
        visit: &mut dyn FnMut(&str) -> ControlFlow<()>,
    ) -> Result<ControlFlow<()>, QueryError>;

    /// Offsets include filtered words, preserving gaps between indexed terms.
    fn positioned_tokens(&self, text: &str) -> Result<(Vec<(String, u64)>, u64), QueryError> {
        let mut tokens = Vec::new();
        let extent = self.visit_positioned_tokens(text, &mut |term, pos| {
            tokens.push((term.into_owned(), pos));
            Ok(())
        })?;
        Ok((tokens, extent))
    }
    fn visit_positioned_tokens<'a>(
        &self,
        text: &'a str,
        visit: &mut dyn FnMut(std::borrow::Cow<'a, str>, u64) -> Result<(), QueryError>,
    ) -> Result<u64, QueryError>;
    fn visit_indexed_chunks(
        &self,
        input: &mut ChunkSource<'_>,
        visit: &mut TermVisitor<'_>,
    ) -> Result<u64, crate::types::QueryError>;
    /// MySQL `WITH PARSER` name: `""` for the default tokenizer (not displayed), `"ngram"` for ngram.
    /// SHOW CREATE TABLE / catalog use the persisted `FulltextMeta.parser` (no tokenizer rebuild
    /// needed), so this method currently serves only tokenizer self-description and tests.
    #[allow(dead_code)]
    fn parser_name(&self) -> &'static str;
}

type QueryError = crate::types::QueryError;
type ByteVisitor<'a> = dyn FnMut(&[u8]) -> Result<(), QueryError> + 'a;
pub(crate) type ChunkSource<'a> = dyn FnMut(&mut ByteVisitor<'_>) -> Result<(), QueryError> + 'a;
type TermVisitor<'a> = dyn FnMut(&str, u64) -> Result<(), QueryError> + 'a;

/// Feed UTF-8 into a tokenizer without copying complete input chunks. At
/// most three trailing bytes can remain between calls.
fn visit_utf8_chunks(
    input: &mut ChunkSource<'_>,
    mut visit: impl FnMut(&str) -> Result<(), QueryError>,
) -> Result<(), QueryError> {
    let invalid = || crate::error::catalog::ER_GET_ERRNO.error("invalid UTF-8 in FULLTEXT input");
    let mut tail = [0; 4];
    let mut tail_len = 0;
    input(&mut |mut bytes| {
        while tail_len != 0 && !bytes.is_empty() {
            tail[tail_len] = bytes[0];
            tail_len += 1;
            bytes = &bytes[1..];
            match std::str::from_utf8(&tail[..tail_len]) {
                Ok(text) => {
                    visit(text)?;
                    tail_len = 0;
                }
                Err(err) if err.error_len().is_none() && tail_len < tail.len() => {}
                Err(_) => return Err(invalid()),
            }
        }
        match std::str::from_utf8(bytes) {
            Ok(text) => visit(text),
            Err(err) if err.error_len().is_none() => {
                let (head, rest) = bytes.split_at(err.valid_up_to());
                visit(std::str::from_utf8(head).expect("validated UTF-8 prefix"))?;
                tail[..rest.len()].copy_from_slice(rest);
                tail_len = rest.len();
                Ok(())
            }
            Err(_) => Err(invalid()),
        }
    })?;
    if tail_len != 0 {
        return Err(invalid());
    }
    Ok(())
}

fn next_token_offset(offset: &mut u64) -> Result<u64, QueryError> {
    let current = *offset;
    *offset = current.checked_add(1).ok_or_else(|| {
        crate::error::catalog::ER_DATA_OUT_OF_RANGE.error("FULLTEXT token offset exceeds u64")
    })?;
    Ok(current)
}

/// Build a tokenizer from `parser_name` and an optional per-index `ngram_size`. `""` / unknown names → default tokenizer.
///
/// Only `ngram_size` supports per-index override; the rest use global defaults — **test use only**.
/// Production code must always go through [`build_tokenizer_from_meta`](build_tokenizer_from_meta): it
/// overrides ngram_size / min / max / stopwords from the index meta in one shot, preventing
/// build/query tokenization rules from diverging after an env change across restarts, which would silently cause false negatives.
#[cfg(test)]
pub fn build_tokenizer(parser_name: &str, ngram_size: Option<usize>) -> Box<dyn Tokenizer> {
    let cfg = global_config().clone();
    match parser_name {
        "jieba" => Box::new(JiebaTokenizer { cfg }),
        "mixed" => {
            let n = ngram_size.unwrap_or(cfg.ngram_size).max(1);
            Box::new(MixedTokenizer {
                cfg: TokenizerConfig {
                    ngram_size: n,
                    ..cfg
                },
            })
        }
        "ngram" => {
            let n = ngram_size.unwrap_or(cfg.ngram_size).max(1);
            Box::new(NgramTokenizer { n, cfg })
        }
        _ => Box::new(DefaultTokenizer { cfg }),
    }
}

/// Build a tokenizer from the index's persisted `FulltextMeta`. Any field that is `None` falls back
/// to the global `WB_FT_*` defaults (legacy-index compatibility); otherwise the value snapshotted
/// at DDL time in the meta is used. This is the entry the query and DML maintenance paths **must** go through — one shared set of rules keeps inverted items byte-identical.
pub fn build_tokenizer_from_meta(
    meta: &crate::storage::schema::FulltextMeta,
) -> Box<dyn Tokenizer> {
    let cfg = config_for_meta(meta);
    let tokenizer: Box<dyn Tokenizer> = match meta.parser.as_str() {
        "jieba" => Box::new(JiebaTokenizer { cfg }),
        "mixed" => Box::new(MixedTokenizer { cfg }),
        "ngram" => Box::new(NgramTokenizer {
            n: cfg.ngram_size,
            cfg,
        }),
        _ => Box::new(DefaultTokenizer { cfg }),
    };
    match meta.collation_id {
        Some(collation_id) => Box::new(CollatedTokenizer {
            tokenizer,
            collation_id,
            ascii: ascii_weight_alphabet(collation_id),
        }),
        None => tokenizer,
    }
}

fn config_for_meta(meta: &crate::storage::schema::FulltextMeta) -> TokenizerConfig {
    let global = global_config();
    TokenizerConfig {
        min_token_size: meta
            .min_token_size
            .map(|n| (n as usize).max(1))
            .unwrap_or(global.min_token_size),
        max_token_size: meta
            .max_token_size
            .map(|n| (n as usize).max(1))
            .unwrap_or(global.max_token_size),
        ngram_size: meta
            .ngram_size
            .map(|n| (n as usize).max(1))
            .unwrap_or(global.ngram_size),
        use_stopwords: meta.use_stopwords.unwrap_or(global.use_stopwords),
        custom_stopwords: meta.stopword_list.is_some(),
        primary_query: meta.jieba_query_mode() == Some("primary"),
        dictionary: meta.jieba_dictionary.as_ref().map(|d| d.current.clone()),
        stopword_weights: meta.collation_id.and_then(|id| {
            if let Some(words) = &meta.stopword_list {
                let weights = words
                    .iter()
                    .map(|term| {
                        let mut key = Vec::new();
                        crate::charset::collation_search_key_by_id_into(id, term, &mut key);
                        key
                    })
                    .collect();
                Some((id, std::sync::Arc::new(weights)))
            } else if crate::charset::resolve_collation_id(id).is_some_and(|c| !c.binary) {
                Some((id, ascii_weight_alphabet(id).stopwords.clone()))
            } else {
                None
            }
        }),
        preserve_case: meta
            .collation_id
            .and_then(crate::charset::resolve_collation_id)
            .is_some_and(|collation| collation.case_sensitive || collation.binary),
    }
}

/// Fill unset tokenizer and posting-format settings at DDL time. Persisting
/// both keeps query tokenization and exact DML key reconstruction stable when
/// process defaults change. Explicit index settings and `parser` are preserved.
pub fn snapshot_tokenizer_config_into(meta: &mut crate::storage::schema::FulltextMeta) {
    let g = global_config();
    if meta.parser == "jieba" && meta.tokenizer_version.is_none() {
        meta.tokenizer_version = Some(JIEBA_VERSION);
    }
    if meta.ngram_size.is_none() {
        meta.ngram_size = Some(u32::try_from(g.ngram_size).expect("validated FULLTEXT size"));
    }
    if meta.min_token_size.is_none() {
        meta.min_token_size =
            Some(u32::try_from(g.min_token_size).expect("validated FULLTEXT size"));
    }
    if meta.max_token_size.is_none() {
        meta.max_token_size =
            Some(u32::try_from(g.max_token_size).expect("validated FULLTEXT size"));
    }
    if meta.use_stopwords.is_none() {
        meta.use_stopwords = Some(g.use_stopwords);
    }
    let payload = super::payload::config();
    if meta.positions.is_none() {
        meta.positions = Some(payload.positions);
    }
    if meta.position_gap.is_none() {
        meta.position_gap = Some(payload.position_gap);
    }
}

pub(crate) fn valid_stopword_list(words: &[String]) -> bool {
    !words.is_empty()
        && words.len() <= 128
        && words.windows(2).all(|pair| pair[0] < pair[1])
        && words
            .iter()
            .all(|word| !word.is_empty() && word.chars().all(|c| c.is_alphanumeric() || c == '_'))
        && words.iter().map(String::len).sum::<usize>() + words.len() - 1 <= 2048
}

fn is_stopword(cfg: &TokenizerConfig, token: &str) -> bool {
    if !cfg.use_stopwords {
        return false;
    }
    // ASCII words are already case-folded where the collation requires it.
    if cfg.custom_stopwords || !token.is_ascii() {
        if let Some((id, weights)) = &cfg.stopword_weights {
            let mut key = Vec::new();
            crate::charset::collation_search_key_by_id_into(*id, token, &mut key);
            return weights.contains(&key);
        }
    }
    stopword_set().contains(token)
}

fn default_word_character(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_' || unicode_normalization::char::is_combining_mark(ch)
}

fn default_words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|ch: char| !default_word_character(ch))
        .map(|word| word.trim_start_matches(unicode_normalization::char::is_combining_mark))
        .filter(|word| !word.is_empty())
}

/// Default (whitespace/punctuation) tokenizer.
pub struct DefaultTokenizer {
    cfg: TokenizerConfig,
}

impl Tokenizer for DefaultTokenizer {
    fn visit_indexed_chunks(
        &self,
        input: &mut ChunkSource<'_>,
        visit: &mut TermVisitor<'_>,
    ) -> Result<u64, QueryError> {
        let mut word = String::new();
        let mut chars = 0;
        let mut overlong = false;
        let mut extent = 0;
        let mut flush = |word: &mut String, chars: &mut usize, overlong: &mut bool| {
            if *chars != 0 || *overlong {
                let offset = next_token_offset(&mut extent)?;
                if !*overlong && *chars >= self.cfg.min_token_size && !is_stopword(&self.cfg, word)
                {
                    visit(word, offset)?;
                }
            }
            word.clear();
            *chars = 0;
            *overlong = false;
            Ok::<_, QueryError>(())
        };
        visit_utf8_chunks(input, |text| {
            for ch in text.chars() {
                if default_word_character(ch)
                    && (chars != 0 || !unicode_normalization::char::is_combining_mark(ch))
                {
                    let mut push = |ch| {
                        if chars == self.cfg.max_token_size {
                            overlong = true;
                        } else if !overlong {
                            chars += 1;
                            word.push(ch);
                        }
                    };
                    if self.cfg.preserve_case {
                        push(ch);
                    } else {
                        for lower in ch.to_lowercase() {
                            push(lower);
                        }
                    }
                } else {
                    flush(&mut word, &mut chars, &mut overlong)?;
                }
            }
            Ok(())
        })?;
        flush(&mut word, &mut chars, &mut overlong)?;
        Ok(extent)
    }
    fn normalize_word(&self, word: &str) -> String {
        if self.cfg.preserve_case {
            word.to_string()
        } else {
            word.chars().flat_map(char::to_lowercase).collect()
        }
    }

    fn visit_raw_tokens(
        &self,
        text: &str,
        visit: &mut dyn FnMut(&str) -> ControlFlow<()>,
    ) -> Result<ControlFlow<()>, QueryError> {
        for word in default_words(text) {
            let flow = if self.cfg.preserve_case {
                visit(word)
            } else {
                visit(&self.normalize_word(word))
            };
            if flow.is_break() {
                return Ok(flow);
            }
        }
        Ok(ControlFlow::Continue(()))
    }

    fn visit_positioned_tokens<'a>(
        &self,
        text: &'a str,
        visit: &mut dyn FnMut(std::borrow::Cow<'a, str>, u64) -> Result<(), QueryError>,
    ) -> Result<u64, QueryError> {
        use std::borrow::Cow;
        let mut extent = 0;
        for word in default_words(text) {
            let position = extent;
            extent += 1;
            let token = if word.is_ascii() {
                if word.len() < self.cfg.min_token_size || word.len() > self.cfg.max_token_size {
                    continue;
                }
                if !self.cfg.preserve_case && word.bytes().any(|b| b.is_ascii_uppercase()) {
                    Cow::Owned(word.to_ascii_lowercase())
                } else {
                    Cow::Borrowed(word)
                }
            } else {
                // Lowercasing can expand a character, but never removes one.
                // Drop an overlong word before allocating its normalized form.
                if word
                    .chars()
                    .take(self.cfg.max_token_size.saturating_add(1))
                    .count()
                    > self.cfg.max_token_size
                {
                    continue;
                }
                if self.cfg.preserve_case {
                    Cow::Borrowed(word)
                } else {
                    Cow::Owned(word.chars().flat_map(char::to_lowercase).collect())
                }
            };
            let len = if token.is_ascii() {
                token.len()
            } else {
                token.chars().count()
            };
            if len >= self.cfg.min_token_size
                && len <= self.cfg.max_token_size
                && !is_stopword(&self.cfg, &token)
            {
                visit(token, position)?;
            }
        }
        Ok(extent)
    }

    fn parser_name(&self) -> &'static str {
        ""
    }
}

/// Keep ordinary ASCII terms readable and compact while encoding other
/// comparison weights injectively. Prefixes end at complete weight units.
struct AsciiWeightAlphabet {
    stopwords: std::sync::Arc<HashSet<Vec<u8>>>,
    single: [Option<char>; 256],
    pairs: std::collections::HashMap<[u8; 2], char>,
    triples: std::collections::HashMap<[u8; 3], char>,
}
fn ascii_weight_alphabet(id: u16) -> std::sync::Arc<AsciiWeightAlphabet> {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};
    static CACHE: OnceLock<Mutex<HashMap<u16, Arc<AsciiWeightAlphabet>>>> = OnceLock::new();
    let mut cache = CACHE.get_or_init(Default::default).lock().unwrap();
    Arc::clone(cache.entry(id).or_insert_with(|| {
        let mut alphabet = AsciiWeightAlphabet {
            stopwords: Arc::new(
                DEFAULT_STOPWORDS
                    .iter()
                    .map(|word| {
                        let mut key = Vec::new();
                        crate::charset::collation_search_key_by_id_into(id, word, &mut key);
                        key
                    })
                    .collect(),
            ),
            single: [None; 256],
            pairs: HashMap::new(),
            triples: HashMap::new(),
        };
        for byte in (b'a'..=b'z')
            .chain(b'A'..=b'Z')
            .chain(b'0'..=b'9')
            .chain([b'_'])
        {
            let mut weight = Vec::new();
            crate::charset::collation_search_key_by_id_into(
                id,
                &char::from(byte).to_string(),
                &mut weight,
            );
            match weight.as_slice() {
                [a] => {
                    alphabet.single[usize::from(*a)].get_or_insert(char::from(byte));
                }
                [a, b] => {
                    alphabet.pairs.entry([*a, *b]).or_insert(char::from(byte));
                }
                [a, b, c] => {
                    alphabet
                        .triples
                        .entry([*a, *b, *c])
                        .or_insert(char::from(byte));
                }
                _ => {}
            }
        }
        Arc::new(alphabet)
    }))
}
struct CollatedTokenizer {
    tokenizer: Box<dyn Tokenizer>,
    collation_id: u16,
    ascii: std::sync::Arc<AsciiWeightAlphabet>,
}
impl CollatedTokenizer {
    fn normalize(&self, token: &str) -> String {
        normalize_key(token, self.collation_id, &self.ascii)
    }
}

fn normalize_key(token: &str, collation_id: u16, ascii: &AsciiWeightAlphabet) -> String {
    if crate::charset::resolve_collation_id(collation_id).is_some_and(|info| info.binary) {
        return token.to_string();
    }
    let mut bytes = Vec::new();
    crate::charset::collation_search_key_by_id_into(collation_id, token, &mut bytes);
    let mut output = String::with_capacity(token.len());
    if !ascii.pairs.is_empty() && ascii.single.iter().all(Option::is_none) {
        for unit in bytes.chunks_exact(2) {
            if let Some(ch) = ascii.pairs.get(&[unit[0], unit[1]]) {
                output.push(*ch);
            } else {
                for byte in unit {
                    output.push(char::from_u32(0xe000 + u32::from(*byte)).unwrap());
                }
            }
        }
        return output;
    }
    let mut offset = 0;
    while offset < bytes.len() {
        if let Some(ch) = ascii.single[usize::from(bytes[offset])] {
            output.push(ch);
            offset += 1;
        } else if let Some(ch) = bytes
            .get(offset..offset + 2)
            .and_then(|pair| ascii.pairs.get(&[pair[0], pair[1]]))
        {
            output.push(*ch);
            offset += 2;
        } else if let Some(ch) = bytes
            .get(offset..offset + 3)
            .and_then(|triple| ascii.triples.get(&[triple[0], triple[1], triple[2]]))
        {
            output.push(*ch);
            offset += 3;
        } else {
            output.push(char::from_u32(0xe000 + u32::from(bytes[offset])).unwrap());
            offset += 1;
        }
    }
    output
}
impl Tokenizer for CollatedTokenizer {
    fn visit_indexed_chunks(
        &self,
        input: &mut ChunkSource<'_>,
        visit: &mut TermVisitor<'_>,
    ) -> Result<u64, QueryError> {
        self.tokenizer
            .visit_indexed_chunks(input, &mut |term, offset| {
                visit(&self.normalize(term), offset)
            })
    }
    fn prefix_levels<'a>(&self, key: &'a str) -> [&'a str; 3] {
        if self.collation_id != crate::charset::UTF8MB4_0900_AS_CS_ID
            || self.jieba_config().is_none()
        {
            return [key, "", ""];
        }
        // 0900_as_cs keys contain three big-endian u16 weight sequences.
        // normalize_key maps each byte to one private-use scalar for this
        // collation. Split at zero *weights*, never at an unaligned byte pair.
        let mut levels = ["", "", ""];
        let mut rest = key;
        for level in &mut levels[..2] {
            let Some((offset, _)) = rest
                .char_indices()
                .step_by(2)
                .find(|(at, _)| rest[*at..].starts_with("\u{e000}\u{e000}"))
            else {
                return [key, "", ""];
            };
            *level = &rest[..offset];
            rest = &rest[offset + "\u{e000}\u{e000}".len()..];
        }
        levels[2] = rest;
        levels
    }
    fn jieba_config(&self) -> Option<&TokenizerConfig> {
        self.tokenizer.jieba_config()
    }
    fn ngram_size(&self) -> Option<usize> {
        self.tokenizer.ngram_size()
    }
    fn normalize_word(&self, word: &str) -> String {
        self.normalize(&self.tokenizer.normalize_word(word))
    }
    fn visit_raw_tokens(
        &self,
        text: &str,
        visit: &mut dyn FnMut(&str) -> ControlFlow<()>,
    ) -> Result<ControlFlow<()>, QueryError> {
        self.tokenizer
            .visit_raw_tokens(text, &mut |token| visit(&self.normalize(token)))
    }
    fn visit_positioned_tokens<'a>(
        &self,
        text: &'a str,
        visit: &mut dyn FnMut(std::borrow::Cow<'a, str>, u64) -> Result<(), QueryError>,
    ) -> Result<u64, QueryError> {
        if self.jieba_config().is_some() {
            // Normalize borrowed Jieba slices before allocating owned keys.
            return self.tokenizer.visit_indexed_chunks(
                &mut |push| push(text.as_bytes()),
                &mut |token, position| {
                    visit(std::borrow::Cow::Owned(self.normalize(token)), position)
                },
            );
        }
        self.tokenizer
            .visit_positioned_tokens(text, &mut |token, position| {
                visit(std::borrow::Cow::Owned(self.normalize(&token)), position)
            })
    }
    fn parser_name(&self) -> &'static str {
        self.tokenizer.parser_name()
    }
}

/// Scripts handled by the sliding window in mixed text.
pub(crate) fn cjk(ch: char) -> bool {
    matches!(ch as u32, 0x3400..=0x4dbf | 0x4e00..=0x9fff | 0xf900..=0xfaff |
        0x20000..=0x2fa1f | 0x30000..=0x323af | 0x3040..=0x30ff | 0x31f0..=0x31ff |
        0xff66..=0xff9f | 0xac00..=0xd7a3 | 0x1100..=0x11ff)
}

struct MixedTokenizer {
    cfg: TokenizerConfig,
}

#[derive(Clone, Copy, PartialEq)]
enum ScanMode {
    Index,
    Raw,
    Primary,
    PrimaryQuery,
    Trace,
}

// Offsets address original Unicode scalars. Each lowercase unit remembers
// the source span even if normalization expands one character into several.
fn scan_spans(
    cfg: &TokenizerConfig,
    parser: &str,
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
    let mut word = String::new();
    let mut term = String::new();
    let mut window = std::collections::VecDeque::<(char, usize)>::new();
    let mut word_len = 0usize;
    let mut emitted_gram = false;
    let mut start = 0usize;
    let mut at = 0usize;
    let mut extent = 0u64;
    let mut process = |ch: char| {
        let gram = ch.is_alphanumeric() && (parser == "ngram" || parser == "mixed" && cjk(ch));
        let mark = (parser == "mixed" || parser.is_empty())
            && word_len != 0
            && unicode_normalization::char::is_combining_mark(ch);
        let ordinary = !gram && parser != "ngram" && (ch.is_alphanumeric() || ch == '_' || mark);
        if !ordinary && word_len != 0 {
            let pos = next_token_offset(&mut extent)?;
            let reason = if word_len < cfg.min_token_size {
                Some("short_word")
            } else if word_len > cfg.max_token_size {
                Some("long_word")
            } else if is_stopword(cfg, &word) {
                Some("stopword")
            } else {
                None
            };
            if (mode != ScanMode::Index || reason.is_none())
                && visit(&word, pos, start, at, reason)?.is_break()
            {
                return Ok(ControlFlow::Break(()));
            }
            word.clear();
            word_len = 0;
        }
        if !gram {
            if mode == ScanMode::Trace && !emitted_gram {
                if let Some(&(_, from)) = window.front() {
                    let _ = visit("", extent, from, at, Some("short_ngram"))?;
                }
            }
            window.clear();
            emitted_gram = false;
        }
        if ordinary && word_len == 0 {
            start = at;
        }
        if gram || ordinary {
            let mut push = |unit: char| -> Result<ControlFlow<()>, QueryError> {
                if gram {
                    window.push_back((unit, at));
                    if window.len() == cfg.ngram_size {
                        emitted_gram = true;
                        term.clear();
                        term.extend(window.iter().map(|p| p.0));
                        let from = window.pop_front().unwrap().1;
                        if !is_stopword(cfg, &term) {
                            return visit(
                                &term,
                                next_token_offset(&mut extent)?,
                                from,
                                at + 1,
                                None,
                            );
                        } else if mode == ScanMode::Trace {
                            return visit(&term, extent, from, at + 1, Some("stopword"));
                        }
                    }
                } else {
                    word_len += 1;
                    if mode == ScanMode::Raw || word_len <= cfg.max_token_size {
                        word.push(unit);
                    }
                }
                Ok(ControlFlow::Continue(()))
            };
            if cfg.preserve_case {
                if push(ch)?.is_break() {
                    return Ok(ControlFlow::Break(()));
                }
            } else {
                for unit in ch.to_lowercase() {
                    if push(unit)?.is_break() {
                        return Ok(ControlFlow::Break(()));
                    }
                }
            }
        }
        at += 1;
        Ok::<_, QueryError>(ControlFlow::Continue(()))
    };
    let mut flow = ControlFlow::Continue(());
    visit_utf8_chunks(input, |text| {
        for ch in text.chars() {
            flow = process(ch)?;
            if flow.is_break() {
                break;
            }
        }
        Ok(())
    })?;
    if flow.is_continue() {
        flow = process('\0')?;
    }
    Ok((extent, flow))
}

pub(crate) fn visit_token_spans(
    meta: &crate::storage::schema::FulltextMeta,
    text: &str,
    trace: bool,
    mut visit: impl FnMut(&str, u64, usize, usize, Option<&'static str>) -> Result<(), QueryError>,
) -> Result<(), QueryError> {
    let cfg = config_for_meta(meta);
    let collator = meta.collation_id.map(|id| (id, ascii_weight_alphabet(id)));
    let scan_mode = if trace {
        ScanMode::Trace
    } else {
        ScanMode::Index
    };
    let emit = |word: &str, pos: u64, start: usize, end: usize, reason: Option<&'static str>| {
        if reason.is_some() {
            visit("", pos, start, end, reason)?;
        } else if let Some((id, alphabet)) = &collator {
            visit(&normalize_key(word, *id, alphabet), pos, start, end, None)?;
        } else {
            visit(word, pos, start, end, None)?;
        }
        Ok(ControlFlow::Continue(()))
    };
    if meta.parser == "jieba" {
        let _ = scan_jieba_spans(&cfg, &mut |sink| sink(text.as_bytes()), scan_mode, emit)?;
    } else {
        let _ = scan_spans(
            &cfg,
            &meta.parser,
            &mut |sink| sink(text.as_bytes()),
            scan_mode,
            emit,
        )?;
    }
    Ok(())
}

impl Tokenizer for MixedTokenizer {
    fn parser_name(&self) -> &'static str {
        "mixed"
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
        scan_spans(
            &self.cfg,
            "mixed",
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
        Ok(scan_spans(
            &self.cfg,
            "mixed",
            input,
            ScanMode::Index,
            |word, pos, _, _, _| {
                visit(word, pos)?;
                Ok(ControlFlow::Continue(()))
            },
        )?
        .0)
    }
}

pub struct NgramTokenizer {
    n: usize,
    cfg: TokenizerConfig,
}

impl NgramTokenizer {
    fn visit_ngrams<B>(
        &self,
        text: &str,
        mut visit: impl FnMut(String) -> ControlFlow<B>,
    ) -> ControlFlow<B> {
        let mut window = std::collections::VecDeque::<char>::new();
        let mut push = |ch, window: &mut std::collections::VecDeque<char>| {
            window.push_back(ch);
            if window.len() == self.n {
                let token: String = window.iter().collect();
                window.pop_front();
                if !is_stopword(&self.cfg, &token) {
                    return visit(token);
                }
            }
            ControlFlow::Continue(())
        };
        for ch in text.chars() {
            if !ch.is_alphanumeric() {
                window.clear();
            } else if self.cfg.preserve_case {
                push(ch, &mut window)?;
            } else {
                for lower in ch.to_lowercase() {
                    push(lower, &mut window)?;
                }
            }
        }
        ControlFlow::Continue(())
    }
}

impl Tokenizer for NgramTokenizer {
    fn visit_indexed_chunks(
        &self,
        input: &mut ChunkSource<'_>,
        visit: &mut TermVisitor<'_>,
    ) -> Result<u64, QueryError> {
        let mut window = std::collections::VecDeque::new();
        let mut term = String::new();
        let mut extent = 0;
        visit_utf8_chunks(input, |text| {
            for ch in text.chars() {
                if !ch.is_alphanumeric() {
                    window.clear();
                    continue;
                }
                let mut push = |ch| {
                    window.push_back(ch);
                    if window.len() == self.n {
                        term.clear();
                        term.extend(window.iter());
                        window.pop_front();
                        if !is_stopword(&self.cfg, &term) {
                            visit(&term, next_token_offset(&mut extent)?)?;
                        }
                    }
                    Ok::<_, QueryError>(())
                };
                if self.cfg.preserve_case {
                    push(ch)?;
                } else {
                    for lower in ch.to_lowercase() {
                        push(lower)?;
                    }
                }
            }
            Ok(())
        })?;
        Ok(extent)
    }
    fn ngram_size(&self) -> Option<usize> {
        Some(self.n)
    }
    fn normalize_word(&self, word: &str) -> String {
        if self.cfg.preserve_case {
            word.to_string()
        } else {
            word.chars().flat_map(char::to_lowercase).collect()
        }
    }

    fn visit_raw_tokens(
        &self,
        text: &str,
        visit: &mut dyn FnMut(&str) -> ControlFlow<()>,
    ) -> Result<ControlFlow<()>, QueryError> {
        Ok(self.visit_ngrams(text, |token| visit(&token)))
    }

    fn visit_positioned_tokens<'a>(
        &self,
        text: &'a str,
        visit: &mut dyn FnMut(std::borrow::Cow<'a, str>, u64) -> Result<(), QueryError>,
    ) -> Result<u64, QueryError> {
        let mut position = 0;
        let flow = self.visit_ngrams(text, |token| {
            if let Err(err) = visit(std::borrow::Cow::Owned(token), position) {
                return ControlFlow::Break(err);
            }
            position += 1;
            ControlFlow::Continue(())
        });
        match flow {
            ControlFlow::Continue(()) => Ok(position),
            ControlFlow::Break(err) => Err(err),
        }
    }

    fn parser_name(&self) -> &'static str {
        "ngram"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn positioned_visitors_abort_on_the_first_error() {
        for parser in ["", "ngram", "mixed", "jieba"] {
            for collation_id in [None, Some(255)] {
                let meta = crate::storage::schema::FulltextMeta {
                    parser: parser.to_owned(),
                    collation_id,
                    ..Default::default()
                };
                let tokenizer = build_tokenizer_from_meta(&meta);
                let mut calls = 0;
                let result =
                    tokenizer.visit_positioned_tokens("quartz rotor zebra", &mut |_, _| {
                        calls += 1;
                        Err(crate::error::catalog::ER_QUERY_INTERRUPTED.error("test cancellation"))
                    });
                assert_eq!(result.unwrap_err().code(), 1317);
                assert_eq!(calls, 1);
            }
        }
    }

    #[test]
    fn fulltext_stream_chunks_preserve_tokens_and_offsets() {
        let input = "a AND naïve İSTANBUL alphabet alpha_beta 中文词 北京 ΑΒΓ𐐀";
        for parser in ["", "ngram", "mixed", "jieba"] {
            for collation_id in [None, Some(45), Some(255)] {
                let meta = crate::storage::schema::FulltextMeta {
                    parser: parser.into(),
                    collation_id,
                    max_token_size: Some(8),
                    ngram_size: Some(2),
                    use_stopwords: Some(true),
                    ..Default::default()
                };
                let tokenizer = build_tokenizer_from_meta(&meta);
                let expected = tokenizer.positioned_tokens(input).unwrap();
                for size in [1, 2, 3, 5, 11, 64] {
                    let mut actual = Vec::new();
                    let extent = tokenizer
                        .visit_indexed_chunks(
                            &mut |visit| input.as_bytes().chunks(size).try_for_each(visit),
                            &mut |term, offset| {
                                actual.push((term.to_owned(), offset));
                                Ok(())
                            },
                        )
                        .unwrap();
                    assert_eq!(
                        (actual, extent),
                        expected,
                        "{parser}/{collation_id:?}/{size}"
                    );
                }
            }
        }
        assert!(default_tok()
            .visit_indexed_chunks(&mut |visit| visit(&[0xe2, 0x82]), &mut |_, _| Ok(()),)
            .is_err());
    }

    #[test]
    fn fulltext_mixed_streamed_offsets_agree_with_original_and_filtered_tokens() {
        let sample = "cafe\u{301}数据库 Rust42系统 a the X 检 査日本語 ABC9 i\u{307}stanbul \u{301}abc a\u{301}b";
        for parser in ["", "ngram", "mixed", "jieba"] {
            for id in [None, Some(255), Some(46)] {
                let meta = crate::storage::FulltextMeta {
                    parser: parser.into(),
                    collation_id: id,
                    ngram_size: Some(2),
                    ..Default::default()
                };
                let tokenizer = build_tokenizer_from_meta(&meta);
                let expected = tokenizer.positioned_tokens(sample).unwrap();
                let mut terms = Vec::new();
                let extent = tokenizer
                    .visit_indexed_chunks(
                        &mut |push| {
                            for bytes in sample.as_bytes().chunks(1) {
                                push(bytes)?;
                            }
                            Ok(())
                        },
                        &mut |term, pos| {
                            terms.push((term.to_owned(), pos));
                            Ok(())
                        },
                    )
                    .unwrap();
                assert_eq!((terms, extent), expected);
                let mut spans = Vec::new();
                visit_token_spans(&meta, sample, true, |term, pos, start, end, reason| {
                    assert!(start < end && end <= sample.chars().count());
                    if reason.is_none() {
                        spans.push((term.to_owned(), pos));
                    }
                    Ok(())
                })
                .unwrap();
                assert_eq!(spans, expected.0);
                if parser == "mixed" {
                    assert!(tokenizer
                        .tokenize(sample)
                        .unwrap()
                        .contains(&tokenizer.normalize_word("cafe\u{301}")));
                }
            }
        }
    }

    fn default_tok() -> DefaultTokenizer {
        DefaultTokenizer {
            cfg: TokenizerConfig {
                min_token_size: 3,
                max_token_size: 84,
                ngram_size: 2,
                use_stopwords: true,
                preserve_case: false,
                stopword_weights: None,
                custom_stopwords: false,
                primary_query: false,
                dictionary: None,
            },
        }
    }

    fn ngram_tok(n: usize) -> NgramTokenizer {
        NgramTokenizer {
            n,
            cfg: TokenizerConfig {
                min_token_size: 3,
                max_token_size: 84,
                ngram_size: n,
                use_stopwords: false,
                preserve_case: false,
                stopword_weights: None,
                custom_stopwords: false,
                primary_query: false,
                dictionary: None,
            },
        }
    }

    #[test]
    fn default_lowercases_and_splits() {
        // Filter stopword the; retain other words lowercased.
        assert_eq!(
            default_tok().tokenize("The Quick Brown FOX!").unwrap(),
            vec!["quick", "brown", "fox"]
        );
    }

    #[test]
    fn default_filters_short_and_stopwords() {
        // Only short words or stopwords yields no tokens.
        assert!(default_tok().tokenize("a an be of to").unwrap().is_empty());
        // Two-character ox is below minimum length three and is filtered.
        assert_eq!(default_tok().tokenize("ox cat").unwrap(), vec!["cat"]);
    }

    #[test]
    fn default_preserves_duplicates_and_order() {
        assert_eq!(
            default_tok().tokenize("cat dog cat").unwrap(),
            vec!["cat", "dog", "cat"]
        );
    }

    #[test]
    fn ngram_cjk_sliding_window() {
        // Multibyte-safe slicing uses characters, not bytes.
        assert_eq!(
            ngram_tok(2).tokenize("数据库").unwrap(),
            vec!["数据", "据库"]
        );
        assert_eq!(
            ngram_tok(2).tokenize("全文检索").unwrap(),
            vec!["全文", "文检", "检索"]
        );
    }

    #[test]
    fn ngram_segments_on_non_alnum() {
        // Split at whitespace/punctuation, then generate ngrams independently inside each segment.
        assert_eq!(
            ngram_tok(2).tokenize("数据 检索").unwrap(),
            vec!["数据", "检索"]
        );
    }

    #[test]
    fn ngram_short_segment_yields_nothing() {
        // Segments shorter than n emit nothing.
        assert!(ngram_tok(2).tokenize("我").unwrap().is_empty());
        assert_eq!(
            ngram_tok(2).tokenize("我们好").unwrap(),
            vec!["我们", "们好"]
        );
    }

    #[test]
    fn ngram_lowercases_ascii() {
        assert_eq!(ngram_tok(2).tokenize("AB").unwrap(), vec!["ab"]);
    }

    #[test]
    fn jieba_segments_industrial_chinese_and_codes() {
        let tok = build_tokenizer("jieba", None);
        let t1 = tok.tokenize("内六角圆柱头螺栓 M8×30 304不锈钢").unwrap();
        assert!(t1.contains(&"螺栓".to_string()), "got {t1:?}");
        assert!(t1.contains(&"304".to_string()), "got {t1:?}");

        let t2 = tok
            .tokenize("伺服电机驱动轴 SKF-6308 粤B12345 温升过快")
            .unwrap();
        assert!(
            t2.contains(&"轴".to_string()),
            "single-char 轴 missing: {t2:?}"
        );
        assert!(t2.contains(&"skf".to_string()), "got {t2:?}");
        assert!(t2.contains(&"6308".to_string()), "got {t2:?}");
        assert!(t2.contains(&"b12345".to_string()), "got {t2:?}");
        assert!(t2.contains(&"驱动".to_string()), "got {t2:?}");

        let t3 = tok.tokenize("单独的 轴 字测试").unwrap();
        assert!(
            t3.contains(&"轴".to_string()),
            "standalone 轴 missing: {t3:?}"
        );
    }
}
