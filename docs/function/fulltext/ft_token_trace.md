# `FT_TOKEN_TRACE`

## Description

Explains why the tokenizer retained or rejected each candidate.

## Syntax

```sql
FT_TOKEN_TRACE(text [, parser [, n]])
FT_TOKEN_TRACE(column [, sample])
```

## Parameters

| Parameter | Required | Accepted Types | Description |
| --- | --- | --- | --- |
| `text` | Yes in standalone form | String | Text to analyze using the server defaults |
| `parser` | No | String | `default`, `ngram`, `mixed` or `jieba` |
| `n` | No | Positive integer | Character width for `ngram` or `mixed` |
| `column` | Yes in indexed form | Text column | A field of a public FULLTEXT index |
| `sample` | No | String | Replacement text to analyze using the index settings |

## Return Value

Returns a JSON array of source text, normalized key, position and character offsets. The start is zero-based and the end is exclusive. SQL NULL input returns SQL NULL.

## Examples

```sql
SELECT JSON_UNQUOTE(JSON_EXTRACT(FT_TOKEN_TRACE('中','mixed',2),'$[0].reason'));
```

The query returns

```text
short_ngram
```

## Notes

The `reason` field is `indexed`, `stopword`, `short_word`, `long_word` or `short_ngram`. Rejected candidates have JSON null for the key and position. Use a bare column to select its single-column index or the first public FULLTEXT index containing it. Literal input bypasses index collation. The examples assume the default token settings.

[Jieba](../../fulltext-search.md#jieba-chinese-segmentation) can emit
overlapping words. Use `start` and `end` to locate each source span.
Consecutive `position` values alone do not establish phrase adjacency.
A continuous CJK run longer than 65,536 Unicode characters returns error 1406.

## Related Functions

[`BM25F`](bm25f.md), [`FT_EXPLAIN`](ft_explain.md), [`FT_HIGHLIGHT`](ft_highlight.md), [`FT_TOKENS`](ft_tokens.md), [Full-text search](../../fulltext-search.md).
