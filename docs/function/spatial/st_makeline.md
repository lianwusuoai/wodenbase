# `ST_MAKELINE`

## Description

Concatenates two point, MultiPoint or LineString inputs. Adjacent matching endpoints at the start of a line are collapsed. This is a binary scalar.

## Syntax

```sql
ST_MakeLine(a, b)
```

## Examples

```sql
SELECT ST_MakeLine(POINT(0,0),POINT(1,2));
```

## Notes

Use planar inputs with matching SRIDs. Distances and tolerances use coordinate units. Returns GEOMETRY. A NULL argument returns NULL.
