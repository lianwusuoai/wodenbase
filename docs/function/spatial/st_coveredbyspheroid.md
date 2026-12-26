# `ST_COVEREDBYSPHEROID`

## Description

Tests inclusive geographic coverage with the operands reversed. Point and multipoint targets use direct spherical tests. Otherwise the operands must fit the same gnomonic projection. Empty geometries return 0.

## Syntax

```sql
ST_CoveredBySpheroid(a, b)
```

## Examples

```sql
SELECT ST_CoveredBySpheroid(ST_GeomFromEWKT('SRID=4326;POINT(2.5 48.5)'),ST_GeomFromEWKT('SRID=4326;POLYGON((2 48,3 48,3 49,2 49,2 48))'));
```

## Notes

Use SRID 4326. EWKT uses longitude then latitude. These extensions operate on geometry values.
