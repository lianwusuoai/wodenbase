# `ST_BUFFERSPHEROID`

## Description

Buffers a local geometry in UTM and returns SRID 4326. The absolute distance cannot exceed 100000 metres. Segments per quadrant range from 1 through 256 and default to 8.

## Syntax

```sql
ST_BufferSpheroid(g, metres [, quad_segs])
```

## Examples

```sql
SELECT ST_BufferSpheroid(ST_GeomFromEWKT('SRID=4326;POINT(2.5 48.5)'),250,8);
```

## Notes

Use SRID 4326. EWKT uses longitude then latitude. These extensions operate on geometry values. Requires PROJ and GEOS. The combined input must span at most 6 degrees longitude and 8 degrees latitude between 80 S and 84 N. Split antimeridian inputs before use.
