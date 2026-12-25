//! The colours raster colorizers give cells, end to end: what the CIM spec's raster colorizers
//! (`CIMImageLayers.md`), its enumeration `RasterStretchType` and its colour ramps (`CIMColor.md`)
//! say, worked out by hand. No picture of Esri's stands behind them.

use std::collections::HashMap;

use super::*;
use crate::Rgba;
use crate::raster::{Colorizer, RasterRenderer, RasterStyle};
use rustgis_data::raster::{ColorHint, Crs, GeoTransform, Raster};
use serde_json::json;

/// The style `v` is read as, with its notes; `look` finds attribute tables.
fn read(v: &Value, look: Option<&mut (dyn LookUp + '_)>) -> (Option<RasterStyle>, Vec<String>) {
    let mut report = Report::default();
    let mut images = |_: &str, _: Option<&crate::qgis::SvgColours>| Err(("", false));
    let mut ctx = Ctx::new("", &mut images, &mut report);
    ctx.look = look;
    ctx.raster = Some(Source::File { path: "land.tif".into(), layer: None, subset: None, ignored: Vec::new() });
    let mut style = Style::default();
    raster::read(v, &mut style, &mut ctx);
    (style.raster, report.notes.iter().map(|n| n.text.clone()).collect())
}

/// What `v` colours each of `cells`, `None` where they are clear: read without a note.
fn colours(v: &Value, cells: &[f32]) -> Vec<Option<[u8; 4]>> {
    let (style, notes) = read(v, None);
    assert!(notes.is_empty(), "{notes:?}");
    let style = style.unwrap();
    let place = GeoTransform { origin_x: 0.0, origin_y: 1.0, pixel_width: 1.0, pixel_height: -1.0 };
    let band = cells.to_vec();
    let raster = Raster::new("r", cells.len() as u32, 1, vec![band], place, Crs::LonLat, None, ColorHint::Gray, "Float32").unwrap();
    let c = Colorizer::new(&style, &raster, None);
    cells.iter().map(|v| if style.mask.hides(*v) { None } else { c.color(&[*v], None) }).collect()
}

fn grays(v: &Value, cells: &[f32]) -> Vec<u8> {
    colours(v, cells)
        .into_iter()
        .map(|c| c.unwrap())
        .inspect(|c| assert!(c[0] == c[1] && c[1] == c[2] && c[3] == 255))
        .map(|c| c[0])
        .collect()
}

fn rgb(c: [u8; 3]) -> Value {
    json!({"type": "CIMRGBColor", "values": [c[0], c[1], c[2], 100]})
}

fn ramp(from: [u8; 3], to: [u8; 3]) -> Value {
    json!({"type": "CIMLinearContinuousColorRamp", "fromColor": rgb(from), "toColor": rgb(to)})
}

/// A stretch from black to white of a raster from 0 to 200 of mean 100 and deviation 20.
///
/// Its middle gray is CIELAB's L* 50, luminance ((50 + 16) / 116)^3 = 0.18419, which ArcGIS's
/// ramps write with a gamma of 1.8: 0.18419^(1 / 1.8) * 255 = 99.6. A quarter along, L* 25 is
/// 0.04416 and 45.1.
fn stretched(more: Value) -> Value {
    let mut v = json!({"type": "CIMRasterStretchColorizer", "colorRamp": ramp([0, 0, 0], [255, 255, 255]), "statsType": "Dataset",
        "stretchStats": {"type": "StatsHistogram", "min": 0, "max": 200, "mean": 100, "stddev": 20, "limitMin": 0, "limitMax": 200,
            "histogram": [2, 8, 10, 10, 20, 20, 10, 10, 8, 2]}});
    v.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
    v
}

/// `MinimumMaximum`: the statistics' least value is the ramp's start and their greatest its end.
#[test]
fn a_minimum_maximum_stretch_runs_from_end_to_end() {
    let v = stretched(json!({"stretchType": "MinimumMaximum"}));
    assert_eq!(grays(&v, &[0.0, 50.0, 100.0, 200.0]), [0, 45, 100, 255]);
    // `invert`: from the other end.
    let v = stretched(json!({"stretchType": "MinimumMaximum", "invert": true}));
    assert_eq!(grays(&v, &[0.0, 100.0, 150.0, 200.0]), [255, 100, 45, 0]);
    // `useCustomStretchMinMax`: between the numbers given.
    let v = stretched(
        json!({"stretchType": "MinimumMaximum", "useCustomStretchMinMax": true, "customStretchMin": 100, "customStretchMax": 180}),
    );
    assert_eq!(grays(&v, &[90.0, 120.0, 140.0, 190.0]), [0, 45, 100, 255]);
}

/// `StandardDeviations`: `standardDeviationParam` deviations each side of the mean, 100 - 2 * 20 to
/// 100 + 2 * 20, and values past them in the end colours.
#[test]
fn a_deviation_stretch_runs_that_many_each_side_of_the_mean() {
    let v = stretched(json!({"stretchType": "StandardDeviations", "standardDeviationParam": 2}));
    assert_eq!(grays(&v, &[20.0, 60.0, 80.0, 100.0, 140.0, 199.0]), [0, 0, 45, 100, 255, 255]);
}

/// `PercentMinimumMaximum`: `minPercent` of the cells below and `maxPercent` above are cut off. Of
/// the histogram's 100 cells the first bin (0 to 20) holds 2 and the second brings them past 2:
/// from its middle, 30, to the like at the other end, 170.
#[test]
fn a_percent_clip_cuts_its_share_of_the_histogram() {
    let v = stretched(json!({"stretchType": "PercentMinimumMaximum", "minPercent": 2, "maxPercent": 2}));
    assert_eq!(grays(&v, &[10.0, 30.0, 65.0, 100.0, 170.0, 200.0]), [0, 0, 45, 100, 255, 255]);
}

/// `gammaValue`: a value t of the way along goes t^(1 / gamma) along the ramp. With 2, a quarter
/// goes halfway and a sixteenth a quarter.
#[test]
fn a_gamma_bends_the_way_along_the_ramp() {
    let v = stretched(json!({"stretchType": "MinimumMaximum", "useGammaStretch": true, "gammaValue": 2}));
    assert_eq!(grays(&v, &[0.0, 12.5, 50.0, 200.0]), [0, 45, 100, 255]);
    let v = stretched(json!({"stretchType": "MinimumMaximum", "useGammaStretch": true, "gammaValue": 2, "invert": true}));
    assert_eq!(grays(&v, &[0.0, 50.0, 112.5, 200.0]), [255, 100, 45, 0]);
    // Not used, it is only written down.
    let v = stretched(json!({"stretchType": "MinimumMaximum", "gammaValue": 2}));
    assert_eq!(grays(&v, &[50.0]), [45]);
}

/// `CIMRasterClassifyColorizer`: a class holds the values above the last one's `upperBound` up to
/// its own; those below `minimumBreak` or past the last have no colour.
#[test]
fn a_class_holds_its_upper_bound() {
    let class = |to: f64, c: [u8; 3]| json!({"type": "CIMRasterClassBreak", "upperBound": to, "color": rgb(c)});
    let v = json!({"type": "CIMRasterClassifyColorizer", "field": "Value", "minimumBreak": 1,
        "classBreaks": [class(5.0, [10, 20, 30]), class(9.0, [40, 50, 60])]});
    let (a, b) = (Some([10, 20, 30, 255]), Some([40, 50, 60, 255]));
    assert_eq!(colours(&v, &[0.5, 1.0, 5.0, 5.1, 9.0, 9.1]), [None, a, a, b, b, None]);
}

/// `CIMRasterUniqueValueColorizer`: each of a class's `values` in its colour, no other in any.
#[test]
fn a_unique_value_is_drawn_and_no_other() {
    let class = |values: &[&str], c: [u8; 3]| json!({"type": "CIMRasterUniqueValueClass", "values": values, "color": rgb(c)});
    let groups = json!([{"type": "CIMRasterUniqueValueGroup", "classes": [class(&["1", "3"], [10, 20, 30]), class(&["2"], [40, 50, 60])]}]);
    let v = json!({"type": "CIMRasterUniqueValueColorizer", "fieldName": "Value", "groups": groups});
    let (a, b) = (Some([10, 20, 30, 255]), Some([40, 50, 60, 255]));
    assert_eq!(colours(&v, &[1.0, 2.0, 3.0, 4.0]), [a, b, a, None]);
}

struct Tables(HashMap<String, Vec<f64>>);

impl LookUp for Tables {
    fn codes(&mut self, _: &Source) -> Option<rustgis_data::arcade::Codes> {
        None
    }

    fn cells(&mut self, source: &Source, field: &str) -> Option<HashMap<String, Vec<f64>>> {
        (matches!(source, Source::File { path, .. } if path == "land.tif") && field == "COVER").then(|| self.0.clone())
    }
}

/// `fieldName` a field of the raster's attribute table: a class takes the cells of its rows there.
#[test]
fn classes_by_a_table_take_the_cells_of_their_rows() {
    let class = |values: Value, c: [u8; 3]| json!({"type": "CIMRasterUniqueValueClass", "values": values, "label": "", "color": rgb(c)});
    let groups = json!([{"type": "CIMRasterUniqueValueGroup", "classes": [
        class(json!(["Wood"]), [1, 1, 1]), class(json!(["Lake "]), [2, 2, 2]), class(json!(["Nowhere"]), [3, 3, 3])]}]);
    let mut v = json!({"type": "CIMRasterUniqueValueColorizer", "fieldName": "COVER", "groups": groups});
    let mut tables = Tables([("Wood", vec![7.0, 4.0]), ("Lake", vec![5.0])].map(|(k, v)| (k.to_string(), v)).into());
    let (r, notes) = read(&v, Some(&mut tables));
    assert!(notes.is_empty(), "{notes:?}");
    let Some(RasterRenderer::UniqueValues { values, .. }) = r.map(|r| r.renderer) else { panic!() };
    let gray = |n: u8| Rgba::rgb(n, n, n);
    assert_eq!(values, [(4.0, gray(1)), (5.0, gray(2)), (7.0, gray(1))]);
    // A number is one however it is written.
    v["fieldName"] = json!("CODE");
    v["groups"][0]["classes"] = json!([class(json!(["10"]), [1, 1, 1])]);
    assert!(read(&v, Some(&mut tables)).1.iter().any(|n| n.contains("CODE") && n.contains("isn't found")));
    v["fieldName"] = json!("COVER");
    let mut numbers = Tables([(table_value(" 10.00"), vec![3.0])].into());
    assert!(matches!(read(&v, Some(&mut numbers)).0.unwrap().renderer, RasterRenderer::UniqueValues { values, .. } if values[0].0 == 3.0));
    // Without the table, by name there is nothing to draw, and that is said.
    v["groups"][0]["classes"] = json!([class(json!(["Wood"]), [1, 1, 1])]);
    let (r, notes) = read(&v, None);
    assert!(r.is_none() && notes.len() == 1 && notes[0].contains("COVER"), "{notes:?}");
}

/// The colour ramps of `CIMColor.md`, each a quarter, half and three quarters along.
#[test]
fn ramps_run_through_their_own_colour_space() {
    let at = |ramp: Value| {
        let v = stretched(json!({"stretchType": "MinimumMaximum", "colorRamp": ramp}));
        colours(&v, &[50.0, 100.0, 150.0]).into_iter().map(|c| c.map(|[r, g, b, _]| [r, g, b]).unwrap()).collect::<Vec<_>>()
    };
    let hsv = |h: f64| json!({"type": "CIMHSVColor", "values": [h, 100, 100, 100]});
    let round = |from: f64, to: f64, turn: &str| {
        at(json!({"type": "CIMPolarContinuousColorRamp", "fromColor": hsv(from), "toColor": hsv(to), "interpolationSpace": "HSV",
            "polarDirection": turn}))
    };
    // Hues 0 to 120 by way of 30, 60 and 90: the shorter way round, which is hues' own direction.
    let short = [[255, 128, 0], [255, 255, 0], [128, 255, 0]];
    assert_eq!(round(0.0, 120.0, "Auto"), short);
    // 0 to 240 the shorter way goes down: 330, 300, 270.
    assert_eq!(round(0.0, 240.0, "Auto"), [[255, 0, 128], [255, 0, 255], [128, 0, 255]]);
    // Told which way, one of the two goes the long way: 60, 120, 180.
    let long = [[255, 255, 0], [0, 255, 0], [0, 255, 255]];
    let ways = [round(0.0, 240.0, "Clockwise"), round(0.0, 240.0, "Counterclockwise")];
    assert!(ways.iter().any(|w| *w == long) && ways[0] != ways[1], "{ways:?}");
    // Two parts weighed 1 to 3 meet a quarter along; the second is a third and two thirds along
    // at a half and three quarters. Gray 1/3 along is L* 33.3 (0.07706: 61.3), 2/3 L* 66.7 (0.36201: 145.0).
    let parts = json!([ramp([0, 0, 0], [0, 0, 0]), ramp([0, 0, 0], [255, 255, 255])]);
    let found = at(json!({"type": "CIMMultipartColorRamp", "colorRamps": parts, "weights": [1, 3]}));
    for (c, to) in found.iter().zip([0u8, 61, 145]) {
        assert!(c.iter().all(|v| v.abs_diff(to) <= 1), "{found:?}");
    }
}
