//! Unique values drawn class by class ([`rustgis_map::ClassOrder`]).

use super::*;
use rustgis_data::{Dataset, Field, FieldType, Value};
use rustgis_map::{ClassOrder, Ramp, Renderer};

/// The colour at the middle of three features of classes `a`, `b` and none at one place, in the
/// order `rows` gives them.
fn top(rows: [&str; 3], order: ClassOrder) -> (u8, u8, u8) {
    let mut ds = Dataset::new("d", GeometryType::Point, vec![Field::new("KIND", FieldType::Text)]);
    for kind in rows {
        ds.push(Some(Geometry::Point(Coord::new(0.0, 0.0))), vec![Value::Text(kind.into())]);
    }
    let dot = |r, g, b| Symbol { fill: Rgba::rgb(r, g, b), stroke_width: 0.0, size: 20.0, ..Symbol::default_for(GeometryType::Point, 0) };
    let mut l = rustgis_map::Layer::new(1, ds);
    l.renderer = Renderer::Unique {
        field: "KIND".into(),
        classes: vec![("a".into(), dot(255, 0, 0)), ("b".into(), dot(0, 255, 0))],
        other: dot(0, 0, 255),
        ramp: Ramp::default(),
        class_labels: Default::default(),
        other_label: None,
        class_strokes: Default::default(),
        other_strokes: Vec::new(),
        class_fills: Default::default(),
        other_fills: Vec::new(),
        expression: None,
        keep_order: false,
        off: Default::default(),
        other_off: false,
    };
    l.class_order = order;
    let mut m = Map::new("m");
    m.layers.push(l);
    let view = View { width: 40.0, height: 40.0, pixels_per_point: 1.0, camera: Camera::new(Coord::new(0.0, 0.0), 10.0), sky: false };
    let r = render(&mut m, &view).unwrap();
    let p = r.pixmap.pixels()[20 * 40 + 20];
    (p.red(), p.green(), p.blue())
}

#[test]
fn classes_draw_in_their_order_whatever_the_features() {
    let (a, b, other) = ((255, 0, 0), (0, 255, 0), (0, 0, 255));
    for rows in [["a", "b", "z"], ["b", "z", "a"], ["z", "a", "b"]] {
        assert_eq!(top(rows, ClassOrder::LastOnTop), b, "{rows:?}");
        assert_eq!(top(rows, ClassOrder::FirstOnTop), a, "{rows:?}");
    }
    assert_eq!(top(["a", "b", "z"], ClassOrder::Features), other);
    // One class alone keeps its features' order, and those of none lie under it.
    assert_eq!(top(["b", "z", "z"], ClassOrder::FirstOnTop), b);
}
