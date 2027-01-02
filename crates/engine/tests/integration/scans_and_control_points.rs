use crate::common::georeference_fixture::{points_of, scan_layer};
use crate::common::raster_fixture::{dem_b64, out_raster};
use crate::common::world;
use rustgis_engine::Session;
use serde_json::{Value, json};

#[test]
fn raster_workflow_outputs_use_the_visible_layer_name() {
    let mut s = world();
    s.run("layer.addDataBytes", &json!({"fileName": "exportImage.tif", "data": dem_b64()})).unwrap();
    s.run("layer.rename", &json!({"layer": "exportImage", "name": "MDT Bogotá 2025"})).unwrap();
    for (command, mut p, expected) in [
        ("analysis.viewshed", json!({"lon": 10.0055, "lat": 45.0395}), "MDT Bogotá 2025_viewshed"),
        ("raster.function", json!({"function": "slope"}), "MDT Bogotá 2025_slope"),
        ("raster.functionChain", json!({"steps": [{"function": "slope"}, {"function": "aspect"}]}), "MDT Bogotá 2025_slope_aspect"),
    ] {
        p["layer"] = json!("mdt Bogotá 2025");
        let mut run = |params: &Value| {
            let result = s.run(command, params).unwrap();
            s.map().layer(result["layer"].as_u64().unwrap() as u32).unwrap().name.clone()
        };
        assert_eq!(run(&p), expected, "{command}");
        let custom = format!("Custom {command}");
        p["name"] = json!(custom);
        assert_eq!(run(&p), custom, "{command}");
    }
}

/// Warping through a known sheared affine puts every pixel where the matrix says: a bilinear
/// warp of a ramp reproduces the ramp at the pixel each output cell comes from, and the bright
/// pixel lands within half a cell of its place.
#[test]
fn a_warp_through_a_known_affine_puts_pixels_where_the_matrix_says() {
    let mut s = world();
    let (ramp, bright) = scan_layer(&mut s, "scan");
    // x = 500000 + 10 col + 2 row, y = 4000000 - 10 row + 1 col, in UTM 13N.
    let map = |c: f64, r: f64| (500_000.0 + 10.0 * c + 2.0 * r, 4_000_000.0 - 10.0 * r + c);
    let v = s
        .run(
            "raster.georeference",
            &json!({"layer": "scan", "transform": "affine", "pointsCrs": 32613, "crs": 32613, "points": points_of(map), "name": "warped", "resampling": "bilinear"}),
        )
        .unwrap();
    assert_eq!(v["crs"], "EPSG:32613", "{v}");
    let out = out_raster(&s, &v);
    assert!(
        s.map().layer_by_name("scan").unwrap().raster.as_ref().unwrap().preview_ok("test fixture").unwrap().width == 100,
        "the scan is kept"
    );
    // The cell is the root of the pixel's area: |10 × -10 - 2 × 1| = 102.
    let cell = 102f64.sqrt();
    assert!((out.transform.pixel_width - cell).abs() < 1e-9 && (out.transform.pixel_height + cell).abs() < 1e-9);
    // The grid covers the footprint, whose corners are the matrix's corners.
    let corners = [(0.0, 0.0), (100.0, 0.0), (0.0, 80.0), (100.0, 80.0)].map(|(c, r)| map(c, r));
    let (min_x, max_x) = corners.iter().fold((f64::MAX, f64::MIN), |(a, b), (x, _)| (a.min(*x), b.max(*x)));
    let (min_y, max_y) = corners.iter().fold((f64::MAX, f64::MIN), |(a, b), (_, y)| (a.min(*y), b.max(*y)));
    assert_eq!((out.transform.origin_x, out.transform.origin_y), (min_x, max_y));
    assert!(out.transform.origin_x + out.transform.pixel_width * f64::from(out.width) >= max_x);
    assert!(out.transform.origin_y + out.transform.pixel_height * f64::from(out.height) <= min_y);
    // The matrix's inverse takes a map position back to the scan.
    let det = 10.0 * -10.0 - 2.0 * 1.0;
    let back = |x: f64, y: f64| {
        let (dx, dy) = (x - 500_000.0, y - 4_000_000.0);
        ((-10.0 * dx - 2.0 * dy) / det, (-dx + 10.0 * dy) / det)
    };
    let (mut checked, mut empty) = (0, 0);
    for row in (0..i64::from(out.height)).step_by(7) {
        for col in (0..i64::from(out.width)).step_by(5) {
            let c = out.transform.to_world(col as f64 + 0.5, row as f64 + 0.5);
            let (sc, sr) = back(c.x, c.y);
            match out.value(0, col, row) {
                // Away from the scan's edge and its bright pixel the value is the ramp's there.
                Some(v) if (1.5..98.5).contains(&sc) && (1.5..78.5).contains(&sr) && (sc - 50.5).abs() > 2.0 && (sr - 40.5).abs() > 2.0 => {
                    assert!((v - ramp(sc, sr)).abs() < 1e-3, "cell {col},{row}: {v} against {}", ramp(sc, sr));
                    checked += 1;
                }
                Some(_) => {}
                None => {
                    assert!(!(0.0..100.0).contains(&sc) || !(0.0..80.0).contains(&sr), "cell {col},{row} comes from inside the scan");
                    empty += 1;
                }
            }
        }
    }
    assert!(checked > 100 && empty > 0, "{checked} checked, {empty} outside the scan");
    // The bright pixel: its intensity-weighted position is within half a cell of the matrix's.
    let (mut sum, mut sx, mut sy) = (0.0f64, 0.0f64, 0.0f64);
    for row in 0..i64::from(out.height) {
        for col in 0..i64::from(out.width) {
            if let Some(v) = out.value(0, col, row).filter(|v| *v > 1000.0) {
                let c = out.transform.to_world(col as f64 + 0.5, row as f64 + 0.5);
                sum += f64::from(v);
                sx += f64::from(v) * c.x;
                sy += f64::from(v) * c.y;
            }
        }
    }
    let (ex, ey) = map(bright.0, bright.1);
    assert!(
        sum > 0.0 && (sx / sum - ex).abs() <= cell / 2.0 && (sy / sum - ey).abs() <= cell / 2.0,
        "({}, {}) against ({ex}, {ey})",
        sx / sum,
        sy / sum
    );
}

/// #4714: without a transform a control point left out (`on: false`) isn't used, as with one.
#[test]
fn shift_and_scale_leaves_out_the_points_switched_off() {
    let mut s = world();
    scan_layer(&mut s, "scan");
    let good = json!([[0, 0, 10.0, 50.0], [100, 80, 10.1, 49.92]]);
    let id = s.map().layer_by_name("scan").unwrap().id;
    s.run("raster.georeference", &json!({"layer": "scan", "points": good})).unwrap();
    let wanted = s.map().layer(id).unwrap().extent();
    // The same layer, placed again from a third point that is wrong and left out.
    scan_layer(&mut s, "again");
    let id = s.map().layer_by_name("again").unwrap().id;
    let with_off = json!([[0, 0, 10.0, 50.0], [50, 40, 99.0, -5.0, false], [100, 80, 10.1, 49.92]]);
    s.run("raster.georeference", &json!({"layer": "again", "points": with_off})).unwrap();
    assert_eq!(s.map().layer(id).unwrap().extent(), wanted);
    // With neither points nor an extent, it says what to give.
    assert!(s.run("raster.georeference", &json!({"layer": "again"})).unwrap_err().contains("give control points or an extent"));
    // What isn't a switch is refused, as with a transform, and so are more points than a fit takes: none is cut off unsaid.
    for points in [
        json!([[0, 0, 10.0, 50.0, "no"], [100, 80, 10.1, 49.92]]),
        json!([[0, 0, 10.0, 50.0, 2], [100, 80, 10.1, 49.92]]),
        json!([[0, 0, 10.0, 50.0, 0.5], [100, 80, 10.1, 49.92]]),
        Value::Array(vec![json!([0, 0, 10.0, 50.0]); 1001]),
    ] {
        let error = s.run("raster.georeference", &json!({"layer": "again", "points": points})).unwrap_err();
        let with_transform = s.run("raster.georeference", &json!({"layer": "again", "points": points, "transform": "affine"})).unwrap_err();
        assert_eq!(error, with_transform);
    }
}

/// #4800: shift and scale reads the points in the file's pixels, as a transform does, also on a raster
/// read at a step.
#[test]
fn shift_and_scale_takes_the_files_pixels_on_a_raster_read_at_a_step() {
    let mut s = world();
    scan_layer(&mut s, "whole");
    let id = s.map().layer_by_name("whole").unwrap().id;
    s.run("raster.georeference", &json!({"layer": "whole", "points": [[0, 0, 10.0, 50.0], [100, 80, 10.1, 49.92]]})).unwrap();
    let wanted = s.map().layer(id).unwrap().extent();
    scan_layer(&mut s, "reduced");
    let id = s.map().layer_by_name("reduced").unwrap().id;
    let raster = s.map_mut().layer_mut(id).unwrap().raster.as_mut().unwrap();
    let held = (**raster.data.take().unwrap().preview_ok("building a test overview")).clone();
    raster.data = Some(rustgis_data::raster::LayerPixels::new(std::sync::Arc::new(held.read_at_step(2, (200, 160)))));
    let points = json!({"layer": "reduced", "points": [[0, 0, 10.0, 50.0], [200, 160, 10.1, 49.92]]});
    s.run("raster.georeference", &points).unwrap();
    assert_eq!(s.map().layer(id).unwrap().extent(), wanted);
    // It keeps the file's grid, so the same points place it the same again.
    let placed = s.map().layer(id).unwrap().raster.as_ref().unwrap().preview_ok("test fixture").cloned().unwrap();
    assert_eq!((placed.file_pixels(), placed.overview), ((2.0, 2.0), Some((200, 160))));
    s.run("raster.georeference", &points).unwrap();
    assert_eq!(s.map().layer(id).unwrap().extent(), wanted);
}

/// #4714: a typed coordinate system's note is said once for a warp made ahead, as for one made here: the
/// request is checked as it starts and again as it lands, and only the landing says it.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_warp_made_ahead_says_a_typed_systems_note_once() {
    use rustgis_analysis::control::Control;
    let mut s = world();
    scan_layer(&mut s, "scan");
    // A definition read with a note (an equidistant cylindrical on method 1028).
    let wkt = include_str!("../../../data/src/raster/wkt2_corpus.tsv")
        .lines()
        .find(|row| row.starts_with("EPSG:4087\t"))
        .unwrap()
        .split('\t')
        .nth(5)
        .unwrap();
    let map = |c: f64, r: f64| (1_000_000.0 + 1000.0 * c, 5_000_000.0 - 1000.0 * r);
    let asked = |name: &str| json!({"layer": "scan", "transform": "affine", "pointsCrs": wkt, "points": points_of(map), "name": name});
    let said = |s: &Session, mark| s.notices_since(mark).iter().filter(|n| n.text.contains("EPSG method 1028")).count();
    let mark = s.notice_mark();
    s.run("raster.georeference", &asked("here")).unwrap();
    let here = said(&s, mark);
    assert_eq!(here, 1, "the note is said where the warp is made here");
    let mark = s.notice_mark();
    let read =
        rustgis_engine::cmd::reads::read_ahead(&mut s, "raster.georeference", &asked("ahead")).unwrap().run(&Control::new()).unwrap();
    rustgis_engine::cmd::reads::read_land(&mut s, read).unwrap();
    assert_eq!(said(&s, mark), here);
}

/// #4714: a warp made ahead on a thread says what the conversions it made say, as the one made here does:
/// a system whose most accurate transformation needs a datum grid RustGIS doesn't have (NAD27 to WGS 84)
/// places the points less accurately, and that is said (Never silent), however the warp was made.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_warp_made_ahead_says_a_missing_datum_grid() {
    use rustgis_analysis::control::Control;
    use rustgis_data::loss::LossCode::ApproximatedTransformation;
    let mut s = world();
    scan_layer(&mut s, "scan");
    let map = |c: f64, r: f64| (-80.0 + c * 1e-4, 40.0 - r * 1e-4);
    let asked = |name: &str| json!({"layer": "scan", "transform": "affine", "pointsCrs": 4267, "crs": 4326, "points": points_of(map), "name": name});
    let said = |s: &Session, mark| s.notices_since(mark).iter().filter(|n| n.loss() == Some(ApproximatedTransformation)).count();
    let mark = s.notice_mark();
    s.run("raster.georeference", &asked("here")).unwrap();
    let here = said(&s, mark);
    assert!(here > 0, "the grid is said where the warp is made here");
    let mark = s.notice_mark();
    let read =
        rustgis_engine::cmd::reads::read_ahead(&mut s, "raster.georeference", &asked("ahead")).unwrap().run(&Control::new()).unwrap();
    rustgis_engine::cmd::reads::read_land(&mut s, read).unwrap();
    assert_eq!(said(&s, mark), here);
}

/// #5207: a control point file's text goes in and out of the table: the points come back as they went, a switched-off
/// point stays off, the residuals are the fit's, and what a format can't hold or a row can't be read is said with its code.
#[test]
fn control_point_files_round_trip_and_say_what_they_lose() {
    let mut s = world();
    let points = json!([
        [10.0, 20.0, -74.0, 4.5],
        [300.5, 40.25, -73.0, 4.4, 1],
        [50.0, 400.0, -74.1, 3.9, 0],
        [320.0, 410.0, -72.9, 3.8, true],
        [5.0, 205.0, -74.05, 4.2]
    ]);
    let target = json!({"id": "file:scan.tif", "width": 640, "height": 480});
    for format in ["points", "csv"] {
        let mark = s.notice_mark();
        let w = s.run("raster.gcpWrite", &json!({"points": points, "crs": "EPSG:4326", "format": format, "transform": "affine"})).unwrap();
        // The points are all written; neither format holds the transformation, and that is the one thing said.
        assert_eq!(s.notices_since(mark).len(), 1, "{format}: {:?}", s.notices_since(mark));
        assert!(s.notices_since(mark).iter().all(|n| n.text.contains("doesn't hold the transformation")), "{format}");
        let mark = s.notice_mark();
        s.run("raster.gcpWrite", &json!({"points": points, "crs": "EPSG:4326", "format": format, "transform": "similarity"})).unwrap();
        assert_eq!(s.notices_since(mark).len(), 1);
        let mark = s.notice_mark();
        s.run("raster.gcpWrite", &json!({"points": points, "crs": "EPSG:4326", "format": format})).unwrap();
        // With none given the residuals are those of `raster.gcpFit`'s default fit and no transformation is named: nothing said.
        assert_eq!(s.notices_since(mark).len(), 0, "{format}: {:?}", s.notices_since(mark));
        // "shift" is Shift and scale only: it makes no fit, so a `.points` file has 0 for its residuals, and says so.
        let mark = s.notice_mark();
        s.run("raster.gcpWrite", &json!({"points": points, "crs": "EPSG:4326", "format": format, "transform": "shift"})).unwrap();
        assert_eq!(s.notices_since(mark).len(), usize::from(format == "points"), "{format}: {:?}", s.notices_since(mark));
        assert!(s.notices_since(mark).iter().all(|n| n.text.contains("Shift and scale only makes no fit")), "{format}");
        let r = s.run("raster.gcpRead", &json!({"text": w["text"]})).unwrap();
        assert_eq!((r["format"].as_str(), r["count"].as_u64(), r["crs"].as_str()), (Some(format), Some(5), Some("EPSG:4326")));
        assert_eq!(r["points"][2], json!([50.0, 400.0, -74.1, 3.9, false]), "{format}: the switch stays off");
        assert_eq!(r["points"][1], json!([300.5, 40.25, -73.0, 4.4, true]));
    }
    let mark = s.notice_mark();
    let w = s
        .run("raster.gcpWrite", &json!({"points": points, "crs": "EPSG:4326", "format": "iiif", "transform": "affine", "target": target}))
        .unwrap();
    assert_eq!(s.notices_since(mark).len(), 1, "the switched-off point has no place in IIIF: {:?}", s.notices_since(mark));
    assert_eq!(w["count"], 4, "the points the file holds: the one switched off is left out");
    let r = s.run("raster.gcpRead", &json!({"text": w["text"], "format": "iiif"})).unwrap();
    assert_eq!((r["count"].as_u64(), r["transformation"].as_str(), r["crs"].as_str()), (Some(4), Some("affine"), Some("EPSG:4326")));

    // The names QGIS and GDAL give a transformation are read, and IIIF holds the ones it has: no notice of a lost one.
    for (alias, order) in [("polynomial1", 1), ("affine", 1), ("polynomial2", 2)] {
        let mark = s.notice_mark();
        let w = s
            .run("raster.gcpWrite", &json!({"points": points, "crs": "EPSG:4326", "format": "iiif", "transform": alias, "target": target}))
            .unwrap();
        let v: Value = serde_json::from_str(w["text"].as_str().unwrap()).unwrap();
        assert_eq!(v["body"]["transformation"]["options"]["order"], order, "{alias}");
        assert!(s.notices_since(mark).iter().all(|n| !n.text.contains("IIIF has no transformation")), "{alias}");
    }
    let mark = s.notice_mark();
    let r = s.run("raster.gcpRead", &json!({"text": "sourceX,sourceY,mapX,mapY\n1,2,3,4\nx,2,3,4\n5,6,7,8\n"})).unwrap();
    assert_eq!(r["count"], 2);
    assert_eq!(s.notices_since(mark).len(), 2, "the row skipped and the system assumed are losses: {:?}", s.notices_since(mark));

    // A system typed as a definition keeps the note it has, and the command says it.
    let bound = r#"BOUNDCRS[SOURCECRS[PROJCRS["unknown",BASEGEOGCRS["unknown",DATUM["North American Datum 1927",ELLIPSOID["Clarke 1866",6378206.4,294.978698213898,LENGTHUNIT["metre",1]],ID["EPSG",6267]],PRIMEM["Greenwich",0,ANGLEUNIT["degree",0.0174532925199433],ID["EPSG",8901]]],CONVERSION["UTM zone 17N",METHOD["Transverse Mercator",ID["EPSG",9807]],PARAMETER["Latitude of natural origin",0,ANGLEUNIT["degree",0.0174532925199433],ID["EPSG",8801]],PARAMETER["Longitude of natural origin",-81,ANGLEUNIT["degree",0.0174532925199433],ID["EPSG",8802]],PARAMETER["Scale factor at natural origin",0.9996,SCALEUNIT["unity",1],ID["EPSG",8805]],PARAMETER["False easting",500000,LENGTHUNIT["metre",1],ID["EPSG",8806]],PARAMETER["False northing",0,LENGTHUNIT["metre",1],ID["EPSG",8807]],ID["EPSG",16017]],CS[Cartesian,2],AXIS["(E)",east,ORDER[1],LENGTHUNIT["metre",1,ID["EPSG",9001]]],AXIS["(N)",north,ORDER[2],LENGTHUNIT["metre",1,ID["EPSG",9001]]]]],TARGETCRS[GEOGCRS["WGS 84",DATUM["World Geodetic System 1984",ELLIPSOID["WGS 84",6378137,298.257223563,LENGTHUNIT["metre",1]]],PRIMEM["Greenwich",0,ANGLEUNIT["degree",0.0174532925199433]],CS[ellipsoidal,2],AXIS["latitude",north,ORDER[1],ANGLEUNIT["degree",0.0174532925199433]],AXIS["longitude",east,ORDER[2],ANGLEUNIT["degree",0.0174532925199433]],ID["EPSG",4326]]],ABRIDGEDTRANSFORMATION["unknown to WGS84",METHOD["NTv2",ID["EPSG",9615]],PARAMETERFILE["Latitude and longitude difference file","conus",ID["EPSG",8656]]]]"#;
    // A system read from a definition is answered as that definition, which parses back as the same system: its PROJ
    // string has lost the units and axes, and a grid it names makes it unreadable.
    let r = s.run("raster.gcpRead", &json!({"text": format!("#CRS: {bound}\n500000,5000000,1,2\n"), "format": "csv"})).unwrap();
    assert!(r["crs"].as_str().is_some_and(|c| c.starts_with("BOUNDCRS[")), "{}", r["crs"]);
    assert_eq!(rustgis_data::raster::Crs::parse(r["crs"].as_str().unwrap()), rustgis_data::raster::Crs::parse(bound));
    let mark = s.notice_mark();
    s.run("raster.gcpWrite", &json!({"points": points, "crs": bound, "format": "csv"})).unwrap();
    assert!(s.notices_since(mark).iter().any(|n| n.text.starts_with("crs: ")), "{:?}", s.notices_since(mark));

    for bad in [
        json!({"points": points, "crs": "EPSG:4326", "format": "iiif"}),
        json!({"points": points, "crs": "EPSG:4326", "format": "shp"}),
        json!({"points": points, "crs": "nowhere", "format": "csv"}),
        json!({"points": [], "crs": "EPSG:4326", "format": "csv"}),
        json!({"points": points, "crs": "EPSG:4326", "format": "csv", "transform": "magic"}),
        json!({"points": points, "crs": "EPSG:4326", "format": "iiif", "target": {"id": "", "width": 1, "height": 1}}),
        json!({"points": points, "crs": "EPSG:4326", "format": "iiif", "target": {"id": "a", "width": 0, "height": 1}}),
    ] {
        assert!(s.run("raster.gcpWrite", &bad).is_err(), "{bad}");
    }
    for bad in [json!({}), json!({"text": ""}), json!({"text": "1,2,3,4", "format": "shp"}), json!({"text": 5})] {
        assert!(s.run("raster.gcpRead", &bad).is_err(), "{bad}");
    }
}

/// #5323: the full control-point answers stay unchanged for every existing caller, while an MCP client can page
/// either the points read or the text written without its 40,000-byte result preview replacing the structured answer.
#[test]
fn large_control_point_files_can_be_paged_without_changing_full_answers() {
    const MCP_RESULT_BYTES: usize = 40_000;
    let mut s = world();
    let points: Vec<Value> = (0..rustgis_data::gcp_file::MAX_POINTS)
        .map(|i| {
            let n = i as f64;
            json!([n + 0.123_456_789, n + 0.987_654_321, -123.456_789_012_345 + n / 10_000.0, 45.678_901_234_567 + n / 10_000.0])
        })
        .collect();

    let write_params = json!({"points": &points, "crs": "EPSG:4326", "format": "csv"});
    let full_write = s.run("raster.gcpWrite", &write_params).unwrap();
    let full_text = full_write["text"].as_str().unwrap();
    assert!(full_write.get("offset").is_none() && full_write.get("total_bytes").is_none(), "the default answer has its original shape");
    assert!(full_write.to_string().len() > MCP_RESULT_BYTES, "the fixture must cross MCP's default result budget");

    let mut rebuilt = String::new();
    let mut offset = 0_u64;
    loop {
        let page = s
            .run("raster.gcpWrite", &json!({"points": &points, "crs": "EPSG:4326", "format": "csv", "offset": offset, "limit": 6000}))
            .unwrap();
        assert!(page.to_string().len() < MCP_RESULT_BYTES, "{offset}: {} bytes", page.to_string().len());
        assert_eq!(page["offset"], offset);
        assert_eq!(page["total_bytes"], full_text.len());
        rebuilt.push_str(page["text"].as_str().unwrap());
        let Some(next) = page.get("next_offset").and_then(Value::as_u64) else {
            assert_eq!(page["truncated"], true, "the final non-first page is still a slice of the whole file");
            break;
        };
        assert!(next > offset, "every page makes progress");
        offset = next;
    }
    assert_eq!(rebuilt, full_text);

    let full_read = s.run("raster.gcpRead", &json!({"text": full_text, "format": "csv"})).unwrap();
    assert_eq!(full_read["points"].as_array().map(Vec::len), Some(points.len()));
    assert!(full_read.get("offset").is_none() && full_read.get("total_points").is_none(), "the default answer has its original shape");
    assert!(full_read.to_string().len() > MCP_RESULT_BYTES, "the fixture must cross MCP's default result budget");

    let mut rebuilt_points = Vec::new();
    let mut offset = 0_u64;
    loop {
        let page = s.run("raster.gcpRead", &json!({"text": full_text, "format": "csv", "offset": offset, "limit": 73})).unwrap();
        assert!(page.to_string().len() < MCP_RESULT_BYTES, "{offset}: {} bytes", page.to_string().len());
        assert_eq!(page["offset"], offset);
        assert_eq!(page["total_points"], points.len());
        rebuilt_points.extend(page["points"].as_array().into_iter().flatten().cloned());
        let Some(next) = page.get("next_offset").and_then(Value::as_u64) else {
            break;
        };
        assert!(next > offset, "every page makes progress");
        offset = next;
    }
    assert_eq!(rebuilt_points, *full_read["points"].as_array().unwrap());

    // Multi-byte UTF-8 boundary handling and invalid paging bounds.
    let utf8_id = "https://example.org/café/canvas";
    let iiif_full = s
        .run(
            "raster.gcpWrite",
            &json!({"points": &points[..2], "crs": "EPSG:4326", "format": "iiif", "target": {"id": utf8_id, "width": 100, "height": 100}}),
        )
        .unwrap();
    let iiif_text = iiif_full["text"].as_str().unwrap();
    let accent = iiif_text.find('é').unwrap();
    let err = s
        .run(
            "raster.gcpWrite",
            &json!({"points": &points[..2], "crs": "EPSG:4326", "format": "iiif", "target": {"id": utf8_id, "width": 100, "height": 100}, "offset": accent + 1, "limit": 10}),
        )
        .unwrap_err();
    assert!(err.contains("UTF-8 character boundary"), "{err}");
    let single = s
        .run(
            "raster.gcpWrite",
            &json!({"points": &points[..2], "crs": "EPSG:4326", "format": "iiif", "target": {"id": utf8_id, "width": 100, "height": 100}, "offset": accent, "limit": 1}),
        )
        .unwrap();
    assert_eq!(single["text"], "é");
    assert_eq!(single["next_offset"], accent + 'é'.len_utf8());
    assert!(s.run("raster.gcpRead", &json!({"text": full_text, "format": "csv", "limit": 0})).is_err());
    assert!(s.run("raster.gcpWrite", &json!({"points": &points[..2], "crs": "EPSG:4326", "format": "csv", "limit": 6001})).is_err());
}

/// #5207: the residuals of a `.points` file come from a fit made here, on the window's thread: a spline over what its
/// leave-one-out takes isn't fitted, its file says 0, and a notice says so; a smaller one writes them.
#[test]
fn a_spline_too_big_to_fit_here_writes_zero_residuals_and_says_so() {
    let mut s = world();
    let points = |n: usize| -> Vec<Value> {
        (0..n)
            .map(|i| {
                json!([
                    (i % 20) as f64 * 10.0 + (i % 7) as f64,
                    (i / 20) as f64 * 10.0 + (i % 5) as f64,
                    -74.0 + i as f64 * 0.001,
                    4.0 + (i % 13) as f64 * 0.001
                ])
            })
            .collect()
    };
    let big = s.notice_mark();
    let w =
        s.run("raster.gcpWrite", &json!({"points": points(251), "crs": "EPSG:4326", "format": "points", "transform": "spline"})).unwrap();
    // The residuals not written, and the transformation the format doesn't hold.
    let said = |s: &Session, mark| s.notices_since(mark).iter().map(|n| n.text.clone()).collect::<Vec<_>>();
    assert!(said(&s, big).iter().any(|t| t.contains("aren't written")) && said(&s, big).len() == 2, "{:?}", said(&s, big));
    assert!(w["text"].as_str().unwrap().lines().skip(2).all(|l| l.ends_with(",0,0,0")));
    let small = s.notice_mark();
    s.run("raster.gcpWrite", &json!({"points": points(40), "crs": "EPSG:4326", "format": "points", "transform": "spline"})).unwrap();
    assert!(said(&s, small).iter().all(|t| !t.contains("aren't written")) && said(&s, small).len() == 1, "{:?}", said(&s, small));
}

/// #5207: a point the fit can't take through has no residual: a `.points` file writes it as 0 and says how many; a clean fit
/// says nothing of the kind.
#[test]
fn a_point_with_no_residual_is_written_as_zero_and_said() {
    let mut s = world();
    // A strong perspective (x = c / (1 + c/2), y = r / (1 + c/2)): four points fit it exactly, and a point off the fit, at
    // x = 2 where the inverse has its horizon, can't be taken to a pixel.
    let clean = json!([[0.0, 0.0, 0.0, 0.0], [2.0, 0.0, 1.0, 0.0], [0.0, -2.0, 0.0, 2.0], [2.0, -2.0, 1.0, 1.0]]);
    let mark = s.notice_mark();
    s.run("raster.gcpWrite", &json!({"points": clean, "crs": "EPSG:4326", "format": "points", "transform": "projective"})).unwrap();
    assert!(s.notices_since(mark).iter().all(|n| !n.text.contains("no residual")), "{:?}", s.notices_since(mark));
    let horizon =
        json!([[0.0, 0.0, 0.0, 0.0], [2.0, 0.0, 1.0, 0.0], [0.0, -2.0, 0.0, 2.0], [2.0, -2.0, 1.0, 1.0], [1.0, -1.0, 2.0, 1.0, 0]]);
    let mark = s.notice_mark();
    let w =
        s.run("raster.gcpWrite", &json!({"points": horizon, "crs": "EPSG:4326", "format": "points", "transform": "projective"})).unwrap();
    assert!(
        s.notices_since(mark).iter().any(|n| n.text.contains("1 point(s) have no residual") && n.loss().is_some()),
        "{:?}",
        s.notices_since(mark)
    );
    assert!(w["text"].as_str().unwrap().lines().last().unwrap().ends_with(",0,0,0"));
}

/// A 30° rotation, nearest sampling, replacing the layer's raster: the cells of the bright pixel
/// are centred within half a cell of its place, and the grid's corners outside the turned image
/// are no data.
#[test]
fn a_warp_through_a_known_rotation_puts_pixels_where_the_turn_says() {
    let mut s = world();
    let (_, bright) = scan_layer(&mut s, "scan");
    let (sin, cos) = 30f64.to_radians().sin_cos();
    // Ten metres a pixel, turned 30° about the origin (rows still run down the picture).
    let map = |c: f64, r: f64| (500_000.0 + 10.0 * (c * cos + r * sin), 4_000_000.0 + 10.0 * (c * sin - r * cos));
    let v = s
        .run(
            "raster.georeference",
            &json!({"layer": "scan", "transform": "similarity", "pointsCrs": 32613, "crs": "EPSG:32613", "points": points_of(map), "resampling": "nearest", "cellSize": 2.5}),
        )
        .unwrap();
    let out = out_raster(&s, &v);
    assert_eq!(
        s.map().layer_by_name("scan").unwrap().raster.as_ref().unwrap().preview_ok("test fixture").unwrap().width,
        out.width,
        "replaced in place"
    );
    assert!(out.width > 400, "the turned image needs a wider grid than its 1000 m / 2.5 m: {}", out.width);
    // Nearest keeps the values: the bright pixel's cells are 5000, a square 10 m across turned 30°.
    let (mut n, mut sx, mut sy) = (0.0f64, 0.0f64, 0.0f64);
    for row in 0..i64::from(out.height) {
        for col in 0..i64::from(out.width) {
            if out.value(0, col, row) == Some(5000.0) {
                let c = out.transform.to_world(col as f64 + 0.5, row as f64 + 0.5);
                n += 1.0;
                sx += c.x;
                sy += c.y;
            }
        }
    }
    let (ex, ey) = map(bright.0, bright.1);
    let cell = out.transform.pixel_width;
    // About 100 / 6.25 = 16 cells.
    assert!((10.0..=22.0).contains(&n), "{n} cells");
    assert!((sx / n - ex).abs() <= cell / 2.0 && (sy / n - ey).abs() <= cell / 2.0, "({}, {}) against ({ex}, {ey})", sx / n, sy / n);
    // The turned rectangle leaves the box's corners empty.
    assert_eq!(out.value(0, 0, 0), None);
    assert_eq!(out.value(0, i64::from(out.width) - 1, i64::from(out.height) - 1), None);
    // At its default the cell is the pixel's 10 m.
    let d = s
        .run(
            "raster.georeference",
            &json!({"layer": "scan", "transform": "similarity", "pointsCrs": 32613, "crs": 32613, "points": points_of(map), "name": "d"}),
        )
        .unwrap();
    assert!((out_raster(&s, &d).transform.pixel_width - 10.0).abs() < 1e-6);
}

/// Control points in longitude/latitude, warped into UTM: every cell holds the scan's value at
/// the pixel the projection takes the cell's centre back to.
#[test]
fn a_warp_reprojects_from_the_points_crs() {
    use rustgis_data::raster::Crs;
    let mut s = world();
    let (ramp, bright) = scan_layer(&mut s, "scan");
    // A north-up block at 40°N, 105°W, a thousandth of a degree a pixel.
    let map = |c: f64, r: f64| (-105.0 + c * 0.001, 40.0 - r * 0.001);
    let v = s
        .run(
            "raster.georeference",
            &json!({"layer": "scan", "transform": "affine", "crs": 32613, "pointsCrs": "EPSG:4326", "points": points_of(map), "name": "utm"}),
        )
        .unwrap();
    let out = out_raster(&s, &v);
    assert_eq!(out.crs.epsg(), 32613);
    let t = Crs::from_epsg(32613).unwrap().transformer().unwrap();
    let mut checked = 0;
    for row in (0..i64::from(out.height)).step_by(3) {
        for col in (0..i64::from(out.width)).step_by(3) {
            let c = out.transform.to_world(col as f64 + 0.5, row as f64 + 0.5);
            let ll = t.to_lonlat(c).unwrap();
            let (sc, sr) = ((ll.x + 105.0) / 0.001, (40.0 - ll.y) / 0.001);
            if (2.0..98.0).contains(&sc) && (2.0..78.0).contains(&sr) && (sc - 50.5).abs() > 2.5 && (sr - 40.5).abs() > 2.5 {
                let got = out.value(0, col, row).unwrap();
                assert!((got - ramp(sc, sr)).abs() < 0.05, "cell {col},{row}: {got} against {}", ramp(sc, sr));
                checked += 1;
            }
        }
    }
    assert!(checked > 100, "{checked}");
    // The bright pixel's own UTM position is within a cell of a bright cell.
    let (lon, lat) = map(bright.0, bright.1);
    let at = t.from_lonlat(rustgis_geom::Coord::new(lon, lat)).unwrap();
    let (col, row) = out.transform.to_pixel(at);
    let (col, row) = (col.floor() as i64, row.floor() as i64);
    let near = (-1..=1)
        .flat_map(|dy| (-1..=1).map(move |dx| (dx, dy)))
        .filter_map(|(dx, dy)| out.value(0, col + dx, row + dy))
        .fold(f32::MIN, f32::max);
    assert!(near > 500.0, "{near}");
}

/// A 48-bit colour scan (UInt16 RGB) warps with alpha the renderer reads as opaque (it takes
/// alpha as 0–255 in every type), and the COG keeps the 16-bit type.
#[test]
fn a_sixteen_bit_colour_warp_is_opaque_to_the_renderer() {
    use rustgis_data::raster::{ColorHint, Crs, GeoTransform, Raster};
    let mut s = world();
    let n = 60 * 40;
    let bands = vec![vec![60_000.0; n], vec![30_000.0; n], vec![1000.0; n]];
    let gt = GeoTransform { origin_x: 0.0, origin_y: 40.0, pixel_width: 1.0, pixel_height: -1.0 };
    let r = Raster::new("deep", 60, 40, bands, gt, Crs::LonLat, None, ColorHint::Rgb { alpha: false }, "UInt16").unwrap();
    let bytes = rustgis_data::raster::geotiff::write(&r, 0).unwrap();
    rustgis_engine::cmd::raster::add_raster(&mut s, "deep", rustgis_map::RasterLayer::from_bytes(r, "deep.tif", bytes)).unwrap();
    let (sin, cos) = 20f64.to_radians().sin_cos();
    let map = |c: f64, r: f64| (500_000.0 + 10.0 * (c * cos + r * sin), 4_000_000.0 + 10.0 * (c * sin - r * cos));
    let pts: Vec<Value> =
        [(0.0, 0.0), (60.0, 0.0), (0.0, 40.0), (60.0, 40.0)].iter().map(|&(c, r)| json!([c, r, map(c, r).0, map(c, r).1])).collect();
    let path = std::env::temp_dir().join(format!("rustgis-deep-{}.tif", std::process::id()));
    let v = s
        .run("raster.georeference", &json!({"layer": "deep", "transform": "similarity", "pointsCrs": 32613, "points": pts, "name": "w", "path": path.display().to_string()}))
        .unwrap();
    let out = out_raster(&s, &v);
    assert_eq!(out.color, ColorHint::Rgb { alpha: true });
    let (mid_c, mid_r) = (i64::from(out.width) / 2, i64::from(out.height) / 2);
    // The renderer clamps alpha to 0–255: inside is 255, the collar 0.
    let alpha = |c, r| out.value(3, c, r).map(|v| v.clamp(0.0, 255.0) as u8);
    assert_eq!((alpha(mid_c, mid_r), alpha(0, 0)), (Some(255), Some(0)));
    let back = rustgis_data::raster::read_path(&path).unwrap();
    assert_eq!((back.data_type.as_str(), back.band_count()), ("UInt16", 4));
    assert_eq!(back.value(0, mid_c, mid_r), Some(60_000.0));
    std::fs::remove_file(&path).ok();
}

/// A warp written as a COG becomes the layer's file; the options are checked.
#[test]
fn a_warp_can_write_a_cog_and_refuses_what_it_cannot_place() {
    let mut s = world();
    scan_layer(&mut s, "scan");
    let map = |c: f64, r: f64| (500_000.0 + 10.0 * c, 4_000_000.0 - 10.0 * r);
    let dir = std::env::temp_dir().join(format!("rustgis-warp-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("warped.tif");
    let v = s
        .run(
            "raster.georeference",
            &json!({"layer": "scan", "transform": "affine", "pointsCrs": 32613, "crs": 32613, "points": points_of(map), "resampling": "cubic", "cellSize": 5, "name": "w", "path": path.display().to_string()}),
        )
        .unwrap();
    assert_eq!(v["cog"]["overviews"], 0, "200 × 160 is one tile: {v}");
    assert_eq!((v["width"].as_u64(), v["height"].as_u64()), (Some(200), Some(160)), "half-size cells double the grid");
    let back = rustgis_data::raster::read_path(&path).unwrap();
    assert_eq!((back.width, back.height, back.crs.epsg()), (200, 160, 32613));
    assert_eq!(back.transform.origin_x, 500_000.0);
    let layer = s.map().layer_by_name("w").unwrap().raster.as_ref().unwrap();
    assert_eq!(layer.path.as_deref(), Some(path.display().to_string().as_str()), "the file is the layer's source");
    // The same command without a transform is the old north-up fit.
    s.run("raster.georeference", &json!({"layer": "scan", "extent": [10.0, 45.0, 10.1, 45.08]})).unwrap();
    let ok = json!({"layer": "scan", "transform": "affine", "pointsCrs": 32613, "crs": 32613, "points": points_of(map)});
    s.run("raster.georeference", &ok).unwrap();
    for (k, bad) in [
        ("transform", json!("warp")),
        ("transform", json!(7)),
        ("crs", json!("EPSG:99999999")),
        ("crs", json!(-1)),
        ("crs", json!(1e30)),
        ("pointsCrs", json!([])),
        ("resampling", json!("lanczos")),
        ("cellSize", json!(0)),
        ("cellSize", json!(-3)),
        ("cellSize", json!(1e-9)),
        ("cellSize", json!("x")),
        ("path", json!("warped.png")),
        ("path", json!(5)),
        ("points", json!([[0, 0, 1, 1]])),
    ] {
        let mut p = ok.clone();
        p[k] = bad.clone();
        assert!(s.run("raster.georeference", &p).is_err(), "{k} = {bad}");
    }
    // A fit that collapses the image onto a line has no grid.
    assert!(
        s.run(
            "raster.georeference",
            &json!({"layer": "scan", "transform": "affine", "pointsCrs": 32613, "crs": 32613, "points": points_of(|c, _| (c, c))})
        )
        .is_err()
    );
    std::fs::remove_dir_all(&dir).ok();
}

/// A hillshade is made as bytes, 1–255 with 0 for no data, so it is exported as 8-bit samples (a
/// GeoTIFF and a COG); it is still drawn as a grey stretch, even of a plane with a single shade,
/// which as whole numbers would otherwise be drawn as classes. A chain ending in one is the same.
#[test]
fn hillshade_is_made_and_written_as_bytes() {
    use base64::Engine;
    use rustgis_data::raster::{ColorHint, Crs, GeoTransform, Raster, geotiff};
    let mut s = world();
    s.run("layer.addDataBytes", &json!({"fileName": "dem.tif", "data": dem_b64()})).unwrap();
    let gt = GeoTransform { origin_x: 10.0, origin_y: 45.04, pixel_width: 0.001, pixel_height: -0.001 };
    let plane = Raster::new("plane", 10, 10, vec![vec![50.0; 100]], gt, Crs::LonLat, None, ColorHint::Gray, "Float32").unwrap();
    let plane = base64::engine::general_purpose::STANDARD.encode(geotiff::write(&plane, 0).unwrap());
    s.run("layer.addDataBytes", &json!({"fileName": "plane.tif", "data": plane})).unwrap();
    let shade = |s: &mut Session, cmd: &str, p: Value| {
        let r = s.run(cmd, &p).unwrap_or_else(|e| panic!("{cmd} {p}: {e}"));
        let l = s.map().layer(r["layer"].as_u64().unwrap() as u32).unwrap().raster.clone().unwrap();
        let d = l.preview_ok("test fixture").cloned().unwrap();
        assert_eq!((d.data_type.as_str(), d.nodata), ("UInt8", Some(0.0)), "{cmd} {p}");
        assert!(matches!(l.style.renderer, rustgis_map::RasterRenderer::Stretch { .. }), "{cmd} {p}: {:?}", l.style.renderer);
        (s.map().layer(r["layer"].as_u64().unwrap() as u32).unwrap().name.clone(), d)
    };
    let (hill, d) = shade(&mut s, "raster.function", json!({"layer": "dem", "function": "hillshade"}));
    let st = &d.bands[0].stats;
    assert!(st.min >= 1.0 && st.max <= 255.0 && st.count == 1600, "{st:?}");
    let (_, flat) = shade(&mut s, "raster.function", json!({"layer": "plane", "function": "hillshade"}));
    assert_eq!(flat.bands[0].stats.categories.as_ref().map(Vec::len), Some(1));
    let steps = json!([{"function": "bandMath", "expression": "b1 * 2"}, {"function": "hillshade"}]);
    shade(&mut s, "raster.functionChain", json!({"layer": "dem", "steps": steps}));
    // A step after a hillshade reads its no-data, and makes floats again.
    let r = s
        .run(
            "raster.functionChain",
            &json!({"layer": "dem", "steps": [{"function": "hillshade"}, {"function": "threshold", "value": 128}]}),
        )
        .unwrap();
    let after =
        s.map().layer(r["layer"].as_u64().unwrap() as u32).unwrap().raster.clone().unwrap().preview_ok("test fixture").cloned().unwrap();
    assert_eq!((after.data_type.as_str(), after.bands[0].stats.count), ("Float32", 1600));
    let dir = std::env::temp_dir().join(format!("rustgis-hillshade-bytes-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for cog in [false, true] {
        let tif = dir.join(format!("hill-{cog}.tif"));
        s.run("share.exportRaster", &json!({"layer": hill, "path": tif.display().to_string(), "cog": cog})).unwrap();
        let back = rustgis_data::raster::read_path(&tif).unwrap();
        assert_eq!(
            (back.data_type.as_str(), back.nodata, back.bands[0].data.as_slice()),
            ("UInt8", Some(0.0), d.bands[0].data.as_slice()),
            "cog: {cog}"
        );
    }
    std::fs::remove_dir_all(&dir).ok();
}

/// A polygon clip matches the layer's definition query in its work, off the window's thread, and
/// looks at Cancel there: cancelled as it starts, it stops before the query is found to hide all.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_raster_clip_matches_its_query_in_the_work_and_stops_on_cancel() {
    use rustgis_analysis::control::Control;
    let mut s = world();
    s.run("layer.addDataBytes", &json!({"fileName": "dem.tif", "data": dem_b64()})).unwrap();
    let dem = s.map().layers.iter().find(|l| l.is_raster()).unwrap().name.clone();
    s.run("layer.definitionQuery", &json!({"layer": "Countries", "where": "1 = 0"})).unwrap();
    let p = json!({"layer": dem, "operation": "clip", "polygon": "Countries"});
    let mut run =
        |control| rustgis_engine::cmd::workflows::raster_start(&mut s, "raster.process", &p).unwrap().run(&control).err().unwrap();
    let e = run(std::sync::Arc::new(Control::default()));
    assert!(e.contains("Countries: its definition query hides every feature the tool would read"), "{e}");
    let e = run(Control::cancelled_once_started());
    assert!(e.contains("cancelled"), "{e}");
}

/// `raster.project` puts a raster on a grid of another coordinate system, cell size, origin and
/// extent, or on another raster's grid: grids of the same cell and origin line up, a polygon
/// layer's selection gives the extent, and bad parameters are refused before anything is made.
#[test]
fn a_raster_projected_onto_a_chosen_grid() {
    use rustgis_data::raster::{ColorHint, Crs, GeoTransform, Raster};
    let mut s = world();
    // 40 × 40 pixels of 0.001° near Teresina, value = column + 100 · row.
    let gt = GeoTransform { origin_x: -42.82, origin_y: -5.08, pixel_width: 0.001, pixel_height: -0.001 };
    let v: Vec<f32> = (0..1600).map(|i| (i % 40 + 100 * (i / 40)) as f32).collect();
    let r = Raster::new("the", 40, 40, vec![v], gt, Crs::LonLat, None, ColorHint::Gray, "Float32").unwrap();
    let bytes = rustgis_data::raster::geotiff::write(&r, 0).unwrap();
    rustgis_engine::cmd::raster::add_raster(&mut s, "the", rustgis_map::RasterLayer::from_bytes(r, "the.tif", bytes)).unwrap();

    // SIRGAS 2000 / UTM 23S, 200 m cells averaged: about 22 × 22 cells, means within the values.
    let v = s.run("raster.project", &json!({"layer": "the", "crs": 31983, "cellSize": 200, "resampling": "average"})).unwrap();
    assert_eq!(
        (v["crs"].as_str(), v["resampling"].as_str(), v["name"].as_str()),
        (Some("EPSG:31983"), Some("average"), Some("the projected"))
    );
    let out = out_raster(&s, &v);
    assert!((22..=24).contains(&out.width) && (22..=24).contains(&out.height), "{} × {}", out.width, out.height);
    let mid = out.value(0, i64::from(out.width) / 2, i64::from(out.height) / 2).unwrap();
    assert!((0.0..=3939.0).contains(&mid) && mid.fract() != 0.0, "a mean of several pixels: {mid}");
    // Cell corners on whole multiples of the cell (origin [0, 0]), here and over a part of it.
    let on_grid = |v: &Value| {
        let c = &v["corner"];
        (c[0].as_f64().unwrap() / 200.0).fract() == 0.0 && (c[1].as_f64().unwrap() / 200.0).fract() == 0.0
    };
    assert!(on_grid(&v));
    let part = s
        .run(
            "raster.project",
            &json!({"layer": "the", "crs": "EPSG:31983", "cellSize": 200, "extent": [-42.81, -5.11, -42.79, -5.09], "name": "part"}),
        )
        .unwrap();
    assert!(on_grid(&part) && part["width"].as_u64() < v["width"].as_u64(), "{part}");
    // Another origin moves the corners with it.
    let moved =
        s.run("raster.project", &json!({"layer": "the", "crs": 31983, "cellSize": 200, "origin": [50, 50], "name": "moved"})).unwrap();
    // An origin with anything but two numbers is refused, not read from the numbers left.
    for bad in [json!(["x", 1, 2]), json!([0, 0, "EPSG"]), json!([1])] {
        assert!(s.run("raster.project", &json!({"layer": "the", "crs": 31983, "cellSize": 200, "origin": bad})).is_err(), "{bad}");
    }
    // Projected again with the default name: the name reported is the one the layer got.
    let first = s.run("raster.project", &json!({"layer": "the", "crs": 31983, "cellSize": 500})).unwrap();
    let again = s.run("raster.project", &json!({"layer": "the", "crs": 31983, "cellSize": 500})).unwrap();
    assert_ne!(first["name"], again["name"]);
    for r in [&first, &again] {
        assert!(s.map().layer_by_name(r["name"].as_str().unwrap()).is_some(), "{r}");
    }
    // An extent or a grid of the wrong kind is refused, not read as the view or left out.
    for bad in [json!({"extent": 5}), json!({"extent": {}}), json!({"extent": true}), json!({"grid": 5}), json!({"grid": ["the"]})] {
        let mut p = bad.clone();
        p["layer"] = json!("the");
        let e = s.run("raster.project", &p).unwrap_err();
        assert!(e.contains("extent is") || e.contains("grid is"), "{bad}: {e}");
    }
    assert_eq!((moved["corner"][0].as_f64().unwrap() - 50.0).rem_euclid(200.0), 0.0, "{moved}");

    // Onto that grid exactly, by nearest neighbour (the default).
    let again = s.run("raster.project", &json!({"layer": "the", "grid": "the projected", "name": "again"})).unwrap();
    let a = out_raster(&s, &again);
    assert_eq!((a.width, a.height, a.transform, a.crs), (out.width, out.height, out.transform, out.crs));
    assert_eq!(again["resampling"], "nearest");

    // The extent of a polygon layer's selection: Brazil, in 50 km cells.
    s.run("select.byAttributes", &json!({"layer": "Countries", "where": "name = 'Brazil'"})).unwrap();
    let br =
        s.run("raster.project", &json!({"layer": "the", "crs": 31983, "cellSize": 50_000, "extent": "Countries", "name": "br"})).unwrap();
    let (w, h) = (br["width"].as_u64().unwrap(), br["height"].as_u64().unwrap());
    assert!((70..=130).contains(&w) && (70..=130).contains(&h), "{w} × {h}");

    // Refused: a grid with its own settings, bad cells, origins, extents and methods, a grid too
    // large to hold, and a file that isn't a GeoTIFF.
    let bad = [
        json!({"layer": "the", "grid": "the projected", "crs": 31983}),
        json!({"layer": "the", "grid": "Countries"}),
        json!({"layer": "the", "cellSize": -1}),
        json!({"layer": "the", "cellSize": [1, 0]}),
        json!({"layer": "the", "cellSize": "x"}),
        json!({"layer": "the", "origin": "x"}),
        json!({"layer": "the", "origin": [1, f64::NAN]}),
        json!({"layer": "the", "extent": [170.0, -10.0, -170.0, 10.0]}),
        json!({"layer": "the", "extent": "Nowhere"}),
        json!({"layer": "the", "resampling": "lanczos"}),
        json!({"layer": "the", "crs": 31983, "cellSize": 0.001}),
        json!({"layer": "the", "crs": "nonsense"}),
        json!({"layer": "the", "path": "out.png"}),
    ];
    let before = s.map().layers.len();
    for p in bad {
        assert!(s.run("raster.project", &p).is_err(), "{p}");
    }
    assert_eq!(s.map().layers.len(), before, "nothing added by a refused run");
    let e = s.run("raster.project", &json!({"layer": "the", "crs": 31983, "cellSize": 0.001})).unwrap_err();
    assert_eq!(rustgis_data::error::ErrorCode::from_message(&e), Some(rustgis_data::error::ErrorCode::MemoryBudgetExceeded));
    assert!(e.contains("larger cell size"), "{e}");
}
