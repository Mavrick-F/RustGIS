use super::*;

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
    let mut s = Session::sample();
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

#[test]
fn a_file_that_is_no_arcgis_file_is_refused() {
    let mut s = Session::sample();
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
    let mut s = Session::sample();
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
    let mut s = Session::sample();
    s.run("project.importArcgis", &json!({"text": styled("gone", 200), "dir": "/nowhere"})).unwrap();
    assert!(drawn(&s, "Towns").contains("c80000"), "{}", drawn(&s, "Towns"));
}

#[test]
fn a_layer_takes_the_look_of_a_files_layer() {
    let mut s = Session::sample();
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
    let mut s = Session::sample();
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
            } else if cim::is_file(&path.to_string_lossy()) || path.extension().is_some_and(|e| e == "stylx") {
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

#[test]
fn pop_ups_and_templates_come_with_the_layer_and_what_its_fields_cant_hold_is_said() {
    let dir = std::env::temp_dir().join(format!("rustgis-arcgis-templates-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("trees.csv"), "KIND,AGE\noak,120\n").unwrap();
    let doc = |dataset: &str| {
        json!({"type": "CIMMapDocument", "mapDefinition": {"type": "CIMMap", "name": "m", "standaloneTables": ["CIMPATH=t.json"]}, "tableDefinitions": [
        {"type": "CIMStandaloneTable", "name": "Trees", "uRI": "CIMPATH=t.json", "displayField": "KIND",
            "dataConnection": {"type": "CIMStandardDataConnection", "workspaceFactory": "DelimitedTextFile", "workspaceConnectionString": "DATABASE=.", "dataset": dataset},
            "popupInfo": {"type": "CIMPopupInfo", "title": "A {KIND}", "mediaInfos": [{"type": "CIMTableMediaInfo", "fields": ["AGE"]}]},
            "rowTemplates": [{"type": "CIMRowTemplate", "name": "Oak", "defaultValues": {"type": "PropertySet", "propertySetItems": ["kind", "oak", "AGE", "old", "GONE", 1]}}]}]})
        .to_string()
    };
    let mut s = Session::sample();
    let out = s.run("project.importArcgis", &json!({"text": doc("trees.csv"), "dir": dir.to_string_lossy()})).unwrap();
    let l = s.map().layers.first().unwrap();
    assert_eq!(l.name, "Trees");
    let [t] = l.design.templates.as_slice() else { panic!("{:?}", l.design.templates) };
    assert_eq!(t.defaults, [("KIND".to_string(), rustgis_data::Value::Text("oak".into()))]);
    let note = out["notes"].as_array().unwrap().iter().find(|n| n["loss"] == LossCode::DroppedArcgisEditing.spec().id).unwrap();
    assert!(note.to_string().contains("can't hold"), "{note}");
    let id = l.id;
    let shown = s.run("identify.popup", &json!({"layer": id, "row": 0})).unwrap();
    assert_eq!((shown["title"].as_str(), &shown["parts"][0]["fields"]["rows"]), (Some("A oak"), &json!([["AGE", "120"]])));
    // Data that isn't found: both wait for it.
    s.run("project.importArcgis", &json!({"text": doc("gone.csv"), "dir": dir.to_string_lossy()})).unwrap();
    let l = s.map().layers.first().unwrap();
    assert!(l.popup.is_some() && l.design.templates.len() == 1);
    std::fs::remove_dir_all(&dir).ok();
}
