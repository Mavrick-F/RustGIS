//! What the try-it page's worker calls: RustGIS's own readers over the byte ranges the page has
//! fetched. A call that needs more answers `{"need": [[start, length], …]}`; the page fetches those
//! and calls again.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::ops::Range;
use std::sync::Mutex;

use rustgis_hdf::hdf5::{Dataset, File, Selection};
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
        let need: Vec<Value> = list
            .into_iter()
            .map(|(at, len)| json!([at, self.len.map_or(len, |l| len.min(l.saturating_sub(at)))]))
            .collect();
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

struct Variable {
    dataset: Dataset,
    fill: Option<f64>,
    scale: f64,
    offset: f64,
    range: Option<(f64, f64)>,
    lat: Option<Vec<f64>>,
    lon: Option<Vec<f64>>,
    time: Option<Vec<f64>>,
    time_units: Option<String>,
}

enum Kind {
    Jp2(Image),
    Grid(BTreeMap<String, Variable>),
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
        Ok(Block { width: d.width, height: d.height, rgba, hash })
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
        if !File::is_hdf5(&head) {
            let why = if head.starts_with(b"CDF") { "classic NetCDF files come in the next version of this page" } else { "this page reads JPEG 2000, NetCDF-4 and HDF5 files" };
            return Err(Stop::Say(format!("Not opened: {why}.")));
        }
        drop(head);
        let (variables, info) = self.grids()?;
        self.kind = Some(Kind::Grid(variables));
        Ok(json!({ "kind": "nc", "variables": info }))
    }

    /// The gridded variables of an HDF5 file's groups, with their coordinates where named.
    fn grids(&self) -> Read<(BTreeMap<String, Variable>, Vec<Value>)> {
        let src = &self.held;
        let file = File::open(src)?;
        let mut queue = vec![(String::new(), file.root(src)?)];
        let mut found: Vec<(String, Dataset, BTreeMap<String, Text>)> = Vec::new();
        while let Some((path, group)) = queue.pop() {
            for link in group.links(src)? {
                let rustgis_hdf::hdf5::Target::Object(address) = link.target else { continue };
                let name = format!("{path}/{}", link.name);
                let object = file.object_at(src, address)?;
                match object.kind() {
                    rustgis_hdf::hdf5::Kind::Group if name.matches('/').count() < 8 => queue.push((name, object)),
                    rustgis_hdf::hdf5::Kind::Dataset if found.len() < 400 => {
                        let mut a = BTreeMap::new();
                        for key in ["units", "long_name", "scale_factor", "add_offset", "_FillValue", "missing_value", "valid_range"] {
                            let Some(at) = object.attribute(src, key)? else { continue };
                            let Ok(v) = at.read(src) else { continue };
                            let text = v.strings().ok().and_then(|s| s.into_iter().next());
                            a.insert(key.to_string(), Text { text, numbers: v.to_f64().unwrap_or_default() });
                        }
                        found.push((name, object.dataset(src)?, a));
                    }
                    _ => {}
                }
            }
        }
        let axis = |starts: &str, n: u64| -> Read<Option<(Vec<f64>, String)>> {
            for (_, d, a) in &found {
                let units = a.get("units").and_then(|u| u.text.clone()).unwrap_or_default();
                if d.shape() == [n] && units.starts_with(starts) {
                    return Ok(Some((d.read(src, &Selection::all(d.shape()), &Default::default())?.to_f64()?, units)));
                }
                if starts == "time" && d.shape() == [n] && units.contains(" since ") {
                    return Ok(Some((d.read(src, &Selection::all(d.shape()), &Default::default())?.to_f64()?, units)));
                }
            }
            Ok(None)
        };
        let (mut out, mut info) = (BTreeMap::new(), Vec::new());
        for (name, d, a) in &found {
            let s = d.shape();
            let [lead @ .., rows, cols] = s else { continue };
            if *rows < 8 || *cols < 8 || rows * cols > 60_000_000 || lead.iter().product::<u64>() == 0 {
                continue;
            }
            let class = format!("{:?}", d.datatype().class).to_lowercase();
            if !(class.starts_with("integer") || class.starts_with("fixed") || class.starts_with("float")) {
                continue;
            }
            let number = |k: &str| a.get(k).and_then(|t| t.numbers.first().copied());
            let text = |k: &str| a.get(k).and_then(|t| t.text.clone());
            let steps = lead.iter().product();
            let time = axis("time", steps)?;
            let v = Variable {
                fill: number("_FillValue").or(number("missing_value")),
                scale: number("scale_factor").unwrap_or(1.0),
                offset: number("add_offset").unwrap_or(0.0),
                range: a.get("valid_range").and_then(|t| Some((*t.numbers.first()?, *t.numbers.get(1)?))),
                lat: axis("degrees_north", *rows)?.map(|a| a.0),
                lon: axis("degrees_east", *cols)?.map(|a| a.0),
                time_units: time.as_ref().map(|t| t.1.clone()),
                time: time.map(|t| t.0),
                dataset: d.clone(),
            };
            let kind = if class.starts_with("float") { "decimal" } else { "integer" };
            let short = name.trim_start_matches('/').to_string();
            info.push(json!({ "name": short, "shape": s, "type": format!("{}-bit {kind}", d.datatype().size * 8), "units": text("units"), "long_name": text("long_name") }));
            out.insert(short, v);
        }
        Ok((out, info))
    }

    fn jp2_ranges(&self, r: &Request) -> Read<Value> {
        let Some(Kind::Jp2(image)) = &self.kind else { return Err(Stop::Say("not a JPEG 2000 image".into())) };
        let gaps: Vec<_> = image.plan(&self.held, r)?.into_iter().filter(|r| !self.held.holds(r)).map(|r| json!([r.start, r.end - r.start])).collect();
        Ok(if gaps.is_empty() { json!({}) } else { json!({ "need": gaps }) })
    }

    fn variable(&self, name: &str) -> Read<&Variable> {
        match &self.kind {
            Some(Kind::Grid(v)) => v.get(name).ok_or_else(|| Stop::Say(format!("no variable {name}"))),
            _ => Err(Stop::Say("not a gridded file".into())),
        }
    }

    fn nc_ranges(&self, name: &str, at: u32) -> Read<Value> {
        let v = self.variable(name)?;
        let plan = v.dataset.plan(&self.held, &selection(v.dataset.shape(), at))?;
        let gaps: Vec<_> = plan.iter().filter(|c| !self.held.holds(&c.range)).map(|c| json!([c.range.start, c.range.end - c.range.start])).collect();
        Ok(if gaps.is_empty() { json!({}) } else { json!({ "need": gaps }) })
    }

    fn slice(&self, name: &str, at: u32) -> Read<Slice> {
        let v = self.variable(name)?;
        let shape = v.dataset.shape();
        let raw = v.dataset.read(&self.held, &selection(shape, at), &Default::default())?.to_f64()?;
        let hash = hash(raw.iter().map(|x| (*x as f32).to_bits()));
        let values: Vec<f32> = raw
            .iter()
            .map(|x| {
                let out = v.fill == Some(*x) || v.range.is_some_and(|(a, b)| *x < a || *x > b);
                if out { f32::NAN } else { (x * v.scale + v.offset) as f32 }
            })
            .collect();
        let mut sorted: Vec<f32> = values.iter().copied().filter(|v| v.is_finite()).step_by((values.len() / 50_000).max(1)).collect();
        sorted.sort_unstable_by(f32::total_cmp);
        let pick = |f: f64| sorted.get(((sorted.len().saturating_sub(1)) as f64 * f) as usize).copied().unwrap_or(0.0);
        let flip = v.lat.as_ref().is_some_and(|l| l.first() < l.last());
        let label = match (&v.time, &v.time_units) {
            (Some(t), Some(u)) => t.get(at as usize).map(|t| when(*t, u)).unwrap_or_default(),
            _ => format!("Step {}", at + 1),
        };
        let [.., rows, cols] = shape else { return Err(Stop::Say("not a grid".into())) };
        Ok(Slice {
            width: *cols as u32,
            height: *rows as u32,
            values,
            lat: v.lat.clone().unwrap_or_default(),
            lon: v.lon.clone().unwrap_or_default(),
            lo: pick(0.01),
            hi: pick(0.99),
            flip,
            label,
            hash,
        })
    }
}

struct Text {
    text: Option<String>,
    numbers: Vec<f64>,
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

/// A time as CF writes it, left in the file's own units: the page doesn't guess at calendars.
fn when(t: f64, units: &str) -> String {
    let short: String = units.split_whitespace().take(3).collect::<Vec<_>>().join(" ");
    format!("{t} {short}")
}

#[wasm_bindgen]
pub struct Block {
    #[wasm_bindgen(readonly)]
    pub width: u32,
    #[wasm_bindgen(readonly)]
    pub height: u32,
    rgba: Vec<u8>,
    hash: String,
}
#[wasm_bindgen]
impl Block {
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
}
#[wasm_bindgen]
impl Slice {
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
