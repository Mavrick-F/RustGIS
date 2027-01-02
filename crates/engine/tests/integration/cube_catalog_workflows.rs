use crate::common::new_session;
use crate::common::raster_fixture::strips_too_large;
use crate::range_server_fixture::{serve_ranges, serve_routes, small_stac_cube};
use rustgis_engine::{Project, Session};
use serde_json::{Value, json};

/// A static collection laid out by date (JAXA Earth's) as a data cube: no search, the period's
/// date folders read and each item's own file taken, with the scale and no-data in `je:rasters`,
/// on the time slider and in a trend; a document missing is told, and clean input tells nothing.
#[test]
fn a_static_collection_by_date_as_a_data_cube() {
    let (cog, _) = serve_ranges(rustgis_data::raster::cog::example(512, 256));
    let months = ["2023-12", "2024-01", "2024-02", "2024-03", "2024-04", "2024-05", "2024-06"];
    let item = |m: &str| {
        format!(
            r#"{{"type": "Feature", "id": "N00.00-N90.00", "collection": "jaxa.cube", "bbox": [0, 0, 90, 90], "geometry": null,
               "properties": {{"datetime": null, "start_datetime": "{m}-01T00:00:00.000000Z"}},
               "assets": {{"V": {{"href": "{cog}/{m}.tiff", "type": "image/tiff; application=geotiff",
                  "je:rasters": {{"dn2value": {{"slope": 0.5, "offset": 0.0}}, "dn": {{"nodata": 255.0, "error": [5.0]}}}}}}}}}}"#
        )
    };
    let catalog = |rel: &str, href: &str| format!(r#"{{"type": "Catalog", "links": [{{"rel": "{rel}", "href": "{href}"}}]}}"#);
    let children: Vec<String> = months.iter().map(|m| format!(r#"{{"rel": "child", "href": "./{m}/catalog.json"}}"#)).collect();
    let leak = |t: String| -> &'static str { Box::leak(t.into_boxed_str()) };
    let mut routes: Vec<(&'static str, String)> = vec![(
        "/c/collection.json",
        format!(
            r#"{{"type": "Collection", "id": "collection", "links": [{}], "summaries": {{"je:stac_date_format": ["YYYY-MM"], "je:cog_level_max": [1]}}}}"#,
            children.join(",")
        ),
    )];
    for m in months {
        routes.push((leak(format!("/c/{m}/catalog.json")), catalog("child", "./1/catalog.json")));
        routes.push((leak(format!("/c/{m}/1/catalog.json")), catalog("child", "./E000.00-E090.00/catalog.json")));
        routes.push((leak(format!("/c/{m}/1/E000.00-E090.00/catalog.json")), catalog("item", "./N00.00-N90.00.json")));
        if m != "2024-03" {
            routes.push((leak(format!("/c/{m}/1/E000.00-E090.00/N00.00-N90.00.json")), item(m)));
        }
    }
    let collection_doc = routes[0].1.clone();
    let url = format!("{}/c/collection.json", serve_routes(routes, 200));
    let cube = |start: &str, end: &str| json!({"url": url, "collection": "jaxa.cube", "asset": "V", "bbox": [10, 45, 11, 46], "start": start, "end": end, "range": [0, 50], "test": "original"});
    let mut s = new_session(Project::default());
    let mark = s.notice_mark();
    let r = s.run("stac.addCube", &cube("2024-01-01", "2024-02-29")).unwrap();
    assert_eq!((r["items"].as_u64(), r["tiles"].as_u64(), r["dates"].as_u64()), (Some(2), Some(1), Some(2)), "{r}");
    let said: Vec<String> = s.notices_since(mark).iter().map(|n| n.text.clone()).collect();
    assert!(!said.iter().any(|t| t.contains("couldn't be read")), "clean input tells no missing document: {said:?}");
    // Its codes for a failed retrieval draw as values on the map, and that is said.
    assert!(said.iter().any(|t| t.contains("2 file(s) mark failed retrievals with codes")), "{said:?}");
    assert!(!said.iter().any(|t| t.contains("left out, as their codes")), "codes read whole leave nothing out: {said:?}");
    let tile = &s.map().tiles[0];
    assert_eq!(tile.time_urls.len(), 2);
    // The range through je:rasters' slope, and a data cube's file (drawn in place in strips too).
    assert!(
        tile.time_urls[0].1.ends_with("/2024-01.tiff#range=0,100&cube=1"),
        "the range through je:rasters' slope: {}",
        tile.time_urls[0].1
    );
    // A document missing: its date is left out, and said.
    let mut gap = new_session(Project::default());
    let mark = gap.notice_mark();
    let r = gap.run("stac.addCube", &cube("2024-02-01", "2024-04-30")).unwrap();
    assert_eq!(r["dates"], 2, "{r}");
    let said: Vec<&str> = gap.notices_since(mark).iter().map(|n| n.text.as_str()).collect();
    assert!(said.iter().any(|t| t.contains("1 document(s) couldn't be read") && t.contains("jaxa.cube")), "{said:?}");
    // In a trend, a stored value that is a code for a failed retrieval is no value; the rest are
    // read through the slope. Pixel (x, y) stores (x + y) % 256, the same at every date.
    let t = s.run("cube.reduce", &json!({"url": url, "collection": "jaxa.cube", "asset": "V", "bbox": [10, 45, 11, 46], "start": "2024-04-01", "end": "2024-06-30", "stat": "mean"})).unwrap();
    let id = t["layers"][0].as_u64().or(t["layer"].as_u64()).unwrap() as u32;
    let data = s.map().layer(id).unwrap().raster.as_ref().unwrap().preview_ok("test fixture").cloned().unwrap();
    let at = |x: usize, y: usize| data.bands[0].data[y * data.width as usize + x];
    assert!(at(2, 3).is_nan(), "(2 + 3) is the code: {}", at(2, 3));
    assert_eq!(at(3, 3), 3.0, "6 through the slope");
    // Another collection's name, and collections that can't make a cube.
    let mut wrong = cube("2024-01-01", "2024-02-29");
    wrong["collection"] = json!("other");
    let e = new_session(Project::default()).run("stac.addCube", &wrong).unwrap_err();
    assert!(e.contains("holds jaxa.cube, not other"), "{e}");
    let plain = serve_routes(vec![("/s/collection.json", r#"{"type": "Collection", "links": []}"#.to_string())], 2);
    let mut other = cube("2024-01-01", "2024-02-29");
    other["url"] = json!(format!("{plain}/s/collection.json"));
    let e = new_session(Project::default()).run("stac.addCube", &other).unwrap_err();
    assert!(e.contains("laid out by date"), "{e}");
    let normal = serve_routes(
        vec![("/n/collection.json", r#"{"type": "Collection", "links": [], "summaries": {"je:stac_date_format": ["MM"]}}"#.to_string())],
        2,
    );
    other["url"] = json!(format!("{normal}/n/collection.json"));
    let e = new_session(Project::default()).run("stac.addCube", &other).unwrap_err();
    assert!(e.contains("no year"), "{e}");
    // Codes for a failed retrieval that can't be read whole: the item is left out, and said.
    let bad = item("2024-01").replace(r#""error": [5.0]"#, r#""error": [5.0, "x"]"#);
    let mut odd = vec![("/c/collection.json", collection_doc)];
    odd.push(("/c/2024-01/catalog.json", catalog("child", "./1/catalog.json")));
    odd.push(("/c/2024-01/1/catalog.json", catalog("child", "./E000.00-E090.00/catalog.json")));
    odd.push(("/c/2024-01/1/E000.00-E090.00/catalog.json", catalog("item", "./N00.00-N90.00.json")));
    odd.push(("/c/2024-01/1/E000.00-E090.00/N00.00-N90.00.json", bad));
    let odd_url = format!("{}/c/collection.json", serve_routes(odd, 20));
    let mut p = cube("2024-01-01", "2024-01-31");
    p["url"] = json!(odd_url);
    let e = new_session(Project::default()).run("stac.addCube", &p).unwrap_err();
    assert!(e.contains("1 item(s) left out, as their codes for a failed retrieval"), "{e}");
}

/// A STAC collection's band as a data cube on the time slider (#559), from a local API: a tile
/// layer per grid tile, each a file per date; the slider on over their dates; a fixed range in the
/// band's own units, through its scale; a tile with no date in the window drawn as nothing.
#[test]
fn a_stac_data_cube_on_the_time_slider() {
    let (cog, _) = serve_ranges(rustgis_data::raster::cog::example(512, 256));
    let item = |id: &str, tile: &str, date: &str, band: bool| {
        let asset = if band {
            format!(
                r#""NDVI": {{"href": "{cog}/{id}.tif", "type": "image/tiff; application=geotiff; profile=cloud-optimized", "eo:bands": [{{"scale": 0.0001}}]}}"#
            )
        } else {
            format!(r#""EVI": {{"href": "{cog}/{id}.tif"}}"#)
        };
        format!(
            r#"{{"type": "Feature", "id": "{id}", "collection": "cube", "bbox": [10, 45, 11, 46], "geometry": null,
               "properties": {{"datetime": "{date}T00:00:00Z", "bdc:tiles": ["{tile}"]}}, "assets": {{{asset}}}}}"#
        )
    };
    let features = [
        item("a1", "T1", "2024-01-01", true),
        item("a2", "T1", "2024-01-17", true),
        item("b1", "T2", "2024-01-01", true),
        item("b2", "T2", "2024-01-01", true),
        item("c1", "T3", "2024-01-17", false),
    ]
    .join(",");
    let base = serve_routes(vec![("/v1/search", format!(r#"{{"type": "FeatureCollection", "features": [{features}]}}"#))], 4);
    let api = format!("{base}/v1");
    let mut s = new_session(Project::default());
    let r = s
        .run(
            "stac.addCube",
            &json!({"url": api, "collection": "cube", "asset": "ndvi", "bbox": [10, 45, 11, 46], "start": "2024-01-01", "end": "2024-01-31", "range": [0, 0.9]}),
        )
        .unwrap();
    assert_eq!(
        (r["items"].as_u64(), r["tiles"].as_u64(), r["dates"].as_u64(), r["layers"].as_u64(), r["skipped"].as_u64()),
        (Some(5), Some(2), Some(2), Some(2), Some(1)),
        "{r}"
    );
    assert_eq!(r["duplicates"], 1, "the second item of T2 on 2024-01-01 is left out and counted");
    assert!(!s.notices.iter().any(|n| n.text.contains("failed retrievals")), "no codes, no notice of them");
    assert!(
        s.registry.get("stac.addCube").is_some_and(|c| c.effects.contains(rustgis_engine::policy::Effect::Network)),
        "a network command: a plugin needs the network permission to run it"
    );
    // An end given as a year or a month takes all of it: "end": "2024-01" reaches 31 January.
    // Read as 1 January, it would be before this start and refused.
    let mut by_month = new_session(Project::default());
    let r2 = by_month
        .run(
            "stac.addCube",
            &json!({"url": api, "collection": "cube", "asset": "ndvi", "bbox": [10, 45, 11, 46], "start": "2024-01-15", "end": "2024-01"}),
        )
        .unwrap();
    assert_eq!(r2["dates"], 2, "an end given as a year or a month reaches its last day: {r2}");
    // A slider already on takes the cube's dates in: one over other dates gains these two.
    let mut busy = new_session(Project::default());
    busy.run("time.set", &json!({"dates": ["2023-06-01", "2023-07-01"]})).unwrap();
    busy.run(
        "stac.addCube",
        &json!({"url": api, "collection": "cube", "asset": "ndvi", "bbox": [10, 45, 11, 46], "start": "2024-01-01", "end": "2024-01-31"}),
    )
    .unwrap();
    assert_eq!(busy.run("time.info", &Value::Null).unwrap()["steps"], 4, "the slider takes the cube's dates in");
    let tiles = s.map().tiles.clone();
    assert_eq!(tiles.len(), 2);
    let t1 = tiles.iter().find(|t| t.name.ends_with("T1")).unwrap();
    let t2 = tiles.iter().find(|t| t.name.ends_with("T2")).unwrap();
    // A file per date (the first item of a tile and day), the range in stored values (0.9 / 0.0001).
    assert_eq!(t1.time_urls.len(), 2);
    assert_eq!(t2.time_urls.len(), 1);
    assert!(t1.time_urls.iter().all(|(_, u)| u.ends_with("#range=0,9000&cube=1")), "{:?}", t1.time_urls);
    assert!(t2.time_urls[0].1.contains("/b1.tif"));
    // The slider: on, over the two dates; at the first, both tiles draw.
    assert_eq!(s.run("time.info", &Value::Null).unwrap()["steps"], 2);
    assert!(t1.draws() && t2.draws() && t1.url.contains("/a1.tif"));
    // The second date: T1's second file; T2 has none then and draws nothing.
    s.run("time.goTo", &json!({"step": 1})).unwrap();
    let t1 = s.map().tiles.iter().find(|t| t.name.ends_with("T1")).unwrap();
    let t2 = s.map().tiles.iter().find(|t| t.name.ends_with("T2")).unwrap();
    assert!(t1.url.contains("/a2.tif") && t1.draws(), "{}", t1.url);
    assert!(!t2.draws());
    // Saved and opened again, each tile's dates and the slider's step come back.
    let text = serde_json::to_string(&s.project).unwrap();
    let mut t = new_session(Project::default());
    t.run("project.openText", &json!({"text": text})).unwrap();
    let again = t.map().tiles.iter().find(|x| x.name.ends_with("T1")).unwrap();
    assert_eq!(again.time_urls.len(), 2);
    assert!(again.url.contains("/a2.tif"), "{}", again.url);
    // T2, with no file at that step, draws nothing from the start: opening takes the window.
    assert!(!t.map().tiles.iter().find(|x| x.name.ends_with("T2")).unwrap().draws());
    for bad in [
        json!({"url": api, "asset": "ndvi", "start": "2024-01-01", "end": "2024-01-31"}),
        json!({"url": api, "collection": "cube", "start": "2024-01-01", "end": "2024-01-31"}),
        json!({"url": api, "collection": "cube", "asset": "ndvi", "start": "2024-02-01", "end": "2024-01-01"}),
        json!({"url": api, "collection": "cube", "asset": "ndvi", "start": "2024-01-01", "end": "2024-01-31", "range": [1, 0]}),
        json!({"url": api, "collection": "cube", "asset": "ndvi", "start": "June", "end": "2024-01-31"}),
        json!({"url": api, "collection": "cube", "asset": "ndvi", "start": "2024-01-01", "end": "2024-01-31", "range": ["a", 0, 1]}),
        json!({"url": api, "collection": "cube", "asset": "ndvi", "start": "2024-01-01", "end": "2024-01-31", "range": [0, "x", 1]}),
    ] {
        assert!(s.run("stac.addCube", &bad).is_err(), "{bad}");
    }
    // A file read whole (a GeoTIFF that can't be read in place, even as a data cube's) can't
    // follow the slider: the cube is refused, and what it added is taken back, the view its first
    // tile framed included.
    let (file, _) = serve_ranges(strips_too_large());
    let one = format!(
        r#"{{"type": "Feature", "id": "p1", "collection": "cube", "bbox": [10, 45, 11, 46], "geometry": null,
           "properties": {{"datetime": "2024-01-01T00:00:00Z", "bdc:tiles": ["P"]}}, "assets": {{"NDVI": {{"href": "{file}/p.tif"}}}}}}"#
    );
    let first = item("q1", "A", "2024-01-01", true);
    let plain_api = serve_routes(vec![("/v1/search", format!(r#"{{"type": "FeatureCollection", "features": [{first},{one}]}}"#))], 2);
    s.zoom_to(&rustgis_geom::Extent::new(-60.0, -30.0, -50.0, -20.0));
    let (tiles, layers) = (s.map().tiles.len(), s.map().layers.len());
    let (camera, time) = (s.map().camera, s.map().time.clone());
    let e = s
        .run(
            "stac.addCube",
            &json!({"url": format!("{plain_api}/v1"), "collection": "cube", "asset": "ndvi", "bbox": [10, 45, 11, 46], "start": "2024-01-01", "end": "2024-01-31"}),
        )
        .unwrap_err();
    // Downloaded whole as such a file is, it can't be read (its strips are past the bytes).
    assert!(e.contains("/p.tif"), "{e}");
    assert_eq!((s.map().tiles.len(), s.map().layers.len()), (tiles, layers));
    // The view tile A framed and the slider are put back too.
    assert_eq!(s.map().camera, camera);
    assert_eq!(s.map().time, time);
    // Files stored at another scale partway: one range can't fit them all, so it's refused.
    let rescaled = |id: &str, date: &str, scale: f64| {
        format!(
            r#"{{"type": "Feature", "id": "{id}", "collection": "cube", "bbox": [10, 45, 11, 46], "geometry": null,
               "properties": {{"datetime": "{date}T00:00:00Z", "bdc:tiles": ["T1"]}},
               "assets": {{"NDVI": {{"href": "{cog}/{id}.tif", "type": "image/tiff; profile=cloud-optimized", "eo:bands": [{{"scale": {scale}}}]}}}}}}"#
        )
    };
    let two = [rescaled("r1", "2024-01-01", 0.0001), rescaled("r2", "2024-01-17", 0.001)].join(",");
    let rescaled_api = serve_routes(vec![("/v1/search", format!(r#"{{"type": "FeatureCollection", "features": [{two}]}}"#))], 2);
    let e = s
        .run(
            "stac.addCube",
            &json!({"url": format!("{rescaled_api}/v1"), "collection": "cube", "asset": "ndvi", "bbox": [10, 45, 11, 46], "start": "2024-01-01", "end": "2024-01-31", "range": [0, 0.9]}),
        )
        .unwrap_err();
    assert!(e.contains("same scale and offset"), "{e}");
    // Files behind the Planetary Computer's signed addresses are refused by `cmd::stac`'s own tests: a local API is never it.
}

/// A STAC cube read off the window (#2008) adds what the command adds where it is called, though
/// the map's view and slider changed while it was read; one that can't be added leaves the map alone.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_stac_cube_read_off_the_window_is_the_one_read_here() {
    use rustgis_analysis::control::Control;
    let (files, _) = serve_ranges(rustgis_data::raster::cog::example(512, 256));
    let p = small_stac_cube(&files, ".tif");
    let mut here = new_session(Project::default());
    let answer = here.run("stac.addCube", &p).unwrap();
    assert_eq!((answer["tiles"].as_u64(), answer["dates"].as_u64(), answer["rangeFrom"].as_str()), (Some(2), Some(2), Some("sample")));
    let mut s = new_session(Project::default());
    let read = rustgis_engine::cmd::reads::read_ahead(&mut s, "stac.addCube", &p).unwrap().run(&Control::new()).unwrap();
    assert!(s.map().tiles.is_empty(), "nothing is added before it lands");
    s.run("time.set", &json!({"dates": ["2023-01-01"]})).unwrap();
    assert_eq!(rustgis_engine::cmd::reads::read_land(&mut s, read).unwrap(), answer);
    let layers = |s: &Session| s.map().tiles.iter().map(|t| (t.name.clone(), t.time_urls.clone())).collect::<Vec<_>>();
    assert_eq!(layers(&s), layers(&here));
    assert_eq!(s.run("time.info", &Value::Null).unwrap()["steps"], 3, "the slider keeps its own date");
    // A file that isn't cloud-optimised is refused from its header, not downloaded whole.
    let (plain, _) = serve_ranges(b"not a GeoTIFF at all".repeat(64));
    let mut bad = small_stac_cube(&plain, ".tif");
    bad["range"] = json!([0, 1]);
    let before = layers(&s);
    let read = rustgis_engine::cmd::reads::read_ahead(&mut s, "stac.addCube", &bad).unwrap().run(&Control::new());
    let failed = read.and_then(|read| rustgis_engine::cmd::reads::read_land(&mut s, read)).unwrap_err();
    assert!(failed.contains("T1-2024-01-01.tif"), "{failed}");
    assert_eq!(layers(&s), before);
    // Addresses that don't name a GeoTIFF, found to be ones as they are read.
    let unnamed = small_stac_cube(&files, "");
    let mut s = new_session(Project::default());
    let read = rustgis_engine::cmd::reads::read_ahead(&mut s, "stac.addCube", &unnamed).unwrap().run(&Control::new()).unwrap();
    assert_eq!(rustgis_engine::cmd::reads::read_land(&mut s, read).unwrap()["tiles"], 2);
    assert_eq!((s.map().tiles.len(), s.take_url_requests().len()), (2, 0));
    // Tile layers added while it was read leave room for one of its two: none lands.
    let mut full = new_session(Project::default());
    let read = rustgis_engine::cmd::reads::read_ahead(&mut full, "stac.addCube", &p).unwrap().run(&Control::new()).unwrap();
    for i in 1..rustgis_map::tiles::MAX_TILE_LAYERS {
        full.run("map.addTiles", &json!({"url": format!("https://o{i}.example.com/{{z}}/{{x}}/{{y}}.png"), "overlay": true})).unwrap();
    }
    let before = layers(&full);
    let refused = rustgis_engine::cmd::reads::read_land(&mut full, read).unwrap_err();
    assert!(refused.contains("at most 32 tile layers"), "{refused}");
    assert_eq!(layers(&full), before);
}

/// A server that drops every connection once its request is in, and a signal for each request.
#[cfg(not(target_arch = "wasm32"))]
fn serve_dropping_all() -> (String, std::sync::mpsc::Receiver<()>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                let mut buf = [0u8; 4096];
                let _ = std::io::Read::read(&mut stream, &mut buf);
                // Sent before the connection drops, so a read that has failed has been counted.
                let _ = tx.send(());
            }
        })
        .unwrap();
    (base, rx)
}

/// Whether a header whose connection dropped (#2886) is asked for again once `add` runs: the
/// requests made before it are let go, and one is waited for after it.
#[cfg(not(target_arch = "wasm32"))]
fn asked_again_after(asked: &std::sync::mpsc::Receiver<()>, add: impl FnOnce()) -> bool {
    while asked.try_recv().is_ok() {}
    add();
    asked.recv_timeout(std::time::Duration::from_secs(3)).is_ok()
}

/// A cube's file whose header's connection dropped each time (#2886) is asked for again when the
/// app adds it again (a plugin's command, off the frame), as one the command line adds is.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_cube_file_whose_header_dropped_is_read_again_when_added_off_the_frame() {
    let (base, asked) = serve_dropping_all();
    let url = format!("{base}/dropped-cube.tif");
    let e = rustgis_engine::render::rustgis_tiles::cog::info_blocking(&url).err().unwrap_or_default();
    assert!(e.contains("the connection dropped"), "{e}");
    let mut s = new_session(Project::default());
    let again = asked_again_after(&asked, || {
        s.run_leaving_downloads("layer.addUrl", &json!({"url": url, "cube": true})).unwrap();
    });
    assert!(again, "the header wasn't asked for again");
}

/// A dated address's file whose header's connection dropped (#2886) is asked for again when the
/// app adds the address again off the frame: the file of the date shown, not the template.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_dated_file_whose_header_dropped_is_read_again_when_added_off_the_frame() {
    let (base, asked) = serve_dropping_all();
    let files: Vec<_> = (2020..=2021).map(|year| format!("{base}/{year}.tif")).collect();
    let reads: Vec<_> = files
        .iter()
        .cloned()
        .map(|file| {
            std::thread::Builder::new()
                .spawn(move || rustgis_engine::render::rustgis_tiles::cog::info_blocking(&file).err().unwrap_or_default())
                .unwrap()
        })
        .collect();
    for read in reads {
        let e = read.join().unwrap();
        assert!(e.contains("the connection dropped"), "{e}");
    }
    let mut s = new_session(Project::default());
    let again = asked_again_after(&asked, || {
        s.run_leaving_downloads("layer.addUrl", &json!({"url": format!("{base}/{{date:YYYY}}.tif"), "start": 2020, "end": 2021})).unwrap();
    });
    assert!(again, "the shown date's header wasn't asked for again");
}

/// A data cube's file (`"cube": true`) is a tile layer, and stays one when its project opens
/// again: its address keeps the marker, which the migration respects.
#[test]
fn a_data_cubes_file_stays_a_tile_layer_when_its_project_reopens() {
    let (base, _) = serve_ranges(rustgis_data::raster::cog::example(512, 256));
    let mut s = new_session(Project::default());
    let r = s.run("layer.addUrl", &json!({"url": format!("{base}/cube-2020.tif"), "cube": true})).unwrap();
    assert_eq!(r["kind"], "cog", "{r}");
    assert_eq!(s.map().tiles.len(), 1);
    assert!(s.map().tiles[0].url.ends_with("#cube=1"), "{}", s.map().tiles[0].url);
    let text = serde_json::to_string(&s.project).unwrap();
    let mut t = new_session(Project::default());
    t.run("project.openText", &json!({"text": text})).unwrap();
    assert_eq!((t.map().tiles.len(), t.map().layers.iter().filter(|l| l.raster.is_some()).count()), (1, 0));
}

/// A STAC collection's band summarised over time, read in place as for a trend: each file's own
/// scale and offset taken, the whole period or a month at a time.
#[test]
fn a_stac_collection_summarised_over_time() {
    let (cog, _) = serve_ranges(rustgis_data::raster::cog::example(512, 256));
    let dates = ["2024-01-01", "2024-01-17", "2024-02-02", "2024-02-18", "2024-03-05", "2024-03-21"];
    let features: Vec<String> = dates
        .iter()
        .enumerate()
        .map(|(k, d)| {
            format!(
                r#"{{"type": "Feature", "id": "n{k}", "collection": "mod", "bbox": [10, 45, 11, 46], "geometry": null,
                   "properties": {{"datetime": "{d}T00:00:00Z"}},
                   "assets": {{"NDVI": {{"href": "{cog}/n{k}.tif", "eo:bands": [{{"scale": {}, "offset": {}}}]}}}}}}"#,
                (k + 1) as f64 * 1e-4,
                k as f64 * 0.01
            )
        })
        .collect();
    let search = format!(r#"{{"type": "FeatureCollection", "features": [{}]}}"#, features.join(","));
    let api = format!("{}/v1", serve_routes(vec![("/v1/search", search)], 8));
    let mut s = new_session(Project::default());
    let mut run = |by: &str| {
        let p = json!({"url": api, "collection": "mod", "asset": "NDVI", "bbox": [10, 45, 11, 46], "start": "2024-01-01", "end": "2024-03", "stat": "mean", "by": by});
        let r = s.run("cube.reduce", &p).unwrap();
        let ids: Vec<u32> = r["layers"].as_array().unwrap().iter().map(|v| v.as_u64().unwrap() as u32).collect();
        ids.iter()
            .map(|id| s.map().layer(*id).unwrap().raster.as_ref().unwrap().preview_ok("test fixture").cloned().unwrap())
            .collect::<Vec<_>>()
    };
    // Pixel (x, y) stores (x + y) % 256; date k reads it at a scale of k + 1 ten-thousandths and
    // an offset of k hundredths, so dates k0 to k1 average to (k0 + k1 + 2) / 2 ten-thousandths
    // of it plus (k0 + k1) / 2 hundredths.
    let mean = |x: usize, y: usize, k0: usize, k1: usize| {
        ((x + y) % 256) as f64 * (k0 + k1 + 2) as f64 / 2.0 * 1e-4 + (k0 + k1) as f64 / 2.0 * 0.01
    };
    let whole = run("all");
    assert_eq!(whole.len(), 1);
    assert_eq!((whole[0].width, whole[0].height), (512, 512), "the area on the full images' grid");
    let months = run("month");
    assert_eq!(months.len(), 3, "January, February and March");
    for (x, y) in [(10, 20), (300, 100), (0, 0), (511, 511)] {
        let at = y * 512 + x;
        let got = f64::from(whole[0].bands[0].data[at]);
        assert!((got - mean(x, y, 0, 5)).abs() < 1e-4, "({x}, {y}): {got} vs {}", mean(x, y, 0, 5));
        for (m, (k0, k1)) in [(0, 1), (2, 3), (4, 5)].into_iter().enumerate() {
            let got = f64::from(months[m].bands[0].data[at]);
            assert!((got - mean(x, y, k0, k1)).abs() < 1e-4, "month {m} ({x}, {y}): {got} vs {}", mean(x, y, k0, k1));
        }
    }
}
