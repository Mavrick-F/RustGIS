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
    assert!(drawn(&s, "Towns").contains("[200,0,0,"), "{}", drawn(&s, "Towns"));
}

#[test]
fn a_layer_takes_the_look_of_a_files_layer() {
    let mut s = sample();
    s.run("style.importArcgis", &json!({"layer": "Cities", "text": styled("gone", 201), "from": "Towns"})).unwrap();
    assert!(drawn(&s, "Cities").contains("[201,0,0,"));
    // The one layer that fits, its place, and refusals.
    s.run("style.importArcgis", &json!({"layer": "Cities", "text": styled("gone", 202)})).unwrap();
    assert!(drawn(&s, "Cities").contains("[202,0,0,"));
    let e = s.run("style.importArcgis", &json!({"layer": "Cities", "text": styled("gone", 203), "from": "Roads"})).unwrap_err();
    assert!(e.contains("Towns"), "{e}");
    assert!(s.run("style.importArcgis", &json!({"layer": "Countries", "text": styled("gone", 203)})).is_err());
    assert!(drawn(&s, "Cities").contains("[202,0,0,"));
}

/// A small style: a point symbol, one stored with the NUL Pro ends some with, a colour and a text symbol.
pub(crate) fn style_file(dir: &std::path::Path) -> String {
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
    assert!(drawn(&s, "Cities").contains("[100,0,0,"));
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
    assert!(drawn(&s, "Notes").contains("[200,10,20,"), "{}", drawn(&s, "Notes"));
}

/// Imports every file of the folder `RUSTGIS_ARCGIS_FILES` names, for a person looking at what real
/// files lose: none may panic or take long.
#[test]
#[ignore = "needs a folder of ArcGIS Pro files"]
fn corpus() {
    let Ok(root) = std::env::var("RUSTGIS_ARCGIS_FILES") else { return };
    // Or converts them all into the folder `RUSTGIS_ARCGIS_TO` names.
    if let Ok(to) = std::env::var("RUSTGIS_ARCGIS_TO") {
        let out = Session::new(crate::Project::default()).run("project.convertArcgis", &json!({"path": root, "folder": to}));
        println!("{}", serde_json::to_string(&out.unwrap()).unwrap().chars().take(3000).collect::<String>());
        return;
    }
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
            Err(e) if e.contains("no map") => println!("no map: {}", path.display()),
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

#[test]
fn pop_ups_and_templates_come_with_the_layer_and_what_its_fields_cant_hold_is_said() {
    let dir = std::env::temp_dir().join(format!("rustgis-arcgis-templates-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("trees.csv"), "KIND,AGE,X,Y\noak,120,1,2\n").unwrap();
    let doc = |dataset: &str| {
        json!({"type": "CIMMapDocument", "mapDefinition": {"type": "CIMMap", "name": "m", "standaloneTables": ["CIMPATH=t.json"]}, "tableDefinitions": [
        {"type": "CIMStandaloneTable", "name": "Trees", "uRI": "CIMPATH=t.json", "displayField": "KIND", "definitionExpression": "AGE > 5",
            "dataConnection": {"type": "CIMStandardDataConnection", "workspaceFactory": "DelimitedTextFile", "workspaceConnectionString": "DATABASE=.", "dataset": dataset},
            "popupInfo": {"type": "CIMPopupInfo", "title": "A {KIND}", "mediaInfos": [{"type": "CIMTableMediaInfo", "fields": ["AGE"]}]},
            "rowTemplates": [{"type": "CIMRowTemplate", "name": "Oak", "defaultValues": {"type": "PropertySet", "propertySetItems": ["kind", "oak", "AGE", "old", "GONE", 1]}}]}]})
        .to_string()
    };
    let mut s = sample();
    let out = s.run("project.importArcgis", &json!({"text": doc("trees.csv"), "dir": dir.to_string_lossy()})).unwrap();
    let Some(l) = s.map().layers.first() else { panic!("{out}") };
    assert_eq!(l.name, "Trees");
    let [t] = l.design.templates.as_slice() else { panic!("{:?}", l.design.templates) };
    assert_eq!(t.defaults, [("KIND".to_string(), rustgis_data::Value::Text("oak".into()))]);
    let note = out["notes"].as_array().unwrap().iter().find(|n| n["loss"] == LossCode::DroppedArcgisEditing.spec().id).unwrap();
    assert!(note.to_string().contains("can't hold"), "{note}");
    let id = l.id;
    let shown = s.run("identify.popup", &json!({"layer": id, "row": 0})).unwrap();
    assert_eq!((shown["title"].as_str(), &shown["parts"][0]["fields"]["rows"]), (Some("A oak"), &json!([["AGE", "120"]])));
    // A table of the project has neither: said.
    std::fs::write(dir.join("kinds.csv"), "KIND,AGE\noak,120\n").unwrap();
    let out = s.run("project.importArcgis", &json!({"text": doc("kinds.csv"), "dir": dir.to_string_lossy()})).unwrap();
    assert_eq!(s.project.tables.last().and_then(|t| t.definition_query.as_deref()), Some("AGE > 5"));
    let notes = out["notes"].to_string();
    assert!(notes.contains(LossCode::DroppedArcgisPopup.spec().id) && notes.contains(LossCode::DroppedArcgisEditing.spec().id), "{notes}");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_layers_moved_data_is_read_where_the_import_is_told() {
    let mut s = sample();
    let dir = portal::Scratch::new().unwrap();
    let path = dir.0.join("elsewhere.gpkg");
    s.run("share.exportLayer", &json!({"layer": "Cities", "path": path})).unwrap();
    let file = layer_file("towns");
    s.run("project.importArcgis", &json!({"text": file, "sources": {"TOWNS": path}})).unwrap();
    assert!(!s.map().layer_by_name("Towns").unwrap().dataset.features.is_empty());
    let e = s.run("project.importArcgis", &json!({"text": file, "sources": {"Rivers": path}})).unwrap_err();
    assert!(e.to_string().contains("no layer Rivers"), "{e}");
    assert!(s.run("project.importArcgis", &json!({"text": file, "sources": {"Towns": 5}})).is_err());
}

/// A page of a map frame, a legend and a text in the font `font`.
fn page_file(font: &str) -> String {
    let mut file: Value = serde_json::from_str(&layer_file("gone")).unwrap();
    let ring = |x: f64, y: f64| json!({"rings": [[[x, y], [x + 3.0, y], [x + 3.0, y + 2.0], [x, y + 2.0], [x, y]]]});
    let symbol = json!({"type": "CIMSymbolReference", "symbol": {"type": "CIMTextSymbol", "fontFamilyName": font, "height": 10,
        "verticalAlignment": "Bottom", "horizontalAlignment": "Left"}});
    let item = json!({"type": "CIMHorizontalLegendItem", "name": "Towns", "layer": "CIMPATH=map/a.json", "isVisible": true,
        "showLayerName": true, "showGroupLayerName": true, "labelSymbol": symbol, "groupLayerNameSymbol": symbol});
    let text = json!({"type": "CIMParagraphTextGraphic", "text": "Some words", "symbol": symbol, "shape": ring(1.0, 8.0)});
    file["type"] = json!("CIMLayoutDocument");
    file["layerDefinitions"][1]["renderer"]["label"] = json!(" ");
    file["mapDefinitions"] = json!([{"type": "CIMMap", "name": "Main", "uRI": "CIMPATH=map/map.json", "layers": ["CIMPATH=map/g.json"],
        "spatialReference": {"wkid": 4326}}]);
    file["layoutDefinition"] = json!({"type": "CIMLayout", "name": "Page", "uRI": "CIMPATH=layout/page.json",
        "page": {"type": "CIMPage", "height": 11, "width": 8.5, "units": {"uwkid": 109008}}, "elements": [
        {"type": "CIMMapFrame", "name": "Frame", "visible": true, "uRI": "CIMPATH=map/map.json", "frame": ring(1.0, 1.0),
            "view": {"type": "CIMMapView", "viewableObjectPath": "CIMPATH=map/map.json", "viewingMode": "Map",
                "camera": {"type": "CIMViewCamera", "x": 5, "y": 6, "scale": 100_000}}},
        {"type": "CIMLegend", "name": "Legend", "visible": true, "mapFrame": "Frame", "frame": ring(1.0, 4.0), "items": [item]},
        {"type": "CIMGraphicElement", "name": "Text", "visible": true, "graphic": text}]});
    file.to_string()
}

#[test]
fn a_page_keeps_its_legend_and_says_which_fonts_are_missing() {
    use rustgis_map::layout::{ElementKind, TextVAlign};
    let mut s = sample();
    let out = s.run("project.importArcgis", &json!({"text": page_file("No Such Font"), "dir": "/nowhere"})).unwrap();
    let page = s.project.layouts.iter().find(|l| l.name == "Page").unwrap();
    let spacing = page.elements.iter().find_map(|e| if let ElementKind::Legend { spacing, .. } = &e.kind { spacing.clone() } else { None });
    let spacing = spacing.unwrap();
    // Its group's name is over it, and its blank label leaves its patch alone.
    assert_eq!((spacing.group_over("Towns"), spacing.is_bare("Towns")), (Some("Base"), true));
    assert!(page.elements.iter().any(|e| matches!(e.kind, ElementKind::Text { valign: TextVAlign::Top, .. })));
    let fonts = |out: &Value| out["notes"].to_string().matches("in the font").count();
    assert_eq!(fonts(&out), 1, "{}", out["notes"]);
    assert!(out["notes"].to_string().contains("No Such Font"));
    // A font that is here is no loss.
    if let Some(here) = rustgis_render::families::installed().first() {
        let out = s.run("project.importArcgis", &json!({"text": page_file(&here.name), "dir": "/nowhere"})).unwrap();
        assert_eq!(fonts(&out), 0, "{}", out["notes"]);
    }
}
