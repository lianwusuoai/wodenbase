# `ST_COVEREDBY`

## Description

Tests whether b covers a, including the boundary.

## Syntax

```sql
ST_CoveredBy(a, b)
```

## Examples

```sql
SELECT ST_CoveredBy(POINT(0,0), ST_GeomFromText('LINESTRING(0 0,1 1)'));
```

## Notes

Empty operands return 0. Reverses the arguments of ST_Covers. Use planar geometries with matching SRIDs. SQL NULL propagates for scalar calls. This function is a wodenbase extension.
