# `ST_DUMPPOINTS`

## Description

Emits vertices in storage order including the final closure vertex. A single point has path [1].

## Syntax

```sql
FROM ST_DumpPoints(g) AS d
```

## Examples

```sql
SELECT d.path, ST_AsEWKT(d.geom) FROM ST_DumpPoints(ST_GeomFromText('POLYGON((0 0,3 0,3 4,0 0))')) AS d;
```

## Notes

This table function returns a JSON path and a GEOMETRY column. Paths use one-based component numbers except for polygon ring output in ST_DumpRings. NULL and empty inputs produce zero rows. A preceding table can supply the input through an implicit or explicit LATERAL join.
