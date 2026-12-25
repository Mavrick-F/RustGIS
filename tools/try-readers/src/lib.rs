//! What the try-it page's worker calls: RustGIS's own readers over the byte ranges the page has
//! fetched. A call that needs more answers `{"need": [[start, length], …]}`; the page fetches those
//! and calls again.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::ops::Range;
use std::sync::Mutex;

use rustgis_hdf::hdf5::Selection;
use rustgis_hdf::netcdf::{File, Values, cf};
use rustgis_jpeg2000::{Image, Request};
use serde_json::{Value, json};
use wasm_bindgen::prelude::wasm_bindgen;

/// The ranges fetched so far, and the ones a step was missing.
#[derive(Default)]
pub struct Held {
    len: Option<u64>,
    parts: BTreeMap<u64, Vec<u8>>,
    missing: Mutex<Vec<(u64, u64)>>,
}

enum Gap {
    Missing(u64, u64),
    End(u64),
}

impl Held {
    fn piece(&self, at: u64, len: u64) -> Option<&[u8]> {
        let (start, bytes) = self.parts.range(..=at).next_back()?;
        let from = (at - start) as usize;
        bytes.get(from..from.checked_add(len as usize)?)
    }

    /// The bytes, joined from neighbouring parts where one doesn't hold them all.
    fn get(&self, at: u64, len: usize) -> Result<Cow<'_, [u8]>, Gap> {
        let len = len as u64;
        if let Some(b) = self.piece(at, len) {
            return Ok(Cow::Borrowed(b));
        }
        let end = at.saturating_add(len);
        if self.len.is_some_and(|l| end > l) {
            return Err(Gap::End(at));
        }
        let mut out = Vec::new();
        let mut pos = at;
        while pos < end {
            // The part that holds `pos`: among those that start before it, the nearest that reaches it.
            let found = self.parts.range(..=pos).rev().take(64).find(|(s, b)| *s + b.len() as u64 > pos);
            let Some((start, bytes)) = found else { return Err(Gap::Missing(at, len)) };
            let from = (pos - start) as usize;
            let to = bytes.len().min((end - start) as usize);
            out.extend_from_slice(&bytes[from..to]);
            pos = start + to as u64;
        }
        Ok(Cow::Owned(out))
    }

    fn holds(&self, r: &Range<u64>) -> bool {
        usize::try_from(r.end - r.start).is_ok_and(|n| self.get(r.start, n).is_ok())
    }

    fn need(&self, extra: Option<(u64, u64)>) -> Value {
        let mut list = self.missing.lock().map(|mut m| std::mem::take(&mut *m)).unwrap_or_default();
        list.extend(extra);
        let need: Vec<Value> =
            list.into_iter().map(|(at, len)| json!([at, self.len.map_or(len, |l| len.min(l.saturating_sub(at)))])).collect();
        json!({ "need": need })
    }
}

impl rustgis_jpeg2000::Source for Held {
    fn len(&self) -> Option<u64> {
        self.len
    }
    fn read(&self, at: u64, len: usize) -> rustgis_jpeg2000::Result<Cow<'_, [u8]>> {
        self.get(at, len).map_err(|g| match g {
            Gap::Missing(at, len) => rustgis_jpeg2000::Error::Missing { at, len },
            Gap::End(at) => rustgis_jpeg2000::Error::Truncated { at },
        })
    }
}

impl rustgis_hdf::Source for Held {
    fn len(&self) -> Option<u64> {
        self.len
    }
    fn read(&self, at: u64, len: usize) -> rustgis_hdf::Result<Cow<'_, [u8]>> {
        self.get(at, len).map_err(|g| match g {
            Gap::Missing(at, len) => rustgis_hdf::Error::Missing { at, len },
            Gap::End(at) => rustgis_hdf::Error::Truncated { at },
        })
    }
    fn prepare(&self, ranges: &[Range<u64>]) -> rustgis_hdf::Result<()> {
        let gaps: Vec<(u64, u64)> = ranges.iter().filter(|r| !self.holds(r)).map(|r| (r.start, r.end - r.start)).collect();
        let Some(&(at, len)) = gaps.first() else { return Ok(()) };
        if let Ok(mut m) = self.missing.lock() {
            *m = gaps;
        }
        Err(rustgis_hdf::Error::Missing { at, len })
    }
}

/// FNV-1a over each value's bits, little-endian: what the answer keys hold for a block.
pub fn hash(values: impl Iterator<Item = u32>) -> String {
    let mut h = 0xcbf2_9ce4_8422_2325_u64;
    for v in values {
        for b in v.to_le_bytes() {
            h = (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
        }
    }
    format!("{h:016x}")
}

struct Grid {
    index: usize,
    lat: Option<Vec<f64>>,
    lon: Option<Vec<f64>>,
    /// What each step of the leading dimensions is, one list a dimension.
    leading: Vec<Vec<String>>,
}

enum Kind {
    Jp2(Image),
    Grid(File, BTreeMap<String, Grid>),
}

#[wasm_bindgen]
pub struct Reader {
    held: Held,
    kind: Option<Kind>,
    stretch: (i32, i32),
}

type Read<T> = Result<T, Stop>;
enum Stop {
    Need(u64, u64),
    Say(String),
}
impl From<rustgis_hdf::Error> for Stop {
    fn from(e: rustgis_hdf::Error) -> Self {
        match e {
            rustgis_hdf::Error::Missing { at, len } => Stop::Need(at, len),
            e => Stop::Say(e.to_string()),
        }
    }
}
impl From<rustgis_jpeg2000::Error> for Stop {
    fn from(e: rustgis_jpeg2000::Error) -> Self {
        match e {
            rustgis_jpeg2000::Error::Missing { at, len } => Stop::Need(at, len),
            e => Stop::Say(e.to_string()),
        }
    }
}

#[wasm_bindgen]
impl Reader {
    #[wasm_bindgen(constructor)]
    pub fn new(len: f64) -> Reader {
        let len = (len > 0.0).then_some(len as u64);
        Reader { held: Held { len, ..Held::default() }, kind: None, stretch: (0, 0) }
    }

    pub fn put(&mut self, at: f64, bytes: Vec<u8>) {
        let slot = self.held.parts.entry(at as u64).or_default();
        if bytes.len() > slot.len() {
            *slot = bytes;
        }
    }

    pub fn open(&mut self) -> Result<String, String> {
        let r = self.open_any();
        self.answer(r)
    }

    pub fn jp2_need(&mut self, x: u32, y: u32, w: u32, h: u32, reduce: u8) -> Result<String, String> {
        let r = self.jp2_ranges(&request(x, y, w, h, reduce));
        self.answer(r)
    }

    pub fn jp2_block(&mut self, x: u32, y: u32, w: u32, h: u32, reduce: u8) -> Result<Block, String> {
        let Some(Kind::Jp2(image)) = &self.kind else { return Err("not a JPEG 2000 image".into()) };
        let d = image.decode(&self.held, &request(x, y, w, h, reduce), &Default::default()).map_err(|e| e.to_string())?;
        let c = image.components();
        let n = d.width as usize * d.height as usize;
        if d.planes.iter().any(|p| p.data.len() != n) {
            return Err("This page draws images whose bands are all the same size.".into());
        }
        let hash = hash(d.planes.iter().flat_map(|p| p.data.iter().map(|v| *v as u32)));
        let plane = |b: usize| d.planes.get(b).or(d.planes.first());
        let deep = c.first().is_some_and(|c| c.precision > 8);
        if deep && self.stretch == (0, 0) {
            // One stretch for the whole picture, from the first block drawn: its 2nd and 98th percentiles.
            let mut v: Vec<i32> = d.planes.first().map(|p| p.data.iter().copied().filter(|v| *v != 0).collect()).unwrap_or_default();
            v.sort_unstable();
            let at = |f: f64| v.get((v.len() as f64 * f) as usize).copied().unwrap_or(0);
            let (lo, hi) = (at(0.02), at(0.98));
            self.stretch = (lo, hi.max(lo + 1));
        }
        let (lo, hi) = if deep { self.stretch } else { (0, 255) };
        let mut rgba = vec![255u8; n * 4];
        for b in 0..3 {
            let Some(p) = plane(if d.planes.len() >= 3 { b } else { 0 }) else { continue };
            for (o, v) in rgba.chunks_exact_mut(4).zip(&p.data) {
                o[b] = (i64::from(v - lo) * 255 / i64::from(hi - lo)).clamp(0, 255) as u8;
            }
        }
        Ok(Block { width: d.width, height: d.height, rgba, hash, notes: d.notes.join("\n") })
    }

    pub fn nc_need(&mut self, name: &str, at: u32) -> Result<String, String> {
        let r = self.nc_ranges(name, at);
        self.answer(r)
    }

    pub fn nc_slice(&mut self, name: &str, at: u32) -> Result<Slice, String> {
        self.slice(name, at).map_err(|e| match e {
            Stop::Need(at, len) => format!("bytes {at} + {len} are missing"),
            Stop::Say(s) => s,
        })
    }
}

fn request(x: u32, y: u32, width: u32, height: u32, reduce: u8) -> Request {
    Request { x, y, width, height, reduce, ..Request::default() }
}

impl Reader {
    fn answer(&self, r: Read<Value>) -> Result<String, String> {
        match r {
            Ok(v) => Ok(v.to_string()),
            Err(Stop::Need(at, len)) => Ok(self.held.need(Some((at, len))).to_string()),
            Err(Stop::Say(s)) => Err(s),
        }
    }

    fn open_any(&mut self) -> Read<Value> {
        let want = self.held.len.map_or(2048, |l| l.min(2048)) as usize;
        let head = self.held.get(0, want).map_err(|_| Stop::Need(0, self.held.len.map_or(65536, |l| l.min(65536))))?;
        let jp2 = head.starts_with(&[0, 0, 0, 12, b'j', b'P', 32, 32]) || head.starts_with(&[0xff, 0x4f, 0xff, 0x51]);
        if jp2 {
            let i = Image::open(&self.held)?;
            let c = i.components();
            let info = json!({ "kind": "jp2", "width": i.width(), "height": i.height(), "components": c.len(),
                "precision": c.first().map_or(0, |c| c.precision), "levels": i.levels(), "notes": i.notes() });
            self.kind = Some(Kind::Jp2(i));
            return Ok(info);
        }
        if !File::is_netcdf(&head) {
            return Err(Stop::Say("Not opened: this page reads JPEG 2000, NetCDF, HDF5 and HDF4 files.".into()));
        }
        drop(head);
        let file = File::open(&self.held)?;
        let (grids, info) = self.grids(&file)?;
        let notes = file.notes.clone();
        self.kind = Some(Kind::Grid(file, grids));
        Ok(json!({ "kind": "nc", "variables": info, "notes": notes }))
    }

    /// The gridded variables, with the places and times of their cells where the file gives them.
    fn grids(&self, file: &File) -> Read<(BTreeMap<String, Grid>, Vec<Value>)> {
        let (mut out, mut info) = (BTreeMap::new(), Vec::new());
        for (index, v) in file.variables.iter().enumerate().take(4000) {
            let [lead @ .., rows, cols] = v.shape.as_slice() else { continue };
            let steps = lead.iter().try_fold(1_u64, |a, b| a.checked_mul(*b)).unwrap_or(u64::MAX);
            let cells = rows.saturating_mul(*cols);
            if !v.datatype.is_number() || *rows < 8 || *cols < 8 || cells > 60_000_000 || steps == 0 || steps > 10_000_000 {
                continue;
            }
            let places = cf::coordinates(file, index);
            let read = |at: Option<usize>| -> Read<Option<Vec<f64>>> {
                let Some((i, c)) = at.and_then(|i| Some((i, file.variables.get(i)?))) else { return Ok(None) };
                if c.shape.iter().product::<u64>() > 1_000_000 {
                    return Ok(None);
                }
                Ok(file.read(&self.held, i, &Selection::all(&c.shape), &Default::default())?.to_f64())
            };
            let n = v.shape.len();
            let mut leading = Vec::new();
            for (d, len) in lead.iter().enumerate() {
                let own = places.dimensions.get(d).and_then(|p| p.0);
                let values = read(own)?.unwrap_or_default();
                let c = own.and_then(|i| file.variables.get(i));
                let clock = c.and_then(cf::Time::of);
                let units = c.and_then(|c| c.attribute("units")).and_then(Values::text).unwrap_or_default();
                let name = v.dimensions.get(d).and_then(|d| file.dimensions.get(*d)).map_or("step", |d| d.name.as_str());
                leading.push(
                    (0..*len as usize)
                        .map(|i| match (values.get(i), &clock) {
                            (Some(t), Some(clock)) => clock.date(*t).map_or_else(
                                || format!("{t} {units}"),
                                |d| {
                                    let d = d.to_string();
                                    d.strip_suffix("T00:00:00").unwrap_or(&d).replace('T', " ")
                                },
                            ),
                            (Some(x), None) => format!("{name} {x} {units}"),
                            _ => format!("{name} {}", i + 1),
                        })
                        .collect(),
                );
            }
            let along = |d: usize| places.dimensions.get(d).and_then(|p| p.0);
            let text = |k: &str| v.attribute(k).and_then(Values::text).map(|t| t.into_owned());
            info.push(json!({ "name": v.path, "shape": v.shape, "type": v.datatype.name(), "units": text("units"), "long_name": text("long_name") }));
            out.insert(v.path.clone(), Grid { index, lat: read(along(n - 2))?, lon: read(along(n - 1))?, leading });
        }
        Ok((out, info))
    }

    fn jp2_ranges(&self, r: &Request) -> Read<Value> {
        let Some(Kind::Jp2(image)) = &self.kind else { return Err(Stop::Say("not a JPEG 2000 image".into())) };
        let need = image.probe(&self.held, r)?;
        let gaps: Vec<_> = need.ranges.into_iter().filter(|r| !self.held.holds(r)).map(|r| json!([r.start, r.end - r.start])).collect();
        Ok(if gaps.is_empty() { json!({}) } else { json!({ "need": gaps }) })
    }

    fn grid(&self, name: &str) -> Read<(&File, &Grid, &rustgis_hdf::netcdf::Variable)> {
        let Some(Kind::Grid(file, grids)) = &self.kind else { return Err(Stop::Say("not a gridded file".into())) };
        let found = grids.get(name).and_then(|g| Some((file, g, file.variables.get(g.index)?)));
        found.ok_or_else(|| Stop::Say(format!("no variable {name}")))
    }

    fn nc_ranges(&self, name: &str, at: u32) -> Read<Value> {
        let (file, g, v) = self.grid(name)?;
        let plan = file.plan(&self.held, g.index, &selection(&v.shape, at))?;
        let gaps: Vec<_> = plan.iter().filter(|r| !self.held.holds(r)).map(|r| json!([r.start, r.end - r.start])).collect();
        Ok(if gaps.is_empty() { json!({}) } else { json!({ "need": gaps }) })
    }

    fn slice(&self, name: &str, at: u32) -> Read<Slice> {
        let (file, g, v) = self.grid(name)?;
        let shape = &v.shape;
        let select = selection(shape, at);
        let (stored, mut notes) = file.read_with(&self.held, None, g.index, &select, &Default::default())?;
        let hash = hash(stored.to_f64().unwrap_or_default().iter().map(|x| (*x as f32).to_bits()));
        let mut packing = cf::Packing::of(v);
        // MODIS vegetation indices give 10000 to divide by; every other file's scale multiplies.
        let land = |a: &rustgis_hdf::netcdf::Attribute| {
            a.name.starts_with("StructMetadata") && a.values.text().is_some_and(|t| t.contains("MODIS_"))
        };
        if v.datatype.is_number() && packing.scale > 1.0 && file.attributes().iter().any(land) {
            notes.push(format!("values are divided by the scale factor the file gives, {}, as MODIS land products mean it", packing.scale));
            packing.scale = 1.0 / packing.scale;
        }
        let values: Vec<f32> = packing.unpack(&stored).unwrap_or_default().iter().map(|x| *x as f32).collect();
        let mut sorted: Vec<f32> = values.iter().copied().filter(|v| v.is_finite()).step_by((values.len() / 50_000).max(1)).collect();
        sorted.sort_unstable_by(f32::total_cmp);
        let pick = |f: f64| sorted.get(((sorted.len().saturating_sub(1)) as f64 * f) as usize).copied().unwrap_or(0.0);
        let flip = g.lat.as_ref().is_some_and(|l| l.first() < l.last());
        let label: Vec<&str> = g.leading.iter().zip(&select.start).filter_map(|(l, i)| Some(l.get(*i as usize)?.as_str())).collect();
        let label = label.join(", ");
        let [.., rows, cols] = shape.as_slice() else { return Err(Stop::Say("not a grid".into())) };
        Ok(Slice {
            width: *cols as u32,
            height: *rows as u32,
            values,
            lat: g.lat.clone().unwrap_or_default(),
            lon: g.lon.clone().unwrap_or_default(),
            lo: pick(0.01),
            hi: pick(0.99),
            flip,
            label,
            hash,
            notes: notes.join("\n"),
        })
    }
}

/// One two-dimensional slice: step `at` of the leading dimensions taken in order.
fn selection(shape: &[u64], at: u32) -> Selection {
    let n = shape.len();
    let (mut start, mut count) = (vec![0; n], vec![1; n]);
    let mut left = u64::from(at);
    for i in (0..n).rev() {
        if i + 2 >= n {
            count[i] = shape[i];
        } else {
            start[i] = left % shape[i].max(1);
            left /= shape[i].max(1);
        }
    }
    Selection::new(start, count)
}

#[wasm_bindgen]
pub struct Block {
    #[wasm_bindgen(readonly)]
    pub width: u32,
    #[wasm_bindgen(readonly)]
    pub height: u32,
    rgba: Vec<u8>,
    hash: String,
    notes: String,
}
#[wasm_bindgen]
impl Block {
    /// What the reader couldn't read or had to assume, a line each.
    #[wasm_bindgen(getter)]
    pub fn notes(&self) -> String {
        self.notes.clone()
    }
    pub fn rgba(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.rgba)
    }
    #[wasm_bindgen(getter)]
    pub fn hash(&self) -> String {
        self.hash.clone()
    }
}

#[wasm_bindgen]
pub struct Slice {
    #[wasm_bindgen(readonly)]
    pub width: u32,
    #[wasm_bindgen(readonly)]
    pub height: u32,
    #[wasm_bindgen(readonly)]
    pub lo: f32,
    #[wasm_bindgen(readonly)]
    pub hi: f32,
    #[wasm_bindgen(readonly)]
    pub flip: bool,
    values: Vec<f32>,
    lat: Vec<f64>,
    lon: Vec<f64>,
    label: String,
    hash: String,
    notes: String,
}
#[wasm_bindgen]
impl Slice {
    /// What the reader couldn't read or had to assume, a line each.
    #[wasm_bindgen(getter)]
    pub fn notes(&self) -> String {
        self.notes.clone()
    }
    pub fn values(&mut self) -> Vec<f32> {
        std::mem::take(&mut self.values)
    }
    pub fn lat(&self) -> Vec<f64> {
        self.lat.clone()
    }
    pub fn lon(&self) -> Vec<f64> {
        self.lon.clone()
    }
    #[wasm_bindgen(getter)]
    pub fn label(&self) -> String {
        self.label.clone()
    }
    #[wasm_bindgen(getter)]
    pub fn hash(&self) -> String {
        self.hash.clone()
    }
}
