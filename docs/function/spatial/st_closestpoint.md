# `ST_CLOSESTPOINT`

## Description

Returns a point on the first geometry closest to the second. Empty input returns NULL.

## Syntax

```sql
ST_ClosestPoint(a, b)
```

## Examples

```sql
SELECT ST_ClosestPoint(ST_GeomFromText('LINESTRING(0 0,3 0,3 4)'),POINT(3,2));
```

## Notes

Requires [GEOS](../../configuration.md#optional-spatial-libraries) with the corresponding reentrant API. Missing symbols raise an error. Use planar inputs with matching SRIDs. Distances and tolerances use coordinate units. Returns GEOMETRY. A NULL argument returns NULL.
