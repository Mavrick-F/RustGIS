//! What the try-it page calls: opens an ArcGIS Pro file in a session, draws it, and gives the
//! loss report. The same code runs natively (tests) and in the browser.

mod sample;

use rustgis_engine::{Project, Session};
use serde_json::{Value, json};

/// A file open in the page.
pub struct Opened {
    session: Session,
    /// The import command's answer: the layers and the notes.
    pub answer: Value,
}

/// Opens `bytes`, a file named `name`. Layers whose data isn't in it get made-up features.
pub fn open(name: &str, bytes: &[u8]) -> Result<Opened, String> {
    use base64::Engine;
    let mut session = Session::new(Project::default());
    let data = base64::engine::general_purpose::STANDARD.encode(bytes);
    let answer = session.run("project.importArcgis", &json!({"data": data, "name": name})).map_err(|e| e.to_string())?;
    let map = session.map_mut();
    let mut made_up = Vec::new();
    for layer in &mut map.layers {
        if layer.raster.is_none() && layer.dataset.features.is_empty() {
            sample::fill(&mut layer.dataset, &mut layer.renderer);
            layer.source = None;
            layer.definition_query = None;
            (layer.min_scale, layer.max_scale) = (None, None);
            layer.reference_scale = None;
            made_up.push(layer.name.clone());
        }
    }
    if !made_up.is_empty() {
        session.run("map.fullExtent", &Value::Null).map_err(|e| e.to_string())?;
    }
    let mut answer = answer;
    if let Value::Object(o) = &mut answer {
        o.insert("madeUp".into(), json!(made_up));
    }
    Ok(Opened { session, answer })
}

impl Opened {
    /// The map as a PNG `width` by `height` points at `dpi`.
    pub fn draw(&mut self, width: f64, height: f64, dpi: f64) -> Result<Vec<u8>, String> {
        rustgis_engine::cmd::share::map_png(&mut self.session, Some(width), Some(height), Some(dpi))
    }
}

#[cfg(target_arch = "wasm32")]
mod page {
    use wasm_bindgen::prelude::*;

    #[wasm_bindgen]
    pub struct Map(super::Opened);

    #[wasm_bindgen]
    impl Map {
        /// Opens a file; throws why it doesn't open.
        #[wasm_bindgen(constructor)]
        pub fn new(name: &str, bytes: &[u8]) -> Result<Map, String> {
            super::open(name, bytes).map(Map)
        }

        /// The import's answer as JSON text.
        pub fn answer(&self) -> String {
            self.0.answer.to_string()
        }

        pub fn draw(&mut self, width: f64, height: f64, dpi: f64) -> Result<Vec<u8>, String> {
            self.0.draw(width, height, dpi)
        }
    }
}
