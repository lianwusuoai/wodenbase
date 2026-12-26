# `ST_SNAP`

## Description

Snaps to nearby reference vertices within a nonnegative tolerance. GEOS may omit unsafe snaps.

## Syntax

```sql
ST_Snap(g, reference, tolerance)
```

## Examples

```sql
SELECT ST_Snap(ST_GeomFromText('LINESTRING(0 0,3 0,3 4)'),POINT(3,0.1),0.2);
```

## Notes

Requires [GEOS](../../configuration.md#optional-spatial-libraries) with the corresponding reentrant API. Missing symbols raise an error. Use planar inputs with matching SRIDs. Distances and tolerances use coordinate units. Returns GEOMETRY. A NULL argument returns NULL.
