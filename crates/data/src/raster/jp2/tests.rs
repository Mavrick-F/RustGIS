//! The files `testdata/jp2/*.j2k` are made for these tests with `opj_compress` from the formulas
//! named here; the boxes around them are written here. What a read loses is tested here both ways,
//! lossy and clean, as the other raster readers' losses are in their own tests:
//! `reading_loss_table.rs` compares feature layers.

use super::*;
use crate::raster;

/// 200 × 140 pixels of 16 bits, `1000 + 3 x + 7 y`, tiles of 64, two halvings.
const GREY: &[u8] = include_bytes!("../../../testdata/jp2/g16.j2k");
/// 40 × 30 pixels of red `6 x`, green `8 y`, blue `3 (x + y)`, one halving.
const COLOUR: &[u8] = include_bytes!("../../../testdata/jp2/c8.j2k");
/// 12 × 10 pixels, `(x / 4 + y / 5) % 5`.
const INDEX: &[u8] = include_bytes!("../../../testdata/jp2/i8.j2k");

fn grey(x: u32, y: u32) -> f32 {
    (1000 + 3 * x + 7 * y) as f32
}

fn a_box(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut out = (body.len() as u32 + 8).to_be_bytes().to_vec();
    out.extend_from_slice(kind);
    out.extend_from_slice(body);
    out
}

/// A JP2 file around `code`: `size`, components and their bits, a colourspace, more boxes for its
/// header and more before the codestream.
fn jp2(code: &[u8], (w, h): (u32, u32), (n, bits): (u16, u8), colour: u32, header: &[Vec<u8>], more: &[Vec<u8>]) -> Vec<u8> {
    let mut ihdr = [h.to_be_bytes(), w.to_be_bytes()].concat();
    ihdr.extend_from_slice(&n.to_be_bytes());
    ihdr.extend_from_slice(&[bits - 1, 7, 0, 0]);
    let mut colr = vec![1, 0, 0];
    colr.extend_from_slice(&colour.to_be_bytes());
    let mut head = a_box(b"ihdr", &ihdr);
    head.extend(a_box(b"colr", &colr));
    header.iter().for_each(|b| head.extend_from_slice(b));
    let mut out = a_box(b"jP  ", &[0x0d, 0x0a, 0x87, 0x0a]);
    out.extend(a_box(b"ftyp", b"jp2 \0\0\0\0jp2 "));
    out.extend(a_box(b"jp2h", &head));
    more.iter().for_each(|b| out.extend_from_slice(b));
    out.extend(a_box(b"jp2c", code));
    out
}

/// A GeoJP2 box: a GeoTIFF of one pixel placed by `transform` in `crs`.
fn geojp2(crs: Crs, transform: GeoTransform) -> Vec<u8> {
    let one = Raster::new("one", 1, 1, vec![vec![0.0]], transform, crs, None, ColorHint::Gray, "UInt8").unwrap();
    let mut body = vec![0xb1, 0x4b, 0xf8, 0xbd, 0x08, 0x3d, 0x4b, 0x43, 0xa5, 0xae, 0x8c, 0xd7, 0xd5, 0xa6, 0xce, 0x03];
    body.extend(geotiff::write_all(&one).unwrap());
    a_box(b"uuid", &body)
}

const AT: GeoTransform = GeoTransform { origin_x: 600_000.0, origin_y: 5_000_000.0, pixel_width: 10.0, pixel_height: -10.0 };

fn placed_grey() -> Vec<u8> {
    jp2(GREY, (200, 140), (1, 16), 17, &[], &[geojp2(Crs::Epsg(32632), AT)])
}

struct Dir(std::path::PathBuf);
impl Dir {
    fn new(name: &str) -> Dir {
        let dir = std::env::temp_dir().join(format!("rustgis-jp2-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        Dir(dir)
    }
    fn file(&self, name: &str, bytes: &[u8]) -> std::path::PathBuf {
        let path = self.0.join(name);
        std::fs::write(&path, bytes).unwrap();
        path
    }
}
impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn a_placed_file_reads_whole_with_its_values_and_place() {
    let dir = Dir::new("whole");
    let r = raster::read_path(&dir.file("a.jp2", &placed_grey())).unwrap();
    assert_eq!((r.width, r.height, r.crs, r.data_type.as_str()), (200, 140, Crs::Epsg(32632), "UInt16"));
    assert_eq!(r.transform, AT);
    assert!(r.lost.is_empty() && r.overview.is_none(), "{:?}", r.lost);
    let band = r.bands.first().unwrap();
    for (i, v) in band.data.iter().enumerate() {
        let (x, y) = (i as u32 % 200, i as u32 / 200);
        assert_eq!(*v, grey(x, y), "{x}, {y}");
    }
    // The same from its bytes (an upload).
    let b = raster::read_bytes("a.jp2", &placed_grey()).unwrap();
    assert_eq!((&b.bands[0].data, b.transform, b.crs), (&r.bands[0].data, r.transform, r.crs));
}

/// Past what fits, the finest level that does, with pixels exactly twice the size, and an error with
/// a way out when none does.
#[test]
fn a_large_file_reads_at_a_level_that_fits() {
    let file = placed_grey();
    let whole = |max| read(&Held(&file), "a", max, None, Asked::default());
    let r = whole(200 * 140 - 1).unwrap().unwrap().raster;
    assert_eq!((r.width, r.height, r.overview, r.step), (100, 70, Some((200, 140)), 2));
    assert_eq!((r.transform.pixel_width, r.transform.pixel_height, r.transform.origin_x), (20.0, -20.0, 600_000.0));
    // The halved ramp is the ramp.
    let at = r.bands[0].data[35 * 100 + 50];
    assert!((at - grey(100, 70)).abs() < 8.0, "{at}");
    let e = whole(10).err().unwrap().to_string();
    assert!(e.contains("too many to hold") && e.contains("50 × 35"), "{e}");
}

#[test]
fn a_part_reads_as_the_whole_does_there() {
    let file = placed_grey();
    let part = Part::new(70.0 / 200.0, 10.0 / 140.0, 131.0 / 200.0, 90.0 / 140.0).unwrap();
    let p = read(&Held(&file), "a", 1 << 20, Some(part), Asked::default()).unwrap().unwrap();
    let (w, h) = (p.raster.width, p.raster.height);
    assert!(w >= 61 && h >= 80 && w < 200, "{w} {h}");
    let (x0, y0) = p.at;
    assert_eq!(p.raster.transform.origin_x, 600_000.0 + 10.0 * f64::from(x0));
    assert_eq!((p.grid.0, p.grid.1, p.grid.2), (AT, 200, 140));
    for y in 0..h {
        for x in 0..w {
            assert_eq!(p.raster.bands[0].data[(y * w + x) as usize], grey(x0 + x, y0 + y));
        }
    }
    // One without coordinates isn't read by part.
    assert!(read(&Held(GREY), "a", 1 << 20, Some(part), Asked::default()).unwrap().is_none());
}

/// Read in place from only the bytes asked for: every block of every level is that level's pixels.
#[test]
fn blocks_read_from_ranges_alone() {
    use super::super::cog::{self, Needs};
    let file = placed_grey();
    // The header, from few bytes at a time.
    let mut have = Sparse::default().with(0, file[..64].to_vec());
    let layout = loop {
        match cog::layout(&have).unwrap() {
            Parse::Done(l) => break l,
            Parse::Need(a, b) => have = have.with(a, file[a as usize..(b as usize).min(file.len())].to_vec()),
            Parse::NotTiled(why) => panic!("{why}"),
        }
    };
    assert_eq!((layout.levels.len(), layout.crs, layout.transform), (3, Crs::Epsg(32632), AT));
    for (level, l) in layout.levels.iter().enumerate() {
        let max = (l.width * l.height) as usize;
        let whole = read(&Held(&file), "a", max, None, Asked::default()).unwrap().unwrap().raster;
        for index in 0..l.tiles() {
            let mut have = have.clone();
            for round in 0.. {
                let Needs::Ranges(ranges) = layout.needs(&have, level, index).unwrap() else { break };
                assert!(round < 50, "it never ends");
                for (a, b) in ranges {
                    have = have.with(a, file[a as usize..b as usize].to_vec());
                }
            }
            let bands = cog::decode_tile(&have, &layout, level, index, Vec::new()).unwrap();
            for (i, v) in bands[0].iter().enumerate() {
                let (x, y) = (
                    i as u32 % l.tile_width + index % l.across() * l.tile_width,
                    i as u32 / l.tile_width + index / l.across() * l.tile_height,
                );
                if x < l.width && y < l.height {
                    assert_eq!(*v, whole.bands[0].data[(y * l.width + x) as usize], "level {level}, {x}, {y}");
                } else {
                    assert!(v.is_nan());
                }
            }
        }
    }
}

#[test]
fn colours_are_told_from_the_boxes() {
    let dir = Dir::new("colour");
    let open = |name: &str, bytes: &[u8]| raster::read_path(&dir.file(name, bytes)).unwrap();
    // sRGB, and a bare codestream of three bands.
    for (name, bytes) in [("rgb.jp2", jp2(COLOUR, (40, 30), (3, 8), 16, &[], &[])), ("rgb.j2k", COLOUR.to_vec())] {
        let r = open(name, &bytes);
        assert_eq!(r.color, ColorHint::Rgb { alpha: false });
        let i = 5 * 40 + 7;
        assert_eq!([r.bands[0].data[i], r.bands[1].data[i], r.bands[2].data[i]], [42.0, 40.0, 36.0], "{name}");
        // No coordinates: a picture to place.
        assert!(!r.georeferenced);
    }
    // sYCC turned into RGB: Y 42, Cb 40, Cr 36.
    let r = open("ycc.jp2", &jp2(COLOUR, (40, 30), (3, 8), 18, &[], &[]));
    let i = 5 * 40 + 7;
    assert_eq!([r.bands[0].data[i], r.bands[1].data[i], r.bands[2].data[i]], [0.0, 138.0, 0.0]);
    // Channel definitions: the first is blue, the last red.
    let cdef = a_box(b"cdef", &[0, 3, 0, 0, 0, 0, 0, 3, 0, 1, 0, 0, 0, 2, 0, 2, 0, 0, 0, 1]);
    let r = open("bgr.jp2", &jp2(COLOUR, (40, 30), (3, 8), 16, &[cdef], &[]));
    assert_eq!([r.bands[0].data[i], r.bands[2].data[i]], [36.0, 42.0]);
    // Two greys and an opacity.
    let cdef = a_box(b"cdef", &[0, 3, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 1, 0, 2, 0xff, 0xff, 0xff, 0xff]);
    let r = open("la.jp2", &jp2(COLOUR, (40, 30), (3, 8), 17, &[cdef], &[]));
    assert_eq!([r.bands[0].data[i], r.bands[1].data[i]], [40.0, 42.0]);
}

#[test]
fn a_palette_is_kept_as_a_colour_table() {
    let dir = Dir::new("palette");
    let entries: [[u8; 3]; 5] = [[1, 2, 3], [40, 50, 60], [7, 8, 9], [100, 110, 120], [200, 0, 0]];
    let pclr = |bits: u8| {
        let mut b = vec![0, 5, 3, bits - 1, bits - 1, bits - 1];
        for e in entries {
            e.iter().for_each(|v| if bits > 8 { b.extend([0, *v]) } else { b.push(*v) });
        }
        a_box(b"pclr", &b)
    };
    let cmap = a_box(b"cmap", &[0, 0, 1, 0, 0, 0, 1, 1, 0, 0, 1, 2]);
    let at = |x: usize, y: usize| (x / 4 + y / 5) % 5;
    let r = raster::read_path(&dir.file("p.jp2", &jp2(INDEX, (12, 10), (1, 8), 16, &[pclr(8), cmap.clone()], &[]))).unwrap();
    assert_eq!(r.color, ColorHint::Palette(entries.iter().map(|e| [e[0], e[1], e[2], 255]).collect()));
    assert_eq!(r.bands[0].data[7 * 12 + 9], at(9, 7) as f32);
    // Colours of more bits are looked up.
    let r = raster::read_path(&dir.file("q.jp2", &jp2(INDEX, (12, 10), (1, 8), 16, &[pclr(16), cmap], &[]))).unwrap();
    assert_eq!((r.bands.len(), r.data_type.as_str()), (3, "UInt16"));
    assert_eq!(r.bands[1].data[7 * 12 + 9], f32::from(entries[at(9, 7)][1]));
}

/// A file cut short is read as far as it goes, and says so with its code; a clean one says nothing.
#[test]
fn a_cut_file_says_what_it_lost() {
    let cut = &GREY[..GREY.len() * 2 / 3];
    match raster::read_bytes("a.j2k", cut) {
        Ok(r) => assert!(r.lost.iter().any(|n| n.loss == Some(LossCode::DroppedValue)), "{:?}", r.lost),
        Err(e) => assert!(e.to_string().contains("JPEG 2000"), "{e}"),
    }
    assert!(raster::read_bytes("a.j2k", GREY).unwrap().lost.iter().all(|n| n.loss.is_none()));
    let e = raster::read_bytes("a.jp2", b"<VRTDataset/>").unwrap_err().to_string();
    assert!(e.contains("not a JPEG 2000 file"), "{e}");
}

/// A world file beside a picture without coordinates places it, as for a PNG.
#[test]
fn a_world_file_places_it() {
    let dir = Dir::new("world");
    let path = dir.file("a.jp2", &jp2(COLOUR, (40, 30), (3, 8), 16, &[], &[]));
    let prj = r#"GEOGCS["GCS_WGS_1984",DATUM["D_WGS_1984",SPHEROID["WGS_1984",6378137.0,298.257223563]],PRIMEM["Greenwich",0.0],UNIT["Degree",0.0174532925199433]]"#;
    dir.file("a.prj", prj.as_bytes());
    dir.file("a.j2w", b"0.5\n0\n0\n-0.5\n10.25\n49.75\n");
    let r = raster::read_path(&path).unwrap();
    assert!(r.georeferenced, "{:?}", r.lost);
    assert_eq!((r.transform.origin_x, r.transform.origin_y, r.transform.pixel_width), (10.0, 50.0, 0.5));
}

/// Read in place, a block of a damaged file is an error or the whole file's pixels, never others.
#[test]
fn a_block_of_a_damaged_file_isnt_drawn_as_if_whole() {
    use super::super::cog;
    let whole = placed_grey();
    let decode = |bytes: &[u8]| {
        let have = Sparse::default().with(0, bytes.to_vec()).with_len(bytes.len() as u64);
        let Ok(Parse::Done(layout)) = cog::layout(&have) else { panic!("its header is whole") };
        (0..layout.levels[0].tiles())
            .map(|i| cog::decode_tile(&have, &layout, 0, i, Vec::new()).map(|b| b[0].iter().map(|v| v.to_bits()).collect::<Vec<_>>()))
            .collect::<Vec<_>>()
    };
    let good = decode(&whole);
    assert!(good.iter().all(|b| b.is_ok()));
    let cut = decode(&whole[..whole.len() - GREY.len() / 3]);
    assert!(cut.iter().any(|b| b.is_err()), "part of it is missing");
    for (a, b) in good.iter().zip(&cut) {
        if let (Ok(a), Ok(b)) = (a, b) {
            assert_eq!(a, b);
        }
    }
}
