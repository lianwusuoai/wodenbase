# `ST_COVERAGEINVALIDEDGES`

## Description

Returns invalid edges or NULL for a valid coverage. A positive tolerance also checks narrow gaps.

## Syntax

```sql
ST_CoverageInvalidEdges(g [, gap_width])
```

## Examples

```sql
SELECT ST_CoverageInvalidEdges(ST_MakeEnvelope(0,0,2,2),0);
```

## Notes

The scalar form takes a collection. With OVER, the function processes the entire partition and returns the corresponding geometry for each input. Use constant parameters per partition. Requires the corresponding [GEOS C API](../../configuration.md#optional-spatial-libraries). Missing symbols raise a feature error. Use planar geometries.
