# `ST_COVERAGEUNION`

## Description

Aggregates polygonal inputs and dissolves shared boundaries after validating the coverage. Invalid coverages raise an error.

## Syntax

```sql
ST_CoverageUnion(g)
```

## Examples

```sql
SELECT ST_CoverageUnion(ST_MakeEnvelope(0,0,2,2));
```

## Notes

Requires the corresponding [GEOS C API](../../configuration.md#optional-spatial-libraries). Missing symbols raise a feature error. Use planar geometries.
