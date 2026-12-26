# `ST_SUBDIVIDEROWS`

## Description

Emits the immediate pieces of ST_Subdivide. Each path contains the one-based piece number. The optional vertex limit defaults to 256 and must be at least 5.

## Syntax

```sql
FROM ST_SubdivideRows(g [, max_vertices]) AS d
```

## Examples

```sql
SELECT d.path, ST_AsEWKT(d.geom) FROM ST_SubdivideRows(ST_GeomFromText('POLYGON((0 0,3 0,3 4,0 0))'),5) AS d;
```

## Notes

This table function returns a JSON path and a GEOMETRY column. Paths use one-based component numbers except for polygon ring output in ST_DumpRings. NULL and empty inputs produce zero rows. A preceding table can supply the input through an implicit or explicit LATERAL join.
