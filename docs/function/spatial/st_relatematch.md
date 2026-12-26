# `ST_RELATEMATCH`

## Description

Tests a DE-9IM matrix against a nine-character pattern.

## Syntax

```sql
ST_RelateMatch(matrix, pattern)
```

## Examples

```sql
SELECT ST_RelateMatch('0FFFFFFF2', 'T********');
```

## Notes

Use F, 0, 1 or 2 for a literal match, T for any nonempty intersection and * for any entry. Invalid matrices and patterns raise an error. SQL NULL propagates for scalar calls. This function is a wodenbase extension.
