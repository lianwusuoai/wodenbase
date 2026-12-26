# `ST_ISSIMPLEDETAIL`

## Description

Returns JSON with simple, reason, location and srid. Location is WKT or NULL. Use 1 to request all locations and 0 for the first (default).

## Syntax

```sql
ST_IsSimpleDetail(g [, all_locations])
```

## Examples

```sql
SELECT ST_IsSimpleDetail(ST_GeomFromText('LINESTRING(0 0,3 0,3 4)'));
```

## Notes

Requires [GEOS](../../configuration.md#optional-spatial-libraries) with the corresponding reentrant API. Missing symbols raise an error. Use planar inputs with matching SRIDs. Distances and tolerances use coordinate units. Returns JSON. A NULL argument returns NULL.
