# `ST_ISVALIDDETAIL`

## Description

Returns JSON with valid, reason, location and srid. Location is WKT or NULL. Flag 1 permits self-touching rings that form holes. The default is 0.

## Syntax

```sql
ST_IsValidDetail(g [, flags])
```

## Examples

```sql
SELECT ST_IsValidDetail(ST_GeomFromText('POLYGON((0 0,3 0,3 4,0 0))'));
```

## Notes

Requires [GEOS](../../configuration.md#optional-spatial-libraries) with the corresponding reentrant API. Missing symbols raise an error. Use planar inputs with matching SRIDs. Distances and tolerances use coordinate units. Returns JSON. A NULL argument returns NULL.
