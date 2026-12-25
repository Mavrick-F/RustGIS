//! Legends and scale bars with sizes of their own ([`LegendSpacing`], [`ScaleMarks`]), the solid
//! north arrow.

use super::*;
use rustgis_map::layout::{LegendSpacing, ScaleMarks};

/// The rows of `pm` with ink, as runs of pixels.
fn runs(pm: &Pixmap, xs: std::ops::Range<u32>) -> Vec<(u32, u32)> {
    let ink = |y: u32| xs.clone().any(|x| pm.pixel(x, y).is_some_and(|p| p.red() < 128 || p.green() < 128));
    let mut out: Vec<(u32, u32)> = Vec::new();
    for y in (0..pm.height()).filter(|y| ink(*y)) {
        match out.last_mut() {
            Some((_, end)) if *end + 1 == y => *end = y,
            _ => out.push((y, y)),
        }
    }
    out
}

fn drawn(map: &Map, spacing: &LegendSpacing, names: bool) -> Pixmap {
    let mut pm = Pixmap::new(300, 300).unwrap();
    pm.fill(tiny_skia::Color::WHITE);
    let opts = LegendOptions { spacing: Some(spacing), ..opts(names) };
    crate::canvas::with_canvas(&mut pm, |c| legend(c, Rect::from_xywh(0.0, 0.0, 300.0, 300.0).unwrap(), map, ("", 1), None, opts, 1.0));
    pm
}

fn two_layers() -> Map {
    let red = Rgba::rgb(255, 0, 0);
    let fill = rustgis_map::Symbol { fill: red, stroke_width: 0.0, ..rustgis_map::Symbol::default_for(GeometryType::Polygon, 0) };
    let mut map = Map::new("Map");
    for name in ["Parks", "Lakes"] {
        let id = map.add_dataset(rustgis_data::Dataset::new(name, GeometryType::Polygon, Vec::new()));
        map.layer_mut(id).unwrap().renderer = rustgis_map::Renderer::Single(fill);
    }
    map
}

#[test]
fn a_legends_layers_stand_apart_as_given() {
    let map = two_layers();
    let own = LegendSpacing { text_size: rustgis_map::layout::LEGEND_TEXT_PT, ..Default::default() };
    let near = runs(&drawn(&map, &own, true), 0..12);
    let far = runs(&drawn(&map, &LegendSpacing { item: 23.0, ..own }, true), 0..12);
    assert_eq!((near.len(), far.len()), (2, 2));
    // 18 points of 1/72 inch are 24 pixels.
    assert!((far[1].0 - near[1].0).abs_diff(24) <= 1, "{near:?} {far:?}");
}

#[test]
fn a_scale_bars_marks_are_as_tall_as_given() {
    let bar = |division: f64| {
        let marks = Some(ScaleMarks { division, subdivision: 0.0, ..Default::default() });
        let pm = draw_bar(&BarOptions { marks, divisions: 2, style: ScaleBarStyle::Line, ..BarOptions::default() }, 300);
        // The line and the marks on it, under the numbers.
        runs(&pm, 0..pm.width()).last().map(|(a, b)| b - a).unwrap()
    };
    assert!((bar(15.0) - bar(7.5)).abs_diff(10) <= 1);
}

#[test]
fn a_group_is_named_over_its_first_layer_and_a_bare_one_is_its_patch() {
    let map = two_layers();
    let own = LegendSpacing { text_size: rustgis_map::layout::LEGEND_TEXT_PT, ..Default::default() };
    let before = drawn(&map, &own, true);
    let grouped = drawn(&map, &LegendSpacing { groups: vec![("Parks".into(), "Land".into())], ..own.clone() }, true);
    let last = |pm: &Pixmap| runs(pm, 0..12).last().unwrap().1;
    assert!(last(&grouped) > last(&before) + 10);
    let bare = drawn(&map, &LegendSpacing { bare: vec!["Parks".into(), "Lakes".into()], ..own }, true);
    // Past the patches there is no ink.
    let right = |pm: &Pixmap| (0..300).rev().find(|x| !runs(pm, *x..*x + 1).is_empty()).unwrap();
    assert!(right(&bare) + 10 < right(&before), "{} {}", right(&bare), right(&before));
}
