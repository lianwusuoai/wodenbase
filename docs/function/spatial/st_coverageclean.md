# `ST_COVERAGECLEAN`

## Description

Repairs a polygon coverage. Defaults are 0, -1 for automatic snapping and MERGE_LONGEST_BORDER. Also accepts MERGE_MAX_AREA, MERGE_MIN_AREA and MERGE_MIN_INDEX.

## Syntax

```sql
ST_CoverageClean(g [, gap_width [, snap_distance [, strategy]]])
```

## Examples

```sql
SELECT ST_CoverageClean(ST_MakeEnvelope(0,0,2,2),0);
```

## Notes

The scalar form takes a collection. With OVER, the function processes the entire partition and returns the corresponding geometry for each input. Use constant parameters per partition. Requires the corresponding [GEOS C API](../../configuration.md#optional-spatial-libraries). Missing symbols raise a feature error. Use planar geometries.
