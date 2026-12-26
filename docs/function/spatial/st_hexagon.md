# `ST_HEXAGON`

## Description

Returns a flat-topped regular hexagon with the specified edge length. Odd columns shift upward by half a cell.

## Syntax

```sql
ST_Hexagon(size, i, j [, origin])
```

## Examples

```sql
SELECT ST_Hexagon(1,-1,1);
```
