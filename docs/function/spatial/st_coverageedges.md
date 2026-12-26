# `ST_COVERAGEEDGES`

## Description

Extracts unique edges from a polygon or collection. Use ST_Collect(g) to combine input rows. Select 0 for all, 1 for exterior and 2 for shared edges.

## Syntax

```sql
ST_CoverageEdges(g [, kind])
```

## Examples

```sql
SELECT ST_CoverageEdges(ST_MakeEnvelope(0,0,2,2),0);
```

## Notes

Requires the corresponding [GEOS C API](../../configuration.md#optional-spatial-libraries). Missing symbols raise a feature error. Use planar geometries.
