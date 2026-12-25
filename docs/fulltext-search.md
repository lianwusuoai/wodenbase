# Full-Text Search

wodenbase supports `FULLTEXT` indexes over `CHAR`, `VARCHAR`, and `TEXT` columns,
BM25 and BM25F ranking, boolean search, and the `ngram`, `mixed`, and `jieba` parsers.

```sql
CREATE TABLE articles (
  id BIGINT PRIMARY KEY,
  title VARCHAR(200),
  body TEXT,
  FULLTEXT KEY ft_article (title, body)
);

INSERT INTO articles VALUES
  (1, 'Storage guide', 'database systems and query execution'),
  (2, 'Index guide', 'database index design');

SELECT id, MATCH(title, body) AGAINST('database systems') AS score
FROM articles
WHERE MATCH(title, body) AGAINST('database systems')
ORDER BY score DESC, id;
```

The `MATCH` column set must exactly match a queryable `FULLTEXT` index.
Column order does not matter. A missing matching index returns error 1191.
All columns of one index must have the same effective collation (error 1283).
Explicit `ASC` and `DESC` key directions return error 1221.
`CREATE FULLTEXT INDEX` and `ALTER TABLE ... ADD FULLTEXT KEY` can also build
indexes over existing rows. Prepared statements support `AGAINST(?)`.

A [partial FULLTEXT index](partial-indexes.md) can end with `WHERE <predicate>`.
The optimizer can use its postings only if the query implies the predicate.
Index hints cannot bypass this check. If the optimizer cannot prove the
predicate and no compatible complete index exists, `MATCH` searches visible
rows, including those outside the partial index.
The predicate does not change the [BM25 corpus](#transactional-scoring-statistics).

Persistent online and offline builds use the index-build worker budget for projected
scanning, tokenization, sorting, spill consolidation, and leaf-page writes.
Use `CREATE /*+ PARALLEL(8) */ FULLTEXT INDEX ft ON articles(body)` to request
a degree, or `NO_PARALLEL` to force serial execution. The default degree is
`WB_PARALLEL_DEGREE` (2 when unset); `WB_PARALLEL_DISABLE` takes precedence.
Workers share a governed scratch envelope and spill bounded runs when it is
exhausted. Repeated posting keys can use compact dictionary records, while
high-cardinality inputs use the external merge path. Memory-only builds have
a separate construction path.

## Search modes

`AGAINST` accepts a string literal or a prepared parameter in all search modes.
Numeric literals, NULL literals and arbitrary SQL expressions return 1064.
Numeric parameter values use their text representation. A bound NULL
represents an empty search. Bind text explicitly for consistent results.
Binary search terms must contain valid UTF-8.

Natural-language mode returns the union of indexed query terms. Repeated query
terms contribute once. The default parser splits Unicode text at
non-alphanumeric boundaries while retaining underscores. It checks word
length and filters stopwords before converting the remaining words to index
keys. Stopwords compare by collation weight. For example, the parser filters
both `the` and `thé` under `utf8mb4_0900_ai_ci`. This can differ from MySQL.
By default, the parser accepts words of 3 to 84 characters and uses the
built-in English stopword list.

Boolean mode supports these operators:

| Expression | Meaning |
|---|---|
| `+database` | Required term |
| `-design` | Excluded term |
| `database systems` | Optional terms; their union supplies candidates when no required clause exists |
| `"database systems"` | Adjacent terms in order within one indexed column |
| `data*` | Any indexed term starting with `data` |
| `+(database engine) -draft` | Require at least one operand in the group and exclude drafts |
| `>database`, `<engine` | Multiply the operand score by 1.5 or 0.5 |
| `~noise` | Lower relevance of existing positive candidates; never add candidates |
| `"database engine"@4` | Require both words in a four-token window within one column, in either order |

```sql
SELECT id FROM articles
WHERE MATCH(title, body)
      AGAINST('+database -design' IN BOOLEAN MODE);
```

An all-negative query matches no documents. An unmatched boolean expression
returns score `0`, including when its positive terms occur but a required,
excluded, or phrase condition fails. Projection, comparison, `NOT`, `OR`,
and multiple `MATCH` expressions use the same membership rules as a bare
`WHERE MATCH(...)` predicate.

Punctuation inside one boolean operand splits it into required tokens:
`alpha.beta` requires both `alpha` and `beta`. Whitespace-separated optional
operands retain union semantics. The built-in stopword table exposes 35 distinct
words. The identifier `fulltext` requires backticks when used as a column name.

Each group applies the required, optional and excluded rules independently.
Weights apply to a term, a quoted phrase or a group. A nonzero score is true
in a bare MATCH predicate, including negative scores. Exact cancellation is
false. Use `MATCH(...) AGAINST(...) > 0` to keep only positive totals.
Groups support 16 levels of nesting. Expressions using these operators are
limited to 256 clauses including groups. These limits return 1235.

For proximity, the distance is the maximum span in tokens, including the
two ends. Repeated words require separate occurrences. The default parser
counts intervening stopwords and short words. Proximity checks read the
visible text even if positions were stored. A window contains at most 256
query words. A distance must be a positive 32-bit integer. These weights and
distances are wodenbase conventions.
Signs may be separated from their operand by whitespace. An internal `*`
terminates a prefix operand (`data*base` is `data* base`); an unclosed quoted
phrase extends to the end of the search string. MySQL can interpret the same
input as separate optional terms.
Malformed operands and repeated leading signs return error 1064.

### Query expansion

`WITH QUERY EXPANSION` and `IN NATURAL LANGUAGE MODE WITH QUERY EXPANSION`
run two natural-language searches in one read view. The first pass selects
up to 20 documents by descending BM25 with ties broken by document identity.
Each occurrence of a new term contributes its document's score. The 32
highest-weight new terms, ordered by normalized key for ties, join the
original terms for the second pass. Each distinct term contributes once to
the final BM25 query. These limits and weights describe wodenbase semantics.

For example, if one document contains `alpha bridge` and another contains
only `bridge`, both can match the expanded query below.

```sql
SELECT id FROM articles
WHERE MATCH(title, body) AGAINST('alpha' WITH QUERY EXPANSION);
```

The feedback corpus follows the same table and explicit partition scope as
BM25. Ordinary filters apply to the final results. A first pass with no hits
produces no matches. Partitioned and partial indexes use visible documents
to keep feedback independent of candidate pruning. Expansion on tables with
row security enabled returns 1235.

## Ngram search

```sql
CREATE TABLE chinese_articles (
  id BIGINT PRIMARY KEY,
  body TEXT,
  FULLTEXT KEY ft_body (body) WITH PARSER ngram
);
INSERT INTO chinese_articles VALUES (1, '数据库全文检索');
SELECT id FROM chinese_articles WHERE MATCH(body) AGAINST('全文');
```

The default ngram length is two Unicode characters. Ngrams are generated
within alphanumeric runs; token length limits from the default parser do not
apply. In boolean mode, a multi-token ngram operand requires adjacent indexed
ngrams in order. Phrase adjacency uses the filtered token sequence, rather
than byte-for-byte source-text equality. Punctuation and discarded tokens
do not retain their original character offsets.

With `like_ngram_prefilter=on`, a suitable single-column ngram index can also
prefilter unanchored `LIKE` patterns. The original `LIKE` predicate is always
rechecked. An ordinary full-text index is not a substring index.
For accent-insensitive collations, only ASCII-digit grams currently qualify
for this prefilter; other tokens retain the ordinary LIKE scan. Binary and
accent-sensitive collations retain their existing token eligibility.

### Mixed text, token preview and highlighting

`WITH PARSER mixed` is a wodenbase extension. Continuous runs of Han
characters, kana and Hangul use the configured ngram window. Other
letters, digits and underscores form words. A change between these groups
starts a new run, even without whitespace. A CJK run shorter than the
window produces no gram. Use `ngram_size=1` to index single characters.
The mixed parser accepts both word-length and ngram settings. The LIKE
prefilter still requires a dedicated ngram index.

```sql
SELECT FT_TOKENS('Rust数据库', 'mixed', 2);
SELECT FT_TOKEN_TRACE('the 中 AI 编程', 'mixed', 2);
CREATE TABLE mixed_docs (
  id INT PRIMARY KEY,
  title TEXT,
  body TEXT,
  FULLTEXT KEY body_idx (body) WITH PARSER mixed WITH (ngram_size=2),
  FULLTEXT KEY both_idx (title,body) WITH PARSER mixed WITH (ngram_size=2)
);
INSERT INTO mixed_docs VALUES
  (1,'Rust','Rust数据库 <guide>'),
  (2,'Databases','数据库'),
  (3,'Other',NULL);
SELECT id, FT_TOKENS(body), FT_HIGHLIGHT(body,'数据库',4)
FROM mixed_docs WHERE MATCH(body) AGAINST('数据库');
SELECT FT_TOKENS(body, 'Rust全文检索') FROM mixed_docs WHERE id=1;
```

- `FT_TOKENS(text [, parser [, n]])` accepts literal text with the process
  defaults. Supported names are `default`, `ngram`, `mixed` and `jieba`. The optional
  width applies to `ngram` and `mixed`. This preview returns case-normalized
  terms without an index collation.
- `FT_TOKENS(column [, sample])` uses the matching single-column index or
  the first available public FULLTEXT index containing the column. A sample
  lets you inspect arbitrary text under the saved settings without a write.
  Each JSON entry gives the source `text`, normalized `key`, token `position`
  and zero-based Unicode character offsets `[start,end)`. Keys can contain
  encoded collation weights. Filtered words can leave gaps in positions.
- `FT_TOKEN_TRACE` accepts the same arguments and also lists rejected
  candidates. The reason is `indexed`, `stopword`, `short_word`, `long_word`
  or `short_ngram`. Rejected candidates have a NULL key and position.
  Punctuation acts as a delimiter. In mixed text a combining mark following
  an ordinary word character stays in the word and counts toward its length.
- `FT_HIGHLIGHT(column, query [, context])` merges overlapping or adjacent
  natural-language hits, escapes HTML special characters in the source,
  and surrounds matches with `<mark>`. The optional context is a character
  count on each side of the first matched span. A no-hit preview with a
  context returns the initial characters. Omitted text is marked with an
  ellipsis. A NULL input produces NULL. Boolean operators have no special
  meaning here.

### Jieba Chinese segmentation

`WITH PARSER jieba` selects the built-in Chinese dictionary tokenizer.
Both query modes use jieba-rs 0.12.1 with its bundled dictionary, Search
expansion and HMM enabled. Each continuous CJK run is segmented separately.
Other letters, digits and underscores follow the mixed parser's word rules.
CJK tokens skip the minimum length check. The maximum length, stopwords and
column collation still apply. A Jieba index rejects `ngram_size`.

```sql
CREATE TABLE jieba_parts (
  id INT PRIMARY KEY, body TEXT,
  FULLTEXT KEY ft_body(body) WITH PARSER jieba
);
INSERT INTO jieba_parts VALUES
  (1,'驱动轴 SKF-6308'), (2,'主轴 SKF-6208'), (3,'轴承 粤B12345');
SELECT FT_TOKENS('北京大学','jieba');
SELECT id FROM jieba_parts WHERE MATCH(body) AGAINST('轴');
SELECT id FROM jieba_parts WHERE MATCH(body) AGAINST('"SKF-6308"' IN BOOLEAN MODE);
SELECT id FROM jieba_parts WHERE MATCH(body) AGAINST('粤B123*' IN BOOLEAN MODE);
```

With the default settings, the three searches return row 1, row 1 and row 3,
respectively. Only independently emitted single characters are searchable.
`驱动轴` emits `驱动` and `轴`, while `主轴` and `轴承` each emit one word.
Use a unigram index when every character must be searchable.

Natural-language search takes the union of all emitted terms. Searching for
`SKF-6308` also finds `SKF-6208` through `SKF`. Likewise, `粤B12345` can find
other rows containing `粤` alone. In boolean mode an unquoted hyphen introduces
an exclusion. A quoted phrase checks word adjacency and ignores punctuation.
Use an equality predicate on a separate code column for exact identifiers.

The per-index `query_mode` controls natural-language queries and plain
boolean operands. The default `'search'` includes dictionary subwords in
the query. The optional `'primary'` uses primary dictionary words only.
Both modes index the same Search expansions. For example, a natural
query for `变速箱` can match `变速器` through `变速` in search mode.
Primary mode requires `变速箱` for this query. A query for `变速` still
matches both words. Primary mode can miss a name split across several
words in the document, such as `北京 大学` for a query of `北京大学`.
Stopwords and length limits still apply, even if they remove every primary
word. Multiple remaining natural-language query terms still use union
semantics, including in mixed codes.

```sql
CREATE TABLE primary_parts (id INT PRIMARY KEY, body TEXT);
CREATE FULLTEXT INDEX ft_body ON primary_parts(body)
  WITH PARSER jieba WITH (query_mode='primary');
INSERT INTO primary_parts VALUES (1,'变速箱'),(2,'变速器'),(3,'变速');
SELECT id FROM primary_parts WHERE MATCH(body) AGAINST('变速箱');
SELECT FT_TOKENS(body), FT_EXPLAIN(body,'变速箱') FROM primary_parts WHERE id=1;
```

The search returns row 1. `FT_TOKENS` and `FT_TOKEN_TRACE` display the index
stream. `FT_EXPLAIN`, `FT_HIGHLIGHT`, BM25F and the initial pass of query
expansion use the index's query mode. Expansion can subsequently add
subwords from feedback documents. Quoted phrases, proximity and wildcard
verification use the same rules in both modes. See the
[Chinese search benchmark](chinese-search-benchmark.md) for measured
precision, recall and latency.

Jieba Search expansions participate in BM25 frequency and document length.
`FT_TOKENS` positions count emitted terms, including overlapping subwords.
The following boolean operations check the visible text of each candidate,
one indexed column at a time, with either value of `positions`.

- Quoted phrases use primary query words. Document subwords can match
  consecutive words if their character spans touch without overlapping,
  ignoring delimiters. Thus `"北京 大学"` matches `北京大学`, while
  `"华人 人民"` does not match `中华人民共和国`. As with default word
  phrases, leading filtered terms are skipped. Internal and trailing
  filtered words must be present.
- Proximity uses primary words in either order. Each intervening primary
  word counts once, and selecting two disjoint subwords from one primary
  word consumes two slots. Repeated words require separate spans. Highly
  ambiguous windows exceeding one million candidate steps per column
  return error 1235.
- A compound wildcard such as `粤B123*` checks adjacent complete words
  followed by the final prefix. Signs and grouping apply to the entire
  operand. A single prefix such as `B12*` can match any indexed word.

Each distinct dictionary reserves 96 MiB on first use and retains an 80 MiB
reservation while loaded. The process shares up to three recently used
dictionaries across indexes and evicts idle entries under admission pressure.
An active scan retains its dictionary until the scan completes. Provision
space for both revisions during an online rebuild. Segment buffers and a conservative
workspace estimate are admitted before each cut, including on storage workers.
The workspace estimate is 1 KiB plus 320 bytes per Unicode character
in the longest run of the stream. Insufficient memory returns error 1037. Continuous CJK runs are limited to
65,536 Unicode characters each, independent of input chunk boundaries.
Longer runs return error 1406. This bounds work between cancellation checks
without introducing artificial word boundaries. Separate runs in a large
document can each use the full limit.

Jieba indexes persist a tokenizer version. See the
[upgrade and rollback rules](changing-versions.md#jieba-fulltext-indexes)
before changing binaries.

### Jieba dictionaries and online rebuilds

A Jieba index can use the built-in `default` or `industrial` dictionary and
a user word list. The industrial profile extends the pinned default dictionary
with 52 manufacturing terms spanning motion control, bearings, fasteners,
machining and inspection. Its source is
[industrial-v1.txt](../src/storage/fulltext/industrial-v1.txt). User entries
override either profile. The same immutable snapshot applies to existing
rows, later writes, search, token diagnostics, highlighting and recovery.
See the [dictionary benchmark](jieba-dictionary-benchmark.md) for corpus-level
effects and concurrent rebuild timings.

```sql
CREATE TABLE tooling (
  id INT PRIMARY KEY, body TEXT,
  FULLTEXT KEY ft(body) WITH PARSER jieba
    WITH (query_mode='primary', dictionary='industrial',
          user_dictionary='伺服电机驱动轴:500000 智能装配单元')
);
INSERT INTO tooling VALUES
  (1,'伺服电机驱动轴'), (2,'伺服电机'), (3,'驱动轴');
SELECT id FROM tooling WHERE MATCH(body) AGAINST('伺服电机驱动轴') ORDER BY id;
SELECT FT_TOKENS(body), FT_EXPLAIN(body,'伺服电机驱动轴')
FROM tooling WHERE id=1;
SHOW CREATE TABLE tooling;
```

In this example the primary query selects row 1. A user entry is a Han word
optionally followed by a colon and an integer frequency. Whitespace separates
entries. Frequencies range from 0 through 1,000,000. Omission means 100,000.
Zero disables the dictionary entry. HMM recognition and subword expansion can
still emit text that appears in a disabled word. Frequency affects the
segmentation path and does not multiply BM25 scores. Keep exact identifiers
in separate columns. Mixed ASCII codes, whitespace inside a word, duplicate
words and punctuation are rejected. A word has 1 to 64 Han characters.
The user list accepts at most 256 words and 8,192 UTF-8 bytes, checked both
before and after normalization. These settings apply only to Jieba indexes.

#### Publishing a new version

```sql
ALTER TABLE tooling ALTER INDEX ft REBUILD WITH
  (dictionary='industrial', user_dictionary='伺服电机驱动轴:1 智能装配单元'),
  ALGORITHM=INPLACE, LOCK=NONE;
SELECT id FROM tooling WHERE MATCH(body) AGAINST('伺服电机驱动轴') ORDER BY id;
CHECK TABLE tooling EXTENDED;
```

The lower frequency in this example splits the query into `伺服电机` and `驱动轴`.
Natural-language union now selects rows 1, 2 and 3. Each definition replaces
the entire overlay. Omitted `dictionary` selects the default profile, and
omitted `user_dictionary` clears custom entries. Use `dictionary='default'`
alone to reset. A bare `ALTER TABLE tooling ALTER INDEX ft REBUILD` reuses the
current definition.

The operation targets one persistent Jieba index. It retains columns,
predicate, visibility, query mode, positions, collation and stopwords.
Before installing the private index, the DDL loads and holds both dictionary
versions. When the two versions differ, allow 80 MiB for the source and
96 MiB for loading the replacement, plus build and application memory.
If admission fails at this stage the original index remains unchanged.
The old index remains visible during backfill and concurrent DML is captured.
Prepare and publication require short exclusive metadata barriers.
`LOCK=NONE` allows DML during the build and can wait for those barriers.
The server builds all partition leaves, publishes the new tree and counter
identity together, and retires the old files and unshared counters. Failed
builds before publication preserve the source version and committed DML.
Allow room for both sets of files, counters and change logs. Use
`EXPLAIN ALTER TABLE` to inspect the plan and `information_schema.WB_DDL_JOBS`
to monitor it. Do not combine the rebuild with another ALTER action.

#### Inspecting and restoring versions

```sql
SET GLOBAL innodb_ft_aux_table='test/tooling/ft';
SELECT `KEY`, `VALUE` FROM information_schema.INNODB_FT_CONFIG;
SET GLOBAL innodb_ft_aux_table='';
```

The example assumes the table is in the `test` database. The global auxiliary
selector and its usual metadata privileges apply. The configuration lists
`dictionary`, `user_dictionary_entries`, the active `dictionary_version` and
up to four distinct previous versions, most recent first
(`dictionary_previous_1` through `dictionary_previous_4`).
The 64-hex-digit SHA-256 identifier covers the base dictionary, profile
and normalized word frequencies. Reordering entries does not change it.
A version supplied alongside a definition pins its expected contents.
An unknown pin fails before any rebuild. Use a retained digest alone
to rebuild with that revision, for example after the two statements above.

```sql
ALTER TABLE tooling ALTER INDEX ft REBUILD WITH
  (dictionary_version='f71f4a7da4d4e1197992b544de38016d2dc22aac01f16237b538dcd8351ddff2'), LOCK=NONE;
```

Restoring a version rebuilds against the current table contents. It does
not undo committed rows. Physical snapshots contain the whole retained
history. `SHOW CREATE TABLE` includes only the active definition and pin.
Keep exported definitions for longer retention and logical restores.

#### Loading a local word list

The [dictionary tool](../scripts/jieba_dictionary.py) emits SQL on stdout.
It reads a UTF-8 file with one word per line, optional frequency and optional
part-of-speech tag. It ignores the tag, blank lines and lines beginning with
`#`. The server never opens client paths. Review the generated statement
before executing it. Dictionary contents can appear in DDL, logs and backups.

```sh
printf '%s\n' '伺服电机驱动轴 500000 n' '智能装配单元' > /tmp/tooling.txt
python3 scripts/jieba_dictionary.py --table test.tooling --index ft \
  --profile industrial --file /tmp/tooling.txt
```

### Mixed text and literal snippets

Use separate columns when words and CJK character sequences need different
tokenizers. The following example requires an English keyword in the title
and a Chinese substring in the body. Boolean ngram matching supplies
candidates. A literal recheck excludes punctuation-separated matches.
The snippet comes from the visible body. LOCATE and SUBSTRING use one-based
character positions, independent of stored token positions.

```sql
CREATE TABLE guides (
  id INT PRIMARY KEY,
  title TEXT,
  body TEXT,
  FULLTEXT KEY words (title),
  FULLTEXT KEY grams (body) WITH PARSER ngram
);
INSERT INTO guides VALUES
  (1, 'Index guide', '使用全文检索功能'),
  (2, 'Index guide', '使用全文，文检索功能'),
  (3, 'Index notes', NULL);

SELECT id, LOCATE('全文检索', body) AS first_char,
       SUBSTRING(body, LOCATE('全文检索', body), CHAR_LENGTH('全文检索')) AS snippet
FROM guides
WHERE MATCH(title) AGAINST('guide')
  AND MATCH(body) AGAINST('全文检索' IN BOOLEAN MODE)
  AND LOCATE('全文检索', body) > 0
ORDER BY id;
```

Only row 1 has the contiguous phrase, starting at character 3. This example
uses the literal query length. Collation equivalence can change character
counts. Do not infer original boundaries from normalized terms. Escape raw
snippets in applications that present them as markup.

## Per-index configuration

Use `WITH (...)` after the key or parser to override process defaults.
Inline keys, CREATE FULLTEXT INDEX and ALTER TABLE ADD FULLTEXT accept this
wodenbase extension. SHOW CREATE TABLE prints the frozen settings.

```sql
CREATE TABLE notes (
  id INT PRIMARY KEY,
  note TEXT,
  summary TEXT,
  FULLTEXT KEY words (note)
    WITH (min_token_size=2, max_token_size=80, positions=0,
          stopword_list='draft internal'),
  FULLTEXT KEY grams (summary) WITH PARSER ngram
    WITH (ngram_size=3, stopwords=0)
);
SHOW CREATE TABLE notes;
```

- `min_token_size` and `max_token_size` control words in the default and
  mixed parsers and non-CJK words in Jieba. The Jieba maximum also applies
  to CJK words. `ngram_size` controls grams in the ngram and mixed parsers. Widths use the same ranges as
  process defaults.
- `query_mode='search'` (default) and `query_mode='primary'` are valid only
  for Jieba. `SHOW CREATE TABLE` omits the default. With a selected FULLTEXT
  index, `INFORMATION_SCHEMA.INNODB_FT_CONFIG` reports its Jieba query mode.
- `positions` and `stopwords` accept 1/0, ON/OFF and TRUE/FALSE.
  `position_gap` controls the separation of columns.
- `stopword_list` replaces the built-in list and enables filtering for
  that index. Supply a nonempty, whitespace-separated string of up to
  2,048 bytes and 128 distinct words consisting of letters, digits or
  underscores. The index stores a sorted, deduplicated dictionary and
  compares it under its collation. A custom list cannot accompany
  `stopwords=0`.
- Unknown, duplicate and incompatible options are rejected. Rebuild an
  index to change its tokenizer.

## Ranking and configuration

BM25 uses posting term frequency and document length, together with document
count, total token length and term document frequencies from the whole visible
corpus. A bounded cache holds corpus totals and document frequencies for
the requested terms. Its key includes the table definition, column set,
tokenizer, read snapshot, explicit partitions and query terms. Closing the
database releases its entries. On a cache miss, an ordinary current read
fetches [transactional counters](#transactional-scoring-statistics).
Historical reads and snapshots taken before index publication can require
a [scan of visible rows](#execution-paths-and-limits). `ANALYZE TABLE`
updates optimizer cost estimates without initializing BM25 counters.

Scores do not promise numeric equality with MySQL. Complete and partial
indexes share the same snapshot baseline; filtering candidates does not
redefine the corpus. Empty and NULL documents count towards the document
count. Positive mean lengths below one are preserved. For example, one
indexed word across four documents gives a mean of 0.25.

A query containing only `~` operands returns no matches. Soft-negative operands
are applied after positive optional clauses, regardless of their text order;
required clauses retain their matching rows.

The default tokenizer keeps combining accents inside words. Precomposed and
decomposed spellings match when the indexed collation considers them equal;
accent-sensitive and binary collations retain their comparison distinctions.
Rebuild older FULLTEXT indexes containing decomposed text after upgrading
(`OPTIMIZE TABLE table_name` or drop and recreate the FULLTEXT index), so existing
postings use the corrected word boundaries. The persistent posting format is unchanged.

Term equality uses the indexed column's collation, including case and accent
sensitivity. Index construction, writes, natural-language searches, boolean
terms, phrases, and wildcard prefixes share the same normalization rules.

The `WB_FT_MIN_TOKEN_SIZE`, `WB_FT_MAX_TOKEN_SIZE`, `WB_FT_NGRAM_SIZE`,
`WB_FT_STOPWORDS`, `WB_FT_POSITIONS`, and `WB_FT_POSITION_GAP` process
defaults are captured in each new index. Later process-default changes do not
change that index's key encoding or tokenizer. Token widths and the position
gap must be integers from 1 through 4,294,967,295. The minimum token size
must not exceed the maximum. Invalid sizes prevent startup. Read-only global variables
`innodb_ft_min_token_size`, `innodb_ft_max_token_size`,
`innodb_ft_enable_stopword`, and `ngram_token_size` expose the defaults used
by new indexes. `ft_min_word_len` and `ft_max_word_len` are aliases for the
same defaults; they do not describe a separate MyISAM tokenizer. `IGNORE INDEX`
does not hide the FULLTEXT index required by a natural-language `MATCH`.
Boolean mode honors JOIN-scope index hints and reports 1191 when they exclude
all equivalent indexes, including for single-table locking reads. A hint
cannot switch the tokenizer. GROUP BY and ORDER BY hints do not exclude it.
The inter-column position gap
is at least one. Filtered stopwords and out-of-range words retain their original
word offsets. The default tokenizer ignores leading filtered words in a
phrase and checks internal and trailing filtered words against the visible
text. For example, `"cat the"` cannot match `cat dog`. A phrase with no
searchable terms cannot supply candidates. Indexes without stored positions
verify phrases against
visible row text. `WB_FT_BM25_K1` and `WB_FT_BM25_B` configure process-wide
ranking parameters, defaulting to 1.2 and 0.75.

Document lengths, term frequencies, and stored token positions use unsigned
64-bit values.
Writes and index builds return error 1690 when a document exceeds these
limits. They do not saturate or
wrap positions into an invalid posting or a cross-column phrase match.

Normalized terms are limited to 4 KiB. A larger term returns error 1118.
Position streams longer than 3,584 bytes are split across ordered records
in the same index. Ordinary scoring reads only the posting header. A
phrase scan reads the fragments using the same MVCC snapshot and validates
the length, order, checksum and position deltas before use. The diagnostic
table reports one logical posting per term and document. Scoring counters
use the same 4 KiB normalized term limit. Internal keys cannot be truncated by
`INSERT IGNORE` or non-strict SQL modes.

### BM25F and score details

```sql
SELECT id, BM25F('Rust 数据库', title, 2.0, body, 1.0) AS relevance
FROM mixed_docs
WHERE MATCH(title,body) AGAINST('Rust 数据库')
ORDER BY relevance DESC, id LIMIT 10;
SELECT id, FT_EXPLAIN(title,body,'Rust 数据库') AS details
FROM mixed_docs ORDER BY id;
```

`BM25F(query, field, weight, field, weight [, ...])` requires a matching
composite FULLTEXT index. For each distinct query term, it computes
`F = sum(weight_i * tf_i / (1 - b + b * len_i / avglen_i))` across fields
containing the term. The contribution is
`IDF * (k1 + 1) * F / (k1 + F)`, or zero for zero F. Document frequency
counts a document once across the indexed fields. An empty or NULL field
contributes zero tokens and its document still counts toward the mean.
Weights must be finite and non-negative, with at least one positive value.
A NULL query or weight returns NULL.

`FT_EXPLAIN(column [, column ...], query)` returns the natural-language
BM25 score as JSON, including the chosen index, corpus size, document
length, mean length, parameters, distinct term keys, tf, df, idf and
individual contributions. It explains the ordinary unweighted `MATCH`.

These indexed functions operate on one base table per query block.
Scoring functions require a consistent read without row security. A
composite score reads the visible corpus once for the current query text
to compute field lengths and document frequencies. Repeating a constant
query shares this state within the query block. WHERE filters do not
narrow the corpus. Explicit partitions do. Use a restricting `MATCH`
predicate to reduce the number of rows scored.

### Inspecting term contributions

A natural-language query sums the BM25 scores of distinct indexed terms.
To see the contributions for a result, project single-term searches over
the same columns and read view. A missing term contributes zero. This
decomposition applies to natural-language terms without query expansion.

```sql
SELECT id,
       MATCH(title, body) AGAINST('database') AS database_score,
       MATCH(title, body) AGAINST('systems') AS systems_score,
       MATCH(title, body) AGAINST('database systems') AS total_score
FROM articles ORDER BY id;
```

### Weighting individual fields

To give a title twice the weight of a body, use two additional single-column
indexes and combine the two BM25 scores. This example uses the articles table
above. Each field has its own document lengths and term statistics.

```sql
CREATE FULLTEXT INDEX ft_title ON articles(title);
CREATE FULLTEXT INDEX ft_body ON articles(body);

SELECT id, 2 * MATCH(title) AGAINST('guide')
           + MATCH(body) AGAINST('database') AS relevance
FROM articles
WHERE MATCH(title) AGAINST('guide') OR MATCH(body) AGAINST('database')
ORDER BY relevance DESC, id;
```

To combine ranks instead of absolute scores, use
[reciprocal rank fusion](hybrid-search.md). Keep a deterministic secondary
key in each branch. The details column exposes each branch's rank and
contribution. Branch limits determine which documents can participate.

```sql
SELECT r.* FROM (
  (SELECT id FROM articles WHERE MATCH(title) AGAINST('guide')
   ORDER BY MATCH(title) AGAINST('guide') DESC, id LIMIT 20) AS headings
  RRF
  (SELECT id FROM articles WHERE MATCH(body) AGAINST('database')
   ORDER BY MATCH(body) AGAINST('database') DESC, id LIMIT 20) AS contents
  WITH(RANK_CONSTANT=60, WEIGHTS=(2.0,1.0), SCORE_DETAILS=TRUE)
) AS r ORDER BY r.rrf_score DESC, r.id;
```

## Transactional scoring statistics

BM25 uses the complete visible table corpus, including rows excluded from a
partial FULLTEXT index. Compatible indexes over the same column set and
persisted tokenizer configuration share a corpus identity. Document count,
total token count and each term's document frequency are maintained
incrementally in internal MVCC counter rows. A document contributes once to a
term's frequency, even when the term repeats or appears in multiple columns.
NULL and empty documents still contribute to the document count.

Counters are written in the data transaction and participate in savepoints,
rollback, XA, WAL recovery, physical replication, checkpoints and backups.
Readers see counters from their own statement or transaction snapshot,
including their own writes. Changing only a partial-index predicate column
does not change the corpus. Index creation initializes new counters, so the
first query need not scan user rows to populate them.

For a current view without uncommitted changes, a cache miss reads the
corpus totals and only the requested terms' document frequencies. Inside a
write transaction, scoring combines the snapshot counters with that
transaction's modified document versions. This extra work scales with its
own changes and preserves RR, savepoint and read-your-writes semantics
without scanning unrelated rows.

Statistics space and write cost depend on the token vocabulary. Each
physical partition can have up to 65 counter rows per distinct query term.
Transactions use 64 shards, and an online index build can add one baseline
shard. The document count and total token count share a separate set of up
to 65 rows per partition. Different tokenizer configurations retain separate
corpora.

For a new online FULLTEXT corpus, the builder holds its original read
snapshot while it writes shard 64 in private transactions. A budget of
2,048 counter reservations per transaction bounds lock cleanup even for
a single document with many distinct terms. Concurrent DML maintains
shards 0 through 63 in its own transactions. Queries continue using the
published index until cutover. Cancellation or recovery discards the
unpublished index and retires its counter family. See the
[online rebuild measurements](jieba-dictionary-benchmark.md#online-rebuild-tail-latency).

Index builds, physical rewrites and partition exchanges retain a publication
fence. A snapshot older than that fence uses the visible-document oracle,
including rows removed before the index was built. It does not read a newer
corpus as though it existed in the old snapshot. The normal current-view
statistics path remains incremental.

Temporary FULLTEXT tables keep their counters in session temporary storage,
with the owning table's storage and undo quotas. Temporary counters are
removed with DROP/TRUNCATE and are not persisted or replicated.

## Execution paths and limits

Ordinary nonpartitioned queries scan B-tree inverted postings. Membership-only
queries skip scoring state, and phrase clauses share posting and position
caches across repeated terms. Multi-column indexing prevents phrases from
crossing column boundaries.

A current, restricting `MATCH` over complete partition-local indexes reads
one physical partition at a time. Equal local row identifiers in different
partitions represent different documents. `PARTITION (...)` explicitly limits
the scoring corpus. Ordinary WHERE pruning only narrows candidates.
Membership-only LIMIT queries with one term or one positive prefix can pull
bounded batches. Prefix scoring accumulates only the terms present in each
candidate. Posting batches and candidate sets are subject to memory admission.

Historical reads, snapshots predating publication, incomplete partial index
coverage and some partitioned plans (including score-only projections and
locking reads) use visible documents. This costs a corpus scan. The fallback
counts all words but retains only query terms and checks phrases in the
original text. A document excluded by a partial index needs no physical
posting to participate. Writes still maintain partition-local postings for
indexed rows even when a search scans visible text. An admission failure
returns an error.

`MATCH` supports UPDATE assignments, UPDATE and DELETE filtering and ordering,
ordinary JOIN filtering, score projection and ordering. After a row lock wait,
the write checks the current document again. A changed ordering can trigger
a fresh selection. For single-table locking reads, ORDER BY can reference
a projected score alias. Aggregates such as `MAX(MATCH(...))` are valid in
HAVING. When all MATCH columns are grouping keys, a direct grouped MATCH
uses the maximum member score. Use an explicit aggregate when grouping
by another column.

`FOR UPDATE` and `FOR SHARE` support MATCH against base-table fields.
A locking join binds each score to one source alias and row address,
including self-joins. Rechecking after a lock wait rebuilds both the row
set and scores. A NULL-extended source contributes zero. The existing
locking-join restrictions on derived sources and explicit partitions apply.

Standalone `CREATE FULLTEXT INDEX` and supported index-only `ALTER TABLE`
additions allow concurrent DML by default and with `LOCK=NONE`. During
[online index creation](statement/ddl/create-index.md), the engine captures
concurrent changes and builds the scoring baseline for each new corpus
before publishing the index. Preparation and publication briefly block
writers.

Offline ADD FULLTEXT builds hold an exclusive table barrier for the build.
Concurrent readers and writers may wait or receive a lock timeout; this path
does not promise MySQL's concurrent-reader behavior during an InnoDB FTS build.

Online `OPTIMIZE TABLE` on partitioned tables rebuilds their partition-local
FULLTEXT indexes and corpus statistics. Immutable backup queries support
filtering and score projection. [OPTIMIZE TABLE](statement/admin/optimize-table.md) ·
[FULLTEXT backup queries](backup-and-recovery.md#51-fulltext-queries)

## Persistence and failures

FULLTEXT indexes are important persistent objects. Their posting B-trees,
scoring payloads, persisted corpus counters, tokenizer configuration and positional data participate in
transactional maintenance, checkpoints, backup and recovery. The ability to
reconstruct an index does not make a failed write or flush optional.

After a crash, WAL replay can restore a partially flushed initial B-tree
from its creation record. A matching metadata page alone cannot prove that
the root reached disk. If startup validation detects a missing tree or
rebuildable structural damage, a writable server can rebuild the index
from the validated heap. A persistent rebuild marker (`.idx.failed`)
keeps a required repair pending across restarts. A read-only image must
be repaired on a writable copy.

Malformed posting payloads return an index corruption error. Token, prefix,
phrase and scoring paths never silently skip malformed entries. Detected
posting corruption fences the index (`.idx.corrupt`) and preserves its files
for explicit repair or restore. An unsupported index format or a failed
device read also stops recovery. Neither authorizes automatic replacement.

## Diagnostic tables

Set `innodb_ft_aux_table='database/table'` to inspect every FULLTEXT index on a
table through `INNODB_FT_INDEX_TABLE` and `INNODB_FT_CONFIG`. The optional wodenbase
extension `database/table/index` selects one index. DOC_ID is a diagnostic
identity synthesized from storage and row identifiers and can change on row
migration; POSITION counts tokens rather than InnoDB byte offsets.

`WORD` is a normalized key and may contain collation weights. Table-wide
inspection merges equivalent word, document and position triples across
indexes. `DOC_COUNT` counts distinct document identities per word. Use the
index-qualified form to inspect one tokenizer at a time. These diagnostics
show physical records and can reflect in-progress writes. Use MATCH for
snapshot-visible results. Position segments appear as one logical posting.

### Execution diagnostics

`EXPLAIN ANALYZE` reports the observed access path (`ft_path`), the scoring
baseline (`ft_statistics`), candidate count, scoring terms, scored postings,
visible text rows and the largest recorded reservation for search state.
An operator opening multiple partitions or passes may count the same term
more than once. Reservations are admission estimates, independent of process
RSS. The JSON format groups these values in `fulltext_work`.

For a restricting MATCH ordered directly by score, TopK and TopWindow
can select the winning row addresses before reading projected text.
Secondary column ordering keeps all boundary peers. When every score is
equal and a secondary key determines the order, the executor sends the
candidates directly to the outer sort. For simple integer filters the
executor orders progressively larger batches of candidates.
It counts rows that pass the filter before stopping and retains boundary
ties across batches.
Each eligible partition supplies a local window for the final merge.
`ft_rank_goal` includes the offset. `ft_rank_rows` counts rows examined
by the ranked stream and can include the first row beyond a tie.

Large natural-language unions can merge sorted runs under the query memory
and temporary-disk quotas. `ft_path=posting_spill` identifies this route
and `ft_spill_bytes` includes intermediate runs. Each run contains only
row identities, term ordinals and contributions. The merge adds scores
in query order and releases temporary storage when the cursor closes.
Other expressions, including complex Boolean trees, can still return an
admission error if their working set exceeds the available memory.

`CHECK TABLE articles EXTENDED` also reconstructs every public FULLTEXT
index from one visible snapshot. It compares full posting keys and verifies
the sum of each partition's counter shards against original documents.
This includes documents outside partial predicates. Check the returned
message type for errors. Checks require memory for expected keys and term
counts. They do not modify counters. [REPAIR TABLE](statement/admin/repair-table.md)
can rebuild the table and its FULLTEXT data online from a readable heap.
Inspect the result rows and repeat [CHECK TABLE](statement/admin/check-table.md)
with `EXTENDED` after repair.

<a id="development-format-change"></a>

## Storage format migration

Catalog 79 adds segmented position streams and the mixed parser. Catalog
78 widened scoring keys and changed stopword normalization. Catalog 80 adds functional index settings. All catalogs
before 80 are rejected. To move data, use the old
binary with its matching data directory to export user schemas and rows
logically. Recreate them in a fresh directory with the new binary and
rebuild the FULLTEXT indexes. Preserve the old directory until the new
search results have been verified. A physical copy retains the old format.
