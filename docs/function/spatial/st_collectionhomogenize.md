# `ST_COLLECTIONHOMOGENIZE`

## Description

Flattens nested collections, groups nonempty components by dimension and unwraps singletons. This operation does not dissolve overlaps.

## Syntax

```sql
ST_CollectionHomogenize(g)
```

## Examples

```sql
SELECT ST_CollectionHomogenize(ST_GeomFromText('GEOMETRYCOLLECTION(POINT(0 0),LINESTRING(0 0,3 0))'));
```

## Notes

Returns GEOMETRY. A NULL argument returns NULL.
