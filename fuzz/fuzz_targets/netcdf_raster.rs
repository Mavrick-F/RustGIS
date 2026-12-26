//! NetCDF and HDF5 files, through RustGIS's reader and its decoder (`rustgis-hdf`): read whole, and
//! from the parts of the file it asks for, as from a web address.
#![no_main]

use libfuzzer_sys::fuzz_target;
use rustgis_data::raster::netcdf::{self, Reader, Step};

fuzz_target!(|data: &[u8]| {
    let _ = netcdf::read_bytes("fuzz.nc", data, None, None);
    let mut reader = Reader::default();
    for _ in 0..64 {
        let Ok(Step::Need(ranges)) = reader.store() else { break };
        for (a, b) in ranges {
            let end = usize::try_from(b).unwrap_or(usize::MAX).min(data.len());
            let start = usize::try_from(a).unwrap_or(usize::MAX).min(end);
            reader.give(a, data.get(start..end).unwrap_or_default().to_vec(), b.saturating_sub(a), None);
        }
    }
});
