# `ST_EXTENT`

## Description

Aggregates the envelope of a group as a geometry.

## Syntax

```sql
ST_Extent(geometry)
```

## Examples

```sql
SELECT ST_Extent(POINT(1,2));
```

## Notes

Maintains an incremental bounding box per group. An all-empty group returns an empty GeometryCollection. Skips NULL rows and returns NULL for an empty group. Degenerate envelopes can be points or lines. DISTINCT and window modifiers are unsupported. Use planar geometries with matching SRIDs. SQL NULL propagates for scalar calls. This function is a wodenbase extension.
