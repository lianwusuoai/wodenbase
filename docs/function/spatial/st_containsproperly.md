# `ST_CONTAINSPROPERLY`

## Description

Tests whether b lies entirely in the interior of a.

## Syntax

```sql
ST_ContainsProperly(a, b)
```

## Examples

```sql
SELECT ST_ContainsProperly(ST_GeomFromText('LINESTRING(0 0,2 2)'), POINT(1,1));
```

## Notes

Uses the DE-9IM pattern T**FF*FF*. Empty operands return 0. Use planar geometries with matching SRIDs. SQL NULL propagates for scalar calls. This function is a wodenbase extension.
