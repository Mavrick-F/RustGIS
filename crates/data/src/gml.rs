//! GML: simple features in Geography Markup Language 2 and 3 — WFS feature collections, OGR's
//! GML, and other application schemas whose features are members of a collection. Each feature
//! type becomes a layer, or one layer per geometry property when several can be read. A feature's
//! simple child elements are its attributes.
//!
//! Coordinates are converted to longitude/latitude from the `srsName` (EPSG codes, URNs and URLs);
//! the URN and URL forms of geographic systems are latitude first, as GML 3 says. A file without
//! one is taken as longitude/latitude, and the report says so when that looks wrong.
//!
//! The file is hostile: no DTD is read, the node count is capped, and features whose geometry
//! can't be read are counted.

use std::cell::{Cell, OnceCell};
use std::collections::{BTreeMap, HashMap, HashSet};

use roxmltree::{Node, ParsingOptions};
use rustgis_geom::Coord;

use crate::io::LayerRead;
use crate::raster::{Crs, Transformer};
use crate::{DataError, Dataset, Field, Geometry, GeometryType, ReadReport, Result, Value};

/// GML file types.
pub const EXTENSIONS: &[&str] = &["gml"];

/// Most layers read from one file.
const MAX_LAYERS: usize = 64;

pub(crate) fn local<'a>(n: &Node<'a, '_>) -> &'a str {
    n.tag_name().name()
}

fn is_gml(n: &Node) -> bool {
    n.tag_name().namespace().is_some_and(|ns| ns.starts_with("http://www.opengis.net/gml"))
}

fn text_of(n: &Node) -> String {
    n.children().filter(|t| t.is_text()).filter_map(|t| t.text()).collect::<String>()
}

/// A property's text without the indentation an XML writer lays it out with: a run of whitespace
/// at either end is dropped when it holds a line break, as layout does; spaces on one line (`' R-1'`)
/// are the value's and stay.
fn without_layout(t: &str) -> &str {
    let layout = |run: &str| run.contains(['\n', '\r']);
    let start = t.len() - t.trim_start().len();
    let t = if layout(t.get(..start).unwrap_or("")) { t.get(start..).unwrap_or(t) } else { t };
    let end = t.trim_end().len();
    if layout(t.get(end..).unwrap_or("")) { t.get(..end).unwrap_or(t) } else { t }
}

/// A coordinate system named by `srsName`, and whether its axes are latitude first.
fn srs(name: &str) -> Option<(Crs, bool)> {
    let n = name.trim();
    let up = n.to_ascii_uppercase();
    if up.ends_with("CRS84") {
        return Some((Crs::LonLat, false));
    }
    let code: u32 = n.rsplit([':', '/', '#']).next()?.trim().parse().ok()?;
    let crs = Crs::from_epsg(code)?;
    Some((crs, lat_first(n, crs)))
}

/// Whether coordinates named by `name`, a name of `crs`, are latitude first. `EPSG:4326` and the
/// old `…epsg.xml#4326` are longitude first; URNs and the opengis.net/def URLs follow the EPSG axis
/// order, latitude first for geographic systems, but for OGC's CRS84, longitude first by definition.
/// A compound system's order is its horizontal part's.
pub(crate) fn lat_first(name: &str, crs: Crs) -> bool {
    let up = name.trim().to_ascii_uppercase();
    (up.starts_with("URN:") || up.contains("OPENGIS.NET/DEF/CRS")) && crs.is_geographic() && !crate::ogc::warp::is_crs84(horizontal(name))
}

/// The horizontal system of a compound URN (`urn:ogc:def:crs,crs:EPSG::25832,crs:EPSG::5783`, its
/// first part), or the name as it is.
pub(crate) fn horizontal(name: &str) -> &str {
    let name = name.trim();
    match name.get(..16) {
        Some(head) if head.eq_ignore_ascii_case("urn:ogc:def:crs,") => {
            name.get(16..).and_then(|rest| rest.split(',').next()).unwrap_or(name)
        }
        _ => name,
    }
}

/// The vertical system of a compound URN (`urn:ogc:def:crs,crs:EPSG::25832,crs:EPSG::5783`, its
/// second part, trimmed), or none when the name isn't one or names no second part.
pub(crate) fn vertical(name: &str) -> Option<&str> {
    let name = name.trim();
    let rest = name.get(..16).filter(|head| head.eq_ignore_ascii_case("urn:ogc:def:crs,")).and(name.get(16..))?;
    rest.split(',').nth(1).map(str::trim).filter(|v| !v.is_empty())
}

/// GML geometry elements read.
const GEOMETRIES: &[&str] = &[
    "Point",
    "MultiPoint",
    "LineString",
    "MultiLineString",
    "Curve",
    "MultiCurve",
    "Polygon",
    "MultiPolygon",
    "Surface",
    "MultiSurface",
    "Envelope",
    "Box",
    "LinearRing",
];

/// Geometry elements this reader doesn't take as a feature's shape: the instantiable members of
/// the substitution groups of `gml:AbstractGeometry`, `gml:AbstractSurfacePatch` and
/// `gml:AbstractCurveSegment` in the GML 3.2.1 schema (geometryBasic0d1d.xsd, geometryAggregates.xsd,
/// geometryComplexes.xsd, geometryPrimitives.xsd, grids.xsd at schemas.opengis.net/gml/3.2.1) that aren't in
/// [`GEOMETRIES`], and GML 2's `GeometryCollection`.
const SHAPES_NOT_READ: &[&str] = &[
    "Arc",
    "ArcByBulge",
    "ArcByCenterPoint",
    "ArcString",
    "ArcStringByBulge",
    "BSpline",
    "Bezier",
    "Circle",
    "CircleByCenterPoint",
    "Clothoid",
    "Cone",
    "CubicSpline",
    "Cylinder",
    "Geodesic",
    "GeometryCollection",
    "GeodesicString",
    "LineStringSegment",
    "OffsetCurve",
    "PolygonPatch",
    "Rectangle",
    "Sphere",
    "Triangle",
    "CompositeCurve",
    "CompositeSolid",
    "CompositeSurface",
    "GeometricComplex",
    "Grid",
    "MultiGeometry",
    "MultiSolid",
    "OrientableCurve",
    "OrientableSurface",
    "PolyhedralSurface",
    "RectifiedGrid",
    "Ring",
    "Shell",
    "Solid",
    "Tin",
    "TriangulatedSurface",
];

/// Whether a GML element under a property is a shape (read, or of a kind not read). Any other GML
/// value (a time, a definition, a description, a measure…) is not.
fn is_shape(name: &str) -> bool {
    GEOMETRIES.contains(&name) || SHAPES_NOT_READ.contains(&name)
}

/// The coordinates under a node: `gml:pos`/`gml:posList` (with `srsDimension`),
/// `gml:coordinates` (`cs`, `ts`) or `gml:coord` (`X`, `Y`). `zm` is set when a third or fourth
/// value (a height or measure) is dropped.
fn coords(n: &Node, zm: &Cell<bool>) -> Option<Vec<Coord>> {
    let mut out = Vec::new();
    // Only coordinates that parse count.
    let mut extra = false;
    for c in n.descendants().filter(|d| d.is_element() && is_gml(d)) {
        match local(&c) {
            "pos" | "posList" | "lowerCorner" | "upperCorner" => {
                let v: Vec<f64> = text_of(&c).split_whitespace().map(|t| t.parse().ok()).collect::<Option<_>>()?;
                // Without srsDimension, one position's dimension is its count (a 3D `pos`).
                let one = local(&c) != "posList" && (2..=4).contains(&v.len());
                let dim: usize = c
                    .attribute("srsDimension")
                    .or_else(|| c.ancestors().find_map(|a| a.attribute("srsDimension")))
                    .and_then(|d| d.parse().ok())
                    .filter(|d| (2..=4).contains(d))
                    .unwrap_or(if one { v.len() } else { 2 });
                if !v.len().is_multiple_of(dim) {
                    return None;
                }
                if dim > 2 && !v.is_empty() {
                    extra = true;
                }
                out.extend(
                    v.chunks(dim).map(|p| Coord::new(p.first().copied().unwrap_or(f64::NAN), p.get(1).copied().unwrap_or(f64::NAN))),
                );
            }
            "coordinates" => {
                let cs = c.attribute("cs").unwrap_or(",");
                let ts = c.attribute("ts").unwrap_or(" ");
                let text = text_of(&c);
                for tuple in
                    text.split(|ch: char| if ts == " " { ch.is_whitespace() } else { ts.contains(ch) }).filter(|t| !t.trim().is_empty())
                {
                    let v: Vec<f64> = tuple.split(cs).map(|t| t.trim().parse().ok()).collect::<Option<_>>()?;
                    if v.len() > 2 {
                        extra = true;
                    }
                    out.push(Coord::new(*v.first()?, *v.get(1)?));
                }
            }
            "coord" => {
                let get =
                    |k: &str| c.children().find(|x| x.is_element() && local(x) == k).and_then(|x| text_of(&x).trim().parse::<f64>().ok());
                if get("Z").is_some() {
                    extra = true;
                }
                out.push(Coord::new(get("X")?, get("Y")?));
            }
            _ => {}
        }
    }
    let ok = out.iter().all(|c| c.is_finite());
    if ok && extra {
        zm.set(true);
    }
    ok.then_some(out)
}

fn ring(mut r: Vec<Coord>) -> Option<Vec<Coord>> {
    if r.first() != r.last() {
        r.push(*r.first()?);
    }
    (r.len() >= 4).then_some(r)
}

/// The rings kept of a polygon or surface patch: the first exterior (outerBoundaryIs) ring, `None`
/// without one, then the interiors. Each comes with its boundary element and whether it had Z or M.
/// `lost` counts the rings left out: too few points or unreadable, and exterior rings past the first.
fn kept_rings(p: &Node, lost: &Cell<usize>) -> Option<Vec<(roxmltree::NodeId, Vec<Coord>, bool)>> {
    // Each ring `ring` keeps: at least four positions once closed, closed if it wasn't.
    let boundary = |names: &[&str]| -> Vec<(roxmltree::NodeId, Vec<Coord>, bool)> {
        let kept = |b: Node| {
            let dims = Cell::new(false);
            let r = coords(&b, &dims).and_then(ring).map(|r| (b.id(), r, dims.get()));
            lost.set(lost.get() + usize::from(r.is_none()));
            r
        };
        p.descendants().filter(|d| d.is_element() && is_gml(d) && names.contains(&local(d))).filter_map(kept).collect()
    };
    let mut outers = boundary(&["exterior", "outerBoundaryIs"]).into_iter();
    let outer = outers.next()?;
    lost.set(lost.get() + outers.count());
    let mut rings = vec![outer];
    rings.extend(boundary(&["interior", "innerBoundaryIs"]));
    Some(rings)
}

/// The rings of a polygon or surface patch, exterior first. Only the rings kept mark Z or M; `lost`
/// counts the others ([`kept_rings`]).
fn polygon(p: &Node, zm: &Cell<bool>, lost: &Cell<usize>) -> Option<Vec<Vec<Coord>>> {
    let rings = kept_rings(p, lost)?;
    zm.set(zm.get() || rings.iter().any(|(_, _, d)| *d));
    Some(rings.into_iter().map(|(_, r, _)| r).collect())
}

/// A GML geometry element as a geometry; `zm` is set when Z or M values are dropped, and `lost`
/// counts the rings and surface patches left out (too few points, or unreadable). Members of a
/// multi-geometry left out are counted by `parts_lost`.
fn geometry(g: &Node, zm: &Cell<bool>, lost: &Cell<usize>) -> Option<Geometry> {
    let kids =
        |names: &[&str]| -> Vec<Node> { g.descendants().filter(|d| d.is_element() && is_gml(d) && names.contains(&local(d))).collect() };
    match local(g) {
        "Point" => coords(g, zm)?.first().map(|c| Geometry::Point(*c)),
        "MultiPoint" => {
            let pts: Vec<Coord> = kids(&["Point"]).iter().filter_map(|p| coords(p, zm)?.first().copied()).collect();
            (!pts.is_empty()).then_some(Geometry::MultiPoint(pts))
        }
        "LineString" | "Curve" | "LinearRing" => {
            let c = coords(g, zm)?;
            (c.len() >= 2).then_some(Geometry::Line(vec![c]))
        }
        "MultiLineString" | "MultiCurve" => {
            // Only a part kept (two points or more) marks Z or M.
            let kept = |l: &Node| {
                let dims = Cell::new(false);
                let c = coords(l, &dims).filter(|c| c.len() >= 2)?;
                zm.set(zm.get() || dims.get());
                Some(c)
            };
            let parts: Vec<Vec<Coord>> = kids(&["LineString", "Curve"]).iter().filter_map(kept).collect();
            (!parts.is_empty()).then_some(Geometry::Line(parts))
        }
        "Polygon" => Some(Geometry::Polygon(vec![polygon(g, zm, lost)?])),
        "Surface" | "MultiPolygon" | "MultiSurface" => {
            let polys: Vec<Vec<Vec<Coord>>> = kids(&["Polygon", "PolygonPatch"])
                .iter()
                .filter_map(|p| {
                    // A polygon left out whole counts once, not by its rings; a multi-geometry's
                    // member left out is counted by `parts_lost`, so only a surface's patch here.
                    let rings = Cell::new(0);
                    let poly = polygon(p, zm, &rings);
                    let whole = usize::from(!local(g).starts_with("Multi"));
                    lost.set(lost.get() + if poly.is_some() { rings.get() } else { whole });
                    poly
                })
                .collect();
            // A plain surface's triangles, rectangles and parametric patches (cones, cylinders,
            // spheres) aren't read: said as left out (a
            // multi-surface's are counted by `parts_lost`).
            if !polys.is_empty() && !local(g).starts_with("Multi") {
                lost.set(lost.get() + kids(&["Triangle", "Rectangle", "Cone", "Cylinder", "Sphere"]).len());
            }
            (!polys.is_empty()).then_some(Geometry::Polygon(polys))
        }
        "Envelope" | "Box" => {
            let c = coords(g, zm)?;
            let (a, b) = (c.first()?, c.get(1)?);
            let (w, e, s, n) = (a.x.min(b.x), a.x.max(b.x), a.y.min(b.y), a.y.max(b.y));
            (w < e && s < n).then(|| {
                Geometry::Polygon(vec![vec![vec![
                    Coord::new(w, s),
                    Coord::new(e, s),
                    Coord::new(e, n),
                    Coord::new(w, n),
                    Coord::new(w, s),
                ]]])
            })
        }
        _ => None,
    }
}

/// How many parts of a multi-geometry give nothing to keep: a member that is only a reference
/// (`xlink:href`), or a part too short (a line of one point) or with unreadable coordinates. 0 for other geometries.
fn parts_lost(g: &Node) -> usize {
    let kind = local(g);
    if !kind.starts_with("Multi") {
        return 0;
    }
    let scratch = Cell::new(false);
    let leaf = |x: &Node| {
        x.is_element()
            && is_gml(x)
            && matches!(
                (kind, local(x)),
                ("MultiPoint", "Point")
                    | ("MultiLineString" | "MultiCurve", "LineString" | "Curve")
                    | ("MultiPolygon" | "MultiSurface", "Polygon" | "PolygonPatch")
            )
    };
    let gives = |x: &Node| match kind {
        "MultiPoint" => coords(x, &scratch).is_some_and(|c| !c.is_empty()),
        "MultiLineString" | "MultiCurve" => coords(x, &scratch).is_some_and(|c| c.len() >= 2),
        _ => polygon(x, &scratch, &Cell::new(0)).is_some(),
    };
    // A member nested in a part (a composite's `surfaceMember`) that is only a reference.
    let reference = |x: &Node| x.is_element() && is_gml(x) && local(x).ends_with("Member") && !x.children().any(|c| c.is_element());
    // A member lost whole (a reference, no part in it) counts once; one holding parts counts those
    // it can't give, and the unread shapes and references nested in it outside a part read or a
    // shape already counted, so a member with one part read and one not says the second.
    let lost = |part: Node| {
        let leaves: Vec<Node> = part.descendants().filter(&leaf).collect();
        if leaves.is_empty() {
            return 1;
        }
        // The elements holding a part (the parts too), marked once so each check below is a walk up
        // the tree, not down it: a hostile member can't make it quadratic.
        let holds: std::collections::HashSet<roxmltree::NodeId> =
            leaves.iter().flat_map(|l| l.ancestors().take_while(|a| *a != part).map(|a| a.id())).collect();
        // A shape nested in a part with nothing in it the reader takes: a triangle, an arc, a
        // surface that is only a reference.
        let unread_shape = |x: &Node| x.is_element() && is_gml(x) && is_shape(local(x)) && !holds.contains(&x.id());
        // Whether something between `x` and the part is a part read or a shape counted.
        let inside = |x: &Node| x.ancestors().skip(1).take_while(|a| *a != part).any(|a| unread_shape(&a) || leaf(&a));
        let shapes = part.descendants().skip(1).filter(|x| unread_shape(x) && !inside(x)).count();
        let refs = part.descendants().skip(1).filter(|x| reference(x) && !inside(x)).count();
        leaves.iter().filter(|x| !gives(x)).count() + shapes + refs
    };
    // A member property holds one part (`curveMember`), a members property several (`curveMembers`).
    g.children()
        .filter(|m| m.is_element())
        .flat_map(|m| {
            let n = local(&m);
            if n.ends_with("Members") {
                m.children().filter(|c| c.is_element()).collect()
            } else if n.ends_with("Member") {
                vec![m]
            } else {
                Vec::new()
            }
        })
        .map(lost)
        .sum()
}

/// The kinds of curve segment (an `Arc`, a `BSpline`…) under the curves a geometry keeps, which are
/// read as their control points (a segment given by a centre point, as that centre). Only segments
/// other than `LineStringSegment` count. The curves of a ring or a multi-curve part that isn't kept
/// don't: those are said as lost.
fn approximated(g: &Node) -> Vec<String> {
    let scratch = Cell::new(false);
    let surface = matches!(local(g), "Polygon" | "Surface" | "MultiPolygon" | "MultiSurface");
    let multi = matches!(local(g), "MultiCurve" | "MultiLineString");
    let is = |n: &Node, name: &str| n.is_element() && is_gml(n) && local(n) == name;
    // The boundaries of the rings kept: worked out once, and only for a geometry with such a curve.
    let rings = OnceCell::new();
    let kept_boundaries = || -> HashSet<roxmltree::NodeId> {
        let polygons = g.descendants().filter(|p| is(p, "Polygon") || is(p, "PolygonPatch"));
        polygons.filter_map(|p| kept_rings(&p, &Cell::new(0))).flatten().map(|(boundary, ..)| boundary).collect()
    };
    // Whether the curve is kept: under the nearest ring boundary if that ring is, or else, in a
    // multi-curve, with at least two coordinates. (`ancestors` starts at the node itself.)
    let kept = |c: &Node| {
        if !surface {
            return !multi || coords(c, &scratch).is_some_and(|v| v.len() >= 2);
        }
        let boundary = c
            .ancestors()
            .take_while(|a| a != g)
            .find(|a| a.is_element() && is_gml(a) && matches!(local(a), "exterior" | "outerBoundaryIs" | "interior" | "innerBoundaryIs"));
        boundary.is_some_and(|b| rings.get_or_init(kept_boundaries).contains(&b.id()))
    };
    let mut names = Vec::new();
    for c in g.descendants().filter(|c| is(c, "Curve")) {
        let segments = c.children().filter(|s| is(s, "segments")).flat_map(|s| s.children()).filter(|x| x.is_element() && is_gml(x));
        let curved: Vec<String> = segments.map(|x| local(&x).to_string()).filter(|n| n != "LineStringSegment").collect();
        if !curved.is_empty() && kept(&c) {
            names.extend(curved);
        }
    }
    names
}

/// The first few distinct names of what a notice counts; more are said as `…`.
#[derive(Default)]
struct Names(Vec<String>, bool);

impl Names {
    fn add(&mut self, p: String) {
        if !self.0.contains(&p) {
            if self.0.len() < 3 {
                self.0.push(p);
            } else {
                self.1 = true;
            }
        }
    }
    fn said(&self) -> String {
        self.0.join(", ") + if self.1 { ", …" } else { "" }
    }
}

/// Most attribute columns of a feature type.
const MAX_COLUMNS: usize = 500;

/// One shape before it has been matched against the file's declared coordinate system.
struct Shape<'a, 'input> {
    property: Node<'a, 'input>,
    node: Node<'a, 'input>,
    geometry: Geometry,
    declared_srs: Option<&'a str>,
    parsed_srs: Option<(Crs, bool)>,
    zm: bool,
    lost: usize,
}

/// Unknown declarations on the first readable geometries that made it into a layer.
#[derive(Default)]
struct UnknownSystems {
    retained: usize,
    names: Names,
}

impl UnknownSystems {
    /// Counts an unknown declaration on a geometry retained as the feature's first shape.
    fn record(&mut self, shape: &Shape<'_, '_>) {
        if shape.parsed_srs.is_none()
            && let Some(name) = shape.declared_srs
        {
            self.retained += 1;
            self.names.add(name.to_string());
        }
    }
}

struct Row<'a, 'input> {
    attrs: BTreeMap<String, String>,
    shapes: Vec<Shape<'a, 'input>>,
}

/// A feature type's rows and losses shared by all its geometry properties.
#[derive(Default)]
struct Kind<'a, 'input> {
    columns: Vec<String>,
    rows: Vec<Row<'a, 'input>>,
    unread: usize,
    unread_names: Names,
    skipped: usize,
    repeated: usize,
    repeated_names: Names,
    capped: usize,
    capped_names: Names,
}

/// Rows and reported geometry losses for one property. Rows refer to the feature type's
/// attributes so the reader holds just one copy until it builds the output layers.
#[derive(Default)]
struct ShapeLayer {
    rows: Vec<(usize, Option<Geometry>)>,
    zm: usize,
    parts_lost: usize,
    lost: usize,
    approximated: usize,
    approximated_names: Names,
    centred: usize,
    different_system: usize,
}

impl ShapeLayer {
    /// Account for losses only in a geometry accepted for this layer.
    fn push(&mut self, row: usize, shape: Shape<'_, '_>, file_srs: Option<(Crs, bool)>) {
        self.different_system += usize::from(file_srs.is_some() && shape.parsed_srs.is_some() && file_srs != shape.parsed_srs);
        self.zm += usize::from(shape.zm);
        self.lost += shape.lost;
        self.parts_lost += parts_lost(&shape.node);
        let mut approximated_curve = false;
        let mut centred_curve = false;
        for name in approximated(&shape.node) {
            if name.ends_with("ByCenterPoint") {
                centred_curve = true;
            } else {
                approximated_curve = true;
                self.approximated_names.add(name);
            }
        }
        self.approximated += usize::from(approximated_curve);
        self.centred += usize::from(centred_curve);
        self.rows.push((row, Some(shape.geometry)));
    }
}

/// Use the ordinary member search unchanged. Only try application-schema members
/// at the root when that search yields no features.
fn collection_features<'a, 'input>(root: Node<'a, 'input>) -> Vec<Node<'a, 'input>> {
    let standard = |n: &Node| n.is_element() && matches!(local(n), "featureMember" | "featureMembers" | "member" | "members");
    let features = |m: Node<'a, 'input>| m.children().filter(|f| f.is_element() && !(is_gml(f) && GEOMETRIES.contains(&local(f))));
    let members: Vec<_> =
        root.descendants().filter(|n| standard(n) && n.ancestors().skip(1).all(|a| !standard(&a))).flat_map(features).collect();
    if !members.is_empty()
        || (is_gml(&root) && local(&root) != "FeatureCollection")
        || root.tag_name().namespace().is_some_and(|ns| ns.starts_with(crate::citygml::CITYGML))
    {
        return members;
    }
    root.children()
        .filter(|n| {
            let name = local(n);
            n.is_element() && name != "cityObjectMember" && (name.ends_with("Member") || name.ends_with("Members"))
        })
        .flat_map(features)
        .collect()
}

/// Reads the layers of a GML file and their reports.
pub fn read(file_name: &str, bytes: &[u8]) -> Result<Vec<(Dataset, ReadReport)>> {
    Ok(read_layers(file_name, bytes)?.into_iter().map(|r| (r.dataset, r.report)).collect())
}

/// Reads a GML file into layers by feature type and geometry property. Cancel is checked between
/// features. Parsing the whole document first is one step without a check.
pub(crate) fn read_layers(file_name: &str, bytes: &[u8]) -> Result<Vec<LayerRead>> {
    read_layers_with_budget(file_name, bytes, None)
}

/// Reads all primary rows with a shared allowance for rows copied into geometry siblings.
fn read_layers_with_budget(file_name: &str, bytes: &[u8], mut extra_rows_budget: Option<usize>) -> Result<Vec<LayerRead>> {
    let stem = std::path::Path::new(file_name).file_stem().and_then(|s| s.to_str()).unwrap_or("gml").to_string();
    let text = std::str::from_utf8(bytes).map_err(|_| DataError::Format(format!("{file_name} is not UTF-8 text")))?;
    let opts = ParsingOptions { allow_dtd: false, nodes_limit: crate::io::XML_NODES, ..ParsingOptions::default() };
    let doc = crate::xml::parse(text.trim_start_matches('\u{feff}'), opts).map_err(|e| DataError::Format(format!("{file_name}: {e}")))?;
    let members = collection_features(doc.root_element());
    if members.is_empty() {
        return Err(DataError::Format(format!("{file_name}: no features in GML collection member elements")));
    }
    let mut kinds: BTreeMap<String, Kind<'_, '_>> = BTreeMap::new();
    let mut order: Vec<String> = Vec::new();
    let mut file_srs: Option<(Crs, bool)> = None;
    let mut unknown = UnknownSystems::default();
    let mut over = 0usize;
    for f in members {
        // Read ahead, off the UI thread: a large file can be cancelled between features.
        crate::progress::check()?;
        let name = local(&f).to_string();
        if !kinds.contains_key(&name) {
            if kinds.len() >= MAX_LAYERS {
                over += 1;
                continue;
            }
            order.push(name.clone());
        }
        let kind = kinds.entry(name).or_default();
        let mut attrs = BTreeMap::new();
        let mut shapes: Vec<Shape<'_, '_>> = Vec::new();
        let mut further_properties = HashSet::new();
        // Properties listed as unread are counted in document order. If no shape could be
        // decoded, the first failed property is accounted for by the feature's skipped count.
        let mut unread = Vec::new();
        let mut failed = Vec::new();
        for (at, p) in f.children().filter(|c| c.is_element()).enumerate() {
            // A property holding a geometry, or a simple value.
            // A feature's bounding box (gml:boundedBy) is neither its shape nor an attribute.
            if is_gml(&p) && local(&p) == "boundedBy" {
                continue;
            }
            if let Some(g) = p.children().find(|c| c.is_element() && is_gml(c) && GEOMETRIES.contains(&local(c))) {
                let tag = p.tag_name();
                let key = (tag.namespace(), tag.name());
                if shapes.first().is_some_and(|shape| shape.property.tag_name() == tag) || further_properties.contains(&key) {
                    unread.push((at, local(&p).to_string()));
                    continue;
                }
                let declared_srs = g.attribute("srsName").or_else(|| g.descendants().find_map(|d| d.attribute("srsName")));
                let parsed_srs = declared_srs.and_then(srs);
                // Preserve the file-wide system chosen while looking for each feature's first
                // readable geometry, even if this candidate turns out to be unreadable.
                if shapes.is_empty()
                    && let Some(found) = parsed_srs
                {
                    file_srs.get_or_insert(found);
                }
                let (dims, lost) = (Cell::new(false), Cell::new(0));
                match geometry(&g, &dims, &lost) {
                    Some(geometry) => {
                        let shape = Shape { property: p, node: g, geometry, declared_srs, parsed_srs, zm: dims.get(), lost: lost.get() };
                        if shapes.is_empty() {
                            shapes = vec![shape];
                        } else {
                            further_properties.insert(key);
                            shapes.push(shape);
                        }
                    }
                    None => failed.push((at, local(&p).to_string())),
                }
            } else if let Some(c) = p.children().find(|c| c.is_element() && is_gml(c)) {
                // A geometry of a kind not read can be the only shape; other GML values are
                // counted as unread properties regardless of whether the feature has a shape.
                if is_shape(local(&c)) { &mut failed } else { &mut unread }.push((at, local(&p).to_string()));
            } else if p.children().any(|c| c.is_element()) {
                // A nested record isn't an attribute.
                unread.push((at, local(&p).to_string()));
            } else {
                let key = local(&p).to_string();
                if !kind.columns.contains(&key) {
                    if kind.columns.len() >= MAX_COLUMNS {
                        kind.capped += 1;
                        kind.capped_names.add(key);
                        continue;
                    }
                    kind.columns.push(key.clone());
                }
                if attrs.insert(key.clone(), without_layout(&text_of(&p)).to_string()).is_some() {
                    kind.repeated += 1;
                    kind.repeated_names.add(key);
                }
            }
        }
        if shapes.is_empty() && !failed.is_empty() {
            kind.skipped += 1;
            unread.extend(failed.into_iter().skip(1));
        } else {
            unread.append(&mut failed);
        }
        unread.sort_by_key(|(at, _)| *at);
        for (_, p) in unread {
            kind.unread += 1;
            kind.unread_names.add(p);
        }
        // A gml:id is a feature's id when it has no other.
        if let Some(id) = f.attributes().find(|a| a.name() == "id" || a.name() == "fid").map(|a| a.value().to_string()) {
            if !kind.columns.iter().any(|c| c == "gml_id") {
                kind.columns.insert(0, "gml_id".into());
            }
            attrs.insert("gml_id".into(), id);
        }
        kind.rows.push(Row { shapes, attrs });
    }
    let transform = match file_srs {
        Some((c, swap)) => Some((if c == Crs::LonLat { None } else { Some(c.transformer().map_err(DataError::Format)?) }, swap)),
        None => None,
    };
    let single = order.len() == 1;
    let mut extra_layers = MAX_LAYERS.saturating_sub(order.len());
    let mut used_names = HashSet::new();
    let mut out = Vec::new();
    let mut sibling_reports = Vec::new();
    for name in order {
        let Some(mut kind) = kinds.remove(&name) else { continue };
        let fields: Vec<Field> = kind
            .columns
            .iter()
            .map(|c| {
                Field::new(
                    c.clone(),
                    crate::io::text_type(
                        kind.rows.iter().filter_map(|r| r.attrs.get(c)).map(String::as_str).filter(|v| !Value::is_null_marker(v)),
                    ),
                )
            })
            .collect();
        let title = if single { stem.clone() } else { format!("{stem} {name}") };
        let mut notes = ReadReport::default();
        let mut limits = SplitLimits { layers: &mut extra_layers, rows_budget: &mut extra_rows_budget, columns: fields.len() };
        let layers = group_shapes(&mut kind, file_srs, &mut unknown, &title, &mut limits, &mut notes)?;
        let split = layers.len() > 1;
        let first = out.len();
        let mut null_text = None;
        let skipped = (kind.skipped > 0).then(|| {
            let what = if kind.skipped == 1 { "feature" } else { "features" };
            crate::loss::Note::loss(
                crate::loss::LossCode::DroppedGeometry,
                format!("{title}: {} {what} had geometry that couldn't be read", kind.skipped),
            )
        });
        let last = layers.len().saturating_sub(1);
        for (i, (property, shapes)) in layers.into_iter().enumerate() {
            let base = match property.filter(|_| split) {
                Some(property) => format!("{title} {}", local(&property)),
                None => title.clone(),
            };
            let mut layer_name = base.clone();
            let mut suffix = 2;
            while split && !used_names.insert(layer_name.to_ascii_lowercase()) {
                layer_name = format!("{base} ({suffix})");
                suffix += 1;
            }
            if i == 0 {
                null_text = report_attributes(&mut notes, &title, &layer_name, &fields, &kind)?;
            }
            let mut ds = Dataset::new(layer_name, GeometryType::None, fields.clone());
            let layer_null_text = if i == 0 { null_text.as_ref() } else { None };
            let rep = finish_layer(&mut ds, shapes, &mut kind.rows, i == last, file_srs, transform.as_ref(), layer_null_text)?;
            let mut layer = LayerRead::plain(ds, rep);
            if i == 0 {
                layer.pick_aliases.push(title.clone());
                if split {
                    layer.pick_aliases.push(name.clone());
                }
            }
            out.push(layer);
        }
        if split {
            let mut shared = crate::loss::Notes::new();
            shared.extend(skipped.iter().cloned());
            shared.extend(null_text);
            shared.extend(notes.messages.iter().cloned());
            sibling_reports.push((first..out.len(), kind.skipped, shared));
        }
        if let Some(primary) = out.get_mut(first) {
            // Lead with the skipped count, then the losses specific to the layer and its attributes.
            let mut messages = crate::loss::Notes::new();
            messages.extend(skipped);
            messages.extend(std::mem::take(&mut primary.report.messages));
            messages.extend(notes.messages);
            primary.report.messages = messages;
            primary.report.skipped = kind.skipped;
        }
    }
    let mut file_notices = crate::loss::Notes::new();
    if over > 0 {
        file_notices.push(crate::loss::Note::loss(
            crate::loss::LossCode::DroppedOverLimit,
            format!("{over} features of more than {MAX_LAYERS} feature types were left out"),
        ));
    }
    let count = unknown.retained;
    if count > 0 {
        let what = if count == 1 { "feature declares" } else { "features declare" };
        let placement = match file_srs {
            Some((crs, _)) => format!("placed in the file's system ({})", crs.label()),
            None => "coordinates are read as they are".to_string(),
        };
        file_notices.push(crate::loss::Note::loss(
            crate::loss::LossCode::AssumedCrs,
            format!("{count} {what} an unknown coordinate system ({}): {placement}", unknown.names.said()),
        ));
    }
    if out.len() > 1 {
        // Unsplit types share only file notices. Keep their own losses on their own layer.
        let file_report = std::sync::Arc::new(ReadReport { messages: file_notices.clone(), ..Default::default() });
        for layer in &mut out {
            layer.sibling_report = Some(file_report.clone());
        }
        for (range, skipped, notes) in sibling_reports {
            let mut messages = file_notices.clone();
            messages.extend(notes);
            let shared = std::sync::Arc::new(ReadReport { skipped, messages, ..Default::default() });
            if let Some(layers) = out.get_mut(range) {
                for layer in layers {
                    layer.sibling_report = Some(shared.clone());
                }
            }
        }
    }
    if let Some(first) = out.first_mut() {
        file_notices.extend(std::mem::take(&mut first.report.messages));
        first.report.messages = file_notices;
    }
    Ok(out)
}

/// Bounds the new layers and the extra storage of attributes shared by their output rows.
struct SplitLimits<'a> {
    layers: &'a mut usize,
    rows_budget: &'a mut Option<usize>,
    columns: usize,
}

impl SplitLimits<'_> {
    /// Charge the extra output row before materializing it, including its dense attribute slots
    /// and room for row capacity. A source feature's first row is covered by the ordinary reader.
    fn charge_row(&mut self, attrs: &BTreeMap<String, String>) -> bool {
        let remaining = self.rows_budget.get_or_insert_with(|| crate::memory::planned(256 << 20, 1 << 30, 1));
        if *remaining == 0 {
            return false;
        }
        let bytes =
            attrs.values().fold(2 * std::mem::size_of::<crate::Feature>() + self.columns * std::mem::size_of::<Value>(), |bytes, text| {
                bytes.saturating_add(text.len())
            });
        if let Some(left) = remaining.checked_sub(bytes) {
            *remaining = left;
            true
        } else {
            *remaining = 0;
            false
        }
    }
}

/// Drop incompatible secondary shapes before deciding whether a type needs separate layers.
fn reject_incompatible_shapes(
    rows: &mut [Row<'_, '_>],
    file_srs: Option<(Crs, bool)>,
    title: &str,
    report: &mut ReadReport,
) -> Result<bool> {
    let (mut mismatch, mut unset) = (0, 0);
    let (mut mismatched_names, mut unset_names) = (Names::default(), Names::default());
    let mut split = false;
    for row in rows {
        crate::progress::check()?;
        if row.shapes.len() < 2 {
            continue;
        }
        let primary_srs = row.shapes.first().and_then(|shape| shape.declared_srs);
        let mut first = true;
        row.shapes.retain(|shape| {
            if std::mem::take(&mut first) {
                return true;
            }
            let Some(declared) = shape.declared_srs else { return true };
            let compatible = match file_srs {
                Some(system) => shape.parsed_srs == Some(system),
                None => primary_srs == Some(declared),
            };
            if compatible {
                return true;
            }
            let name = local(&shape.property).to_string();
            if file_srs.is_none() && primary_srs.is_none() {
                unset += 1;
                unset_names.add(name);
            } else {
                mismatch += 1;
                mismatched_names.add(name);
            }
            false
        });
        split |= row.shapes.len() > 1;
    }
    if mismatch > 0 {
        let what = if mismatch == 1 { "property" } else { "properties" };
        let why = if file_srs.is_some() {
            "coordinate system or axis order differs from the layer's"
        } else {
            "coordinate system differs from the feature's first geometry"
        };
        report.messages.push(crate::loss::Note::loss(
            crate::loss::LossCode::DroppedValue,
            format!("{title}: {mismatch} geometry {what} not read: {why} ({})", mismatched_names.said()),
        ));
    }
    if unset > 0 {
        let what = if unset == 1 { "property" } else { "properties" };
        report.messages.push(crate::loss::Note::loss(
            crate::loss::LossCode::DroppedValue,
            format!("{title}: {unset} geometry {what} not read: no known file coordinate system and the corresponding first geometries declare none ({})", unset_names.said()),
        ));
    }
    Ok(split)
}

/// Group compatible shapes by XML property when a feature has several readable shapes.
/// With at most one shape per feature, keep the feature type's rows together in source order.
fn group_shapes<'a, 'input>(
    kind: &mut Kind<'a, 'input>,
    file_srs: Option<(Crs, bool)>,
    unknown: &mut UnknownSystems,
    title: &str,
    limits: &mut SplitLimits<'_>,
    report: &mut ReadReport,
) -> Result<Vec<(Option<Node<'a, 'input>>, ShapeLayer)>> {
    let rows = &mut kind.rows;
    if !reject_incompatible_shapes(rows, file_srs, title, report)? {
        let mut layer = ShapeLayer { rows: Vec::with_capacity(rows.len()), ..Default::default() };
        for (i, row) in rows.iter_mut().enumerate() {
            crate::progress::check()?;
            if let Some(shape) = std::mem::take(&mut row.shapes).into_iter().next() {
                unknown.record(&shape);
                layer.push(i, shape, file_srs);
            } else {
                layer.rows.push((i, None));
            }
        }
        return Ok(vec![(None, layer)]);
    }
    let mut layers: Vec<(Option<Node>, ShapeLayer)> = Vec::new();
    let mut missing = Vec::new();
    let (mut over, mut over_budget) = (0, 0);
    let (mut capped_names, mut budget_names) = (Names::default(), Names::default());
    for (i, row) in rows.iter_mut().enumerate() {
        crate::progress::check()?;
        let mut primary_layer = None;
        for (shape_index, shape) in std::mem::take(&mut row.shapes).into_iter().enumerate() {
            let property = shape.property;
            let mut index = layers.iter().position(|(p, _)| p.is_some_and(|p| p.tag_name() == property.tag_name()));
            let at_cap = index.is_none() && !layers.is_empty() && *limits.layers == 0;
            if shape_index == 0 && at_cap {
                // An additional layer cannot take this property, but its first geometry
                // still belongs in the type's primary layer.
                index = Some(0);
            } else if at_cap || (shape_index > 0 && index.is_some() && index == primary_layer) {
                over += 1;
                capped_names.add(local(&property).to_string());
                continue;
            }
            if shape_index > 0 && !limits.charge_row(&row.attrs) {
                over_budget += 1;
                budget_names.add(local(&property).to_string());
                continue;
            }
            if shape_index == 0 {
                primary_layer = Some(index.unwrap_or(layers.len()));
                unknown.record(&shape);
            }
            let layer = match index {
                Some(i) => layers.get_mut(i),
                None => {
                    if !layers.is_empty() {
                        *limits.layers -= 1;
                    }
                    layers.push((Some(property), ShapeLayer::default()));
                    layers.last_mut()
                }
            };
            if let Some((_, layer)) = layer {
                layer.push(i, shape, file_srs);
            }
        }
        if primary_layer.is_none() {
            missing.push((i, None));
        }
    }
    if over_budget > 0 {
        let what = if over_budget == 1 { "property" } else { "properties" };
        report.messages.push(crate::loss::Note::loss(
            crate::loss::LossCode::DroppedOverLimit,
            format!("{title}: {over_budget} geometry {what} not read past the additional-row memory budget ({})", budget_names.said()),
        ));
    }
    if over > 0 {
        let what = if over == 1 { "property" } else { "properties" };
        report.messages.push(crate::loss::Note::loss(
            crate::loss::LossCode::DroppedOverLimit,
            format!("{title}: {over} geometry {what} not read past the {MAX_LAYERS}-layer limit ({})", capped_names.said()),
        ));
    }
    if let Some((_, first)) = layers.first_mut() {
        if !missing.is_empty() {
            first.rows.extend(missing);
            first.rows.sort_by_key(|(i, _)| *i);
        }
    } else {
        // A type with no readable geometry is one table.
        layers.push((None, ShapeLayer { rows: missing, ..Default::default() }));
    }
    Ok(layers)
}

/// Builds one layer with the file's established placement and the losses for this geometry.
fn finish_layer(
    ds: &mut Dataset,
    shapes: ShapeLayer,
    rows: &mut [Row<'_, '_>],
    last: bool,
    file_srs: Option<(Crs, bool)>,
    transform: Option<&(Option<Transformer>, bool)>,
    null_text: Option<&crate::loss::Note>,
) -> Result<ReadReport> {
    let mut outside = false;
    // Features with a place the file's system can't give in longitude/latitude, kept missing.
    let (mut unplaced, mut beyond) = (0usize, 0usize);
    // Held as the file holds its coordinates, in its own system (in the axis order RustGIS
    // gives every system's), when RustGIS converts it.
    if let Some((Some(_), _)) = transform
        && let Some((c, _)) = file_srs
    {
        ds.held_in = c;
    }
    for (i, g) in shapes.rows {
        crate::progress::check()?;
        let Some(row) = rows.get_mut(i) else { continue };
        // Each row appears at most once in a property layer. The final layer can take
        // ownership of its attributes and free them as it builds.
        let owned;
        let attrs = if last {
            owned = std::mem::take(&mut row.attrs);
            &owned
        } else {
            &row.attrs
        };
        let g = g.map(|g| match transform {
            Some((_, true)) => g.map_coords(&|c| Coord::new(c.y, c.x)),
            _ => g,
        });
        // A place that can't be given in longitude/latitude is kept as the file holds it, and
        // counted: its feature doesn't draw, and each step that needs longitude/latitude
        // leaves it out and says so (#2032 C2f-4b). Its box in longitude/latitude from the
        // rest.
        let mut e = rustgis_geom::Extent::EMPTY;
        let g = match (transform, g) {
            (Some((Some(t), _)), Some(g)) => {
                let mut missing = false;
                g.for_each_coord(|c| match t.to_lonlat(c) {
                    Some(l) if l.is_finite() => e.expand(l),
                    _ if c.is_finite() => missing = true,
                    _ => {}
                });
                unplaced += usize::from(missing);
                // Converted, but beyond longitude/latitude: it draws out of place.
                beyond += usize::from(!missing && e.beyond_lonlat());
                Some(g)
            }
            (_, g) => {
                if let Some(g) = &g {
                    e = g.extent();
                }
                g
            }
        };
        if !e.is_empty() {
            outside |= e.min_x < -180.0 || e.max_x > 180.0 || e.min_y < -90.0 || e.max_y > 90.0;
        }
        let row = ds.fields.iter().map(|f| attrs.get(&f.name).map_or(Value::Null, |v| Value::parse_file(v, f.ty))).collect();
        ds.push_next(g, row);
    }
    ds.geometry_type = crate::io::dominant_type(ds);
    let mut rep = ReadReport::default();
    if unplaced > 0 {
        let what = if unplaced == 1 { "feature has" } else { "features have" };
        let system = file_srs.map_or_else(String::new, |(c, _)| format!(" in {}", c.label()));
        rep.messages.push(format!(
                "{}: {unplaced} {what} places{system} that can't be given in longitude/latitude; they are kept as the file holds them, but don't draw",
                ds.name
            ));
    }
    if let Some((c, _)) = file_srs {
        rep.messages.extend(crate::io::beyond_lonlat_note("features", beyond, c).map(|n| format!("{}: {n}", ds.name)));
    }
    if file_srs.is_none() && outside {
        rep.messages.push(crate::loss::Note::loss(
            crate::loss::LossCode::AssumedCrs,
            "the GML doesn't say its coordinate system (srsName) and its coordinates aren't longitude/latitude",
        ));
    }
    if shapes.different_system > 0
        && let Some((crs, _)) = file_srs
    {
        let what = if shapes.different_system == 1 { "feature declares" } else { "features declare" };
        rep.messages.push(crate::loss::Note::loss(
            crate::loss::LossCode::AssumedCrs,
            format!(
                "{}: {} {what} a different coordinate system or axis order: placed in the file's system and axis order ({})",
                ds.name,
                shapes.different_system,
                crs.label()
            ),
        ));
    }
    // Said with the layer it happened in, which may be the only one added.
    if shapes.lost > 0 {
        let what = if shapes.lost == 1 { "ring or surface patch of a geometry was" } else { "rings or surface patches of geometries were" };
        rep.messages.push(crate::loss::Note::loss(crate::loss::LossCode::DroppedRing, format!(
                "{}: {} {what} left out: too few points, unreadable coordinates, a patch with no exterior ring or of a kind not read, or an exterior ring past the first",
                ds.name, shapes.lost
            )));
    }
    if shapes.zm > 0 {
        ds.zm_dropped = true;
        rep.messages.push(crate::loss::Note::loss(
            crate::loss::LossCode::DroppedZm,
            format!("{}: {}", ds.name, crate::zm_note(Some(shapes.zm as u64))),
        ));
    }
    rep.messages.extend(null_text.cloned());
    let parts = shapes.parts_lost;
    if parts > 0 {
        let what = if parts == 1 { "part" } else { "parts" };
        rep.messages.push(crate::loss::Note::loss(
            crate::loss::LossCode::DroppedGeometry,
            format!(
                "{}: {parts} {what} of multi-geometries not read (a reference, too short, invalid coordinates, or of a kind not read)",
                ds.name
            ),
        ));
    }
    if shapes.approximated > 0 {
        let what = if shapes.approximated == 1 { "feature" } else { "features" };
        rep.messages.push(crate::loss::Note::loss(
            crate::loss::LossCode::ApproximatedCurve,
            format!(
                "{}: {} {what} had curve segments approximated by their control points ({})",
                ds.name,
                shapes.approximated,
                shapes.approximated_names.said()
            ),
        ));
    }
    if shapes.centred > 0 {
        let what = if shapes.centred == 1 { "feature" } else { "features" };
        rep.messages.push(crate::loss::Note::loss(crate::loss::LossCode::ApproximatedCurve, format!(
                "{}: {} {what} had curve segments given by a centre point (ArcByCenterPoint or CircleByCenterPoint): the centre was read as a vertex, so the line doesn't follow the curve there",
                ds.name, shapes.centred
            )));
    }
    Ok(rep)
}

/// Attribute loss belongs to the source feature and is reported once, even if it has several shapes.
/// The null-marker notice precedes part and curve notices on the primary layer.
fn report_attributes(
    rep: &mut ReadReport,
    name: &str,
    primary_layer: &str,
    fields: &[Field],
    kind: &Kind<'_, '_>,
) -> Result<Option<crate::loss::Note>> {
    let (unread, unread_names) = (kind.unread, kind.unread_names.said());
    let index: HashMap<_, _> = fields.iter().enumerate().map(|(i, f)| (f.name.as_str(), i)).collect();
    let mut null_text = Vec::new();
    for row in &kind.rows {
        crate::progress::check()?;
        for (field, _) in row.attrs.iter().filter(|(_, value)| Value::is_null_marker(value)) {
            if let Some(&i) = index.get(field.as_str()) {
                crate::source::null_text_at(&mut null_text, i);
            }
        }
    }
    if unread > 0 {
        let what = if unread == 1 { "property" } else { "properties" };
        rep.messages.push(crate::loss::Note::loss(
            crate::loss::LossCode::DroppedValue,
            format!("{}: {unread} {what} not read: nested records, other GML values or further shapes ({unread_names})", name),
        ));
    }
    if kind.repeated > 0 {
        let what = if kind.repeated == 1 { "value" } else { "values" };
        rep.messages.push(crate::loss::Note::loss(
            crate::loss::LossCode::DroppedValue,
            format!(
                "{}: {} {what} of repeated properties not read, only the last is kept ({})",
                primary_layer,
                kind.repeated,
                kind.repeated_names.said()
            ),
        ));
    }
    if kind.capped > 0 {
        let what = if kind.capped == 1 { "value" } else { "values" };
        rep.messages.push(crate::loss::Note::loss(
            crate::loss::LossCode::DroppedOverLimit,
            format!(
                "{}: {} {what} of properties past the first {MAX_COLUMNS} names not read ({})",
                name,
                kind.capped,
                kind.capped_names.said()
            ),
        ));
    }
    Ok(crate::source::null_text_note(fields, &null_text).map(|note| note.prefixed(name)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A compound URN's second part, trimmed, whatever the case of its head; none for any other name.
    #[test]
    fn a_compound_urn_names_its_vertical_part() {
        assert_eq!(vertical("urn:ogc:def:crs,crs:EPSG::25832,crs:EPSG::5783"), Some("crs:EPSG::5783"));
        assert_eq!(vertical(" URN:OGC:DEF:CRS,crs:EPSG::25832, crs:EPSG::5783 "), Some("crs:EPSG::5783"));
        for name in [
            "EPSG:25832",
            "urn:ogc:def:crs:EPSG::25832",
            "urn:ogc:def:crs,crs:EPSG::4979",
            "urn:ogc:def:crs,crs:EPSG::25832,",
            "urn:ogc:def:crs,crs:EPSG::25832, ,x",
            "",
        ] {
            assert_eq!(vertical(name), None, "{name}");
        }
    }
    use crate::FieldType;

    const WFS: &str = r#"<wfs:FeatureCollection xmlns:wfs="http://www.opengis.net/wfs/2.0" xmlns:gml="http://www.opengis.net/gml/3.2" xmlns:app="http://example.com/app">
<wfs:member><app:roads gml:id="r.1"><gml:boundedBy><gml:Envelope srsName="urn:ogc:def:crs:EPSG::4326"><gml:lowerCorner>48 10</gml:lowerCorner><gml:upperCorner>49 11</gml:upperCorner></gml:Envelope></gml:boundedBy><app:name>Main</app:name><app:lanes>2</app:lanes>
  <app:geom><gml:LineString srsName="urn:ogc:def:crs:EPSG::4326"><gml:posList>48 10 49 11</gml:posList></gml:LineString></app:geom></app:roads></wfs:member>
<wfs:member><app:roads gml:id="r.2"><app:name>Side</app:name><app:lanes>1</app:lanes>
  <app:geom><gml:LineString srsName="urn:ogc:def:crs:EPSG::4326"><gml:posList srsDimension="3">48 10 5 49 12 6</gml:posList></gml:LineString></app:geom></app:roads></wfs:member>
<wfs:member><app:parks gml:id="p.1"><app:name>Park</app:name>
  <app:geom><gml:Polygon srsName="urn:ogc:def:crs:EPSG::4326"><gml:exterior><gml:LinearRing><gml:posList>48 10 48 11 49 11 48 10</gml:posList></gml:LinearRing></gml:exterior>
  <gml:interior><gml:LinearRing><gml:posList>48.2 10.4 48.3 10.5 48.4 10.4 48.2 10.4</gml:posList></gml:LinearRing></gml:interior></gml:Polygon></app:geom></app:parks></wfs:member>
</wfs:FeatureCollection>"#;

    #[test]
    fn reads_wfs_gml3() {
        let layers = read("w.gml", WFS.as_bytes()).unwrap();
        let names: Vec<&str> = layers.iter().map(|(d, _)| d.name.as_str()).collect();
        assert_eq!(names, ["w roads", "w parks"]);
        let roads = &layers[0].0;
        assert_eq!(roads.geometry_type, GeometryType::Polyline);
        assert_eq!(roads.fields.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), ["gml_id", "name", "lanes"]);
        assert_eq!(roads.fields[2].ty, FieldType::Integer);
        // URN axis order: latitude first, swapped to longitude first.
        assert_eq!(roads.features[0].geometry, Some(Geometry::Line(vec![vec![Coord::new(10.0, 48.0), Coord::new(11.0, 49.0)]])));
        assert_eq!(
            roads.features[1].geometry,
            Some(Geometry::Line(vec![vec![Coord::new(10.0, 48.0), Coord::new(12.0, 49.0)]])),
            "3D posList"
        );
        assert!(matches!(&layers[1].0.features[0].geometry, Some(Geometry::Polygon(p)) if p[0].len() == 2));
        assert_eq!(layers[0].1.skipped, 0, "a feature's boundedBy is no failed geometry");
        assert!(layers.iter().all(|(_, r)| !r.messages.iter().any(|m| m.contains("nested"))), "{layers:?}");
    }

    /// Property text read as the file has it (#2059): spaces kept, `<Null>` null and counted.
    #[test]
    fn property_text_keeps_its_spaces_and_counts_null_markers() {
        let gml = r#"<ogr:FeatureCollection xmlns:ogr="http://ogr.maptools.org/" xmlns:gml="http://www.opengis.net/gml">
<gml:featureMember><ogr:sites><ogr:code> R-1</ogr:code></ogr:sites></gml:featureMember>
<gml:featureMember><ogr:sites><ogr:code>&lt;Null&gt;</ogr:code></ogr:sites></gml:featureMember>
<gml:featureMember><ogr:sites><ogr:code>
      Laid out
    </ogr:code></ogr:sites></gml:featureMember>
</ogr:FeatureCollection>"#;
        let layers = read("s.gml", gml.as_bytes()).unwrap();
        let (ds, report) = &layers[0];
        let code = ds.field_index("code").unwrap();
        assert_eq!(ds.value(0, code), &Value::Text(" R-1".into()));
        assert_eq!(ds.value(1, code), &Value::Null);
        assert_eq!(ds.value(2, code), &Value::Text("Laid out".into()), "an indented value loses its layout");
        assert!(
            report.messages.iter().any(|m| m.as_str() == "s: 1 value written as Null was read as empty, in 'code'"
                && m.loss == Some(crate::loss::LossCode::AssumedNullMarker)),
            "{:?}",
            report.messages
        );
        let clean = gml.replace("&lt;Null&gt;", "B-2");
        let layers = read("s.gml", clean.as_bytes()).unwrap();
        assert!(layers[0].1.messages.iter().all(|m| !m.contains("written as Null")), "no marker, no notice: {:?}", layers[0].1.messages);
    }

    /// A place a file's system can't give in longitude/latitude is kept as the file holds it, and
    /// said: its feature doesn't draw, and a step in longitude/latitude leaves it out (#2032
    /// C2f-4b).
    #[test]
    fn a_place_with_no_longitude_latitude_is_kept_as_the_file_holds_it() {
        let gml = r#"<ogr:FeatureCollection xmlns:ogr="http://ogr.maptools.org/" xmlns:gml="http://www.opengis.net/gml">
<gml:featureMember><ogr:roads fid="roads.0"><ogr:geometryProperty><gml:LineString srsName="EPSG:32633"><gml:coordinates>500000,4649776 1e15,4649776</gml:coordinates></gml:LineString></ogr:geometryProperty></ogr:roads></gml:featureMember>
</ogr:FeatureCollection>"#;
        let layers = read("r.gml", gml.as_bytes()).unwrap();
        let (ds, _) = &layers[0];
        assert_eq!(ds.coord_crs(), Crs::Epsg(32633));
        let Some(Geometry::Line(parts)) = &ds.features[0].geometry else { panic!("a line") };
        assert_eq!(parts[0][0], Coord::new(500000.0, 4649776.0), "the file's numbers");
        assert_eq!(parts[0][1], Coord::new(1e15, 4649776.0), "the file's numbers");
        assert!(serde_json::to_string(ds).is_ok(), "saves");
        let said = &layers[0].1.messages;
        assert!(said.iter().any(|m| m.contains("1 feature has places") && m.contains("kept as the file holds them")), "{said:?}");
        assert_eq!(ds.in_lonlat_leaving_out().unwrap().1, 1);
    }

    /// A place a file's system converts to beyond longitude/latitude (Web Mercator a billion
    /// metres east) is kept and said with a count; one in its place says nothing (#2032 C2f-4b).
    #[test]
    fn a_place_beyond_longitude_latitude_is_said() {
        let gml = |x: &str| {
            format!(
                r#"<ogr:FeatureCollection xmlns:ogr="http://ogr.maptools.org/" xmlns:gml="http://www.opengis.net/gml">
<gml:featureMember><ogr:pts fid="pts.0"><ogr:geometryProperty><gml:Point srsName="EPSG:3857"><gml:coordinates>{x},6000000</gml:coordinates></gml:Point></ogr:geometryProperty></ogr:pts></gml:featureMember>
</ogr:FeatureCollection>"#
            )
        };
        let said = |x: &str| {
            read("p.gml", gml(x).as_bytes()).unwrap()[0].1.messages.texts().any(|m| m.contains("come out beyond longitude/latitude"))
        };
        assert!(said("1e9"));
        assert!(!said("1000000"));
    }

    #[test]
    fn reads_gml2_and_projected() {
        // OGR-style GML 2: gml:coordinates, EPSG:32633 (easting/northing), a MultiPolygon.
        let ogr = r#"<ogr:FeatureCollection xmlns:ogr="http://ogr.maptools.org/" xmlns:gml="http://www.opengis.net/gml">
<gml:featureMember><ogr:sites fid="sites.0"><ogr:geometryProperty><gml:Point srsName="EPSG:32633"><gml:coordinates>500000,4649776</gml:coordinates></gml:Point></ogr:geometryProperty><ogr:id>1</ogr:id></ogr:sites></gml:featureMember>
<gml:featureMember><ogr:sites fid="sites.1"><ogr:geometryProperty><gml:MultiPolygon srsName="EPSG:32633"><gml:polygonMember><gml:Polygon><gml:outerBoundaryIs><gml:LinearRing><gml:coordinates>500000,4649776 500100,4649776 500100,4649876 500000,4649776</gml:coordinates></gml:LinearRing></gml:outerBoundaryIs></gml:Polygon></gml:polygonMember></gml:MultiPolygon></ogr:geometryProperty><ogr:id>2</ogr:id></ogr:sites></gml:featureMember>
<gml:featureMember><ogr:sites fid="sites.2"><ogr:geometryProperty><gml:Point><gml:coordinates>x,y</gml:coordinates></gml:Point></ogr:geometryProperty><ogr:id>3</ogr:id></ogr:sites></gml:featureMember>
</ogr:FeatureCollection>"#;
        let layers = read("s.gml", ogr.as_bytes()).unwrap();
        assert_eq!(layers.len(), 1);
        let (ds, rep) = &layers[0];
        assert_eq!(ds.name, "s");
        // Held in its own system; placed in longitude/latitude.
        let ds = ds.in_lonlat().unwrap().into_owned();
        let Some(Geometry::Point(c)) = &ds.features[0].geometry else { panic!() };
        assert!((c.x - 15.0).abs() < 1e-6 && (c.y - 42.0).abs() < 0.01, "{c:?}");
        assert_eq!(rep.skipped, 1);
        assert!(!rep.messages.iter().any(|m| m.contains("can't be given")), "every place converts: {:?}", rep.messages);
        assert_eq!(srs("EPSG:4326").map(|s| s.1), Some(false));
        assert_eq!(srs("http://www.opengis.net/def/crs/EPSG/0/4326").map(|s| s.1), Some(true));
        assert_eq!(srs("urn:ogc:def:crs:EPSG::32633").map(|s| s.1), Some(false), "projected: easting first");
    }

    #[test]
    fn three_d_positions_and_nested_members() {
        // A 3D `pos` without srsDimension, and a property named `member` inside the feature: one
        // feature, its point read.
        let gml = r#"<wfs:FeatureCollection xmlns:wfs="http://www.opengis.net/wfs/2.0" xmlns:gml="http://www.opengis.net/gml/3.2" xmlns:app="http://example.com/app">
<wfs:member><app:wells gml:id="w.1"><app:member><app:person>Ann</app:person></app:member>
  <app:geom><gml:Point srsName="EPSG:4326"><gml:pos>10 48 312</gml:pos></gml:Point></app:geom></app:wells></wfs:member>
</wfs:FeatureCollection>"#;
        let layers = read("n.gml", gml.as_bytes()).unwrap();
        assert_eq!(layers.len(), 1, "{:?}", layers.iter().map(|l| &l.0.name).collect::<Vec<_>>());
        let (ds, rep) = &layers[0];
        assert_eq!((ds.features.len(), rep.skipped), (1, 0));
        assert_eq!(ds.features[0].geometry, Some(Geometry::Point(Coord::new(10.0, 48.0))));
        // Its height is dropped, and said; so is the nested `member` property, not an attribute.
        assert!(ds.zm_dropped && rep.messages.iter().any(|m| m.contains("Z or M values")), "{:?}", rep.messages);
        assert!(
            rep.messages
                .iter()
                .any(|m| m.as_str() == "n: 1 property not read: nested records, other GML values or further shapes (member)"
                    && m.loss == Some(crate::loss::LossCode::DroppedValue)),
            "{:?}",
            rep.messages
        );

        // A one-point 3D part is left out, and its height with it: the 2D line kept drops no Z,
        // and the part left out is said.
        let gml = r#"<wfs:FeatureCollection xmlns:wfs="http://www.opengis.net/wfs/2.0" xmlns:gml="http://www.opengis.net/gml/3.2" xmlns:app="http://example.com/app">
<wfs:member><app:roads gml:id="r.1"><app:geom><gml:MultiCurve srsName="EPSG:4326"><gml:curveMember><gml:LineString><gml:pos>10 48 312</gml:pos></gml:LineString></gml:curveMember>
  <gml:curveMember><gml:LineString><gml:posList srsDimension="2">10 48 11 49</gml:posList></gml:LineString></gml:curveMember></gml:MultiCurve></app:geom></app:roads></wfs:member>
</wfs:FeatureCollection>"#;
        let layers = read("r.gml", gml.as_bytes()).unwrap();
        assert!(!layers[0].0.zm_dropped, "{:?}", layers[0].1.messages);
        // The part left out is said.
        assert!(
            layers[0].1.messages.iter().any(|m| m.as_str()
                == "r: 1 part of multi-geometries not read (a reference, too short, invalid coordinates, or of a kind not read)"),
            "{:?}",
            layers[0].1.messages
        );
        assert_eq!(layers[0].0.features[0].geometry, Some(Geometry::Line(vec![vec![Coord::new(10.0, 48.0), Coord::new(11.0, 49.0)]])));

        // A two-point 3D interior ring is left out: the 2D polygon kept drops no Z, and the ring
        // left out is said.
        let gml = r#"<wfs:FeatureCollection xmlns:wfs="http://www.opengis.net/wfs/2.0" xmlns:gml="http://www.opengis.net/gml/3.2" xmlns:app="http://example.com/app">
<wfs:member><app:parcels gml:id="p.1"><app:geom><gml:Polygon srsName="EPSG:4326">
  <gml:exterior><gml:LinearRing><gml:posList srsDimension="2">10 48 11 48 11 49 10 48</gml:posList></gml:LinearRing></gml:exterior>
  <gml:interior><gml:LinearRing><gml:posList srsDimension="3">10.4 48.2 5 10.5 48.3 5</gml:posList></gml:LinearRing></gml:interior>
</gml:Polygon></app:geom></app:parcels></wfs:member>
</wfs:FeatureCollection>"#;
        let layers = read("p.gml", gml.as_bytes()).unwrap();
        assert!(!layers[0].0.zm_dropped, "{:?}", layers[0].1.messages);
        assert!(
            layers[0].1.messages.iter().any(|m| m.contains(": 1 ring or surface patch of a geometry was left out")),
            "{:?}",
            layers[0].1.messages
        );
        assert!(matches!(&layers[0].0.features[0].geometry, Some(Geometry::Polygon(p)) if p.len() == 1 && p[0].len() == 1));
    }

    /// Rings with too few points are left out and counted, once a kind, and a multi-geometry's
    /// member left out only as a part; a clean file says nothing of them.
    #[test]
    fn rings_and_parts_left_out_are_counted() {
        let layers = read("w.gml", WFS.as_bytes()).unwrap();
        assert!(layers.iter().all(|(_, r)| !r.messages.iter().any(|m| m.contains("or surface patch"))), "{:?}", layers[0].1.messages);
        // A second exterior ring is a ring left out; a multi-surface's polygon whose only ring is
        // two points is a part left out, said once, by the parts notice.
        let gml = r#"<wfs:FeatureCollection xmlns:wfs="http://www.opengis.net/wfs/2.0" xmlns:gml="http://www.opengis.net/gml/3.2" xmlns:app="http://example.com/app">
<wfs:member><app:parcels gml:id="p.1"><app:geom><gml:Polygon srsName="EPSG:4326">
  <gml:exterior><gml:LinearRing><gml:posList>10 48 11 48 11 49 10 48</gml:posList></gml:LinearRing></gml:exterior>
  <gml:exterior><gml:LinearRing><gml:posList>20 48 21 48 21 49 20 48</gml:posList></gml:LinearRing></gml:exterior>
</gml:Polygon></app:geom></app:parcels></wfs:member>
<wfs:member><app:parcels gml:id="p.2"><app:geom><gml:MultiSurface srsName="EPSG:4326">
  <gml:surfaceMember><gml:Polygon><gml:exterior><gml:LinearRing><gml:posList>10 48 11 48 11 49 10 48</gml:posList></gml:LinearRing></gml:exterior></gml:Polygon></gml:surfaceMember>
  <gml:surfaceMember><gml:Polygon><gml:exterior><gml:LinearRing><gml:posList>10 48 11 48</gml:posList></gml:LinearRing></gml:exterior></gml:Polygon></gml:surfaceMember>
</gml:MultiSurface></app:geom></app:parcels></wfs:member>
</wfs:FeatureCollection>"#;
        let layers = read("p.gml", gml.as_bytes()).unwrap();
        let (ds, rep) = &layers[0];
        assert_eq!((ds.features.len(), rep.skipped), (2, 0));
        let said: Vec<&crate::loss::Note> = rep.messages.iter().filter(|m| m.contains("or surface patch")).collect();
        assert_eq!(said.len(), 1, "{:?}", rep.messages);
        assert!(said[0].contains(": 1 ring or surface patch of a geometry was left out"), "{said:?}");
        assert!(rep.messages.iter().any(|m| m.contains(": 1 part of multi-geometries")), "{:?}", rep.messages);

        // With two feature types, the notice goes with the one that lost a part, not the first.
        let gml = r#"<wfs:FeatureCollection xmlns:wfs="http://www.opengis.net/wfs/2.0" xmlns:gml="http://www.opengis.net/gml/3.2" xmlns:app="http://example.com/app">
<wfs:member><app:roads gml:id="r.1"><app:geom><gml:LineString srsName="EPSG:4326"><gml:posList>10 48 11 49</gml:posList></gml:LineString></app:geom></app:roads></wfs:member>
<wfs:member><app:parcels gml:id="p.1"><app:geom><gml:MultiSurface srsName="EPSG:4326">
  <gml:surfaceMember><gml:Polygon><gml:exterior><gml:LinearRing><gml:posList>10 48 11 48 11 49 10 48</gml:posList></gml:LinearRing></gml:exterior></gml:Polygon></gml:surfaceMember>
  <gml:surfaceMember><gml:Polygon><gml:exterior><gml:LinearRing><gml:posList>10 48 11 48</gml:posList></gml:LinearRing></gml:exterior></gml:Polygon></gml:surfaceMember>
</gml:MultiSurface></app:geom></app:parcels></wfs:member>
</wfs:FeatureCollection>"#;
        let layers = read("two.gml", gml.as_bytes()).unwrap();
        let said = |i: usize| layers[i].1.messages.iter().any(|m| m.contains("multi-geometries"));
        assert_eq!(layers.len(), 2);
        assert!(!said(0) && said(1), "{:?}", layers.iter().map(|l| &l.1.messages).collect::<Vec<_>>());
        assert!(layers[1].1.messages.iter().any(|m| m.starts_with(&format!("{}: 1 part", layers[1].0.name))), "{:?}", layers[1].1.messages);

        // A multi-surface's polygon with only an interior ring is left out and counted once, as a
        // part, not again as a ring.
        let gml = r#"<wfs:FeatureCollection xmlns:wfs="http://www.opengis.net/wfs/2.0" xmlns:gml="http://www.opengis.net/gml/3.2" xmlns:app="http://example.com/app">
<wfs:member><app:parcels gml:id="p.1"><app:geom><gml:MultiSurface srsName="EPSG:4326">
  <gml:surfaceMember><gml:Polygon><gml:exterior><gml:LinearRing><gml:posList>10 48 11 48 11 49 10 48</gml:posList></gml:LinearRing></gml:exterior></gml:Polygon></gml:surfaceMember>
  <gml:surfaceMember><gml:Polygon><gml:interior><gml:LinearRing><gml:posList>10 48 11 48 11 49 10 48</gml:posList></gml:LinearRing></gml:interior></gml:Polygon></gml:surfaceMember>
</gml:MultiSurface></app:geom></app:parcels></wfs:member>
</wfs:FeatureCollection>"#;
        let layers = read("hole.gml", gml.as_bytes()).unwrap();
        let messages = &layers[0].1.messages;
        assert!(!messages.iter().any(|m| m.contains("or surface patch")), "{messages:?}");
        assert!(messages.iter().any(|m| m.contains(": 1 part of multi-geometries")), "{messages:?}");
    }

    /// A multi-geometry member that is only a reference gives nothing, and is said; a whole one
    /// says nothing.
    #[test]
    fn referenced_members_are_said() {
        let gml = r##"<wfs:FeatureCollection xmlns:wfs="http://www.opengis.net/wfs/2.0" xmlns:gml="http://www.opengis.net/gml/3.2" xmlns:xlink="http://www.w3.org/1999/xlink" xmlns:app="http://example.com/app">
<wfs:member><app:r gml:id="r.1"><app:geom><gml:MultiCurve><gml:curveMember><gml:LineString><gml:posList>10 48 11 49</gml:posList></gml:LineString></gml:curveMember>
<gml:curveMember><gml:OrientableCurve><gml:baseCurve xlink:href="#c.9"/></gml:OrientableCurve></gml:curveMember></gml:MultiCurve></app:geom></app:r></wfs:member>
<wfs:member><app:r gml:id="r.2"><app:geom><gml:MultiCurve><gml:curveMembers><gml:LineString><gml:posList>20 48 21 49</gml:posList></gml:LineString>
<gml:OrientableCurve><gml:baseCurve><gml:LineString><gml:posList>22 48 23 49</gml:posList></gml:LineString></gml:baseCurve></gml:OrientableCurve></gml:curveMembers></gml:MultiCurve></app:geom></app:r></wfs:member>
</wfs:FeatureCollection>"##;
        let layers = read("m.gml", gml.as_bytes()).unwrap();
        let (ds, rep) = &layers[0];
        assert_eq!((ds.features.len(), rep.skipped), (2, 0));
        assert!(matches!(&ds.features[1].geometry, Some(Geometry::Line(l)) if l.len() == 2));
        let said: Vec<&crate::loss::Note> = rep.messages.iter().filter(|m| m.contains("multi-geometries")).collect();
        assert_eq!(
            said.iter().map(|n| n.as_str()).collect::<Vec<_>>(),
            ["m: 1 part of multi-geometries not read (a reference, too short, invalid coordinates, or of a kind not read)"]
        );
    }

    /// Properties that aren't attributes (a nested record and a time) are said once for their
    /// own feature type. A second readable geometry gets a layer.
    #[test]
    fn unread_properties_are_said_on_their_layer() {
        let gml = r#"<wfs:FeatureCollection xmlns:wfs="http://www.opengis.net/wfs/2.0" xmlns:gml="http://www.opengis.net/gml/3.2" xmlns:app="http://example.com/app">
<wfs:member><app:roads gml:id="r.1"><app:name>A</app:name><app:geom><gml:LineString><gml:posList>10 48 11 49</gml:posList></gml:LineString></app:geom></app:roads></wfs:member>
<wfs:member><app:parks gml:id="p.1"><app:owner><app:who>Ann</app:who></app:owner><app:built><gml:TimeInstant><gml:timePosition>2020</gml:timePosition></gml:TimeInstant></app:built>
  <app:geom><gml:Point><gml:pos>10 48</gml:pos></gml:Point></app:geom><app:entrance><gml:Point><gml:pos>10 49</gml:pos></gml:Point></app:entrance></app:parks></wfs:member>
</wfs:FeatureCollection>"#;
        let layers = read("t.gml", gml.as_bytes()).unwrap();
        // The file's skipped count goes with the first layer: no shape was unreadable.
        assert_eq!(layers[0].1.skipped, 0, "{:?}", layers[0].1.messages);
        assert!(!layers[0].1.messages.iter().any(|m| m.contains("not read")), "{:?}", layers[0].1.messages);
        let (ds, rep) = &layers[1];
        assert_eq!(ds.features.len(), 1);
        assert_eq!(ds.features[0].geometry, Some(Geometry::Point(Coord::new(10.0, 48.0))));
        let (entrance, report) = &layers[2];
        assert_eq!(entrance.name, "t parks entrance");
        assert_eq!(entrance.features.len(), 1);
        assert_eq!(entrance.features[0].geometry, Some(Geometry::Point(Coord::new(10.0, 49.0))));
        assert!(report.messages.is_empty(), "{:?}", report.messages);
        assert!(
            rep.messages
                .iter()
                .any(|m| m.as_str() == "t parks: 2 properties not read: nested records, other GML values or further shapes (owner, built)"),
            "{:?}",
            rep.messages
        );

        // A GML value that isn't a shape (a definition) on a feature without one is a property not
        // read, not an unreadable shape; past three names the list says it goes on.
        let gml = r#"<wfs:FeatureCollection xmlns:wfs="http://www.opengis.net/wfs/2.0" xmlns:gml="http://www.opengis.net/gml/3.2" xmlns:app="http://example.com/app">
<wfs:member><app:notes gml:id="n.1"><app:a><app:x>1</app:x></app:a><app:b><app:x>2</app:x></app:b><app:c><app:x>3</app:x></app:c>
  <app:d><gml:Definition gml:id="d.1"><gml:identifier codeSpace="x">d</gml:identifier></gml:Definition></app:d></app:notes></wfs:member>
</wfs:FeatureCollection>"#;
        let layers = read("d.gml", gml.as_bytes()).unwrap();
        let (ds, rep) = &layers[0];
        assert_eq!((ds.features.len(), rep.skipped), (1, 0), "{:?}", rep.messages);
        assert!(
            rep.messages
                .iter()
                .any(|m| m.as_str() == "d: 4 properties not read: nested records, other GML values or further shapes (a, b, c, …)"),
            "{:?}",
            rep.messages
        );
    }

    #[test]
    fn unread_geometry_kinds_are_counted() {
        let gml = r#"<wfs:FeatureCollection xmlns:wfs="http://www.opengis.net/wfs/2.0" xmlns:gml="http://www.opengis.net/gml/3.2" xmlns:app="http://example.com/app">
<wfs:member><app:roads gml:id="r.1"><app:name>A</app:name><app:geom><gml:CompositeCurve><gml:curveMember/></gml:CompositeCurve></app:geom></app:roads></wfs:member>
<wfs:member><app:roads gml:id="r.2"><app:name>B</app:name><app:geom><gml:LineString><gml:posList>10 48 11 49</gml:posList></gml:LineString></app:geom></app:roads></wfs:member>
</wfs:FeatureCollection>"#;
        let layers = read("c.gml", gml.as_bytes()).unwrap();
        let (ds, rep) = &layers[0];
        assert_eq!((ds.features.len(), rep.skipped), (2, 1));
        assert!(ds.features[0].geometry.is_none());
        // A surface patch as the only shape is an unreadable shape too, not a property not read.
        let gml = r#"<wfs:FeatureCollection xmlns:wfs="http://www.opengis.net/wfs/2.0" xmlns:gml="http://www.opengis.net/gml/3.2" xmlns:app="http://example.com/app">
<wfs:member><app:plots gml:id="t.1"><app:geom><gml:Triangle><gml:exterior><gml:LinearRing><gml:posList>10 48 11 48 10 49 10 48</gml:posList></gml:LinearRing></gml:exterior></gml:Triangle></app:geom></app:plots></wfs:member>
</wfs:FeatureCollection>"#;
        let layers = read("t.gml", gml.as_bytes()).unwrap();
        let (ds, rep) = &layers[0];
        assert_eq!((ds.features.len(), rep.skipped), (1, 1), "{:?}", rep.messages);
        assert!(!rep.messages.iter().any(|m| m.contains("not read:")), "{:?}", rep.messages);
        // Two such shapes and metadata: one unreadable shape, the second shape and the metadata said.
        let gml = r#"<wfs:FeatureCollection xmlns:wfs="http://www.opengis.net/wfs/2.0" xmlns:gml="http://www.opengis.net/gml/3.2" xmlns:app="http://example.com/app">
<wfs:member><app:plots gml:id="t.1"><app:a><gml:Triangle/></app:a><app:b><gml:Solid/></app:b><app:m><gml:GenericMetaData>x</gml:GenericMetaData></app:m></app:plots></wfs:member>
</wfs:FeatureCollection>"#;
        let layers = read("u.gml", gml.as_bytes()).unwrap();
        let (_, rep) = &layers[0];
        assert_eq!(rep.skipped, 1, "{:?}", rep.messages);
        assert!(rep.messages.iter().any(|m| m.ends_with("further shapes (b, m)")), "{:?}", rep.messages);
        // A shape that can't be read, with another that can: the feature has its shape, and the
        // one left out is said.
        let gml = r#"<wfs:FeatureCollection xmlns:wfs="http://www.opengis.net/wfs/2.0" xmlns:gml="http://www.opengis.net/gml/3.2" xmlns:app="http://example.com/app">
<wfs:member><app:sites gml:id="s.1"><app:a><gml:LineString><gml:posList>x y</gml:posList></gml:LineString></app:a><app:b><gml:Point><gml:pos>10 48</gml:pos></gml:Point></app:b></app:sites></wfs:member>
</wfs:FeatureCollection>"#;
        let layers = read("s.gml", gml.as_bytes()).unwrap();
        let (ds, rep) = &layers[0];
        assert_eq!((rep.skipped, ds.features[0].geometry.clone()), (0, Some(Geometry::Point(Coord::new(10.0, 48.0)))));
        assert!(
            rep.messages.iter().any(|m| m.ends_with("not read: nested records, other GML values or further shapes (a)")),
            "{:?}",
            rep.messages
        );
    }

    fn doc(members: &str) -> String {
        format!(
            r#"<wfs:FeatureCollection xmlns:wfs="http://www.opengis.net/wfs/2.0" xmlns:gml="http://www.opengis.net/gml/3.2" xmlns:app="http://example.com/app">{members}</wfs:FeatureCollection>"#
        )
    }

    /// The parcel label and boundary both survive, with the same notices in a ZIP.
    /// History is a nested record as in the BRK parcel file.
    #[test]
    fn schema_members_keep_the_label_and_boundary_in_separate_layers() {
        let parcel = r#"<app:Perceel gml:id="p.1"><app:identificatie>P-1</app:identificatie>
<app:plaatscoordinaten><gml:Point srsName="EPSG:4326"><gml:pos>5.1 52.1</gml:pos></gml:Point></app:plaatscoordinaten>
<app:begrenzingPerceel><gml:Surface srsName="EPSG:4326"><gml:patches><gml:PolygonPatch>
<gml:exterior><gml:LinearRing><gml:posList>5 52 5.2 52 5.2 52.2 5 52</gml:posList></gml:LinearRing></gml:exterior>
</gml:PolygonPatch></gml:patches></gml:Surface></app:begrenzingPerceel>
{history}</app:Perceel>"#;
        let history = "<app:historie><app:beginGeldigheid>2004-03-22</app:beginGeldigheid></app:historie>";
        for history in [history, ""] {
            let parcel = parcel.replace("{history}", history);
            let gml = doc(&format!("<app:perceelMember>{parcel}</app:perceelMember>"));
            let zip = crate::zip::write(&[("parcels.gml".into(), gml.as_bytes().to_vec())]).unwrap();
            for (file, bytes) in [("parcels.gml", gml.as_bytes()), ("parcels.zip", zip.as_slice())] {
                let layers = crate::io::read_layers(file, bytes).unwrap();
                assert_eq!(layers.len(), 2);
                for (property, expected) in [("plaatscoordinaten", GeometryType::Point), ("begrenzingPerceel", GeometryType::Polygon)] {
                    let layer = layers.iter().find(|l| l.dataset.name == format!("parcels {property}")).unwrap();
                    assert_eq!(layer.dataset.geometry_type, expected);
                    assert_eq!(layer.dataset.features.len(), 1);
                    let id = layer.dataset.field_index("identificatie").unwrap();
                    assert_eq!(layer.dataset.value(0, id), &Value::Text("P-1".into()));
                }
                let notes: Vec<_> = layers.iter().flat_map(|l| l.report.messages.iter()).collect();
                if history.is_empty() {
                    assert!(notes.is_empty(), "{notes:?}");
                } else {
                    assert_eq!(notes.len(), 1, "{notes:?}");
                    assert_eq!(notes[0].loss, Some(crate::loss::LossCode::DroppedValue));
                    assert!(notes[0].ends_with(": 1 property not read: nested records, other GML values or further shapes (historie)"));
                }
            }
        }
    }

    /// A differently placed geometry is counted as unread before any layer is built for it.
    #[test]
    fn a_geometry_property_in_a_different_coordinate_system_is_said() {
        let gml = doc(r#"<app:perceelMembers><app:Perceel>
<app:plaatscoordinaten><gml:Point srsName="EPSG:4326"><gml:pos>5.1 52.1</gml:pos></gml:Point></app:plaatscoordinaten>
<app:begrenzingPerceel><gml:Polygon srsName="EPSG:28992"><gml:exterior><gml:LinearRing>
<gml:posList>124000 455000 125000 455000 125000 456000 124000 455000</gml:posList>
</gml:LinearRing></gml:exterior></gml:Polygon></app:begrenzingPerceel>
</app:Perceel></app:perceelMembers>"#);
        let layers = read("parcels.gml", gml.as_bytes()).unwrap();
        assert_eq!(layers.len(), 1);
        let (layer, report) = &layers[0];
        assert_eq!(layer.features.len(), 1);
        assert_eq!(layer.features[0].geometry, Some(Geometry::Point(Coord::new(5.1, 52.1))));
        assert_eq!(report.messages.len(), 1);
        assert_eq!(report.messages[0].loss, Some(crate::loss::LossCode::DroppedValue));
        assert_eq!(
            report.messages[0].as_str(),
            "parcels: 1 geometry property not read: coordinate system or axis order differs from the layer's (begrenzingPerceel)"
        );
    }

    fn point_property(name: &str, position: &str, system: &str) -> String {
        let srs = if system.is_empty() { String::new() } else { format!(r#" srsName="{system}""#) };
        format!("<app:{name}><gml:Point{srs}><gml:pos>{position}</gml:pos></gml:Point></app:{name}>")
    }

    fn parcel(properties: &str) -> String {
        format!("<gml:featureMember><app:Parcel>{properties}</app:Parcel></gml:featureMember>")
    }

    #[test]
    fn repeating_a_geometry_property_keeps_the_first_shape_once() {
        let first = point_property("label", "5 52", "");
        let repeated = point_property("label", "6 53", "");
        for (properties, expected) in [(first.clone(), None), (first + &repeated, Some("1 property"))] {
            let layers = read("parcels.gml", doc(&parcel(&properties)).as_bytes()).unwrap();
            let [(ds, report)] = layers.as_slice() else { panic!("expected one layer") };
            assert_eq!(ds.features.len(), 1);
            assert_eq!(ds.features[0].geometry, Some(Geometry::Point(Coord::new(5.0, 52.0))));
            if let Some(expected) = expected {
                assert_eq!(report.messages.len(), 1);
                assert_eq!(report.messages[0].loss, Some(crate::loss::LossCode::DroppedValue));
                assert!(report.messages[0].contains(expected) && report.messages[0].ends_with("(label)"));
            } else {
                assert!(report.messages.is_empty());
            }
        }
    }

    #[test]
    fn single_shapes_report_crs_and_axis_mismatches_without_changing_placement() {
        let first = parcel(&point_property("label", "5 52", "EPSG:4326"));
        for (second, third, count) in [
            ("EPSG:28992", "urn:ogc:def:crs:EPSG::4326", 2),
            ("EPSG:4326", "EPSG:4326", 0),
            ("http://www.opengis.net/gml/srs/epsg.xml#4326", "OGC:CRS84", 0),
        ] {
            let members = first.clone()
                + &parcel(&point_property("label", "124000 455000", second))
                + &parcel(&point_property("label", "6 53", third));
            let layers = read("parcels.gml", doc(&members).as_bytes()).unwrap();
            let [(ds, report)] = layers.as_slice() else { panic!("expected one layer") };
            assert_eq!(ds.held_in, Crs::LonLat);
            assert_eq!(ds.features.len(), 3);
            assert_eq!(ds.features[1].geometry, Some(Geometry::Point(Coord::new(124000.0, 455000.0))));
            assert_eq!(ds.features[2].geometry, Some(Geometry::Point(Coord::new(6.0, 53.0))));
            if count > 0 {
                assert_eq!(report.messages.len(), 1);
                assert_eq!(report.messages[0].loss, Some(crate::loss::LossCode::AssumedCrs));
                assert!(report.messages[0].contains("2 features declare a different coordinate system or axis order"));
                assert!(report.messages[0].contains("placed in the file's system and axis order"));
            } else {
                assert!(report.messages.is_empty());
            }
        }
    }

    #[test]
    fn a_later_geometry_declaring_a_system_is_said_when_the_file_declares_none() {
        let first = point_property("label", "5 52", "");
        let later = point_property("boundary", "6 53", "EPSG:4326");
        let layers = read("parcels.gml", doc(&parcel(&(first + &later))).as_bytes()).unwrap();
        let [(ds, report)] = layers.as_slice() else { panic!("expected one layer") };
        assert_eq!(ds.features[0].geometry, Some(Geometry::Point(Coord::new(5.0, 52.0))));
        assert_eq!(report.messages.len(), 1);
        assert_eq!(report.messages[0].loss, Some(crate::loss::LossCode::DroppedValue));
        assert_eq!(
            report.messages[0].as_str(),
            "parcels: 1 geometry property not read: no known file coordinate system and the corresponding first geometries declare none (boundary)"
        );
    }

    #[test]
    fn an_unreadable_first_shape_can_establish_the_file_system() {
        let bad = parcel(&point_property("label", "invalid", "EPSG:3857"));
        for system in ["EPSG:4326", ""] {
            let members = bad.clone() + &parcel(&point_property("label", "5 52", system));
            let layers = read("parcels.gml", doc(&members).as_bytes()).unwrap();
            let [(ds, report)] = layers.as_slice() else { panic!("expected one layer") };
            assert_eq!(ds.held_in, Crs::WebMercator);
            assert_eq!(ds.features.len(), 2);
            assert_eq!(ds.features[0].geometry, None);
            assert_eq!(ds.features[1].geometry, Some(Geometry::Point(Coord::new(5.0, 52.0))));
            assert_eq!(report.skipped, 1);
            assert_eq!(report.messages[0].loss, Some(crate::loss::LossCode::DroppedGeometry));
        }
    }

    #[test]
    fn kept_unknown_systems_are_counted_and_named() {
        for (first, second, third, expected) in [
            ("unknown:42", "EPSG:4326", "unknown:43", Some("placed in the file's system")),
            ("unknown:42", "", "unknown:43", Some("coordinates are read as they are")),
            ("EPSG:4326", "EPSG:4326", "EPSG:4326", None),
        ] {
            let members = parcel(&point_property("label", "5 52", first))
                + &parcel(&point_property("label", "6 53", second))
                + &parcel(&point_property("label", "7 54", third));
            let layers = read("parcels.gml", doc(&members).as_bytes()).unwrap();
            let [(ds, report)] = layers.as_slice() else { panic!("expected one layer") };
            assert_eq!(ds.features.len(), 3);
            assert_eq!(ds.features[0].geometry, Some(Geometry::Point(Coord::new(5.0, 52.0))));
            assert_eq!(ds.features[2].geometry, Some(Geometry::Point(Coord::new(7.0, 54.0))));
            if let Some(placement) = expected {
                assert_eq!(report.messages.len(), 1);
                let notice = &report.messages[0];
                assert_eq!(notice.loss, Some(crate::loss::LossCode::AssumedCrs));
                assert!(notice.contains("2 features declare an unknown coordinate system (unknown:42, unknown:43)"));
                assert!(notice.contains(placement));
            } else {
                assert!(report.messages.is_empty());
            }
        }
    }

    #[test]
    fn single_shapes_with_different_properties_keep_the_feature_type_layer() {
        let members = parcel(&point_property("label", "5 52", ""))
            + &parcel(&point_property("label", "invalid", ""))
            + &parcel(&point_property("position", "6 53", ""));
        let layers = read("parcels.gml", doc(&members).as_bytes()).unwrap();
        let [(ds, report)] = layers.as_slice() else { panic!("expected one layer") };
        assert_eq!(ds.name, "parcels");
        assert_eq!(ds.features.len(), 3);
        assert_eq!(ds.features[0].geometry, Some(Geometry::Point(Coord::new(5.0, 52.0))));
        assert_eq!(ds.features[1].geometry, None);
        assert_eq!(ds.features[2].geometry, Some(Geometry::Point(Coord::new(6.0, 53.0))));
        assert_eq!(report.skipped, 1);
    }

    #[test]
    fn single_shape_losses_are_reported_in_reader_order() {
        use crate::loss::LossCode;

        let attrs = "<app:value>old</app:value><app:value>&lt;Null&gt;</app:value>";
        let members =
            parcel(&(point_property("label", "200 10 9", "unknown:42") + attrs)) + &parcel(&point_property("label", "invalid", ""));
        let layers = read("parcels.gml", doc(&members).as_bytes()).unwrap();
        let [(_, report)] = layers.as_slice() else { panic!("expected one layer") };
        assert_eq!(
            report.messages.iter().filter_map(|note| note.loss).collect::<Vec<_>>(),
            [
                LossCode::AssumedCrs,
                LossCode::DroppedGeometry,
                LossCode::AssumedCrs,
                LossCode::DroppedZm,
                LossCode::AssumedNullMarker,
                LossCode::DroppedValue,
            ]
        );
    }

    #[test]
    fn case_distinct_geometry_properties_have_selectable_layer_names() {
        let properties = point_property("label", "5 52", "") + &point_property("Label", "6 53", "");
        let layers = read("parcels.gml", doc(&parcel(&properties)).as_bytes()).unwrap();
        let [(first, _), (second, _)] = layers.as_slice() else { panic!("expected two layers") };
        assert_eq!(first.name, "parcels label");
        assert_eq!(second.name, "parcels Label (2)");
        assert_eq!(first.features[0].geometry, Some(Geometry::Point(Coord::new(5.0, 52.0))));
        assert_eq!(second.features[0].geometry, Some(Geometry::Point(Coord::new(6.0, 53.0))));
    }

    #[test]
    fn exhausted_split_budget_keeps_primary_rows_and_names_omitted_properties() {
        let first = point_property("primary", "5 52", "");
        let second = point_property("secondary", "6 53", "");
        let third = point_property("tertiary", "7 54", "");
        let xml = doc(&(parcel(&(first.clone() + &second)) + &parcel(&(first + &second + &third))));
        let layers = read_layers_with_budget("parcels.gml", xml.as_bytes(), Some(2 * std::mem::size_of::<crate::Feature>())).unwrap();
        let [primary, secondary] = layers.as_slice() else { panic!("expected two layers") };
        assert_eq!(primary.dataset.features.len(), 2);
        assert_eq!(secondary.dataset.features.len(), 1);
        assert_eq!(primary.report.messages.len(), 1);
        assert_eq!(primary.report.messages[0].loss, Some(crate::loss::LossCode::DroppedOverLimit));
        assert_eq!(
            primary.report.messages[0].as_str(),
            "parcels: 2 geometry properties not read past the additional-row memory budget (secondary, tertiary)"
        );
        let clean = read("parcels.gml", xml.as_bytes()).unwrap();
        assert_eq!(clean.len(), 3);
        assert!(clean.iter().all(|(_, report)| report.messages.is_empty()));
    }

    #[test]
    fn the_geometry_layer_cap_counts_and_names_the_remaining_properties() {
        let mut properties = String::new();
        for i in 0..MAX_LAYERS {
            properties.push_str(&point_property(&format!("shape{i}"), "5 52", ""));
        }
        let clean = read("parcels.gml", doc(&parcel(&properties)).as_bytes()).unwrap();
        assert_eq!(clean.len(), MAX_LAYERS);
        assert!(clean.iter().all(|(_, report)| report.messages.is_empty()));
        properties.push_str(&(point_property("overA", "5 52", "") + &point_property("overB", "5 52", "")));
        let capped = read("parcels.gml", doc(&parcel(&properties)).as_bytes()).unwrap();
        assert_eq!(capped.len(), MAX_LAYERS);
        assert_eq!(capped[0].1.messages.len(), 1);
        assert_eq!(capped[0].1.messages[0].loss, Some(crate::loss::LossCode::DroppedOverLimit));
        assert_eq!(capped[0].1.messages[0].as_str(), "parcels: 2 geometry properties not read past the 64-layer limit (overA, overB)");
    }

    #[test]
    fn custom_members_leave_non_feature_collection_gml_and_city_objects_to_their_readers() {
        for xml in [
            r#"<gml:TopoComplex xmlns:gml="http://www.opengis.net/gml"><gml:topoPrimitiveMember><gml:Node/></gml:topoPrimitiveMember></gml:TopoComplex>"#,
            r#"<app:Root xmlns:app="http://example.com/app"><app:cityObjectMember><app:Building/></app:cityObjectMember></app:Root>"#,
            r#"<core:CityModel xmlns:core="http://www.opengis.net/citygml/2.0"><core:appearanceMember><core:Appearance/></core:appearanceMember></core:CityModel>"#,
        ] {
            let error = read("test.gml", xml.as_bytes()).unwrap_err().to_string();
            assert!(error.contains("no features in GML collection member elements"), "{error}");
        }
    }

    /// The standard member search reaches through application containers and collections,
    /// preserving the feature types, their layer names, and their row order.
    #[test]
    fn standard_members_inside_application_members_take_precedence() {
        let r = format!("<app:R>{}</app:R>", point_property("label", "5 52", ""));
        let q = format!("<app:Q>{}</app:Q>", point_property("label", "6 53", ""));
        let s = format!("<app:S>{}</app:S>", point_property("label", "7 54", ""));
        let member = format!("<gml:featureMember>{r}</gml:featureMember>");
        for (contents, expected) in [
            (
                format!("<app:layerMember><gml:FeatureCollection>{member}{member}</gml:FeatureCollection></app:layerMember>"),
                vec![("nested", vec![5.0, 5.0])],
            ),
            (
                format!(
                    "<app:layerMembers><wfs:FeatureCollection><gml:featureMembers>{r}{q}</gml:featureMembers></wfs:FeatureCollection></app:layerMembers>"
                ),
                vec![("nested R", vec![5.0]), ("nested Q", vec![6.0])],
            ),
            (
                format!("<app:layerMember><gml:FeatureCollection>{member}</gml:FeatureCollection></app:layerMember>"),
                vec![("nested", vec![5.0])],
            ),
            (format!("<app:setMember><wfs:member>{r}</wfs:member></app:setMember>"), vec![("nested", vec![5.0])]),
            (format!("<app:datasetMember><app:member>{r}</app:member></app:datasetMember>"), vec![("nested", vec![5.0])]),
            (
                format!(
                    "<app:layerMember><gml:FeatureCollection>{member}</gml:FeatureCollection></app:layerMember><wfs:member>{s}</wfs:member>"
                ),
                vec![("nested R", vec![5.0]), ("nested S", vec![7.0])],
            ),
        ] {
            for root in ["app:Set", "wfs:FeatureCollection"] {
                let xml = doc("{members}").replace("wfs:FeatureCollection", root).replace("{members}", &contents);
                let layers = read("nested.gml", xml.as_bytes()).unwrap();
                assert_eq!(layers.len(), expected.len(), "{contents}");
                for ((layer, report), (name, xs)) in layers.iter().zip(&expected) {
                    assert_eq!(layer.name.as_str(), *name);
                    assert!(report.messages.is_empty(), "{:?}", report.messages);
                    assert_eq!(layer.features.len(), xs.len());
                    for (row, x) in layer.features.iter().zip(xs) {
                        assert!(matches!(row.geometry, Some(Geometry::Point(coord)) if coord.x == *x));
                    }
                }
            }
        }
    }

    #[test]
    fn a_rejected_secondary_leaves_one_layer_for_the_feature_type() {
        let first = point_property("label", "5 52", "EPSG:4326");
        let secondary = point_property("boundary", "6 53", "EPSG:3857");
        let next = point_property("position", "7 54", "EPSG:4326");
        let members = parcel(&(first + &secondary)) + &parcel(&next);
        let layers = read("parcels.gml", doc(&members).as_bytes()).unwrap();
        let [(layer, report)] = layers.as_slice() else { panic!("expected one layer") };
        assert_eq!(layer.name, "parcels");
        assert_eq!(layer.features.len(), 2);
        assert_eq!(layer.features[1].geometry, Some(Geometry::Point(Coord::new(7.0, 54.0))));
        assert_eq!(report.messages.len(), 1);
        assert_eq!(report.messages[0].loss, Some(crate::loss::LossCode::DroppedValue));
        assert!(report.messages[0].contains("1 geometry property") && report.messages[0].ends_with("(boundary)"));
    }

    #[test]
    fn an_unknown_secondary_system_matches_its_own_primary_in_either_order() {
        let feature =
            |system, label, boundary| parcel(&(point_property("label", label, system) + &point_property("boundary", boundary, system)));
        let x = feature("X", "5 52", "6 53");
        let y = feature("Y", "7 54", "8 55");
        for (members, expected) in [(x.clone() + &y, [6.0, 8.0]), (y + &x, [8.0, 6.0])] {
            let layers = read("parcels.gml", doc(&members).as_bytes()).unwrap();
            let [(primary, report), (secondary, extra)] = layers.as_slice() else { panic!("expected two layers") };
            assert_eq!(primary.features.len(), 2);
            assert_eq!(secondary.features.len(), 2);
            for (row, x) in secondary.features.iter().zip(expected) {
                assert!(matches!(row.geometry, Some(Geometry::Point(coord)) if coord.x == x));
            }
            assert_eq!(report.messages.len(), 1);
            assert!(report.messages[0].contains("2 features declare an unknown coordinate system"));
            assert!(extra.messages.is_empty());
        }
    }

    /// A later feature's unknown declaration leaves the first feature's line intact.
    #[test]
    fn a_line_with_its_own_points_unknown_system_is_read_in_either_order() {
        let line =
            r#"<app:boundary><gml:LineString srsName="urn:x:a"><gml:posList>6 53 7 54</gml:posList></gml:LineString></app:boundary>"#;
        let a = parcel(&(point_property("label", "5 52", "urn:x:a") + line));
        let b = parcel(&point_property("label", "8 55", "urn:x:b"));
        for members in [a.clone() + &b, b + &a] {
            let layers = read("parcels.gml", doc(&members).as_bytes()).unwrap();
            let [(primary, report), (secondary, line_report)] = layers.as_slice() else { panic!("expected two layers") };
            assert_eq!(primary.features.len(), 2);
            assert_eq!(secondary.features.len(), 1);
            assert_eq!(secondary.features[0].geometry, Some(Geometry::Line(vec![vec![Coord::new(6.0, 53.0), Coord::new(7.0, 54.0)]])));
            assert_eq!(report.messages.len(), 1);
            assert!(report.messages[0].contains("2 features declare an unknown coordinate system"));
            assert!(line_report.messages.is_empty());
        }
    }

    /// A type can use its primary layer for an overflow first property, even when a
    /// later property on the same feature would also have used that layer.
    #[test]
    fn a_full_layer_cap_keeps_each_features_first_geometry() {
        let mut members = String::new();
        for i in 0..MAX_LAYERS - 1 {
            members.push_str(&format!("<wfs:member><app:T{i}>{}</app:T{i}></wfs:member>", point_property("label", "5 52", "")));
        }
        let label = point_property("label", "5 52", "");
        let boundary = point_property("boundary", "6 53", "");
        let other = point_property("other", "7 54", "unknown:42");
        members += &parcel(&(label.clone() + &boundary));
        members += &parcel(&(other + &label));
        members += &parcel(&boundary);
        let layers = read("parcels.gml", doc(&members).as_bytes()).unwrap();
        assert_eq!(layers.len(), MAX_LAYERS);
        let (layer, report) = layers.last().unwrap();
        assert_eq!(layer.name, "parcels Parcel");
        assert_eq!(layer.features.len(), 3);
        for (row, x) in layer.features.iter().zip([5.0, 7.0, 6.0]) {
            assert!(matches!(row.geometry, Some(Geometry::Point(coord)) if coord.x == x));
        }
        assert_eq!(report.messages.len(), 1);
        assert_eq!(report.messages[0].loss, Some(crate::loss::LossCode::DroppedOverLimit));
        assert_eq!(report.messages[0].as_str(), "parcels Parcel: 2 geometry properties not read past the 64-layer limit (boundary, label)");
        assert!(layers[0].1.messages[0].contains("1 feature declares an unknown coordinate system (unknown:42)"));
    }

    #[test]
    fn split_names_leave_case_distinct_unsplit_types_alone_and_name_repeated_losses() {
        let shape = point_property("label", "5 52", "");
        let another = point_property("boundary", "6 53", "");
        let members = format!(
            "<wfs:member><app:road>{shape}</app:road></wfs:member><wfs:member><app:Road>{shape}</app:Road></wfs:member>{}",
            parcel(&(shape.clone() + &another + "<app:code>1</app:code><app:code>2</app:code>"))
        );
        let layers = read("map.gml", doc(&members).as_bytes()).unwrap();
        assert_eq!(
            layers.iter().map(|(ds, _)| ds.name.as_str()).collect::<Vec<_>>(),
            ["map road", "map Road", "map Parcel label", "map Parcel boundary"]
        );
        assert_eq!(layers[2].1.messages.len(), 1);
        assert_eq!(
            layers[2].1.messages[0].as_str(),
            "map Parcel label: 1 value of repeated properties not read, only the last is kept (code)"
        );
    }

    fn said(layer: &(Dataset, ReadReport), what: &str) -> bool {
        layer.1.messages.iter().any(|m| m.contains(what))
    }

    /// #1620: a member holding one part read and one not says the second; a whole one says nothing.
    #[test]
    fn a_member_partly_read_says_its_lost_part() {
        let patch = |pos: &str| {
            format!(
                "<gml:PolygonPatch><gml:exterior><gml:LinearRing><gml:posList>{pos}</gml:posList></gml:LinearRing></gml:exterior></gml:PolygonPatch>"
            )
        };
        let member = |second: &str| {
            doc(&format!(
                "<wfs:member><app:p><app:g><gml:MultiSurface><gml:surfaceMember><gml:Surface><gml:patches>{}{}</gml:patches></gml:Surface></gml:surfaceMember></gml:MultiSurface></app:g></app:p></wfs:member>",
                patch("10 48 11 48 11 49 10 48"),
                patch(second)
            ))
        };
        let lossy = read("m.gml", member("x y z").as_bytes()).unwrap();
        assert!(
            said(&lossy[0], "m: 1 part of multi-geometries not read (a reference, too short, invalid coordinates"),
            "{:?}",
            lossy[0].1.messages
        );
        assert!(lossy[0].0.features[0].geometry.is_some());
        let clean = read("m.gml", member("10 48 12 48 12 49 10 48").as_bytes()).unwrap();
        assert!(!said(&clean[0], "multi-geometries"), "{:?}", clean[0].1.messages);
        assert!(matches!(&clean[0].0.features[0].geometry, Some(Geometry::Polygon(p)) if p.len() == 2));
        // A triangle beside a patch read, and a reference nested in a composite beside a polygon
        // read: each is a part not read.
        let tri = "<gml:Triangle><gml:exterior><gml:LinearRing><gml:posList>10 48 11 48 11 49 10 48</gml:posList></gml:LinearRing></gml:exterior></gml:Triangle>";
        let gml = doc(&format!(
            "<wfs:member><app:p><app:g><gml:MultiSurface><gml:surfaceMember><gml:Surface><gml:patches>{}{tri}</gml:patches></gml:Surface></gml:surfaceMember></gml:MultiSurface></app:g></app:p></wfs:member>",
            patch("10 48 11 48 11 49 10 48")
        ));
        let layers = read("m.gml", gml.as_bytes()).unwrap();
        assert!(said(&layers[0], "m: 1 part of multi-geometries not read"), "{:?}", layers[0].1.messages);
        let gml = doc(
            "<wfs:member><app:p><app:g><gml:MultiSurface><gml:surfaceMember><gml:CompositeSurface><gml:surfaceMember><gml:Polygon><gml:exterior><gml:LinearRing><gml:posList>10 48 11 48 11 49 10 48</gml:posList></gml:LinearRing></gml:exterior></gml:Polygon></gml:surfaceMember><gml:surfaceMember xlink:href=\"#s\" xmlns:xlink=\"http://www.w3.org/1999/xlink\"/></gml:CompositeSurface></gml:surfaceMember></gml:MultiSurface></app:g></app:p></wfs:member>",
        );
        let layers = read("m.gml", gml.as_bytes()).unwrap();
        assert!(layers[0].0.features[0].geometry.is_some());
        assert!(said(&layers[0], "m: 1 part of multi-geometries not read"), "{:?}", layers[0].1.messages);
    }

    /// A plain surface's triangle or rectangle beside a patch read is said as left out; two
    /// patches read say nothing.
    #[test]
    fn a_surface_says_its_unread_patches() {
        let ring = "<gml:exterior><gml:LinearRing><gml:posList>10 48 11 48 11 49 10 48</gml:posList></gml:LinearRing></gml:exterior>";
        let surface = |second: &str| {
            doc(&format!(
                "<wfs:member><app:p><app:g><gml:Surface><gml:patches><gml:PolygonPatch>{ring}</gml:PolygonPatch><gml:{second}>{ring}</gml:{second}></gml:patches></gml:Surface></app:g></app:p></wfs:member>"
            ))
        };
        for kind in ["Triangle", "Rectangle"] {
            let layers = read("s.gml", surface(kind).as_bytes()).unwrap();
            assert!(layers[0].0.features[0].geometry.is_some());
            assert!(said(&layers[0], "s: 1 ring or surface patch of a geometry was left out"), "{kind}: {:?}", layers[0].1.messages);
            assert!(said(&layers[0], "or of a kind not read"), "{:?}", layers[0].1.messages);
        }
        let layers = read("s.gml", surface("Cylinder").as_bytes()).unwrap();
        assert!(said(&layers[0], "s: 1 ring or surface patch of a geometry was left out"), "{:?}", layers[0].1.messages);
        let clean = read("s.gml", surface("PolygonPatch").as_bytes()).unwrap();
        assert!(!said(&clean[0], "surface patch"), "{:?}", clean[0].1.messages);
    }

    /// Unread shapes nested beside a part read are said: an arc in a composite curve, a surface
    /// that is only a reference; a curve's own arc segment is not a part lost (the curve keeps its
    /// control points, a separate approximation).
    #[test]
    fn nested_unread_shapes_are_said() {
        let line = "<gml:LineString><gml:posList>10 48 11 48</gml:posList></gml:LineString>";
        let arc = "<gml:Arc><gml:posList>10 48 10.5 48.5 11 48</gml:posList></gml:Arc>";
        let multi = |inner: &str| doc(&format!("<wfs:member><app:p><app:g>{inner}</app:g></app:p></wfs:member>"));
        let gml = multi(&format!(
            "<gml:MultiCurve><gml:curveMember><gml:CompositeCurve><gml:curveMember>{arc}</gml:curveMember><gml:curveMember>{line}</gml:curveMember></gml:CompositeCurve></gml:curveMember></gml:MultiCurve>"
        ));
        let layers = read("n.gml", gml.as_bytes()).unwrap();
        assert!(layers[0].0.features[0].geometry.is_some());
        assert!(said(&layers[0], "n: 1 part of multi-geometries not read"), "{:?}", layers[0].1.messages);
        let poly = "<gml:Polygon><gml:exterior><gml:LinearRing><gml:posList>10 48 11 48 11 49 10 48</gml:posList></gml:LinearRing></gml:exterior></gml:Polygon>";
        let gml = multi(&format!(
            "<gml:MultiSurface><gml:surfaceMember><gml:CompositeSurface><gml:surfaceMember>{poly}</gml:surfaceMember><gml:surfaceMembers><gml:Surface xlink:href=\"#s\" xmlns:xlink=\"http://www.w3.org/1999/xlink\"/></gml:surfaceMembers></gml:CompositeSurface></gml:surfaceMember></gml:MultiSurface>"
        ));
        let layers = read("n.gml", gml.as_bytes()).unwrap();
        assert!(said(&layers[0], "n: 1 part of multi-geometries not read"), "{:?}", layers[0].1.messages);
        let gml = multi(&format!(
            "<gml:MultiCurve><gml:curveMember><gml:Curve><gml:segments>{arc}</gml:segments></gml:Curve></gml:curveMember><gml:curveMember>{line}</gml:curveMember></gml:MultiCurve>"
        ));
        let layers = read("n.gml", gml.as_bytes()).unwrap();
        assert!(!said(&layers[0], "multi-geometries"), "{:?}", layers[0].1.messages);
    }

    /// #1700: a curve segment that isn't a line string segment is read as its control points, and
    /// said per feature type; a curve of line string segments says nothing.
    #[test]
    fn approximated_curve_segments_are_said_on_their_own_feature_type() {
        let arc = "<gml:Arc><gml:posList>10 48 10.5 48.5 11 48</gml:posList></gml:Arc>";
        let seg = "<gml:LineStringSegment><gml:posList>10 48 11 49</gml:posList></gml:LineStringSegment>";
        let curve = |s: &str| format!("<gml:Curve><gml:segments>{s}</gml:segments></gml:Curve>");
        let member = |kind: &str, g: &str| format!("<wfs:member><app:{kind}><app:g>{g}</app:g></app:{kind}></wfs:member>");
        let gml = doc(&format!(
            "{}{}{}{}",
            member("roads", &curve(&format!("{seg}{arc}"))),
            member("roads", &curve(&format!("{arc}<gml:Circle><gml:posList>1 1 2 2 3 1</gml:posList></gml:Circle>"))),
            member("roads", &curve(seg)),
            member("rails", &curve(seg)),
        ));
        let layers = read("a.gml", gml.as_bytes()).unwrap();
        assert!(layers[0].0.features.iter().all(|f| f.geometry.is_some()));
        assert!(
            said(&layers[0], "a roads: 2 features had curve segments approximated by their control points (Arc, Circle)"),
            "{:?}",
            layers[0].1.messages
        );
        assert!(!said(&layers[1], "approximated"), "{:?}", layers[1].1.messages);
        assert!(!said(&layers[0], "centre point") && !said(&layers[1], "centre point"), "{:?}", layers[0].1.messages);
        // A segment given by a centre point gets that centre as a vertex, which is said for what it is.
        let centred =
            "<gml:ArcByCenterPoint numArc=\"1\"><gml:pos>10.5 48.5</gml:pos><gml:radius uom=\"m\">5</gml:radius></gml:ArcByCenterPoint>";
        let gml = doc(&format!("{}{}", member("c", &curve(&format!("{seg}{centred}"))), member("c", &curve(seg))));
        let layers = read("a.gml", gml.as_bytes()).unwrap();
        assert!(layers[0].0.features.iter().all(|f| f.geometry.is_some()));
        assert!(said(&layers[0], "a: 1 feature had curve segments given by a centre point"), "{:?}", layers[0].1.messages);
        assert!(said(&layers[0], "the centre was read as a vertex"), "{:?}", layers[0].1.messages);
        assert!(!said(&layers[0], "approximated"), "{:?}", layers[0].1.messages);
        // A circle by centre point with one position makes no line: the feature isn't read, and the
        // approximation isn't said a second time.
        let gml = doc(&member(
            "c",
            &curve("<gml:CircleByCenterPoint><gml:pos>10 48</gml:pos><gml:radius uom=\"m\">5</gml:radius></gml:CircleByCenterPoint>"),
        ));
        let layers = read("a.gml", gml.as_bytes()).unwrap();
        assert_eq!(layers[0].1.skipped, 1, "{:?}", layers[0].1.messages);
        assert!(!said(&layers[0], "approximated"), "{:?}", layers[0].1.messages);
        // In a multi-curve the same part is lost (said as such), not approximated.
        let line = "<gml:LineString><gml:posList>10 48 11 48</gml:posList></gml:LineString>";
        let gml = doc(&member(
            "m",
            &format!(
                "<gml:MultiCurve><gml:curveMember>{}</gml:curveMember><gml:curveMember>{line}</gml:curveMember></gml:MultiCurve>",
                curve("<gml:CircleByCenterPoint><gml:pos>10 48</gml:pos></gml:CircleByCenterPoint>")
            ),
        ));
        let layers = read("a.gml", gml.as_bytes()).unwrap();
        assert!(said(&layers[0], "a: 1 part of multi-geometries not read"), "{:?}", layers[0].1.messages);
        assert!(!said(&layers[0], "approximated"), "{:?}", layers[0].1.messages);
    }

    /// #1700: the curves of a ring are approximated only when the ring is kept.
    #[test]
    fn curves_of_rings_are_said_only_when_the_ring_is_kept() {
        let ring = |pos: &str| {
            format!(
                "<gml:Ring><gml:curveMember><gml:Curve><gml:segments><gml:Arc><gml:posList>{pos}</gml:posList></gml:Arc></gml:segments></gml:Curve></gml:curveMember></gml:Ring>"
            )
        };
        let good = ring("10 48 10.5 47.5 11 48 11 49 10 48");
        let member = |g: &str| doc(&format!("<wfs:member><app:p><app:g>{g}</app:g></app:p></wfs:member>"));
        for (open, close) in
            [("Polygon", "Polygon"), ("Surface><gml:patches><gml:PolygonPatch", "PolygonPatch></gml:patches></gml:Surface")]
        {
            let gml = member(&format!("<gml:{open}><gml:exterior>{good}</gml:exterior></gml:{close}>"));
            let layers = read("a.gml", gml.as_bytes()).unwrap();
            assert!(layers[0].0.features[0].geometry.is_some(), "{:?}", layers[0].1.messages);
            assert!(said(&layers[0], "approximated by their control points (Arc)"), "{:?}", layers[0].1.messages);
        }
        // An interior ring too short to keep is left out, so its arc is not approximated (the exterior
        // has no curve).
        let gml = member(&format!(
            "<gml:Polygon><gml:exterior><gml:LinearRing><gml:posList>10 48 11 48 11 49 10 48</gml:posList></gml:LinearRing></gml:exterior><gml:interior>{}</gml:interior></gml:Polygon>",
            ring("10 48 11 48 10 48")
        ));
        let layers = read("a.gml", gml.as_bytes()).unwrap();
        assert!(layers[0].0.features[0].geometry.is_some(), "{:?}", layers[0].1.messages);
        assert!(said(&layers[0], "1 ring or surface patch of a geometry was left out"), "{:?}", layers[0].1.messages);
        assert!(!said(&layers[0], "approximated"), "{:?}", layers[0].1.messages);
        // Only the first exterior ring is kept, so an arc in the second is not approximated.
        let plain = "<gml:LinearRing><gml:posList>10 48 11 48 11 49 10 48</gml:posList></gml:LinearRing>";
        let gml = member(&format!("<gml:Polygon><gml:exterior>{plain}</gml:exterior><gml:exterior>{good}</gml:exterior></gml:Polygon>"));
        let layers = read("a.gml", gml.as_bytes()).unwrap();
        assert!(layers[0].0.features[0].geometry.is_some(), "{:?}", layers[0].1.messages);
        assert!(said(&layers[0], "1 ring or surface patch of a geometry was left out"), "{:?}", layers[0].1.messages);
        assert!(!said(&layers[0], "approximated"), "{:?}", layers[0].1.messages);
        // A polygon with no exterior ring is left out whole, with the arc of its interior.
        let gml = member(&format!(
            "<gml:MultiSurface><gml:surfaceMember><gml:Polygon><gml:interior>{good}</gml:interior></gml:Polygon></gml:surfaceMember><gml:surfaceMember><gml:Polygon><gml:exterior>{plain}</gml:exterior></gml:Polygon></gml:surfaceMember></gml:MultiSurface>"
        ));
        let layers = read("a.gml", gml.as_bytes()).unwrap();
        assert!(layers[0].0.features[0].geometry.is_some(), "{:?}", layers[0].1.messages);
        assert_eq!(layers[0].1.messages.len(), 1, "{:?}", layers[0].1.messages);
        assert!(said(&layers[0], "1 part of multi-geometries not read"), "{:?}", layers[0].1.messages);
    }

    /// A GML 2 feature whose only shape is a GeometryCollection had geometry that couldn't be read.
    #[test]
    fn a_gml2_geometry_collection_is_a_shape_not_read() {
        let gml = r#"<wfs:FeatureCollection xmlns:wfs="http://www.opengis.net/wfs" xmlns:gml="http://www.opengis.net/gml" xmlns:app="http://example.com/app"><gml:featureMember><app:n><app:g><gml:GeometryCollection><gml:geometryMember><gml:Point><gml:coordinates>10,48</gml:coordinates></gml:Point></gml:geometryMember></gml:GeometryCollection></app:g></app:n></gml:featureMember></wfs:FeatureCollection>"#;
        let layers = read("c.gml", gml.as_bytes()).unwrap();
        assert_eq!(layers[0].1.skipped, 1, "{:?}", layers[0].1.messages);
    }

    /// #1620: an interior ring left out is said (already so since #1612).
    #[test]
    fn an_unreadable_interior_ring_is_said() {
        let poly = |hole: &str| {
            doc(&format!(
                "<wfs:member><app:p><app:g><gml:Polygon><gml:exterior><gml:LinearRing><gml:posList>10 48 11 48 11 49 10 48</gml:posList></gml:LinearRing></gml:exterior><gml:interior><gml:LinearRing><gml:posList>{hole}</gml:posList></gml:LinearRing></gml:interior></gml:Polygon></app:g></app:p></wfs:member>"
            ))
        };
        let lossy = read("i.gml", poly("x y").as_bytes()).unwrap();
        assert!(said(&lossy[0], ": 1 ring or surface patch of a geometry was left out"), "{:?}", lossy[0].1.messages);
        let clean = read("i.gml", poly("10.2 48.1 10.8 48.1 10.8 48.3 10.2 48.1").as_bytes()).unwrap();
        assert!(!said(&clean[0], "ring"), "{:?}", clean[0].1.messages);
    }

    /// #1620: features without a readable shape are counted and said per feature type.
    #[test]
    fn unreadable_shapes_are_said_on_their_own_feature_type() {
        let two = |second: &str| {
            doc(&format!(
                "<wfs:member><app:roads><app:g><gml:Point><gml:pos>10 48</gml:pos></gml:Point></app:g></app:roads></wfs:member><wfs:member><app:parks><app:g>{second}</app:g></app:parks></wfs:member>"
            ))
        };
        let lossy = read("t.gml", two("<gml:Solid/>").as_bytes()).unwrap();
        assert_eq!((lossy[0].1.skipped, lossy[1].1.skipped), (0, 1));
        assert!(!said(&lossy[0], "couldn't be read") && said(&lossy[1], "t parks: 1 feature had geometry that couldn't be read"));
        let clean = read("t.gml", two("<gml:Point><gml:pos>10 49</gml:pos></gml:Point>").as_bytes()).unwrap();
        assert!(clean.iter().all(|l| l.1.skipped == 0 && !said(l, "couldn't be read")));
        // The feature is kept, without its geometry.
        assert_eq!(lossy[1].0.features.len(), 1);
        let note = lossy[1].1.messages.iter().find(|m| m.contains("couldn't be read")).unwrap();
        assert_eq!(note.loss, Some(crate::loss::LossCode::DroppedGeometry));
    }

    /// A system RustGIS doesn't know is said, as assumed, only for a geometry read in it: one that
    /// names it and can't be read places nothing there.
    #[test]
    fn an_unknown_system_is_said_only_for_a_geometry_read_in_it() {
        let member = |g: &str| doc(&format!("<wfs:member><app:roads><app:g>{g}</app:g></app:roads></wfs:member>"));
        let unknown = |layers: &[(Dataset, ReadReport)]| {
            layers
                .iter()
                .flat_map(|l| l.1.messages.iter())
                .filter(|m| m.contains("unknown coordinate system"))
                .map(|m| m.loss)
                .collect::<Vec<_>>()
        };
        let read_in_it =
            read("t.gml", member(r#"<gml:Point srsName="urn:x-unknown:99"><gml:pos>10 48</gml:pos></gml:Point>"#).as_bytes()).unwrap();
        assert_eq!(unknown(&read_in_it), [Some(crate::loss::LossCode::AssumedCrs)]);
        let failed =
            read("t.gml", member(r#"<gml:Point srsName="urn:x-unknown:99"><gml:pos>bad</gml:pos></gml:Point>"#).as_bytes()).unwrap();
        assert!(unknown(&failed).is_empty(), "{:?}", failed[0].1.messages);
    }

    /// #1620: unread property names come in document order, and a `gml:description` value is no shape.
    #[test]
    fn unread_names_follow_the_document_and_a_description_is_no_shape() {
        let gml = doc(
            "<wfs:member><app:n><app:g><gml:Point><gml:pos>10 48</gml:pos></gml:Point></app:g><app:z><gml:Solid/></app:z><app:b><app:x>1</app:x></app:b><app:a><gml:Definition gml:id=\"d\"/></app:a></app:n></wfs:member>",
        );
        let layers = read("o.gml", gml.as_bytes()).unwrap();
        assert!(said(&layers[0], "further shapes (z, b, a)"), "{:?}", layers[0].1.messages);
        // A grid (gml:AbstractImplicitGeometry) is a shape not read, the feature's only one here.
        let gml = doc("<wfs:member><app:n><app:cover><gml:RectifiedGrid gml:id=\"g\" dimension=\"2\"/></app:cover></app:n></wfs:member>");
        let layers = read("g.gml", gml.as_bytes()).unwrap();
        assert_eq!(layers[0].1.skipped, 1, "{:?}", layers[0].1.messages);
        let gml = doc("<wfs:member><app:n><app:note><gml:description>x</gml:description></app:note></app:n></wfs:member>");
        let layers = read("d.gml", gml.as_bytes()).unwrap();
        assert_eq!(layers[0].1.skipped, 0, "{:?}", layers[0].1.messages);
        assert!(said(&layers[0], "d: 1 property not read"), "{:?}", layers[0].1.messages);
    }

    /// #1620: a repeated property keeps its last value and says the rest; so does one past 500 names.
    #[test]
    fn repeated_and_capped_properties_are_said() {
        let feature = |props: &str| doc(&format!("<wfs:member><app:n>{props}</app:n></wfs:member>"));
        let layers = read("r.gml", feature("<app:alias>A</app:alias><app:alias>B</app:alias><app:alias>C</app:alias>").as_bytes()).unwrap();
        assert_eq!(layers[0].0.value(0, 0), &Value::Text("C".into()));
        assert!(
            said(&layers[0], "r: 2 values of repeated properties not read, only the last is kept (alias)"),
            "{:?}",
            layers[0].1.messages
        );
        let layers = read("r.gml", feature("<app:alias>A</app:alias><app:other>B</app:other>").as_bytes()).unwrap();
        assert!(!said(&layers[0], "repeated") && !said(&layers[0], "past the first"), "{:?}", layers[0].1.messages);

        let many = |n: usize| (0..n).map(|i| format!("<app:p{i}>v</app:p{i}>")).collect::<String>();
        let layers = read("c.gml", feature(&many(501)).as_bytes()).unwrap();
        assert_eq!(layers[0].0.fields.len(), MAX_COLUMNS);
        assert!(said(&layers[0], "c: 1 value of properties past the first 500 names not read (p500)"), "{:?}", layers[0].1.messages);
        let layers = read("c.gml", feature(&many(500)).as_bytes()).unwrap();
        assert!(!said(&layers[0], "past the first"), "{:?}", layers[0].1.messages);
    }

    #[test]
    fn junk_is_refused() {
        assert!(read("x.gml", b"<a/>").is_err());
        assert!(read("x.gml", b"\xff").is_err());
        for cut in (0..WFS.len()).step_by(53) {
            let _ = read("x.gml", WFS.as_bytes().get(..cut).unwrap_or_default());
        }
    }

    /// Read ahead, off the UI thread, the read stops when it is cancelled.
    #[test]
    fn a_cancelled_read_stops() {
        let probe = std::sync::Arc::new(crate::progress::tests::Counted::default());
        probe.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        let _g = crate::progress::install(Some(probe));
        assert!(matches!(read("a.gml", WFS.as_bytes()), Err(DataError::Cancelled)));
    }
}
