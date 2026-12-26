# `ST_ISRING`

## Description

Returns 1 for a simple closed LineString and 0 for other LineStrings. Other types raise an error.

## Syntax

```sql
ST_IsRing(line)
```

## Examples

```sql
SELECT ST_IsRing(ST_GeomFromText('LINESTRING(0 0,3 0,3 4,0 0)'));
```

## Notes

Use planar inputs with matching SRIDs. Distances and tolerances use coordinate units. Returns INTEGER. A NULL argument returns NULL.
