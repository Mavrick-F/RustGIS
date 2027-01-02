use crate::common::gpkg_regression_fixture::{add_gpkg_raster_table, add_scaled_uint16_coverage_table};
use crate::common::scaled_raster_fixture::scaled_dir;
use crate::common::{new_session, world};
use rustgis_engine::Project;
use serde_json::json;

/// The raster tables of a GeoPackage in a zip aren't read there: they are counted and named, once,
/// and a pick of one says why it isn't there (#6151).
#[test]
#[cfg(not(target_arch = "wasm32"))]
fn a_zipped_geopackages_raster_tables_are_said() {
    use rustgis_data::loss::LossCode;
    let dir = std::env::temp_dir().join(format!("rustgis-gpkg-zip-rasters-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let zip = |name: &str, inner: &std::path::Path| {
        let path = dir.join(name);
        std::fs::write(&path, rustgis_data::zip::write(&[("in.gpkg".to_string(), std::fs::read(inner).unwrap())]).unwrap()).unwrap();
        path
    };
    let inner = dir.join("in.gpkg");
    world().run("share.exportLayer", &json!({"layer":"Cities", "path":inner, "tableName":"pts"})).unwrap();
    let plain = zip("plain.zip", &inner);
    let conn = rusqlite::Connection::open(&inner).unwrap();
    add_gpkg_raster_table(&conn, "dem", None, &[]);
    add_gpkg_raster_table(&conn, "slope", None, &[]);
    drop(conn);
    let mixed = zip("mixed.zip", &inner);
    let only = dir.join("only.gpkg");
    let conn = rusqlite::Connection::open(&only).unwrap();
    add_gpkg_raster_table(&conn, "dem", None, &[]);
    drop(conn);
    let zip_of = |name: &str, files: &[(&str, &std::path::Path)]| {
        let path = dir.join(name);
        let files: Vec<_> = files.iter().map(|(n, p)| (n.to_string(), std::fs::read(p).unwrap())).collect();
        std::fs::write(&path, rustgis_data::zip::write(&files).unwrap()).unwrap();
        path
    };
    let csv = dir.join("a.csv");
    std::fs::write(&csv, "name,n\na,1\nb,2\n").unwrap();
    let beside = zip_of("beside.zip", &[("a.csv", &csv), ("in.gpkg", &only)]);
    let two = zip_of("two.zip", &[("north/in.gpkg", &inner), ("south/in.gpkg", &only)]);
    let only = zip("only.zip", &only);
    let said = "raster tables of in.gpkg not added ('dem', 'slope'): unzip it and add in.gpkg by itself";
    for bytes in [false, true] {
        let add = |path: &std::path::Path, layer: Option<&str>| {
            let mut s = new_session(Project::default());
            let mut p = layer.map_or(json!({}), |l| json!({"layer": l}));
            let done = if bytes {
                p["fileName"] = json!(path.file_name().unwrap().to_str().unwrap());
                p["data"] = json!(base64::Engine::encode(&base64::engine::general_purpose::STANDARD, std::fs::read(path).unwrap()));
                s.run("layer.addDataBytes", &p)
            } else {
                p["path"] = json!(path);
                s.run("layer.addData", &p)
            };
            (s, done.map_err(|e| e.to_string()))
        };
        let (s, done) = add(&mixed, None);
        done.unwrap();
        assert_eq!(s.map().layers.len(), 1, "bytes={bytes}");
        let lost: Vec<_> = s.notices.iter().filter(|n| n.text.contains("raster table")).collect();
        assert_eq!(lost.len(), 1, "bytes={bytes}: {:?}", s.notices);
        assert!(lost[0].text.contains(&format!("2 {said}")) && lost[0].loss() == Some(LossCode::DroppedFeature), "{:?}", lost[0]);

        let (s, done) = add(&plain, None);
        done.unwrap();
        assert!(s.notices.iter().all(|n| n.loss().is_none()), "bytes={bytes}: {:?}", s.notices);

        // The table picked was found: the others were left out on purpose.
        let (s, done) = add(&mixed, Some("pts"));
        done.unwrap();
        assert!(s.notices.iter().all(|n| !n.text.contains("raster table")), "bytes={bytes}: {:?}", s.notices);

        let error = add(&mixed, Some("dem")).1.unwrap_err();
        assert!(error.contains("no layer 'dem' (layers: pts)") && error.contains(said), "bytes={bytes}: {error}");
        for pick in [None, Some("dem")] {
            let error = add(&only, pick).1.unwrap_err();
            assert!(error.contains("1 raster table of in.gpkg not added ('dem')"), "bytes={bytes}: {error}");
        }

        // Beside another file that is read: the loss keeps its code.
        let (s, done) = add(&beside, None);
        done.unwrap();
        let lost: Vec<_> = s.notices.iter().filter(|n| n.text.contains("raster table")).collect();
        assert_eq!(lost.len(), 1, "bytes={bytes}: {:?}", s.notices);
        assert_eq!(lost[0].loss(), Some(LossCode::DroppedFeature), "bytes={bytes}");

        // Each GeoPackage is named by its path in the zip, and none when another holds the pick.
        let (s, done) = add(&two, None);
        done.unwrap();
        for folder in ["north", "south"] {
            let said = format!("of {folder}/in.gpkg not added");
            assert!(s.notices.iter().any(|n| n.text.contains(&said)), "bytes={bytes}: {:?}", s.notices);
        }
        let (s, done) = add(&two, Some("pts"));
        done.unwrap();
        assert!(s.notices.iter().all(|n| !n.text.contains("raster table")), "bytes={bytes}: {:?}", s.notices);
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// A GeoPackage coverage's scale and offset are always applied when it is read, so `raster.scaled`
/// says so and leaves it, on disk or uploaded (#3954).
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn raster_scaled_leaves_a_geopackage_coverage_as_it_is() {
    use base64::Engine;
    let guard = scaled_dir("switch-gpkg");
    let path = guard.0.join("r_scaled.gpkg");
    add_scaled_uint16_coverage_table(&rusqlite::Connection::open(&path).unwrap());
    let data = base64::engine::general_purpose::STANDARD.encode(std::fs::read(&path).unwrap());
    let mut s = new_session(Project::default());
    s.run("layer.addData", &json!({"path": path, "layer": "r_scaled", "name": "disk"})).unwrap();
    s.run("layer.addDataBytes", &json!({"fileName": "r_scaled.gpkg", "data": data, "layer": "r_scaled", "name": "upload"})).unwrap();
    for name in ["disk", "upload"] {
        // Neither the menu nor the Source tab offers it.
        assert_eq!(s.map().layer_by_name(name).unwrap().raster.as_ref().unwrap().other_units(), None, "{name}");
        for p in [json!({"layer": name}), json!({"layer": name, "scaled": false})] {
            let (depth, mark) = (s.undo_depth(), s.notice_mark());
            let answer = s.run("raster.scaled", &p).unwrap();
            assert_eq!(answer["changed"], false, "{answer}");
            let said = s.notices_since(mark);
            let why = format!("{name}: a GeoPackage coverage's scale and offset are always applied");
            assert!(said.iter().any(|n| n.text.contains(&why)), "{said:?}");
            assert_eq!(s.undo_depth(), depth);
            let read = s.map().layer_by_name(name).unwrap().raster.as_ref().unwrap().preview_ok("test fixture").unwrap();
            assert_eq!(read.value(0, 1, 0), Some(100.5));
        }
    }
}
