//! JPEG 2000 codestreams and JP2 files, through RustGIS's own decoder: a small window at two
//! resolutions, the ranges it would fetch, and the saved index; then through RustGIS's reader, which
//! places it by its boxes.
#![no_main]

use libfuzzer_sys::fuzz_target;
use rustgis_jpeg2000::{Control, Image, Request};

fuzz_target!(|data: &[u8]| {
    let _ = rustgis_data::raster::read_bytes("fuzz.jp2", data);
    let data = data.to_vec();
    let Ok(image) = Image::open(&data) else { return };
    for reduce in [0, 1] {
        let (x, y) = (image.width() / 2, image.height() / 3);
        for (x, y) in [(0, 0), (x, y)] {
            let r = Request { x, y, width: 70, height: 60, reduce, ..Request::default() };
            let _ = image.probe(&data, &r);
            let _ = image.plan(&data, &r);
            let _ = image.decode(&data, &r, &Control::default());
        }
    }
    if let Some(saved) = image.save_index() {
        let _ = image.restore_index(&saved);
    }
});
