# `ST_REDUCEPRECISION`

## Description

Reduces precision with topology repair. A grid of zero uses floating precision. Narrow components may disappear.

## Syntax

```sql
ST_ReducePrecision(g, grid_size)
```

## Examples

```sql
SELECT ST_ReducePrecision(ST_GeomFromText('POLYGON((0 0,3 0,3 4,0 0))'),0.1);
```

## Notes

Requires [GEOS](../../configuration.md#optional-spatial-libraries) with the corresponding reentrant API. Missing symbols raise an error. Use planar inputs with matching SRIDs. Distances and tolerances use coordinate units. Returns GEOMETRY. A NULL argument returns NULL.
