use crate::common::is_warning;
use crate::common::raster_fixture::{dem_b64, out_raster, two_class_b64};
use crate::common::{isolate, new_session, world};
use rustgis_engine::{Project, Session};
use serde_json::{Value, json};

/// Class labels describe source values; interpolating or averaging those values drops the labels
/// with a notice, while nearest, mode and palette-safe sampling retain them.
#[test]
fn raster_resampling_class_names_follow_the_values_and_report_losses() {
    use rustgis_data::raster::{ColorHint, Crs, GeoTransform, Raster, geotiff};
    let dir = std::env::temp_dir().join(format!("rustgis-resampled-classes-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut s = new_session(Project::default());
    let labels: Vec<String> = ["unknown", "one", "two", "water", "snow", "forest"].map(str::to_owned).to_vec();
    let gt = GeoTransform { origin_x: 10.0, origin_y: 42.0, pixel_width: 1.0, pixel_height: -1.0 };
    for (name, color, labelled, data_type) in [
        ("Classes", ColorHint::Gray, true, "Float32"),
        ("Palette", ColorHint::Palette((0..6).map(|i| [i * 30, 0, 0, 255]).collect()), true, "UInt8"),
        ("Clean", ColorHint::Gray, false, "Float32"),
    ] {
        let mut r = Raster::new(name, 2, 2, vec![vec![3.0, 5.0, 5.0, 3.0]], gt, Crs::LonLat, None, color, data_type).unwrap();
        if labelled {
            r.bands[0].classes = labels.clone();
        }
        let bytes = geotiff::write(&r, 0).unwrap();
        rustgis_engine::cmd::raster::add_raster(&mut s, name, rustgis_map::RasterLayer::from_bytes(r, format!("{name}.tif"), bytes))
            .unwrap();
    }
    let points = [[0, 0, 10, 42], [2, 0, 12, 42], [0, 2, 10, 40]];
    let params = |cmd: &str, layer: &str| {
        if cmd == "raster.georeference" {
            json!({"layer":layer, "transform":"affine", "points":points, "cellSize":0.5})
        } else {
            json!({"layer":layer, "crs":4326, "extent":[10,40,12,42], "cellSize":2})
        }
    };
    let lost = |n: &&rustgis_engine::Notice| n.loss() == Some(rustgis_data::loss::LossCode::DroppedClassNames);
    for (cmd, requested, method, keep) in [
        ("raster.georeference", None, "bilinear", false),
        ("raster.georeference", Some("nearest"), "nearest", true),
        ("raster.georeference", Some("cubic"), "cubic", false),
        ("raster.project", Some("nearest"), "nearest", true),
        ("raster.project", Some("bilinear"), "bilinear", false),
        ("raster.project", Some("cubic"), "cubic", false),
        ("raster.project", Some("average"), "average", false),
        ("raster.project", Some("mode"), "mode", true),
    ] {
        for file in [false, true] {
            let mut p = params(cmd, "Classes");
            p["name"] = json!(format!("{cmd}-{method}-{file}"));
            if let Some(method) = requested {
                p["resampling"] = json!(method);
            }
            let path = dir.join(format!("{cmd}-{method}.tif"));
            if file {
                p["path"] = json!(path);
            }
            let mark = s.notice_mark();
            let answer = s.run(cmd, &p).unwrap();
            let out = out_raster(&s, &answer);
            if keep {
                assert_eq!(out.bands[0].classes, labels, "{cmd}/{method}");
            } else {
                assert!(out.bands[0].classes.is_empty(), "{cmd}/{method}: labels no longer describe the values");
                assert!(out.bands[0].data.iter().any(|v| v.is_finite() && *v != 3.0 && *v != 5.0), "{cmd}/{method}: values really mixed");
            }
            let notes: Vec<_> = s.notices_since(mark).iter().filter(lost).collect();
            assert_eq!(notes.len(), usize::from(!keep), "{cmd}/{method}: {:?}", s.notices_since(mark));
            if !keep {
                assert_eq!(notes[0].loss(), Some(rustgis_data::loss::LossCode::DroppedClassNames));
                assert!(notes[0].text.contains("1 band(s) (1)") && notes[0].text.contains(method), "{:?}", notes[0]);
            }
            if file {
                let written = rustgis_data::raster::read_bytes("written.tif", &std::fs::read(path).unwrap()).unwrap();
                assert_eq!(written.bands[0].classes, out.bands[0].classes);
            }
        }
    }
    // A file that can't be written gives what the projection lost with its error, and nothing of a
    // projection that lost nothing.
    for (method, loses) in [("bilinear", true), ("nearest", false)] {
        let mut p = params("raster.project", "Classes");
        p["resampling"] = json!(method);
        p["path"] = json!(dir.join("no such folder").join("out.tif"));
        let e = s.run("raster.project", &p).unwrap_err();
        assert_eq!(e.contains("class names of 1 band(s) (1) not kept under bilinear"), loses, "{e}");
    }
    // Palette requests use value-preserving methods, and report the effective method.
    for (cmd, requested, effective) in
        [("raster.georeference", "bilinear", "nearest"), ("raster.project", "bilinear", "nearest"), ("raster.project", "average", "mode")]
    {
        let mut p = params(cmd, "Palette");
        p["name"] = json!(format!("palette-{cmd}-{requested}"));
        p["resampling"] = json!(requested);
        let mark = s.notice_mark();
        let answer = s.run(cmd, &p).unwrap();
        assert_eq!(answer["resampling"], effective);
        assert_eq!(out_raster(&s, &answer).bands[0].classes, labels);
        assert!(!s.notices_since(mark).iter().any(|n| lost(&n)));
    }
    for cmd in ["raster.georeference", "raster.project"] {
        let mark = s.notice_mark();
        s.run(cmd, &params(cmd, "Clean")).unwrap();
        assert!(!s.notices_since(mark).iter().any(|n| lost(&n)));
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// Warping a held overview reports its reduced resolution as a coded loss; warping a full raster
/// does not.
#[test]
fn raster_warps_code_reduced_resolution_only_for_overviews() {
    use rustgis_data::raster::{ColorHint, Crs, GeoTransform, Raster, geotiff};
    let mut s = new_session(Project::default());
    let gt = GeoTransform { origin_x: 10.0, origin_y: 42.0, pixel_width: 1.0, pixel_height: -1.0 };
    for (name, overview) in [("Reduced", Some((8, 8))), ("Full", None)] {
        let mut r = Raster::new(name, 2, 2, vec![vec![1.0, 2.0, 3.0, 4.0]], gt, Crs::LonLat, None, ColorHint::Gray, "Float32").unwrap();
        r.overview = overview;
        let bytes = geotiff::write(&r, 0).unwrap();
        rustgis_engine::cmd::raster::add_raster(&mut s, name, rustgis_map::RasterLayer::from_bytes(r, format!("{name}.tif"), bytes))
            .unwrap();
    }
    let points = [[0, 0, 10, 42], [2, 0, 12, 42], [0, 2, 10, 40]];
    for (cmd, verb) in [("raster.georeference", "warped"), ("raster.project", "projected")] {
        for (layer, lossy) in [("Reduced", true), ("Full", false)] {
            let name = format!("{cmd}-{layer}");
            let p = if cmd == "raster.georeference" {
                json!({"layer": layer, "transform": "affine", "points": points, "name": name})
            } else {
                json!({"layer": layer, "crs": 4326, "cellSize": 1, "name": name})
            };
            let mark = s.notice_mark();
            s.run(cmd, &p).unwrap();
            let losses: Vec<_> =
                s.notices_since(mark).iter().filter(|n| n.loss() == Some(rustgis_data::loss::LossCode::ApproximatedOverview)).collect();
            assert_eq!(losses.len(), usize::from(lossy), "{cmd}/{layer}: {:?}", s.notices_since(mark));
            if lossy {
                assert!(losses[0].text.contains(&format!("{verb} at reduced resolution")), "{:?}", losses[0]);
            }
        }
    }
}

/// A raster function started on another thread says a `keep` it can't read when it starts, and a
/// function that doesn't read `keep` says nothing of it (#1600).
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn background_raster_function_says_unread_keep() {
    use rustgis_engine::cmd::workflows::raster_start;
    let mut s = world();
    s.run("layer.addDataBytes", &json!({"fileName": "dem.tif", "data": dem_b64()})).unwrap();
    let dem = s.map().layers.iter().find(|l| l.is_raster()).unwrap().name.clone();
    let said = |s: &Session| s.notices.iter().filter(|n| n.text.contains("keep = \"auto\" (read as false)")).count();
    s.run("raster.function", &json!({"layer": dem, "function": "slope", "keep": "auto"})).unwrap();
    assert_eq!(said(&s), 0, "slope doesn't read keep");
    let p = json!({"layer": dem, "function": "remap", "ranges": [[0, 300, 1]], "keep": "auto"});
    raster_start(&mut s, "raster.function", &p).unwrap();
    assert_eq!(said(&s), 1, "{:?}", s.notices.last());
    let notice = s.notices.iter().rev().find(|n| n.text.contains("keep = \"auto\"")).unwrap().clone();
    let records = s.diagnostics.records();
    assert!(records.iter().any(|r| r.message == notice.text && r.source == "raster.function"), "{records:?}");
    // Each step of a chain, likewise.
    let chain = json!({"layer": dem, "steps": [{"function": "slope", "keep": "auto"}, {"function": "remap", "ranges": [[0, 90, 1]], "keep": "auto"}]});
    raster_start(&mut s, "raster.functionChain", &chain).unwrap();
    assert_eq!(said(&s), 2, "{:?}", s.notices.last());
}

/// Past the eight runs kept waiting to land, a ninth is refused rather than forgetting the
/// oldest, which then still waits for its raster.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_ninth_waiting_raster_run_is_refused_and_the_first_still_waits() {
    use rustgis_engine::cmd::workflows::{raster_start, raster_waiting};
    let mut s = world();
    s.run("layer.addDataBytes", &json!({"fileName": "dem.tif", "data": dem_b64()})).unwrap();
    let dem = s.map().layers.iter().find(|l| l.is_raster()).unwrap().name.clone();
    let p = json!({"layer": dem, "function": "slope"});
    let runs: Vec<_> = (0..8).map(|_| raster_start(&mut s, "raster.function", &p).unwrap()).collect();
    let e = raster_start(&mut s, "raster.function", &p).err().unwrap();
    assert_eq!(e, "too many Analysis runs are under way: wait for one to finish");
    assert!(runs.iter().all(|r| raster_waiting(&s, r.id)), "every earlier run still waits");
}

/// The Analysis pane's single-pass raster tools made on another thread (#1291 step 3): each raster
/// handed over (`ran`) is the one its command makes here, bit for bit and with what the command
/// says of it besides, and a cancelled run is an error saying so.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn raster_tools_run_on_another_thread() {
    use rustgis_analysis::control::Control;
    use rustgis_engine::cmd::workflows::{raster_land, raster_start, runs_in_background};
    let mut s = world();
    s.run("layer.addDataBytes", &json!({"fileName": "dem.tif", "data": dem_b64()})).unwrap();
    let dem = s.map().layers.iter().find(|l| l.is_raster()).unwrap().name.clone();
    s.run("raster.function", &json!({"layer": dem, "function": "bandMath", "expression": "b1 + 10", "name": "dem_later"})).unwrap();
    s.run("layer.template", &json!({"template": "polygons", "name": "Training"})).unwrap();
    for (name, x) in [("low", 10.002), ("high", 10.018)] {
        s.run("edit.addFeature", &json!({"layer": "Training", "geometry": {"type": "Polygon", "coordinates": [[[x, 45.018], [x + 0.004, 45.018], [x + 0.004, 45.022], [x, 45.022], [x, 45.018]]]}, "attributes": {"name": name}})).unwrap();
    }
    s.run("imagery.workspace", &json!({"kind": "ortho", "name": "Valley", "images": [dem, "dem_later"], "cellSize": 0.002})).unwrap();
    let pixels = |s: &Session, v: &Value| -> Vec<u32> {
        let l = s.map().layer(v["layer"].as_u64().unwrap() as u32).unwrap();
        l.raster
            .as_ref()
            .unwrap()
            .preview_ok("test fixture")
            .unwrap()
            .bands
            .iter()
            .flat_map(|b| b.data.iter().map(|x| x.to_bits()))
            .collect()
    };
    let ranges = json!([[f64::MIN, 300.0, 1], [300.0, f64::MAX, 10]]);
    for (command, p) in [
        ("raster.function", json!({"layer": dem, "function": "hillshade"})),
        ("raster.function", json!({"layer": dem, "function": "resample", "target": "dem_later"})),
        ("raster.functionChain", json!({"layer": dem, "steps": [{"function": "slope"}, {"function": "threshold", "value": 5}]})),
        (
            "analysis.suitability",
            json!({"criteria": [{"layer": dem, "ranges": ranges, "weight": 2}, {"layer": "dem_later", "ranges": ranges}]}),
        ),
        ("raster.change", json!({"before": dem, "after": "dem_later", "method": "percent"})),
        ("raster.classifySupervised", json!({"layer": dem, "training": "Training", "classField": "name"})),
        ("raster.index", json!({"layer": dem, "index": "ndvi", "nir": 1, "red": 1})),
        ("raster.process", json!({"layer": dem, "operation": "clip", "polygon": "Training"})),
        ("raster.process", json!({"layer": dem, "operation": "clip", "extent": [10.005, 45.005, 10.02, 45.02]})),
        ("raster.process", json!({"layer": dem, "operation": "resample", "factor": 4})),
        ("imagery.mosaic", json!({"name": "Valley"})),
        ("raster.project", json!({"layer": dem, "crs": 32632, "cellSize": 200, "resampling": "bilinear"})),
        ("raster.project", json!({"layer": dem, "crs": 3857, "extent": "Training", "name": "part"})),
        ("raster.rasterize", json!({"layer": "Training", "value": 3, "cellSize": 0.0005})),
        ("raster.rasterize", json!({"layer": "Training", "field": "name", "cellSize": 0.0005})),
    ] {
        assert!(runs_in_background(command).is_some(), "{command}");
        let here = s.run(command, &p).unwrap();
        let run = raster_start(&mut s, command, &p).unwrap();
        let id = run.id;
        let made = std::thread::Builder::new().spawn(move || run.run(&Control::new())).unwrap().join().unwrap().unwrap();
        assert_eq!(raster_land(&mut s, id, made), Ok(true));
        let mut with = p.clone();
        with["ran"] = json!(id);
        let there = s.run(command, &with).unwrap();
        assert_eq!(pixels(&s, &here), pixels(&s, &there), "{command} {p}");
        // The layer, and the names that follow its own (the first run's layer holds the one asked
        // for): a class table named after it is there.
        let named = ["layer", "name", "classTable"];
        let besides = |v: &Value| {
            v.as_object()
                .map(|o| o.iter().filter(|(k, _)| !named.contains(&k.as_str())).map(|(k, v)| (k.clone(), v.clone())).collect::<Vec<_>>())
        };
        assert_eq!(besides(&here), besides(&there), "{command} {p}");
        // Each run gives the layer's id, and says the names as text, or neither: only their
        // values differ.
        assert!(here["layer"].is_u64() && there["layer"].is_u64(), "{command}: {here} {there}");
        for key in ["name", "classTable"] {
            let said = |v: &Value| v.get(key).map(|n| n.as_str().map(|_| ()).ok_or(()));
            assert_eq!(said(&here), said(&there), "{command} {key}: {here} {there}");
            assert_ne!(said(&here), Some(Err(())), "{command} {key} is not text: {here}");
        }
        // A name said is the one the layer got.
        if let Some(name) = there["name"].as_str() {
            let id = there["layer"].as_u64().unwrap() as u32;
            assert_eq!(Some(name), s.map().layer(id).map(|l| l.name.as_str()), "{command}: {there}");
        }
        if let Some(table) = there["classTable"].as_str() {
            assert!(s.project.tables.iter().any(|t| t.name == table), "{command}: {table}");
        }
        // The answer is the added layer's, whatever else the command says.
        assert!(there["width"].is_u64() && there["bands"].is_u64(), "{command}: {there}");
        let run = raster_start(&mut s, command, &p).unwrap();
        let id = run.id;
        let control = Control::new();
        control.cancel();
        let e = run.run(&control).err().unwrap();
        assert!(e.contains("was cancelled"), "{command}: {e}");
        // Forgotten, as the desktop forgets a run that failed.
        rustgis_engine::cmd::workflows::raster_abandon(&mut s, id);
    }
    // Their inputs are read when they start: a missing one is refused then.
    assert!(raster_start(&mut s, "raster.change", &json!({"before": dem, "after": "nowhere"})).err().unwrap().contains("nowhere"));
    assert!(raster_start(&mut s, "imagery.mosaic", &json!({"name": "Hill"})).err().unwrap().contains("Hill"));
    assert!(raster_start(&mut s, "raster.change", &json!({"before": dem, "after": "dem_later", "band": 2})).is_err());
    let none = json!({"layer": dem, "training": "Training", "classField": "name", "bands": []});
    assert!(raster_start(&mut s, "raster.classifySupervised", &none).err().unwrap().contains("at least one band"));
    // Pixels edited by hand stay immediate.
    assert!(runs_in_background("raster.editPixels").is_none());
}

/// k-means classes and a deep learning classification made on another thread, as the Analysis pane
/// runs them (#1291 step 3): the classes handed over (`ran`) are the ones the command makes here, a
/// model trained on the thread is kept in the project only once its classes are added, and a raster
/// handed to the other command isn't taken.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn raster_classes_run_on_another_thread() {
    use rustgis_analysis::control::Control;
    use rustgis_engine::cmd::workflows::{raster_land, raster_start};
    let mut s = world();
    s.run("layer.addDataBytes", &json!({"fileName": "scene.tif", "data": two_class_b64()})).unwrap();
    let training = json!({"type": "FeatureCollection", "features": [
        {"type": "Feature", "properties": {"class": "water"}, "geometry": {"type": "Polygon", "coordinates": [[[10.002, 45.002], [10.015, 45.002], [10.015, 45.035], [10.002, 45.035], [10.002, 45.002]]]}},
        {"type": "Feature", "properties": {"class": "field"}, "geometry": {"type": "Polygon", "coordinates": [[[10.025, 45.002], [10.038, 45.002], [10.038, 45.035], [10.025, 45.035], [10.025, 45.002]]]}}]});
    s.run("layer.addDataText", &json!({"fileName": "training.geojson", "text": training.to_string()})).unwrap();
    let pixels = |s: &Session, v: &Value| -> Vec<u32> {
        let l = s.map().layer(v["layer"].as_u64().unwrap() as u32).unwrap();
        l.raster
            .as_ref()
            .unwrap()
            .preview_ok("test fixture")
            .unwrap()
            .bands
            .iter()
            .flat_map(|b| b.data.iter().map(|x| x.to_bits()))
            .collect()
    };
    let dl = json!({"layer": "scene", "training": "training", "classField": "class", "bands": [1, 2], "epochs": 20, "model": "landcover"});
    for (command, p) in [("raster.classify", json!({"layer": "scene", "classes": 3})), ("dl.classify", dl)] {
        let here = s.run(command, &p).unwrap();
        s.project.dl_models.clear();
        let run = raster_start(&mut s, command, &p).unwrap();
        let id = run.id;
        let made = std::thread::Builder::new().spawn(move || run.run(&Control::new())).unwrap().join().unwrap().unwrap();
        assert_eq!(raster_land(&mut s, id, made), Ok(true));
        // Trained on the thread, kept only when its classes are added.
        assert!(s.project.dl_models.is_empty(), "{command}");
        let other = if command == "raster.classify" { "dl.classify" } else { "raster.classify" };
        let mut with = p.clone();
        with["ran"] = json!(id);
        assert!(s.run(other, &with).unwrap_err().contains("another command"), "{command}");
        let there = s.run(command, &with).unwrap();
        assert_eq!(pixels(&s, &here), pixels(&s, &there), "{command}");
        let class_style = |v: &Value| {
            format!("{:?}", s.map().layer(v["layer"].as_u64().unwrap() as u32).unwrap().raster.as_ref().unwrap().style.renderer)
        };
        assert_eq!(class_style(&here), class_style(&there), "{command}");
        if command == "dl.classify" {
            assert_eq!((&here["classes"], &here["accuracy"], &here["model"]), (&there["classes"], &there["accuracy"], &there["model"]));
            assert_eq!(there["replaced"], false);
            assert_eq!(s.project.dl_models.iter().map(|m| m.name.as_str()).collect::<Vec<_>>(), ["landcover"]);
        }
    }
    // A training cancelled once under way keeps no model, and says how far it came.
    s.project.dl_models.clear();
    let p = json!({"layer": "scene", "training": "training", "classField": "class", "epochs": 500, "hidden": [64, 64]});
    let run = raster_start(&mut s, "dl.classify", &p).unwrap();
    let control = Control::new();
    let ctl = control.clone();
    let worker = std::thread::Builder::new().spawn(move || run.run(&ctl)).unwrap();
    let end = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while control.progress().is_none() {
        assert!(std::time::Instant::now() < end, "the run never counted its work");
        std::thread::sleep(std::time::Duration::from_millis(1)); // test-wait: legacy polling for background classification progress
    }
    control.cancel();
    let e = worker.join().unwrap().err().unwrap_or_default();
    assert!(e.contains("was cancelled") && !e.contains("before it started"), "{e}");
    assert!(s.project.dl_models.is_empty());
    // Sampling the training polygons is part of the work: a class whose polygons miss the raster
    // is said when the run ends, not when it starts.
    let lost = json!({"type": "FeatureCollection", "features": [
        {"type": "Feature", "properties": {"class": "water"}, "geometry": {"type": "Polygon", "coordinates": [[[10.002, 45.002], [10.015, 45.002], [10.015, 45.035], [10.002, 45.035], [10.002, 45.002]]]}},
        {"type": "Feature", "properties": {"class": "lost"}, "geometry": {"type": "Polygon", "coordinates": [[[-60.0, -10.0], [-59.0, -10.0], [-59.0, -9.0], [-60.0, -9.0], [-60.0, -10.0]]]}}]});
    s.run("layer.addDataText", &json!({"fileName": "lost.geojson", "text": lost.to_string()})).unwrap();
    let run = raster_start(&mut s, "dl.classify", &json!({"layer": "scene", "training": "lost", "classField": "class"})).unwrap();
    assert!(run.run(&Control::new()).err().is_some_and(|e| e.contains("'lost'")));
    // A model given no name doesn't replace one kept while it trained: it's named when it is kept.
    s.project.dl_models.clear();
    let p = json!({"layer": "scene", "training": "training", "classField": "class", "bands": [1, 2], "epochs": 5});
    let run = raster_start(&mut s, "dl.classify", &p).unwrap();
    let id = run.id;
    assert_eq!(raster_land(&mut s, id, run.run(&Control::new()).unwrap()), Ok(true));
    let trained = s.run("dl.train", &json!({"layer": "scene", "training": "training", "classField": "class", "epochs": 5})).unwrap();
    assert_eq!(trained["model"], "scene_model");
    let mut with = p.clone();
    with["ran"] = json!(id);
    let r = s.run("dl.classify", &with).unwrap();
    assert_eq!((&r["model"], &r["replaced"]), (&json!("scene_model 2"), &json!(false)), "{r}");
    assert_eq!(s.project.dl_models.iter().map(|m| m.name.as_str()).collect::<Vec<_>>(), ["scene_model", "scene_model 2"]);
}

#[test]
fn rgbi_mosaics_keep_nir_without_alpha_and_reject_mixed_band_roles() {
    isolate();
    use rustgis_data::raster::{ColorHint, Crs, GeoTransform, Raster, geotiff};
    use rustgis_map::raster::RasterLayer;
    let mut s = new_session(Project::default());
    let gt = GeoTransform { origin_x: 0.0, origin_y: 2.0, pixel_width: 1.0, pixel_height: -1.0 };
    for (name, color, count) in [
        ("nir", ColorHint::Rgb { alpha: false }, 4),
        ("nir2", ColorHint::Rgb { alpha: false }, 4),
        ("rgba", ColorHint::Rgb { alpha: true }, 4),
        ("rgb", ColorHint::Rgb { alpha: false }, 3),
        ("multispectral", ColorHint::Gray, 4),
    ] {
        let mut bands = vec![vec![200.0; 4], vec![100.0; 4], vec![50.0; 4], vec![0.0; 4]];
        bands.truncate(count);
        let r = Raster::new(name, 2, 2, bands, gt, Crs::LonLat, None, color, "UInt8").unwrap();
        let bytes = geotiff::write(&r, 0).unwrap();
        s.map_mut().add_raster(name, RasterLayer::from_bytes(r, format!("{name}.tif"), bytes));
    }
    for (name, images, alpha) in [("RGBI", vec!["nir", "nir2"], false), ("RGBA", vec!["rgba"], true)] {
        s.run("imagery.workspace", &json!({"kind":"ortho", "name":name, "images":images, "cellSize":1})).unwrap();
        let result = s.run("imagery.mosaic", &json!({"name":name})).unwrap();
        assert!(result.get("messages").is_none(), "{result}");
        let layer = s.map().layer(result["layer"].as_u64().unwrap() as u32).unwrap();
        let rl = layer.raster.as_ref().unwrap();
        let r = rl.preview_ok("test fixture").unwrap();
        assert_eq!(r.band_count(), 4);
        assert_eq!(r.color, ColorHint::Rgb { alpha });
        assert_eq!(r.value(3, 0, 0), Some(0.0));
        // The embedded file must also keep NIR when a project is reopened.
        let back = geotiff::read(std::io::Cursor::new(rl.embedded.as_ref().unwrap().as_slice()), "saved").unwrap();
        assert_eq!((back.band_count(), back.color), (4, ColorHint::Rgb { alpha }));
    }
    for (name, images, lost) in [
        ("RGBI + RGB", vec!["nir", "rgb"], vec!["nir"]),
        ("two RGBI + RGB", vec!["rgb", "nir", "nir2"], vec!["nir", "nir2"]),
        ("RGBA + RGB", vec!["rgba", "rgb"], vec!["rgba"]),
    ] {
        s.run("imagery.workspace", &json!({"kind":"ortho", "name":name, "images":images, "cellSize":1})).unwrap();
        let result = s.run("imagery.mosaic", &json!({"name":name})).unwrap();
        let messages = result["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 1, "{result}");
        let message = messages[0].as_str().unwrap();
        assert!(message.starts_with(&format!("{} image(s)", lost.len())), "{message}");
        assert!(message.contains("3-band mosaic"), "{message}");
        for image in lost {
            assert!(message.contains(&format!("'{image}': band(s) 4")), "{message}");
        }
        assert!(!message.contains("'rgb':"), "{message}");
        let layer = s.map().layer(result["layer"].as_u64().unwrap() as u32).unwrap();
        let r = layer.raster.as_ref().unwrap().preview_ok("test fixture").unwrap();
        assert_eq!(r.band_count(), 3);
        assert_eq!(r.color, ColorHint::Rgb { alpha: false });
    }
    for (name, images) in [
        ("mixed", vec!["nir", "rgba"]),
        ("mixed non-RGB", vec!["multispectral", "rgba"]),
        ("mixed non-RGB reversed", vec!["rgba", "multispectral"]),
    ] {
        s.run("imagery.workspace", &json!({"kind":"ortho", "name":name, "images":images, "cellSize":1})).unwrap();
        let e = s.run("imagery.mosaic", &json!({"name":name})).unwrap_err().to_string();
        assert!(e.contains("matching band roles"), "{e}");
        // Mosaic Rasters refuses the same mix rather than giving one input's role to both.
        let e = s.run("raster.mosaic", &json!({"inputs": images, "name": format!("{name} raster")})).unwrap_err().to_string();
        assert!(e.contains("matching band roles"), "{e}");
    }
    // Matching roles still mosaic, keeping them.
    let v = s.run("raster.mosaic", &json!({"inputs": ["nir", "nir2"], "name": "nir raster"})).unwrap();
    let r =
        s.map().layer(v["layer"].as_u64().unwrap() as u32).unwrap().raster.as_ref().unwrap().preview_ok("test fixture").cloned().unwrap();
    assert_eq!((r.band_count(), r.color.clone()), (4, ColorHint::Rgb { alpha: false }));
}

/// A model trained within the work limit of a run that can't be cancelled says what it left out,
/// in a notice naming it and as `"limited"` in the answer, from `dl.train` and from `dl.classify`
/// when it trains; one trained whole says nothing (AGENTS.md › Never silent).
#[test]
fn a_model_trained_within_the_work_limit_says_so() {
    let mut s = world();
    s.run("layer.addDataBytes", &json!({"fileName": "scene.tif", "data": two_class_b64()})).unwrap();
    let training = json!({"type": "FeatureCollection", "features": [
        {"type": "Feature", "properties": {"class": "water"}, "geometry": {"type": "Polygon", "coordinates": [[[10.002, 45.002], [10.015, 45.002], [10.015, 45.035], [10.002, 45.035], [10.002, 45.002]]]}},
        {"type": "Feature", "properties": {"class": "field"}, "geometry": {"type": "Polygon", "coordinates": [[[10.025, 45.002], [10.038, 45.002], [10.038, 45.035], [10.025, 45.035], [10.025, 45.002]]]}}]});
    s.run("layer.addDataText", &json!({"fileName": "training.geojson", "text": training.to_string()})).unwrap();
    let limited = |s: &Session, mark: u64, name: &str| {
        s.notices_since(mark).iter().filter(|n| n.text.starts_with(&format!("{name}: trained on ")) && is_warning(s, n)).count()
    };
    let small = json!({"layer": "scene", "training": "training", "classField": "class", "bands": [1, 2], "epochs": 5, "model": "small"});
    let mark = s.notice_mark();
    let r = s.run("dl.train", &small).unwrap();
    assert!(r.get("limited").is_none(), "{r}");
    assert_eq!(limited(&s, mark, "small"), 0);
    // The largest network for every epoch passes the work limit: fewer samples and epochs, said.
    // (A lower limit than the real one, which takes seconds of work to reach.)
    let limit = rustgis_analysis::neural::WorkLimit::at(2e7);
    let big = json!({"layer": "scene", "training": "training", "classField": "class", "bands": [1, 2], "epochs": 500,
        "hidden": [256, 256, 256, 256], "model": "big"});
    let mark = s.notice_mark();
    let r = s.run("dl.train", &big).unwrap();
    let said = r["limited"].as_str().unwrap_or_else(|| panic!("{r}"));
    assert!(said.contains("of 500 epochs"), "{said}");
    assert_eq!(limited(&s, mark, "big"), 1);
    // dl.classify that trains says it as the model is kept.
    let mark = s.notice_mark();
    let r = s
        .run(
            "dl.classify",
            &json!({"layer": "scene", "training": "training", "classField": "class", "bands": [1, 2], "epochs": 500,
        "hidden": [256, 256, 256, 256], "model": "big2"}),
        )
        .unwrap();
    assert!(r["limited"].as_str().is_some(), "{r}");
    assert_eq!(limited(&s, mark, "big2"), 1);
    drop(limit);
    // Every sample fits and only epochs are cut: said too. A small network's epoch takes 3 × its
    // 42 weights and biases a sample, so 1,000 a sample is a few epochs of the 500 asked.
    let total: usize =
        said.split(" of ").nth(1).and_then(|t| t.split(' ').next()).and_then(|n| n.parse().ok()).unwrap_or_else(|| panic!("{said}"));
    let limit = rustgis_analysis::neural::WorkLimit::at(total as f64 * 1_000.0);
    let mark = s.notice_mark();
    let r = s
        .run("dl.train", &json!({"layer": "scene", "training": "training", "classField": "class", "bands": [1, 2], "epochs": 500, "hidden": [8], "model": "few"}))
        .unwrap();
    let few = r["limited"].as_str().unwrap_or_else(|| panic!("{r}"));
    assert!(few.contains(&format!("on {total} of {total} training samples")) && few.contains("of 500 epochs"), "{few}");
    assert_eq!(limited(&s, mark, "few"), 1);
    drop(limit);
    // More epochs than a training runs are refused, not cut without a word.
    for epochs in [json!(0), json!(501), json!(5000), json!(2.5), json!("2.5"), json!("500 epochs")] {
        let e = s.run("dl.train", &json!({"layer": "scene", "training": "training", "classField": "class", "epochs": epochs})).unwrap_err();
        assert!(e.contains("epochs is 1 to 500"), "{epochs}: {e}");
    }
    // A count as a numeric string is read as other counts are.
    let r = s
        .run("dl.train", &json!({"layer": "scene", "training": "training", "classField": "class", "bands": [1, 2], "epochs": "3"}))
        .unwrap();
    assert_eq!(r["epochs"], 3, "{r}");
}
