# `ST_PERIMETER`

## Description

Sums exterior and interior ring lengths in coordinate units. Non-polygonal components contribute zero.

## Syntax

```sql
ST_Perimeter(g)
```

## Examples

```sql
SELECT ST_Perimeter(ST_GeomFromText('POLYGON((0 0,3 0,3 4,0 0))'));
```

## Notes

Use planar inputs with matching SRIDs. Distances and tolerances use coordinate units. Returns DOUBLE. A NULL argument returns NULL.
