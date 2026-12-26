# `ST_CLUSTERINTERSECTINGWIN`

## Description

Labels connected components of intersecting geometries.

## Syntax

```sql
ST_ClusterIntersectingWin(g)
```

## Examples

```sql
SELECT ST_ClusterIntersectingWin(POINT(n,0)) OVER(ORDER BY n) FROM generate_series(1,4) s(n);
```

## Notes

Use OVER (PARTITION BY ... ORDER BY ...) for a nullable integer label per row. The entire partition is used. Keep parameters constant within each partition. The scalar form returns a JSON array over the immediate members of a collection. Compare memberships across systems because label numbers can differ. Requires the corresponding [GEOS C API](../../configuration.md#optional-spatial-libraries). Missing symbols raise a feature error. Use planar geometries.
