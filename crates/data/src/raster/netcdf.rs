//! NetCDF, HDF5 and HDF4 files (`.nc`, `.h5`, `.hdf`, …), read by RustGIS's own decoder ([`rustgis_hdf`]) as the
//! stores of arrays a [`zarr::Store`] is: its variables are the store's arrays and pieces of them
//! its chunks, so slices, windows, time series and CF georeferencing are the Zarr reader's.
//!
//! A piece is asked for by the key [`zarr::Array::chunk_key`] gives and is the variable's values,
//! little-endian. [`Reader`] reads one from only the bytes of the file that hold it, saying which
//! it needs, so a file at a web address is read as one on this computer is.

use std::collections::HashMap;
use std::ops::Range;
use std::sync::{Arc, Mutex};

use rustgis_hdf::eos::Eos;
use rustgis_hdf::netcdf::{Attribute, File, Files, Format, Selection, Type, Values, Variable};
use rustgis_hdf::{Control, Error, Source};
use serde_json::{Map, Number, Value};

use super::cog::{self, Gap, Sparse};
use super::zarr::{self, Codec, DType, Kind, Store};
use super::{Crs, Raster};
use crate::loss::Note;
use crate::{DataError, Result};

/// The names these files have. A `.grd` or `.hdf` is also another program's file, so its first bytes
/// tell.
pub const EXTENSIONS: [&str; 5] = ["nc", "nc4", "h5", "hdf5", "he5"];

/// About the most bytes of a piece made of several chunks, or of a variable stored in one run.
const PIECE: u64 = 4 << 20;
/// The most steps of a variable's other dimensions read as bands.
const MAX_BANDS: u64 = 366;
/// The most bytes held of a file at a web address while a slice is read.
const MAX_HELD: u64 = if cfg!(target_arch = "wasm32") { 256 << 20 } else { 1 << 30 };

/// Whether a file name is a NetCDF or HDF5 file's.
pub fn is_name(name: &str) -> bool {
    let ext = std::path::Path::new(name).extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    EXTENSIONS.contains(&ext.as_str())
}

/// Whether a file starting with `bytes` is NetCDF or HDF5.
pub fn is_contents(bytes: &[u8]) -> bool {
    File::is_netcdf(bytes)
}

/// Whether an upload is a NetCDF or HDF5 file: by its name, or a `.grd` or `.hdf` by its contents.
pub fn is_upload(name: &str, bytes: &[u8]) -> bool {
    let lower = name.to_ascii_lowercase();
    is_name(name) || ((lower.ends_with(".grd") || lower.ends_with(".hdf")) && is_contents(bytes))
}

/// Whether `url` is a NetCDF, HDF5 or HDF4 (`.hdf`) file's web address, by its file name: one
/// read by range.
pub fn is_address(url: &str) -> bool {
    let url = url.trim();
    let web = url.split_once("://").is_some_and(|(s, _)| s.eq_ignore_ascii_case("http") || s.eq_ignore_ascii_case("https"));
    let name = url.split(['?', '#']).next().unwrap_or(url);
    web && (is_name(name) || name.to_ascii_lowercase().ends_with(".hdf"))
}

fn fail(e: Error) -> DataError {
    match e {
        Error::Cancelled => DataError::Cancelled,
        Error::Unsupported(why) => DataError::Unsupported(why),
        e => DataError::Format(e.to_string()),
    }
}

/// As [`fail`], for a file read by itself, from an address or an upload: with what to do where its
/// values are in another file, which isn't fetched.
fn fail_alone(e: Error) -> DataError {
    match e {
        Error::Unsupported(why) if why.contains("in another file") || why.contains("in other files") => bad(format!(
            "{why}, and a file read from an address or an upload is read alone: put the files in one folder and add this one from there, with the desktop app or the command line"
        )),
        e => fail(e),
    }
}

fn bad(m: impl Into<String>) -> DataError {
    DataError::Format(m.into())
}

/// The other files a read may take values from, and which of those it asked for were refused.
type Others<'a> = (Option<&'a dyn Files>, &'a dyn Fn() -> Vec<String>);
const ALONE: Others = (None, &Vec::new);

/// An opened file: its model, and as a store.
pub struct Opened {
    file: File,
    store: Store,
    /// Whether the file ends before the values its header places in it, which read as 0.
    cut: bool,
}

/// Whether a classic file is shorter than the values its variables have. (An HDF5 file cut short
/// doesn't open, or the part missing doesn't read.)
fn is_cut(file: &File, src: &dyn Source) -> bool {
    is_classic(file) && src.len().is_some() && file.notes.iter().any(|n| n.contains("the values after its end read as 0"))
}

fn is_classic(file: &File) -> bool {
    matches!(file.format, Format::Classic | Format::Offset64 | Format::Data64)
}

/// Whether `bytes` are a NetCDF file that ends before its values do.
pub fn is_cut_short(bytes: &[u8]) -> bool {
    let src = Held(bytes);
    File::open(&src).is_ok_and(|file| is_cut(&file, &src))
}

/// What a download that ends early is refused with.
pub const CUT_SHORT: &str = "the file is cut short: it ends before the values its header says it holds. Try the download again";

impl Opened {
    fn open(src: &dyn Source, files: Option<&dyn Files>) -> std::result::Result<Opened, Error> {
        let file = File::open_with(src, files)?;
        let (mut store, cut) = (store_of(&file), is_cut(&file, src));
        match Eos::read(src, &file) {
            Ok(Some(eos)) => place_grids(&mut store, &file, &eos),
            Ok(None) => {}
            Err(e @ (Error::Missing { .. } | Error::Cancelled)) => return Err(e),
            Err(e) => store.notes.push(format!("where its HDF-EOS grids lie can't be read: {e}")),
        }
        Ok(Opened { file, store, cut })
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    /// The variables that read as rasters, by the names a layer takes: those on a map first.
    pub fn layers(&self) -> Vec<String> {
        let shown = self.store.variables();
        let readable = shown.iter().filter(|v| v.unsupported().is_none()).map(|v| v.path.clone());
        let (mut placed, other): (Vec<_>, Vec<_>) = readable.partition(|path| zarr::is_placed(&self.store, path));
        placed.extend(other);
        placed
    }

    /// The piece `key` names: its variable, where it starts and how much of it there is.
    fn piece(&self, key: &str) -> Option<(usize, Vec<u64>, Vec<u64>, u64)> {
        let (path, index) = key.rsplit_once('/')?;
        let variable = self.file.find_variable(path)?;
        let array = self.store.arrays.iter().find(|a| a.path == path)?;
        let shape = &array.shape;
        let index: Vec<u64> =
            if shape.is_empty() { Vec::new() } else { index.split('.').map(|i| i.parse().ok()).collect::<Option<_>>()? };
        if index.len() != shape.len() || array.chunks.len() != shape.len() {
            return None;
        }
        let start: Vec<u64> = index.iter().zip(&array.chunks).map(|(i, c)| i.checked_mul(*c)).collect::<Option<_>>()?;
        let count: Vec<u64> = start
            .iter()
            .zip(shape)
            .zip(&array.chunks)
            .map(|((s, n), c)| n.checked_sub(*s).filter(|l| *l > 0).map(|l| l.min(*c)))
            .collect::<Option<_>>()?;
        let values = array.chunks.iter().try_fold(1u64, |a, c| a.checked_mul(*c))?;
        Some((variable, start, count, values))
    }

    /// The bytes of the piece `key`, filled out to a whole one at the variable's edge; `None` for
    /// one there isn't. What the decoder says of them is kept with the store ([`zarr::losses_of`]).
    fn read(&self, src: &dyn Source, (files, refused): Others, key: &str) -> std::result::Result<Option<Vec<u8>>, Error> {
        let Some((variable, start, count, whole)) = self.piece(key) else { return Ok(None) };
        let Some(array) = key.rsplit_once('/').and_then(|(path, _)| self.store.array(path)) else { return Ok(None) };
        let size = array.dtype.size as u64;
        let bytes = whole.checked_mul(size).filter(|n| *n <= zarr::MAX_CHUNK_FILE);
        let bytes = bytes.ok_or_else(|| Error::TooLarge(format!("{}: a chunk of {whole} values is too large to read", array.path)))?;
        let control = Control { threads: crate::threads::max(), ..Control::default() };
        let selection = Selection::new(start, count.clone());
        let (values, mut notes) = self.file.read_with(src, files, variable, &selection, &control)?;
        notes.extend(refused());
        self.store.said.set(key, notes);
        let read = little_endian(&values).ok_or_else(|| Error::Unsupported(format!("{}: its values aren't numbers", array.path)))?;
        if count == array.chunks || count.is_empty() {
            return Ok(Some(read));
        }
        // Past the variable's edge: nothing reads there.
        let mut out = Vec::new();
        out.try_reserve_exact(bytes as usize).map_err(|_| Error::TooLarge("there isn't memory for a chunk".into()))?;
        out.resize(bytes as usize, 0u8);
        copy_box(&mut out, &array.chunks, &read, &count, size as usize);
        Ok(Some(out))
    }
}

/// Copies `from`, a box of `inner` values of `size` bytes, to the start of `to`, one of `outer`.
fn copy_box(to: &mut [u8], outer: &[u64], from: &[u8], inner: &[u64], size: usize) {
    let (Some(&row), Some(&wide)) = (inner.last(), outer.last()) else { return };
    let line = row as usize * size;
    if line == 0 {
        return;
    }
    let rows = inner.len() - 1;
    let mut at = vec![0u64; rows];
    for part in from.chunks_exact(line) {
        let place = at.iter().zip(outer).fold(0u64, |n, (i, o)| n * o + i) * wide * size as u64;
        if let Some(out) = to.get_mut(place as usize..place as usize + line) {
            out.copy_from_slice(part);
        }
        for d in (0..rows).rev() {
            let (Some(i), Some(n)) = (at.get_mut(d), inner.get(d)) else { return };
            *i += 1;
            if *i < *n {
                break;
            }
            *i = 0;
        }
    }
}

/// Each value's bytes, one after another.
fn bytes_of<T: Copy, const N: usize>(values: &[T], bytes: impl Fn(T) -> [u8; N]) -> Vec<u8> {
    let mut out = vec![0u8; values.len().saturating_mul(N)];
    for (b, v) in out.as_chunks_mut::<N>().0.iter_mut().zip(values) {
        *b = bytes(*v);
    }
    out
}

fn little_endian(values: &Values) -> Option<Vec<u8>> {
    Some(match values {
        Values::Byte(v) => bytes_of(v, i8::to_le_bytes),
        Values::UByte(v) => v.clone(),
        Values::Short(v) => bytes_of(v, i16::to_le_bytes),
        Values::UShort(v) => bytes_of(v, u16::to_le_bytes),
        Values::Int(v) => bytes_of(v, i32::to_le_bytes),
        Values::UInt(v) => bytes_of(v, u32::to_le_bytes),
        Values::Int64(v) => bytes_of(v, i64::to_le_bytes),
        Values::UInt64(v) => bytes_of(v, u64::to_le_bytes),
        Values::Float(v) => bytes_of(v, f32::to_le_bytes),
        Values::Double(v) => bytes_of(v, f64::to_le_bytes),
        Values::Char(_) | Values::String(_) | Values::User(_) => return None,
    })
}

fn dtype(t: Type) -> Option<DType> {
    let (kind, size) = match t {
        Type::Byte => (Kind::Int, 1),
        Type::UByte => (Kind::UInt, 1),
        Type::Short => (Kind::Int, 2),
        Type::UShort => (Kind::UInt, 2),
        Type::Int => (Kind::Int, 4),
        Type::UInt => (Kind::UInt, 4),
        Type::Int64 => (Kind::Int, 8),
        Type::UInt64 => (Kind::UInt, 8),
        Type::Float => (Kind::Float, 4),
        Type::Double => (Kind::Float, 8),
        Type::Char | Type::String | Type::User(_) => return None,
    };
    Some(DType { kind, size, little: true })
}

/// An attribute's values as the JSON a Zarr store has them in: one number or text alone, more as
/// a list, a number that isn't finite as text.
fn json_of(values: &Values) -> Option<Value> {
    if let Some(text) = values.text() {
        return Some(Value::String(text.into_owned()));
    }
    let float = |f: f64| Number::from_f64(f).map_or_else(|| Value::String(f.to_string()), Value::Number);
    let list: Vec<Value> = match values {
        Values::Int64(v) => v.iter().map(|n| Value::from(*n)).collect(),
        Values::UInt64(v) => v.iter().map(|n| Value::from(*n)).collect(),
        Values::Byte(v) => v.iter().map(|n| Value::from(*n)).collect(),
        Values::UByte(v) => v.iter().map(|n| Value::from(*n)).collect(),
        Values::Short(v) => v.iter().map(|n| Value::from(*n)).collect(),
        Values::UShort(v) => v.iter().map(|n| Value::from(*n)).collect(),
        Values::Int(v) => v.iter().map(|n| Value::from(*n)).collect(),
        Values::UInt(v) => v.iter().map(|n| Value::from(*n)).collect(),
        Values::String(v) => v.iter().map(|t| t.clone().map_or(Value::Null, Value::String)).collect(),
        Values::Float(v) => v.iter().map(|n| float(f64::from(*n))).collect(),
        Values::Double(v) => v.iter().map(|n| float(*n)).collect(),
        Values::Char(_) | Values::User(_) => return None,
    };
    if list.len() == 1 { list.into_iter().next() } else { Some(Value::Array(list)) }
}

fn attributes(list: &[Attribute]) -> Map<String, Value> {
    list.iter().filter_map(|a| Some((a.name.clone(), json_of(&a.values)?))).collect()
}

/// Whole numbers written signed that stand for ones without a sign (`_Unsigned = "true"`, how
/// classic NetCDF stores them), or the other way round, in `bits` bits.
fn reinterpret(v: &mut Value, bits: u32, unsigned: bool) {
    match v {
        Value::Array(list) => list.iter_mut().for_each(|v| reinterpret(v, bits, unsigned)),
        _ => {
            if let Some(n) = v.as_i64().filter(|_| bits < 64) {
                let wrap = 1i64 << bits;
                if unsigned && n < 0 {
                    *v = Value::from(n + wrap);
                } else if !unsigned && n >= wrap / 2 {
                    *v = Value::from(n - wrap);
                }
            }
        }
    }
}

/// The shape of a variable's pieces: whole numbers of its chunks along its last two dimensions, up
/// to about [`PIECE`] bytes, or runs of a variable stored in one.
fn piece_shape(v: &Variable, size: u64) -> Vec<u64> {
    let room = PIECE / size.max(1);
    let n = v.shape.len();
    match &v.chunk_shape {
        Some(chunk) if chunk.len() == n => {
            let mut piece: Vec<u64> = chunk.iter().map(|c| (*c).max(1)).collect();
            // Pieces of many small chunks, so a large map isn't thousands of them.
            loop {
                let values = piece.iter().fold(1u64, |a, c| a.saturating_mul(*c));
                let grows = (n.saturating_sub(2)..n)
                    .filter(|d| piece.get(*d).zip(v.shape.get(*d)).is_some_and(|(p, s)| p < s))
                    .min_by_key(|d| piece.get(*d).copied().unwrap_or(0));
                match grows.and_then(|d| piece.get_mut(d)) {
                    Some(p) if values.saturating_mul(2) <= room => *p = p.saturating_mul(2),
                    _ => return piece,
                }
            }
        }
        _ => {
            let mut left = room.max(1);
            let mut piece = vec![1u64; n];
            for (p, s) in piece.iter_mut().zip(&v.shape).rev() {
                *p = (*s).max(1).min(left);
                left = if *p >= *s { left / (*s).max(1) } else { 1 }.max(1);
            }
            piece
        }
    }
}

/// The file's variables as a store's arrays.
fn store_of(file: &File) -> Store {
    let mut arrays: Vec<zarr::Array> = Vec::new();
    for v in &file.variables {
        let mut attrs = attributes(&v.attributes);
        let mut kind = dtype(v.datatype);
        let turned = attrs.get("_Unsigned").and_then(Value::as_str).map(str::to_ascii_lowercase);
        if let (Some(d), Some(turned)) = (&mut kind, turned) {
            let unsigned = turned == "true";
            if (d.kind == Kind::Int && unsigned) || (d.kind == Kind::UInt && turned == "false") {
                d.kind = if unsigned { Kind::UInt } else { Kind::Int };
                for k in ["_FillValue", "missing_value", "valid_range", "valid_min", "valid_max"] {
                    if let Some(v) = attrs.get_mut(k) {
                        reinterpret(v, d.size as u32 * 8, unsigned);
                    }
                }
            }
        }
        let dims = v.dimensions.iter().map(|d| file.dimensions.get(*d).map_or_else(String::new, |d| d.name.clone())).collect();
        let codecs = match kind {
            Some(_) => Vec::new(),
            None => vec![Codec::Unsupported(format!("{}: its values are of the type {}, not numbers", v.path, v.datatype.name()))],
        };
        // What a cell never written holds, when the file doesn't say: a byte has none by the
        // NetCDF conventions, and an HDF5 file of another program isn't held to them.
        let unwritten = (!attrs.contains_key("_FillValue") && !v.foreign && v.datatype.size() > 1)
            .then(|| v.datatype.default_fill())
            .flatten()
            .and_then(|f| json_of(&f));
        let dtype = kind.unwrap_or(DType { kind: Kind::UInt, size: 1, little: true });
        let mut array =
            zarr::Array::of_file(v.path.clone(), v.shape.clone(), piece_shape(v, dtype.size as u64), dtype, dims, attrs, codecs);
        array.fill_exact = unwritten.as_ref().and_then(|v| zarr::exact_fill(Some(v)));
        arrays.push(array);
    }
    name_coordinates(&mut arrays);
    Store { arrays, notes: file.notes.clone(), ..Store::default() }
}

/// Gives a dimension without a coordinate variable of its own name the one variable that lies
/// along it alone and is a coordinate by its attributes (`lat(y)`), by the dimension's name.
fn name_coordinates(arrays: &mut Vec<zarr::Array>) {
    let group = |path: &str| path.rsplit_once('/').map_or(String::new(), |(g, _)| format!("{g}/"));
    let mut found: Vec<zarr::Array> = Vec::new();
    let mut wanted: Vec<(String, String)> =
        arrays.iter().filter(|a| a.shape.len() > 1).flat_map(|a| a.dims.iter().map(|d| (group(&a.path), d.clone()))).collect();
    wanted.sort();
    wanted.dedup();
    for (g, dim) in wanted {
        let path = format!("{g}{dim}");
        if dim.is_empty() || arrays.iter().any(|a| a.path == path || a.path == dim) {
            continue;
        }
        let mut along =
            arrays.iter().filter(|a| a.shape.len() == 1 && group(&a.path) == g && a.dims.first() == Some(&dim) && zarr::is_axis(a));
        if let (Some(one), None) = (along.next(), along.next()) {
            found.push(one.named(path));
        }
    }
    arrays.append(&mut found);
}

/// The product's short name (`MOD13Q1`) in NASA's inventory metadata.
fn short_name(file: &File) -> Option<String> {
    let text = file.attributes().iter().find(|a| a.name.starts_with("CoreMetadata"))?.values.text()?;
    let object = text.split("SHORTNAME").nth(1)?;
    let value = object.split("VALUE").nth(1)?;
    value.split('"').nth(1).map(str::to_string)
}

/// Whether a grid is a MODIS or VIIRS land product's, by its name or the product's. The vegetation
/// indices among them give a scale factor of 10000 to divide by, where every other file's is, by
/// the CF conventions, to multiply by.
fn is_land_product(grid: &str, product: Option<&str>) -> bool {
    let starts = |t: &str, with: &[&str]| with.iter().any(|w| t.get(..w.len()).is_some_and(|s| s.eq_ignore_ascii_case(w)));
    starts(grid, &["MODIS_", "MOD_", "VIIRS_", "VNP_"]) || product.is_some_and(|p| starts(p, &["MOD", "MYD", "MCD", "VNP", "VJ1", "VJ2"]))
}

/// Places the fields of an HDF-EOS file's grids: their transform and system as a store's
/// `spatial:` and `proj4` attributes give them.
fn place_grids(store: &mut Store, file: &File, eos: &Eos) {
    store.notes.extend(eos.notes.iter().cloned());
    let short_name = short_name(file);
    for (i, v) in file.variables.iter().enumerate() {
        let Some(placed) = eos.grid_of(file, i) else { continue };
        let Some(array) = store.arrays.iter_mut().find(|a| a.path == v.path) else { continue };
        let size = array.shape.get(placed.x).zip(array.shape.get(placed.y));
        if size != Some((&placed.grid.size.0, &placed.grid.size.1)) {
            store.notes.push(format!("{} isn't placed: its size isn't its HDF-EOS grid's", v.path));
            continue;
        }
        if is_land_product(&placed.grid.name, short_name.as_deref())
            && matches!(array.dtype.kind, Kind::Int | Kind::UInt)
            && let Some(scale) = array.attrs.get("scale_factor").and_then(Value::as_f64).filter(|s| *s > 1.0)
        {
            array.attrs.insert("scale_factor".into(), Value::from(1.0 / scale));
            let how = "its values are divided by the scale factor it gives, not multiplied, as MODIS and VIIRS land products mean it";
            store.read_as.push((v.path.clone(), format!("{}: {how} ({scale})", v.path)));
        }
        let [x0, dx, _, y0, _, dy] = placed.grid.geo_transform();
        let names = array.dim_names();
        let (Some(y), Some(x)) = (names.get(placed.y).cloned(), names.get(placed.x).cloned()) else { continue };
        array.attrs.insert("spatial:dimensions".into(), Value::from(vec![y, x]));
        array.attrs.insert("spatial:transform".into(), Value::from(vec![dx, 0.0, x0, 0.0, dy, y0]));
        match placed.grid.projection.proj() {
            Some(proj) => drop(array.attrs.insert("proj4".into(), Value::from(proj))),
            None => store.notes.push(format!(
                "the coordinate system of the HDF-EOS grid \"{}\" isn't read (projection {} {}): give \"crs\"",
                placed.grid.name,
                placed.grid.projection.code,
                placed.grid.projection.name()
            )),
        }
    }
}

// --- Bytes read so far ---------------------------------------------------------------------------

/// The bytes held of a file, noting those asked for that aren't.
struct Asking<'a> {
    have: &'a Sparse,
    /// Named beforehand, all that are needed: nothing around them is read.
    wanted: Mutex<Vec<(u64, u64)>>,
    /// Come upon while reading: what follows is likely needed next.
    met: Mutex<Vec<(u64, u64)>>,
}

impl Asking<'_> {
    fn want(list: &Mutex<Vec<(u64, u64)>>, at: u64, len: u64) {
        list.lock().unwrap_or_else(|e| e.into_inner()).push((at, at.saturating_add(len)));
    }
}

impl Source for Asking<'_> {
    fn len(&self) -> Option<u64> {
        self.have.length()
    }

    fn read(&self, at: u64, len: usize) -> rustgis_hdf::Result<std::borrow::Cow<'_, [u8]>> {
        self.have.span(at, len).map_err(|gap| match gap {
            Gap::PastEnd => Error::Truncated { at },
            Gap::Missing(at, len) => {
                Self::want(&self.met, at, len);
                Error::Missing { at, len }
            }
        })
    }

    fn prepare(&self, ranges: &[Range<u64>]) -> rustgis_hdf::Result<()> {
        let mut first = None;
        for r in ranges {
            if let Err(Gap::Missing(at, _)) = self.have.span(r.start, r.end.saturating_sub(r.start) as usize) {
                let len = r.end.saturating_sub(at);
                Self::want(&self.wanted, at, len);
                first.get_or_insert(Error::Missing { at, len });
            }
        }
        first.map_or(Ok(()), Err)
    }
}

/// What a step of a read gave: its answer, or the bytes to get before trying again (first, end).
pub enum Step<T> {
    Ready(T),
    Need(Vec<(u64, u64)>),
}

/// A file read from the ranges of it given so far: [`Reader::store`], then [`Reader::pieces`], each
/// again with the bytes it said it needs ([`Reader::give`]).
#[derive(Clone, Default)]
pub struct Reader {
    /// The parts that say where things are, kept, and the values', dropped once decoded.
    index: Sparse,
    values: Sparse,
    opened: Option<Arc<Opened>>,
    rounds: u32,
    done: HashMap<String, Vec<u8>>,
}

/// Ranges near one another joined into one request each, none longer than `most` bytes.
fn requests(ranges: Vec<(u64, u64)>, end: Option<u64>, most: u64) -> Vec<(u64, u64)> {
    let end = end.unwrap_or(u64::MAX);
    let mut out = Vec::new();
    for (a, b) in cog::joined(ranges.into_iter().map(|(a, b)| (a, b.min(end))).collect(), GAP) {
        let mut at = a;
        while at < b {
            let to = b.min(at.saturating_add(most.max(1)));
            out.push((at, to));
            at = to;
        }
    }
    out
}

/// The least a request reads while a file is opened, doubled each round to 16 times it: what a
/// file holds is said in many small parts, one naming the next, mostly near one another. Parts
/// come upon together share it; those the decoder names beforehand are read as they are.
const LEAST: u64 = 64 << 10;

/// Ranges this near are read in one request.
const GAP: u64 = 32 << 10;
/// The most bytes of one request.
const MOST: u64 = 16 << 20;

impl Reader {
    /// The bytes read from `at`; `asked` were asked for, so fewer mean the file ends there.
    /// `length` is the whole file's, when its server says.
    pub fn give(&mut self, at: u64, bytes: Vec<u8>, asked: u64, length: Option<u64>) {
        let short = ((bytes.len() as u64) < asked || length.is_some()) && !self.values.len_known();
        let end = length.unwrap_or_else(|| at.saturating_add(bytes.len() as u64));
        let mut held = std::mem::take(&mut self.values).with(at, bytes);
        if short {
            held = held.with_len(end);
            self.index = std::mem::take(&mut self.index).with_len(end);
        }
        self.values = held;
    }

    fn step<T>(&self, run: impl FnOnce(&dyn Source) -> std::result::Result<T, Error>) -> Result<Step<T>> {
        let asking = Asking { have: &self.values, wanted: Mutex::default(), met: Mutex::default() };
        match run(&asking) {
            Ok(v) => Ok(Step::Ready(v)),
            Err(Error::Missing { at, len }) => {
                let mut wanted = asking.wanted.into_inner().unwrap_or_else(|e| e.into_inner());
                let mut met = asking.met.into_inner().unwrap_or_else(|e| e.into_inner());
                if wanted.is_empty() && met.is_empty() {
                    met.push((at, at.saturating_add(len.max(1))));
                }
                if self.opened.is_none() {
                    let least = ((LEAST << self.rounds.min(4)) / met.len().max(1) as u64).max(4 << 10);
                    met.iter_mut().for_each(|r| r.1 = r.1.max(r.0.saturating_add(least)));
                }
                wanted.append(&mut met);
                let asked = requests(wanted, self.values.length(), MOST);
                let more = asked.iter().fold(self.values.held(), |n, (a, b)| n.saturating_add(b - a));
                if asked.is_empty() {
                    return Err(bad("the file is cut short"));
                }
                if more > MAX_HELD {
                    return Err(bad(format!("more than {} MB of the file to read at once: take a smaller window", MAX_HELD >> 20)));
                }
                Ok(Step::Need(asked))
            }
            Err(e) => Err(fail_alone(e)),
        }
    }

    /// Opens the file: what it holds.
    pub fn store(&mut self) -> Result<Step<Arc<Opened>>> {
        if let Some(opened) = &self.opened {
            return Ok(Step::Ready(opened.clone()));
        }
        Ok(match self.step(|src| Opened::open(src, None))? {
            Step::Ready(opened) if opened.cut => return Err(bad(CUT_SHORT)),
            Step::Ready(opened) => {
                let opened = Arc::new(opened);
                self.opened = Some(opened.clone());
                // All read so far says where things are.
                self.index = self.values.clone();
                Step::Ready(opened)
            }
            Step::Need(ranges) => {
                self.rounds = self.rounds.saturating_add(1);
                Step::Need(ranges)
            }
        })
    }

    /// The pieces `keys` name, by key (one there isn't is left out), once the store is open.
    pub fn pieces(&mut self, keys: &[String]) -> Result<Step<HashMap<String, Vec<u8>>>> {
        let opened = match self.store()? {
            Step::Ready(opened) => opened,
            Step::Need(ranges) => return Ok(Step::Need(ranges)),
        };
        let mut need = Vec::new();
        for key in keys {
            if self.done.contains_key(key) {
                continue;
            }
            crate::progress::check()?;
            match self.step(|src| opened.read(src, ALONE, key))? {
                Step::Ready(_) if is_classic(&opened.file) && opened.store.said.has(key) => return Err(bad(CUT_SHORT)),
                Step::Ready(Some(bytes)) => drop(self.done.insert(key.clone(), bytes)),
                Step::Ready(None) => {}
                Step::Need(ranges) => {
                    // The parts of the index read on the way are kept; the values aren't.
                    need.extend(ranges);
                    // Not more at once than is held.
                    let asked = need.iter().fold(0u64, |n, (a, b)| n.saturating_add(b.saturating_sub(*a)));
                    if asked.saturating_add(self.values.held()) > MAX_HELD / 2 {
                        break;
                    }
                }
            }
        }
        if !need.is_empty() {
            return Ok(Step::Need(requests(need, self.values.length(), MOST)));
        }
        self.values = self.index.clone();
        Ok(Step::Ready(std::mem::take(&mut self.done)))
    }
}

// --- Files on this computer ----------------------------------------------------------------------

#[cfg(not(target_arch = "wasm32"))]
impl Source for super::jp2::OpenFile {
    fn len(&self) -> Option<u64> {
        rustgis_jpeg2000::Source::len(self)
    }

    fn read(&self, at: u64, len: usize) -> rustgis_hdf::Result<std::borrow::Cow<'_, [u8]>> {
        match self.bytes(at, len) {
            Ok(Some(b)) => Ok(std::borrow::Cow::Owned(b)),
            Ok(None) => Err(Error::Truncated { at }),
            Err(e) => Err(Error::Format(format!("the file can't be read ({e})"))),
        }
    }
}

/// A file's bytes, held.
struct Held<'a>(&'a [u8]);

impl Source for Held<'_> {
    fn len(&self) -> Option<u64> {
        Some(self.0.len() as u64)
    }

    fn read(&self, at: u64, len: usize) -> rustgis_hdf::Result<std::borrow::Cow<'_, [u8]>> {
        Source::read(self.0, at, len)
    }
}

/// Whether `path` is a NetCDF or HDF5 file, by its name, or by its first bytes for a `.grd` or `.hdf`.
#[cfg(not(target_arch = "wasm32"))]
pub fn is_file(path: &std::path::Path) -> bool {
    use std::io::Read;
    let name = path.to_string_lossy();
    let lower = name.to_ascii_lowercase();
    if !(is_name(&name) || lower.ends_with(".grd") || lower.ends_with(".hdf")) || !path.is_file() {
        return false;
    }
    is_name(&name) || {
        let mut head = [0u8; 8];
        crate::provenance::without(|| crate::provenance::open(path)).is_ok_and(|mut f| f.read_exact(&mut head).is_ok())
            && is_contents(&head)
    }
}

/// A file opened on this computer: what it holds, and the file to read it from.
#[cfg(not(target_arch = "wasm32"))]
pub struct Local {
    opened: Arc<Opened>,
    file: super::jp2::OpenFile,
    beside: beside::Beside,
}

#[cfg(not(target_arch = "wasm32"))]
impl std::ops::Deref for Local {
    type Target = Opened;
    fn deref(&self) -> &Opened {
        &self.opened
    }
}

/// Opens the file at `path`; what the last few hold is kept while the files are unchanged, as a
/// series or an animation reads one again and again.
#[cfg(not(target_arch = "wasm32"))]
pub fn open(path: &std::path::Path) -> Result<Local> {
    type Kept = (std::path::PathBuf, super::FileRevision, Arc<Opened>);
    static KEPT: Mutex<Vec<Kept>> = Mutex::new(Vec::new());
    let file = crate::provenance::open(path)?;
    let revision = file.metadata().and_then(|m| super::FileRevision::capture(&m)).ok();
    let file = super::jp2::OpenFile::new(file)?;
    if let Some(revision) = &revision {
        let kept = KEPT.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, _, opened)) = kept.iter().find(|(p, r, _)| p == path && r == revision) {
            return Ok(Local { opened: opened.clone(), file, beside: beside::Beside::new(path) });
        }
    }
    let beside = beside::Beside::new(path);
    let mut opened = Opened::open(&file, Some(&beside)).map_err(|e| beside.refused_or(e))?;
    opened.store.notes.extend(beside.take_refusals());
    let opened = Arc::new(opened);
    // What one with parts in other files holds changes as they do.
    if let Some(revision) = revision.filter(|_| !beside.asked()) {
        let mut kept = KEPT.lock().unwrap_or_else(|e| e.into_inner());
        kept.retain(|(p, ..)| p != path);
        kept.push((path.to_path_buf(), revision, opened.clone()));
        let excess = kept.len().saturating_sub(4);
        kept.drain(..excess);
    }
    Ok(Local { opened, file, beside })
}

#[cfg(not(target_arch = "wasm32"))]
impl Local {
    /// The piece `key` names, `None` for one there isn't.
    pub fn piece(&self, key: &str) -> Result<Option<Vec<u8>>> {
        crate::progress::check()?;
        self.opened.read(&self.file, (Some(&self.beside), &|| self.beside.take_refusals()), key).map_err(|e| self.beside.refused_or(e))
    }
}

// --- Whole reads ---------------------------------------------------------------------------------

/// Reads a file at `path`: the variable (and steps) `layer` names, else the first that lies on a
/// map. A variable named without its steps is read with one band for each, while they fit. Gives
/// what was read, as `layer` names it, too.
#[cfg(not(target_arch = "wasm32"))]
pub fn read_path(path: &std::path::Path, layer: Option<&str>, crs: Option<&str>) -> Result<(String, Raster)> {
    read_local(path, layer, crs, true)
}

/// What [`read_path`] reads, without its cells, which are all 0, and without statistics: for
/// describing the file, from its headers and coordinates. What reading the values would say
/// (some rounded, or outside the valid range) isn't said.
#[cfg(not(target_arch = "wasm32"))]
pub fn describe_path(path: &std::path::Path, layer: Option<&str>, crs: Option<&str>) -> Result<(String, Raster)> {
    read_local(path, layer, crs, false)
}

#[cfg(not(target_arch = "wasm32"))]
fn read_local(path: &std::path::Path, layer: Option<&str>, crs: Option<&str>, cells: bool) -> Result<(String, Raster)> {
    let file = open(path)?;
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("raster");
    let (variable, mut r) = read(&file.opened, &mut |key| file.piece(key), stem, layer, crs, cells)?;
    r.source = Some(path.display().to_string());
    Ok((variable, r))
}

/// As [`read_path`], from a file's bytes (an upload, a download).
pub fn read_bytes(name: &str, bytes: &[u8], layer: Option<&str>, crs: Option<&str>) -> Result<(String, Raster)> {
    let src = Held(bytes);
    let opened = Opened::open(&src, None).map_err(fail_alone)?;
    let stem = std::path::Path::new(name).file_stem().and_then(|s| s.to_str()).unwrap_or("raster");
    let mut piece = |key: &str| {
        crate::progress::check()?;
        opened.read(&src, ALONE, key).map_err(fail_alone)
    };
    read(&opened, &mut piece, stem, layer, crs, true)
}

/// The variable a layer's name for part of a file means: `air[time=3]`, `air`, or GDAL's
/// `NETCDF:"/d/x.nc":air` and `HDF5:"/d/x.h5"://group/air`, which older projects hold.
fn asked_layer(layer: Option<&str>) -> &str {
    let layer = layer.unwrap_or("").trim();
    let upper = layer.get(..7).unwrap_or(layer).to_ascii_uppercase();
    if upper.starts_with("NETCDF:") || upper.starts_with("HDF5:") {
        return layer.rsplit(':').next().unwrap_or(layer).trim_matches(['"', '/']);
    }
    layer
}

type Pieces<'a> = &'a mut dyn FnMut(&str) -> Result<Option<Vec<u8>>>;

fn read(opened: &Opened, piece: Pieces, stem: &str, layer: Option<&str>, crs: Option<&str>, cells: bool) -> Result<(String, Raster)> {
    // The reader of stores says "the store" of what is a file here.
    let said = |m: String| m.replace("the store's", "the file's").replace("the store", "the file");
    let (variable, mut r) = read_steps(opened, piece, stem, layer, crs, cells).map_err(|e| match e {
        DataError::Format(m) => DataError::Format(said(m)),
        DataError::Unsupported(m) => DataError::Unsupported(said(m)),
        e => e,
    })?;
    r.lost = std::mem::take(&mut r.lost).into_vec().into_iter().map(|n| Note { text: said(n.text), ..n }).collect();
    Ok((variable, r))
}

fn read_steps(
    opened: &Opened,
    piece: Pieces,
    stem: &str,
    layer: Option<&str>,
    crs: Option<&str>,
    values: bool,
) -> Result<(String, Raster)> {
    let store = &opened.store;
    let asked = asked_layer(layer);
    let mut sel = zarr::Selection::parse_strict(asked)?;
    let typed = crs.map(str::trim).filter(|c| !c.is_empty());
    let system = typed.map(Crs::parse_coded).transpose().map_err(bad)?;
    let mut chosen = false;
    if sel.variable.is_empty() {
        let shown = store.variables();
        let readable = |v: &&&zarr::Array| v.unsupported().is_none();
        // One on a map first: a file's first variable may be a table.
        let first = shown.iter().filter(readable).find(|v| zarr::is_placed(store, &v.path)).or_else(|| shown.iter().find(readable));
        sel.variable = first.map(|v| v.path.clone()).ok_or_else(|| bad(NO_VARIABLE))?;
        chosen = true;
    }
    let array = store.array(&sel.variable).ok_or_else(|| bad(format!("no variable named {}", sel.variable)))?;
    sel.variable = array.path.clone();
    // A variable of values in other files has no chunks of its own, and which of them aren't there
    // is said only by reading it.
    let values = values
        || matches!(opened.file.format, Format::NetCdf4 | Format::NetCdf4Classic)
            && opened.file.find_variable(&array.path).and_then(|v| opened.file.variables.get(v)).is_none_or(|v| v.chunk_shape.is_none());
    let others = zarr::other_dims(array);
    let steps = others.iter().fold(1u64, |n, (_, size)| n.saturating_mul(*size));
    let cells = array.shape.iter().fold(1u64, |n, s| n.saturating_mul(*s));
    // Every step as a band, unless a step is named or they don't fit.
    let whole = !asked.contains('[') && steps <= MAX_BANDS && cells <= super::max_samples() as u64;
    let mut held: HashMap<String, Vec<u8>> = HashMap::new();
    let mut out: Option<Raster> = None;
    let mut also: Vec<usize> = Vec::new();
    let count = if whole { steps.max(1) } else { 1 };
    crate::progress::begin(count as usize);
    for step in 0..count {
        let mut at = sel.clone();
        if whole {
            let mut left = step;
            for (dim, size) in others.iter().rev() {
                at.index.push((dim.clone(), left % (*size).max(1)));
                left /= (*size).max(1);
            }
        }
        let plan = zarr::plan(store, &at)?;
        held.retain(|k, _| plan.keys.contains(k));
        let keys: Vec<&String> = if values { plan.keys.iter().collect() } else { zarr::place_keys(&plan).collect() };
        for key in keys {
            if !held.contains_key(key)
                && let Some(bytes) = piece(key)?
            {
                held.insert(key.clone(), bytes);
            }
        }
        let make = if values { zarr::assemble } else { zarr::describe };
        let r = make(store, &plan, &held, &format!("{stem} {}", sel.label()), system)?;
        match &mut out {
            None => out = Some(r),
            Some(first) => stack(first, r, &mut also)?,
        }
        crate::progress::step(1)?;
    }
    if let Some(r) = &mut out {
        let mut notes = std::mem::take(&mut r.lost).into_vec();
        for (note, more) in notes.iter_mut().zip(&also).filter(|(_, more)| **more > 0) {
            note.text.push_str(&format!(" (in one step, and the like in {more} more)"));
        }
        r.lost = notes.into();
        if whole && steps > 1 {
            for (step, band) in r.bands.iter_mut().enumerate() {
                band.name = step_name(&others, step as u64);
            }
        }
    }
    let mut r = out.ok_or_else(|| bad(NO_VARIABLE))?;
    if let Some(note) = typed.and_then(|t| zarr::typed_crs_note(store, &sel.variable, &r, t))
        && !r.lost.says(note.as_str())
    {
        r.lost.push(note);
    }
    if !whole && steps > 1 && sel.index.is_empty() {
        sel.index = others.iter().map(|(d, _)| (d.clone(), 0)).collect();
        let dims: Vec<String> = others.iter().map(|(d, n)| format!("{d} ({n})")).collect();
        r.lost.push(Note::plain(format!(
            "only its first step is read, as its {steps} steps along {} are too many to hold: name another with \"layer\", such as {}, or let it follow the time slider (layer.addZarr with \"time\")",
            dims.join(", "),
            sel.label()
        )));
    }
    if chosen {
        let more: Vec<&str> = store.variables().iter().filter(|v| v.path != sel.variable).map(|v| v.path.as_str()).collect();
        if !more.is_empty() {
            let shown = more.iter().take(20).copied().collect::<Vec<_>>().join(", ");
            let tail = if more.len() > 20 { format!(", and {} more", more.len() - 20) } else { String::new() };
            r.lost.push(Note::plain(format!("it has {} more variables ({shown}{tail}): add one with \"layer\"", more.len())));
        }
    }
    Ok((sel.label(), r))
}

/// A band's name from the step it is of the other dimensions: `time=3, level=0`.
fn step_name(others: &[(String, u64)], step: u64) -> String {
    let mut left = step;
    let mut names: Vec<String> = Vec::new();
    for (dim, size) in others.iter().rev() {
        names.push(format!("{dim}={}", left % (*size).max(1)));
        left /= (*size).max(1);
    }
    names.reverse();
    names.join(", ")
}

/// Adds a step's bands to those before it. What reading it said is kept once a kind: `also` counts
/// the steps that said each of the first's notes with other numbers.
fn stack(first: &mut Raster, next: Raster, also: &mut Vec<usize>) -> Result<()> {
    if (first.width, first.height) != (next.width, next.height) {
        return Err(bad("the variable's steps differ in size"));
    }
    let kind = |n: &Note| n.text.chars().filter(|c| !c.is_ascii_digit()).collect::<String>();
    also.resize(first.lost.len(), 0);
    for note in next.lost.into_vec() {
        match first.lost.iter().position(|n| n.loss == note.loss && kind(n) == kind(&note)) {
            Some(at) if first.lost.get(at).is_some_and(|n| n.text != note.text) => {
                if let Some(n) = also.get_mut(at) {
                    *n += 1;
                }
            }
            Some(_) => {}
            None => {
                first.lost.push(note);
                also.push(0);
            }
        }
    }
    let had = first.bands.len();
    if !(first.rounded.is_empty() && next.rounded.is_empty()) {
        first.rounded.resize(had, 0);
        first.rounded.extend(next.rounded);
        first.rounded.resize(had + next.bands.len(), 0);
    }
    first.bands.extend(next.bands);
    Ok(())
}

/// Whether the variable `layer` names of a NetCDF or HDF5 file has a scale or an offset.
#[cfg(not(target_arch = "wasm32"))]
pub fn is_scaled(path: &std::path::Path, layer: &str) -> bool {
    let sel = zarr::Selection::parse(asked_layer(Some(layer)));
    is_file(path)
        && open(path).is_ok_and(|f| {
            f.store.array(&sel.variable).is_some_and(|a| a.attrs.contains_key("scale_factor") || a.attrs.contains_key("add_offset"))
        })
}

/// Reads a file of a type GDAL reads: a NetCDF or HDF5 one by RustGIS itself, and by GDAL one of
/// another kind, or what this reader says it doesn't read, which is said. Gives the part of the
/// file read (its variable), when it names one, too.
#[cfg(not(target_arch = "wasm32"))]
pub fn read_or_convert(path: &std::path::Path, layer: Option<&str>, crs: Option<&str>) -> Result<(Option<String>, Raster)> {
    let why = match is_file(path).then(|| read_path(path, layer, crs)) {
        None => None,
        Some(Ok((variable, r))) => return Ok((Some(variable), r)),
        Some(Err(DataError::Unsupported(why))) => Some(why),
        Some(Err(e)) => return Err(e),
    };
    let read = super::gdal::convert(path, layer, crs).and_then(|c| Ok((c.subdataset.clone(), super::read_converted(path, &c)?)));
    match (read, why) {
        (Ok((part, mut r)), Some(why)) => {
            r.lost.push(Note::plain(format!("read through GDAL, as RustGIS doesn't read this kind itself ({why})")));
            Ok((part, r))
        }
        (Err(DataError::Cancelled), _) => Err(DataError::Cancelled),
        (Err(e), Some(why)) => Err(DataError::Format(format!("{why}; nor could GDAL read it: {e}"))),
        (read, None) => read,
    }
}

const NO_VARIABLE: &str = "the file has no variable that can be read as a map (one with two dimensions or more)";

#[cfg(not(target_arch = "wasm32"))]
mod beside;
#[cfg(test)]
mod tests;
