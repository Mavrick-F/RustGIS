//! Draws comparison cases (an ArcGIS layer file, service or web map with its data, and the view
//! ArcGIS drew) for a scorer to compare with ArcGIS's own drawing of the same view:
//! `cargo run -p rustgis-tryit --example draw_cases -- <cases> <out> [<part of an id>]`.
//!
//! `<cases>/manifest.json` lists the cases. Each folder has a `case.json`: `input`, `data` (the file
//! of each layer's features), `extent` in EPSG `wkid`, and `size` in pixels at 96 dpi. Writes
//! `<out>/<id>.png` at four times the size without labels, `<out>/<id>.pdf` with them where the case
//! has any, and `<out>/<id>.notes.json`, what the import said it lost.

use std::path::Path;

use rustgis_engine::{Project, Session};
use rustgis_geom::{Coord, Extent};
use serde_json::{Value, json};

type Res<T> = Result<T, String>;

fn read(path: &Path) -> Res<Value> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))
}

/// A service's or web map's layers with their features, as one feature collection, bottom first.
fn collection(dir: &Path, case: &Value) -> Res<Value> {
    let service = case["tier"] == "service";
    let root = read(&dir.join(if service { "service.json" } else { "webmap.json" }))?;
    let mut layers = Vec::new();
    for (i, d) in case["data"].as_array().into_iter().flatten().enumerate() {
        let file = d["file"].as_str().unwrap_or_default();
        let mut set = read(&dir.join(file))?;
        let (place, mut def) = if service {
            let all = root["layers"].as_array().cloned().unwrap_or_default();
            let at = all.iter().position(|l| l["id"] == d["layer"]).ok_or("no such layer")?;
            (all.len() - at, all[at].clone())
        } else {
            (i, read(&dir.join(file.replace(".json", ".definition.json")))?)
        };
        for k in ["definitionExpression", "parentLayer", "subLayers"] {
            if let Some(o) = def.as_object_mut() {
                o.remove(k);
            }
        }
        if set["spatialReference"].is_null() {
            set["spatialReference"] = json!({"wkid": case["wkid"]});
        }
        if set["fields"].as_array().is_none_or(Vec::is_empty) {
            set["fields"] = def["fields"].clone();
        }
        def["defaultVisibility"] = json!(true);
        let mut layer = json!({"title": def["name"], "visibility": true,
            "featureCollection": {"layers": [{"layerDefinition": def, "featureSet": set}]}});
        // What the map says of the layer itself.
        let over = d["layer"].as_str().and_then(|id| layer_of(&root["operationalLayers"], id));
        for k in ["opacity", "blendMode", "effect"] {
            if let Some(v) = over.and_then(|o| o.get(k)) {
                layer[k] = v.clone();
            }
        }
        layers.push((place, layer));
    }
    layers.sort_by_key(|l| l.0);
    let layers: Vec<_> = layers.into_iter().map(|l| l.1).collect();
    Ok(json!({"operationalLayers": layers, "baseMap": {"baseMapLayers": []}, "spatialReference": {"wkid": case["wkid"]}}))
}

/// The web map's layer of an id, in its groups too.
fn layer_of<'v>(layers: &'v Value, id: &str) -> Option<&'v Value> {
    layers.as_array()?.iter().find_map(|l| if l["id"] == id { Some(l) } else { layer_of(&l["layers"], id) })
}

fn draw(dir: &Path, out: &Path, id: &str) -> Res<()> {
    let case = read(&dir.join("case.json"))?;
    let mut s = Session::new(Project::default());
    let answer = if case["input"] == "layer.lyrx" {
        let text = std::fs::read_to_string(dir.join("layer.lyrx")).map_err(|e| e.to_string())?;
        let answer = s.run("project.importArcgis", &json!({"text": text, "name": "layer.lyrx"})).map_err(|e| e.to_string())?;
        let data = std::fs::read_to_string(dir.join("data.geojson")).map_err(|e| e.to_string())?;
        s.run("layer.addDataText", &json!({"fileName": "data.geojson", "text": data})).map_err(|e| e.to_string())?;
        let added = s.active_layer.ok_or("no data layer")?;
        let map = s.map_mut();
        let at = map.layers.iter().position(|l| l.id == added).ok_or("no data layer")?;
        let from = map.layers.remove(at);
        let to = map.layers.iter_mut().find(|l| l.raster.is_none()).ok_or("the file gave no layer")?;
        to.dataset = from.dataset;
        to.source = None;
        // The case is drawn whatever the layer's scales are.
        (to.min_scale, to.max_scale) = (None, None);
        answer
    } else {
        let text = collection(dir, &case)?.to_string();
        s.run("project.importArcgis", &json!({"text": text, "name": "case"})).map_err(|e| e.to_string())?
    };
    let num = |v: &Value| v.as_f64().unwrap_or_default();
    let wkid = case["wkid"].as_i64().unwrap_or(3857);
    let degrees = matches!(wkid, 4326 | 4269);
    let kind = if degrees {
        "degrees".into()
    } else if wkid == 3857 {
        "mercator".into()
    } else if wkid >= 100_000 {
        format!("ESRI:{wkid}")
    } else {
        format!("EPSG:{wkid}")
    };
    s.run("map.projection", &json!({"type": kind})).map_err(|e| e.to_string())?;
    let e: Vec<f64> = case["extent"].as_array().into_iter().flatten().map(num).collect();
    let [x0, y0, x1, y1] = e[..] else { return Err("no extent".into()) };
    // A map in degrees draws in meters, as the projection has them.
    // (An extent may lie past the poles or the 180th meridian, where a projector refuses or wraps.)
    let to_plane = if degrees { 1f64.to_radians() * 6_378_137.0 } else { 1.0 };
    let at = |x: f64, y: f64| Coord::new(x * to_plane, y * to_plane);
    let (low, high) = (at(x0, y0), at(x1, y1));
    let (w, h) = (num(&case["size"][0]), num(&case["size"][1]));
    s.view_size = (w, h);
    let map = s.map_mut();
    map.basemap = rustgis_map::Basemap::Blank;
    map.paper = Some(rustgis_map::Rgba::rgb(255, 255, 255));
    (map.camera.bearing, map.camera.pitch) = (0.0, 0.0);
    map.camera.fit_extent(&Extent::from_points(low, high), w, h);
    for l in &mut map.layers {
        l.visible = true;
    }
    for g in &mut map.groups {
        g.visible = true;
    }
    let to = |ext: &str| out.join(format!("{id}.{ext}"));
    if let Some(parent) = to("png").parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    if case["label_words"].is_string() {
        // Without the scale bar and credits of an exported map, whose words ArcGIS's drawing hasn't.
        let map = s.map_mut();
        let view = rustgis_render::View { width: w, height: h, pixels_per_point: 1.0, camera: map.camera, sky: false };
        let page = rustgis_render::pdf::Page::drawing(rustgis_render::render_bare_drawing(map, &view)?, w * 25.4 / 96.0, h * 25.4 / 96.0);
        let pdf = rustgis_render::pdf::write(&[page], "case");
        std::fs::write(to("pdf"), pdf).map_err(|e| e.to_string())?;
    }
    for l in &mut s.map_mut().layers {
        l.labels.enabled = false;
    }
    // Without the scale bar and credits of an exported map, which ArcGIS's picture hasn't.
    let map = s.map_mut();
    let view = rustgis_render::View { width: w, height: h, pixels_per_point: 4.0, camera: map.camera, sky: false };
    let Some(rustgis_render::RenderOutput::Cpu(drawn)) = rustgis_render::render_backend(map, &view, rustgis_render::Backend::Cpu) else {
        return Err("not drawn".into());
    };
    let png = drawn.pixmap.encode_png().map_err(|e| e.to_string())?;
    std::fs::write(to("png"), png).map_err(|e| e.to_string())?;
    std::fs::write(to("notes.json"), answer["notes"].to_string()).map_err(|e| e.to_string())
}

fn main() -> Res<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [cases, out, rest @ ..] = &args[..] else { return Err("draw_cases <cases> <out> [<part of an id>]".into()) };
    let (cases, out) = (Path::new(cases), Path::new(out));
    let list = read(&cases.join("manifest.json"))?;
    let (mut done, mut failed) = (0, 0);
    for c in list.as_array().into_iter().flatten() {
        let id = c["id"].as_str().unwrap_or_default();
        if rest.first().is_some_and(|part| !id.contains(part.as_str())) {
            continue;
        }
        let got = std::panic::catch_unwind(|| draw(&cases.join(id), out, id)).unwrap_or_else(|_| Err("panicked".into()));
        match got {
            Ok(()) => done += 1,
            Err(e) => {
                failed += 1;
                println!("{id}: {e}");
            }
        }
    }
    println!("{done} drawn, {failed} not");
    Ok(())
}
