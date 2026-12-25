//! sqlparser expects PATH immediately after a JSON_TABLE column type. Preserve
//! MySQL character attributes in the parse-local registry until AST conversion.
use super::super::extensions::{self, Extension};
use sqlparser::keywords::Keyword;
use sqlparser::tokenizer::{Token, TokenWithSpan, Whitespace};

#[derive(Debug, Clone)]
pub(in crate::parser) struct CharacterColumn {
    pub name: String,
    pub charset: Option<String>,
    pub collation: Option<String>,
}

enum Scope {
    Document,
    Columns(usize),
    Other,
}

fn keyword(token: &Token) -> Keyword {
    match token {
        Token::Word(w) if w.quote_style.is_none() => w.keyword,
        _ => Keyword::NoKeyword,
    }
}

pub(super) fn lower(sql: &str, tokens: &mut [TokenWithSpan]) {
    if !tokens
        .iter()
        .any(|t| keyword(&t.token) == Keyword::JSON_TABLE)
    {
        return;
    }
    let sig: Vec<_> = tokens
        .iter()
        .enumerate()
        .filter_map(|(i, t)| (!matches!(t.token, Token::Whitespace(_))).then_some(i))
        .collect();
    let mut stack = Vec::new();
    let mut prev = Keyword::NoKeyword;
    for (pos, &idx) in sig.iter().enumerate() {
        let kw = keyword(&tokens[idx].token);
        match tokens[idx].token {
            Token::LParen => stack.push(match prev {
                Keyword::JSON_TABLE => Scope::Document,
                Keyword::COLUMNS
                    if matches!(stack.last(), Some(Scope::Document | Scope::Columns(_))) =>
                {
                    Scope::Columns(pos + 1)
                }
                _ => Scope::Other,
            }),
            Token::RParen => {
                stack.pop();
            }
            Token::Comma => {
                if let Some(Scope::Columns(start)) = stack.last_mut() {
                    *start = pos + 1;
                }
            }
            _ if kw == Keyword::PATH => {
                if let Some(&Scope::Columns(start)) = stack.last() {
                    if let Some(range) = lower_suffix(sql, tokens, &sig[start..pos]) {
                        for t in &mut tokens[range] {
                            t.token = Token::Whitespace(Whitespace::Space);
                        }
                    }
                }
            }
            _ => {}
        }
        prev = kw;
    }
}

fn lower_suffix(
    sql: &str,
    tokens: &mut [TokenWithSpan],
    column: &[usize],
) -> Option<std::ops::Range<usize>> {
    let &first = column.first()?;
    let mut end = column.len();
    let kw = |pos: usize| keyword(&tokens[column[pos]].token);
    if kw(end - 1) == Keyword::EXISTS {
        end -= 1;
    }
    let mut i = end;
    let name = |pos: usize| match &tokens[column[pos]].token {
        Token::Word(w) => Some(w.value.clone()),
        Token::SingleQuotedString(s) => Some(s.clone()),
        _ => None,
    };
    let mut charset = None;
    let mut collation = None;
    if i >= 4 && kw(i - 2) == Keyword::COLLATE {
        collation = Some(name(i - 1)?);
        i -= 2;
    }
    if i >= 5 && kw(i - 3) == Keyword::CHARACTER && kw(i - 2) == Keyword::SET {
        charset = Some(name(i - 1)?);
        i -= 3;
    } else if i >= 4 && kw(i - 2) == Keyword::CHARSET {
        charset = Some(name(i - 1)?);
        i -= 2;
    }
    if i == end {
        return None;
    }
    let Token::Word(w) = &mut tokens[first].token else {
        return None;
    };
    let attr = CharacterColumn {
        name: w.value.clone(),
        charset,
        collation,
    };
    w.value = extensions::register(sql, Extension::JsonTableColumn(Box::new(attr)));
    w.keyword = Keyword::NoKeyword;
    Some(column[i]..column[end - 1] + 1)
}
