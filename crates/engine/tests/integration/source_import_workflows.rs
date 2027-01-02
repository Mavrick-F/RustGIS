use crate::common::gpkg_regression_fixture::write_mixed_collection_gpkg;
use crate::common::layer_fixtures::{grid_fgb, line_of_points_shp, remove_shp, view_of};
use crate::common::raster_fixture::utm_tiff_b64;
use crate::common::scaled_raster_fixture::scaled_dir;
use crate::common::{new_session, world};
use crate::range_server_fixture::serve_limited as serve;
use crate::range_server_fixture::{serve_file, serve_gated, serve_ranges};
use rustgis_engine::{Project, Session};
use serde_json::{Value, json};

/// Data added by its web address: the format from the address or, without one, the contents; a
/// page that isn't data, a missing file and a forbidden address are refused.
#[test]
fn data_from_a_web_address() {
    const GEOJSON: &[u8] = br#"{"type": "FeatureCollection", "features": [{"type": "Feature", "properties": {"n": 1}, "geometry": {"type": "Point", "coordinates": [10, 20]}}]}"#;
    // Five requests: an address without a file name is asked for its headers and its first
    // bytes (is it a GeoTIFF?) before it is downloaded.
    let base = serve(GEOJSON, 5);
    let mut s = new_session(Project::default());
    let r = s.run("layer.addUrl", &json!({"url": format!("{base}/places.geojson")})).unwrap();
    assert_eq!(r["features"], 1);
    assert!(s.map().layer_by_name("places").is_some());
    // An API address without an extension: the contents say GeoJSON.
    s.run("layer.addUrl", &json!({"url": format!("{base}/api/items?f=json"), "name": "Api"})).unwrap();
    assert!(s.map().layer_by_name("Api").is_some());
    let e = s.run("layer.addUrl", &json!({"url": format!("{base}/missing.geojson")})).unwrap_err();
    assert!(e.contains("404"), "{e}");
    let page = serve(b"<!doctype html><html>not data</html>", 3);
    let e = s.run("layer.addUrl", &json!({"url": format!("{page}/index")})).unwrap_err();
    assert!(e.contains("not a data format"), "{e}");
    for bad in ["file:///etc/passwd", "/tmp/x.geojson", "http://169.254.169.254/latest.geojson", ""] {
        assert!(s.run("layer.addUrl", &json!({"url": bad})).is_err(), "{bad}");
    }
    assert_eq!(rustgis_engine::cmd::layer::url_file_name("https://x.org/a/b/roads.parquet?sig=1", b"PAR1").unwrap(), "roads.parquet");
    assert_eq!(rustgis_engine::cmd::layer::url_file_name("https://x.org/a/b/", b"PAR1").unwrap(), "b.parquet");
    assert_eq!(rustgis_engine::cmd::layer::url_file_name("https://x.org", b"lon,lat\n1,2").unwrap(), "data.csv");
    assert_eq!(rustgis_engine::cmd::layer::url_file_name("https://x.org/q.json", b"[]").unwrap(), "q.geojson");
    // A CityJSON model isn't taken for GeoJSON, by its name or its contents.
    let model = br#"{"type":"CityJSON","CityObjects":{}}"#;
    assert_eq!(rustgis_engine::cmd::layer::url_file_name("https://x.org/m.city.json", b"{}").unwrap(), "m.city.json");
    assert_eq!(rustgis_engine::cmd::layer::url_file_name("https://x.org/q.json", model).unwrap(), "q.city.json");
    assert_eq!(rustgis_engine::cmd::layer::url_file_name("https://x.org", model).unwrap(), "data.city.json");
}

/// JPEG 2000 from a web address or uploaded bytes is read through GDAL on the desktop, as a file
/// on disk is; contents that aren't JPEG 2000 never reach GDAL.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn jpeg2000_from_a_web_address() {
    use base64::Engine;
    let mut s = new_session(Project::default());
    // A VRT (which would have GDAL read other files on this computer) named like JPEG 2000.
    let vrt = serve(br#"<VRTDataset rasterXSize="1" rasterYSize="1"></VRTDataset>"#, 1);
    let e = s.run("layer.addUrl", &json!({"url": format!("{vrt}/TCI.jp2")})).unwrap_err();
    assert!(e.contains("not a JPEG 2000 file"), "{e}");
    // Without a file name in the address, the contents alone say JPEG 2000 (a JP2 box or a bare
    // codestream); the same bytes are refused where GDAL can't run. A VRT stays an unknown format.
    let jp2_box = b"\0\0\0\x0cjP  \r\n\x87\n";
    let codestream = [0xff, 0x4f, 0xff, 0x51, 0x00];
    let named = |url: &str, bytes: &[u8]| rustgis_engine::cmd::layer::url_file_name(url, bytes);
    assert_eq!(named("https://x.org/api/tile?f=jp2", jp2_box).unwrap(), "tile.jp2");
    assert_eq!(named("https://x.org/", &codestream).unwrap(), "data.j2k");
    assert!(named("https://x.org/api/tile", br#"<VRTDataset></VRTDataset>"#).unwrap_err().contains("not a data format"));
    if !rustgis_data::raster::gdal::test_runs().unwrap() {
        let jp2 = serve(jp2_box, 4);
        for path in ["TCI.jp2", "api/tile"] {
            let e = s.run("layer.addUrl", &json!({"url": format!("{jp2}/{path}")})).unwrap_err();
            assert!(e.contains("needs GDAL"), "{path}: {e}");
        }
        return;
    }
    let executable = if cfg!(windows) { "gdal_translate.exe" } else { "gdal_translate" };
    let translate = std::env::var_os("RUSTGIS_GDAL_BIN")
        .map(|d| std::path::PathBuf::from(d).join(executable))
        .filter(|p| p.is_file())
        .unwrap_or_else(|| executable.into());
    let formats = std::process::Command::new(&translate).arg("--formats").output().expect("list GDAL drivers");
    assert!(formats.status.success(), "GDAL driver discovery failed: {}", String::from_utf8_lossy(&formats.stderr));
    if !String::from_utf8_lossy(&formats.stdout).lines().any(|line| line.split_whitespace().next() == Some("JP2OpenJPEG")) {
        eprintln!("skipping JPEG 2000 conversion: GDAL has no optional JP2OpenJPEG driver");
        return;
    }
    let dir = std::env::temp_dir().join(format!("rustgis-engine-jp2-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let asc = dir.join("g.asc");
    std::fs::write(&asc, "ncols 4\nnrows 3\nxllcorner 10\nyllcorner 40\ncellsize 0.5\n1 2 3 4\n5 6 7 8\n9 10 11 12\n").unwrap();
    let jp2 = dir.join("g.jp2");
    let made = std::process::Command::new(&translate)
        .args(["-q", "-of", "JP2OpenJPEG", "-ot", "Byte", "-a_srs", "EPSG:4326"])
        .arg(&asc)
        .arg(&jp2)
        .output()
        .expect("generate JPEG 2000 fixture");
    assert!(made.status.success(), "JPEG 2000 fixture conversion failed ({}): {}", made.status, String::from_utf8_lossy(&made.stderr));
    // `serve` requires a 'static slice; intentionally leak this small test-only fixture so it
    // stays valid for the server thread's lifetime.
    let bytes = Vec::leak(std::fs::read(&jp2).unwrap());
    let uploaded = base64::engine::general_purpose::STANDARD.encode(&*bytes);
    let base = serve(bytes, 4);
    let r = s.run("layer.addUrl", &json!({"url": format!("{base}/tiles/33/T/XN/TCI.jp2")})).unwrap();
    let l = s.map().layer(r["layer"].as_u64().unwrap() as u32).unwrap();
    assert_eq!(l.name, "TCI");
    let rl = l.raster.as_ref().unwrap();
    let data = rl.preview_ok("test fixture").unwrap();
    assert_eq!((data.width, data.height, data.georeferenced), (4, 3, true));
    let e = data.extent();
    assert!((e.min_x - 10.0).abs() < 1e-6 && (e.max_y - 41.5).abs() < 1e-6, "{e:?}");
    // The project keeps the converted GeoTIFF, so it opens again without GDAL.
    assert_eq!(rl.file_name.as_deref(), Some("TCI.tif"));
    assert!(rl.embedded.is_some() && rl.path.is_none());
    // The same file from an endpoint with no extension: named by its contents, converted alike.
    let r = s.run("layer.addUrl", &json!({"url": format!("{base}/api/tile")})).unwrap();
    let rl = s.map().layer(r["layer"].as_u64().unwrap() as u32).unwrap().raster.as_ref().unwrap();
    let raster = rl.preview_ok("test fixture").unwrap();
    assert_eq!((raster.width, raster.height, raster.georeferenced), (4, 3, true));
    assert_eq!(rl.file_name.as_deref(), Some("tile.tif"));
    assert!(rl.embedded.is_some() && rl.path.is_none());
    for file_name in ["uploaded.jp2", "uploaded.J2K"] {
        let mut upload = new_session(Project::default());
        let r = upload.run("layer.addDataBytes", &json!({"fileName": file_name, "data": uploaded})).unwrap();
        let rl = upload.map().layer(r["layer"].as_u64().unwrap() as u32).unwrap().raster.as_ref().unwrap();
        let raster = rl.preview_ok("test fixture").unwrap();
        assert_eq!((raster.width, raster.height, raster.georeferenced), (4, 3, true));
        let e = raster.extent();
        assert!((e.min_x - 10.0).abs() < 1e-6 && (e.max_y - 41.5).abs() < 1e-6, "{e:?}");
        assert_eq!(rl.file_name.as_deref(), Some("uploaded.tif"));
        assert!(rl.embedded.is_some() && rl.path.is_none());
    }
    let _ = std::fs::remove_dir_all(dir);
}

/// `"zoom": false` keeps the view of a downloaded layer even when it is the map's first content;
/// without it the first content is framed. A whole GeoTIFF downloaded from an address follows the
/// same rule as one read in place, through `layer.addUrl` and the app's `layer.addDownload` alike.
#[test]
fn zoom_false_keeps_the_view_of_downloaded_data() {
    let far = r#"{"type": "FeatureCollection", "features": [{"type": "Feature", "properties": {}, "geometry": {"type": "Point", "coordinates": [151.2, -33.9]}}]}"#;
    let (base, _) = serve_file(far.as_bytes().to_vec(), false);
    // A GeoJSON downloaded from an address on an empty map: "zoom": false keeps the view.
    let mut s = new_session(Project::default());
    let start = s.map().camera;
    let r = s.run("layer.addUrl", &json!({"url": format!("{base}/sydney.geojson"), "zoom": false})).unwrap();
    assert_eq!(r["features"], 1, "{r}");
    assert_eq!(s.map().camera, start);
    // Without "zoom" the first content on an empty map is framed, as before.
    let mut f = new_session(Project::default());
    f.run("layer.addUrl", &json!({"url": format!("{base}/sydney.geojson")})).unwrap();
    let at = f.map().center_lonlat();
    assert!((at.x - 151.2).abs() < 0.1 && (at.y + 33.9).abs() < 0.5, "{at:?}");
    // The app's download lands and is added (layer.addDownload): the same rule holds.
    let mut a = new_session(Project::default());
    let id = a.download_started();
    assert!(a.download_landed(id, far.as_bytes().to_vec()));
    let start = a.map().camera;
    a.run("layer.addDownload", &json!({"id": id, "url": "https://x.org/sydney.geojson", "zoom": false})).unwrap();
    assert_eq!(a.map().camera, start);
    // A whole GeoTIFF (strips, not cloud-optimised) is downloaded and added as a raster layer;
    // "zoom": false keeps the view when it is the first content too.
    let raster = rustgis_data::raster::Raster::new(
        "strips",
        8,
        8,
        vec![vec![3.0; 64]],
        rustgis_data::raster::GeoTransform { origin_x: 5.0, origin_y: 50.0, pixel_width: 0.1, pixel_height: -0.1 },
        rustgis_data::raster::Crs::LonLat,
        None,
        rustgis_data::raster::ColorHint::Gray,
        "Float32",
    )
    .unwrap();
    let bytes = rustgis_data::raster::geotiff::write(&raster, 0).unwrap();
    let (tif, _) = serve_ranges(bytes.clone());
    let mut z = new_session(Project::default());
    let start = z.map().camera;
    let r = z.run("layer.addUrl", &json!({"url": format!("{tif}/strips.tif"), "zoom": false})).unwrap();
    assert!(z.map().layer(r["layer"].as_u64().unwrap() as u32).is_some_and(|l| l.is_raster()), "{r}");
    assert_eq!(z.map().camera, start);
    // Through the app's download path as well.
    let mut w = new_session(Project::default());
    let id = w.download_started();
    assert!(w.download_landed(id, bytes));
    let start = w.map().camera;
    w.run("layer.addDownload", &json!({"id": id, "url": "https://x.org/strips.tif", "zoom": false})).unwrap();
    assert_eq!(w.map().camera, start);
    // A FlatGeobuf downloaded whole (not read in place): same rule through the source reader.
    let fgb = std::fs::read(grid_fgb("zoom-false", 5)).unwrap();
    let (fgb_base, _) = serve_file(fgb, false);
    let mut v = new_session(Project::default());
    let start = v.map().camera;
    v.run("layer.addUrl", &json!({"url": format!("{fgb_base}/grid.fgb"), "zoom": false})).unwrap();
    assert_eq!(v.map().camera, start);
    // A downloaded KMZ of ground overlays only: its raster layers follow the same rule.
    let mut red = tiny_skia::Pixmap::new(8, 8).unwrap();
    red.fill(tiny_skia::Color::from_rgba8(255, 0, 0, 255));
    let doc = r#"<kml xmlns="http://www.opengis.net/kml/2.2"><Document><GroundOverlay><name>Over</name><Icon><href>files/red.png</href></Icon><LatLonBox><north>41</north><south>40</south><east>11</east><west>10</west></LatLonBox></GroundOverlay></Document></kml>"#;
    let kmz = rustgis_data::zip::write(&[("doc.kml".into(), doc.as_bytes().to_vec()), ("files/red.png".into(), red.encode_png().unwrap())])
        .unwrap();
    let (kmz_base, _) = serve_file(kmz, false);
    let mut o = new_session(Project::default());
    let start = o.map().camera;
    o.run("layer.addUrl", &json!({"url": format!("{kmz_base}/site.kmz"), "zoom": false})).unwrap();
    assert!(o.map().layer_by_name("Over").is_some());
    assert_eq!(o.map().camera, start);
}

/// `"zoom": true` frames everything a multi-layer file added, not only its last layer: the native
/// `layer.addUrl` path as the app's `layer.addDownload` does with its own union.
#[test]
fn zoom_true_frames_every_layer_a_file_added() {
    let gpx = br#"<gpx version="1.1" creator="t" xmlns="http://www.topografix.com/GPX/1/1"><wpt lat="10" lon="10"/><trk><trkseg><trkpt lat="20" lon="30"/><trkpt lat="21" lon="31"/></trkseg></trk></gpx>"#;
    let (base, _) = serve_file(gpx.to_vec(), false);
    let mut s = world();
    let r = s.run("layer.addUrl", &json!({"url": format!("{base}/trip.gpx"), "zoom": true})).unwrap();
    assert!(r["layers"].as_array().is_some_and(|l| l.len() >= 2), "{r}");
    let c = rustgis_geom::merc_to_lonlat(s.map().camera.center);
    assert!(c.x > 15.0 && c.x < 26.0 && c.y > 10.0 && c.y < 21.0, "{c:?}");
}

/// Desktop downloads take their prepared rows and keep the same geometry layers and notices
/// as the inline command, including a mixed GeoPackage's selected feature table.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn add_download_reads_copied_sources_ahead() {
    use rustgis_data::{Coord, Dataset, Field, FieldType, Geometry, GeometryType, Value as V};
    use std::sync::Arc;

    let mut ds = Dataset::new("sites", GeometryType::Point, vec![Field::new("n", FieldType::Integer)]);
    ds.push(Some(Geometry::Point(Coord::new(1.0, 2.0))), vec![V::Int(7)]);
    let fgb = rustgis_data::source::fgb::write(&ds).unwrap();
    let dir = scaled_dir("download-ahead");
    let path = dir.0.join("sites.gpkg");
    write_mixed_collection_gpkg(&path);
    rustgis_data::source::gpkg::write_table_in(
        &ds,
        &path,
        rustgis_data::raster::Crs::LonLat,
        &rustgis_data::io::GpkgTable { mode: rustgis_data::io::GpkgMode::AddTable, name: Some("sites_two".into()) },
    )
    .unwrap();
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE notes (fid INTEGER PRIMARY KEY, note TEXT);
             INSERT INTO gpkg_contents (table_name, data_type) VALUES ('notes', 'attributes');",
        )
        .unwrap();
    }
    let gpkg = std::fs::read(&path).unwrap();

    for (name, bytes, extra, count, whole, matches) in [
        ("sites.fgb", &fgb, json!({}), 1, false, true),
        ("sites.gpkg", &gpkg, json!({}), 2, true, true),
        ("sites.gpkg", &gpkg, json!({"layer": "C"}), 2, false, true),
        ("sites.gpkg", &gpkg, json!({"layer": "sites_two"}), 1, false, false),
    ] {
        let url = format!("https://example.org/{name}");
        let outcome = |s: &Session| {
            let layers: Vec<_> =
                s.map().layers.iter().map(|l| (l.name.clone(), l.dataset.geometry_type, l.dataset.features.clone())).collect();
            let notices: Vec<_> = s.notices_since(0).iter().map(|n| (n.text.clone(), n.loss())).collect();
            let tables: Vec<_> = s.project.tables.iter().map(|t| t.name.clone()).collect();
            (layers, tables, notices)
        };
        let mut inline = new_session(Project::default());
        let id = inline.download_started();
        assert!(inline.download_landed(id, bytes.clone()));
        let mut p = extra;
        p["id"] = json!(id);
        p["url"] = json!(url);
        p["name"] = json!("Downloaded");
        let expected = inline.run("layer.addDownload", &p).unwrap();
        assert_eq!(expected["features"], count, "{name}");
        assert_eq!(inline.map().layers.len(), count as usize, "{name}");
        assert_eq!(inline.project.tables.iter().any(|t| t.name == "notes"), whole, "{name}");

        assert_eq!(
            inline.notices_since(0).iter().any(|n| n.text.contains("the first of 2 feature tables (c, sites_two)")),
            whole,
            "{name}"
        );

        let mut s = new_session(Project::default());
        let id = s.download_started();
        p["id"] = json!(id);
        let (file, ..) = rustgis_engine::cmd::raster::download_page(&url, &p, bytes)
            .unwrap_or_else(|| panic!("{name}: desktop download should read ahead"));
        let first_table = json!({"layer": "C"});
        let read_params = if matches { &p } else { &first_table };
        let read = rustgis_engine::cmd::raster::read_download_rows(&file, Arc::new(bytes.clone()), read_params).unwrap();
        // The filename still identifies the format. Landing must consume the prepared
        // source and rows when they match, or reread the bytes for the requested table.
        let landed_bytes = if matches { vec![0; bytes.len()] } else { bytes.clone() };
        assert!(s.download_landed_page(id, landed_bytes, file, read_params, read));
        assert_eq!(s.run("layer.addDownload", &p).unwrap(), expected, "{name} {p}");
        assert_eq!(outcome(&s), outcome(&inline), "{name}");
    }
}

/// A file added by its address and asked to be framed answers whether it was: one whose header has
/// no extent isn't (#5183).
#[test]
fn a_streamed_file_says_whether_it_framed_the_map() {
    use rustgis_data::{Dataset, Feature, Geometry, GeometryType};
    let mut ds = Dataset::new("dots", GeometryType::Point, vec![]);
    for i in 0..20u32 {
        ds.features.push_row(Feature::new(u64::from(i) + 1, Some(Geometry::Point(rustgis_geom::Coord::new(f64::from(i), 45.0))), vec![]));
    }
    let whole = rustgis_data::source::fgb::write(&ds).unwrap();
    // The header is a FlatBuffer after the 8 bytes of magic and its size: its table's list of
    // fields has the extent second, and 0 there leaves it out.
    let mut bare = whole.clone();
    let int = |at: usize| i32::from_le_bytes(whole[at..at + 4].try_into().unwrap());
    let table = 12 + int(12) as usize;
    let fields = (table as i64 - i64::from(int(table))) as usize;
    assert_ne!(whole[fields + 6..fields + 8], [0, 0]);
    bare[fields + 6..fields + 8].fill(0);
    for (file, framed) in [(whole.clone(), true), (bare, false)] {
        let (base, _) = serve_ranges(file);
        let mut s = new_session(Project::default());
        let r = s.run("layer.addUrl", &json!({"url": format!("{base}/dots.fgb"), "zoom": true})).unwrap();
        assert_eq!((&r["streamed"], &r["zoomed"]), (&json!(true), &json!(framed)), "{r}");
    }
}

/// A streamed layer outside its zoom range reads nothing for the view, as if hidden: it is not
/// drawn there, so its features are not fetched (#412). Back in range, it reads again.
#[test]
fn streamed_layer_outside_its_zoom_range_reads_nothing() {
    use rustgis_data::{Dataset, Feature, Field, FieldType, Geometry, GeometryType, Value};
    let mut ds = Dataset::new("grid", GeometryType::Point, vec![Field::new("n", FieldType::Integer)]);
    for i in 0..200u32 {
        for j in 0..200u32 {
            let c = rustgis_geom::Coord::new(-179.0 + 1.79 * f64::from(i), -80.0 + 0.8 * f64::from(j));
            let n = u64::from(i * 200 + j);
            ds.features.push_row(Feature::new(n + 1, Some(Geometry::Point(c)), vec![Value::Int(n as i64)]));
        }
    }
    let (base, sent) = serve_ranges(rustgis_data::source::fgb::write(&ds).unwrap());
    let mut s = new_session(Project::default());
    let r = s.run("layer.addUrl", &json!({"url": format!("{base}/grid.fgb")})).unwrap();
    assert_eq!(r["streamed"], true, "{r}");
    let id = r["layer"].as_u64().unwrap() as u32;
    // Drawn only when zoomed in beyond 1:10,000,000.
    s.run("layer.scaleRange", &json!({"layer": id, "min": 1e7})).unwrap();
    let before = sent.load(std::sync::atomic::Ordering::Relaxed);
    // Zoomed out (an export, which waits for its reads): not drawn, so not read.
    let v = view_of(&mut s, rustgis_geom::Extent::new(-60.0, -40.0, 60.0, 40.0));
    assert!(s.map().scale() > 1e7);
    rustgis_engine::render::render_png(s.map_mut(), &v).unwrap();
    let l = s.map().layer(id).unwrap();
    assert!(l.dataset.features.is_empty() && l.source.as_ref().unwrap().window().is_none());
    assert_eq!(sent.load(std::sync::atomic::Ordering::Relaxed), before);
    // Zoomed in, inside the range: read and drawn.
    let v = view_of(&mut s, rustgis_geom::Extent::new(10.0, 10.0, 12.0, 11.0));
    assert!(s.map().scale() < 1e7);
    rustgis_engine::render::render_png(s.map_mut(), &v).unwrap();
    let l = s.map().layer(id).unwrap();
    assert!(!l.dataset.features.is_empty(), "{:?}", l.source.as_ref().unwrap().error);
    assert!(sent.load(std::sync::atomic::Ordering::Relaxed) > before);
}

/// A FlatGeobuf and a GeoParquet by their address are read in place, by range: a view fetches a
/// small part of the file; the project keeps the address and reads it again; asked to, a file is
/// downloaded whole instead.
#[test]
fn flatgeobuf_and_geoparquet_by_address_are_read_in_place() {
    use rustgis_data::{Dataset, Feature, Field, FieldType, Geometry, GeometryType, Value};
    let mut ds = Dataset::new("grid", GeometryType::Point, vec![Field::new("n", FieldType::Integer)]);
    for i in 0..200u32 {
        for j in 0..200u32 {
            let c = rustgis_geom::Coord::new(-179.0 + 1.79 * f64::from(i), -80.0 + 0.8 * f64::from(j));
            let n = u64::from(i * 200 + j);
            ds.features.push_row(Feature::new(n + 1, Some(Geometry::Point(c)), vec![Value::Int(n as i64)]));
        }
    }
    let fgb = rustgis_data::source::fgb::write(&ds).unwrap();
    let total = fgb.len();
    let (base, sent) = serve_ranges(fgb.clone());
    let mut s = new_session(Project::default());
    let r = s.run("layer.addUrl", &json!({"url": format!("{base}/grid.fgb")})).unwrap();
    assert_eq!((r["inPlace"].as_bool(), r["streamed"].as_bool(), r["features"].as_u64()), (Some(true), Some(true), Some(40_000)), "{r}");
    let id = r["layer"].as_u64().unwrap() as u32;
    // A view: read as the screen reads, in the background.
    let view = rustgis_geom::Extent::new(10.0, 10.0, 14.0, 13.0);
    let sync = |s: &mut Session| {
        let scale = s.map().scale();
        let mut pending = s.map_mut().sync_sources(&view, scale, false);
        let start = std::time::Instant::now();
        while pending && start.elapsed() < std::time::Duration::from_secs(30) {
            std::thread::sleep(std::time::Duration::from_millis(5)); // test-wait: legacy polling for streamed source reads
            pending = s.map_mut().sync_sources(&view, scale, false);
        }
        assert!(!pending);
    };
    sync(&mut s);
    let l = s.map().layer(id).unwrap();
    let w = l.source.as_ref().unwrap().window().unwrap().extent;
    assert!(!l.dataset.features.is_empty(), "{:?}", l.source.as_ref().unwrap().error);
    assert!(l.dataset.features.iter().all(|f| w.contains(f.geometry.as_ref().unwrap().extent().center())));
    let read = sent.load(std::sync::atomic::Ordering::Relaxed);
    assert!(read < total / 4, "{read} of {total} bytes read");
    // The project keeps the address, and reads it again.
    let text = serde_json::to_string(&s.project).unwrap();
    assert!(text.contains("grid.fgb") && !text.contains("embedded"));
    let mut t = new_session(Project::default());
    t.run("project.openText", &json!({"text": text})).unwrap();
    sync(&mut t);
    let again = t.map().layers.iter().find(|l| l.is_streamed()).unwrap();
    assert!(!again.dataset.features.is_empty(), "{:?}", again.source.as_ref().unwrap().error);
    // Load All Features: every feature, fetched.
    assert_eq!(again.load_all().unwrap().features.len(), 40_000);
    // A project layer whose file can't be read in place (here a server that ignores ranges; a
    // GeoParquet without a bbox covering alike) is downloaded whole, not left empty, and keeps its
    // symbology; the project still keeps the address.
    let (plain, _) = serve_file(fgb.clone(), false);
    let mut w = new_session(Project::default());
    w.run("project.openText", &json!({"text": text.replace(&base, &plain)})).unwrap();
    let renderer = w.map().layers.iter().find(|l| l.is_streamed()).unwrap().renderer.clone();
    sync(&mut w);
    let whole = w.map().layers.iter().find(|l| l.is_streamed()).unwrap();
    assert!(!whole.dataset.features.is_empty(), "{:?}", whole.source.as_ref().unwrap().error);
    assert_eq!(whole.renderer, renderer);
    assert!(serde_json::to_string(&w.project).unwrap().contains(&plain));
    // A project written by another app may list no fields for a streamed layer: it gets the
    // source's, so its features keep their attributes (and a renderer on a field finds it).
    let mut bare: serde_json::Value = serde_json::from_str(&text).unwrap();
    for l in bare["maps"][0]["layers"].as_array_mut().unwrap() {
        l["dataset"]["fields"] = json!([]);
    }
    let mut v = new_session(Project::default());
    v.run("project.openText", &json!({"text": bare.to_string()})).unwrap();
    // Load All Features before the layer has drawn keeps them too.
    let all = v.map().layers.iter().find(|l| l.is_streamed()).unwrap().load_all().unwrap();
    assert_eq!(all.fields.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), ["n"]);
    sync(&mut v);
    let l = v.map().layers.iter().find(|l| l.is_streamed()).unwrap();
    assert_eq!(l.dataset.fields.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), ["n"]);
    // The values themselves, not nulls padded in for a missing field.
    assert!(!l.dataset.features.is_empty());
    assert!(l.dataset.features.iter().all(|f| f.attrs.len() == 1 && matches!(f.attrs[0], Value::Int(_))));
    // Copies of a layer still opening (undo snapshots, Load All Features) all open: they share
    // what opening brought, none takes it from the others.
    // The server holds its answers, so the copies are made while the header is still on its way.
    let gate = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (other, _) = serve_gated(fgb.clone(), true, Some(gate.clone()));
    let mut u = new_session(Project::default());
    u.run("project.openText", &json!({"text": text.replace(&base, &other)})).unwrap();
    let mut a = u.map().layers.iter().find(|l| l.is_streamed()).unwrap().source.clone().unwrap();
    a.open().unwrap();
    assert!(!a.is_open() && a.is_pending(), "opened before its header was fetched");
    let mut b = a.clone();
    gate.store(true, std::sync::atomic::Ordering::Relaxed);
    a.wait_open(std::time::Duration::from_secs(60)).unwrap();
    b.wait_open(std::time::Duration::from_secs(60)).unwrap();
    assert!(a.is_open() && b.is_open(), "{:?} {:?}", a.error, b.error);

    // A GeoParquet (with its bbox covering), from its footer at the end.
    let pq = rustgis_data::source::parquet::write(&ds).unwrap();
    let (base, _) = serve_ranges(pq);
    let r = s.run("layer.addUrl", &json!({"url": format!("{base}/grid.parquet"), "name": "PQ"})).unwrap();
    assert_eq!(r["inPlace"].as_bool(), Some(true), "{r}");
    let id = r["layer"].as_u64().unwrap() as u32;
    sync(&mut s);
    let l = s.map().layer(id).unwrap();
    assert!(!l.dataset.features.is_empty(), "{:?}", l.source.as_ref().unwrap().error);
    assert_eq!(l.name, "PQ");

    // Asked to: downloaded whole.
    let r = s.run("layer.addUrl", &json!({"url": format!("{base}/grid.parquet"), "whole": true, "name": "Whole"})).unwrap();
    assert!(r.get("inPlace").is_none(), "{r}");
    // A server that ignores ranges answers the footer's request with the whole, longer file:
    // downloaded whole instead, not an error.
    let mut pq = rustgis_data::source::parquet::write(&ds).unwrap();
    // Pad before the footer so compression cannot shrink this oversized-response fixture below
    // the initial footer request. Column offsets and the footer's metadata length stay valid.
    let footer_len = 8 + u32::from_le_bytes(pq[pq.len() - 8..pq.len() - 4].try_into().unwrap()) as usize;
    let footer = pq.split_off(pq.len() - footer_len);
    pq.resize(pq.len().max(256 << 10), 0);
    pq.extend(footer);
    assert!(pq.len() > 256 << 10);
    let (base, _) = serve_file(pq, false);
    let r = s.run("layer.addUrl", &json!({"url": format!("{base}/grid.parquet"), "name": "NoRanges"})).unwrap();
    assert!(r.get("inPlace").is_none(), "{r}");
    assert!(s.map().layer_by_name("NoRanges").is_some(), "{r}");
    // A file that isn't one: an error, not a hang.
    let (base, _) = serve_ranges(b"not a flatgeobuf at all".to_vec());
    assert!(s.run("layer.addUrl", &json!({"url": format!("{base}/x.fgb")})).is_err());
}

#[test]
fn add_url_bbox_downloads_a_small_parquet_whole_when_ranges_are_unavailable() {
    use rustgis_data::{Coord, Dataset, Feature, Geometry, GeometryType};
    let mut points = Dataset::new("Points", GeometryType::Point, Vec::new());
    for (id, x) in [(1, 0.0), (2, 40.0)] {
        points.features.push_row(Feature::new(id, Some(Geometry::Point(Coord::new(x, x))), vec![]));
    }
    let mut bytes = rustgis_data::source::parquet::write(&points).unwrap();
    // A whole response bigger than the initial footer probe cannot be mistaken for a range.
    let footer_len = 8 + u32::from_le_bytes(bytes[bytes.len() - 8..bytes.len() - 4].try_into().unwrap()) as usize;
    let footer = bytes.split_off(bytes.len() - footer_len);
    bytes.resize(512 << 10, 0);
    bytes.extend(footer);
    let (base, _) = serve_file(bytes, false);
    let mut s = new_session(Project::default());
    let r = s.run("layer.addUrl", &json!({"url": format!("{base}/points.parquet"), "bbox": [-1, -1, 1, 1]})).unwrap();
    assert_eq!(r["features"], 1);
    assert!(s.notices.iter().any(|n| n.text.contains("after downloading the whole file") && n.text.contains("only the requested area")));
}

/// Emptying the Shapefile index cache keeps the index of a layer that's open, says so, and the
/// layer still reads (#1259).
#[test]
fn emptying_the_index_cache_keeps_indexes_in_use() {
    let p = line_of_points_shp("index-cache", 20);
    let mut s = new_session(Project::default());
    let r = s.run("layer.addData", &json!({"path": p.display().to_string(), "stream": true})).unwrap();
    let mark = s.notice_mark();
    let out = s.run("cache.emptyIndexes", &Value::Null).unwrap();
    assert!(out["inUse"].as_u64().unwrap() >= 1, "{out}");
    assert!(out["removed"].is_u64() && out["freedBytes"].is_u64(), "{out}");
    let notices = s.notices_since(mark);
    assert!(notices.iter().any(|n| n.text.contains("in use") && !n.error), "{notices:?}");
    let layer = s.map().layer(r["layer"].as_u64().unwrap() as u32).unwrap();
    assert_eq!(layer.load_all().unwrap().features.len(), 20);
    drop(s);
    remove_shp(&p);
}

/// Copied (`"stream": false`) past the whole reader's cap, a Shapefile with more rows than the
/// whole-read budget holds is refused before its spatial index is built, both when Add Data opens
/// it as it runs and when the desktop app opens it ahead: no index goes in the cache for a read
/// refused anyway (`refuse_whole_read_before_open`).
#[test]
fn a_shapefile_copied_over_the_read_budget_is_refused_before_its_index_is_built() {
    let p = line_of_points_shp("over-budget-shp", 200);
    let dir = std::env::temp_dir().join(format!("rustgis-engine-{}-over-budget-index", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let held = || std::fs::read_dir(&dir).map_or(0, Iterator::count);
    let rows = 200 * std::mem::size_of::<rustgis_data::Feature>() as u64;
    let args = json!({"path": p.display().to_string(), "stream": false});
    rustgis_data::io::with_max_bytes(64, || {
        rustgis_data::source::shp::with_index_dir(dir.clone(), || {
            rustgis_data::source::read_budget::with_bytes_for_test(rows - 1, || {
                // As it runs (the command line, Python, MCP).
                let mut s = new_session(Project::default());
                let e = s.run("layer.addData", &args).unwrap_err();
                assert!(e.contains("whole-read budget"), "{e}");
                assert_eq!(held(), 0, "no index built as it runs");
                // Ahead, as the desktop app reads it.
                let mut s = new_session(Project::default());
                let ahead = rustgis_engine::cmd::reads::read_ahead(&mut s, "layer.addData", &args).unwrap();
                let read = ahead.run(&rustgis_analysis::control::Control::new()).unwrap();
                let e = rustgis_engine::cmd::reads::read_land(&mut s, read).unwrap_err();
                assert!(e.contains("whole-read budget"), "{e}");
                assert_eq!(held(), 0, "no index built ahead");
            })
        })
    });
    remove_shp(&p);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_shapefile_copied_past_the_whole_readers_cap_says_a_record_it_skips() {
    // A record longer than the in-place reader reads is skipped (#1055); copied, the layer says
    // the row it left out, with its code, and a clean copy says none.
    use rustgis_data::loss::LossCode;
    let p = line_of_points_shp("copied-skips", 2);
    // Removed however the test ends.
    struct Gone<'a>(&'a std::path::Path);
    impl Drop for Gone<'_> {
        fn drop(&mut self) {
            remove_shp(self.0);
        }
    }
    let _gone = Gone(&p);
    let path = p.display().to_string();
    let copy = |s: &mut Session| {
        rustgis_data::io::with_max_bytes(rustgis_data::io::BYTES_FLOOR, || {
            s.run("layer.addData", &json!({"path": path, "stream": false})).unwrap()
        })
    };
    let left = |s: &Session| s.notices.iter().filter(|n| n.loss() == Some(LossCode::DroppedFeature)).count();
    // Past the cap by its .dbf, every record read.
    let dbf = p.with_extension("dbf");
    let rows = std::fs::metadata(&dbf).unwrap().len();
    std::fs::OpenOptions::new().write(true).open(&dbf).unwrap().set_len(rustgis_data::io::BYTES_FLOOR + 1).unwrap();
    let mut s = new_session(Project::default());
    let r = copy(&mut s);
    assert_eq!(r["features"], 2, "{r}");
    assert_eq!(left(&s), 0, "{:?}", s.notices);
    std::fs::OpenOptions::new().write(true).open(&dbf).unwrap().set_len(rows).unwrap();
    // The second record's header is at 100 + 28; its length (16-bit words) at +4: past what is read.
    let bytes = rustgis_data::io::BYTES_FLOOR + 2;
    let mut shp = std::fs::read(&p).unwrap();
    shp.splice(132..136, i32::try_from(bytes / 2).unwrap().to_be_bytes());
    std::fs::write(&p, &shp).unwrap();
    std::fs::OpenOptions::new().write(true).open(&p).unwrap().set_len(136 + bytes).unwrap();
    let mut s = new_session(Project::default());
    let r = copy(&mut s);
    assert_eq!(r["features"], 1, "{r}");
    let layer = s.map().layer(r["layer"].as_u64().unwrap() as u32).unwrap();
    assert!(!layer.is_streamed() && layer.dataset.features.len() == 1, "copied: {r}");
    let first = layer.name.clone();
    assert_eq!(left(&s), 1, "{:?}", s.notices);
    // Copied again beside it, the notice names the new layer, not the one there already.
    let r = copy(&mut s);
    let named = s.map().layer(r["layer"].as_u64().unwrap() as u32).unwrap().name.clone();
    assert_ne!(named, first, "{r}");
    let said: Vec<_> = s.notices.iter().filter(|n| n.loss() == Some(LossCode::DroppedFeature)).map(|n| n.text.clone()).collect();
    assert_eq!(said.len(), 2, "{said:?}");
    assert!(said[1].starts_with(&format!("{named}: 1 row couldn't be read")), "{said:?}");
    // Read ahead of the command, as the desktop app reads it: said the same.
    use rustgis_analysis::control::Control;
    let mut s = new_session(Project::default());
    let p = json!({"path": path, "stream": false});
    rustgis_data::io::with_max_bytes(rustgis_data::io::BYTES_FLOOR, || {
        let ahead = rustgis_engine::cmd::reads::read_ahead(&mut s, "layer.addData", &p).unwrap();
        assert!(ahead.reads(), "read ahead");
        let read = ahead.run(&Control::new()).unwrap();
        rustgis_engine::cmd::reads::read_land(&mut s, read).unwrap();
    });
    assert_eq!(left(&s), 1, "read ahead: {:?}", s.notices);
}

#[test]
fn a_geojson_copy_says_its_unreadable_geometry_once() {
    // The reader says the feature it skips; the copy doesn't say it again.
    use rustgis_data::loss::LossCode;
    // Removed however the test ends.
    struct Gone(std::path::PathBuf);
    impl Drop for Gone {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
    let path = std::env::temp_dir().join(format!("rustgis-engine-{}-unreadable-sites.geojson", std::process::id()));
    let _gone = Gone(path.clone());
    std::fs::write(
        &path,
        r#"{"type":"FeatureCollection","features":[
            {"type":"Feature","properties":{"n":1},"geometry":{"type":"Point","coordinates":[1,2]}},
            {"type":"Feature","properties":{"n":2},"geometry":{"type":"Point","coordinates":["x",2]}}]}"#,
    )
    .unwrap();
    for stream in [json!(false), json!(null)] {
        let mut s = new_session(Project::default());
        let r = s.run("layer.addData", &json!({"path": path.display().to_string(), "stream": stream})).unwrap();
        assert_eq!(r["features"], 1, "{r}");
        let said: Vec<_> = s.notices.iter().filter(|n| n.loss() == Some(LossCode::DroppedFeature)).map(|n| n.text.clone()).collect();
        assert_eq!(said.len(), 1, "{stream}: {said:?}");
    }
}

#[test]
fn shapefiles_too_large_to_load_whole_still_open() {
    // Few records, but a .shp or .dbf past what the whole-file reader takes (#1055): opened and
    // kept in place, so it never has to fit in memory whole, rather than refused as too large;
    // copied, read a part at a time.
    // Grown sparse where the file system allows.
    for grown in ["dbf", "shp"] {
        let p = line_of_points_shp(&format!("wide-{grown}"), 20);
        std::fs::OpenOptions::new().write(true).open(p.with_extension(grown)).unwrap().set_len(rustgis_data::io::BYTES_FLOOR + 1).unwrap();
        let path = p.display().to_string();
        // With and without a coordinate system given for it.
        for params in [json!({"path": path}), json!({"path": path, "crs": "EPSG:4326"})] {
            let mut s = new_session(Project::default());
            let r = s.run("layer.addData", &params).unwrap();
            assert_eq!(r["features"], 20, "{grown}: {r}");
            assert_eq!(r["streamed"], true, "{grown}: {r}");
            assert!(s.map().layer(r["layer"].as_u64().unwrap() as u32).unwrap().is_streamed());
        }
        // "stream": false copies it through its in-place reader, within the whole-read budget,
        // where the whole-file reader takes no more than the floor: not refused for the size of
        // its files (#4678 B7).
        let mut s = new_session(Project::default());
        let r = rustgis_data::io::with_max_bytes(rustgis_data::io::BYTES_FLOOR, || {
            s.run("layer.addData", &json!({"path": path, "stream": false})).unwrap()
        });
        assert_eq!(r["features"], 20, "{grown}: {r}");
        let layer = s.map().layer(r["layer"].as_u64().unwrap() as u32).unwrap();
        assert!(!layer.is_streamed() && layer.dataset.features.len() == 20, "{grown}: copied: {r}");
        remove_shp(&p);
    }
}

#[test]
fn large_shapefiles_are_read_in_place() {
    // Small: loaded whole, so it can be edited.
    let small = line_of_points_shp("small-shp", 50);
    let mut s = new_session(Project::default());
    let r = s.run("layer.addData", &json!({"path": small.display().to_string()})).unwrap();
    let id = r["layer"].as_u64().unwrap() as u32;
    assert!(!s.map().layer(id).unwrap().is_streamed());
    assert_eq!(s.map().layer(id).unwrap().dataset.features.len(), 50);

    // Past the streaming threshold: read in place, a view at a time.
    let n = rustgis_map::source::STREAM_ABOVE as usize + 1;
    let big = line_of_points_shp("big-shp", n);
    let mut s = new_session(Project::default());
    let r = s.run("layer.addData", &json!({"path": big.display().to_string()})).unwrap();
    assert_eq!(r["streamed"], true, "{r}");
    assert_eq!(r["features"], n as u64, "{r}");
    let id = r["layer"].as_u64().unwrap() as u32;
    let v = view_of(&mut s, rustgis_geom::Extent::new(-10.0, -5.0, 10.0, 5.0));
    rustgis_engine::render::render_png(s.map_mut(), &v).unwrap();
    let l = s.map().layer(id).unwrap();
    assert!(l.is_streamed());
    assert!(!l.dataset.features.is_empty() && l.dataset.features.len() < n);

    // Saved as its file, opened again in place.
    let text = serde_json::to_string(&s.project).unwrap();
    assert!(text.len() < 20_000, "{}", text.len());
    let mut t = new_session(Project::default());
    t.run("project.openText", &json!({"text": text})).unwrap();
    assert!(t.map().layers[0].is_streamed() && t.map().layers[0].source.as_ref().unwrap().is_open());

    // Load All Features: every point, editable.
    let r = s.run("layer.loadAll", &json!({"layer": id})).unwrap();
    assert_eq!(r["features"], n as u64);
    assert!(!s.map().layer(id).unwrap().is_streamed());
    // "stream": false loads even a large one whole.
    let mut u = new_session(Project::default());
    let r = u.run("layer.addData", &json!({"path": big.display().to_string(), "stream": false})).unwrap();
    assert!(!u.map().layer(r["layer"].as_u64().unwrap() as u32).unwrap().is_streamed());
    for p in [small, big] {
        remove_shp(&p);
    }
}

/// A raster with no coordinates (a TIFF without tags, a PNG, a JPEG) opens as a layer drawn over
/// the view and marked as not georeferenced, from a path or from bytes; a project keeps where it
/// was laid; a photo with a GPS position is still a photo.
#[test]
fn rasters_without_coordinates_open_laid_over_the_view() {
    use base64::Engine;
    let dir = std::env::temp_dir().join(format!("rustgis-scans-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let encode = |format| {
        let mut out = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgb8(image::RgbImage::from_fn(40, 20, |x, y| image::Rgb([x as u8, y as u8, 9])))
            .write_to(&mut out, format)
            .unwrap();
        out.into_inner()
    };
    let files = [
        ("map.tif", tagless_tiff(), (2, 2, 1)),
        ("plate.png", encode(image::ImageFormat::Png), (40, 20, 3)),
        ("print.jpg", encode(image::ImageFormat::Jpeg), (40, 20, 3)),
    ];
    let mut s = world();
    let view = rustgis_engine::cmd::workspace::view_extent(&s);
    for (name, bytes, (w, h, bands)) in &files {
        let path = dir.join(name);
        std::fs::write(&path, bytes).unwrap();
        // A JPEG with no GPS position opens as a scan too, as the TIFF and the PNG do (#4857).
        let q = json!({"path": path.display().to_string()});
        let r = s.run("layer.addData", &q).unwrap();
        let stem = name.split('.').next().unwrap();
        assert_eq!((r["width"].as_u64(), r["height"].as_u64(), r["bands"].as_u64()), (Some(*w), Some(*h), Some(*bands)), "{r}");
        assert_eq!(r["georeferenced"], false, "{r}");
        assert!(r["note"].as_str().is_some_and(|t| t.contains("no coordinates")), "{r}");
        assert!(s.notices.iter().any(|n| n.text.contains(stem) && n.text.contains("no coordinates")));
        let rl = s.map().layer_by_name(stem).unwrap().raster.clone().unwrap();
        let data = rl.preview_ok("test fixture").cloned().unwrap();
        assert!(!data.georeferenced);
        let e = data.extent();
        assert!(e.min_x >= view.min_x && e.max_x <= view.max_x && e.min_y >= view.min_y && e.max_y <= view.max_y, "{e:?} in {view:?}");
        assert!(rl.placement.is_some());
        // The web app's way: the bytes.
        let b64 = base64::engine::general_purpose::STANDARD.encode(bytes);
        let q = json!({"fileName": name, "data": b64, "name": format!("{stem} upload")});
        let r = s.run("layer.addDataBytes", &q).unwrap();
        assert_eq!((r["georeferenced"].clone(), r["width"].as_u64()), (json!(false), Some(*w)), "{r}");
    }
    // The project lays a reopened scan where it was.
    let before = s.map().layer_by_name("plate").unwrap().raster.as_ref().unwrap().preview_ok("test fixture").unwrap().extent();
    let text = serde_json::to_string(&s.project).unwrap();
    let mut t = new_session(Project::default());
    t.run("project.openText", &json!({"text": text})).unwrap();
    let again = t.map().layer_by_name("plate").unwrap().raster.as_ref().unwrap().preview_ok("test fixture").cloned().unwrap();
    assert!(!again.georeferenced);
    let (a, b) = (again.extent(), before);
    assert!((a.min_x - b.min_x).abs() < 1e-9 && (a.max_y - b.max_y).abs() < 1e-9, "{a:?} vs {b:?}");
    // Georeferencing it gives it coordinates for real.
    let l = s.run("raster.georeference", &json!({"layer": "plate", "extent": [10.0, 40.0, 12.0, 41.0]})).unwrap();
    assert!(l["extent"].is_array());
    assert!(s.map().layer_by_name("plate").unwrap().raster.as_ref().unwrap().preview_ok("test fixture").unwrap().georeferenced);
    // Damaged ones are errors, and add nothing.
    let count = s.map().layers.len();
    for (name, bytes, _) in &files {
        let cut = base64::engine::general_purpose::STANDARD.encode(&bytes[..bytes.len() / 2]);
        assert!(s.run("layer.addDataBytes", &json!({"fileName": name, "data": cut, "as": "scan"})).is_err(), "{name}");
        std::fs::write(dir.join("cut"), &bytes[..bytes.len() / 2]).unwrap();
        let cut_path = dir.join(format!("cut.{}", name.split('.').nth(1).unwrap()));
        std::fs::rename(dir.join("cut"), &cut_path).unwrap();
        assert!(s.run("layer.addData", &json!({"path": cut_path.display().to_string(), "as": "scan"})).is_err(), "{name}");
    }
    assert_eq!(s.map().layers.len(), count);
    assert!(s.run("layer.addData", &json!({"path": dir.join("map.tif").display().to_string(), "as": "pdf"})).is_err());
    let _ = std::fs::remove_dir_all(&dir);
}

/// A scan never leaves with coordinates it doesn't have: it can't be exported, and the tools that
/// would give their result a place on the ground refuse it; a GeoTIFF opened `as` a scan is one
/// too, in the project as well.
#[test]
fn scans_have_no_coordinates_to_give_away() {
    let mut s = new_session(Project::default());
    let info = |s: &mut Session| s.run("raster.info", &json!({"layer": "utm"})).unwrap();
    let r = s.run("layer.addDataBytes", &json!({"fileName": "utm.tif", "data": utm_tiff_b64()})).unwrap();
    assert!(r.get("georeferenced").is_none());
    assert_eq!(info(&mut s)["georeferenced"], true);
    s.run("raster.editPixels", &json!({"layer": "utm", "polygon": [[-81.5, 41.5], [-80.5, 41.5], [-81.0, 42.5]], "value": 1})).unwrap();
    let r = s.run("layer.addDataBytes", &json!({"fileName": "utm.tif", "data": utm_tiff_b64(), "as": "scan", "name": "flat"})).unwrap();
    assert_eq!(r["georeferenced"], false, "{r}");
    let flat = |s: &mut Session| s.run("raster.info", &json!({"layer": "flat"})).unwrap();
    assert_eq!(flat(&mut s)["georeferenced"], false);
    let dir = std::env::temp_dir().join(format!("rustgis-scan-export-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    s.active_layer = s.map().layer_by_name("flat").map(|l| l.id);
    let out = dir.join("flat.tif");
    // A file left by an earlier, interrupted run would pass for one written now.
    let _ = std::fs::remove_file(&out);
    let e = s.run("share.exportRaster", &json!({"path": out.display().to_string()})).unwrap_err();
    assert!(e.contains("georeference it first") && !out.exists(), "{e}");
    let plain_code = rustgis_data::error::ErrorCode::from_message(&e);
    let e = s.run("share.exportRaster", &json!({"path": out.display().to_string(), "cog": true})).unwrap_err();
    assert!(e.contains("georeference it first") && !out.exists(), "as a COG: {e}");
    assert_eq!(
        [plain_code, rustgis_data::error::ErrorCode::from_message(&e)],
        [Some(rustgis_data::error::ErrorCode::MissingGeoreferencing); 2],
    );
    let before = s.map().layer_by_name("flat").unwrap().raster.clone().unwrap().placement;
    let tools: [(&str, Value); 15] = [
        ("raster.function", json!({"layer": "flat", "function": "hillshade"})),
        ("raster.project", json!({"layer": "flat", "crs": 32613})),
        ("raster.editPixels", json!({"layer": "flat", "polygon": [[0.0, 0.0], [0.1, 0.0], [0.0, 0.1]], "value": 1})),
        ("raster.process", json!({"layer": "flat", "operation": "resample", "factor": 2})),
        ("raster.process", json!({"layer": "flat", "operation": "clip"})),
        // Refused before the polygons are looked for, let alone placed on it.
        ("raster.process", json!({"layer": "flat", "operation": "clip", "polygon": "Nowhere"})),
        ("raster.mosaic", json!({"inputs": ["flat", "utm"]})),
        ("raster.change", json!({"before": "flat", "after": "flat"})),
        ("raster.classify", json!({"layer": "flat", "classes": 2})),
        ("raster.classifySupervised", json!({"layer": "flat", "training": "Nowhere", "classField": "c"})),
        ("raster.index", json!({"layer": "flat", "index": "ndvi", "red": 1, "nir": 1})),
        ("raster.measure", json!({"layer": "flat", "kind": "distance", "points": [[0.0, 0.0], [0.1, 0.1]]})),
        ("imagery.mesh", json!({"layer": "flat"})),
        ("dl.classify", json!({"layer": "flat", "training": "Nowhere", "classField": "c"})),
        ("dl.train", json!({"layer": "flat", "training": "Nowhere", "classField": "c"})),
    ];
    let missed: Vec<String> = tools
        .iter()
        .filter_map(|(cmd, q)| match s.run(cmd, q) {
            Err(e) if e.contains("no coordinates") => None,
            other => Some(format!("{cmd}: {other:?}")),
        })
        .collect();
    assert!(missed.is_empty(), "{missed:#?}");
    let l = s.map().layer_by_name("flat").unwrap().raster.clone().unwrap();
    assert_eq!(l.placement, before);
    assert!(!l.preview_ok("test fixture").unwrap().georeferenced, "still a scan");
    // The project opens it as a scan, laid where it was, not as the GeoTIFF it came from.
    let text = serde_json::to_string(&s.project).unwrap();
    let mut t = new_session(Project::default());
    t.run("project.openText", &json!({"text": text})).unwrap();
    let again = t.map().layer_by_name("flat").unwrap().raster.clone().unwrap().preview_ok("test fixture").cloned().unwrap();
    assert!(!again.georeferenced);
    // Georeferencing it gives it coordinates, and then it exports.
    s.run("raster.georeference", &json!({"layer": "flat", "extent": [10.0, 40.0, 12.0, 41.0]})).unwrap();
    assert!(s.run("share.exportRaster", &json!({"path": out.display().to_string()})).is_ok());
    let _ = std::fs::remove_dir_all(&dir);
}

/// A malformed `"fields"` is refused by `layer.addUrl` before the address is left to the app, so
/// no request is claimed for a read that would be refused (#3539).
#[test]
#[cfg(not(target_arch = "wasm32"))]
fn malformed_fields_are_refused_before_an_address_is_left_to_the_app() {
    let mut s = new_session(Project::default());
    for bad in [json!("a"), json!(false), json!([1])] {
        let e = s.run_leaving_downloads("layer.addUrl", &json!({"url": "https://example.com/t.parquet", "fields": bad})).unwrap_err();
        assert_eq!(e, "https://example.com/t.parquet: \"fields\" is a list of column names", "{bad}");
    }
    assert!(s.take_url_requests().is_empty());
    s.run_leaving_downloads("layer.addUrl", &json!({"url": "https://example.com/t.parquet", "fields": ["a"]})).unwrap();
    assert_eq!(s.take_url_requests().len(), 1);
}

/// `"fields"` is refused by an address that isn't a Parquet file (a cloud-optimised GeoTIFF, read
/// in place), rather than left unheard; `"fields": null` is as if left out (#3539).
#[test]
fn fields_is_refused_where_it_isnt_read_and_null_is_left_out() {
    let mut s = new_session(Project::default());
    let dir = std::env::temp_dir().join(format!("rustgis-fields-null-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let csv = dir.join("t.csv");
    std::fs::write(
        &csv, "a,b
1,2
",
    )
    .unwrap();
    s.run("layer.addData", &json!({"path": csv, "fields": null})).unwrap();
    let mut ds = rustgis_data::Dataset::new(
        "t",
        rustgis_data::GeometryType::None,
        vec![rustgis_data::Field::new("n", rustgis_data::FieldType::Integer)],
    );
    ds.features.push_row(rustgis_data::Feature::new(1, None, vec![rustgis_data::Value::Int(7)]));
    let table = dir.join("t.parquet");
    std::fs::write(&table, rustgis_data::source::parquet::write(&ds).unwrap()).unwrap();
    s.run("layer.addData", &json!({"path": table, "fields": null})).unwrap();
    assert_eq!(s.project.tables.len(), 2);
    std::fs::remove_dir_all(&dir).ok();
    let (base, _) = serve_ranges(rustgis_data::raster::cog::example(512, 256));
    let e = s.run("layer.addUrl", &json!({"url": format!("{base}/scene.tif"), "fields": ["a"]})).unwrap_err();
    assert!(e.contains("\"fields\" reads chosen columns of a Parquet file with no geometry column only"), "{e}");
    // Named as Parquet but read as a GeoTIFF ("cog"): refused too; without "fields", added.
    let cog = json!({"url": format!("{base}/scene.parquet"), "cog": true, "fields": ["a"]});
    let e = s.run("layer.addUrl", &cog).unwrap_err();
    assert!(e.contains("\"fields\" reads chosen columns of a Parquet file with no geometry column only"), "{e}");
    assert!(s.map().layers.is_empty());
    s.run("layer.addUrl", &json!({"url": format!("{base}/scene.parquet"), "cog": true, "fields": null})).unwrap();
    assert_eq!(s.map().layers.len(), 1);
}

#[test]
fn dbf_encoding_override_is_kept_across_add_data_routes() {
    use base64::Engine;
    use rustgis_data::{Coord, Dataset, Field, FieldType, Geometry, GeometryType, Value as Cell, loss::LossCode};

    struct Dir(std::path::PathBuf);
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let dir = Dir(std::env::temp_dir().join(format!("rustgis-dbf-encoding-{}-{nanos}", std::process::id())));
    std::fs::create_dir(&dir.0).unwrap();
    let dbf_path = dir.0.join("places.dbf");
    let project_path = dir.0.join("places.rgis");
    let expected = Cell::Text("東京".into());
    let mut data = Dataset::new("places", GeometryType::Point, vec![Field::new("name", FieldType::Text)]);
    data.push_next(Some(Geometry::Point(Coord::new(139.0, 35.0))), vec![Cell::Text("test".into())]);
    let (mut parts, _) = rustgis_data::io::shapefile_parts(&data).unwrap();
    let dbf = &mut parts.iter_mut().find(|(ext, _)| *ext == "dbf").unwrap().1;
    dbf[29] = 0;
    let row = u16::from_le_bytes([dbf[8], dbf[9]]) as usize;
    dbf[row + 1..row + 5].copy_from_slice(&[0x93, 0x8c, 0x8b, 0x9e]);
    let dbf = dbf.clone();
    std::fs::write(&dbf_path, &dbf).unwrap();

    let mut s = new_session(Project::default());
    for encoding in [json!(null), json!("UTF-8"), json!(" ")] {
        let mark = s.notice_mark();
        let added = s.run("layer.addData", &json!({"path": dbf_path, "encoding": encoding})).unwrap();
        let fallback = &s.project.table(added["id"].as_u64().unwrap() as u32).unwrap().dataset;
        assert_ne!(fallback.value(0, 0), &expected);
        let losses: Vec<_> = s.notices_since(mark).iter().filter(|n| n.loss().is_some()).collect();
        assert_eq!(losses.len(), 1, "{losses:?}");
        assert_eq!(losses[0].loss(), Some(LossCode::ChangedEncoding));
        assert!(losses[0].text.contains("name") && losses[0].text.contains("1 text"));
    }

    // An unusable declaration reports an assumption only when it must be consulted.
    std::fs::write(dbf_path.with_extension("cpg"), "x-unknown").unwrap();
    let mark = s.notice_mark();
    s.run("layer.addData", &json!({"path": dbf_path})).unwrap();
    assert_eq!(s.notices_since(mark).iter().filter(|n| n.loss() == Some(LossCode::AssumedEncoding)).count(), 1);
    let mark = s.notice_mark();
    let added = s.run("layer.addData", &json!({"path": dbf_path, "encoding": "CP932"})).unwrap();
    let error = s.run("layer.addData", &json!({"path": dbf_path, "encoding": "unknown"})).unwrap_err();
    assert!(error.contains("unsupported dBASE encoding") && error.contains("932"), "{error}");
    assert!(s.notices_since(mark).iter().all(|n| n.loss().is_none()));
    s.project.save(&project_path).unwrap();
    let reopened = Project::load(&project_path).unwrap();
    let decoded = &reopened.table(added["id"].as_u64().unwrap() as u32).unwrap().dataset;
    assert_eq!(decoded.value(0, 0), &expected);
    assert_eq!(decoded.dbf_encoding.as_deref(), Some("CP932"));

    // A conflicting .cpg in the archive also loses to the supplied code page.
    let zip =
        rustgis_data::zip::write(&parts.iter().map(|(ext, bytes)| (format!("places.{ext}"), bytes.clone())).collect::<Vec<_>>()).unwrap();
    let mut s = new_session(Project::default());
    let mark = s.notice_mark();
    s.run(
        "layer.addDataBytes",
        &json!({"fileName": "places.zip", "data": base64::engine::general_purpose::STANDARD.encode(&zip), "encoding": 932}),
    )
    .unwrap();
    let id = s.download_started();
    assert!(s.download_landed(id, dbf.clone()));
    s.run("layer.addDownload", &json!({"id": id, "url": "https://example.org/places.dbf", "encoding": 932})).unwrap();
    assert_eq!(s.map().layers[0].dataset.value(0, 0), &expected);
    assert_eq!(s.project.tables[0].dataset.value(0, 0), &expected);
    assert!(s.notices_since(mark).iter().all(|n| n.loss().is_none()));

    let (base, _) = serve_file(dbf, false);
    let mark = s.notice_mark();
    // A code page written as a decimal is the same code page; a fraction is no code page.
    let error = s.run("layer.addUrl", &json!({"url": format!("{base}/remote.DBF?download=1"), "encoding": 932.5})).unwrap_err();
    assert!(error.contains("unsupported dBASE encoding"), "{error}");
    let added = s.run("layer.addUrl", &json!({"url": format!("{base}/remote.DBF?download=1"), "encoding": 932.0})).unwrap();
    let table = s.project.table(added["id"].as_u64().unwrap() as u32).unwrap();
    assert_eq!(table.dataset.value(0, 0), &expected);
    assert!(s.notices_since(mark).iter().all(|n| n.loss().is_none() && !n.text.contains("encoding was ignored")));

    let (base, _) = serve_file(br#"{"type":"Point","coordinates":[1,2]}"#.to_vec(), false);
    let mark = s.notice_mark();
    s.run("layer.addUrl", &json!({"url": format!("{base}/point.geojson"), "encoding": "unknown"})).unwrap();
    let ignored: Vec<_> =
        s.notices_since(mark).iter().filter(|n| n.text == "encoding was ignored because the data has no Shapefile or dBASE text").collect();
    assert_eq!(ignored.len(), 1);
    assert_eq!(ignored[0].loss(), None);

    let mark = s.notice_mark();
    s.run("layer.addDataBytes", &json!({"fileName": "point.geojson", "data": base64::engine::general_purpose::STANDARD.encode(br#"{"type":"Point","coordinates":[1,2]}"#), "encoding": "unknown"})).unwrap();
    assert!(s.notices_since(mark).iter().any(|n| n.loss().is_none() && n.text.contains("encoding was ignored")));

    for (ext, bytes) in &parts {
        std::fs::write(dbf_path.with_extension(ext), bytes).unwrap();
    }
    let mut s = new_session(Project::default());
    let params = json!({"path": dbf_path.with_extension("shp"), "stream": true, "encoding": "Shift_JIS"});
    let read = rustgis_engine::cmd::reads::read_ahead(&mut s, "layer.addData", &params).unwrap();
    assert!(read.reads());
    let read = read.run(&rustgis_analysis::control::Control::new()).unwrap();
    rustgis_engine::cmd::reads::read_land(&mut s, read).unwrap();
    s.project.save(&project_path).unwrap();
    let reopened = Project::load(&project_path).unwrap();
    let source = reopened.maps[0].layers[0].source.as_ref().unwrap();
    let (decoded, report) = source.read_all().unwrap();
    assert_eq!(decoded.value(0, 0), &expected);
    assert!(report.messages.iter().all(|note| note.loss.is_none()));
}

/// A 2×2 grey TIFF with no GeoTIFF tags, written by hand (little-endian, one strip).
fn tagless_tiff() -> Vec<u8> {
    // (tag, type 3 = short / 4 = long, value)
    let entries: [(u16, u16, u32); 8] =
        [(256, 3, 2), (257, 3, 2), (258, 3, 8), (262, 3, 1), (273, 4, 110), (277, 3, 1), (278, 3, 2), (279, 4, 4)];
    let mut out = b"II*\0\x08\0\0\0".to_vec();
    out.extend((entries.len() as u16).to_le_bytes());
    for (tag, kind, value) in entries {
        out.extend(tag.to_le_bytes());
        out.extend(kind.to_le_bytes());
        out.extend(1u32.to_le_bytes());
        out.extend(value.to_le_bytes());
    }
    out.extend(0u32.to_le_bytes());
    out.extend([10, 20, 30, 40]);
    out
}
