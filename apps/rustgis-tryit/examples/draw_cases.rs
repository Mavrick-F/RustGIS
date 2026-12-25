//! Draws comparison cases (an ArcGIS layer file, project's map, service or web map with its data, and
//! the view ArcGIS drew, or a layout as a PDF) for a scorer to compare with ArcGIS's own drawing of the same view:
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

/// The files of a project's layers, by the layers' addresses in it: a feature layer's written as a
/// GeoPackage of `to`, a raster's its own.
fn sources(dir: &Path, case: &Value, to: &Path) -> Res<Value> {
    std::fs::create_dir_all(to).map_err(|e| e.to_string())?;
    let mut all = serde_json::Map::new();
    for (i, d) in case["data"].as_array().into_iter().flatten().enumerate() {
        let (layer, file) = (d["layer"].as_str().unwrap_or_default(), dir.join(d["file"].as_str().unwrap_or_default()));
        let path = if d["kind"] == "raster" {
            file
        } else {
            let mut set = read(&file)?;
            if set["spatialReference"].is_null() {
                set["spatialReference"] = json!({"wkid": if d["wkid"].is_null() { &case["wkid"] } else { &d["wkid"] }});
            }
            let def = json!({"name": "data", "type": "Feature Layer", "geometryType": set["geometryType"], "fields": set["fields"],
                "objectIdField": set["objectIdFieldName"]});
            let text = json!({"operationalLayers": [{"title": "data", "visibility": true,
                "featureCollection": {"layers": [{"layerDefinition": def, "featureSet": set}]}}], "baseMap": {"baseMapLayers": []}});
            let mut s = Session::new(Project::default());
            s.run("project.importArcgis", &json!({"text": text.to_string(), "name": "data"})).map_err(|e| e.to_string())?;
            let path = to.join(format!("layer{i}.gpkg"));
            s.run("share.exportLayer", &json!({"layer": "data", "path": path.to_string_lossy()})).map_err(|e| e.to_string())?;
            path
        };
        all.insert(layer.to_string(), json!(path.to_string_lossy()));
    }
    Ok(Value::Object(all))
}

/// Opens a case's project with its data where the case has it.
fn open(dir: &Path, case: &Value, kept: &Path) -> Res<(Session, Value)> {
    let mut p =
        json!({"path": dir.join(case["input"].as_str().unwrap_or_default()).to_string_lossy(), "sources": sources(dir, case, kept)?});
    if case["map"].is_string() {
        p["map"] = case["map"].clone();
    }
    let mut s = Session::new(Project::default());
    let answer = s.run("project.importArcgis", &p).map_err(|e| e.to_string())?;
    // Basemaps and services have no data in a case.
    for m in &mut s.project.maps {
        m.basemap = rustgis_map::Basemap::Blank;
        m.tiles.iter_mut().for_each(|t| t.visible = false);
        // Nor have the layers a case leaves out, which wait here for their files. (A layout's legend
        // lists them all the same.)
        let page = case["tier"] == "layouts";
        for l in m.layers.iter_mut().filter(|l| !page && l.source.as_ref().is_some_and(|s| s.error.is_some())) {
            l.visible = false;
        }
    }
    Ok((s, answer))
}

/// A layout as a PDF of one page.
fn page(dir: &Path, case: &Value, pdf: &Path, kept: &Path) -> Res<Value> {
    let (mut s, answer) = open(dir, case, kept)?;
    let layout = case["layout"].as_str().unwrap_or_default();
    let out: Vec<_> = case["left_out_elements"].as_array().into_iter().flatten().filter_map(|e| e["element"].as_str()).collect();
    for l in s.project.layouts.iter_mut().filter(|l| l.name == layout) {
        l.elements.retain(|e| !out.contains(&e.name.as_str()));
    }
    s.run("layout.export", &json!({"layout": layout, "path": pdf.to_string_lossy(), "dpi": 384, "allPages": false}))
        .map_err(|e| e.to_string())?;
    Ok(answer)
}

/// The web map's layer of an id, in its groups too.
fn layer_of<'v>(layers: &'v Value, id: &str) -> Option<&'v Value> {
    layers.as_array()?.iter().find_map(|l| if l["id"] == id { Some(l) } else { layer_of(&l["layers"], id) })
}

fn draw(dir: &Path, out: &Path, id: &str) -> Res<()> {
    let case = read(&dir.join("case.json"))?;
    let to = |ext: &str| out.join(format!("{id}.{ext}"));
    if let Some(parent) = to("png").parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let kept = to("data");
    if case["tier"] == "layouts" {
        let answer = page(dir, &case, &to("pdf"), &kept);
        let _ = std::fs::remove_dir_all(&kept);
        return std::fs::write(to("notes.json"), answer?["notes"].to_string()).map_err(|e| e.to_string());
    }
    let whole = case["tier"] == "maps";
    let mut s = Session::new(Project::default());
    let answer = if whole {
        let opened = open(dir, &case, &kept);
        let _ = std::fs::remove_dir_all(&kept);
        let (opened, answer) = opened?;
        s = opened;
        // A layer whose data the case hasn't is in neither drawing.
        for l in &mut s.map_mut().layers {
            l.visible &= l.source.as_ref().is_none_or(|from| from.error.is_none());
        }
        answer
    } else if case["input"] == "layer.lyrx" {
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
        let answer = s.run("project.importArcgis", &json!({"text": text, "name": "case"})).map_err(|e| e.to_string())?;
        if case["tier"] == "service" {
            // Its features came as a web map's own; its classes draw in a map service's order, as
            // the importer reads one.
            let mut service = Session::new(Project::default());
            let text = read(&dir.join("service.json"))?.to_string();
            service.run("project.importArcgis", &json!({"text": text, "name": "service"})).map_err(|e| e.to_string())?;
            for l in &mut s.map_mut().layers {
                if let Some(of) = service.map().layers.iter().find(|of| of.name == l.name) {
                    l.class_order = of.class_order;
                }
            }
        }
        answer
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
    // A map in degrees draws in meters, as the projection has them (along the ellipsoid).
    let flat = s.map().flat();
    let at = |x: f64, y: f64| {
        if !degrees {
            return Ok(Coord::new(x, y));
        }
        // An extent may lie past the poles or the 180th meridian, where a projector refuses or
        // wraps: as far again as the degrees say.
        let (u, v) = ((x.abs() / 170.0).max(1.0), (y.abs() / 85.0).max(1.0));
        flat.forward(Coord::new(x / u, y / v)).map(|c| Coord::new(c.x * u, c.y * v)).ok_or("no extent")
    };
    let (low, high) = (at(x0, y0)?, at(x1, y1)?);
    let (w, h) = (num(&case["size"][0]), num(&case["size"][1]));
    s.view_size = (w, h);
    let map = s.map_mut();
    map.basemap = rustgis_map::Basemap::Blank;
    map.paper = Some(rustgis_map::Rgba::rgb(255, 255, 255));
    (map.camera.bearing, map.camera.pitch) = (0.0, 0.0);
    map.camera.fit_extent(&Extent::from_points(low, high), w, h);
    // A project's own say which of its layers show.
    if !whole {
        map.layers.iter_mut().for_each(|l| l.visible = true);
        map.groups.iter_mut().for_each(|g| g.visible = true);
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
    // A whole id is that case alone, not `webmaps/000` for `maps/000` too.
    let whole = rest.first().is_some_and(|part| list.as_array().into_iter().flatten().any(|c| c["id"] == part.as_str()));
    for c in list.as_array().into_iter().flatten() {
        let id = c["id"].as_str().unwrap_or_default();
        if rest.first().is_some_and(|part| if whole { id != part } else { !id.contains(part.as_str()) }) {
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
