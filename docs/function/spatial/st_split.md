# `ST_SPLIT`

## Description

Splits a geometry with a matching-SRID blade. Supported pairs depend on the GEOS split API.

## Syntax

```sql
ST_Split(g, blade)
```

## Examples

```sql
SELECT ST_Split(ST_GeomFromText('LINESTRING(0 0,2 2)'),POINT(1,1));
```

## Notes

Requires the corresponding [GEOS C API](../../configuration.md#optional-spatial-libraries). Missing symbols raise a feature error. Use planar geometries.
