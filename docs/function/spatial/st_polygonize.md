# `ST_POLYGONIZE`

## Description

Aggregates planar noded linework into a collection of faces. Node crossing segments before polygonizing.

## Syntax

```sql
ST_Polygonize(g)
```

## Examples

```sql
SELECT ST_Polygonize(ST_GeomFromText('LINESTRING(0 0,0 2,2 2,2 0,0 0)'));
```

## Notes

Requires the corresponding [GEOS C API](../../configuration.md#optional-spatial-libraries). Missing symbols raise a feature error. Use planar geometries.
