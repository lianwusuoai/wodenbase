# `ST_GEOMFROMEWKT`

## Description

Reads two-dimensional WKT with an optional SRID=n prefix followed by a semicolon. The default SRID is 0.

## Syntax

```sql
ST_GeomFromEWKT(text)
```

## Examples

```sql
SELECT ST_GeomFromEWKT('SRID=4326;POINT(120 30)');
```

## Notes

Geographic coordinates use longitude first. The external representation is separate from the internal SRID-prefixed WKB format. Returns GEOMETRY. A NULL argument returns NULL.
