//! Reads the HDF4 and HDF-EOS files in `tests/data`, whose `.tsv` files say what HDF4's own
//! library reads in them, and damaged copies of them.

use std::borrow::Cow;
use std::ops::Range;
use std::sync::Mutex;

use rustgis_hdf::eos::{Corner, Eos};
use rustgis_hdf::netcdf::{File, Files, Format, Selection, Type, Values, cf};
use rustgis_hdf::{Control, Error, Result, Source};

const FILES: [&str; 7] = ["hdf4_data", "hdf4_old", "hdf4_tables", "hdf4_colours", "hdf4_images", "hdf4_szip", "eos"];

fn load(name: &str) -> Vec<u8> {
    std::fs::read(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data").join(name)).unwrap()
}

fn hdf(name: &str) -> Vec<u8> {
    load(&format!("{name}.hdf"))
}

/// The bytes a little-endian machine holds the numbers in.
fn bytes(values: &Values) -> Vec<u8> {
    macro_rules! bytes {
        ($v:expr) => {
            $v.iter().flat_map(|n| n.to_le_bytes()).collect()
        };
    }
    match values {
        Values::Byte(v) => bytes!(v),
        Values::Char(v) | Values::UByte(v) => v.clone(),
        Values::Short(v) => bytes!(v),
        Values::Int(v) => bytes!(v),
        Values::Float(v) => bytes!(v),
        Values::Double(v) => bytes!(v),
        Values::UShort(v) => bytes!(v),
        Values::UInt(v) => bytes!(v),
        other => panic!("{other:?}"),
    }
}

fn fnv(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, byte| (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3))
}

fn find(file: &File, name: &str) -> usize {
    file.variables.iter().position(|v| v.name == name).unwrap_or_else(|| panic!("no {name}"))
}

fn read(src: &dyn Source, file: &File, variable: usize) -> Values {
    file.read(src, variable, &Selection::all(&file.variables[variable].shape), &Control::default()).unwrap()
}

/// Numbers in a fixed sequence that looks random.
struct Random(u64);

impl Random {
    fn below(&mut self, limit: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % limit.max(1)
    }
}

#[test]
fn values_are_those_the_library_reads() {
    let mut count = 0;
    for name in FILES {
        let data = hdf(name);
        let file = File::open(&data).unwrap();
        assert_eq!(file.format, Format::Hdf4);
        assert_eq!(file.notes, [""; 0], "{name}");
        let expected = String::from_utf8(load(&format!("{name}.tsv"))).unwrap();
        for line in expected.lines() {
            let [path, shape, hash] = line.split('\t').collect::<Vec<_>>().try_into().unwrap();
            let variable = find(&file, path);
            let found: Vec<String> = file.variables[variable].shape.iter().map(u64::to_string).collect();
            assert_eq!(found.join(","), shape, "{path}");
            assert_eq!(format!("{:016x}", fnv(&bytes(&read(&data, &file, variable)))), hash, "{path}");
            for threads in [2, 5] {
                let all = Selection::all(&file.variables[variable].shape);
                let control = Control { threads, ..Control::default() };
                assert_eq!(file.read(&data, variable, &all, &control).unwrap(), read(&data, &file, variable), "{path}");
            }
            count += 1;
        }
    }
    assert_eq!(count, 53);
}

/// A source that holds only some ranges, as one that fetches them does.
struct Partial {
    bytes: Vec<u8>,
    held: Mutex<Vec<Range<u64>>>,
}

impl Source for Partial {
    fn len(&self) -> Option<u64> {
        Some(self.bytes.len() as u64)
    }

    fn read(&self, at: u64, len: usize) -> Result<Cow<'_, [u8]>> {
        let end = at + len as u64;
        // Ranges that touch count as one.
        let mut from = at;
        let held = self.held.lock().unwrap();
        while from < end {
            match held.iter().filter(|h| h.start <= from && h.end > from).map(|h| h.end).max() {
                Some(to) => from = to,
                None => return Err(Error::Missing { at, len: len as u64 }),
            }
        }
        self.bytes.read(at, len)
    }
}

impl Partial {
    /// Runs a step until everything it needs is held.
    fn run<T>(&self, step: impl Fn() -> Result<T>) -> T {
        for _ in 0..1000 {
            match step() {
                Err(Error::Missing { at, len }) => self.held.lock().unwrap().push(at..at + len),
                result => return result.unwrap(),
            }
        }
        panic!("it never ends");
    }
}

#[test]
fn windows_are_parts_of_the_whole_and_need_only_the_planned_bytes() {
    let mut random = Random(77);
    for name in FILES {
        let data = hdf(name);
        let file = File::open(&data).unwrap();
        for (variable, described) in file.variables.iter().enumerate() {
            let whole = bytes(&read(&data, &file, variable));
            let size = described.datatype.size();
            let shape = &described.shape;
            for _ in 0..30 {
                let start: Vec<u64> = shape.iter().map(|&n| random.below(n)).collect();
                let step: Vec<u64> = shape.iter().map(|_| 1 + random.below(4)).collect();
                let count = shape.iter().zip(&start).zip(&step).map(|((n, start), step)| 1 + random.below((n - start).div_ceil(*step)));
                let count: Vec<u64> = count.collect();
                let window = Selection { start: start.clone(), count: count.clone(), step: step.clone() };
                let mut wanted = Vec::new();
                for n in 0..count.iter().product::<u64>() {
                    let (mut n, mut at, mut stride) = (n, 0, 1);
                    for d in (0..shape.len()).rev() {
                        at += (start[d] + n % count[d] * step[d]) * stride;
                        n /= count[d];
                        stride *= shape[d];
                    }
                    wanted.extend_from_slice(&whole[at as usize * size..][..size]);
                }
                let src = Partial { bytes: data.clone(), held: Mutex::default() };
                let plan = src.run(|| file.plan(&src, variable, &window));
                src.held.lock().unwrap().extend(plan);
                let values = file.read(&src, variable, &window, &Control::default());
                assert_eq!(values.map(|v| bytes(&v)), Ok(wanted), "{name} {} {window:?}", described.path);
            }
        }
    }
}

#[test]
fn scales_attributes_and_calibration() {
    let data = hdf("hdf4_data");
    let file = File::open(&data).unwrap();
    assert_eq!(file.groups[0].attribute("title").unwrap().text().unwrap(), "small");
    let packed = &file.variables[find(&file, "packed")];
    let names: Vec<&str> = packed.dimensions.iter().map(|&d| file.dimensions[d].name.as_str()).collect();
    assert_eq!(names, ["lat", "lon"]);
    assert_eq!(cf::coordinate_variable(&file, packed.dimensions[0]), Some(find(&file, "lat")));
    assert_eq!(cf::axis(&file.variables[find(&file, "lat")]), Some(cf::Axis::Latitude));
    // HDF4 takes the offset off before it scales: 0.02 * (n - 5).
    let packing = cf::Packing::of(packed);
    assert!((packing.unpack_number(105.0) - 2.0).abs() < 1e-12 && packing.unpack_number(-28672.0).is_nan());
    let grows = &file.variables[find(&file, "grows_a")];
    assert!(file.dimensions[grows.dimensions[0]].unlimited);
    let label = file.variables.iter().find_map(|v| v.attribute("anno_label-1")).unwrap();
    assert_eq!(label.text().unwrap(), "a label");

    let data = hdf("hdf4_old");
    let file = File::open(&data).unwrap();
    let old = &file.variables[find(&file, "Data-Set-2")];
    let texts = ["long_name", "units", "format", "coordsys"].map(|n| old.attribute(n).unwrap().text().unwrap().into_owned());
    assert_eq!(texts, ["Old label", "K", "F7.2", "polar"]);
    let columns = cf::coordinate_variable(&file, old.dimensions[1]).unwrap();
    assert_eq!(file.variables[columns].attribute("units").unwrap().text().unwrap(), "m");
}

#[test]
fn attributes_and_missing_values_of_images() {
    let data = hdf("hdf4_images");
    let file = File::open(&data).unwrap();
    assert_eq!(file.groups[0].attribute("campaign").unwrap().text().unwrap(), "summer");
    let empty = find(&file, "empty");
    // One value for each colour.
    assert_eq!(file.variables[empty].attribute("FillValue"), Some(&Values::Short(vec![-1, 300, 7])));
    let window = Selection::new(vec![1, 2, 1], vec![1, 2, 2]);
    assert_eq!(file.read(&data, empty, &window, &Control::default()).unwrap(), Values::Short(vec![300, 7, 300, 7]));
}

#[test]
fn a_group_of_images_without_a_class() {
    let mut data = hdf("hdf4_images");
    // Its name and then its class, each after its length.
    let both = b"\0\x06RIG0.0\0\x06RIG0.0";
    let at = data.windows(both.len()).position(|w| w == both).unwrap();
    // The version is found from the back, so what is left over in between does no harm.
    data[at + 8..at + 16].fill(0);
    let file = File::open(&data).unwrap();
    assert_eq!(file.groups.len(), 1);
    assert_eq!(file.groups[0].attribute("campaign").unwrap().text().unwrap(), "summer");
    assert_eq!(file.variables[find(&file, "wide")].path, "wide");
}

struct Beside(Vec<u8>);

impl Files for Beside {
    fn open(&self, name: &str) -> Result<Option<&dyn Source>> {
        Ok((name == "hdf4_outside.dat").then_some(&self.0 as &dyn Source))
    }
}

#[test]
fn values_in_another_file() {
    let data = hdf("hdf4_outside");
    let file = File::open(&data).unwrap();
    let outside = find(&file, "outside");
    assert_eq!(file.variables[outside].file.as_deref(), Some("hdf4_outside.dat"));
    let all = Selection::all(&[3, 4]);
    let read = |bytes: Vec<u8>| file.read_with(&data, Some(&Beside(bytes)), outside, &all, &Control::default()).map(|(values, _)| values);
    let beside = load("hdf4_outside.dat");
    assert_eq!(file.plan(&beside, outside, &all).unwrap(), vec![10..58; 1]);
    assert_eq!(read(beside.clone()).unwrap(), Values::Int((0..12).map(|n| n * 100_000 - 5).collect()));
    assert!(matches!(read(beside[..50].to_vec()), Err(Error::Truncated { .. })));
    let alone = file.read(&data, outside, &all, &Control::default());
    assert!(matches!(alone, Err(Error::Unsupported(why)) if why.contains("hdf4_outside.dat")));
}

#[test]
fn tables_are_groups_of_variables() {
    let data = hdf("hdf4_tables");
    let file = File::open(&data).unwrap();
    let stations = file.groups.iter().find(|g| g.path == "/stations").unwrap();
    assert_eq!(stations.attribute("height"), Some(&Values::Float(vec![2.5])));
    for table in ["by_record", "by_field"] {
        let at = |field: &str| file.find_variable(&format!("stations/{table}/{field}")).unwrap();
        assert_eq!(read(&data, &file, at("id")), Values::Int((0..9).map(|n| n * 1000 - 7).collect()));
        let Values::Double(places) = read(&data, &file, at("place")) else { panic!("not numbers") };
        assert_eq!(places[..6], [0.0, 0.0, 1e10, 0.5, -1.0, 5e9]);
        assert_eq!(file.variables[at("place")].attribute("units").unwrap().text().unwrap(), "metres");
        assert_eq!(read(&data, &file, at("code")), Values::Char((0..9).flat_map(|n| format!("S{n:04}").into_bytes()).collect()));
        assert_eq!((file.variables[at("code")].datatype, &file.variables[at("code")].shape), (Type::Char, &vec![9, 5]));
    }
}

#[test]
fn grids_and_swaths() {
    let data = hdf("eos");
    let file = File::open(&data).unwrap();
    let eos = Eos::read(&data, &file).unwrap().unwrap();
    assert_eq!(eos.notes, [""; 0]);
    let ndvi = file.find_variable("MOD_Grid/Data Fields/NDVI").unwrap();
    let placed = eos.grid_of(&file, ndvi).unwrap();
    assert_eq!((placed.x, placed.y, placed.grid.size, placed.grid.origin), (1, 0, (20, 10), Corner::UpperLeft));
    assert_eq!(placed.grid.projection.proj().unwrap(), "+proj=sinu +lon_0=0 +R=6371007.181 +units=m +no_defs");
    let [x, width, _, y, _, height] = placed.grid.geo_transform();
    assert_eq!((x, y), (-8_895_604.157_333, 4_447_802.078_667));
    assert!((width - 55_597.525_983).abs() < 1e-5 && (height + 111_195.051_967).abs() < 1e-5);
    let band = file.find_variable("Swath/Data Fields/Band").unwrap();
    let (swath, field) = eos.swath_of(&file, band).unwrap();
    assert_eq!((swath.map("Track", &field.dimensions[0]), field.name.as_str()), (Some((1, 2)), "Band"));
    assert_eq!(read(&data, &file, file.find_variable("Swath/Geolocation Fields/Time").unwrap()), Values::Double(vec![1.0, 2.5, 3.0, 4.0]));
    assert!(eos.grid_of(&file, band).is_none() && eos.swath_of(&file, ndvi).is_none());

    let data = load("swath.he5");
    let file = File::open(&data).unwrap();
    let eos = Eos::read(&data, &file).unwrap().unwrap();
    let density = file.find_variable("HDFEOS/SWATHS/HIRDLS/Data Fields/Density").unwrap();
    let (swath, field) = eos.swath_of(&file, density).unwrap();
    assert_eq!((swath.map("GeoXtrack", &field.dimensions[1]), swath.map("GeoTrack", "GeoXtrack")), (Some((1, 2)), None));
    assert_eq!(swath.dimensions.last().unwrap().size, None);
    // Not HDF-EOS.
    let data = hdf("hdf4_data");
    assert_eq!(Eos::read(&data, &File::open(&data).unwrap()).unwrap(), None);
}

/// A source that gets all the ranges it is told of at once, and counts how often it has to.
struct Remote {
    bytes: Vec<u8>,
    /// Whether it listens to `prepare`.
    listens: bool,
    held: Mutex<Vec<Range<u64>>>,
    told: Mutex<Vec<Range<u64>>>,
}

impl Remote {
    fn has(&self, range: &Range<u64>) -> bool {
        let held = self.held.lock().unwrap();
        let mut at = range.start;
        while at < range.end {
            let Some(end) = held.iter().filter(|h| h.start <= at && h.end > at).map(|h| h.end).max() else { return false };
            at = end;
        }
        true
    }

    /// Runs a step to its end: its result, the round trips it took and the bytes.
    fn run<T>(&self, step: impl Fn() -> Result<T>) -> (T, usize, u64) {
        let (mut trips, mut bytes) = (0, 0);
        loop {
            let (at, len) = match step() {
                Err(Error::Missing { at, len }) => (at, len),
                result => return (result.unwrap(), trips, bytes),
            };
            let mut ranges = std::mem::take(&mut *self.told.lock().unwrap());
            ranges.push(at..at + len);
            trips += 1;
            let ranges = rustgis_hdf::coalesce(&ranges, 0, u64::MAX, 0);
            bytes += ranges.iter().map(|r| r.end - r.start).sum::<u64>();
            self.held.lock().unwrap().extend(ranges);
        }
    }
}

impl Source for Remote {
    fn len(&self) -> Option<u64> {
        Some(self.bytes.len() as u64)
    }

    fn read(&self, at: u64, len: usize) -> Result<Cow<'_, [u8]>> {
        if at + len as u64 > self.bytes.len() as u64 || self.has(&(at..at + len as u64)) {
            return self.bytes.read(at, len);
        }
        Err(Error::Missing { at, len: len as u64 })
    }

    fn prepare(&self, ranges: &[Range<u64>]) -> Result<()> {
        let missing: Vec<_> = ranges.iter().filter(|r| self.listens && !self.has(r)).cloned().collect();
        let Some(first) = missing.first().cloned() else { return Ok(()) };
        *self.told.lock().unwrap() = missing;
        Err(Error::Missing { at: first.start, len: first.end - first.start })
    }
}

fn many_chunks(rows: u16) -> Vec<u8> {
    chunks_of(rows, 400, 20)
}

/// A dataset of `rows` rows of `columns` bytes, each a chunk packed as run lengths: 130 times the
/// row's number, 130 times 7 and then noise. Its blocks of descriptors list `listed` elements.
fn chunks_of(rows: u16, columns: u32, listed: usize) -> Vec<u8> {
    let mut random = Random(5);
    // The elements in the order of the file, with what each holds.
    let mut elements: Vec<(u16, u16, Vec<u8>)> = vec![(30, 1, vec![0; 92])];
    for row in 0..rows {
        let mut noise = vec![0_u8; columns as usize - 100 + random.below(60) as usize];
        noise.iter_mut().for_each(|b| *b = random.below(256) as u8);
        // One run of one value, then others as they are.
        let mut packed = vec![255, (row % 251) as u8, 255, 7];
        noise.chunks(128).for_each(|part| {
            packed.push(part.len() as u8 - 1);
            packed.extend(part);
        });
        let [high, low] = (row + 2).to_be_bytes();
        elements.push((0x4000 | 61, row + 2, [&[0, 3, 0, 0], &columns.to_be_bytes()[..], &[high, low, 0, 0, 0, 1]].concat()));
        elements.push((40, row + 2, packed));
    }
    let text = |text: &str| [&(text.len() as u16).to_be_bytes(), text.as_bytes()].concat();
    // The table of chunks: a row and a column, a tag and a reference number.
    let class = "_HDF_CHK_TBL_0";
    let mut table = [&[0, 0][..], &u32::from(rows).to_be_bytes(), &[0, 12, 0, 3], &[0, 24, 0, 23, 0, 23], &[0, 8, 0, 2, 0, 2]].concat();
    table.extend([0, 0, 0, 8, 0, 10, 0, 2, 0, 1, 0, 1]);
    [text("origin"), text("chk_tag"), text("chk_ref"), text("table"), text(class)].iter().for_each(|t| table.extend(t));
    table.extend([0, 0, 0, 0, 0, 3, 0, 0, 0]);
    let places = (0..rows).flat_map(|row| [&u32::from(row).to_be_bytes()[..], &[0; 4], &[0, 61], &(row + 2).to_be_bytes()].concat());
    elements.push((1963, 9000, places.collect()));
    elements.push((1962, 9000, table));
    // The dataset, as one from before Vgroups.
    let mut special =
        [&[0, 5, 0, 0, 0, 71, 0, 0, 0, 0, 3][..], &(u32::from(rows) * columns).to_be_bytes(), &columns.to_be_bytes()].concat();
    special.extend([0, 0, 0, 1, 0x07, 0xaa, 0x23, 0x28, 0, 0, 0, 0, 0, 0, 0, 2]);
    for (len, chunk) in [(u32::from(rows), 1_u32), (columns, columns)] {
        special.extend([1_u32, len, chunk].iter().flat_map(|n| n.to_be_bytes()));
    }
    special.extend([0, 0, 0, 1, 0, 0, 3, 0, 0, 0, 4, 0, 0, 0, 1]);
    elements.push((0x4000 | 702, 9001, special));
    elements.push((106, 9002, vec![1, 21, 8, 1]));
    elements.push((701, 9001, [&[0, 2][..], &u32::from(rows).to_be_bytes(), &columns.to_be_bytes(), &[0, 106, 0x23, 0x2a]].concat()));
    elements.push((720, 9001, [701_u16, 9001, 702, 9001].iter().flat_map(|n| n.to_be_bytes()).collect()));
    let mut file = vec![0x0e, 3, 0x13, 1];
    let blocks = elements.chunks(listed);
    let last = blocks.len() - 1;
    for (n, block) in blocks.enumerate() {
        let mut at = file.len() + 6 + 12 * listed;
        let end = at + block.iter().map(|e| e.2.len()).sum::<usize>();
        file.extend((listed as u16).to_be_bytes());
        file.extend((if n == last { 0 } else { end as u32 }).to_be_bytes());
        for (tag, reference, bytes) in block {
            file.extend([tag.to_be_bytes(), reference.to_be_bytes()].concat());
            file.extend([(at as u32).to_be_bytes(), (bytes.len() as u32).to_be_bytes()].concat());
            at += bytes.len();
        }
        file.extend([0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0].repeat(listed - block.len()));
        block.iter().for_each(|e| file.extend(&e.2));
    }
    file
}

#[test]
fn a_long_directory_takes_few_round_trips() {
    // 401 blocks of descriptors.
    let data = many_chunks(4000);
    let src = Remote { bytes: data.clone(), listens: true, held: Mutex::default(), told: Mutex::default() };
    let (file, trips, bytes) = src.run(|| File::open(&src));
    assert!(trips < 10 && bytes < data.len() as u64, "opened in {trips} round trips, {bytes} bytes of {}", data.len());
    let whole = File::open(&data).unwrap();
    let described = |f: &File| format!("{:?} {:?} {:?} {:?}", f.variables, f.groups, f.dimensions, f.notes);
    assert_eq!(described(&file), described(&whole));
    let variable = file.variables.iter().position(|v| v.shape == [4000, 400]).unwrap();
    let window = Selection::new(vec![1500, 100], vec![90, 300]);
    let (values, trips, _) = src.run(|| file.read(&src, variable, &window, &Control::default()));
    assert!(trips <= 3, "read in {trips} round trips");
    assert_eq!(values, whole.read(&data, variable, &window, &Control::default()).unwrap());
    let Values::UByte(values) = values else { panic!("not bytes") };
    assert_eq!((values.len(), values[0], values[89 * 300]), (27_000, (1500 % 251) as u8, (1589 % 251) as u8));
    // Damage to the directory gives what it does without a network.
    let mut random = Random(9);
    let data = many_chunks(2800);
    assert!(data.len() > 1 << 20, "a small file is fetched whole");
    for _ in 0..40 {
        let mut data = data.clone();
        let block = random.below(data.len() as u64 - 400) as usize;
        // The next start of a block, or some other byte.
        let block = (block..data.len() - 6).find(|&at| data[at..at + 2] == [0, 20]).unwrap_or(block);
        let at = block + random.below(20) as usize;
        data[at] = random.below(256) as u8;
        let opened = |src: &dyn Source| match File::open(src) {
            Err(missing @ Error::Missing { .. }) => Err(missing),
            other => Ok(other.map(|f| described(&f))),
        };
        let src = Remote { bytes: data.clone(), listens: true, held: Mutex::default(), told: Mutex::default() };
        assert_eq!(src.run(|| opened(&src)).0, opened(&data).unwrap(), "byte {at}");
    }
    let data = many_chunks(4000);
    // One that gets a range at a time isn't made to get guesses: a round trip a block and few more.
    let src = Remote { bytes: data, listens: false, held: Mutex::default(), told: Mutex::default() };
    let (_, trips, bytes) = src.run(|| File::open(&src));
    assert!(trips < 440 && bytes < 300_000, "{trips} round trips, {bytes} bytes");
}

#[test]
fn a_directory_among_tiny_chunks_takes_few_round_trips() {
    // 8,000 blocks, a few hundred bytes apart. The places to search overlapped and used up what may be
    // asked for, and every round went through all blocks: hundreds of round trips, and minutes.
    let data = chunks_of(16000, 110, 4);
    assert!(data.len() > 1 << 20, "a small file is fetched whole");
    let src = Remote { bytes: data, listens: true, held: Mutex::default(), told: Mutex::default() };
    let (file, trips, _) = src.run(|| File::open(&src));
    assert!(trips <= 10, "opened in {trips} round trips");
    let whole = File::open(&src.bytes).unwrap();
    assert_eq!(format!("{:?}", file.variables), format!("{:?}", whole.variables));
}

#[test]
fn a_directory_among_large_chunks_takes_few_round_trips() {
    // 100 blocks, about 400 KB apart, so that no header of a chunk is near most places.
    let data = chunks_of(500, 80_000, 10);
    let src = Remote { bytes: data, listens: true, held: Mutex::default(), told: Mutex::default() };
    let (file, trips, bytes) = src.run(|| File::open(&src));
    assert!(trips <= 15 && bytes < 10_000_000, "opened in {trips} round trips, {bytes} bytes of {}", src.bytes.len());
    let whole = File::open(&src.bytes).unwrap();
    assert_eq!(format!("{:?}", file.variables), format!("{:?}", whole.variables));
}

#[test]
fn texts_that_overlap_cannot_fill_the_memory() {
    // 2,000 descriptions of the file, all in the same 2 MB.
    let (count, len) = (2000_u16, 2_000_000_u32);
    let mut data = [&[0x0e, 3, 0x13, 1][..], &count.to_be_bytes(), &[0; 4]].concat();
    for n in 0..count {
        data.extend([101_u16.to_be_bytes(), (n + 1).to_be_bytes()].concat());
        data.extend([(6 + 4 + 12 * u32::from(count)).to_be_bytes(), len.to_be_bytes()].concat());
    }
    data.resize(data.len() + len as usize, b'a');
    let file = File::open(&data).unwrap();
    let kept: usize = file.groups[0].attributes.iter().map(|a| a.values.len()).sum();
    assert!(kept > 0 && kept < 20 << 20, "{kept} bytes");
    assert!(file.notes.iter().any(|n| n.to_string().contains("overlap")), "{:?}", file.notes.first());
}

/// Opens a file and reads everything in it, whatever comes of it.
fn try_all(data: &[u8]) {
    let data = &data.to_vec();
    let control = Control { max_bytes: 1 << 24, ..Control::default() };
    if let Ok(file) = File::open(data) {
        for (variable, described) in file.variables.iter().enumerate() {
            let _ = file.read(data, variable, &Selection::all(&described.shape), &control);
            let start: Vec<u64> = described.shape.iter().map(|n| n / 2).collect();
            let count = described.shape.iter().zip(&start).map(|(n, start)| (n - start).min(3)).collect();
            let _ = file.read(data, variable, &Selection::new(start, count), &control);
        }
        let _ = Eos::read(data, &file);
    }
}

#[test]
fn damaged_files_are_errors() {
    let rounds: u64 = std::env::var("HDF_ROUNDS").ok().and_then(|n| n.parse().ok()).unwrap_or(1);
    for name in FILES {
        let whole = hdf(name);
        let mut random = Random(1234 + rounds);
        for _ in 0..150 * rounds {
            let mut data = whole.clone();
            for _ in 0..1 + random.below(6) {
                let at = random.below(data.len() as u64) as usize;
                let value = [0, 1, 0x7f, 0x80, 0xff, random.below(256) as u8][random.below(6) as usize];
                let run = if random.below(4) == 0 { 4 } else { 1 };
                data.iter_mut().skip(at).take(run).for_each(|b| *b = value);
            }
            if random.below(5) == 0 {
                data.truncate(random.below(data.len() as u64) as usize);
            }
            try_all(&data);
        }
        // Every byte of the directory in turn: that is where most of the harm is.
        for at in (4..whole.len().min(700)).chain(whole.len().saturating_sub(1500)..whole.len()).step_by(if rounds > 1 { 1 } else { 5 }) {
            let mut data = whole.clone();
            data[at] ^= 0xff;
            try_all(&data);
        }
    }
}
