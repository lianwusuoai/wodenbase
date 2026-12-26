# `ST_COVERSSPHEROID`

## Description

Tests inclusive geographic coverage. Point and multipoint targets use direct spherical tests. Otherwise the common gnomonic projection must put all vertices strictly inside its visible hemisphere. Unsupported extents raise an error.

## Syntax

```sql
ST_CoversSpheroid(a, b)
```

## Examples

```sql
SELECT ST_CoversSpheroid(ST_GeomFromEWKT('SRID=4326;POLYGON((2 48,3 48,3 49,2 49,2 48))'),ST_GeomFromEWKT('SRID=4326;POINT(2.5 48.5)'));
```

## Notes

Use SRID 4326. EWKT uses longitude then latitude. These extensions operate on geometry values.
