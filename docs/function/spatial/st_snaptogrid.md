# `ST_SNAPTOGRID`

## Description

Rounds to a square grid at the origin using ties to even. Removes adjacent repeats in lines and rings and drops collapsed parts. An empty result returns NULL. Check validity after snapping.

## Syntax

```sql
ST_SnapToGrid(g, size)
```

## Examples

```sql
SELECT ST_SnapToGrid(POINT(1.2,2.6),1);
```

## Notes

Use planar inputs with matching SRIDs. Distances and tolerances use coordinate units. Returns GEOMETRY. A NULL argument returns NULL.
