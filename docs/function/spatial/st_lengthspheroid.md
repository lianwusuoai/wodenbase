# `ST_LENGTHSPHEROID`

## Description

Returns the length of linear components on the WGS84 ellipsoid in metres.

## Syntax

```sql
ST_LengthSpheroid(geometry)
```

## Examples

```sql
SELECT ST_LengthSpheroid(ST_GeomFromText('LINESTRING(0 0,1 0)',4326));
```

## Notes

Sums the lengths of geodesic segments. Polygon boundaries and points contribute zero. Use SRID 4326 with latitude first in default WKT axis order. SQL NULL propagates for scalar calls. This function is a wodenbase extension.
