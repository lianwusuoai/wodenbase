# `ST_UNION`

## Description

Combines two geometries or dissolves a group of geometries.

## Syntax

```sql
ST_UNION(geometry1, geometry2 [, grid_size])
ST_UNION(geometry)
```

## Parameters

The optional positive finite grid size selects a GEOS precision overlay in coordinate units. It requires the corresponding precision API. For predictable rounding, use ST_ReducePrecision on both inputs first.

Use a common planar SRID. The two-argument form combines two valid geometries.
The one-argument aggregate dissolves the non-NULL values in a group using
64-input batches and a binary merge tree. Point-only batches use exact
coordinate deduplication. The aggregate requires GEOS and
returns NULL for an empty group. DISTINCT and window modifiers are unsupported.

## Return Value

Returns a geometry with the input SRID or SQL NULL. See [supported combinations and workspace limits](README.md#planar-constructive-functions).

## Examples

```sql
SELECT ST_AsText(ST_UNION(POINT(0,0),POINT(1,1)));
```
