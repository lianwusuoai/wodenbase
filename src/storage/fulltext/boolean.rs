//! IN BOOLEAN MODE query parser.
//!
//! Flat leaf operands. The bounded expression parser dispatches weighted
//! terms, groups and proximity before the leaf evaluator runs.
//!
//! - `+word`   → [`Occur::Must`]    (the row must contain it)
//! - `-word`   → [`Occur::MustNot`] (the row must not contain it)
//! - `word`    → [`Occur::Should`]  (optional; contributes to relevance, and
//!                                    when no `+` term exists, defines the
//!                                    candidate set as the union of Shoulds)
//! - `"a b c"` → phrase: the tokens must appear adjacent and in order
//! - `word*`   → prefix wildcard: any token starting with `word`
//!
//! Operands are tokenised with the index's own [`Tokenizer`] so build-side
//! and query-side tokens always agree (a CJK ngram word becomes several
//! n-gram tokens, matched as a conjunction or phrase).

use super::Tokenizer;

/// How a clause must occur in a matching document.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Occur {
    Must,
    MustNot,
    Should,
}

/// What a clause matches against the inverted index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Matcher {
    /// One operand word, tokenised. Multiple tokens (e.g. a CJK ngram word)
    /// must all be present (conjunction).
    Term(Vec<String>),
    /// `word*` — any indexed token whose text starts with this (lower-cased)
    /// prefix.
    Prefix(String),
    /// Primary query words; verification follows non-overlapping Search spans.
    /// A final wildcard belongs to this one optional/required/excluded operand.
    JiebaPhrase {
        terms: Vec<String>,
        words: Vec<String>,
        prefix: Option<String>,
    },
    /// `"a b c"` — the tokens must appear contiguous and in order.
    Phrase(Vec<String>),
    /// A phrase containing filtered words requires the original heap words.
    FilteredPhrase {
        terms: Vec<String>,
        words: Vec<String>,
    },
}

/// One parsed boolean-mode clause.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoolClause {
    pub occur: Occur,
    pub matcher: Matcher,
}

fn jieba_phrase(
    tokenizer: &dyn Tokenizer,
    text: &str,
    wildcard: bool,
) -> Result<Option<Matcher>, crate::types::QueryError> {
    let mut parts = super::tokenizer::jieba_words(tokenizer, text)?;
    let prefix = if wildcard {
        parts.pop().map(|word| word.key)
    } else {
        None
    };
    let Some(first) = parts.iter().position(|word| word.indexed) else {
        return Ok(prefix.map(Matcher::Prefix));
    };
    let terms = parts
        .iter()
        .filter(|word| word.indexed)
        .map(|word| word.key.clone())
        .collect();
    let words = parts.into_iter().skip(first).map(|word| word.key).collect();
    Ok(Some(Matcher::JiebaPhrase {
        terms,
        words,
        prefix,
    }))
}

/// Parse a boolean-mode query string into clauses, tokenising each operand
/// with `tokenizer`. Empty operands (all stopwords / too short) are dropped.
///
/// Expression operators reaching this leaf-only evaluator are errors.
pub fn parse_boolean_query(
    query: &str,
    tokenizer: &dyn Tokenizer,
) -> Result<Vec<BoolClause>, crate::types::QueryError> {
    let unsupported_op = |op: char| -> crate::types::QueryError {
        crate::error::catalog::ER_NOT_SUPPORTED_YET.error(format!(
            "MATCH ... AGAINST(... IN BOOLEAN MODE) operator '{op}' is not supported"
        ))
    };
    let mut clauses = Vec::new();
    let malformed = || {
        crate::error::catalog::ER_PARSE_ERROR
            .error("Invalid operand in MATCH ... AGAINST(... IN BOOLEAN MODE)")
    };
    let mut chars = query.chars().peekable();
    while let Some(&ch) = chars.peek() {
        if ch.is_whitespace() {
            chars.next();
            continue;
        }
        // Operators outside quoted phrases must never become plain tokens.
        if matches!(ch, '(' | ')' | '>' | '<' | '~' | '@') {
            return Err(unsupported_op(ch));
        }
        let occur = match ch {
            '+' => {
                chars.next();
                Occur::Must
            }
            '-' => {
                chars.next();
                Occur::MustNot
            }
            _ => Occur::Should,
        };
        if occur != Occur::Should {
            while chars.peek().is_some_and(|c| c.is_whitespace()) {
                chars.next();
            }
            if chars.peek().is_none_or(|c| matches!(c, '+' | '-')) {
                return Err(malformed());
            }
        }
        if matches!(chars.peek(), Some('"')) {
            chars.next(); // opening quote
            let mut phrase = String::new();
            for c in chars.by_ref() {
                if c == '"' {
                    break;
                }
                phrase.push(c);
            }
            if tokenizer.jieba_config().is_some() {
                if let Some(matcher) = jieba_phrase(tokenizer, &phrase, false)? {
                    clauses.push(BoolClause { occur, matcher });
                } else if occur == Occur::Must {
                    clauses.push(BoolClause {
                        occur,
                        matcher: Matcher::Term(Vec::new()),
                    });
                }
                continue;
            }
            let (positioned, _) = tokenizer.positioned_tokens(&phrase)?;
            let tokens: Vec<_> = positioned.iter().map(|(t, _)| t.clone()).collect();
            let words = tokenizer.raw_tokens(&phrase)?;
            let span = positioned
                .first()
                .map(|first| words[first.1 as usize..].to_vec())
                .unwrap_or_default();
            let matcher = if span.len() != tokens.len() {
                Matcher::FilteredPhrase {
                    terms: tokens.clone(),
                    words: span,
                }
            } else {
                Matcher::Phrase(tokens.clone())
            };
            if !tokens.is_empty() || occur == Occur::Must {
                clauses.push(BoolClause { occur, matcher });
            }
            continue;
        }
        // Plain word: read until whitespace or a quote.
        let mut word = String::new();
        while let Some(&c) = chars.peek() {
            if c.is_whitespace() || matches!(c, '"' | '+' | '-') {
                break;
            }
            if matches!(c, '(' | ')' | '>' | '<' | '~' | '@') {
                return Err(unsupported_op(c));
            }
            word.push(c);
            chars.next();
            if c == '*' {
                if word.len() == 1 {
                    return Err(unsupported_op('*'));
                }
                break;
            }
        }
        if word.ends_with(['+', '-']) {
            return Err(malformed());
        }
        if let Some(stripped) = word.strip_suffix('*') {
            if tokenizer.jieba_config().is_some() {
                if let Some(matcher) = jieba_phrase(tokenizer, stripped, true)? {
                    clauses.push(BoolClause { occur, matcher });
                }
                continue;
            }
            // Long ngram operands are phrases, not prefixes of the fixed-width
            // indexed tokens. Keep short prefixes unfiltered, including stopwords.
            if (tokenizer.parser_name() == "mixed"
                && stripped.chars().any(super::tokenizer::cjk)
                && tokenizer.tokenize(stripped)?.len() > 1)
                || tokenizer
                    .ngram_size()
                    .is_some_and(|n| stripped.chars().count() > n)
            {
                let tokens = tokenizer.tokenize(stripped)?;
                if !tokens.is_empty() {
                    clauses.push(BoolClause {
                        occur,
                        matcher: Matcher::Phrase(tokens),
                    });
                }
                continue;
            }
            let prefix = tokenizer.normalize_word(stripped);
            if !prefix.is_empty() {
                clauses.push(BoolClause {
                    occur,
                    matcher: Matcher::Prefix(prefix),
                });
            }
            continue;
        }
        let tokens = tokenizer.query_tokens(&word)?;
        if !tokens.is_empty() || occur == Occur::Must {
            clauses.push(BoolClause {
                occur,
                matcher: if matches!(tokenizer.parser_name(), "ngram" | "mixed") && tokens.len() > 1
                {
                    Matcher::Phrase(tokens)
                } else {
                    Matcher::Term(tokens)
                },
            });
        }
    }
    Ok(clauses)
}

/// Syntax checks must survive constant folding and a zero row goal.
/// The index-specific tokenizer is only needed to evaluate the terms.
pub(crate) fn validate_syntax(query: &str) -> Result<(), crate::types::QueryError> {
    if super::expression::extended(query) {
        super::expression::parse(query)?;
    } else if query.bytes().any(|b| matches!(b, b'+' | b'-' | b'*')) {
        let tokenizer = super::build_tokenizer_from_meta(&Default::default());
        parse_boolean_query(query, tokenizer.as_ref())?;
    }
    Ok(())
}

/// The payload follows the term in the composite key. For an exact
/// term, use the smallest longer string as an exclusive upper bound.
pub(crate) fn posting_bounds(
    term: &str,
    exact: bool,
) -> (
    Option<crate::storage::IndexBound>,
    Option<crate::storage::IndexBound>,
) {
    use crate::storage::{schema::KeyPart, IndexBound, IndexKey};
    let bound = |text: String, inclusive| IndexBound {
        key: IndexKey::from(vec![KeyPart::String(text)]),
        inclusive,
    };
    let upper = if exact {
        Some(format!("{term}\0"))
    } else {
        prefix_successor(term)
    };
    (
        Some(bound(term.to_owned(), true)),
        upper.map(|s| bound(s, false)),
    )
}

/// Exclusive upper bound among UTF-8 string keys. Unicode scalar order agrees
/// with UTF-8 byte order; skip surrogates and carry past maximal scalars.
pub fn prefix_successor(prefix: &str) -> Option<String> {
    for (offset, ch) in prefix.char_indices().rev() {
        let next = match ch as u32 {
            0x10ffff => continue,
            0xd7ff => 0xe000,
            value => value + 1,
        };
        let mut successor = prefix[..offset].to_owned();
        successor.push(char::from_u32(next).expect("valid scalar successor"));
        return Some(successor);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::fulltext::build_tokenizer;

    fn default_tok() -> Box<dyn Tokenizer> {
        build_tokenizer("", None)
    }

    #[test]
    fn parses_must_and_must_not() {
        let c = parse_boolean_query("+database -mysql", default_tok().as_ref()).unwrap();
        assert_eq!(
            c,
            vec![
                BoolClause {
                    occur: Occur::Must,
                    matcher: Matcher::Term(vec!["database".into()])
                },
                BoolClause {
                    occur: Occur::MustNot,
                    matcher: Matcher::Term(vec!["mysql".into()])
                },
            ]
        );
    }

    #[test]
    fn parses_phrase() {
        let c = parse_boolean_query("\"quick brown fox\"", default_tok().as_ref()).unwrap();
        assert_eq!(
            c,
            vec![BoolClause {
                occur: Occur::Should,
                matcher: Matcher::Phrase(vec!["quick".into(), "brown".into(), "fox".into()]),
            }]
        );
    }

    #[test]
    fn parses_must_phrase() {
        let c = parse_boolean_query("+\"data structures\"", default_tok().as_ref()).unwrap();
        assert_eq!(
            c,
            vec![BoolClause {
                occur: Occur::Must,
                matcher: Matcher::Phrase(vec!["data".into(), "structures".into()]),
            }]
        );
    }

    #[test]
    fn audit_invalid_truncation() {
        for query in ["*mysql", "+*mysql", "mysql**", "*"] {
            assert_eq!(
                parse_boolean_query(query, default_tok().as_ref())
                    .unwrap_err()
                    .code(),
                1235
            );
        }
    }

    #[test]
    fn parses_prefix() {
        let c = parse_boolean_query("data*", default_tok().as_ref()).unwrap();
        assert_eq!(
            c,
            vec![BoolClause {
                occur: Occur::Should,
                matcher: Matcher::Prefix("data".into()),
            }]
        );
        // `+` prefix combines occur + wildcard.
        let c = parse_boolean_query("+data*", default_tok().as_ref()).unwrap();
        assert_eq!(c[0].occur, Occur::Must);
        assert_eq!(c[0].matcher, Matcher::Prefix("data".into()));
    }

    #[test]
    fn issue67_ngram_prefixes_follow_the_persisted_character_width() {
        for n in 1..=4 {
            let tokenizer = build_tokenizer("ngram", Some(n));
            let clauses = parse_boolean_query("数据库系统*", tokenizer.as_ref()).unwrap();
            assert_eq!(
                clauses[0].matcher,
                Matcher::Phrase(tokenizer.tokenize("数据库系统").unwrap())
            );
            let prefix = "数据".chars().take(n.min(2)).collect::<String>();
            let clauses = parse_boolean_query(&format!("{prefix}*"), tokenizer.as_ref()).unwrap();
            assert_eq!(
                clauses[0].matcher,
                Matcher::Prefix(tokenizer.normalize_word(&prefix))
            );
        }
    }

    #[test]
    fn drops_stopword_and_short_operands() {
        // "a" is a stopword / too short → no clause.
        assert!(parse_boolean_query("a", default_tok().as_ref())
            .unwrap()
            .is_empty());
    }

    #[test]
    fn ngram_word_becomes_phrase() {
        let tok = build_tokenizer("ngram", Some(2));
        let c = parse_boolean_query("+数据库", tok.as_ref()).unwrap();
        assert_eq!(
            c,
            vec![BoolClause {
                occur: Occur::Must,
                matcher: Matcher::Phrase(vec!["数据".into(), "据库".into()]),
            }]
        );
    }

    #[test]
    fn unsupported_operators_error_1235() {
        // Silent discard was the previous bug: e.g. `(a b)` would parse as
        // `a b`, misleading users into thinking grouping worked.
        for q in &["(database)", ">weighty", "<light", "~exclude", "@10"] {
            let err = parse_boolean_query(q, default_tok().as_ref())
                .expect_err(&format!("expected 1235 for {q}"));
            assert_eq!(err.code(), 1235, "query {q}: {}", err.message());
            assert!(
                err.message().contains("is not supported"),
                "query {q}: {}",
                err.message()
            );
        }
    }

    #[test]
    fn operator_char_in_word_still_parses() {
        // A mid-word minus starts an excluded operand, just as in InnoDB.
        let c = parse_boolean_query("foo-bar", default_tok().as_ref()).unwrap();
        assert_eq!(c.len(), 2);
        assert_eq!(c[0].occur, Occur::Should);
        assert_eq!(c[1].occur, Occur::MustNot);
    }

    #[test]
    fn fulltext_unicode_prefix_successor() {
        for (prefix, expected) in [
            ("丿", "乀"),
            ("\u{7f}", "\u{80}"),
            ("\u{7ff}", "\u{800}"),
            ("\u{d7ff}", "\u{e000}"),
            ("\u{ffff}", "\u{10000}"),
            ("a\u{10ffff}", "b"),
        ] {
            assert_eq!(prefix_successor(prefix).as_deref(), Some(expected));
        }
        assert_eq!(prefix_successor("\u{10ffff}"), None);
        assert_eq!(prefix_successor(""), None);
    }

    #[test]
    fn prefix_successor_increments_last_byte() {
        assert_eq!(prefix_successor("data").as_deref(), Some("datb"));
        // Only the last byte is bumped: 'z' (0x7A) → '{' (0x7B).
        assert_eq!(prefix_successor("az").as_deref(), Some("a{"));
    }
}
