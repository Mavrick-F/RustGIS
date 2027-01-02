//! Shared setup for tests that anchor layout elements.

use super::{Session, world};
use serde_json::{Value, json};

/// A map layout with a rectangle on it: the layout's frame and the rectangle's id.
pub fn with_rectangle() -> (Session, u32, u64) {
    let mut s = world();
    s.run("layout.new", &json!({"template": "map"})).unwrap();
    let frame = s.project.layouts[0].first_frame().unwrap();
    let id = s.run("layout.addElement", &json!({"kind": "rectangle"})).unwrap()["element"].as_u64().unwrap();
    (s, frame, id)
}

pub fn update(s: &mut Session, id: u64, mut params: Value) -> Result<Value, String> {
    params["element"] = json!(id);
    s.run("layout.update", &params)
}
