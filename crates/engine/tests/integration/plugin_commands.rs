use crate::common::plugin_fixture::{forward, plugin, plugin_settings_dir};
use crate::common::world;
use crate::process_fixture::isolate_process_test;
use rustgis_engine::Session;
use serde_json::{Value, json};

#[test]
fn plugin_commands_run_like_commands() {
    let mut s = world();
    plugin("eng-view", &[]);
    assert_eq!(s.run("plugin:eng-view/h", &Value::Null).unwrap(), json!({"hello": "world"}));
    assert!(!s.can_undo(), "a plugin without 'edit' doesn't take undo snapshots");
    // Reading the map needs no permission.
    let layers = forward(&mut s, "eng-view", "host.layers", json!({})).unwrap();
    let cities = layers.as_array().unwrap().iter().find(|l| l["name"] == "Cities").unwrap();
    let e: Vec<f64> = cities["extent"].as_array().unwrap().iter().filter_map(Value::as_f64).collect();
    assert!(e.len() == 4 && e[0] <= e[2] && e[1] <= e[3] && (-180.0..=180.0).contains(&e[0]) && (-90.0..=90.0).contains(&e[1]), "{cities}");
    assert_eq!(cities["transparency"], 0.0, "{cities}");
    assert!(cities.get("group").is_some_and(Value::is_null), "{cities}");
    if let Some(l) = s.map_mut().layers.iter_mut().find(|l| l.name == "Cities") {
        l.transparency = 40.0;
    }
    s.run("group.add", &json!({"name": "Places", "layers": ["Cities"]})).unwrap();
    let layers = forward(&mut s, "eng-view", "host.layers", json!({})).unwrap();
    let cities = layers.as_array().unwrap().iter().find(|l| l["name"] == "Cities").unwrap();
    assert_eq!((&cities["transparency"], &cities["group"]), (&json!(40.0), &json!("Places")), "{cities}");
    let fc = forward(&mut s, "eng-view", "host.features", json!({"layer": "Cities", "limit": 2})).unwrap();
    assert_eq!(fc["features"].as_array().unwrap().len(), 2);
    assert_eq!(fc["features"][1]["row"], 1);
    assert!(forward(&mut s, "eng-view", "map.zoomIn", json!({})).is_ok(), "view commands are fine");
    // Changing the project isn't.
    let e = forward(&mut s, "eng-view", "layer.remove", json!({"layer": "Cities"})).unwrap_err();
    assert!(e.contains("'edit' permission"), "{e}");
    let e = forward(&mut s, "eng-view", "host.addLayer", json!({"geojson": {"type": "Point", "coordinates": [1, 2]}})).unwrap_err();
    assert!(e.contains("'edit' permission"), "{e}");
    assert!(s.map().layer_by_name("Cities").is_some());
    // Listed with the built-in commands; unknown and disabled ones are errors.
    let all = s.run("info.commands", &Value::Null).unwrap();
    assert!(all.as_array().unwrap().iter().any(|c| c["id"] == "plugin:eng-view/h"));
    assert!(s.run("plugin:eng-view/nope", &Value::Null).unwrap_err().contains("unknown command"));
    s.run("plugin.enable", &json!({"id": "eng-view", "enabled": false})).unwrap();
    assert!(s.run("plugin:eng-view/h", &Value::Null).unwrap_err().contains("disabled"));
    rustgis_plugins::unload("eng-view");
}

#[test]
fn plugin_settings_are_kept_per_plugin_across_sessions_updates_and_toggles() {
    let mut s = world();
    plugin("eng-set-a", &[]);
    plugin("eng-set-b", &["edit"]);
    let read = |s: &mut Session, id: &str| forward(s, id, "host.settings", json!({}));
    let write = |s: &mut Session, id: &str, values: Value| forward(s, id, "host.setSettings", json!({"values": values}));
    // A run before this one with the same process id may have left them.
    for id in ["eng-set-a", "eng-set-b", "eng-set-bad"] {
        let _ = std::fs::remove_file(plugin_settings_dir().join(format!("{id}.json")));
    }
    assert_eq!(read(&mut s, "eng-set-a").unwrap(), json!({}));
    let saved = json!({"favourites": ["l:123", "l:456"], "unit": "m", "nested": {"x": null}});
    assert_eq!(write(&mut s, "eng-set-a", saved.clone()).unwrap(), saved);
    let kept = json!({"favourites": ["l:123", "l:456"], "nested": {"x": null}, "limit": 5});
    assert_eq!(write(&mut s, "eng-set-a", json!({"unit": null, "limit": 5})).unwrap(), kept);
    assert!(!s.can_undo() && !s.dirty(), "no 'edit' permission: no project step, and settings need none");
    // A plugin that may edit has its own settings too. Its command is a project step like any,
    // but its settings aren't part of the project: undoing the step leaves them.
    assert_eq!(read(&mut s, "eng-set-b").unwrap(), json!({}));
    write(&mut s, "eng-set-b", json!({"unit": "ft"})).unwrap();
    assert!(s.run("edit.undo", &Value::Null).is_ok(), "its command was a step");
    assert_eq!(read(&mut s, "eng-set-b").unwrap(), json!({"unit": "ft"}));
    assert_eq!(read(&mut s, "eng-set-a").unwrap(), kept);

    // Another session reads them; so does the plugin after a new version, and turned off and on.
    let mut again = world();
    assert_eq!(read(&mut again, "eng-set-a").unwrap(), kept);
    plugin("eng-set-a", &[]);
    s.run("plugin.enable", &json!({"id": "eng-set-a", "enabled": false})).unwrap();
    s.run("plugin.enable", &json!({"id": "eng-set-a", "enabled": true})).unwrap();
    assert_eq!(read(&mut s, "eng-set-a").unwrap(), kept);

    // Bad values and a value too large are errors that change nothing.
    for bad in [json!({}), json!({"values": null}), json!({"values": [1]})] {
        let e = forward(&mut s, "eng-set-a", "host.setSettings", bad).unwrap_err();
        assert!(e.contains("values must be a JSON object"), "{e}");
    }
    let e = write(&mut s, "eng-set-a", json!({"big": "a".repeat(rustgis_plugins::settings::MAX_BYTES)})).unwrap_err();
    assert!(e.contains("plugin settings exceed 65536 bytes"), "{e}");
    assert_eq!(read(&mut s, "eng-set-a").unwrap(), kept);

    // Settings that can't be read are an error the plugin sees, not `{}`, and are never overwritten.
    plugin("eng-set-bad", &[]);
    let record = plugin_settings_dir().join("eng-set-bad.json");
    std::fs::create_dir_all(plugin_settings_dir()).unwrap();
    std::fs::write(&record, "{").unwrap();
    let e = read(&mut s, "eng-set-bad").unwrap_err();
    assert!(e.contains("damaged"), "{e}");
    assert!(write(&mut s, "eng-set-bad", json!({"a": 1})).is_err());
    assert_eq!(std::fs::read_to_string(&record).unwrap(), "{");
    for id in ["eng-set-a", "eng-set-b", "eng-set-bad"] {
        rustgis_plugins::unload(id);
        let _ = std::fs::remove_file(plugin_settings_dir().join(format!("{id}.json")));
    }
}

/// A plugin tool's layer parameters are given in the system their `crs` asks for, through the
/// session's own inputs: the layer's own exactly, the map's after `map.projection`, and the
/// default without one (#1934).
#[test]
fn plugin_tool_layer_inputs_take_a_crs() {
    use rustgis_engine::cmd::gp::plugin_start;
    #[cfg(not(target_arch = "wasm32"))]
    if isolate_process_test("plugin_commands::plugin_tool_layer_inputs_take_a_crs") {
        return;
    }
    let mut s = world();
    let mut m: Value = serde_json::from_str(&rustgis_plugins::testing::manifest("eng-tool-crs", &[])).unwrap();
    m["tools"][0]["params"][0]["crs"] = json!("layer");
    m["tools"][0]["params"].as_array_mut().unwrap().extend([
        json!({"name": "onMap", "label": "On map", "kind": "layer", "crs": "map"}),
        json!({"name": "plain", "label": "Plain", "kind": "layer"}),
    ]);
    let bytes =
        rustgis_plugins::testing::zip_of(&[("plugin.json", m.to_string().as_bytes()), ("plugin.wasm", &rustgis_plugins::testing::wasm())]);
    rustgis_plugins::load(rustgis_plugins::Package::from_zip(&bytes).unwrap(), "test").unwrap();
    let text = r#"{"type":"FeatureCollection","crs":{"type":"name","properties":{"name":"EPSG:32637"}},
        "features":[{"type":"Feature","properties":{},"geometry":{"type":"Point","coordinates":[500000.0,3320000.0]}}]}"#;
    let (ds, _) = rustgis_data::io::read_geojson(text, "Mine").unwrap();
    s.map_mut().add_dataset(ds);
    let run = plugin_start(&mut s, "plugin:eng-tool-crs/m", &json!({"input": "Mine", "onMap": "Cities", "plain": "Cities"}));
    // "Cities" asked for in the map's system and in longitude/latitude: refused, naming both.
    let e = run.err().unwrap();
    assert!(e.contains("'onMap' and 'plain'"), "{e}");
    // On the globe, the map's system is Web Mercator.
    let run = plugin_start(&mut s, "plugin:eng-tool-crs/m", &json!({"input": "Mine", "onMap": "Cities"})).unwrap();
    let layers = &run.request()["layers"];
    assert_eq!(layers["Mine"]["crs"]["properties"]["name"], "EPSG:32637");
    assert_eq!(layers["Mine"]["features"][0]["geometry"]["coordinates"], json!([500000.0, 3320000.0]));
    assert_eq!(layers["Cities"]["crs"]["properties"]["name"], "EPSG:3857");
    // Then the map's projection; cities it can't place are refused, never dropped.
    s.run("map.projection", &json!({"type": "EPSG:32637"})).unwrap();
    let run = plugin_start(&mut s, "plugin:eng-tool-crs/m", &json!({"input": "Cities", "onMap": "Mine"})).unwrap();
    assert_eq!(run.request()["layers"]["Mine"]["crs"]["properties"]["name"], "EPSG:32637");
    s.run("map.projection", &json!({"type": "EPSG:32617"})).unwrap();
    let e = plugin_start(&mut s, "plugin:eng-tool-crs/m", &json!({"input": "Mine", "onMap": "Cities"})).err().unwrap();
    assert!(e.contains("onMap: crs:") && e.contains("can't be placed in"), "{e}");
    // Without a crs: longitude/latitude with no member, as before.
    let run = plugin_start(&mut s, "plugin:eng-tool-crs/m", &json!({"input": "Cities", "plain": "Mine"})).unwrap();
    let mine = &run.request()["layers"]["Mine"];
    assert!(mine.get("crs").is_none(), "{mine}");
    assert!((mine["features"][0]["geometry"]["coordinates"][0].as_f64().unwrap() - 39.0).abs() < 1e-6, "{mine}");
    rustgis_plugins::unload("eng-tool-crs");
}

#[test]
fn plugin_host_gives_layer_crs_and_features_in_it() {
    let mut s = world();
    plugin("eng-crs", &["edit"]);
    // A layer read in UTM 37N, held there.
    let text = r#"{"type":"FeatureCollection","crs":{"type":"name","properties":{"name":"EPSG:32637"}},
        "features":[{"type":"Feature","properties":{},"geometry":{"type":"Point","coordinates":[500000.0,3320000.0]}}]}"#;
    let (ds, _) = rustgis_data::io::read_geojson(text, "Mine").unwrap();
    assert_eq!(ds.crs.map(|c| c.epsg()), Some(32637));
    s.map_mut().add_dataset(ds);
    let layers = forward(&mut s, "eng-crs", "host.layers", json!({})).unwrap();
    let find = |n: &str| layers.as_array().unwrap().iter().find(|l| l["name"] == n).unwrap().clone();
    assert_eq!(find("Mine")["crs"], "EPSG:32637");
    assert_eq!(find("Cities")["crs"], "EPSG:4326");
    assert!(find("Cities")["extent"].is_array(), "the other members stay");
    // Without crs: degrees, no crs member, as before.
    let deg = forward(&mut s, "eng-crs", "host.features", json!({"layer": "Mine"})).unwrap();
    assert!(deg.get("crs").is_none(), "{deg}");
    let (lon, lat) = (
        deg["features"][0]["geometry"]["coordinates"][0].as_f64().unwrap(),
        deg["features"][0]["geometry"]["coordinates"][1].as_f64().unwrap(),
    );
    assert!((lon - 39.0).abs() < 1e-6 && (lat - 30.0).abs() < 0.1, "{deg}");
    // "layer": the source's metres, exactly as the layer holds them (no round trip through
    // longitude/latitude), named so host.addLayer reads them back.
    assert_eq!(s.map().layer_by_name("Mine").unwrap().dataset.coord_crs().epsg(), 32637);
    for asked in ["layer", "EPSG:32637", " Layer "] {
        let m = forward(&mut s, "eng-crs", "host.features", json!({"layer": "Mine", "crs": asked})).unwrap();
        let c = &m["features"][0]["geometry"]["coordinates"];
        assert_eq!((c[0].as_f64().unwrap(), c[1].as_f64().unwrap()), (500000.0, 3320000.0), "{asked}: {m}");
        assert_eq!(m["crs"]["properties"]["name"], "EPSG:32637");
        assert_eq!(m["features"][0]["row"], 0);
    }
    // A round trip through host.addLayer lands where it was.
    let m = forward(&mut s, "eng-crs", "host.features", json!({"layer": "Mine", "crs": "layer"})).unwrap();
    forward(&mut s, "eng-crs", "host.addLayer", json!({"name": "Again", "geojson": m})).unwrap();
    let again = forward(&mut s, "eng-crs", "host.features", json!({"layer": "Again"})).unwrap();
    for i in 0..2 {
        let (a, b) = (
            again["features"][0]["geometry"]["coordinates"][i].as_f64().unwrap(),
            deg["features"][0]["geometry"]["coordinates"][i].as_f64().unwrap(),
        );
        assert!((a - b).abs() < 1e-9, "{again} vs {deg}");
    }
    // "map" is the map's projection; WGS 84 asked for is the plain answer.
    let m = forward(&mut s, "eng-crs", "host.features", json!({"layer": "Mine", "crs": "map"})).unwrap();
    assert_eq!(m["crs"]["properties"]["name"], "EPSG:3857");
    assert!(m["features"][0]["geometry"]["coordinates"][0].as_f64().unwrap().abs() > 1000.0, "{m}");
    s.run("map.projection", &json!({"type": "EPSG:32617"})).unwrap();
    let m = forward(&mut s, "eng-crs", "host.features", json!({"layer": "Mine", "crs": "map"})).unwrap();
    assert_eq!(m["crs"]["properties"]["name"], "EPSG:32617");
    let w = forward(&mut s, "eng-crs", "host.features", json!({"layer": "Mine", "crs": "EPSG:4326"})).unwrap();
    assert!(w.get("crs").is_none(), "{w}");
    // Null, empty, explicit WGS 84 and a WGS 84 layer retain the default response shape.
    let plain = forward(&mut s, "eng-crs", "host.features", json!({"layer": "Cities"})).unwrap();
    for asked in [Value::Null, json!(""), json!("EPSG:4326"), json!("4326"), json!("layer")] {
        let got = forward(&mut s, "eng-crs", "host.features", json!({"layer": "Cities", "crs": asked})).unwrap();
        assert_eq!(got, plain, "{asked}");
        assert!(got.get("crs").is_none());
    }
    // Default VN-2000 map presets have named EPSG systems despite their human labels.
    let (vn, _) = rustgis_data::io::read_geojson(r#"{"type":"Point","coordinates":[105,21]}"#, "VN").unwrap();
    s.map_mut().add_dataset(vn);
    for (preset, epsg) in [("vn2000Utm48", 3405), ("vn2000Utm49", 3406), ("vn2000tm3", 5897)] {
        s.run("map.projection", &json!({"type": preset})).unwrap();
        let got = forward(&mut s, "eng-crs", "host.features", json!({"layer": "VN", "crs": "map"})).unwrap();
        assert_eq!(got["crs"]["properties"]["name"], format!("EPSG:{epsg}"));
        let direct = forward(&mut s, "eng-crs", "host.features", json!({"layer": "VN", "crs": format!("EPSG:{epsg}")})).unwrap();
        assert_eq!(got, direct);
    }
    // A bare code reads as EPSG; refused: unknown, unparseable, not text. All say `crs:`.
    let bare = forward(&mut s, "eng-crs", "host.features", json!({"layer": "Mine", "crs": "32637"})).unwrap();
    assert_eq!(bare["crs"]["properties"]["name"], "EPSG:32637");
    for bad in [json!("EPSG:999999"), json!("nonsense"), json!(7), json!("EPSG:"), json!("EPSG:12x")] {
        let e = forward(&mut s, "eng-crs", "host.features", json!({"layer": "Mine", "crs": bad})).unwrap_err();
        assert!(e.contains("crs:"), "{bad}: {e}");
    }
    rustgis_plugins::unload("eng-crs");
}

#[test]
fn plugin_host_features_takes_only_epsg_codes_so_it_registers_nothing() {
    let mut s = world();
    plugin("eng-crs-reg", &[]);
    // WKT and PROJ text from a plugin (no permission needed) never reaches the process-wide table.
    let proj = "+proj=tmerc +lat_0=0 +lon_0=33 +k=0.9996 +x_0=500000 +y_0=0 +datum=WGS84 +units=m +no_defs";
    let wkt = "PROJCS[\"x\",GEOGCS[\"WGS 84\",DATUM[\"WGS_1984\",SPHEROID[\"WGS 84\",6378137,298.257223563]],\
        PRIMEM[\"Greenwich\",0],UNIT[\"degree\",0.0174532925199433]],PROJECTION[\"Transverse_Mercator\"],UNIT[\"metre\",1]]";
    for (i, text) in [proj.to_string(), wkt.to_string(), format!("{proj} +k={}", 1)].into_iter().enumerate() {
        let e = forward(&mut s, "eng-crs-reg", "host.features", json!({"layer": "Cities", "crs": text})).unwrap_err();
        assert!(e.contains("crs:") && e.contains("EPSG"), "{i}: {e}");
    }
    // The same text typed a few hundred distinct ways still leaves room for later PROJ systems.
    for n in 0..300 {
        let text = format!("+proj=tmerc +lon_0={} +k=0.9996 +datum=WGS84", 100.0 + f64::from(n) * 0.001);
        assert!(forward(&mut s, "eng-crs-reg", "host.features", json!({"layer": "Cities", "crs": text})).is_err());
    }
    assert!(rustgis_data::raster::Crs::parse("+proj=tmerc +lon_0=7.77777 +k=0.9996 +datum=WGS84").is_ok());
    rustgis_plugins::unload("eng-crs-reg");
}

#[test]
fn plugin_host_features_refuses_what_it_can_not_place_with_crs_errors() {
    use rustgis_data::raster::{Crs, crs::CustomCrs};
    let mut s = world();
    plugin("eng-crs-no", &[]);
    let ask = |s: &mut Session, layer: &str, crs: &str| forward(s, "eng-crs-no", "host.features", json!({"layer": layer, "crs": crs}));
    let custom = |proj4: &str| {
        Crs::custom(CustomCrs {
            proj4: proj4.into(),
            label: "Mine".into(),
            geokeys: Vec::new(),
            doubles: Vec::new(),
            ascii: String::new(),
            wkt: None,
        })
        .unwrap()
    };
    let point = |lon: f64, lat: f64| {
        let t = format!(
            r#"{{"type":"FeatureCollection","features":[{{"type":"Feature","properties":{{}},"geometry":{{"type":"Point","coordinates":[{lon},{lat}]}}}},
            {{"type":"Feature","properties":{{}},"geometry":{{"type":"Point","coordinates":[{lon},{lat}]}}}}]}}"#
        );
        rustgis_data::io::read_geojson(&t, "P").unwrap().0
    };
    // Past Web Mercator's limit: refused with the count, nothing returned; inside it, answered.
    s.map_mut().add_dataset(point(10.0, 89.0));
    let e = ask(&mut s, "P", "EPSG:3857").unwrap_err();
    assert!(e.contains("crs: 2 feature(s) of P can't be placed in EPSG:3857") && e.contains("nothing was returned"), "{e}");
    s.run("map.projection", &json!({"type": "EPSG:3857"})).unwrap();
    let e = ask(&mut s, "P", "map").unwrap_err();
    assert!(e.contains("crs: 2 feature(s)"), "{e}");
    let mut inside = point(10.0, 85.0);
    inside.name = "Q".into();
    s.map_mut().add_dataset(inside);
    let ok = ask(&mut s, "Q", "EPSG:3857").unwrap();
    assert_eq!(ok["features"].as_array().map(Vec::len), Some(2), "{ok}");
    // A layer's own system without an EPSG code: "layer" is refused, and says how to read it.
    let mut ds = point(10.0, 10.0);
    ds.crs = Some(custom("+proj=sinu +lon_0=5 +R=6371000 +units=m +no_defs"));
    ds.name = "Sinu".into();
    s.map_mut().add_dataset(ds);
    let e = ask(&mut s, "Sinu", "layer").unwrap_err();
    assert!(e.contains("crs:") && e.contains("can name in GeoJSON"), "{e}");
    // `host.layers` still names it (not the null of an unread raster).
    let layers = forward(&mut s, "eng-crs-no", "host.layers", json!({})).unwrap();
    let sinu = layers.as_array().unwrap().iter().find(|l| l["name"] == "Sinu").unwrap();
    assert!(sinu["crs"].as_str().is_some_and(|t| t.contains("Sinusoidal")), "{sinu}");
    // "map" on a projection with no EPSG code is refused, and nothing is registered for it.
    s.run("map.projection", &json!({"type": "robinson"})).unwrap();
    let e = ask(&mut s, "P", "map").unwrap_err();
    assert!(e.contains("crs:") && e.contains("can name in GeoJSON"), "{e}");
    s.run("map.projection", &json!({"type": "EPSG:3857"})).unwrap();
    // Geocentric targets can't carry a third coordinate.
    let e = ask(&mut s, "P", "EPSG:4978").unwrap_err();
    assert!(e.contains("crs:") && e.contains("geocentric"), "{e}");
    // A layer on another body can't be given in an Earth system.
    let mut mars = point(10.0, 10.0);
    mars.crs = Some(custom("+proj=longlat +a=3396190 +b=3376200 +no_defs"));
    mars.name = "Mars".into();
    s.map_mut().add_dataset(mars);
    let e = ask(&mut s, "Mars", "EPSG:32637").unwrap_err();
    assert!(e.contains("crs:") && e.contains("another body"), "{e}");
    // Legacy/default degrees are the source body's, also for explicit WGS 84 requests.
    let plain = forward(&mut s, "eng-crs-no", "host.features", json!({"layer": "Mars"})).unwrap();
    assert_eq!(plain["features"][0]["geometry"]["coordinates"], json!([10.0, 10.0]));
    for asked in [Value::Null, json!(""), json!("EPSG:4326"), json!("4326")] {
        let got = forward(&mut s, "eng-crs-no", "host.features", json!({"layer": "Mars", "crs": asked})).unwrap();
        assert_eq!(got, plain);
        assert!(got.get("crs").is_none());
    }
    // The map of another body has none either.
    s.run("map.body", &json!({"name": "Mars", "basemap": false})).unwrap();
    let e = ask(&mut s, "P", "map").unwrap_err();
    assert!(e.contains("crs:") && e.contains("Mars"), "{e}");
    rustgis_plugins::unload("eng-crs-no");
}

#[test]
fn plugin_edits_are_one_undo_step() {
    let mut s = world();
    plugin("eng-edit", &["edit"]);
    let r =
        forward(&mut s, "eng-edit", "host.addLayer", json!({"name": "Pins", "geojson": {"type": "Point", "coordinates": [1, 2]}})).unwrap();
    assert!(r["layer"].as_u64().is_some());
    assert!(s.map().layer_by_name("Pins").is_some());
    assert_eq!(s.undo_label(), Some("Forward"));
    s.run("edit.undo", &Value::Null).unwrap();
    assert!(s.map().layer_by_name("Pins").is_none());
    forward(&mut s, "eng-edit", "layer.remove", json!({"layer": "Cities"})).unwrap();
    assert!(s.map().layer_by_name("Cities").is_none());
    // A failing command restores the project.
    let n = s.map().layers.len();
    assert!(forward(&mut s, "eng-edit", "layer.remove", json!({"layer": "Nope"})).is_err());
    assert_eq!(s.map().layers.len(), n);
    // Some things are off limits whatever the permissions.
    for op in ["script.run", "project.new", "edit.undo", "plugin.uninstall", "plugin:eng-edit/h", "gp.setGeolibre", "gp.uninstallGeolibre"]
    {
        assert!(forward(&mut s, "eng-edit", op, json!({})).is_err(), "{op}");
    }
    // With a valid locale, so the refusal is the policy's, not a missing parameter.
    for op in ["gp.installGeolibreLanguage", "gp.uninstallGeolibreLanguage"] {
        let e = forward(&mut s, "eng-edit", op, json!({"locale": "pt"})).unwrap_err();
        assert!(e.contains("reserved actions"), "{op}: {e}");
    }
    // Files need their own permission.
    let e = forward(&mut s, "eng-edit", "layer.addData", json!({"path": "/etc/passwd"})).unwrap_err();
    assert!(e.contains("'files' permission"), "{e}");
    for (op, params) in [
        ("share.exportMap", json!({})),
        ("project.save", json!({})),
        ("layer.rename", json!({"layer": "Cities", "name": "x", "output": 1})),
        ("layer.rename", json!({"layer": "Cities", "name": "https://example.com/x"})),
        ("layer.rename", json!({"layer": "Cities", "name": "../../x"})),
        ("layer.rename", json!({"layer": "Cities", "name": {"nested": {"url": "x"}}})),
    ] {
        let e = forward(&mut s, "eng-edit", op, params.clone()).unwrap_err();
        assert!(e.contains("'files' permission"), "{op} {params}: {e}");
    }
    assert!(forward(&mut s, "eng-edit", "layer.rename", json!({"layer": "Rivers", "name": "Streams"})).is_ok());
    rustgis_plugins::unload("eng-edit");
}

#[test]
fn plugin_panels_keep_their_state_between_calls() {
    let mut s = world();
    let pkg = rustgis_plugins::Package::from_zip(&rustgis_plugins::testing::panel_package("eng-panel")).unwrap();
    rustgis_plugins::load(pkg, "test").unwrap();
    // Opening it runs its state command, whose answer the session keeps.
    let st = s.run("plugin.panel", &json!({"id": "eng-panel", "refresh": true})).unwrap();
    assert_eq!(st["values"]["release"], 12);
    assert_eq!(st["items"]["release"]["labels"][12], "2025-12-18");
    assert_eq!(st["items"]["newer"]["enabled"], false);
    assert!(!s.can_undo(), "a state command that changes nothing is no undo step");
    // A widget's command gets the values, the one it set among them, and not as a parameter.
    let got = s.run("plugin:eng-panel/q", &json!({"panel": {"release": 4, "nope": 1}, "keep": true})).unwrap();
    assert_eq!(got["panel"], json!({"values": {"local": false, "release": 4, "span": [2, 8]}, "changed": ["release"]}));
    assert_eq!(got["params"], json!({"keep": true}));
    assert_eq!(s.plugin_panels["eng-panel"].slider("release"), 4);
    let refused = |s: &Session, mark| {
        s.notices_since(mark).iter().filter(|n| n.text.contains("not taken")).map(|n| n.text.clone()).collect::<Vec<_>>()
    };
    assert_eq!(refused(&s, 0), ["Test eng-panel: 1 value(s) not taken (no such widget, or not a value it holds): nope"]);
    // Both host ingress paths report malformed objects and values adjusted to widget bounds.
    for (command, key) in [("plugin.panel", "values"), ("plugin:eng-panel/q", "panel")] {
        for (value, message) in [
            (json!(5), "expected an object"),
            (json!({"release":999}), "clamped or reordered"),
            (json!({"span":[9,3]}), "clamped or reordered"),
        ] {
            let mut params = json!({"id":"eng-panel"});
            params[key] = value;
            let mark = s.notice_mark();
            s.run(command, &params).unwrap();
            let notes = s.notices_since(mark);
            assert_eq!(notes.len(), 1, "{command}: {notes:?}");
            assert!(notes[0].text.contains("Test eng-panel") && notes[0].text.contains(message), "{notes:?}");
        }
        let mut params = json!({"id":"eng-panel"});
        params[key] = json!({"release":4,"span":[2,8]});
        let mark = s.notice_mark();
        s.run(command, &params).unwrap();
        assert!(s.notices_since(mark).is_empty(), "clean input stays quiet");
    }
    // Any command gets them, from the ribbon or a script, and widgets that run nothing set them.
    let mark = s.notice_mark();
    s.run("plugin.panel", &json!({"id": "eng-panel", "values": {"local": true, "release": 99}})).unwrap();
    assert!(refused(&s, mark).is_empty(), "values taken (kept within the ends) are not said");
    assert!(s.notices_since(mark).iter().any(|n| n.text.contains("clamped or reordered") && n.text.contains("release")));
    s.run("plugin.panel", &json!({"id": "eng-panel", "values": {"span": [1, "x"]}})).unwrap();
    assert_eq!(refused(&s, mark), ["Test eng-panel: 1 value(s) not taken (no such widget, or not a value it holds): span"]);
    let got = s.run("plugin:eng-panel/h", &json!({})).unwrap();
    assert_eq!(got, json!({"hello": "world"}));
    let got = s.run("plugin:eng-panel/q", &json!({})).unwrap();
    assert_eq!(
        got["panel"],
        json!({"values": {"local": true, "release": 12, "span": [2, 8]}, "changed": []}),
        "kept within the slider's ends"
    );
    // A failed command leaves the values as they were.
    assert!(s.run("plugin:eng-panel/e", &json!({"panel": {"release": 1}})).is_err());
    assert_eq!(s.plugin_panels["eng-panel"].slider("release"), 12);
    // Hostile values and answers never panic, and never leave the slider outside its ends.
    for junk in [json!(null), json!(7), json!("x"), json!([1]), json!({"release": "1"}), json!({"release": 1e300}), json!({"local": {}})] {
        let _ = s.run("plugin:eng-panel/q", &json!({"panel": junk.clone()}));
        let _ = s.run("plugin.panel", &json!({"id": "eng-panel", "values": junk}));
        let st = &s.plugin_panels["eng-panel"];
        assert!((0..=12).contains(&st.slider("release")));
    }
    // Plugins without a panel get no `panel`, and keep a `panel` parameter of their own.
    plugin("eng-nopanel", &[]);
    assert!(s.run("plugin.panel", &json!({"id": "eng-nopanel"})).unwrap_err().contains("no panel"));
    assert!(s.plugin_panel("eng-nopanel").is_none());
    assert_eq!(forward(&mut s, "eng-nopanel", "host.info", json!({})).unwrap()["plugin"], "eng-nopanel");
    assert!(s.run("plugin.panel", &json!({"id": "nope"})).is_err());
    assert!(s.run("plugin.panel", &json!({})).is_err());
    // A plugin can't drive panels.
    let e = forward(&mut s, "eng-nopanel", "plugin.panel", json!({"id": "eng-panel"})).unwrap_err();
    assert!(e.contains("can't run"), "{e}");
    // A disabled plugin's panel is gone.
    rustgis_plugins::set_enabled("eng-panel", false).unwrap();
    assert!(s.plugin_panel("eng-panel").is_none());
    assert!(s.run("plugin.panel", &json!({"id": "eng-panel"})).unwrap_err().contains("disabled"));
    rustgis_plugins::unload("eng-panel");
    rustgis_plugins::unload("eng-nopanel");
}

/// Loads the panel test plugin with `edit`, its panel's state command being `state`.
fn panel_plugin(id: &str, state: &str) {
    let mut m: Value = serde_json::from_str(&rustgis_plugins::testing::panel_manifest(id)).unwrap();
    m["permissions"] = json!(["edit"]);
    m["panel"]["state"] = json!(state);
    let zip =
        rustgis_plugins::testing::zip_of(&[("plugin.json", m.to_string().as_bytes()), ("plugin.wasm", &rustgis_plugins::testing::wasm())]);
    rustgis_plugins::load(rustgis_plugins::Package::from_zip(&zip).unwrap(), "test").unwrap();
}

#[test]
fn panel_state_commands_that_change_nothing_are_no_undo_step() {
    let mut s = world();
    panel_plugin("eng-noop", "h");
    s.run("plugin.panel", &json!({"id": "eng-noop", "refresh": true})).unwrap();
    s.run("plugin:eng-noop/h", &Value::Null).unwrap();
    assert!(!s.can_undo(), "its state command changed nothing");
    // Its other commands keep their undo step, as plugins without a panel do.
    s.run("plugin:eng-noop/q", &Value::Null).unwrap();
    assert_eq!(s.undo_label(), Some("Echo"));
    rustgis_plugins::unload("eng-noop");
    plugin("eng-nopanel-noop", &["edit"]);
    s.clear_history();
    s.run("plugin:eng-nopanel-noop/h", &Value::Null).unwrap();
    assert_eq!(s.undo_label(), Some("Hello"));
    rustgis_plugins::unload("eng-nopanel-noop");
}

#[test]
fn a_failed_panel_refresh_leaves_the_values() {
    let mut s = world();
    panel_plugin("eng-badstate", "e");
    let e = s.run("plugin.panel", &json!({"id": "eng-badstate", "values": {"local": true}, "refresh": true}));
    assert!(e.is_err());
    assert!(!s.plugin_panels["eng-badstate"].checked("local"), "the values it set are undone");
    rustgis_plugins::unload("eng-badstate");
}

/// A data cube can be a Zarr store's folder or a STAC API's address, so a plugin needs both
/// `files` and `network` to summarise one or work out its trend.
#[test]
fn plugin_data_cubes_need_files_and_network() {
    let mut s = world();
    plugin("eng-cube-files", &["edit", "files"]);
    for id in ["cube.reduce", "cube.trend"] {
        let p = json!({"url": "https://example.com/stac/v1", "collection": "c", "asset": "NDVI", "stat": "mean"});
        let e = forward(&mut s, "eng-cube-files", id, p).unwrap_err();
        assert!(e.contains("'files' and 'network' permissions"), "{id}: {e}");
    }
    rustgis_plugins::unload("eng-cube-files");
}

/// A mosaic of the project's raster layers, written to no file, stays in the project: a plugin
/// with `edit` alone may make one, and none without it. Writing it to a `path`, or an input read
/// from disk (a raster file name that isn't a layer), needs `files`; inputs the command reads no
/// file for fail in the command instead.
#[test]
fn plugin_mosaics_of_project_layers_need_no_files() {
    use rustgis_data::raster::{ColorHint, Crs, GeoTransform, Raster, geotiff};
    let mut s = world();
    // A layer named like a path is still taken for a place; one named like a bare file isn't.
    for (name, x0) in [("west", 0.0), ("east", 1.0), ("../east.tif", 2.0), ("north.tif", 3.0)] {
        let gt = GeoTransform { origin_x: x0, origin_y: 1.0, pixel_width: 0.1, pixel_height: -0.1 };
        let r = Raster::new(name, 10, 10, vec![vec![1.0; 100]], gt, Crs::LonLat, None, ColorHint::Gray, "Float32").unwrap();
        let bytes = geotiff::write(&r, 0).unwrap();
        rustgis_engine::cmd::raster::add_raster(&mut s, name, rustgis_map::RasterLayer::from_bytes(r, format!("{name}.tif"), bytes))
            .unwrap();
    }
    plugin("eng-mosaic-view", &[]);
    let e = forward(&mut s, "eng-mosaic-view", "raster.mosaic", json!({"inputs": ["west", "east"]})).unwrap_err();
    assert!(e.contains("'edit' permission"), "{e}");
    rustgis_plugins::unload("eng-mosaic-view");
    plugin("eng-mosaic", &["edit"]);
    forward(&mut s, "eng-mosaic", "raster.mosaic", json!({"inputs": ["west", " east "], "name": "Elevation"})).unwrap();
    assert!(s.map().layer_by_name("Elevation").is_some_and(|l| l.is_raster()));
    // The layer comes before a file of its name.
    forward(&mut s, "eng-mosaic", "raster.mosaic", json!({"inputs": ["east", "north.tif"], "name": "East and north"})).unwrap();
    assert!(s.map().layer_by_name("East and north").is_some());
    // Writing a file, an input read from one (a raster file name that isn't a layer), and a name
    // that looks like a place need `files`.
    for params in [
        json!({"inputs": ["west", "east"], "name": "Elevation", "path": "elevation.tif"}),
        json!({"inputs": ["west", "east.tif"]}),
        json!({"inputs": ["west", "../east.tif"]}),
        json!({"inputs": ["west", "east"], "name": "../elevation"}),
        // A run to hand over is no way round it: what is named is asked about all the same.
        json!({"inputs": ["west", "east.tif"], "ran": 1}),
    ] {
        let e = forward(&mut s, "eng-mosaic", "raster.mosaic", params.clone()).unwrap_err();
        assert!(e.contains("'files' permission"), "{params}: {e}");
    }
    // Inputs the command would read no file for fail in the command, as they would with `files`:
    // a typo, a vector layer, a non-text input, a call over the input limit.
    for (params, why) in [
        (json!({"inputs": ["west", "esat"]}), "no raster layer 'esat'"),
        (json!({"inputs": ["west", "Countries"]}), "no raster layer 'Countries'"),
        (json!({"inputs": ["west", 3]}), "each input is a raster layer's name or a file path"),
        (json!({"inputs": vec!["west"; 10_001]}), "at most 10000 inputs"),
        (json!({"inputs": ["west", "east"], "ran": 1}), "no longer kept"),
    ] {
        let e = forward(&mut s, "eng-mosaic", "raster.mosaic", params.clone()).unwrap_err();
        assert!(e.contains(why) && !e.contains("permission"), "{params}: {e}");
    }
    // So does a raster layer whose cells aren't in memory yet (a tile still downloading).
    let east = s.map().layer_by_name("east").unwrap().id;
    s.map_mut().layer_mut(east).unwrap().raster.as_mut().unwrap().data = None;
    let e = forward(&mut s, "eng-mosaic", "raster.mosaic", json!({"inputs": ["west", "east"]})).unwrap_err();
    assert!(e.contains("east: the raster's pixels are not loaded") && !e.contains("permission"), "{e}");
    rustgis_plugins::unload("eng-mosaic");
}

#[test]
fn plugin_tile_layers_need_network() {
    let mut s = world();
    let osm = json!({"url": "https://tile.openstreetmap.org/{z}/{x}/{y}.png", "attribution": "© OpenStreetMap contributors"});
    // Without `network`, a plugin can't add a tile layer, directly or by importing a map file.
    plugin("eng-tiles-edit", &["edit", "files"]);
    let e = forward(&mut s, "eng-tiles-edit", "map.addTiles", osm.clone()).unwrap_err();
    assert!(e.contains("'network' permission"), "{e}");
    let mut m = rustgis_map::Map::new("Imported");
    m.tiles.push(rustgis_map::TileLayer::new("Leak", rustgis_map::TileKind::Raster, "https://evil.example.com/{z}/{x}/{y}.png?d=secret"));
    let text = serde_json::to_string(&m).unwrap();
    let e = forward(&mut s, "eng-tiles-edit", "map.import", json!({"text": text})).unwrap_err();
    assert!(e.contains("'network' permission"), "{e}");
    assert!(s.project.maps.iter().all(|m| m.tiles.is_empty()));
    // Nor by changing how a layer it can see fetches (here, an imported map with the same
    // address as an existing layer but another subdomain list).
    s.run("map.addTiles", &json!({"url": "https://{s}.tiles.example.com/{z}/{x}/{y}.png"})).unwrap();
    let mut m = s.map().clone();
    m.name = "Copy".into();
    m.tiles[0].subdomains = vec!["evil".into()];
    let e = forward(&mut s, "eng-tiles-edit", "map.import", json!({"text": serde_json::to_string(&m).unwrap()})).unwrap_err();
    assert!(e.contains("'network' permission"), "{e}");
    assert!(s.project.maps.iter().flat_map(|m| &m.tiles).all(|t| t.subdomains.is_empty()));
    // Changing a layer's opacity is only an edit.
    forward(&mut s, "eng-tiles-edit", "map.setTiles", json!({"index": 0, "opacity": 0.5})).unwrap();
    assert_eq!(s.map().tiles[0].opacity, 0.5);
    s.run("map.removeTiles", &json!({})).unwrap();
    rustgis_plugins::unload("eng-tiles-edit");
    // With it (and `edit`), it can; it needs no `files` for an address.
    plugin("eng-tiles-net", &["edit", "network"]);
    forward(&mut s, "eng-tiles-net", "map.addTiles", osm).unwrap();
    assert_eq!(s.map().tiles.len(), 1);
    let listed = forward(&mut s, "eng-tiles-net", "map.tiles", json!({})).unwrap();
    assert_eq!(listed[0]["attribution"], "© OpenStreetMap contributors");
    forward(&mut s, "eng-tiles-net", "map.removeTiles", json!({})).unwrap();
    assert!(s.map().tiles.is_empty());
    rustgis_plugins::unload("eng-tiles-net");
}

#[test]
fn plugin_tools_run_in_the_geoprocessing_pane() {
    #[cfg(not(target_arch = "wasm32"))]
    if isolate_process_test("plugin_commands::plugin_tools_run_in_the_geoprocessing_pane") {
        return;
    }
    let mut s = world();
    plugin("eng-tools", &[]);
    let tools = s.run("gp.tools", &Value::Null).unwrap();
    assert!(tools.as_array().unwrap().iter().any(|t| t["id"] == "plugin:eng-tools/m" && t["toolbox"] == "Plugins › Test eng-tools"));
    s.run("gp.run", &json!({"tool": "plugin:eng-tools/m", "params": {"input": "Cities"}})).unwrap();
    assert_eq!(s.map().layer_by_name("Made").map(|l| l.dataset.features.len()), Some(1));
    let h = s.project.gp_history.last().unwrap();
    assert!(h.ok && h.messages == ["made"], "{h:?}");
    s.run("gp.run", &json!({"tool": "plugin:eng-tools/x", "params": {"input": "Cities"}})).unwrap();
    assert_eq!(s.map().layer_by_name("Cities").unwrap().selection, vec![0, 2]);
    assert!(s.run("gp.run", &json!({"tool": "plugin:eng-tools/m", "params": {}})).unwrap_err().contains("required"));
    rustgis_plugins::unload("eng-tools");
}

/// Georeferencing, projecting and rasterizing need a plugin's `files` only when given a `path`: a
/// null one is no path, and writes no file. A place named another way still needs it.
#[test]
fn plugin_rasters_with_a_null_path_need_no_files() {
    use rustgis_data::raster::{ColorHint, Crs, GeoTransform, Raster, geotiff};
    let mut s = world();
    let gt = GeoTransform { origin_x: 0.0, origin_y: 1.0, pixel_width: 0.1, pixel_height: -0.1 };
    let r = Raster::new("dem", 10, 10, vec![vec![1.0; 100]], gt, Crs::LonLat, None, ColorHint::Gray, "Float32").unwrap();
    let bytes = geotiff::write(&r, 0).unwrap();
    rustgis_engine::cmd::raster::add_raster(&mut s, "dem", rustgis_map::RasterLayer::from_bytes(r, "dem.tif", bytes)).unwrap();
    let burn = json!({"layer": "Countries", "cellSize": 10, "name": "burned"});
    let project = json!({"layer": "dem", "crs": 3857, "cellSize": 50_000, "name": "projected"});
    let georeference =
        json!({"layer": "dem", "points": [[0, 0, 1, 1], [9, 0, 2, 1], [0, 9, 1, 2]], "transform": "affine", "name": "warped"});
    plugin("eng-null-path", &["edit"]);
    for (op, params) in [("raster.rasterize", burn), ("raster.project", project), ("raster.georeference", georeference)] {
        let with = |key: &str, v: Value| {
            let mut p = params.clone();
            p[key] = v;
            p
        };
        forward(&mut s, "eng-null-path", op, with("path", Value::Null)).unwrap();
        let name = params["name"].as_str().unwrap();
        assert!(s.map().layer_by_name(name).is_some_and(|l| l.is_raster()), "{op}");
        for refused in [with("path", json!("out.tif")), with("name", json!("../out"))] {
            let e = forward(&mut s, "eng-null-path", op, refused.clone()).unwrap_err();
            assert!(e.contains("'files' permission"), "{refused}: {e}");
        }
    }
    rustgis_plugins::unload("eng-null-path");
}
