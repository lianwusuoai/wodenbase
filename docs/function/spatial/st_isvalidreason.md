# `ST_ISVALIDREASON`

## Description

Returns Valid Geometry or a diagnostic with the failure location when available.

## Syntax

```sql
ST_IsValidReason(g)
```

## Examples

```sql
SELECT ST_IsValidReason(ST_GeomFromText('POLYGON((0 0,3 0,3 4,0 0))'));
```

## Notes

Requires [GEOS](../../configuration.md#optional-spatial-libraries) with the corresponding reentrant API. Missing symbols raise an error. Use planar inputs with matching SRIDs. Distances and tolerances use coordinate units. Returns TEXT. A NULL argument returns NULL.
