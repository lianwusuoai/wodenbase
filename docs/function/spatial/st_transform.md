# `ST_TRANSFORM`

## Description

Transforms a geometry to the target spatial reference system.

## Syntax

```sql
ST_TRANSFORM(geometry, target_srid)
```

## Parameters

| Parameter | Required | Accepted Types | Description |
| --- | --- | --- | --- |
| `geometry` | Yes | GEOMETRY with a valid SRID | The source geometry |
| `target_srid` | Yes | Non-negative integer | The target spatial reference system |

## Return Value

Returns a GEOMETRY value; returns `NULL` when any required argument is `NULL`.

## Examples

```sql
SELECT ST_ASTEXT(ST_TRANSFORM(ST_GEOMFROMTEXT('POINT(39.9 116.4)',4326),3857));
```

Result: `POINT(12957588.728337044 4851421.1751833595)` (floating-point formatting may vary in the last digits).

## Notes

- EPSG:4326 uses latitude/longitude axis order for WKT input and default WKT output here. GeoJSON instead supplies longitude/latitude coordinates. Use an explicit SRID-aware constructor to avoid confusing Cartesian POINT coordinates with geographic axes.

- Identity and EPSG:4326 to/from EPSG:3857 are built in. At the poles the forward Web Mercator conversion returns NULL. Additional registered EPSG pairs with projected or degree axes require [PROJ](../../configuration.md#optional-spatial-libraries) and its CRS database. A third options argument returns error 1582.
- See [spatial inputs and diagnostics](README.md#spatial-inputs-and-diagnostics) for encoding, SRID, empty-geometry, and geometry-type rules.

## Related Functions

[`ST_X`](st_x.md), [`ST_Y`](st_y.md), [`ST_LATITUDE`](st_latitude.md), [`ST_LONGITUDE`](st_longitude.md).
