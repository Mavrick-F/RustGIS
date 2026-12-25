//! Renderers, symbols and visual variables of the ArcGIS REST API as the CIM's.

use serde_json::{Value, json};

use super::{Notes, flag, list, num, object, strs, word};
use rustgis_data::loss::LossCode;

const APPROXIMATED: LossCode = LossCode::ApproximatedArcgisRenderer;
const DROPPED: LossCode = LossCode::DroppedArcgisRenderer;
const SYMBOL: LossCode = LossCode::DroppedArcgisSymbol;
const NEAR: LossCode = LossCode::ApproximatedArcgisSymbol;
/// The most classes, stops or symbols read of one renderer.
const MAX_CLASSES: usize = 10_000;
/// The deepest a symbol of the CIM nests.
const MAX_DEPTH: usize = 40;
/// The circle drawn for a marker whose picture isn't in the map.
const GREY: [f64; 4] = [128.0, 128.0, 128.0, 255.0];

/// A colour (`[r, g, b, a]`, each to 255) as the CIM's; none is transparent.
pub(super) fn colour(v: Option<&Value>, notes: &mut Notes) -> Value {
    let clear = json!({"type": "CIMRGBColor", "values": [0, 0, 0, 0]});
    let Some(v) = v.filter(|v| !v.is_null()) else { return clear };
    match parts(v) {
        Some(c) => rgb(c),
        None => {
            notes.dropped(SYMBOL, "colours that can't be read, drawn transparent");
            clear
        }
    }
}

fn parts(v: &Value) -> Option<[f64; 4]> {
    let a = v.as_array().filter(|a| matches!(a.len(), 3 | 4))?;
    let mut c = [0.0, 0.0, 0.0, 255.0];
    for (slot, n) in c.iter_mut().zip(a) {
        *slot = n.as_f64().filter(|n| n.is_finite())?.clamp(0.0, 255.0);
    }
    Some(c)
}

fn rgb([r, g, b, a]: [f64; 4]) -> Value {
    json!({"type": "CIMRGBColor", "values": [r, g, b, a / 2.55]})
}

// ---- Renderers ---------------------------------------------------------------------------------

/// The value a renderer or visual variable goes by, put into `out`: a field or an Arcade
/// expression, and what it is divided by.
fn by(v: &Value, field: &str, out: &mut Value) {
    let Some(o) = out.as_object_mut() else { return };
    if let Some(e) = word(v, "valueExpression") {
        o.insert("valueExpressionInfo".into(), json!({"type": "CIMExpressionInfo", "expression": e}));
    } else if let Some(f) = word(v, field) {
        o.insert("field".into(), json!(f));
    }
    let how = match strs(v, "normalizationType") {
        Some("esriNormalizeByLog") => "Log",
        Some("esriNormalizeByPercentOfTotal") => "PercentOfTotal",
        _ if word(v, "normalizationField").is_some() => "Field",
        _ => return,
    };
    o.insert("normalizationType".into(), json!(how));
    o.insert("normalizationField".into(), json!(word(v, "normalizationField")));
    o.insert("normalizationTotal".into(), json!(num(v, "normalizationTotal")));
}

/// What of every renderer is read, or describes how it was made.
const RENDERER: [&str; 12] = [
    "type",
    "label",
    "description",
    "visualVariables",
    "authoringInfo",
    "defaultSymbol",
    "defaultLabel",
    "valueExpression",
    "valueExpressionTitle",
    "legendOptions",
    "rotationExpression",
    "rotationType",
];

/// A renderer over features of `geometry` (`esriGeometryPolygon`).
pub(super) fn renderer(r: &Value, geometry: &str, notes: &mut Notes) -> Value {
    let kind = strs(r, "type").unwrap_or_default();
    // (Each symbol said once is said for all of a layer's.)
    let mut out = match kind {
        "simple" => {
            notes.rest(r, &[&RENDERER[..], &["symbol"]].concat(), "its renderer's ", DROPPED);
            json!({"type": "CIMSimpleRenderer", "label": word(r, "label"), "symbol": reference(object(r, "symbol"), notes)})
        }
        "uniqueValue" => unique(r, notes),
        "classBreaks" => breaks(r, geometry, notes),
        "heatmap" => return heat(r, notes),
        "dotDensity" => {
            let edge = json!({"type": "esriSFS", "color": r.get("backgroundColor"), "outline": r.get("outline")});
            json!({"type": "CIMDotDensityRenderer", "backgroundSymbol": reference(Some(&edge), notes)})
        }
        "pieChart" => {
            let base = object(r, "backgroundFillSymbol");
            json!({"type": "CIMChartRenderer", "baseSymbol": base.map(|s| reference(Some(s), notes))})
        }
        "dictionary" => return json!({"type": "CIMDictionaryRenderer"}),
        other => {
            let other: String = other.chars().take(60).collect();
            notes.dropped(DROPPED, format!("its {other:?} renderer, drawn in RustGIS's own symbol"));
            return Value::Null;
        }
    };
    let mut made = Vec::new();
    for v in list(r, "visualVariables").iter().take(64) {
        made.extend(variable(v, geometry, notes));
    }
    // Older maps turn a simple renderer's markers so.
    if let Some(e) = word(r, "rotationExpression") {
        made.push(json!({"type": "CIMRotationVisualVariable", "rotationTypeZ": rotation(r),
            "visualVariableInfoZ": {"type": "CIMVisualVariableInfo", "visualVariableInfoType": "Expression", "expression": e}}));
    }
    if let Some(o) = out.as_object_mut()
        && !made.is_empty()
    {
        o.insert("visualVariables".into(), json!(made));
    }
    out
}

fn rotation(v: &Value) -> &'static str {
    // Clockwise from north unless it says otherwise.
    if strs(v, "rotationType") == Some("arithmetic") { "Arithmetic" } else { "Geographic" }
}

/// The symbol of what is in no class.
fn default_symbol(r: &Value, out: &mut Value, notes: &mut Notes) {
    if let (Some(s), Some(o)) = (object(r, "defaultSymbol"), out.as_object_mut()) {
        o.insert("defaultSymbol".into(), reference(Some(s), notes));
        o.insert("useDefaultSymbol".into(), json!(true));
        o.insert("defaultLabel".into(), json!(word(r, "defaultLabel")));
    }
}

fn unique(r: &Value, notes: &mut Notes) -> Value {
    let known = [
        "field1",
        "field2",
        "field3",
        "fieldDelimiter",
        "uniqueValueInfos",
        "uniqueValueGroups",
        "backgroundFillSymbol",
        "orderByClassesEnabled",
    ];
    notes.rest(r, &[&RENDERER[..], &known].concat(), "its renderer's ", DROPPED);
    if object(r, "backgroundFillSymbol").is_some() {
        notes.dropped(DROPPED, "the fill under markers on polygons");
    }
    let fields: Vec<&str> = ["field1", "field2", "field3"].iter().filter_map(|k| word(r, k)).collect();
    let delimiter = strs(r, "fieldDelimiter").filter(|d| !d.is_empty()).unwrap_or(",");
    let split = |v: &Value| -> Value {
        match v.as_str().filter(|_| fields.len() > 1) {
            Some(t) => t.splitn(fields.len(), delimiter).map(|p| json!(p.trim())).collect(),
            None => json!([v]),
        }
    };
    let class = |c: &Value, values: Vec<Value>, notes: &mut Notes| {
        json!({"type": "CIMUniqueValueClass", "label": word(c, "label"), "visible": true, "symbol": reference(object(c, "symbol"), notes),
            "values": values.into_iter().map(|v| json!({"type": "CIMUniqueValue", "fieldValues": v})).collect::<Vec<_>>()})
    };
    let mut groups = Vec::new();
    // (The same classes both ways: in groups, and as older apps read them.)
    let grouped = list(r, "uniqueValueGroups");
    if grouped.is_empty() {
        let all = list(r, "uniqueValueInfos");
        if all.len() > MAX_CLASSES {
            notes.dropped(DROPPED, format!("unique values past the first {MAX_CLASSES}"));
        }
        let classes: Vec<Value> =
            all.iter().take(MAX_CLASSES).map(|c| class(c, vec![split(c.get("value").unwrap_or(&Value::Null))], notes)).collect();
        groups.push(json!({"type": "CIMUniqueValueGroup", "classes": classes}));
    }
    for g in grouped.iter().take(MAX_CLASSES) {
        let classes: Vec<Value> = list(g, "classes")
            .iter()
            .take(MAX_CLASSES)
            .map(|c| {
                let values = list(c, "values").iter().map(|v| if v.is_array() { v.clone() } else { json!([v]) }).collect();
                class(c, values, notes)
            })
            .collect();
        groups.push(json!({"type": "CIMUniqueValueGroup", "heading": word(g, "heading"), "classes": classes}));
    }
    let mut out = json!({"type": "CIMUniqueValueRenderer", "groups": groups, "fieldDelimiter": delimiter});
    if let Some(o) = out.as_object_mut() {
        match word(r, "valueExpression") {
            Some(e) => {
                o.insert("valueExpressionInfo".into(), json!({"type": "CIMExpressionInfo", "expression": e}));
            }
            None => {
                o.insert("fields".into(), json!(fields));
            }
        }
    }
    default_symbol(r, &mut out, notes);
    out
}

fn breaks(r: &Value, geometry: &str, notes: &mut Notes) -> Value {
    let known = [
        "field",
        "minValue",
        "classBreakInfos",
        "normalizationType",
        "normalizationField",
        "normalizationTotal",
        "backgroundFillSymbol",
        "classificationMethod",
    ];
    notes.rest(r, &[&RENDERER[..], &known].concat(), "its renderer's ", DROPPED);
    let infos = list(r, "classBreakInfos");
    let under = object(r, "backgroundFillSymbol").filter(|_| geometry == "esriGeometryPolygon");
    // One class of every value, coloured or sized by its variables: a single symbol.
    if let ([one], None) = (infos, under)
        && !list(r, "visualVariables").is_empty()
    {
        if object(r, "defaultSymbol").is_some() {
            notes.approximated(APPROXIMATED, "the symbol of features without a value, drawn as the others");
        }
        let mut out = json!({"type": "CIMSimpleRenderer", "label": word(one, "label"), "symbol": reference(object(one, "symbol"), notes)});
        // For a visual variable that names no value of its own.
        by(r, "field", &mut out);
        return out;
    }
    let mut made = Vec::new();
    let mut last = num(r, "minValue");
    let mut gaps = false;
    for c in infos.iter().take(MAX_CLASSES) {
        let Some(top) = num(c, "classMaxValue") else { continue };
        if let (Some(from), Some(last)) = (num(c, "classMinValue"), last) {
            // Whole numbers classed `1–5, 6–10` leave none out.
            gaps |= from - last > 1.0 + 1e-9;
        }
        last = Some(top);
        made.push(
            json!({"type": "CIMClassBreak", "upperBound": top, "label": word(c, "label"), "symbol": reference(object(c, "symbol"), notes)}),
        );
    }
    if gaps {
        notes.approximated(APPROXIMATED, "values between its classes, drawn in the class above");
    }
    let mut out = json!({"type": "CIMClassBreaksRenderer", "classBreakType": "GraduatedColor", "breaks": made, "minimumBreak": num(r, "minValue"),
        "showInAscendingOrder": true});
    by(r, "field", &mut out);
    if let (Some(s), Some(o)) = (under, out.as_object_mut()) {
        o.insert("backgroundSymbol".into(), reference(Some(s), notes));
    }
    default_symbol(r, &mut out, notes);
    out
}

fn heat(r: &Value, notes: &mut Notes) -> Value {
    let known = [
        "blurRadius",
        "radius",
        "field",
        "colorStops",
        "maxPixelIntensity",
        "minPixelIntensity",
        "maxDensity",
        "minDensity",
        "referenceScale",
    ];
    notes.rest(r, &[&RENDERER[..], &known].concat(), "its heat map's ", DROPPED);
    if num(r, "referenceScale").is_some_and(|s| s > 0.0) {
        notes.dropped(DROPPED, "its heat map keeping its look at every scale");
    }
    // The older radius is a blur's, in pixels, which reaches 2.4 times as far.
    let radius = num(r, "radius").or_else(|| num(r, "blurRadius").map(|b| b * 2.4 * 0.75)).unwrap_or(18.0);
    let stops: Vec<(f64, [f64; 4])> =
        list(r, "colorStops").iter().take(MAX_CLASSES).filter_map(|s| Some((num(s, "ratio")?, parts(s.get("color")?)?))).collect();
    let mut out = json!({"type": "CIMHeatMapRenderer", "radius": radius, "field": word(r, "field")});
    if let (Some(ramp), Some(o)) = (ramp(stops), out.as_object_mut()) {
        o.insert("colorScheme".into(), ramp);
    }
    out
}

/// Colours blended between values, as red, green and blue each change evenly.
fn ramp(mut stops: Vec<(f64, [f64; 4])>) -> Option<Value> {
    /// The steps a blend is cut in: between two near colours every way of blending is the same.
    const STEPS: usize = 6;
    stops.sort_by(|a, b| a.0.total_cmp(&b.0));
    let (mut parts, mut weights) = (Vec::new(), Vec::new());
    for w in stops.windows(2).take(200) {
        let [(from, a), (to, b)] = w else { continue };
        if to <= from {
            continue;
        }
        let steps = if stops.len() > 20 { 1 } else { STEPS };
        let at = |i: usize| {
            let t = i as f64 / steps as f64;
            let mut c = *a;
            for (c, b) in c.iter_mut().zip(b) {
                *c += (b - *c) * t;
            }
            rgb(c)
        };
        for i in 0..steps {
            parts.push(json!({"type": "CIMLinearContinuousColorRamp", "fromColor": at(i), "toColor": at(i + 1)}));
            weights.push((to - from) / steps as f64);
        }
    }
    (!parts.is_empty()).then(|| json!({"type": "CIMMultipartColorRamp", "colorRamps": parts, "weights": weights}))
}

// ---- Visual variables --------------------------------------------------------------------------

/// Whether a visual variable goes by the map's scale rather than a feature's value.
fn by_scale(v: &Value) -> bool {
    [word(v, "expression"), word(v, "valueExpression")].into_iter().flatten().any(|e| matches!(e, "view.scale" | "$view.scale"))
}

fn variable(v: &Value, geometry: &str, notes: &mut Notes) -> Option<Value> {
    const KNOWN: [&str; 14] = [
        "type",
        "field",
        "valueExpression",
        "valueExpressionTitle",
        "normalizationField",
        "legendOptions",
        "stops",
        "expression",
        "theme",
        "minDataValue",
        "maxDataValue",
        "target",
        "valueRepresentation",
        "axis",
    ];
    match strs(v, "type").unwrap_or_default() {
        "rotationInfo" => {
            notes.rest(v, &[&KNOWN[..], &["rotationType"]].concat(), "its rotation's ", APPROXIMATED);
            if strs(v, "axis").is_some_and(|a| a != "heading") {
                return None;
            }
            let mut info = json!({"type": "CIMVisualVariableInfo", "visualVariableInfoType": "Expression"});
            by(v, "field", &mut info);
            Some(json!({"type": "CIMRotationVisualVariable", "rotationTypeZ": rotation(v), "visualVariableInfoZ": info}))
        }
        "colorInfo" => {
            notes.rest(v, &KNOWN, "its colours' ", APPROXIMATED);
            let stops: Vec<(f64, [f64; 4])> =
                list(v, "stops").iter().take(MAX_CLASSES).filter_map(|s| Some((num(s, "value")?, parts(s.get("color")?)?))).collect();
            let (lo, hi) = ends(stops.iter().map(|s| s.0))?;
            let mut out = json!({"type": "CIMColorVisualVariable", "minValue": lo, "maxValue": hi, "colorRamp": ramp(stops)});
            by(v, "field", &mut out);
            Some(out)
        }
        "transparencyInfo" => {
            let mut out = json!({"type": "CIMTransparencyVisualVariable"});
            by(v, "field", &mut out);
            Some(out)
        }
        "sizeInfo" => {
            notes.rest(
                v,
                &[&KNOWN[..], &["minSize", "maxSize", "valueUnit", "minSliderValue", "maxSliderValue"]].concat(),
                "its sizes' ",
                APPROXIMATED,
            );
            let outline = strs(v, "target") == Some("outline");
            if by_scale(v) {
                let what = if outline || geometry == "esriGeometryPolygon" { "outline widths" } else { "sizes" };
                notes.approximated(APPROXIMATED, format!("{what} that change with the map's scale, drawn as the symbol has them"));
                return None;
            }
            if word(v, "valueUnit").is_some_and(|u| u != "unknown") {
                notes.approximated(APPROXIMATED, "sizes measured on the ground, drawn at one size");
                return None;
            }
            let stops: Vec<(f64, f64)> =
                list(v, "stops").iter().take(MAX_CLASSES).filter_map(|s| Some((num(s, "value")?, num(s, "size")?))).collect();
            let (lo, hi, small, large) = match (stops.first(), stops.last()) {
                (Some(a), Some(b)) if b.0 > a.0 => {
                    let even = stops.iter().all(|s| (a.1 + (b.1 - a.1) * (s.0 - a.0) / (b.0 - a.0) - s.1).abs() < 0.5);
                    if !even {
                        notes
                            .approximated(APPROXIMATED, "sizes by a value at more than two stops, drawn evenly from the first to the last");
                    }
                    (a.0, b.0, a.1, b.1)
                }
                _ => (num(v, "minDataValue")?, num(v, "maxDataValue")?, sized(v, "minSize", notes)?, sized(v, "maxSize", notes)?),
            };
            let mut out = json!({"type": "CIMSizeVisualVariable", "minValue": lo, "maxValue": hi, "minSize": small, "maxSize": large,
                "target": if outline { "outline" } else { "" }});
            by(v, "field", &mut out);
            Some(out)
        }
        other => {
            let other: String = other.chars().take(40).collect();
            notes.dropped(DROPPED, format!("its visual variable {other:?}"));
            None
        }
    }
}

fn ends(all: impl Iterator<Item = f64>) -> Option<(f64, f64)> {
    let (lo, hi) = all.fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), n| (lo.min(n), hi.max(n)));
    (hi > lo).then_some((lo, hi))
}

/// A size, or the middle one of those it takes as the map's scale changes.
fn sized(v: &Value, key: &str, notes: &mut Notes) -> Option<f64> {
    if let Some(n) = num(v, key) {
        return Some(n);
    }
    let stops: Vec<f64> = list(v.get(key)?, "stops").iter().filter_map(|s| num(s, "size")).collect();
    notes.approximated(APPROXIMATED, "a range of sizes that changes with the map's scale, drawn with its middle one");
    stops.get(stops.len() / 2).copied()
}

// ---- Symbols -----------------------------------------------------------------------------------

/// `s` in a reference to a symbol, as every renderer holds one; one of the CIM's as it is.
pub(super) fn reference(s: Option<&Value>, notes: &mut Notes) -> Value {
    let Some(s) = s else { return Value::Null };
    if strs(s, "type") == Some("CIMSymbolReference") {
        let mut s = s.clone();
        coloured(&mut s, 0);
        return s;
    }
    json!({"type": "CIMSymbolReference", "symbol": symbol(s, notes)})
}

/// Gives the colours of a symbol of the CIM that a web map writes as `[r, g, b, a]` their type.
fn coloured(v: &mut Value, depth: usize) {
    if depth > MAX_DEPTH {
        return;
    }
    match v {
        Value::Object(o) => {
            for (key, v) in o.iter_mut() {
                if (key == "color" || key.ends_with("Color"))
                    && let Some(c) = parts(v)
                {
                    *v = rgb(c);
                } else {
                    coloured(v, depth + 1);
                }
            }
        }
        Value::Array(a) => a.iter_mut().filter(|v| v.is_object() || v.is_array()).for_each(|v| coloured(v, depth + 1)),
        _ => {}
    }
}

fn symbol(s: &Value, notes: &mut Notes) -> Value {
    match strs(s, "type").unwrap_or_default() {
        "esriSMS" => marker(s, notes),
        "esriPMS" => picture(s, notes),
        "esriTS" => words(s, notes),
        "esriSLS" => {
            notes.rest(s, &["type", "style", "color", "width", "cap", "join", "miterLimit"], "its line symbol's ", NEAR);
            json!({"type": "CIMLineSymbol", "symbolLayers": stroke(Some(s), notes)})
        }
        "esriCLS" => json!({"type": "CIMLineSymbol", "symbolLayers": stroke(Some(s), notes)}),
        "esriSFS" | "esriPFS" => {
            // The outline is over the fill.
            let mut layers = stroke(s.get("outline"), notes);
            layers.extend(fill(s, notes));
            json!({"type": "CIMPolygonSymbol", "symbolLayers": layers})
        }
        "PointSymbol3D" | "LineSymbol3D" | "PolygonSymbol3D" => solid(s, notes),
        "styleSymbolReference" => {
            notes.dropped(SYMBOL, "symbols kept in a web style, drawn as grey circles");
            shape("esriSMSCircle", 8.0, rgb(GREY), Vec::new(), s)
        }
        other => {
            let other: String = other.chars().take(40).collect();
            notes.dropped(SYMBOL, format!("symbols of the kind {other:?}"));
            Value::Null
        }
    }
}

/// The dashes and gaps of a simple line style in line widths, as ArcGIS's own engine draws them (its
/// web maps draw them a little longer): none for a solid line, `None` for a style not known.
fn dash_steps(style: &str) -> Option<&'static [f64]> {
    Some(match style {
        "esriSLSSolid" | "esriSLSInsideFrame" => &[],
        "esriSLSDash" => &[3.0, 2.0],
        "esriSLSDot" => &[1.0, 2.0],
        "esriSLSDashDot" => &[3.0, 2.0, 1.0, 2.0],
        "esriSLSDashDotDot" => &[3.0, 2.0, 1.0, 2.0, 1.0, 2.0],
        "esriSLSLongDash" => &[6.0, 2.0],
        "esriSLSLongDashDot" => &[6.0, 2.0, 1.0, 2.0],
        "esriSLSLongDashDotDot" => &[6.0, 2.0, 1.0, 2.0, 1.0, 2.0],
        "esriSLSShortDash" => &[3.0, 1.0],
        "esriSLSShortDot" => &[1.0, 1.0],
        "esriSLSShortDashDot" => &[3.0, 1.0, 1.0, 1.0],
        "esriSLSShortDashDotDot" => &[3.0, 1.0, 1.0, 1.0, 1.0, 1.0],
        _ => return None,
    })
}

/// A line's (or an outline's) stroke; none for one that draws nothing.
fn stroke(s: Option<&Value>, notes: &mut Notes) -> Vec<Value> {
    let Some(s) = s.filter(|s| s.is_object()) else { return Vec::new() };
    let style = strs(s, "style").unwrap_or("esriSLSSolid");
    let width = num(s, "width").unwrap_or(1.0).max(0.0);
    if style == "esriSLSNull" || width == 0.0 {
        return Vec::new();
    }
    let word = |key: &str, all: [(&str, &'static str); 3], own: &'static str| {
        strs(s, key).and_then(|v| all.iter().find(|(k, _)| *k == v)).map_or(own, |(_, w)| w)
    };
    let cap = word("cap", [("esriLCSButt", "Butt"), ("esriLCSRound", "Round"), ("esriLCSSquare", "Square")], "Butt");
    let join = word("join", [("esriLJSBevel", "Bevel"), ("esriLJSMiter", "Miter"), ("esriLJSRound", "Round")], "Round");
    let mut out = json!({"type": "CIMSolidStroke", "enable": true, "color": colour(s.get("color"), notes), "width": width,
        "capStyle": cap, "joinStyle": join, "miterLimit": num(s, "miterLimit").unwrap_or(10.0)});
    match dash_steps(style) {
        Some([]) => {}
        Some(steps) => {
            let steps: Vec<f64> = steps.iter().map(|d| d * width).collect();
            if let Some(o) = out.as_object_mut() {
                o.insert(
                    "effects".into(),
                    json!([{"type": "CIMGeometricEffectDashes", "dashTemplate": steps, "lineDashEnding": "NoConstraint"}]),
                );
            }
        }
        None => notes.approximated(NEAR, "line styles RustGIS doesn't know, drawn solid"),
    }
    vec![out]
}

/// The fill of a polygon symbol, top first.
fn fill(s: &Value, notes: &mut Notes) -> Vec<Value> {
    if strs(s, "type") == Some("esriPFS") {
        notes.rest(s, &[&["type", "outline", "xscale", "yscale", "color"][..], &PICTURE].concat(), "its picture fill's ", NEAR);
        let Some(url) = image(s) else {
            notes.dropped(SYMBOL, "picture fills whose image isn't in the map");
            return Vec::new();
        };
        let height = num(s, "height").filter(|h| *h > 0.0).unwrap_or(12.0) * num(s, "yscale").filter(|h| *h > 0.0).unwrap_or(1.0);
        return vec![json!({"type": "CIMPictureFill", "enable": true, "url": url, "height": height, "scaleX": 1.0,
            "rotation": num(s, "angle").unwrap_or(0.0), "offsetX": num(s, "xoffset").unwrap_or(0.0), "offsetY": num(s, "yoffset").unwrap_or(0.0)})];
    }
    notes.rest(s, &["type", "style", "color", "outline"], "its fill symbol's ", NEAR);
    let c = colour(s.get("color"), notes);
    // Lines a point wide and 5.25 apart across them, as ArcGIS draws every direction: `/` turned by 45 degrees.
    let angles: &[f64] = match strs(s, "style").unwrap_or("esriSFSSolid") {
        "esriSFSNull" | "esriSFSHollow" => return Vec::new(),
        "esriSFSBackwardDiagonal" => &[45.0],
        "esriSFSForwardDiagonal" => &[-45.0],
        "esriSFSDiagonalCross" => &[45.0, -45.0],
        "esriSFSHorizontal" => &[0.0],
        "esriSFSVertical" => &[90.0],
        "esriSFSCross" => &[0.0, 90.0],
        style => {
            if style != "esriSFSSolid" {
                notes.approximated(NEAR, "fill styles RustGIS doesn't know, drawn solid");
            }
            return vec![json!({"type": "CIMSolidFill", "enable": true, "color": c})];
        }
    };
    let line = json!({"type": "CIMLineSymbol", "symbolLayers": [
        {"type": "CIMSolidStroke", "enable": true, "color": c, "width": 1.0, "capStyle": "Butt", "joinStyle": "Miter"}]});
    angles.iter().map(|a| json!({"type": "CIMHatchFill", "enable": true, "rotation": a, "separation": 5.25, "lineSymbol": line})).collect()
}

/// A marker of one shape, `size` points wide and high; `s` turns and moves it.
fn shape(style: &str, size: f64, fill: Value, outline: Vec<Value>, s: &Value) -> Value {
    let filled = |geometry: Value| {
        let mut layers = outline.clone();
        layers.push(json!({"type": "CIMSolidFill", "enable": true, "color": fill}));
        (geometry, json!({"type": "CIMPolygonSymbol", "symbolLayers": layers}))
    };
    let (geometry, look) = match style {
        "esriSMSSquare" => filled(json!({"rings": [[[-1, -1], [-1, 1], [1, 1], [1, -1], [-1, -1]]]})),
        "esriSMSDiamond" => filled(json!({"rings": [[[-1, 0], [0, 1], [1, 0], [0, -1], [-1, 0]]]})),
        "esriSMSTriangle" => filled(json!({"rings": [[[-1.1547, -1], [0, 1], [1.1547, -1], [-1.1547, -1]]]})),
        // Shapes with an area, filled and outlined, a fifth and a third of the size thick.
        "esriSMSCross" => filled(json!({"rings": [[[0.2, 1], [0.2, 0.2], [1, 0.2], [1, -0.2], [0.2, -0.2], [0.2, -1],
            [-0.2, -1], [-0.2, -0.2], [-1, -0.2], [-1, 0.2], [-0.2, 0.2], [-0.2, 1], [0.2, 1]]]})),
        "esriSMSX" => {
            let t = 1.0 / 3.0;
            filled(json!({"rings": [[[-2.0 * t, 1], [0, t], [2.0 * t, 1], [1, 2.0 * t], [t, 0], [1, -2.0 * t],
                [2.0 * t, -1], [0, -t], [-2.0 * t, -1], [-1, -2.0 * t], [-t, 0], [-1, 2.0 * t], [-2.0 * t, 1]]]}))
        }
        _ => filled(json!({"curveRings": [[[0, 1], {"a": [[0, 1], [0, 0], 0, 1]}]]})),
    };
    let marker = json!({"type": "CIMVectorMarker", "enable": true, "size": size, "respectFrame": true, "scaleSymbolsProportionally": false,
        "frame": {"xmin": -1, "ymin": -1, "xmax": 1, "ymax": 1}, "rotation": num(s, "angle").unwrap_or(0.0),
        "offsetX": num(s, "xoffset").unwrap_or(0.0), "offsetY": num(s, "yoffset").unwrap_or(0.0),
        "markerGraphics": [{"type": "CIMMarkerGraphic", "geometry": geometry, "symbol": look}]});
    json!({"type": "CIMPointSymbol", "symbolLayers": [marker]})
}

fn marker(s: &Value, notes: &mut Notes) -> Value {
    notes.rest(s, &["type", "style", "color", "size", "angle", "xoffset", "yoffset", "outline"], "its marker's ", NEAR);
    let style = strs(s, "style").unwrap_or("esriSMSCircle");
    if !matches!(style, "esriSMSCircle" | "esriSMSSquare" | "esriSMSDiamond" | "esriSMSTriangle" | "esriSMSCross" | "esriSMSX") {
        notes.approximated(NEAR, "marker shapes RustGIS doesn't know, drawn as circles");
    }
    let outline = stroke(s.get("outline"), notes);
    shape(style, num(s, "size").unwrap_or(8.0).max(0.0), colour(s.get("color"), notes), outline, s)
}

/// What a picture symbol says that is read, or that says the same twice.
const PICTURE: [&str; 9] = ["type", "url", "imageData", "contentType", "width", "height", "angle", "xoffset", "yoffset"];

/// A picture's image, where the map holds it.
fn image(s: &Value) -> Option<String> {
    if let Some(data) = word(s, "imageData") {
        return Some(format!("data:{};base64,{data}", word(s, "contentType").unwrap_or("image/png")));
    }
    word(s, "url").filter(|u| u.get(..5).is_some_and(|h| h.eq_ignore_ascii_case("data:"))).map(str::to_string)
}

fn picture(s: &Value, notes: &mut Notes) -> Value {
    notes.rest(s, &[&PICTURE[..], &["size", "color", "xscale", "yscale"]].concat(), "its picture marker's ", NEAR);
    let (w, h) = (num(s, "width").filter(|w| *w > 0.0), num(s, "height").filter(|h| *h > 0.0));
    let size = h.or(w).unwrap_or(12.0);
    let Some(url) = image(s) else {
        notes.dropped(SYMBOL, "picture markers whose image isn't in the map, drawn as grey circles");
        return shape("esriSMSCircle", size, rgb(GREY), Vec::new(), s);
    };
    let size = whole_pixels(s, size).unwrap_or(size);
    let marker = json!({"type": "CIMPictureMarker", "enable": true, "url": url, "size": size, "scaleX": 1.0,
        "rotation": num(s, "angle").unwrap_or(0.0), "offsetX": num(s, "xoffset").unwrap_or(0.0), "offsetY": num(s, "yoffset").unwrap_or(0.0)});
    json!({"type": "CIMPointSymbol", "symbolLayers": [marker]})
}

/// The size of a picture given as tall as its image is, one pixel to a 96th of an inch, but cut to
/// whole points, as map services write it: the image's own height, which ArcGIS draws it at.
fn whole_pixels(s: &Value, size: f64) -> Option<f64> {
    use base64::Engine as _;
    // A PNG's header: its height is the four bytes from the 21st.
    let head = base64::engine::general_purpose::STANDARD.decode(word(s, "imageData")?.get(..32)?).ok()?;
    let height = head.strip_prefix(b"\x89PNG\r\n\x1a\n")?.get(12..16)?;
    let own = f64::from(u32::from_be_bytes(height.try_into().ok()?)) * 0.75;
    (own > size && own.floor() == size).then_some(own)
}

/// A text symbol on a point: a marker of its characters.
fn words(s: &Value, notes: &mut Notes) -> Value {
    if s.get("backgroundColor").is_some_and(|c| !c.is_null()) || s.get("borderLineColor").is_some_and(|c| !c.is_null()) {
        notes.dropped(SYMBOL, "the box behind text markers");
    }
    let text = strs(s, "text").unwrap_or_default();
    let font = object(s, "font").unwrap_or(&Value::Null);
    let size = num(font, "size").unwrap_or(9.0).max(0.1);
    let half = size / 2.0;
    let look = json!({"type": "CIMTextSymbol", "fontFamilyName": word(font, "family").unwrap_or("Arial"), "height": size,
        "horizontalAlignment": "Center", "verticalAlignment": "Center",
        "symbol": {"type": "CIMPolygonSymbol", "symbolLayers": [{"type": "CIMSolidFill", "enable": true, "color": colour(s.get("color"), notes)}]}});
    let marker = json!({"type": "CIMVectorMarker", "enable": true, "size": size, "respectFrame": true, "scaleSymbolsProportionally": false,
        "frame": {"xmin": -half, "ymin": -half, "xmax": half, "ymax": half}, "rotation": num(s, "angle").unwrap_or(0.0),
        "offsetX": num(s, "xoffset").unwrap_or(0.0), "offsetY": num(s, "yoffset").unwrap_or(0.0),
        "markerGraphics": [{"type": "CIMMarkerGraphic", "geometry": {"x": 0, "y": 0}, "symbol": look, "textString": text}]});
    json!({"type": "CIMPointSymbol", "symbolLayers": [marker]})
}

/// A 3D symbol seen from above: its topmost layer's colour in a plain symbol.
fn solid(s: &Value, notes: &mut Notes) -> Value {
    let kind = strs(s, "type").unwrap_or_default();
    let layers = list(s, "symbolLayers");
    notes.approximated(LossCode::DroppedArcgis3d, "3D symbols, drawn flat in their colour");
    let of = |l: &Value| {
        let m = object(l, "material")?;
        let mut c = parts(m.get("color")?)?;
        if let Some(t) = num(m, "transparency") {
            c[3] = (1.0 - t.clamp(0.0, 100.0) / 100.0) * 255.0;
        }
        Some(c)
    };
    let c = layers.iter().find_map(of).unwrap_or(GREY);
    let size = layers.iter().find_map(|l| num(l, "size")).unwrap_or(if kind == "LineSymbol3D" { 1.0 } else { 9.0 });
    let line = |v: Option<&Value>, notes: &mut Notes| {
        let Some(o) = v else { return Vec::new() };
        stroke(Some(&json!({"color": o.get("color"), "width": num(o, "size").unwrap_or(1.0)})), notes)
    };
    match kind {
        "LineSymbol3D" => {
            let stroke = json!({"type": "CIMSolidStroke", "enable": true, "color": rgb(c), "width": size, "capStyle": "Round", "joinStyle": "Round"});
            json!({"type": "CIMLineSymbol", "symbolLayers": [stroke]})
        }
        "PolygonSymbol3D" => {
            let mut made = line(layers.iter().find_map(|l| object(l, "outline")), notes);
            made.push(json!({"type": "CIMSolidFill", "enable": true, "color": rgb(c)}));
            json!({"type": "CIMPolygonSymbol", "symbolLayers": made})
        }
        _ => {
            let form = match layers.iter().find_map(|l| object(l, "resource")).and_then(|r| strs(r, "primitive")) {
                Some("square" | "cube") => "esriSMSSquare",
                Some("kite" | "diamond") => "esriSMSDiamond",
                Some("triangle" | "tetrahedron" | "cone") => "esriSMSTriangle",
                _ => "esriSMSCircle",
            };
            let outline = line(layers.iter().find_map(|l| object(l, "outline")), notes);
            shape(form, size, rgb(c), outline, s)
        }
    }
}

/// Whether a label's text is asked to be drawn.
pub(super) fn is_on(v: &Value, key: &str) -> bool {
    flag(v, key) == Some(true)
}
