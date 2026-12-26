# `ST_DUMP`

## Description

Expands nested collections into atomic geometries. The path of an atomic root is an empty array.

## Syntax

```sql
FROM ST_Dump(g) AS d
```

## Examples

```sql
SELECT d.path, ST_AsEWKT(d.geom) FROM ST_Dump(ST_GeomFromText('GEOMETRYCOLLECTION(POINT(0 0),LINESTRING(0 0,3 0))')) AS d;
```

## Notes

This table function returns a JSON path and a GEOMETRY column. Paths use one-based component numbers except for polygon ring output in ST_DumpRings. NULL and empty inputs produce zero rows. A preceding table can supply the input through an implicit or explicit LATERAL join.
