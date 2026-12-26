# `ST_MVTFEATURE`

## Description

Prepares one feature for the ST_AsMVT aggregate as a JSON intermediate. The intermediate layout is internal. Use ST_AsMVT for the binary tile.

## Syntax

```sql
ST_MVTFeature(tile_geom [, layer [, extent [, id [, attributes]]]])
```

## Examples

```sql
SELECT ST_MVTFeature(POINT(1,2),'roads',4096,10,JSON_OBJECT('kind','road'));
```

## Notes

The default layer is default and the default extent is 4096. NULL IDs are omitted. A feature may contain points, lines or polygons, including multi-geometries. Pass integer coordinates from ST_AsMVTGeom. Nested JSON attributes are unsupported.
