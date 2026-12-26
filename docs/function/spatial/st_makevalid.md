# `ST_MAKEVALID`

## Description

Repairs a planar geometry using GEOS.

## Syntax

```sql
ST_MakeValid(geometry [, options])
```

## Examples

```sql
SELECT ST_MakeValid(ST_GeomFromText('POLYGON((0 0,2 2,0 2,2 0,0 0))'));
```

## Notes

The default method is linework. Use 'method=structure' to select the GEOS structure algorithm. Append ' keepcollapsed=true' to retain collapsed components with this method. The structure default is false. Unknown and duplicate options raise an error.

Requires [GEOS](../../configuration.md#optional-spatial-libraries). The result may have multiple parts or lower dimension. The input must still be structurally decodable. Use planar geometries with matching SRIDs. SQL NULL propagates for scalar calls. This function is a wodenbase extension.
