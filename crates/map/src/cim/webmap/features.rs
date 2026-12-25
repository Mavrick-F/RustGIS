//! Features a web map holds itself (`featureSet`), as a dataset.

use std::collections::HashMap;

use serde_json::{Value, json};

use super::{Notes, flag, list, num, object, strs, word};
use crate::cim::structure::reference;
use rustgis_data::date::DateTime;
use rustgis_data::loss::LossCode;
use rustgis_data::raster::Crs;
use rustgis_data::{Dataset, Field, FieldType, Geometry, GeometryType, Value as Cell, io};
use rustgis_geom::Coord;

/// The most features and fields read of one layer, and the most points of one feature.
const MAX_FEATURES: usize = 1_000_000;
const MAX_FIELDS: usize = 2000;
const MAX_POINTS: usize = 5_000_000;

/// What was left out of a layer's features.
#[derive(Default)]
struct Lost {
    zm: usize,
    curves: usize,
    shapes: usize,
    values: usize,
}

/// The features of `set`, with the fields and look of `def`, their layer's definition. Symbols
/// the features have of their own are made its renderer.
pub(super) fn read(mut set: Value, def: &mut Value, name: &str, notes: &mut Notes) -> Dataset {
    let geometry = strs(&set, "geometryType").or_else(|| strs(def, "geometryType")).unwrap_or_default().to_string();
    let kind = match geometry.as_str() {
        "esriGeometryPoint" | "esriGeometryMultipoint" => GeometryType::Point,
        "esriGeometryPolyline" => GeometryType::Polyline,
        "esriGeometryPolygon" | "esriGeometryEnvelope" => GeometryType::Polygon,
        _ => GeometryType::None,
    };
    if let Some(o) = def.as_object_mut() {
        o.entry("geometryType").or_insert_with(|| json!(geometry));
    }
    let mut features = match set.get_mut("features").map(Value::take) {
        Some(Value::Array(a)) => a,
        _ => Vec::new(),
    };
    if features.len() > MAX_FEATURES {
        notes.dropped(LossCode::DroppedOverLimit, format!("features past the first {MAX_FEATURES}"));
        features.truncate(MAX_FEATURES);
    }
    let mut fields = fields(def, &set, &features);
    let drawn = own_symbols(&features, def, &mut fields, notes);
    let mut ds = Dataset::new(name, kind, fields.clone());
    let system = [object(&set, "spatialReference"), features.iter().find_map(|f| object(f, "geometry")?.get("spatialReference"))]
        .into_iter()
        .flatten()
        .chain(object(def, "spatialReference"))
        .map(reference)
        .find(|r| r.crs.is_some() || r.error.is_some());
    if let Some(crs) = system.as_ref().and_then(|r| r.crs.as_deref()).and_then(|c| Crs::parse(c).ok()) {
        if crs != Crs::LonLat {
            ds.held_in = crs;
            ds.crs = Some(crs);
        }
    } else if kind != GeometryType::None && !features.is_empty() {
        let why = system.and_then(|r| r.error).unwrap_or_else(|| "it names none".into());
        notes.dropped(LossCode::AssumedCrs, format!("its coordinate system ({why}): read as longitude/latitude"));
    }
    let mut lost = Lost::default();
    for (i, f) in features.into_iter().enumerate() {
        let attributes = object(&f, "attributes").unwrap_or(&Value::Null);
        let mut row: Vec<Cell> = fields.iter().map(|d| cell(attributes.get(&d.name), d.ty, &mut lost)).collect();
        if let (Some(which), Some(last)) = (drawn.as_ref().and_then(|d| d.get(i)), row.last_mut()) {
            *last = Cell::Int(i64::try_from(*which).unwrap_or(0));
        }
        let shape = object(&f, "geometry").and_then(|g| shape(g, kind, &mut lost));
        ds.push_next(shape, row);
    }
    ds.zm_dropped = lost.zm > 0;
    for (n, code, what) in [
        (lost.zm, LossCode::DroppedZm, "the heights or measures of its features"),
        (lost.curves, LossCode::DroppedGeometry, "curves in its features"),
        (lost.shapes, LossCode::DroppedGeometry, "geometries of its features that can't be read"),
        (lost.values, LossCode::DroppedValue, "values that don't fit their fields"),
    ] {
        if n > 0 {
            notes.dropped(code, format!("{what} ({n})"));
        }
    }
    ds
}

/// The fields a layer names, or else those its features have.
fn fields(def: &Value, set: &Value, features: &[Value]) -> Vec<Field> {
    let named = [list(def, "fields"), list(set, "fields")].into_iter().find(|f| !f.is_empty()).unwrap_or_default();
    let mut out: Vec<Field> = Vec::new();
    let mut names = std::collections::HashSet::new();
    let mut add = |name: &str, ty: FieldType, alias: Option<String>| {
        if out.len() < MAX_FIELDS && !name.is_empty() && names.insert(name.to_lowercase()) {
            out.push(Field { alias, ..Field::new(name, ty) });
        }
    };
    for f in named {
        let ty = match strs(f, "type").unwrap_or_default() {
            "esriFieldTypeOID" | "esriFieldTypeInteger" | "esriFieldTypeSmallInteger" | "esriFieldTypeBigInteger" => FieldType::Integer,
            "esriFieldTypeDouble" | "esriFieldTypeSingle" => FieldType::Double,
            "esriFieldTypeDate" => FieldType::DateTime,
            "esriFieldTypeGeometry" | "esriFieldTypeBlob" | "esriFieldTypeRaster" => continue,
            _ => FieldType::Text,
        };
        let name = strs(f, "name").unwrap_or_default();
        add(name, ty, word(f, "alias").filter(|a| *a != name).map(str::to_string));
    }
    if named.is_empty() {
        // Each as its first value is.
        let mut kinds: Vec<(&String, FieldType)> = Vec::new();
        for (key, v) in features.iter().take(1000).filter_map(|f| object(f, "attributes")?.as_object()).flatten() {
            let ty = match v {
                Value::Number(n) if n.is_i64() => FieldType::Integer,
                Value::Number(_) => FieldType::Double,
                Value::Null => continue,
                _ => FieldType::Text,
            };
            if let Some((_, known)) = kinds.iter_mut().find(|(k, _)| *k == key) {
                if *known == FieldType::Integer && ty == FieldType::Double {
                    *known = ty;
                }
            } else if kinds.len() < MAX_FIELDS {
                kinds.push((key, ty));
            }
        }
        for (key, ty) in kinds {
            add(key, ty, None);
        }
    }
    out
}

/// Where features have symbols of their own (a map's notes), which go before their layer's
/// renderer: a field telling which each has, and a renderer by it, one without a symbol drawn as
/// the renderer's one symbol or default. Gives each feature's.
fn own_symbols(features: &[Value], def: &mut Value, fields: &mut Vec<Field>, notes: &mut Notes) -> Option<Vec<usize>> {
    if !features.iter().any(|f| object(f, "symbol").is_some()) {
        return None;
    }
    // (With `fixedSymbols` the web map specification has the renderer draw them.)
    let drawing = object(def, "drawingInfo");
    if drawing.is_some_and(|d| flag(d, "fixedSymbols") == Some(true) && object(d, "renderer").is_some()) {
        return None;
    }
    let before = def.get("drawingInfo").and_then(|d| object(d, "renderer"));
    let other = before.and_then(|r| object(r, "symbol").or_else(|| object(r, "defaultSymbol"))).cloned();
    let without = features.iter().filter(|f| object(f, "symbol").is_none()).count();
    if without > 0 && before.is_some_and(|r| strs(r, "type") != Some("simple")) {
        notes.approximated(
            LossCode::ApproximatedArcgisRenderer,
            "features without a symbol of their own beside others with one, drawn alike instead of by the layer's renderer",
        );
    }
    let mut known: HashMap<String, usize> = HashMap::new();
    let mut classes = Vec::new();
    let mut each = Vec::with_capacity(features.len());
    for f in features {
        let Some(s) = object(f, "symbol") else {
            each.push(0);
            continue;
        };
        let next = known.len() + 1;
        let at = *known.entry(s.to_string()).or_insert(next);
        if at == next {
            classes.push(json!({"value": at, "label": format!("{at}"), "symbol": s}));
        }
        each.push(at);
    }
    let mut name = "Symbol".to_string();
    while fields.iter().any(|f| f.name.eq_ignore_ascii_case(&name)) {
        name.push('_');
    }
    fields.push(Field::new(name.clone(), FieldType::Integer));
    let renderer = json!({"type": "uniqueValue", "field1": name, "uniqueValueInfos": classes, "defaultSymbol": other});
    if let Some(o) = def.as_object_mut() {
        match o.get_mut("drawingInfo").and_then(Value::as_object_mut) {
            Some(d) => {
                d.insert("renderer".into(), renderer);
            }
            None => {
                o.insert("drawingInfo".into(), json!({"renderer": renderer}));
            }
        }
    }
    Some(each)
}

fn cell(v: Option<&Value>, ty: FieldType, lost: &mut Lost) -> Cell {
    let Some(v) = v.filter(|v| !v.is_null()) else { return Cell::Null };
    let read = match ty {
        FieldType::Integer => {
            v.as_i64().or_else(|| v.as_f64().filter(|f| f.fract() == 0.0 && f.abs() < 9e15).map(|f| f as i64)).map(Cell::Int)
        }
        FieldType::Double => v.as_f64().filter(|f| f.is_finite()).map(Cell::Float),
        // Milliseconds since 1970.
        FieldType::DateTime => v.as_i64().and_then(|ms| DateTime::local(ms.checked_mul(1000)?)).map(Cell::DateTime),
        _ => Some(Cell::Text(v.as_str().map_or_else(|| v.to_string(), str::to_string))),
    };
    if read.is_none() {
        lost.values += 1;
    }
    read.unwrap_or(Cell::Null)
}

fn point(v: &Value, lost: &mut Lost) -> Option<Coord> {
    let a = v.as_array()?;
    lost.zm += usize::from(a.len() > 2);
    let c = Coord::new(a.first()?.as_f64()?, a.get(1)?.as_f64()?);
    c.is_finite().then_some(c)
}

/// The parts at `key`; a part's curves are left out with a count.
fn parts(g: &Value, key: &str, least: usize, lost: &mut Lost) -> Vec<Vec<Coord>> {
    let mut left = MAX_POINTS;
    let mut out = Vec::new();
    for part in list(g, key) {
        let all = part.as_array().map(Vec::as_slice).unwrap_or_default();
        let mut made = Vec::with_capacity(all.len().min(left));
        for v in all.iter().take(left) {
            match point(v, lost) {
                Some(c) => made.push(c),
                None => lost.curves += usize::from(v.is_object()),
            }
        }
        left = left.saturating_sub(made.len());
        if made.len() >= least {
            out.push(made);
        } else {
            lost.shapes += 1;
        }
    }
    out
}

fn shape(g: &Value, kind: GeometryType, lost: &mut Lost) -> Option<Geometry> {
    let made = match kind {
        GeometryType::Point if g.get("points").is_some() => {
            let all: Vec<Coord> = list(g, "points").iter().take(MAX_POINTS).filter_map(|p| point(p, lost)).collect();
            (!all.is_empty()).then_some(Geometry::MultiPoint(all))
        }
        GeometryType::Point => {
            lost.zm += usize::from(num(g, "z").is_some() || num(g, "m").is_some());
            num(g, "x").zip(num(g, "y")).map(|(x, y)| Geometry::Point(Coord::new(x, y)))
        }
        GeometryType::Polyline => {
            let key = if g.get("curvePaths").is_some() { "curvePaths" } else { "paths" };
            let all = parts(g, key, 2, lost);
            (!all.is_empty()).then_some(Geometry::Line(all))
        }
        GeometryType::Polygon => {
            if let (Some(x0), Some(y0), Some(x1), Some(y1)) = (num(g, "xmin"), num(g, "ymin"), num(g, "xmax"), num(g, "ymax")) {
                let at = |x, y| Coord::new(x, y);
                return Some(Geometry::Polygon(vec![vec![vec![at(x0, y0), at(x0, y1), at(x1, y1), at(x1, y0), at(x0, y0)]]]));
            }
            let key = if g.get("curveRings").is_some() { "curveRings" } else { "rings" };
            let (made, flat) = io::esri_polygon(parts(g, key, 3, lost));
            lost.shapes += flat;
            made
        }
        GeometryType::None => return None,
    };
    // An empty geometry (`{"x": "NaN"}`, no rings) is a feature with none.
    if made.is_none() && g.as_object().is_some_and(|o| !o.is_empty()) {
        lost.shapes += 1;
    }
    made
}
