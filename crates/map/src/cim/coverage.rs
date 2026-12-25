//! The closing walk of a document: every object with a `type` that no reader marked
//! ([`Ctx::seen`]) is reported, counted by layer and by what is lost ([`types::words`]), with the code
//! [`types::fate`] gives it. One that says nothing beyond ArcGIS's defaults loses nothing
//! ([`settled`]). Of the objects that were read, a value of an enumeration that no reader looks at,
//! or that the specification doesn't list, is noted too ([`enums`]), and so is a plain property no reader
//! looks at when it isn't at its usual value ([`unlooked`]).

use std::collections::BTreeMap;

use serde_json::Value;

use super::structure::{list, num, on, plain};
use super::{Ctx, NoteKind, enums, kind, strs, types, unlooked};
use rustgis_data::loss::LossCode;

/// Reports what of `doc` wasn't read, about the layer in `ctx.layer`. An object left out is
/// counted once: what it holds goes with it. Walks with a list of its own, not by recursion, as
/// depth is the file's.
pub fn report_unread(doc: &Value, ctx: &mut Ctx) {
    let mut counts: BTreeMap<(String, &str), (NoteKind, LossCode, usize)> = BTreeMap::new();
    let mut count = |kind: NoteKind, code: LossCode, text: String| counts.entry((text, code.spec().id)).or_insert((kind, code, 0)).2 += 1;
    // Each with the code of the object that holds it: a helper of ArcGIS's own (a `PropertySet`, a
    // network analyst's solver) is a part of its owner.
    let mut todo = vec![(doc, LossCode::DroppedArcgisType, "", "")];
    while let Some((v, owner, holder, at)) = todo.pop() {
        if ctx.was_passed(v) {
            continue;
        }
        let name = kind(v);
        if !name.is_empty() && !ctx.was_seen(v) {
            let code = types::fate(name).map_or(if name.starts_with("CIM") { LossCode::DroppedArcgisType } else { owner }, |f| f.code);
            if !settled(v, name, holder, at, ctx) {
                // One of ArcGIS's helpers is what it is a part of.
                let part = if name.starts_with("CIM") { None } else { types::words(holder) };
                let text = types::words(name).or(part).map_or_else(
                    || format!("a kind of object this RustGIS doesn't know ({})", name.chars().take(80).collect::<String>()),
                    str::to_string,
                );
                count(NoteKind::Skipped, code, text);
            }
            continue;
        }
        for (key, value) in v.as_object().into_iter().flatten() {
            let own = || unlooked::odd(name, key, value, v).map(|(code, text)| (code, text.to_string()));
            if let Some((code, text)) =
                odd(name, key, value).filter(|(c, _)| *c == LossCode::DroppedArcgisType || !unlooked::for_others(key, v)).or_else(own)
            {
                count(if code == LossCode::DroppedArcgisType { NoteKind::Skipped } else { NoteKind::Approximated }, code, text);
            }
        }
        // What an object without a type of its own holds is its holder's.
        let holder = if name.is_empty() { holder } else { name };
        let owner = types::fate(name).map_or(owner, |f| f.code);
        match v {
            Value::Array(a) => todo.extend(a.iter().map(|v| (v, owner, holder, at))),
            Value::Object(o) => todo.extend(o.iter().map(|(k, v)| (v, owner, holder, k.as_str()))),
            _ => {}
        }
    }
    for ((text, _), (kind, code, n)) in counts {
        for _ in 0..n.min(10_000) {
            ctx.lost(kind, code, text.clone());
        }
    }
}

/// What is noted of the value a read object of the type `of` has at `key`: one of an enumeration that
/// isn't known, or that no reader looks at and that isn't the usual.
fn odd(of: &str, key: &str, value: &Value) -> Option<(LossCode, String)> {
    let value = value.as_str()?;
    let property = enums::property(of, key)?;
    if matches!(property.used, enums::Use::Whole) || value.is_empty() {
        return None;
    }
    if enums::values(property.holds).is_some_and(|known| !enums::has(known, value)) {
        let value: String = value.chars().take(40).collect();
        return Some((LossCode::DroppedArcgisType, format!("a setting this RustGIS doesn't know ({key} {value} of {of})")));
    }
    match property.used {
        enums::Use::Noted { usual, code, text } if !enums::has(usual, value) => Some((code, text.to_string())),
        _ => None,
    }
}

/// Whether the object `v`, which no reader took, loses nothing: it says no more than ArcGIS does
/// unasked, or what it says was noted with what holds it (at its property `at`).
fn settled(v: &Value, name: &str, holder: &str, at: &str, ctx: &Ctx) -> bool {
    if plain(v) {
        return types::fate(name).is_some();
    }
    let is = |key: &str, usual: f64| num(v, key).is_none_or(|n| n == usual);
    match name {
        // When something was last changed.
        "TimeInstant" => at == "sourceModifiedTime",
        // A raster's classes are its own; the table behind them only lists its values.
        "CIMRasterTable" => true,
        // The color of a tile that didn't come, or that is taken for none.
        "CIMRGBColor" => holder == "CIMTiledServiceLayer",
        "CIMSymbolLayerDrawing" => !on(v, "useSymbolLayerDrawing"),
        "CIMFeatureExtrusion" => strs(v, "extrusionType") == Some("None"),
        "CIMTimeDataDefinition" => !on(v, "useTime"),
        // The steps of times that aren't used, or are as they are in the data.
        "CIMTimeDisplayDefinition" => is("timeInterval", 0.0),
        "CIMSliderSettings" | "CIMMapTimeDisplay" if at != "rangeSliderSettings" => {
            !ctx.timed || (name == "CIMMapTimeDisplay" && whole_time(v))
        }
        // A frame with no border, background or shadow.
        "CIMGraphicFrame" => ["borderSymbol", "backgroundSymbol", "shadowSymbol"].iter().all(|k| v.get(k).is_none_or(plain)),
        // What a layer is called by, where its pop-up names itself.
        "CIMExpressionInfo" => at == "displayExpressionInfo",
        // The page's unit: one that isn't read is noted by the page.
        "LinearUnit" => holder == "CIMPage",
        // The two every project of ArcGIS Pro has.
        "CIMLocator" => strs(v, "locatorURI").is_some_and(|u| u == "XY provider" || u.starts_with("https://geocode.arcgis.com/")),
        "CIMGroundToGridCorrection" => {
            !on(v, "enabled")
                || (is("constantScaleFactor", 1.0) && is("directionOffset", 0.0) && strs(v, "scaleType") == Some("ConstantFactor"))
        }
        // It filters by floor once a layer has one chosen, or a map names the layers of its sites.
        "CIMFloorAwareMapProperties" | "CIMFloorFilterSettings" => {
            let floors = v.get("defaultFloorFilterSettings").unwrap_or(v);
            let named = |k: &str| v.get(k).is_some_and(|p| strs(p, "layerURI").is_some_and(|u| !u.is_empty()));
            !["siteLayerProperties", "facilityLayerProperties", "levelLayerProperties"].iter().any(|k| named(k))
                && !["buildings", "floors", "sites"].iter().any(|k| !list(floors, k).is_empty())
                && !on(floors, "enabled")
        }
        // Not a layer of the map: a scene's ground, whose loss is the scene's.
        "CIMElevationSurfaceLayer" | "CIMMapElevationSurface" => true,
        _ => false,
    }
}

/// Whether a map shows all of the time its layers cover.
fn whole_time(v: &Value) -> bool {
    let Some(shown) = v.get("timeValue").filter(|t| !plain(t)) else { return true };
    let full = v.get("fullTimeExtent").or_else(|| v.get("currentTimeExtent"));
    ["start", "end"].iter().all(|k| num(shown, k).is_none() || full.is_some_and(|f| num(f, k) == num(shown, k)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::qgis::Report;
    use serde_json::json;

    #[test]
    fn what_no_reader_marked_is_reported_once_per_type_with_its_code() {
        let doc = json!({"type": "CIMMap", "a": [{"type": "CIMChart", "name": "A"}, {"type": "CIMChart", "name": "B"}, {"type": "CIMMadeUp", "in": {"type": "CIMChart"}}]});
        let (mut report, mut images) = (Report::default(), |_: &str, _: Option<&crate::qgis::SvgColours>| Err(("unused", false)));
        let mut ctx = Ctx::new("", &mut images, &mut report);
        ctx.seen(&doc);
        report_unread(&doc, &mut ctx);
        let said: Vec<_> = report.notes.iter().map(|n| (n.loss, n.text.as_str(), n.count)).collect();
        assert_eq!(
            said,
            [
                (Some(LossCode::DroppedArcgisType), "a kind of object this RustGIS doesn't know (CIMMadeUp)", 1),
                (Some(LossCode::DroppedArcgisChart), "charts of its data", 2)
            ]
        );
    }

    fn notes(doc: &serde_json::Value) -> Vec<(Option<LossCode>, String)> {
        let (mut report, mut images) = (Report::default(), |_: &str, _: Option<&crate::qgis::SvgColours>| Err(("unused", false)));
        let mut ctx = Ctx::new("", &mut images, &mut report);
        ctx.timed = true;
        ctx.seen(doc);
        report_unread(doc, &mut ctx);
        report.notes.iter().map(|n| (n.loss, n.text.clone())).collect()
    }

    #[test]
    fn a_property_no_reader_looks_at_is_noted_when_it_asks_for_something() {
        assert_eq!(notes(&json!({"type": "CIMTextSymbol", "wordSpacing": 100, "kerning": false})), []);
        let said = notes(&json!({"type": "CIMTextSymbol", "wordSpacing": 150}));
        assert_eq!(said, [(Some(LossCode::DroppedArcgisSymbol), "the space between words of text".into())]);
    }

    /// Each rule of label placement no reader looks at says which it is, once.
    #[test]
    fn a_label_rule_not_followed_is_named() {
        let rules = |of: &str, with: Value| {
            let mut v = json!({"type": "CIMMaplexLabelPlacementProperties", "featureType": of});
            v.as_object_mut().unwrap().extend(with.as_object().unwrap().clone());
            notes(&v).into_iter().map(|(code, text)| (code == Some(LossCode::ApproximatedArcgisLabel), text)).collect::<Vec<_>>()
        };
        let usual =
            json!({"labelPriority": -1, "removeExtraWhiteSpace": true, "connectionType": "Unambiguous", "labelLargestPolygon": true});
        assert_eq!(rules("Line", usual), []);
        let asks =
            json!({"labelPriority": 3, "removeExtraWhiteSpace": false, "connectionType": "MinimizeLabels", "labelLargestPolygon": false});
        let mut said = rules("Line", asks.clone());
        said.sort();
        let of = |texts: &[&str]| texts.iter().map(|t| (true, t.to_string())).collect::<Vec<_>>();
        let lines = "lines that meet labeled as one, to have fewer labels";
        assert_eq!(said, of(&["extra spaces kept in labels", lines, "which labels are placed first"]));
        // A rule for lines isn't one for points.
        assert_eq!(rules("Point", asks).len(), 2);
    }

    #[test]
    fn a_map_that_names_the_layers_of_its_sites_loses_them() {
        let floors = |site: Value| json!({"type": "CIMMap", "f": {"type": "CIMFloorAwareMapProperties", "siteLayerProperties": site}});
        assert_eq!(notes(&floors(json!({"type": "CIMSiteLayerProperties"}))), []);
        assert_eq!(notes(&floors(json!({"type": "CIMSiteLayerProperties", "layerURI": "CIMPATH=a.json"}))).len(), 1);
    }

    #[test]
    fn a_value_no_reader_knows_is_noted_and_a_known_one_is_not() {
        let stroke = |cap: &str| json!({"type": "CIMSolidStroke", "capStyle": cap, "lineStyle3D": "Tube"});
        assert_eq!(notes(&stroke("Round")), []);
        let said = notes(&stroke("Pointed"));
        assert_eq!(
            said,
            [(Some(LossCode::DroppedArcgisType), "a setting this RustGIS doesn't know (capStyle Pointed of CIMSolidStroke)".into())]
        );
        // One no reader looks at.
        assert_eq!(notes(&json!({"type": "CIMTextSymbol", "blockProgression": "TTB"})), []);
        let said = notes(&json!({"type": "CIMTextSymbol", "blockProgression": "RTL"}));
        assert_eq!(said, [(Some(LossCode::DroppedArcgisLabel), "text whose lines run sideways".into())]);
    }

    #[test]
    fn objects_that_say_no_more_than_the_defaults_lose_nothing() {
        let held =
            |v: serde_json::Value| notes(&json!({"type": "CIMMap", "sourceModifiedTime": {"type": "TimeInstant", "start": 5}, "x": v}));
        let quiet = [
            json!({"type": "CIMSymbolLayerMasking"}),
            json!({"type": "CIMFeatureExtrusion", "extrusionType": "None"}),
            json!({"type": "CIMTimeDisplayDefinition", "timeInterval": 0, "timeIntervalUnits": "esriTimeUnitsHours"}),
            json!({"type": "CIMMapTimeDisplay", "timeValue": {"type": "TimeExtent", "start": 1, "end": 9}, "fullTimeExtent": {"type": "TimeExtent", "start": 1, "end": 9}}),
            json!({"type": "CIMLocator", "locatorURI": "XY provider"}),
            json!({"type": "CIMGraphicFrame", "borderCornerRounding": 0}),
        ];
        for v in quiet {
            assert_eq!(held(v.clone()), [], "{v}");
        }
        let lossy = [
            json!({"type": "CIMSymbolLayerMasking", "symbolLayers": [{"type": "CIMSymbolLayerIdentifier"}]}),
            json!({"type": "CIMFeatureExtrusion", "extrusionType": "Base"}),
            json!({"type": "CIMTimeDisplayDefinition", "timeInterval": 2}),
            json!({"type": "CIMMapTimeDisplay", "timeValue": {"type": "TimeExtent", "start": 3, "end": 4}, "fullTimeExtent": {"type": "TimeExtent", "start": 1, "end": 9}}),
            json!({"type": "CIMLocator", "locatorURI": "https://example.org/find"}),
        ];
        for v in lossy {
            assert_eq!(held(v.clone()).len(), 1, "{v}");
        }
    }

    #[test]
    fn every_type_has_words_of_its_own_for_what_is_lost() {
        for f in types::TYPES {
            let words = types::words(f.name).unwrap();
            assert!(!words.contains("CIM") && words.len() > 5, "{}: {words}", f.name);
        }
    }

    #[test]
    fn a_document_read_whole_reports_nothing() {
        let doc = json!({"type": "CIMMap"});
        let (mut report, mut images) = (Report::default(), |_: &str, _: Option<&crate::qgis::SvgColours>| Err(("unused", false)));
        let mut ctx = Ctx::new("", &mut images, &mut report);
        ctx.seen(&doc);
        report_unread(&doc, &mut ctx);
        assert!(report.notes.is_empty());
    }
}
