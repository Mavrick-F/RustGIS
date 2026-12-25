use super::*;

fn sample() -> Session {
    let mut s = Session::new(crate::Project::default());
    s.run("project.sample", &Value::Null).unwrap();
    s
}

/// A small layer file: a layer of a GeoJSON-less folder's shapefile `name`, below a group.
fn layer_file(name: &str) -> String {
    json!({"type": "CIMLayerDocument", "version": "3.3.0", "layers": ["CIMPATH=map/g.json"], "layerDefinitions": [
        {"type": "CIMGroupLayer", "name": "Base", "uRI": "CIMPATH=map/g.json", "visibility": true, "layers": ["CIMPATH=map/a.json"]},
        {"type": "CIMFeatureLayer", "name": "Towns", "uRI": "CIMPATH=map/a.json", "visibility": true, "transparency": 25,
            "minScale": 100_000,
            "featureTable": {"type": "CIMFeatureTable", "definitionExpression": "pop > 5", "dataConnection": {
                "type": "CIMStandardDataConnection", "workspaceFactory": "Shapefile", "workspaceConnectionString": "DATABASE=.", "dataset": name}},
            "renderer": {"type": "CIMSimpleRenderer", "symbol": {"type": "CIMSymbolReference", "symbol": {"type": "CIMPointSymbol"}}}}]})
    .to_string()
}

#[test]
fn a_layer_whose_data_is_missing_is_kept_with_its_style() {
    let mut s = sample();
    let maps = s.project.maps.len();
    let out = s.run("project.importArcgis", &json!({"text": layer_file("gone"), "dir": "/nowhere"})).unwrap();
    assert_eq!(s.project.maps.len(), maps + 1);
    assert_eq!(out["layers"], json!(["Towns"]));
    let m = s.map();
    let l = m.layers.first().unwrap();
    assert_eq!((l.name.as_str(), l.transparency, l.definition_query.as_deref()), ("Towns", 25.0, Some("pop > 5")));
    assert_eq!(l.geometry_type(), rustgis_data::GeometryType::Point);
    assert_eq!(l.min_scale, Some(100_000.0 * cim::ARCGIS_SCALE));
    assert_eq!(l.linked_file(), Some("/nowhere/gone.shp"));
    assert!(l.source.as_ref().is_some_and(|s| s.error.is_some()));
    assert_eq!(m.groups.iter().map(|g| (g.name.as_str(), g.children.clone())).collect::<Vec<_>>(), [("Base", vec![l.id])]);
    let notes = out["notes"].as_array().unwrap();
    assert!(notes.iter().any(|n| n["loss"] == LossCode::DroppedUnreadableLayer.spec().id), "{notes:?}");
    // The other importer's name is nowhere in what is said.
    assert!(!out.to_string().contains("QGIS"), "{out}");
    assert!(s.notices.iter().all(|n| !n.text.to_string().contains("QGIS")));
    s.run("edit.undo", &json!({})).unwrap();
    assert_eq!(s.project.maps.len(), maps);
}

/// A Shapefile's `FID`, which counts from 0, is no field of it here.
#[test]
fn a_definition_query_by_feature_id_reads_the_id() {
    let dir = portal::Scratch::new().unwrap();
    let mut s = sample();
    s.run("share.exportLayer", &json!({"layer": "Cities", "path": dir.0.join("towns.shp")})).unwrap();
    let mut file: Value = serde_json::from_str(&layer_file("towns")).unwrap();
    file["layerDefinitions"][1]["featureTable"]["definitionExpression"] = json!("\"FID\" IN (0, 2) AND NAME <> 'FID'");
    s.run("project.importArcgis", &json!({"text": file.to_string(), "dir": dir.0})).unwrap();
    let l = s.map().layer_by_name("Towns").unwrap();
    assert_eq!(l.definition_query.as_deref(), Some("($id - 1) IN (0, 2) AND NAME <> 'FID'"));
    let q = rustgis_data::query::parse(l.definition_query.as_deref().unwrap(), &l.dataset).unwrap();
    let rows: Vec<usize> = (0..l.dataset.features.len()).filter(|r| rustgis_data::query::eval(&q, &l.dataset, *r)).collect();
    assert_eq!(rows, [0, 2]);
}

#[test]
fn a_file_that_is_no_arcgis_file_is_refused() {
    let mut s = sample();
    let maps = s.project.maps.len();
    for text in ["", "{}", "<qgis/>", "{\"type\": \"CIMChart\"}"] {
        assert!(s.run("project.importArcgis", &json!({"text": text})).is_err(), "{text}");
    }
    assert!(s.run("project.importArcgis", &json!({"text": layer_file("a"), "map": "Other"})).is_err());
    assert!(s.run("project.importArcgis", &json!({})).is_err());
    assert_eq!(s.project.maps.len(), maps);
}

#[test]
fn a_file_given_as_data_is_named_by_its_name() {
    use base64::Engine;
    let mut s = sample();
    let doc = json!({"type": "CIMMapDocument", "mapDefinition": {"type": "CIMMap", "layers": []}}).to_string();
    let data = base64::engine::general_purpose::STANDARD.encode(doc);
    let out = s.run("project.importArcgis", &json!({"data": data, "name": "Town plan.mapx"})).unwrap();
    assert_eq!(out["map"], "Town plan");
}

/// A round marker of one colour, as Pro writes its simplest point symbol.
fn dot(red: u8) -> Value {
    json!({"type": "CIMPointSymbol", "symbolLayers": [{"type": "CIMVectorMarker", "enable": true, "size": 6,
        "frame": {"xmin": -2, "ymin": -2, "xmax": 2, "ymax": 2}, "markerGraphics": [{"type": "CIMMarkerGraphic",
            "geometry": {"curveRings": [[[0, 2], {"a": [[0, 2], [0, 0], 0, 1]}]]},
            "symbol": {"type": "CIMPolygonSymbol", "symbolLayers": [
                {"type": "CIMSolidFill", "enable": true, "color": {"type": "CIMRGBColor", "values": [red, 0, 0, 100]}}]}}]}]})
}

fn styled(name: &str, red: u8) -> String {
    let mut file: Value = serde_json::from_str(&layer_file(name)).unwrap();
    file["layerDefinitions"][1]["renderer"]["symbol"]["symbol"] = dot(red);
    file.to_string()
}

fn drawn(s: &Session, layer: &str) -> String {
    let l = s.map().layer_by_name(layer).unwrap();
    serde_json::to_string(&l.renderer).unwrap().to_lowercase()
}

#[test]
fn a_layers_symbol_comes_with_it() {
    let mut s = sample();
    s.run("project.importArcgis", &json!({"text": styled("gone", 200), "dir": "/nowhere"})).unwrap();
    assert!(drawn(&s, "Towns").contains("c80000"), "{}", drawn(&s, "Towns"));
}

#[test]
fn a_layer_takes_the_look_of_a_files_layer() {
    let mut s = sample();
    s.run("style.importArcgis", &json!({"layer": "Cities", "text": styled("gone", 201), "from": "Towns"})).unwrap();
    assert!(drawn(&s, "Cities").contains("c90000"));
    // The one layer that fits, its place, and refusals.
    s.run("style.importArcgis", &json!({"layer": "Cities", "text": styled("gone", 202)})).unwrap();
    assert!(drawn(&s, "Cities").contains("ca0000"));
    let e = s.run("style.importArcgis", &json!({"layer": "Cities", "text": styled("gone", 203), "from": "Roads"})).unwrap_err();
    assert!(e.contains("Towns"), "{e}");
    assert!(s.run("style.importArcgis", &json!({"layer": "Countries", "text": styled("gone", 203)})).is_err());
    assert!(drawn(&s, "Cities").contains("ca0000"));
}

/// A small style: a point symbol, one stored with the NUL Pro ends some with, a colour and a text symbol.
fn style_file(dir: &std::path::Path) -> String {
    let path = dir.join("small.stylx");
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch(
        "CREATE TABLE ITEMS (ID INTEGER PRIMARY KEY, CLASS INTEGER, CATEGORY TEXT, NAME TEXT, TAGS TEXT, CONTENT TEXT, KEY TEXT UNIQUE)",
    )
    .unwrap();
    let rows = [
        (3, "Red dot", dot(210).to_string()),
        (3, "Dark dot", format!("{}\0", dot(100))),
        (1, "Sky", json!({"type": "CIMRGBColor", "values": [1, 2, 3, 100]}).to_string()),
        (6, "Title", json!({"type": "CIMTextSymbol"}).to_string()),
    ];
    for (class, name, content) in rows {
        db.execute(
            "INSERT INTO ITEMS (CLASS, CATEGORY, NAME, TAGS, CONTENT, KEY) VALUES (?1, 'Mine', ?2, '', ?3, ?2)",
            (class, name, content),
        )
        .unwrap();
    }
    path.display().to_string()
}

#[test]
fn a_styles_symbols_are_added_or_put_on_a_layer() {
    let dir = std::env::temp_dir().join(format!("rustgis-stylx-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = style_file(&dir);
    let mut s = sample();
    let before = s.project.styles.len();
    let out = s.run("style.addArcgis", &json!({"path": path})).unwrap();
    assert_eq!((out["added"].as_u64(), s.project.styles.len()), (Some(2), before + 2));
    let notes = out["notes"].to_string();
    assert!(notes.contains("single colours") && notes.contains(LossCode::DroppedArcgisLabel.spec().id), "{notes}");
    s.run("style.importArcgis", &json!({"layer": "Cities", "path": path, "from": "dark dot"})).unwrap();
    assert!(drawn(&s, "Cities").contains("640000"));
    let e = s.run("style.importArcgis", &json!({"layer": "Cities", "path": path})).unwrap_err();
    assert!(e.contains("Red dot"), "{e}");
    assert!(s.run("style.addArcgis", &json!({"text": "{}"})).is_err());
    let _ = std::fs::remove_dir_all(dir);
}

/// A folder of files to convert, and one to convert them to.
fn to_convert() -> (portal::Scratch, String, std::path::PathBuf) {
    let dir = portal::Scratch::new().unwrap();
    let from = dir.0.join("from");
    std::fs::create_dir_all(from.join("deeper/x.gdb")).unwrap();
    std::fs::write(from.join("a.lyrx"), styled("gone", 200)).unwrap();
    std::fs::write(
        from.join("deeper/b.mapx"),
        json!({"type": "CIMMapDocument", "mapDefinition": {"type": "CIMMap", "name": "B"}}).to_string(),
    )
    .unwrap();
    std::fs::write(from.join("bad.lyrx"), "{}").unwrap();
    std::fs::write(from.join("notes.txt"), "no map").unwrap();
    // Nothing of a geodatabase is a document.
    std::fs::write(from.join("deeper/x.gdb/c.lyrx"), "{}").unwrap();
    style_file(&from);
    let from = from.to_string_lossy().into_owned();
    let to = dir.0.join("to");
    (dir, from, to)
}

#[test]
fn a_folder_is_converted_with_a_report_of_each_files_losses() {
    let (_dir, from, to) = to_convert();
    let mut s = sample();
    let maps = s.project.maps.len();
    let p = json!({"path": from, "folder": to});
    let out = s.run("project.convertArcgis", &p).unwrap();
    let unreadable = LossCode::DroppedUnreadableLayer.spec().id;
    assert_eq!((&out["converted"], &out["kept"], &out["failed"]), (&json!(3), &json!(0), &json!(1)), "{out}");
    assert_eq!(out["losses"][unreadable], 1, "{out}");
    let read = |f: &str| -> Value { serde_json::from_str(&std::fs::read_to_string(to.join(f)).unwrap()).unwrap() };
    let report = read("a.lyrx.losses.json");
    assert_eq!((&report["losses"][unreadable], &report["layers"]), (&json!(1), &json!(1)), "{report}");
    let summary = read("summary.json");
    let items = summary["items"].as_array().unwrap();
    assert_eq!(items.len(), 4);
    assert!(items.iter().any(|i| i["from"].as_str().unwrap().ends_with("bad.lyrx") && i["error"].is_string()), "{summary}");
    let csv = std::fs::read_to_string(to.join("summary.csv")).unwrap();
    assert!(csv.contains(&format!(",{unreadable},1")), "{csv}");
    // The open project is left as it is, and one converted opens with only the file's map.
    assert_eq!(s.project.maps.len(), maps);
    s.run("project.open", &json!({"path": to.join("a.lyrx.rgis")})).unwrap();
    assert_eq!(s.project.maps.iter().map(|m| m.layers.len()).collect::<Vec<_>>(), [1]);
    s.run("project.open", &json!({"path": to.join("deeper/b.mapx.rgis")})).unwrap();
    assert_eq!(s.project.maps.iter().map(|m| m.name.as_str()).collect::<Vec<_>>(), ["B"]);
    // Run again, it keeps what it made and tries what failed.
    let mut s = sample();
    let out = s.run("project.convertArcgis", &p).unwrap();
    assert_eq!((&out["converted"], &out["kept"], &out["failed"]), (&json!(0), &json!(3), &json!(1)), "{out}");
}

#[test]
fn a_stopped_conversion_keeps_what_it_finished() {
    let (_dir, from, to) = to_convert();
    let p = json!({"path": from, "folder": to});
    let run = |control: std::sync::Arc<rustgis_analysis::control::Control>| {
        let mut s = sample();
        let run = crate::cmd::exports::export_start(&mut s, "project.convertArcgis", &p).unwrap();
        let started = run.started();
        let done = run.run(&control);
        crate::cmd::exports::export_land(&mut s, started, done)
    };
    let mut stopped = 0;
    for n in 1..60 {
        let _ = std::fs::remove_dir_all(&to);
        let Err(e) = run(rustgis_analysis::control::Control::cancelled_at_look(n)) else { break };
        assert!(e.contains("cancelled"), "{e}");
        stopped += 1;
        // Whatever is there opens, and the next run finishes the rest.
        let out = run(rustgis_analysis::control::Control::new()).unwrap();
        let sum = out["converted"].as_u64().unwrap() + out["kept"].as_u64().unwrap();
        assert_eq!((sum, &out["failed"]), (3, &json!(1)), "{n}: {out}");
        assert!(to.join("a.lyrx.losses.json").is_file() && to.join("deeper/b.mapx.rgis").is_file());
    }
    assert!(stopped > 3, "{stopped}");
}

#[test]
fn what_cant_be_converted_is_refused() {
    let dir = portal::Scratch::new().unwrap();
    let mut s = sample();
    let folder = dir.0.join("to");
    for p in [
        json!({"folder": folder}),
        json!({"path": dir.0}),
        json!({"path": dir.0, "url": "https://example.com", "folder": folder}),
        json!({"path": dir.0.join("gone"), "folder": folder}),
        json!({"path": dir.0, "folder": folder}),
        json!({"url": "file:///etc/passwd", "folder": folder}),
    ] {
        assert!(s.run("project.convertArcgis", &p).is_err(), "{p}");
    }
    assert!(!folder.exists());
}

#[test]
fn a_services_layer_comes_with_its_look() {
    let layer = json!({"id": 3, "name": "Wells", "type": "Feature Layer", "geometryType": "esriGeometryPoint",
        "url": "http://127.0.0.1:9/arcgis/rest/services/W/MapServer/3",
        "drawingInfo": {"renderer": {"type": "simple", "symbol": {"type": "esriSMS", "style": "esriSMSCircle", "color": [200, 10, 20, 255], "size": 8}}}});
    let mut s = sample();
    let out = s.run("project.importArcgis", &json!({"text": layer.to_string(), "name": "Wells.json"})).unwrap();
    assert_eq!((&out["map"], &out["layers"]), (&json!("Wells"), &json!(["Wells"])), "{out}");
    let notes = json!({"layers": [{"featureSet": {"geometryType": "esriGeometryPoint", "features": [
        {"geometry": {"x": 7.5, "y": 46.9, "spatialReference": {"wkid": 4326}}, "attributes": {"NAME": "Bern"}}]},
        "layerDefinition": {"name": "Notes", "geometryType": "esriGeometryPoint", "fields": [{"name": "NAME", "type": "esriFieldTypeString"}],
            "drawingInfo": {"renderer": {"type": "simple", "symbol": {"type": "esriSMS", "color": [200, 10, 20, 255], "size": 8}}}}}]});
    let out = s.run("project.importArcgis", &json!({"text": notes.to_string()})).unwrap();
    assert_eq!(out["layers"], json!(["Notes"]), "{out}");
    let l = s.map().layer_by_name("Notes").unwrap();
    assert_eq!((l.dataset.features.len(), l.geometry_type()), (1, GeometryType::Point));
    assert!(drawn(&s, "Notes").contains("c80a14"), "{}", drawn(&s, "Notes"));
}

/// Imports every file of the folder `RUSTGIS_ARCGIS_FILES` names, for a person looking at what real
/// files lose: none may panic or take long.
#[test]
#[ignore = "needs a folder of ArcGIS Pro files"]
fn corpus() {
    let Ok(root) = std::env::var("RUSTGIS_ARCGIS_FILES") else { return };
    let (mut todo, mut files) = (vec![std::path::PathBuf::from(root)], Vec::new());
    while let Some(dir) = todo.pop() {
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            let path = e.path();
            if path.is_dir() {
                todo.push(path);
            } else if cim::is_file(&path.to_string_lossy())
                || path.extension().and_then(|e| e.to_str()).is_some_and(|e| matches!(e, "stylx" | "mpkx" | "ppkx" | "lpkx" | "aptx"))
            {
                files.push(path);
            }
        }
    }
    files.sort();
    let (mut done, mut layers, mut slow) = (0, 0, Vec::new());
    let mut errors = std::collections::BTreeMap::<String, usize>::new();
    for path in files {
        let mut s = Session::new(crate::Project::default());
        let at = web_time::Instant::now();
        let command = if path.extension().is_some_and(|e| e == "stylx") { "style.addArcgis" } else { "project.importArcgis" };
        match s.run(command, &json!({"path": path.display().to_string()})) {
            Ok(out) => {
                done += 1;
                layers += out["layers"].as_array().map_or(0, Vec::len);
            }
            Err(e) => *errors.entry(e.chars().take(120).collect()).or_default() += 1,
        }
        let took = at.elapsed().as_secs_f64();
        if took > 5.0 {
            slow.push(format!("{took:.1} s {}", path.file_name().unwrap_or_default().to_string_lossy()));
        }
    }
    println!("{done} files, {layers} layers; {errors:#?}; slow: {slow:#?}");
    assert!(!errors.keys().any(|e| e.contains("panic") || e.contains("internal")), "{errors:?}");
}

/// Draws each case of `RUSTGIS_SERVICE_CASES` (a service's layers with what they hold, and the
/// view its server drew) to `<case>.png` in `RUSTGIS_SERVICE_OUT`, to compare with that drawing.
#[test]
#[ignore = "needs a folder of services"]
fn service_corpus() {
    let (Ok(root), Ok(to)) = (std::env::var("RUSTGIS_SERVICE_CASES"), std::env::var("RUSTGIS_SERVICE_OUT")) else { return };
    let only = std::env::var("RUSTGIS_SERVICE_ONLY").unwrap_or_default();
    let mut dirs: Vec<_> = std::fs::read_dir(root).unwrap().flatten().map(|e| e.path()).collect();
    dirs.sort();
    for dir in dirs {
        let read = |f: &str| std::fs::read_to_string(dir.join(f)).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok());
        let Some(case) = read("case.json") else { continue };
        let name = dir.file_name().unwrap().to_string_lossy().into_owned();
        if !only.is_empty() && !only.split(',').any(|o| o == name) {
            continue;
        }
        let (service, web) = (read("service.json"), read("webmap.json"));
        let mut layers = Vec::new();
        for d in case["data"].as_array().unwrap() {
            let file = d["file"].as_str().unwrap();
            let (def, over) = match (&service, &web) {
                (Some(service), _) => (service["layers"].as_array().unwrap().iter().find(|l| l["id"] == d["layer"]).cloned(), None),
                (_, Some(web)) => (
                    read(&file.replace(".json", ".definition.json")),
                    layer_of(&web["operationalLayers"], d["layer"].as_str().unwrap_or("?")),
                ),
                _ => continue,
            };
            let (Some(def), Some(rows)) = (def, read(file)) else {
                println!("{name}: {file} isn't read");
                continue;
            };
            let mut layer = json!({"title": def["name"], "visibility": true,
                "featureCollection": {"layers": [{"layerDefinition": def, "featureSet": rows}]}});
            for key in ["opacity", "blendMode", "effect"] {
                if let Some(v) = over.and_then(|o| o.get(key)) {
                    layer[key] = v.clone();
                }
            }
            layers.push(layer);
        }
        // A web map lists what is drawn first, first.
        if service.is_some() {
            layers.reverse();
        }
        let e = case["extent"].as_array().unwrap();
        let reference = json!({"wkid": case["wkid"]});
        let map = json!({"operationalLayers": layers, "baseMap": {"baseMapLayers": []}, "spatialReference": reference,
            "initialState": {"viewpoint": {"targetGeometry":
                {"xmin": e[0], "ymin": e[1], "xmax": e[2], "ymax": e[3], "spatialReference": reference}}}});
        let mut s = Session::new(crate::Project::default());
        s.view_size = (800.0, 600.0);
        let out = match s.run("project.importArcgis", &json!({"text": map.to_string(), "name": "x.json"})) {
            Ok(out) => out,
            Err(e) => {
                println!("{name}: {e}");
                continue;
            }
        };
        println!("{name}: {} of {}; {}", out["layers"].as_array().map_or(0, Vec::len), layers.len(), out["notes"]);
        // Drawn without labels, as the references are.
        for l in &mut s.map_mut().layers {
            l.labels.enabled = false;
        }
        let png = crate::cmd::share::map_png(&mut s, Some(3200.0), Some(2400.0), Some(384.0)).unwrap();
        std::fs::write(std::path::Path::new(&to).join(format!("{name}.png")), png).unwrap();
    }
}

/// The web map's layer of an id, in its groups too.
fn layer_of<'v>(layers: &'v Value, id: &str) -> Option<&'v Value> {
    layers.as_array()?.iter().find_map(|l| if l["id"] == id { Some(l) } else { layer_of(&l["layers"], id) })
}

/// Imports each address of `RUSTGIS_ARCGIS_URLS`, or converts it into `RUSTGIS_ARCGIS_TO`.
#[test]
#[ignore = "asks web services"]
fn addresses() {
    let Ok(urls) = std::env::var("RUSTGIS_ARCGIS_URLS") else { return };
    for url in urls.split_whitespace() {
        let mut s = Session::new(crate::Project::default());
        let out = match std::env::var("RUSTGIS_ARCGIS_TO") {
            Ok(to) => s.run("project.convertArcgis", &json!({"url": url, "folder": to})),
            Err(_) => s.run("project.importArcgis", &json!({"url": url})),
        };
        match out {
            Ok(out) => println!("{url}: {out:#}"),
            Err(e) => println!("{url}: {e}"),
        }
        for l in s.project.maps.iter().flat_map(|m| &m.layers) {
            println!("  {}: {} features, {:?}", l.name, l.dataset.features.len(), l.source.as_ref().and_then(|s| s.error.clone()));
        }
    }
}
