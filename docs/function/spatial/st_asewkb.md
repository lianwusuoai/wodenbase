# `ST_ASEWKB`

## Description

Writes external EWKB bytes with an SRID flag for a nonzero SRID. Use 'NDR' for little endian (default) or 'XDR' for big endian.

## Syntax

```sql
ST_AsEWKB(g [, byte_order])
```

## Examples

```sql
SELECT ST_AsEWKB(ST_SRID(POINT(1,2),3857),'XDR');
```

## Notes

Geographic coordinates use longitude first. The external representation is separate from the internal SRID-prefixed WKB format. Returns BLOB. A NULL argument returns NULL.
