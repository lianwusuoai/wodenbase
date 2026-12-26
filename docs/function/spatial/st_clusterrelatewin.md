# `ST_CLUSTERRELATEWIN`

## Description

Labels components joined by a DE-9IM relation. For asymmetric patterns the earlier member is the left input. At most 50 million ordered pairs are admitted.

## Syntax

```sql
ST_ClusterRelateWin(g, pattern)
```

## Examples

```sql
SELECT ST_ClusterRelateWin(POINT(n,0),'T********') OVER(ORDER BY n) FROM generate_series(1,4) s(n);
```

## Notes

Use OVER (PARTITION BY ... ORDER BY ...) for a nullable integer label per row. The entire partition is used. Keep parameters constant within each partition. The scalar form returns a JSON array over the immediate members of a collection. Compare memberships across systems because label numbers can differ.
