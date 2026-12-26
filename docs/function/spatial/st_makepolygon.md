# `ST_MAKEPOLYGON`

## Description

Builds a polygon from a closed LineString with at least four vertices. Check topology separately with ST_IsValid.

## Syntax

```sql
ST_MakePolygon(shell)
```

## Examples

```sql
SELECT ST_MakePolygon(ST_GeomFromText('LINESTRING(0 0,3 0,3 4,0 0)'));
```

## Notes

Use planar inputs with matching SRIDs. Distances and tolerances use coordinate units. Returns GEOMETRY. A NULL argument returns NULL.
