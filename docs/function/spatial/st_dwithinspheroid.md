# `ST_DWITHINSPHEROID`

## Description

Tests an inclusive WGS84 ellipsoid distance bound in metres.

## Syntax

```sql
ST_DWithinSpheroid(a, b, metres)
```

## Examples

```sql
SELECT ST_DWithinSpheroid(ST_GeomFromText('POINT(0 179.99)',4326), ST_GeomFromText('POINT(0 -179.99)',4326), 3000);
```

## Notes

Accepts all geometry subtypes, including polygon holes and mixed collections.
The same edge and distance conventions apply as for
[ST_DistanceSpheroid](st_distancespheroid.md). Empty inputs return 0. The radius must be finite and nonnegative. A [spatial index](../../spatial-indexes.md#wgs84-radius-searches) can accelerate filters and joins. Use SRID 4326 with latitude first in default WKT axis order. SQL NULL propagates for scalar calls. This function is a wodenbase extension.
