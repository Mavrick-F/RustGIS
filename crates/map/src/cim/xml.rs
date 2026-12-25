//! ArcGIS Pro 2's XML of the same objects, brought to the JSON of version 3: element names as
//! properties with their first letter in lower case, `xsi:type` as `type`, `ArrayOf…` as arrays,
//! and geometries and coordinate systems in the ArcGIS REST API's JSON.

use roxmltree::{Node, ParsingOptions};
use serde_json::{Map, Value, json};

use super::xml_text::TEXT;

/// The deepest objects nest before what is in them is left out.
const MAX_DEPTH: usize = 96;
/// The most elements of one part.
const MAX_NODES: u32 = 8_000_000;
const XSI: &str = "http://www.w3.org/2001/XMLSchema-instance";

pub(super) fn to_json(text: &str) -> Result<Value, String> {
    let options = ParsingOptions { allow_dtd: false, nodes_limit: MAX_NODES, ..ParsingOptions::default() };
    let doc = rustgis_data::xml::parse(text, options).map_err(|e| format!("not readable as an ArcGIS file: {e}"))?;
    let mut cut = false;
    let v = value(doc.root_element(), "", 0, &mut cut);
    if cut { Err(format!("its objects nest past {MAX_DEPTH} levels")) } else { Ok(v) }
}

/// An element's `xsi:type`, without its prefix.
fn typed<'a>(n: Node<'a, '_>) -> &'a str {
    let t = n.attribute((XSI, "type")).unwrap_or_default();
    t.rsplit(':').next().unwrap_or_default()
}

fn text<'a>(n: Node<'a, '_>) -> &'a str {
    n.text().unwrap_or_default()
}

fn child<'a, 'i>(n: Node<'a, 'i>, name: &str) -> Option<Node<'a, 'i>> {
    n.children().find(|c| c.has_tag_name(name))
}

/// A property's name in the JSON: its first letter in lower case (`URI` is `uRI`).
fn lower(name: &str) -> String {
    let mut chars = name.chars();
    chars.next().map(|c| c.to_ascii_lowercase()).into_iter().chain(chars).collect()
}

/// Whether the property `name` of an object of type `holder` is text, whatever it reads like.
fn is_text(name: &str, holder: &str) -> bool {
    match name {
        "value" => matches!(holder, "CIMChartPieSlice" | "CIMColorUniqueValue" | "CIMFormChoice" | "CIMStringMap"),
        "abbreviation" => holder == "CIMMaplexDictionaryEntry",
        "heading" => !matches!(holder, "CIMViewCamera") && !holder.ends_with("EADefinition"),
        "subLayerID" => !holder.ends_with("LayerProperties") && holder != "CIMBuildingDisciplineSceneLayer",
        "iD" => {
            holder == "CIMProjectItem"
                || holder.starts_with("CIMBA")
                || holder.starts_with("CIMLinkChart")
                || holder.starts_with("CIMTimeline")
                || matches!(holder, "CIMIsosurface" | "CIMNetworkTraceConfiguration" | "CIMVoxelPlane" | "CIMObject3DRenderingFilter")
        }
        _ => TEXT.binary_search(&name).is_ok(),
    }
}

/// A number, a yes or no, or text, as it reads.
fn scalar(t: &str) -> Value {
    match t.trim() {
        "true" => return Value::Bool(true),
        "false" => return Value::Bool(false),
        _ => {}
    }
    number(t).unwrap_or_else(|| Value::String(t.to_string()))
}

fn number(t: &str) -> Option<Value> {
    let t = t.trim();
    // (Not `inf`, `nan` or an identifier such as `0012`, which would lose its zeros.)
    let digits = t.trim_start_matches('-');
    if !digits.starts_with(|c: char| c.is_ascii_digit() || c == '.')
        || (digits.len() > 1 && digits.starts_with('0') && !digits.starts_with("0."))
    {
        return None;
    }
    t.parse::<i64>().map(Value::from).ok().or_else(|| t.parse::<f64>().ok().and_then(serde_json::Number::from_f64).map(Value::Number))
}

/// An element's value; `holder` is the type of the object it is a property of.
fn value(n: Node, holder: &str, depth: usize, cut: &mut bool) -> Value {
    if depth > MAX_DEPTH {
        *cut = true;
        return Value::Null;
    }
    if n.attribute((XSI, "nil")).is_some_and(|v| v == "true" || v == "1") {
        return Value::Null;
    }
    let ty = typed(n);
    let mut items = n.children().filter(Node::is_element).peekable();
    match ty {
        "string" | "dateTime" | "date" => return Value::String(text(n).to_string()),
        "double" | "float" | "int" | "long" | "short" | "decimal" | "integer" => return number(text(n)).unwrap_or(Value::Null),
        "boolean" => return Value::Bool(matches!(text(n).trim(), "true" | "1")),
        "PropertySet" => return property_set(n, depth, cut),
        "PointN" => return point(n).map_or(Value::Null, |[x, y]| json!({"x": x, "y": y})),
        "EnvelopeN" => return envelope(n),
        "PolygonN" | "PolylineN" | "MultipointN" => return shape(n, ty),
        t if t.ends_with("CoordinateSystem") => return system(n),
        _ => {}
    }
    if let Some(of) = ty.strip_prefix("ArrayOf") {
        return Value::Array(
            items
                .map(|c| match (typed(c), of) {
                    ("", "String") => Value::String(text(c).to_string()),
                    ("", "Double" | "Int" | "Long" | "Short") => number(text(c)).unwrap_or(Value::Null),
                    ("", _) if !c.children().any(|c| c.is_element()) => scalar(text(c)),
                    _ => value(c, "", depth + 1, cut),
                })
                .collect(),
        );
    }
    if ty.is_empty() && items.peek().is_none() {
        // A property with no type of its own.
        let name = lower(n.tag_name().name());
        return if is_text(&name, holder) { Value::String(text(n).to_string()) } else { scalar(text(n)) };
    }
    let mut out = Map::new();
    if !ty.is_empty() {
        out.insert("type".into(), Value::String(ty.to_string()));
    }
    for c in items {
        let v = value(c, ty, depth + 1, cut);
        if !v.is_null() {
            out.insert(lower(c.tag_name().name()), v);
        }
    }
    Value::Object(out)
}

/// A property set's keys and values, one after the other, as the JSON lists them.
fn property_set(n: Node, depth: usize, cut: &mut bool) -> Value {
    let mut list = Vec::new();
    for p in child(n, "PropertyArray").into_iter().flat_map(|a| a.children()).filter(Node::is_element) {
        let Some(key) = child(p, "Key") else { continue };
        list.push(Value::String(text(key).to_string()));
        list.push(child(p, "Value").map_or(Value::Null, |v| value(v, "", depth + 1, cut)));
    }
    json!({"type": "PropertySet", "propertySetItems": list})
}

fn at(n: Node, name: &str) -> Option<f64> {
    child(n, name).and_then(|c| text(c).trim().parse::<f64>().ok()).filter(|v| v.is_finite())
}

fn point(n: Node) -> Option<[f64; 2]> {
    Some([at(n, "X")?, at(n, "Y")?])
}

/// The coordinate system in `n`, put in `out`.
fn with_system(n: Node, mut out: Value) -> Value {
    if let (Some(s), Some(o)) = (child(n, "SpatialReference"), out.as_object_mut()) {
        o.insert("spatialReference".into(), system(s));
    }
    out
}

fn system(n: Node) -> Value {
    let mut out = Map::new();
    for (tag, key) in [("WKID", "wkid"), ("LatestWKID", "latestWkid")] {
        if let Some(v) = child(n, tag).and_then(|c| text(c).trim().parse::<i64>().ok()).filter(|v| *v > 0) {
            out.insert(key.into(), json!(v));
        }
    }
    if let Some(wkt) = child(n, "WKT").map(text).filter(|t| !t.is_empty()) {
        out.insert("wkt".into(), json!(wkt));
    }
    Value::Object(out)
}

fn envelope(n: Node) -> Value {
    let corners = ["XMin", "YMin", "XMax", "YMax"].map(|k| at(n, k));
    let [Some(x0), Some(y0), Some(x1), Some(y1)] = corners else { return Value::Null };
    with_system(n, json!({"xmin": x0, "ymin": y0, "xmax": x1, "ymax": y1}))
}

/// A line or polygon: its parts' points, or their curves where a part has any.
fn shape(n: Node, ty: &str) -> Value {
    if ty == "MultipointN" {
        let points: Vec<_> = child(n, "PointArray").into_iter().flat_map(|a| a.children()).filter_map(point).collect();
        return with_system(n, json!({"points": points}));
    }
    let (array, plain, curved) = if ty == "PolygonN" { ("RingArray", "rings", "curveRings") } else { ("PathArray", "paths", "curvePaths") };
    let mut parts = Vec::new();
    let mut bends = false;
    for part in child(n, array).into_iter().flat_map(|a| a.children()).filter(Node::is_element) {
        if let Some(points) = child(part, "PointArray") {
            parts.push(Value::Array(points.children().filter_map(point).map(|p| json!(p)).collect()));
            continue;
        }
        let mut out: Vec<Value> = Vec::new();
        for s in child(part, "SegmentArray").into_iter().flat_map(|a| a.children()).filter(Node::is_element) {
            let ends = child(s, "FromPoint").and_then(point).zip(child(s, "ToPoint").and_then(point));
            let Some((from, to)) = ends else { continue };
            if out.is_empty() {
                out.push(json!(from));
            }
            let curve = segment(s, from, to);
            bends |= curve.is_some();
            out.push(curve.unwrap_or_else(|| json!(to)));
        }
        parts.push(Value::Array(out));
    }
    with_system(n, json!({if bends { curved } else { plain }: parts}))
}

/// A curved segment as the REST API writes one; `None` for a straight one.
fn segment(s: Node, from: [f64; 2], to: [f64; 2]) -> Option<Value> {
    let flag = |name: &str| child(s, name).is_some_and(|c| text(c).trim() == "true");
    let bit = |on: bool| i32::from(on);
    match typed(s) {
        "BezierCurve" => {
            let controls: Vec<_> = child(s, "ControlPointArray")?.children().filter_map(point).collect();
            let [a, b] = controls.as_slice() else { return None };
            Some(json!({"b": [to, a, b]}))
        }
        "CircularArc" if !flag("IsLine") => {
            let centre = child(s, "CenterPoint").and_then(point)?;
            Some(json!({"a": [to, centre, bit(flag("IsMinor")), bit(!flag("IsCounterClockwise"))]}))
        }
        "EllipticArc" => {
            let centre = child(s, "CenterPoint").and_then(point)?;
            let (turn, ratio) = (at(s, "Rotation").unwrap_or(0.0), at(s, "MinorMajorRatio").unwrap_or(1.0));
            let ratio = if ratio > 0.0 { ratio } else { 1.0 };
            // The long axis from the start: its place in the ellipse's own axes.
            let (sin, cos) = turn.sin_cos();
            let (dx, dy) = (from[0] - centre[0], from[1] - centre[1]);
            let (u, v) = (dx * cos + dy * sin, (dy * cos - dx * sin) / ratio);
            let axis = u.hypot(v);
            Some(json!({"a": [to, centre, bit(flag("IsMinor")), bit(!flag("IsCounterClockwise")), turn, axis, ratio]}))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEAD: &str =
        r#"xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance" xmlns:xs="http://www.w3.org/2001/XMLSchema" xmlns:typens="http://x""#;

    fn read(body: &str) -> Value {
        to_json(&body.replacen("HEAD", HEAD, 1)).unwrap()
    }

    #[test]
    fn the_text_properties_are_sorted() {
        assert!(TEXT.windows(2).all(|w| w[0] < w[1]));
    }

    #[test]
    fn xml_reads_as_the_same_json() {
        let v = read(
            r#"<CIMFeatureLayer HEAD xsi:type="typens:CIMFeatureLayer"><URI>CIMPATH=map/a.xml</URI><Name>12</Name><Visibility>true</Visibility>
            <MinScale>5000</MinScale><Labels xsi:type="typens:ArrayOfString"><String>1</String></Labels>
            <Color xsi:type="typens:CIMRGBColor"><Values xsi:type="typens:ArrayOfDouble"><Double>1</Double><Double>2.5</Double></Values></Color>
            <Gone xsi:nil="true"/><Set xsi:type="typens:PropertySet"><PropertyArray xsi:type="typens:ArrayOfPropertySetProperty">
            <PropertySetProperty xsi:type="typens:PropertySetProperty"><Key>K</Key><Value xsi:type="xs:double">3</Value></PropertySetProperty></PropertyArray></Set></CIMFeatureLayer>"#,
        );
        assert_eq!(
            v,
            json!({"type": "CIMFeatureLayer", "uRI": "CIMPATH=map/a.xml", "name": "12", "visibility": true, "minScale": 5000,
                "labels": ["1"], "color": {"type": "CIMRGBColor", "values": [1, 2.5]},
                "set": {"type": "PropertySet", "propertySetItems": ["K", 3]}})
        );
    }

    #[test]
    fn geometries_read_as_the_rest_api_writes_them() {
        let v = read(
            r#"<A HEAD xsi:type="typens:CIMX"><Extent xsi:type="typens:EnvelopeN"><XMin>0</XMin><YMin>1</YMin><XMax>2</XMax><YMax>3</YMax>
            <SpatialReference xsi:type="typens:GeographicCoordinateSystem"><WKT>GEOGCS[]</WKT><WKID>4326</WKID><LatestWKID>4326</LatestWKID></SpatialReference></Extent>
            <Frame xsi:type="typens:PolygonN"><RingArray xsi:type="typens:ArrayOfRing"><Ring xsi:type="typens:Ring"><SegmentArray xsi:type="typens:ArrayOfSegment">
            <Segment xsi:type="typens:CircularArc"><FromPoint xsi:type="typens:PointN"><X>0</X><Y>2</Y></FromPoint><ToPoint xsi:type="typens:PointN"><X>0</X><Y>2</Y></ToPoint>
            <CenterPoint xsi:type="typens:PointN"><X>0</X><Y>0</Y></CenterPoint><IsCounterClockwise>false</IsCounterClockwise><IsMinor>false</IsMinor></Segment>
            </SegmentArray></Ring></RingArray></Frame></A>"#,
        );
        assert_eq!(
            v["extent"],
            json!({"xmin": 0.0, "ymin": 1.0, "xmax": 2.0, "ymax": 3.0, "spatialReference": {"wkid": 4326, "latestWkid": 4326, "wkt": "GEOGCS[]"}})
        );
        assert_eq!(v["frame"], json!({"curveRings": [[[0.0, 2.0], {"a": [[0.0, 2.0], [0.0, 0.0], 0, 1]}]]}));
    }

    #[test]
    fn hostile_xml_is_refused() {
        for text in ["<a", "<a><b></a>", "<!DOCTYPE a [<!ENTITY b \"c\">]><a>&b;</a>"] {
            assert!(to_json(text).is_err(), "{text}");
        }
        let deep = format!("{}{}", "<a>".repeat(200), "</a>".repeat(200));
        assert!(to_json(&deep).is_err());
    }
}
