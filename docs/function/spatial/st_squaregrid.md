# `ST_SQUAREGRID`

## Description

Generates the squares covering a planar bounding box. The origin is fixed at zero. The upper bounds include the cells starting there.

## Syntax

```sql
ST_SquareGrid(size, bounds)
```

## Examples

```sql
SELECT d.path,ST_AsText(d.geom) FROM ST_SquareGrid(1,ST_MakeEnvelope(0,0,2,2)) d;
```

## Notes

The table form returns a one-based JSON path and geom. The scalar form returns a collection. Grid generation is bounded by the overlay vertex budget.
