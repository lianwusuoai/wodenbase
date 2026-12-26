# `ST_SHORTESTLINE`

## Description

Returns a two-point line from the first geometry to the second. Intersecting inputs yield coincident endpoints. Empty input returns NULL.

## Syntax

```sql
ST_ShortestLine(a, b)
```

## Examples

```sql
SELECT ST_ShortestLine(ST_GeomFromText('LINESTRING(0 0,3 0,3 4)'),POINT(1,2));
```

## Notes

Requires [GEOS](../../configuration.md#optional-spatial-libraries) with the corresponding reentrant API. Missing symbols raise an error. Use planar inputs with matching SRIDs. Distances and tolerances use coordinate units. Returns GEOMETRY. A NULL argument returns NULL.
