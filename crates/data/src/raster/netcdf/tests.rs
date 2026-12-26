//! The files `testdata/netcdf/*.nc` are made for these tests with `ncgen`: their values follow the
//! formulas named here. What a read loses is tested here both ways, lossy and clean, as the other
//! raster readers' losses are in their own tests: `reading_loss_table.rs` compares feature layers.

use super::*;
use crate::loss::LossCode;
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
                reader.give(a, bytes[(a as usize).min(end)..end].to_vec(), b - a, None);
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

/// HDF5: `t(lat=3, lon=4)`, a virtual dataset whose rows are `/row` (1, 2, 3, 4) of `part.h5`, of
/// `../part.h5` and of `leads.h5`.
const VIRTUAL: &[u8] = include_bytes!("../../../testdata/netcdf/virtual.h5");
const PART: &[u8] = include_bytes!("../../../testdata/netcdf/part.h5");

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn values_in_other_files_are_read_beside_the_file_only() {
    let outer = tempfile::tempdir().unwrap();
    let folder = outer.path().join("data");
    std::fs::create_dir(&folder).unwrap();
    std::fs::write(outer.path().join("part.h5"), PART).unwrap();
    std::fs::write(folder.join("part.h5"), PART).unwrap();
    let path = folder.join("virtual.h5");
    std::fs::write(&path, VIRTUAL).unwrap();
    let row = |r: &Raster, y: usize| r.bands[0].data[y * 4..(y + 1) * 4].to_vec();
    let empty = |v: Vec<f32>| v.iter().all(|v| v.is_nan());
    let said = |r: &Raster, what: &str| r.lost.iter().filter(|n| n.loss == Some(LossCode::DroppedValue) && n.contains(what)).count();

    // The one in the folder above is there, but isn't read; the third isn't there.
    let r = raster::read_path_with(&path, Some("t"), None).unwrap();
    assert_eq!(row(&r, 0), [1.0, 2.0, 3.0, 4.0]);
    assert!(empty(row(&r, 1)) && empty(row(&r, 2)), "{:?}", r.bands[0].data);
    assert_eq!(said(&r, "\"../part.h5\" it takes values from isn't read: only a file in the same folder"), 1, "{:?}", r.lost);

    // Describing the file says so too.
    let (_, d) = describe_path(&path, Some("t"), None).unwrap();
    assert_eq!((&d.lost, &d.transform, &d.data_type, d.width, d.height), (&r.lost, &r.transform, &r.data_type, r.width, r.height));

    // The third, a symbolic link to the one above, leads out; within the folder it is followed.
    #[cfg(unix)]
    {
        let link = folder.join("leads.h5");
        std::os::unix::fs::symlink("../part.h5", &link).unwrap();
        let r = raster::read_path_with(&path, Some("t"), None).unwrap();
        assert!(empty(row(&r, 2)));
        assert_eq!(said(&r, "a symbolic link leads out"), 1, "{:?}", r.lost);
        std::fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink("part.h5", &link).unwrap();
        let r = raster::read_path_with(&path, Some("t"), None).unwrap();
        assert_eq!(row(&r, 2), [1.0, 2.0, 3.0, 4.0]);
        assert_eq!(said(&r, "a symbolic link"), 0, "{:?}", r.lost);
    }

    // An upload or an address is read alone: refused, naming the file and what to do.
    let told = |e: String| {
        assert!(e.contains("in another file, \"part.h5\"") && e.contains("put the files in one folder"), "{e}");
        assert!(!e.contains("unsupported file type"), "{e}");
    };
    told(read_bytes("virtual.h5", VIRTUAL, Some("t"), None).unwrap_err().to_string());
    let mut reader = Reader::default();
    reader.give(0, VIRTUAL.to_vec(), VIRTUAL.len() as u64, Some(VIRTUAL.len() as u64));
    assert!(matches!(reader.store().unwrap(), Step::Ready(_)));
    told(reader.pieces(&["t/0.0".to_string()]).err().unwrap().to_string());
}

/// Every way a name can lead out of the file's folder.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_name_that_leads_out_of_the_folder_is_refused_and_said() {
    use rustgis_hdf::netcdf::Files;
    let outer = tempfile::tempdir().unwrap();
    let folder = outer.path().join("data");
    std::fs::create_dir_all(folder.join("below/deeper")).unwrap();
    for place in ["out.h5", "data/in.h5", "data/below/in.h5"] {
        std::fs::write(outer.path().join(place), PART).unwrap();
    }
    let open = |name: &str| {
        let beside = beside::Beside::new(&folder.join("main.h5"));
        let found = beside.open(name).unwrap().is_some();
        (found, beside.take_refusals())
    };
    for name in ["in.h5", "./in.h5", "below/in.h5"] {
        assert_eq!(open(name), (true, Vec::new()), "{name}");
    }
    assert_eq!(open("nowhere.h5"), (false, Vec::new()), "the reader says it isn't there");
    let absolute = outer.path().join("out.h5").display().to_string();
    let inside = folder.join("in.h5").display().to_string();
    let long = "a".repeat(5000);
    let mut refused = vec![
        "../out.h5",
        "below/../../out.h5",
        "below/../in.h5",
        "..",
        ".",
        "",
        "below",
        &absolute,
        &inside,
        "http://127.0.0.1/in.h5",
        "file:in.h5",
        "C:in.h5",
        "\\\\host\\in.h5",
        "..\\out.h5",
        "in.h5\0",
        &long,
    ];
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        symlink("../out.h5", folder.join("link.h5")).unwrap();
        symlink("..", folder.join("up")).unwrap();
        symlink(outer.path(), folder.join("below/far")).unwrap();
        refused.extend(["link.h5", "up/out.h5", "below/far/out.h5"]);
        // Opening a pipe would wait for a writer.
        if std::process::Command::new("mkfifo").arg(folder.join("pipe.h5")).status().is_ok_and(|s| s.success()) {
            refused.push("pipe.h5");
        }
    }
    for name in refused {
        let (found, said) = open(name);
        assert!(!found && said.len() == 1 && said[0].contains("isn't read"), "{name}: {found} {said:?}");
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn only_so_many_other_files_are_opened() {
    use rustgis_hdf::netcdf::Files;
    let dir = tempfile::tempdir().unwrap();
    (0..260).for_each(|i| std::fs::write(dir.path().join(format!("{i}.h5")), PART).unwrap());
    let beside = beside::Beside::new(&dir.path().join("main.h5"));
    let opened = (0..260).filter(|i| beside.open(&format!("{i}.h5")).unwrap().is_some()).count();
    assert_eq!(opened, 256);
    assert!(beside.take_refusals().iter().all(|n| n.contains("over 256 other files")));
    // Those open stay so, and a file naming no end of them ends in an error.
    assert!(beside.open("0.h5").unwrap().is_some());
    assert!((0..5000).any(|i| beside.open(&format!("no{i}.h5")).is_err()));
}

/// Values a classic file ends before read as 0: said of a file, refused of a download.
#[test]
fn a_classic_file_cut_short_says_so_and_a_download_is_refused() {
    let cut = &LCC[..LCC.len() - 6];
    assert!(is_cut_short(cut) && !is_cut_short(LCC) && !is_cut_short(AIR));
    let loss = |r: &Raster| r.lost.iter().any(|n| n.loss == Some(LossCode::DroppedValue) && n.contains("ends before"));
    let ((_, whole), (_, short)) = (read_bytes("a.nc", LCC, None, None).unwrap(), read_bytes("a.nc", cut, None, None).unwrap());
    assert!(!loss(&whole), "{:?}", whole.lost);
    assert!(loss(&short), "{:?}", short.lost);
    let mut reader = Reader::default();
    reader.give(0, cut.to_vec(), cut.len() as u64, Some(cut.len() as u64));
    let e = reader.store().err().unwrap().to_string();
    assert!(e.contains("cut short"), "{e}");
}

/// Near ranges are one request, but bytes nobody needs are never most of what is read.
#[test]
fn ranges_are_joined_only_while_little_is_wasted() {
    assert_eq!(requests(vec![(5_000, 6_000), (0, 100), (90, 200), (7, 7)], None, MOST), [(0, 6_000)]);
    assert_eq!(requests(vec![(0, 100), (100_000, 100_100)], None, MOST), [(0, 100), (100_000, 100_100)]);
    assert_eq!(requests(vec![(0, 100), (300, 900)], Some(500), 250), [(0, 250), (250, 500)]);
    // A thousand pieces of 1 KB, 20 KB apart: joined they would be 20 times what is needed.
    let pieces: Vec<(u64, u64)> = (0..1000).map(|i| (i * 21_000, i * 21_000 + 1_000)).collect();
    let read: u64 = requests(pieces.clone(), None, MOST).iter().map(|(a, b)| b - a).sum();
    assert!((1_000_000..=2_000_000).contains(&read), "{read}");
    // 2 KB apart all are one, a third of it not needed.
    let near: Vec<(u64, u64)> = (0..1000).map(|i| (i * 6_000, i * 6_000 + 4_000)).collect();
    assert_eq!(requests(near, None, MOST), [(0, 5_998_000)]);
}

/// An HDF-EOS grid in HDF4, as MODIS tiles are: placed by its structural metadata.
#[test]
fn an_hdf_eos_grid_is_placed_by_its_metadata() {
    let eos: &[u8] = include_bytes!("../../../../hdf/tests/data/eos.hdf");
    assert!(is_upload("tile.hdf", eos));
    let (part, r) = read_bytes("tile.hdf", eos, None, None).unwrap();
    assert!(part.ends_with("NDVI"), "{part}");
    assert_eq!((r.width, r.height), (20, 10));
    let proj = Crs::parse("+proj=sinu +lon_0=0 +R=6371007.181 +units=m +no_defs").unwrap();
    assert_eq!(r.crs, proj, "{}", r.crs.code());
    let file = File::open(&Held(eos)).unwrap();
    let eos = Eos::read(&Held(eos), &file).unwrap().unwrap();
    let grid = &eos.grids[0];
    assert_eq!((r.transform.origin_x, r.transform.origin_y), grid.upper_left);
    assert_eq!(r.transform.origin_x + 20.0 * r.transform.pixel_width, grid.lower_right.0);
    // Its sphere isn't WGS 84's ellipsoid, which is said of any such system.
    assert!(r.lost.iter().all(|n| n.loss.is_none_or(|l| l == LossCode::ApproximatedDatum)), "{:?}", r.lost);
}

/// A scale factor above 1 is one to divide by in MODIS and VIIRS land products alone.
#[test]
fn a_land_products_scale_factor_divides_and_another_files_multiplies() {
    let scaled = |grid: &str, scale: f64| {
        let bytes: &[u8] = include_bytes!("../../../../hdf/tests/data/eos.hdf");
        let (src, mut file) = (Held(bytes), File::open(&Held(bytes)).unwrap());
        let mut eos = Eos::read(&src, &file).unwrap().unwrap();
        eos.grids[0].name = grid.to_string();
        let i = file.variables.iter().position(|v| v.name == "NDVI").unwrap();
        file.variables[i].path = format!("{grid}/Data Fields/NDVI");
        let one = Attribute { name: "scale_factor".into(), datatype: Type::Double, values: Values::Double(vec![scale]) };
        file.variables[i].attributes.push(one);
        let mut store = store_of(&file);
        place_grids(&mut store, &file, &eos);
        let path = file.variables[i].path.clone();
        let notes = zarr::losses_of(&store, &[format!("{path}/0.0")]);
        (store.array(&path).unwrap().attrs["scale_factor"].as_f64().unwrap(), notes)
    };
    for grid in ["MODIS_Grid_16DAY_250m_500m_VI", "VIIRS_Grid_16Day_VI_500m"] {
        let (scale, notes) = scaled(grid, 10_000.0);
        assert_eq!(scale, 0.0001);
        assert!(notes.len() == 1 && notes[0].loss.is_none() && notes[0].contains("divided by the scale factor"), "{notes:?}");
        // One below 1 multiplies, as MOD11's 0.02 kelvins do.
        assert!(matches!(scaled(grid, 0.02), (s, n) if s == 0.02 && n.is_empty()));
    }
    assert!(matches!(scaled("Sea_Ice", 10_000.0), (s, n) if s == 10_000.0 && n.is_empty()));
    assert!(is_land_product("Grid", Some("MYD13A2")) && !is_land_product("Grid", Some("AE_SI12")) && !is_land_product("Grid", None));
}

#[test]
fn addresses_read_by_range_are_known_by_their_file_name() {
    for url in ["https://x.org/a.nc", "HTTP://x.org/b.H5?sig=a.tif", "https://x.org/MOD13A1.hdf#top"] {
        assert!(is_address(url), "{url}");
    }
    // A `.grd` can be another format's, which only its contents tell; a file on disk is no address.
    for url in ["https://x.org/a.grd", "/data/a.nc", "https://x.org/a.tif?name=b.nc", "https://x.org/store.zarr"] {
        assert!(!is_address(url), "{url}");
    }
}
