# `ST_LINELOCATEPOINT`

## Description

Returns the fraction of LineString length at the closest location. The first minimum wins. A zero-length line returns 0 and an empty line returns NULL.

## Syntax

```sql
ST_LineLocatePoint(line, point)
```

## Examples

```sql
SELECT ST_LineLocatePoint(ST_GeomFromText('LINESTRING(0 0,3 0,3 4)'),POINT(3,1));
```

## Notes

Use planar inputs with matching SRIDs. Distances and tolerances use coordinate units. Returns DOUBLE. A NULL argument returns NULL.
