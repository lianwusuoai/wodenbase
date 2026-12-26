# `ST_DWITHIN`

## Description

Returns 1 when the minimum planar distance between two geometries is at most the specified radius.

## Syntax

```sql
ST_DWithin(geometry1, geometry2, radius)
```

## Parameters

Both geometries must use the same Cartesian or projected SRID. The radius
must be finite and nonnegative, in the coordinate units of that SRID.
SRID 0 uses the coordinate values directly. Geographic SRS inputs raise
error 3618. This wodenbase extension has no geography or spheroid argument.

## Return Value

Returns an integer, 1 for a match and 0 otherwise. Any SQL NULL argument
returns NULL. An empty geometry returns 0 for a valid radius, while
[`ST_Distance`](st_distance.md) on an empty geometry returns NULL.
A radius of zero includes touching or overlapping geometries.

## Examples

```sql
SELECT ST_DWithin(POINT(3,4), POINT(0,0), 5);
```

The result is 1 because the distance equals the radius.

```sql
SELECT ST_DWithin(POINT(0,0), ST_GeomFromText('LINESTRING(-2 1,2 1)'), 0.5);
```

The result is 0. The closest point on the line is one unit away.

## Notes

A [spatial index](../../spatial-indexes.md#planar-distance-searches) can
accelerate selective filters and joins. Every candidate still needs an exact
distance check. See [spatial inputs and diagnostics](README.md#spatial-inputs-and-diagnostics)
for geometry encoding and validation.
