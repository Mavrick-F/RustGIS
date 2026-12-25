use std::borrow::Cow;
use std::ops::Range;
use std::sync::Mutex;

use super::cf::{self, Axis, Calendar, Date, Packing, Time};
use super::*;
use crate::hdf5::Selection;
use crate::{Control, Error, Result, Source, filters};

mod files;

const ALL: [(usize, &str); 5] = [files::ONE, files::MANY, files::DATA, files::FOUR, files::PLAIN];

fn bytes((len, packed): (usize, &str)) -> Vec<u8> {
    let digit = |c: u8| (c as char).to_digit(16).unwrap() as u8;
    let packed: Vec<u8> = packed.as_bytes().chunks(2).map(|p| digit(p[0]) << 4 | digit(p[1])).collect();
    filters::apply(1, &[], packed.into(), len, len).unwrap().into_owned()
}

fn all(file: &File, src: &dyn Source, name: &str) -> Values {
    let i = file.find_variable(name).unwrap();
    file.read(src, i, &Selection::all(&file.variables[i].shape), &Control::default()).unwrap()
}

fn part(file: &File, src: &dyn Source, name: &str, start: &[u64], count: &[u64], step: &[u64]) -> Result<Values> {
    let selection = Selection { start: start.to_vec(), count: count.to_vec(), step: step.to_vec() };
    file.read(src, file.find_variable(name).unwrap(), &selection, &Control::default())
}

#[test]
fn reads_every_classic_format() {
    for (packed, format) in [(files::ONE, Format::Classic), (files::MANY, Format::Offset64), (files::DATA, Format::Data64)] {
        let data = bytes(packed);
        let file = File::open(&data).unwrap();
        assert_eq!(file.format, format);
        assert_eq!(file.notes, Vec::<String>::new());
        assert_eq!(file.groups[0].attribute("title").unwrap().text().unwrap(), "A test");
        assert_eq!(file.groups[0].attribute("numbers"), Some(&Values::Short(vec![1, 2, 3])));
        assert_eq!(file.dimensions[0], Dimension { name: "time".into(), len: 4, unlimited: true, group: 0 });
        assert_eq!(all(&file, &data, "odd"), Values::Byte((-6..6).collect()));
        if format == Format::Classic {
            continue;
        }
        assert_eq!(all(&file, &data, "grid"), Values::Int((0..15).map(|n| n * 1000 - 7).collect()));
        assert_eq!(all(&file, &data, "time"), Values::Double(vec![0.0, 0.5, 1.0, 1.5]));
        assert_eq!(all(&file, &data, "v"), Values::Float((0..60_u8).map(|n| f32::from(n) / 4.0).collect()));
        assert_eq!(all(&file, &data, "name").text().unwrap(), "northeast south");
        let wanted = |t, y, x| f32::from((t * 15 + y * 5 + x) as u8) / 4.0;
        let steps = part(&file, &data, "v", &[1, 0, 1], &[2, 2, 2], &[2, 2, 3]).unwrap();
        let expected = [1, 3].iter().flat_map(|&t| [(t, 0, 1), (t, 0, 4), (t, 2, 1), (t, 2, 4)]);
        assert_eq!(steps, Values::Float(expected.map(|(t, y, x)| wanted(t, y, x)).collect()));
        assert_eq!(part(&file, &data, "v", &[4, 0, 0], &[0, 3, 5], &[]), Ok(Values::Float(vec![])));
        for (start, count) in [([0, 0, 0], [5, 1, 1]), ([4, 0, 0], [1, 1, 1]), ([0, 0, u64::MAX], [1, 1, 2])] {
            assert!(matches!(part(&file, &data, "v", &start, &count, &[]), Err(Error::Format(_))));
        }
    }
    let data = bytes(files::DATA);
    let big = all(&File::open(&data).unwrap(), &data, "big");
    assert_eq!(big, Values::UInt64((0..5).map(|n| (1 << 63) + n).collect()));
}

/// A file still being written says so in place of its number of records.
#[test]
fn counts_the_records_of_an_unfinished_file() {
    for (packed, len) in [(files::ONE, 4), (files::MANY, 4), (files::DATA, 8)] {
        let mut data = bytes(packed);
        data[4..4 + len].fill(0xff);
        let file = File::open(&data).unwrap();
        assert_eq!(file.dimensions[0].len, 4);
        assert_eq!(all(&file, &data, "odd"), Values::Byte((-6..6).collect()));
    }
}

/// Values a file ends before are 0, as NetCDF's library reads them: a file may end early because
/// they were never written. The file says so when it is opened, and so does each read.
#[test]
fn says_when_a_classic_file_ends_early() {
    let mut data = bytes(files::MANY);
    data.truncate(data.len() - 40);
    let file = File::open(&data).unwrap();
    assert_eq!(file.notes.len(), 1, "{:?}", file.notes);
    let v = file.variables.iter().position(|v| v.name == "v").unwrap();
    let read = |start: Vec<u64>, count: Vec<u64>| {
        let window = Selection::new(start, count);
        assert!(file.plan(&data, v, &window).unwrap().iter().all(|r| r.end <= data.len() as u64));
        file.read_with(&data, None, v, &window, &Control::default()).unwrap()
    };
    let (Values::Float(values), notes) = read(vec![0, 0, 0], vec![4, 3, 5]) else { panic!("not floats") };
    assert_eq!(values.iter().rev().take_while(|&&v| v == 0.0).count(), 10);
    assert!(notes.len() == 1 && notes[0].starts_with("10 values are 0"), "{notes:?}");
    assert_eq!(read(vec![0, 0, 0], vec![1, 3, 5]).1, Vec::<String>::new());
    let mut newer = bytes(files::MANY);
    newer[3] = 9;
    assert!(File::open(&newer).is_err());
}

#[test]
fn reads_netcdf4() {
    let data = bytes(files::FOUR);
    let file = File::open(&data).unwrap();
    assert_eq!((file.format, file.notes.len()), (Format::NetCdf4, 0));
    let names: Vec<_> = file.variables.iter().map(|v| v.path.as_str()).collect();
    assert_eq!(names, ["lat", "lon", "v", "crs", "g/label", "g/e", "g/p", "g/l"]);
    let sizes: Vec<_> = file.dimensions.iter().map(|d| (d.name.as_str(), d.len, d.unlimited)).collect();
    assert_eq!(sizes, [("time", 2, true), ("lat", 2, false), ("lon", 3, false)]);
    let v = &file.variables[2];
    assert_eq!((v.dimensions.as_slice(), v.chunk_shape.as_deref()), (&[0, 1, 2][..], Some(&[1, 2, 3][..])));
    let attributes: Vec<_> = v.attributes.iter().map(|a| a.name.as_str()).collect();
    assert_eq!(attributes, ["_FillValue", "scale_factor", "grid_mapping", "coordinates", "names"]);
    assert_eq!(v.attribute("names"), Some(&Values::String(vec![Some("a".into()), Some("b".into())])));
    assert_eq!(all(&file, &data, "v"), Values::Short((0..12).collect()));
    assert_eq!(part(&file, &data, "v", &[0, 1, 0], &[2, 1, 2], &[1, 1, 2]), Ok(Values::Short(vec![3, 5, 9, 11])));
    assert_eq!(all(&file, &data, "g/label"), Values::String(vec![Some("één".into()), Some("two".into())]));
    let kinds: Vec<_> = file.types.iter().map(|t| (t.name.as_str(), t.named)).collect();
    assert_eq!(kinds, [("color", true), ("pair", true), ("list", true)]);
    let Values::User(lists) = all(&file, &data, "g/l") else { panic!("not lists") };
    assert_eq!(lists.len(), 2);
}

/// HDF5 files from other programs have no names for their dimensions.
#[test]
fn makes_up_dimensions_as_netcdf_does() {
    let data = bytes(files::PLAIN);
    let file = File::open(&data).unwrap();
    let names = |name: &str| -> Vec<_> {
        let v = &file.variables[file.find_variable(name).unwrap()];
        v.dimensions.iter().map(|&d| file.dimensions[d].name.as_str()).collect()
    };
    assert_eq!(names("a"), ["phony_dim_1", "phony_dim_2"]);
    assert_eq!(names("b"), ["phony_dim_2", "phony_dim_3"]);
    assert_eq!(names("s/c"), ["phony_dim_0"]);
}

/// Holds only the ranges asked for so far, and notes what is read.
struct Fetched<'a> {
    whole: &'a [u8],
    held: Vec<Range<u64>>,
    wanted: Mutex<Vec<Range<u64>>>,
    read: Mutex<Vec<Range<u64>>>,
}

impl Fetched<'_> {
    /// Runs a step again after each fetch, and gives its result and how many fetches it took.
    fn finish<T>(&mut self, run: impl Fn(&Self) -> Result<T>) -> (T, usize) {
        for fetches in 0..100 {
            match run(self) {
                Err(Error::Missing { at, len }) => {
                    let mut wanted = std::mem::take(&mut *self.wanted.lock().unwrap());
                    if wanted.is_empty() {
                        wanted.push(at..(at + len).min(self.whole.len() as u64));
                    }
                    self.held.extend(wanted);
                }
                done => return (done.unwrap(), fetches),
            }
        }
        panic!("it never has enough");
    }
}

impl Source for Fetched<'_> {
    fn len(&self) -> Option<u64> {
        Some(self.whole.len() as u64)
    }

    fn read(&self, at: u64, len: usize) -> Result<Cow<'_, [u8]>> {
        let end = at + len as u64;
        if end > self.whole.len() as u64 {
            return Err(Error::Truncated { at });
        }
        if !self.held.iter().any(|r| r.start <= at && end <= r.end) && len > 0 {
            return Err(Error::Missing { at, len: len as u64 });
        }
        self.read.lock().unwrap().push(at..end);
        self.whole.read(at, len)
    }

    fn prepare(&self, ranges: &[Range<u64>]) -> Result<()> {
        let held = |r: &&Range<u64>| !self.held.iter().any(|h| h.start <= r.start && r.end <= h.end);
        let missing: Vec<_> = ranges.iter().filter(|r| !r.is_empty()).filter(held).cloned().collect();
        let first = missing.first().map(|r| Error::Missing { at: r.start, len: r.end - r.start });
        *self.wanted.lock().unwrap() = missing;
        first.map_or(Ok(()), Err)
    }
}

/// Over a network a file opens and reads with a few requests, and a read takes only the bytes
/// its plan names.
#[test]
fn reads_only_the_planned_ranges() {
    for packed in ALL {
        let whole = bytes(packed);
        let mut src = Fetched { whole: &whole, held: Vec::new(), wanted: Mutex::default(), read: Mutex::default() };
        let (file, fetches) = src.finish(|src| File::open(src));
        assert!(fetches <= 2, "{fetches} requests to open");
        let own = File::open(&whole).unwrap();
        for (i, v) in file.variables.iter().enumerate() {
            let selection = Selection::new(vec![0; v.shape.len()], v.shape.iter().map(|&n| n.div_ceil(2)).collect());
            let plan = src.finish(|src| file.plan(src, i, &selection)).0;
            src.held.clear();
            src.read.lock().unwrap().clear();
            let (values, fetches) = src.finish(|src| file.read(src, i, &selection, &Control::default()));
            assert_eq!(values, own.read(&whole, i, &selection, &Control::default()).unwrap(), "{}", v.path);
            assert!(fetches <= 3, "{fetches} requests to read {}", v.path);
            if matches!(file.format, Format::Classic | Format::Offset64 | Format::Data64) {
                let read = src.read.lock().unwrap();
                assert!(read.iter().all(|r| plan.iter().any(|p| p.start <= r.start && r.end <= p.end)), "{}", v.path);
                let size: u64 = plan.iter().map(|r| r.end - r.start).sum();
                let made = selection.count.iter().product::<u64>() * v.datatype.size() as u64;
                // One range over close values a step apart beats a request for each.
                assert!(size <= made.max(8) * 10, "{size} bytes for {made} of {}", v.path);
            }
        }
    }
}

/// Damaged files give errors or other values, never a panic or more memory than allowed.
#[test]
fn survives_damaged_files() {
    let mut state = 0x9e37_79b9_7f4a_7c15_u64;
    let mut random = move |below: usize| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state >> 8) as usize % below.max(1)
    };
    let control = Control { max_bytes: 1 << 16, ..Control::default() };
    for packed in ALL {
        let whole = bytes(packed);
        for round in 0..1500 {
            let mut data = whole.clone();
            for _ in 0..1 + random(4) {
                let at = random(if whole.len() < 2000 { whole.len() / 2 } else { whole.len() });
                data[at] = [0, 0xff, 1, random(256) as u8][random(4)];
            }
            if round % 10 == 0 {
                data.truncate(random(whole.len()));
            }
            let Ok(file) = File::open(&data) else { continue };
            for (i, v) in file.variables.iter().enumerate() {
                let few = Selection::new(vec![0; v.shape.len()], v.shape.iter().map(|&n| n.min(3)).collect());
                let _ = file.plan(&data, i, &few);
                if let Ok(values) = file.read(&data, i, &few, &control) {
                    assert_eq!(values.len() as u64, few.count.iter().product::<u64>());
                }
                let _ = (Packing::of(v), cf::axis(v), cf::flags(v), Time::of(v).and_then(|t| t.date(1e300)));
                let _ = (cf::coordinates(&file, i), cf::grid_mappings(&file, i), cf::bounds(&file, i));
            }
        }
    }
}

fn variable(datatype: Type, attributes: &[(&str, Values)]) -> Variable {
    let attributes =
        attributes.iter().map(|(name, values)| Attribute { name: (*name).into(), values: values.clone(), datatype: Type::Double });
    Variable {
        name: "v".into(),
        path: "v".into(),
        group: 0,
        dimensions: vec![],
        shape: vec![],
        datatype,
        attributes: attributes.collect(),
        chunk_shape: None,
        filters: vec![],
        foreign: false,
        file: None,
    }
}

fn text(text: &str) -> Values {
    Values::Char(text.as_bytes().to_vec())
}

#[test]
fn unpacks_values() {
    let same = |v: &Variable, stored: Values, expected: &[f64]| {
        let got = Packing::of(v).unpack(&stored).unwrap();
        let is_same = |(a, b): (&f64, &f64)| a == b || a.is_nan() && b.is_nan();
        assert!(got.len() == expected.len() && got.iter().zip(expected).all(is_same), "{got:?} is not {expected:?}");
    };
    let none = f64::NAN;
    let packed = [("scale_factor", Values::Double(vec![0.5])), ("add_offset", Values::Double(vec![10.0]))];
    // The default fill value counts, but not for bytes.
    same(&variable(Type::Short, &packed), Values::Short(vec![0, 3, -32767]), &[10.0, 11.5, none]);
    same(&variable(Type::Byte, &[]), Values::Byte(vec![-127, 5]), &[-127.0, 5.0]);
    let mut attributes = packed.to_vec();
    attributes.push(("_FillValue", Values::Short(vec![-1])));
    attributes.push(("missing_value", Values::Short(vec![-2, -3])));
    attributes.push(("valid_range", Values::Short(vec![0, 100])));
    same(&variable(Type::Short, &attributes), Values::Short(vec![-1, -2, -3, 100, 101, -32767]), &[none, none, none, 60.0, none, none]);
    // GOES keeps unsigned numbers in signed ones.
    let unsigned = [("_Unsigned", text("true")), ("_FillValue", Values::Short(vec![-1])), ("valid_range", Values::Short(vec![0, -6]))];
    same(&variable(Type::Short, &unsigned), Values::Short(vec![-1, -2, -6, 7]), &[none, none, 65530.0, 7.0]);
    // A range in the type of the scale is of the values after it.
    let mut attributes = packed.to_vec();
    attributes.push(("valid_max", Values::Double(vec![20.0])));
    same(&variable(Type::Short, &attributes), Values::Short(vec![20, 21]), &[20.0, none]);
    // A missing value in 64 bits is the 32-bit one nearest to it.
    let missing = [("missing_value", Values::Double(vec![1e20]))];
    same(&variable(Type::Float, &missing), Values::Float(vec![1e20, 2.0, f32::NAN]), &[none, 2.0, none]);
    assert!(Packing::of(&variable(Type::Byte, &[])).is_plain());
}

#[test]
fn finds_what_locates_a_variable() {
    let data = bytes(files::FOUR);
    let file = File::open(&data).unwrap();
    let found = cf::coordinates(&file, 2);
    assert_eq!(found.dimensions, [(None, None), (Some(0), Some(Axis::Latitude)), (Some(1), Some(Axis::Longitude))]);
    assert_eq!((found.others, found.unknown), (vec![(4, None)], vec![]));
    let mapping = &cf::grid_mappings(&file, 2)[0];
    assert_eq!((mapping.variable, mapping.name.as_str(), mapping.wkt.as_ref()), (3, "latitude_longitude", None));
    let with = |name, value| cf::axis(&variable(Type::Double, &[(name, text(value))]));
    assert_eq!(with("standard_name", "projection_x_coordinate"), Some(Axis::X));
    assert_eq!(with("units", "hours since 1900-01-01"), Some(Axis::Time));
    assert_eq!(with("positive", "Down"), Some(Axis::Vertical));
    assert_eq!(with("units", "K"), None);
    assert_eq!(cf::even_spacing(&[1.0, 1.25, 1.5]), Some((1.0, 0.25)));
    assert_eq!(cf::even_spacing(&[1.0, 1.3, 1.5]), None);
    let states = [("flag_meanings", text("clear cloudy")), ("flag_values", Values::Byte(vec![0, 1]))];
    let names: Vec<_> = cf::flags(&variable(Type::Byte, &states)).into_iter().map(|f| (f.meaning, f.value)).collect();
    assert_eq!(names, [("clear".to_owned(), Some(0.0)), ("cloudy".to_owned(), Some(1.0))]);
}

/// The dates are those the Python package cftime gives.
#[test]
fn dates_in_every_calendar() {
    let date = |units: &str, calendar: &str, value: f64| {
        let time = Time::parse(units, Some(calendar)).unwrap();
        let date = time.date(value).unwrap();
        if let Some(back) = time.value(&date) {
            assert!((back - value).abs() <= value.abs() * 1e-12, "{back} is not {value}");
        }
        date.to_string()
    };
    for (units, calendar, value, expected) in [
        ("days since 1850-01-01", "all_leap", 59259.0, "2011-11-29T00:00:00"),
        ("days since 1582-10-04", "standard", 1.0, "1582-10-15T00:00:00"),
        ("days since 1582-10-04", "proleptic_gregorian", 1.0, "1582-10-05T00:00:00"),
        ("days since 1582-10-04", "julian", 11.0, "1582-10-15T00:00:00"),
        ("days since 2000-02-28", "noleap", 1.0, "2000-03-01T00:00:00"),
        ("days since 2000-02-28", "360_day", 2.5, "2000-02-30T12:00:00"),
        ("days since 1900-02-28", "gregorian", 1.0, "1900-03-01T00:00:00"),
        ("days since 1900-02-28", "julian", 1.0, "1900-02-29T00:00:00"),
        ("days since 0001-01-01", "standard", 730_121.0, "2000-01-01T00:00:00"),
        ("hours since 1900-1-1 00:00:0.0", "standard", 1_081_188.0, "2023-05-05T12:00:00"),
        ("seconds since 2000-01-01 12:00:00", "standard", 757_382_456.5, "2024-01-01T12:00:56.5"),
        ("seconds since 1992-10-8 15:15:42.5 -6:00", "standard", 0.0, "1992-10-08T21:15:42.5"),
        ("days since 1978-01-01T12:00:00Z", "standard", -1.0 / 3.0, "1978-01-01T04:00:00"),
    ] {
        assert_eq!(date(units, calendar, value), expected, "{value} {units} in {calendar}");
    }
    let time = Time::parse("months since 2000-01-31", None).unwrap();
    assert_eq!(time.date(1.0).unwrap().to_string(), "2000-02-29T00:00:00");
    assert_eq!(time.date(-1.0).unwrap().to_string(), "1999-12-31T00:00:00");
    for units in ["K", "days", "days since", "days since 2001-02-29", "days since 2000-13-01", "furlongs since 2000-01-01", "m s-1"] {
        assert_eq!(Time::parse(units, None), None, "{units}");
    }
    assert_eq!(Time::parse("days since 2000-01-01", Some("mayan")), None);
    for value in [f64::NAN, f64::INFINITY, 1e300, -1e300] {
        assert_eq!(time.date(value), None);
        assert_eq!(Time::parse("days since 2000-01-01", None).unwrap().date(value), None);
    }
    let far = Date { year: i64::MAX, month: 1, day: 1, hour: 0, minute: 0, second: 0, nanosecond: 0 };
    assert_eq!(Time::parse("days since 2000-01-01", None).unwrap().value(&far), None);
    assert_eq!(Calendar::Standard.days_in_month(1900, 2), 28);
}

/// What NetCDF's library makes of types that aren't its own, as `ncdump` shows.
#[test]
fn types_of_plain_hdf5() {
    let bytes = bytes(files::ODD);
    let file = File::open(&bytes).unwrap();
    let by_name = |name: &str| file.variables.iter().position(|v| v.name == name).unwrap();
    let eight = by_name("a_eight");
    assert_eq!(file.variables[eight].datatype, Type::Byte);
    assert_eq!(file.read(&bytes, eight, &Selection::all(&[2]), &Control::default()), Ok(Values::Byte(vec![-3, 100])));
    // Its type is named after it, too late for NetCDF's library.
    assert!(file.variables[by_name("b_early")].foreign);
    assert!(matches!(file.variables[by_name("z_late")].datatype, Type::User(_)));
    // Mostly chunks that were never written.
    let fill = by_name("fill");
    let window = Selection::new(vec![69_998], vec![4]);
    assert_eq!(file.read(&bytes, fill, &window, &Control::default()), Ok(Values::Int(vec![7, 7, 1, 7])));
    let little = Control { max_bytes: 1 << 20, ..Control::default() };
    assert!(matches!(file.read(&bytes, fill, &Selection::all(&[1 << 20]), &little), Err(Error::TooLarge(_))));
}

#[test]
fn a_virtual_dataset_and_its_other_file() {
    let (bytes, other) = (bytes(files::WHOLE), One(bytes(files::PART)));
    let file = File::open_with(&bytes, Some(&other)).unwrap();
    assert_eq!(file.variables[0].shape, [2, 3]);
    let all = Selection::all(&[2, 3]);
    let (values, notes) = file.read_with(&bytes, Some(&other), 0, &all, &Control::default()).unwrap();
    assert_eq!((values, notes), (Values::Int64((0..6).collect()), vec![]));
    // Without the other file nothing passes for its values in silence.
    let alone = File::open(&bytes).unwrap();
    let shape = alone.variables[0].shape.clone();
    let read = alone.read_with(&bytes, None, 0, &Selection::all(&shape), &Control::default());
    assert!(!alone.notes.is_empty() || read.is_err() || read.is_ok_and(|(_, notes)| !notes.is_empty()));
}

/// The other file the test files lead to.
struct One(Vec<u8>);

impl Files for One {
    fn open(&self, name: &str) -> Result<Option<&dyn Source>> {
        Ok((name == "part.h5").then_some(&self.0 as &dyn Source))
    }
}

#[test]
fn follows_links_to_other_files() {
    let (data, other) = (bytes(files::LINKS), One(bytes(files::PART)));
    let file = File::open_with(&data, Some(&other)).unwrap();
    assert_eq!(file.notes, ["links to other files left out: 1, the first is \"gone\""]);
    let far = file.variables.iter().position(|v| v.path == "far/d").unwrap();
    assert_eq!((file.variables[far].file.as_deref(), &file.variables[far].shape), (Some("part.h5"), &vec![2, 3]));
    let window = Selection::new(vec![1, 0], vec![1, 3]);
    let read = |files| file.read_with(&data, files, far, &window, &Control::default());
    assert_eq!(read(Some(&other)).unwrap().0, Values::Int64(vec![3, 4, 5]));
    assert!(matches!(read(None), Err(Error::Unsupported(message)) if message.contains("part.h5")));
    let alone = File::open(&data).unwrap();
    assert_eq!(alone.notes, ["links to other files left out: 3, the first is \"chain\""]);
    // One link leads to the next.
    let chain = file.variables.iter().find(|v| v.path == "chain").unwrap();
    assert_eq!((chain.file.as_deref(), &chain.shape), (Some("part.h5"), &vec![2, 3]));
    // Its name is almost what marks a dimension with no variable.
    assert!(file.variables.iter().any(|v| v.name == "near"));
    // Of several scales, the last names the dimension.
    let two = file.variables.iter().find(|v| v.name == "two").unwrap();
    assert_eq!(file.dimensions[two.dimensions[0]].name, "b");
}

/// Along an unlimited dimension another variable made longer.
#[test]
fn values_nobody_wrote_of_the_files_own_types() {
    let data = bytes(files::UNSET);
    let file = File::open(&data).unwrap();
    let pair =
        Value::Compound(vec![("a".into(), Value::Integer(0)), ("b".into(), Value::List(vec![Value::Float(0.0), Value::Float(0.0)]))]);
    for (name, value) in [("c", pair), ("e", Value::Enum(255, Some("none".into()))), ("l", Value::List(vec![]))] {
        assert_eq!(all(&file, &data, name), Values::User(vec![value; 3]), "{name}");
    }
}

#[test]
fn an_attribute_shorter_than_its_shape_is_left_out_alone() {
    let mut data = bytes(files::LINKS);
    let name = data.windows(6).position(|w| w == b"short\0").unwrap();
    let len = name + data[name..].windows(8).position(|w| w == 3_u64.to_le_bytes()).unwrap();
    data[len] = 200;
    let file = File::open(&data).unwrap();
    let m = file.variables.iter().find(|v| v.name == "m").unwrap();
    assert_eq!(m.attributes.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(), ["whole"]);
    let note = "attributes left out because the attribute \"short\" is shorter than its shape: 1, the first is \"m:short\"";
    assert!(file.notes.iter().any(|n| n == note), "{:?}", file.notes);
}

/// Eight attributes, then three more once the file was opened again. The order is `ncdump`'s.
#[test]
fn attributes_in_the_order_stored_with_them() {
    let data = bytes(files::ORDER);
    let file = File::open(&data).unwrap();
    let names: Vec<_> = file.attributes().iter().map(|a| a.name.as_str()).collect();
    assert_eq!(names, ["zeta", "alpha", "Q", "m", "long", "b2", "units", "x", "c", "A1", "_z"]);
}

#[test]
fn reads_integers_of_few_digits_in_many_bytes() {
    for (packed, size) in [(files::WIDE_LITTLE, 1000), (files::WIDE_BIG, 20)] {
        let data = bytes(packed);
        let file = File::open(&data).unwrap();
        assert_eq!((file.notes.len(), all(&file, &data, "v")), (0, Values::Int(vec![-5, 3])));
        let file = crate::hdf5::File::open(&data).unwrap();
        let values =
            file.object(&data, "/v").unwrap().dataset(&data).unwrap().read(&data, &Selection::all(&[2]), &Control::default()).unwrap();
        let expected: Vec<u8> = [(251, 255), (3, 0)].iter().flat_map(|&(low, rest)| [vec![low], vec![rest; size - 1]].concat()).collect();
        assert_eq!(values.to_le_bytes().unwrap(), expected);
    }
}
