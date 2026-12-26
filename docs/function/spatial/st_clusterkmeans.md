# `ST_CLUSTERKMEANS`

## Description

Clusters two-dimensional centroids using deterministic farthest-first seeds. A positive radius can add centers. Duplicate centroids can yield fewer groups. The work limit is 50 million distance evaluations.

## Syntax

```sql
ST_ClusterKMeans(g, k [, max_radius])
```

## Examples

```sql
SELECT ST_ClusterKMeans(POINT(n,0),2) OVER(ORDER BY n) FROM generate_series(1,4) s(n);
```

## Notes

Use OVER (PARTITION BY ... ORDER BY ...) for a nullable integer label per row. The entire partition is used. Keep parameters constant within each partition. The scalar form returns a JSON array over the immediate members of a collection. Compare memberships across systems because label numbers can differ.
