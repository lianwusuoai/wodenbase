# `ST_DUMPRINGS`

## Description

Emits one polygon per ring of a Polygon. The exterior ring has path [0] and holes start at [1].

## Syntax

```sql
FROM ST_DumpRings(g) AS d
```

## Examples

```sql
SELECT d.path, ST_AsEWKT(d.geom) FROM ST_DumpRings(ST_GeomFromText('POLYGON((0 0,3 0,3 4,0 0))')) AS d;
```

## Notes

This table function returns a JSON path and a GEOMETRY column. Paths use one-based component numbers except for polygon ring output in ST_DumpRings. NULL and empty inputs produce zero rows. A preceding table can supply the input through an implicit or explicit LATERAL join.
