# `ST_DUMPSEGMENTS`

## Description

Emits consecutive two-point segments for lines and polygon rings. Points produce no segments.

## Syntax

```sql
FROM ST_DumpSegments(g) AS d
```

## Examples

```sql
SELECT d.path, ST_AsEWKT(d.geom) FROM ST_DumpSegments(ST_GeomFromText('LINESTRING(0 0,3 0,3 4)')) AS d;
```

## Notes

This table function returns a JSON path and a GEOMETRY column. Paths use one-based component numbers except for polygon ring output in ST_DumpRings. NULL and empty inputs produce zero rows. A preceding table can supply the input through an implicit or explicit LATERAL join.
