use crate::common::new_session;
use crate::common::raster_fixture::multiband_tiff;
use crate::common::zarr_fixture::{nad27_bound_by_conus, zarr_cache_lock, zarr_store_at, zarr_store_over_time};
use crate::range_server_fixture::{serve_ranged_files, serve_routes};
use rustgis_engine::{Project, Session, sample};
use serde_json::{Value, json};

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn projection_review_zarr_parameters_report_the_formula_choice() {
    let _cache = zarr_cache_lock();
    let wkt = include_str!("../../../data/src/raster/wkt2_corpus.tsv")
        .lines()
        .find(|row| row.starts_with("EPSG:4087\t"))
        .unwrap()
        .split('\t')
        .nth(5)
        .unwrap();
    let (dir, path) = zarr_store_over_time("eqc-input-notice");
    // Projected coordinates with no declared CRS, so the supplied definition is actually used.
    let store = std::path::Path::new(&path);
    let mut metadata: Value = serde_json::from_str(&std::fs::read_to_string(store.join(".zmetadata")).unwrap()).unwrap();
    let objects = metadata["metadata"].as_object_mut().unwrap();
    for (old, new) in [("lat", "y"), ("lon", "x")] {
        let array = objects.remove(&format!("{old}/.zarray")).unwrap();
        objects.insert(format!("{new}/.zarray"), array);
        objects.remove(&format!("{old}/.zattrs"));
        objects.insert(format!("{new}/.zattrs"), json!({"_ARRAY_DIMENSIONS":[new],"units":"m"}));
        std::fs::rename(store.join(old), store.join(new)).unwrap();
    }
    objects.get_mut("t/.zattrs").unwrap()["_ARRAY_DIMENSIONS"] = json!(["time", "y", "x"]);
    std::fs::write(store.join(".zmetadata"), metadata.to_string()).unwrap();
    for (definition, expected) in [(wkt, 1), ("EPSG:4087", 0)] {
        for following in [false, true] {
            let mut session = new_session(Project::default());
            let result = session
                .run("layer.addZarr", &json!({"path":path,"variable":"t","index":{"time":0},"crs":definition,"time":following}))
                .unwrap();
            let layer = session.map().layer(result["layer"].as_u64().unwrap() as u32).unwrap();
            assert_eq!(
                layer.raster.as_ref().unwrap().preview_ok("test fixture").unwrap().crs,
                rustgis_data::raster::Crs::parse(definition).unwrap()
            );
            assert_eq!(
                session.notices.iter().filter(|notice| notice.text.contains("EPSG method 1028")).count(),
                expected,
                "following={following}: {:?}",
                session.notices
            );
        }
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn timed_zarr_open_failures_keep_status_without_store_credentials() {
    use crate::ogc_server::{Route, Server};
    let _cache = zarr_cache_lock();
    let (dir, path) = zarr_store_over_time("private-open-errors");
    let store = std::path::Path::new(&path);
    let mut routes = Vec::new();
    for case in ["first", "selected"] {
        let root = format!("/{case}?token=hidden-zarr-open");
        for key in [".zmetadata", "lat/0", "lon/0", "time/0"] {
            routes.push(Route::bytes(&format!("{root}/{key}"), std::fs::read(store.join(key)).unwrap()));
        }
        if case == "selected" {
            routes.push(Route::bytes(&format!("{root}/t/0.0.0"), std::fs::read(store.join("t/0.0.0")).unwrap()));
        }
        let step = if case == "first" { 0 } else { 1 };
        routes.push(Route { status: 503, ..Route::new(&format!("{root}/t/{step}.0.0"), "") });
    }
    let server = Server::new(routes);
    for case in ["first", "selected"] {
        let mut s = new_session(Project::default());
        if case == "selected" {
            s.run("time.set", &json!({"dates":["2001-01-01","2001-02-01","2001-03-01"],"date":"2001-02-01"})).unwrap();
        }
        let url = format!("{}/{case}?token=hidden-zarr-open", server.base);
        let error = s.run("layer.addZarr", &json!({"url":url,"variable":"t","time":true})).unwrap_err();
        assert!(error.contains("503") && !error.contains("hidden-zarr-open"), "{case}: {error}");
        assert!(s.map().layers.is_empty(), "an unreadable initial slice must not add a layer");
        let mark = s.notice_mark();
        s.notify(error, true);
        let notices = s.notices_since(mark);
        assert!(notices.iter().any(|n| n.error && n.text.contains("503")), "{case}: {notices:?}");
        assert!(notices.iter().all(|n| !n.text.contains("hidden-zarr-open")), "{case}: {notices:?}");
    }
    let requests = server.requests();
    for (case, chunk) in [("/first", "t/0.0.0"), ("/selected", "t/0.0.0"), ("/selected", "t/1.0.0")] {
        assert!(
            requests.iter().any(|r| r.path == case && r.query.iter().any(|(key, value)| key == "token" && value.ends_with(chunk))),
            "the first and selected slices must actually be read: {requests:?}"
        );
    }
    let _ = std::fs::remove_dir_all(dir);
}

/// A window of a folder store keeps its store through a save and reopen: a series at a point is
/// read from it, as from a whole slice (#1885).
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_zarr_windows_series_after_reopening() {
    let _cache = zarr_cache_lock();
    let (dir, path) = zarr_store_over_time("window-reopen");
    // Removed however the test ends.
    struct Gone(std::path::PathBuf);
    impl Drop for Gone {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let _gone = Gone(dir.clone());
    let mut s = new_session(Project::default());
    let id = s.run("layer.addZarr", &json!({"path": path, "variable": "t", "index": {"time": 1}, "cells": [0, 0, 2, 2]})).unwrap()["layer"]
        .as_u64()
        .unwrap();
    // At 1°E 20°N: the stored row 1, column 0, so 100·k + 4 at step k.
    let at = json!({"layer": id, "lon": 1.0, "lat": 20.0});
    assert_eq!(s.run("zarr.series", &at).unwrap()["values"], json!([4.0, 104.0, 204.0]));
    let saved = dir.join("window.rgis");
    s.run("project.saveAs", &json!({"path": saved.display().to_string()})).unwrap();
    let mut t = new_session(Project::default());
    t.run("project.open", &json!({"path": saved.display().to_string()})).unwrap();
    let id = t.map().layers.iter().find(|l| l.raster.is_some()).unwrap().id;
    // Read again from its GeoTIFF: the window, not the whole slice.
    let data = t.map().layer(id).unwrap().raster.as_ref().unwrap().preview_ok("test fixture").cloned().unwrap();
    assert_eq!((data.width, data.height), (2, 2));
    let r = t.run("zarr.series", &json!({"layer": id, "lon": 1.0, "lat": 20.0})).unwrap();
    assert_eq!(r["values"], json!([4.0, 104.0, 204.0]));
}

/// A Zarr variable's series at a point (#555): the values along its time dimension at the cell
/// holding it, read from the chunks holding that cell, through a layer or the store itself.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_zarr_series_at_a_point() {
    let _cache = zarr_cache_lock();
    let (dir, path) = zarr_store_over_time("series");
    let mut s = new_session(Project::default());
    // At 1°E 30°N: the stored row 2 (latitudes 10, 20, 30), column 0, so 100·k + 8 at step k.
    let at = json!({"path": path, "variable": "t", "lon": 1.0, "lat": 30.0});
    let r = s.run("zarr.series", &at).unwrap();
    assert_eq!(r["values"], json!([8.0, 108.0, 208.0]), "{r}");
    assert_eq!(r["labels"], json!(["2001-01-01 00:00", "2001-02-01 00:00", "2001-03-01 00:00"]));
    assert_eq!(
        (r["dimension"].as_str(), r["units"].as_str(), r["row"].as_u64(), r["col"].as_u64()),
        (Some("time"), Some("K"), Some(2), Some(0))
    );
    // A point between centres takes the nearest (the axis starts half a cell before the first
    // centre): 24°N is the 20°N row, 26°N the 30°N row.
    let mut at =
        |lat: f64| s.run("zarr.series", &json!({"path": path, "variable": "t", "lon": 1.0, "lat": lat})).unwrap()["values"].clone();
    let (twenty, thirty) = (at(20.0), at(30.0));
    assert_eq!(at(24.0), twenty);
    assert_eq!(at(26.0), thirty);
    assert_ne!(twenty, thirty);
    // Longitudes either way round the globe; another cell.
    let r = s.run("zarr.series", &json!({"path": path, "variable": "t", "lon": 363.5, "lat": 11.0})).unwrap();
    assert_eq!(r["values"], json!([3.0, 103.0, 203.0]), "{r}");
    // A period.
    let r = s.run("zarr.series", &json!({"path": path, "variable": "t", "lon": 1.0, "lat": 30.0, "start": "2001-01-15"})).unwrap();
    assert_eq!(r["values"], json!([108.0, 208.0]));
    // Through a layer: one that follows the slider (its period), and a slice (the whole axis).
    let late = s.run("layer.addZarr", &json!({"path": path, "variable": "t", "time": true, "start": "2001-01-20"})).unwrap()["layer"]
        .as_u64()
        .unwrap();
    let r = s.run("zarr.series", &json!({"layer": late, "lon": 1.0, "lat": 30.0})).unwrap();
    assert_eq!(r["values"], json!([108.0, 208.0]));
    let slice = s.run("layer.addZarr", &json!({"path": path, "variable": "t", "index": {"time": 1}})).unwrap()["layer"].as_u64().unwrap();
    let r = s.run("zarr.series", &json!({"layer": slice, "lon": 1.0, "lat": 30.0})).unwrap();
    assert_eq!(r["values"], json!([8.0, 108.0, 208.0]));
    for bad in [
        json!({"path": path, "variable": "t", "lon": 50.0, "lat": 30.0}),
        json!({"path": path, "variable": "t", "lon": 1.0, "lat": 95.0}),
        json!({"path": path, "variable": "t", "lat": 30.0}),
        json!({"path": path, "variable": "t", "lon": 1.0, "lat": 30.0, "start": "2003-01-01"}),
        json!({"path": path, "variable": "lat", "lon": 1.0, "lat": 30.0}),
        json!({"path": "/nowhere/x.zarr", "lon": 1.0, "lat": 30.0}),
    ] {
        assert!(s.run("zarr.series", &bad).is_err(), "{bad}");
    }
    // A layer that isn't Zarr.
    crate::common::isolate();
    let mut w = new_session(sample::world_project());
    assert!(w.run("zarr.series", &json!({"layer": "Countries", "lon": 1.0, "lat": 30.0})).is_err());
    let _ = std::fs::remove_dir_all(dir);
}

/// A geographic store's datum is used to locate a WGS 84 query, including near a cell boundary.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_zarr_series_uses_its_geographic_datum() {
    let _cache = zarr_cache_lock();
    for def in ["+proj=longlat +ellps=intl +towgs84=0,10000,0 +no_defs", "EPSG:4326"] {
        let crs = rustgis_data::raster::Crs::parse(def).unwrap();
        let at = crs.transformer().unwrap().to_lonlat(rustgis_data::Coord::new(1.49, 30.0)).unwrap();
        if def != "EPSG:4326" {
            assert!(at.x > 1.5, "without the datum conversion this selects the adjacent cell: {at:?}");
        }
        let (dir, path) = zarr_store_with("series-geographic-datum", &json!({"crs": def}), false);
        let mut s = new_session(Project::default());
        let r = s.run("zarr.series", &json!({"path": path, "variable": "t", "lon": at.x, "lat": at.y})).unwrap();
        assert_eq!(r["values"], json!([8.0, 108.0, 208.0]), "{def}: {r}");
        std::fs::remove_dir_all(dir).unwrap();
    }
}

/// Slices and point series agree about degree-axis fallbacks, including a caller system that
/// isn't used. Explicit WGS 84 is not an assumption.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn zarr_slices_and_series_disclose_the_same_lonlat_fallback() {
    let _cache = zarr_cache_lock();
    for (attrs, typed, assumed, ignored) in [
        (json!({}), None, true, false),
        (json!({"crs":"EPSG:4326"}), None, false, false),
        (json!({"crs":"EPSG:32617"}), None, true, false),
        (json!({}), Some("EPSG:3035"), true, true),
        (json!({}), Some("EPSG:4326"), false, false),
        (json!({"crs":"EPSG:4230"}), Some("EPSG:3035"), false, false),
    ] {
        let (dir, path) = zarr_store_with("lonlat-fallback", &attrs, false);
        for command in ["layer.addZarr", "zarr.series"] {
            let mut s = new_session(Project::default());
            let mark = s.notice_mark();
            let mut params = json!({"path":path,"variable":"t","index":{"time":0},"lon":1.0,"lat":30.0});
            if let Some(crs) = typed {
                params["crs"] = json!(crs);
            }
            let expected_crs = if attrs["crs"] == "EPSG:4230" {
                rustgis_data::raster::Crs::from_epsg(4230).unwrap()
            } else {
                rustgis_data::raster::Crs::LonLat
            };
            let result = s.run(command, &params).unwrap();
            if command == "zarr.series" {
                assert_eq!(result["values"], json!([8.0, 108.0, 208.0]));
            } else {
                let r = s.map().layers.last().unwrap().raster.as_ref().unwrap().preview_ok("test fixture").unwrap();
                assert_eq!(r.crs, expected_crs);
                assert_eq!(r.value(0, 0, 0), Some(8.0));
            }
            let notices = s.notices_since(mark);
            let fallbacks: Vec<_> = notices.iter().filter(|n| n.text.contains("so it's read as WGS 84")).collect();
            assert_eq!(fallbacks.len(), usize::from(assumed), "{command}, {attrs}, {typed:?}: {notices:?}");
            if ignored {
                assert!(fallbacks[0].text.contains("EPSG:3035") && fallbacks[0].text.contains("isn't used"), "{notices:?}");
                assert!(!fallbacks[0].text.contains("doesn't say"), "{notices:?}");
            }
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
}

/// A store's own system bound to WGS 84 by a grid (NAD 27 by `conus`) isn't applied where a series
/// places its point, which it says once, on a longitude/latitude grid or a projected one; WGS 84's
/// systems say nothing (#1678).
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_zarr_series_says_a_grid_its_store_doesnt_apply() {
    let _cache = zarr_cache_lock();
    let (utm, geog, said) = nad27_bound_by_conus();
    // Of the variable: no `crs` was given.
    let said = format!("t: {said}");
    let wgs84 = rustgis_data::raster::wkt::to_wkt(rustgis_data::raster::Crs::LonLat).unwrap();
    // On UTM zone 17N's central meridian, in the middle cell.
    let at = rustgis_data::raster::Crs::from_epsg(32617)
        .unwrap()
        .transformer()
        .unwrap()
        .to_lonlat(rustgis_data::Coord::new(500_000.0, 4_800_000.0))
        .unwrap();
    for (projected, attrs, expected) in [
        (false, json!({"crs_wkt": geog}), 1),
        (false, json!({"crs_wkt": wgs84}), 0),
        (true, json!({"crs_wkt": utm}), 1),
        (true, json!({"epsg_code": 32617}), 0),
    ] {
        let (dir, path) = zarr_store_with("series-grid", &attrs, projected);
        let (lon, lat) = if projected { (at.x, at.y) } else { (1.0, 30.0) };
        let mut s = new_session(Project::default());
        let mark = s.notice_mark();
        let r = s.run("zarr.series", &json!({"path": path, "variable": "t", "lon": lon, "lat": lat})).unwrap();
        assert_eq!(r["values"].as_array().map(Vec::len), Some(3), "{attrs}: {r}");
        // The notice, and every notice of a transformation not applied or missing: only it, or none.
        let notices = s.notices_since(mark);
        let shifts = notices
            .iter()
            .filter(|n| {
                n.text.contains("isn't applied") || n.text.contains("has no transformation") || n.text.contains("has no conversion")
            })
            .count();
        assert_eq!((notices.iter().filter(|n| n.text == said).count(), shifts), (expected, expected), "{attrs}: {notices:?}");
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// A Zarr point series keeps each loss code apart when a store's WKT both drops a vertical system
/// and skips a transformation (#4827); a clean EPSG code says neither.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_zarr_series_says_a_dropped_vertical_system_with_its_own_code() {
    let _cache = zarr_cache_lock();
    let (utm, _, said) = nad27_bound_by_conus();
    let said = format!("t: {said}");
    let heights = r#",VERTCS["NAVD_1988",VDATUM["North_American_Vertical_Datum_1988"],PARAMETER["Vertical_Shift",0.0],PARAMETER["Direction",1.0],UNIT["Meter",1.0]]"#;
    let at = rustgis_data::raster::Crs::from_epsg(32617)
        .unwrap()
        .transformer()
        .unwrap()
        .to_lonlat(rustgis_data::Coord::new(500_000.0, 4_800_000.0))
        .unwrap();
    for (attrs, expected_approx, expected_dropped) in
        [(json!({"crs_wkt": format!("{utm}{heights}")}), 1, 1), (json!({"epsg_code": 32617}), 0, 0)]
    {
        let (dir, path) = zarr_store_with("series-vertical", &attrs, true);
        let mut s = new_session(Project::default());
        let mark = s.notice_mark();
        let r = s.run("zarr.series", &json!({"path": path, "variable": "t", "lon": at.x, "lat": at.y})).unwrap();
        assert_eq!(r["values"].as_array().map(Vec::len), Some(3), "{attrs}: {r}");
        let notices = s.notices_since(mark);
        // The transformer may also emit its own missing-grid notice for NAD27, so match the
        // reader's unapplied-transformation notice specifically alongside its loss code.
        assert_eq!(
            notices.iter().filter(|n| n.text == said && n.loss() == Some(rustgis_data::loss::LossCode::ApproximatedTransformation)).count(),
            expected_approx,
            "{attrs}: {notices:?}"
        );
        let dropped: Vec<_> = notices.iter().filter(|n| n.loss() == Some(rustgis_data::loss::LossCode::DroppedVerticalCrs)).collect();
        assert_eq!(dropped.len(), expected_dropped, "{attrs}: {notices:?}");
        assert!(dropped.iter().all(|n| n.text.contains("'NAVD_1988'")), "{dropped:?}");
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// A `crs` typed for a Zarr store (UTM zone 17N on NAD 27, bound to WGS 84 by `conus`) says its
/// grid isn't applied only when the slice is in it: a store that gives no system of its own, as a
/// slice or a layer following the time slider. A store that gives its own (WGS 84's UTM zone 17N,
/// or the typed system itself) and a longitude/latitude grid don't use it, and say nothing of it:
/// the store that gives the typed system says its grid once, as its own (#1678).
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_zarr_slice_says_a_typed_grid_only_when_it_uses_it() {
    let _cache = zarr_cache_lock();
    let (typed, _, _) = nad27_bound_by_conus();
    for (attrs, projected, expected) in
        [(json!({}), true, 1), (json!({"epsg_code": 32617}), true, 0), (json!({}), false, 0), (json!({"crs_wkt": typed}), true, 1)]
    {
        let (dir, path) = zarr_store_with("typed-grid", &attrs, projected);
        for following in [false, true] {
            let mut s = new_session(Project::default());
            let mark = s.notice_mark();
            let mut p = json!({"path": path, "variable": "t", "crs": typed});
            if following {
                p["time"] = json!(true);
            } else {
                p["index"] = json!({"time": 1});
            }
            s.run("layer.addZarr", &p).unwrap();
            let notices = s.notices_since(mark);
            let shifts = notices.iter().filter(|n| n.text.contains("isn't applied") || n.text.contains("has no conversion")).count();
            let said = notices.iter().filter(|n| n.text.contains("(conus) isn't applied")).count();
            assert_eq!((said, shifts), (expected, expected), "{attrs} following={following}: {notices:?}");
            // The typed system's own notice only where it's used: a store that gives the same
            // system says it as the file's.
            let typed_said = notices.iter().filter(|n| n.text.contains("the definition's")).count();
            assert_eq!(typed_said, usize::from(attrs == json!({}) && projected), "{attrs} following={following}: {notices:?}");
        }
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// A folder layer reopened with its project says its typed system's shift again, once, with its
/// code, as when it was added (#5527); a clean typed system, and a store that gives its own, say
/// no shift.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_reopened_zarr_layer_says_its_typed_grid_again() {
    let _cache = zarr_cache_lock();
    let (bound, _, _) = nad27_bound_by_conus();
    for (attrs, typed, expected) in
        [(json!({}), bound.as_str(), 1), (json!({}), "EPSG:32617", 0), (json!({"epsg_code": 32617}), bound.as_str(), 0)]
    {
        let (dir, path) = zarr_store_with("reopened-grid", &attrs, true);
        for following in [false, true] {
            let mut p = json!({"path": path, "variable": "t", "crs": typed});
            if following {
                p["time"] = json!(true);
            } else {
                p["index"] = json!({"time": 1});
            }
            let project = dir.join("p.rgis").display().to_string();
            let mut s = new_session(Project::default());
            let id = s.run("layer.addZarr", &p).unwrap()["layer"].as_u64().unwrap() as u32;
            s.run("project.saveAs", &json!({"path": project})).unwrap();
            let mut t = new_session(Project::default());
            let mark = t.notice_mark();
            t.run("project.open", &json!({"path": project})).unwrap();
            assert!(t.map().layer(id).unwrap().raster.as_ref().unwrap().data.is_some(), "{attrs} following={following}");
            let notices = t.notices_since(mark);
            let said: Vec<_> = notices.iter().filter(|n| n.text.contains("(conus) isn't applied")).collect();
            assert_eq!(said.len(), expected, "{typed} {attrs} following={following}: {notices:?}");
            assert!(said.iter().all(|n| n.loss() == Some(rustgis_data::loss::LossCode::ApproximatedTransformation)), "{notices:?}");
            let shifts = notices.iter().filter(|n| n.text.contains("isn't applied") || n.text.contains("has no conversion")).count();
            assert_eq!(shifts, expected, "{typed} {attrs} following={following}: {notices:?}");
        }
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// A slice kept as a GeoTIFF (a window of a folder store, a web store's slice) keeps the system
/// typed for its store through two reopens, says its shift once and nothing "set aside"; a store
/// that gives its own system has nothing of the typed one to say, and longitudes and latitudes only
/// that it isn't used. Heights the typed system gives are said not to be kept (#5540).
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_reopened_zarr_geotiff_slice_keeps_its_typed_system() {
    let _cache = zarr_cache_lock();
    use rustgis_data::{loss::LossCode, raster};
    let (bound, geographic, _) = nad27_bound_by_conus();
    // A datum with no code, which a GeoTIFF reads back as WGS 84, assumed.
    let local = geographic.replace("North American Datum 1927", "Local Datum").replace(r#",ID["EPSG",6267]"#, "");
    let utm = raster::wkt::to_wkt(raster::Crs::from_epsg(32617).unwrap()).unwrap();
    let heights = format!(r#"COMPD_CS["UTM 17N + NAVD88",{utm},VERT_CS["NAVD88",VERT_DATUM["NAVD88",2005],UNIT["metre",1]]]"#);
    let (none, given) = (json!({}), |code: u32| json!({"epsg_code": code}));
    for (attrs, projected, typed, shift, other) in [
        (none.clone(), true, bound.as_str(), 1, None),
        (none.clone(), true, "EPSG:32617", 0, None),
        (none.clone(), true, heights.as_str(), 0, Some(LossCode::DroppedVerticalCrs)),
        (none.clone(), false, bound.as_str(), 0, Some(LossCode::AssumedCrs)),
        (none.clone(), false, local.as_str(), 0, Some(LossCode::AssumedCrs)),
        (given(32617), true, bound.as_str(), 0, None),
        (given(26717), true, bound.as_str(), 0, None),
    ] {
        let (dir, path) = zarr_store_with("kept-slice", &attrs, projected);
        let (mut files, mut folders) = (Vec::new(), vec![std::path::PathBuf::from(&path)]);
        while let Some(folder) = folders.pop() {
            for entry in std::fs::read_dir(folder).unwrap() {
                let file = entry.unwrap().path();
                if file.is_dir() {
                    folders.push(file);
                } else {
                    let key = file.strip_prefix(&path).unwrap().to_str().unwrap().replace('\\', "/");
                    files.push((format!("/air.zarr/{key}"), std::fs::read(&file).unwrap()));
                }
            }
        }
        let (base, _) = serve_ranged_files(files);
        for web in [false, true] {
            let mut p = json!({"variable": "t", "crs": typed, "index": {"time": 1}});
            if web {
                p["url"] = json!(format!("{base}/air.zarr"));
            } else {
                p["path"] = json!(path);
                p["cells"] = json!([0, 0, 3, 3]);
            }
            let case = format!("{typed} {attrs} projected={projected} web={web}");
            let mut s = new_session(Project::default());
            let id = s.run("layer.addZarr", &p).unwrap()["layer"].as_u64().unwrap() as u32;
            // At the grid's second row and column, at each step.
            let at = json!({"layer": id, "lon": -81.0, "lat": 43.353});
            let series = typed == "EPSG:32617";
            if series {
                assert_eq!(s.run("zarr.series", &at).unwrap()["values"], json!([5.0, 105.0, 205.0]), "{case}");
            }
            for open in 1..=2 {
                let project = dir.join(format!("{open}.rgis")).display().to_string();
                s.run("project.saveAs", &json!({"path": project})).unwrap();
                s = new_session(Project::default());
                let mark = s.notice_mark();
                s.run("project.open", &json!({"path": project})).unwrap();
                let layer = s.map().layer(id).unwrap().raster.as_ref().unwrap();
                assert!(layer.data.is_some(), "{case} open {open}");
                assert_eq!(layer.crs.as_deref(), (attrs == none).then_some(typed), "{case} open {open}");
                let notices = s.notices_since(mark);
                let said: Vec<_> = notices.iter().filter(|n| n.text.contains("(conus) isn't applied")).collect();
                assert_eq!(said.len(), shift, "{case} open {open}: {notices:?}");
                assert!(said.iter().all(|n| n.loss() == Some(LossCode::ApproximatedTransformation)), "{notices:?}");
                let others = |t: &str| notices.iter().filter(|n| n.text.contains(t)).count();
                assert_eq!(others("isn't applied") + others("has no conversion"), shift, "{case} open {open}: {notices:?}");
                assert_eq!((others("is set aside"), others("the definition's")), (0, shift), "{case} open {open}: {notices:?}");
                let coded = |c| notices.iter().filter(|n| n.loss() == Some(c)).count();
                for code in [LossCode::DroppedVerticalCrs, LossCode::AssumedCrs] {
                    assert_eq!(coded(code), usize::from(other == Some(code)), "{case} open {open}: {notices:?}");
                }
                // Not a web slice: its project doesn't keep the store's address, so no series reads it.
                if series && !web {
                    assert_eq!(s.run("zarr.series", &at).unwrap()["values"], json!([5.0, 105.0, 205.0]), "{case} open {open}");
                }
            }
        }
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// A store by web address is kept in the project as a GeoTIFF, whose keys say the store's geographic
/// system: another body's (in an ESRI PE citation) as WGS 84 is (#2008). A system the keys couldn't
/// say is refused saying so (`zarr::write_project_slice`, tested in `zarr`).
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_web_zarr_keeps_its_geographic_system_through_its_geotiff() {
    let f64s = |v: [f64; 2]| v.iter().flat_map(|x| x.to_le_bytes()).collect::<Vec<u8>>();
    let coords = |dim: &str| {
        json!({"zarr_format": 3, "node_type": "array", "shape": [2], "data_type": "float64",
            "chunk_grid": {"name": "regular", "configuration": {"chunk_shape": [2]}},
            "codecs": [{"name": "bytes", "configuration": {"endian": "little"}}], "fill_value": 0, "dimension_names": [dim]})
    };
    let mars = r#"GEOGCS["Mars 2000",DATUM["D_Mars_2000",SPHEROID["Mars_2000_IAU_IAG",3396190,169.89444722361179]],PRIMEM["Reference_Meridian",0],UNIT["Degree",0.0174532925199433]]"#;
    for (name, crs_wkt, planetary) in [("mars", mars, true), ("wgs84", "EPSG:4326", false)] {
        let elev = json!({"zarr_format": 3, "node_type": "array", "shape": [2, 2], "data_type": "int16",
            "chunk_grid": {"name": "regular", "configuration": {"chunk_shape": [2, 2]}},
            "chunk_key_encoding": {"name": "default", "configuration": {"separator": "/"}},
            "codecs": [{"name": "bytes", "configuration": {"endian": "little"}}],
            "fill_value": 0, "dimension_names": ["lat", "lon"], "attributes": {"crs_wkt": crs_wkt}});
        let root = json!({"zarr_format": 3, "node_type": "group", "consolidated_metadata": {"kind": "inline", "metadata": {
            "elev": elev, "lat": coords("lat"), "lon": coords("lon")}}});
        let (base, _) = serve_ranged_files(vec![
            (format!("/{name}.zarr/zarr.json"), root.to_string().into_bytes()),
            (format!("/{name}.zarr/elev/c/0/0"), [1i16, 2, 3, 4].iter().flat_map(|v| v.to_le_bytes()).collect()),
            (format!("/{name}.zarr/lat/c/0"), f64s([43.1, 43.0])),
            (format!("/{name}.zarr/lon/c/0"), f64s([-79.1, -79.0])),
        ]);
        let mut s = new_session(Project::default());
        let result = s.run("layer.addZarr", &json!({"url": format!("{base}/{name}.zarr"), "variable": "elev"}));
        let id = result.unwrap_or_else(|e| panic!("{name}: {e}"))["layer"].as_u64().unwrap() as u32;
        let raster = s.map().layer(id).unwrap().raster.as_ref().unwrap().preview_ok("test fixture").unwrap();
        assert!(raster.crs.is_geographic() && raster.crs.is_planetary() == planetary, "{name}: {:?}", raster.crs);
        assert_eq!(raster.crs == rustgis_data::raster::Crs::LonLat, !planetary, "{name}");
        // Mars's own ellipsoid, in degrees, not a sphere or another body's.
        if planetary {
            let def = raster.crs.custom_def().unwrap().proj4.clone();
            assert!(def.starts_with("+proj=longlat ") && def.contains("+a=3396190 ") && def.contains("+rf=169.8944472236"), "{def}");
            let at = raster.crs.transformer().unwrap().to_lonlat(rustgis_geom::Coord::new(-79.05, 43.05)).unwrap();
            assert!((at.x + 79.05).abs() < 1e-12 && (at.y - 43.05).abs() < 1e-12, "{at:?}");
        }
        assert_eq!(raster.bands[0].data, [1.0, 2.0, 3.0, 4.0], "{name}");
    }
}

/// A summary or trend of a store whose own system is bound to WGS 84 by a grid (UTM zone 17N on NAD
/// 27 by `conus`) says once that the grid isn't applied, as its slices do; WGS 84's zone says nothing
/// (#1678).
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_zarr_summary_says_a_grid_its_store_doesnt_apply() {
    let _cache = zarr_cache_lock();
    let (utm, _, said) = nad27_bound_by_conus();
    for (attrs, expected) in [(json!({"crs_wkt": utm}), 1), (json!({"epsg_code": 32617}), 0)] {
        // Four dates, as a trend needs.
        let (dir, path) = zarr_store_with_days("reduce-grid", &attrs, true, &[0, 31, 59, 90]);
        // Zarr's own summary, and the data cube's summary and trend: each says it once, though a
        // trend adds four layers.
        for (cmd, extra) in [("zarr.reduce", json!({"stat": "mean"})), ("cube.reduce", json!({"stat": "mean"})), ("cube.trend", json!({}))]
        {
            let mut s = new_session(Project::default());
            let mark = s.notice_mark();
            let mut p = json!({"path": path, "variable": "t"});
            p.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            s.run(cmd, &p).unwrap_or_else(|e| panic!("{cmd}: {e}"));
            let notices = s.notices_since(mark);
            let shifts = notices.iter().filter(|n| n.text.contains("isn't applied") || n.text.contains("has no transformation")).count();
            let of = notices.iter().filter(|n| n.text.ends_with(said)).count();
            assert_eq!((of, shifts), (expected, expected), "{cmd} {attrs}: {notices:?}");
        }
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// A Zarr variable summarised over time (#556): each statistic, a season, a period and a layer's
/// period, into a raster layer kept in the project.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_zarr_variable_summarised_over_time() {
    let _cache = zarr_cache_lock();
    let (dir, path) = zarr_store_over_time("reduce");
    let mut s = new_session(Project::default());
    // The first pixel (north up) is the stored cell 8: 8, 108 and 208 at the three steps.
    let first = |s: &Session, r: &Value| {
        let l = s.map().layer(r["layer"].as_u64().unwrap() as u32).unwrap();
        let d = l.raster.as_ref().unwrap().preview_ok("test fixture").cloned().unwrap();
        d.bands[0].data[0]
    };
    for (stat, want) in [("mean", 108.0), ("min", 8.0), ("max", 208.0), ("sum", 324.0), ("count", 3.0)] {
        let r = s.run("zarr.reduce", &json!({"path": path, "variable": "t", "stat": stat})).unwrap();
        assert_eq!(first(&s, &r), want, "{stat}");
        assert_eq!(r["steps"], 3);
    }
    let r = s.run("zarr.reduce", &json!({"path": path, "variable": "t", "stat": "std"})).unwrap();
    assert!((first(&s, &r) - 81.649_66).abs() < 1e-3, "{}", first(&s, &r));
    let r = s.run("zarr.reduce", &json!({"path": path, "variable": "t", "stat": "countAbove", "above": 150})).unwrap();
    assert_eq!(first(&s, &r), 1.0);
    // A season (February alone), and a period.
    let r = s.run("zarr.reduce", &json!({"path": path, "variable": "t", "stat": "mean", "months": [2]})).unwrap();
    assert_eq!(first(&s, &r), 108.0);
    let name = s.map().layer(r["layer"].as_u64().unwrap() as u32).unwrap().name.clone();
    assert!(name.starts_with("t mean 2001-02-01–2001-02-01 (months 2)"), "{name}");
    let r = s.run("zarr.reduce", &json!({"path": path, "variable": "t", "stat": "mean", "start": "2001-01-15"})).unwrap();
    assert_eq!(first(&s, &r), 158.0);
    // Through a layer that follows the slider: its period.
    let late = s.run("layer.addZarr", &json!({"path": path, "variable": "t", "time": true, "start": "2001-01-20"})).unwrap()["layer"]
        .as_u64()
        .unwrap();
    let r = s.run("zarr.reduce", &json!({"layer": late, "stat": "max", "name": "warmest"})).unwrap();
    assert_eq!(first(&s, &r), 208.0);
    assert!(s.map().layer_by_name("warmest").is_some());
    // Run ahead on a thread of its own, as the app does, it adds the same layer; cancelled, none
    // (#2008).
    {
        use rustgis_analysis::control::Control;
        use rustgis_engine::cmd::reads::{read_ahead, read_land};
        let p = json!({"layer": late, "stat": "max", "name": "warmest, ahead"});
        let layers = s.map().layers.len();
        let stopped = Control::new();
        stopped.cancel();
        assert!(read_ahead(&mut s, "zarr.reduce", &p).unwrap().run(&stopped).is_err());
        let control = Control::new();
        let read = read_ahead(&mut s, "zarr.reduce", &p).unwrap().run(&control).unwrap();
        assert_eq!(s.map().layers.len(), layers, "nothing is added before it lands");
        let r = read_land(&mut s, read).unwrap();
        assert_eq!((first(&s, &r), &r["steps"]), (208.0, &json!(2)));
        // What it refuses is said as the command says it.
        let bad = json!({"layer": late, "stat": "mode"});
        let read = read_ahead(&mut s, "zarr.reduce", &bad).unwrap().run(&Control::new()).unwrap();
        assert!(read_land(&mut s, read).unwrap_err().contains("cube.reduce"));
    }
    // Kept in the project as a GeoTIFF, read again.
    let text = serde_json::to_string(&s.project).unwrap();
    let mut t = new_session(Project::default());
    t.run("project.openText", &json!({"text": text})).unwrap();
    let again =
        t.map().layer_by_name("warmest").and_then(|l| l.raster.as_ref()).and_then(|r| r.preview_ok("test fixture").cloned()).unwrap();
    assert_eq!(again.bands[0].data[0], 208.0);
    // A step never written (its chunk absent) is Zarr's fill value: no value that step, so the
    // summary goes on with the others.
    let (gap_dir, gap) = zarr_store_over_time("reduce-gap");
    std::fs::remove_file(std::path::Path::new(&gap).join("t/1.0.0")).unwrap();
    let r = s.run("zarr.reduce", &json!({"path": gap, "variable": "t", "stat": "count"})).unwrap();
    assert_eq!(first(&s, &r), 2.0);
    let r = s.run("zarr.reduce", &json!({"path": gap, "variable": "t", "stat": "mean"})).unwrap();
    assert_eq!(first(&s, &r), 108.0);
    let _ = std::fs::remove_dir_all(gap_dir);
    for bad in [
        json!({"path": path, "variable": "t"}),
        json!({"path": path, "variable": "t", "stat": "median"}),
        json!({"path": path, "variable": "t", "stat": "countAbove"}),
        json!({"path": path, "variable": "t", "stat": "mean", "months": [13]}),
        json!({"path": path, "variable": "t", "stat": "mean", "months": "June"}),
        json!({"path": path, "variable": "t", "stat": "mean", "minValid": 1.5}),
        json!({"path": path, "variable": "t", "stat": "mean", "start": "2005-01-01"}),
        json!({"path": path, "variable": "lat", "stat": "mean"}),
    ] {
        assert!(s.run("zarr.reduce", &bad).is_err(), "{bad}");
    }
    let _ = std::fs::remove_dir_all(dir);
}

/// Where nothing but a shell waits on them (`rustgis-cli run`: `long_runs` set), a trend and a
/// summary tell their progress up to its end and give what they give anywhere else; and there a
/// STAC trend's or summary's search takes more items than in the app (a state's four MODIS tiles
/// over 25 years are 2,304).
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_trend_where_nothing_waits_tells_its_progress() {
    use rustgis_data::raster::{ColorHint, Crs, GeoTransform, Raster, geotiff};
    use std::sync::Mutex;
    // What was told, by this test alone: no other test sets `long_runs` with this `tell`.
    static TOLD: Mutex<Vec<(String, f64)>> = Mutex::new(Vec::new());
    fn tell(what: &str, share: f64) {
        assert!((0.0..=1.0).contains(&share), "{what}: {share}");
        TOLD.lock().unwrap().push((what.to_string(), share));
    }
    // The last share each run told: its end, 1, however soon it finished, and told only then.
    let ended = |what: &str| {
        let told = TOLD.lock().unwrap();
        let ends = told.iter().filter(|(w, x)| w == what && *x >= 1.0).count();
        assert!(ends <= 1, "{what} told its end {ends} times");
        told.iter().rev().find(|(w, _)| w == what).map(|(_, x)| *x)
    };
    let gt = GeoTransform { origin_x: -56.0, origin_y: -12.0, pixel_width: 0.01, pixel_height: -0.01 };
    let slope = |s: &mut Session| {
        let mut names = Vec::new();
        for (k, y) in (2013..2025).enumerate() {
            let name = format!("ndvi_{y}-07-01");
            let r = Raster::new(&name, 2, 1, vec![vec![0.3 + 0.02 * k as f32, 0.5]], gt, Crs::LonLat, None, ColorHint::Gray, "Float32")
                .unwrap();
            let bytes = geotiff::write(&r, 0).unwrap();
            rustgis_engine::cmd::raster::add_raster(s, &name, rustgis_map::RasterLayer::from_bytes(r, format!("{name}.tif"), bytes))
                .unwrap();
            names.push(name);
        }
        let band = |s: &Session, r: &Value| {
            let id = r["layers"][0].as_u64().unwrap() as u32;
            s.map().layer(id).unwrap().raster.as_ref().unwrap().preview_ok("test fixture").cloned().unwrap().bands[0].data.clone()
        };
        let trend = s.run("cube.trend", &json!({"layers": names})).unwrap();
        let mean = s.run("cube.reduce", &json!({"layers": names, "stat": "mean"})).unwrap();
        (band(s, &trend), band(s, &mean))
    };
    let mut plain = new_session(Project::default());
    let mut told = new_session(Project::default());
    told.long_runs = Some(tell);
    let ((a, mean_a), (b, mean_b)) = (slope(&mut plain), slope(&mut told));
    assert_eq!(a, b);
    assert_eq!(mean_a, mean_b);
    assert!((a[0] - 0.02).abs() < 1e-4, "{a:?}");
    assert!((mean_a[0] - 0.41).abs() < 1e-5 && (mean_a[1] - 0.5).abs() < 1e-6, "{mean_a:?}");
    assert_eq!(ended("cube.trend"), Some(1.0), "the trend's progress is told to its end");
    assert_eq!(ended("cube.reduce"), Some(1.0), "the summary's progress is told to its end");
    // 2,100 items (a tile each, one day) in eleven pages of 200: too many for the time slider and
    // for a trend in the app, not for a trend or a summary where nothing waits, which go on to
    // read their first file (here on a closed port).
    let item = |k: usize| {
        format!(
            r#"{{"type": "Feature", "id": "i{k}", "collection": "c", "bbox": [10, 45, 11, 46], "geometry": null, "properties": {{"datetime": "2024-01-01T00:00:00Z", "bdc:tiles": ["t{k}"]}}, "assets": {{"NDVI": {{"href": "http://127.0.0.1:9/i{k}.tif"}}}}}}"#
        )
    };
    let page = |n: usize| {
        let items: Vec<String> = (n * 200..((n + 1) * 200).min(2100)).map(item).collect();
        let next = if (n + 1) * 200 < 2100 {
            format!(r#", "links": [{{"rel": "next", "href": "{{base}}/v1/search?page=p{:02}"}}]"#, n + 1)
        } else {
            String::new()
        };
        format!(r#"{{"type": "FeatureCollection", "features": [{}]{next}}}"#, items.join(","))
    };
    // The pages by their marks first: the search's own address is a prefix of theirs.
    const MARKS: [&str; 10] = [
        "/v1/search?page=p01",
        "/v1/search?page=p02",
        "/v1/search?page=p03",
        "/v1/search?page=p04",
        "/v1/search?page=p05",
        "/v1/search?page=p06",
        "/v1/search?page=p07",
        "/v1/search?page=p08",
        "/v1/search?page=p09",
        "/v1/search?page=p10",
    ];
    let mut routes: Vec<(&'static str, String)> = MARKS.iter().enumerate().map(|(i, m)| (*m, page(i + 1))).collect();
    routes.push(("/v1/search", page(0)));
    // Eleven pages for each of the four searches, with room to spare.
    let api = format!("{}/v1", serve_routes(routes, 60));
    let p = json!({"url": api, "collection": "c", "asset": "NDVI", "bbox": [10, 45, 11, 46], "start": "2024", "end": "2024"});
    let e = plain.run("stac.addCube", &p).unwrap_err();
    assert!(e.contains("more than 2000 items"), "{e}");
    let e = plain.run("cube.trend", &p).unwrap_err();
    assert!(e.contains("more than 2000 items"), "the app's trend doesn't take them: {e}");
    // Taken, they go on to the first file, which can't be read.
    let e = told.run("cube.trend", &p).unwrap_err();
    assert!(e.contains("127.0.0.1:9/i") && !e.contains("items"), "a trend takes them: {e}");
    let mut summary = p.clone();
    summary["stat"] = json!("mean");
    let e = told.run("cube.reduce", &summary).unwrap_err();
    assert!(e.contains("127.0.0.1:9/i") && !e.contains("items"), "a summary takes them: {e}");
}

/// A trend over a data cube (#579), from the three kinds of cube: a stack of raster layers dated
/// by their names, a raster whose bands are dates, and a Zarr variable along its time dimension.
/// A cell with a clear trend gets Sen's slope and a significant slope; noise gets a slope but no
/// significant one; a cell with too few values gets nothing.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_trend_over_a_data_cube() {
    use rustgis_data::raster::{ColorHint, Crs, GeoTransform, Raster, geotiff};
    let mut s = new_session(Project::default());
    let gt = GeoTransform { origin_x: -56.0, origin_y: -12.0, pixel_width: 0.01, pixel_height: -0.01 };
    // Twelve years; cell 0 rises 0.02 a year, cell 1 is noise, cell 2 has three values only.
    let years: Vec<i32> = (2013..2025).collect();
    let noise = [0.03, -0.02, 0.05, -0.04, 0.01, 0.0, -0.05, 0.04, -0.01, 0.02, -0.03, 0.03];
    let cells = |k: usize| -> Vec<f32> {
        vec![0.3 + 0.02 * k as f32 + 0.002 * noise[k] as f32, 0.5 + noise[k] as f32, if k < 3 { 0.4 } else { f32::NAN }, 0.6]
    };
    let mut names = Vec::new();
    for (k, y) in years.iter().enumerate() {
        let name = format!("ndvi_{y}-07-01");
        let r = Raster::new(&name, 2, 2, vec![cells(k)], gt, Crs::LonLat, None, ColorHint::Gray, "Float32").unwrap();
        let bytes = geotiff::write(&r, 0).unwrap();
        rustgis_engine::cmd::raster::add_raster(&mut s, &name, rustgis_map::RasterLayer::from_bytes(r, format!("{name}.tif"), bytes))
            .unwrap();
        names.push(name);
    }
    let value = |s: &Session, id: &Value, cell: usize| {
        s.map().layer(id.as_u64().unwrap() as u32).unwrap().raster.as_ref().unwrap().preview_ok("test fixture").cloned().unwrap().bands[0]
            .data[cell]
    };
    let r = s.run("cube.trend", &json!({"layers": names})).unwrap();
    let ids = r["layers"].as_array().unwrap().clone();
    assert_eq!((ids.len(), r["dates"].as_u64()), (4, Some(12)), "{r}");
    let (slope, p, significant) = (&ids[0], &ids[2], &ids[3]);
    assert!((value(&s, slope, 0) - 0.02).abs() < 1e-3, "{}", value(&s, slope, 0));
    assert!(value(&s, p, 0) < 0.01 && (value(&s, significant, 0) - 0.02).abs() < 1e-3);
    assert!(value(&s, slope, 1).is_finite() && value(&s, p, 1) > 0.05 && value(&s, significant, 1).is_nan());
    assert!(value(&s, slope, 2).is_nan() && value(&s, p, 2).is_nan());
    // A constant cell: no slope, and nothing significant.
    assert_eq!(value(&s, slope, 3), 0.0);
    assert!(value(&s, significant, 3).is_nan());
    let name = |id: &Value| s.map().layer(id.as_u64().unwrap() as u32).unwrap().name.clone();
    assert_eq!(name(slope), "ndvi 2013-07-01–2024-07-01 Sen slope per year");
    assert!(name(&ids[1]).ends_with("Z (Hamed-Rao)"), "{}", name(&ids[1]));
    // Per decade, another test, a period, and the dates given.
    let r = s.run("cube.trend", &json!({"layers": names, "per": "decade", "test": "yueWang", "start": "2016", "name": "late"})).unwrap();
    let late = r["layers"][0].clone();
    assert_eq!(r["dates"], 9);
    assert!((value(&s, &late, 0) - 0.2).abs() < 1e-2, "{}", value(&s, &late, 0));
    // An end given as a year takes all of it: 2013 to 2020's July, eight dates (read as 1 January
    // 2020, it would leave 2020's out).
    let r = s.run("cube.trend", &json!({"layers": names, "end": "2020", "name": "to2020"})).unwrap();
    assert_eq!(r["dates"], 8, "{r}");
    let r = s.run("cube.trend", &json!({"layers": names, "end": "2020-06", "name": "toJune"})).unwrap();
    assert_eq!(r["dates"], 7, "a month ends with it: 2020's July date is after June: {r}");
    // A year given as a number reads the same.
    let r = s.run("cube.trend", &json!({"layers": names, "end": 2020, "name": "to2020n"})).unwrap();
    assert_eq!(r["dates"], 8, "{r}");
    // A full date is that day, as before: 1 January 2020 leaves 2020's July out, its 1 July keeps it.
    let r = s.run("cube.trend", &json!({"layers": names, "end": "2020-01-01", "name": "toNewYear"})).unwrap();
    assert_eq!(r["dates"], 7, "{r}");
    let r = s.run("cube.trend", &json!({"layers": names, "end": "2020-07-01", "name": "toJuly"})).unwrap();
    assert_eq!(r["dates"], 8, "{r}");
    let backwards: Vec<String> = (0..12).map(|k| format!("{}-01-01", 2030 - k)).collect();
    let r = s.run("cube.trend", &json!({"layers": names, "dates": backwards, "test": "original"})).unwrap();
    assert!(value(&s, &r["layers"][0], 0) < 0.0, "the dates given are used, in the layers' order");
    // A raster whose bands are the dates, named by them.
    let bands: Vec<Vec<f32>> = (0..12).map(cells).collect();
    let mut cube = Raster::new("stack", 2, 2, bands, gt, Crs::LonLat, None, ColorHint::Gray, "Float32").unwrap();
    for (b, y) in cube.bands.iter_mut().zip(&years) {
        b.name = format!("NDVI {y}");
    }
    let bytes = geotiff::write(&cube, 0).unwrap();
    let id = rustgis_engine::cmd::raster::add_raster(&mut s, "stack", rustgis_map::RasterLayer::from_bytes(cube, "stack.tif", bytes))
        .unwrap()["layer"]
        .clone();
    let r = s.run("cube.trend", &json!({"layer": id})).unwrap();
    assert!((value(&s, &r["layers"][0], 0) - 0.02).abs() < 1e-3);
    // Two bands on one date are refused, as two layers are.
    let same: Vec<String> = (0..12).map(|k| format!("{}-06-01", 2000 + k.max(1))).collect();
    let e = s.run("cube.trend", &json!({"layer": id, "dates": same})).unwrap_err();
    assert!(e.contains("same date"), "{e}");
    // A Zarr variable: every cell rises 100 a step.
    let (dir, path) = zarr_store_at("trend", &[0, 31, 59, 90, 120, 151, 181, 212]);
    let r = s.run("cube.trend", &json!({"path": path, "variable": "t", "test": "seasonal", "seasons": 4})).unwrap();
    assert_eq!(r["dates"], 8);
    assert!(value(&s, &r["layers"][0], 0) > 1000.0, "{}", value(&s, &r["layers"][0], 0));
    let _ = std::fs::remove_dir_all(dir);
    // A step never written (its chunk absent) has no value; the trend goes on with the others.
    let (gap_dir, gap) = zarr_store_at("trend-gap", &[0, 31, 59, 90, 120, 151, 181, 212]);
    std::fs::remove_file(std::path::Path::new(&gap).join("t/3.0.0")).unwrap();
    let r = s.run("cube.trend", &json!({"path": gap, "variable": "t", "test": "original"})).unwrap();
    assert!(value(&s, &r["layers"][0], 0) > 1000.0, "{}", value(&s, &r["layers"][0], 0));
    let _ = std::fs::remove_dir_all(gap_dir);
    // Refused: too few layers, no dates, dates of another length, unknown options.
    for bad in [
        json!({"layers": &names[..3]}),
        json!({"layers": names, "dates": ["2001", "2002"]}),
        json!({"layers": names, "test": "ols"}),
        json!({"layers": names, "alpha": 0.7}),
        json!({"layers": names, "per": "week"}),
        json!({"layers": names, "start": "2030"}),
        json!({"layer": names[0]}),
    ] {
        assert!(s.run("cube.trend", &bad).is_err(), "{bad}");
    }
    let undated = Raster::new("plain", 2, 2, vec![vec![0.0; 4]], gt, Crs::LonLat, None, ColorHint::Gray, "Float32").unwrap();
    let bytes = geotiff::write(&undated, 0).unwrap();
    rustgis_engine::cmd::raster::add_raster(&mut s, "plain", rustgis_map::RasterLayer::from_bytes(undated, "plain.tif", bytes)).unwrap();
    let mut no_date = names[..4].to_vec();
    no_date[1] = "plain".into();
    let e = s.run("cube.trend", &json!({"layers": no_date})).unwrap_err();
    assert!(e.contains("no date in the name of plain"), "{e}");
    // A run the app no longer keeps is said, never worked out again here.
    let e = s.run("cube.trend", &json!({"ran": 987_654_321u64})).unwrap_err();
    assert!(e.contains("no longer kept"), "{e}");
    // A run kept by one session is that session's: another one (Python, tests side by side)
    // doesn't take it, and it is added once.
    let kept = Raster::new("kept", 2, 2, vec![vec![0.0; 4]], gt, Crs::LonLat, None, ColorHint::Gray, "Float32").unwrap();
    let ran = rustgis_engine::cmd::cube::land(&mut s, vec![kept], 12);
    let mut other = new_session(Project::default());
    assert!(other.run("cube.trend", &json!({"ran": ran})).unwrap_err().contains("no longer kept"));
    assert_eq!(s.run("cube.trend", &json!({"ran": ran})).unwrap()["dates"], 12);
    assert!(s.run("cube.trend", &json!({"ran": ran})).is_err());
    let e = s.run("cube.trend", &json!({"layers": names, "minValid": 99})).unwrap_err();
    assert!(e.contains("more than the"), "{e}");
    // Two layers on one day would count twice in the test: refused.
    let mut twice: Vec<String> = (0..names.len()).map(|k| format!("{}-06-01", 2010 + k)).collect();
    twice[1] = twice[0].clone();
    let e = s.run("cube.trend", &json!({"layers": names, "dates": twice})).unwrap_err();
    assert!(e.contains("same date"), "{e}");
    // Seasons from the calendar: the 1st of every month is its month in every year, leap years
    // included, and a 16-day composite on the same day each year keeps its season.
    use rustgis_engine::cmd::cube::season_of;
    let day = |d: &str| rustgis_data::time::parse_text(d).unwrap();
    for y in 2000..2010 {
        for m in 1..=12 {
            assert_eq!(season_of(day(&format!("{y}-{m:02}-01")), 12), m - 1, "{y}-{m}");
        }
        assert_eq!(season_of(day(&format!("{y}-01-17")), 23), 1, "{y}");
        assert_eq!(season_of(day(&format!("{y}-12-19")), 23), 22, "{y}");
    }
    // A monthly cube dated on the 1st, with a yearly cycle and a rise: the seasonal test finds it
    // per year and per decade alike.
    let mut monthly = Vec::new();
    for y in 2015..2021 {
        for m in 1..=12 {
            let k = (y - 2015) * 12 + (m - 1);
            let v = 0.5 + 0.2 * (std::f32::consts::TAU * (m - 1) as f32 / 12.0).sin() + 0.01 * k as f32 / 12.0;
            let name = format!("evi_{y}-{m:02}-01");
            let r = Raster::new(&name, 1, 1, vec![vec![v]], gt, Crs::LonLat, None, ColorHint::Gray, "Float32").unwrap();
            let bytes = geotiff::write(&r, 0).unwrap();
            rustgis_engine::cmd::raster::add_raster(&mut s, &name, rustgis_map::RasterLayer::from_bytes(r, format!("{name}.tif"), bytes))
                .unwrap();
            monthly.push(name);
        }
    }
    for (per, want) in [("year", 0.01), ("decade", 0.1)] {
        let r = s.run("cube.trend", &json!({"layers": monthly, "test": "seasonal", "per": per})).unwrap();
        let slope = value(&s, &r["layers"][0], 0);
        assert!((slope - want).abs() < want * 0.05, "{per}: {slope}");
        assert!(value(&s, &r["layers"][2], 0) < 0.01, "{per}: significant");
    }
}

/// A trend over GeoTIFF files (#579, step 3): a stack of files dated by their names (ISO and MODIS
/// dates), two of them on other grids, resampled onto the first's; and a multi-band file, a date a
/// band, dated by the band descriptions GDAL writes in it or by the dates given. The cells with a
/// planted trend have a significant slope; the noisy ones have a slope but no significant one.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_trend_over_stacked_and_multiband_geotiffs() {
    use rustgis_data::raster::{ColorHint, Crs, GeoTransform, Raster, geotiff};
    let mut s = new_session(Project::default());
    let dir = std::env::temp_dir().join(format!("rustgis-cube-files-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (x0, y0, px) = (-56.0, -12.0, 0.01);
    // Twelve years on a grid of 4 × 2 cells: 0 and 5 rise 0.02 a year, 3 and 7 fall 0.01 a year,
    // 1, 2 and 6 are noise (the same noise turned over or around, never significant), and 4 has
    // three values only, the file's no-data value on the other dates.
    let noise = [0.03, -0.02, 0.05, -0.04, 0.01, 0.0, -0.05, 0.04, -0.01, 0.02, -0.03, 0.03];
    let cells = |k: usize| -> Vec<f32> {
        let rise = 0.3 + 0.02 * k as f32;
        let fall = 0.8 - 0.01 * k as f32;
        let wobble = (0.001 * noise[k]) as f32;
        vec![
            rise + wobble,
            0.5 + noise[k] as f32,
            0.5 - noise[k] as f32,
            fall - wobble,
            if k < 3 { 0.4 } else { -9999.0 },
            rise - wobble,
            0.5 + noise[11 - k] as f32,
            fall + wobble,
        ]
    };
    let years: Vec<i32> = (2013..2025).collect();
    let mut names = Vec::new();
    for (k, y) in years.iter().enumerate() {
        // Named by a date, or as MODIS names its files (1 July is day 182, 183 in a leap year).
        let name = if k % 2 == 0 { format!("ndvi_{y}-07-01") } else { format!("MOD13Q1.A{y}{}", if y % 4 == 0 { 183 } else { 182 }) };
        let v = cells(k);
        let (w, h, gt, data) = match k {
            // Cells half as wide: each value four times.
            5 => {
                let fine = (0..32).map(|i| v[(i / 16) * 4 + (i % 8) / 2]).collect();
                (8, 4, GeoTransform { origin_x: x0, origin_y: y0, pixel_width: px / 2.0, pixel_height: -px / 2.0 }, fine)
            }
            // A larger area, the grid's cells two columns and a row in from its corner.
            8 => {
                let inside = |i: usize| (2..6).contains(&(i % 7)) && (1..3).contains(&(i / 7));
                let wide = (0..28).map(|i| if inside(i) { v[(i / 7 - 1) * 4 + i % 7 - 2] } else { 9.0 }).collect();
                (7, 4, GeoTransform { origin_x: x0 - 2.0 * px, origin_y: y0 + px, pixel_width: px, pixel_height: -px }, wide)
            }
            _ => (4, 2, GeoTransform { origin_x: x0, origin_y: y0, pixel_width: px, pixel_height: -px }, v),
        };
        let r = Raster::new(&name, w, h, vec![data], gt, Crs::LonLat, Some(-9999.0), ColorHint::Gray, "Float32").unwrap();
        let path = dir.join(format!("{name}.tif"));
        std::fs::write(&path, geotiff::write(&r, 0).unwrap()).unwrap();
        s.run("layer.addData", &json!({"path": path.display().to_string()})).unwrap();
        names.push(name);
    }
    let band = |s: &Session, id: &Value| {
        s.map().layer(id.as_u64().unwrap() as u32).unwrap().raster.as_ref().unwrap().preview_ok("test fixture").cloned().unwrap().bands[0]
            .data
            .clone()
    };
    // The planted trends are found; the noise, and the cell with three values, are left empty.
    let found = |s: &Session, r: &Value| {
        let (slope, p, significant) = (band(s, &r["layers"][0]), band(s, &r["layers"][2]), band(s, &r["layers"][3]));
        for (cell, want) in [(0, 0.02), (5, 0.02), (3, -0.01), (7, -0.01)] {
            assert!((significant[cell] - want).abs() < 1e-3, "cell {cell}: {} (p {})", significant[cell], p[cell]);
        }
        for cell in [1, 2, 6] {
            assert!(slope[cell].is_finite() && p[cell] > 0.05 && significant[cell].is_nan(), "cell {cell}: p {}", p[cell]);
        }
        assert!(slope[4].is_nan() && significant[4].is_nan());
    };
    let r = s.run("cube.trend", &json!({"layers": names})).unwrap();
    assert_eq!(r["dates"], 12, "{r}");
    found(&s, &r);
    let name = |s: &Session, id: &Value| s.map().layer(id.as_u64().unwrap() as u32).unwrap().name.clone();
    assert_eq!(name(&s, &r["layers"][0]), "ndvi 2013-07-01–2024-07-01 Sen slope per year");
    // Every date counts in every cell, the two resampled ones included, and cell 4 has its three;
    // the larger file's cells outside the grid are left out.
    let count = s.run("cube.reduce", &json!({"layers": names, "stat": "count"})).unwrap();
    assert_eq!(band(&s, &count["layers"][0]), [12.0, 12.0, 12.0, 12.0, 3.0, 12.0, 12.0, 12.0]);
    let max = s.run("cube.reduce", &json!({"layers": names, "stat": "max"})).unwrap();
    assert!(band(&s, &max["layers"][0]).iter().all(|v| *v < 1.0), "{:?}", band(&s, &max["layers"][0]));
    // The first layer listed gives the grid: listed first, the finer file gives its 8 × 4 cells.
    let mut fine_first = names.clone();
    fine_first.swap(0, 5);
    let r = s.run("cube.trend", &json!({"layers": fine_first, "name": "fine"})).unwrap();
    let fine = s
        .map()
        .layer(r["layers"][0].as_u64().unwrap() as u32)
        .unwrap()
        .raster
        .as_ref()
        .unwrap()
        .preview_ok("test fixture")
        .cloned()
        .unwrap();
    assert_eq!((fine.width, fine.height), (8, 4));
    // A scan not yet georeferenced, on another grid, can't be resampled: refused before the run.
    let placed = Raster::new(
        "scan",
        3,
        3,
        vec![vec![0.5; 9]],
        GeoTransform { origin_x: x0, origin_y: y0, pixel_width: px, pixel_height: -px },
        Crs::LonLat,
        None,
        ColorHint::Gray,
        "Float32",
    )
    .unwrap();
    let bytes = geotiff::write(&placed, 0).unwrap();
    let mut scan = placed;
    scan.georeferenced = false;
    rustgis_engine::cmd::raster::add_raster(&mut s, "scan_2030-07-01", rustgis_map::RasterLayer::from_bytes(scan, "scan.tif", bytes))
        .unwrap();
    let mut with_scan = names.clone();
    with_scan.push("scan_2030-07-01".into());
    let e = s.run("cube.trend", &json!({"layers": with_scan})).unwrap_err();
    assert!(e.contains("no coordinates"), "{e}");
    // A layer away from the first's area would give its date no value: refused.
    let gt_away = GeoTransform { origin_x: x0 + 10.0, origin_y: y0, pixel_width: px, pixel_height: -px };
    let away = Raster::new("away_2030-07-01", 3, 3, vec![vec![0.5; 9]], gt_away, Crs::LonLat, None, ColorHint::Gray, "Float32").unwrap();
    let bytes = geotiff::write(&away, 0).unwrap();
    rustgis_engine::cmd::raster::add_raster(&mut s, "away_2030-07-01", rustgis_map::RasterLayer::from_bytes(away, "away.tif", bytes))
        .unwrap();
    let mut with_away = names.clone();
    with_away.push("away_2030-07-01".into());
    let e = s.run("cube.trend", &json!({"layers": with_away})).unwrap_err();
    assert!(e.contains("outside the first layer's area"), "{e}");
    // A layer in another coordinate system (Web Mercator, 500 m cells) over the grid is resampled
    // onto it too, through longitude/latitude: every cell gets its date.
    let merc = |lon: f64, lat: f64| {
        (6_378_137.0 * lon.to_radians(), 6_378_137.0 * (std::f64::consts::FRAC_PI_4 + lat.to_radians() / 2.0).tan().ln())
    };
    let (mx, my) = merc(x0 - 0.05, y0 + 0.03);
    let gt_merc = GeoTransform { origin_x: mx, origin_y: my, pixel_width: 500.0, pixel_height: -500.0 };
    let m =
        Raster::new("merc_2030-07-01", 40, 40, vec![vec![0.5; 1600]], gt_merc, Crs::WebMercator, None, ColorHint::Gray, "Float32").unwrap();
    let bytes = geotiff::write(&m, 0).unwrap();
    rustgis_engine::cmd::raster::add_raster(&mut s, "merc_2030-07-01", rustgis_map::RasterLayer::from_bytes(m, "merc.tif", bytes)).unwrap();
    let mut with_merc = names.clone();
    with_merc.push("merc_2030-07-01".into());
    let count = s.run("cube.reduce", &json!({"layers": with_merc, "stat": "count", "name": "merc"})).unwrap();
    assert_eq!(band(&s, &count["layers"][0]), [13.0, 13.0, 13.0, 13.0, 4.0, 13.0, 13.0, 13.0]);
    // A multi-band file, a date a band, its bands named by the descriptions in it.
    let bands: Vec<Vec<f32>> = (0..12).map(cells).collect();
    let described: Vec<String> = years.iter().map(|y| format!("NDVI {y}-07-01")).collect();
    let path = dir.join("ndvi_bands.tif");
    std::fs::write(&path, multiband_tiff(4, 2, &bands, (x0, y0), px, Some(&described))).unwrap();
    s.run("layer.addData", &json!({"path": path.display().to_string()})).unwrap();
    let file = s.map().layer_by_name("ndvi_bands").unwrap().raster.as_ref().unwrap().preview_ok("test fixture").cloned().unwrap();
    assert_eq!((file.bands.len(), file.bands[0].name.as_str()), (12, "NDVI 2013-07-01"));
    let r = s.run("cube.trend", &json!({"layer": "ndvi_bands"})).unwrap();
    assert_eq!(r["dates"], 12, "{r}");
    found(&s, &r);
    // An `.aux.xml` next to the file names the bands it describes, the file's own tag the others.
    let path = dir.join("ndvi_side.tif");
    std::fs::write(&path, multiband_tiff(4, 2, &bands, (x0, y0), px, Some(&described))).unwrap();
    let sidecar = r#"<PAMDataset><PAMRasterBand band="1"><Description>NDVI 2012-07-01</Description></PAMRasterBand></PAMDataset>"#;
    std::fs::write(dir.join("ndvi_side.tif.aux.xml"), sidecar).unwrap();
    s.run("layer.addData", &json!({"path": path.display().to_string()})).unwrap();
    let side = s.map().layer_by_name("ndvi_side").unwrap().raster.as_ref().unwrap().preview_ok("test fixture").cloned().unwrap();
    assert_eq!((side.bands[0].name.as_str(), side.bands[1].name.as_str()), ("NDVI 2012-07-01", "NDVI 2014-07-01"));
    // What a sidecar leaves out is said as the file is added, and again as a project with it opens;
    // a raster read whole says nothing either time. Its scale is left out here by asking for the
    // stored values (`"scaled": false`).
    let path = dir.join("ndvi_scaled.tif");
    std::fs::write(&path, multiband_tiff(4, 2, &bands, (x0, y0), px, Some(&described))).unwrap();
    let scaled = r#"<PAMDataset><PAMRasterBand band="1"><Scale>0.0001</Scale></PAMRasterBand></PAMDataset>"#;
    std::fs::write(dir.join("ndvi_scaled.tif.aux.xml"), scaled).unwrap();
    let said = "ndvi_scaled: its .aux.xml sidecar: 1 scale or offset(s) not applied: the values are as stored";
    let mark = s.notice_mark();
    s.run("layer.addData", &json!({"path": path.display().to_string(), "scaled": false})).unwrap();
    assert!(s.notices_since(mark).iter().any(|n| n.text == said), "{:?}", s.notices_since(mark));
    let project = dir.join("scaled.rgis");
    s.run("project.saveAs", &json!({"path": project.display().to_string()})).unwrap();
    let mark = s.notice_mark();
    s.run("project.open", &json!({"path": project.display().to_string()})).unwrap();
    let opened = s.notices_since(mark);
    assert_eq!(opened.iter().filter(|n| n.text == said).count(), 1, "{opened:?}");
    assert!(!opened.iter().any(|n| n.text.starts_with("ndvi_side:") || n.text.starts_with("ndvi_bands:")), "{opened:?}");
    // Two rasters that leave out the same thing are said in one notice that names them both.
    let twin = dir.join("ndvi_twin.tif");
    std::fs::write(&twin, multiband_tiff(4, 2, &bands, (x0, y0), px, Some(&described))).unwrap();
    std::fs::write(dir.join("ndvi_twin.tif.aux.xml"), scaled).unwrap();
    s.run("layer.addData", &json!({"path": twin.display().to_string(), "scaled": false})).unwrap();
    s.run("project.saveAs", &json!({"path": project.display().to_string()})).unwrap();
    let mark = s.notice_mark();
    s.run("project.open", &json!({"path": project.display().to_string()})).unwrap();
    let both: Vec<String> = s.notices_since(mark).iter().map(|n| n.text.clone()).filter(|n| n.contains("scale or offset")).collect();
    assert!(
        both.len() == 1
            && both[0].starts_with("2 rasters (")
            && both[0].contains("ndvi_scaled")
            && both[0].contains("ndvi_twin")
            && both[0].ends_with("): its .aux.xml sidecar: 1 scale or offset(s) not applied: the values are as stored"),
        "{both:?}"
    );
    // A layer file keeps the file's bytes, not its sidecar: a band name the file's own tag holds
    // past 256 characters is cut as it is added again from one, and said then too.
    let mut long = described.clone();
    long[0] = "n".repeat(300);
    let path = dir.join("ndvi_long.tif");
    std::fs::write(&path, multiband_tiff(4, 2, &bands, (x0, y0), px, Some(&long))).unwrap();
    s.run("layer.addData", &json!({"path": path.display().to_string()})).unwrap();
    let lyr = dir.join("long.rgislyr");
    s.run("layer.save", &json!({"layer": "ndvi_long", "path": lyr.display().to_string()})).unwrap();
    let mark = s.notice_mark();
    s.run("layer.addData", &json!({"path": lyr.display().to_string()})).unwrap();
    let again = s.notices_since(mark);
    assert!(again.iter().any(|n| n.text == "ndvi_long (2): its GDAL metadata: 1 band or class name(s) cut to 256 characters"), "{again:?}");
    // Without descriptions, the dates are given.
    let path = dir.join("ndvi_plain.tif");
    std::fs::write(&path, multiband_tiff(4, 2, &bands, (x0, y0), px, None)).unwrap();
    s.run("layer.addData", &json!({"path": path.display().to_string()})).unwrap();
    let e = s.run("cube.trend", &json!({"layer": "ndvi_plain"})).unwrap_err();
    assert!(e.contains("give \"dates\""), "{e}");
    let typed: Vec<String> = years.iter().map(|y| format!("{y}-07-01")).collect();
    let r = s.run("cube.trend", &json!({"layer": "ndvi_plain", "dates": typed, "name": "typed"})).unwrap();
    found(&s, &r);
    let _ = std::fs::remove_dir_all(dir);
}

/// A data cube summarised over time (#579): each statistic over a stack of layers, a year or a
/// month of the year at a time, a cell needing a share of its group's dates, a raster's bands, and
/// a Zarr variable as `zarr.reduce` sums it up; each output kept in the project.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_data_cube_summarised_over_time() {
    use rustgis_data::raster::{ColorHint, Crs, GeoTransform, Raster, geotiff};
    let mut s = new_session(Project::default());
    let gt = GeoTransform { origin_x: -44.0, origin_y: -7.0, pixel_width: 0.01, pixel_height: -0.01 };
    // March and September, 2020 to 2022: cell 0 is the date's place (0 to 5), cell 1 has no value
    // in 2021, cell 2 is the file's no-data value in March, and cell 3 never has a value.
    let dates = ["2020-03-01", "2020-09-01", "2021-03-01", "2021-09-01", "2022-03-01", "2022-09-01"];
    let mut names = Vec::new();
    for (k, d) in dates.iter().enumerate() {
        let name = format!("ndvi_{d}");
        let gap = if d.starts_with("2021") { f32::NAN } else { 1.0 };
        let march = if k % 2 == 0 { -9999.0 } else { 7.0 };
        let cells = vec![k as f32, gap, march, f32::NAN];
        let r = Raster::new(&name, 2, 2, vec![cells], gt, Crs::LonLat, Some(-9999.0), ColorHint::Gray, "Float32").unwrap();
        let bytes = geotiff::write(&r, 0).unwrap();
        rustgis_engine::cmd::raster::add_raster(&mut s, &name, rustgis_map::RasterLayer::from_bytes(r, format!("{name}.tif"), bytes))
            .unwrap();
        names.push(name);
    }
    let data = |s: &Session, id: &Value| {
        s.map().layer(id.as_u64().unwrap() as u32).unwrap().raster.as_ref().unwrap().preview_ok("test fixture").cloned().unwrap()
    };
    let name = |s: &Session, id: &Value| s.map().layer(id.as_u64().unwrap() as u32).unwrap().name.clone();
    let one = |s: &mut Session, p: Value| {
        let r = s.run("cube.reduce", &p).unwrap();
        assert_eq!(r["layers"].as_array().map(Vec::len), Some(1), "{r}");
        data(s, &r["layers"][0]).bands[0].data.clone()
    };
    for (stat, want) in [("mean", 2.5), ("min", 0.0), ("max", 5.0), ("sum", 15.0), ("count", 6.0)] {
        assert_eq!(one(&mut s, json!({"layers": names, "stat": stat}))[0], want, "{stat}");
    }
    let std = one(&mut s, json!({"layers": names, "stat": "std"}))[0];
    assert!((std - 1.707_825).abs() < 1e-4, "{std}");
    assert_eq!(one(&mut s, json!({"layers": names, "stat": "countAbove", "above": 2.5}))[0], 3.0);
    // Gaps and no-data are skipped: cell 1 has four values, cell 2 three, cell 3 none (no mean,
    // a count of 0).
    assert_eq!(one(&mut s, json!({"layers": names, "stat": "count"})), [6.0, 4.0, 3.0, 0.0]);
    let mean = one(&mut s, json!({"layers": names, "stat": "mean"}));
    assert_eq!(&mean[..3], [2.5, 1.0, 7.0]);
    assert!(mean[3].is_nan());
    assert!(s.map().layer_by_name("ndvi mean 2020-03-01–2022-09-01").is_some());
    // A layer a year, named by it, each the mean of its two dates; cell 1 empty in 2021.
    let r = s.run("cube.reduce", &json!({"layers": names, "stat": "mean", "by": "year"})).unwrap();
    let ids = r["layers"].as_array().unwrap().clone();
    assert_eq!(r["dates"], 6);
    assert_eq!(ids.iter().map(|id| name(&s, id)).collect::<Vec<_>>(), ["ndvi mean 2020", "ndvi mean 2021", "ndvi mean 2022"]);
    assert_eq!(ids.iter().map(|id| data(&s, id).bands[0].data[0]).collect::<Vec<_>>(), [0.5, 2.5, 4.5]);
    assert!(data(&s, &ids[1]).bands[0].data[1].is_nan() && data(&s, &ids[2]).bands[0].data[1] == 1.0);
    // A share of each year's dates: 0.6 of two is two, so cell 2 (one value a year) is empty;
    // the name given, with the year.
    let r = s.run("cube.reduce", &json!({"layers": names, "stat": "count", "by": "year", "minValid": 0.6, "name": "anos"})).unwrap();
    let ids = r["layers"].as_array().unwrap().clone();
    assert_eq!(name(&s, &ids[0]), "anos 2020");
    let first = data(&s, &ids[0]).bands[0].data.clone();
    assert!(first[0] == 2.0 && first[1] == 2.0 && first[2].is_nan() && first[3].is_nan(), "{first:?}");
    // A layer a month of the year, across the years: March's cell 2 is always no-data.
    let r = s.run("cube.reduce", &json!({"layers": names, "stat": "mean", "by": "month"})).unwrap();
    let ids = r["layers"].as_array().unwrap().clone();
    assert_eq!(ids.iter().map(|id| name(&s, id)).collect::<Vec<_>>(), ["ndvi mean 2020–2022 month 03", "ndvi mean 2020–2022 month 09"]);
    let (march, september) = (data(&s, &ids[0]).bands[0].data.clone(), data(&s, &ids[1]).bands[0].data.clone());
    assert!(march[0] == 2.0 && march[2].is_nan() && september[0] == 3.0 && september[2] == 7.0, "{march:?} {september:?}");
    // A season across the years, a year at a time.
    let r = s.run("cube.reduce", &json!({"layers": names, "stat": "max", "by": "year", "months": [9]})).unwrap();
    let ids = r["layers"].as_array().unwrap().clone();
    assert_eq!(name(&s, &ids[0]), "ndvi max 2020 (months 9)");
    assert_eq!(ids.iter().map(|id| data(&s, id).bands[0].data[0]).collect::<Vec<_>>(), [1.0, 3.0, 5.0]);
    // A raster whose bands are the dates.
    let bands: Vec<Vec<f32>> = (0..6).map(|k| vec![k as f32 * 2.0]).collect();
    let mut cube = Raster::new("stack", 1, 1, bands, gt, Crs::LonLat, None, ColorHint::Gray, "Float32").unwrap();
    for (b, d) in cube.bands.iter_mut().zip(&dates) {
        b.name = format!("NDVI {d}");
    }
    let bytes = geotiff::write(&cube, 0).unwrap();
    let id = rustgis_engine::cmd::raster::add_raster(&mut s, "stack", rustgis_map::RasterLayer::from_bytes(cube, "stack.tif", bytes))
        .unwrap()["layer"]
        .clone();
    assert_eq!(one(&mut s, json!({"layer": id, "stat": "mean"})), [5.0]);
    // A Zarr variable: the same values as zarr.reduce's, cell for cell.
    let (dir, path) = zarr_store_over_time("cube-reduce");
    for stat in ["mean", "std", "max", "count"] {
        let r = s.run("zarr.reduce", &json!({"path": path, "variable": "t", "stat": stat})).unwrap();
        let zarr = data(&s, &r["layer"]).bands[0].data.clone();
        let cube = one(&mut s, json!({"path": path, "variable": "t", "stat": stat}));
        assert!(zarr.iter().zip(&cube).all(|(a, b)| a == b || (a.is_nan() && b.is_nan())) && zarr.len() == cube.len(), "{stat}");
    }
    let _ = std::fs::remove_dir_all(dir);
    // Kept in the project as GeoTIFFs, read again.
    let text = serde_json::to_string(&s.project).unwrap();
    let mut t = new_session(Project::default());
    t.run("project.openText", &json!({"text": text})).unwrap();
    let again =
        t.map().layer_by_name("anos 2020").and_then(|l| l.raster.as_ref()).and_then(|r| r.preview_ok("test fixture").cloned()).unwrap();
    assert_eq!(again.bands[0].data[0], 2.0);
    // Cancelled, it says so.
    let job = rustgis_engine::cmd::cube::reduce_start(&mut s, &json!({"layers": names, "stat": "mean"})).unwrap();
    let e = job.run(&std::sync::atomic::AtomicBool::new(true), &std::sync::atomic::AtomicUsize::new(0)).unwrap_err();
    assert_eq!(e, "cancelled");
    // Refused, nothing added.
    let before = s.map().layers.len();
    for bad in [
        json!({"layers": names}),
        json!({"layers": names, "stat": "percentile"}),
        json!({"layers": names, "stat": "countAbove"}),
        json!({"layers": names, "stat": "mean", "by": "week"}),
        json!({"layers": names, "stat": "mean", "minValid": 1.5}),
        json!({"layers": names, "stat": "mean", "start": "2030"}),
    ] {
        assert!(s.run("cube.reduce", &bad).is_err(), "{bad}");
    }
    assert_eq!(s.map().layers.len(), before);
}

/// A Zarr axis in decreasing order: a trend refuses it, a summary takes it and names its period from
/// the earliest date to the latest.
#[test]
fn a_summary_over_a_decreasing_zarr_axis_names_its_period_in_order() {
    let (dir, path) = zarr_store_at("cube-reduce-desc", &[59, 31, 0]);
    let mut s = new_session(Project::default());
    let e = s.run("cube.trend", &json!({"path": path, "variable": "t"})).unwrap_err();
    assert!(e.contains("increasing order"), "{e}");
    let r = s.run("cube.reduce", &json!({"path": path, "variable": "t", "stat": "mean"})).unwrap();
    let name = s.map().layer(r["layers"][0].as_u64().unwrap() as u32).unwrap().name.clone();
    assert!(name.contains("2001-01-01–2001-03-01"), "{name}");
    let _ = std::fs::remove_dir_all(dir);
}

/// A Zarr variable follows the time slider (#554): the slice drawn is the step the slider is at,
/// the stretch is the same at every step, and the project keeps the layer by its store.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_zarr_variable_follows_the_time_slider() {
    let _cache = zarr_cache_lock();
    let (dir, path) = zarr_store_over_time("follow");
    let mut s = new_session(Project::default());
    let id = s.run("layer.addZarr", &json!({"path": path, "variable": "t", "time": true})).unwrap()["layer"].as_u64().unwrap() as u32;
    // The slider is on over the variable's three dates, at the first.
    let info = s.run("time.info", &Value::Null).unwrap();
    assert_eq!(info["steps"], 3, "{info}");
    let first = |s: &Session| {
        s.map().layer(id).and_then(|l| l.raster.as_ref()).and_then(|r| r.preview_ok("test fixture")).map(|d| d.bands[0].data[0])
    };
    // North up: the last latitude row first; step k's values are 100·k + i.
    assert_eq!(first(&s), Some(8.0));
    let rl = s.map().layer(id).unwrap().raster.clone().unwrap();
    assert!(matches!(rl.style.stretch, rustgis_map::raster::Stretch::Custom { .. }), "{:?}", rl.style.stretch);
    assert!(s.map().layer(id).unwrap().name.ends_with(" t"), "{}", s.map().layer(id).unwrap().name);
    let stretch = rl.style.stretch;
    // Moving the slider moves the slice; the stretch stays.
    s.run("time.goTo", &json!({"step": 2})).unwrap();
    assert_eq!(first(&s), Some(208.0));
    s.run("time.step", &json!({"by": -1})).unwrap();
    assert_eq!(first(&s), Some(108.0));
    assert_eq!(s.map().layer(id).unwrap().raster.as_ref().unwrap().style.stretch, stretch);
    // Saved and opened again: the store and the step, read again.
    let text = serde_json::to_string(&s.project).unwrap();
    assert!(text.contains("\"time_zarr\"") && !text.contains("\"embedded\""), "kept by its store, not as a slice");
    let mut t = new_session(Project::default());
    t.run("project.openText", &json!({"text": text})).unwrap();
    let again = t
        .map()
        .layers
        .iter()
        .find(|l| l.is_raster())
        .and_then(|l| l.raster.as_ref())
        .and_then(|r| r.preview_ok("test fixture"))
        .map(|d| d.bands[0].data[0]);
    assert_eq!(again, Some(108.0));
    // A window with no step of the variable: nothing drawn.
    s.run("time.set", &json!({"dates": ["2000-06-01", "2001-01-01", "2001-02-01", "2001-03-01"], "date": "2000-06-01"})).unwrap();
    assert_eq!(first(&s), None);
    s.run("time.goTo", &json!({"step": 3})).unwrap();
    assert_eq!(first(&s), Some(208.0));
    // The animation reads each step's slice.
    let zip = std::env::temp_dir().join(format!("rustgis-zarr-frames-{}.zip", std::process::id()));
    let r = s.run("time.export", &json!({"path": zip.display().to_string(), "width": 64, "height": 64})).unwrap();
    assert_eq!(r["frames"], 4, "{r}");
    // After the export the slider is back at its step, and the layer shows it.
    assert_eq!(first(&s), Some(208.0), "the layer shows the step the slider is back at");
    let _ = std::fs::remove_file(zip);
    // A period: the steps from February on, the layer's first step the second of the axis.
    let id2 = s.run("layer.addZarr", &json!({"path": path, "variable": "t", "time": true, "start": "2001-01-20", "name": "late"})).unwrap()
        ["layer"]
        .as_u64()
        .unwrap() as u32;
    let zt = s.map().layer(id2).unwrap().raster.as_ref().unwrap().time_zarr.clone().unwrap();
    assert_eq!((zt.offset, zt.dates.len(), zt.dim.as_str()), (1, 2, "time"));
    for bad in [
        json!({"path": path, "variable": "t", "time": true, "start": "2002-01-01"}),
        json!({"path": path, "variable": "t", "time": true, "start": "June"}),
        json!({"path": path, "variable": "t", "time": true, "ran": 1}),
        json!({"path": path, "variable": "lat", "time": true}),
    ] {
        assert!(s.run("layer.addZarr", &bad).is_err(), "{bad}");
    }
    // An axis with a date twice, or going back: each date is a step, so it can't be followed.
    let (dir2, twice) = zarr_store_over_time("twice");
    std::fs::write(std::path::Path::new(&twice).join("time/0"), [0i32, 31, 31].iter().flat_map(|x| x.to_le_bytes()).collect::<Vec<u8>>())
        .unwrap();
    let e = s.run("layer.addZarr", &json!({"path": twice, "variable": "t", "time": true})).unwrap_err();
    assert!(e.contains("increasing order"), "{e}");
    // With no variable named, a folder's first one follows the slider.
    let mut plain = new_session(Project::default());
    let r = plain.run("layer.addZarr", &json!({"path": path, "time": true})).unwrap();
    assert!(plain.map().layer(r["layer"].as_u64().unwrap() as u32).unwrap().raster.as_ref().unwrap().time_zarr.is_some());
    // A store whose first slice can't be read leaves the slider as it was.
    let (dir3, broken) = zarr_store_over_time("broken");
    std::fs::remove_file(std::path::Path::new(&broken).join("t/0.0.0")).unwrap();
    std::fs::write(std::path::Path::new(&broken).join("t/0.0.0"), b"short").unwrap();
    let mut fresh = new_session(Project::default());
    assert!(fresh.run("layer.addZarr", &json!({"path": broken, "variable": "t", "time": true})).is_err());
    assert!(fresh.map().time.is_none(), "a store that can't be read leaves the slider as it was");
    let _ = std::fs::remove_dir_all(dir3);
    let _ = std::fs::remove_dir_all(dir2);
    let _ = std::fs::remove_dir_all(dir);
}

/// In the app a time slider move doesn't wait for a Zarr step (#1291 step 3): the step is read on
/// a thread of its own, the layer showing the step before until it lands; one that fails says why
/// once it lands. An animation's frames still read each step before they draw.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_zarr_step_is_read_off_the_frame_in_the_app() {
    let _cache = zarr_cache_lock();
    let (dir, path) = zarr_store_over_time("offframe");
    let mut s = new_session(Project::default());
    s.zarr_off_frame = true;
    let id = s.run("layer.addZarr", &json!({"path": path, "variable": "t", "time": true})).unwrap()["layer"].as_u64().unwrap() as u32;
    let first = |s: &Session| {
        s.map().layer(id).and_then(|l| l.raster.as_ref()).and_then(|r| r.preview_ok("test fixture")).map(|d| d.bands[0].data[0])
    };
    assert_eq!(first(&s), Some(8.0));
    let landed = |s: &mut Session, want: Option<f32>| {
        let end = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while first(s) != want {
            assert!(std::time::Instant::now() < end, "the step never landed: {:?}", first(s));
            s.follow_time_landed();
            std::thread::sleep(std::time::Duration::from_millis(5)); // test-wait: legacy polling for the requested Zarr step
        }
    };
    // The move returns at once: the layer shows the step before, then step 2 once it lands;
    // playing waits for it meanwhile.
    s.run("time.goTo", &json!({"step": 2})).unwrap();
    landed(&mut s, Some(208.0));
    assert!(!s.zarr_waiting(), "the step shown is the slider's");
    // A step read before shows at once.
    s.run("time.goTo", &json!({"step": 0})).unwrap();
    assert_eq!(first(&s), Some(8.0), "a kept step shows without waiting");
    // A step that can't be read empties the layer and says why, once.
    std::fs::write(std::path::Path::new(&path).join("t/1.0.0"), b"short").unwrap();
    let mark = s.notice_mark();
    s.run("time.goTo", &json!({"step": 1})).unwrap();
    landed(&mut s, None);
    let errors: Vec<_> = s.notices_since(mark).iter().filter(|n| n.error).map(|n| n.text.clone()).collect();
    assert_eq!(errors.len(), 1, "{errors:?}");
    s.follow_time_landed();
    assert_eq!(s.notices_since(mark).iter().filter(|n| n.error).count(), 1, "said once");
    // Two layers on the failing step: one notice, with a count.
    s.run("time.goTo", &json!({"step": 0})).unwrap();
    s.run("layer.addZarr", &json!({"path": path, "variable": "t", "time": true, "name": "again"})).unwrap();
    let mark = s.notice_mark();
    s.run("time.goTo", &json!({"step": 1})).unwrap();
    let end = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while s.zarr_waiting() {
        assert!(std::time::Instant::now() < end, "the failing step never landed");
        s.follow_time_landed();
        std::thread::sleep(std::time::Duration::from_millis(5)); // test-wait: legacy polling for the failed Zarr step
    }
    let errors: Vec<_> = s.notices_since(mark).iter().filter(|n| n.error).map(|n| n.text.clone()).collect();
    assert!(errors.len() == 1 && errors[0].contains("and 1 more layer:"), "{errors:?}");
    // A script's line waits for its step, so the next line reads it.
    s.run("time.goTo", &json!({"step": 0})).unwrap();
    std::fs::write(std::path::Path::new(&path).join("t/1.0.0"), f32s_of(100)).unwrap();
    let ran = s.run("script.run", &json!({"script": "time.goTo {\"step\": 1}"})).unwrap();
    assert!(ran["ran"].as_array().is_some_and(|r| r.len() == 1), "{ran}");
    assert_eq!(first(&s), Some(108.0), "a script's move is read before its next line");
    // The animation's frames draw their own steps: step 2 is read before its frame.
    let zip = std::env::temp_dir().join(format!("rustgis-zarr-offframe-{}.zip", std::process::id()));
    s.run("time.goTo", &json!({"step": 0})).unwrap();
    let r = s.run("time.export", &json!({"path": zip.display().to_string(), "width": 64, "height": 64, "from": "2001-03-01"})).unwrap();
    assert_eq!(r["frames"], 1, "{r}");
    let _ = std::fs::remove_file(zip);
    let _ = std::fs::remove_dir_all(dir);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn zarr_reload_rejects_wholly_unreachable_dates_but_allows_a_reachable_current_gap() {
    let _cache = zarr_cache_lock();
    let (dir, path) = zarr_store_over_time("reload-dates");
    let mut s = new_session(Project::default());
    let id = s.run("layer.addZarr", &json!({"path": path, "variable": "t", "time": true})).unwrap()["layer"].as_u64().unwrap() as u32;
    s.run("time.set", &json!({"dates": ["2002-01-01", "2002-02-01", "2002-03-01"], "date": "2002-01-01"})).unwrap();
    let before = serde_json::to_value(s.map().layer(id).unwrap()).unwrap();
    let slider = s.map().time.clone();
    let depth = s.undo_depth();
    let error = s.run("layer.reloadData", &json!({"layer": id})).unwrap_err();
    assert!(error.contains("adjust the time slider") && error.contains("retry"), "{error}");
    assert_eq!(s.map().time, slider);
    assert_eq!(s.undo_depth(), depth);
    assert_eq!(serde_json::to_value(s.map().layer(id).unwrap()).unwrap(), before);
    s.run("time.set", &json!({"dates": ["2000-01-01", "2001-01-01", "2001-02-01", "2001-03-01"], "date": "2000-01-01"})).unwrap();
    let slider = s.map().time.clone();
    s.run("layer.reloadData", &json!({"layer": id})).unwrap();
    assert_eq!(s.map().time, slider);
    assert!(s.map().layer(id).unwrap().raster.as_ref().unwrap().data.is_none());
    s.run("time.goTo", &json!({"step": 1})).unwrap();
    assert_eq!(s.map().layer(id).unwrap().raster.as_ref().unwrap().preview_ok("test fixture").unwrap().value(0, 0, 0), Some(8.0));
    // A bounding range alone is insufficient: monthly windows can leave calendar gaps.
    let (gap_dir, gap_path) = zarr_store_at("reload-calendar-dates", &[86, 87, 88]);
    let mut s = new_session(Project::default());
    let id = s.run("layer.addZarr", &json!({"path": gap_path, "variable": "t", "time": true})).unwrap()["layer"].as_u64().unwrap() as u32;
    s.run("time.set", &json!({"dates": [], "start": "2001-01-31", "end": "2001-03-31", "unit": "month", "interval": 1, "before": 0, "after": 1, "cumulative": false})).unwrap();
    let slider = s.map().time.clone();
    let error = s.run("layer.reloadData", &json!({"layer": id})).unwrap_err();
    assert!(error.contains("outside every time slider window"), "{error}");
    assert_eq!(s.map().time, slider);
    std::fs::remove_dir_all(gap_dir).unwrap();
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn zarr_reload_preserves_selected_dates_when_earlier_steps_are_inserted_and_refuses_changed_periods() {
    let _cache = zarr_cache_lock();
    let tag = "reload-selected-period";
    let (dir, path) = zarr_store_over_time(tag);
    let mut s = new_session(Project::default());
    let id = s
        .run("layer.addZarr", &json!({"path": path, "variable": "t", "time": true, "start": "2001-02-01", "end": "2001-03-02"}))
        .unwrap()["layer"]
        .as_u64()
        .unwrap() as u32;
    let prior = s.map().layer(id).unwrap().raster.as_ref().unwrap().time_zarr.clone().unwrap();
    assert_eq!(prior.offset, 1);
    assert_eq!(prior.dates.len(), 2);
    assert_eq!(s.map().layer(id).unwrap().raster.as_ref().unwrap().preview_ok("test fixture").unwrap().value(0, 0, 0), Some(108.0));
    zarr_store_at(tag, &[-31, 0, 31, 59]);
    let slider = s.map().time.clone();
    s.run("layer.reloadData", &json!({"layer": id})).unwrap();
    let raster = s.map().layer(id).unwrap().raster.as_ref().unwrap();
    assert_eq!(raster.time_zarr.as_ref().unwrap().offset, 2);
    assert_eq!(raster.time_zarr.as_ref().unwrap().dates, prior.dates);
    assert_eq!(raster.preview_ok("test fixture").unwrap().value(0, 0, 0), Some(208.0), "February moved to the third chunk");
    assert_eq!(s.map().time, slider);
    s.run("time.goTo", &json!({"step": 1})).unwrap();
    assert_eq!(s.map().layer(id).unwrap().raster.as_ref().unwrap().preview_ok("test fixture").unwrap().value(0, 0, 0), Some(308.0));
    for days in [&[-31, 0, 32, 59][..], &[-31, 0, 31, 60][..], &[-31, 0, 31, 45, 59][..], &[-31, 0, 31][..]] {
        zarr_store_at(tag, days);
        let before = serde_json::to_value(s.map().layer(id).unwrap()).unwrap();
        let raster = s.map().layer(id).unwrap().raster.as_ref().unwrap();
        let pixels = raster.preview_ok("test fixture").cloned().unwrap();
        let selected = raster.time_zarr.clone();
        let slider = s.map().time.clone();
        let depth = s.undo_depth();
        let error = s.run("layer.reloadData", &json!({"layer": id})).unwrap_err();
        assert!(error.contains("no longer contains the selected time period unchanged"), "{days:?}: {error}");
        assert_eq!(serde_json::to_value(s.map().layer(id).unwrap()).unwrap(), before);
        let raster = s.map().layer(id).unwrap().raster.as_ref().unwrap();
        assert_eq!(raster.time_zarr, selected);
        assert!(std::sync::Arc::ptr_eq(&pixels, raster.preview_ok("test fixture").unwrap()));
        assert_eq!(s.map().time, slider);
        assert_eq!(s.undo_depth(), depth);
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// A reload installs a new opening of the store: a layer asking for a step another read of the
/// old opening still holds must read the rewritten chunks, not join that read.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_zarr_step_requested_after_reload_does_not_join_a_pending_read_of_the_old_store() {
    use rustgis_engine::render::rustgis_tiles::cache;
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    };
    let _cache = zarr_cache_lock();
    let (dir, path) = zarr_store_over_time("reload-shared-read");
    let mut s = new_session(Project::default());
    s.zarr_off_frame = true;
    let id = s.run("layer.addZarr", &json!({"path": path, "variable": "t", "time": true})).unwrap()["layer"].as_u64().unwrap() as u32;
    let first = |s: &Session| s.map().layer(id).unwrap().raster.as_ref().unwrap().preview_ok("test fixture").unwrap().value(0, 0, 0);
    assert_eq!(first(&s), Some(8.0));
    let caller = std::thread::current().id();
    let checks = AtomicUsize::new(0);
    let (started, entered) = mpsc::sync_channel(1);
    let (release, released) = mpsc::sync_channel(1);
    let released = Mutex::new(released);
    let still: cache::Still = Arc::new(move || {
        // The second check is after the old pixels were read, before they are published.
        if std::thread::current().id() != caller && checks.fetch_add(1, Ordering::SeqCst) == 1 {
            let _ = started.send(());
            return released.lock().unwrap().recv_timeout(std::time::Duration::from_secs(10)).is_ok();
        }
        true
    });
    cache::with_still(still.clone(), || s.run("time.goTo", &json!({"step": 1}))).unwrap();
    entered.recv_timeout(std::time::Duration::from_secs(10)).expect("the old read holds its pixels before completion");
    assert!(s.zarr_waiting());
    // The slider returns to the step shown, so only the held worker still owns the old read.
    s.run("time.goTo", &json!({"step": 0})).unwrap();
    assert!(!s.zarr_waiting());
    for step in 0..3 {
        std::fs::write(
            std::path::Path::new(&path).join(format!("t/{step}.0.0")),
            std::iter::repeat_n(500.0f32 + step as f32, 12).flat_map(|v| v.to_le_bytes()).collect::<Vec<_>>(),
        )
        .unwrap();
    }
    s.run("layer.reloadData", &json!({"layer": id})).unwrap();
    assert_eq!(first(&s), Some(500.0));
    // The same step, store, selection and lifetime as the held read: only the reload separates them.
    cache::with_still(still, || s.run("time.goTo", &json!({"step": 1}))).unwrap();
    release.send(()).unwrap();
    let end = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while s.zarr_waiting() {
        assert!(std::time::Instant::now() < end, "the step never landed");
        s.follow_time_landed();
        std::thread::sleep(std::time::Duration::from_millis(2)); // test-wait: legacy polling for the new Zarr step
    }
    assert_eq!(first(&s), Some(501.0), "the layer shows the rewritten chunks, not the pre-reload step");
    std::fs::remove_dir_all(dir).unwrap();
}

/// A window of a sharded Zarr variable by web address (#1720) reads only what it needs: the
/// shard's index by its last bytes, then only the shard's chunks the window touches, by range, and
/// the window's coordinates; no other shard, and no shard whole. A folder's window is the same,
/// a box placed by the coordinates gives the same cells, and a box past the grid is said.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_zarr_window_reads_only_its_chunks_by_range() {
    // `v` (time 2, lat 8, lon 12; int16, `t·1000 + row·100 + col`) in shards of 1 × 4 × 6 holding
    // chunks of 1 × 2 × 3, the index at the end with a checksum; latitudes 8.5 down by 1,
    // longitudes 0.5 up by 1, both stored plain.
    let coord = |n: u64, units: &str| {
        json!({"zarr_format": 3, "node_type": "array", "shape": [n], "data_type": "float64", "attributes": {"units": units},
            "chunk_grid": {"name": "regular", "configuration": {"chunk_shape": [n]}}, "codecs": [{"name": "bytes"}], "fill_value": 0})
    };
    let v = json!({"zarr_format": 3, "node_type": "array", "shape": [2, 8, 12], "data_type": "int16",
        "chunk_grid": {"name": "regular", "configuration": {"chunk_shape": [1, 4, 6]}},
        "codecs": [{"name": "sharding_indexed", "configuration": {"chunk_shape": [1, 2, 3], "codecs": [{"name": "bytes"}],
            "index_codecs": [{"name": "bytes"}, {"name": "crc32c"}], "index_location": "end"}}],
        "fill_value": -1, "dimension_names": ["time", "lat", "lon"]});
    let root = json!({"zarr_format": 3, "node_type": "group", "consolidated_metadata": {"kind": "inline", "metadata": {
        "v": v, "lat": coord(8, "degrees_north"), "lon": coord(12, "degrees_east")}}});
    let f64s = |v: Vec<f64>| v.iter().flat_map(|x| x.to_le_bytes()).collect::<Vec<u8>>();
    let mut files = vec![
        ("zarr.json".to_string(), root.to_string().into_bytes()),
        ("lat/c/0".to_string(), f64s((0..8).map(|i| 8.5 - i as f64).collect())),
        ("lon/c/0".to_string(), f64s((0..12).map(|i| 0.5 + i as f64).collect())),
    ];
    for (t, sy, sx) in (0..2u64).flat_map(|t| (0..2u64).flat_map(move |sy| (0..2u64).map(move |sx| (t, sy, sx)))) {
        let (mut body, mut index) = (Vec::new(), Vec::new());
        for (iy, ix) in [(0u64, 0u64), (0, 1), (1, 0), (1, 1)] {
            index.extend([body.len() as u64, 12]);
            for r in 0..2 {
                for c in 0..3 {
                    body.extend(((t * 1000 + (sy * 4 + iy * 2 + r) * 100 + sx * 6 + ix * 3 + c) as i16).to_le_bytes());
                }
            }
        }
        body.extend(index.iter().flat_map(|v| v.to_le_bytes()));
        body.extend([0u8; 4]);
        files.push((format!("v/c/{t}/{sy}/{sx}"), body));
    }
    // Removed however the test ends.
    struct Gone(std::path::PathBuf);
    impl Drop for Gone {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let dir = std::env::temp_dir().join(format!("rustgis-zarr-window-engine-{}", std::process::id()));
    let _gone = Gone(dir.clone());
    for (k, b) in &files {
        let path = dir.join("s.zarr").join(k);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, b).unwrap();
    }
    let (base, log) = serve_ranged_files(files.iter().map(|(k, b)| (format!("/s.zarr/{k}"), b.clone())).collect());
    let url = format!("{base}/s.zarr");
    let pixels = |s: &Session, r: &Value| {
        let id = r["layer"].as_u64().unwrap() as u32;
        let data = s.map().layer(id).unwrap().raster.as_ref().unwrap().preview_ok("test fixture").cloned().unwrap();
        (data.width, data.height, data.bands[0].data.clone(), data.transform)
    };
    let mut s = new_session(Project::default());
    let r = s.run("layer.addZarr", &json!({"url": url, "variable": "v", "index": {"time": 1}, "cells": [2, 1, 5, 4]})).unwrap();
    let (w, h, data, transform) = pixels(&s, &r);
    assert_eq!((w, h), (3, 3));
    assert_eq!(data, (1..4).flat_map(|r| (2..5).map(move |c| (1000 + r * 100 + c) as f32)).collect::<Vec<_>>());
    assert_eq!((transform.origin_x, transform.origin_y), (2.0, 8.0));
    let asked: Vec<(String, String)> = log.lock().unwrap().clone();
    let of = |key: &str| asked.iter().filter(|(p, _)| p == &format!("/s.zarr/{key}")).map(|(_, r)| r.as_str()).collect::<Vec<_>>();
    // The index (4 chunks × 16 bytes and a checksum), then the four chunks, 12 bytes each.
    let mut shard = of("v/c/1/0/0");
    shard.sort();
    assert_eq!(shard, ["-68", "0-11", "12-23", "24-35", "36-47"], "{asked:?}");
    assert_eq!(of("lat/c/0"), ["8-31"]);
    assert_eq!(of("lon/c/0"), ["16-39"]);
    assert!(asked.iter().all(|(p, _)| !p.starts_with("/s.zarr/v/") || p == "/s.zarr/v/c/1/0/0"), "{asked:?}");
    // A window inside one of the shard's chunks (rows 2–3, columns 3–4: its last chunk) asks for
    // the index and that chunk's 12 bytes only.
    log.lock().unwrap().clear();
    let r = s.run("layer.addZarr", &json!({"url": url, "variable": "v", "index": {"time": 1}, "cells": [3, 2, 5, 4]})).unwrap();
    assert_eq!(pixels(&s, &r).2, (2..4).flat_map(|r| (3..5).map(move |c| (1000 + r * 100 + c) as f32)).collect::<Vec<_>>());
    let one: Vec<(String, String)> = log.lock().unwrap().clone();
    let v: Vec<&(String, String)> = one.iter().filter(|(p, _)| p.starts_with("/s.zarr/v/")).collect();
    assert!(v.iter().all(|(p, _)| p == "/s.zarr/v/c/1/0/0"), "{one:?}");
    let mut ranges: Vec<&str> = v.iter().map(|(_, r)| r.as_str()).collect();
    ranges.sort();
    assert_eq!(ranges, ["-68", "36-47"], "{one:?}");
    // From a folder: the same cells, kept in the project as a GeoTIFF (an older RustGIS would read
    // the folder again by the label, whole), with the folder kept as where its store is.
    let r =
        s.run("layer.addZarr", &json!({"path": dir.join("s.zarr"), "variable": "v", "index": {"time": 1}, "cells": [2, 1, 5, 4]})).unwrap();
    assert_eq!(pixels(&s, &r).2, data);
    let layer = s.map().layer(r["layer"].as_u64().unwrap() as u32).unwrap().raster.as_ref().unwrap();
    assert!(
        layer.embedded.is_some()
            && layer.path.as_deref().is_some_and(|p| p.ends_with("s.zarr"))
            && layer.subdataset.as_deref() == Some("v[time=1,cells=2:1:5:4]"),
        "{:?} {:?}",
        layer.path,
        layer.subdataset
    );
    // A box in degrees gives the same cells; one reaching past the grid is read within it, and said.
    let mark = s.notice_mark();
    let r = s.run("layer.addZarr", &json!({"url": url, "variable": "v", "index": {"time": 1}, "bbox": [2.2, 5.2, 4.8, 7.8]})).unwrap();
    assert!(s.notices_since(mark).iter().all(|n| !n.text.contains("bbox")), "{:?}", s.notices_since(mark));
    assert_eq!(pixels(&s, &r).2, data);
    // A window isn't summarised over time: that would read the whole variable.
    let e = s.run("zarr.reduce", &json!({"layer": r["layer"], "stat": "mean"})).unwrap_err();
    assert!(e.contains("is a window of its variable: add the variable without a window"), "{e}");
    // A box within one cell is read as two along that axis, and said.
    let mark = s.notice_mark();
    s.run("layer.addZarr", &json!({"url": url, "variable": "v", "index": {"time": 1}, "bbox": [2.2, 5.2, 2.4, 7.8]})).unwrap();
    assert!(
        s.notices_since(mark).iter().any(|n| n.text.contains("within one cell along an axis") && n.text.contains("columns 2–3 and rows")),
        "{:?}",
        s.notices_since(mark)
    );
    let info = s.run("raster.zarrInfo", &json!({"url": url, "bbox": [2.2, 5.2, 4.8, 7.8]})).unwrap();
    assert_eq!(info["window"]["cells"], json!([2, 1, 5, 4]));
    // Cells aren't placed (nor checked) here: they are refused, not echoed back.
    let e = s.run("raster.zarrInfo", &json!({"url": url, "cells": [0, 0, 999_999, 999_999]})).unwrap_err();
    assert!(e.contains("raster.zarrInfo takes a bbox"), "{e}");
    assert_eq!(info["variables"][0]["innerChunks"], json!([1, 2, 3]));
    let mark = s.notice_mark();
    s.run("layer.addZarr", &json!({"url": url, "variable": "v", "bbox": [-20.0, 5.2, 4.8, 7.8]})).unwrap();
    assert!(
        s.notices_since(mark).iter().any(|n| n.text.contains("the bbox reaches past the grid: only columns 0–4 and rows")),
        "{:?}",
        s.notices_since(mark)
    );
    // Refused: cells and bbox together, cells that aren't whole, a window outside.
    for bad in [
        json!({"url": url, "variable": "v", "cells": [2, 1, 5, 4], "bbox": [2, 4, 4, 6]}),
        json!({"url": url, "variable": "v", "cells": [2, 1, 5.5, 4]}),
        json!({"url": url, "variable": "v", "cells": [2, 1, 50, 4]}),
        json!({"url": url, "variable": "v", "bbox": [100, 4, 110, 6]}),
    ] {
        assert!(s.run("layer.addZarr", &bad).is_err(), "{bad}");
    }
}

/// A point's series of a sharded Zarr variable (#1720: `aef-mosaic`'s shards are 686 MB) reads
/// each step's shard index, then the 12 bytes of the chunk holding the cell, by range; never a
/// shard whole. A folder gives the same values.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_zarr_series_of_a_sharded_variable_reads_only_the_cells_chunks() {
    // `v` (time 2, lat 4, lon 6; int16, `t·1000 + row·100 + col`) in shards of 1 × 4 × 6 holding
    // chunks of 1 × 2 × 3, the index at the end; latitudes 3.5 down by 1, longitudes 0.5 up by 1.
    let coord = |n: u64, attrs: Value| {
        json!({"zarr_format": 3, "node_type": "array", "shape": [n], "data_type": "float64", "attributes": attrs,
            "chunk_grid": {"name": "regular", "configuration": {"chunk_shape": [n]}}, "codecs": [{"name": "bytes"}], "fill_value": 0})
    };
    let v = json!({"zarr_format": 3, "node_type": "array", "shape": [2, 4, 6], "data_type": "int16",
        "chunk_grid": {"name": "regular", "configuration": {"chunk_shape": [1, 4, 6]}},
        "codecs": [{"name": "sharding_indexed", "configuration": {"chunk_shape": [1, 2, 3], "codecs": [{"name": "bytes"}],
            "index_codecs": [{"name": "bytes"}, {"name": "crc32c"}], "index_location": "end"}}],
        "fill_value": -1, "dimension_names": ["time", "lat", "lon"]});
    let root = json!({"zarr_format": 3, "node_type": "group", "consolidated_metadata": {"kind": "inline", "metadata": {
        "v": v, "lat": coord(4, json!({"units": "degrees_north"})), "lon": coord(6, json!({"units": "degrees_east"})),
        "time": coord(2, json!({"units": "days since 2000-01-01"}))}}});
    let f64s = |v: Vec<f64>| v.iter().flat_map(|x| x.to_le_bytes()).collect::<Vec<u8>>();
    let mut files = vec![
        ("zarr.json".to_string(), root.to_string().into_bytes()),
        ("lat/c/0".to_string(), f64s((0..4).map(|i| 3.5 - i as f64).collect())),
        ("lon/c/0".to_string(), f64s((0..6).map(|i| 0.5 + i as f64).collect())),
        ("time/c/0".to_string(), f64s(vec![0.0, 366.0])),
    ];
    for t in 0..2u64 {
        let (mut body, mut index) = (Vec::new(), Vec::new());
        for (iy, ix) in [(0u64, 0u64), (0, 1), (1, 0), (1, 1)] {
            index.extend([body.len() as u64, 12]);
            for (r, c) in (0..2).flat_map(|r| (0..3).map(move |c| (r, c))) {
                body.extend(((t * 1000 + (iy * 2 + r) * 100 + ix * 3 + c) as i16).to_le_bytes());
            }
        }
        body.extend(index.iter().flat_map(|v| v.to_le_bytes()));
        body.extend([0u8; 4]);
        files.push((format!("v/c/{t}/0/0"), body));
    }
    let dir = std::env::temp_dir().join(format!("rustgis-zarr-shard-series-engine-{}", std::process::id()));
    for (k, b) in &files {
        let path = dir.join("s.zarr").join(k);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, b).unwrap();
    }
    let (base, log) = serve_ranged_files(files.iter().map(|(k, b)| (format!("/s.zarr/{k}"), b.clone())).collect());
    let mut s = new_session(Project::default());
    // At 4.2°E 1.2°N: row 2, column 4, the shard's last chunk (bytes 36–47).
    let r = s.run("zarr.series", &json!({"url": format!("{base}/s.zarr"), "variable": "v", "lon": 4.2, "lat": 1.2})).unwrap();
    assert_eq!(r["values"], json!([204.0, 1204.0]));
    let asked: Vec<(String, String)> = log.lock().unwrap().clone();
    for t in 0..2 {
        let mut ranges: Vec<&str> = asked.iter().filter(|(p, _)| *p == format!("/s.zarr/v/c/{t}/0/0")).map(|(_, r)| r.as_str()).collect();
        ranges.sort();
        assert_eq!(ranges, ["-68", "36-47"], "{asked:?}");
    }
    let from_dir = s.run("zarr.series", &json!({"path": dir.join("s.zarr"), "variable": "v", "lon": 4.2, "lat": 1.2}));
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(from_dir.unwrap()["values"], json!([204.0, 1204.0]));
}

/// A window of a sharded Zarr variable follows the time slider (#1720: `aef-mosaic` is too large
/// to read whole): each step reads its shard's index and then only the window's chunk, by range;
/// the project keeps the window with the store, and a folder gives the same cells.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_zarr_window_follows_the_time_slider() {
    let _cache = zarr_cache_lock();
    // `v` (time 2, lat 4, lon 6; int16, `t·1000 + row·100 + col`) in shards of 1 × 4 × 6 holding
    // chunks of 1 × 2 × 3, the index at the end; latitudes 3.5 down by 1, longitudes 0.5 up by 1.
    let coord = |n: u64, attrs: Value| {
        json!({"zarr_format": 3, "node_type": "array", "shape": [n], "data_type": "float64", "attributes": attrs,
            "chunk_grid": {"name": "regular", "configuration": {"chunk_shape": [n]}}, "codecs": [{"name": "bytes"}], "fill_value": 0})
    };
    let v = json!({"zarr_format": 3, "node_type": "array", "shape": [2, 4, 6], "data_type": "int16",
        "chunk_grid": {"name": "regular", "configuration": {"chunk_shape": [1, 4, 6]}},
        "codecs": [{"name": "sharding_indexed", "configuration": {"chunk_shape": [1, 2, 3], "codecs": [{"name": "bytes"}],
            "index_codecs": [{"name": "bytes"}, {"name": "crc32c"}], "index_location": "end"}}],
        "fill_value": -1, "dimension_names": ["time", "lat", "lon"]});
    let root = json!({"zarr_format": 3, "node_type": "group", "consolidated_metadata": {"kind": "inline", "metadata": {
        "v": v, "lat": coord(4, json!({"units": "degrees_north"})), "lon": coord(6, json!({"units": "degrees_east"})),
        "time": coord(2, json!({"units": "days since 2000-01-01"}))}}});
    let f64s = |v: Vec<f64>| v.iter().flat_map(|x| x.to_le_bytes()).collect::<Vec<u8>>();
    let mut files = vec![
        ("zarr.json".to_string(), root.to_string().into_bytes()),
        ("lat/c/0".to_string(), f64s((0..4).map(|i| 3.5 - i as f64).collect())),
        ("lon/c/0".to_string(), f64s((0..6).map(|i| 0.5 + i as f64).collect())),
        ("time/c/0".to_string(), f64s(vec![0.0, 366.0])),
    ];
    for t in 0..2u64 {
        let (mut body, mut index) = (Vec::new(), Vec::new());
        for (iy, ix) in [(0u64, 0u64), (0, 1), (1, 0), (1, 1)] {
            index.extend([body.len() as u64, 12]);
            for (r, c) in (0..2).flat_map(|r| (0..3).map(move |c| (r, c))) {
                body.extend(((t * 1000 + (iy * 2 + r) * 100 + ix * 3 + c) as i16).to_le_bytes());
            }
        }
        body.extend(index.iter().flat_map(|v| v.to_le_bytes()));
        body.extend([0u8; 4]);
        files.push((format!("v/c/{t}/0/0"), body));
    }
    let dir = std::env::temp_dir().join(format!("rustgis-zarr-window-time-{}", std::process::id()));
    for (k, b) in &files {
        let path = dir.join("s.zarr").join(k);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, b).unwrap();
    }
    let (base, log) = serve_ranged_files(files.iter().map(|(k, b)| (format!("/s.zarr/{k}"), b.clone())).collect());
    let url = format!("{base}/s.zarr");
    let mut s = new_session(Project::default());
    // 3°E–6°E, 0°–2°N: columns 3–6 and rows 2–4, the shard's last chunk (bytes 36–47).
    let id = s.run("layer.addZarr", &json!({"url": url, "variable": "v", "time": true, "bbox": [3.0, 0.0, 6.0, 2.0]})).unwrap()["layer"]
        .as_u64()
        .unwrap() as u32;
    let cells = |s: &Session| {
        let d = s.map().layer(id).and_then(|l| l.raster.as_ref()).and_then(|r| r.preview_ok("test fixture").cloned()).unwrap();
        (d.width, d.height, d.bands[0].data.clone())
    };
    let step = |t: f32| (2..4).flat_map(|r| (3..6).map(move |c| t * 1000.0 + (r * 100 + c) as f32)).collect::<Vec<f32>>();
    assert_eq!(cells(&s), (3, 2, step(0.0)));
    s.run("time.goTo", &json!({"step": 1})).unwrap();
    assert_eq!(cells(&s), (3, 2, step(1.0)));
    let zt = s.map().layer(id).unwrap().raster.as_ref().unwrap().time_zarr.clone().unwrap();
    assert_eq!(zt.window, Some([3, 2, 6, 4]));
    // Each step: its shard's index, then the window's chunk; never a shard whole.
    let asked: Vec<(String, String)> = log.lock().unwrap().clone();
    for t in 0..2 {
        let mut ranges: Vec<&str> = asked.iter().filter(|(p, _)| *p == format!("/s.zarr/v/c/{t}/0/0")).map(|(_, r)| r.as_str()).collect();
        ranges.sort();
        ranges.dedup();
        assert_eq!(ranges, ["-68", "36-47"], "{asked:?}");
    }
    // Saved and opened again: the window is kept with the store, required by name, and read
    // again at the step.
    let text = serde_json::to_string(&s.project).unwrap();
    assert!(text.contains("\"window\":[3,2,6,4]") && !text.contains("\"embedded\""), "{text}");
    assert_eq!(serde_json::from_str::<Value>(&text).unwrap()["requires"], json!(["zarr-window"]));
    let mut t = new_session(Project::default());
    t.run("project.openText", &json!({"text": text})).unwrap();
    let again = t.map().layers.iter().find_map(|l| l.raster.as_ref()?.preview_ok("test fixture").cloned()).unwrap();
    assert_eq!((again.width, again.height, again.bands[0].data.clone()), (3, 2, step(1.0)));
    // A window edited by hand to one cell wide isn't widened to the whole map: the step is
    // refused, and said.
    let mut u = new_session(Project::default());
    let mark = u.notice_mark();
    let narrow = text.replace("\"window\":[3,2,6,4]", "\"window\":[3,2,4,4]");
    let opened = u.run("project.openText", &json!({"text": narrow}));
    let data = u.map().layers.iter().find_map(|l| l.raster.as_ref()?.preview_ok("test fixture").cloned());
    assert!(data.is_none_or(|d| (d.width, d.height) != (6, 4)), "the whole map was read");
    let said: Vec<String> = u.notices_since(mark).iter().map(|n| n.text.clone()).collect();
    assert!(opened.is_err() || said.iter().any(|n| n.contains("2 × 2")), "{opened:?} {said:?}");
    // A folder: the same cells, by cells.
    let mut f = new_session(Project::default());
    let r = f.run("layer.addZarr", &json!({"path": dir.join("s.zarr"), "variable": "v", "time": true, "cells": [3, 2, 6, 4]}));
    let got = r.as_ref().ok().and_then(|_| f.map().layers.iter().find_map(|l| l.raster.as_ref()?.preview_ok("test fixture").cloned()));
    let _ = std::fs::remove_dir_all(&dir);
    let got = got.unwrap_or_else(|| panic!("{r:?}"));
    assert_eq!((got.width, got.height, got.bands[0].data.clone()), (3, 2, step(0.0)));
    // A window outside the grid, or under 2 × 2 cells, is refused before the slider is touched,
    // as a still window is, not read as the whole map.
    let mut g = new_session(Project::default());
    for cells in [json!([3, 2, 60, 4]), json!([3, 2, 4, 4]), json!([3, 3, 6, 4]), json!([100, 0, 101, 2])] {
        let e = g.run("layer.addZarr", &json!({"url": url, "variable": "v", "time": true, "cells": cells})).unwrap_err();
        assert!(e.contains("2 × 2"), "{cells}: {e}");
        assert!(g.map().time.is_none() && g.map().layers.is_empty(), "{cells}");
    }
}

/// What reading a Zarr series says (here, the grid taken as WGS 84) is said though the read then
/// fails (the point outside the grid), by the script's `zarr.series` and by the pane's
/// `SeriesRun::run` alike, as it was before the read moved off the window (#2282).
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_zarr_series_says_its_notes_though_the_read_fails() {
    let (dir, path) = zarr_store_over_time("notes-on-error");
    let outside = json!({"path": path, "variable": "t", "lon": 100.0, "lat": 80.0});
    let mut s = new_session(Project::default());
    let mark = s.notice_mark();
    let err = s.run("zarr.series", &outside);
    let said: Vec<String> = s.notices_since(mark).iter().map(|n| n.text.clone()).collect();
    assert!(err.as_ref().is_err_and(|e| e.contains("outside")), "{err:?}");
    assert!(said.iter().any(|n| n.contains("WGS 84")), "the grid note is said: {said:?}");
    // The assumption is a loss with its code, said as one by the script's command.
    let coded: Vec<_> = s.notices_since(mark).iter().filter(|n| n.text.contains("WGS 84")).map(|n| n.loss()).collect();
    assert_eq!(coded, [Some(rustgis_data::loss::LossCode::AssumedCrs)]);
    let (read, notes) =
        rustgis_engine::cmd::zarr::series_start(&s, &outside).unwrap().run(&rustgis_analysis::control::Control::stoppable());
    let _ = std::fs::remove_dir_all(dir);
    assert!(read.as_ref().is_err_and(|e| e.contains("outside")), "{read:?}");
    assert!(notes.iter().any(|n| n.contains("WGS 84")), "the pane gets the note too: {notes:?}");
    // The pane gets the code with the text, and says it as a loss.
    assert!(notes.iter().all(|n| n.loss == Some(rustgis_data::loss::LossCode::AssumedCrs)), "{notes:?}");
    let mark = s.notice_mark();
    for n in notes {
        s.say_warning(n);
    }
    assert_eq!(s.notices_since(mark).iter().map(|n| n.loss()).collect::<Vec<_>>(), [Some(rustgis_data::loss::LossCode::AssumedCrs)]);
    // A plain note stays a warning with no code.
    s.say_warning(rustgis_data::loss::Note::plain("just so"));
    let last = s.notices_since(mark).last().cloned().unwrap();
    assert!(last.loss().is_none() && last.text == "just so", "{last:?}");
}

/// A point's series read off the window (opengeos/RustGIS#2282): `SeriesRun::run` gives what
/// `zarr.series` answers a script, counts the steps read, and Cancel stops it between batches of
/// requests. A batch already sent finishes, no batch after it is asked, and a cancelled read
/// gives no series. 130 steps a chunk each: batches of 64, 64 and 2.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_zarr_series_read_off_the_window_stops_between_batches() {
    use rustgis_analysis::control::Control;
    let days: Vec<i32> = (0..130).collect();
    let (dir, path) = zarr_store_at("series-cancel", &days);
    let store = std::path::Path::new(&path);
    let mut files: Vec<(String, Vec<u8>)> = [".zmetadata", ".zgroup", "lat/0", "lon/0", "time/0"]
        .iter()
        .map(|k| (format!("/air.zarr/{k}"), std::fs::read(store.join(k)).unwrap()))
        .collect();
    files.extend((0..130).map(|t| (format!("/air.zarr/t/{t}.0.0"), std::fs::read(store.join(format!("t/{t}.0.0"))).unwrap())));
    let _ = std::fs::remove_dir_all(&dir);
    // A server of its own each run, so no chunk comes from the download cache.
    let serve = || {
        let (base, log) = serve_ranged_files(files.clone());
        (json!({"url": format!("{base}/air.zarr"), "variable": "t", "lon": 1.0, "lat": 30.0}), log)
    };
    let chunks = |log: &std::sync::Arc<std::sync::Mutex<Vec<(String, String)>>>| {
        log.lock().unwrap().iter().filter(|(p, _)| p.starts_with("/air.zarr/t/")).count()
    };
    let s = new_session(Project::default());
    // The same answer as the script's, and every step counted as read.
    let (p, _log) = serve();
    let mut script = new_session(Project::default());
    let answer = script.run("zarr.series", &p).unwrap();
    let (p, _log) = serve();
    let control = Control::stoppable();
    let (series, notes) = rustgis_engine::cmd::zarr::series_start(&s, &p).unwrap().run(&control);
    let series = series.unwrap();
    assert_eq!(series["values"], answer["values"]);
    assert_eq!(series["dates"], answer["dates"]);
    assert_eq!(series["values"][129], json!(12908.0));
    // What reading it said, for the app to say as the command does: the grid taken as WGS 84.
    assert!(notes.iter().any(|n| n.contains("WGS 84") && n.loss == Some(rustgis_data::loss::LossCode::AssumedCrs)), "{notes:?}");
    assert_eq!(control.progress(), Some((130, 130)));
    // Its looks at Cancel, counted on a whole run.
    let (p, _log) = serve();
    let counting = Control::cancelled_at_look(u64::MAX);
    rustgis_engine::cmd::zarr::series_start(&s, &p).unwrap().run(&counting).0.unwrap();
    let looks = counting.looked();
    assert!(looks >= 4, "a look before each batch: {looks}");
    let mut seen = Vec::new();
    for n in 1..=looks {
        let (p, log) = serve();
        let control = Control::cancelled_at_look(n);
        let (got, _) = rustgis_engine::cmd::zarr::series_start(&s, &p).unwrap().run(&control);
        assert!(got.as_ref().is_err_and(|e| e.contains("cancelled")), "look {n}: {got:?}");
        let asked = chunks(&log);
        // Whole batches only: the one under way when Cancel came finished, none after it.
        assert!(asked % 64 == 0 || asked == 130, "look {n}: {asked} chunks asked");
        assert!(n == looks || asked < 130, "look {n} stopped nothing: {asked} chunks asked");
        seen.push(asked);
    }
    assert!(seen.contains(&64) && seen.contains(&128), "a cancel after each batch: {seen:?}");
}

/// A web store whose group places its grid by `spatial:transform` and `proj:code`, as the AlphaEarth
/// mosaic (#1720), with axes longer than `MAX_COORDS` and no coordinate arrays: a box is placed by
/// arithmetic and reads only the chunks it touches.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_zarr_box_on_a_spatial_transform_reads_no_coordinates() {
    // `v` (time 1, y 5,000,000, x 5,000,000; int16, `row·100 + col`) in chunks of 1 × 2 × 3, of
    // which only the first two are stored; 1 m cells in UTM 23S from (0, 8).
    let n = 5_000_000u64;
    let v = json!({"zarr_format": 3, "node_type": "array", "shape": [1, n, n], "data_type": "int16",
        "chunk_grid": {"name": "regular", "configuration": {"chunk_shape": [1, 2, 3]}}, "codecs": [{"name": "bytes"}],
        "fill_value": -1, "dimension_names": ["time", "y", "x"]});
    let root = json!({"zarr_format": 3, "node_type": "group", "attributes": {"proj:code": "EPSG:32723",
        "spatial:transform": [1.0, 0.0, 0.0, 0.0, -1.0, 8.0], "spatial:shape": [n, n]}, "consolidated_metadata": {"kind": "inline", "metadata": {"v": v}}});
    let chunk =
        |gx: u64| (0..2u64).flat_map(|r| (0..3u64).map(move |c| (r * 100 + gx * 3 + c) as i16)).flat_map(i16::to_le_bytes).collect();
    let files = vec![
        ("/s.zarr/zarr.json".to_string(), root.to_string().into_bytes()),
        ("/s.zarr/v/c/0/0/0".to_string(), chunk(0)),
        ("/s.zarr/v/c/0/0/1".to_string(), chunk(1)),
    ];
    let (base, log) = serve_ranged_files(files);
    let url = format!("{base}/s.zarr");
    let mut s = new_session(Project::default());
    let info = s.run("raster.zarrInfo", &json!({"url": url, "variable": "v", "bbox": [0.5, 6.5, 4.5, 7.5]})).unwrap();
    assert_eq!(info["window"]["cells"], json!([0, 0, 5, 2]));
    let r = s.run("layer.addZarr", &json!({"url": url, "variable": "v", "index": {"time": 0}, "bbox": [0.5, 6.5, 4.5, 7.5]})).unwrap();
    let id = r["layer"].as_u64().unwrap() as u32;
    let data = s.map().layer(id).unwrap().raster.as_ref().unwrap().preview_ok("test fixture").cloned().unwrap();
    assert_eq!((data.width, data.height, data.crs), (5, 2, rustgis_data::raster::Crs::Epsg(32723)));
    assert_eq!((data.transform.origin_x, data.transform.origin_y, data.transform.pixel_width), (0.0, 8.0, 1.0));
    assert_eq!(data.bands[0].data, (0..2).flat_map(|r| (0..5).map(move |c| (r * 100 + c) as f32)).collect::<Vec<_>>());
    let asked: Vec<String> = log.lock().unwrap().iter().map(|(p, _)| p.clone()).collect();
    assert!(asked.iter().all(|p| !p.starts_with("/s.zarr/v/") || p == "/s.zarr/v/c/0/0/0" || p == "/s.zarr/v/c/0/0/1"), "{asked:?}");
    assert!(asked.iter().all(|p| !p.starts_with("/s.zarr/x") && !p.starts_with("/s.zarr/y")), "{asked:?}");
}

/// A web store whose root lists no arrays (no consolidated metadata), as the AlphaEarth mosaic
/// (#1720): its variable is found by name, and its `time` of whole years is a time axis, so the
/// series at a point is read by year.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_zarr_store_without_consolidated_metadata_is_read_by_its_variables_name() {
    // `emb` (time 3, y 4, x 6; int8, `10·step + row`) in one chunk per step, placed by the root's
    // transform: 0.5° cells from (-43°, -20°).
    let bytes = json!([{"name": "bytes", "configuration": {"endian": "little"}}]);
    let emb = json!({"zarr_format": 3, "node_type": "array", "shape": [3, 4, 6], "data_type": "int8",
        "chunk_grid": {"name": "regular", "configuration": {"chunk_shape": [1, 4, 6]}}, "codecs": bytes, "fill_value": -128,
        "dimension_names": ["time", "y", "x"]});
    let time = json!({"zarr_format": 3, "node_type": "array", "shape": [3], "data_type": "int32",
        "chunk_grid": {"name": "regular", "configuration": {"chunk_shape": [3]}}, "codecs": bytes, "fill_value": 0,
        "dimension_names": ["time"]});
    let root = json!({"zarr_format": 3, "node_type": "group", "attributes": {"proj:code": "EPSG:4326",
        "spatial:dimensions": ["y", "x"], "spatial:transform": [0.5, 0.0, -43.0, 0.0, -0.5, -20.0], "spatial:shape": [4, 6]}});
    let mut files = vec![
        ("/s.zarr/zarr.json".to_string(), root.to_string().into_bytes()),
        ("/s.zarr/emb/zarr.json".to_string(), emb.to_string().into_bytes()),
        ("/s.zarr/time/zarr.json".to_string(), time.to_string().into_bytes()),
        ("/s.zarr/time/c/0".to_string(), [2017i32, 2018, 2025].iter().flat_map(|y| y.to_le_bytes()).collect()),
    ];
    for t in 0..3u8 {
        files.push((format!("/s.zarr/emb/c/{t}/0/0"), (0..4u8).flat_map(|r| [10 * t + r; 6]).collect()));
    }
    let (base, log) = serve_ranged_files(files.clone());
    let url = format!("{base}/s.zarr");
    let mut s = new_session(Project::default());
    // With no variable, the store's arrays can't be listed, and that is said.
    let e = s.run("raster.zarrInfo", &json!({"url": url})).unwrap_err();
    assert!(e.contains("no consolidated metadata") && e.contains("\"variable\""), "{e}");
    let info = s.run("raster.zarrInfo", &json!({"url": url, "variable": "emb"})).unwrap();
    assert_eq!(info["variables"][0]["name"], "emb", "{info}");
    assert_eq!(info["variables"][0]["dims"][0]["labels"], json!(["2017", "2018", "2025"]), "{info}");
    // A variable that isn't there is said, not answered with an empty list.
    let e = s.run("raster.zarrInfo", &json!({"url": url, "variable": "emv"})).unwrap_err();
    assert!(e.contains("no array named emv"), "{e}");
    // At 42.2°W 20.8°S: row 1, so 10·step + 1 by year.
    let r = s.run("zarr.series", &json!({"url": url, "variable": "emb", "lon": -42.2, "lat": -20.8})).unwrap();
    assert_eq!(r["values"], json!([1.0, 11.0, 21.0]), "{r}");
    assert_eq!(r["dates"].as_array().map(Vec::len), Some(3), "{r}");
    assert!(r["labels"][0].as_str().is_some_and(|l| l.starts_with("2017-01-01")), "{r}");
    // The missing coordinates are asked for once in each of the three store reads (zarrInfo with
    // emb, with emv, then zarr.series).
    let asked: Vec<String> = log.lock().unwrap().iter().map(|(p, _)| p.clone()).collect();
    assert_eq!(asked.iter().filter(|p| p.as_str() == "/s.zarr/y/zarr.json").count(), 3, "one store read per command: {asked:?}");

    // A nested g/emb (50 + 10·step + row) read first doesn't stand in for the root's emb in the
    // run's store cache.
    let mut nested = files.clone();
    nested.push(("/s.zarr/g/emb/zarr.json".to_string(), emb.to_string().into_bytes()));
    for t in 0..3u8 {
        nested.push((format!("/s.zarr/g/emb/c/{t}/0/0"), (0..4u8).flat_map(|r| [50 + 10 * t + r; 6]).collect()));
    }
    let (base, _) = serve_ranged_files(nested);
    let at = |v: &str| json!({"url": format!("{base}/s.zarr"), "variable": v, "lon": -42.2, "lat": -20.8});
    assert_eq!(s.run("zarr.series", &at("g/emb")).unwrap()["values"], json!([51.0, 61.0, 71.0]));
    assert_eq!(s.run("zarr.series", &at("emb")).unwrap()["values"], json!([1.0, 11.0, 21.0]));

    // A host answering 403 for files that don't exist (S3 without listing): the missing
    // coordinates aren't taken for access denied, but a missing variable is.
    files.push(("/!403".to_string(), Vec::new()));
    let (base, _) = serve_ranged_files(files.clone());
    let url = format!("{base}/s.zarr");
    let info = s.run("raster.zarrInfo", &json!({"url": url, "variable": "emb"})).unwrap();
    assert_eq!(info["variables"][0]["dims"][0]["labels"], json!(["2017", "2018", "2025"]), "{info}");
    let e = s.run("raster.zarrInfo", &json!({"url": url, "variable": "nothing"})).unwrap_err();
    assert!(e.contains("access denied"), "{e}");
    // With no coordinate stored at all, every round after the variable's gets only 403s: the
    // variable is still read, with no labels.
    files.retain(|(p, _)| !p.starts_with("/s.zarr/time/"));
    let (base, _) = serve_ranged_files(files);
    let url = format!("{base}/s.zarr");
    let info = s.run("raster.zarrInfo", &json!({"url": url, "variable": "emb"})).unwrap();
    assert_eq!(info["variables"][0]["name"], "emb", "{info}");
    assert!(info["variables"][0]["dims"][0].get("labels").is_none(), "{info}");
}

/// Step `k`'s cells of [`zarr_store_at`]'s variable (`100 k + cell`), as its chunk file holds them.
#[cfg(not(target_arch = "wasm32"))]
fn f32s_of(base: i32) -> Vec<u8> {
    (0..12).flat_map(|i| ((base + i) as f32).to_le_bytes()).collect()
}

/// [`zarr_store_at`]'s store over three months with `attrs` added to `t`'s, and, when `projected`,
/// its map in UTM zone 17N's metres instead of degrees: 1 km apart, around 500 km E 4800 km N.
#[cfg(not(target_arch = "wasm32"))]
fn zarr_store_with(tag: &str, attrs: &Value, projected: bool) -> (std::path::PathBuf, String) {
    zarr_store_with_days(tag, attrs, projected, &[0, 31, 59])
}

/// [`zarr_store_with`] at `days` (as [`zarr_store_at`] takes them).
#[cfg(not(target_arch = "wasm32"))]
fn zarr_store_with_days(tag: &str, attrs: &Value, projected: bool, days: &[i32]) -> (std::path::PathBuf, String) {
    let (dir, path) = zarr_store_at(tag, days);
    let store = std::path::Path::new(&path);
    let mut meta: Value = serde_json::from_slice(&std::fs::read(store.join(".zmetadata")).unwrap()).unwrap();
    let m = meta["metadata"].as_object_mut().unwrap();
    for (k, v) in attrs.as_object().unwrap() {
        m["t/.zattrs"][k.as_str()] = v.clone();
    }
    if projected {
        let f32s = |v: &[f32]| v.iter().flat_map(|x| x.to_le_bytes()).collect::<Vec<u8>>();
        m["t/.zattrs"]["_ARRAY_DIMENSIONS"] = json!(["time", "y", "x"]);
        for (from, to) in [("lat", "y"), ("lon", "x")] {
            let arr = m.remove(&format!("{from}/.zarray")).unwrap();
            m.insert(format!("{to}/.zarray"), arr);
            m.remove(&format!("{from}/.zattrs"));
            m.insert(format!("{to}/.zattrs"), json!({"_ARRAY_DIMENSIONS": [to], "units": "m"}));
            std::fs::create_dir_all(store.join(to)).unwrap();
        }
        std::fs::write(store.join("y/0"), f32s(&[4_799_000.0, 4_800_000.0, 4_801_000.0])).unwrap();
        std::fs::write(store.join("x/0"), f32s(&[499_000.0, 500_000.0, 501_000.0, 502_000.0])).unwrap();
    }
    std::fs::write(store.join(".zmetadata"), meta.to_string()).unwrap();
    (dir, path)
}
