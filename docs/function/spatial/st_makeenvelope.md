# `ST_MAKEENVELOPE`

## Description

Constructs a rectangular envelope from two corner points.

## Syntax

```sql
ST_MAKEENVELOPE(point1, point2)
ST_MAKEENVELOPE(xmin, ymin, xmax, ymax [, srid])
```

## Parameters

| Parameter | Required | Accepted Types | Description |
| --- | --- | --- | --- |
| `point1` | Yes | POINT | One corner of the rectangle |
| `point2` | Yes | POINT | The diagonally opposite corner of the rectangle |

## Return Value

The coordinate overload constructs a polygon and takes an optional SRID (default 0). Geographic coordinates use longitude first. For the two-point overload, both points must have the same planar SRID. The result has SRID 0 even for projected inputs. A NULL argument returns NULL.

## Examples

```sql
SELECT ST_ASTEXT(ST_MAKEENVELOPE(ST_GEOMFROMTEXT('POINT(1 2)'), ST_GEOMFROMTEXT('POINT(2 3)')));
```

Result: `POLYGON((1 2,2 2,2 3,1 3,1 2))`.

## Notes

- See [spatial inputs and diagnostics](README.md#spatial-inputs-and-diagnostics) for encoding, SRID, empty-geometry, and geometry-type rules.

## Related Functions

[`ST_CENTROID`](st_centroid.md), [`ST_CONVEXHULL`](st_convexhull.md), [`ST_ENVELOPE`](st_envelope.md), [`ST_SIMPLIFY`](st_simplify.md).
