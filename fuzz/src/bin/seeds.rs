//! Writes the seed corpus into `corpus/<target>/`: well-formed files made by RustGIS's own writers
//! from the sample project's layers and a layer of dates built here, so fuzzing starts from real
//! files rather than guessing each format's magic bytes. The repository commits no data files; run
//! this before fuzzing:
//!
//! ```sh
//! cargo run --release --bin seeds
//! ```

use rustgis_data::io::{READ_EXTENSIONS, write_bytes, write_path};
use rustgis_data::raster::{ColorHint, Crs, GeoTransform, Raster, geotiff, wkt};
use rustgis_data::{Coord, Dataset, Field, FieldType, Geometry, GeometryType, Value, sheets, wkb};
use rustgis_engine::{Project, Session};
use rustgis_tiles::mvt;
use std::path::{Path, PathBuf};

/// Features kept from each sample layer: seeds stay small, which libFuzzer mutates faster.
const FEATURES: usize = 12;
/// The formats RustGIS writes, as `write_bytes` names them, and the extension each is read back by.
const WRITTEN: &[(&str, &str)] = &[
    ("geojson", "geojson"),
    ("csv", "csv"),
    ("kml", "kml"),
    ("kmz", "kmz"),
    ("gpx", "gpx"),
    ("gpkg", "gpkg"),
    ("parquet", "parquet"),
    ("fgb", "fgb"),
    ("shp", "zip"),
];
/// Coordinate systems written as WKT seeds: geographic, Web Mercator, UTM, a national grid, a
/// conic and a polar system.
const EPSG: &[u32] = &[4326, 3857, 32616, 27700, 2263, 3413];

type Result<T> = std::result::Result<T, String>;

/// Writes one seed file, named by its target and a counter.
fn seed(dir: &Path, n: &mut usize, bytes: &[u8]) -> Result<()> {
    *n += 1;
    std::fs::write(dir.join(format!("seed-{n:03}")), bytes).map_err(|e| format!("{}: {e}", dir.display()))
}

/// A dataset written as `format`. GeoPackage is written to a file (an SQLite database), and read
/// back; every other format in `WRITTEN` comes straight from `write_bytes`.
fn written(ds: &Dataset, format: &str, scratch: &Path) -> Result<Vec<u8>> {
    let fail = |e: &dyn std::fmt::Display| format!("{} as {format}: {e}", ds.name);
    if format != "gpkg" {
        return write_bytes(ds, format).map(|(bytes, _)| bytes).map_err(|e| fail(&e));
    }
    let path = scratch.join("seed.gpkg");
    let _ = std::fs::remove_file(&path);
    write_path(ds, &path).map_err(|e| fail(&e))?;
    std::fs::read(&path).map_err(|e| fail(&e))
}

/// The folder `corpus/<target>`, made if missing.
fn corpus(target: &str) -> Result<PathBuf> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("corpus").join(target);
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    Ok(dir)
}

/// Date and date-time strings that sit on the edges of the parsers: offsets, fractions, the end of a
/// day and of a minute, the first and last year, and digits that aren't ASCII.
const DATE_TEXT: &[&str] = &[
    "2026-03-05",
    "0001-01-01",
    "9999-12-31",
    "0000-01-01",
    "10000-01-01",
    "-0001-01-01",
    "2026-02-29",
    "2024-02-29",
    "2026-13-01",
    "2026-00-10",
    "2026-03-05T09:00",
    "2026-03-05T09:00:00Z",
    "2026-03-05 09:00:00.123456+05:30",
    "2026-03-05T09:00:00.1234567",
    "2026-03-05T09:00:00.1234560",
    "2026-03-05T24:00:00",
    "2026-03-05T23:59:60",
    "2026-03-05T09:00:00-0800",
    "2026-03-05T09:00:00+02",
    "2026-03-05T09:00:00+18:00",
    "2026-03-05T09:00:00-18:01",
    "2026-03-05T09:00:00Z0200",
    "0001-01-01T00:00:00+18:00",
    "9999-12-31T23:59:59.999999-18:00",
    "9999-12-31T23:59:59.999999Z",
    "0001-01-01T00:00:00Z",
    "\u{0662}\u{0660}\u{0662}\u{0666}-03-05",
    "２０２６-03-05",
    "2026-03-05T09:00:00\u{2212}05:00",
    "  2026-03-05  ",
    "2026/03/05",
    "20260305",
    "<null>",
];

/// A table of dates and date-times (edge cases among them) in a point layer, so the seeds reach each
/// format's date code.
fn dated() -> Dataset {
    let fields = vec![Field::new("day", FieldType::Date), Field::new("at", FieldType::DateTime), Field::new("n", FieldType::Integer)];
    let mut ds = Dataset::new("dated", GeometryType::Point, fields);
    let rows = [
        ("2026-03-05", "2026-03-05T09:00:00+02:00"),
        ("0001-01-01", "0001-01-01T00:00:00Z"),
        ("9999-12-31", "9999-12-31T23:59:59.999999Z"),
        ("1969-12-31", "1969-12-31T23:59:59.5-05:30"),
        ("2024-02-29", "2024-02-29T12:00:00"),
        ("1970-01-01", "1970-01-01T00:00:00.000001"),
    ];
    for (i, (d, t)) in rows.iter().enumerate() {
        let at = Value::parse(t, FieldType::DateTime);
        ds.push(Some(Geometry::Point(Coord::new(i as f64, 0.0))), vec![Value::parse(d, FieldType::Date), at, Value::Int(i as i64)]);
    }
    ds.push(Some(Geometry::Point(Coord::new(9.0, 0.0))), vec![Value::Null, Value::Null, Value::Null]);
    ds
}

/// A point layer with one date-time field whose values are all zoned or all clock times, the two
/// layouts GeoParquet stores as native timestamps (a column mixing them is written as text).
fn times(name: &str, at: &[&str]) -> Dataset {
    let mut ds = Dataset::new(name, GeometryType::Point, vec![Field::new("at", FieldType::DateTime)]);
    for (i, t) in at.iter().enumerate() {
        ds.push(Some(Geometry::Point(Coord::new(i as f64, 0.0))), vec![Value::parse(t, FieldType::DateTime)]);
    }
    ds.push(Some(Geometry::Point(Coord::new(9.0, 0.0))), vec![Value::Null]);
    ds
}

/// The sample project's layers, each cut to its first few features.
fn layers() -> Result<(Project, Vec<Dataset>)> {
    let mut s = Session::new(Project::new("seeds"));
    s.run("project.sample", &serde_json::Value::Null)?;
    let mut layers: Vec<Dataset> = s
        .map()
        .layers
        .iter()
        .map(|l| {
            let mut ds = l.dataset.clone();
            ds.features.truncate_rows(FEATURES);
            ds
        })
        .collect();
    layers.push(dated());
    layers.push(times("zoned", &["2026-03-05T09:00:00+02:00", "0001-01-01T00:00:00Z", "9999-12-31T23:59:59.999999-05:30"]));
    layers.push(times("clock", &["2026-03-05T09:00:00", "1969-12-31T23:59:59.5", "9999-12-31T23:59:59.999999"]));
    Ok((s.project.clone(), layers))
}

/// An ArcGIS feature-service answer as a protocol buffer (`FeatureCollection.proto`): one feature of
/// geometry type `kind` with an object id and a name, parts of `lengths` vertices (none: one part)
/// and its coordinates, X and Y as differences; Z and M follow X and Y when `zm`.
fn esripbf(kind: u64, zm: bool, lengths: &[u64], coords: &[i64]) -> Vec<u8> {
    fn varint(out: &mut Vec<u8>, mut v: u64) {
        while v >= 0x80 {
            out.push((v as u8 & 0x7f) | 0x80);
            v >>= 7;
        }
        out.push(v as u8);
    }
    let number = |field: u64, v: u64| {
        let mut out = Vec::new();
        varint(&mut out, field << 3);
        varint(&mut out, v);
        out
    };
    let message = |field: u64, bytes: &[u8]| {
        let mut out = Vec::new();
        varint(&mut out, (field << 3) | 2);
        varint(&mut out, bytes.len() as u64);
        out.extend_from_slice(bytes);
        out
    };
    let double = |field: u64, v: f64| {
        let mut out = Vec::new();
        varint(&mut out, (field << 3) | 1);
        out.extend_from_slice(&v.to_le_bytes());
        out
    };
    let packed = |values: Vec<u64>| {
        let mut out = Vec::new();
        for v in values {
            varint(&mut out, v);
        }
        out
    };
    let zigzag = |v: i64| ((v << 1) ^ (v >> 63)) as u64;
    let scale = [double(1, 0.5), double(2, 0.5), double(3, 1.0), double(4, 1.0)].concat();
    let translate = [double(1, -74.1), double(2, 4.6)].concat();
    let transform = [number(1, 1), message(2, &scale), message(3, &translate)].concat();
    let field = |name: &str, ty: u64| message(13, &[message(1, name.as_bytes()), number(2, ty)].concat());
    let mut geometry = Vec::new();
    if !lengths.is_empty() {
        geometry.extend(message(2, &packed(lengths.to_vec())));
    }
    geometry.extend(message(3, &packed(coords.iter().map(|&c| zigzag(c)).collect())));
    let feature = [message(1, &number(5, 1)), message(1, &message(1, b"seed")), message(2, &geometry)].concat();
    let result = [
        number(7, kind),
        message(8, &number(1, 4326)),
        number(10, u64::from(zm)),
        number(11, u64::from(zm)),
        message(12, &transform),
        field("OBJECTID", 6),
        field("NAME", 4),
        message(15, &feature),
    ]
    .concat();
    [message(1, b"10.0"), message(2, &message(1, &result))].concat()
}

/// A minimal compound file (`.xls` container): a header, a FAT in sector 0, a directory in sector 1
/// (a root entry and an empty "Workbook" stream), a mini FAT in sector 2 and a mini stream in
/// sector 3.
fn compound() -> Vec<u8> {
    const END: u32 = 0xFFFF_FFFE;
    let words = |w: &[u32]| -> Vec<u8> {
        let mut b: Vec<u8> = w.iter().flat_map(|v| v.to_le_bytes()).collect();
        b.resize(512, 0xFF);
        b
    };
    let entry = |name: &str, kind: u8, start: u32, len: u32| {
        let mut e = vec![0u8; 128];
        let utf16: Vec<u8> = name.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect();
        e.splice(..utf16.len(), utf16.iter().copied());
        e.splice(64..66, (utf16.len() as u16).to_le_bytes());
        e[66] = kind;
        e.splice(116..124, [start.to_le_bytes(), len.to_le_bytes()].concat());
        e
    };
    let mut header = vec![0u8; 76];
    header.splice(..8, *b"\xD0\xCF\x11\xE0\xA1\xB1\x1A\xE1");
    header.splice(24..34, [0x3E, 0, 3, 0, 0xFE, 0xFF, 9, 0, 6, 0]);
    header.splice(44..52, [1u32.to_le_bytes(), 1u32.to_le_bytes()].concat());
    header.splice(56..76, [4096u32, 2, 1, END, 0].iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<u8>>());
    let mut difat = vec![0u32];
    difat.resize(109, 0xFFFF_FFFF);
    header.extend(difat.iter().flat_map(|v| v.to_le_bytes()));
    let mut dir = [entry("Root Entry", 5, 3, 64), entry("Workbook", 2, 0, 0)].concat();
    dir.resize(512, 0);
    [header, words(&[0xFFFF_FFFD, END, END, END]), dir, words(&[END]), vec![0u8; 512]].concat()
}

/// Writes each target's seed files into `corpus/<target>/`, from RustGIS's own writers where there is one
/// and from hand-encoded bytes where there isn't.
fn main() -> Result<()> {
    let (project, layers) = layers()?;

    let (read, sniff) = (corpus("read_layers")?, corpus("sniff")?);
    // GeoPackages are written here and read back: in the crate's own build folder, not a shared
    // temporary one, one folder per run, cleared of anything an earlier run with its id left.
    let scratch = Path::new(env!("CARGO_MANIFEST_DIR")).join("target").join(format!("seeds-scratch-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&scratch);
    std::fs::create_dir_all(scratch.parent().unwrap_or(&scratch)).map_err(|e| format!("{}: {e}", scratch.display()))?;
    std::fs::create_dir(&scratch).map_err(|e| format!("{}: {e}", scratch.display()))?;
    let (mut nr, mut ns) = (0, 0);
    for ds in &layers {
        for (format, ext) in WRITTEN {
            // Every format is written for every layer: a seed that can't be written is a mistake
            // here, not something to skip quietly.
            let bytes = written(ds, format, &scratch)?;
            let pick = READ_EXTENSIONS.iter().position(|e| e == ext).ok_or_else(|| format!("{ext} isn't read"))?;
            let pick = u8::try_from(pick).map_err(|e| e.to_string())?;
            seed(&read, &mut nr, &[&[pick][..], &bytes].concat())?;
            seed(&sniff, &mut ns, &bytes)?;
        }
    }

    let (dir, mut n) = (corpus("wkb")?, 0);
    for ds in &layers {
        for g in ds.features.rows().filter_map(|f| f.geometry()).take(4) {
            seed(&dir, &mut n, &wkb::encode(g))?;
        }
    }

    let (dir, mut n) = (corpus("wkt")?, 0);
    for code in EPSG {
        let text = Crs::from_epsg(*code).and_then(wkt::to_wkt).ok_or_else(|| format!("EPSG:{code} has no WKT"))?;
        seed(&dir, &mut n, text.as_bytes())?;
    }

    // The small files the readers' own tests use.
    for (target, folder) in [("jpeg2000", "jpeg2000/tests/files"), ("netcdf_raster", "data/testdata/netcdf")] {
        let (dir, mut n) = (corpus(target)?, 0);
        let from = Path::new(env!("CARGO_MANIFEST_DIR")).join("../crates").join(folder);
        for file in std::fs::read_dir(&from).map_err(|e| format!("{}: {e}", from.display()))? {
            let file = file.map_err(|e| e.to_string())?.path();
            if file.extension().is_some_and(|e| e == "txt") {
                continue;
            }
            seed(&dir, &mut n, &std::fs::read(&file).map_err(|e| format!("{}: {e}", file.display()))?)?;
        }
    }
    hdf_seeds()?;
    let (dir, mut n) = (corpus("geotiff")?, 0);
    let transform = GeoTransform { origin_x: -90.05, origin_y: 35.2, pixel_width: 0.01, pixel_height: -0.01 };
    for (bands, color) in [(1, ColorHint::Gray), (3, ColorHint::Rgb { alpha: false }), (4, ColorHint::Rgb { alpha: true })] {
        let values = (0..bands).map(|b| (0..64).map(|i| (i * (b + 1)) as f32).collect()).collect();
        let raster = Raster::new("seed", 8, 8, values, transform, Crs::LonLat, None, color, "Float32").map_err(|e| e.to_string())?;
        let tiff = geotiff::write(&raster, 0).map_err(|e| e.to_string())?;
        seed(&dir, &mut n, &tiff)?;
        // A sniffed GeoTIFF goes to the raster reader: seed that branch of `sniff` too.
        seed(&sniff, &mut ns, &tiff)?;
    }

    let (dir, mut n) = (corpus("mvt")?, 0);
    let feature =
        |id, kind, geometry| mvt::Feature { id: Some(id), kind, geometry, props: vec![("name".into(), mvt::Value::String("seed".into()))] };
    let tile = mvt::Tile {
        layers: vec![mvt::Layer {
            name: "seed".into(),
            extent: 4096,
            features: vec![
                feature(1, mvt::GeomKind::Point, vec![vec![[2048.0, 2048.0]]]),
                feature(2, mvt::GeomKind::LineString, vec![vec![[0.0, 0.0], [4096.0, 4096.0]]]),
                feature(3, mvt::GeomKind::Polygon, vec![vec![[0.0, 0.0], [4096.0, 0.0], [4096.0, 4096.0], [0.0, 0.0]]]),
            ],
        }],
    };
    seed(&dir, &mut n, &mvt::encode(&tile))?;

    // ArcGIS feature-service answers (`f=pbf`): RustGIS doesn't write them, so they are encoded
    // here, a point, a line with Z and M, and a polygon with a hole.
    let (dir, mut n) = (corpus("esripbf")?, 0);
    seed(&dir, &mut n, &esripbf(0, false, &[], &[4, 6]))?;
    seed(&dir, &mut n, &esripbf(2, true, &[2, 2], &[1, 1, 7, 3, 2, 0, 7, 0, 5, 5, 9, 1, 0, 1, 9, 2]))?;
    let ring = [0, 0, 0, 10, 10, 0, 0, -10, -10, 0, 2, 2, 2, 0, 0, 2, -2, 0, 0, -2];
    seed(&dir, &mut n, &esripbf(3, false, &[5, 5], &ring))?;

    let (dir, mut n) = (corpus("project")?, 0);
    let mut small = project;
    for layer in &mut small.map_mut().layers {
        layer.dataset.features.truncate_rows(FEATURES);
    }
    seed(&dir, &mut n, serde_json::to_string(&small).map_err(|e| e.to_string())?.as_bytes())?;
    // A project whose first layer holds dates.
    small.map_mut().layers.first_mut().ok_or_else(|| "the sample project has no layers".to_string())?.dataset = dated();
    seed(&dir, &mut n, serde_json::to_string(&small).map_err(|e| e.to_string())?.as_bytes())?;
    seed(&dir, &mut n, serde_json::to_string(&Project::new("empty")).map_err(|e| e.to_string())?.as_bytes())?;

    let (dir, mut n) = (corpus("dates")?, 0);
    for text in DATE_TEXT {
        seed(&dir, &mut n, text.as_bytes())?;
    }

    // Workbooks: an `.xlsx` from the crate's own builder, and a minimal `.xls` compound file
    // (RustGIS writes neither), so the fuzzer starts inside both of calamine's containers.
    let (dir, mut n) = (corpus("sheets")?, 0);
    seed(&dir, &mut n, &sheets::xlsx(&[("Sheet1", &[&["name", "x", "y"], &["a", "1", "2"]]), ("Other", &[&["n"], &["1"]])]))?;
    seed(&dir, &mut n, &compound())?;

    let _ = std::fs::remove_dir_all(&scratch);
    println!("seeds written: read_layers {nr}, sniff {ns}");
    Ok(())
}

/// One small chunk for each HDF5 filter, as libhdf5 and its plugins wrote it, in base 16: the number
/// of the filter in the target's list, how many parameters, the length it unpacks to (3 bytes), the
/// parameters, then the chunk.
const FILTER_SEEDS: &[&str] = &[
    "0001d0070005000000785e63601805a360148c8251300a46c150070007d00001",
    "010124000004000000302d2e302d2b2b2826000000000000000000000000000000000000000000000000000000",
    "0200240000070000000700000007000000070000000700000007000000070000000700000007000000003f0276",
    "0304f40100a9000000020000000800000019000000f401000000708038401c200e100708038401c200e100708038401c\
     200e100708038401c200e100708038401c200e10",
    "0304e80300b1000000020000001000000019000000e80300000000004000001000000400000100000040000010000004\
     000001000000400000100000040000010000004000001000000400000100000040000010000004000001",
    "0304e80300a9000000020000001000000019000000e803000000003840000e100003840000e100003840000e10000384\
     0000e100003840000e100003840000e100003840000e100003840000e100003840000e100003840000e1",
    "0304000800a90000000200000008000000400000000008000000708038401c200e100708038401c200e100708038401c\
     200e100708038401c200e100708038401c200e100708038401c200e100708038401c200e100708038401c200e1",
    "040812000008000000010000000900000001000000020000000000000010000000000000000700070007000700070007\
     00070007000700",
    "040824000008000000010000000900000001000000040000000000000020000000000000000000884200008842000088\
     42000088420000884200008842000088420000884200008842",
    "04084800000800000001000000090000000100000008000000010000004000000000000000405cc00000000000405cc0\
     0000000000405cc00000000000405cc00000000000405cc00000000000405cc00000000000405cc00000000000405cc0\
     0000000000405cc00000000000",
    "0601e8030002000000425a683231415926535902554d410000f9c0004080200030804d46a41a90717724538509002554d410",
    "0703d007000400000005010000d0070000010000e0ff00e0ff00e0ff00e0ff00e0ff00e0ff00e0ff00e08b00010000",
    "0807f40100020000000200000001000000f401000001000000000000000000000002010001f4010000f4010000250000\
     00140000000d0000002300000000e0ffe50302000000",
    "0807000800020000000200000001000000000800000100000000000000000000000201000100080000000800002b0000\
     0014000000130000002300000000e0fffffffffffffff70302000000",
    "0a01f401000000000000000000000001f4000001f40000000c1f070100ffdc500707070707",
    "0b050900000000000004000000010000000000000000000000f7354d758f748a5635",
    "0b051200000000000004000000020000000000000000000000395362ccbc7611744d05bb67d5f4a942c863",
    "0b05f40100000000000400000001000000000000000200000000000000000001f4000020000000000c1f000100ffd850\
     000000000000000000",
    "0b052400000000000004000000040000000000000000000000000000000000000000000000000000000000ffffffffff\
     0000ff00000000ff0000007c42",
    "0c010040000500000028b52ffd60003f6500001000070200f57f850b98bb02",
    "051460000002000000000000001800000000000000040000000100000000000000010000000000000000000000000000\
     000000000000000000000000000000000000000000000000000000000000000000000000000700000008f9ffffffffff\
     ffff0000000000000000000c309183c915306cf21489d52d60cdb3978fe14500",
    "051460000000000000020000001800000001000000040000000000000000000000010000000000000000000000000000\
     000000000000000000000000000000000000000000000000000000000000000000000000000900000008000080bf0000\
     000000000000000000000003434271a1049c5b341d5048f4eaa96ec468b79d6f882c4a3f2c00",
    "051430000002000000050000001800000000000000020000000000000000000000010000000000000000000000000000\
     000000000000000000000000000000000000000000000000000000000000000000000000000500000008010000000000\
     00000000000000000000f8022190a63a12a5b1ae7c2329d2b600",
];

/// Classic NetCDF files of formats 1 and 5, in base 16.
const NETCDF_SEEDS: &[&str] = &[
    "43444601000000040000000a000000030000000474696d65000000000000000179000000000000030000000178000000\
     000000050000000c00000002000000057469746c6500000000000002000000064120746573740000000000076e756d62\
     65727300000000030000000300010002000300000000000b00000001000000036f646400000000020000000000000001\
     00000000000000000000000100000004000000a4fafbfcfdfeff000102030405",
    "4344460500000000000000040000000a0000000000000003000000000000000474696d65000000000000000000000000\
     0000000179000000000000000000000300000000000000017800000000000000000000050000000c0000000000000002\
     00000000000000057469746c65000000000000020000000000000006412074657374000000000000000000076e756d62\
     6572730000000003000000000000000300010002000300000000000b0000000000000006000000000000000467726964\
     00000000000000020000000000000001000000000000000200000000000000000000000000000004000000000000003c\
     00000000000002a0000000000000000474696d65000000000000000100000000000000000000000c0000000000000001\
     0000000000000005756e697473000000000000020000000000000015646179732073696e636520323030302d30312d30\
     31000000000000060000000000000008000000000000031400000000000000036f646400000000000000000200000000\
     000000000000000000000001000000000000000000000000000000010000000000000004000000000000031c00000000\
     000000017600000000000000000000030000000000000000000000000000000100000000000000020000000c00000000\
     00000001000000000000000d6d697373696e675f76616c7565000000000000050000000000000001bf80000000000005\
     000000000000003c000000000000032000000000000000046e616d650000000000000002000000000000000100000000\
     0000000200000000000000000000000000000002000000000000001000000000000002dc000000000000000362696700\
     000000000000000100000000000000020000000000000000000000000000000b000000000000002800000000000002ec\
     fffffff9000003e1000007c900000bb100000f99000013810000176900001b5100001f39000023210000270900002af1\
     00002ed9000032c1000036a96e6f7274686561737420736f757468008000000000000000800000000000000180000000\
     00000002800000000000000380000000000000040000000000000000fafbfc81000000003e8000003f0000003f400000\
     3f8000003fa000003fc000003fe00000400000004010000040200000403000004040000040500000406000003fe00000\
     00000000fdfeff81407000004080000040880000409000004098000040a0000040a8000040b0000040b8000040c00000\
     40c8000040d0000040d8000040e0000040e800003ff00000000000000001028140f0000040f800004100000041040000\
     41080000410c0000411000004114000041180000411c0000412000004124000041280000412c0000413000003ff80000\
     00000000030405814134000041380000413c0000414000004144000041480000414c0000415000004154000041580000\
     415c0000416000004164000041680000416c0000",
];

/// A grid's structural metadata, as HDF-EOS files hold it.
const EOS_SEED: &str = r#"GROUP=SwathStructure
END_GROUP=SwathStructure
GROUP=GridStructure
	GROUP=GRID_1
		GridName="G"
		XDim=12
		YDim=6
		UpperLeftPointMtrs=(-20015109.354000,10007554.677000)
		LowerRightMtrs=(20015109.354000,-10007554.677000)
		Projection=GCTP_SNSOID
		ProjParams=(6371007.181000,0,0,0,0,0,0,0,0,0,0,0,0)
		SphereCode=-1
		GROUP=DataField
			OBJECT=DataField_1
				DataFieldName="v"
				DataType=DFNT_INT16
				DimList=("YDim","XDim")
			END_OBJECT=DataField_1
		END_GROUP=DataField
	END_GROUP=GRID_1
END_GROUP=GridStructure
END
"#;

fn from_hex(text: &str) -> Vec<u8> {
    let digits: Vec<u8> = text.bytes().filter_map(|b| char::from(b).to_digit(16)).map(|d| d as u8).collect();
    digits.chunks_exact(2).map(|d| d[0] << 4 | d[1]).collect()
}

/// HDF5, NetCDF and HDF4 files: those the reader's own tests use, and the ones above.
fn hdf_seeds() -> Result<()> {
    let (hdf5, netcdf, hdf4, filters) = (corpus("hdf5")?, corpus("netcdf")?, corpus("hdf4")?, corpus("hdf_filters")?);
    let (mut a, mut b, mut c, mut d) = (0, 0, 0, 0);
    let tests = Path::new(env!("CARGO_MANIFEST_DIR")).join("../crates/hdf/tests/data");
    let entries = std::fs::read_dir(&tests).map_err(|e| format!("{}: {e}", tests.display()))?;
    let mut paths: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
    paths.sort();
    for path in paths {
        let read = || std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()));
        match path.extension().and_then(|e| e.to_str()) {
            Some("h5" | "he5") => {
                seed(&hdf5, &mut a, &read()?)?;
                seed(&netcdf, &mut b, &read()?)?;
            }
            Some("hdf") => seed(&hdf4, &mut c, &read()?)?,
            _ => {}
        }
    }
    NETCDF_SEEDS.iter().try_for_each(|text| seed(&netcdf, &mut b, &from_hex(text)))?;
    seed(&hdf4, &mut c, EOS_SEED.as_bytes())?;
    FILTER_SEEDS.iter().try_for_each(|text| seed(&filters, &mut d, &from_hex(text)))
}
