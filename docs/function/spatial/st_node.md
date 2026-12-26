# `ST_NODE`

## Description

Nodes planar linework at intersections and dissolves duplicate segments.

## Syntax

```sql
ST_Node(g)
```

## Examples

```sql
SELECT ST_Node(ST_GeomFromText('LINESTRING(0 0,2 2)'));
```

## Notes

Requires the corresponding [GEOS C API](../../configuration.md#optional-spatial-libraries). Missing symbols raise a feature error. Use planar geometries.
