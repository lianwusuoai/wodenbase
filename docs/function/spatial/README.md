# Spatial Functions

## Overview

See [spatial data types](../../data-types.md#9-spatial-types) for GEOMETRY
storage and type constraints. Use the appropriate [WKT](st_geomfromtext.md),
[WKB](st_geomfromwkb.md), or [GeoJSON](st_geomfromgeojson.md) constructor for
external values. Check each function's parameters, return value, and notes for
geometry-type requirements, NULL and empty inputs, SRID restrictions, and errors.

[Setting an SRID](st_srid.md) and [transforming coordinates](st_transform.md)
are separate operations. See [MySQL compatibility](../../mysql80-compatibility.md)
for the overall GIS support boundary and [spatial indexes](../../spatial-indexes.md)
for candidate filtering and exact predicate checks.

## Geographic predicates, tiles and analysis

The WGS84 extensions take SRID 4326 geometries. For a geography perimeter
use [ST_PerimeterSpheroid](st_perimeterspheroid.md). For contact use
[ST_IntersectsSpheroid](st_intersectsspheroid.md). This function applies
a spherical tolerance of 0.00001 m even for pairs of points.
[ST_CoversSpheroid](st_coversspheroid.md) includes polygon hole boundaries.
Migration tests against PostGIS 3.7.1 showed differences for points
separated by about 0.0000056 m and for a point on a hole vertex.
[Intersection](st_intersectionspheroid.md) and [buffer](st_bufferspheroid.md)
use local UTM projections. Check their input limits before migrating a query.

For a vector tile, transform input into the same projected SRS as the
tile envelope and pass explicit ID and attribute expressions to the aggregate.

```sql
SELECT ST_AsMVT(ST_AsMVTGeom(g, ST_TileEnvelope(8, 130, 88)),
                'roads', 4096, id, JSON_OBJECT('class', category))
FROM roads_3857;
```

[ST_AsMVT](st_asmvt.md) builds a binary layer per group. Geometry commands
are encoded as features arrive. Partial groups merge their attribute
dictionaries without converting the features to JSON. The layer name and
extent must agree across nonempty features. A group with no features returns zero
bytes. Use a tile decoder to compare features across implementations,
since dictionary order and protobuf field order can vary.
[ST_MVTFeature](st_mvtfeature.md) exposes the JSON representation of
a single feature for inspection. Pass the geometry itself as the first
argument of ST_AsMVT.

Use [ST_SquareGrid](st_squaregrid.md) or [ST_HexagonGrid](st_hexagongrid.md)
in FROM for a JSON ordinal path and geometry. The path is local to this
result. It does not encode global grid coordinates.

Clustering and polygon coverage windows operate on whole partitions.
Choose a stable order for deterministic clustering. For a streaming input
plan for partition buffering and the cost of geometry operations.
Native GEOS operations can only observe cancellation between calls.
For DBSCAN, distance and intersection clustering windows, finite
little-endian SRID 0 points can be passed to GEOS as one collection
without rebuilding each point. NULL rows keep their original positions.
[ST_CoverageUnion](st_coverageunion.md) takes the input faces directly.
It still checks individual faces and the coverage before returning a result.

```sql
SELECT id, ST_ClusterDBSCAN(g, 50, 3) OVER (PARTITION BY district ORDER BY id)
FROM addresses;
SELECT ST_CoverageEdges(ST_Collect(g), 2) FROM parcels;
```

Window labels are nullable integers. Compare cluster membership across
systems because labels, seed selection and ambiguous border assignments
can vary. Aggregates that group geometries into clusters return a geometry
collection of collections. See [ST_ClusterWithin](st_clusterwithin.md).

## Interchange and expansion

For PostGIS interchange, use ST_GeomFromEWKT or ST_GeomFromEWKB. These
read XY coordinates in longitude-first order for geographic SRIDs. The
ordinary WKT constructor still follows the SRS axis order. Only XY input
is supported. An empty point cannot be stored. Use MBRIntersects for planar
box intersection and ORDER BY ST_Distance with a unique tie key for planar
nearest neighbors. The MySQL logical AND and vector distance operators
retain their own semantics.

```sql
SELECT d.path, ST_AsEWKT(d.geom)
FROM ST_DumpPoints(ST_GeomFromEWKT('SRID=4326;LINESTRING(120 30,121 31)')) AS d;
```

ST_Dump, ST_DumpPoints, ST_DumpSegments, ST_DumpRings and ST_SubdivideRows
are table functions. Use a LEFT JOIN with ON TRUE to retain a source row
that yields no parts. Scalar ST_Subdivide still returns one collection.

## Function Reference

| Function | Description |
| --- | --- |
| [`GEOMCOLLECTION`](geomcollection.md) | Constructs a geometry collection from geometry arguments. |
| [`GEOMETRYCOLLECTION`](geometrycollection.md) | Constructs a geometry collection from geometry arguments; an alias of `GEOMCOLLECTION`. |
| [`LINESTRING`](linestring.md) | Constructs a linestring from a sequence of points. |
| [`MBRCONTAINS`](mbrcontains.md) | Determines whether the minimum bounding rectangle of the first geometry contains the second. |
| [`MBRCOVEREDBY`](mbrcoveredby.md) | Determines whether the minimum bounding rectangle of the first geometry is covered by the second. |
| [`MBRCOVERS`](mbrcovers.md) | Determines whether the minimum bounding rectangle of the first geometry covers the second. |
| [`MBRDISJOINT`](mbrdisjoint.md) | Determines whether the minimum bounding rectangles of two geometries are disjoint. |
| [`MBREQUALS`](mbrequals.md) | Determines whether the minimum bounding rectangles of two geometries are equal. |
| [`MBRINTERSECTS`](mbrintersects.md) | Determines whether the minimum bounding rectangles of two geometries intersect. |
| [`MBROVERLAPS`](mbroverlaps.md) | Determines whether the minimum bounding rectangles of two geometries overlap. |
| [`MBRTOUCHES`](mbrtouches.md) | Determines whether the minimum bounding rectangles of two geometries touch. |
| [`MBRWITHIN`](mbrwithin.md) | Determines whether the minimum bounding rectangle of the first geometry is within the second. |
| [`MULTILINESTRING`](multilinestring.md) | Constructs a multilinestring from a sequence of linestrings. |
| [`MULTIPOINT`](multipoint.md) | Constructs a multipoint from a sequence of points. |
| [`MULTIPOLYGON`](multipolygon.md) | Constructs a multipolygon from a sequence of polygons. |
| [`POINT`](point.md) | Constructs a point from X and Y coordinates. |
| [`POLYGON`](polygon.md) | Constructs a polygon from a closed linestring. |
| [`ST_AREA`](st_area.md) | Returns the area of a polygon or multipolygon. |
| [`ST_ASBINARY`](st_asbinary.md) | Serializes a geometry to WKB. |
| [`ST_ASGEOJSON`](st_asgeojson.md) | Serializes a geometry to GeoJSON. |
| [`ST_ASTEXT`](st_astext.md) | Serializes a geometry to WKT. |
| [`ST_ASWKB`](st_aswkb.md) | Serializes a geometry to WKB; an alias of `ST_ASBINARY`. |
| [`ST_ASWKT`](st_aswkt.md) | Serializes a geometry to WKT; an alias of `ST_ASTEXT`. |
| [`ST_BUFFER`](st_buffer.md) | Builds the region within a distance of a planar geometry. |
| [`ST_UNION`](st_union.md) | Combines two geometries or dissolves a group of geometries. |
| [`ST_INTERSECTION`](st_intersection.md) | Returns the part shared by both geometries. |
| [`ST_DIFFERENCE`](st_difference.md) | Removes the second geometry from the first. |
| [`ST_SYMDIFFERENCE`](st_symdifference.md) | Returns the parts that belong to only one input. |
| [`ST_BUFFER_STRATEGY`](st_buffer_strategy.md) | Creates a strategy token for ST_BUFFER. |
| [`ST_CENTROID`](st_centroid.md) | Returns the centroid of a geometry. |
| [`ST_CONTAINS`](st_contains.md) | Determines whether the first geometry topologically contains the second. |
| [`ST_CONVEXHULL`](st_convexhull.md) | Returns the convex hull of a geometry. |
| [`ST_CROSSES`](st_crosses.md) | Determines whether two geometries topologically cross. |
| [`ST_DIMENSION`](st_dimension.md) | Returns the topological dimension of a geometry. |
| [`ST_DISJOINT`](st_disjoint.md) | Determines whether two geometries are topologically disjoint. |
| [`ST_DISTANCE`](st_distance.md) | Returns the shortest distance between two geometries. |
| [`ST_COVERS`](st_covers.md) | Tests whether every point of b lies inside or on the boundary of a. |
| [`ST_COVEREDBY`](st_coveredby.md) | Tests whether b covers a, including the boundary. |
| [`ST_CONTAINSPROPERLY`](st_containsproperly.md) | Tests whether b lies entirely in the interior of a. |
| [`ST_RELATE`](st_relate.md) | Computes the nine-character DE-9IM intersection matrix or tests a pattern. |
| [`ST_RELATEMATCH`](st_relatematch.md) | Tests a DE-9IM matrix against a nine-character pattern. |
| [`ST_DISTANCESPHEROID`](st_distancespheroid.md) | Returns WGS84 spheroid distance in metres between two geographies encoded as SRID 4326 geometries. |
| [`ST_DWITHINSPHEROID`](st_dwithinspheroid.md) | Tests an inclusive WGS84 ellipsoid distance bound in metres. |
| [`ST_AREASPHEROID`](st_areaspheroid.md) | Returns WGS84 ellipsoid area in square metres. |
| [`ST_LENGTHSPHEROID`](st_lengthspheroid.md) | Returns the length of linear components on the WGS84 ellipsoid in metres. |
| [`ST_MAKEVALID`](st_makevalid.md) | Repairs a planar geometry using GEOS. |
| [`ST_UNARYUNION`](st_unaryunion.md) | Dissolves the components of a planar geometry using GEOS. |
| [`ST_SUBDIVIDE`](st_subdivide.md) | Returns a geometry collection of smaller planar pieces. |
| [`ST_PERIMETERSPHEROID`](st_perimeterspheroid.md) | Sums the WGS84 lengths of exterior and interior polygon rings in metres. |
| [`ST_INTERSECTSSPHEROID`](st_intersectsspheroid.md) | Tests spherical contact with a 0.00001 metre tolerance using minor arcs and the WGS84 mean radius. |
| [`ST_COVERSSPHEROID`](st_coversspheroid.md) | Tests inclusive geographic coverage. |
| [`ST_COVEREDBYSPHEROID`](st_coveredbyspheroid.md) | Tests inclusive geographic coverage with the operands reversed. |
| [`ST_INTERSECTIONSPHEROID`](st_intersectionspheroid.md) | Intersects both geometries in the UTM zone selected from their combined envelope. |
| [`ST_BUFFERSPHEROID`](st_bufferspheroid.md) | Buffers a local geometry in UTM and returns SRID 4326. |
| [`ST_NODE`](st_node.md) | Nodes planar linework at intersections and dissolves duplicate segments. |
| [`ST_SPLIT`](st_split.md) | Splits a geometry with a matching-SRID blade. |
| [`ST_POLYGONIZE`](st_polygonize.md) | Aggregates planar noded linework into a collection of faces. |
| [`ST_BUILDAREA`](st_buildarea.md) | Builds polygonal area from closed linework. |
| [`ST_COVERAGEEDGES`](st_coverageedges.md) | Extracts unique edges from a polygon or collection. |
| [`ST_COVERAGEUNION`](st_coverageunion.md) | Aggregates polygonal inputs and dissolves shared boundaries after validating the coverage. |
| [`ST_COVERAGEINVALIDEDGES`](st_coverageinvalidedges.md) | Returns invalid edges or NULL for a valid coverage. |
| [`ST_COVERAGECLEAN`](st_coverageclean.md) | Repairs a polygon coverage. |
| [`ST_COVERAGESIMPLIFY`](st_coveragesimplify.md) | Simplifies shared edges consistently. |
| [`ST_CLUSTERDBSCAN`](st_clusterdbscan.md) | Density clustering counts the geometry itself. |
| [`ST_CLUSTERKMEANS`](st_clusterkmeans.md) | Clusters two-dimensional centroids using deterministic farthest-first seeds. |
| [`ST_CLUSTERINTERSECTINGWIN`](st_clusterintersectingwin.md) | Labels connected components of intersecting geometries. |
| [`ST_CLUSTERWITHINWIN`](st_clusterwithinwin.md) | Labels connected components at a nonnegative planar distance. |
| [`ST_CLUSTERRELATEWIN`](st_clusterrelatewin.md) | Labels components joined by a DE-9IM relation. |
| [`ST_CLUSTERWITHIN`](st_clusterwithin.md) | Aggregates components connected by a nonnegative distance. |
| [`ST_CLUSTERINTERSECTING`](st_clusterintersecting.md) | Aggregates intersecting components into a geometry collection of collections. |
| [`ST_TILEENVELOPE`](st_tileenvelope.md) | Returns an XYZ tile polygon. |
| [`ST_SQUARE`](st_square.md) | Returns a planar square at integer column and row indices. |
| [`ST_HEXAGON`](st_hexagon.md) | Returns a flat-topped regular hexagon with the specified edge length. |
| [`ST_SQUAREGRID`](st_squaregrid.md) | Generates the squares covering a planar bounding box. |
| [`ST_HEXAGONGRID`](st_hexagongrid.md) | Generates hexagons whose bounding boxes overlap the planar input envelope. |
| [`ST_ASMVTGEOM`](st_asmvtgeom.md) | Maps planar input to integer tile coordinates with Y increasing downwards. |
| [`ST_MVTFEATURE`](st_mvtfeature.md) | Returns the JSON representation of one tile feature. |
| [`ST_ASMVT`](st_asmvt.md) | Aggregates integer tile geometries into a binary MVT v2 layer. |
| [`ST_ASEWKB`](st_asewkb.md) | Writes external EWKB bytes with an SRID flag for a nonzero SRID. |
| [`ST_ASEWKT`](st_asewkt.md) | Writes WKT with an SRID prefix for nonzero SRIDs. |
| [`ST_ASHEXEWKB`](st_ashexewkb.md) | Writes uppercase hexadecimal EWKB. |
| [`ST_AZIMUTH`](st_azimuth.md) | Returns the clockwise angle from north in radians between two points. |
| [`ST_BOUNDARY`](st_boundary.md) | Returns polygon rings or line endpoints. |
| [`ST_CLOSESTPOINT`](st_closestpoint.md) | Returns a point on the first geometry closest to the second. |
| [`ST_COLLECTIONEXTRACT`](st_collectionextract.md) | Extracts matching components into a multi-geometry. |
| [`ST_COLLECTIONHOMOGENIZE`](st_collectionhomogenize.md) | Flattens nested collections, groups nonempty components by dimension and unwraps singletons. |
| [`ST_COORDDIM`](st_coorddim.md) | Returns 2 for XY geometries. |
| [`ST_DUMP`](st_dump.md) | Expands nested collections into atomic geometries. |
| [`ST_DUMPPOINTS`](st_dumppoints.md) | Emits vertices in storage order including the final closure vertex. |
| [`ST_DUMPRINGS`](st_dumprings.md) | Emits one polygon per ring of a Polygon. |
| [`ST_DUMPSEGMENTS`](st_dumpsegments.md) | Emits consecutive two-point segments for lines and polygon rings. |
| [`ST_FORCECOLLECTION`](st_forcecollection.md) | Returns a GeometryCollection with the input members. |
| [`ST_GEOMFROMEWKB`](st_geomfromewkb.md) | Reads external two-dimensional EWKB bytes. |
| [`ST_GEOMFROMEWKT`](st_geomfromewkt.md) | Reads two-dimensional WKT with an optional SRID=n prefix followed by a semicolon. |
| [`ST_ISCOLLECTION`](st_iscollection.md) | Returns 1 for multi-geometries and geometry collections, including empty ones. |
| [`ST_ISRING`](st_isring.md) | Returns 1 for a simple closed LineString and 0 for other LineStrings. |
| [`ST_ISSIMPLEDETAIL`](st_issimpledetail.md) | Returns JSON with simple, reason, location and srid. |
| [`ST_ISVALIDDETAIL`](st_isvaliddetail.md) | Returns JSON with valid, reason, location and srid. |
| [`ST_ISVALIDREASON`](st_isvalidreason.md) | Returns Valid Geometry or a diagnostic with the failure location when available. |
| [`ST_LINELOCATEPOINT`](st_linelocatepoint.md) | Returns the fraction of LineString length at the closest location. |
| [`ST_LINEMERGE`](st_linemerge.md) | Joins connected lines through degree-two nodes. |
| [`ST_LINESUBSTRING`](st_linesubstring.md) | Extracts a LineString interval using fractions between 0 and 1 in ascending order. |
| [`ST_MAKELINE`](st_makeline.md) | Concatenates two point, MultiPoint or LineString inputs. |
| [`ST_MAKEPOLYGON`](st_makepolygon.md) | Builds a polygon from a closed LineString with at least four vertices. |
| [`ST_MULTI`](st_multi.md) | Wraps atomic geometries in their corresponding multi type. |
| [`ST_NDIMS`](st_ndims.md) | Returns the supported coordinate dimension, 2, including for empty geometries. |
| [`ST_NPOINTS`](st_npoints.md) | Counts all vertices, including closure vertices, holes and nested members. |
| [`ST_NRINGS`](st_nrings.md) | Counts exterior and interior polygon rings recursively. |
| [`ST_PERIMETER`](st_perimeter.md) | Sums exterior and interior ring lengths in coordinate units. |
| [`ST_POINTONSURFACE`](st_pointonsurface.md) | Returns a representative interior point of a nonempty geometry. |
| [`ST_PROJECT`](st_project.md) | Offsets a point by a signed distance in coordinate units at a clockwise azimuth from north in radians. |
| [`ST_REDUCEPRECISION`](st_reduceprecision.md) | Reduces precision with topology repair. |
| [`ST_REMOVEREPEATEDPOINTS`](st_removerepeatedpoints.md) | Removes repeated coordinates using a nonnegative tolerance, zero by default. |
| [`ST_REVERSE`](st_reverse.md) | Reverses vertex order within lines and rings, including nested members. |
| [`ST_SEGMENTIZE`](st_segmentize.md) | Inserts equally spaced vertices on segments longer than the positive limit. |
| [`ST_SHORTESTLINE`](st_shortestline.md) | Returns a two-point line from the first geometry to the second. |
| [`ST_SIMPLIFYPRESERVETOPOLOGY`](st_simplifypreservetopology.md) | Simplifies using a nonnegative tolerance while preserving the topology of the input geometry. |
| [`ST_SNAP`](st_snap.md) | Snaps to nearby reference vertices within a nonnegative tolerance. |
| [`ST_SNAPTOGRID`](st_snaptogrid.md) | Rounds to a square grid at the origin using ties to even. |
| [`ST_SUBDIVIDEROWS`](st_subdividerows.md) | Emits the immediate pieces of ST_Subdivide. |
| [`ST_EXTENT`](st_extent.md) | Aggregates the envelope of a group as a geometry. |
| [`ST_DWITHIN`](st_dwithin.md) | Tests an inclusive planar distance bound (wodenbase extension). |
| [`ST_DISTANCE_SPHERE`](st_distance_sphere.md) | Returns the distance between two geometries on a sphere model. |
| [`ST_ENDPOINT`](st_endpoint.md) | Returns the endpoint of a linestring. |
| [`ST_ENVELOPE`](st_envelope.md) | Returns the minimum bounding rectangle of a geometry. |
| [`ST_EQUALS`](st_equals.md) | Determines whether two geometries are topologically equal. |
| [`ST_EXTERIORRING`](st_exteriorring.md) | Returns the exterior ring of a polygon. |
| [`ST_FRECHETDISTANCE`](st_frechetdistance.md) | Returns the discrete Fréchet distance between two geometries. |
| [`ST_GEOHASH`](st_geohash.md) | Generates a geohash from a point or latitude/longitude values. |
| [`ST_GEOMCOLLFROMTEXT`](st_geomcollfromtext.md) | Constructs a geometry collection from WKT. |
| [`ST_GEOMCOLLFROMTXT`](st_geomcollfromtxt.md) | Constructs a geometry collection from WKT; an alias of `ST_GEOMCOLLFROMTEXT`. |
| [`ST_GEOMCOLLFROMWKB`](st_geomcollfromwkb.md) | Constructs a geometry collection from WKB. |
| [`ST_GEOMETRYCOLLECTIONFROMTEXT`](st_geometrycollectionfromtext.md) | Constructs a geometry collection from WKT; an alias of `ST_GEOMCOLLFROMTEXT`. |
| [`ST_GEOMETRYCOLLECTIONFROMWKB`](st_geometrycollectionfromwkb.md) | Constructs a geometry collection from WKB; an alias of `ST_GEOMCOLLFROMWKB`. |
| [`ST_GEOMETRYFROMTEXT`](st_geometryfromtext.md) | Constructs a geometry from WKT; an alias of `ST_GEOMFROMTEXT`. |
| [`ST_GEOMETRYFROMWKB`](st_geometryfromwkb.md) | Constructs a geometry from WKB; an alias of `ST_GEOMFROMWKB`. |
| [`ST_GEOMETRYN`](st_geometryn.md) | Returns the Nth geometry in a geometry collection. |
| [`ST_GEOMETRYTYPE`](st_geometrytype.md) | Returns the type name of a geometry. |
| [`ST_GEOMFROMGEOJSON`](st_geomfromgeojson.md) | Constructs a geometry from GeoJSON. |
| [`ST_GEOMFROMTEXT`](st_geomfromtext.md) | Constructs a geometry from WKT. |
| [`ST_GEOMFROMWKB`](st_geomfromwkb.md) | Constructs a geometry from WKB. |
| [`ST_HAUSDORFFDISTANCE`](st_hausdorffdistance.md) | Returns the discrete Hausdorff distance between two geometries. |
| [`ST_INTERIORRINGN`](st_interiorringn.md) | Returns the Nth interior ring of a polygon. |
| [`ST_INTERSECTS`](st_intersects.md) | Determines whether two geometries topologically intersect. |
| [`ST_ISCLOSED`](st_isclosed.md) | Determines whether a linestring or multilinestring is closed. |
| [`ST_ISEMPTY`](st_isempty.md) | Determines whether a geometry is empty. |
| [`ST_ISSIMPLE`](st_issimple.md) | Determines whether a geometry is simple. |
| [`ST_ISVALID`](st_isvalid.md) | Determines whether a geometry is valid. |
| [`ST_LATFROMGEOHASH`](st_latfromgeohash.md) | Decodes the latitude from a geohash. |
| [`ST_LATITUDE`](st_latitude.md) | Returns the latitude of a geographic point. |
| [`ST_LENGTH`](st_length.md) | Returns the length of a linear geometry. |
| [`ST_LINEFROMTEXT`](st_linefromtext.md) | Constructs a linestring from WKT. |
| [`ST_LINEFROMWKB`](st_linefromwkb.md) | Constructs a linestring from WKB. |
| [`ST_LINEINTERPOLATEPOINT`](st_lineinterpolatepoint.md) | Returns the point interpolated along a linestring at a given fraction. |
| [`ST_LINEINTERPOLATEPOINTS`](st_lineinterpolatepoints.md) | Returns a multipoint of points interpolated along a linestring at a given interval. |
| [`ST_LINESTRINGFROMTEXT`](st_linestringfromtext.md) | Constructs a linestring from WKT; an alias of `ST_LINEFROMTEXT`. |
| [`ST_LINESTRINGFROMWKB`](st_linestringfromwkb.md) | Constructs a linestring from WKB; an alias of `ST_LINEFROMWKB`. |
| [`ST_LONGFROMGEOHASH`](st_longfromgeohash.md) | Decodes the longitude from a geohash. |
| [`ST_LONGITUDE`](st_longitude.md) | Returns the longitude of a geographic point. |
| [`ST_MAKEENVELOPE`](st_makeenvelope.md) | Constructs a rectangular envelope from two corner points. |
| [`ST_MLINEFROMTEXT`](st_mlinefromtext.md) | Constructs a multilinestring from WKT. |
| [`ST_MLINEFROMWKB`](st_mlinefromwkb.md) | Constructs a multilinestring from WKB. |
| [`ST_MPOINTFROMTEXT`](st_mpointfromtext.md) | Constructs a multipoint from WKT. |
| [`ST_MPOINTFROMWKB`](st_mpointfromwkb.md) | Constructs a multipoint from WKB. |
| [`ST_MPOLYFROMTEXT`](st_mpolyfromtext.md) | Constructs a multipolygon from WKT. |
| [`ST_MPOLYFROMWKB`](st_mpolyfromwkb.md) | Constructs a multipolygon from WKB. |
| [`ST_MULTILINESTRINGFROMTEXT`](st_multilinestringfromtext.md) | Constructs a multilinestring from WKT; an alias of `ST_MLINEFROMTEXT`. |
| [`ST_MULTILINESTRINGFROMWKB`](st_multilinestringfromwkb.md) | Constructs a multilinestring from WKB; an alias of `ST_MLINEFROMWKB`. |
| [`ST_MULTIPOINTFROMTEXT`](st_multipointfromtext.md) | Constructs a multipoint from WKT; an alias of `ST_MPOINTFROMTEXT`. |
| [`ST_MULTIPOINTFROMWKB`](st_multipointfromwkb.md) | Constructs a multipoint from WKB; an alias of `ST_MPOINTFROMWKB`. |
| [`ST_MULTIPOLYGONFROMTEXT`](st_multipolygonfromtext.md) | Constructs a multipolygon from WKT; an alias of `ST_MPOLYFROMTEXT`. |
| [`ST_MULTIPOLYGONFROMWKB`](st_multipolygonfromwkb.md) | Constructs a multipolygon from WKB; an alias of `ST_MPOLYFROMWKB`. |
| [`ST_NUMGEOMETRIES`](st_numgeometries.md) | Returns the number of geometries in a geometry collection. |
| [`ST_NUMINTERIORRING`](st_numinteriorring.md) | Returns the number of interior rings of a polygon; an alias of `ST_NUMINTERIORRINGS`. |
| [`ST_NUMINTERIORRINGS`](st_numinteriorrings.md) | Returns the number of interior rings of a polygon. |
| [`ST_NUMPOINTS`](st_numpoints.md) | Returns the number of points in a linestring. |
| [`ST_OVERLAPS`](st_overlaps.md) | Determines whether two geometries topologically overlap. |
| [`ST_POINTATDISTANCE`](st_pointatdistance.md) | Returns the point on a linestring at a given distance from the start point. |
| [`ST_POINTFROMGEOHASH`](st_pointfromgeohash.md) | Constructs a point from a geohash. |
| [`ST_POINTFROMTEXT`](st_pointfromtext.md) | Constructs a point from WKT. |
| [`ST_POINTFROMWKB`](st_pointfromwkb.md) | Constructs a point from WKB. |
| [`ST_POINTN`](st_pointn.md) | Returns the Nth point in a linestring. |
| [`ST_POLYFROMTEXT`](st_polyfromtext.md) | Constructs a polygon from WKT. |
| [`ST_POLYFROMWKB`](st_polyfromwkb.md) | Constructs a polygon from WKB. |
| [`ST_POLYGONFROMTEXT`](st_polygonfromtext.md) | Constructs a polygon from WKT; an alias of `ST_POLYFROMTEXT`. |
| [`ST_POLYGONFROMWKB`](st_polygonfromwkb.md) | Constructs a polygon from WKB; an alias of `ST_POLYFROMWKB`. |
| [`ST_SIMPLIFY`](st_simplify.md) | Simplifies a geometry using a tolerance. |
| [`ST_SRID`](st_srid.md) | Returns the SRID of a geometry, or returns the geometry with the SRID set. |
| [`ST_STARTPOINT`](st_startpoint.md) | Returns the start point of a linestring. |
| [`ST_SWAPXY`](st_swapxy.md) | Swaps the X and Y coordinates of every point in a geometry. |
| [`ST_TOUCHES`](st_touches.md) | Determines whether two geometries topologically touch. |
| [`ST_TRANSFORM`](st_transform.md) | Transforms a geometry to the target spatial reference system. |
| [`ST_VALIDATE`](st_validate.md) | Returns a topologically valid geometry unchanged, or NULL; no repair/normalization. |
| [`ST_WITHIN`](st_within.md) | Determines whether the first geometry is within the second geometry. |
| [`ST_X`](st_x.md) | Returns the X coordinate of a point, or returns the point with the X coordinate set. |
| [`ST_Y`](st_y.md) | Returns the Y coordinate of a point, or returns the point with the Y coordinate set. |

### Planar constructive functions

With [GEOS configured](../../configuration.md#optional-spatial-libraries),
the four planar set operations use its C API, including mixed collections.
Empty results use an empty geometry collection. Component ordering may vary.
The workspace limits still apply. The built-in implementation has the following scope.

All inputs must be valid and share a non-geographic SRID. The result keeps that SRID. An empty set yields an empty geometry collection. SQL NULL propagates. Overlay accepts points and multipoints, polygon and multipolygon pairs, and line clipping by a polygon. Line overlays retain isolated intersections and subtract collinear overlap intervals. Unsupported combinations raise an error. Intersections include isolated points and shared edges outside any higher-dimensional result. Subtracting a point from a collection removes matching isolated points and preserves lines and polygons. Vertex order, ring orientation and floating-point rounding may differ from MySQL.

The workspace limit is 1,048,576 units per operation. For two inputs of N and M vertices the bound is N + M + N × M. Buffer expansion uses the input vertex count times the greater of 32 and the requested resolution. The query memory budget can reject smaller operations.

## Spatial inputs and diagnostics

Spatial calls accept GEOMETRY values produced by spatial columns/constructors.
The geometry encoding must be valid and its SRID must resolve. Two-input operations
require the same SRID. A GEOMETRY value can have valid encoding but invalid topology;
ST_ISVALID and ST_VALIDATE inspect that topology rather than guaranteeing repair.
SQL NULL, an empty geometry and an unsupported geometry type are distinct inputs.

| Input/result case | Behavior |
| --- | --- |
| SQL NULL ordinary spatial operand | SQL NULL after arity validation |
| NULL member of LINESTRING/POLYGON/Multi/collection constructors | A literal NULL raises 1367. A geometry expression that evaluates to NULL propagates NULL. |
| Empty input to distance/predicates | NULL where no distance/relation exists. ST_EQUALS returns true for two empty geometries and false for one empty geometry. |
| Point/Point ST_TOUCHES or ST_CROSSES | NULL (inapplicable relationship) |
| Wrong type for a component accessor | NULL where inapplicable, or the stated type error |
| Malformed bytes, unknown SRID, mismatched two-input SRIDs | Error |
| Invalid topology in ST_VALIDATE | NULL; valid topology is returned unchanged |

MBR predicates test bounding rectangles. ST predicates test shape topology; boundary
inclusion differs between contains/within and MBR covers/covered-by. A rectangle
relationship is not proof of exact geometry containment.

The supported GIS scope covers geometry construction, properties, Cartesian
measurements, topological and MBR predicates, and projection transforms.
Capabilities outside this scope return explicit unsupported errors rather
than silently degraded results:

| Capability | Current support |
| --- | --- |
| Cartesian/projected planar measurements | Supported with stated geometry/unit constraints |
| Geographic ST_AREA/ST_LENGTH/ST_DISTANCE | Explicit unsupported error |
| ST_DISTANCE_SPHERE | Spherical Point/MultiPoint calculation; default radius 6370986 metres |
| ST_TRANSFORM | Built-in 4326 to/from 3857 and additional EPSG conversions with PROJ |
| ST_BUFFER and geometric UNION/INTERSECTION/DIFFERENCE/SYMDIFFERENCE | Planar inputs within the limits described above |
| ST_BUFFER_STRATEGY | Binary strategy token for ST_BUFFER |
| ST_ASGEOJSON precision/options | Coordinate rounding, bounding boxes and short or long CRS names |

Projected SRS unit metadata can support named-unit conversion. SRID 0 has no known
linear unit conversion. Query `information_schema.ST_SPATIAL_REFERENCE_SYSTEMS`
and `ST_UNITS_OF_MEASURE` for available definitions; a registry entry does not
imply every operation is implemented for that SRS. Measurements are not all
ellipsoidal/geodesic calculations.


## Construction and coordinate order

WKT/WKB constructors accept optional srid (default 0) and an axis-order option:
axis-order=srid-defined, axis-order=lat-long or axis-order=long-lat. Invalid options
are rejected. The constructor's requested type must match its WKT/WKB type.
WKB contains standard geometry bytes; wodenbase's internal geometry bytes additionally
carry SRID metadata and are not interchangeable with a bare WKB payload.

EPSG:4326 WKT uses latitude/longitude by default; GeoJSON coordinate arrays use
longitude/latitude. For example ST_GEOMFROMTEXT('POINT(39.9 116.4)',4326) represents
Beijing, while GeoJSON uses [116.4,39.9]. GeoJSON defaults to SRID 4326; an explicit
Cartesian SRID 0 retains X/Y coordinates. GeoJSON options control extra-dimension
handling. All ordinates must be numeric, including any discarded by options 2 through 4.

`ST_ASBINARY`, `ST_ASTEXT`, `ST_ASWKB` and `ST_ASWKT` accept the same
axis-order option as a second argument. It controls geographic output order.
For example, `ST_ASTEXT(ST_GEOMFROMTEXT('POINT(1 2)',4326),'axis-order=long-lat')`
returns `POINT(2 1)`. Invalid keys, values, malformed pairs and duplicate
keys raise errors 3558, 3559, 3560 and 3564 respectively.

ST_X/ST_Y are ordinate accessors. Geographic longitude/latitude accessors obey the
SRS axes and coordinate ranges. Setter overloads return a GEOMETRY; getters return
DOUBLE. ST_SRID assigns an SRS identity with the current axis-order adjustment,
whereas ST_TRANSFORM performs only its supported projection conversions. ST_SWAPXY
exchanges ordinates without projecting.
