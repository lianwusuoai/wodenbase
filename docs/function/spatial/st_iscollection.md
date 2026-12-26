# `ST_ISCOLLECTION`

## Description

Returns 1 for multi-geometries and geometry collections, including empty ones. Returns 0 for atomic geometries.

## Syntax

```sql
ST_IsCollection(g)
```

## Examples

```sql
SELECT ST_IsCollection(ST_Multi(POINT(1,2)));
```

## Notes

Returns INTEGER. A NULL argument returns NULL.
