# `ST_PROJECT`

## Description

Offsets a point by a signed distance in coordinate units at a clockwise azimuth from north in radians.

## Syntax

```sql
ST_Project(point, distance, azimuth)
```

## Examples

```sql
SELECT ST_Project(POINT(0,0),2,0);
```

## Notes

Use planar inputs with matching SRIDs. Distances and tolerances use coordinate units. Returns GEOMETRY. A NULL argument returns NULL.
