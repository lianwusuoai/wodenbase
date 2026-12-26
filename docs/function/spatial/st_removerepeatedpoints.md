# `ST_REMOVEREPEATEDPOINTS`

## Description

Removes repeated coordinates using a nonnegative tolerance, zero by default. A positive tolerance can change topology.

## Syntax

```sql
ST_RemoveRepeatedPoints(g [, tolerance])
```

## Examples

```sql
SELECT ST_RemoveRepeatedPoints(ST_GeomFromText('LINESTRING(0 0,3 0,3 4)'));
```

## Notes

Requires [GEOS](../../configuration.md#optional-spatial-libraries) with the corresponding reentrant API. Missing symbols raise an error. Use planar inputs with matching SRIDs. Distances and tolerances use coordinate units. Returns GEOMETRY. A NULL argument returns NULL.
