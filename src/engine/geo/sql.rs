//! SQL surface for the spatial type: the `ST_*`, `MBR*` and `Point` function
//! library, MySQL 8.0 semantics. The expression evaluator routes a geometry
//! function here with its arguments already evaluated to [`Value`]s; this
//! module validates arity, propagates NULL, parses/serialises geometries via
//! the codec, and computes results with the [`super::algo`] / [`super::relate`]
//! kernels.

use crate::types::{ColumnType, QueryError, Value};

use super::algo;
use super::relate::{mbr_predicate, st_predicate, MbrOp, StOp};
use super::types::*;
use super::{
    geo_err, invalid_gis_data, parse_wkt, read_geometry, read_wkb, srid_mismatch, write_geometry,
    write_wkb, write_wkt,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SpatialNullPolicy {
    AnyNull,
    Evaluate,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SpatialResultClass {
    Geometry,
    Double,
    Integer,
    Blob,
    Text,
    Json,
    String,
    XAccessor,
    SridAccessor,
    Relation,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct SpatialFunctionSpec {
    pub canonical_id: &'static str,
    pub sql_name: &'static str,
    pub min_args: u8,
    pub max_args: u8,
    pub null_policy: SpatialNullPolicy,
    pub result: SpatialResultClass,
    pub protocol_flags: u16,
    pub protocol_collation: u16,
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum SpatialPredicate {
    Mbr(MbrOp),
    Topology(StOp),
    Coverage(&'static str),
}

impl SpatialPredicate {
    pub(crate) fn from_name(canonical: &str) -> Option<Self> {
        Some(match canonical {
            "MBRCONTAINS" => Self::Mbr(MbrOp::Contains),
            "MBRWITHIN" => Self::Mbr(MbrOp::Within),
            "MBRINTERSECTS" => Self::Mbr(MbrOp::Intersects),
            "MBRDISJOINT" => Self::Mbr(MbrOp::Disjoint),
            "MBREQUALS" => Self::Mbr(MbrOp::Equals),
            "MBRTOUCHES" => Self::Mbr(MbrOp::Touches),
            "MBROVERLAPS" => Self::Mbr(MbrOp::Overlaps),
            "MBRCOVEREDBY" => Self::Mbr(MbrOp::CoveredBy),
            "MBRCOVERS" => Self::Mbr(MbrOp::Covers),
            "ST_COVERS" => Self::Coverage("ST_COVERS"),
            "ST_COVEREDBY" => Self::Coverage("ST_COVEREDBY"),
            "ST_CONTAINSPROPERLY" => Self::Coverage("ST_CONTAINSPROPERLY"),
            "ST_INTERSECTS" => Self::Topology(StOp::Intersects),
            "ST_DISJOINT" => Self::Topology(StOp::Disjoint),
            "ST_CONTAINS" => Self::Topology(StOp::Contains),
            "ST_WITHIN" => Self::Topology(StOp::Within),
            "ST_EQUALS" => Self::Topology(StOp::Equals),
            "ST_TOUCHES" => Self::Topology(StOp::Touches),
            "ST_CROSSES" => Self::Topology(StOp::Crosses),
            "ST_OVERLAPS" => Self::Topology(StOp::Overlaps),
            _ => return None,
        })
    }

    /// Borrow a geometry lane directly and reuse the validated driving
    /// geometry. Keep the scalar predicate's argument order and NULL rules.
    pub(crate) fn matches_candidate(
        self,
        name: &str,
        candidate: &Geometry,
        outer: &Geometry,
        column_first: bool,
    ) -> Result<bool, QueryError> {
        validate_geometry_srs(candidate, name)?;
        let (a, b) = if column_first {
            (candidate, outer)
        } else {
            (outer, candidate)
        };
        let result = match self {
            Self::Mbr(op) => mbr_pred_decoded(name, a, b, op),
            Self::Coverage(id) => extensions::relation(id, a, b, None),
            Self::Topology(op) => st_pred_decoded(name, a, b, op),
        }?;
        Ok(matches!(result, Value::Int(1)))
    }

    /// Arguments have already been evaluated once, in source order. Borrowing
    /// their immutable bytes avoids copying geometry payloads before decoding.
    pub(crate) fn eval(self, name: &str, left: &Value, right: &Value) -> Result<Value, QueryError> {
        if matches!(left, Value::Null) || matches!(right, Value::Null) {
            return Ok(Value::Null);
        }
        std::panic::catch_unwind(|| match self {
            Self::Mbr(op) => mbr_pred_refs(name, left, right, op),
            Self::Coverage(id) => extensions::relation(
                id,
                &geom_value(left, name)?,
                &geom_value(right, name)?,
                None,
            ),
            Self::Topology(op) => st_pred_refs(name, left, right, op),
        })
        .map_err(|_| super::invalid_gis_data(name))?
    }
}

impl SpatialFunctionSpec {
    pub(crate) fn binary_predicate(self) -> Option<SpatialPredicate> {
        if self.result != SpatialResultClass::Integer || self.min_args != 2 || self.max_args != 2 {
            return None;
        }
        SpatialPredicate::from_name(self.canonical_id)
    }

    fn result_type(self, arity: usize) -> ColumnType {
        match self.result {
            SpatialResultClass::Relation => {
                if arity == 2 {
                    ColumnType::VarString
                } else {
                    ColumnType::LongLong
                }
            }
            SpatialResultClass::Geometry => ColumnType::Geometry,
            SpatialResultClass::Double => ColumnType::Double,
            SpatialResultClass::Integer => ColumnType::LongLong,
            SpatialResultClass::Blob => ColumnType::Blob,
            SpatialResultClass::Text => ColumnType::VarString,
            SpatialResultClass::Json => ColumnType::Json,
            SpatialResultClass::String => ColumnType::VarString,
            SpatialResultClass::XAccessor => {
                if arity == 2 {
                    ColumnType::Geometry
                } else {
                    ColumnType::Double
                }
            }
            SpatialResultClass::SridAccessor => {
                if arity == 2 {
                    ColumnType::Geometry
                } else {
                    ColumnType::LongLong
                }
            }
        }
    }
}

/// Single source of truth shared by parser routing, both expression
/// evaluators and result-column metadata. The canonical id folds MySQL's
/// documented aliases without removing the original SQL spelling needed in
/// diagnostics.
// Keep aliases, arity, NULL handling and result metadata together. Expanding
// to a match avoids linear name/result-table scans on every spatial call.
macro_rules! spatial_functions {
    ($($canonical:literal $(| $alias:literal)* => ($min:expr, $max:expr, $null:ident, $result:ident);)*) => {
        pub(crate) fn function_spec(upper: &str) -> Option<SpatialFunctionSpec> {
            match upper {
                $($canonical $(| $alias)* => Some(SpatialFunctionSpec {
                    canonical_id: $canonical,
                    sql_name: match upper {
                        $canonical => $canonical,
                        $($alias => $alias,)*
                        _ => unreachable!(),
                    },
                    min_args: $min,
                    max_args: $max,
                    null_policy: SpatialNullPolicy::$null,
                    result: SpatialResultClass::$result,
                    protocol_flags: 0,
                    protocol_collation: 63,
                }),)*
                _ => None,
            }
        }

        #[cfg(test)]
        const GEO_FUNCTIONS: &[&str] = &[$($canonical, $($alias,)*)*];
    };
}

spatial_functions! {
    "ST_PERIMETERSPHEROID" => (1, 1, AnyNull, Double);
    "ST_INTERSECTSSPHEROID" => (2, 2, AnyNull, Integer);
    "ST_COVERSSPHEROID" => (2, 2, AnyNull, Integer);
    "ST_COVEREDBYSPHEROID" => (2, 2, AnyNull, Integer);
    "ST_INTERSECTIONSPHEROID" => (2, 2, AnyNull, Geometry);
    "ST_BUFFERSPHEROID" => (2, 3, AnyNull, Geometry);
    "ST_NODE" => (1, 1, AnyNull, Geometry);
    "ST_POLYGONIZE" => (1, 1, AnyNull, Geometry);
    "ST_BUILDAREA" => (1, 1, AnyNull, Geometry);
    "ST_COVERAGEUNION" => (1, 1, AnyNull, Geometry);
    "ST_CLUSTERINTERSECTING" => (1, 1, AnyNull, Geometry);
    "ST_SPLIT" => (2, 2, AnyNull, Geometry);
    "ST_CLUSTERWITHIN" => (2, 2, AnyNull, Geometry);
    "ST_COVERAGEEDGES" => (1, 2, AnyNull, Geometry);
    "ST_COVERAGEINVALIDEDGES" => (1, 2, AnyNull, Geometry);
    "ST_COVERAGESIMPLIFY" => (2, 3, AnyNull, Geometry);
    "ST_COVERAGECLEAN" => (1, 4, AnyNull, Geometry);
    "ST_CLUSTERDBSCAN" => (3, 3, AnyNull, Json);
    "ST_CLUSTERKMEANS" => (2, 3, AnyNull, Json);
    "ST_CLUSTERINTERSECTINGWIN" => (1, 1, AnyNull, Json);
    "ST_CLUSTERWITHINWIN" => (2, 2, AnyNull, Json);
    "ST_CLUSTERRELATEWIN" => (2, 2, AnyNull, Json);
    "ST_TILEENVELOPE" => (3, 5, AnyNull, Geometry);
    "ST_SQUARE" => (3, 4, AnyNull, Geometry);
    "ST_HEXAGON" => (3, 4, AnyNull, Geometry);
    "ST_SQUAREGRID" => (2, 2, AnyNull, Geometry);
    "ST_HEXAGONGRID" => (2, 2, AnyNull, Geometry);
    "ST_ASMVTGEOM" => (2, 5, AnyNull, Geometry);
    "ST_MVTFEATURE" => (1, 5, Evaluate, Json);
    "ST_ASMVT" => (1, 5, Evaluate, Blob);
    "ST_GEOMFROMEWKT" => (1, 1, AnyNull, Geometry);
    "ST_GEOMFROMEWKB" => (1, 1, AnyNull, Geometry);
    "ST_BOUNDARY" => (1, 1, AnyNull, Geometry);
    "ST_POINTONSURFACE" => (1, 1, AnyNull, Geometry);
    "ST_REVERSE" => (1, 1, AnyNull, Geometry);
    "ST_MULTI" => (1, 1, AnyNull, Geometry);
    "ST_COLLECTIONHOMOGENIZE" => (1, 1, AnyNull, Geometry);
    "ST_FORCECOLLECTION" => (1, 1, AnyNull, Geometry);
    "ST_COLLECTIONEXTRACT" => (1, 2, AnyNull, Geometry);
    "ST_LINEMERGE" => (1, 2, AnyNull, Geometry);
    "ST_REMOVEREPEATEDPOINTS" => (1, 2, AnyNull, Geometry);
    "ST_CLOSESTPOINT" => (2, 2, AnyNull, Geometry);
    "ST_SHORTESTLINE" => (2, 2, AnyNull, Geometry);
    "ST_SEGMENTIZE" => (2, 2, AnyNull, Geometry);
    "ST_MAKELINE" => (2, 2, AnyNull, Geometry);
    "ST_REDUCEPRECISION" => (2, 2, AnyNull, Geometry);
    "ST_SIMPLIFYPRESERVETOPOLOGY" => (2, 2, AnyNull, Geometry);
    "ST_SNAPTOGRID" => (2, 2, AnyNull, Geometry);
    "ST_LINESUBSTRING" => (3, 3, AnyNull, Geometry);
    "ST_PROJECT" => (3, 3, AnyNull, Geometry);
    "ST_SNAP" => (3, 3, AnyNull, Geometry);
    "ST_MAKEPOLYGON" => (1, 1, AnyNull, Geometry);
    "ST_PERIMETER" => (1, 1, AnyNull, Double);
    "ST_LINELOCATEPOINT" => (2, 2, AnyNull, Double);
    "ST_AZIMUTH" => (2, 2, AnyNull, Double);
    "ST_NPOINTS" => (1, 1, AnyNull, Integer);
    "ST_NRINGS" => (1, 1, AnyNull, Integer);
    "ST_NDIMS" => (1, 1, AnyNull, Integer);
    "ST_COORDDIM" => (1, 1, AnyNull, Integer);
    "ST_ISCOLLECTION" => (1, 1, AnyNull, Integer);
    "ST_ISRING" => (1, 1, AnyNull, Integer);
    "ST_ASEWKT" => (1, 1, AnyNull, Text);
    "ST_ISVALIDREASON" => (1, 1, AnyNull, Text);
    "ST_ASHEXEWKB" => (1, 2, AnyNull, Text);
    "ST_ASEWKB" => (1, 2, AnyNull, Blob);
    "ST_ISVALIDDETAIL" => (1, 2, AnyNull, Json);
    "ST_ISSIMPLEDETAIL" => (1, 2, AnyNull, Json);
    "ST_GEOMFROMTEXT" | "ST_GEOMETRYFROMTEXT" => (1, 3, AnyNull, Geometry);
    "ST_GEOMCOLLFROMTEXT" | "ST_GEOMCOLLFROMTXT" | "ST_GEOMETRYCOLLECTIONFROMTEXT" => (1, 3, AnyNull, Geometry);
    "ST_POINTFROMTEXT" => (1, 3, AnyNull, Geometry);
    "ST_LINEFROMTEXT" | "ST_LINESTRINGFROMTEXT" => (1, 3, AnyNull, Geometry);
    "ST_POLYFROMTEXT" | "ST_POLYGONFROMTEXT" => (1, 3, AnyNull, Geometry);
    "ST_MPOINTFROMTEXT" | "ST_MULTIPOINTFROMTEXT" => (1, 3, AnyNull, Geometry);
    "ST_MLINEFROMTEXT" | "ST_MULTILINESTRINGFROMTEXT" => (1, 3, AnyNull, Geometry);
    "ST_MPOLYFROMTEXT" | "ST_MULTIPOLYGONFROMTEXT" => (1, 3, AnyNull, Geometry);
    "ST_GEOMFROMWKB" | "ST_GEOMETRYFROMWKB" => (1, 3, AnyNull, Geometry);
    "ST_POINTFROMWKB" => (1, 3, AnyNull, Geometry);
    "ST_LINEFROMWKB" | "ST_LINESTRINGFROMWKB" => (1, 3, AnyNull, Geometry);
    "ST_POLYFROMWKB" | "ST_POLYGONFROMWKB" => (1, 3, AnyNull, Geometry);
    "ST_MPOINTFROMWKB" | "ST_MULTIPOINTFROMWKB" => (1, 3, AnyNull, Geometry);
    "ST_MLINEFROMWKB" | "ST_MULTILINESTRINGFROMWKB" => (1, 3, AnyNull, Geometry);
    "ST_MPOLYFROMWKB" | "ST_MULTIPOLYGONFROMWKB" => (1, 3, AnyNull, Geometry);
    "ST_GEOMCOLLFROMWKB" | "ST_GEOMETRYCOLLECTIONFROMWKB" => (1, 3, AnyNull, Geometry);
    "ST_GEOMFROMGEOJSON" => (1, 3, AnyNull, Geometry);
    "POINT" => (2, 2, AnyNull, Geometry);
    "LINESTRING" => (1, u8::MAX, Evaluate, Geometry);
    "POLYGON" => (1, u8::MAX, Evaluate, Geometry);
    "MULTIPOINT" => (1, u8::MAX, Evaluate, Geometry);
    "MULTILINESTRING" => (1, u8::MAX, Evaluate, Geometry);
    "MULTIPOLYGON" => (1, u8::MAX, Evaluate, Geometry);
    "GEOMCOLLECTION" | "GEOMETRYCOLLECTION" => (0, u8::MAX, Evaluate, Geometry);
    "ST_ASTEXT" | "ST_ASWKT" => (1, 2, AnyNull, Text);
    "ST_ASBINARY" | "ST_ASWKB" => (1, 2, AnyNull, Blob);
    "ST_ASGEOJSON" => (1, 3, AnyNull, Json);
    "ST_GEOMETRYTYPE" => (1, 1, AnyNull, String);
    "ST_DIMENSION" => (1, 1, AnyNull, Integer);
    "ST_SRID" => (1, 2, AnyNull, SridAccessor);
    "ST_ISEMPTY" => (1, 1, AnyNull, Integer);
    "ST_ISSIMPLE" => (1, 1, AnyNull, Integer);
    "ST_ISVALID" => (1, 1, AnyNull, Integer);
    "ST_ISCLOSED" => (1, 1, AnyNull, Integer);
    "ST_X" => (1, 2, AnyNull, XAccessor);
    "ST_Y" => (1, 2, AnyNull, XAccessor);
    "ST_LATITUDE" => (1, 2, AnyNull, XAccessor);
    "ST_LONGITUDE" => (1, 2, AnyNull, XAccessor);
    "ST_STARTPOINT" => (1, 1, AnyNull, Geometry);
    "ST_ENDPOINT" => (1, 1, AnyNull, Geometry);
    "ST_POINTN" => (2, 2, AnyNull, Geometry);
    "ST_NUMPOINTS" => (1, 1, AnyNull, Integer);
    "ST_NUMGEOMETRIES" => (1, 1, AnyNull, Integer);
    "ST_GEOMETRYN" => (2, 2, AnyNull, Geometry);
    "ST_NUMINTERIORRINGS" | "ST_NUMINTERIORRING" => (1, 1, AnyNull, Integer);
    "ST_INTERIORRINGN" => (2, 2, AnyNull, Geometry);
    "ST_EXTERIORRING" => (1, 1, AnyNull, Geometry);
    "ST_AREA" => (1, 1, AnyNull, Double);
    "ST_LENGTH" => (1, 2, AnyNull, Double);
    "ST_DISTANCE" => (2, 3, AnyNull, Double);
    "ST_COVERS" => (2, 2, AnyNull, Integer);
    "ST_COVEREDBY" => (2, 2, AnyNull, Integer);
    "ST_CONTAINSPROPERLY" => (2, 2, AnyNull, Integer);
    "ST_RELATE" => (2, 3, AnyNull, Relation);
    "ST_RELATEMATCH" => (2, 2, AnyNull, Integer);
    "ST_DISTANCESPHEROID" => (2, 2, AnyNull, Double);
    "ST_DWITHINSPHEROID" => (3, 3, AnyNull, Integer);
    "ST_AREASPHEROID" => (1, 1, AnyNull, Double);
    "ST_LENGTHSPHEROID" => (1, 1, AnyNull, Double);
    "ST_MAKEVALID" => (1, 2, AnyNull, Geometry);
    "ST_UNARYUNION" => (1, 1, AnyNull, Geometry);
    "ST_SUBDIVIDE" => (1, 2, AnyNull, Geometry);
    "ST_DWITHIN" => (3, 3, AnyNull, Integer);
    "ST_DISTANCE_SPHERE" => (2, 3, AnyNull, Double);
    "ST_FRECHETDISTANCE" => (2, 2, AnyNull, Double);
    "ST_HAUSDORFFDISTANCE" => (2, 2, AnyNull, Double);
    "ST_CENTROID" => (1, 1, AnyNull, Geometry);
    "ST_ENVELOPE" => (1, 1, AnyNull, Geometry);
    "ST_CONVEXHULL" => (1, 1, AnyNull, Geometry);
    "ST_MAKEENVELOPE" => (2, 5, AnyNull, Geometry);
    "ST_SWAPXY" => (1, 1, AnyNull, Geometry);
    "ST_VALIDATE" => (1, 1, AnyNull, Geometry);
    "ST_LINEINTERPOLATEPOINT" => (2, 2, AnyNull, Geometry);
    "ST_LINEINTERPOLATEPOINTS" => (2, 2, AnyNull, Geometry);
    "ST_POINTATDISTANCE" => (2, 2, AnyNull, Geometry);
    "ST_SIMPLIFY" => (2, 2, AnyNull, Geometry);
    "ST_TRANSFORM" => (2, 3, AnyNull, Geometry);
    "MBRCONTAINS" => (2, 2, AnyNull, Integer);
    "MBRWITHIN" => (2, 2, AnyNull, Integer);
    "MBRINTERSECTS" => (2, 2, AnyNull, Integer);
    "MBRDISJOINT" => (2, 2, AnyNull, Integer);
    "MBREQUALS" => (2, 2, AnyNull, Integer);
    "MBRTOUCHES" => (2, 2, AnyNull, Integer);
    "MBROVERLAPS" => (2, 2, AnyNull, Integer);
    "MBRCOVEREDBY" => (2, 2, AnyNull, Integer);
    "MBRCOVERS" => (2, 2, AnyNull, Integer);
    "ST_INTERSECTS" => (2, 2, AnyNull, Integer);
    "ST_DISJOINT" => (2, 2, AnyNull, Integer);
    "ST_CONTAINS" => (2, 2, AnyNull, Integer);
    "ST_WITHIN" => (2, 2, AnyNull, Integer);
    "ST_EQUALS" => (2, 2, AnyNull, Integer);
    "ST_TOUCHES" => (2, 2, AnyNull, Integer);
    "ST_CROSSES" => (2, 2, AnyNull, Integer);
    "ST_OVERLAPS" => (2, 2, AnyNull, Integer);
    "ST_GEOHASH" => (2, 3, AnyNull, String);
    "ST_LATFROMGEOHASH" => (1, 1, AnyNull, Double);
    "ST_LONGFROMGEOHASH" => (1, 1, AnyNull, Double);
    "ST_POINTFROMGEOHASH" => (1, 2, AnyNull, Geometry);
    "ST_BUFFER_STRATEGY" => (1, 3, AnyNull, Blob);
    "ST_COLLECT" => (1, 1, AnyNull, Geometry);
    "ST_UNION" => (2, 3, AnyNull, Geometry);
    "ST_INTERSECTION" => (2, 3, AnyNull, Geometry);
    "ST_DIFFERENCE" => (2, 3, AnyNull, Geometry);
    "ST_SYMDIFFERENCE" => (2, 3, AnyNull, Geometry);
    "ST_BUFFER" => (2, u8::MAX, AnyNull, Geometry);
}

/// True when `upper` (an already upper-cased function name) is a spatial
/// function handled by [`eval`].
pub(crate) fn is_geo_function(upper: &str) -> bool {
    function_spec(upper).is_some()
}

/// Result metadata for a spatial call. Setter overloads of ST_X/ST_Y/ST_SRID
/// return a geometry while their accessor overloads return numeric scalars,
/// so arity is part of the compatibility contract.
pub(crate) fn result_type(upper: &str, arity: usize) -> Option<ColumnType> {
    function_spec(upper).map(|spec| {
        debug_assert_eq!(spec.protocol_flags, 0);
        debug_assert_eq!(spec.protocol_collation, 63);
        spec.result_type(arity)
    })
}

pub(crate) fn is_geometry_collection_constructor(name: &str) -> bool {
    [
        "LINESTRING",
        "POLYGON",
        "MULTIPOINT",
        "MULTILINESTRING",
        "MULTIPOLYGON",
        "GEOMETRYCOLLECTION",
        "GEOMCOLLECTION",
    ]
    .iter()
    .any(|constructor| name.eq_ignore_ascii_case(constructor))
}

/// SQL NULL retains its bind-time geometry type. Untyped NULL and strings
/// remain invalid constructor arguments, even beside a typed geometry NULL.
pub(crate) fn eval_geometry_constructor(
    name: &str,
    values: &[Value],
    geometry_arguments: bool,
) -> Result<Value, QueryError> {
    eval_geometry_constructor_refs(name, values.iter(), geometry_arguments)
}

/// Constructor arguments may borrow immutable row/constant payloads. The
/// iterator still represents every argument, evaluated once in source order.
pub(crate) fn eval_geometry_constructor_refs<'a, I>(
    name: &str,
    values: I,
    geometry_arguments: bool,
) -> Result<Value, QueryError>
where
    I: ExactSizeIterator<Item = &'a Value> + Clone,
{
    let upper = if name.bytes().any(|b| b.is_ascii_lowercase()) {
        std::borrow::Cow::Owned(name.to_ascii_uppercase())
    } else {
        std::borrow::Cow::Borrowed(name)
    };
    let spec = function_spec(&upper).expect("bound geometry constructor");
    if values.len() < usize::from(spec.min_args) || values.len() > usize::from(spec.max_args) {
        return Err(wrong_count(name));
    }
    if geometry_arguments && values.clone().any(|value| matches!(value, Value::Null)) {
        return Ok(Value::Null);
    }
    let target = match spec.canonical_id {
        "LINESTRING" => WKB_LINESTRING,
        "POLYGON" => WKB_POLYGON,
        "MULTIPOINT" => WKB_MULTIPOINT,
        "MULTILINESTRING" => WKB_MULTILINESTRING,
        "MULTIPOLYGON" => WKB_MULTIPOLYGON,
        "GEOMCOLLECTION" => WKB_GEOMETRYCOLLECTION,
        _ => return eval(&upper, name, &values.cloned().collect::<Vec<_>>()),
    };
    typed_collection_ctor_refs(name, values, target)
}

/// Evaluate a spatial function. `values` are the already-evaluated argument
/// values. NULL in any argument yields SQL NULL for every spatial function.
pub(crate) fn eval(upper: &str, name: &str, values: &[Value]) -> Result<Value, QueryError> {
    std::panic::catch_unwind(|| eval_checked(upper, name, values))
        .map_err(|_| super::invalid_gis_data(name))?
}

fn eval_checked(upper: &str, name: &str, values: &[Value]) -> Result<Value, QueryError> {
    let Some(spec) = function_spec(upper) else {
        return Err(geo_err(
            crate::error::catalog::ER_SP_DOES_NOT_EXIST,
            format!("spatial function '{name}' is not supported"),
        ));
    };
    debug_assert_eq!(spec.sql_name, upper);
    if values.len() < usize::from(spec.min_args) || values.len() > usize::from(spec.max_args) {
        return Err(wrong_count(name));
    }
    if spec.canonical_id == "ST_MAKEENVELOPE" && values.len() == 3 {
        return Err(wrong_count(name));
    }
    match spec.null_policy {
        SpatialNullPolicy::AnyNull if values.iter().any(|v| matches!(v, Value::Null)) => {
            return Ok(Value::Null);
        }
        SpatialNullPolicy::AnyNull => {}
        SpatialNullPolicy::Evaluate => {}
    }
    let result = match spec.canonical_id {
        "ST_PERIMETERSPHEROID"
        | "ST_INTERSECTSSPHEROID"
        | "ST_COVERSSPHEROID"
        | "ST_COVEREDBYSPHEROID"
        | "ST_INTERSECTIONSPHEROID"
        | "ST_BUFFERSPHEROID" => extensions::geography::geographic(spec.canonical_id, values),
        "ST_NODE"
        | "ST_POLYGONIZE"
        | "ST_BUILDAREA"
        | "ST_COVERAGEUNION"
        | "ST_CLUSTERINTERSECTING"
        | "ST_SPLIT"
        | "ST_CLUSTERWITHIN"
        | "ST_COVERAGEEDGES"
        | "ST_COVERAGEINVALIDEDGES"
        | "ST_COVERAGESIMPLIFY"
        | "ST_COVERAGECLEAN"
        | "ST_CLUSTERDBSCAN"
        | "ST_CLUSTERKMEANS"
        | "ST_CLUSTERINTERSECTINGWIN"
        | "ST_CLUSTERWITHINWIN"
        | "ST_CLUSTERRELATEWIN" => analytics::evaluate(spec.canonical_id, values),
        "ST_TILEENVELOPE" | "ST_SQUARE" | "ST_HEXAGON" | "ST_SQUAREGRID" | "ST_HEXAGONGRID"
        | "ST_ASMVTGEOM" | "ST_MVTFEATURE" | "ST_ASMVT" => {
            tile::evaluate(spec.canonical_id, values)
        }
        "ST_GEOMFROMEWKT"
        | "ST_GEOMFROMEWKB"
        | "ST_BOUNDARY"
        | "ST_POINTONSURFACE"
        | "ST_REVERSE"
        | "ST_MULTI"
        | "ST_COLLECTIONHOMOGENIZE"
        | "ST_FORCECOLLECTION"
        | "ST_COLLECTIONEXTRACT"
        | "ST_LINEMERGE"
        | "ST_REMOVEREPEATEDPOINTS"
        | "ST_CLOSESTPOINT"
        | "ST_SHORTESTLINE"
        | "ST_SEGMENTIZE"
        | "ST_MAKELINE"
        | "ST_REDUCEPRECISION"
        | "ST_SIMPLIFYPRESERVETOPOLOGY"
        | "ST_SNAPTOGRID"
        | "ST_LINESUBSTRING"
        | "ST_PROJECT"
        | "ST_SNAP"
        | "ST_MAKEPOLYGON"
        | "ST_PERIMETER"
        | "ST_LINELOCATEPOINT"
        | "ST_AZIMUTH"
        | "ST_NPOINTS"
        | "ST_NRINGS"
        | "ST_NDIMS"
        | "ST_COORDDIM"
        | "ST_ISCOLLECTION"
        | "ST_ISRING"
        | "ST_ASEWKT"
        | "ST_ISVALIDREASON"
        | "ST_ASHEXEWKB"
        | "ST_ASEWKB"
        | "ST_ISVALIDDETAIL"
        | "ST_ISSIMPLEDETAIL" => planar::eval(spec.canonical_id, values),
        // ---- constructors ----
        "ST_GEOMFROMTEXT" => from_text(name, values, None),
        "ST_POINTFROMTEXT" => from_text(name, values, Some(WKB_POINT)),
        "ST_LINEFROMTEXT" => from_text(name, values, Some(WKB_LINESTRING)),
        "ST_POLYFROMTEXT" => from_text(name, values, Some(WKB_POLYGON)),
        "ST_MPOINTFROMTEXT" => from_text(name, values, Some(WKB_MULTIPOINT)),
        "ST_MLINEFROMTEXT" => from_text(name, values, Some(WKB_MULTILINESTRING)),
        "ST_MPOLYFROMTEXT" => from_text(name, values, Some(WKB_MULTIPOLYGON)),
        "ST_GEOMCOLLFROMTEXT" => from_text(name, values, Some(WKB_GEOMETRYCOLLECTION)),
        "ST_GEOMFROMWKB" => from_wkb(name, values, None),
        "ST_POINTFROMWKB" => from_wkb(name, values, Some(WKB_POINT)),
        "ST_LINEFROMWKB" => from_wkb(name, values, Some(WKB_LINESTRING)),
        "ST_POLYFROMWKB" => from_wkb(name, values, Some(WKB_POLYGON)),
        "ST_MPOINTFROMWKB" => from_wkb(name, values, Some(WKB_MULTIPOINT)),
        "ST_MLINEFROMWKB" => from_wkb(name, values, Some(WKB_MULTILINESTRING)),
        "ST_MPOLYFROMWKB" => from_wkb(name, values, Some(WKB_MULTIPOLYGON)),
        "ST_GEOMCOLLFROMWKB" => from_wkb(name, values, Some(WKB_GEOMETRYCOLLECTION)),
        "ST_GEOMFROMGEOJSON" => geom_from_geojson(name, values),
        "POINT" => point_ctor(name, values),
        "LINESTRING" => typed_collection_ctor(name, values, WKB_LINESTRING),
        "POLYGON" => typed_collection_ctor(name, values, WKB_POLYGON),
        "MULTIPOINT" => typed_collection_ctor(name, values, WKB_MULTIPOINT),
        "MULTILINESTRING" => typed_collection_ctor(name, values, WKB_MULTILINESTRING),
        "MULTIPOLYGON" => typed_collection_ctor(name, values, WKB_MULTIPOLYGON),
        "GEOMCOLLECTION" => typed_collection_ctor(name, values, WKB_GEOMETRYCOLLECTION),

        // ---- format ----
        "ST_ASTEXT" => {
            let mut g = geom_value(&values[0], name)?;
            apply_axis_option(name, &mut g.geom, g.srid, values.get(1))?;
            Ok(Value::String(write_wkt(&g.geom)))
        }
        "ST_ASBINARY" => {
            let mut g = geom_value(&values[0], name)?;
            apply_axis_option(name, &mut g.geom, g.srid, values.get(1))?;
            Ok(Value::Bytes(write_wkb(&g.geom)))
        }
        "ST_ASGEOJSON" => as_geojson(name, values),

        // ---- properties ----
        "ST_GEOMETRYTYPE" => {
            let g = one_geom(name, values)?;
            Ok(Value::String(g.geom.type_name().to_string()))
        }
        "ST_DIMENSION" => {
            let g = one_geom(name, values)?;
            Ok(g.geom
                .dimension()
                .map(|d| Value::Int(d as i64))
                .unwrap_or(Value::Null))
        }
        "ST_SRID" => st_srid(name, values),
        "ST_ISEMPTY" => {
            let g = one_geom(name, values)?;
            Ok(Value::Int(g.geom.is_empty() as i64))
        }
        "ST_ISSIMPLE" => {
            let g = one_geom(name, values)?;
            Ok(Value::Int(is_simple(&g.geom)? as i64))
        }
        "ST_ISVALID" => {
            let g = one_geom(name, values)?;
            Ok(Value::Int(is_valid(&g.geom) as i64))
        }
        "ST_ISCLOSED" => {
            let g = one_geom(name, values)?;
            if matches!(g.geom, Geom::LineString(_) | Geom::MultiLineString(_)) {
                Ok(Value::Int(is_closed(&g.geom) as i64))
            } else {
                Ok(Value::Null)
            }
        }
        "ST_X" => xy(name, values, true),
        "ST_Y" => xy(name, values, false),
        "ST_LONGITUDE" => xy(name, values, true),
        "ST_LATITUDE" => xy(name, values, false),

        // ---- accessors ----
        "ST_STARTPOINT" => endpoint(name, values, true),
        "ST_ENDPOINT" => endpoint(name, values, false),
        "ST_POINTN" => point_n(name, values),
        "ST_NUMPOINTS" => num_points(name, values),
        "ST_NUMGEOMETRIES" => {
            let g = one_geom(name, values)?;
            Ok(Value::Int(g.geom.num_geometries() as i64))
        }
        "ST_GEOMETRYN" => geometry_n(name, values),
        "ST_NUMINTERIORRINGS" => num_interior_rings(name, values),
        "ST_INTERIORRINGN" => interior_ring_n(name, values),
        "ST_EXTERIORRING" => exterior_ring(name, values),

        // ---- measurement ----
        "ST_AREA" => st_area(name, values),
        "ST_LENGTH" => st_length(name, values),
        "ST_DISTANCE" => st_distance(name, values),
        op @ ("ST_COVERS"
        | "ST_COVEREDBY"
        | "ST_CONTAINSPROPERLY"
        | "ST_RELATE"
        | "ST_RELATEMATCH") => extensions::relate(op, values),
        op @ ("ST_DISTANCESPHEROID"
        | "ST_DWITHINSPHEROID"
        | "ST_AREASPHEROID"
        | "ST_LENGTHSPHEROID") => extensions::spheroid(op, values),
        op @ ("ST_MAKEVALID" | "ST_UNARYUNION" | "ST_SUBDIVIDE") => native::edit(op, values),
        "ST_DWITHIN" => dwithin_impl(name, &values[0], &values[1], &values[2]),
        "ST_DISTANCE_SPHERE" => st_distance_sphere(name, values),
        "ST_FRECHETDISTANCE" => discrete_curve_distance(name, values, true),
        "ST_HAUSDORFFDISTANCE" => discrete_curve_distance(name, values, false),

        // ---- construction ----
        "ST_CENTROID" => {
            let g = one_geom(name, values)?;
            require_planar(name, &g)?;
            match algo::centroid(&g.geom) {
                Some(c) => geom_to_value(Geometry::new(g.srid, Geom::Point(c))),
                None => Ok(Value::Null),
            }
        }
        "ST_ENVELOPE" => {
            let g = one_geom(name, values)?;
            require_planar(name, &g)?;
            match algo::envelope(&g.geom) {
                Some(geom) => geom_to_value(Geometry::new(g.srid, geom)),
                None => geom_to_value(Geometry::new(g.srid, Geom::GeometryCollection(Vec::new()))),
            }
        }
        "ST_CONVEXHULL" => {
            let g = one_geom(name, values)?;
            require_planar(name, &g)?;
            match algo::convex_hull(&g.geom) {
                Some(geom) => geom_to_value(Geometry::new(g.srid, geom)),
                None => Ok(Value::Null),
            }
        }
        "ST_MAKEENVELOPE" => make_envelope(name, values),
        "ST_SWAPXY" => swap_xy(name, values),
        "ST_VALIDATE" => validate_geometry(name, values),
        "ST_LINEINTERPOLATEPOINT" => line_interpolate(name, values, false, false),
        "ST_LINEINTERPOLATEPOINTS" => line_interpolate(name, values, true, false),
        "ST_POINTATDISTANCE" => line_interpolate(name, values, false, true),
        "ST_SIMPLIFY" => simplify_geometry(name, values),
        "ST_TRANSFORM" => transform_geometry(name, values),

        // ---- MBR predicates ----
        "MBRCONTAINS" => mbr_pred(name, values, MbrOp::Contains),
        "MBRWITHIN" => mbr_pred(name, values, MbrOp::Within),
        "MBRINTERSECTS" => mbr_pred(name, values, MbrOp::Intersects),
        "MBRDISJOINT" => mbr_pred(name, values, MbrOp::Disjoint),
        "MBREQUALS" => mbr_pred(name, values, MbrOp::Equals),
        "MBRTOUCHES" => mbr_pred(name, values, MbrOp::Touches),
        "MBROVERLAPS" => mbr_pred(name, values, MbrOp::Overlaps),
        "MBRCOVEREDBY" => mbr_pred(name, values, MbrOp::CoveredBy),
        "MBRCOVERS" => mbr_pred(name, values, MbrOp::Covers),

        // ---- topological predicates ----
        "ST_INTERSECTS" => st_pred(name, values, StOp::Intersects),
        "ST_DISJOINT" => st_pred(name, values, StOp::Disjoint),
        "ST_CONTAINS" => st_pred(name, values, StOp::Contains),
        "ST_WITHIN" => st_pred(name, values, StOp::Within),
        "ST_EQUALS" => st_pred(name, values, StOp::Equals),
        "ST_TOUCHES" => st_pred(name, values, StOp::Touches),
        "ST_CROSSES" => st_pred(name, values, StOp::Crosses),
        "ST_OVERLAPS" => st_pred(name, values, StOp::Overlaps),

        // ---- GeoHash encode / decode ----
        "ST_GEOHASH" => st_geohash(name, values),
        "ST_LATFROMGEOHASH" => st_from_geohash(name, values, false),
        "ST_LONGFROMGEOHASH" => st_from_geohash(name, values, true),
        "ST_POINTFROMGEOHASH" => st_point_from_geohash(name, values),

        // ---- constructive set ops ----
        "ST_UNION" | "ST_INTERSECTION" | "ST_DIFFERENCE" | "ST_SYMDIFFERENCE" | "ST_BUFFER" => {
            constructive::evaluate(upper, values)
        }
        "ST_BUFFER_STRATEGY" => st_buffer_strategy(name, values),
        "ST_COLLECT" => Err(geo_err(
            crate::error::catalog::ER_SP_DOES_NOT_EXIST,
            format!("spatial function {name} (constructive set operation) is not yet supported"),
        )),

        _ => Err(geo_err(
            crate::error::catalog::ER_SP_DOES_NOT_EXIST,
            format!("spatial function '{name}' is not supported"),
        )),
    }?;
    if matches!(result, Value::Double(value) if !value.is_finite()) {
        return Err(geo_err(
            crate::error::catalog::ER_DATA_OUT_OF_RANGE,
            format!("Spatial result is out of range in function {name}."),
        ));
    }
    Ok(result)
}

// ---------------------------------------------------------------------------
// Argument helpers
// ---------------------------------------------------------------------------

fn wrong_count(name: &str) -> QueryError {
    geo_err(
        crate::error::catalog::ER_WRONG_PARAMCOUNT_TO_NATIVE_FCT,
        format!("incorrect parameter count in the call to native function '{name}'"),
    )
}

// ---------------------------------------------------------------------------
// GeoHash (MySQL 8.0 ST_GeoHash / ST_LatFromGeoHash / ST_LongFromGeoHash)
// ---------------------------------------------------------------------------

const GEOHASH_BASE32: &[u8; 32] = b"0123456789bcdefghjkmnpqrstuvwxyz";

/// Standard geohash encoding: interleave longitude/latitude bits (longitude
/// first) into 5-bit base32 symbols, producing exactly `len` characters.
fn geohash_encode(lon: f64, lat: f64, len: usize) -> String {
    let mut lon_range = (-180.0f64, 180.0f64);
    let mut lat_range = (-90.0f64, 90.0f64);
    let mut hash = String::with_capacity(len);
    let mut even = true; // longitude on even bits
    let mut bit = 0usize;
    let mut ch = 0u8;
    while hash.len() < len {
        if even {
            let mid = (lon_range.0 + lon_range.1) / 2.0;
            if lon >= mid {
                ch |= 1 << (4 - bit);
                lon_range.0 = mid;
            } else {
                lon_range.1 = mid;
            }
        } else {
            let mid = (lat_range.0 + lat_range.1) / 2.0;
            if lat >= mid {
                ch |= 1 << (4 - bit);
                lat_range.0 = mid;
            } else {
                lat_range.1 = mid;
            }
        }
        even = !even;
        if bit < 4 {
            bit += 1;
        } else {
            hash.push(GEOHASH_BASE32[ch as usize] as char);
            bit = 0;
            ch = 0;
        }
    }
    hash
}

/// Decode a geohash to the centre (longitude, latitude) of its cell.
fn geohash_decode(hash: &str) -> Option<(f64, f64)> {
    if hash.is_empty() || !hash.is_ascii() {
        return None;
    }
    let mut lon_range = (-180.0f64, 180.0f64);
    let mut lat_range = (-90.0f64, 90.0f64);
    let mut even = true;
    for c in hash.chars() {
        let lc = c.to_ascii_lowercase() as u8;
        let cd = GEOHASH_BASE32.iter().position(|&b| b == lc)?;
        for i in 0..5 {
            let bit = (cd >> (4 - i)) & 1;
            if even {
                let mid = (lon_range.0 + lon_range.1) / 2.0;
                if bit == 1 {
                    lon_range.0 = mid;
                } else {
                    lon_range.1 = mid;
                }
            } else {
                let mid = (lat_range.0 + lat_range.1) / 2.0;
                if bit == 1 {
                    lat_range.0 = mid;
                } else {
                    lat_range.1 = mid;
                }
            }
            even = !even;
        }
    }
    fn shortest_cell_decimal((low, high): (f64, f64)) -> f64 {
        let center = (low + high) * 0.5;
        let mut factor = 1.0;
        for _ in 0..=16 {
            let rounded = (center * factor).round_ties_even() / factor;
            if (low..=high).contains(&rounded) {
                return rounded;
            }
            factor *= 10.0;
        }
        center
    }
    Some((
        shortest_cell_decimal(lon_range),
        shortest_cell_decimal(lat_range),
    ))
}

/// `ST_GeoHash(longitude, latitude, max_length)` or
/// `ST_GeoHash(point, max_length)`.
fn st_geohash(name: &str, values: &[Value]) -> Result<Value, QueryError> {
    check_range(name, values, 2, 3)?;
    let (lon, lat, len_idx) = if values.len() == 3 {
        (as_f64(&values[0])?, as_f64(&values[1])?, 2)
    } else {
        let g = geom_value(&values[0], name)?;
        if !matches!(g.srid, 0 | 4326) {
            return Err(geo_err(
                crate::error::catalog::ER_ONLY_IMPLEMENTED_FOR_SRID_0_AND_4326,
                format!("Function {name} is only defined for SRID 0 and SRID 4326."),
            ));
        }
        let Geom::Point(c) = g.geom else {
            return Err(geo_err(
                crate::error::catalog::ER_INCORRECT_TYPE,
                format!("function {name} is only defined for POINT values."),
            ));
        };
        if matches!(
            super::srs::require(g.srid, name)?.axis_order,
            super::srs::AxisOrder::LatLong
        ) {
            (c.y, c.x, 1)
        } else {
            (c.x, c.y, 1)
        }
    };
    let max_len = as_i64(&values[len_idx])?;
    if !(1..=100).contains(&max_len) {
        return Err(geo_err(
            crate::error::catalog::ER_DATA_OUT_OF_RANGE,
            format!("max geohash length value is out of range in '{name}'"),
        ));
    }
    if !(-180.0..=180.0).contains(&lon) {
        return Err(geo_err(crate::error::catalog::ER_LONGITUDE_OUT_OF_RANGE,
            format!(
                "Longitude {lon:.6} is out of range in function {name}. It must be within [-180.000000, 180.000000]."
            ),
        ));
    }
    if !(-90.0..=90.0).contains(&lat) {
        return Err(geo_err(crate::error::catalog::ER_LATITUDE_OUT_OF_RANGE,
            format!(
                "Latitude {lat:.6} is out of range in function {name}. It must be within [-90.000000, 90.000000]."
            ),
        ));
    }
    Ok(Value::String(geohash_encode(lon, lat, max_len as usize)))
}

/// `ST_LatFromGeoHash(geohash)` (want_lon=false) /
/// `ST_LongFromGeoHash(geohash)` (want_lon=true).
fn st_from_geohash(name: &str, values: &[Value], want_lon: bool) -> Result<Value, QueryError> {
    check_count(name, values, 1)?;
    let hash = text_of(&values[0]);
    let (lon, lat) = geohash_decode(&hash).ok_or_else(|| {
        geo_err(
            crate::error::catalog::ER_WRONG_VALUE_FOR_TYPE,
            format!("Incorrect arguments to {name} (not a valid geohash string)"),
        )
    })?;
    Ok(Value::Double(if want_lon { lon } else { lat }))
}

fn st_point_from_geohash(name: &str, values: &[Value]) -> Result<Value, QueryError> {
    check_count(name, values, 2)?;
    let hash = text_of(&values[0]);
    let (lon, lat) = geohash_decode(&hash).ok_or_else(|| {
        geo_err(
            crate::error::catalog::ER_WRONG_VALUE_FOR_TYPE,
            format!("Incorrect arguments to {name} (not a valid geohash string)"),
        )
    })?;
    let srid = as_srid(&values[1], name)?;
    let coord = if matches!(
        super::srs::require(srid, name)?.axis_order,
        super::srs::AxisOrder::LatLong
    ) {
        Coord { x: lat, y: lon }
    } else {
        Coord { x: lon, y: lat }
    };
    geom_to_value(Geometry::new(srid, Geom::Point(coord)))
}

fn check_count(name: &str, values: &[Value], n: usize) -> Result<(), QueryError> {
    if values.len() == n {
        Ok(())
    } else {
        Err(wrong_count(name))
    }
}

fn check_range(name: &str, values: &[Value], lo: usize, hi: usize) -> Result<(), QueryError> {
    if values.len() >= lo && values.len() <= hi {
        Ok(())
    } else {
        Err(wrong_count(name))
    }
}

/// Decode an argument that must be a geometry (column value, constructor
/// output, or internal/WKB bytes).
pub(crate) fn geom_value(v: &Value, func: &str) -> Result<Geometry, QueryError> {
    let bytes = super::geometry_input_bytes(v, func)?;
    let geometry = read_geometry(&bytes)?;
    validate_geometry_srs(&geometry, func)?;
    Ok(geometry)
}

pub(super) fn validate_geometry_srs(geometry: &Geometry, function: &str) -> Result<(), QueryError> {
    let srs = super::srs::require(geometry.srid, function)?;
    if srs.kind != super::srs::SrsKind::Geographic {
        // Reading the projected system's native linear unit here keeps the
        // parsed SRS descriptor authoritative for measurement overloads.
        let _native_metres_per_unit = srs
            .linear_unit
            .map(|unit| unit.metres_per_unit)
            .unwrap_or(1.0);
        return Ok(());
    }
    let radians_per_unit = srs
        .angular_unit
        .map(|unit| unit.radians_per_unit)
        .unwrap_or(std::f64::consts::PI / 180.0);
    let unit_limit = |radians: f64| {
        let value = radians / radians_per_unit;
        let rounded = value.round();
        if (value - rounded).abs() <= value.abs() * f64::EPSILON * 8.0 {
            rounded
        } else {
            value
        }
    };
    let half_turn = unit_limit(std::f64::consts::PI);
    let quarter_turn = unit_limit(std::f64::consts::FRAC_PI_2);
    let mut violation = None;
    geometry.geom.for_each_coord(&mut |coord| {
        if violation.is_some() {
            return;
        }
        let (latitude, longitude) = match srs.axis_order {
            super::srs::AxisOrder::LatLong => (coord.x, coord.y),
            super::srs::AxisOrder::LongLat | super::srs::AxisOrder::Xy => (coord.y, coord.x),
        };
        if !(-half_turn..=half_turn).contains(&longitude) {
            violation = Some(geo_err(
                crate::error::catalog::ER_GEOMETRY_PARAM_LONGITUDE_OUT_OF_RANGE,
                format!(
                    "Longitude {longitude} is out of range in function {function}. It must be within [-{half_turn}, {half_turn}]."
                ),
            ));
        } else if !(-quarter_turn..=quarter_turn).contains(&latitude) {
            violation = Some(geo_err(
                crate::error::catalog::ER_GEOMETRY_PARAM_LATITUDE_OUT_OF_RANGE,
                format!(
                    "Latitude {latitude} is out of range in function {function}. It must be within [-{quarter_turn}, {quarter_turn}]."
                ),
            ));
        }
    });
    violation.map_or(Ok(()), Err)
}

/// One-geometry-argument convenience.
fn one_geom(name: &str, values: &[Value]) -> Result<Geometry, QueryError> {
    check_count(name, values, 1)?;
    geom_value(&values[0], name)
}

fn two_geoms(name: &str, values: &[Value]) -> Result<(Geometry, Geometry), QueryError> {
    check_count(name, values, 2)?;
    Ok((geom_value(&values[0], name)?, geom_value(&values[1], name)?))
}

fn text_of(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Bytes(b) => String::from_utf8_lossy(b).into_owned(),
        other => other.to_display_string(),
    }
}

fn as_i64(v: &Value) -> Result<i64, QueryError> {
    crate::engine::expr::int_value(v)
}

fn as_f64(v: &Value) -> Result<f64, QueryError> {
    crate::engine::expr::numeric(v)
}

fn as_srid(v: &Value, function: &str) -> Result<u32, QueryError> {
    let value = crate::engine::expr::cast_to_integer(v, true)?;
    let Value::UInt(value) = value else {
        unreachable!("unsigned CAST")
    };
    let srid = u32::try_from(value).map_err(|_| {
        geo_err(
            crate::error::catalog::ER_DATA_OUT_OF_RANGE,
            "SRID value is out of range",
        )
    })?;
    super::srs::require(srid, function)?;
    Ok(srid)
}

fn geom_to_value(g: Geometry) -> Result<Value, QueryError> {
    validate_geometry_srs(&g, "geometry constructor")?;
    Ok(Value::Geometry(write_geometry(&g)?))
}

pub(crate) fn require_planar(name: &str, geometry: &Geometry) -> Result<(), QueryError> {
    if super::srs::require(geometry.srid, name)?.kind == super::srs::SrsKind::Geographic {
        return Err(geo_err(
            crate::error::catalog::ER_NOT_IMPLEMENTED_FOR_GEOGRAPHIC_SRS,
            format!("Function {name} is not implemented for geographic spatial reference systems."),
        ));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Constructors
// ---------------------------------------------------------------------------

fn apply_axis_option(
    name: &str,
    geom: &mut Geom,
    srid: u32,
    option: Option<&Value>,
) -> Result<(), QueryError> {
    let Some(option) = option else { return Ok(()) };
    let text = text_of(option);
    let text = text.trim().to_ascii_lowercase();
    use crate::error::catalog::{
        ER_DUPLICATE_OPTION_KEY, ER_INVALID_OPTION_KEY, ER_INVALID_OPTION_KEY_VALUE_PAIR,
        ER_INVALID_OPTION_VALUE,
    };
    if text.is_empty() {
        return Ok(());
    }
    let mut axis = None;
    for pair in text.split(',') {
        let invalid_pair = || {
            geo_err(
                ER_INVALID_OPTION_KEY_VALUE_PAIR,
                format!("Invalid option pair '{pair}' in {name}"),
            )
        };
        let (key, value) = pair.split_once('=').ok_or_else(invalid_pair)?;
        let (key, value) = (key.trim(), value.trim());
        if key.is_empty() || value.is_empty() || value.contains('=') {
            return Err(invalid_pair());
        }
        if key != "axis-order" {
            return Err(geo_err(
                ER_INVALID_OPTION_KEY,
                format!("Invalid option key '{key}' in {name}"),
            ));
        }
        if axis.is_some() {
            return Err(geo_err(
                ER_DUPLICATE_OPTION_KEY,
                format!("Duplicate option '{key}' in {name}"),
            ));
        }
        axis = Some(match value {
            "srid-defined" => None,
            "lat-long" => Some(super::srs::AxisOrder::LatLong),
            "long-lat" => Some(super::srs::AxisOrder::LongLat),
            _ => {
                return Err(geo_err(
                    ER_INVALID_OPTION_VALUE,
                    format!("Invalid axis order '{value}' in {name}"),
                ))
            }
        });
    }
    let Some(Some(axis)) = axis else {
        return Ok(());
    };
    let srs = super::srs::require(srid, name)?;
    if srs.kind == super::srs::SrsKind::Geographic && axis != srs.axis_order {
        geom.for_each_coord_mut(&mut |c| std::mem::swap(&mut c.x, &mut c.y));
    }
    Ok(())
}

fn from_text(name: &str, values: &[Value], require: Option<u32>) -> Result<Value, QueryError> {
    check_range(name, values, 1, 3)?;
    // MySQL coerces/validates the optional SRID before parsing WKT. This
    // ordering matters when both arguments are invalid: a numeric overflow is
    // reported instead of being masked by malformed geometry text.
    let srid = match values.get(1) {
        Some(v) => as_srid(v, name)?,
        None => 0,
    };
    let mut geom = parse_wkt(&text_of(&values[0]))?;
    apply_axis_option(name, &mut geom, srid, values.get(2))?;
    if let Some(code) = require {
        if geom.type_code() != code {
            return Err(geo_err(
                crate::error::catalog::ER_UNEXPECTED_GEOMETRY_TYPE,
                format!("Unexpected geometry type in function {name}."),
            ));
        }
    }
    geom_to_value(Geometry::new(srid, geom))
}

fn from_wkb(name: &str, values: &[Value], require: Option<u32>) -> Result<Value, QueryError> {
    check_range(name, values, 1, 3)?;
    let srid = match values.get(1) {
        Some(v) => as_srid(v, name)?,
        None => 0,
    };
    let mut geom = match &values[0] {
        // ST_AsBinary output is bare WKB; a geometry value carries its WKB too.
        Value::Bytes(b) => read_wkb(b)?,
        Value::Geometry(b) => read_geometry(b)?.geom,
        other => read_wkb(text_of(other).as_bytes())?,
    };
    apply_axis_option(name, &mut geom, srid, values.get(2))?;
    if let Some(code) = require {
        if geom.type_code() != code {
            return Err(geo_err(
                crate::error::catalog::ER_UNEXPECTED_GEOMETRY_TYPE,
                format!("Unexpected geometry type in function {name}."),
            ));
        }
    }
    geom_to_value(Geometry::new(srid, geom))
}

fn geojson_integer(value: &Value, index: usize, max: i64) -> Result<i64, QueryError> {
    if !matches!(
        value,
        Value::Int(_) | Value::UInt(_) | Value::String(_) | Value::SmallString(_) | Value::Bytes(_)
    ) {
        return Err(geo_err(
            crate::error::catalog::ER_INCORRECT_TYPE,
            format!("Incorrect type for argument {index} in function ST_AsGeoJSON"),
        ));
    }
    let n = as_i64(value)?;
    if !(0..=max).contains(&n) {
        return Err(geo_err(
            crate::error::catalog::ER_WRONG_VALUE_FOR_TYPE,
            format!("Incorrect integer value '{n}' for argument {index} in function ST_AsGeoJSON"),
        ));
    }
    Ok(n)
}

// Compute boxes after axis conversion and rounding. Children in a collection
// have individual boxes, while the CRS belongs only to the top-level object.
fn geojson_bbox(node: &mut serde_json::Value) -> Option<[f64; 4]> {
    use serde_json::Value as J;
    let mut bounds: Option<[f64; 4]> = None;
    let children = match node {
        J::Object(fields) => {
            if fields.contains_key("coordinates") {
                fields.get_mut("coordinates")
            } else {
                fields.get_mut("geometries")
            }
        }
        J::Array(items) if items.len() == 2 && items[0].is_number() => {
            let (x, y) = (items[0].as_f64()?, items[1].as_f64()?);
            return Some([x, y, x, y]);
        }
        J::Array(items) => {
            for item in items {
                if let Some(b) = geojson_bbox(item) {
                    let out = bounds.get_or_insert(b);
                    out[0] = out[0].min(b[0]);
                    out[1] = out[1].min(b[1]);
                    out[2] = out[2].max(b[2]);
                    out[3] = out[3].max(b[3]);
                }
            }
            return bounds;
        }
        _ => return None,
    };
    let b = geojson_bbox(children?)?;
    node["bbox"] = serde_json::json!(b);
    Some(b)
}

fn as_geojson(name: &str, values: &[Value]) -> Result<Value, QueryError> {
    check_range(name, values, 1, 3)?;
    let digits = values
        .get(1)
        .map(|v| geojson_integer(v, 2, i64::from(i32::MAX)))
        .transpose()?;
    let flags = values
        .get(2)
        .map(|v| geojson_integer(v, 3, 7))
        .transpose()?
        .unwrap_or(0);
    let mut g = geom_value(&values[0], name)?;
    let srid = g.srid;
    if let Some(n) = digits.filter(|n| *n <= 308) {
        let factor = 10f64.powi(n as i32);
        let round = |v: f64| {
            let scaled = v * factor;
            if scaled.is_finite() {
                scaled.round_ties_even() / factor
            } else {
                v
            }
        };
        g.geom.for_each_coord_mut(&mut |c| {
            c.x = round(c.x);
            c.y = round(c.y);
        });
    }
    let mut json = super::geometry_json_value(g)?;
    if flags & 1 != 0 {
        geojson_bbox(&mut json);
    }
    if flags & 6 != 0 && srid != 0 {
        let id = if flags & 4 != 0 {
            format!("urn:ogc:def:crs:EPSG::{srid}")
        } else {
            format!("EPSG:{srid}")
        };
        json["crs"] = serde_json::json!({"type":"name","properties":{"name":id}});
    }
    Ok(Value::Json(crate::engine::json::from_serde(&json)))
}

fn geom_from_geojson(name: &str, values: &[Value]) -> Result<Value, QueryError> {
    check_range(name, values, 1, 3)?;
    // MySQL defaults the result SRID to 4326 for GeoJSON; an explicit SRID is
    // the 3rd argument.
    let srid = values
        .get(2)
        .map(|value| as_srid(value, name))
        .transpose()?;
    let option = values.get(1).map(as_i64).transpose()?.unwrap_or(1);
    if !(1..=4).contains(&option) {
        return Err(buffer_strategy_arguments_error(name));
    }
    let Some(mut g) = super::geojson::from_geojson_sql(&text_of(&values[0]), srid, option != 1)?
    else {
        return Ok(Value::Null);
    };
    if matches!(
        super::srs::require(g.srid, name)?.axis_order,
        super::srs::AxisOrder::LatLong
    ) {
        // GeoJSON is always longitude/latitude. Convert to the SRS-defined
        // axis order used by MySQL's internal/WKT representation.
        g.geom.for_each_coord_mut(&mut |coord| {
            std::mem::swap(&mut coord.x, &mut coord.y);
        });
    }
    geom_to_value(g)
}

fn point_ctor(name: &str, values: &[Value]) -> Result<Value, QueryError> {
    check_count(name, values, 2)?;
    let x = as_f64(&values[0])?;
    let y = as_f64(&values[1])?;
    geom_to_value(Geometry::new(0, Geom::Point(Coord { x, y })))
}

fn typed_collection_ctor(
    name: &str,
    values: &[Value],
    target_type: u32,
) -> Result<Value, QueryError> {
    typed_collection_ctor_refs(name, values.iter(), target_type)
}

fn typed_collection_ctor_refs<'a, I>(
    name: &str,
    values: I,
    target_type: u32,
) -> Result<Value, QueryError>
where
    I: ExactSizeIterator<Item = &'a Value>,
{
    let mut srid = None;
    let mut parts = Vec::with_capacity(values.len());
    for value in values {
        if !matches!(value, Value::Geometry(_)) {
            return Err(geo_err(
                crate::error::catalog::ER_ILLEGAL_VALUE_FOR_TYPE,
                format!("Illegal non geometric value found during parsing in function {name}"),
            ));
        }
        let geometry = geom_value(value, name)?;
        match srid {
            Some(expected) if expected != geometry.srid => {
                return Err(srid_mismatch(name, expected, geometry.srid))
            }
            None => srid = Some(geometry.srid),
            _ => {}
        }
        parts.push(geometry.geom);
    }
    let wrong_type = || {
        geo_err(
            crate::error::catalog::ER_GIS_INVALID_DATA,
            format!("Invalid GIS data provided to function {name}."),
        )
    };
    let geom = match target_type {
        WKB_LINESTRING => Geom::LineString(
            parts
                .into_iter()
                .map(|part| match part {
                    Geom::Point(coord) => Ok(coord),
                    _ => Err(wrong_type()),
                })
                .collect::<Result<Vec<_>, _>>()?,
        ),
        WKB_POLYGON => Geom::Polygon(
            parts
                .into_iter()
                .map(|part| match part {
                    Geom::LineString(line) => Ok(line),
                    _ => Err(wrong_type()),
                })
                .collect::<Result<Vec<_>, _>>()?,
        ),
        WKB_MULTIPOINT => Geom::MultiPoint(
            parts
                .into_iter()
                .map(|part| match part {
                    Geom::Point(coord) => Ok(coord),
                    _ => Err(wrong_type()),
                })
                .collect::<Result<Vec<_>, _>>()?,
        ),
        WKB_MULTILINESTRING => Geom::MultiLineString(
            parts
                .into_iter()
                .map(|part| match part {
                    Geom::LineString(line) => Ok(line),
                    _ => Err(wrong_type()),
                })
                .collect::<Result<Vec<_>, _>>()?,
        ),
        WKB_MULTIPOLYGON => Geom::MultiPolygon(
            parts
                .into_iter()
                .map(|part| match part {
                    Geom::Polygon(polygon) => Ok(polygon),
                    _ => Err(wrong_type()),
                })
                .collect::<Result<Vec<_>, _>>()?,
        ),
        WKB_GEOMETRYCOLLECTION => Geom::GeometryCollection(parts),
        _ => return Err(wrong_type()),
    };
    geom_to_value(Geometry::new(srid.unwrap_or(0), geom))
}

fn make_envelope(name: &str, values: &[Value]) -> Result<Value, QueryError> {
    if values.len() >= 4 {
        let srid = values
            .get(4)
            .map(|v| as_srid(v, name))
            .transpose()?
            .unwrap_or(0);
        let a = Coord {
            x: as_f64(&values[0])?,
            y: as_f64(&values[1])?,
        };
        let b = Coord {
            x: as_f64(&values[2])?,
            y: as_f64(&values[3])?,
        };
        let mut g = Geometry::new(
            srid,
            Geom::Polygon(vec![vec![
                a,
                Coord { x: a.x, y: b.y },
                b,
                Coord { x: b.x, y: a.y },
                a,
            ]]),
        );
        planar::external_axes(&mut g)?;
        return geom_to_value(g);
    }
    let (left, right) = two_geoms(name, values)?;
    require_planar(name, &left)?;
    require_planar(name, &right)?;
    if left.srid != right.srid {
        return Err(srid_mismatch(name, left.srid, right.srid));
    }
    let (Geom::Point(a), Geom::Point(b)) = (left.geom, right.geom) else {
        return Err(invalid_gis_data(name));
    };
    let envelope =
        algo::envelope(&Geom::MultiPoint(vec![a, b])).ok_or_else(|| invalid_gis_data(name))?;
    geom_to_value(Geometry::new(0, envelope))
}

fn swap_xy(name: &str, values: &[Value]) -> Result<Value, QueryError> {
    fn swap(geom: &mut Geom) {
        geom.for_each_coord_mut(&mut |coord| std::mem::swap(&mut coord.x, &mut coord.y));
    }

    let mut geometry = one_geom(name, values)?;
    swap(&mut geometry.geom);
    geom_to_value(geometry)
}

fn validate_geometry(name: &str, values: &[Value]) -> Result<Value, QueryError> {
    let geometry = one_geom(name, values)?;
    if is_valid(&geometry.geom) {
        geom_to_value(geometry)
    } else {
        Ok(Value::Null)
    }
}

// ---------------------------------------------------------------------------
// Properties / accessors
// ---------------------------------------------------------------------------

fn st_srid(name: &str, values: &[Value]) -> Result<Value, QueryError> {
    check_range(name, values, 1, 2)?;
    let mut g = geom_value(&values[0], name)?;
    match values.get(1) {
        None => Ok(Value::Int(g.srid as i64)),
        Some(v) => {
            let target_srid = as_srid(v, name)?;
            let source_axis = super::srs::require(g.srid, name)?.axis_order;
            let target_axis = super::srs::require(target_srid, name)?.axis_order;
            let source_lat_long = matches!(source_axis, super::srs::AxisOrder::LatLong);
            let target_lat_long = matches!(target_axis, super::srs::AxisOrder::LatLong);
            if source_lat_long != target_lat_long {
                // MySQL preserves the semantic longitude/latitude pair when
                // assigning or removing a geographic SRID.  EPSG:4326 is
                // latitude/longitude ordered while SRID 0 is X/Y, so merely
                // replacing the id would reinterpret the ordinates.
                g.geom.for_each_coord_mut(&mut |coord| {
                    std::mem::swap(&mut coord.x, &mut coord.y);
                });
            }
            g.srid = target_srid;
            geom_to_value(g)
        }
    }
}

/// ST_X / ST_Y / ST_Longitude / ST_Latitude — `x` selects the axis.
fn xy(name: &str, values: &[Value], x_axis: bool) -> Result<Value, QueryError> {
    check_range(name, values, 1, 2)?;
    let g = geom_value(&values[0], name)?;
    let Geom::Point(c) = g.geom else {
        return Err(geo_err(
            crate::error::catalog::ER_UNEXPECTED_GEOMETRY_TYPE,
            format!("function {name} is only defined for POINT values."),
        ));
    };
    let coordinate_is_x =
        if name.eq_ignore_ascii_case("ST_LATITUDE") || name.eq_ignore_ascii_case("ST_LONGITUDE") {
            let srs = super::srs::require(g.srid, name)?;
            if srs.kind != super::srs::SrsKind::Geographic {
                return Err(geo_err(
                    crate::error::catalog::ER_SRS_NOT_GEOGRAPHIC,
                    format!("Function {name} requires a geographic spatial reference system."),
                ));
            }
            let lat_long = matches!(srs.axis_order, super::srs::AxisOrder::LatLong);
            if name.eq_ignore_ascii_case("ST_LATITUDE") {
                lat_long
            } else {
                !lat_long
            }
        } else {
            x_axis
        };
    match values.get(1) {
        None => Ok(Value::Double(if coordinate_is_x { c.x } else { c.y })),
        Some(v) => {
            let nv = as_f64(v)?;
            let newc = if coordinate_is_x {
                Coord { x: nv, y: c.y }
            } else {
                Coord { x: c.x, y: nv }
            };
            geom_to_value(Geometry::new(g.srid, Geom::Point(newc)))
        }
    }
}

fn endpoint(name: &str, values: &[Value], start: bool) -> Result<Value, QueryError> {
    let g = one_geom(name, values)?;
    let Geom::LineString(cs) = &g.geom else {
        return Ok(Value::Null);
    };
    if cs.is_empty() {
        return Ok(Value::Null);
    }
    let c = if start { cs[0] } else { cs[cs.len() - 1] };
    geom_to_value(Geometry::new(g.srid, Geom::Point(c)))
}

fn point_n(name: &str, values: &[Value]) -> Result<Value, QueryError> {
    check_count(name, values, 2)?;
    let g = geom_value(&values[0], name)?;
    let n = as_i64(&values[1])?;
    let Geom::LineString(cs) = &g.geom else {
        return Ok(Value::Null);
    };
    if n < 1 || n as usize > cs.len() {
        return Ok(Value::Null);
    }
    geom_to_value(Geometry::new(g.srid, Geom::Point(cs[(n - 1) as usize])))
}

fn num_points(name: &str, values: &[Value]) -> Result<Value, QueryError> {
    let g = one_geom(name, values)?;
    match &g.geom {
        Geom::LineString(cs) => Ok(Value::Int(cs.len() as i64)),
        _ => Ok(Value::Null),
    }
}

fn geometry_n(name: &str, values: &[Value]) -> Result<Value, QueryError> {
    check_count(name, values, 2)?;
    let g = geom_value(&values[0], name)?;
    let n = as_i64(&values[1])?;
    if n < 1 {
        return Ok(Value::Null);
    }
    let idx = (n - 1) as usize;
    let sub = match &g.geom {
        Geom::MultiPoint(ps) => ps.get(idx).map(|c| Geom::Point(*c)),
        Geom::MultiLineString(ls) => ls.get(idx).map(|l| Geom::LineString(l.clone())),
        Geom::MultiPolygon(ps) => ps.get(idx).map(|p| Geom::Polygon(p.clone())),
        Geom::GeometryCollection(gs) => gs.get(idx).cloned(),
        // A single geometry: ST_GeometryN(g, 1) yields the geometry itself.
        other => {
            if idx == 0 {
                Some(other.clone())
            } else {
                None
            }
        }
    };
    sub.map(|s| geom_to_value(Geometry::new(g.srid, s)))
        .transpose()
        .map(|value| value.unwrap_or(Value::Null))
}

fn num_interior_rings(name: &str, values: &[Value]) -> Result<Value, QueryError> {
    let g = one_geom(name, values)?;
    match &g.geom {
        Geom::Polygon(rings) => Ok(Value::Int((rings.len().saturating_sub(1)) as i64)),
        _ => Ok(Value::Null),
    }
}

fn interior_ring_n(name: &str, values: &[Value]) -> Result<Value, QueryError> {
    check_count(name, values, 2)?;
    let g = geom_value(&values[0], name)?;
    let n = as_i64(&values[1])?;
    let Geom::Polygon(rings) = &g.geom else {
        return Ok(Value::Null);
    };
    // ring 0 is the exterior; interior rings are 1-based among the holes.
    if n < 1 || n as usize >= rings.len() {
        return Ok(Value::Null);
    }
    geom_to_value(Geometry::new(
        g.srid,
        Geom::LineString(rings[n as usize].clone()),
    ))
}

fn exterior_ring(name: &str, values: &[Value]) -> Result<Value, QueryError> {
    let g = one_geom(name, values)?;
    let Geom::Polygon(rings) = &g.geom else {
        return Ok(Value::Null);
    };
    match rings.first() {
        Some(r) => geom_to_value(Geometry::new(g.srid, Geom::LineString(r.clone()))),
        None => Ok(Value::Null),
    }
}

// ---------------------------------------------------------------------------
// Measurement
// ---------------------------------------------------------------------------

fn st_area(name: &str, values: &[Value]) -> Result<Value, QueryError> {
    check_count(name, values, 1)?;
    let geometry = geom_value(&values[0], name)?;
    let srs = super::srs::require(geometry.srid, name)?;
    reject_geographic_srs(name, srs)?;
    if !matches!(geometry.geom, Geom::Polygon(_) | Geom::MultiPolygon(_)) {
        return Err(geo_err(
            crate::error::catalog::ER_UNEXPECTED_GEOMETRY_TYPE,
            format!(
                "{name} requires Polygon or MultiPolygon, got {}",
                geometry.geom.type_name()
            ),
        ));
    }
    Ok(Value::Double(algo::area(&geometry.geom)))
}

fn st_length(name: &str, values: &[Value]) -> Result<Value, QueryError> {
    check_range(name, values, 1, 2)?;
    let g = geom_value(&values[0], name)?;
    let srs = super::srs::require(g.srid, name)?;
    reject_geographic_srs(name, srs)?;
    let length = match &g.geom {
        Geom::LineString(_) | Geom::MultiLineString(_) => algo::length(&g.geom),
        _ => return Ok(Value::Null),
    };
    let scale = measurement_unit_scale(name, srs, values.get(1))?;
    Ok(Value::Double(length * scale))
}

pub(crate) fn dwithin_refs(
    name: &str,
    left: &Value,
    right: &Value,
    radius: &Value,
) -> Result<Value, QueryError> {
    if matches!(left, Value::Null) || matches!(right, Value::Null) || matches!(radius, Value::Null)
    {
        return Ok(Value::Null);
    }
    std::panic::catch_unwind(|| dwithin_impl(name, left, right, radius))
        .map_err(|_| super::invalid_gis_data(name))?
}

fn dwithin_impl(
    name: &str,
    left: &Value,
    right: &Value,
    radius: &Value,
) -> Result<Value, QueryError> {
    let a = geom_value(left, name)?;
    let b = geom_value(right, name)?;
    if a.srid != b.srid {
        return Err(srid_mismatch(name, a.srid, b.srid));
    }
    require_planar(name, &a)?;
    let r = as_f64(radius)?;
    if !r.is_finite() || r < 0.0 {
        return Err(geo_err(
            crate::error::catalog::ER_DATA_OUT_OF_RANGE,
            format!("{name} requires a finite nonnegative distance"),
        ));
    }
    Ok(Value::Int(i64::from(algo::dwithin_checked(
        &a.geom,
        &b.geom,
        r,
        crate::engine::cancel::check_cancelled,
    )?)))
}

fn st_distance(name: &str, values: &[Value]) -> Result<Value, QueryError> {
    check_range(name, values, 2, 3)?;
    distance_impl(name, &values[0], &values[1], values.get(2))
}

pub(crate) fn distance_refs(name: &str, left: &Value, right: &Value) -> Result<Value, QueryError> {
    if matches!(left, Value::Null) || matches!(right, Value::Null) {
        return Ok(Value::Null);
    }
    std::panic::catch_unwind(|| distance_impl(name, left, right, None))
        .map_err(|_| super::invalid_gis_data(name))?
}

/// Both operands have already been checked against the same fixed planar
/// SRS. Share the scalar distance algorithm, empty semantics and cancellation.
pub(crate) fn planar_distance(geom: &Geom, probe: &Geom) -> Result<Option<f64>, QueryError> {
    std::panic::catch_unwind(|| {
        algo::distance_checked(geom, probe, crate::engine::cancel::check_cancelled)
    })
    .map_err(|_| super::invalid_gis_data("ST_DISTANCE"))?
}

fn distance_impl(
    name: &str,
    left: &Value,
    right: &Value,
    unit: Option<&Value>,
) -> Result<Value, QueryError> {
    let a = geom_value(left, name)?;
    let b = geom_value(right, name)?;
    if a.srid != b.srid {
        return Err(srid_mismatch(name, a.srid, b.srid));
    }
    let srs = super::srs::require(a.srid, name)?;
    reject_geographic_srs(name, srs)?;
    let distance =
        algo::distance_checked(&a.geom, &b.geom, crate::engine::cancel::check_cancelled)?;
    let Some(distance) = distance else {
        return Ok(Value::Null);
    };
    let scale = measurement_unit_scale(name, srs, unit)?;
    Ok(Value::Double(distance * scale))
}

fn measurement_unit_scale(
    function: &str,
    srs: &super::srs::SrsDefinition,
    requested: Option<&Value>,
) -> Result<f64, QueryError> {
    let Some(requested) = requested else {
        return Ok(1.0);
    };
    if srs.id == 0 {
        return Err(geo_err(
            crate::error::catalog::ER_GEOMETRY_IN_UNKNOWN_LENGTH_UNIT,
            format!(
                "The geometry passed to function {} is in SRID 0, which doesn't specify a length \
                 unit. Can't convert to '{}'.",
                function.to_ascii_lowercase(),
                unit_argument_display(requested)
            ),
        ));
    }
    let name = match requested {
        Value::String(value) | Value::Decimal(value) => value.as_str(),
        Value::SmallString(value) => {
            std::str::from_utf8(value.as_slice()).map_err(|_| invalid_gis_data(function))?
        }
        Value::Bytes(value) => {
            std::str::from_utf8(value).map_err(|_| invalid_gis_data(function))?
        }
        _ => return Err(invalid_gis_data(function)),
    };
    let unit = super::srs::find_unit(name).ok_or_else(|| {
        geo_err(
            crate::error::catalog::ER_UNIT_NOT_FOUND,
            format!("There's no unit of measure named '{name}'."),
        )
    })?;
    let source_metres = match srs.kind {
        super::srs::SrsKind::Projected => srs
            .linear_unit
            .map(|unit| unit.metres_per_unit)
            .unwrap_or(1.0),
        // Geographic kernels in this module return metres.
        super::srs::SrsKind::Geographic => 1.0,
        super::srs::SrsKind::Cartesian => 1.0,
    };
    Ok(source_metres / unit.conversion_factor)
}

fn unit_argument_display(value: &Value) -> String {
    match value {
        Value::String(value) | Value::Decimal(value) => value.clone(),
        Value::SmallString(value) => String::from_utf8_lossy(value.as_slice()).into_owned(),
        Value::Bytes(value) => String::from_utf8_lossy(value).into_owned(),
        value => value.to_display_string(),
    }
}

fn reject_geographic_srs(name: &str, srs: &super::srs::SrsDefinition) -> Result<(), QueryError> {
    if srs.kind != super::srs::SrsKind::Geographic {
        return Ok(());
    }
    Err(geo_err(
        crate::error::catalog::ER_NOT_IMPLEMENTED_FOR_GEOGRAPHIC_SRS,
        format!("Function {name} is not implemented for geographic spatial reference systems."),
    ))
}

mod constructive;
mod extensions;
mod planar;
pub(crate) use extensions::geography::GeographyProbe;
mod native;

fn st_buffer_strategy(name: &str, values: &[Value]) -> Result<Value, QueryError> {
    let strategy = unit_argument_display(
        values
            .first()
            .ok_or_else(|| buffer_strategy_arguments_error(name))?,
    )
    .to_ascii_lowercase();
    let (kind, parameter) = match strategy.as_str() {
        "point_square" if values.len() == 1 => (6u32, 0.0),
        "end_flat" if values.len() == 1 => (2u32, 0.0),
        "end_round" | "join_round" | "join_miter" | "point_circle" if values.len() == 2 => {
            let parameter =
                as_f64(&values[1]).map_err(|_| buffer_strategy_arguments_error(name))?;
            if !parameter.is_finite() || parameter <= 0.0 {
                return Err(buffer_strategy_arguments_error(name));
            }
            let kind = match strategy.as_str() {
                "end_round" => 1,
                "join_round" => 3,
                "join_miter" => 4,
                "point_circle" => 5,
                _ => unreachable!(),
            };
            (kind, parameter)
        }
        _ => return Err(buffer_strategy_arguments_error(name)),
    };
    let mut encoded = Vec::with_capacity(12);
    encoded.extend_from_slice(&kind.to_le_bytes());
    encoded.extend_from_slice(&parameter.to_le_bytes());
    Ok(Value::Bytes(encoded))
}

fn buffer_strategy_arguments_error(name: &str) -> QueryError {
    geo_err(
        crate::error::catalog::ER_WRONG_ARGUMENTS,
        format!("Incorrect arguments to {name}"),
    )
}

fn st_distance_sphere(name: &str, values: &[Value]) -> Result<Value, QueryError> {
    check_range(name, values, 2, 3)?;
    let a = geom_value(&values[0], name)?;
    let b = geom_value(&values[1], name)?;
    if a.srid != b.srid {
        return Err(srid_mismatch(name, a.srid, b.srid));
    }
    let srs = super::srs::require(a.srid, name)?;
    if srs.kind == super::srs::SrsKind::Projected {
        return Err(geo_err(
            crate::error::catalog::ER_NOT_IMPLEMENTED_FOR_PROJECTED_SRS,
            format!("{name} does not support projected SRS"),
        ));
    }
    if !matches!(a.geom, Geom::Point(_) | Geom::MultiPoint(_))
        || !matches!(b.geom, Geom::Point(_) | Geom::MultiPoint(_))
    {
        return Err(geo_err(
            crate::error::catalog::ER_NOT_IMPLEMENTED_FOR_CARTESIAN_SRS,
            format!("{name} requires Point or MultiPoint"),
        ));
    }
    let normalize = |mut geom: Geom| -> Result<Geom, QueryError> {
        if srs.kind == super::srs::SrsKind::Geographic {
            let degrees = srs
                .angular_unit
                .map_or(1.0, |unit| unit.radians_per_unit.to_degrees());
            geom.for_each_coord_mut(&mut |c| {
                if srs.axis_order == super::srs::AxisOrder::LatLong {
                    std::mem::swap(&mut c.x, &mut c.y);
                }
                c.x *= degrees;
                c.y *= degrees;
            });
        }
        if a.srid == 0 {
            let mut invalid = None;
            geom.for_each_coord(&mut |c| {
                if invalid.is_none() {
                    if c.x <= -180.0 || c.x > 180.0 {
                        invalid = Some(geo_err(
                            crate::error::catalog::ER_LONGITUDE_OUT_OF_RANGE,
                            format!("Longitude {} out of range in {name}", c.x),
                        ));
                    } else if !(-90.0..=90.0).contains(&c.y) {
                        invalid = Some(geo_err(
                            crate::error::catalog::ER_LATITUDE_OUT_OF_RANGE,
                            format!("Latitude {} out of range in {name}", c.y),
                        ));
                    }
                }
            });
            if let Some(error) = invalid {
                return Err(error);
            }
        }
        Ok(geom)
    };
    let a = normalize(a.geom)?;
    let b = normalize(b.geom)?;
    let radius = match values.get(2) {
        Some(v) => as_f64(v)?,
        None => algo::DEFAULT_SPHERE_RADIUS,
    };
    if !radius.is_finite() || radius <= 0.0 {
        return Err(geo_err(
            crate::error::catalog::ER_NONPOSITIVE_RADIUS,
            "the radius must be greater than zero.",
        ));
    }
    Ok(
        algo::distance_sphere_checked(&a, &b, radius, crate::engine::cancel::check_cancelled)?
            .map(Value::Double)
            .unwrap_or(Value::Null),
    )
}

fn curve_coords<'a>(geometry: &'a Geometry, name: &str) -> Result<&'a [Coord], QueryError> {
    match &geometry.geom {
        Geom::LineString(coords) => Ok(coords),
        _ => Err(geo_err(
            match super::srs::require(geometry.srid, name)?.kind {
                super::srs::SrsKind::Cartesian | super::srs::SrsKind::Projected => {
                    crate::error::catalog::ER_NOT_IMPLEMENTED_FOR_CARTESIAN_SRS
                }
                super::srs::SrsKind::Geographic => {
                    crate::error::catalog::ER_NOT_IMPLEMENTED_FOR_GEOGRAPHIC_SRS
                }
            },
            format!("Function {name} is implemented only for LineString arguments."),
        )),
    }
}

fn coord_distance(left: Coord, right: Coord) -> f64 {
    (left.x - right.x).hypot(left.y - right.y)
}

fn discrete_curve_distance(
    name: &str,
    values: &[Value],
    frechet: bool,
) -> Result<Value, QueryError> {
    check_count(name, values, 2)?;
    let left = geom_value(&values[0], name)?;
    let right = geom_value(&values[1], name)?;
    if left.srid != right.srid {
        return Err(srid_mismatch(name, left.srid, right.srid));
    }
    require_planar(name, &left)?;
    let left = curve_coords(&left, name)?;
    let right = curve_coords(&right, name)?;
    if left.is_empty() || right.is_empty() {
        return Ok(Value::Null);
    }
    // Poll at block boundaries, not in the per-pair arithmetic.
    const BLOCK: usize = 4096;
    if !frechet {
        let directed = |a: &[Coord], b: &[Coord]| -> Result<f64, QueryError> {
            let mut worst = 0.0f64;
            for point in a {
                let mut nearest = f64::INFINITY;
                'search: for block in b.chunks(BLOCK) {
                    crate::engine::cancel::check_cancelled()?;
                    for candidate in block {
                        nearest = nearest.min(coord_distance(*point, *candidate));
                        if nearest <= worst {
                            break 'search;
                        }
                    }
                }
                worst = worst.max(nearest);
            }
            Ok(worst)
        };
        return Ok(Value::Double(
            directed(left, right)?.max(directed(right, left)?),
        ));
    }
    // The recurrence is symmetric. Keep the shorter axis in memory.
    let (left, right) = if right.len() > left.len() {
        (right, left)
    } else {
        (left, right)
    };
    let bytes = right.len().saturating_mul(std::mem::size_of::<f64>());
    let _arena = crate::engine::executor::mem_budget::ControlledMemoryCharge::try_new(
        crate::engine::executor::mem_budget::ControlledMemoryCategory::Executor,
        bytes,
    )?;
    // Only the origin has a finite predecessor outside the grid. Carry
    // the upper-left value before overwriting each cell in the single row.
    let mut row = vec![f64::INFINITY; right.len()];
    for (i, &point) in left.iter().enumerate() {
        let mut diagonal = if i == 0 { 0.0 } else { f64::INFINITY };
        let mut west = f64::INFINITY;
        for start in (0..right.len()).step_by(BLOCK) {
            crate::engine::cancel::check_cancelled()?;
            for j in start..(start + BLOCK).min(right.len()) {
                let cell = &mut row[j];
                let previous = *cell;
                west = previous
                    .min(diagonal)
                    .min(west)
                    .max(coord_distance(point, right[j]));
                *cell = west;
                diagonal = previous;
            }
        }
    }
    Ok(Value::Double(row[right.len() - 1]))
}

fn line_interpolate(
    name: &str,
    values: &[Value],
    repeated: bool,
    absolute_distance: bool,
) -> Result<Value, QueryError> {
    check_count(name, values, 2)?;
    let geometry = geom_value(&values[0], name)?;
    require_planar(name, &geometry)?;
    let coords = curve_coords(&geometry, name)?;
    if coords.len() < 2 {
        return Ok(Value::Null);
    }
    let total: f64 = coords
        .windows(2)
        .map(|segment| coord_distance(segment[0], segment[1]))
        .sum();
    let argument = as_f64(&values[1])?;
    let step = if absolute_distance {
        argument
    } else {
        argument * total
    };
    if !argument.is_finite()
        || argument < 0.0
        || !step.is_finite()
        || step < 0.0
        || (!absolute_distance && argument > 1.0)
        || (absolute_distance && step > total)
    {
        return Err(geo_err(
            crate::error::catalog::ER_DATA_OUT_OF_RANGE,
            format!("The interpolation argument is out of range in function {name}."),
        ));
    }

    // Targets are monotone. Reuse both the segment cursor and accumulated
    // distance while preserving endpoint and repeated-vertex semantics.
    let mut traversed = 0.0;
    let mut segments = coords.windows(2).enumerate().peekable();
    let mut point_at = |target: f64| -> Result<Coord, QueryError> {
        while let Some(&(i, segment)) = segments.peek() {
            if i % 4096 == 0 {
                crate::engine::cancel::check_cancelled()?;
            }
            let length = coord_distance(segment[0], segment[1]);
            if length > 0.0 && target <= traversed + length {
                let ratio = ((target - traversed) / length).clamp(0., 1.);
                return Ok(Coord {
                    x: segment[0].x + (segment[1].x - segment[0].x) * ratio,
                    y: segment[0].y + (segment[1].y - segment[0].y) * ratio,
                });
            }
            traversed += length;
            segments.next();
        }
        Ok(*coords.last().unwrap())
    };
    if !repeated {
        return geom_to_value(Geometry::new(geometry.srid, Geom::Point(point_at(step)?)));
    }
    // A valid positive fraction on a nonempty zero-length line has
    // exactly one position. Preserve the repeated form's MultiPoint type.
    if total == 0.0 && argument > 0.0 {
        return geom_to_value(Geometry::new(
            geometry.srid,
            Geom::MultiPoint(vec![coords[0]]),
        ));
    }
    if step == 0.0 {
        return Err(geo_err(
            crate::error::catalog::ER_DATA_OUT_OF_RANGE,
            format!("The interpolation fraction must be greater than zero in {name}."),
        ));
    }
    let quotient = if absolute_distance {
        total / step
    } else {
        1.0 / argument
    };
    let count = (quotient + 4.0 * f64::EPSILON * quotient.abs()).floor() as usize;
    let _arena = crate::engine::executor::mem_budget::ControlledMemoryCharge::try_new(
        crate::engine::executor::mem_budget::ControlledMemoryCategory::Executor,
        count.saturating_mul(std::mem::size_of::<Coord>()),
    )?;
    let mut points = Vec::new();
    points.try_reserve_exact(count).map_err(|_| {
        geo_err(
            crate::error::catalog::ER_OUTOFMEMORY,
            format!("Out of memory while evaluating {name}."),
        )
    })?;
    for index in 1..=count {
        if index % 1024 == 0 {
            crate::engine::cancel::check_cancelled()?;
        }
        points.push(point_at((step * index as f64).min(total))?);
    }
    geom_to_value(Geometry::new(geometry.srid, Geom::MultiPoint(points)))
}

fn simplify_geometry(name: &str, values: &[Value]) -> Result<Value, QueryError> {
    check_count(name, values, 2)?;
    let mut geometry = geom_value(&values[0], name)?;
    require_planar(name, &geometry)?;
    let tolerance = as_f64(&values[1])?;
    if !tolerance.is_finite() || tolerance <= 0.0 {
        return Err(geo_err(
            crate::error::catalog::ER_WRONG_ARGUMENTS,
            format!("The tolerance is out of range in function {name}."),
        ));
    }

    fn perpendicular_distance(point: Coord, start: Coord, end: Coord) -> f64 {
        let dx = end.x - start.x;
        let dy = end.y - start.y;
        if dx == 0.0 && dy == 0.0 {
            return coord_distance(point, start);
        }
        let length = dx.hypot(dy);
        let (ux, uy) = (dx / length, dy / length);
        let along = ((point.x - start.x) * ux + (point.y - start.y) * uy).clamp(0.0, length);
        ((point.x - start.x) - along * ux).hypot((point.y - start.y) - along * uy)
    }
    fn simplify_line(points: &[Coord], tolerance: f64) -> Result<Vec<Coord>, QueryError> {
        if points.len() <= 2 {
            return Ok(points.to_vec());
        }
        let _scratch = crate::engine::executor::mem_budget::ControlledMemoryCharge::try_new(
            crate::engine::executor::mem_budget::ControlledMemoryCategory::Executor,
            points.len().saturating_mul(
                std::mem::size_of::<Coord>() + 2 * std::mem::size_of::<usize>() + 1,
            ),
        )?;
        let mut keep = vec![false; points.len()];
        keep[0] = true;
        keep[points.len() - 1] = true;
        let mut work = Vec::with_capacity(points.len());
        work.push((0, points.len() - 1));
        while let Some((start, end)) = work.pop() {
            let mut max_distance = 0.0;
            let mut split = start;
            for index in start + 1..end {
                if index % 1024 == 0 {
                    crate::engine::cancel::check_cancelled()?;
                }
                let distance = perpendicular_distance(points[index], points[start], points[end]);
                if !distance.is_finite() {
                    return Err(geo_err(
                        crate::error::catalog::ER_DATA_OUT_OF_RANGE,
                        "ST_Simplify distance is out of range",
                    ));
                }
                if distance > max_distance {
                    max_distance = distance;
                    split = index;
                }
            }
            if max_distance > tolerance {
                keep[split] = true;
                if split > start + 1 {
                    work.push((start, split));
                }
                if end > split + 1 {
                    work.push((split, end));
                }
            }
        }
        Ok(points
            .iter()
            .zip(keep)
            .filter_map(|(point, keep)| keep.then_some(*point))
            .collect())
    }
    fn simplify(geom: &mut Geom, tolerance: f64) -> Result<(), QueryError> {
        match geom {
            Geom::LineString(line) => *line = simplify_line(line, tolerance)?,
            Geom::Polygon(rings) | Geom::MultiLineString(rings) => {
                for ring in rings {
                    *ring = simplify_line(ring, tolerance)?;
                }
            }
            Geom::MultiPolygon(polygons) => {
                for polygon in polygons {
                    for ring in polygon {
                        *ring = simplify_line(ring, tolerance)?;
                    }
                }
            }
            Geom::GeometryCollection(geometries) => {
                for geom in geometries {
                    simplify(geom, tolerance)?;
                }
            }
            Geom::Point(_) | Geom::MultiPoint(_) => {}
        }
        Ok(())
    }
    simplify(&mut geometry.geom, tolerance)?;
    fn retain_polygon(rings: &mut Vec<Vec<Coord>>) -> bool {
        if rings.first().is_none_or(|ring| ring.len() < 4) {
            return false;
        }
        rings.retain(|ring| ring.len() >= 4);
        true
    }
    fn retain_geometry(geom: &mut Geom) -> bool {
        match geom {
            Geom::Polygon(rings) => retain_polygon(rings),
            Geom::MultiPolygon(polygons) => {
                polygons.retain_mut(retain_polygon);
                !polygons.is_empty()
            }
            Geom::GeometryCollection(geometries) => {
                geometries.retain_mut(retain_geometry);
                !geometries.is_empty()
            }
            _ => true,
        }
    }
    if !retain_geometry(&mut geometry.geom) {
        return Ok(Value::Null);
    }
    super::validate_shape(&geometry.geom)?;
    geom_to_value(geometry)
}

fn transform_geometry(name: &str, values: &[Value]) -> Result<Value, QueryError> {
    check_count(name, values, 2)?;
    let mut geometry = geom_value(&values[0], name)?;
    let target = as_srid(&values[1], name)?;
    if geometry.srid == target {
        return geom_to_value(geometry);
    }
    let mut outside_projection = false;
    match (geometry.srid, target) {
        (4326, 3857) => geometry.geom.for_each_coord_mut(&mut |coord| {
            let latitude = coord.x;
            if latitude.abs() >= 90.0 {
                outside_projection = true;
                return;
            }
            let longitude = coord.y;
            coord.x = longitude.to_radians() * 6_378_137.0;
            coord.y = latitude.to_radians().tan().asinh() * 6_378_137.0;
        }),
        (3857, 4326) => geometry.geom.for_each_coord_mut(&mut |coord| {
            let longitude = (coord.x / 6_378_137.0).to_degrees();
            let latitude = (2.0 * (coord.y / 6_378_137.0).exp().atan()
                - std::f64::consts::FRAC_PI_2)
                .to_degrees();
            coord.x = latitude;
            coord.y = (longitude + 180.0).rem_euclid(360.0) - 180.0;
            if coord.y == -180.0 {
                coord.y = 180.0;
            }
        }),
        _ if native::proj_enabled() => native::transform(&mut geometry, target)?,
        _ => {
            return Err(geo_err(
                crate::error::catalog::ER_TRANSFORM_SOURCE_SRS_NOT_SUPPORTED,
                format!(
                    "Transformation from SRID {} to SRID {target} is not supported.",
                    geometry.srid
                ),
            ))
        }
    }
    if outside_projection {
        return Ok(Value::Null);
    }
    geometry.srid = target;
    geom_to_value(geometry)
}

// ---------------------------------------------------------------------------
// Predicates
// ---------------------------------------------------------------------------

fn mbr_pred(name: &str, values: &[Value], op: MbrOp) -> Result<Value, QueryError> {
    check_count(name, values, 2)?;
    mbr_pred_refs(name, &values[0], &values[1], op)
}

fn mbr_pred_refs(name: &str, left: &Value, right: &Value, op: MbrOp) -> Result<Value, QueryError> {
    let (a, b) = (geom_value(left, name)?, geom_value(right, name)?);
    mbr_pred_decoded(name, &a, &b, op)
}

fn mbr_pred_decoded(
    name: &str,
    a: &Geometry,
    b: &Geometry,
    op: MbrOp,
) -> Result<Value, QueryError> {
    if a.srid != b.srid {
        return Err(srid_mismatch(name, a.srid, b.srid));
    }
    if a.geom.is_empty() || b.geom.is_empty() {
        return Ok(Value::Null);
    }
    if !matches!(a.geom, Geom::Point(_)) || !matches!(b.geom, Geom::Point(_)) {
        require_planar(name, a)?;
    }
    Ok(mbr_predicate(op, &a.geom, &b.geom)
        .map(|t| Value::Int(t as i64))
        .unwrap_or(Value::Null))
}

fn st_pred(name: &str, values: &[Value], op: StOp) -> Result<Value, QueryError> {
    check_count(name, values, 2)?;
    st_pred_refs(name, &values[0], &values[1], op)
}

fn inapplicable(op: StOp, left_dimension: Option<i32>, right_dimension: Option<i32>) -> bool {
    (matches!(op, StOp::Touches) && left_dimension == Some(0) && right_dimension == Some(0))
        || (matches!(op, StOp::Crosses)
            && (left_dimension == Some(2) || right_dimension == Some(0)))
        || (matches!(op, StOp::Overlaps) && left_dimension != right_dimension)
}

/// Geographic access is restricted to POINT columns. Apply the same
/// dimension rules as the residual before rejecting a non-planar probe.
pub(crate) fn check_point_probe(
    name: &str,
    column_first: bool,
    geometry: &Geometry,
) -> Result<bool, QueryError> {
    if geometry.geom.is_empty() {
        return Ok(true);
    }
    let dimension = geometry.geom.dimension();
    match SpatialPredicate::from_name(name) {
        Some(SpatialPredicate::Topology(op)) => {
            let (left, right) = if column_first {
                (Some(0), dimension)
            } else {
                (dimension, Some(0))
            };
            if inapplicable(op, left, right) {
                return Ok(false);
            }
            if dimension == Some(0) {
                return Ok(true);
            }
        }
        _ if matches!(geometry.geom, Geom::Point(_)) => return Ok(true),
        _ => {}
    }
    require_planar(name, geometry)?;
    Ok(true)
}

fn st_pred_refs(name: &str, left: &Value, right: &Value, op: StOp) -> Result<Value, QueryError> {
    let (a, b) = (geom_value(left, name)?, geom_value(right, name)?);
    st_pred_decoded(name, &a, &b, op)
}

fn st_pred_decoded(name: &str, a: &Geometry, b: &Geometry, op: StOp) -> Result<Value, QueryError> {
    if a.srid != b.srid {
        return Err(srid_mismatch(name, a.srid, b.srid));
    }
    let left_dimension = a.geom.dimension();
    let right_dimension = b.geom.dimension();
    if inapplicable(op, left_dimension, right_dimension) {
        return Ok(Value::Null);
    }
    if left_dimension.is_some_and(|dimension| dimension > 0)
        || right_dimension.is_some_and(|dimension| dimension > 0)
    {
        require_planar(name, a)?;
    }
    let result = std::panic::catch_unwind(|| st_predicate(op, &a.geom, &b.geom))
        .map_err(|_| super::invalid_gis_data(name))?;
    Ok(result.map(|t| Value::Int(t as i64)).unwrap_or(Value::Null))
}

// ---------------------------------------------------------------------------
// Validity / simplicity / closedness
// ---------------------------------------------------------------------------

fn is_closed(geom: &Geom) -> bool {
    fn line_closed(cs: &[Coord]) -> bool {
        cs.len() >= 2 && cs.first() == cs.last()
    }
    match geom {
        Geom::LineString(cs) => line_closed(cs),
        Geom::MultiLineString(ls) => !ls.is_empty() && ls.iter().all(|l| line_closed(l)),
        _ => false,
    }
}

fn ring_ok(ring: &[Coord]) -> bool {
    ring.len() >= 4
        && ring.first() == ring.last()
        && algo::area(&Geom::Polygon(vec![ring.to_vec()])) > 0.0
}

fn is_valid(geom: &Geom) -> bool {
    use geo::Validation;
    if !super::relate::topology_geometry(geom).is_valid() {
        return false;
    }
    match geom {
        Geom::Point(c) => c.x.is_finite() && c.y.is_finite(),
        Geom::LineString(cs) => cs.is_empty() || cs.len() >= 2,
        Geom::Polygon(rings) => rings.is_empty() || rings.iter().all(|r| ring_ok(r)),
        Geom::MultiPoint(ps) => ps.iter().all(|c| c.x.is_finite() && c.y.is_finite()),
        Geom::MultiLineString(ls) => ls.iter().all(|l| l.is_empty() || l.len() >= 2),
        Geom::MultiPolygon(ps) => ps.iter().all(|p| p.iter().all(|r| ring_ok(r))),
        Geom::GeometryCollection(gs) => gs.iter().all(is_valid),
    }
}

fn is_simple(geom: &Geom) -> Result<bool, QueryError> {
    Ok(match geom {
        Geom::Point(_) => true,
        Geom::MultiPoint(ps) => {
            use crate::engine::executor::mem_budget::{
                ControlledMemoryCategory, ControlledMemoryCharge,
            };
            let _charge = ControlledMemoryCharge::try_new(
                ControlledMemoryCategory::Executor,
                ps.len().saturating_mul(40),
            )?;
            let mut seen = std::collections::HashSet::new();
            seen.try_reserve(ps.len()).map_err(|_| {
                crate::error::catalog::ER_OUTOFMEMORY.error("point set allocation failed")
            })?;
            let key = |v: f64| if v == 0.0 { 0 } else { v.to_bits() };
            for (i, c) in ps.iter().enumerate() {
                if i % 1024 == 0 {
                    crate::engine::cancel::check_cancelled()?;
                }
                if !seen.insert((key(c.x), key(c.y))) {
                    return Ok(false);
                }
            }
            true
        }
        Geom::LineString(cs) => line_is_simple(cs)?,
        Geom::MultiLineString(ls) => {
            for line in ls {
                if !line_is_simple(line)? {
                    return Ok(false);
                }
            }
            use geo::{coordinate_position::CoordPos, dimensions::Dimensions, Relate};
            let lines: Vec<_> = ls
                .iter()
                .map(|line| super::relate::topology_geometry(&Geom::LineString(line.clone())))
                .collect();
            for (i, a) in lines.iter().enumerate() {
                for b in &lines[i + 1..] {
                    crate::engine::cancel::check_cancelled()?;
                    let matrix = a.relate(b);
                    for (left, right) in [
                        (CoordPos::Inside, CoordPos::Inside),
                        (CoordPos::Inside, CoordPos::OnBoundary),
                        (CoordPos::OnBoundary, CoordPos::Inside),
                    ] {
                        if matrix.get(left, right) != Dimensions::Empty {
                            return Ok(false);
                        }
                    }
                }
            }
            true
        }
        Geom::GeometryCollection(geometries) => {
            for g in geometries {
                if !is_simple(g)? {
                    return Ok(false);
                }
            }
            use geo::Relate;
            let geometries: Vec<_> = geometries
                .iter()
                .map(super::relate::topology_geometry)
                .collect();
            for (i, a) in geometries.iter().enumerate() {
                for b in &geometries[i + 1..] {
                    crate::engine::cancel::check_cancelled()?;
                    let matrix = a.relate(b);
                    if !matrix.is_disjoint() && !matrix.is_touches() {
                        return Ok(false);
                    }
                }
            }
            true
        }
        // Polygon simplicity is separate from validity, matching MySQL.
        Geom::Polygon(rings) => rings.iter().all(|ring| ring_is_simple(ring)),
        Geom::MultiPolygon(polygons) => polygons
            .iter()
            .all(|rings| rings.iter().all(|ring| ring_is_simple(ring))),
    })
}

fn ring_is_simple(ring: &[Coord]) -> bool {
    if ring.windows(2).any(|segment| segment[0] == segment[1]) {
        return false;
    }
    let overlap =
        |a: Coord, b: Coord, c: Coord| algo::on_segment(a, b, c) || algo::on_segment(c, a, b);
    !ring
        .windows(3)
        .any(|points| overlap(points[0], points[1], points[2]))
        && (ring.len() < 3 || !overlap(ring[ring.len() - 2], ring[0], ring[1]))
}

/// A line is simple if no pair of non-adjacent segments intersects (a closed
/// ring is allowed to meet only at its shared endpoint).
fn line_is_simple(cs: &[Coord]) -> Result<bool, QueryError> {
    if cs.len() >= 2 && cs.iter().all(|point| *point == cs[0]) {
        return Ok(false);
    }
    if cs.len() < 3 {
        return Ok(true);
    }
    let n = cs.len() - 1; // segment count
    let closed = cs[0] == cs[n];
    for i in 0..n {
        for j in (i + 1)..n {
            if (j - i) % 1024 == 1 {
                crate::engine::cancel::check_cancelled()?;
            }
            if j == i + 1 {
                if cs[i] != cs[j]
                    && cs[j] != cs[j + 1]
                    && (algo::on_segment(cs[i], cs[j], cs[j + 1])
                        || algo::on_segment(cs[j + 1], cs[i], cs[j]))
                {
                    return Ok(false);
                }
                continue; // adjacent segments share a vertex
            }
            // First and last segment of a closed ring share the start vertex.
            if closed && i == 0 && j == n - 1 {
                continue;
            }
            if algo::segments_intersect(cs[i], cs[i + 1], cs[j], cs[j + 1]) {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

#[cfg(test)]
mod registry_tests {
    use super::*;

    #[test]
    fn mysql8046_official_spatial_surface_has_111_unique_names() {
        let mut names = GEO_FUNCTIONS.to_vec();
        names.sort_unstable();
        names.dedup();
        let extensions = [
            "ST_PERIMETERSPHEROID",
            "ST_INTERSECTSSPHEROID",
            "ST_COVERSSPHEROID",
            "ST_COVEREDBYSPHEROID",
            "ST_INTERSECTIONSPHEROID",
            "ST_BUFFERSPHEROID",
            "ST_NODE",
            "ST_POLYGONIZE",
            "ST_BUILDAREA",
            "ST_COVERAGEUNION",
            "ST_CLUSTERINTERSECTING",
            "ST_SPLIT",
            "ST_CLUSTERWITHIN",
            "ST_COVERAGEEDGES",
            "ST_COVERAGEINVALIDEDGES",
            "ST_COVERAGESIMPLIFY",
            "ST_COVERAGECLEAN",
            "ST_CLUSTERDBSCAN",
            "ST_CLUSTERKMEANS",
            "ST_CLUSTERINTERSECTINGWIN",
            "ST_CLUSTERWITHINWIN",
            "ST_CLUSTERRELATEWIN",
            "ST_TILEENVELOPE",
            "ST_SQUARE",
            "ST_HEXAGON",
            "ST_SQUAREGRID",
            "ST_HEXAGONGRID",
            "ST_ASMVTGEOM",
            "ST_MVTFEATURE",
            "ST_ASMVT",
            "ST_GEOMFROMEWKT",
            "ST_GEOMFROMEWKB",
            "ST_BOUNDARY",
            "ST_POINTONSURFACE",
            "ST_REVERSE",
            "ST_MULTI",
            "ST_COLLECTIONHOMOGENIZE",
            "ST_FORCECOLLECTION",
            "ST_COLLECTIONEXTRACT",
            "ST_LINEMERGE",
            "ST_REMOVEREPEATEDPOINTS",
            "ST_CLOSESTPOINT",
            "ST_SHORTESTLINE",
            "ST_SEGMENTIZE",
            "ST_MAKELINE",
            "ST_REDUCEPRECISION",
            "ST_SIMPLIFYPRESERVETOPOLOGY",
            "ST_SNAPTOGRID",
            "ST_LINESUBSTRING",
            "ST_PROJECT",
            "ST_SNAP",
            "ST_MAKEPOLYGON",
            "ST_PERIMETER",
            "ST_LINELOCATEPOINT",
            "ST_AZIMUTH",
            "ST_NPOINTS",
            "ST_NRINGS",
            "ST_NDIMS",
            "ST_COORDDIM",
            "ST_ISCOLLECTION",
            "ST_ISRING",
            "ST_ASEWKT",
            "ST_ISVALIDREASON",
            "ST_ASHEXEWKB",
            "ST_ASEWKB",
            "ST_ISVALIDDETAIL",
            "ST_ISSIMPLEDETAIL",
            "ST_DWITHIN",
            "ST_COVERS",
            "ST_COVEREDBY",
            "ST_CONTAINSPROPERLY",
            "ST_RELATE",
            "ST_RELATEMATCH",
            "ST_DISTANCESPHEROID",
            "ST_DWITHINSPHEROID",
            "ST_AREASPHEROID",
            "ST_LENGTHSPHEROID",
            "ST_MAKEVALID",
            "ST_UNARYUNION",
            "ST_SUBDIVIDE",
        ];
        assert!(extensions.iter().all(|name| names.contains(name)));
        assert_eq!(names.len(), 111 + extensions.len());
        assert_eq!(names.len(), GEO_FUNCTIONS.len(), "duplicate GIS function");
        assert!(!names.contains(&"ST_POINT"));
    }
}

#[cfg(test)]
mod registry_contract_tests {
    use super::*;

    #[test]
    fn aliases_preserve_metadata_null_policy_and_diagnostics() {
        for name in GEO_FUNCTIONS {
            let spec = function_spec(name).unwrap();
            let canonical = function_spec(spec.canonical_id).unwrap();
            assert_eq!(spec.sql_name, *name);
            assert_eq!(
                (spec.min_args, spec.max_args),
                (canonical.min_args, canonical.max_args)
            );
            assert_eq!(spec.null_policy, canonical.null_policy);
            assert_eq!(spec.result, canonical.result);
            for arity in 0..=4 {
                let values = vec![Value::Null; arity];
                let actual = eval(name, name, &values).map_err(|error| error.code());
                let expected = eval(spec.canonical_id, name, &values).map_err(|error| error.code());
                assert_eq!(actual, expected, "{name}/{arity}");
            }
        }
        for name in ["ST_POINT", "st_x", "ABS", ""] {
            assert!(function_spec(name).is_none(), "{name}");
        }
        let error = eval("ST_GEOMETRYFROMTEXT", "St_GeometryFromText", &[]).unwrap_err();
        assert!(error.message().contains("St_GeometryFromText"));
    }

    #[test]
    fn accessor_overloads_keep_wire_types_and_collection_null_semantics() {
        for name in ["ST_X", "ST_Y", "ST_SRID"] {
            assert_eq!(result_type(name, 2), Some(ColumnType::Geometry));
            assert_eq!(
                result_type(name, 1),
                Some(if name == "ST_SRID" {
                    ColumnType::LongLong
                } else {
                    ColumnType::Double
                })
            );
        }
        assert_eq!(eval("ST_X", "ST_X", &[Value::Null]).unwrap(), Value::Null);
        let empty = eval("GEOMETRYCOLLECTION", "GEOMETRYCOLLECTION", &[]).unwrap();
        assert!(!matches!(empty, Value::Null));
        assert_eq!(result_type("ST_ASWKT", 1), Some(ColumnType::VarString));
        assert_eq!(result_type("ST_ASWKB", 1), Some(ColumnType::Blob));
    }
}

mod analytics;
mod tile;
pub(crate) use analytics::{coverage_union, window_values};
pub(crate) use tile::TileLayer;
mod dump;
pub(crate) use dump::DumpRows;

pub(crate) fn merge_union(batch: Vec<Geom>) -> Result<Geom, QueryError> {
    let vertices = batch.iter().map(constructive::vertex_count).sum();
    let _charge = constructive::reserve("ST_Union", vertices)?;
    // Point-set union only needs coordinate equality. Avoid a GEOS context,
    // two WKB conversions and topology construction at every merge level.
    // Keep the same optional-library contract for all aggregate inputs.
    if vertices != 0
        && batch
            .iter()
            .all(|g| matches!(g, Geom::Point(_) | Geom::MultiPoint(_)))
    {
        native::require_geos()?;
        let mut points = Vec::with_capacity(vertices);
        for g in batch {
            match g {
                Geom::Point(p) => points.push(p),
                Geom::MultiPoint(ps) => points.extend(ps),
                _ => unreachable!(),
            }
        }
        return Ok(constructive::points(points));
    }
    let g = Geom::GeometryCollection(batch);
    native::operate("ST_UNARYUNION", &g, None)
}
