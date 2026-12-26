# `ST_TILEENVELOPE`

## Description

Returns an XYZ tile polygon. Zoom is 0 through 30. The default world uses EPSG 3857. A custom planar world uses its own SRID. Fractional margin must exceed -0.5.

## Syntax

```sql
ST_TileEnvelope(zoom, x, y [, bounds [, margin]])
```

## Examples

```sql
SELECT ST_TileEnvelope(2,1,2);
```
