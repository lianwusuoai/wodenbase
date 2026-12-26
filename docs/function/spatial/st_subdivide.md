# `ST_SUBDIVIDE`

## Description

Returns a geometry collection of smaller planar pieces.

## Syntax

```sql
ST_Subdivide(geometry [, max_vertices])
```

## Examples

```sql
SELECT ST_Subdivide(ST_GeomFromText('LINESTRING(0 0,1 1,2 2,3 3,4 4,5 5)'), 5);
```

## Notes

The default limit is 256 vertices per piece. The minimum is 5. Adjacent line chunks share an endpoint. Splitting polygons needs [GEOS](../../configuration.md#optional-spatial-libraries). Inputs must be valid. The operation raises an error if the depth or workspace limit is exceeded. Use ST_GeometryN to extract individual pieces. Use planar geometries with matching SRIDs. SQL NULL propagates for scalar calls. This function is a wodenbase extension.
