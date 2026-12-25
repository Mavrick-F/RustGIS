//! Esri's names and JSON shapes for what a feature service answers and is sent: field types,
//! geometries and spatial references, as the ArcGIS REST API reference
//! (<https://developers.arcgis.com/rest/services-reference/enterprise/geometry-objects/>) gives
//! them. Beside [`crate::esripbf`], which reads the same answers as protocol buffers, and
//! [`crate::esripbf_write`], which writes them.
//!
//! Esri's polygons are a flat list of rings, outer ones clockwise and holes counterclockwise;
//! RustGIS's hold each outer ring with its holes, wound as they were read. Both ways convert.

use crate::geometry::{ring_area, ring_contains};
use crate::raster::Crs;
use crate::{Geometry, GeometryType};
use rustgis_geom::{Coord, Extent};
use serde_json::{Value as Json, json};

/// Most vertices one geometry sent to a service may have.
pub const MAX_VERTICES: usize = 2_000_000;

/// A field's type in a feature service, by its number in the protocol buffer format.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EsriType {
    SmallInteger = 0,
    Integer = 1,
    Double = 3,
    String = 4,
    Date = 5,
    Oid = 6,
    GlobalId = 11,
}

impl EsriType {
    /// Its name in JSON answers.
    pub fn name(self) -> &'static str {
        match self {
            EsriType::SmallInteger => "esriFieldTypeSmallInteger",
            EsriType::Integer => "esriFieldTypeInteger",
            EsriType::Double => "esriFieldTypeDouble",
            EsriType::String => "esriFieldTypeString",
            EsriType::Date => "esriFieldTypeDate",
            EsriType::Oid => "esriFieldTypeOID",
            EsriType::GlobalId => "esriFieldTypeGlobalID",
        }
    }
}

/// A geometry type's name in JSON answers; `None` for a table. `multipoint` for a point layer
/// with features of several points.
pub fn geometry_type_name(ty: GeometryType, multipoint: bool) -> Option<&'static str> {
    match ty {
        GeometryType::Point if multipoint => Some("esriGeometryMultipoint"),
        GeometryType::Point => Some("esriGeometryPoint"),
        GeometryType::Polyline => Some("esriGeometryPolyline"),
        GeometryType::Polygon => Some("esriGeometryPolygon"),
        GeometryType::None => None,
    }
}

/// A coordinate system's `wkid` and `latestWkid` (Web Mercator is 102100 to Esri), or `None` for
/// one without a code.
pub fn wkid(crs: Crs) -> Option<(u32, u32)> {
    match crs {
        Crs::WebMercator => Some((102_100, 3857)),
        other => Some(u32::from(other.epsg())).filter(|&c| c != 0).map(|c| (c, c)),
    }
}

/// A coordinate system as a `spatialReference`: its codes, else its definition as `wkt`.
pub fn spatial_reference(crs: Crs) -> Json {
    match wkid(crs) {
        Some((wkid, latest)) => json!({"wkid": wkid, "latestWkid": latest}),
        None => json!({"wkt": crs.definition_text()}),
    }
}

/// The coordinate system a request names: a code, `{"wkid": …}`, `{"latestWkid": …}`,
/// `{"wkt": …}` or a definition as text.
pub fn read_spatial_reference(v: &Json) -> Result<Crs, String> {
    let of_code = |c: u64| Crs::parse(&c.to_string());
    match v {
        Json::Number(n) => of_code(n.as_u64().ok_or("a spatial reference's code is a whole number")?),
        Json::String(s) => match serde_json::from_str::<Json>(s) {
            Ok(inner @ (Json::Object(_) | Json::Number(_))) => read_spatial_reference(&inner),
            _ => Crs::parse(s),
        },
        Json::Object(o) => {
            let code = |k: &str| o.get(k).and_then(Json::as_u64).filter(|&c| c != 0);
            let coded = code("latestWkid").map(of_code);
            match (coded, code("wkid"), o.get("wkt").and_then(Json::as_str)) {
                (Some(Ok(crs)), _, _) => Ok(crs),
                (_, Some(c), _) => of_code(c),
                (_, _, Some(wkt)) => Crs::parse(wkt),
                (Some(Err(e)), _, _) => Err(e),
                _ => Err("a spatial reference needs a wkid, latestWkid or wkt".into()),
            }
        }
        _ => Err("a spatial reference is a code or an object".into()),
    }
}

/// A polygon's rings as Esri orders and winds them: each outer ring clockwise, then its holes
/// counterclockwise, all closed. Rings with no area are left out and counted.
pub fn esri_rings(polygons: &[Vec<Vec<Coord>>]) -> (Vec<Vec<Coord>>, usize) {
    let (mut out, mut flat) = (Vec::new(), 0);
    for rings in polygons {
        for (at, ring) in rings.iter().enumerate() {
            let mut ring = ring.clone();
            if let (Some(&first), Some(&last)) = (ring.first(), ring.last())
                && first != last
            {
                ring.push(first);
            }
            let area = ring_area(&ring);
            if ring.len() < 4 || area == 0.0 {
                flat += 1;
                continue;
            }
            // Positive is counterclockwise.
            if (area > 0.0) == (at == 0) {
                ring.reverse();
            }
            out.push(ring);
        }
    }
    (out, flat)
}

/// Esri's flat rings as polygons: a clockwise ring starts one, a counterclockwise ring is a hole
/// of the smallest outer ring around it. A hole in no outer ring is a polygon of its own, as
/// Esri's clients draw it.
pub fn polygons_of(rings: Vec<Vec<Coord>>) -> Vec<Vec<Vec<Coord>>> {
    let (mut outers, mut holes) = (Vec::new(), Vec::new());
    for ring in rings {
        let area = ring_area(&ring);
        if area > 0.0 { holes.push(ring) } else { outers.push((area.abs(), vec![ring])) }
    }
    for hole in holes {
        let at = hole.first().copied();
        let home = outers
            .iter_mut()
            .filter(|(_, p)| at.is_some_and(|c| p.first().is_some_and(|outer| ring_contains(outer, c))))
            .min_by(|a, b| a.0.total_cmp(&b.0));
        match home {
            Some((_, polygon)) => polygon.push(hole),
            None => outers.push((ring_area(&hole).abs(), vec![hole])),
        }
    }
    outers.into_iter().map(|(_, p)| p).collect()
}

fn pairs(points: &[Coord]) -> Json {
    Json::Array(points.iter().map(|c| json!([c.x, c.y])).collect())
}

/// A geometry as Esri JSON, without its spatial reference. A point is written as a multipoint
/// when `multipoint` (the layer's type is one for every feature), and several points as their
/// first when not. The count is of rings with no area, left out.
pub fn write_geometry(g: &Geometry, multipoint: bool) -> (Json, usize) {
    match g {
        Geometry::Point(c) if multipoint => (json!({"points": pairs(&[*c])}), 0),
        Geometry::Point(c) => (json!({"x": c.x, "y": c.y}), 0),
        Geometry::MultiPoint(points) => (json!({"points": pairs(points)}), 0),
        Geometry::Line(parts) => (json!({"paths": parts.iter().map(|p| pairs(p)).collect::<Vec<_>>()}), 0),
        Geometry::Polygon(polygons) => {
            let (rings, flat) = esri_rings(polygons);
            (json!({"rings": rings.iter().map(|r| pairs(r)).collect::<Vec<_>>()}), flat)
        }
    }
}

/// A geometry read from Esri JSON.
#[derive(Debug, PartialEq)]
pub struct ReadGeometry {
    pub geometry: Geometry,
    /// The system its coordinates are in, when it says one.
    pub crs: Option<Crs>,
    /// Vertices that had a height or a measure, which are not kept.
    pub zm: usize,
}

struct Points {
    left: usize,
    zm: usize,
}

impl Points {
    fn coord(&mut self, v: &Json) -> Result<Coord, String> {
        if v.is_object() {
            return Err("true curves aren't supported: send the geometry densified".into());
        }
        self.left = self.left.checked_sub(1).ok_or_else(|| format!("a geometry may have at most {MAX_VERTICES} vertices"))?;
        let at = v.as_array().ok_or("a vertex is a list of numbers")?;
        let n = |i: usize| at.get(i).and_then(Json::as_f64).filter(|n| n.is_finite());
        self.zm += usize::from(at.len() > 2);
        Ok(Coord { x: n(0).ok_or("a vertex needs an x and a y")?, y: n(1).ok_or("a vertex needs an x and a y")? })
    }

    fn list(&mut self, v: &Json) -> Result<Vec<Coord>, String> {
        v.as_array().ok_or("expected a list of vertices")?.iter().map(|c| self.coord(c)).collect()
    }

    fn lists(&mut self, v: &Json) -> Result<Vec<Vec<Coord>>, String> {
        v.as_array().ok_or("expected a list of parts")?.iter().map(|p| self.list(p)).collect()
    }
}

/// Reads an Esri JSON point, multipoint, polyline, polygon or envelope. `None` for an empty one
/// (`{"x": "NaN"}`, no points, no paths, no rings). `curvePaths` and `curveRings` are read as paths
/// and rings: QGIS sends every line and polygon so, straight as they are. A curve in one (an
/// object in a vertex's place) is refused.
pub fn read_geometry(v: &Json) -> Result<Option<ReadGeometry>, String> {
    let o = v.as_object().ok_or("a geometry is a JSON object")?;
    let crs = o.get("spatialReference").filter(|r| !r.is_null()).map(read_spatial_reference).transpose()?;
    let mut read = Points { left: MAX_VERTICES, zm: 0 };
    let number = |k: &str| o.get(k).and_then(Json::as_f64).filter(|n| n.is_finite());
    let geometry = if let Some(points) = o.get("points") {
        let points = read.list(points)?;
        (!points.is_empty()).then_some(Geometry::MultiPoint(points))
    } else if let Some(paths) = o.get("paths").or_else(|| o.get("curvePaths")) {
        let paths = read.lists(paths)?;
        (!paths.is_empty()).then_some(Geometry::Line(paths))
    } else if let Some(rings) = o.get("rings").or_else(|| o.get("curveRings")) {
        let mut rings = read.lists(rings)?;
        for ring in &mut rings {
            if let (Some(&first), Some(&last)) = (ring.first(), ring.last())
                && first != last
            {
                ring.push(first);
            }
        }
        let polygons = polygons_of(rings);
        (!polygons.is_empty()).then_some(Geometry::Polygon(polygons))
    } else if o.contains_key("xmin") {
        match (number("xmin"), number("ymin"), number("xmax"), number("ymax")) {
            (Some(x0), Some(y0), Some(x1), Some(y1)) => Some(Geometry::Polygon(vec![vec![box_ring(x0, y0, x1, y1)]])),
            _ => None,
        }
    } else if o.contains_key("x") || o.contains_key("y") {
        read.zm += usize::from(["z", "m"].iter().any(|k| number(k).is_some()));
        number("x").zip(number("y")).map(|(x, y)| Geometry::Point(Coord { x, y }))
    } else if o.keys().all(|k| k == "spatialReference") {
        None
    } else {
        return Err("a geometry needs x and y, points, paths, rings, or xmin, ymin, xmax and ymax".into());
    };
    Ok(geometry.map(|geometry| ReadGeometry { geometry, crs, zm: read.zm }))
}

/// A box as a clockwise ring.
fn box_ring(x0: f64, y0: f64, x1: f64, y1: f64) -> Vec<Coord> {
    [(x0, y0), (x0, y1), (x1, y1), (x1, y0), (x0, y0)].into_iter().map(|(x, y)| Coord { x, y }).collect()
}

/// An extent with its spatial reference; Esri's empty envelope (`"NaN"` limits) when it is empty.
pub fn write_extent(e: &Extent, crs: Crs) -> Json {
    if e.is_empty() {
        return json!({"xmin": "NaN", "ymin": "NaN", "xmax": "NaN", "ymax": "NaN", "spatialReference": spatial_reference(crs)});
    }
    json!({"xmin": e.min_x, "ymin": e.min_y, "xmax": e.max_x, "ymax": e.max_y, "spatialReference": spatial_reference(crs)})
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ring(points: &[(f64, f64)]) -> Vec<Coord> {
        points.iter().map(|&(x, y)| Coord { x, y }).collect()
    }

    #[test]
    fn a_polygon_with_a_hole_goes_out_wound_as_esri_does_and_comes_back() {
        // Wound the other way round to Esri's, both of them.
        let outer = ring(&[(0.0, 0.0), (10.0, 0.0), (10.0, 10.0), (0.0, 10.0), (0.0, 0.0)]);
        let hole = ring(&[(2.0, 2.0), (2.0, 4.0), (4.0, 4.0), (4.0, 2.0), (2.0, 2.0)]);
        let island = ring(&[(20.0, 0.0), (21.0, 0.0), (21.0, 1.0), (20.0, 0.0)]);
        let g = Geometry::Polygon(vec![vec![outer, hole], vec![island]]);
        let (json, flat) = write_geometry(&g, false);
        assert_eq!(flat, 0);
        let rings: Vec<Vec<Coord>> =
            json["rings"].as_array().unwrap().iter().map(|r| Points { left: 99, zm: 0 }.list(r).unwrap()).collect();
        assert_eq!(rings.iter().map(|r| ring_area(r) < 0.0).collect::<Vec<_>>(), [true, false, true]);
        let back = read_geometry(&json).unwrap().unwrap();
        let Geometry::Polygon(polygons) = &back.geometry else { panic!("not a polygon") };
        assert_eq!(polygons.iter().map(Vec::len).collect::<Vec<_>>(), [2, 1]);
        assert_eq!(write_geometry(&back.geometry, false).0, json);
    }

    #[test]
    fn a_ring_with_no_area_is_left_out_and_counted() {
        let flat = ring(&[(0.0, 0.0), (1.0, 1.0), (2.0, 2.0), (0.0, 0.0)]);
        assert_eq!(write_geometry(&Geometry::Polygon(vec![vec![flat]]), false), (json!({"rings": []}), 1));
    }

    #[test]
    fn heights_are_counted_and_curves_and_nonsense_refused() {
        let with_z = json!({"paths": [[[0, 0, 5], [1, 1, 6]]], "hasZ": true, "spatialReference": {"wkid": 102100}});
        let read = read_geometry(&with_z).unwrap().unwrap();
        assert_eq!((read.zm, read.crs), (2, Some(Crs::WebMercator)));
        assert_eq!(read_geometry(&json!({"x": 1.0, "y": 2.0})).unwrap().unwrap().zm, 0);
        assert_eq!(read_geometry(&json!({"x": "NaN", "y": "NaN"})).unwrap(), None);
        let straight = json!({"curveRings": [[[0, 0], [0, 1], [1, 1], [0, 0]]]});
        assert!(matches!(read_geometry(&straight).unwrap().unwrap().geometry, Geometry::Polygon(_)));
        let arc = json!({"curvePaths": [[[0, 0], {"c": [[2, 0], [1, 1]]}]]});
        assert!(read_geometry(&arc).unwrap_err().contains("true curves"));
        for bad in [json!({"paths": [[["a", 1]]]}), json!([1, 2]), json!({"paths": 3}), json!({"q": 1})] {
            assert!(read_geometry(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_spatial_reference_reads_by_code_latest_code_and_text() {
        for (given, want) in [
            (json!(4326), Crs::LonLat),
            (json!("102100"), Crs::WebMercator),
            (json!({"wkid": 102100, "latestWkid": 3857}), Crs::WebMercator),
            (json!("{\"wkid\":4326}"), Crs::LonLat),
        ] {
            assert_eq!(read_spatial_reference(&given).unwrap(), want, "{given}");
        }
        assert!(read_spatial_reference(&json!({})).is_err());
        assert_eq!(spatial_reference(Crs::WebMercator), json!({"wkid": 102100, "latestWkid": 3857}));
    }
}
