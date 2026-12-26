# `ST_SEGMENTIZE`

## Description

Inserts equally spaced vertices on segments longer than the positive limit. Existing vertices and ring closure are preserved. Output is limited to 1048576 vertices.

## Syntax

```sql
ST_Segmentize(g, max_length)
```

## Examples

```sql
SELECT ST_Segmentize(ST_GeomFromText('LINESTRING(0 0,3 0,3 4)'),2);
```

## Notes

Use planar inputs with matching SRIDs. Distances and tolerances use coordinate units. Returns GEOMETRY. A NULL argument returns NULL.
