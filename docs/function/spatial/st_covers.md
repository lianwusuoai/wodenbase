# `ST_COVERS`

## Description

Tests whether every point of b lies inside or on the boundary of a.

## Syntax

```sql
ST_Covers(a, b)
```

## Examples

```sql
SELECT ST_Covers(ST_GeomFromText('LINESTRING(0 0,1 1)'), POINT(0,0));
```

## Notes

Empty operands return 0. A spatial index can filter candidates before the exact test. Use planar geometries with matching SRIDs. SQL NULL propagates for scalar calls. This function is a wodenbase extension.
