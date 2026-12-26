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

/// A folder of its own, removed when dropped.
struct Dir(std::path::PathBuf);

impl Dir {
    fn new() -> Self {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("rustgis-netcdf-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn a_netcdf_file_opens_by_path_with_its_steps_as_bands_and_opens_again() {
    let dir = Dir::new();
    let path = dir.0.join("air.nc");
    std::fs::write(&path, AIR).unwrap();
    let mut s = Session::new(Project::default());
    let listed = s.run("info.fileLayers", &json!({"path": path.display().to_string()})).unwrap();
    assert_eq!(listed["layers"][0], "air", "{listed}");
    let mark = s.notice_mark();
    let r = s.run("layer.addData", &json!({"path": path.display().to_string()})).unwrap();
    let rl = raster_of(&s, &r);
    assert_eq!((rl.subdataset.as_deref(), rl.preview_ok("test fixture").unwrap().bands.len()), (Some("air"), 3));
    // North first, so the top row is the file's last. The cells from 180° east on are west of the
    // others, but for the one centred on 180° itself, which stays the last: 225° is first.
    let first = values(rl, 0);
    assert_eq!((first[0], first[7], first[39]), (45.0, 44.0, 4.0));
    let t = &rl.preview_ok("test fixture").unwrap().transform;
    assert_eq!((t.origin_x, t.origin_y, t.pixel_width, t.pixel_height), (-157.5, 75.0, 45.0, -30.0));
    let said: Vec<_> = s.notices_since(mark).iter().map(|n| (n.text.clone(), n.loss())).collect();
    assert!(said.iter().any(|(_, loss)| *loss == Some(rustgis_data::loss::LossCode::AssumedCrs)), "{said:?}");
    assert!(said.iter().any(|(t, _)| t.contains("other")) && !said.iter().any(|(t, _)| t.contains("GDAL")), "{said:?}");
    let one = s.run("layer.addData", &json!({"path": path.display().to_string(), "layer": "air[time=2]", "name": "March"})).unwrap();
    assert_eq!(values(raster_of(&s, &one), 0)[0], 245.0);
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
    assert_eq!((rl.subdataset.as_deref(), values(rl, 0)[0]), (Some("air[time=1]"), 145.0));
}

#[test]
fn a_netcdf_file_at_an_address_is_read_by_range() {
    let (url, _) = serve_ranges(AIR.to_vec());
    let url = format!("{url}/air.nc");
    let mut s = Session::new(Project::default());
    let r = s.run("layer.addUrl", &json!({"url": url, "layer": "air[time=1]"})).unwrap();
    let rl = raster_of(&s, &r);
    assert_eq!((rl.subdataset.as_deref(), values(rl, 0)[0]), (Some("air[time=1]"), 145.0));
    let info = s.run("raster.zarrInfo", &json!({"url": url})).unwrap();
    assert_eq!(info["variables"][0]["name"], "air", "{info}");
    let series = s.run("zarr.series", &json!({"url": url, "variable": "air", "lon": 45.0, "lat": 30.0})).unwrap();
    assert_eq!(series["values"], json!([31.0, 131.0, 231.0]), "{series}");
}

/// A server answering byte ranges with their `Content-Range`, and the ranges it was asked for.
fn serve_logged(body: Vec<u8>) -> (String, std::sync::Arc<std::sync::Mutex<Vec<(usize, usize)>>>) {
    use std::io::Write;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let asked = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let (log, body) = (asked.clone(), std::sync::Arc::new(body));
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut s) = stream else { continue };
            let (log, body) = (log.clone(), body.clone());
            std::thread::spawn(move || {
                let mut buf = [0u8; 8192];
                let read = read_request_head(&mut s, &mut buf, |_| {});
                let req = String::from_utf8_lossy(&buf[..read]).to_ascii_lowercase();
                let range = req.lines().find_map(|l| l.strip_prefix("range: bytes=")).and_then(|r| r.trim().split_once('-'));
                let (a, b) =
                    range.map_or((0, body.len() - 1), |(a, b)| (a.parse().unwrap(), b.parse::<usize>().unwrap().min(body.len() - 1)));
                log.lock().unwrap().push((a, b + 1));
                let part = &body[a..=b];
                let head = format!("Content-Range: bytes {a}-{b}/{}\r\nContent-Length: {}", body.len(), part.len());
                let _ = write!(s, "HTTP/1.1 206 Partial Content\r\n{head}\r\nConnection: close\r\n\r\n");
                let _ = s.write_all(part);
            });
        }
    });
    (format!("http://{addr}"), asked)
}

/// A classic NetCDF file (the format's appendix, CDF-1) of `lat(rows)`, `lon(cols)` and
/// `t(rows, cols)`, each value `row * cols + col`, stored in one piece.
fn classic(rows: u32, cols: u32) -> Vec<u8> {
    let mut head = b"CDF\x01\0\0\0\0".to_vec();
    let word = |out: &mut Vec<u8>, v: u32| out.extend(v.to_be_bytes());
    let text = |out: &mut Vec<u8>, t: &str| {
        word(out, t.len() as u32);
        out.extend(t.bytes());
        out.resize(out.len().next_multiple_of(4), 0);
    };
    word(&mut head, 10);
    word(&mut head, 2);
    for (name, n) in [("lat", rows), ("lon", cols)] {
        text(&mut head, name);
        word(&mut head, n);
    }
    [0, 0, 11, 3].iter().for_each(|v| word(&mut head, *v));
    // Each variable's units, and where its values begin once the header's length is known.
    let mut begins = Vec::new();
    for (name, dims, units, len) in
        [("lat", &[0][..], "degrees_north", rows * 4), ("lon", &[1], "degrees_east", cols * 4), ("t", &[0, 1], "K", rows * cols * 4)]
    {
        text(&mut head, name);
        word(&mut head, dims.len() as u32);
        dims.iter().for_each(|d| word(&mut head, *d));
        [12, 1].iter().for_each(|v| word(&mut head, *v));
        text(&mut head, "units");
        word(&mut head, 2);
        text(&mut head, units);
        [5, len].iter().for_each(|v| word(&mut head, *v));
        begins.push((head.len(), len));
        word(&mut head, 0);
    }
    let mut at = head.len() as u32;
    for (place, len) in begins {
        head[place..place + 4].copy_from_slice(&at.to_be_bytes());
        at += len;
    }
    let step = |v: u32, first: f32, by: f32| (first + v as f32 * by).to_be_bytes();
    (0..rows).for_each(|r| head.extend(step(r, 40.0, -0.0078125)));
    (0..cols).for_each(|c| head.extend(step(c, 10.0, 0.0078125)));
    (0..rows * cols).for_each(|v| head.extend((v as f32).to_be_bytes()));
    head
}

/// A window of a variable stored in one piece is a run of bytes a row: they are asked for together,
/// not a request each, and the rest of the file isn't.
#[test]
fn a_window_of_a_file_at_an_address_takes_a_few_requests() {
    let (rows, cols) = (2000, 2000);
    let file = classic(rows, cols);
    let len = file.len();
    let (url, asked) = serve_logged(file);
    let url = format!("{url}/t.nc");
    let mut s = Session::new(Project::default());
    let r = s.run("layer.addZarr", &json!({"url": url, "variable": "t", "cells": [1000, 100, 1100, 300]})).unwrap();
    let got = values(raster_of(&s, &r), 0);
    assert_eq!(got.len(), 100 * 200);
    assert!(got.iter().enumerate().all(|(i, v)| *v == ((100 + i as u32 / 100) * cols + 1000 + i as u32 % 100) as f32));
    let asked = asked.lock().unwrap();
    let read: usize = asked.iter().map(|(a, b)| b - a).sum();
    assert!(asked.len() <= 8, "{} requests: {asked:?}", asked.len());
    assert!(read < len / 2, "{read} of {len} bytes: {asked:?}");
}

/// `rustgis-cli info` describes a file without its values, and lists the project a read would make.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_file_only_described_is_listed_as_one_read() {
    let data = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../data/testdata/netcdf");
    for file in ["air.nc", "lcc.nc", "geos.nc", "virtual.h5"] {
        let listed = |describe_only: bool| {
            let mut s = Session::new(Project::default());
            s.describe_only = describe_only;
            let r = s.run("layer.addData", &json!({"path": data.join(file)})).unwrap();
            let read = raster_of(&s, &r).preview_ok("test fixture").unwrap().bands.iter().any(|b| b.data.iter().any(|v| *v != 0.0));
            (s.run("info.project", &json!({})).unwrap(), read)
        };
        let (described, read) = (listed(true), listed(false));
        assert_eq!(described.0, read.0, "{file}");
        assert!(read.1);
        // Packed values in chunks don't change how the layer looks. Whole numbers do, and HDF5 values
        // without chunks may be in other files: those are read.
        assert_eq!(described.1, file != "air.nc", "{file}");
    }
}
