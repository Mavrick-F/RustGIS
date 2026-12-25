//! Reads the files in `tests/data`, whose `.tsv` files say what HDF5's own library reads in them,
//! and damaged copies of them.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::ops::Range;
use std::sync::Mutex;

use rustgis_hdf::hdf5::{Charset, Dataset, Datatype, File, Files, Kind, Layout, Object, Region, Selection, Target, Value, Values};
use rustgis_hdf::{Control, Error, LocalFile, Result, Source};

const FILES: [&str; 14] = [
    "old",
    "new",
    "user_block",
    "checked",
    "edges",
    "small_nodes",
    "types",
    "shared_list",
    "shared_tree",
    "packed_names",
    "virtual",
    "outside",
    "image",
    "references",
];

fn path(name: &str) -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data").join(name)
}

fn load(name: &str) -> Vec<u8> {
    std::fs::read(path(&format!("{name}.h5"))).unwrap()
}

/// The path, shape and hash of each dataset of numbers in a file.
fn expected(name: &str) -> Vec<(String, Vec<u64>, u64)> {
    let lines = std::fs::read_to_string(path(&format!("{name}.tsv"))).unwrap();
    let parse = |line: &str| {
        let [path, shape, hash] = line.split('\t').collect::<Vec<_>>().try_into().unwrap();
        let shape = shape.split(',').filter(|n| !n.is_empty()).map(|n| n.parse().unwrap()).collect();
        (path.to_owned(), shape, u64::from_str_radix(hash, 16).unwrap())
    };
    lines.lines().map(parse).collect()
}

fn fnv(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, byte| (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3))
}

fn dataset(src: &dyn Source, path: &str) -> Dataset {
    File::open(src).unwrap().object(src, path).unwrap().dataset(src).unwrap()
}

fn read(src: &dyn Source, path: &str) -> Values {
    let dataset = dataset(src, path);
    dataset.read(src, &Selection::all(dataset.shape()), &Control::default()).unwrap()
}

/// Numbers in a fixed sequence that looks random.
struct Random(u64);

impl Random {
    fn below(&mut self, end: u64) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        (z ^ (z >> 31)) % end.max(1)
    }

    fn window(&mut self, shape: &[u64]) -> Selection {
        let mut window = Selection::default();
        for &size in shape {
            let start = self.below(size);
            let step = if self.below(2) == 0 { 1 } else { 1 + self.below(4) };
            window.start.push(start);
            window.step.push(step);
            window.count.push(if size == 0 { 0 } else { 1 + self.below((size - start).div_ceil(step)) });
        }
        window
    }
}

/// The elements of a window taken from all of a dataset's.
fn cut(all: &[u8], element: usize, shape: &[u64], window: &Selection) -> Vec<u8> {
    let mut places = vec![0_u64];
    for (d, &size) in shape.iter().enumerate() {
        let along = |place: &u64| (0..window.count[d]).map(|n| place * size + window.start[d] + n * window.step[d]).collect::<Vec<_>>();
        places = places.iter().flat_map(along).collect();
    }
    places.iter().flat_map(|&at| all[at as usize * element..][..element].iter().copied()).collect()
}

/// A source that holds only what was fetched, and counts it.
struct Remote {
    bytes: Vec<u8>,
    held: Mutex<Vec<Range<u64>>>,
}

impl Remote {
    fn new(bytes: Vec<u8>) -> Self {
        Self { bytes, held: Mutex::new(Vec::new()) }
    }

    fn holds(&self, range: &Range<u64>) -> bool {
        range.is_empty() || self.held.lock().unwrap().iter().any(|held| held.start <= range.start && held.end >= range.end)
    }

    /// Runs `step` until it has the bytes it needs. Returns the ranges that took.
    fn fetch<T>(&self, step: impl Fn() -> Result<T>) -> (T, Vec<Range<u64>>) {
        let mut fetched = Vec::new();
        loop {
            match step() {
                Err(Error::Missing { at, len }) => {
                    let range = at..(at + len).min(self.bytes.len() as u64);
                    assert!(!self.holds(&range), "asked again for {range:?}");
                    self.held.lock().unwrap().push(range.clone());
                    fetched.push(range);
                }
                result => return (result.unwrap(), fetched),
            }
        }
    }
}

impl Source for Remote {
    fn len(&self) -> Option<u64> {
        Some(self.bytes.len() as u64)
    }

    fn read(&self, at: u64, len: usize) -> Result<Cow<'_, [u8]>> {
        let found = self.bytes.read(at, len)?;
        let len = len as u64;
        if self.holds(&(at..at + len)) { Ok(found) } else { Err(Error::Missing { at, len }) }
    }
}

#[test]
fn whole_datasets_are_those_of_the_reference() {
    let mut count = 0;
    for name in FILES {
        let bytes = load(name);
        for (path, shape, hash) in expected(name) {
            let values = read(&bytes, &path);
            assert_eq!((values.shape(), fnv(values.bytes())), (shape.as_slice(), hash), "{name} {path}");
            count += 1;
        }
    }
    assert!(count > 100, "only {count} datasets compared");
}

#[test]
fn files_read_from_disk_as_from_memory() {
    let local = LocalFile::open(&path("new.h5")).unwrap();
    for (path, _, hash) in expected("new") {
        assert_eq!(fnv(read(&local, &path).bytes()), hash, "{path}");
    }
    assert_eq!(local.read(1 << 40, 1 << 40), Err(Error::Truncated { at: 1 << 40 }));
}

#[test]
fn any_window_is_cut_from_the_whole() {
    let mut random = Random(1);
    for name in FILES {
        let bytes = load(name);
        for (path, shape, _) in expected(name) {
            let dataset = dataset(&bytes, &path);
            let all = read(&bytes, &path);
            for round in 0..25 {
                let window = random.window(&shape);
                let control = Control { threads: 1 + round % 4, ..Control::default() };
                let part = dataset.read(&bytes, &window, &control).unwrap();
                let wanted = cut(all.bytes(), dataset.datatype().size, &shape, &window);
                assert!(part.bytes() == wanted, "{name} {path} {window:?}");
            }
        }
    }
}

#[test]
fn pieces_cover_a_dataset_in_order() {
    for name in FILES {
        let bytes = load(name);
        for (path, _, hash) in expected(name) {
            let dataset = dataset(&bytes, &path);
            for most in [1, 100, 700, 1 << 20] {
                let mut all = Vec::new();
                for piece in dataset.pieces(most) {
                    let values = dataset.read(&bytes, &piece, &Control::default()).unwrap();
                    assert!(values.bytes().len() as u64 <= most.max(dataset.datatype().size as u64), "{name} {path} {piece:?}");
                    all.extend_from_slice(values.bytes());
                }
                assert_eq!(fnv(&all), hash, "{name} {path} in pieces of {most}");
            }
        }
    }
}

#[test]
fn a_window_fetches_what_was_planned() {
    let mut random = Random(2);
    for name in FILES {
        let bytes = load(name);
        for (path, shape, _) in expected(name) {
            let whole = dataset(&bytes, &path);
            if matches!(whole.layout(), Layout::Virtual(_) | Layout::External(_)) {
                continue;
            }
            let remote = Remote::new(bytes.clone());
            let (dataset, _) = remote.fetch(|| File::open(&remote)?.object(&remote, &path)?.dataset(&remote));
            let window = random.window(&shape);
            let (plan, _) = remote.fetch(|| dataset.plan(&remote, &window));
            assert_eq!(plan, whole.plan(&bytes, &window).unwrap(), "{name} {path}");
            // Only the planned bytes from here on, without those read with the headers.
            let planned: Vec<Range<u64>> = plan.iter().map(|chunk| chunk.range.clone()).collect();
            let index = std::mem::take(&mut *remote.held.lock().unwrap());
            *remote.held.lock().unwrap() = [index, planned].concat();
            let (values, fetched) = remote.fetch(|| dataset.read(&remote, &window, &Control::default()));
            assert_eq!(fetched, [], "{name} {path} needs more than was planned");
            assert!(values.bytes() == whole.read(&bytes, &window, &Control::default()).unwrap().bytes());
        }
    }
}

#[test]
fn one_chunk_takes_a_small_part_of_a_large_index() {
    for (name, path) in [("new", "/paged"), ("new", "/long"), ("old", "/paged")] {
        let dataset = dataset(&load(name), path);
        let bytes = load(name);
        let chunk = dataset.chunk_at(&bytes, &[437]).unwrap().unwrap();
        assert_eq!(chunk.origin, [437]);
        assert_eq!(bytes[chunk.range.start as usize], (437 % 251) as u8);
        assert_eq!(dataset.chunk_at(&bytes, &[5000]).unwrap(), None);
    }
}

#[test]
fn a_chunk_decodes_on_its_own() {
    for name in ["old", "new", "edges", "shared_tree"] {
        let bytes = load(name);
        for (path, shape, _) in expected(name) {
            let dataset = dataset(&bytes, &path);
            let Some(chunk_shape) = dataset.chunk_shape().map(<[u64]>::to_vec) else { continue };
            let all = read(&bytes, &path);
            let size = dataset.datatype().size;
            let plan = dataset.plan(&bytes, &Selection::all(&shape)).unwrap();
            for chunk in plan {
                let raw = &bytes[chunk.range.start as usize..chunk.range.end as usize];
                let whole = dataset.decode_chunk(raw, chunk.filter_mask, &chunk.origin, &Control::default()).unwrap();
                assert_eq!(whole.len() as u64, chunk_shape.iter().product::<u64>() * size as u64);
                let count: Vec<u64> =
                    chunk.origin.iter().zip(&chunk_shape).zip(&shape).map(|((at, chunk), size)| (size - at).min(*chunk)).collect();
                let step = vec![1; count.len()];
                let inside = Selection { start: vec![0; count.len()], count: count.clone(), step: step.clone() };
                let place = Selection { start: chunk.origin.clone(), count, step };
                assert!(cut(&whole, size, &chunk_shape, &inside) == cut(all.bytes(), size, &shape, &place), "{name} {path}");
            }
        }
    }
}

#[test]
fn numbers_of_every_layout() {
    let bytes = load("types");
    let x = [0.0, 1.0, -2.5, 0.012_345_678_9, 1e30, -1e-30];
    for (path, exact) in [("/vax_f", 1e-7), ("/vax_d", 1e-16), ("/x87", 0.0), ("/quad", 0.0), ("/no_implied_bit", 1e-15)] {
        let values = read(&bytes, path);
        for (found, wanted) in values.to_f64().unwrap().iter().zip(x) {
            assert!((found - wanted).abs() <= exact * wanted.abs(), "{path}: {found} for {wanted}");
        }
    }
    let odd = read(&bytes, "/bits_37");
    assert_eq!(odd.to_i128().unwrap(), [-5, 4, 3, -2, 1, 0]);
    assert_eq!(odd.to_le_bytes().unwrap()[..8], (-5_i64).to_le_bytes());
    for (path, ..) in expected("types") {
        let values = read(&bytes, &path);
        assert_eq!(values.to_le_bytes(), values.clone().into_le_bytes(), "{path}");
    }
    assert_eq!(read(&bytes, "/vax_f").to_le_bytes().unwrap()[8..12], (-2.5_f32).to_le_bytes());

    for name in ["old", "new"] {
        let bytes = load(name);
        let limits = |low: i128, high: i128| vec![low, high, 0, 5];
        assert_eq!(read(&bytes, "/types/i8").to_i128().unwrap(), limits(i64::MIN.into(), i64::MAX.into()));
        assert_eq!(read(&bytes, "/types/u8").to_i128().unwrap(), limits(0, u64::MAX.into()));
        let half = read(&bytes, "/types/f2").to_f64().unwrap();
        assert_eq!(half, [0.0, -0.0, 1.5, f64::NEG_INFINITY, 2.0_f64.powi(-24), 65504.0]);
        assert!(half[1].is_sign_negative());
    }
}

#[test]
fn other_types_of_value() {
    for name in ["old", "new"] {
        let bytes = load(name);
        let all = |path: &str| read(&bytes, path).values().collect::<Result<Vec<Value>>>().unwrap();
        let int = |n| Value::Integer(n);
        assert_eq!(all("/types/enum"), [Value::Enum(0, Some("RED".into())), Value::Enum(-42, Some("BLUE".into())), Value::Enum(7, None)]);
        assert_eq!(read(&bytes, "/types/text").strings().unwrap(), ["héllo", "", "z"]);
        assert_eq!(all("/types/lists"), [Value::List(vec![int(1), int(2), int(3)]), Value::List(vec![]), Value::List(vec![int(9)])]);
        let record = vec![
            ("a".into(), int(1)),
            ("b".into(), Value::Float(1.0)),
            ("s".into(), Value::Text("hello".into())),
            ("list".into(), Value::List((6..12).map(int).collect())),
            ("in".into(), Value::Compound(vec![("x".into(), int(0)), ("y".into(), Value::Float(7.5))])),
        ];
        assert_eq!(all("/types/compound")[1], Value::Compound(record));
        let cube = File::open(&bytes).unwrap().object(&bytes, "/cube").unwrap().address();
        assert_eq!(all("/types/objects"), [Value::Object(Some(cube)), Value::Object(None)]);
        let [Value::Region { object, region }] = &all("/types/regions")[..] else { panic!("not a region") };
        assert_eq!(*object, Some(cube));
        match region {
            Region::Blocks(blocks) => assert_eq!(*blocks, [(vec![1, 2, 1], vec![2, 2, 3])]),
            Region::Regular(along) => assert_eq!(along.iter().map(|a| a.start).collect::<Vec<_>>(), [1, 2, 1]),
            other => panic!("{other:?}"),
        }
    }
}

#[test]
fn revised_references() {
    let bytes = load("references");
    let values = File::open(&bytes).unwrap().object(&bytes, "values").unwrap().address();
    let all = |path: &str| read(&bytes, path).values().collect::<Result<Vec<Value>>>().unwrap();
    let plain = all("/plain");
    assert_eq!(plain[0], Value::Object(Some(values)));
    assert!(
        matches!(&plain[1], Value::Region { object: Some(at), region: Region::Regular(along) } if *at == values && along[1].start == 2)
    );
    assert_eq!(plain[2], Value::Attribute { object: values, name: "units".into() });
    assert_eq!(all("/lists"), [Value::List(plain)]);
}

#[test]
fn metadata_in_an_image() {
    let bytes = load("image");
    assert_eq!(read(&bytes, "/values").bytes(), read(&load("edges"), "/fixed").bytes());
}

#[test]
fn text_that_is_not_utf8() {
    let bytes = load("old");
    for bytes in [bytes, load("new")] {
        let file = File::open(&bytes).unwrap();
        let group = file.object(&bytes, "latin1").unwrap();
        assert_eq!(group.link(&bytes, "Höhe").unwrap().unwrap().charset, Charset::Latin1);
        assert_eq!(file.object(&bytes, "/latin1/Höhe").unwrap().kind(), Kind::Dataset);
        let text = group.attribute(&bytes, "text").unwrap().unwrap().read(&bytes).unwrap();
        assert_eq!(text.strings().unwrap(), ["Höhe"]);
        assert_eq!(text.notes(), ["1 texts aren't UTF-8: they are read as Latin-1"]);
        assert!(read(&bytes, "/types/text").notes().is_empty());
    }
}

#[test]
fn links_and_attributes() {
    for name in ["old", "new"] {
        let bytes = load(name);
        let file = File::open(&bytes).unwrap();
        let attribute = |object: &Object, name: &str| object.attribute(&bytes, name).unwrap().unwrap().read(&bytes).unwrap();
        let root = file.root(&bytes).unwrap();
        assert_eq!(attribute(&root, "title").strings().unwrap(), ["small"]);
        assert_eq!(attribute(&root, "numbers").to_f64().unwrap(), [0.0, 1.0, 2.0]);
        let dense = file.object(&bytes, "dense").unwrap();
        assert_eq!(attribute(&dense, "a19").to_i128().unwrap(), (0..19).collect::<Vec<_>>());
        if name == "new" {
            assert_eq!(attribute(&dense, "huge").to_i128().unwrap(), (0..5000).collect::<Vec<_>>());
        }
        assert!(dense.attribute(&bytes, "nothing").unwrap().is_none());

        let mut links = file.object(&bytes, "many").unwrap().links(&bytes).unwrap();
        links.sort_by_key(|link| link.order);
        let names: Vec<String> = links.into_iter().map(|link| link.name).collect();
        assert_eq!(names, (0..40).map(|i| format!("n{:02}", i * 7 % 40)).collect::<Vec<_>>());

        assert_eq!(read(&bytes, "/links/down").to_i128().unwrap(), [1]);
        assert_eq!(read(&bytes, "/links/up/links/sub/value").to_i128().unwrap(), [1]);
        for path in ["/links/loop", "/links/soft", "/links/outside", "/nothing"] {
            assert!(file.object(&bytes, path).is_err(), "{path}");
        }
        let outside = file.object(&bytes, "links").unwrap().link(&bytes, "outside").unwrap().unwrap();
        assert_eq!(outside.target, Target::External { file: "other.h5".into(), path: "/a/b".into() });
    }
    let bytes = load("packed_names");
    let links = File::open(&bytes).unwrap().object(&bytes, "packed").unwrap().links(&bytes).unwrap();
    assert_eq!(links.len(), 61);
    assert!(links.iter().any(|link| link.name.len() == 5000));
}

/// The files next to a test file.
struct Siblings(Vec<(&'static str, Vec<u8>)>);

impl Files for Siblings {
    fn open(&self, name: &str) -> Result<Option<&dyn Source>> {
        Ok(self.0.iter().find(|(n, _)| *n == name).map(|(_, bytes)| bytes as &dyn Source))
    }
}

#[test]
fn values_in_other_files() {
    let bytes = load("outside");
    let object = |path: &str| File::open(&bytes).unwrap().object(&bytes, path).unwrap();
    let raw = object("raw").dataset(&bytes).unwrap();
    let all = Selection::all(raw.shape());
    let error = raw.read(&bytes, &all, &Control::default()).err().unwrap().to_string();
    assert!(error.contains("a.raw") && error.contains("b.raw"), "{error}");
    let numbers = |range: Range<i32>| range.flat_map(i32::to_le_bytes).collect::<Vec<u8>>();
    let siblings = Siblings(vec![("a.raw", numbers(98..110)), ("b.raw", numbers(110..118)), ("part-1.h5", load("user_block"))]);
    // Ten elements after eight bytes of the first file, and the rest in the second, which ends early.
    let values = raw.read_with(&bytes, &siblings, &all, &Control::default()).unwrap().to_i128().unwrap();
    assert_eq!(values, (100..118).chain([0, 0]).collect::<Vec<_>>());
    let odd = Selection { start: vec![1], count: vec![9], step: vec![2] };
    let values = raw.read_with(&bytes, &siblings, &odd, &Control::default()).unwrap().to_i128().unwrap();
    assert_eq!(values, (101..119).step_by(2).map(|n| if n < 118 { n } else { 0 }).collect::<Vec<_>>());

    let stack = object("stack").dataset_with(&bytes, &siblings).unwrap();
    assert!(stack.read(&bytes, &Selection::all(stack.shape()), &Control::default()).is_err());
    let values = stack.read_with(&bytes, &siblings, &Selection::all(stack.shape()), &Control::default()).unwrap();
    assert!(values.notes()[0].contains("part-0.h5") && values.notes()[0].contains("1 more"), "{:?}", values.notes());
    let part = read(&siblings.0[2].1, "/values").to_f64().unwrap();
    let values = values.to_f64().unwrap();
    assert_eq!(values.len(), 3 * part.len());
    assert!(values[..part.len()].iter().chain(&values[2 * part.len()..]).all(|&x| x == -9.0));
    assert_eq!(values[part.len()..2 * part.len()], part);
}

#[test]
fn a_missing_source_is_noted() {
    let bytes = load("virtual");
    assert_eq!(read(&bytes, "/strided").notes(), ["\"nothing\" isn't there: its values read as the fill value"]);
    assert!(read(&bytes, "/stack").notes().is_empty());
}

#[test]
fn a_file_cut_short_says_so() {
    let bytes = load("new");
    assert!(File::open(&bytes).unwrap().notes().is_empty());
    let cut = bytes[..bytes.len() - 100].to_vec();
    assert_eq!(File::open(&cut).unwrap().notes().len(), 1);
}

#[test]
fn shared_between_threads() {
    fn check<T: Send + Sync>() {}
    check::<File>();
    check::<Object>();
    check::<Dataset>();
    check::<Datatype>();
    check::<Values>();
}

#[test]
fn a_read_larger_than_allowed_is_refused() {
    let bytes = load("new");
    let dataset = dataset(&bytes, "/fixed");
    let control = Control { max_bytes: 100, ..Control::default() };
    assert!(matches!(dataset.read(&bytes, &Selection::all(dataset.shape()), &control), Err(Error::TooLarge(_))));
}

/// Reads everything there is, whatever is wrong with it.
fn explore(src: &dyn Source) -> usize {
    let Ok(file) = File::open(src) else { return 0 };
    let control = Control { max_bytes: 1 << 20, ..Control::default() };
    let mut read = 0;
    let mut out = String::new();
    let mut next = vec![file.root_address()];
    let mut seen = std::collections::BTreeSet::new();
    while let Some(address) = next.pop() {
        if !seen.insert(address) || seen.len() > 300 {
            continue;
        }
        let Ok(object) = file.object_at(src, address) else { continue };
        for attribute in object.attributes(src).unwrap_or_default() {
            if let Ok(values) = attribute.read(src) {
                write!(out, "{:?}", values.values().take(50).last()).unwrap();
            }
        }
        for link in object.links(src).unwrap_or_default() {
            if let Target::Object(address) = link.target {
                next.push(address);
            }
        }
        if object.kind() == Kind::Dataset
            && let Ok(dataset) = object.dataset(src)
        {
            let shape = dataset.shape();
            // All of it, or its first and last elements when a damaged size makes that too much.
            let end = Selection::new(shape.iter().map(|n| n.saturating_sub(3)).collect(), shape.iter().map(|n| *n.min(&3)).collect());
            let start = Selection::new(vec![0; shape.len()], end.count.clone());
            for window in [Selection::all(shape), start, end] {
                if let Ok(values) = dataset.read(src, &window, &control) {
                    read += 1;
                    write!(out, "{:?}", values.values().take(50).last()).unwrap();
                    let _ = (values.to_f64(), values.to_le_bytes());
                }
            }
        }
    }
    read
}

#[test]
fn cut_files_end_in_errors() {
    for name in FILES {
        let bytes = load(name);
        assert!(explore(&bytes) > 0 || matches!(name, "packed_names" | "outside" | "references"), "{name}");
        let step = (bytes.len() / 60).max(1);
        for end in (0..bytes.len()).step_by(step) {
            explore(&bytes[..end].to_vec());
        }
    }
}

/// Damages files in the parts that say where things are. `cargo test` on a debug build also stops
/// on arithmetic that overflows.
fn damage(names: &[&str], seed: u64, rounds: usize) {
    let mut random = Random(seed + rounds as u64);
    for name in names {
        let whole = load(name);
        for _ in 0..rounds {
            let mut bytes = whole.clone();
            for _ in 0..1 + random.below(3) {
                let at = random.below(bytes.len() as u64) as usize;
                bytes[at] = match random.below(4) {
                    0 => 0xff,
                    1 => 0,
                    2 => bytes[at] ^ (1 << random.below(8)),
                    _ => random.below(256) as u8,
                };
            }
            explore(&bytes);
        }
    }
}

/// `HDF_ROUNDS` times as many, for a long run.
fn rounds(usual: usize) -> usize {
    std::env::var("HDF_ROUNDS").ok().and_then(|n| n.parse().ok()).map_or(usual, |n: usize| n * usual)
}

#[test]
fn damaged_files_end_in_errors_old() {
    damage(&["old", "user_block", "small_nodes"], 3, rounds(120));
}

#[test]
fn damaged_files_end_in_errors_new() {
    damage(&["new", "edges"], 4, rounds(120));
}

#[test]
fn damaged_files_end_in_errors_small() {
    damage(&["types", "shared_list", "shared_tree", "packed_names", "virtual", "outside", "image", "references"], 5, rounds(200));
}

/// Everything in a file by path, and whether something in it is said to be wrong or left out.
fn contents(data: &[u8]) -> (BTreeMap<String, String>, bool) {
    let data = &data.to_vec();
    let mut found = BTreeMap::new();
    let Ok(file) = File::open(data) else { return (found, true) };
    let mut told = !file.notes().is_empty();
    let mut todo = vec![(String::new(), file.root(data))];
    while let Some((path, object)) = todo.pop() {
        let Ok(object) = object else {
            told = true;
            continue;
        };
        let attributes = object.attributes(data);
        told |= attributes.is_err();
        for a in attributes.unwrap_or_default() {
            match a.read(data) {
                Ok(v) => drop(found.insert(format!("{path}@{}", a.name), format!("{:?} {v:?}", a.space))),
                Err(_) => told = true,
            }
        }
        match object.kind() {
            Kind::Group => match object.links(data) {
                Ok(links) => todo.extend(links.into_iter().map(|link| {
                    let Target::Object(at) = link.target else { panic!("the file has no such link") };
                    (format!("{path}/{}", link.name), file.object_at(data, at))
                })),
                Err(_) => told = true,
            },
            Kind::Dataset => match object.dataset(data).and_then(|d| {
                let values = d.read(data, &Selection::all(d.shape()), &Control { max_bytes: 1 << 20, ..Control::default() })?;
                told |= !d.notes().is_empty() || !values.notes().is_empty();
                Ok(format!("{:?} {:?} {values:?}", d.shape(), d.max_shape()))
            }) {
                Ok(values) => drop(found.insert(path, values)),
                Err(_) => told = true,
            },
            _ => told = true,
        }
    }
    (found, told)
}

/// Where HDF5 keeps checksums, damage never passes for values.
#[test]
fn checksums_catch_every_changed_byte() {
    let mut data = load("checked");
    let (whole, told) = contents(&data);
    assert!(!told && whole.len() == 15, "{} things", whole.len());
    let mut caught = 0;
    let step = if rounds(1) > 1 { 1 } else { 5 };
    for at in (0..data.len()).step_by(step) {
        for change in [1, 0xff] {
            data[at] ^= change;
            let (found, told) = contents(&data);
            assert!(told || found == whole, "byte {at} changed by {change:#x} in silence");
            caught += usize::from(told);
            data[at] ^= change;
        }
    }
    assert!(caught * 3 > data.len() * 2 / step, "only {caught} of {} were caught", data.len() * 2 / step);
}
