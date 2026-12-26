# `ST_CLUSTERINTERSECTING`

## Description

Aggregates intersecting components into a geometry collection of collections.

## Syntax

```sql
ST_ClusterIntersecting(g)
```

## Examples

```sql
SELECT ST_ClusterIntersecting(POINT(n,0)) FROM generate_series(1,3) s(n);
```

## Notes

Requires the corresponding [GEOS C API](../../configuration.md#optional-spatial-libraries). Missing symbols raise a feature error. Use planar geometries.
