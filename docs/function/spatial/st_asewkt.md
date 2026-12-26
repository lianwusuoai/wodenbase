# `ST_ASEWKT`

## Description

Writes WKT with an SRID prefix for nonzero SRIDs. Coordinate formatting follows the wodenbase WKT writer.

## Syntax

```sql
ST_AsEWKT(g)
```

## Examples

```sql
SELECT ST_AsEWKT(ST_SRID(POINT(1,2),3857));
```

## Notes

Geographic coordinates use longitude first. The external representation is separate from the internal SRID-prefixed WKB format. Returns TEXT. A NULL argument returns NULL.
