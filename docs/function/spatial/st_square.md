# `ST_SQUARE`

## Description

Returns a planar square at integer column and row indices. The default origin is POINT(0 0) with SRID 0.

## Syntax

```sql
ST_Square(size, i, j [, origin])
```

## Examples

```sql
SELECT ST_Square(2,-1,3);
```
