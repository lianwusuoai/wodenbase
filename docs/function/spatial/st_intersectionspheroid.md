# `ST_INTERSECTIONSPHEROID`

## Description

Intersects both geometries in the UTM zone selected from their combined envelope. Returns an approximate local overlay in SRID 4326.

## Syntax

```sql
ST_IntersectionSpheroid(a, b)
```

## Examples

```sql
SELECT ST_IntersectionSpheroid(ST_GeomFromEWKT('SRID=4326;POLYGON((2 48,3 48,3 49,2 49,2 48))'),ST_GeomFromEWKT('SRID=4326;POINT(2.5 48.5)'));
```

## Notes

Use SRID 4326. EWKT uses longitude then latitude. These extensions operate on geometry values. Requires PROJ and GEOS. The combined input must span at most 6 degrees longitude and 8 degrees latitude between 80 S and 84 N. Split antimeridian inputs before use.
