use crate::common::is_warning;
use crate::common::layer_fixtures::area_review_fixture;
use crate::common::new_session;
use crate::common::raster_fixture::multiband_tiff;
use crate::range_server_fixture::serve_limited as serve;
use crate::range_server_fixture::{serve_files, serve_routes};
use rustgis_engine::{Project, Session};
use serde_json::{Value, json};

/// Identify asks and reads the tile layers in the drawing order, a higher depth priority on top
/// (#2488): a WMS layer drawn over the feature found is asked even when another, earlier in the
/// tile list, is drawn under it.
#[test]
fn identify_asks_the_wms_layer_drawn_over_a_layer_of_higher_priority() {
    const WMS: &str = r#"<WMS_Capabilities version="1.3.0" xmlns="http://www.opengis.net/wms" xmlns:xlink="http://www.w3.org/1999/xlink">
<Service><Title>Test WMS</Title></Service>
<Capability><Request><GetMap><Format>image/png</Format><DCPType><HTTP><Get><OnlineResource xlink:href="https://maps.example.com/wms?"/></Get></HTTP></DCPType></GetMap>
<GetFeatureInfo><Format>application/geo+json</Format><DCPType><HTTP><Get><OnlineResource xlink:href="https://maps.example.com/info?"/></Get></HTTP></DCPType></GetFeatureInfo></Request>
<Layer queryable="1"><Title>Root</Title><CRS>EPSG:3857</CRS><Layer><Name>roads</Name><Title>Roads</Title></Layer><Layer><Name>rails</Name><Title>Rails</Title></Layer></Layer></Capability></WMS_Capabilities>"#;
    let square = |x: f64| {
        format!(
            r#"{{"type":"FeatureCollection","features":[{{"type":"Feature","properties":{{}},"geometry":{{"type":"Polygon","coordinates":[[[{x},46],[{e},46],[{e},47],[{x},47],[{x},46]]]}}}}]}}"#,
            e = x + 1.0
        )
    };
    let mut s = new_session(Project::default());
    // Area holds the click; Empty, added last and so first in the list, doesn't.
    s.run("layer.addDataText", &json!({"fileName": "area.geojson", "text": square(8.0), "name": "Area"})).unwrap();
    s.run("layer.addDataText", &json!({"fileName": "empty.geojson", "text": square(20.0), "name": "Empty"})).unwrap();
    for layer in ["roads", "rails"] {
        s.run("service.add", &json!({"url": "https://maps.example.com/wms", "layer": layer, "text": WMS})).unwrap();
    }
    let id = |s: &Session, name: &str| s.map().layer_by_name(name).map(|l| l.id);
    let (area, empty) = (id(&s, "Area"), id(&s, "Empty"));
    // Roads, first in the tile list, over Empty; Rails over Area.
    let m = s.map_mut();
    m.tiles.sort_by_key(|t| t.name != "Roads");
    m.tiles.iter_mut().for_each(|t| t.over = if t.name == "Roads" { empty } else { area });
    s.run("map.goToXY", &json!({"lon": 8.5, "lat": 46.5, "scale": 10000})).unwrap();
    let identify = |s: &mut Session, mode: &str| s.run("identify", &json!({"lon": 8.5, "lat": 46.5, "mode": mode})).unwrap();
    let asked = |v: &Value| -> Vec<String> {
        v["featureInfo"].as_array().into_iter().flatten().map(|a| a["tileLayer"].as_str().unwrap_or_default().to_string()).collect()
    };
    // As listed, Empty and Roads are drawn over Area: topmost finds Area and asks Roads.
    let v = identify(&mut s, "topmost");
    assert_eq!((v["layer"].clone(), asked(&v)), (json!("Area"), vec!["Roads".to_string()]), "{v}");
    assert_eq!(asked(&identify(&mut s, "visible")), ["Roads", "Rails"]);
    // A higher priority draws Area, and Rails over it, on top: Rails is the one asked.
    s.run("layer.priority", &json!({"layer": "Area", "value": 1})).unwrap();
    let v = identify(&mut s, "topmost");
    assert_eq!((v["layer"].clone(), asked(&v)), (json!("Area"), vec!["Rails".to_string()]), "{v}");
    assert_eq!(asked(&identify(&mut s, "visible")), ["Rails", "Roads"]);
}

/// A tool's classified loss reaches the session in ordinary and batch runs. Its history
/// still holds the notice as text, and a feature with matching attributes needs no warning.
#[test]
fn tool_result_reports_classified_attribute_loss() {
    use rustgis_data::{Dataset, Feature, Geometry, GeometryType, Value as FieldValue, loss::LossCode};
    for batch in [false, true] {
        for extra in [false, true] {
            let mut s = new_session(Project::default());
            let mut ds = Dataset::new("Sites", GeometryType::Point, Vec::new());
            ds.features = vec![Feature::new(
                1,
                Some(Geometry::Point(rustgis_geom::Coord::new(1.0, 2.0))),
                if extra { vec![FieldValue::Int(7)] } else { Vec::new() },
            )]
            .into();
            if batch {
                let mut second = ds.clone();
                second.name = "More sites".into();
                second.features.push_row(Feature::new(
                    2,
                    Some(Geometry::Point(rustgis_geom::Coord::new(2.0, 3.0))),
                    if extra { vec![FieldValue::Int(8)] } else { Vec::new() },
                ));
                s.map_mut().add_dataset(second);
            }
            s.map_mut().add_dataset(ds);
            let mark = s.notice_mark();
            if batch {
                let result =
                    s.run("gp.batch", &json!({"tool": "repairGeometry", "inputs": ["Sites", "More sites"], "params": {}})).unwrap();
                assert_eq!(result["succeeded"], 2);
            } else {
                s.run("gp.run", &json!({"tool": "repairGeometry", "params": {"input": "Sites"}})).unwrap();
            }
            let notices: Vec<_> = s.notices_since(mark).iter().filter(|n| n.loss() == Some(LossCode::DroppedExtraAttributes)).collect();
            assert_eq!(notices.len(), usize::from(extra), "batch {batch}");
            if batch && extra {
                let text = &notices[0].text;
                assert!(text.contains("2 loss report(s)") && text.contains("1 feature had") && text.contains("2 features had"), "{text}");
            }
            assert!(notices.iter().all(|n| is_warning(&s, n) && n.text.contains("extra values")));
            assert_eq!(s.project.gp_history.iter().any(|r| r.messages.iter().any(|m| m.contains("extra values"))), extra);
        }
    }
}

/// Rejecting a service download without its source address leaves its bytes available for retry.
#[test]
fn service_downloads_require_a_url_before_consuming_bytes() {
    for coverage in [false, true] {
        let mut s = new_session(Project::default());
        let bytes = if coverage {
            multiband_tiff(1, 1, &[vec![1.0]], (0.0, 0.0), 1.0, None)
        } else {
            br#"{"type":"FeatureCollection","features":[{"type":"Feature","properties":{},"geometry":{"type":"Point","coordinates":[0,0]}}]}"#.to_vec()
        };
        let id = s.download_started();
        assert!(s.download_landed(id, bytes));
        let mut params = json!({"id": id, "service": !coverage, "coverage": coverage, "name": "Downloaded"});
        for url in [None, Some(json!(null)), Some(json!("")), Some(json!("  "))] {
            if let Some(url) = url {
                params["url"] = url;
            }
            assert!(s.run("layer.addDownload", &params).unwrap_err().contains("url is required"));
            assert!(s.map().layers.is_empty());
        }
        params["url"] = json!("https://example.org/service");
        let result = s.run("layer.addDownload", &params).unwrap();
        let layer = s.map().layer(result["layer"].as_u64().unwrap() as u32).unwrap();
        assert_eq!(layer.dataset.source.as_deref(), Some("https://example.org/service"));
    }
}

#[test]
fn area_review_project_info_retains_label_expression() {
    let (mut session, id) = area_review_fixture();
    session.map_mut().layer_mut(id).unwrap().labels.enabled = true;
    session.map_mut().layer_mut(id).unwrap().labels.default.by.text = Some("$area".into());
    let info = session.run("info.project", &json!({})).unwrap();
    assert_eq!(info["layers"][0]["labels"], "$area", "{info}");
}

#[test]
fn area_review_attribute_edits_keep_retained_display_expressions() {
    let (mut session, id) = area_review_fixture();
    session.map_mut().layer_mut(id).unwrap().definition_query = Some("$area > 0 AND n = 1".into());
    session.run("edit.setValue", &json!({"layer":id,"row":1,"field":"n","value":3})).unwrap();
    assert_eq!(session.map().layer(id).unwrap().visible_rows(), [true, false]);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn area_service_refresh_retains_expressions_and_reports_unavailable_values() {
    use crate::ogc_server::{ITEMS, Server};
    let server = Server::group_fixture();
    let feature = |n: i32, ring: Value| json!({"type":"Feature","properties":{"n":n},"geometry":{"type":"Polygon","coordinates":[ring]}});
    let clean = json!([[0, 0], [1, 0], [1, 1], [0, 0]]);
    let bad = json!([[-180, 90], [180, 90], [-90, -90], [90, -80], [-180, 90]]);
    server.set(ITEMS, &json!({"type":"FeatureCollection","features":[feature(1,clean.clone())]}).to_string());
    let mut session = new_session(Project::default());
    session.run("service.import", &json!({"url":server.root()})).unwrap();
    let id = session.map().layer_by_name("Places").unwrap().id;
    let layer = session.map_mut().layer_mut(id).unwrap();
    layer.definition_query = Some("$area > 0 AND n = 1".into());
    layer.labels.default.by.text = Some("$area".into());
    layer.display_filters.push(rustgis_map::effects::DisplayFilter {
        name: "area".into(),
        where_: "$area > 0".into(),
        min_scale: None,
        max_scale: None,
    });
    server.set(ITEMS, &json!({"type":"FeatureCollection","features":[feature(1,clean),feature(2,bad)]}).to_string());
    let mark = session.notice_mark();
    session.run("service.refresh", &json!({"layer":id})).unwrap();
    let layer = session.map().layer(id).unwrap();
    assert!(layer.definition_query.is_some() && layer.labels.default.by.text.is_some());
    assert_eq!(layer.display_filters.len(), 1);
    assert_eq!(layer.visible_rows(), [true, false]);
    assert_eq!(session.notices_since(mark).iter().filter(|notice| notice.text.contains("1 ring(s) in 1 feature(s)")).count(), 1);
}

/// PDOK's Locatieserver as the geocoder (a local server answering as it does): places found by
/// name, a table's Dutch addresses turned into points, and the answers' entries without a usable
/// point counted in a notice (and no notice when every entry has one).
#[test]
fn geocoding_with_the_locatieserver() {
    use rustgis_engine::render::rustgis_tiles::geocode::Geocoder;
    let clean = br#"{"response":{"numFound":2,"start":0,"docs":[
        {"weergavenaam":"Damrak 1, 1012LG Amsterdam","centroide_ll":"POINT(4.89803846 52.37714446)"},
        {"weergavenaam":"Damrak, Amsterdam","centroide_ll":"POINT(4.89580599 52.37513402)"}]}}"#;
    let lossy = br#"{"response":{"numFound":2,"start":0,"docs":[
        {"weergavenaam":"Coolsingel, Rotterdam","centroide_ll":"POINT(4.4795)"},
        {"weergavenaam":"Coolsingel 40, 3011AD Rotterdam","centroide_ll":"POINT(4.47920127 51.92272076)"}]}}"#;
    let nothing = br#"{"response":{"numFound":0,"start":0,"docs":[]}}"#;
    // Each request's path and query exactly as the Locatieserver kind builds them.
    let path = |q: &str, limit: usize| {
        let g = Geocoder::new(Some("locatieserver"), Some("http://127.0.0.1")).unwrap();
        g.url(q, limit).trim_start_matches("http://127.0.0.1").to_string()
    };
    let (base, asked) = serve_files(vec![
        (path("Damrak 1, Amsterdam", 5), clean.to_vec()),
        (path("Damrak 1, Amsterdam", 1), clean.to_vec()),
        (path("Coolsingel 40, Rotterdam", 1), lossy.to_vec()),
        (path("Nergensstraat 9, Nergenshuizen", 1), nothing.to_vec()),
        (path("Kapot", 5), br#"{"response":{"docs":[{"weergavenaam":"x","centroide_ll":"POINT(x y)"}]}}"#.to_vec()),
    ]);
    let url = format!("{base}/free");
    // Each with its code: the places are left out of what the geocoder found.
    let left_out = |s: &Session| {
        s.notices
            .iter()
            .filter(|n| n.text.contains("no usable position"))
            .inspect(|n| assert_eq!(n.loss(), Some(rustgis_data::loss::LossCode::DroppedFeature), "{}", n.text))
            .map(|n| n.text.clone())
            .collect::<Vec<_>>()
    };
    let mut s = new_session(Project::default());
    let r = s.run("map.findPlace", &json!({"query": "Damrak 1, Amsterdam", "provider": "locatieserver", "url": url})).unwrap();
    assert_eq!(r["count"], 2, "{r}");
    assert_eq!(r["places"][0]["name"], "Damrak 1, 1012LG Amsterdam");
    assert_eq!((r["places"][0]["lon"].as_f64(), r["places"][0]["lat"].as_f64()), (Some(4.89803846), Some(52.37714446)));
    // The camera went to the first place, longitude and latitude the right way round.
    let c = s.map().to_lonlat(s.map().camera.center).unwrap();
    assert!((c.x - 4.898).abs() < 0.01 && (c.y - 52.377).abs() < 0.01, "{c:?}");
    assert!(left_out(&s).is_empty(), "a clean answer leaves nothing out: {:?}", left_out(&s));
    // A table of Dutch addresses: one found, one found after an entry without a usable point
    // (counted), one not found.
    let csv = "id,street,city\n1,Damrak 1,Amsterdam\n2,Coolsingel 40,Rotterdam\n3,Nergensstraat 9,Nergenshuizen\n";
    s.run("layer.addDataText", &json!({"fileName": "adressen.csv", "text": csv})).unwrap();
    let r = s
        .run("layer.geocode", &json!({"table": "adressen", "address": ["street", "city"], "provider": "locatieserver", "url": url}))
        .unwrap();
    assert_eq!((r["matched"].as_u64(), r["unmatched"].as_u64()), (Some(2), Some(1)), "{r}");
    let l = s.map().layer_by_name("adressen (geocoded)").unwrap();
    let points: Vec<_> = l.dataset.features.iter().map(|f| f.geometry.clone()).collect();
    assert_eq!(points[0], Some(rustgis_data::Geometry::Point(rustgis_geom::Coord::new(4.89803846, 52.37714446))));
    assert_eq!(points[1], Some(rustgis_data::Geometry::Point(rustgis_geom::Coord::new(4.47920127, 51.92272076))));
    assert_eq!(points[2], None);
    let geocoded = l.dataset.field_index("geocoded").unwrap();
    assert_eq!(l.dataset.value(1, geocoded).to_string(), "Coolsingel 40, 3011AD Rotterdam");
    assert_eq!(left_out(&s).len(), 1, "one notice for the run: {:?}", left_out(&s));
    assert!(left_out(&s)[0].starts_with("1 of the geocoder's places"), "{:?}", left_out(&s));
    // An answer whose every place is unusable is an error, not "nothing found"; a query longer
    // than the Locatieserver takes isn't sent cut short.
    let e = s.run("map.findPlace", &json!({"query": "Kapot", "provider": "locatieserver", "url": url})).unwrap_err();
    assert!(e.contains("none with a usable position"), "{e}");
    let e = s.run("map.findPlace", &json!({"query": "a".repeat(401), "provider": "locatieserver", "url": url})).unwrap_err();
    assert!(e.contains("up to 400"), "{e}");
    // Every request asked the Locatieserver's search, for the kinds of place it is given.
    let asked = asked.lock().unwrap().clone();
    assert_eq!(asked.len(), 5, "{asked:?}");
    assert!(asked.iter().all(|p| p.starts_with("/free?q=") && p.contains("&fq=type%3A%28provincie%20OR")), "{asked:?}");
    // The public server takes a whole table, a few requests a second.
    let g = Geocoder::new(Some("locatieserver"), None).unwrap();
    assert!(rustgis_engine::cmd::geocode::check_batch(&g, 5000).is_ok());
    assert!(rustgis_engine::cmd::geocode::check_batch(&g, 10_001).unwrap_err().contains("10000"));
    assert!(g.spacing_ms() > 0);
}

/// Addresses longer than the Locatieserver takes, ahead of one it finds: each fails on its own
/// (counted in the run's notice) and isn't sent, rather than counting as the server refusing
/// requests, which would stop the run before the address it finds.
#[test]
fn geocoding_skips_addresses_too_long_for_the_server() {
    use rustgis_engine::render::rustgis_tiles::geocode::Geocoder;
    let clean = br#"{"response":{"numFound":1,"start":0,"docs":[
        {"weergavenaam":"Damrak 1, 1012LG Amsterdam","centroide_ll":"POINT(4.89803846 52.37714446)"}]}}"#;
    let g = Geocoder::new(Some("locatieserver"), Some("http://127.0.0.1")).unwrap();
    let path = g.url("Damrak 1, Amsterdam", 1).trim_start_matches("http://127.0.0.1").to_string();
    let (base, asked) = serve_files(vec![(path, clean.to_vec())]);
    let mut csv = "id,address\n".to_string();
    for (i, c) in ["a", "b", "c", "d", "e", "f"].iter().enumerate() {
        csv.push_str(&format!("{i},{}\n", c.repeat(401)));
    }
    csv.push_str("9,\"Damrak 1, Amsterdam\"\n");
    let mut s = new_session(Project::default());
    s.run("layer.addDataText", &json!({"fileName": "lang.csv", "text": csv})).unwrap();
    let r = s
        .run("layer.geocode", &json!({"table": "lang", "address": "address", "provider": "locatieserver", "url": format!("{base}/free")}))
        .unwrap();
    assert_eq!((r["matched"].as_u64(), r["unmatched"].as_u64(), r["failed"].as_u64()), (Some(1), Some(0), Some(6)), "{r}");
    let ds = &s.map().layer_by_name("lang (geocoded)").unwrap().dataset;
    let status = ds.field_index("match_status").unwrap();
    assert_eq!((ds.value(0, status).to_string(), ds.value(6, status).to_string()), ("failed".into(), "matched".into()));
    let failed: Vec<_> = s.notices.iter().filter(|n| n.text.contains("couldn't be looked up")).map(|n| n.text.clone()).collect();
    assert_eq!(failed.len(), 1, "{failed:?}");
    assert!(
        failed[0].starts_with("6 addresses") && failed[0].contains("(ffff") && failed[0].contains("f…: a query of 401 characters"),
        "{failed:?}"
    );
    // Only the address that fits was sent.
    assert_eq!(asked.lock().unwrap().len(), 1);
}

/// OpenStreetMap data for an area through an Overpass server (a local one): a layer per geometry
/// kind; geoBoundaries' GeoJSON given as text; bad requests refused.
#[test]
fn osm_and_boundaries() {
    const ANSWER: &[u8] = br#"{"elements": [
        {"type": "node", "id": 1, "lat": 46.945, "lon": 7.445, "tags": {"amenity": "cafe", "name": "Kaffee"}},
        {"type": "way", "id": 2, "tags": {"building": "yes"}, "geometry": [{"lat": 46.94, "lon": 7.44}, {"lat": 46.94, "lon": 7.441}, {"lat": 46.941, "lon": 7.441}, {"lat": 46.94, "lon": 7.44}]},
        {"type": "way", "id": 3, "tags": {"highway": "residential", "name": "Gasse"}, "geometry": [{"lat": 46.94, "lon": 7.44}, {"lat": 46.945, "lon": 7.445}]}
    ]}"#;
    let base = serve(ANSWER, 1);
    let mut s = new_session(Project::default());
    let r = s.run("osm.download", &json!({"bbox": [7.44, 46.94, 7.45, 46.95], "tags": "amenity, building, highway", "url": base})).unwrap();
    assert_eq!(r["layers"].as_array().map(Vec::len), Some(3), "{r}");
    let names: Vec<String> = s.map().layers.iter().map(|l| l.name.clone()).collect();
    assert!(names.iter().any(|n| n == "OSM amenity, building, highway (polygons)"), "{names:?}");
    // The app's answer, passed in.
    let r = s
        .run(
            "osm.download",
            &json!({"bbox": [7.44, 46.94, 7.45, 46.95], "preset": "pois", "name": "Cafés", "answer": std::str::from_utf8(ANSWER).unwrap()}),
        )
        .unwrap();
    assert_eq!(r["features"]["points"], 1);
    for bad in [
        json!({"bbox": [7.0, 46.0, 8.0, 47.0], "preset": "roads"}),
        json!({"bbox": [7.44, 46.94, 7.45, 46.95]}),
        json!({"bbox": [7.44, 46.94, 7.45, 46.95], "preset": "x"}),
        json!({"bbox": [7.44, 46.94, 7.45, 46.95], "preset": "roads", "answer": "<html>busy</html>"}),
        json!({"bbox": "here", "preset": "roads"}),
        // An entry that isn't a number isn't dropped: the box is refused.
        json!({"bbox": [7.44, "x", 46.94, 7.45, 46.95], "preset": "roads"}),
        json!({"preset": "roads", "view": false}),
    ] {
        assert!(s.run("osm.download", &bad).is_err(), "{bad}");
    }
    let gj = r#"{"type": "FeatureCollection", "features": [{"type": "Feature", "properties": {"shapeName": "Bern"}, "geometry": {"type": "Polygon", "coordinates": [[[7, 46], [8, 46], [8, 47], [7, 46]]]}}]}"#;
    let camera = s.map().camera;
    let r = s.run("boundaries.add", &json!({"country": "che", "level": 1, "text": gj})).unwrap();
    assert_eq!(r["features"], 1);
    assert!(s.map().layer_by_name("CHE ADM1").is_some());
    assert_eq!(s.map().camera, camera, "adding boundaries preserves an occupied map's view");
    let mut empty = new_session(Project::default());
    empty.run("boundaries.add", &json!({"country":"CHE", "text":gj})).unwrap();
    let center = rustgis_geom::merc_to_lonlat(empty.map().camera.center);
    assert!((center.x - 7.5).abs() < 0.1 && (center.y - 46.5).abs() < 0.1, "{center:?}");
    for bad in [
        json!({}),
        json!({"country": "CH", "text": gj}),
        json!({"country": "CHE", "level": "ADM9", "text": gj}),
        json!({"country": "CHE", "text": "{"}),
    ] {
        assert!(s.run("boundaries.add", &bad).is_err(), "{bad}");
    }
}

/// Search Open Data against a local CKAN site: datasets with their resources (what RustGIS can't
/// add dropped, the best format first), one added by its address; bad requests are refused.
#[test]
fn open_data_portal_search_and_add() {
    let ckan = r#"{"success": true, "result": {"count": 2, "results": [
        {"name": "parks", "title": "Parks", "notes": "<p>City <b>parks</b> &amp; gardens</p>", "organization": {"title": "City"},
         "resources": [{"format": "PDF", "url": "{base}/parks.pdf"}, {"format": "CSV", "url": "{base}/parks.csv"}, {"format": "GeoJSON", "url": "{base}/parks.geojson"}]},
        {"name": "report", "title": "A report", "resources": [{"format": "PDF", "url": "{base}/r.pdf"}]}
    ]}}"#;
    let gj = r#"{"type": "FeatureCollection", "features": [{"type": "Feature", "properties": {"n": 1}, "geometry": {"type": "Point", "coordinates": [10, 20]}}]}"#;
    let base = serve_routes(vec![("/api/3/action/package_search", ckan.to_string()), ("/parks.geojson", gj.to_string())], 2);
    let mut s = new_session(Project::default());
    let r = s.run("portal.search", &json!({"portal": "ckan", "url": base, "query": "parks"})).unwrap();
    assert_eq!(r["count"], 1, "{r}");
    let d = &r["datasets"][0];
    assert_eq!(d["title"], "Parks");
    assert_eq!(d["description"], "City parks & gardens");
    let formats: Vec<&str> = d["resources"].as_array().unwrap().iter().filter_map(|x| x["format"].as_str()).collect();
    assert_eq!(formats, ["GeoJSON", "CSV"]);
    let url = d["resources"][0]["url"].as_str().unwrap();
    let r = s.run("portal.add", &json!({"url": url, "name": "Parks", "portal": base})).unwrap();
    assert_eq!(r["features"], 1, "{r}");
    assert!(s.map().layer_by_name("Parks").is_some());
    for (id, bad) in [
        ("portal.search", json!({"portal": "ckan", "url": base})),
        ("portal.search", json!({"portal": "nope", "query": "parks"})),
        ("portal.search", json!({"portal": "ckan", "url": "file:///etc", "query": "parks"})),
        ("portal.add", json!({})),
        ("portal.add", json!({"url": "file:///etc/passwd"})),
        ("portal.add", json!({"url": "https://example.org/x.geojson", "use": "ftp"})),
        // A public portal's document can't point into the local network.
        ("portal.add", json!({"url": "http://127.0.0.1/x.geojson", "portal": "https://catalog.data.gov"})),
    ] {
        assert!(s.run(id, &bad).is_err(), "{id} {bad}");
    }
}

/// A GeoLens dataset (a local server's) is added with every page of its features, not only the
/// server's first 1,000.
#[test]
fn geolens_datasets_are_added_page_by_page() {
    let page = |from: u32, to: u32, next: Option<&str>| {
        let features: Vec<Value> = (from..to)
            .map(|i| json!({"type": "Feature", "id": i, "properties": {"n": i}, "geometry": {"type": "Point", "coordinates": [f64::from(i % 90), 1.0]}}))
            .collect();
        let mut p = json!({"type": "FeatureCollection", "numberMatched": 1500, "numberReturned": features.len(), "features": features});
        if let Some(h) = next {
            p["links"] = json!([{"rel": "next", "type": "application/geo+json", "href": h}]);
        }
        p.to_string()
    };
    let search = r#"{"type": "FeatureCollection", "features": [{"type": "Feature", "id": "trees",
        "properties": {"title": "Street Trees", "record_type": "vector_dataset", "geometry_type": "POINT", "feature_count": 1500}}]}"#;
    let base = serve_routes(
        vec![
            ("/api/search/datasets/", search.to_string()),
            ("/api/collections/trees/items?limit=1000&after=1000", page(1000, 1500, None)),
            ("/api/collections/trees/items", page(0, 1000, Some("{base}/api/collections/trees/items?limit=1000&after=1000"))),
        ],
        8,
    );
    let mut s = new_session(Project::default());
    let r = s.run("portal.search", &json!({"portal": "geolens", "url": base, "query": "trees"})).unwrap();
    let resource = &r["datasets"][0]["resources"][0];
    assert_eq!(resource["use"], "features", "{r}");
    let r = s.run("portal.add", &json!({"url": resource["url"], "use": resource["use"], "name": "Street Trees", "portal": base})).unwrap();
    assert_eq!(r["features"], 1500, "{r}");
    assert_eq!(s.map().layer_by_name("Street Trees").unwrap().dataset.features.len(), 1500);
}
