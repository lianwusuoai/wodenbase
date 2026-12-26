# `ST_BOUNDARY`

## Description

Returns polygon rings or line endpoints. Shared endpoints with even multiplicity cancel in a MultiLineString. Point boundaries use an empty MultiPoint. Collections are processed member by member.

## Syntax

```sql
ST_Boundary(g)
```

## Examples

```sql
SELECT ST_Boundary(ST_GeomFromText('LINESTRING(0 0,3 0,3 4)'));
```

## Notes

Use planar inputs with matching SRIDs. Distances and tolerances use coordinate units. Returns GEOMETRY. A NULL argument returns NULL.
