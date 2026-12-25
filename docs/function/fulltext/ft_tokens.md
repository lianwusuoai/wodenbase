# `FT_TOKENS`

## Description

Lists the terms retained by the tokenizer.

## Syntax

```sql
FT_TOKENS(text [, parser [, n]])
FT_TOKENS(column [, sample])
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
SELECT JSON_LENGTH(FT_TOKENS('Rust数据库','mixed',2));
```

The query returns

```text
3
```

## Notes

Filtered candidates can leave gaps in token positions. Use a bare column to select its single-column index or the first public FULLTEXT index containing it. Literal input bypasses index collation. The examples assume the default token settings.

[Jieba](../../fulltext-search.md#jieba-chinese-segmentation) can emit
overlapping words. Use `start` and `end` to locate each source span.
Consecutive `position` values alone do not establish phrase adjacency.
A continuous CJK run longer than 65,536 Unicode characters returns error 1406.

## Related Functions

[`BM25F`](bm25f.md), [`FT_EXPLAIN`](ft_explain.md), [`FT_HIGHLIGHT`](ft_highlight.md), [`FT_TOKEN_TRACE`](ft_token_trace.md), [Full-text search](../../fulltext-search.md).
