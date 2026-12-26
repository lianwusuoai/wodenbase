# `ST_GEOMFROMEWKB`

## Description

Reads external two-dimensional EWKB bytes. Nested geometries must inherit or repeat the outer SRID. Conflicting SRIDs and Z or M inputs raise an error.

## Syntax

```sql
ST_GeomFromEWKB(bytes)
```

## Examples

```sql
SELECT ST_GeomFromEWKB(ST_AsEWKB(POINT(1,2)));
```

## Notes

Geographic coordinates use longitude first. The external representation is separate from the internal SRID-prefixed WKB format. Returns GEOMETRY. A NULL argument returns NULL.
