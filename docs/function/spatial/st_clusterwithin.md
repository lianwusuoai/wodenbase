# `ST_CLUSTERWITHIN`

## Description

Aggregates components connected by a nonnegative distance. The result is a geometry collection of collections.

## Syntax

```sql
ST_ClusterWithin(g, distance)
```

## Examples

```sql
SELECT ST_ClusterWithin(POINT(n,0),1.1) FROM generate_series(1,3) s(n);
```

## Notes

Requires the corresponding [GEOS C API](../../configuration.md#optional-spatial-libraries). Missing symbols raise a feature error. Use planar geometries.
