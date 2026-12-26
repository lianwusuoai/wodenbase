# `ST_UNARYUNION`

## Description

Dissolves the components of a planar geometry using GEOS.

## Syntax

```sql
ST_UnaryUnion(geometry)
```

## Examples

```sql
SELECT ST_UnaryUnion(ST_GeomFromText('MULTIPOINT((0 0),(0 0))'));
```

## Notes

Requires [GEOS](../../configuration.md#optional-spatial-libraries). Also used by the one-argument [ST_Union](st_union.md) aggregate. Use planar geometries with matching SRIDs. SQL NULL propagates for scalar calls. This function is a wodenbase extension.
