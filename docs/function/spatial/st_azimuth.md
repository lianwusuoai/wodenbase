# `ST_AZIMUTH`

## Description

Returns the clockwise angle from north in radians between two points. Coincident points return NULL.

## Syntax

```sql
ST_Azimuth(a, b)
```

## Examples

```sql
SELECT ST_Azimuth(POINT(0,0),POINT(1,0));
```

## Notes

Use planar inputs with matching SRIDs. Distances and tolerances use coordinate units. Returns DOUBLE. A NULL argument returns NULL.
