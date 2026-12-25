# JSON_TABLE

JSON_TABLE is a table function that expands a JSON value into typed SQL rows.
It is implicitly lateral: its input may refer to preceding FROM sources. An alias
is required. It is separate from scalar JSON functions and is a wodenbase-supported
MySQL compatibility surface.

## Syntax

```sql
JSON_TABLE(document, row_path COLUMNS (
  name FOR ORDINALITY,
  name type PATH column_path [empty_action] [error_action],
  name type EXISTS PATH column_path,
  NESTED [PATH] nested_path COLUMNS (...)
)) AS alias
```

The EMPTY/ERROR spelling for a value column is:
`[NULL ON EMPTY | ERROR ON EMPTY | DEFAULT json_literal ON EMPTY]`
followed by `[NULL ON ERROR | ERROR ON ERROR | DEFAULT json_literal ON ERROR]`.
Both default to NULL. Defaults are JSON literals inside SQL strings, for example
`DEFAULT '7'` or `DEFAULT '"unknown"'`. Invalid documents and paths are errors;
ON ERROR is not a catch-all for malformed SQL or paths. Value conversion follows
the declared SQL type and SQL mode; conversion diagnostics can still be emitted.

Character columns can specify `CHARACTER SET` and `COLLATE` before
`PATH` or `EXISTS PATH`, including inside `NESTED` clauses. A character
set without a collation uses its default collation. An incompatible pair
raises an error. The declared collation is visible through derived tables
and views.

```sql
SELECT j.code, COLLATION(j.code), j.code = 'a'
FROM JSON_TABLE('[{"code":"A"}]', '$[*]' COLUMNS (
  code VARCHAR(8) CHARACTER SET utf8mb4 COLLATE utf8mb4_bin PATH '$.code'
)) AS j;
-- A, utf8mb4_bin, 0
```

## Complete example

```sql
SELECT j.ord, j.id, j.has_tags, j.tag, j.missing
FROM JSON_TABLE(
  '[{"id":1,"tags":["x","y"]},{"id":2}]',
  '$[*]' COLUMNS (
    ord FOR ORDINALITY,
    id INT PATH '$.id',
    has_tags INT EXISTS PATH '$.tags',
    missing INT PATH '$.missing' DEFAULT '7' ON EMPTY,
    NESTED PATH '$.tags[*]' COLUMNS (tag VARCHAR(10) PATH '$')
  )
) AS j ORDER BY j.ord, j.tag;
```

Rows are `(1,1,1,'x',7)`, `(1,1,1,'y',7)`, `(2,2,0,NULL,7)`.
FOR ORDINALITY starts at 1 for each applicable path expansion. A missing nested
path produces a NULL-complemented row. Sibling NESTED paths produce a union of
rows, with the other sibling's columns NULL; they do not form a Cartesian product.
An empty top-level array with `$[*]` produces no rows. A JSON null scalar maps to
SQL NULL; a missing path uses ON EMPTY instead.

```sql
SELECT j.a, j.b
FROM JSON_TABLE('{"a":[1,2],"b":[3]}', '$' COLUMNS (
  NESTED PATH '$.a[*]' COLUMNS(a INT PATH '$'),
  NESTED PATH '$.b[*]' COLUMNS(b INT PATH '$')
)) AS j;
-- Rows: (1,NULL), (2,NULL), (NULL,3); order is illustrative.

SELECT j.v
FROM JSON_TABLE('[{"x":"bad"},{}]', '$[*]' COLUMNS (
  v INT PATH '$.x' DEFAULT '-2' ON EMPTY DEFAULT '-1' ON ERROR
)) AS j;
-- -1, -2 in input order; add ORDER BY for an ordered result contract.
```

## Lateral input and boundaries

```sql
SELECT d.id, j.v
FROM (SELECT 1 AS id, '[10,20]' AS payload) AS d,
JSON_TABLE(d.payload, '$[*]' COLUMNS(v INT PATH '$')) AS j
ORDER BY d.id, j.v;
```

Only preceding sources are available to the lateral input. Do not infer arbitrary
LATERAL join shapes or recursive references from this capability. Duplicate column
names, invalid paths/types and unsupported column options fail explicitly. JSON
paths and scalar conversion follow the [JSON reference](function/json/README.md).
JSON_TABLE rows participate in ordinary joins, filtering, aggregation and memory
admission. A set-operation branch can join a preceding table to
`JSON_TABLE`. For an INNER, CROSS or LEFT join to a deterministic
`JSON_TABLE`, the engine can apply predicates on the preceding base table
before evaluating the document. For example, in the following query only
active documents need to be expanded. The condition on `j.v` still applies
to individual expanded rows.

```sql
CREATE TABLE lateral_docs (id INT PRIMARY KEY, active INT, payload JSON);
INSERT INTO lateral_docs VALUES (1, 1, '[-1,2]'), (2, 0, '[3]');

SELECT d.id, j.v
FROM lateral_docs AS d
JOIN JSON_TABLE(d.payload, '$[*]' COLUMNS(v INT PATH '$')) AS j
WHERE d.active = 1 AND j.v > 0;
-- Returns (1, 2).

DROP TABLE lateral_docs;
```

Filtering can skip document evaluation and conversion errors for excluded
rows. It does not skip validation of the declared columns or paths.
JSON_TABLE is not a persistent table and cannot be a DML target.

## Streaming results

A single deterministic lateral join can expand its input on demand. This
includes simple field projections, ordinality, nested paths and eligible
LEFT JOIN conditions. A projection that needs charset conversion or a
query that needs grouping, sorting or duplicate elimination can still
require materialization.

An unordered UNION ALL can return rows from an earlier branch before
reading later branches. Column metadata is resolved before delivery.
A document or conversion error can therefore arrive after some rows
have been read. Clients must check for errors through the end of the
result and discard partial results if the statement fails.

## Validation and conversions

The row path, column paths and all NESTED paths are checked even when
the input is SQL NULL or the row path matches nothing. Unused DEFAULT
values retain lazy validation. A matched JSON null yields SQL NULL even
for a JSON output column. EXISTS still reports a match.

Integer columns accept integer strings. A quoted fractional or exponential
number invokes ON ERROR, while numeric JSON values use numeric conversion.
Binary widths count bytes. Character widths count characters. A SET value
must consist of declared members and an ENUM label must match a declared
value. Unsupported declarations such as GEOMETRY or VECTOR raise an error.
