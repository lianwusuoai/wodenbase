# `ST_MULTI`

## Description

Wraps atomic geometries in their corresponding multi type. Existing collections are returned unchanged.

## Syntax

```sql
ST_Multi(g)
```

## Examples

```sql
SELECT ST_Multi(POINT(1,2));
```

## Notes

Returns GEOMETRY. A NULL argument returns NULL.
