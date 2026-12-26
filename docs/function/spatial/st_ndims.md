# `ST_NDIMS`

## Description

Returns the supported coordinate dimension, 2, including for empty geometries.

## Syntax

```sql
ST_NDims(g)
```

## Examples

```sql
SELECT ST_NDims(POINT(1,2));
```

## Notes

Returns INTEGER. A NULL argument returns NULL.
