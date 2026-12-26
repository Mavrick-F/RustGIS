//! HDF4 files, with HDF-EOS metadata, also from a source that fetches; and that metadata's text.
#![no_main]
use rustgis_hdf as hdf;
use rustgis_hdf::eos::Eos;
mod model;
#[path = "remote_hdf.rs"]
mod remote;
mod same;

libfuzzer_sys::fuzz_target!(|data: &[u8]| {
    if data.starts_with(&[0x0e, 0x03, 0x13, 0x01]) {
        model::look(data);
        same::same(&data.to_vec(), data.len() % 2 == 0, 300);
    } else if let Ok(text) = std::str::from_utf8(data) {
        let eos = Eos::parse(text);
        for grid in &eos.grids {
            let _ = (grid.geo_transform(), format!("{grid:?}"));
        }
    }
});
