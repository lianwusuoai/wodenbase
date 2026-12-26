# `ST_REVERSE`

## Description

Reverses vertex order within lines and rings, including nested members. Member order is preserved.

## Syntax

```sql
ST_Reverse(g)
```

## Examples

```sql
SELECT ST_Reverse(ST_GeomFromText('LINESTRING(0 0,3 0,3 4)'));
```

## Notes

Returns GEOMETRY. A NULL argument returns NULL.
