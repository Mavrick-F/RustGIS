//! Internal layout anchor tests.

use super::layout_anchor_fixture::{update, with_rectangle};
use super::{Session, Value, json};

#[test]
fn saved_commands_that_anchor_require_it_an_update_too_and_a_removal_doesnt() {
    use crate::project::{ModelStep, model_capabilities};
    let needs = |tool: &str, params: Value| model_capabilities(&[ModelStep { tool: tool.into(), params }], None);
    let anchor = json!({"frame": 1, "lon": 0, "lat": 0});
    assert!(needs("layout.addElement", json!({"kind": "text", "anchor": anchor})).contains(&"layout-element-anchor"));
    assert!(!needs("layout.addElement", json!({"kind": "text"})).contains(&"layout-element-anchor"));
    assert!(needs("layout.update", json!({"element": 2, "anchor": anchor})).contains(&"layout-element-anchor"));
    assert!(!needs("layout.update", json!({"element": 2, "anchor": null})).contains(&"layout-element-anchor"));
    let script = format!("layout.addElement {}", json!({"kind": "text", "anchor": anchor}));
    assert!(needs("script.run", json!({"script": script})).contains(&"layout-element-anchor"));
}

#[test]
fn a_series_index_that_cant_be_read_loses_only_the_texts_that_read_the_page() {
    let (mut s, frame, _) = with_rectangle();
    s.run("layout.update", &json!({"element": frame, "center": [0, 0], "scale": 1_000_000})).unwrap();
    let mut shops = rustgis_data::Dataset::new("Shops", rustgis_data::GeometryType::Point, Vec::new());
    shops.push(Some(rustgis_data::Geometry::Point(rustgis_data::Coord::new(0.0, 0.0))), Vec::new());
    s.map_mut().add_dataset(shops);
    s.run("layout.series", &json!({"layer": "Shops"})).unwrap();
    let add = |s: &mut Session, text: &str, w: u32| {
        let id = s.run("layout.addElement", &json!({"kind": "text", "text": text, "x": 10, "y": 10, "w": w, "h": 10})).unwrap()["element"]
            .as_u64()
            .unwrap();
        update(s, id, json!({"anchor": {"frame": frame, "lon": 0, "lat": 0}})).unwrap();
        id
    };
    // Both stand on the frame's middle and run past the page, one reading the page's number.
    let (plain, paged) = (add(&mut s, "A label", 700), add(&mut s, "Page {page}", 700));
    // The index is windowed: the series can't be read whole.
    for layer in s.project.maps.iter_mut().flat_map(|m| m.layers.iter_mut()).filter(|l| l.name == "Shops") {
        layer.dataset.windowed = true;
    }
    let li = s.project.layouts.len() - 1;
    let mark = s.notice_mark();
    let losses = crate::cmd::layout::text_fit_losses(&mut s, li, &[plain as u32, paged as u32]);
    let measured: Vec<u32> = losses.iter().map(|l| l.id).collect();
    assert_eq!(measured, [plain as u32], "the plain text is measured, the one reading the page isn't: {:?}", s.notices);
    let said = s.notices_since(mark).iter().filter(|n| n.text.contains("Shops")).count();
    assert_eq!(said, 1, "the index is said once: {:?}", s.notices);
}
