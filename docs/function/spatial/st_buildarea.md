# `ST_BUILDAREA`

## Description

Builds polygonal area from closed linework. Nested rings can form holes.

## Syntax

```sql
ST_BuildArea(g)
```

## Examples

```sql
SELECT ST_BuildArea(ST_GeomFromText('LINESTRING(0 0,0 2,2 2,2 0,0 0)'));
```

## Notes

Requires the corresponding [GEOS C API](../../configuration.md#optional-spatial-libraries). Missing symbols raise a feature error. Use planar geometries.
