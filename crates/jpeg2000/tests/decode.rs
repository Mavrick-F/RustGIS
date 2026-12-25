//! Decodes the small files in `tests/files` (made by `make.py` there) whole, by window, from byte
//! ranges, on several threads, and after damage.

use std::borrow::Cow;
use std::cell::RefCell;
use std::ops::Range;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use rustgis_jpeg2000::{Control, Decoded, Error, Image, Request, Source};

fn files() -> Vec<(String, Vec<u8>)> {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/files");
    let mut out: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "j2k"))
        .map(|p| (p.file_name().unwrap().to_str().unwrap().to_string(), std::fs::read(&p).unwrap()))
        .collect();
    out.sort();
    assert!(out.len() > 25);
    out
}

fn file(name: &str) -> Vec<u8> {
    files().into_iter().find(|(n, _)| n == name).unwrap().1
}

fn whole(image: &Image, reduce: u8) -> Request {
    Request { width: image.width(), height: image.height(), reduce, ..Request::default() }
}

fn hash(d: &Decoded) -> u64 {
    let bytes = d.planes.iter().flat_map(|p| &p.data).flat_map(|v| v.to_le_bytes());
    bytes.fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3))
}

/// A small generator, so failures repeat.
struct Random(u64);

impl Random {
    fn below(&mut self, n: u32) -> u32 {
        self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        ((self.0 >> 33) % u64::from(n.max(1))) as u32
    }

    fn window(&mut self, image: &Image, reduce: u8) -> Request {
        let (x, y) = (self.below(image.width()), self.below(image.height()));
        let (width, height) = (1 + self.below(image.width() - x), 1 + self.below(image.height() - y));
        Request { x, y, width, height, reduce, ..Request::default() }
    }
}

/// The window cut out of the whole image at the same resolution.
fn crop(image: &Image, full: &Decoded, r: &Request) -> Vec<Vec<i32>> {
    let (x0, y0) = image.origin();
    let place = |v: u32, d: u32| v.div_ceil(d).div_ceil(1 << r.reduce) as usize;
    full.planes
        .iter()
        .zip(image.components())
        .map(|(p, c)| {
            let (left, top) = (place(x0, c.dx), place(y0, c.dy));
            let (x, x1) = (place(x0 + r.x, c.dx) - left, place(x0 + r.x + r.width, c.dx) - left);
            let (y, y1) = (place(y0 + r.y, c.dy) - top, place(y0 + r.y + r.height, c.dy) - top);
            (y..y1).flat_map(|y| p.data[y * p.width as usize + x..y * p.width as usize + x1].iter().copied()).collect()
        })
        .collect()
}

#[test]
fn whole_images_match_openjpeg() {
    let checked = whole_images_match("expected.txt");
    assert!(checked > 90, "{checked}");
}

/// A region of interest's planes count for where bypassed passes start (D.6: after the block's
/// tenth pass; Annex H adds planes, and changes nothing there). OpenJPEG 2.5.0 doesn't read these
/// files back, so they are checked against the lossless pictures.
#[test]
fn a_region_of_interest_with_bypass_is_lossless() {
    assert_eq!(whole_images_match("original.txt"), 3);
}

fn whole_images_match(list: &str) -> usize {
    let files = files();
    let expected = std::fs::read_to_string(format!("{}/tests/files/{list}", env!("CARGO_MANIFEST_DIR"))).unwrap();
    let mut checked = 0;
    for line in expected.lines() {
        let mut f = line.split(' ');
        let (name, reduce, want) = (f.next().unwrap(), f.next().unwrap().parse().unwrap(), f.next().unwrap());
        let data = &files.iter().find(|(n, _)| n == name).unwrap_or_else(|| panic!("{name}")).1;
        let image = Image::open(data).unwrap();
        let got = image.decode(data, &whole(&image, reduce), &Control::default()).unwrap();
        assert_eq!(format!("{:016x}", hash(&got)), want, "{name} /{reduce}");
        let listed = !name.contains("wrong_list");
        assert_eq!(got.notes.is_empty() && image.notes().is_empty(), listed, "{name}: {:?} {:?}", image.notes(), got.notes);
        checked += 1;
    }
    checked
}

/// Its shift puts samples past what OpenJPEG decodes, so this is checked against the picture.
#[test]
fn a_region_of_interest_past_31_bits_is_lossless() {
    let data = file("roi_wide.j2k");
    let image = Image::open(&data).unwrap();
    let got = image.decode(&data, &whole(&image, 0), &Control::default()).unwrap();
    assert!(got.notes.is_empty(), "{:?}", got.notes);
    let mut seed: i64 = 1;
    for (i, &v) in got.planes[0].data.iter().enumerate() {
        let (x, y) = ((i % 40) as f64, (i / 40) as f64);
        seed = (seed * 1_103_515_245 + 12345) & 0x7FFF_FFFF;
        let edge = if (x * 2.0 + y) % 53.0 < 20.0 { 0.15 } else { 0.0 };
        let p = 0.5 + 0.3 * (x / 9.0).sin() * (y / 7.0).cos() + edge;
        let p = (p * 65535.0) as i64 + (seed >> 16) % 2048;
        // One unit for the sines of another library.
        assert!((i64::from(v) - p.clamp(0, 65535)).abs() <= 1, "{i}: {v} {p}");
    }
}

#[test]
fn windows_equal_crops() {
    let mut random = Random(7);
    for (name, data) in files() {
        let image = Image::open(&data).unwrap();
        for reduce in 0..=image.levels() {
            let full = image.decode(&data, &whole(&image, reduce), &Control::default()).unwrap();
            for _ in 0..12 {
                let r = random.window(&image, reduce);
                let part = image.decode(&data, &r, &Control::default()).unwrap();
                let part: Vec<Vec<i32>> = part.planes.into_iter().map(|p| p.data).collect();
                assert!(part == crop(&image, &full, &r), "{name} {r:?}");
            }
        }
    }
}

/// Where a wrong list points there need not even be a marker. Each tile is read first once, since
/// the list is dropped for good when it is found wrong.
#[test]
fn a_wrong_list_of_tile_parts_never_costs_samples() {
    let data = file("tlm_parts.wrong_list.j2k");
    let image = Image::open(&data).unwrap();
    let full = image.decode(&data, &whole(&image, 0), &Control::default()).unwrap();
    for (x, y) in [(0, 0), (60, 0), (0, 52), (60, 52)] {
        let r = Request { x, y, width: 20, height: 5, ..Request::default() };
        let image = Image::open(&data).unwrap();
        let part = image.decode(&data, &r, &Control::default()).unwrap();
        assert!(part.planes[0].data == crop(&image, &full, &r)[0], "{r:?}: {:?}", part.notes);
        assert!(part.notes.len() == 1 && part.notes[0].contains("list of tile-parts"), "{:?}", part.notes);
    }
}

#[test]
fn threads_change_nothing() {
    for (name, data) in files() {
        let image = Image::open(&data).unwrap();
        let one = image.decode(&data, &whole(&image, 0), &Control::default()).unwrap();
        for threads in [2, 5] {
            let many = image.decode(&data, &whole(&image, 0), &Control { threads, cancel: None }).unwrap();
            assert!(one == many, "{name}");
        }
    }
}

#[test]
fn components_and_layers_can_be_chosen() {
    let data = file("rlcp_97_rgb_layers.j2k");
    let image = Image::open(&data).unwrap();
    let all = image.decode(&data, &whole(&image, 0), &Control::default()).unwrap();
    let some = Request { components: Some(vec![2, 0]), ..whole(&image, 0) };
    let some = image.decode(&data, &some, &Control::default()).unwrap();
    assert!(some.planes == [all.planes[2].clone(), all.planes[0].clone()]);

    assert_eq!(image.layers(), 3);
    let error = |layers| {
        let r = Request { layers: Some(layers), ..whole(&image, 0) };
        let d = image.decode(&data, &r, &Control::default()).unwrap();
        d.planes.iter().zip(&all.planes).flat_map(|(a, b)| a.data.iter().zip(&b.data)).map(|(a, b)| u64::from(a.abs_diff(*b))).sum()
    };
    let errors: [u64; 3] = [error(1), error(2), error(3)];
    assert!(errors[0] > errors[1] && errors[1] > 0 && errors[2] == 0, "{errors:?}");
}

#[test]
fn a_cancelled_decode_stops() {
    let data = file("packed.j2k");
    let image = Image::open(&data).unwrap();
    let cancel = AtomicBool::new(true);
    let got = image.decode(&data, &whole(&image, 0), &Control { threads: 2, cancel: Some(&cancel) });
    assert!(matches!(got, Err(Error::Cancelled)), "{got:?}");
}

/// Holds only what was fetched, and keeps what was read from it.
struct Remote<'a> {
    file: &'a [u8],
    held: Vec<bool>,
    read: Mutex<Vec<Range<u64>>>,
}

impl<'a> Remote<'a> {
    fn new(file: &'a [u8]) -> Self {
        Self { file, held: vec![false; file.len()], read: Mutex::default() }
    }

    /// Whether any of it is new.
    fn fetch(&mut self, r: &Range<u64>) -> bool {
        let end = (r.end as usize).min(self.file.len());
        let part = &mut self.held[(r.start as usize).min(end)..end];
        let new = part.iter().any(|h| !h);
        part.fill(true);
        new
    }

    fn open(&mut self) -> Image {
        for _ in 0..1000 {
            match Image::open(self) {
                Err(Error::Missing { at, len }) => assert!(self.fetch(&(at..at + len)), "asks twice for {at}"),
                other => return other.unwrap(),
            }
        }
        panic!("never opens");
    }
}

impl Source for Remote<'_> {
    fn len(&self) -> Option<u64> {
        Some(self.file.len() as u64)
    }

    fn read(&self, at: u64, len: usize) -> Result<Cow<'_, [u8]>, Error> {
        let bytes = self.file.get(at as usize..at as usize + len).ok_or(Error::Truncated { at })?;
        match self.held[at as usize..at as usize + len].iter().position(|h| !h) {
            Some(i) => Err(Error::Missing { at: at + i as u64, len: (len - i) as u64 }),
            None => {
                self.read.lock().unwrap().push(at..at + len as u64);
                Ok(Cow::Borrowed(bytes))
            }
        }
    }
}

#[test]
fn ranges_named_are_enough() {
    let mut random = Random(11);
    for (name, data) in files() {
        let local = Image::open(&data).unwrap();
        for reduce in 0..=local.levels() {
            let r = random.window(&local, reduce);
            let want = local.decode(&data, &r, &Control::default()).unwrap();

            // Everything at once, until complete.
            let mut remote = Remote::new(&data);
            let image = remote.open();
            let complete = (0..200).any(|_| {
                let need = image.probe(&remote, &r).unwrap();
                need.ranges.iter().for_each(|r| {
                    remote.fetch(r);
                });
                need.complete
            });
            assert!(complete, "{name}");
            let got = image.decode(&remote, &r, &Control::default()).unwrap();
            assert!(got.planes == want.planes, "{name} {r:?}");

            // One range at a time.
            let mut remote = Remote::new(&data);
            let image = remote.open();
            let plan = loop {
                match image.plan(&remote, &r) {
                    Err(Error::Missing { at, len }) => assert!(remote.fetch(&(at..at + len)), "{name}: asks twice for {at}"),
                    other => break other.unwrap(),
                }
            };
            assert!(plan.windows(2).all(|w| w[0].end < w[1].start), "{name}: {plan:?}");
            plan.iter().for_each(|r| {
                remote.fetch(r);
            });
            assert!(image.decode(&remote, &r, &Control::default()).unwrap().planes == want.planes, "{name} {r:?}");

            // By decoding alone.
            let mut remote = Remote::new(&data);
            let image = remote.open();
            let got = loop {
                match image.decode(&remote, &r, &Control::default()) {
                    Err(Error::Missing { at, len }) => assert!(remote.fetch(&(at..at + len)), "{name}: asks twice for {at}"),
                    other => break other.unwrap(),
                }
            };
            assert!(got.planes == want.planes, "{name} {r:?}");
        }
    }
}

/// Many tiles with bodies of noise, laid out so that a remote file's tiles have to be searched:
/// tile-parts of one empty packet each, followed by bytes no packet uses. Decoys look like the
/// start of a tile-part, but aren't one.
fn many_tiles(across: u32, body: usize, decoys: bool) -> Vec<u8> {
    let mut random = Random(3);
    let mut out = vec![0xFF, 0x4F, 0xFF, 0x51, 0, 41, 0, 0];
    for v in [across * 16, across * 16, 0, 0, 16, 16, 0, 0] {
        out.extend(v.to_be_bytes());
    }
    out.extend([0, 1, 7, 1, 1]);
    out.extend([0xFF, 0x52, 0, 12, 0, 0, 0, 1, 0, 0, 4, 4, 0, 1]);
    out.extend([0xFF, 0x5C, 0, 4, 0x40, 0x40]);
    for tile in 0..across * across {
        let size = body / 2 + random.below(body as u32) as usize;
        out.extend([0xFF, 0x90, 0, 10]);
        out.extend((tile as u16).to_be_bytes());
        out.extend((14 + size as u32).to_be_bytes());
        out.extend([0, 1, 0xFF, 0x93, 0]);
        let end = out.len() + size - 1;
        while out.len() < end {
            match random.below(100_000) {
                0 if decoys => out.extend([0xFF, 0x90, 0, 10, 0, 1, 0, 0, 0, 50, 0, 1, 0xFF, 0x93]),
                _ => out.push(random.below(256) as u8),
            }
        }
        out.truncate(end);
    }
    out.extend([0xFF, 0xD9]);
    out
}

fn fetch_all(remote: &mut Remote<'_>, image: &Image, r: &Request) -> usize {
    for trips in 1..2000 {
        let need = image.probe(&*remote, r).unwrap();
        need.ranges.iter().for_each(|r| {
            remote.fetch(r);
        });
        if need.complete {
            return trips;
        }
    }
    panic!("never complete");
}

#[test]
fn a_remote_index_is_found_in_few_trips_saved_and_restored() {
    let data = many_tiles(12, 60_000, false);
    let mut remote = Remote::new(&data);
    let image = remote.open();
    assert_eq!(image.save_index(), None);
    let trips = fetch_all(&mut remote, &image, &whole(&image, 0));
    assert!(trips < 50, "{trips} trips for 144 tiles");
    let saved = image.save_index().unwrap();
    // The same tiles as following them one by one.
    let local = Image::open(&data).unwrap();
    local.probe(&data, &whole(&local, 0)).unwrap();
    assert_eq!(local.save_index().unwrap(), saved);

    let mut remote = Remote::new(&data);
    let image = remote.open();
    image.restore_index(&saved).unwrap();
    assert!(fetch_all(&mut remote, &image, &whole(&image, 0)) <= 3);
    assert!(image.decode(&remote, &whole(&image, 0), &Control::default()).unwrap().notes.is_empty());

    // Another file's, and a damaged one.
    let other = many_tiles(12, 50_000, false);
    assert!(Image::open(&other).unwrap().restore_index(&saved).is_err());
    for n in 0..saved.len() {
        assert!(image.restore_index(&saved[..n]).is_err());
    }
}

#[test]
fn false_starts_do_not_mislead_the_search() {
    let data = many_tiles(12, 60_000, true);
    let decoys = data.windows(6).filter(|w| *w == [0xFF, 0x90, 0, 10, 0, 1]).count() - 1;
    assert!(decoys > 20, "{decoys}");
    let local = Image::open(&data).unwrap();
    local.probe(&data, &whole(&local, 0)).unwrap();
    let mut remote = Remote::new(&data);
    let image = remote.open();
    fetch_all(&mut remote, &image, &whole(&image, 0));
    assert_eq!(image.save_index().unwrap(), local.save_index().unwrap());
}

/// A few windows and resolutions of whatever opens; says how long it took.
fn exercise(data: &dyn Source) -> Duration {
    let start = Instant::now();
    if let Ok(image) = Image::open(data) {
        for reduce in [0, 1] {
            for (x, y) in [(0, 0), (image.width() / 2, image.height() / 3)] {
                let r = Request { x, y, width: 70, height: 60, reduce, ..Request::default() };
                let _ = image.probe(data, &r);
                let _ = image.plan(data, &r);
                let _ = image.decode(data, &r, &Control::default());
            }
        }
        let _ = image.save_index();
    }
    start.elapsed()
}

#[test]
fn damage_never_panics_or_hangs() {
    let mut random = Random(5);
    let slowest = RefCell::new((Duration::ZERO, String::new()));
    let check = |data: &Vec<u8>, what: &dyn Fn() -> String| {
        let t = exercise(data);
        if t > slowest.borrow().0 {
            *slowest.borrow_mut() = (t, what());
        }
    };
    for (name, data) in files() {
        let header = data.windows(2).position(|w| w == [0xFF, 0x93]).unwrap();
        for _ in 0..12 {
            let n = random.below(data.len() as u32) as usize;
            check(&data[..n].to_vec(), &|| format!("{name} cut at {n}"));
        }
        for i in 0..90 {
            // Two thirds in the headers, where they do most.
            let within = if i % 3 == 0 { data.len() } else { header };
            let mut bad = data.clone();
            let mut done = Vec::new();
            for _ in 0..1 + random.below(3) {
                let at = random.below(within as u32) as usize;
                bad[at] = random.below(256) as u8;
                done.push((at, bad[at]));
            }
            check(&bad, &|| format!("{name} with {done:?}"));
        }
    }
    let (time, what) = slowest.into_inner();
    assert!(time < Duration::from_secs(20), "{time:?}: {what}");
}

/// Truncated files decode with a note, and the more of a file there is the closer it gets.
#[test]
fn truncated_files_decode_with_a_note() {
    let data = file("lrcp_53_tiles_precincts.j2k");
    let image = Image::open(&data).unwrap();
    let full = image.decode(&data, &whole(&image, 0), &Control::default()).unwrap();
    let cut = data[..data.len() * 2 / 3].to_vec();
    let image = Image::open(&cut).unwrap();
    let got = image.decode(&cut, &whole(&image, 0), &Control::default()).unwrap();
    assert!(!got.notes.is_empty());
    let same =
        |rows: Range<usize>| got.planes[0].data[rows.start * 96..rows.end * 96] == full.planes[0].data[rows.start * 96..rows.end * 96];
    assert!(same(0..33), "the first row of tiles is whole");
    assert!(!same(33..75));
}

/// A tile whose own header can't be read is left at 0, and that is said.
#[test]
fn a_damaged_tile_header_is_noted() {
    let mut data = file("lrcp_53_tiles_precincts.j2k");
    let sot = data.windows(4).position(|w| w == [0xFF, 0x90, 0, 10]).unwrap();
    // The marker after the tile-part's first: no longer one.
    data[sot + 12] = 0;
    let image = Image::open(&data).unwrap();
    let r = Request { width: 20, height: 20, ..Request::default() };
    let got = image.decode(&data, &r, &Control::default()).unwrap();
    assert!(got.planes[0].data.iter().all(|&v| v == 0));
    assert!(got.notes.iter().any(|n| n.contains("tile 0") && n.contains("left at 0")), "{:?}", got.notes);
}

/// Dimensions a header can declare that nothing could hold.
#[test]
fn huge_declared_sizes_are_refused_or_read_by_window() {
    let data = file("no_levels.j2k");
    let siz = data.windows(2).position(|w| w == [0xFF, 0x51]).unwrap();
    let mut huge = data.clone();
    huge[siz + 6..siz + 14].copy_from_slice(&[0x7F, 0xFF, 0xFF, 0xFF, 0x7F, 0xFF, 0xFF, 0xFF]);
    huge.copy_within(siz + 6..siz + 14, siz + 22);
    let image = Image::open(&huge).unwrap();
    let all = image.decode(&huge, &whole(&image, 0), &Control::default());
    assert!(matches!(all, Err(Error::TooLarge(_))), "{all:?}");
    let r = Request { x: 2_000_000_000, y: 5, width: 9, height: 9, ..Request::default() };
    if let Ok(d) = image.decode(&huge, &r, &Control::default()) {
        assert!(!d.notes.is_empty());
    }
}

fn boxed(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
    [&(body.len() as u32 + 8).to_be_bytes()[..], kind, body].concat()
}

/// A JP2 file around a codestream: its boxes are read, and what is missing from them is said.
#[test]
fn jp2_boxes_are_read_and_checked() {
    let code = file("no_levels.j2k");
    let signature = boxed(b"jP  ", &[0x0D, 0x0A, 0x87, 0x0A]);
    let kind = boxed(b"ftyp", b"jp2 \0\0\0\0jp2 ");
    let ihdr = boxed(b"ihdr", &[0, 0, 0, 30, 0, 0, 0, 40, 0, 1, 7, 7, 0, 0]);
    let colr = boxed(b"colr", &[1, 0, 0, 0, 0, 0, 17]);
    let geo: &[u8] = &[0xB1, 0x4B, 0xF8, 0xBD, 0x08, 0x3D, 0x4B, 0x43, 0xA5, 0xAE, 0x8C, 0xD7, 0xD5, 0xA6, 0xCE, 0x03];
    let uuid = boxed(b"uuid", &[geo, b"II*\0tiff"].concat());
    let gml = boxed(
        b"asoc",
        &[boxed(b"lbl ", b"gml.data"), boxed(b"asoc", &[boxed(b"lbl ", b"gml.root-instance"), boxed(b"xml ", b"<gml/>")].concat())]
            .concat(),
    );
    let jp2c = boxed(b"jp2c", &code);
    // XLBox: a 64-bit length.
    let long = [&[0, 0, 0, 1][..], b"jp2c", &(code.len() as u64 + 16).to_be_bytes(), &code].concat();
    let header = boxed(b"jp2h", &[ihdr.clone(), colr.clone()].concat());
    for stream in [&jp2c, &long] {
        let good = [&signature, &kind, &header, &uuid, &gml, stream].map(|b| b.as_slice()).concat();
        let image = Image::open(&good).unwrap();
        assert!(image.notes().is_empty(), "{:?}", image.notes());
        assert_eq!(image.boxes().colourspace, Some(rustgis_jpeg2000::Colourspace::Grey));
        assert_eq!(image.boxes().geojp2.as_deref(), Some(&b"II*\0tiff"[..]));
        assert_eq!(image.boxes().gmljp2.as_deref(), Some("<gml/>"));
        let bare = Image::open(&code).unwrap().decode(&code, &whole(&image, 0), &Control::default()).unwrap();
        assert!(bare == image.decode(&good, &whole(&image, 0), &Control::default()).unwrap());
    }
    let wrong = boxed(b"ihdr", &[0, 0, 0, 30, 0, 0, 0, 41, 0, 1, 7, 7, 0, 0]);
    let odd: [(&str, Vec<Vec<u8>>); 5] = [
        ("ftyp", vec![signature.clone(), header.clone(), jp2c.clone()]),
        ("jp2h", vec![signature.clone(), kind.clone(), jp2c.clone()]),
        ("ihdr", vec![signature.clone(), kind.clone(), boxed(b"jp2h", &colr), jp2c.clone()]),
        ("colour space", vec![signature.clone(), kind.clone(), boxed(b"jp2h", &ihdr), jp2c.clone()]),
        ("41 x 30", vec![signature, kind, boxed(b"jp2h", &[wrong, colr].concat()), jp2c]),
    ];
    for (what, parts) in odd {
        let data = parts.concat();
        let image = Image::open(&data).unwrap();
        assert!(image.notes().len() == 1 && image.notes()[0].contains(what), "{what}: {:?}", image.notes());
        assert!(image.decode(&data, &whole(&image, 0), &Control::default()).unwrap().notes.is_empty());
    }
}

/// Each tile-part's place, and its tile, number and count.
fn tile_parts(data: &[u8]) -> Vec<(Range<usize>, u16, u8, u8)> {
    let mut at = data.windows(4).position(|w| w == [0xFF, 0x90, 0, 10]).unwrap();
    let mut out = Vec::new();
    while data[at..at + 2] == [0xFF, 0x90] {
        let len = u32::from_be_bytes(data[at + 6..at + 10].try_into().unwrap()) as usize;
        out.push((at..at + len, u16::from_be_bytes([data[at + 4], data[at + 5]]), data[at + 10], data[at + 11]));
        at += len;
    }
    out
}

/// Wherever a decode differs from the sound file's, a note says so. Returns whether any did.
fn noted_or_same(data: &dyn Source, sound: &[Decoded], what: &str) -> bool {
    let mut differs = false;
    let image = Image::open(data).unwrap();
    for (reduce, want) in sound.iter().enumerate() {
        // From a fresh start and after other windows.
        for image in [&image, &Image::open(data).unwrap()] {
            let got = image.decode(data, &whole(image, reduce as u8), &Control::default()).unwrap();
            let same = got.planes == want.planes;
            assert!(same || !got.notes.is_empty(), "{what} /{reduce}");
            differs |= !same;
        }
    }
    differs
}

fn sound(data: &dyn Source) -> Vec<Decoded> {
    let image = Image::open(data).unwrap();
    (0..=image.levels()).map(|r| image.decode(data, &whole(&image, r), &Control::default()).unwrap()).collect()
}

#[test]
fn a_missing_tile_part_is_noted() {
    let names = [
        "tlm_parts.j2k",
        "tlm_parts.interleaved.j2k",
        "tlm_parts.reversed.j2k",
        "tlm_parts.miscounted.j2k",
        "layer_parts.j2k",
        "packed.ppm.j2k",
        "packed.ppt.j2k",
        "packed.plm.j2k",
    ];
    for name in names {
        let data = file(name);
        let sound = sound(&data);
        for (i, (range, tile, number, _)) in tile_parts(&data).into_iter().enumerate() {
            let mut cut = data.clone();
            cut.drain(range.clone());
            assert!(noted_or_same(&cut, &sound, &format!("{name} without part {number} of tile {tile}")));
            // The same with every part's count left out, as the standard allows.
            for (r, ..) in tile_parts(&cut) {
                cut[r.start + 11] = 0;
            }
            assert!(noted_or_same(&cut, &sound, &format!("{name} without part {i}, no counts")));
        }
    }
}

/// A wrong number or count costs nothing while every part is there.
#[test]
fn a_damaged_tile_part_number_or_count_costs_nothing() {
    for name in ["tlm_parts.j2k", "tlm_parts.interleaved.j2k", "layer_parts.j2k", "packed.ppt.j2k"] {
        let data = file(name);
        let sound = sound(&data);
        for (range, ..) in tile_parts(&data) {
            for (byte, value) in [(10, 0), (10, 2), (10, 9), (10, 255), (11, 0), (11, 1), (11, 3), (11, 200)] {
                let mut bad = data.clone();
                bad[range.start + byte] = value;
                assert!(!noted_or_same(&bad, &sound, ""), "{name} at {range:?}: byte {byte} is {value}");
            }
        }
    }
}
