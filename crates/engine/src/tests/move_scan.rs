//! `raster.moveScan` (#5876): a scan with no coordinates, laid over the view, is laid over another box and stays a scan.

use super::*;
use base64::Engine as _;

fn jpeg(tag: u8) -> Vec<u8> {
    use image::ImageEncoder as _;
    let mut bytes = Vec::new();
    let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, 95);
    let mut exif = b"II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0".to_vec();
    exif.extend([tag, 0, 0, 0, 0, 0, 0, 0]);
    encoder.set_exif_metadata(exif).unwrap();
    encoder.encode_image(&image::RgbImage::from_fn(40, 20, |x, y| image::Rgb([x as u8 * 6, y as u8 * 10, 0]))).unwrap();
    bytes
}

/// A session with one scan, "portrait", of the JPEG orientation `tag` (1 is none).
fn scan(tag: u8) -> Session {
    let mut s = Session::new(Project::default());
    let data = base64::engine::general_purpose::STANDARD.encode(jpeg(tag));
    s.run("layer.addDataBytes", &json!({"fileName": "portrait.jpg", "data": data, "as": "scan"})).unwrap();
    s
}

fn layer(s: &Session) -> &rustgis_map::RasterLayer {
    s.map().layer_by_name("portrait").and_then(|l| l.raster.as_ref()).unwrap()
}

fn extent_of(s: &Session) -> [f64; 4] {
    let e = layer(s).preview_ok("test fixture").unwrap().extent();
    [e.min_x, e.min_y, e.max_x, e.max_y]
}

#[test]
fn a_scan_is_laid_over_the_box_and_stays_a_scan() {
    for tag in [1, 6] {
        let mut s = scan(tag);
        let box_ = [10.0, 20.0, 14.0, 22.0];
        s.run("raster.moveScan", &json!({"layer": "portrait", "extent": box_})).unwrap();
        assert_eq!(layer(&s).placement, Some(box_), "EXIF {tag}: the box it reopens in");
        let e = extent_of(&s);
        assert!(e.iter().zip(box_).all(|(a, b)| (a - b).abs() < 1e-9), "EXIF {tag}: drawn there, {e:?}");
        let r = layer(&s).preview_ok("test fixture").unwrap();
        assert!(!r.georeferenced, "EXIF {tag}: still a scan, with no coordinates of its own");
        assert!(layer(&s).is_keepable_scan(), "EXIF {tag}: still one a fit can start again from");
    }
}

#[test]
fn a_moved_scan_can_still_be_fitted_from_its_file() {
    let mut s = scan(1);
    s.run("raster.moveScan", &json!({"layer": "portrait", "extent": [10.0, 20.0, 14.0, 22.0]})).unwrap();
    let points = json!([[0, 0, 10, 22], [40, 0, 14, 22], [0, 20, 10, 20], [40, 20, 14, 20]]);
    s.run("raster.georeference", &json!({"layer": "portrait", "transform": "affine", "points": points, "keepSource": true})).unwrap();
    assert!(layer(&s).georef.is_some(), "fitted");
}

#[test]
fn undo_puts_the_scan_back_where_it_was() {
    let mut s = scan(1);
    let (before, box_before) = (extent_of(&s), layer(&s).placement);
    s.run("raster.moveScan", &json!({"layer": "portrait", "extent": [10.0, 20.0, 14.0, 22.0]})).unwrap();
    assert!(s.undo());
    assert_eq!(layer(&s).placement, box_before);
    assert_eq!(extent_of(&s), before);
    assert!(s.redo());
    assert_eq!(layer(&s).placement, Some([10.0, 20.0, 14.0, 22.0]));
}

#[test]
fn a_box_that_is_not_one_is_refused_and_the_scan_stays() {
    let mut s = scan(1);
    let (before, box_before) = (extent_of(&s), layer(&s).placement);
    for bad in [
        json!([1, 2, 3]),
        json!([1, 2, 3, 4, 5]),
        json!([5, 2, 5, 4]),
        json!([6, 2, 5, 4]),
        json!([1, 4, 3, 2]),
        json!([1, 2, 3, 95]),
        json!([1, -95, 3, 4]),
        json!([1, 2, "x", 4]),
        json!([1, 2, null, 4]),
        json!([-721, 2, 3, 4]),
        json!([1, 2, 721, 4]),
        json!("view"),
        json!(null),
    ] {
        assert!(s.run("raster.moveScan", &json!({"layer": "portrait", "extent": bad})).is_err(), "{bad}");
    }
    assert!(s.run("raster.moveScan", &json!({"layer": "portrait"})).is_err(), "no box");
    assert!(s.run("raster.moveScan", &json!({"extent": [1, 2, 3, 4]})).is_err(), "no layer");
    assert!(s.run("raster.moveScan", &json!({"layer": "nope", "extent": [1, 2, 3, 4]})).is_err(), "no such layer");
    assert_eq!(layer(&s).placement, box_before);
    assert_eq!(extent_of(&s), before);
    // The refusals are the command's own: a box that is one is taken.
    s.run("raster.moveScan", &json!({"layer": "portrait", "extent": [1, 2, 3, 4]})).unwrap();
    assert_eq!(layer(&s).placement, Some([1.0, 2.0, 3.0, 4.0]));
}

#[test]
fn a_fitted_scan_and_a_raster_with_coordinates_are_not_moved() {
    let mut s = scan(1);
    let points = json!([[0, 0, 10, 22], [40, 0, 14, 22], [0, 20, 10, 20], [40, 20, 14, 20]]);
    s.run("raster.georeference", &json!({"layer": "portrait", "transform": "affine", "points": points, "keepSource": true})).unwrap();
    let err = s.run("raster.moveScan", &json!({"layer": "portrait", "extent": [1, 2, 3, 4]})).unwrap_err();
    assert!(err.contains("fitted"), "{err}");

    // A scan placed by `raster.georeference` with an extent is a raster with coordinates of its own.
    let mut s = scan(1);
    s.run("raster.georeference", &json!({"layer": "portrait", "extent": [10.0, 20.0, 14.0, 22.0]})).unwrap();
    let err = s.run("raster.moveScan", &json!({"layer": "portrait", "extent": [1, 2, 3, 4]})).unwrap_err();
    assert!(err.contains("scan"), "{err}");
}

#[test]
fn a_moved_scan_reopens_in_its_new_box() {
    let dir = super::layout_credits::Dir::new("move-scan-reopen");
    let project = dir.0.join("moved.rgis").display().to_string();
    let mut s = scan(6);
    s.run("raster.moveScan", &json!({"layer": "portrait", "extent": [10.0, 20.0, 14.0, 22.0]})).unwrap();
    s.run("project.save", &json!({"path": project})).unwrap();
    let mut again = Session::new(Project::default());
    again.run("project.open", &json!({"path": project})).unwrap();
    assert_eq!(layer(&again).placement, Some([10.0, 20.0, 14.0, 22.0]));
    let e = extent_of(&again);
    assert!(e.iter().zip([10.0, 20.0, 14.0, 22.0]).all(|(a, b)| (a - b).abs() < 1e-9), "laid there again: {e:?}");
    assert!(!layer(&again).preview_ok("test fixture").unwrap().georeferenced);
}
