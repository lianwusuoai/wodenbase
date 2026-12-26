# `ST_NRINGS`

## Description

Counts exterior and interior polygon rings recursively. Points and lines contribute zero.

## Syntax

```sql
ST_NRings(g)
```

## Examples

```sql
SELECT ST_NRings(ST_GeomFromText('POLYGON((0 0,3 0,3 4,0 0))'));
```

## Notes

Returns INTEGER. A NULL argument returns NULL.
