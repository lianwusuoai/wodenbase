# `ST_LINESUBSTRING`

## Description

Extracts a LineString interval using fractions between 0 and 1 in ascending order. A zero-length interval returns a point. Empty input returns NULL.

## Syntax

```sql
ST_LineSubstring(line, start_fraction, end_fraction)
```

## Examples

```sql
SELECT ST_LineSubstring(ST_GeomFromText('LINESTRING(0 0,3 0,3 4)'),0.2,0.8);
```

## Notes

Use planar inputs with matching SRIDs. Distances and tolerances use coordinate units. Returns GEOMETRY. A NULL argument returns NULL.
