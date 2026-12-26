# `ST_RELATE`

## Description

Computes the nine-character DE-9IM intersection matrix or tests a pattern.

## Syntax

```sql
ST_Relate(a, b [, pattern])
```

## Examples

```sql
SELECT ST_Relate(POINT(0,0), POINT(0,0));
```

## Notes

Rows and columns represent interior, boundary and exterior in that order. F means empty. Dimensions use 0, 1 and 2. With a pattern the result is an integer. See [ST_RelateMatch](st_relatematch.md). Use planar geometries with matching SRIDs. SQL NULL propagates for scalar calls. This function is a wodenbase extension.
