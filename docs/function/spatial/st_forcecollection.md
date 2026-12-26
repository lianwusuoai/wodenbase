# `ST_FORCECOLLECTION`

## Description

Returns a GeometryCollection with the input members. A single atomic geometry becomes one member.

## Syntax

```sql
ST_ForceCollection(g)
```

## Examples

```sql
SELECT ST_ForceCollection(ST_Multi(POINT(1,2)));
```

## Notes

Returns GEOMETRY. A NULL argument returns NULL.
