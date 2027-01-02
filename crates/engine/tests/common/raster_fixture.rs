//! In-memory GeoTIFF fixtures for engine tests.

/// A 3-band 8×6 UTM 17N GeoTIFF near 81°W, 42°N, as base64.
pub fn utm_tiff_b64() -> String {
    static ENCODED: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    ENCODED
        .get_or_init(|| {
            use base64::Engine;
            use rustgis_data::raster::{ColorHint, Crs, GeoTransform, Raster, geotiff};
            let gt = GeoTransform { origin_x: 497_000.0, origin_y: 4_651_000.0, pixel_width: 500.0, pixel_height: -500.0 };
            let bands = (0..3).map(|b| (0..48).map(|i| ((i * 5 + b * 40) % 256) as f32).collect()).collect();
            let r = Raster::new("utm", 8, 6, bands, gt, Crs::from_epsg(32617).unwrap(), None, ColorHint::Rgb { alpha: false }, "UInt8")
                .unwrap();
            base64::engine::general_purpose::STANDARD.encode(geotiff::write(&r, 0).unwrap())
        })
        .clone()
}

/// A 40×40 lon/lat DEM near (10°E, 45°N): a hill in the middle, with a wall to its east.
pub fn dem_b64() -> String {
    use base64::Engine;
    use rustgis_data::raster::{ColorHint, Crs, GeoTransform, Raster, geotiff};
    let gt = GeoTransform { origin_x: 10.0, origin_y: 45.04, pixel_width: 0.001, pixel_height: -0.001 };
    let z: Vec<f32> = (0..1600)
        .map(|i| {
            let (c, r) = ((i % 40) as f32 - 20.0, (i / 40) as f32 - 20.0);
            let hill = 100.0 * (-(c * c + r * r) / 60.0).exp();
            if i % 40 == 30 { 400.0 } else { 200.0 + hill }
        })
        .collect();
    let r = Raster::new("dem", 40, 40, vec![z], gt, Crs::LonLat, None, ColorHint::Gray, "Float32").unwrap();
    base64::engine::general_purpose::STANDARD.encode(geotiff::write(&r, 0).unwrap())
}

/// A 6 × 5 elevation model in UTM 23S, its cells listed in `holes` with no value (-9999), as a
/// GeoTIFF in base64.
pub fn dem_tiff_b64(holes: &[usize]) -> String {
    use base64::Engine;
    use rustgis_data::raster::{ColorHint, Crs, GeoTransform, Raster, geotiff};
    let gt = GeoTransform { origin_x: 600_000.0, origin_y: 7_750_000.0, pixel_width: 30.0, pixel_height: -30.0 };
    let z = (0..30).map(|i| if holes.contains(&i) { -9999.0 } else { 800.0 + (i % 6) as f32 * 12.0 }).collect();
    let r = Raster::new("dem", 6, 5, vec![z], gt, Crs::from_epsg(32723).unwrap(), Some(-9999.0), ColorHint::Gray, "Float32").unwrap();
    base64::engine::general_purpose::STANDARD.encode(geotiff::write(&r, 0).unwrap())
}

/// A 6 × 5 elevation model like [`dem_tiff_b64`]'s, without a declared no-data, its first cell at
/// `corner` (an undeclared no-data, a depth, a height out of range), as a GeoTIFF in base64.
pub fn odd_dem_tiff_b64(corner: f32) -> String {
    use base64::Engine;
    use rustgis_data::raster::{ColorHint, Crs, GeoTransform, Raster, geotiff};
    let gt = GeoTransform { origin_x: 600_000.0, origin_y: 7_750_000.0, pixel_width: 30.0, pixel_height: -30.0 };
    let z = (0..30).map(|i| if i == 0 { corner } else { 800.0 + (i % 6) as f32 * 12.0 }).collect();
    let r = Raster::new("dem", 6, 5, vec![z], gt, Crs::from_epsg(32723).unwrap(), None, ColorHint::Gray, "Float32").unwrap();
    base64::engine::general_purpose::STANDARD.encode(geotiff::write(&r, 0).unwrap())
}

/// A GRIB1 message of 88 octets: a 2 × 1 grid of 1° cells from 60° N, 10° E, its two values 16
/// bits each (R = 0, E = 0, D = 0).
#[cfg(not(target_arch = "wasm32"))]
pub fn grib1_message(a: u16, b: u16) -> Vec<u8> {
    let mut m = b"GRIB\0\0\x58\x01".to_vec();
    // Product definition (28 octets): a grid description follows, parameter 11 at the surface.
    m.extend([0, 0, 28, 2, 7, 96, 255, 0x80, 11, 105, 0, 2, 26, 11, 18, 6, 0, 1, 0, 0, 0, 0, 0, 0, 21, 0, 0, 0]);
    // Grid description (32 octets): latitude/longitude, 2 × 1, 60° N 10° E to 60° N 11° E, 1°.
    m.extend([0, 0, 32, 0, 255, 0, 0, 2, 0, 1, 0, 0xea, 0x60, 0, 0x27, 0x10, 0x80, 0, 0xea, 0x60, 0, 0x2a, 0xf8]);
    m.extend([0x03, 0xe8, 0x03, 0xe8, 0, 0, 0, 0, 0]);
    // Binary data (16 octets): 8 unused bits, 16 bits a value, one octet of padding.
    m.extend([0, 0, 16, 8, 0, 0, 0, 0, 0, 0, 16]);
    m.extend(a.to_be_bytes());
    m.extend(b.to_be_bytes());
    m.push(0);
    m.extend(b"7777");
    m
}

/// A three-band raster: water-like pixels on the left half, field-like on the right.
pub fn two_class_b64() -> String {
    use base64::Engine;
    use rustgis_data::raster::{ColorHint, Crs, GeoTransform, Raster, geotiff};
    let gt = GeoTransform { origin_x: 10.0, origin_y: 45.04, pixel_width: 0.001, pixel_height: -0.001 };
    let band = |water: f32, field: f32| -> Vec<f32> {
        (0..1600).map(|i| if i % 40 < 20 { water + (i % 7) as f32 } else { field + (i % 5) as f32 }).collect()
    };
    let r = Raster::new(
        "scene",
        40,
        40,
        vec![band(20.0, 120.0), band(80.0, 30.0), band(140.0, 60.0)],
        gt,
        Crs::LonLat,
        None,
        ColorHint::Rgb { alpha: false },
        "UInt8",
    )
    .unwrap();
    base64::engine::general_purpose::STANDARD.encode(geotiff::write(&r, 0).unwrap())
}

/// Returns the raster reported by a command run in an already-isolated session.
pub fn out_raster(s: &super::Session, v: &serde_json::Value) -> std::sync::Arc<rustgis_data::raster::Raster> {
    let id = v["layer"].as_u64().unwrap() as u32;
    s.map().layer(id).unwrap().raster.as_ref().unwrap().preview_ok("test fixture").cloned().unwrap()
}

/// Minimal uncompressed 32-bit float grayscale TIFF for GeoPackage 2D gridded coverage tests.
#[cfg(not(target_arch = "wasm32"))]
pub fn minimal_f32_tiff(w: u32, h: u32, pixels: &[f32]) -> Vec<u8> {
    let mut out = Vec::new();
    // Little-endian TIFF header, IFD at offset 8.
    out.extend_from_slice(b"II");
    out.extend_from_slice(&42u16.to_le_bytes());
    out.extend_from_slice(&8u32.to_le_bytes());
    let data_bytes = (pixels.len() * 4) as u32;
    let entries: &[(u16, u16, u32, u32)] = &[
        (256, 4, 1, w),          // ImageWidth
        (257, 4, 1, h),          // ImageLength
        (258, 3, 1, 32),         // BitsPerSample = 32
        (259, 3, 1, 1),          // Compression = None
        (262, 3, 1, 1),          // Photometric = MinIsBlack
        (273, 4, 1, 0),          // StripOffsets (patched below)
        (277, 3, 1, 1),          // SamplesPerPixel = 1
        (278, 4, 1, h),          // RowsPerStrip
        (279, 4, 1, data_bytes), // StripByteCounts
        (339, 3, 1, 3),          // SampleFormat = IEEEFP (3)
    ];
    let strip_offset = 8u32 + 2 + (entries.len() as u32) * 12 + 4;
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    for &(tag, ty, count, val) in entries {
        let val = if tag == 273 { strip_offset } else { val };
        out.extend_from_slice(&tag.to_le_bytes());
        out.extend_from_slice(&ty.to_le_bytes());
        out.extend_from_slice(&count.to_le_bytes());
        out.extend_from_slice(&val.to_le_bytes());
    }
    out.extend_from_slice(&0u32.to_le_bytes()); // Next IFD = 0
    for &p in pixels {
        out.extend_from_slice(&p.to_le_bytes());
    }
    out
}

/// A multi-band Float32 GeoTIFF in longitude/latitude, its bands' values interleaved, as GDAL
/// writes it: `descriptions` in its GDAL_METADATA tag when given, and -9999 for no-data.
#[cfg(not(target_arch = "wasm32"))]
pub fn multiband_tiff(w: u32, h: u32, bands: &[Vec<f32>], origin: (f64, f64), px: f64, descriptions: Option<&[String]>) -> Vec<u8> {
    let n = bands.len() as u16;
    let mut out = vec![b'I', b'I', 42, 0, 0, 0, 0, 0];
    for p in 0..(w * h) as usize {
        for b in bands {
            out.extend(b[p].to_le_bytes());
        }
    }
    let bytes = out.len() as u32 - 8;
    let shorts = |v: &[u16]| v.iter().flat_map(|x| x.to_le_bytes()).collect::<Vec<u8>>();
    let longs = |v: &[u32]| v.iter().flat_map(|x| x.to_le_bytes()).collect::<Vec<u8>>();
    let doubles = |v: &[f64]| v.iter().flat_map(|x| x.to_le_bytes()).collect::<Vec<u8>>();
    let ascii = |s: &str| s.bytes().chain([0]).collect::<Vec<u8>>();
    let mut e: Vec<(u16, u16, u32, Vec<u8>)> = vec![
        (256, 4, 1, longs(&[w])),
        (257, 4, 1, longs(&[h])),
        (258, 3, u32::from(n), shorts(&vec![32; n as usize])),
        (259, 3, 1, shorts(&[1])),
        (262, 3, 1, shorts(&[1])),
        (273, 4, 1, longs(&[8])),
        (277, 3, 1, shorts(&[n])),
        (278, 4, 1, longs(&[h])),
        (279, 4, 1, longs(&[bytes])),
        (284, 3, 1, shorts(&[1])),
        (339, 3, u32::from(n), shorts(&vec![3; n as usize])),
        (33550, 12, 3, doubles(&[px, px, 0.0])),
        (33922, 12, 6, doubles(&[0.0, 0.0, 0.0, origin.0, origin.1, 0.0])),
        (34735, 3, 12, shorts(&[1, 1, 0, 2, 1024, 0, 1, 2, 2048, 0, 1, 4326])),
    ];
    if let Some(d) = descriptions {
        let items: String =
            d.iter().enumerate().map(|(k, d)| format!(r#"<Item name="DESCRIPTION" sample="{k}" role="description">{d}</Item>"#)).collect();
        let xml = ascii(&format!("<GDALMetadata>{items}</GDALMetadata>"));
        e.push((42112, 2, xml.len() as u32, xml));
    }
    let nodata = ascii("-9999");
    e.push((42113, 2, nodata.len() as u32, nodata));
    let ifd_at = out.len() + out.len() % 2;
    out.resize(ifd_at, 0);
    let values_at = ifd_at + 2 + 12 * e.len() + 4;
    let mut values: Vec<u8> = Vec::new();
    let mut dir = (e.len() as u16).to_le_bytes().to_vec();
    for (tag, ty, count, bytes) in &mut e {
        dir.extend(tag.to_le_bytes());
        dir.extend(ty.to_le_bytes());
        dir.extend(count.to_le_bytes());
        if bytes.len() <= 4 {
            bytes.resize(4, 0);
            dir.extend(bytes.iter());
        } else {
            dir.extend(((values_at + values.len()) as u32).to_le_bytes());
            values.extend(bytes.iter());
            // Each value on a word boundary.
            if values.len() % 2 == 1 {
                values.push(0);
            }
        }
    }
    out[4..8].copy_from_slice(&(ifd_at as u32).to_le_bytes());
    out.extend(dir);
    out.extend([0; 4]);
    out.extend(values);
    out
}

/// A GeoTIFF in strips too large to read in place (#2592): one strip of 1,048,576 rows, 64 MiB
/// once read, which even a data cube's file is refused for, as one that isn't cloud-optimised.
pub fn strips_too_large() -> Vec<u8> {
    let mut file = rustgis_data::raster::cog::example_strips(16, 8, 8);
    let ifd = u32::from_le_bytes(file[4..8].try_into().unwrap()) as usize;
    let n = u16::from_le_bytes(file[ifd..ifd + 2].try_into().unwrap()) as usize;
    for e in (0..n).map(|i| ifd + 2 + i * 12) {
        // ImageLength and RowsPerStrip, both LONG.
        if matches!(u16::from_le_bytes(file[e..e + 2].try_into().unwrap()), 257 | 278) {
            file[e + 8..e + 12].copy_from_slice(&(1u32 << 20).to_le_bytes());
        }
    }
    file
}

/// A GRIB1 message of a 60 × 40 grid of 1° cells from 60° N, 10° E, north to south: value `k` is
/// `k`, 16 bits each (4,884 octets, more than the 4,096 read first).
#[cfg(not(target_arch = "wasm32"))]
pub fn grib1_grid_message() -> Vec<u8> {
    let mut m = b"GRIB\0\x13\x14\x01".to_vec();
    m.extend([0, 0, 28, 2, 7, 96, 255, 0x80, 11, 105, 0, 2, 26, 11, 18, 6, 0, 1, 0, 0, 0, 0, 0, 0, 21, 0, 0, 0]);
    // Grid description: 60 × 40, 60° N 10° E to 21° N 69° E, 1°.
    m.extend([0, 0, 32, 0, 255, 0, 0, 60, 0, 40, 0, 0xea, 0x60, 0, 0x27, 0x10, 0x80, 0, 0x52, 0x08, 0x01, 0x0d, 0x88]);
    m.extend([0x03, 0xe8, 0x03, 0xe8, 0, 0, 0, 0, 0]);
    // Binary data: 11 octets, 2,400 values and one octet of padding (4,812).
    m.extend([0, 0x12, 0xcc, 8, 0, 0, 0, 0, 0, 0, 16]);
    m.extend((0..2400u16).flat_map(u16::to_be_bytes));
    m.push(0);
    m.extend(b"7777");
    assert_eq!(m.len(), 4884);
    m
}
