# `ST_INTERSECTSSPHEROID`

## Description

Tests spherical contact with a 0.00001 metre tolerance using minor arcs and the WGS84 mean radius. Empty geometries return 0. The spatial index supplies candidates for a constant probe.

## Syntax

```sql
ST_IntersectsSpheroid(a, b)
```

## Examples

```sql
SELECT ST_IntersectsSpheroid(ST_GeomFromEWKT('SRID=4326;POLYGON((2 48,3 48,3 49,2 49,2 48))'),ST_GeomFromEWKT('SRID=4326;POINT(2.5 48.5)'));
```

## Notes

Use SRID 4326. EWKT uses longitude then latitude. These extensions operate on geometry values.
