# `ST_SIMPLIFYPRESERVETOPOLOGY`

## Description

Simplifies using a nonnegative tolerance while preserving the topology of the input geometry.

## Syntax

```sql
ST_SimplifyPreserveTopology(g, tolerance)
```

## Examples

```sql
SELECT ST_SimplifyPreserveTopology(ST_GeomFromText('POLYGON((0 0,3 0,3 4,0 0))'),0.2);
```

## Notes

Requires [GEOS](../../configuration.md#optional-spatial-libraries) with the corresponding reentrant API. Missing symbols raise an error. Use planar inputs with matching SRIDs. Distances and tolerances use coordinate units. Returns GEOMETRY. A NULL argument returns NULL.
