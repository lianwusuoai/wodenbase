# `ST_COLLECTIONEXTRACT`

## Description

Extracts matching components into a multi-geometry. Kinds 1, 2 and 3 mean points, lines and polygons. The default selects the highest dimension. A matching atomic input stays atomic. An empty point result uses MultiPoint.

## Syntax

```sql
ST_CollectionExtract(g [, kind])
```

## Examples

```sql
SELECT ST_CollectionExtract(ST_GeomFromText('GEOMETRYCOLLECTION(POINT(0 0),LINESTRING(0 0,3 0))'),2);
```

## Notes

Returns GEOMETRY. A NULL argument returns NULL.
