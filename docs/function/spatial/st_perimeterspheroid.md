# `ST_PERIMETERSPHEROID`

## Description

Sums the WGS84 lengths of exterior and interior polygon rings in metres. Lower dimensional components contribute zero.

## Syntax

```sql
ST_PerimeterSpheroid(g)
```

## Examples

```sql
SELECT ST_PerimeterSpheroid(ST_GeomFromEWKT('SRID=4326;POLYGON((2 48,3 48,3 49,2 49,2 48))'));
```

## Notes

Use SRID 4326. EWKT uses longitude then latitude. These extensions operate on geometry values.
