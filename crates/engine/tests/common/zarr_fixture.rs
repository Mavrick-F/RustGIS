//! Zarr time-series fixtures and serialization for tests that share the cache.
//! Zarr time-series fixtures and serialization for tests that share the cache.

use serde_json::{Value, json};
/// The Zarr tests that read steps share the process's slice cache: one at a time, so another's
/// steps don't push out the one a test expects kept.
#[cfg(not(target_arch = "wasm32"))]
pub fn zarr_cache_lock() -> std::sync::MutexGuard<'static, ()> {
    static L: std::sync::Mutex<()> = std::sync::Mutex::new(());
    L.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// A Zarr store in a temporary folder: `t` over three monthly steps (days since 2001-01-01: 0,
/// 31, 59) on a 3 × 4 grid, step `k`'s values `100·k + i`.
#[cfg(not(target_arch = "wasm32"))]
pub fn zarr_store_over_time(tag: &str) -> (std::path::PathBuf, String) {
    zarr_store_at(tag, &[0, 31, 59])
}

/// A Zarr store of one variable, `t` (time × 3 × 4), with a step at each of `days` since 2001-01-01:
/// step `k`'s cells are `100 k + cell`.
#[cfg(not(target_arch = "wasm32"))]
pub fn zarr_store_at(tag: &str, days: &[i32]) -> (std::path::PathBuf, String) {
    let n = days.len();
    let dir = std::env::temp_dir().join(format!("rustgis-zarr-{tag}-{}", std::process::id()));
    let store = dir.join("air.zarr");
    let _ = std::fs::remove_dir_all(&dir);
    for d in ["t", "lat", "lon", "time"] {
        std::fs::create_dir_all(store.join(d)).unwrap();
    }
    let arr = |shape: &str, chunks: &str, dtype: &str| {
        serde_json::from_str::<Value>(&format!(
            r#"{{"shape":{shape},"chunks":{chunks},"dtype":"{dtype}","compressor":null,"fill_value":null,"filters":null,"order":"C","zarr_format":2}}"#
        ))
        .unwrap()
    };
    let meta = json!({"metadata": {
        ".zgroup": {"zarr_format": 2},
        "t/.zarray": arr(&format!("[{n},3,4]"), "[1,3,4]", "<f4"),
        "t/.zattrs": {"_ARRAY_DIMENSIONS": ["time","lat","lon"], "units": "K"},
        "lat/.zarray": arr("[3]", "[3]", "<f4"),
        "lat/.zattrs": {"_ARRAY_DIMENSIONS": ["lat"], "units": "degrees_north"},
        "lon/.zarray": arr("[4]", "[4]", "<f4"),
        "lon/.zattrs": {"_ARRAY_DIMENSIONS": ["lon"], "units": "degrees_east"},
        "time/.zarray": arr(&format!("[{n}]"), &format!("[{n}]"), "<i4"),
        "time/.zattrs": {"_ARRAY_DIMENSIONS": ["time"], "units": "days since 2001-01-01"},
    }, "zarr_consolidated_format": 1});
    std::fs::write(store.join(".zmetadata"), meta.to_string()).unwrap();
    std::fs::write(store.join(".zgroup"), r#"{"zarr_format":2}"#).unwrap();
    let f32s = |v: &[f32]| v.iter().flat_map(|x| x.to_le_bytes()).collect::<Vec<u8>>();
    std::fs::write(store.join("lat/0"), f32s(&[10.0, 20.0, 30.0])).unwrap();
    std::fs::write(store.join("lon/0"), f32s(&[1.0, 2.0, 3.0, 4.0])).unwrap();
    std::fs::write(store.join("time/0"), days.iter().flat_map(|x| x.to_le_bytes()).collect::<Vec<u8>>()).unwrap();
    for t in 0..n {
        let v: Vec<f32> = (0..12).map(|i| (t * 100 + i) as f32).collect();
        std::fs::write(store.join(format!("t/{t}.0.0")), f32s(&v)).unwrap();
    }
    let path = store.display().to_string();
    (dir, path)
}

/// UTM zone 17N on NAD 27 as PROJ 9.8.1 writes it in WKT2 without a code, bound to WGS 84 by the
/// NTv2 grid `conus` (`+proj=utm +zone=17 +datum=NAD27 +nadgrids=conus +type=crs`), with the
/// geographic system it's on bound the same way, and the notice a system read from a file gives
/// for it.
#[cfg(not(target_arch = "wasm32"))]
pub fn nad27_bound_by_conus() -> (String, String, &'static str) {
    let datum = r#"DATUM["North American Datum 1927",ELLIPSOID["Clarke 1866",6378206.4,294.978698213898,LENGTHUNIT["metre",1]],ID["EPSG",6267]],PRIMEM["Greenwich",0,ANGLEUNIT["degree",0.0174532925199433],ID["EPSG",8901]]"#;
    let geog = format!(
        r#"GEOGCRS["unknown",{datum},CS[ellipsoidal,2],AXIS["longitude",east,ORDER[1],ANGLEUNIT["degree",0.0174532925199433,ID["EPSG",9122]]],AXIS["latitude",north,ORDER[2],ANGLEUNIT["degree",0.0174532925199433,ID["EPSG",9122]]]]"#
    );
    let utm = format!(
        r#"PROJCRS["unknown",BASEGEOGCRS["unknown",{datum}],CONVERSION["UTM zone 17N",METHOD["Transverse Mercator",ID["EPSG",9807]],PARAMETER["Latitude of natural origin",0,ANGLEUNIT["degree",0.0174532925199433],ID["EPSG",8801]],PARAMETER["Longitude of natural origin",-81,ANGLEUNIT["degree",0.0174532925199433],ID["EPSG",8802]],PARAMETER["Scale factor at natural origin",0.9996,SCALEUNIT["unity",1],ID["EPSG",8805]],PARAMETER["False easting",500000,LENGTHUNIT["metre",1],ID["EPSG",8806]],PARAMETER["False northing",0,LENGTHUNIT["metre",1],ID["EPSG",8807]],ID["EPSG",16017]],CS[Cartesian,2],AXIS["(E)",east,ORDER[1],LENGTHUNIT["metre",1,ID["EPSG",9001]]],AXIS["(N)",north,ORDER[2],LENGTHUNIT["metre",1,ID["EPSG",9001]]]]"#
    );
    let wgs84 = r#"GEOGCRS["WGS 84",DATUM["World Geodetic System 1984",ELLIPSOID["WGS 84",6378137,298.257223563,LENGTHUNIT["metre",1]]],PRIMEM["Greenwich",0,ANGLEUNIT["degree",0.0174532925199433]],CS[ellipsoidal,2],AXIS["latitude",north,ORDER[1],ANGLEUNIT["degree",0.0174532925199433]],AXIS["longitude",east,ORDER[2],ANGLEUNIT["degree",0.0174532925199433]],ID["EPSG",4326]]"#;
    let bound = |source: &str| {
        format!(
            r#"BOUNDCRS[SOURCECRS[{source}],TARGETCRS[{wgs84}],ABRIDGEDTRANSFORMATION["unknown to WGS84",METHOD["NTv2",ID["EPSG",9615]],PARAMETERFILE["Latitude and longitude difference file","conus",ID["EPSG",8656]]]]"#
        )
    };
    let said = "the file's NTv2 transformation to WGS 84 (conus) isn't applied, so positions may be off by as much as that shift";
    (bound(&utm), bound(&geog), said)
}
