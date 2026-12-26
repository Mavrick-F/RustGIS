//! NetCDF files, classic and NetCDF-4: the model, windows of its variables, what the CF
//! conventions say of them, and HDF-EOS metadata.
#![no_main]

mod model;

libfuzzer_sys::fuzz_target!(|data: &[u8]| model::look(data));
