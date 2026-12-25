//! ArcGIS Pro files dropped on the desktop window, through the actual app frame.
use egui_kittest::kittest::Queryable;
use rustgis_ui_egui::RustGisApp;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// A file dropped on the window.
#[derive(Debug)]
struct Dropped(PathBuf);

impl egui::DroppedFile for Dropped {
    fn path(&self) -> &Path {
        &self.0
    }
    fn bytes(&self) -> Result<Vec<u8>, String> {
        std::fs::read(&self.0).map_err(|e| e.to_string())
    }
}

fn harness() -> egui_kittest::Harness<'static, RustGisApp> {
    egui_kittest::Harness::builder().with_size(egui::vec2(1400.0, 860.0)).with_max_steps(64).build_ui_state(
        |ui, app: &mut RustGisApp| {
            let ctx = ui.ctx().clone();
            app.logic(&ctx);
            app.ui(ui);
        },
        RustGisApp::with_sample(),
    )
}

/// Drops `files` and draws until `landed`.
fn drop_files(h: &mut egui_kittest::Harness<'static, RustGisApp>, files: &[&Path], landed: impl Fn(&RustGisApp) -> bool) {
    h.step();
    for f in files {
        h.input_mut().dropped_files.push(std::sync::Arc::new(Dropped(f.to_path_buf())));
    }
    let end = std::time::Instant::now() + std::time::Duration::from_secs(60);
    h.step();
    while !landed(h.state()) {
        assert!(std::time::Instant::now() < end, "nothing landed: {:?}", h.state().session.notices);
        std::thread::sleep(std::time::Duration::from_millis(5)); // test-wait: polling for the read to land
        h.step();
    }
}

/// One layer, "Towns", whose data isn't there.
fn layer() -> Value {
    json!({"type": "CIMFeatureLayer", "name": "Towns", "uRI": "CIMPATH=map/a.json", "visibility": true, "transparency": 25,
        "featureTable": {"type": "CIMFeatureTable", "dataConnection": {
            "type": "CIMStandardDataConnection", "workspaceFactory": "Shapefile", "workspaceConnectionString": "DATABASE=.", "dataset": "gone"}},
        "renderer": {"type": "CIMSimpleRenderer", "symbol": {"type": "CIMSymbolReference", "symbol": {"type": "CIMPointSymbol"}}}})
}

/// A dropped layer file or map becomes a map of the open project, says what it lost, and one Undo
/// takes it away.
#[test]
fn a_dropped_layer_file_or_map_is_imported_and_undone() {
    let dir = tempfile::tempdir().unwrap();
    let lyrx = json!({"type": "CIMLayerDocument", "version": "3.3.0", "layers": ["CIMPATH=map/a.json"], "layerDefinitions": [layer()]});
    let mapx = json!({"type": "CIMMapDocument", "version": "3.3.0",
        "mapDefinition": {"type": "CIMMap", "name": "Dropped map", "uRI": "CIMPATH=map/map.json", "layers": ["CIMPATH=map/a.json"]},
        "layerDefinitions": [layer()]});
    // The extension in capitals too, as some systems write it.
    for (name, text) in [("towns.lyrx", lyrx), ("PLAN.MAPX", mapx)] {
        let path = dir.path().join(name);
        std::fs::write(&path, text.to_string()).unwrap();
        let mut h = harness();
        let maps = h.state().session.project.maps.len();
        drop_files(&mut h, &[&path], |app| app.session.project.maps.len() > maps);
        let session = &mut h.state_mut().session;
        assert_eq!(session.project.maps.len(), maps + 1, "{name}");
        assert_eq!(session.map().layer_by_name("Towns").map(|l| l.transparency), Some(25.0), "{name}");
        let lost = rustgis_engine::data::loss::LossCode::DroppedUnreadableLayer;
        assert!(session.notices.iter().any(|n| n.loss() == Some(lost)), "{name}: {:?}", session.notices);
        session.run("edit.undo", &json!({})).unwrap();
        assert_eq!(session.project.maps.len(), maps, "{name}: one Undo");
    }
}

/// A dropped `.stylx` adds its symbols to the project's styles, and no layer.
#[test]
fn a_dropped_style_adds_its_symbols() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("small.stylx");
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch(
        "CREATE TABLE ITEMS (ID INTEGER PRIMARY KEY, CLASS INTEGER, CATEGORY TEXT, NAME TEXT, TAGS TEXT, CONTENT TEXT, KEY TEXT UNIQUE)",
    )
    .unwrap();
    let dot = json!({"type": "CIMPointSymbol", "symbolLayers": [{"type": "CIMVectorMarker", "enable": true, "size": 8,
        "frame": {"xmin": -1, "ymin": -1, "xmax": 1, "ymax": 1}, "markerGraphics": [{"type": "CIMMarkerGraphic",
            "geometry": {"rings": [[[-1, -1], [-1, 1], [1, 1], [1, -1], [-1, -1]]]},
            "symbol": {"type": "CIMPolygonSymbol", "symbolLayers": [{"type": "CIMSolidFill", "enable": true,
                "color": {"type": "CIMRGBColor", "values": [200, 0, 0, 100]}}]}}]}]});
    db.execute(
        "INSERT INTO ITEMS (CLASS, CATEGORY, NAME, TAGS, CONTENT, KEY) VALUES (3, 'Mine', 'Red box', '', ?1, 'a')",
        [dot.to_string()],
    )
    .unwrap();
    drop(db);
    let mut h = harness();
    let (styles, layers) = (h.state().session.project.styles.len(), h.state().session.map().layers.len());
    drop_files(&mut h, &[&path], |app| app.session.project.styles.len() > styles);
    let session = &h.state().session;
    assert_eq!((session.project.styles.len(), session.map().layers.len()), (styles + 1, layers));
    assert!(session.notices.iter().all(|n| !n.error), "{:?}", session.notices);
}

/// A dropped package lists its datasets to choose from, and adds the one chosen.
#[test]
fn a_dropped_package_asks_which_of_its_data_to_add() {
    use sevenz_rust2::{ArchiveEntry, ArchiveWriter, EncoderMethod};
    let dir = tempfile::tempdir().unwrap();
    let mut w = ArchiveWriter::new(std::io::Cursor::new(Vec::new())).unwrap();
    w.set_content_methods(vec![EncoderMethod::LZMA.into()]);
    let pkinfo = "<pkinfo><name>Plan</name><version>3.1</version><type>Project Package</type></pkinfo>";
    let point = |x: u8| {
        format!(
            r#"{{"type":"FeatureCollection","features":[{{"type":"Feature","properties":{{}},"geometry":{{"type":"Point","coordinates":[{x},45]}}}}]}}"#
        )
    };
    for (name, text) in [("esriinfo/item.pkinfo", pkinfo.to_string()), ("p30/towns.geojson", point(10)), ("p30/wells.geojson", point(11))] {
        w.push_archive_entry(ArchiveEntry::new_file(name), Some(std::io::Cursor::new(text.into_bytes()))).unwrap();
    }
    let path = dir.path().join("Plan.ppkx");
    std::fs::write(&path, w.finish().unwrap().into_inner()).unwrap();
    let mut h = harness();
    h.state_mut().session.set_packages_folder(Some(dir.path().join("unpacked")));
    let layers = h.state().session.map().layers.len();
    drop_files(&mut h, &[&path], |app| !app.ui.choosing.is_empty());
    let end = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while h.query_by_label_contains("wells").is_none() {
        assert!(std::time::Instant::now() < end, "the datasets were never listed: {:?}", h.state().session.notices);
        std::thread::sleep(std::time::Duration::from_millis(5)); // test-wait: polling for the list to be read
        h.step();
    }
    assert!(h.query_by_label_contains("towns").is_some());
    assert_eq!(h.state().session.map().layers.len(), layers, "nothing is added before the answer");
}
