# `ST_DISTANCESPHEROID`

## Description

Returns WGS84 spheroid distance in metres between two geographies encoded as SRID 4326 geometries.

## Syntax

```sql
ST_DistanceSpheroid(a, b)
```

## Examples

```sql
SELECT ST_DistanceSpheroid(ST_GeomFromText('POINT(0 0)',4326), ST_GeomFromText('POINT(0 1)',4326));
```

```sql
SELECT ST_DistanceSpheroid(ST_GeomFromText('POINT(61 0)',4326),
                          ST_GeomFromText('LINESTRING(60 -45,60 45)',4326));
```

The result is about 757228.528 metres. The line curves north of both endpoints.

## Notes

Accepts points, lines, polygons with holes, their multi types and geometry
collections. An empty input returns NULL. Point sets use the minimum over
WGS84 inverse distances. For linear and areal components, edge contacts,
containment and closest locations use shorter great-circle arcs. The final
inverse distance between those locations uses the WGS84 ellipsoid.
This convention can differ from minimizing distance along an ellipsoidal
geodesic. Antipodal edge endpoints are ambiguous and raise an error.

[Spatial indexes](../../spatial-indexes.md#wgs84-radius-searches) can
accelerate upper bounds and ascending nearest-neighbor orders with LIMIT.

Use SRID 4326 with latitude first in default WKT axis order. SQL NULL propagates for scalar calls. This function is a wodenbase extension.
