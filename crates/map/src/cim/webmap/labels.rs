//! `labelingInfo` as the CIM's label classes.

use serde_json::{Value, json};

use super::draw::{colour, is_on};
use super::{Notes, num, object, strs, word};
use rustgis_data::loss::LossCode;

const APPROXIMATED: LossCode = LossCode::ApproximatedArcgisLabel;
const DROPPED: LossCode = LossCode::DroppedArcgisLabel;

/// The label classes of `all`, over features of `geometry` (`esriGeometryPoint`).
pub(super) fn classes(all: &[Value], geometry: &str, notes: &mut Notes) -> Vec<Value> {
    all.iter().take(crate::symbology::MAX_LABEL_CLASSES).filter(|l| l.is_object()).map(|l| class(l, geometry, notes)).collect()
}

fn class(l: &Value, geometry: &str, notes: &mut Notes) -> Value {
    const KNOWN: [&str; 25] = [
        "labelExpression",
        "labelExpressionInfo",
        "labelPlacement",
        "symbol",
        "minScale",
        "maxScale",
        "where",
        "useCodedValues",
        "fieldInfos",
        "name",
        "priority",
        "repeatLabel",
        "repeatLabelDistance",
        "removeDuplicates",
        "removeDuplicatesDistance",
        "deconflictionStrategy",
        "allowOverrun",
        "stackLabel",
        "stackRowLength",
        "stackAlignment",
        "lineConnection",
        "lineOrientation",
        "multiPart",
        "offsetDistance",
        "clippingStrategy",
    ];
    notes.rest(l, &KNOWN, "its labels' ", DROPPED);
    let (engine, expression) = expression(l);
    let place = strs(l, "labelPlacement").unwrap_or_default();
    json!({"type": "CIMLabelClass", "name": word(l, "name").unwrap_or("Class 1"), "expressionEngine": engine, "expression": expression,
        "featuresToLabel": "AllVisibleFeatures", "useCodedValue": l.get("useCodedValues").and_then(Value::as_bool).unwrap_or(false), "visibility": true, "priority": num(l, "priority").unwrap_or(-1.0),
        "whereClause": word(l, "where"), "minimumScale": num(l, "minScale"), "maximumScale": num(l, "maxScale"),
        "textSymbol": {"type": "CIMSymbolReference", "symbol": text(object(l, "symbol"), geometry, notes)},
        "maplexLabelPlacementProperties": placement(l, place, geometry, notes)})
}

/// The text a class shows, and the language it is in.
fn expression(l: &Value) -> (&'static str, String) {
    if let Some(info) = object(l, "labelExpressionInfo") {
        if let Some(e) = word(info, "expression") {
            return ("Arcade", e.to_string());
        }
        // `{NAME}, {STATE}`
        if let Some(v) = word(info, "value") {
            return ("Arcade", filled(v, '{', '}'));
        }
    }
    let e = strs(l, "labelExpression").unwrap_or_default();
    match joined(e) {
        Some(arcade) => ("Arcade", arcade),
        None => ("VBScript", e.to_string()),
    }
}

/// A field in Arcade; its name's quotes and backslashes escaped.
fn field(name: &str) -> String {
    format!("$feature[{}]", json!(name))
}

/// Text with fields between `open` and `close` in it, in Arcade.
fn filled(text: &str, open: char, close: char) -> String {
    let mut parts = Vec::new();
    let mut rest = text;
    while let Some((before, after)) = rest.split_once(open) {
        let Some((name, next)) = after.split_once(close) else { break };
        if !before.is_empty() {
            parts.push(json!(before).to_string());
        }
        parts.push(field(name.trim()));
        rest = next;
    }
    if !rest.is_empty() {
        parts.push(json!(rest).to_string());
    }
    parts.join(" + ")
}

/// A server's label expression (`[NAME] CONCAT " (" CONCAT [STATE] CONCAT ")"`) in Arcade; `None`
/// for one that does more than join fields and text.
fn joined(e: &str) -> Option<String> {
    let mut out = Vec::new();
    let mut rest = e.trim();
    let mut wants = true;
    while let Some(c) = rest.chars().next() {
        let after = match c {
            '[' | '{' if wants => {
                let (name, after) = rest.get(1..)?.split_once(if c == '[' { ']' } else { '}' })?;
                out.push(field(name));
                after
            }
            '"' | '\'' if wants => {
                let (text, after) = rest.get(1..)?.split_once(c)?;
                out.push(json!(text).to_string());
                after
            }
            _ => {
                let after = ["CONCAT", "||", "&", "+"]
                    .iter()
                    .find_map(|w| rest.get(..w.len()).filter(|h| h.eq_ignore_ascii_case(w)).and(rest.get(w.len()..)));
                match after {
                    Some(after) if !wants => {
                        wants = true;
                        rest = after.trim_start();
                        continue;
                    }
                    _ => {
                        let after = rest.strip_prefix("NEWLINE").filter(|_| wants)?;
                        out.push("TextFormatting.NewLine".into());
                        after
                    }
                }
            }
        };
        wants = false;
        rest = after.trim_start();
    }
    (!wants || e.trim().is_empty()).then(|| out.join(" + "))
}

fn text(s: Option<&Value>, geometry: &str, notes: &mut Notes) -> Value {
    let none = json!({});
    let s = s.unwrap_or(&none);
    let known = [
        "type",
        "color",
        "font",
        "haloColor",
        "haloSize",
        "horizontalAlignment",
        "verticalAlignment",
        "kerning",
        "xoffset",
        "yoffset",
        "angle",
        "backgroundColor",
        "borderLineColor",
        "borderLineSize",
        "rightToLeft",
        "rotated",
        "text",
    ];
    notes.rest(s, &known, "its labels' symbol's ", DROPPED);
    let font = object(s, "font").unwrap_or(&Value::Null);
    let style = match (strs(font, "weight"), strs(font, "style")) {
        (Some("bold" | "bolder"), Some("italic" | "oblique")) => "Bold Italic",
        (Some("bold" | "bolder"), _) => "Bold",
        (_, Some("italic" | "oblique")) => "Italic",
        _ => "Regular",
    };
    if s.get("backgroundColor").or_else(|| s.get("borderLineColor")).is_some_and(|c| !c.is_null()) {
        notes.dropped(DROPPED, "the box behind labels");
    }
    let decoration = strs(font, "decoration").unwrap_or_default();
    let fill = |c: Option<&Value>, notes: &mut Notes| json!({"type": "CIMPolygonSymbol", "symbolLayers": [{"type": "CIMSolidFill", "enable": true, "color": colour(c, notes)}]});
    // A line's and a polygon's labels go where they are placed, whatever the symbol says.
    let at = |key: &str| num(s, key).filter(|_| geometry != "esriGeometryPolyline").unwrap_or(0.0);
    let mut out = json!({"type": "CIMTextSymbol", "fontFamilyName": word(font, "family").unwrap_or("Arial"), "fontStyleName": style,
        "height": num(font, "size").unwrap_or(9.0), "symbol": fill(s.get("color"), notes), "underline": decoration == "underline",
        "strikethrough": decoration == "line-through", "offsetX": at("xoffset"), "offsetY": at("yoffset"), "angle": num(s, "angle").unwrap_or(0.0)});
    if let Some(size) = num(s, "haloSize").filter(|h| *h > 0.0)
        && s.get("haloColor").is_some_and(|c| !c.is_null())
        && let Some(o) = out.as_object_mut()
    {
        o.insert("haloSize".into(), json!(size));
        o.insert("haloSymbol".into(), fill(s.get("haloColor"), notes));
    }
    out
}

/// Where labels go, in the words of the CIM's own engine nearest the web's.
fn placement(l: &Value, place: &str, geometry: &str, notes: &mut Notes) -> Value {
    let place = place.strip_prefix("esriServer").unwrap_or(place);
    // The web's labels stand off by a point or so.
    let gap = num(l, "offsetDistance").unwrap_or(1.0);
    // Polygons of one text side by side are each labelled by ArcGIS's servers, whatever this says.
    let thinned = geometry != "esriGeometryPolygon" && strs(l, "removeDuplicates").is_some_and(|r| r != "none");
    let mut out = json!({"type": "CIMMaplexLabelPlacementProperties", "featureType": "Point", "primaryOffset": gap, "primaryOffsetUnit": "Point",
        "neverRemoveLabel": strs(l, "deconflictionStrategy") == Some("none"), "canStackLabel": l.get("stackLabel").and_then(Value::as_bool).unwrap_or(true),
        "thinDuplicateLabels": thinned,
        "thinningDistance": num(l, "removeDuplicatesDistance").unwrap_or(0.0), "thinningDistanceUnit": "Point"});
    let Some(o) = out.as_object_mut() else { return out };
    if let Some(n) = num(l, "stackRowLength").filter(|n| *n > 0.0) {
        o.insert(
            "labelStackingProperties".into(),
            json!({"type": "CIMMaplexLabelStackingProperties", "stackAlignment": "ChooseBest",
            "preferToStackLongLabels": true, "maximumNumberOfCharsPerLine": n}),
        );
    }
    let mut put = |key: &str, v: Value| {
        o.insert(key.into(), v);
    };
    match geometry {
        "esriGeometryPolyline" => {
            let at = place.strip_prefix("LinePlacement").unwrap_or("CenterAlong");
            let (method, side) = if at.starts_with("Above") {
                ("OffsetCurvedFromLine", "AboveLine")
            } else if at.starts_with("Below") {
                ("OffsetCurvedFromLine", "BelowLine")
            } else {
                ("CenteredCurvedOnLine", "NoConstraint")
            };
            let method = if strs(l, "lineOrientation") == Some("horizontal") { "CenteredHorizontalOnLine" } else { method };
            put("featureType", json!("Line"));
            put("linePlacementMethod", json!(method));
            put("constrainOffset", json!(side));
            put("canStackLabel", json!(false));
            put("canOverrunFeature", json!(is_on(l, "allowOverrun")));
            put("maximumLabelOverrun", json!(36));
            put("maximumLabelOverrunUnit", json!("Point"));
            // Along its line at set places, unless it says never to.
            if is_on(l, "repeatLabel") {
                put("repeatLabel", json!(true));
                put("minimumRepetitionInterval", json!(num(l, "repeatLabelDistance").unwrap_or(216.0)));
                put("repetitionIntervalUnit", json!("Point"));
            }
            if ["Before", "After", "Start", "End"].iter().any(|e| at.ends_with(e)) {
                notes.approximated(APPROXIMATED, "labels at one end of their lines, drawn along them");
            }
        }
        "esriGeometryPolygon" => {
            put("featureType", json!("Polygon"));
            put("polygonPlacementMethod", json!("HorizontalInPolygon"));
            put("canPlaceLabelOutsidePolygon", json!(false));
            if strs(l, "multiPart") == Some("labelPerPart") {
                put("multiPartOption", json!("OneLabelPerPart"));
            }
        }
        _ => {
            let method = match place.strip_prefix("PointLabelPlacement").unwrap_or_default() {
                "AboveCenter" => "NorthOfPoint",
                "AboveLeft" => "NorthWestOfPoint",
                "BelowCenter" => "SouthOfPoint",
                "BelowLeft" => "SouthWestOfPoint",
                "BelowRight" => "SouthEastOfPoint",
                "CenterCenter" => "CenteredOnPoint",
                "CenterLeft" => "WestOfPoint",
                "CenterRight" => "EastOfPoint",
                _ => "NorthEastOfPoint",
            };
            put("pointPlacementMethod", json!(method));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_polygons_keep_labels_of_one_text_side_by_side() {
        let l = json!({"labelExpressionInfo": {"expression": "$feature.name"}, "removeDuplicates": "all", "removeDuplicatesDistance": 216});
        let thinned = |geometry: &str, l: &Value| placement(l, "", geometry, &mut Notes::default())["thinDuplicateLabels"].clone();
        assert_eq!(thinned("esriGeometryPolygon", &l), false);
        assert_eq!(thinned("esriGeometryPolyline", &l), true);
        assert_eq!(thinned("esriGeometryPolyline", &json!({"removeDuplicates": "none"})), false);
    }
}
