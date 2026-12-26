# `ST_COVERAGESIMPLIFY`

## Description

Simplifies shared edges consistently. The default 1 also simplifies exterior edges. Pass 0 to preserve them.

## Syntax

```sql
ST_CoverageSimplify(g, tolerance [, simplify_boundary])
```

## Examples

```sql
SELECT ST_CoverageSimplify(ST_MakeEnvelope(0,0,2,2),0.1,1);
```

## Notes

The scalar form takes a collection. With OVER, the function processes the entire partition and returns the corresponding geometry for each input. Use constant parameters per partition. Requires the corresponding [GEOS C API](../../configuration.md#optional-spatial-libraries). Missing symbols raise a feature error. Use planar geometries.
