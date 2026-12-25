//! A layer's symbology as Esri's `drawingInfo`: one symbol, unique values or class breaks.
//! What they can't say (font and image markers, stacked strokes, expressions) is said as lost.

use rustgis_data::GeometryType;
use rustgis_data::loss::LossCode;
use rustgis_map::{Layer, Marker, Renderer, Rgba, Symbol};
use serde_json::{Value as Json, json};

use crate::world::Said;

fn color(c: Rgba) -> Json {
    json!(c.0)
}

/// A symbol for a kind of geometry; sizes are in points, as Esri's are.
fn symbol(s: &Symbol, ty: GeometryType, lost: &mut bool) -> Json {
    match ty {
        GeometryType::Polyline => json!({"type": "esriSLS", "style": "esriSLSSolid", "color": color(s.stroke), "width": s.stroke_width}),
        GeometryType::Polygon => json!({
            "type": "esriSFS", "style": "esriSFSSolid", "color": color(s.fill),
            "outline": {"type": "esriSLS", "style": "esriSLSSolid", "color": color(s.stroke), "width": s.stroke_width},
        }),
        GeometryType::Point | GeometryType::None => {
            let style = match &s.marker {
                Marker::Square => "esriSMSSquare",
                Marker::Triangle => "esriSMSTriangle",
                Marker::Diamond => "esriSMSDiamond",
                Marker::Circle => "esriSMSCircle",
                _ => {
                    *lost = true;
                    "esriSMSCircle"
                }
            };
            json!({
                "type": "esriSMS", "style": style, "color": color(s.fill), "size": s.size, "angle": 0, "xoffset": 0, "yoffset": 0,
                "outline": {"color": color(s.stroke), "width": s.stroke_width},
            })
        }
    }
}

/// A layer's `drawingInfo`, and what of its look it doesn't carry.
pub fn info(l: &Layer) -> (Json, Option<Said>) {
    let ty = l.dataset.geometry_type;
    let mut lost = !l.line_strokes.is_empty() || !l.fill_layers.is_empty() || l.labels.enabled;
    let renderer = match &l.renderer {
        Renderer::Single(s) => json!({"type": "simple", "symbol": symbol(s, ty, &mut lost), "label": "", "description": ""}),
        Renderer::Unique { field, classes, other, class_labels, other_label, expression: None, .. } => {
            let infos: Vec<Json> = classes
                .iter()
                .map(|(v, s)| {
                    json!({"value": v, "label": class_labels.get(v).unwrap_or(v), "description": "", "symbol": symbol(s, ty, &mut lost)})
                })
                .collect();
            json!({
                "type": "uniqueValue", "field1": field, "field2": null, "field3": null, "fieldDelimiter": ",",
                "defaultSymbol": symbol(other, ty, &mut lost), "defaultLabel": other_label.as_deref().unwrap_or("Other"),
                "uniqueValueInfos": infos,
            })
        }
        Renderer::Graduated { field, breaks, symbols, min, class_labels, .. } => {
            let infos: Vec<Json> = breaks
                .iter()
                .zip(symbols)
                .enumerate()
                .map(|(i, (max, s))| {
                    let label = class_labels.get(&i).cloned().unwrap_or_else(|| format!("≤ {max}"));
                    json!({"classMaxValue": max, "label": label, "description": "", "symbol": symbol(s, ty, &mut lost)})
                })
                .collect();
            json!({"type": "classBreaks", "field": field, "minValue": min, "classBreakInfos": infos})
        }
        Renderer::Proportional { base, .. } | Renderer::Unique { other: base, .. } => {
            lost = true;
            json!({"type": "simple", "symbol": symbol(base, ty, &mut lost), "label": "", "description": ""})
        }
    };
    let transparency = l.transparency.clamp(0.0, 100.0);
    let said = lost.then(|| Said {
        code: LossCode::ApproximatedStyle,
        text:
            "the layer's look is simplified for Esri clients (labels, stacked strokes or fills, image and font markers, or an expression)"
                .into(),
    });
    (json!({"renderer": renderer, "transparency": transparency, "labelingInfo": null}), said)
}
