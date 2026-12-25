//! NetCDF files: by path, by upload, and by address, where only parts of the file are fetched.
use super::*;

/// 3 steps of a 5 × 8 grid from 0° east and 60° south: `100 step + 10 row + column`, packed.
const AIR: &[u8] = include_bytes!("../../../data/testdata/netcdf/air.nc");

fn raster_of<'a>(s: &'a Session, r: &Value) -> &'a rustgis_map::raster::RasterLayer {
    s.map().layer(r["layer"].as_u64().unwrap() as u32).unwrap().raster.as_ref().unwrap()
}

/// The values of band `b`, the empty ones as -1.
fn values(rl: &rustgis_map::raster::RasterLayer, b: usize) -> Vec<f32> {
    rl.preview_ok("test fixture").unwrap().bands[b].data.iter().map(|v| if v.is_nan() { -1.0 } else { *v }).collect()
}

#[test]
fn a_netcdf_file_opens_by_path_with_its_steps_as_bands_and_opens_again() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("air.nc");
    std::fs::write(&path, AIR).unwrap();
    let mut s = Session::new(Project::default());
    let mark = s.notice_mark();
    let r = s.run("layer.addData", &json!({"path": path.display().to_string()})).unwrap();
    let rl = raster_of(&s, &r);
    assert_eq!((rl.subdataset.as_deref(), rl.preview_ok("test fixture").unwrap().bands.len()), (Some("air"), 3));
    // North first: the top row is the grid's last, from 180° west its fifth column.
    let first = values(rl, 0);
    assert_eq!((first[0], first[39]), (44.0, 3.0));
    let said: Vec<_> = s.notices_since(mark).iter().map(|n| (n.text.clone(), n.loss())).collect();
    assert!(said.iter().any(|(_, loss)| *loss == Some(rustgis_data::loss::LossCode::AssumedCrs)), "{said:?}");
    assert!(said.iter().any(|(t, _)| t.contains("other")) && !said.iter().any(|(t, _)| t.contains("GDAL")), "{said:?}");
    let one = s.run("layer.addData", &json!({"path": path.display().to_string(), "layer": "air[time=2]", "name": "March"})).unwrap();
    assert_eq!(values(raster_of(&s, &one), 0)[0], 244.0);
    let (text, _) = s.project.saved_text(None).unwrap();
    let mut again = Session::new(Project::from_json(&text).unwrap());
    again.run("map.zoomFull", &json!({})).ok();
    let layers = &again.map().layers;
    assert_eq!(layers.len(), 2);
}

#[test]
fn a_netcdf_upload_keeps_its_variable() {
    use base64::Engine;
    let mut s = Session::new(Project::default());
    let data = base64::engine::general_purpose::STANDARD.encode(AIR);
    let r = s.run("layer.addDataBytes", &json!({"fileName": "air.nc", "data": data, "layer": "air[time=1]"})).unwrap();
    let rl = raster_of(&s, &r);
    assert_eq!((rl.subdataset.as_deref(), values(rl, 0)[0]), (Some("air[time=1]"), 144.0));
}

#[test]
fn a_netcdf_file_at_an_address_is_read_by_range() {
    let (url, _) = serve_ranges(AIR.to_vec());
    let url = format!("{url}/air.nc");
    let mut s = Session::new(Project::default());
    let r = s.run("layer.addUrl", &json!({"url": url, "layer": "air[time=1]"})).unwrap();
    let rl = raster_of(&s, &r);
    assert_eq!((rl.subdataset.as_deref(), values(rl, 0)[0]), (Some("air[time=1]"), 144.0));
    let info = s.run("raster.zarrInfo", &json!({"url": url})).unwrap();
    assert_eq!(info["variables"][0]["name"], "air", "{info}");
    let series = s.run("zarr.series", &json!({"url": url, "variable": "air", "lon": 45.0, "lat": 30.0})).unwrap();
    assert_eq!(series["values"], json!([31.0, 131.0, 231.0]), "{series}");
}
