use crate::common::layer_fixtures::las_bytes;
use crate::common::new_session;
use rustgis_engine::{Project, Session};
use serde_json::{Value, json};

/// LiDAR point clouds: read in place (a project keeps the file's path, not its points), coloured
/// by ASPRS class, from a path and from an upload.
#[test]
fn lidar_point_clouds() {
    use base64::Engine;
    let dir = std::env::temp_dir().join(format!("rustgis-lidar-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let pts: Vec<(f64, f64, f64, u8)> =
        (0..200).map(|i| (10.0 + f64::from(i) / 200.0, 50.5, 300.0 + f64::from(i % 50), if i % 2 == 0 { 2 } else { 6 })).collect();
    let path = dir.join("scan.las");
    std::fs::write(&path, las_bytes(&pts)).unwrap();
    let mut s = new_session(Project::default());
    let r = s.run("layer.addData", &json!({"path": path.display().to_string()})).unwrap();
    assert_eq!(r["streamed"], true, "{r}");
    let id = r["layer"].as_u64().unwrap() as u32;
    let l = s.map().layer(id).unwrap();
    match &l.renderer {
        rustgis_map::Renderer::Unique { field, classes, .. } => {
            assert_eq!(field, "classification");
            let ground = classes.iter().find(|(v, _)| v == "2").unwrap();
            assert_eq!(ground.1.fill, rustgis_map::Rgba::rgb(0xA6, 0x7C, 0x52));
        }
        other => panic!("{other:?}"),
    }
    // The project names the file; reopened, the points are read from it again.
    let text = serde_json::to_string(&s.project).unwrap();
    assert!(text.contains("scan.las") && text.len() < 20_000, "{}", text.len());
    let mut t = new_session(Project::default());
    t.run("project.openText", &json!({"text": text})).unwrap();
    let again = t.map().layer_by_name("scan").unwrap().source.as_ref().unwrap();
    assert!(again.is_open(), "{:?}", again.error);
    // An upload, and one class only: by elevation.
    let one: Vec<_> = pts.iter().map(|p| (p.0, p.1, p.2, 2)).collect();
    let b64 = base64::engine::general_purpose::STANDARD.encode(las_bytes(&one));
    let r = s.run("layer.addDataBytes", &json!({"fileName": "ground.las", "data": b64})).unwrap();
    let l = s.map().layer(r["layer"].as_u64().unwrap() as u32).unwrap();
    assert!(matches!(&l.renderer, rustgis_map::Renderer::Graduated { field, .. } if field == "z"), "{:?}", l.renderer);
    // Not a point cloud.
    assert!(s.run("layer.addDataBytes", &json!({"fileName": "junk.laz", "data": "AAAA"})).is_err());
    let _ = std::fs::remove_dir_all(dir);
}

/// A window restores a saved local point cloud off the frame even when no CRS override was
/// saved, while a headless session opens it directly and never enters the bounded pending wait.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn saved_point_cloud_without_lidar_crs_follows_session_open_policy() {
    struct TempDir(std::path::PathBuf);
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let dir = TempDir(std::env::temp_dir().join(format!("rustgis-lidar-no-crs-{}", std::process::id())));
    let _ = std::fs::remove_dir_all(&dir.0);
    std::fs::create_dir_all(&dir.0).unwrap();
    let cloud = dir.0.join("survey.las");
    std::fs::write(&cloud, las_bytes(&[(10.0, 50.0, 300.0, 2)])).unwrap();
    let project = dir.0.join("survey.rgis");
    let mut saved = new_session(Project::default());
    saved.run("layer.addData", &json!({"path": cloud})).unwrap();
    assert!(saved.map().layers[0].source.as_ref().unwrap().lidar_crs.is_none());
    saved.run("project.save", &json!({"path": project})).unwrap();

    let mut window = new_session(Project::default());
    window.in_place_wait = false;
    window.run("project.open", &json!({"path": project})).unwrap();
    let window_source = window.map().layers[0].source.as_ref().unwrap();
    assert!(window_source.is_pending(), "the window must restore the point cloud off the frame");
    assert!(!window_source.is_open());
    let window_source = window.map_mut().layers[0].source.as_mut().unwrap();
    window_source.wait_open(std::time::Duration::from_secs(10)).unwrap();
    assert!(window_source.is_open(), "the deferred window open must finish");
    assert!(!window_source.is_pending());

    let mut headless = new_session(Project::default());
    headless.run("project.open", &json!({"path": project})).unwrap();
    let headless_source = headless.map().layers[0].source.as_ref().unwrap();
    assert!(headless_source.is_open(), "the headless session must restore the point cloud directly");
    assert!(!headless_source.is_pending());

    drop((saved, window, headless));
}

/// The fixture `schema/fixtures/vpc_layer.rgis` (a project saved with a `.vpc` layer) reopens its
/// tiles through the list beside it: every point, and no loss said.
#[test]
fn a_saved_virtual_point_cloud_reopens_from_its_fixture() {
    let dir = std::env::temp_dir().join(format!("rustgis-vpc-fixture-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("a.las"), las_bytes(&[(10.0, 50.5, 300.0, 2), (10.1, 50.5, 310.0, 6)])).unwrap();
    std::fs::write(dir.join("b.las"), las_bytes(&[(10.5, 50.5, 320.0, 2)])).unwrap();
    let tiles: Vec<_> = ["./a.las", "./b.las"].iter().map(|h| json!({"type": "Feature", "assets": {"data": {"href": h}}})).collect();
    std::fs::write(dir.join("county.vpc"), json!({"type": "FeatureCollection", "features": tiles}).to_string()).unwrap();
    let path = dir.join("vpc_layer.rgis");
    std::fs::write(&path, include_str!("../../../../schema/fixtures/vpc_layer.rgis")).unwrap();
    let mut s = new_session(Project::default());
    let mark = s.notice_mark();
    s.run("project.open", &json!({"path": path.display().to_string()})).unwrap();
    let info = s.run("info.project", &json!({"nameFilter": "county"})).unwrap();
    let notices = s.notices_since(mark);
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(info["layers"][0]["features"], 3, "{info}");
    assert!(notices.iter().all(|n| n.loss().is_none()), "{notices:?}");
}

/// The fixture `schema/fixtures/vpc_layer_colours.rgis` (a `.vpc` layer saved with colour fields)
/// reopens over tiles that have none now: its colour fields are kept, empty and said, rather than
/// the layer refused as a changed schema (#5004).
#[test]
fn a_saved_virtual_point_cloud_keeps_its_colour_fields() {
    let dir = std::env::temp_dir().join(format!("rustgis-vpc-colours-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("a.las"), las_bytes(&[(10.0, 50.5, 300.0, 2), (10.1, 50.5, 310.0, 6)])).unwrap();
    std::fs::write(dir.join("b.las"), las_bytes(&[(10.5, 50.5, 320.0, 2)])).unwrap();
    let tiles: Vec<_> = ["./a.las", "./b.las"].iter().map(|h| json!({"type": "Feature", "assets": {"data": {"href": h}}})).collect();
    std::fs::write(dir.join("county.vpc"), json!({"type": "FeatureCollection", "features": tiles}).to_string()).unwrap();
    let path = dir.join("vpc_layer_colours.rgis");
    std::fs::write(&path, include_str!("../../../../schema/fixtures/vpc_layer_colours.rgis")).unwrap();
    let mut s = new_session(Project::default());
    s.run("project.open", &json!({"path": path.display().to_string()})).unwrap();
    let info = s.run("info.project", &json!({"nameFilter": "county"})).unwrap();
    let layer = s.map().layer_by_name("county").unwrap();
    let (fields, error) = (layer.dataset.fields.len(), layer.source.as_ref().and_then(|src| src.error.clone()));
    let notes: Vec<String> =
        layer.source.as_ref().and_then(|src| src.info()).map(|i| i.notes.iter().map(|n| n.text.to_string()).collect()).unwrap_or_default();
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!((info["layers"][0]["features"].as_u64(), fields, error), (Some(3), 7, None), "{info}");
    assert!(notes.iter().any(|n| n.contains("kept, empty")), "{notes:?}");
}

/// A saved point cloud without a system given to it opens as the project is read, in a session
/// with no window: not through the read off the window, which such a session would wait for under
/// one deadline for all its point clouds (#5300).
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_saved_point_cloud_without_a_system_opens_as_the_project_is_read() {
    let dir = std::env::temp_dir().join(format!("rustgis-vpc-deferred-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("a.las"), las_bytes(&[(10.0, 50.5, 300.0, 2), (10.1, 50.5, 310.0, 6)])).unwrap();
    let tiles = json!({"type": "FeatureCollection", "features": [{"type": "Feature", "assets": {"data": {"href": "./a.las"}}}]});
    let list = dir.join("county.vpc");
    std::fs::write(&list, tiles.to_string()).unwrap();
    let mut s = new_session(Project::default());
    s.run("layer.addData", &json!({"path": list})).unwrap();
    let text = serde_json::to_string(&s.project).unwrap();
    let mut t = new_session(Project::default());
    t.run("project.openText", &json!({"text": text})).unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    let source = t.map().layer_by_name("county").unwrap().source.as_ref().unwrap();
    assert!(!source.reopens_assigned_point_cloud() && !source.is_pending() && source.is_open(), "{:?}", source.error);
}

/// A virtual point cloud opens as one point cloud layer, kept in a project by the list's path; a
/// tile that isn't there is said, and an upload of the list alone is refused.
#[test]
fn lidar_virtual_point_cloud() {
    use base64::Engine;
    use rustgis_data::loss::LossCode;
    let dir = std::env::temp_dir().join(format!("rustgis-vpc-engine-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("a.las"), las_bytes(&[(10.0, 50.5, 300.0, 2), (10.1, 50.5, 310.0, 6)])).unwrap();
    std::fs::write(dir.join("b.las"), las_bytes(&[(10.5, 50.5, 320.0, 2)])).unwrap();
    let list = |hrefs: &[&str]| {
        let features: Vec<_> = hrefs.iter().map(|h| json!({"type": "Feature", "assets": {"data": {"href": h}}})).collect();
        json!({"type": "FeatureCollection", "features": features}).to_string()
    };
    let path = dir.join("county.vpc");
    std::fs::write(&path, list(&["./a.las", "./b.las"])).unwrap();
    let mut s = new_session(Project::default());
    let mark = s.notice_mark();
    let r = s.run("layer.addData", &json!({"path": path})).unwrap();
    assert_eq!(r["streamed"], true, "{r}");
    assert!(s.notices_since(mark).iter().all(|n| n.loss().is_none()), "{:?}", s.notices_since(mark));
    let layer = s.map().layer_by_name("county").unwrap();
    assert!(matches!(&layer.renderer, rustgis_map::Renderer::Unique { field, .. } if field == "classification"), "{:?}", layer.renderer);
    let text = serde_json::to_string(&s.project).unwrap();
    assert!(text.contains("county.vpc") && text.len() < 20_000, "{}", text.len());
    let mut t = new_session(Project::default());
    t.run("project.openText", &json!({"text": text})).unwrap();
    t.run("layer.zoomTo", &json!({"layer": "county"})).unwrap();
    let info = t.run("info.project", &json!({"nameFilter": "county"})).unwrap();
    assert_eq!(info["layers"][0]["features"], 3, "{info}");
    // A tile that isn't there: the others are shown, and it is said.
    std::fs::write(&path, list(&["./a.las", "./gone.las"])).unwrap();
    let mut s = new_session(Project::default());
    let mark = s.notice_mark();
    s.run("layer.addData", &json!({"path": path})).unwrap();
    let notices = s.notices_since(mark);
    let left: Vec<_> = notices.iter().filter(|n| n.loss() == Some(LossCode::DroppedFeature)).collect();
    assert!(left.len() == 1 && left[0].text.contains("gone.las"), "{notices:?}");
    let data = base64::engine::general_purpose::STANDARD.encode(list(&["./a.las"]));
    let why = s.run("layer.addDataBytes", &json!({"fileName": "county.vpc", "data": data})).unwrap_err();
    assert!(why.contains("by its path"), "{why}");
    let _ = std::fs::remove_dir_all(dir);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn downloaded_lidar_crs_refusals_match_inline_reads() {
    use rustgis_data::error::ErrorCode;
    let bytes = std::sync::Arc::new(las_bytes(&[(10.0, 50.0, 300.0, 2)]));
    let params = json!({"crs": "EPSG:bogus"});
    let ahead = rustgis_engine::cmd::raster::read_download_rows("survey.las", bytes.clone(), &params).err().unwrap();
    assert_eq!(ErrorCode::from_message(&ahead), Some(ErrorCode::InvalidCrs));
    let mut session = new_session(Project::default());
    let id = session.download_started();
    assert!(session.download_landed(id, bytes.as_ref().clone()));
    let inline =
        session.run("layer.addDownload", &json!({"id": id, "url": "https://example.org/survey.las", "crs": "EPSG:bogus"})).unwrap_err();
    assert_eq!(ahead, inline);
    assert!(session.map().layers.is_empty());

    let accepted = json!({"crs": "EPSG:4326"});
    assert!(rustgis_engine::cmd::raster::read_download_rows("survey.las", bytes.clone(), &accepted).is_ok());
    let id = session.download_started();
    assert!(session.download_landed(id, bytes.as_ref().clone()));
    session.run("layer.addDownload", &json!({"id": id, "url": "https://example.org/survey.las", "crs": "EPSG:4326"})).unwrap();
    assert_eq!(session.map().layers.len(), 1);
}

#[test]
fn lidar_assigned_crs_places_linked_and_uploaded_points() {
    use base64::Engine;
    use rustgis_data::loss::LossCode;
    use rustgis_data::raster::Crs;

    let dir = std::env::temp_dir().join(format!("rustgis-lidar-crs-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("survey.las");
    let mut bytes = las_bytes(&[(1000.0, 1500.0, 300.0, 2), (1200.0, 1600.0, 305.0, 6)]);
    for (at, v) in [(179, 1200.0f64), (187, 1000.0), (195, 1600.0), (203, 1500.0)] {
        bytes[at..at + 8].copy_from_slice(&v.to_le_bytes());
    }
    std::fs::write(&path, &bytes).unwrap();
    for (command, params) in [
        ("layer.addData", json!({"path": path})),
        ("layer.addDataBytes", json!({"fileName": "survey.las", "data": base64::engine::general_purpose::STANDARD.encode(&bytes)})),
    ] {
        let mut without = new_session(Project::default());
        let mark = without.notice_mark();
        without.run(command, &params).unwrap();
        let notices = without.notices_since(mark);
        let assumptions: Vec<_> = notices.iter().filter(|n| n.loss() == Some(LossCode::AssumedCrs)).collect();
        assert_eq!(assumptions.len(), 1, "{command}: {notices:?}");
        assert!(assumptions[0].text.contains("survey: the file doesn't say its coordinate system"));

        let mut params = params;
        params["crs"] = json!("EPSG:3857");
        let check_view = |s: &mut Session| {
            let layer = s.map().layer_by_name("survey").unwrap();
            assert_eq!(layer.dataset.crs, Some(Crs::parse("EPSG:3857").unwrap()), "{command}");
            let view = rustgis_geom::Extent::new(0.005, 0.005, 0.02, 0.02);
            s.map_mut().sync_sources(&view, 100_000.0, true);
            let layer = s.map().layer_by_name("survey").unwrap();
            assert_eq!(layer.dataset.features.len(), 2, "{command}: no points in the drawing window");
            assert_eq!(layer.dataset.coord_crs(), Crs::parse("EPSG:3857").unwrap());
        };
        let mut assigned = new_session(Project::default());
        let mark = assigned.notice_mark();
        assert_eq!(assigned.run(command, &params).unwrap()["streamed"], true);
        assert!(assigned.notices_since(mark).iter().all(|n| n.loss() != Some(LossCode::AssumedCrs)));
        check_view(&mut assigned);

        let saved = serde_json::to_value(&assigned.project).unwrap();
        assert!(saved["requires"].as_array().unwrap().contains(&json!("lidar-crs-override")));
        let project_path = dir.join("survey.rgis");
        let map_path = dir.join("survey.rgismap");
        let layer_path = dir.join("survey.rgislyr");
        assigned.run("project.save", &json!({"path": project_path})).unwrap();
        assigned.run("map.save", &json!({"path": map_path})).unwrap();
        assigned.run("layer.save", &json!({"path": layer_path, "layer": "survey"})).unwrap();
        for (open, params) in [
            ("project.open", json!({"path": project_path})),
            ("project.openText", json!({"text": saved.to_string()})),
            ("map.import", json!({"path": map_path})),
            ("layer.addLayerFile", json!({"path": layer_path})),
        ] {
            let mut reopened = new_session(Project::default());
            reopened.run(open, &params).unwrap();
            let check_source = |s: &mut Session| {
                // No drawing loop has run in this session to install the source.
                s.run("layer.zoomTo", &json!({"layer": "survey"})).unwrap_or_else(|e| panic!("{command} via {open}: {e}"));
                let info = s.run("info.project", &json!({"nameFilter": "survey"})).unwrap();
                assert_eq!(info["layers"][0]["features"], 2, "{command} via {open}: {info}");
            };
            check_source(&mut reopened);
            if matches!(open, "map.import" | "layer.addLayerFile") {
                reopened.run("edit.undo", &Value::Null).unwrap();
                reopened.run("edit.redo", &Value::Null).unwrap();
                check_source(&mut reopened);
            }
            check_view(&mut reopened);
        }
    }
    // As with a Shapefile's .prj, an explicit CRS takes precedence over a GeoKey in the LAS.
    let mut vlr = [0u8; 78];
    vlr[2..17].copy_from_slice(b"LASF_Projection");
    vlr[18..20].copy_from_slice(&34735u16.to_le_bytes());
    vlr[20..22].copy_from_slice(&24u16.to_le_bytes());
    for (chunk, key) in vlr[54..].as_chunks_mut::<2>().0.iter_mut().zip([1u16, 1, 0, 2, 1024, 0, 1, 1, 3072, 0, 1, 32631]) {
        *chunk = key.to_le_bytes();
    }
    drop(bytes.splice(227..227, vlr));
    bytes[96..100].copy_from_slice(&305u32.to_le_bytes());
    bytes[100..104].copy_from_slice(&1u32.to_le_bytes());
    std::fs::write(&path, bytes).unwrap();
    for (params, expected) in [(json!({"path": path}), "EPSG:32631"), (json!({"path": path, "crs": "EPSG:3857"}), "EPSG:3857")] {
        let mut s = new_session(Project::default());
        s.run("layer.addData", &params).unwrap();
        assert_eq!(s.map().layer_by_name("survey").unwrap().dataset.crs, Some(Crs::parse(expected).unwrap()));
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// A preview of an oversized cloud must never become a successful whole-data result.
#[test]
fn lidar_sample_refuses_exports_and_statistics() {
    let dir = std::env::temp_dir().join(format!("rustgis-lidar-limit-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("oversized.las");
    let count = rustgis_data::lidar::MAX_POINTS as u32 + 1;
    // Only a few records are needed: the header must retain its count even if the file ends early.
    let mut bytes = las_bytes(&[(10.0, 50.0, 300.0, 2), (10.5, 50.5, 310.0, 2)]);
    bytes[107..111].copy_from_slice(&count.to_le_bytes());
    std::fs::write(&path, bytes).unwrap();
    let mut s = new_session(Project::default());
    let added = s.run("layer.addData", &json!({"path": path})).unwrap();
    assert_eq!(added["streamed"], true);
    let id = added["layer"].as_u64().unwrap() as u32;
    let output = dir.join("out.geojson");
    for (command, params) in [
        ("share.exportLayer", json!({"layer": id, "path": output})),
        ("gp.run", json!({"tool": "summaryStatistics", "params": {"input": "oversized", "field": "z"}})),
        ("layer.loadAll", json!({"layer": id})),
        ("layer.addData", json!({"path": path, "stream": false})),
    ] {
        let error = s.run(command, &params).unwrap_err();
        assert!(error.contains(&count.to_string()), "{command}: {error}");
        assert!(error.contains(&rustgis_data::lidar::MAX_POINTS.to_string()), "{command}: {error}");
    }
    assert!(!output.exists());
    assert_eq!(s.map().layers.len(), 1);
    std::fs::remove_dir_all(dir).unwrap();
}
