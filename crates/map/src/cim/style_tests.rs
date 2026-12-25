//! Tests of the symbol, renderer and raster readers over small made-up objects.
use super::symbol::{self, Drawn};
use super::*;
use crate::fills::FillPattern;
use crate::raster::{RasterRenderer, Stretch};
use crate::symbology::{DashEnds, LineMark, MarkerEnds, Placements};
use crate::{LineCap, LineJoin, Marker, Renderer, Rgba};
use rustgis_data::GeometryType;
use rustgis_data::loss::LossCode;
use serde_json::{Value, json};

/// Runs `f` with a context, and gives what it came to with its notes; every object of `v` with a
/// type is read or noted when the notes are none.
fn with<R>(v: &Value, f: impl FnOnce(&Value, &mut Ctx) -> R) -> (R, Vec<String>) {
    let mut report = Report::default();
    let mut images = |s: &str, _: Option<&crate::qgis::SvgColours>| {
        Ok::<_, (&'static str, bool)>((s.trim_start_matches("base64:").to_string(), 1.0f32, false))
    };
    let mut ctx = Ctx::new("", &mut images, &mut report);
    let r = f(v, &mut ctx);
    (r, report.notes.iter().map(|n| n.text.clone()).collect())
}

fn drawn(v: &Value, g: GeometryType) -> (Drawn, Vec<String>) {
    let (d, notes) = with(v, |v, ctx| symbol::read(v, g, ctx));
    (d.unwrap(), notes)
}

fn style(v: &Value, g: GeometryType) -> (Style, Vec<String>) {
    with(v, |v, ctx| {
        let mut s = Style::default();
        super::renderer::read(v, g, &mut s, ctx);
        s
    })
}

fn raster(v: &Value) -> (Option<crate::raster::RasterStyle>, Vec<String>) {
    with(v, |v, ctx| {
        let mut s = Style::default();
        super::raster::read(v, &mut s, ctx);
        s.raster
    })
}

/// A table with the fields the renderers of these tests name.
fn table() -> rustgis_data::Dataset {
    let field = |n: &str| rustgis_data::Field::new(n, rustgis_data::FieldType::Double);
    rustgis_data::Dataset::new("t", GeometryType::Polygon, ["ZONE", "KIND", "POP", "AREA"].map(field).to_vec())
}

fn rgb(r: u8, g: u8, b: u8) -> Value {
    json!({"type": "CIMRGBColor", "values": [r, g, b, 100]})
}

fn line(width: f64, c: Value, effects: Value) -> Value {
    json!({"type": "CIMSolidStroke", "enable": true, "capStyle": "Butt", "joinStyle": "Miter", "miterLimit": 4, "width": width, "color": c, "effects": effects})
}

fn fill(c: Value) -> Value {
    json!({"type": "CIMSolidFill", "enable": true, "color": c})
}

fn poly(layers: Value) -> Value {
    json!({"type": "CIMSymbolReference", "symbol": {"type": "CIMPolygonSymbol", "symbolLayers": layers}})
}

fn path(layers: Value) -> Value {
    json!({"type": "CIMSymbolReference", "symbol": {"type": "CIMLineSymbol", "symbolLayers": layers}})
}

fn dot(size: f64) -> Value {
    let (mut ring, n) = (Vec::new(), 4);
    for i in 0..=n {
        ring.push([[-1.0, -1.0], [-1.0, 1.0], [1.0, 1.0], [1.0, -1.0]][i % n]);
    }
    json!({"type": "CIMVectorMarker", "enable": true, "size": size, "frame": {"xmin": -1, "ymin": -1, "xmax": 1, "ymax": 1},
        "scaleSymbolsProportionally": true, "respectFrame": true,
        "markerGraphics": [{"type": "CIMMarkerGraphic", "geometry": {"rings": [ring]},
            "symbol": {"type": "CIMPolygonSymbol", "symbolLayers": [fill(rgb(10, 20, 30))]}}]})
}

#[test]
fn a_plain_polygon_is_a_plain_symbol() {
    let (d, notes) = drawn(&poly(json!([line(1.0, rgb(1, 2, 3), json!([])), fill(rgb(200, 100, 0))])), GeometryType::Polygon);
    assert!(notes.is_empty(), "{notes:?}");
    assert!(d.fills.is_empty() && d.strokes.is_empty(), "{d:?}");
    assert_eq!((d.symbol.fill, d.symbol.stroke), (Rgba::rgb(200, 100, 0), Rgba::rgb(1, 2, 3)));
    // A point of ArcGIS is 1/72 of an inch, RustGIS's 1/96.
    assert!((d.symbol.stroke_width - 4.0 / 3.0).abs() < 1e-4);
}

#[test]
fn a_layer_switched_off_or_clear_is_not_drawn() {
    let mut off = fill(rgb(1, 1, 1));
    off["enable"] = json!(false);
    let clear = fill(json!({"type": "CIMRGBColor", "values": [1, 1, 1, 0]}));
    let (d, notes) = drawn(&poly(json!([off, clear])), GeometryType::Polygon);
    assert!(notes.is_empty(), "{notes:?}");
    assert!(!d.draws(GeometryType::Polygon));
}

#[test]
fn stacked_strokes_are_bottom_first_with_their_ends() {
    let casing =
        json!({"type": "CIMSolidStroke", "enable": true, "capStyle": "Round", "joinStyle": "Bevel", "width": 3, "color": rgb(0, 0, 0)});
    let (d, notes) = drawn(&path(json!([line(1.5, rgb(255, 0, 0), json!([])), casing])), GeometryType::Polyline);
    assert!(notes.is_empty(), "{notes:?}");
    let [under, top] = d.strokes.as_slice() else { panic!("{d:?}") };
    assert_eq!((under.color, under.width, under.cap, under.join), (Some(Rgba::rgb(0, 0, 0)), Some(4.0), LineCap::Round, LineJoin::Bevel));
    assert_eq!((top.color, top.width, top.cap, top.join), (Some(Rgba::rgb(255, 0, 0)), Some(2.0), LineCap::Butt, LineJoin::Miter));
    assert_eq!(top.fit, None);
}

#[test]
fn dashes_offsets_and_cuts_run_along_the_line() {
    let effects = json!([
        {"type": "CIMGeometricEffectDashes", "dashTemplate": [6, 3], "lineDashEnding": "HalfPattern"},
        {"type": "CIMGeometricEffectOffset", "offset": 3, "method": "Mitered"},
        {"type": "CIMGeometricEffectCut", "beginCut": 1.5, "endCut": 0},
    ]);
    let (d, notes) = drawn(&path(json!([line(0.75, rgb(9, 9, 9), effects)])), GeometryType::Polyline);
    assert!(notes.is_empty(), "{notes:?}");
    let [s] = d.strokes.as_slice() else { panic!("{d:?}") };
    assert_eq!(s.dash.map(|d| d.steps().to_vec()), Some(vec![8.0, 4.0]));
    // Left of the line in ArcGIS is up from it; RustGIS counts to the right.
    assert_eq!(s.offset, -4.0);
    let fit = s.fit.unwrap();
    assert_eq!((fit.ends, fit.trim), (DashEnds::HalfDash, [2.0, 0.0]));
}

#[test]
fn an_effect_no_reader_knows_is_said() {
    let effects = json!([{"type": "CIMGeometricEffectWave", "amplitude": 3}]);
    let (d, notes) = drawn(&path(json!([line(1.0, rgb(0, 0, 0), effects)])), GeometryType::Polyline);
    assert!(d.draws(GeometryType::Polyline));
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert!(notes[0].contains("Wave"), "{notes:?}");
}

#[test]
fn a_hatch_keeps_its_angle_spacing_and_strokes() {
    let hatch = json!({"type": "CIMHatchFill", "enable": true, "rotation": 45, "separation": 6,
        "lineSymbol": {"type": "CIMLineSymbol", "symbolLayers": [line(0.75, rgb(5, 5, 5), json!([]))]}});
    let (d, notes) = drawn(&poly(json!([line(0.75, rgb(1, 1, 1), json!([])), hatch, fill(rgb(240, 240, 240))])), GeometryType::Polygon);
    assert!(notes.is_empty(), "{notes:?}");
    let patterns: Vec<_> = d.fills.iter().map(|f| f.pattern).collect();
    assert_eq!(patterns.first(), Some(&FillPattern::Solid), "{d:?}");
    assert!(patterns.contains(&FillPattern::Hatch { angle: 45.0, spacing: 8.0, width: 1.0, offset: 0.0 }), "{d:?}");
}

#[test]
fn a_square_marker_of_one_fill_is_plain() {
    let point = json!({"type": "CIMPointSymbol", "symbolLayers": [dot(9.0)], "haloSize": 1, "angleAlignment": "Map"});
    let (d, notes) = drawn(&point, GeometryType::Point);
    assert!(notes.is_empty(), "{notes:?}");
    assert_eq!((d.symbol.marker, d.symbol.fill), (Marker::Square, Rgba::rgb(10, 20, 30)), "{d:?}");
    // RustGIS draws a square nine tenths as wide as its size.
    assert!((d.symbol.size - 12.0 / 0.9).abs() < 1e-4);
    assert!(d.strokes.is_empty());
}

#[test]
fn a_marker_of_another_shape_is_a_picture_of_its_size() {
    let mut m = dot(12.0);
    m["markerGraphics"][0]["geometry"] = json!({"rings": [[[-1, -1], [-1, 1], [0, 0.2], [1, 1], [1, -1], [-1, -1]]]});
    m["offsetX"] = json!(3);
    m["offsetY"] = json!(1.5);
    let (d, notes) = drawn(&json!({"type": "CIMPointSymbol", "symbolLayers": [m]}), GeometryType::Point);
    assert!(notes.is_empty(), "{notes:?}");
    assert!(matches!(d.symbol.marker, Marker::Picture(_)), "{d:?}");
}

#[test]
fn markers_along_a_line_keep_their_interval_and_ends() {
    let mut m = dot(6.0);
    m["markerPlacement"] =
        json!({"type": "CIMMarkerPlacementAlongLineSameSize", "angleToLine": true, "endings": "WithHalfGap", "placementTemplate": [30]});
    let (d, notes) = drawn(&path(json!([m, line(1.0, rgb(0, 0, 0), json!([]))])), GeometryType::Polyline);
    assert!(notes.is_empty(), "{notes:?}");
    let on = d.strokes.last().and_then(|s| s.markers).unwrap();
    assert_eq!((on.interval, on.at, on.ends, on.rotate), (40.0, Placements::INTERVAL, MarkerEnds::HalfGap, true));
    assert_eq!(on.mark, LineMark::Marker(Marker::Square));
}

#[test]
fn markers_in_a_polygon_are_its_dots() {
    let mut m = dot(3.0);
    m["markerPlacement"] = json!({"type": "CIMMarkerPlacementInsidePolygon", "gridType": "Fixed", "stepX": 9, "stepY": 6, "shiftOddRows": true, "clipping": "ClipAtBoundary"});
    let (d, notes) = drawn(&poly(json!([m.clone()])), GeometryType::Polygon);
    assert!(notes.is_empty(), "{notes:?}");
    let Some(FillPattern::Dots { size, spacing, displacement, .. }) = d.fills.first().map(|f| f.pattern) else { panic!("{d:?}") };
    assert_eq!((spacing, displacement), ([12.0, 8.0], [6.0, 0.0]));
    assert!((size - 4.0 / 0.9).abs() < 1e-4);
    // Strewn as far as it says from the seed it gives; ArcGIS's own places aren't written down.
    for (key, value) in [("gridType", json!("Random")), ("randomness", json!(85)), ("seed", json!(13))] {
        m["markerPlacement"][key] = value;
    }
    let (d, notes) = drawn(&poly(json!([m])), GeometryType::Polygon);
    assert!(notes.len() == 1 && notes[0].contains("randomly placed"), "{notes:?}");
    let Some(FillPattern::Dots { scatter: Some(s), .. }) = d.fills.first().map(|f| f.pattern) else { panic!("{d:?}") };
    // 0.85 of a third of a step each way.
    assert!((1.5 * s.amount - 0.85).abs() < 1e-6 && s.seed == 13, "{s:?}");
}

#[test]
fn colours_of_every_model_are_near_their_rgb() {
    let of = |v: Value| with(&v, symbol::colour);
    let near = |v: Value, to: [u8; 3]| {
        let (c, notes) = of(v.clone());
        let c = c.unwrap();
        assert!(notes.is_empty(), "{v} {notes:?}");
        for (a, b) in [c.r(), c.g(), c.b()].iter().zip(to) {
            assert!(a.abs_diff(b) <= 3, "{v}: {c:?} for {to:?}");
        }
    };
    near(json!({"type": "CIMRGBColor", "values": [12.4, 200, 255, 100]}), [12, 200, 255]);
    near(json!({"type": "CIMHSVColor", "values": [120, 100, 100, 100]}), [0, 255, 0]);
    near(json!({"type": "CIMHSLColor", "values": [240, 100, 50, 100]}), [0, 0, 255]);
    near(json!({"type": "CIMGrayColor", "values": [128, 100]}), [128, 128, 128]);
    near(json!({"type": "CIMLABColor", "values": [100, 0, 0, 100]}), [255, 255, 255]);
    near(json!({"type": "CIMLABColor", "values": [0, 0, 0, 100]}), [0, 0, 0]);
    let (half, _) = of(json!({"type": "CIMRGBColor", "values": [1, 2, 3, 50]}));
    assert!(half.unwrap().a().abs_diff(128) <= 1);
    // Never a crash on what isn't a colour.
    for v in
        [json!({"type": "CIMRGBColor"}), json!({"type": "CIMRGBColor", "values": ["x", null]}), json!(7), json!({"type": "CIMSpotColor"})]
    {
        of(v);
    }
}

fn class(value: &str, second: &str, label: &str, c: Value) -> Value {
    json!({"type": "CIMUniqueValueClass", "label": label, "visible": true, "symbol": poly(json!([fill(c)])),
        "values": [{"type": "CIMUniqueValue", "fieldValues": [value, second]}]})
}

#[test]
fn unique_values_of_two_fields_are_joined() {
    let mut hidden = class("B", "<Null>", "b", rgb(4, 5, 6));
    hidden["visible"] = json!(false);
    let v = json!({"type": "CIMUniqueValueRenderer", "fields": ["ZONE", "KIND"],
        "groups": [{"type": "CIMUniqueValueGroup", "classes": [class("A", "x", "First", rgb(1, 2, 3)), hidden]}],
        "useDefaultSymbol": false, "defaultLabel": "<all other values>", "defaultSymbol": poly(json!([fill(rgb(9, 9, 9))]))});
    let (s, notes) = style(&v, GeometryType::Polygon);
    assert!(notes.is_empty(), "{notes:?}");
    let Some(Renderer::Unique { classes, class_labels, off, other_off, expression, .. }) = s.renderer else { panic!() };
    assert_eq!(classes.iter().map(|c| c.0.as_str()).collect::<Vec<_>>(), ["A, x", "B, <Null>"]);
    assert_eq!(class_labels.get("A, x").map(String::as_str), Some("First"));
    assert!(off.contains("B, <Null>") && other_off);
    // The expression reads, and gives a row's key.
    let e = expression.unwrap();
    rustgis_data::query::parse(&e, &table()).unwrap_or_else(|why| panic!("{e}: {why:?}"));
}

#[test]
fn class_breaks_keep_their_bounds_and_draw_the_rest_as_the_file_says() {
    let b = |to: f64, c: Value| json!({"type": "CIMClassBreak", "upperBound": to, "label": format!("to {to}"), "symbol": poly(json!([fill(c)]))});
    let mut v = json!({"type": "CIMClassBreaksRenderer", "classBreakType": "GraduatedColor", "field": "POP", "minimumBreak": 1,
        "breaks": [b(10.0, rgb(1, 1, 1)), b(20.0, rgb(2, 2, 2))], "showInAscendingOrder": true});
    let (s, notes) = style(&v, GeometryType::Polygon);
    assert!(notes.is_empty(), "{notes:?}");
    let Some(r @ Renderer::Graduated { .. }) = &s.renderer else { panic!() };
    let Renderer::Graduated { breaks, min, rest, field, .. } = r else { panic!() };
    assert_eq!((breaks.as_slice(), *min, field.as_str()), ([10.0, 20.0].as_slice(), 1.0, "POP"));
    assert!(rest.is_some_and(|r| r.fill.a() == 0));
    // A file leaves out a number that is 0, and one that isn't a number is none.
    let mut zero = v.clone();
    zero["breaks"][0].as_object_mut().unwrap().remove("upperBound");
    zero.as_object_mut().unwrap().remove("minimumBreak");
    let of = |v: &Value| match style(v, GeometryType::Polygon).0.renderer {
        Some(Renderer::Graduated { breaks, min, .. }) => (breaks, min),
        _ => panic!(),
    };
    assert_eq!(of(&zero), (vec![0.0, 20.0], 0.0));
    zero["minimumBreak"] = json!(null);
    assert!(of(&zero).1 < -1e30);
    v["showInAscendingOrder"] = json!(false);
    v["normalizationType"] = json!("Field");
    v["normalizationField"] = json!("AREA");
    let (s, notes) = style(&v, GeometryType::Polygon);
    assert_eq!(notes.len(), 1, "{notes:?}");
    let Some(Renderer::Unique { expression: Some(e), .. }) = s.renderer else { panic!() };
    rustgis_data::query::parse(&e, &table()).unwrap_or_else(|why| panic!("{e}: {why:?}"));
}

#[test]
fn a_renderer_rustgis_lacks_draws_its_background_and_says_so() {
    let v = json!({"type": "CIMDotDensityRenderer", "backgroundSymbol": poly(json!([fill(rgb(7, 7, 7))]))});
    let (s, notes) = style(&v, GeometryType::Polygon);
    assert_eq!(notes.len(), 1);
    assert!(matches!(s.renderer, Some(Renderer::Single(s)) if s.fill == Rgba::rgb(7, 7, 7)));
}

#[test]
fn a_stretch_takes_its_bounds_from_the_files_statistics() {
    let grays = json!({"type": "CIMLinearContinuousColorRamp", "fromColor": rgb(0, 0, 0), "toColor": rgb(255, 255, 255)});
    let mut v = json!({"type": "CIMRasterStretchColorizer", "stretchType": "StandardDeviations", "standardDeviationParam": 2, "bandIndex": 1,
        "colorRamp": grays, "statsType": "Dataset", "resamplingType": "NearestNeighbor",
        "stretchStats": {"type": "StatsHistogram", "min": 0, "max": 100, "mean": 40, "stddev": 25, "limitMin": 0, "limitMax": 4, "histogram": [1, 49, 48, 2]}});
    let (r, notes) = raster(&v);
    assert!(notes.is_empty(), "{notes:?}");
    let r = r.unwrap();
    assert_eq!(r.stretch, Stretch::custom(0.0, 90.0));
    assert!(matches!(r.renderer, RasterRenderer::Stretch { band: 1, invert: false, .. }));
    // A percent clip by the histogram: the first and last bins hold no more than their shares.
    v["stretchType"] = json!("PercentMinimumMaximum");
    v["minPercent"] = json!(1);
    v["maxPercent"] = json!(2);
    assert_eq!(raster(&v).0.unwrap().stretch, Stretch::custom(1.5, 2.5));
    v["stretchStats"] = json!(null);
    assert_eq!(raster(&v).0.unwrap().stretch, Stretch::PercentClip { low: 1.0, high: 2.0 });
    v["stretchType"] = json!("ESRI");
    assert_eq!(raster(&v).1.len(), 1);
}

#[test]
fn raster_values_keep_their_colours_and_labels() {
    let c =
        |n: &str, l: &str| json!({"type": "CIMRasterUniqueValueClass", "values": [n], "label": l, "color": rgb(n.parse().unwrap(), 0, 0)});
    let mut v = json!({"type": "CIMRasterUniqueValueColorizer", "fieldName": "Value",
        "groups": [{"type": "CIMRasterUniqueValueGroup", "classes": [c("42", "Forest"), c("11", "11")]}]});
    let (r, notes) = raster(&v);
    assert!(notes.is_empty(), "{notes:?}");
    let Some(RasterRenderer::UniqueValues { values, class_labels, .. }) = r.map(|r| r.renderer) else { panic!() };
    assert_eq!(values, [(11.0, Rgba::rgb(11, 0, 0)), (42.0, Rgba::rgb(42, 0, 0))]);
    assert_eq!(class_labels.len(), 1);
    v["groups"][0]["classes"][0]["values"] = json!(["Oak"]);
    let (r, notes) = raster(&v);
    assert!(r.is_none() && notes.len() == 1, "{notes:?}");
}

#[test]
fn raster_classes_hide_what_is_outside_them() {
    let b = |to: f64| json!({"type": "CIMRasterClassBreak", "upperBound": to, "label": "", "color": rgb(1, 2, 3)});
    let v = json!({"type": "CIMRasterClassifyColorizer", "minimumBreak": 0, "classBreaks": [b(5.0), b(9.0)], "field": "Value"});
    let (r, notes) = raster(&v);
    assert!(notes.is_empty(), "{notes:?}");
    let r = r.unwrap();
    assert_eq!((r.mask.min, r.mask.max), (Some(0.0), Some(9.0)));
    assert!(matches!(r.renderer, RasterRenderer::Classify { breaks, .. } if breaks == [5.0, 9.0]));
}

/// A file leaves out a number that is 0.
#[test]
fn a_raster_class_that_ends_at_0_is_kept() {
    let b = |to: Value, red: u8| json!({"type": "CIMRasterClassBreak", "upperBound": to, "label": "", "color": rgb(red, 2, 3)});
    let mut zero = b(json!(0), 2);
    zero.as_object_mut().unwrap().remove("upperBound");
    let mut v =
        json!({"type": "CIMRasterClassifyColorizer", "minimumBreak": -4.1, "classBreaks": [b(json!(-2), 1), zero, b(json!(0.1), 3)]});
    let r = raster(&v).0.unwrap();
    let RasterRenderer::Classify { breaks, .. } = &r.renderer else { panic!() };
    assert_eq!(breaks.as_slice(), [-2.0, 0.0, 0.1]);
    // The cells at the ends show, rounded as they are.
    assert_eq!([-4.1f32, 0.1, -4.2, 0.2].map(|c| r.mask.hides(c)), [false, false, true, true]);
    v.as_object_mut().unwrap().remove("minimumBreak");
    assert_eq!(raster(&v).0.unwrap().mask.min, Some(0.0));
    v["classBreaks"] = json!([b(json!(-5), 1), b(json!(-2), 2)]);
    assert_eq!(raster(&v).0.unwrap().mask.min, None);
}

#[test]
fn values_excluded_from_raster_classes_are_hidden() {
    let mut v = json!({"type": "CIMRasterClassifyColorizer", "exclusionValues": [7, 3],
        "classBreaks": [{"type": "CIMRasterClassBreak", "upperBound": 9, "label": "", "color": rgb(1, 2, 3)}]});
    let (r, notes) = raster(&v);
    assert_eq!((r.unwrap().mask.values, notes.len()), (vec![3.0, 7.0], 0));
    v["exclusionRanges"] = json!([1, 2]);
    v["useExclusionColor"] = json!(true);
    v["exclusionColor"] = rgb(1, 1, 1);
    assert_eq!(raster(&v).1.len(), 2);
}

/// The numbers Esri's documentation gives each stretch.
#[test]
fn a_composites_bands_are_stretched_each_by_its_own_statistics() {
    let of = |lo: i32, hi: i32| {
        json!({"type": "StatsHistogram", "min": lo, "max": hi, "mean": (lo + hi) / 2, "stddev": 10,
        "limitMin": lo, "limitMax": hi, "histogram": [5, 45, 45, 5]})
    };
    let mut v = json!({"type": "CIMRasterRGBColorizer", "stretchType": "StandardDeviations", "standardDeviationsParam": 1.5,
        "redBandIndex": 3, "greenBandIndex": 2, "blueBandIndex": 1, "stretchStatsRed": of(0, 100), "stretchStatsGreen": of(-40, 0),
        "stretchStatsBlue": of(100, 120), "saturation": 100, "useAlphaBand": true, "alphaBandIndex": 3});
    let (r, notes) = raster(&v);
    assert!(notes.is_empty(), "{notes:?}");
    let r = r.unwrap();
    assert_eq!(r.renderer, RasterRenderer::Rgb { red: 3, green: 2, blue: 1 });
    // No further than the values go.
    assert_eq!(r.stretch, Stretch::custom_bands([[35.0, 65.0], [-35.0, -5.0], [100.0, 120.0]]));
    v["stretchType"] = json!("MinimumMaximum");
    assert_eq!(raster(&v).0.unwrap().stretch, Stretch::custom_bands([[0.0, 100.0], [-40.0, 0.0], [100.0, 120.0]]));
    v["stretchType"] = json!("DefaultFromSource");
    v["saturation"] = json!(40);
    v["alphaBandIndex"] = json!(1);
    assert_eq!(raster(&v).1.len(), 3);
}

/// Values of the wrong type everywhere, and objects within each other, are read without a crash.
#[test]
fn hostile_objects_are_read_without_a_crash() {
    let values = [
        json!(null),
        json!(-1e300),
        json!(1e300),
        json!("x"),
        json!([]),
        json!({}),
        json!([null, 1e18, "y"]),
        json!({"type": "CIMRGBColor", "values": [1e300]}),
    ];
    let mut marker = dot(5.0);
    marker["markerPlacement"] = json!({"type": "CIMMarkerPlacementAlongLineSameSize", "placementTemplate": [3]});
    let whole = json!({"type": "CIMUniqueValueRenderer", "fields": ["A"], "defaultSymbol": poly(json!([marker, line(1.0, rgb(1, 1, 1), json!([{"type": "CIMGeometricEffectDashes", "dashTemplate": [1, 2]}]))])),
        "useDefaultSymbol": true, "groups": [{"type": "CIMUniqueValueGroup", "classes": [class("a", "b", "c", rgb(1, 1, 1))]}]});
    fn each(v: &mut Value, path: &mut Vec<String>, out: &mut Vec<String>) {
        out.push(path.iter().map(|p| format!("/{p}")).collect());
        let keys: Vec<String> = match v {
            Value::Object(o) => o.keys().cloned().collect(),
            Value::Array(a) => (0..a.len()).map(|i| i.to_string()).collect(),
            _ => Vec::new(),
        };
        for k in keys {
            path.push(k.clone());
            let at = format!("/{k}");
            each(v.pointer_mut(&at).unwrap(), path, out);
            path.pop();
        }
    }
    let mut paths = Vec::new();
    each(&mut whole.clone(), &mut Vec::new(), &mut paths);
    for p in paths.iter().filter(|p| !p.is_empty()) {
        for bad in &values {
            let mut v = whole.clone();
            *v.pointer_mut(p).unwrap() = bad.clone();
            for g in [GeometryType::Point, GeometryType::Polyline, GeometryType::Polygon] {
                style(&v, g);
            }
        }
    }
    let mut deep = poly(json!([]));
    for _ in 0..60 {
        deep = json!({"type": "CIMPointSymbol", "symbolLayers": [{"type": "CIMVectorMarker", "size": 4, "frame": {"xmin": 0, "ymin": 0, "xmax": 1, "ymax": 1},
            "markerGraphics": [{"type": "CIMMarkerGraphic", "geometry": {"x": 0, "y": 0}, "symbol": deep}]}]});
    }
    with(&deep, |v, ctx| symbol::read(v, GeometryType::Point, ctx));
}

#[test]
fn losses_carry_their_code() {
    let mut report = Report::default();
    let mut images = |_: &str, _: Option<&crate::qgis::SvgColours>| Err::<(String, f32, bool), _>(("no", false));
    let mut ctx = Ctx::new("", &mut images, &mut report);
    let v = json!({"type": "CIMRasterStretchColorizer", "stretchType": "ESRI"});
    super::raster::read(&v, &mut Style::default(), &mut ctx);
    assert!(!report.notes.is_empty());
    assert!(report.notes.iter().all(|n| n.loss == Some(LossCode::ApproximatedArcgisRenderer)), "{:?}", report.notes);
}

/// Every enumeration of the specification that changes how a symbol, renderer or colorizer is
/// drawn: the values read without a word, those said to be drawn otherwise, and one unknown, said.
#[test]
fn every_enumerated_value_is_drawn_or_said() {
    fn put(mut v: Value, at: &str, k: &str, to: &str) -> Value {
        v.pointer_mut(at).and_then(Value::as_object_mut).unwrap().insert(k.into(), to.into());
        v
    }
    let effect = |e: Value| path(json!([line(1.0, rgb(0, 0, 0), json!([e]))]));
    let on_line = |p: Value| {
        let mut m = dot(6.0);
        m["markerPlacement"] = p;
        path(json!([m]))
    };
    let in_area = |p: Value| {
        let mut m = dot(6.0);
        m["markerPlacement"] = p;
        poly(json!([m]))
    };
    let clipped = {
        let mut m = dot(6.0);
        m["clippingPath"] = json!({"type": "CIMClippingPath", "path": {"rings": [[[-1, -1], [-1, 1], [1, 1], [1, -1], [-1, -1]]]}});
        json!({"type": "CIMPointSymbol", "symbolLayers": [m]})
    };
    let worded = {
        let mut m = dot(6.0);
        m["markerGraphics"][0] = json!({"type": "CIMMarkerGraphic", "geometry": {"x": 0, "y": 0}, "textString": "a",
            "symbol": {"type": "CIMTextSymbol", "height": 4, "fontFamilyName": "Arial", "symbol": {"type": "CIMPolygonSymbol", "symbolLayers": [fill(rgb(1, 1, 1))]}}});
        json!({"type": "CIMPointSymbol", "symbolLayers": [m]})
    };
    let l = "/symbol/symbolLayers/0";
    let (e, p) = ("/symbol/symbolLayers/0/effects/0", "/symbol/symbolLayers/0/markerPlacement");
    let m = "/symbolLayers/0";
    let t = "/symbolLayers/0/markerGraphics/0/symbol";
    let dashes = effect(json!({"type": "CIMGeometricEffectDashes", "dashTemplate": [3, 3]}));
    let offset = effect(json!({"type": "CIMGeometricEffectOffset", "offset": 2}));
    let along = on_line(json!({"type": "CIMMarkerPlacementAlongLineSameSize", "placementTemplate": [9]}));
    let middle = on_line(json!({"type": "CIMMarkerPlacementOnLine"}));
    let ends = on_line(json!({"type": "CIMMarkerPlacementAtExtremities"}));
    let inside = in_area(json!({"type": "CIMMarkerPlacementInsidePolygon", "stepX": 9, "stepY": 9}));
    let centre = in_area(json!({"type": "CIMMarkerPlacementPolygonCenter"}));
    let stroked = path(json!([line(1.0, rgb(0, 0, 0), json!([]))]));
    let anchored = json!({"type": "CIMPointSymbol", "symbolLayers": [dot(6.0)]});
    type Row<'a> = (&'a Value, GeometryType, &'a str, &'a str, &'a [&'a str], &'a [&'a str]);
    let (on, area, at) = (GeometryType::Polyline, GeometryType::Polygon, GeometryType::Point);
    let rows: [Row; 16] = [
        (&dashes, on, e, "lineDashEnding", &["NoConstraint", "HalfPattern", "HalfGap", "FullPattern", "FullGap"], &["Custom"]),
        (&offset, on, e, "method", &["Mitered", "Bevelled", "Rounded", "Square"], &[]),
        (&along, on, p, "endings", &["NoConstraint", "WithMarkers", "WithFullGap", "WithHalfGap"], &["Custom"]),
        (&middle, on, p, "relativeTo", &["LineMiddle", "LineBeginning", "LineEnd", "SegmentMidpoint"], &[]),
        (&ends, on, p, "extremityPlacement", &["Both", "JustBegin", "JustEnd", "None"], &[]),
        (&inside, area, p, "gridType", &["Fixed"], &["Random", "RandomFixedQuantity"]),
        (&inside, area, p, "clipping", &["ClipAtBoundary"], &["RemoveIfCenterOutsideBoundary", "DoNotTouchBoundary", "DoNotClip"]),
        (&centre, area, p, "method", &["OnPolygon"], &["CenterOfMass", "BoundingBoxCenter"]),
        (&stroked, on, l, "capStyle", &["Butt", "Round", "Square"], &[]),
        (&stroked, on, l, "joinStyle", &["Bevel", "Round", "Miter"], &[]),
        (&stroked, area, l, "joinStyle", &["Bevel", "Round", "Miter"], &[]),
        (&anchored, at, m, "anchorPointUnits", &[], &[]),
        (&clipped, at, "/symbolLayers/0/clippingPath", "clippingType", &["Intersect"], &["Subtract"]),
        (&worded, at, t, "horizontalAlignment", &["Left", "Center", "Right", "Justify"], &[]),
        (&worded, at, t, "verticalAlignment", &["Top", "Center", "Baseline", "Bottom"], &[]),
        (&worded, at, t, "textCase", &["Normal", "LowerCase", "Allcaps"], &[]),
    ];
    for (v, g, where_, k, drawn_so, said) in rows {
        for value in drawn_so {
            let (d, notes) = drawn(&put(v.clone(), where_, k, value), g);
            assert!(notes.is_empty(), "{k} {value}: {notes:?}");
            assert!(d.draws(g) || *value == "None", "{k} {value}");
        }
        // An anchor's units are read only of a marker with an anchor.
        for value in said.iter().chain(if where_ == m { [].iter() } else { ["Sideways"].iter() }) {
            assert_eq!(drawn(&put(v.clone(), where_, k, value), g).1.len(), 1, "{k} {value}");
        }
    }

    let colours = json!({"type": "CIMLinearContinuousColorRamp", "fromColor": rgb(0, 0, 0), "toColor": rgb(255, 255, 255)});
    let round = json!({"type": "CIMPolarContinuousColorRamp", "fromColor": rgb(0, 0, 200), "toColor": rgb(200, 0, 0)});
    let stretched = json!({"type": "CIMRasterStretchColorizer", "stretchType": "MinimumMaximum", "colorRamp": colours.clone()});
    let polar = json!({"type": "CIMRasterStretchColorizer", "stretchType": "MinimumMaximum", "colorRamp": round});
    let classed = json!({"type": "CIMRasterClassifyColorizer", "classBreaks": [{"type": "CIMRasterClassBreak", "upperBound": 5, "color": rgb(1, 2, 3)}]});
    let relief = json!({"type": "CIMRasterShadedReliefColorizer"});
    type Raster<'a> = (&'a Value, &'a str, &'a str, &'a [&'a str], &'a [&'a str]);
    let rows: [Raster; 8] = [
        (
            &stretched,
            "",
            "stretchType",
            &["None", "Custom", "StandardDeviations", "HistogramEqualize", "MinimumMaximum", "PercentMinimumMaximum"],
            &["DefaultFromSource", "HistogramSpecification", "Count", "ESRI", "SquareRoot", "Logarithm"],
        ),
        (
            &stretched,
            "",
            "resamplingType",
            &["NearestNeighbor", "BilinearInterpolation", "BilinearInterpolationPlus"],
            &[
                "CubicConvolution",
                "Majority",
                "BilinearGaussianBlur",
                "BilinearGaussianBlurPlus",
                "Average",
                "Minimum",
                "Maximum",
                "VectorAverage",
            ],
        ),
        (&polar, "/colorRamp", "interpolationSpace", &["HSV", "HLS", "LAB"], &["RGB", "CMYK", "Gray", "XYZ", "Spot"]),
        (&polar, "/colorRamp", "polarDirection", &["Auto", "Clockwise", "Counterclockwise"], &[]),
        (&classed, "", "normalizationType", &["Nothing"], &["Field", "Log", "PercentOfTotal"]),
        (&relief, "", "hillShadeType", &["Traditional"], &["Multidirectional"]),
        (&relief, "", "scalingType", &["None", "Adjusted"], &[]),
        (&stretched, "", "statsType", &["AreaOfView", "Dataset", "GlobalStats"], &[]),
    ];
    for (v, where_, k, drawn_so, said) in rows {
        for value in drawn_so {
            let (r, notes) = raster(&put(v.clone(), where_, k, value));
            assert!(r.is_some() && notes.is_empty(), "{k} {value}: {notes:?}");
        }
        for value in said.iter().chain(&["Sideways"]) {
            assert!(!raster(&put(v.clone(), where_, k, value)).1.is_empty(), "{k} {value}");
        }
    }

    // Renderers.
    let mark = json!({"type": "CIMSymbolReference", "symbol": anchored});
    let sized = json!({"type": "CIMSimpleRenderer", "symbol": mark, "visualVariables": [
        {"type": "CIMSizeVisualVariable", "field": "POP", "minValue": 1, "maxValue": 9, "minSize": 2, "maxSize": 20}]});
    let turned = json!({"type": "CIMSimpleRenderer", "symbol": mark, "visualVariables": [
        {"type": "CIMRotationVisualVariable", "visualVariableInfoZ": {"type": "CIMVisualVariableInfo", "expression": "[KIND]"}}]});
    let shaded = json!({"type": "CIMClassBreaksRenderer", "classBreakType": "UnclassedColor", "field": "POP",
        "breaks": [{"type": "CIMClassBreak", "upperBound": 9, "symbol": poly(json!([line(1.0, rgb(0, 0, 0), json!([])), fill(rgb(1, 1, 1))]))}],
        "visualVariables": [{"type": "CIMColorVisualVariable", "field": "POP", "minValue": 0, "maxValue": 9, "colorRamp": colours}]});
    let vv = "/visualVariables/0";
    let rows: [(&Value, GeometryType, &str, &str, usize, &[&str], &[&str]); 5] = [
        (&sized, at, vv, "variableType", 0, &["None", "Expression", "Graduated"], &["Random", "Proportional"]),
        (&sized, at, vv, "normalizationType", 0, &["Nothing", "Field", "Log", "PercentOfTotal"], &[]),
        (&sized, at, "", "patch", 0, &["Default"], &["AreaCircle", "Custom"]),
        (&turned, at, vv, "rotationTypeZ", 0, &["Geographic", "Arithmetic"], &[]),
        // (Blended colours are said to be drawn in classes, whatever they are on.)
        (&shaded, area, vv, "polygonSymbolColorTarget", 1, &["Fill", "Outline", "FillOutline"], &[]),
    ];
    for (v, g, where_, k, usual, drawn_so, said) in rows {
        for value in drawn_so {
            let (_, notes) = style(&put(v.clone(), where_, k, value), g);
            assert_eq!(notes.len(), usual, "{k} {value}: {notes:?}");
        }
        for value in said.iter().chain(&["Sideways"]) {
            assert_eq!(style(&put(v.clone(), where_, k, value), g).1.len(), usual + 1, "{k} {value}");
        }
    }
}

#[test]
fn point_symbols_draw_in_levels() {
    let layer = |name: &str, size: f64| {
        let mut l = dot(size);
        l["name"] = json!(name);
        l
    };
    let symbol = json!({"type": "CIMPointSymbol", "symbolLayers": [layer("Core", 4.0), layer("Ring", 8.0)]});
    let of = |on: bool| {
        json!({"type": "CIMFeatureLayer", "renderer": {"type": "CIMSimpleRenderer", "symbol": {"type": "CIMSymbolReference", "symbol": symbol}},
            "symbolLayerDrawing": {"type": "CIMSymbolLayerDrawing", "useSymbolLayerDrawing": on, "symbolLayers": [
                {"type": "CIMSymbolLayerIdentifier", "symbolLayerName": "Core"},
                {"type": "CIMSymbolLayerIdentifier", "symbolLayerName": "Ring"}]}})
    };
    let read = |on: bool| {
        with(&of(on), |v, ctx| {
            let mut style = Style::default();
            renderer::read_layer(v, GeometryType::Point, &mut style, ctx);
            style
        })
    };
    let (levels, notes) = read(true);
    assert!(notes.is_empty(), "{notes:?}");
    assert_eq!(levels.stroke_levels, Some(true));
    let at: Vec<_> = levels.line_strokes.unwrap().iter().map(|s| s.level).collect();
    assert_eq!(at, [Some(0), Some(1)]);
    let (plain, _) = read(false);
    assert_eq!(plain.stroke_levels, Some(false));
    assert!(plain.line_strokes.unwrap().iter().all(|s| s.level.is_none()));
}

#[test]
fn a_value_sizes_points_beside_classes() {
    let point = |size: f64| json!({"type": "CIMPointSymbol", "symbolLayers": [dot(size)]});
    let two = |sizes: Value| {
        json!({"type": "CIMUniqueValueRenderer", "fields": ["KIND"], "visualVariables": [sizes], "groups": [{"type": "CIMUniqueValueGroup",
            "classes": [class("a", "", "A", rgb(1, 2, 3))]}]})
    };
    let mut ranged =
        two(json!({"type": "CIMSizeVisualVariable", "variableType": "Graduated", "field": "POP", "minValue": 1, "maxValue": 9,
        "minSize": 2, "maxSize": 20}));
    ranged["groups"][0]["classes"][0]["symbol"] = json!({"type": "CIMSymbolReference", "symbol": point(6.0)});
    let (s, notes) = style(&ranged, GeometryType::Point);
    assert!(notes.is_empty(), "{notes:?}");
    assert_eq!(s.symbol_by.unwrap().size.unwrap(), format!("(scale_linear(\"POP\", 1, 9, 2, 20)) * {PT:.6}"));
    let step = |to: f64, size: f64| json!({"type": "CIMClassBreak", "upperBound": to, "symbol": {"type": "CIMSymbolReference", "symbol": point(size)}});
    let mut classed = two(json!({"type": "CIMSizeClassBreaksVisualVariable", "variableType": "Graduated", "field": "POP",
        "breaks": [step(5.0, 4.0), step(9.0, 12.0)]}));
    classed["groups"][0]["classes"][0]["symbol"] = json!({"type": "CIMSymbolReference", "symbol": point(6.0)});
    let (s, notes) = style(&classed, GeometryType::Point);
    assert!(notes.is_empty(), "{notes:?}");
    assert!(s.symbol_by.unwrap().size.unwrap().starts_with("(CASE WHEN \"POP\" <= 5 THEN 4 WHEN \"POP\" <= 9 THEN 12 END)"));
    // Without a size to go by, said.
    classed["visualVariables"][0]["breaks"] = json!([]);
    assert_eq!(style(&classed, GeometryType::Point).1.len(), 1);
}

#[test]
fn a_dash_pattern_is_held_at_corners() {
    let with_both = |angle: f64, at_corners: &str, at_ends: &str| {
        let (made, notes) = drawn(
            &path(json!([line(
                1.0,
                rgb(0, 0, 0),
                json!([{"type": "CIMGeometricEffectAddControlPoints", "angleTolerance": angle},
                    {"type": "CIMGeometricEffectDashes", "dashTemplate": [4, 2], "controlPointEnding": at_corners, "lineDashEnding": at_ends}])
            )])),
            GeometryType::Polyline,
        );
        assert!(notes.is_empty(), "{notes:?}");
        made.strokes[0].fit.map(|f| (f.corner, f.corner_ends))
    };
    let with_ends = |angle: f64, at_corners: &str| with_both(angle, at_corners, "NoConstraint");
    use crate::DashEnds;
    assert_eq!(with_ends(120.0, "NoConstraint"), None);
    // A line whose own ends are fitted meets its corners by half dashes unless told otherwise.
    assert_eq!(with_both(45.0, "NoConstraint", "FullPattern"), Some((Some(135.0), DashEnds::HalfDash)));
    assert_eq!(with_both(45.0, "FullGap", "FullPattern"), Some((Some(135.0), DashEnds::FullGap)));
    // Corners of less than 120 degrees: where the line turns by more than 60.
    assert_eq!(with_ends(120.0, "HalfPattern"), Some((Some(60.0), DashEnds::HalfDash)));
    assert_eq!(with_ends(300.0, "HalfGap"), Some((Some(60.0), DashEnds::HalfGap)));
    assert_eq!(with_ends(180.0, "HalfPattern"), None);
}

#[test]
fn a_symbol_that_turns_with_a_turned_map_is_said() {
    let mut poly = poly(json!([{"type": "CIMHatchFill", "enable": true, "rotation": 45, "separation": 5,
        "lineSymbol": path(json!([line(1.0, rgb(0, 0, 0), json!([]))]))["symbol"]}]));
    poly["symbol"]["angleAlignment"] = json!("Map");
    let of = |v: &Value, turned: bool| {
        with(v, |v, ctx| {
            ctx.turned = turned;
            symbol::read(v, GeometryType::Polygon, ctx)
        })
        .1
    };
    assert!(of(&poly, false).is_empty());
    assert_eq!(of(&poly, true).len(), 1);
    poly["symbol"]["angleAlignment"] = json!("Display");
    assert!(of(&poly, true).is_empty());
}

/// A character marker of `font`.
fn sign(font: &str, code: u32) -> Value {
    json!({"type": "CIMSymbolReference", "symbol": {"type": "CIMPointSymbol", "symbolLayers": [
        {"type": "CIMCharacterMarker", "enable": true, "size": 10, "scaleX": 1, "characterIndex": code, "fontFamilyName": font,
         "fontStyleName": "Regular", "symbol": {"type": "CIMPolygonSymbol", "symbolLayers": [fill(rgb(0, 0, 255))]}}]}})
}

#[test]
fn an_installed_symbol_font_draws_its_own_characters() {
    use super::{FontGlyph, GlyphSeg};
    // A font that has one character, a wedge half an em wide.
    fn here(font: &str, bold: bool, code: u32) -> FontGlyph {
        match (font, bold, code) {
            ("Made Up Signs", false, 65) => FontGlyph::Drawn(vec![
                GlyphSeg::Move([-0.25, -0.5]),
                GlyphSeg::Line([0.25, 0.0]),
                GlyphSeg::Line([-0.25, 0.5]),
                GlyphSeg::Close,
            ]),
            ("Made Up Signs", false, 32) => FontGlyph::Drawn(Vec::new()),
            ("Made Up Signs", ..) => FontGlyph::NoCharacter,
            _ => FontGlyph::NotInstalled,
        }
    }
    let read = |font: &str, code: u32, glyphs: Option<super::FindGlyph>| {
        with(&sign(font, code), |v, ctx| {
            ctx.glyphs = glyphs;
            symbol::read(v, GeometryType::Point, ctx)
        })
    };
    let (d, notes) = read("Made Up Signs", 65, Some(here));
    assert_eq!(notes, Vec::<String>::new());
    let Marker::Picture(p) = d.unwrap().symbol.marker else { panic!("a shape") };
    use base64::Engine;
    let svg = String::from_utf8(base64::engine::general_purpose::STANDARD.decode(p.base64()).unwrap()).unwrap();
    // Ten points to the em, y down; filled by its turns, as fonts are.
    assert!(svg.contains(r##"<path d="M-2.5 5L2.5 0L-2.5 -5Z" fill="#0000ff"/>"##), "{svg}");
    let (_, notes) = read("Made Up Signs", 32, Some(here));
    assert!(notes.iter().all(|n| !n.contains("font")), "{notes:?}");
    // What can't be read from the font says which, and why.
    let said = |font: &str, code: u32, glyphs: Option<super::FindGlyph>, what: &str| {
        let (d, notes) = read(font, code, glyphs);
        assert!(d.is_some() && notes.len() == 1 && notes[0].contains(font) && notes[0].contains(what), "{notes:?}");
    };
    said("Made Up Signs", 66, Some(here), "character 66 ");
    // One of no known shape says which it is, the first eight of a document.
    let many = json!((60..70).map(|c| sign("Made Up Signs", c)).collect::<Vec<_>>());
    let (_, notes) = with(&many, |v, ctx| v.as_array().unwrap().iter().filter_map(|v| symbol::read(v, GeometryType::Point, ctx)).count());
    assert!(notes.len() == 9 && notes[0].starts_with("character 60 ") && notes[8].starts_with("other characters "), "{notes:?}");
    said("Wingdings", 108, Some(here), "isn't installed here");
    said("Wingdings", 108, None, "plain shapes");
    said("Wingdings", 108, Some(|_, _, _| FontGlyph::OutOfReach), "browser");
}

#[test]
fn symbols_sized_in_metres_go_by_the_scale_of_a_metre_a_point() {
    let read = |real: bool| {
        let doc = json!({"type": "CIMLayerDocument", "layers": ["CIMPATH=a.json"], "layerDefinitions": [
            {"type": "CIMFeatureLayer", "name": "A", "uRI": "CIMPATH=a.json", "visibility": true, "useRealWorldSymbolSizes": real,
             "featureTable": {"type": "CIMFeatureTable"},
             "renderer": {"type": "CIMSimpleRenderer", "symbol": {"type": "CIMSymbolReference", "symbol": {"type": "CIMLineSymbol",
                "useRealWorldSymbolSizes": real, "symbolLayers": [line(6.0, rgb(0, 0, 0), json!([]))]}}}}]});
        let mut report = Report::default();
        let mut images = |_: &str, _: Option<&crate::qgis::SvgColours>| Err(("", false));
        let maps = read_projects(doc.to_string().as_bytes(), "", &mut images, &mut report).unwrap();
        let said = report.notes.iter().any(|n| n.text.contains("meters"));
        (maps[0].layers[0].style.reference_scale, maps[0].layers[0].style.fixed_labels, said)
    };
    let (scale, fixed, said) = read(true);
    // A line of "6" is 6 m wide: at 1:s it is 6 / s m of paper, 6 points of 0.0254 / 72 m, and
    // RustGIS's scale takes a 96th of an inch to be 0.28 mm: s = 0.75 / 0.00028.
    assert!((scale.unwrap() - 0.75 / 0.000_28).abs() < 1.0, "{scale:?}");
    assert!(fixed && !said);
    assert_eq!(read(false), (None, false, false));
}

#[test]
fn other_values_turned_off_are_not_drawn() {
    let v = |shown: bool| {
        json!({"type": "CIMUniqueValueRenderer", "fields": ["ZONE"], "useDefaultSymbol": true, "isDefaultSymbolVisible": shown,
        "defaultSymbol": poly(json!([fill(rgb(9, 9, 9))])),
        "groups": [{"type": "CIMUniqueValueGroup", "classes": [class("A", "", "First", rgb(1, 2, 3))]}]})
    };
    for shown in [true, false] {
        let (s, notes) = style(&v(shown), GeometryType::Polygon);
        let Some(Renderer::Unique { other_off, .. }) = s.renderer else { panic!() };
        assert!(notes.is_empty() && other_off != shown, "{shown} {notes:?}");
    }
}

#[test]
fn symbols_of_areas_above_every_layer_are_said() {
    let v = |how: &str| {
        json!({"type": "CIMClassBreaksRenderer", "classBreakType": how, "field": "POP",
        "drawGraduatedSymbolsAboveAllLayers": true,
        "breaks": [{"type": "CIMClassBreak", "upperBound": 10, "symbol": poly(json!([fill(rgb(1, 1, 1))]))}]})
    };
    let said = |how: &str, g| style(&v(how), g).1.iter().any(|n| n.contains("above every layer"));
    assert!(said("GraduatedSymbol", GeometryType::Polygon));
    assert!(!said("GraduatedColor", GeometryType::Polygon) && !said("GraduatedSymbol", GeometryType::Point));
}
