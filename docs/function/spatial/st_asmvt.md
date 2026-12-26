# `ST_ASMVT`

## Description

Aggregates integer tile geometries into a binary MVT v2 layer. Use explicit columns for feature IDs and a flat JSON object for attributes. Layer name and extent must agree within the group. Empty groups return zero bytes.

## Syntax

```sql
ST_AsMVT(tile_geom [, layer [, extent [, id [, attributes]]]])
```

## Examples

```sql
SELECT ST_AsMVT(POINT(n,2),'roads',4096,n,JSON_OBJECT('kind','road')) FROM generate_series(1,3) s(n);
```

## Notes

The default layer is default and the default extent is 4096. NULL IDs are omitted. A feature may contain points, lines or polygons, including multi-geometries. Pass integer coordinates from ST_AsMVTGeom. Nested JSON attributes are unsupported.
