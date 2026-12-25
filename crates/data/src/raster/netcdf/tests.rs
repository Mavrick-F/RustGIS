//! The files `testdata/netcdf/*.nc` are made for these tests with `ncgen`: their values follow the
//! formulas named here.

use super::*;
use crate::raster;

/// NetCDF-4, chunks of 1 × 3 × 3 deflated: `air(time=3, lat=5, lon=8)` packed (`× 0.5 + 50`) with
/// `100 t + 10 row + column` from 60° south and 0° east each 30° and 45°, the first value missing.
const AIR: &[u8] = include_bytes!("../../../testdata/netcdf/air.nc");
/// Classic: `tmax(y=4, x=6)` unsigned bytes `60 row + column`, valid to 200, on a Lambert grid in km.
const LCC: &[u8] = include_bytes!("../../../testdata/netcdf/lcc.nc");
/// NetCDF-4 in GOES-East's view, its angles packed.
const GEOS: &[u8] = include_bytes!("../../../testdata/netcdf/geos.nc");
/// CDF-2 with longitudes and latitudes of two dimensions.
const CURVED: &[u8] = include_bytes!("../../../testdata/netcdf/curved.nc");

fn check_air(r: &Raster) {
    assert_eq!((r.width, r.height, r.bands.len(), r.crs), (8, 5, 3, Crs::LonLat));
    let t = r.transform;
    assert_eq!((t.pixel_width, t.pixel_height, t.origin_y), (45.0, -30.0, 75.0));
    for (s, band) in r.bands.iter().enumerate() {
        assert_eq!(band.name, format!("time={s}"));
        for row in 0..5 {
            for col in 0..8 {
                let v = band.data[row * 8 + col];
                let x = ((t.origin_x + 22.5 + 45.0 * col as f64) / 45.0).rem_euclid(8.0) as usize;
                let want = (100 * s + 10 * (4 - row) + x) as f32;
                if (s, row, x) == (0, 4, 0) { assert!(v.is_nan()) } else { assert_eq!(v, want, "{s} {row} {col}") }
            }
        }
    }
}

#[test]
fn a_variable_reads_with_every_step_a_band_turned_north_up_and_west_to_east() {
    let (part, r) = read_bytes("air.nc", AIR, None, None).unwrap();
    assert_eq!(part, "air");
    check_air(&r);
    assert!(r.lost.iter().any(|n| n.loss == Some(LossCode::AssumedCrs) && n.contains("the file doesn't say")), "{:?}", r.lost);
    assert!(r.lost.iter().any(|n| n.loss.is_none() && n.contains("1 more variables (other)")), "{:?}", r.lost);
    assert_eq!(r.lost.len(), 2, "{:?}", r.lost);
}

#[test]
fn a_layer_names_a_variable_and_a_step_also_as_older_projects_do() {
    let (part, r) = read_bytes("air.nc", AIR, Some("air[time=2]"), Some("EPSG:4326")).unwrap();
    assert_eq!((part.as_str(), r.bands.len(), r.lost.len()), ("air[time=2]", 1, 0), "{:?}", r.lost);
    assert_eq!(r.bands[0].data.iter().copied().fold(0.0, f32::max), 247.0);
    let (_, r) = read_bytes("air.nc", AIR, Some("NETCDF:\"/data/air.nc\":air"), None).unwrap();
    check_air(&r);
    let e = read_bytes("air.nc", AIR, Some("wind"), None).unwrap_err().to_string();
    assert!(e.contains("no variable named wind"), "{e}");
    // A variable whose cells nobody wrote is empty.
    let (_, r) = read_bytes("air.nc", AIR, Some("other"), None).unwrap();
    assert!(r.bands[0].data.iter().all(|v| v.is_nan()));
}

#[test]
fn a_projection_s_own_parameters_kilometres_and_unsigned_bytes_are_read() {
    let (part, r) = read_bytes("lcc.nc", LCC, None, None).unwrap();
    assert_eq!((part.as_str(), r.data_type.as_str()), ("tmax", "UInt8"));
    let t = r.transform;
    assert_eq!((t.origin_x, t.origin_y, t.pixel_width, t.pixel_height), (-10_500.0, 20_500.0, 1000.0, -1000.0));
    // 60 row + column, to 185, all of it valid.
    assert_eq!((r.bands[0].data[0], r.bands[0].data[23]), (0.0, 185.0));
    assert!(r.lost.is_empty(), "{:?}", r.lost);
    let c = r.crs.transformer().unwrap().to_lonlat(rustgis_geom::Coord::new(0.0, 0.0)).unwrap();
    assert!((c.x + 100.0).abs() < 1e-9 && (c.y - 42.5).abs() < 1e-6, "{c:?}");
}

#[test]
fn values_outside_the_valid_range_are_empty_and_said() {
    // `valid_range = 0b, -56b` is 0 to 200 unsigned: made 0 to 100 here.
    let mut bytes = LCC.to_vec();
    let at = bytes.windows(2).position(|w| w == [0, 0xc8]).unwrap();
    bytes[at + 1] = 100;
    let (_, r) = read_bytes("lcc.nc", &bytes, None, None).unwrap();
    assert_eq!(r.bands[0].data.iter().filter(|v| v.is_nan()).count(), 12);
    let said: Vec<_> = r.lost.iter().filter(|n| n.loss == Some(LossCode::DroppedValue)).collect();
    assert!(said.len() == 1 && said[0].contains("12 cells are left empty"), "{:?}", r.lost);
}

#[test]
fn a_grid_that_cant_be_placed_is_refused_with_why() {
    let e = read_bytes("a.nc", CURVED, None, None).unwrap_err();
    assert!(matches!(&e, DataError::Unsupported(m) if m.contains("can't be placed on the map")), "{e}");
}

/// The worked example of the GOES-R Product User's Guide (volume 3, 5.1.2.8): the angles
/// y = 0.095340 and x = -0.024052 from 75° west look at 33.846162° north, 84.690932° west.
#[test]
fn a_geostationary_satellites_view_is_placed_by_its_angles() {
    let (_, r) = read_bytes("a.nc", GEOS, None, None).unwrap();
    let h = 35_786_023.0;
    let t = r.transform;
    for (got, want) in [(t.origin_x, -0.0255 * h), (t.origin_y, 0.0965 * h), (t.pixel_width, 0.001 * h), (t.pixel_height, -0.001 * h)] {
        assert!((got - want).abs() < 1.0, "{t:?}");
    }
    let c = r.crs.transformer().unwrap().to_lonlat(rustgis_geom::Coord::new(-0.024052 * h, 0.095340 * h)).unwrap();
    assert!((c.x + 84.690932).abs() < 1e-5 && (c.y - 33.846162).abs() < 1e-5, "{c:?}");
}

#[test]
fn a_cut_or_foreign_file_is_an_error() {
    for n in (0..AIR.len()).step_by(97) {
        let _ = read_bytes("a.nc", &AIR[..n], None, None);
    }
    for n in 0..LCC.len() {
        let _ = read_bytes("a.nc", &LCC[..n], None, None);
    }
    assert!(read_bytes("a.nc", b"not a netCDF file", None, None).is_err());
}

/// The file read from ranges alone, as from a web address: what each step asks for, no more.
#[test]
fn a_file_reads_from_the_ranges_asked_for() {
    for bytes in [AIR, LCC] {
        let mut reader = Reader::default();
        let answer = |reader: &mut Reader, ranges: Vec<(u64, u64)>| {
            for (a, b) in ranges {
                let end = (b as usize).min(bytes.len());
                reader.give(a, bytes[(a as usize).min(end)..end].to_vec(), b - a);
            }
        };
        let mut rounds = 0;
        let opened = loop {
            match reader.store().unwrap() {
                Step::Ready(o) => break o,
                Step::Need(r) => answer(&mut reader, r),
            }
            rounds += 1;
            assert!(rounds < 20);
        };
        let variable = if bytes == AIR { "air[time=1]" } else { "tmax" };
        let plan = zarr::plan(opened.store(), &zarr::Selection::parse(variable)).unwrap();
        let chunks = loop {
            match reader.pieces(&plan.keys).unwrap() {
                Step::Ready(c) => break c,
                Step::Need(r) => answer(&mut reader, r),
            }
            rounds += 1;
            assert!(rounds < 40);
        };
        let r = zarr::assemble(opened.store(), &plan, &chunks, "a", None).unwrap();
        let (_, whole) = read_bytes("a.nc", bytes, Some(variable), None).unwrap();
        let bits = |r: &Raster| r.bands[0].data.iter().map(|v| v.to_bits()).collect::<Vec<_>>();
        assert_eq!(bits(&r), bits(&whole));
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_file_on_disk_reads_by_its_name_and_a_grd_by_its_contents() {
    let dir = tempfile::tempdir().unwrap();
    for name in ["air.nc", "air.grd"] {
        let path = dir.path().join(name);
        std::fs::write(&path, AIR).unwrap();
        assert!(is_file(&path));
        check_air(&raster::read_path(&path).unwrap());
        let r = raster::read_path_with(&path, Some("air[time=1]"), None).unwrap();
        assert_eq!(r.bands.len(), 1);
        assert!(is_scaled(&path, "air") && !is_scaled(&path, "other"));
    }
    let surfer = dir.path().join("s.grd");
    std::fs::write(&surfer, "DSAA\n2 2\n").unwrap();
    assert!(!is_file(&surfer));
}
