# `ST_AREASPHEROID`

## Description

Returns WGS84 ellipsoid area in square metres.

## Syntax

```sql
ST_AreaSpheroid(geometry)
```

## Examples

```sql
SELECT ST_AreaSpheroid(ST_GeomFromText('POLYGON((0 0,0 1,1 1,1 0,0 0))',4326));
```

## Notes

Sums polygon components, subtracting holes. Each ring uses the smaller enclosed area. Other components contribute zero. Use SRID 4326 with latitude first in default WKT axis order. SQL NULL propagates for scalar calls. This function is a wodenbase extension.
