//! JPEG 2000 pictures (`.jp2`, `.j2k`), read by RustGIS's own decoder ([`rustgis_jpeg2000`]).
//!
//! A picture is read in place as a cloud-optimised GeoTIFF is: its resolution levels are the
//! overviews of a [`Layout`], and its blocks the tiles. The blocks are RustGIS's own grid (the
//! file's tiles when they are of a handy size), as the decoder reads any window of any level from
//! the few bytes that hold it. Read whole ([`read`]), it is held at the finest level that fits.
//!
//! What the boxes say of the channels (a palette, sYCC colours, opacity) is applied here; where
//! the picture lies is in [`place`].

mod place;

use std::borrow::Cow;
use std::ops::Range;
use std::sync::Arc;

use rustgis_jpeg2000::{ChannelKind, Colourspace, Control, Decoded, Error, Image, Need, Request, Source};
use tiff::decoder::DecodingResult;

use super::cog::{Gap, Layout, Level, Parse, Sparse};
use super::{ColorHint, Crs, Exact, GeoTransform, Part, PartRead, Raster, Uncounted, geotiff, pam};
use crate::loss::{LossCode, Note, Notes};
use crate::{DataError, Result};

/// The names a JPEG 2000 file is recognised by.
pub const EXTENSIONS: [&str; 5] = ["jp2", "j2k", "j2c", "jpc", "jpx"];

/// A block's side when the file's own tiles are of no handy size.
const BLOCK: u32 = 512;
/// The most channels read.
const MAX_BANDS: usize = 4096;
/// The most blocks all the levels have together.
const MAX_BLOCKS: u64 = 4 << 20;
/// Rows decoded at a time, about, by a read of the whole picture.
const STRIP: u32 = 1024;

fn fail(e: Error) -> DataError {
    match e {
        Error::Cancelled => DataError::Cancelled,
        Error::Unsupported(why) => DataError::Unsupported(format!("JPEG 2000: {why}")),
        e => DataError::Format(format!("JPEG 2000: {e}")),
    }
}

fn err(why: impl std::fmt::Display) -> DataError {
    DataError::Format(format!("JPEG 2000: {why}"))
}

/// The most bytes a header read may ask for.
const MAX_HEADER_READ: u64 = super::cog::MAX_HEADER;

impl Source for Sparse {
    fn len(&self) -> Option<u64> {
        self.length()
    }

    fn read(&self, at: u64, len: usize) -> rustgis_jpeg2000::Result<Cow<'_, [u8]>> {
        self.span(at, len).map_err(|gap| match gap {
            super::cog::Gap::PastEnd => Error::Truncated { at },
            super::cog::Gap::Missing(at, len) => Error::Missing { at, len },
        })
    }
}

/// A file on this computer, read where the decoder asks.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct OpenFile {
    file: std::sync::Mutex<std::fs::File>,
    len: u64,
}

#[cfg(not(target_arch = "wasm32"))]
impl OpenFile {
    pub fn new(file: std::fs::File) -> std::io::Result<OpenFile> {
        let len = file.metadata()?.len();
        Ok(OpenFile { file: std::sync::Mutex::new(file), len })
    }

    /// `len` bytes from `at`, or `None` past the file's end.
    pub fn bytes(&self, at: u64, len: usize) -> std::io::Result<Option<Vec<u8>>> {
        use std::io::{Read, Seek, SeekFrom};
        if at.checked_add(len as u64).is_none_or(|end| end > self.len) {
            return Ok(None);
        }
        let mut out = Vec::new();
        out.try_reserve_exact(len).map_err(std::io::Error::other)?;
        out.resize(len, 0);
        let mut file = self.file.lock().unwrap_or_else(|e| e.into_inner());
        file.seek(SeekFrom::Start(at))?;
        file.read_exact(&mut out)?;
        Ok(Some(out))
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Source for OpenFile {
    fn len(&self) -> Option<u64> {
        Some(self.len)
    }

    fn read(&self, at: u64, len: usize) -> rustgis_jpeg2000::Result<Cow<'_, [u8]>> {
        match self.bytes(at, len) {
            Ok(Some(b)) => Ok(Cow::Owned(b)),
            Ok(None) => Err(Error::Truncated { at }),
            Err(e) => Err(Error::Format(format!("the file can't be read ({e})"))),
        }
    }
}

/// A file's bytes, held.
pub(super) struct Held<'a>(pub &'a [u8]);

impl Source for Held<'_> {
    fn len(&self) -> Option<u64> {
        Some(self.0.len() as u64)
    }

    fn read(&self, at: u64, len: usize) -> rustgis_jpeg2000::Result<Cow<'_, [u8]>> {
        Source::read(self.0, at, len)
    }
}

/// How one band is made from the decoded components.
#[derive(Clone, Debug, PartialEq)]
struct BandOf {
    component: usize,
    /// The palette's values for the component's, when the band goes through it.
    lookup: Option<Arc<Vec<i32>>>,
}

/// An opened picture: the decoder's image, and how its components make a raster's bands.
#[derive(Clone)]
pub struct Picture {
    image: Image,
    bands: Vec<BandOf>,
    color: ColorHint,
    /// The bands' first three are Y, Cb and Cr, of this many bits, turned into red, green and blue.
    sycc: Option<u8>,
    data_type: &'static str,
    signed: bool,
    /// The most bits a band's values take.
    bits: u8,
    notes: Notes,
}

impl std::fmt::Debug for Picture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Picture").field("size", &(self.image.width(), self.image.height())).field("bands", &self.bands.len()).finish()
    }
}

/// The type a band of `bits` bits is held as.
fn data_type(bits: u8, signed: bool) -> &'static str {
    match (bits, signed) {
        (..=8, false) => "UInt8",
        (..=8, true) => "Int8",
        (..=16, false) => "UInt16",
        (..=16, true) => "Int16",
        (_, false) => "UInt32",
        (_, true) => "Int32",
    }
}

impl Picture {
    fn open(src: &dyn Source) -> std::result::Result<Picture, Error> {
        Self::of(Image::open(src)?)
    }

    /// How the image's components make bands, by its boxes: a palette's columns, the colours in
    /// order, opacity last.
    fn of(image: Image) -> std::result::Result<Picture, Error> {
        let components = image.components();
        if components.is_empty() || image.width() == 0 || image.height() == 0 {
            return Err(Error::Format("it holds no picture".into()));
        }
        if components.len() > MAX_BANDS {
            return Err(Error::TooLarge(format!("it has {} components, more than the {MAX_BANDS} read", components.len())));
        }
        let boxes = image.boxes();
        let mut notes = Notes::default();
        notes.extend(image.notes().iter().map(|n| Note::loss(LossCode::DroppedValue, n.clone())));
        // The channels, before the definitions put them in order: each its component, its palette
        // column and its precision.
        let mut channels: Vec<(BandOf, u8, bool)> = Vec::new();
        let mut table = None;
        if let Some(palette) = boxes.palette.as_ref().filter(|_| !boxes.mapping.is_empty()) {
            // An index with colours of 8 bits is kept as one, with its colour table, as a palette
            // GeoTIFF is.
            let one = boxes.mapping.first().map(|m| m.component);
            let whole = boxes.mapping.iter().all(|m| Some(m.component) == one && m.palette_column.is_some());
            let bytes = palette.columns.iter().all(|c| *c == (8, false));
            let order = boxes.mapping.iter().filter_map(|m| m.palette_column).map(usize::from).collect::<Vec<_>>();
            let plain = boxes.channels.iter().enumerate().all(|(i, c)| {
                usize::from(c.index) == i
                    && if i < 3 {
                        c.kind == ChannelKind::Colour && usize::from(c.association) == i + 1
                    } else {
                        c.kind == ChannelKind::Opacity
                    }
            });
            let rgb = !matches!(boxes.colourspace, Some(Colourspace::Sycc | Colourspace::Grey));
            if whole && bytes && plain && rgb && matches!(order.len(), 3 | 4) && palette.entries.len() <= 256 {
                let at = |row: &Vec<i64>, i: usize, other: u8| {
                    order.get(i).and_then(|c| row.get(*c)).and_then(|v| u8::try_from(*v).ok()).unwrap_or(other)
                };
                table = Some(palette.entries.iter().map(|row| [at(row, 0, 0), at(row, 1, 0), at(row, 2, 0), at(row, 3, 255)]).collect());
                let component = usize::from(one.unwrap_or(0));
                let c = components.get(component).ok_or_else(|| Error::Format("its palette names a component it doesn't have".into()))?;
                channels.push((BandOf { component, lookup: None }, c.precision, c.signed));
            } else {
                for m in boxes.mapping.iter().take(MAX_BANDS) {
                    let component = usize::from(m.component);
                    let c =
                        components.get(component).ok_or_else(|| Error::Format("its palette names a component it doesn't have".into()))?;
                    channels.push(match m.palette_column.map(usize::from) {
                        Some(column) => {
                            let &(bits, signed) = palette
                                .columns
                                .get(column)
                                .ok_or_else(|| Error::Format("its component mapping names a palette column it doesn't have".into()))?;
                            let clamp = |v: i64| v.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
                            let values = palette.entries.iter().map(|row| row.get(column).copied().map_or(0, clamp)).collect();
                            (BandOf { component, lookup: Some(Arc::new(values)) }, bits, signed)
                        }
                        None => (BandOf { component, lookup: None }, c.precision, c.signed),
                    });
                }
            }
        } else {
            channels.extend(components.iter().enumerate().map(|(i, c)| (BandOf { component: i, lookup: None }, c.precision, c.signed)));
        }
        // The colours in their order, then opacity, then the rest.
        let mut alpha = false;
        if table.is_none() && !boxes.channels.is_empty() {
            let rank = |i: usize| match boxes.channels.iter().find(|c| usize::from(c.index) == i) {
                Some(c) if c.kind == ChannelKind::Colour && (1..=4096).contains(&c.association) => usize::from(c.association),
                Some(c) if matches!(c.kind, ChannelKind::Opacity | ChannelKind::PremultipliedOpacity) && c.association == 0 => 10_000,
                _ => 20_000,
            };
            let mut order: Vec<(usize, usize)> = (0..channels.len()).map(|i| (rank(i), i)).collect();
            order.sort();
            alpha = order.iter().any(|(r, _)| *r == 10_000);
            channels = order.iter().filter_map(|(_, i)| channels.get(*i).cloned()).collect();
            if boxes.channels.iter().any(|c| c.kind == ChannelKind::PremultipliedOpacity) {
                notes.push(Note::plain("its colours are already multiplied by its opacity: they are drawn as stored"));
            }
        }
        let bits = channels.iter().map(|c| c.1).max().unwrap_or(8);
        let signed = channels.iter().any(|c| c.2);
        let n = channels.len();
        // The components are of one kind (a codestream may mix them): colours need the same.
        let colours = n.saturating_sub(usize::from(alpha));
        let same = channels.iter().take(3).all(|c| Some((c.1, c.2)) == channels.first().map(|f| (f.1, f.2)));
        let three = colours >= 3 && same;
        let sycc = (matches!(boxes.colourspace, Some(Colourspace::Sycc)) && three && !signed).then_some(bits);
        // Bare codestreams say nothing: three bands of bytes are taken as colours, as a picture's are.
        let bare = boxes.colourspace.is_none() && (3..=4).contains(&n) && bits <= 8;
        let color = match (table, &boxes.colourspace) {
            (Some(table), _) => ColorHint::Palette(table),
            (None, Some(Colourspace::Srgb | Colourspace::Sycc)) if three => ColorHint::Rgb { alpha: alpha && colours == 3 },
            (None, Some(Colourspace::Icc(_))) if three && colours == 3 => ColorHint::Rgb { alpha },
            (None, None) if bare && three => ColorHint::Rgb { alpha },
            _ if alpha && colours == 1 => ColorHint::GrayAlpha,
            _ => ColorHint::Gray,
        };
        let bands = channels.into_iter().map(|c| c.0).collect();
        Ok(Picture { image, bands, color, sycc, data_type: data_type(bits, signed), signed, bits, notes })
    }

    /// The size of level `reduce`.
    fn size(&self, reduce: u8) -> (u32, u32) {
        (reduced(self.image.width(), reduce), reduced(self.image.height(), reduce))
    }

    /// The bytes block `index` of level `l` still needs of those `have` holds: none once it can be
    /// decoded. Get them all, add them, and ask again.
    pub fn block_needs(&self, have: &Sparse, l: &Level, index: u32) -> Result<Vec<Range<u64>>> {
        let Some(request) = self.request(l, index) else { return Err(err("no such block")) };
        self.needs(have, &request)
    }

    fn needs(&self, have: &Sparse, request: &Request) -> Result<Vec<Range<u64>>> {
        match self.image.probe(have, request) {
            // From the first byte not held: a range often starts with a header already read.
            Ok(Need { ranges, .. }) => Ok(ranges
                .into_iter()
                .filter(|r| r.start < r.end)
                .filter_map(|r| match have.span(r.start, (r.end - r.start) as usize) {
                    Ok(_) => None,
                    Err(Gap::Missing(from, _)) => Some(from.clamp(r.start, r.end - 1)..r.end),
                    Err(Gap::PastEnd) => Some(r),
                })
                .collect()),
            Err(Error::Missing { at, len }) => Ok(std::iter::once(at..at.saturating_add(len)).collect()),
            Err(e) => Err(fail(e)),
        }
    }

    /// The bytes the blocks `at` of level `l` need together, as [`Picture::block_needs`] gives one's:
    /// the file's tiles are found in fewer round trips when all those wanted are known. `None` when
    /// the blocks don't make a whole rectangle.
    pub fn blocks_need(&self, have: &Sparse, l: &Level, at: &[u32]) -> Option<Result<Vec<Range<u64>>>> {
        let reduce = u8::try_from(l.ifd).ok()?;
        let place = |i: &u32| (i % l.across().max(1), i / l.across().max(1));
        let (x0, x1) = (at.iter().map(|i| place(i).0).min()?, at.iter().map(|i| place(i).0).max()?);
        let (y0, y1) = (at.iter().map(|i| place(i).1).min()?, at.iter().map(|i| place(i).1).max()?);
        let (across, down) = (x1 - x0 + 1, y1 - y0 + 1);
        if u64::from(across) * u64::from(down) > at.len() as u64 {
            return None;
        }
        let (x, y) = (x0.checked_mul(l.tile_width)?, y0.checked_mul(l.tile_height)?);
        let (w, h) = (across.checked_mul(l.tile_width)?, down.checked_mul(l.tile_height)?);
        Some(self.needs(have, &self.window(reduce, x, y, w, h)?))
    }

    /// Where the file's tiles are, once all were found, to give [`Picture::restore_index`].
    pub fn save_index(&self) -> Option<Vec<u8>> {
        self.image.save_index()
    }

    /// Takes what [`Picture::save_index`] gave for the same file; for another it is left alone.
    pub fn restore_index(&self, saved: &[u8]) -> bool {
        self.image.restore_index(saved).is_ok()
    }

    fn request(&self, l: &Level, index: u32) -> Option<Request> {
        if index >= l.tiles() {
            return None;
        }
        let reduce = u8::try_from(l.ifd).ok()?;
        let (col, row) = (index % l.across().max(1), index / l.across().max(1));
        let (x, y) = (col.checked_mul(l.tile_width)?, row.checked_mul(l.tile_height)?);
        self.window(reduce, x, y, l.tile_width, l.tile_height)
    }

    /// The request for a window of level `reduce`, given on that level's pixels.
    fn window(&self, reduce: u8, x: u32, y: u32, w: u32, h: u32) -> Option<Request> {
        let up = |v: u32, max: u32| u32::try_from(u64::from(v) << reduce).unwrap_or(max).min(max);
        let (full_w, full_h) = (self.image.width(), self.image.height());
        let (x0, y0) = (up(x, full_w), up(y, full_h));
        let (x1, y1) = (up(x.saturating_add(w), full_w), up(y.saturating_add(h), full_h));
        let mut components: Vec<usize> = self.bands.iter().map(|b| b.component).collect();
        components.sort_unstable();
        components.dedup();
        (x0 < x1 && y0 < y1).then_some(Request {
            x: x0,
            y: y0,
            width: x1 - x0,
            height: y1 - y0,
            reduce,
            components: Some(components),
            layers: None,
        })
    }

    /// Decodes a window: its samples, band after band in each pixel, its size, and what the
    /// decoder said of it.
    fn samples(
        &self,
        src: &dyn Source,
        request: &Request,
        threads: usize,
    ) -> std::result::Result<(Vec<i32>, (u32, u32), Vec<String>), Error> {
        let Decoded { width, height, planes, notes, .. } = self.image.decode(src, request, &Control { threads, ..Control::default() })?;
        let (w, h, n) = (width as usize, height as usize, self.bands.len());
        let total = w.checked_mul(h).and_then(|c| c.checked_mul(n)).ok_or_else(|| Error::TooLarge("the window is too large".into()))?;
        let mut out = Vec::new();
        out.try_reserve_exact(total).map_err(|_| Error::TooLarge(format!("there isn't memory for {width} × {height} pixels")))?;
        out.resize(total, 0i32);
        let asked = request.components.as_deref().unwrap_or_default();
        for (b, band) in self.bands.iter().enumerate() {
            let plane = asked.iter().position(|c| *c == band.component).and_then(|i| planes.get(i));
            let plane = plane.filter(|p| p.width > 0 && p.height > 0).ok_or_else(|| Error::Format("a component wasn't decoded".into()))?;
            let (pw, ph) = (plane.width as usize, plane.height as usize);
            let value = |v: i32| match &band.lookup {
                // An index past the palette takes its last entry, as the standard says.
                Some(t) => t.get((v.max(0) as usize).min(t.len().saturating_sub(1))).copied().unwrap_or(0),
                None => v,
            };
            for (y, row) in out.chunks_exact_mut((w * n).max(1)).enumerate() {
                let source = if ph == h { y } else { y * ph / h.max(1) };
                let line = plane.data.get(source * pw..(source + 1) * pw).unwrap_or_default();
                let cells = row.iter_mut().skip(b).step_by(n.max(1));
                if pw == w {
                    cells.zip(line).for_each(|(cell, v)| *cell = value(*v));
                } else {
                    cells.enumerate().for_each(|(x, cell)| *cell = line.get(x * pw / w.max(1)).map_or(0, |v| value(*v)));
                }
            }
        }
        if let Some(bits) = self.sycc {
            to_rgb(&mut out, n, bits);
        }
        Ok((out, (width, height), notes))
    }

    /// Block `index` of level `l`, decoded from the bytes `src` holds: its samples (cut to the
    /// image's edge) in the type the layout says.
    pub(super) fn block(&self, src: &dyn Source, l: &Level, index: u32) -> Result<DecodingResult> {
        let request = self.request(l, index).ok_or_else(|| err("no such block"))?;
        let (samples, _, notes) = self.samples(src, &request, 1).map_err(fail)?;
        // Drawn with what is missing made up, a damaged block would look like any other.
        match notes.first() {
            Some(note) => Err(err(format!("part of the picture is damaged: {note}"))),
            None => Ok(self.typed(samples)),
        }
    }

    fn typed(&self, samples: Vec<i32>) -> DecodingResult {
        match (self.bits, self.signed) {
            (..=8, false) => DecodingResult::U8(samples.into_iter().map(|v| v as u8).collect()),
            (..=8, true) => DecodingResult::I8(samples.into_iter().map(|v| v as i8).collect()),
            (..=16, false) => DecodingResult::U16(samples.into_iter().map(|v| v as u16).collect()),
            (..=16, true) => DecodingResult::I16(samples.into_iter().map(|v| v as i16).collect()),
            _ => DecodingResult::I32(samples),
        }
    }

    /// The levels as a layout's, their blocks numbered from 1 for their places: nothing reads the
    /// bytes there, as [`Picture::block_needs`] says which they are.
    fn levels(&self) -> Result<Vec<Level>> {
        let (tw, th) = self.image.tile_size();
        let mut left = MAX_BLOCKS;
        let mut out = Vec::new();
        for reduce in 0..=self.image.levels().min(31) {
            let (width, height) = self.size(reduce);
            // The file's own tiles, when they are of a handy size at this level.
            let side = |tile: u32| {
                let own = tile >> reduce;
                if tile.is_multiple_of(1u32 << reduce) && (256..=1024).contains(&own) { own } else { BLOCK }
            };
            let mut level = Level {
                ifd: usize::from(reduce),
                width,
                height,
                tile_width: side(tw),
                tile_height: side(th),
                native_sample_bytes: match self.bits {
                    0..=8 => 1,
                    9..=16 => 2,
                    _ => 4,
                },
                offsets: Vec::new(),
                counts: Vec::new(),
            };
            let blocks = u64::from(level.across()) * u64::from(level.down());
            left = left.checked_sub(blocks).ok_or_else(|| err(format!("{width} × {height} pixels are too many to read in place")))?;
            level.offsets = (1..=blocks).collect();
            // About what a block's bytes come to, for the budgets that add them up.
            let bits = u64::from(level.tile_width) * u64::from(level.tile_height) * self.bands.len() as u64 * u64::from(self.bits);
            level.counts = vec![(bits / 16).clamp(1, 16 << 20); blocks as usize];
            out.push(level);
            if width <= 1 && height <= 1 {
                break;
            }
        }
        Ok(out)
    }
}

/// `v` halved `reduce` times, each rounded up.
fn reduced(v: u32, reduce: u8) -> u32 {
    (u64::from(v)).div_ceil(1u64 << reduce.min(32)) as u32
}

/// Y, Cb, Cr of `bits` bits into red, green and blue (IEC 61966-2-1 Amendment 1), in place, in
/// pixels of `n` samples.
fn to_rgb(samples: &mut [i32], n: usize, bits: u8) {
    let max = ((1u64 << bits.min(31)) - 1) as f64;
    let half = (1u64 << bits.clamp(1, 31).saturating_sub(1)) as f64;
    for px in samples.chunks_exact_mut(n.max(3)) {
        if let [y, cb, cr, ..] = px {
            let (l, b, r) = (f64::from(*y), f64::from(*cb) - half, f64::from(*cr) - half);
            let to = |v: f64| v.round().clamp(0.0, max) as i32;
            (*y, *cb, *cr) = (to(l + 1.402 * r), to(l - 0.344_136 * b - 0.714_136 * r), to(l + 1.772 * b));
        }
    }
}

/// The layout of a JPEG 2000 file from the bytes read so far, with the `.aux.xml` sidecar beside
/// it. One turned or without coordinates is read whole, as such a GeoTIFF is.
pub(super) fn layout(have: &Sparse, sidecar: Option<&Arc<pam::Pam>>) -> Result<Parse> {
    let picture = match Picture::open(have) {
        Ok(p) => p,
        Err(Error::Missing { len, .. }) if len > MAX_HEADER_READ => return Err(err("its header is too large")),
        Err(Error::Missing { at, len }) => return Ok(Parse::Need(at, at.saturating_add(len.max(1)))),
        Err(e) => return Err(fail(e)),
    };
    let pam = sidecar.map(Arc::as_ref);
    if let Some(detail) = pam.and_then(|pam| pam.lost.texts().next()) {
        return Err(err(format!("its .aux.xml sidecar: {detail}")));
    }
    let size = picture.size(0);
    let boxes = picture.image.boxes();
    let found = place::find(boxes.geojp2.as_deref(), boxes.gmljp2.as_deref(), size, pam);
    let own_nodata = found.nodata;
    let (place, said) = found.place(size, None)?;
    let Some(place) = place else { return Ok(Parse::NotTiled("a picture without coordinates is read whole".into())) };
    let Some(transform) = north_up(place.affine) else { return Ok(Parse::NotTiled("a rotated picture is read whole".into())) };
    if place.crs == Crs::Engineering {
        return Ok(Parse::NotTiled(geotiff::ENGINEERING_WHOLE.into()));
    }
    let bands = picture.bands.len();
    let palette = match &picture.color {
        ColorHint::Palette(table) => Some(table.clone()),
        _ => None,
    };
    let mut lost = picture.notes.clone();
    lost.extend(said);
    let color = if palette.is_some() { ColorHint::Gray } else { picture.color.clone() };
    let pam_colour_loss = pam.and_then(|p| p.unapplied_colours(&color, palette.is_some(), bands, pam::SIDECAR));
    let levels = picture.levels()?;
    Ok(Parse::Done(Box::new(Layout::of_picture(
        levels,
        place.crs,
        transform,
        pam::Pam::tiff_nodata(pam, own_nodata, bands),
        sidecar.cloned(),
        pam_colour_loss,
        (bands, color, palette),
        picture.data_type,
        picture.sample_bits(),
        lost,
        Arc::new(picture),
    ))))
}

/// An affine's grid, when its rows run along x and its columns along y.
fn north_up([x, xc, xr, y, yc, yr]: [f64; 6]) -> Option<GeoTransform> {
    (xr == 0.0 && yc == 0.0).then_some(GeoTransform { origin_x: x, origin_y: y, pixel_width: xc, pixel_height: yr })
}

impl Picture {
    fn sample_bits(&self) -> Option<u8> {
        Some(self.bits).filter(|b| matches!(b, 1 | 2 | 4) && self.bands.len() == 1 && !self.signed)
    }
}

/// The original grid of a file's picture, as [`geotiff::read_image_grid`] reads a GeoTIFF's: from
/// its boxes or its sidecar, in the system `given` when that placed it. No system is assumed.
pub(super) fn image_grid(src: &dyn Source, pam: Option<&pam::Pam>, given: Option<Crs>) -> Result<super::ImageGrid> {
    let picture = Picture::open(src).map_err(fail)?;
    let boxes = picture.image.boxes();
    let size = picture.size(0);
    let (place, _) = place::find(boxes.geojp2.as_deref(), boxes.gmljp2.as_deref(), size, pam).place(size, given)?;
    let place = place.ok_or_else(|| err("image grid requires coordinates in the file or its .aux.xml sidecar"))?;
    if place.assumed {
        return Err(err("image grid requires a recognised embedded coordinate system"));
    }
    super::ImageGrid::new(size.0, size.1, place.crs, place.affine)
}

/// How a read of a whole file, or of part of it, is to be placed.
#[derive(Clone, Copy, Default)]
pub(super) struct Asked<'a> {
    /// The `"crs"` given with it, for a file that names no usable system.
    pub crs: Option<Crs>,
    /// Read as a scan: its pixels alone.
    pub scan: bool,
    pub pam: Option<&'a pam::Pam>,
}

/// Reads a file at the finest level that fits `max` samples, or `part` of it so (`Ok(None)` for one
/// turned or without coordinates, which isn't read by part).
pub(super) fn read(src: &dyn Source, name: &str, max: usize, part: Option<Part>, asked: Asked) -> Result<Option<PartRead>> {
    if src.read(0, 12).map_or(true, |head| super::jpeg2000_extension(&head).is_none()) {
        return Err(DataError::Format("not a JPEG 2000 file (it has neither the JP2 signature nor a codestream's markers)".into()));
    }
    let picture = Picture::open(src).map_err(fail)?;
    let boxes = picture.image.boxes();
    let full = picture.size(0);
    let found = if asked.scan {
        place::find(None, None, full, None)
    } else {
        place::find(boxes.geojp2.as_deref(), boxes.gmljp2.as_deref(), full, asked.pam)
    };
    let own_nodata = found.nodata;
    let (place, said) = found.place(full, asked.crs)?;
    let straight = place.as_ref().map(|p| north_up(p.affine));
    if part.is_some() && !matches!(straight, Some(Some(_))) {
        return Ok(None);
    }
    let n = picture.bands.len();
    // A level's pixels are 2^reduce of the full image's, from its corner: the last can pass its edge.
    let extent = |reduce: u8| {
        let k = (1u64 << reduce) as f64;
        (f64::from(full.0) / k, f64::from(full.1) / k)
    };
    let span = |reduce: u8| {
        let (w, h) = picture.size(reduce);
        part.map_or(geotiff::Span::whole(w, h), |p| p.span((w, h), extent(reduce)))
    };
    let samples = |reduce: u8| span(reduce).width().saturating_mul(span(reduce).height()).saturating_mul(n);
    let coarsest = picture.image.levels();
    let Some(reduce) = (0..=coarsest).find(|r| samples(*r) <= max) else {
        let (w, h) = picture.size(coarsest);
        return Err(DataError::Format(format!(
            "its {} × {} pixels are too many to hold, and so are the {w} × {h} of the smallest size it holds: cut the area you need out of it with another program, or save it with more resolution levels",
            full.0, full.1
        )));
    };
    let span = span(reduce);
    let (w, h) = span.size();
    let nodata_exact = pam::Pam::tiff_nodata(asked.pam, own_nodata, n);
    let uncounted = Uncounted::new(nodata_exact, None);
    let mut lost = picture.notes.clone();
    lost.extend(said);
    let (mut bands, rounded) = decode_whole(&picture, src, reduce, span, uncounted, &mut lost)?;
    let nodata = nodata_exact.map(Exact::wide);
    let k = 1u32 << reduce;
    let mut raster = match (place, straight) {
        (Some(place), Some(straight)) => {
            let scale = f64::from(k);
            let (transform, w, h) = match straight {
                Some(t) => (GeoTransform { pixel_width: t.pixel_width * scale, pixel_height: t.pixel_height * scale, ..t }, w, h),
                None => {
                    let [x, xc, xr, y, yc, yr] = place.affine;
                    let (turned, ow, oh, grid) =
                        super::north_up(&bands, w, h, [x, xc * scale, xr * scale, y, yc * scale, yr * scale], max)?;
                    lost.push(geotiff::turned_note(place.affine, (ow, oh), &grid));
                    bands = turned;
                    (grid, ow, oh)
                }
            };
            let part_of = GeoTransform {
                origin_x: transform.origin_x + f64::from(span.cols.0) * transform.pixel_width,
                origin_y: transform.origin_y + f64::from(span.rows.0) * transform.pixel_height,
                ..transform
            };
            let mut r = Raster::new(name, w, h, bands, part_of, place.crs, nodata, picture.color.clone(), picture.data_type)?;
            r.crs_assumed = place.assumed;
            r.crs_given = place.given;
            r.step = if straight.is_some() { k } else { 1 };
            r
        }
        _ => {
            let mut r =
                Raster::new(name, w, h, bands, super::unreferenced(w, h), Crs::LonLat, nodata, picture.color.clone(), picture.data_type)?;
            r.georeferenced = false;
            r.step = k;
            r
        }
    };
    if reduce > 0 {
        raster.overview = Some(match part {
            Some(_) => (w.saturating_mul(k).min(full.0), h.saturating_mul(k).min(full.1)),
            None => full,
        });
    }
    raster.rounded = rounded;
    raster.sample_bits = picture.sample_bits();
    raster.lost.extend(lost);
    // A turned picture's grid is its own, not the level's.
    let (level_w, level_h) = if part.is_some() { picture.size(reduce) } else { (raster.width, raster.height) };
    let mut grid = (raster.transform, level_w, level_h);
    grid.0.origin_x -= f64::from(span.cols.0) * grid.0.pixel_width;
    grid.0.origin_y -= f64::from(span.rows.0) * grid.0.pixel_height;
    let bounds = if part.is_some() { super::extent_of(&grid.0, raster.transformer(), grid.1, grid.2) } else { raster.extent() };
    Ok(Some(PartRead { raster, at: (span.cols.0, span.rows.0), grid, bounds, full }))
}

/// `span` of level `reduce` as bands, decoded some rows at a time on several threads, and how many
/// values of each band `f32` rounded.
fn decode_whole(
    picture: &Picture,
    src: &dyn Source,
    reduce: u8,
    span: geotiff::Span,
    uncounted: Uncounted,
    lost: &mut Notes,
) -> Result<(Vec<Vec<f32>>, Vec<u64>)> {
    let n = picture.bands.len();
    let (w, h) = span.size();
    let mut bands = (0..n).map(|_| super::grid(w as usize, h as usize)).collect::<Result<Vec<Vec<f32>>>>()?;
    let mut rounded = vec![0u64; n];
    // Rows in whole tiles of the file, so none is decoded for two strips.
    let tile = (picture.image.tile_size().1 >> reduce).max(1);
    let step = if tile >= 2 * STRIP { STRIP } else { tile * (STRIP / tile).max(1) };
    let edges = {
        let mut edges = vec![span.rows.0];
        while let Some(&last) = edges.last().filter(|l| **l < span.rows.1) {
            edges.push(((last / step + 1).saturating_mul(step)).min(span.rows.1));
        }
        edges
    };
    let threads = crate::threads::max();
    let mut said: Vec<String> = Vec::new();
    crate::progress::begin(edges.len().saturating_sub(1));
    for rows in edges.windows(2) {
        crate::progress::check()?;
        let &[y0, y1] = rows else { continue };
        let request = picture.window(reduce, span.cols.0, y0, w, y1 - y0).ok_or_else(|| err("an empty window"))?;
        let (samples, size, notes) = picture.samples(src, &request, threads).map_err(fail)?;
        if size != (w, y1 - y0) {
            return Err(err("a window came back another size"));
        }
        for note in notes {
            if said.len() < 8 && !said.contains(&note) {
                said.push(note);
            }
        }
        for (b, band) in bands.iter_mut().enumerate() {
            band.extend(samples.iter().skip(b).step_by(n.max(1)).map(|v| *v as f32));
        }
        if picture.bits > 24 {
            let buf = DecodingResult::I32(samples);
            for j in 0..geotiff::sample_count(&buf) {
                if !geotiff::held_exactly(&buf, j, uncounted)
                    && let Some(c) = rounded.get_mut(j % n.max(1))
                {
                    *c += 1;
                }
            }
        }
        crate::progress::step(1)?;
    }
    lost.extend(said.into_iter().map(|n| Note::loss(LossCode::DroppedValue, n)));
    if rounded.iter().all(|c| *c == 0) {
        rounded.clear();
    }
    Ok((bands, rounded))
}

#[cfg(test)]
mod tests;
