# `ST_ASMVTGEOM`

## Description

Maps planar input to integer tile coordinates with Y increasing downwards. Defaults are extent 4096, buffer 256 and clip 1. Matching SRIDs are required. The output retains the input SRID. Empty results return NULL.

## Syntax

```sql
ST_AsMVTGeom(g, bounds [, extent [, buffer [, clip]]])
```

## Examples

```sql
SELECT ST_AsMVTGeom(POINT(1,2),ST_MakeEnvelope(0,0,4,4));
```

## Notes

Clipping and non-point precision reduction require GEOS. Use a positive extent and a nonnegative buffer no larger than 16777216.
