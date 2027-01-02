use crate::common::{new_session, world};
use rustgis_engine::{Project, Session};
use serde_json::{Value, json};

/// `labels.placement` perpendicular (#2263): square to a line or polygon layer by name, its side
/// kept when the layer changes, its layer followed through a rename; refused without a layer to
/// be square to, or with a point layer; a distance out of range held to it, and said.
#[test]
fn cities_are_placed_square_to_a_line_layer() {
    let mut s = world();
    let class = |s: &Session| s.map().layer_by_name("Cities").unwrap().labels.default.clone();
    assert!(s.run("labels.placement", &json!({"layer": "Cities", "position": "perpendicular"})).is_err(), "no line");
    assert!(s.run("labels.placement", &json!({"layer": "Cities", "position": "perpendicular", "to": {"layer": "Cities"}})).is_err());
    assert!(s.run("labels.placement", &json!({"layer": "Cities", "position": "perpendicular", "to": {"layer": "Nowhere"}})).is_err());
    assert!(s.run("labels.placement", &json!({"layer": "Cities", "side": "left"})).is_err(), "side without a line");
    let mark = s.notice_mark();
    s.run(
        "labels.placement",
        &json!({"layer": "Cities", "position": "perpendicular", "to": {"layer": "rivers", "within": 900}, "side": "left"}),
    )
    .unwrap();
    assert!(s.notices_since(mark).iter().any(|n| n.text.contains("within 900 points adjusted to 500")));
    let c = class(&s);
    let to = c.square_to.clone().unwrap();
    assert_eq!(
        (c.placement, to.layer.as_str(), to.within, to.side),
        (rustgis_engine::map::LabelPlacement::Perpendicular, "Rivers", 500.0, rustgis_engine::map::SquareSide::Left)
    );
    s.run("labels.placement", &json!({"layer": "Cities", "to": {"layer": "Countries"}})).unwrap();
    let to = class(&s).square_to.unwrap();
    assert_eq!((to.layer.as_str(), to.within, to.side), ("Countries", 20.0, rustgis_engine::map::SquareSide::Left));
    s.run("layer.rename", &json!({"layer": "Countries", "name": "Nations"})).unwrap();
    assert_eq!(class(&s).square_to.unwrap().layer, "Nations");
    assert!(s.run("labels.placement", &json!({"layer": "Cities", "side": "up"})).is_err());
    // Saved and read back with the project.
    let back: rustgis_engine::map::LabelClass = serde_json::from_value(serde_json::to_value(class(&s)).unwrap()).unwrap();
    assert_eq!(back, class(&s));
    // Its line taken away while it stays perpendicular: refused, the class as it was; with a new
    // position given, taken.
    let before = class(&s);
    let err = s.run("labels.placement", &json!({"layer": "Cities", "to": null})).unwrap_err();
    assert!(err.contains("perpendicular needs a line"), "{err}");
    assert_eq!(class(&s), before);
    // Its line unread (as a project saved so opens): labelled as auto, and other edits taken.
    s.map_mut().layers.iter_mut().find(|l| l.name == "Cities").unwrap().labels.default.square_to = None;
    s.run("labels.placement", &json!({"layer": "Cities", "offset": [2, 0]})).unwrap();
    // Placed elsewhere and cleared.
    s.run("labels.placement", &json!({"layer": "Cities", "position": "above", "to": null})).unwrap();
    assert_eq!(class(&s).square_to, None);
}

/// Two layers whose only features have the same id, each with a locked label and a line anchor.
fn two_locked_layers() -> (Session, u32, u32) {
    use rustgis_data::{Dataset, Field, FieldType, Geometry, GeometryType, Value as V};
    let mut s = new_session(Project::default());
    let mut layer = |name: &str| {
        let mut d = Dataset::new(name, GeometryType::Point, vec![Field::new("name", FieldType::Text)]);
        d.push(Some(Geometry::Point(rustgis_geom::Coord::new(0.0, 0.0))), vec![V::Text(name.into())]);
        s.map_mut().add_dataset(d)
    };
    let (a, b) = (layer("A"), layer("B"));
    let keys = [(a, 1, 0, 0), (b, 1, 0, 0)];
    s.map_mut().label_lock = Some(keys.map(|k| (k, Default::default())).to_vec());
    s.map_mut().label_lock_line_anchors = keys.map(|k| (k, Default::default())).into_iter().collect();
    (s, a, b)
}

/// The layers a map's lock and line anchors name, each sorted.
fn locked_layers(s: &Session) -> (Vec<u32>, Vec<u32>) {
    let mut lock: Vec<u32> = s.map().label_lock.iter().flatten().map(|((l, ..), _)| *l).collect();
    let mut anchors: Vec<u32> = s.map().label_lock_line_anchors.keys().map(|(l, ..)| *l).collect();
    lock.sort_unstable();
    anchors.sort_unstable();
    (lock, anchors)
}

/// A removed layer's locked labels and line anchors go with it, and only its own; undo brings them
/// back.
#[test]
fn a_removed_layers_locked_labels_go_with_it() {
    let (mut s, a, b) = two_locked_layers();
    s.run("layer.remove", &json!({"layer": a})).unwrap();
    assert_eq!(locked_layers(&s), (vec![b], vec![b]));
    s.run("edit.undo", &Value::Null).unwrap();
    assert_eq!(locked_layers(&s), (vec![a, b], vec![a, b]));
    s.run("edit.redo", &Value::Null).unwrap();
    assert_eq!(locked_layers(&s), (vec![b], vec![b]));
    // The last locked layer gone, the lock holds, with nothing in it.
    s.run("layer.remove", &json!({"layer": b})).unwrap();
    assert!(s.map().label_lock.as_ref().is_some_and(Vec::is_empty));
    assert!(s.map().label_lock_line_anchors.is_empty());
}

/// A deleted feature's lock entry and line anchor go with it, not those of another layer's feature
/// with the same id; undo brings them back.
#[test]
fn a_deleted_feature_leaves_another_layers_lock_alone() {
    let (mut s, a, b) = two_locked_layers();
    s.map_mut().layer_mut(a).unwrap().selection = vec![0];
    s.run("edit.delete", &Value::Null).unwrap();
    assert_eq!(locked_layers(&s), (vec![b], vec![b]));
    s.run("edit.undo", &Value::Null).unwrap();
    assert_eq!(locked_layers(&s), (vec![a, b], vec![a, b]));
    s.run("edit.redo", &Value::Null).unwrap();
    assert_eq!(locked_layers(&s), (vec![b], vec![b]));
}
