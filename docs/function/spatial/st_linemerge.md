# `ST_LINEMERGE`

## Description

Joins connected lines through degree-two nodes. Set directed to 1 to preserve segment direction. The default is 0.

## Syntax

```sql
ST_LineMerge(g [, directed])
```

## Examples

```sql
SELECT ST_LineMerge(ST_GeomFromText('LINESTRING(0 0,3 0,3 4)'));
```

## Notes

Requires [GEOS](../../configuration.md#optional-spatial-libraries) with the corresponding reentrant API. Missing symbols raise an error. Use planar inputs with matching SRIDs. Distances and tolerances use coordinate units. Returns GEOMETRY. A NULL argument returns NULL.
