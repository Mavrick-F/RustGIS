//! Shapes and the geometry functions, on RustGIS's own geometry and overlay code and on `geo`.
//!
//! Planar functions work in the plane of a shape's own coordinates, as Arcade's do, and geodetic
//! ones on the WGS 84 ellipsoid. RustGIS keeps no Z or M values, so a shape has neither.

use crate::overlay::{self, Overlay};
use crate::raster::Crs;
use crate::{Geometry, Measure};
use geo::{Closest, LineString, MultiLineString, MultiPolygon, Polygon};
use rustgis_geom::{Coord, Extent};

/// Most corners a buffer is made of, and points a densified line has.
const MAX_CORNERS: usize = 1 << 18;

/// Largest coordinate and distance the overlay code is given: past any system of the Earth's, and
/// within what it can place on its grid.
const MAX_PLACE: f64 = 1e12;

/// A shape and what it is in.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Shape {
    pub geom: Geometry,
    /// The rectangle `Extent` gives, held as a polygon.
    pub extent: bool,
    /// The system of its coordinates, when it is known.
    pub crs: Option<Crs>,
}

impl Shape {
    /// What `TypeOf` calls it.
    pub fn type_name(&self) -> &'static str {
        match &self.geom {
            _ if self.extent => "Extent",
            Geometry::Point(_) => "Point",
            Geometry::MultiPoint(_) => "Multipoint",
            Geometry::Line(_) => "Polyline",
            Geometry::Polygon(_) => "Polygon",
        }
    }
}

/// Why a geometry function gives nothing.
type Res<T> = Result<T, String>;

pub(super) fn point(c: Coord, crs: Option<Crs>) -> Shape {
    Shape { geom: Geometry::Point(c), extent: false, crs }
}

/// The rectangle `e` as an extent.
pub(super) fn rectangle(e: &Extent, crs: Option<Crs>) -> Shape {
    let c = Coord::new;
    let ring = vec![c(e.min_x, e.min_y), c(e.min_x, e.max_y), c(e.max_x, e.max_y), c(e.max_x, e.min_y), c(e.min_x, e.min_y)];
    Shape { geom: Geometry::Polygon(vec![vec![ring]]), extent: true, crs }
}

/// The EPSG number of a system that has one.
pub(super) fn wkid(crs: Crs) -> Option<f64> {
    Some(crs.epsg()).filter(|c| *c != 0).map(f64::from)
}

fn ring_json(points: &[Coord]) -> String {
    let n = super::format::number;
    format!("[{}]", points.iter().map(|c| format!("[{},{}]", n(c.x), n(c.y))).collect::<Vec<_>>().join(","))
}

/// A shape as Esri JSON.
pub(super) fn json(g: &Geometry, crs: Option<Crs>) -> String {
    let n = super::format::number;
    let lists = |l: &mut dyn Iterator<Item = &Vec<Coord>>| l.map(|r| ring_json(r)).collect::<Vec<_>>().join(",");
    let body = match g {
        Geometry::Point(c) => format!("\"x\":{},\"y\":{}", n(c.x), n(c.y)),
        Geometry::MultiPoint(p) => format!("\"points\":{}", ring_json(p)),
        Geometry::Line(l) => format!("\"paths\":[{}]", lists(&mut l.iter())),
        Geometry::Polygon(p) => format!("\"rings\":[{}]", lists(&mut p.iter().flatten())),
    };
    let sr = crs.and_then(wkid).map_or(String::new(), |w| format!(",\"spatialReference\":{{\"wkid\":{}}}", n(w)));
    format!("{{{body}{sr}}}")
}

/// Metres in a unit of length Arcade names.
fn metres(unit: &str) -> Option<f64> {
    Some(match unit.trim().to_ascii_lowercase().trim_end_matches('s') {
        "meter" | "metre" | "9001" => 1.0,
        "feet" | "foot" | "9002" => rustgis_geom::METRES_PER_FOOT,
        "us-feet" | "us-foot" | "ussurvey-feet" | "us-survey-feet" | "us-survey-foot" | "9003" => 1200.0 / 3937.0,
        "kilometer" | "kilometre" | "9036" => 1000.0,
        "mile" | "9093" => rustgis_geom::METRES_PER_MILE,
        "nautical-mile" | "9030" => 1852.0,
        "yard" | "9096" => 0.9144,
        "inche" | "inch" => 0.0254,
        "decimeter" => 0.1,
        "centimeter" => 0.01,
        "millimeter" => 0.001,
        _ => return None,
    })
}

/// Square metres in a unit of area Arcade names.
fn square_metres(unit: &str) -> Option<f64> {
    let t = unit.trim().to_ascii_lowercase();
    Some(match t.trim_end_matches('s') {
        "acre" => rustgis_geom::SQUARE_METRES_PER_ACRE,
        "hectare" => 1e4,
        "are" => 100.0,
        other => metres(other.strip_prefix("square-").or(other.strip_prefix("square ")).or(other.strip_prefix("square_"))?)?.powi(2),
    })
}

/// What one unit of the plane of `crs` is in the unit named (1 without a name).
fn plane_unit(crs: Option<Crs>, unit: Option<&str>, square: bool) -> Res<f64> {
    let Some(unit) = unit else { return Ok(1.0) };
    let size = if square { square_metres(unit) } else { metres(unit) }.ok_or_else(|| format!("'{unit}' is not a unit Arcade has"))?;
    let Some(crs) = crs else { return Err("the shape has no spatial reference, so its units aren't known".into()) };
    if crs.is_geographic() {
        return Err("a planar measure of longitudes and latitudes has no length unit: use the geodetic function".into());
    }
    let m = crs.metres_per_unit();
    Ok(if square { m * m } else { m } / size)
}

/// The metres in one unit of a shape's plane, for the functions that give metres.
fn plane_metres(crs: Option<Crs>) -> Res<f64> {
    plane_unit(crs, Some("meters"), false)
}

fn lonlat(s: &Shape) -> Res<Geometry> {
    let crs = s.crs.ok_or("the shape has no spatial reference, so its place on the Earth isn't known")?;
    if crs == Crs::LonLat {
        return Ok(s.geom.clone());
    }
    crs.to(Crs::LonLat)?.whole_geometry(&s.geom).ok_or_else(|| "a place can't be given in longitude/latitude".into())
}

pub(super) fn area(s: &Shape, unit: Option<&str>) -> Res<f64> {
    Ok(s.geom.planar_measure(Measure::Area).unwrap_or(0.0) * plane_unit(s.crs, unit, true)?)
}

fn length_of(g: &Geometry) -> Option<f64> {
    g.planar_measure(Measure::Length).or_else(|| g.planar_measure(Measure::Perimeter))
}

pub(super) fn length(s: &Shape, unit: Option<&str>) -> Res<f64> {
    Ok(length_of(&s.geom).unwrap_or(0.0) * plane_unit(s.crs, unit, false)?)
}

pub(super) fn area_geodetic(s: &Shape, unit: Option<&str>) -> Res<f64> {
    let unit = unit.unwrap_or("square-meters");
    let size = square_metres(unit).ok_or_else(|| format!("'{unit}' is not a unit of area Arcade has"))?;
    let g = lonlat(s)?;
    if g.ambiguous_area_rings() > 0 {
        return Err(format!("the area is ambiguous: {}", crate::geometry::AMBIGUOUS_WHY));
    }
    Ok(g.wgs84_measure(Measure::Area).unwrap_or(0.0) / size)
}

pub(super) fn length_geodetic(s: &Shape, unit: Option<&str>) -> Res<f64> {
    let unit = unit.unwrap_or("meters");
    let size = metres(unit).ok_or_else(|| format!("'{unit}' is not a unit of length Arcade has"))?;
    let g = lonlat(s)?;
    Ok(g.wgs84_measure(Measure::Length).or_else(|| g.wgs84_measure(Measure::Perimeter)).unwrap_or(0.0) / size)
}

fn line(points: &[Coord]) -> LineString<f64> {
    points.iter().map(|c| (c.x, c.y)).collect()
}

pub(super) fn polygons(g: &Geometry) -> MultiPolygon<f64> {
    let Geometry::Polygon(parts) = g else { return MultiPolygon::new(Vec::new()) };
    MultiPolygon::new(
        parts
            .iter()
            .filter_map(|rings| {
                let (outer, holes) = rings.split_first()?;
                Some(Polygon::new(line(outer), holes.iter().map(|r| line(r)).collect()))
            })
            .collect(),
    )
}

fn lines(g: &Geometry) -> MultiLineString<f64> {
    let Geometry::Line(parts) = g else { return MultiLineString::new(Vec::new()) };
    MultiLineString::new(parts.iter().map(|p| line(p)).collect())
}

fn to_geo(g: &Geometry) -> geo::Geometry<f64> {
    match g {
        Geometry::Point(c) => geo::Geometry::Point((c.x, c.y).into()),
        Geometry::MultiPoint(p) => geo::Geometry::MultiPoint(p.iter().map(|c| geo::Point::new(c.x, c.y)).collect()),
        Geometry::Line(_) => geo::Geometry::MultiLineString(lines(g)),
        Geometry::Polygon(_) => geo::Geometry::MultiPolygon(polygons(g)),
    }
}

fn coords(l: &LineString<f64>) -> Vec<Coord> {
    l.0.iter().map(|c| Coord::new(c.x, c.y)).collect()
}

fn from_polygons(m: &MultiPolygon<f64>) -> Geometry {
    Geometry::Polygon(m.0.iter().map(|p| std::iter::once(p.exterior()).chain(p.interiors()).map(coords).collect()).collect())
}

fn from_lines(m: &MultiLineString<f64>) -> Geometry {
    Geometry::Line(m.0.iter().map(coords).collect())
}

/// A shape made from `s`, none when nothing is left of it.
fn made(s: &Shape, geom: Geometry) -> Option<Shape> {
    (geom.coord_count() > 0).then_some(Shape { geom, extent: false, crs: s.crs })
}

/// The system two shapes share, refused when they are in different ones or a coordinate isn't a
/// number, which the overlay and relate code can't take.
fn together(a: &Shape, b: &Shape) -> Res<Option<Crs>> {
    let mut fits = true;
    for g in [&a.geom, &b.geom] {
        g.for_each_coord(|c| fits &= c.x.abs() <= MAX_PLACE && c.y.abs() <= MAX_PLACE);
    }
    if !fits {
        return Err("a shape has a coordinate that is too large or isn't a number".into());
    }
    match (a.crs, b.crs) {
        (Some(x), Some(y)) if x != y => Err("the shapes are in different coordinate systems".into()),
        (x, y) => Ok(x.or(y)),
    }
}

/// The points of a point shape.
fn points(g: &Geometry) -> Option<Vec<Coord>> {
    match g {
        Geometry::Point(c) => Some(vec![*c]),
        Geometry::MultiPoint(p) => Some(p.clone()),
        _ => None,
    }
}

fn from_points(mut p: Vec<Coord>, single: bool) -> Geometry {
    match p.pop() {
        Some(c) if single && p.is_empty() => Geometry::Point(c),
        Some(c) => {
            p.push(c);
            Geometry::MultiPoint(p)
        }
        None => Geometry::MultiPoint(p),
    }
}

/// The parts of `a` inside the polygons of `b`, or outside them.
fn cut(a: &Shape, b: &Shape, outside: bool, name: &str) -> Res<Option<Shape>> {
    together(a, b)?;
    let Geometry::Polygon(rings) = &b.geom else {
        return Err(format!("{name} of these kinds of shapes isn't supported"));
    };
    let geom = match &a.geom {
        Geometry::Polygon(_) if outside => from_polygons(&polygons(&a.geom).difference(&polygons(&b.geom))),
        Geometry::Polygon(_) => from_polygons(&overlay::intersection_fine(&polygons(&a.geom), &polygons(&b.geom))),
        Geometry::Line(_) => from_lines(&overlay::clip_fine(&polygons(&b.geom), &lines(&a.geom), outside)),
        g => {
            let mut p = points(g).unwrap_or_default();
            p.retain(|c| rings.iter().any(|r| crate::geometry::polygon_contains(r, *c)) != outside);
            from_points(p, matches!(g, Geometry::Point(_)))
        }
    };
    Ok(made(a, geom))
}

pub(super) fn intersection(a: &Shape, b: &Shape) -> Res<Option<Shape>> {
    if matches!(a.geom, Geometry::Polygon(_)) && !matches!(b.geom, Geometry::Polygon(_)) {
        return cut(b, a, false, "Intersection");
    }
    cut(a, b, false, "Intersection")
}

pub(super) fn difference(a: &Shape, b: &Shape) -> Res<Option<Shape>> {
    cut(a, b, true, "Difference")
}

pub(super) fn symmetric_difference(a: &Shape, b: &Shape) -> Res<Option<Shape>> {
    match (cut(a, b, true, "SymmetricDifference")?, cut(b, a, true, "SymmetricDifference")?) {
        (Some(x), Some(y)) => union(&[&x, &y]),
        (x, y) => Ok(x.or(y)),
    }
}

pub(super) fn union(shapes: &[&Shape]) -> Res<Option<Shape>> {
    let Some((first, rest)) = shapes.split_first() else { return Ok(None) };
    for s in rest {
        together(first, s)?;
    }
    together(first, first)?;
    if rest.is_empty() {
        return Ok(Some((*first).clone()));
    }
    if shapes.iter().all(|s| matches!(s.geom, Geometry::Polygon(_))) {
        let all: Vec<Polygon<f64>> = shapes.iter().flat_map(|s| polygons(&s.geom).0).collect();
        return Ok(made(first, from_polygons(&overlay::union_all_fine(&all))));
    }
    let mut out: Vec<Coord> = Vec::new();
    for s in shapes {
        let Some(p) = points(&s.geom) else { return Err("Union of these kinds of shapes isn't supported".into()) };
        for c in p {
            if !out.contains(&c) {
                out.push(c);
            }
        }
    }
    Ok(made(first, Geometry::MultiPoint(out)))
}

pub(super) fn relate(a: &Shape, b: &Shape) -> Res<geo::relate::IntersectionMatrix> {
    use geo::Relate;
    together(a, b)?;
    Ok(to_geo(&a.geom).relate(&to_geo(&b.geom)))
}

pub(super) fn centroid(s: &Shape) -> Option<Shape> {
    use geo::Centroid;
    let c = if s.extent {
        let c = s.geom.extent().center();
        geo::Point::new(c.x, c.y)
    } else {
        to_geo(&s.geom).centroid()?
    };
    Some(point(Coord::new(c.x(), c.y()), s.crs))
}

pub(super) fn convex_hull(s: &Shape) -> Res<Option<Shape>> {
    use geo::ConvexHull;
    together(s, s)?;
    Ok(made(s, from_polygons(&MultiPolygon::new(vec![to_geo(&s.geom).convex_hull()]))))
}

pub(super) fn distance(a: &Shape, b: &Shape, unit: Option<&str>) -> Res<Option<f64>> {
    use geo::{Distance, Euclidean};
    let crs = together(a, b)?;
    let d: f64 = Euclidean.distance(&to_geo(&a.geom), &to_geo(&b.geom));
    Ok(Some(d * plane_unit(crs, unit, false)?).filter(|d| d.is_finite()))
}

pub(super) fn distance_geodetic(a: &Shape, b: &Shape, unit: Option<&str>) -> Res<f64> {
    let unit = unit.unwrap_or("meters");
    let size = metres(unit).ok_or_else(|| format!("'{unit}' is not a unit of length Arcade has"))?;
    let (Geometry::Point(p), Geometry::Point(q)) = (lonlat(a)?, lonlat(b)?) else {
        return Err("DistanceGeodetic is supported between points only".into());
    };
    Ok(rustgis_geom::wgs84_distance_m(p, q) / size)
}

/// The angle in degrees of the line from `a` to `b`, counterclockwise from the east; or at `b`,
/// from `a` round to `c`.
pub(super) fn angle(a: Coord, b: Coord, c: Option<Coord>) -> f64 {
    let of = |p: Coord, q: Coord| (q.y - p.y).atan2(q.x - p.x).to_degrees();
    match c {
        None => of(a, b).rem_euclid(360.0),
        Some(c) => (of(b, c) - of(b, a)).rem_euclid(360.0),
    }
}

/// As [`angle`], clockwise from the north.
pub(super) fn bearing(a: Coord, b: Coord, c: Option<Coord>) -> f64 {
    match c {
        None => (90.0 - angle(a, b, None)).rem_euclid(360.0),
        Some(_) => (360.0 - angle(a, b, c)).rem_euclid(360.0),
    }
}

/// A circle of 96 sides, as the round corners of a buffer are.
fn circle(c: Coord, r: f64) -> Polygon<f64> {
    const SIDES: u32 = 96;
    let at = |i: u32| {
        let t = f64::from(i) * std::f64::consts::TAU / f64::from(SIDES);
        (c.x + r * t.cos(), c.y + r * t.sin())
    };
    Polygon::new((0..SIDES).map(at).collect(), Vec::new())
}

/// The shape grown by a distance all round, or a polygon shrunk by a negative one.
pub(super) fn buffer(s: &Shape, by: f64, unit: Option<&str>) -> Res<Option<Shape>> {
    together(s, s)?;
    let by = by / plane_unit(s.crs, unit, false)?;
    if by.is_nan() || by.abs() > MAX_PLACE {
        return Err("the distance of a buffer is too large or isn't a number".into());
    }
    if by == 0.0 && matches!(s.geom, Geometry::Polygon(_)) {
        return Ok(Some(s.clone()));
    }
    if s.geom.coord_count() > MAX_CORNERS / 96 && !matches!(s.geom, Geometry::Polygon(_)) || s.geom.coord_count() > MAX_CORNERS {
        return Err("the shape has too many corners to buffer".into());
    }
    let geom = match &s.geom {
        Geometry::Polygon(parts) => {
            // Outer rings one way round and holes the other, as the offset takes them.
            let mut rings: Vec<Vec<(f64, f64)>> = Vec::new();
            for part in parts {
                for (i, r) in part.iter().enumerate() {
                    let mut r: Vec<(f64, f64)> = r.iter().map(|c| (c.x, c.y)).collect();
                    if r.len() > 1 && r.first() == r.last() {
                        r.pop();
                    }
                    if (signed(&r) > 0.0) != (i == 0) {
                        r.reverse();
                    }
                    rings.push(r);
                }
            }
            grouped(overlay::offset_rings(&rings, by, by.abs() * 5e-4))
        }
        _ if by <= 0.0 => return Ok(None),
        Geometry::Line(parts) => {
            let mut pieces: Vec<Polygon<f64>> = parts.iter().flatten().map(|c| circle(*c, by)).collect();
            for w in parts.iter().flat_map(|p| p.windows(2)) {
                let [a, b] = w else { continue };
                let (dx, dy) = (b.x - a.x, b.y - a.y);
                let len = dx.hypot(dy);
                if len > 0.0 {
                    let (nx, ny) = (-dy / len * by, dx / len * by);
                    pieces.push(Polygon::new(
                        vec![(a.x + nx, a.y + ny), (a.x - nx, a.y - ny), (b.x - nx, b.y - ny), (b.x + nx, b.y + ny)].into(),
                        Vec::new(),
                    ));
                }
            }
            from_polygons(&overlay::union_all_fine(&pieces))
        }
        g => {
            let pieces: Vec<Polygon<f64>> = points(g).unwrap_or_default().into_iter().map(|c| circle(c, by)).collect();
            from_polygons(&overlay::union_all_fine(&pieces))
        }
    };
    Ok(made(s, geom))
}

/// Twice the signed area of a ring: positive when counterclockwise.
fn signed(r: &[(f64, f64)]) -> f64 {
    let o = r.first().copied().unwrap_or_default();
    r.iter().zip(r.iter().cycle().skip(1)).map(|(a, b)| (a.0 - o.0) * (b.1 - o.1) - (b.0 - o.0) * (a.1 - o.1)).sum()
}

/// Rings sorted into polygons: each hole (clockwise) with the smallest outer ring around it.
fn grouped(rings: Vec<Vec<(f64, f64)>>) -> Geometry {
    let to = |mut r: Vec<(f64, f64)>| -> Vec<Coord> {
        if let Some(f) = r.first().copied() {
            r.push(f);
        }
        r.into_iter().map(|(x, y)| Coord::new(x, y)).collect()
    };
    let (outer, holes): (Vec<_>, Vec<_>) = rings.into_iter().filter(|r| r.len() > 2).partition(|r| signed(r) > 0.0);
    let sizes: Vec<f64> = outer.iter().map(|r| signed(r)).collect();
    let mut parts: Vec<Vec<Vec<Coord>>> = outer.into_iter().map(|r| vec![to(r)]).collect();
    for hole in holes {
        let hole = to(hole);
        let Some(at) = hole.first().copied() else { continue };
        let around = parts
            .iter()
            .zip(&sizes)
            .enumerate()
            .filter(|(_, (p, _))| p.first().is_some_and(|r| crate::geometry::ring_contains(r, at)))
            .min_by(|a, b| a.1.1.total_cmp(b.1.1))
            .map(|(i, _)| i);
        if let Some(p) = around.and_then(|i| parts.get_mut(i)) {
            p.push(hole);
        }
    }
    Geometry::Polygon(parts)
}

/// `f` over every path and ring.
fn each_path(g: &Geometry, mut f: impl FnMut(&[Coord], bool) -> Vec<Coord>) -> Geometry {
    match g {
        Geometry::Line(parts) => Geometry::Line(parts.iter().map(|p| f(p, false)).collect()),
        Geometry::Polygon(parts) => Geometry::Polygon(parts.iter().map(|rings| rings.iter().map(|r| f(r, true)).collect()).collect()),
        g => g.clone(),
    }
}

/// Corners added so that no stretch is longer than `most`.
pub(super) fn densify(s: &Shape, most: f64, unit: Option<&str>) -> Res<Shape> {
    let most = most / plane_unit(s.crs, unit, false)?;
    if !(most.is_finite() && most > 0.0) || !s.geom.is_finite() {
        return Err("the longest stretch must be a number above zero".into());
    }
    if length_of(&s.geom).unwrap_or(0.0) / most > MAX_CORNERS as f64 {
        return Err("the densified shape would have too many corners".into());
    }
    let geom = each_path(&s.geom, |p, _| {
        let mut out: Vec<Coord> = p.first().copied().into_iter().collect();
        for w in p.windows(2) {
            let [a, b] = w else { continue };
            let n = ((b.x - a.x).hypot(b.y - a.y) / most).ceil().clamp(1.0, MAX_CORNERS as f64) as u32;
            for i in 1..n {
                let t = f64::from(i) / f64::from(n);
                out.push(Coord::new(a.x + (b.x - a.x) * t, a.y + (b.y - a.y) * t));
            }
            out.push(*b);
        }
        out
    });
    Ok(Shape { geom, ..s.clone() })
}

/// Fewer corners, within `tolerance` of the shape.
pub(super) fn generalize(s: &Shape, tolerance: f64, unit: Option<&str>) -> Res<Shape> {
    use geo::Simplify;
    let tolerance = tolerance / plane_unit(s.crs, unit, false)?;
    if !(tolerance.is_finite() && tolerance >= 0.0) || !s.geom.is_finite() {
        return Err("the tolerance must be a number, zero or above".into());
    }
    if s.geom.coord_count() > MAX_CORNERS / 16 {
        return Err("the shape has too many corners to generalize".into());
    }
    let geom = each_path(&s.geom, |p, ring| {
        let kept = coords(&line(p).simplify(tolerance));
        if ring && kept.len() < 4 { p.to_vec() } else { kept }
    });
    Ok(Shape { geom, extent: false, crs: s.crs })
}

pub(super) fn rotate(s: &Shape, degrees: f64, about: Coord) -> Shape {
    let (sin, cos) = degrees.to_radians().sin_cos();
    let turn = |c: Coord| {
        let (x, y) = (c.x - about.x, c.y - about.y);
        Coord::new(about.x + x * cos - y * sin, about.y + x * sin + y * cos)
    };
    Shape { geom: s.geom.map_coords(&turn), extent: false, crs: s.crs }
}

/// The place of the shape nearest to `to`, and how far it is in metres.
pub(super) fn nearest(s: &Shape, to: &Shape) -> Res<Option<(Coord, f64)>> {
    use geo::ClosestPoint;
    let crs = together(s, to)?;
    let Geometry::Point(p) = to.geom else { return Err("the place to be near must be a point".into()) };
    let m = plane_metres(crs)?;
    // Inside a polygon, the place itself.
    let c = match to_geo(&s.geom).closest_point(&geo::Point::new(p.x, p.y)) {
        Closest::Intersection(c) | Closest::SinglePoint(c) => Coord::new(c.x(), c.y()),
        Closest::Indeterminate => return Ok(None),
    };
    Ok(Some((c, (c.x - p.x).hypot(c.y - p.y) * m)))
}

/// The corner nearest to `to`, and how far it is in metres.
pub(super) fn nearest_vertex(s: &Shape, to: &Shape) -> Res<Option<(Coord, f64)>> {
    let crs = together(s, to)?;
    let Geometry::Point(p) = to.geom else { return Err("the place to be near must be a point".into()) };
    let m = plane_metres(crs)?;
    let mut best: Option<(Coord, f64)> = None;
    s.geom.for_each_coord(|c| {
        let d = (c.x - p.x).hypot(c.y - p.y);
        if best.is_none_or(|b| d < b.1) {
            best = Some((c, d));
        }
    });
    Ok(best.map(|(c, d)| (c, d * m)))
}

/// A place on a line: where it is, how far along in metres, its part and its segment.
pub(super) struct Along {
    pub at: Coord,
    pub along: f64,
    pub part: usize,
    pub segment: usize,
}

fn paths(g: &Geometry) -> Res<Vec<&Vec<Coord>>> {
    match g {
        Geometry::Line(p) => Ok(p.iter().collect()),
        Geometry::Polygon(p) => Ok(p.iter().flatten().collect()),
        _ => Err("the shape must be a line or a polygon".into()),
    }
}

/// The place `distance` metres along a line.
pub(super) fn along(s: &Shape, distance: f64) -> Res<Option<Along>> {
    let m = plane_metres(s.crs)?;
    let mut left = distance / m;
    if left.is_nan() || left < 0.0 {
        return Ok(None);
    }
    for (part, p) in paths(&s.geom)?.into_iter().enumerate() {
        for (segment, w) in p.windows(2).enumerate() {
            let [a, b] = w else { continue };
            let len = (b.x - a.x).hypot(b.y - a.y);
            if left <= len && len > 0.0 {
                let t = left / len;
                let at = Coord::new(a.x + (b.x - a.x) * t, a.y + (b.y - a.y) * t);
                return Ok(Some(Along { at, along: distance, part, segment }));
            }
            left -= len;
        }
    }
    Ok(None)
}

/// The place on a line nearest to a point, and how far along it is.
pub(super) fn nearest_along(s: &Shape, to: &Shape) -> Res<Option<Along>> {
    let crs = together(s, to)?;
    let Geometry::Point(p) = to.geom else { return Err("the place to be near must be a point".into()) };
    let m = plane_metres(crs)?;
    let mut best: Option<(f64, Along)> = None;
    let mut before = 0.0;
    for (part, path) in paths(&s.geom)?.into_iter().enumerate() {
        for (segment, w) in path.windows(2).enumerate() {
            let [a, b] = w else { continue };
            let (dx, dy) = (b.x - a.x, b.y - a.y);
            let len2 = dx * dx + dy * dy;
            let t = if len2 > 0.0 { (((p.x - a.x) * dx + (p.y - a.y) * dy) / len2).clamp(0.0, 1.0) } else { 0.0 };
            let at = Coord::new(a.x + dx * t, a.y + dy * t);
            let far = (at.x - p.x).hypot(at.y - p.y);
            if best.as_ref().is_none_or(|b| far < b.0) {
                best = Some((far, Along { at, along: (before + len2.sqrt() * t) * m, part, segment }));
            }
            before += len2.sqrt();
        }
    }
    Ok(best.map(|b| b.1))
}

/// Whether a ring runs clockwise.
pub(super) fn is_clockwise(ring: &[Coord]) -> bool {
    signed(&ring.iter().map(|c| (c.x, c.y)).collect::<Vec<_>>()) < 0.0
}

/// A polygon's rings as Esri keeps them: outer ones clockwise and holes counterclockwise.
pub(super) fn esri_rings(parts: &[Vec<Vec<Coord>>]) -> Vec<Vec<Coord>> {
    let mut out = Vec::new();
    for rings in parts {
        for (i, r) in rings.iter().enumerate() {
            let mut r = r.clone();
            if is_clockwise(&r) != (i == 0) {
                r.reverse();
            }
            out.push(r);
        }
    }
    out
}

/// Whether a point lies in a ring or on it.
fn within(p: (f64, f64), ring: &[(f64, f64)]) -> bool {
    use geo::Intersects;
    Polygon::new(LineString::from(ring.to_vec()), Vec::new()).intersects(&geo::Point::from(p))
}

/// Polygons of a flat list of rings: clockwise ones are outer, or all when none is.
pub(super) fn polygon_of(rings: Vec<Vec<Coord>>) -> Geometry {
    let mut open: Vec<Vec<(f64, f64)>> = Vec::new();
    for r in rings {
        let mut r: Vec<(f64, f64)> = r.into_iter().map(|c| (c.x, c.y)).collect();
        if r.len() > 1 && r.first() == r.last() {
            r.pop();
        }
        // The grouping takes outer rings counterclockwise.
        r.reverse();
        open.push(r);
    }
    // A ring running the other way that lies in none of the outer ones is no hole: it is kept.
    let outer: Vec<Vec<(f64, f64)>> = open.iter().filter(|r| signed(r) > 0.0).cloned().collect();
    if !outer.is_empty() {
        for r in open.iter_mut().filter(|r| signed(r) <= 0.0) {
            if !r.first().is_some_and(|p| outer.iter().any(|o| within(*p, o))) {
                r.reverse();
            }
        }
    }
    if !open.iter().any(|r| signed(r) > 0.0) {
        for r in &mut open {
            r.reverse();
        }
    }
    grouped(open)
}
