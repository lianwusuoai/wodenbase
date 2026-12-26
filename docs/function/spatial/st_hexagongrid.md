# `ST_HEXAGONGRID`

## Description

Generates hexagons whose bounding boxes overlap the planar input envelope. Use an exact spatial predicate for shape filtering.

## Syntax

```sql
ST_HexagonGrid(size, bounds)
```

## Examples

```sql
SELECT d.path,ST_AsText(d.geom) FROM ST_HexagonGrid(1,ST_MakeEnvelope(0,0,2,2)) d;
```

## Notes

The table form returns a one-based JSON path and geom. The scalar form returns a collection. Grid generation is bounded by the overlay vertex budget.
