# `ST_COORDDIM`

## Description

Returns 2 for XY geometries. Use ST_Dimension for topological dimension.

## Syntax

```sql
ST_CoordDim(g)
```

## Examples

```sql
SELECT ST_CoordDim(POINT(1,2));
```

## Notes

Returns INTEGER. A NULL argument returns NULL.
