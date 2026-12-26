# `ST_ASHEXEWKB`

## Description

Writes uppercase hexadecimal EWKB. Accepts 'NDR' (default) and 'XDR'. Pass UNHEX of the result to ST_GeomFromEWKB.

## Syntax

```sql
ST_AsHEXEWKB(g [, byte_order])
```

## Examples

```sql
SELECT ST_AsHEXEWKB(POINT(1,2),'NDR');
```

## Notes

Geographic coordinates use longitude first. The external representation is separate from the internal SRID-prefixed WKB format. Returns TEXT. A NULL argument returns NULL.
