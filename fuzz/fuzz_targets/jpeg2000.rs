//! JPEG 2000 codestreams and JP2 files, through RustGIS's reader, which places them by their boxes,
//! and its decoder: small windows at two resolutions, the ranges it would fetch and the saved index;
//! then the same from a source that fetches.
#![no_main]
use rustgis_jpeg2000::{Control, Image, Request};
#[path = "remote_jp2.rs"]
mod remote;
use remote::Remote;

libfuzzer_sys::fuzz_target!(|data: &[u8]| {
    let _ = rustgis_data::raster::read_bytes("fuzz.jp2", data);
    let data = data.to_vec();
    let far = Remote::new(&data, false);
    let opened = far.run(300, || Image::open(&far));
    let image = match (Image::open(&data), opened) {
        (Ok(image), Some(Ok(_))) => image,
        (_, None) => return,
        (a, Some(b)) => {
            assert_eq!(a.err(), b.err(), "opening gives another error");
            return;
        }
    };
    let mut first = None;
    for reduce in [0, 1] {
        for (x, y) in [(0, 0), (image.width() / 2, image.height() / 3)] {
            let r = Request { x, y, width: 70, height: 60, reduce, ..Request::default() };
            let _ = image.probe(&data, &r);
            let _ = image.plan(&data, &r);
            let whole = image.decode(&data, &r, &Control::default());
            first.get_or_insert((r, whole));
        }
    }
    if let Some(saved) = image.save_index() {
        let _ = image.restore_index(&saved);
    }
    // A fresh image each, as what one has found stays with it.
    let Some((r, _)) = first else { return };
    let (Ok(near), Some(Ok(there))) = (Image::open(&data), far.run(300, || Image::open(&far))) else { return };
    let a = near.decode(&data, &r, &Control::default());
    let Some(b) = far.run(300, || there.decode(&far, &r, &Control::default())) else { return };
    match (a, b) {
        (Ok(a), Ok(b)) => {
            assert!(a.planes == b.planes, "other samples; {:?} / {:?}", a.notes, b.notes);
            assert_eq!(a.notes, b.notes, "other notes");
        }
        (a, b) => assert_eq!(a.err(), b.err(), "decoding gives another error"),
    }
});
