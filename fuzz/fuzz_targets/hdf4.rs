//! HDF4 files, with HDF-EOS metadata; and that metadata's text on its own.
#![no_main]

mod model;

use rustgis_hdf::eos::Eos;

libfuzzer_sys::fuzz_target!(|data: &[u8]| {
    if data.starts_with(&[0x0e, 0x03, 0x13, 0x01]) {
        model::look(data);
    } else if let Ok(text) = std::str::from_utf8(data) {
        let eos = Eos::parse(text);
        for grid in &eos.grids {
            let _ = (grid.geo_transform(), format!("{grid:?}"));
        }
    }
});
