# `ST_NPOINTS`

## Description

Counts all vertices, including closure vertices, holes and nested members. Empty input returns zero.

## Syntax

```sql
ST_NPoints(g)
```

## Examples

```sql
SELECT ST_NPoints(ST_GeomFromText('LINESTRING(0 0,3 0,3 4)'));
```

## Notes

Returns INTEGER. A NULL argument returns NULL.
