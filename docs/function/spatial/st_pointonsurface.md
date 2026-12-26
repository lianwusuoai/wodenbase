# `ST_POINTONSURFACE`

## Description

Returns a representative interior point of a nonempty geometry. Empty input returns NULL. Multiple valid choices may exist.

## Syntax

```sql
ST_PointOnSurface(g)
```

## Examples

```sql
SELECT ST_PointOnSurface(ST_GeomFromText('POLYGON((0 0,3 0,3 4,0 0))'));
```

## Notes

Use planar inputs with matching SRIDs. Distances and tolerances use coordinate units. Returns GEOMETRY. A NULL argument returns NULL.
