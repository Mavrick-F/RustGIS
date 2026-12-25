//! The public face: an opened image, what it says about itself, and the windows read from it.

use std::collections::HashMap;
use std::ops::Range;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use crate::decode::{Run, Want, Work, decoded_components, lock, precincts, tile as decode_tile, want};
use crate::geometry::Tile;
use crate::header::Main;
use crate::index::Index;
use crate::progression::Key;
use crate::read::Rect;
use crate::tile::Packets;
use crate::wavelet::Grid;
use crate::{Error, Result, Source, boxes, header};

/// Bytes of packet headers kept for windows to come.
const CACHE: usize = 64 << 20;
/// Samples one decode may return, all its planes together.
const SAMPLES: u64 = 1 << 30;
/// A precinct with more packet bytes than this has its headers read before its data is planned.
const WHOLE_PRECINCT: u64 = 256 << 10;
/// Ranges closer than this are fetched as one.
const GAP: u64 = 512;
/// Notes one decode returns at most.
const NOTES: usize = 32;

/// One component (band) of the codestream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Component {
    /// Size in samples at full resolution.
    pub width: u32,
    pub height: u32,
    /// Subsampling: one sample every `dx` by `dy` image pixels.
    pub dx: u32,
    pub dy: u32,
    /// Bits a sample.
    pub precision: u8,
    pub signed: bool,
}

/// The colour space a JP2 file declares.
#[derive(Debug, Clone, PartialEq)]
pub enum Colourspace {
    /// Enumerated 16.
    Srgb,
    /// Enumerated 17.
    Grey,
    /// Enumerated 18: the components are Y, Cb, Cr and the caller converts.
    Sycc,
    /// Another enumerated value.
    Enumerated(u32),
    /// An ICC profile.
    Icc(Vec<u8>),
}

/// The `pclr` box: a lookup table with one or more columns.
#[derive(Debug, Clone, PartialEq)]
pub struct Palette {
    /// Precision and signedness of each column.
    pub columns: Vec<(u8, bool)>,
    /// `entries[i][column]`.
    pub entries: Vec<Vec<i64>>,
}

/// One row of the `cmap` box: the component a channel comes from, and the palette column it goes
/// through (`None`: used as it is).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mapping {
    pub component: u16,
    pub palette_column: Option<u8>,
}

/// What a channel holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChannelKind {
    Colour,
    Opacity,
    PremultipliedOpacity,
    Other(u16),
}

/// One row of the `cdef` box.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Channel {
    pub index: u16,
    pub kind: ChannelKind,
    /// 0: the whole image; 1..: that colour of the colour space; 65535: none.
    pub association: u16,
}

/// What the JP2 boxes around the codestream say. All empty for a raw codestream.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Boxes {
    /// The GeoJP2 `uuid` box: a small GeoTIFF.
    pub geojp2: Option<Vec<u8>>,
    /// The root GML document of a GMLJP2 `asoc` box.
    pub gmljp2: Option<String>,
    /// Other XML boxes, such as the producer's metadata.
    pub xml: Vec<String>,
    /// The first colour specification this reader knows.
    pub colourspace: Option<Colourspace>,
    pub palette: Option<Palette>,
    pub mapping: Vec<Mapping>,
    pub channels: Vec<Channel>,
}

/// The window to read, in full-resolution image pixels from the image's upper left corner.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Request {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    /// Halve the resolution this many times, up to [`Image::levels`].
    pub reduce: u8,
    /// The components wanted, in this order; all when `None`.
    pub components: Option<Vec<usize>>,
    /// Decode only this many quality layers.
    pub layers: Option<u16>,
}

/// How to run a decode.
#[derive(Debug, Clone, Copy)]
pub struct Control<'a> {
    /// Threads to use at most; the result is the same for any number.
    pub threads: usize,
    /// Set it to stop with [`Error::Cancelled`].
    pub cancel: Option<&'a AtomicBool>,
}

impl Default for Control<'_> {
    fn default() -> Self {
        Self { threads: 1, cancel: None }
    }
}

/// One component's samples, row by row.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Plane {
    pub width: u32,
    pub height: u32,
    pub data: Vec<i32>,
}

/// A decoded window, on the reduced grid.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Decoded {
    /// The window's upper left corner and size on the image reduced `reduce` times.
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    /// One plane a requested component, after the inverse colour transform, level shift and
    /// clamping. A subsampled component's plane is smaller than the window.
    pub planes: Vec<Plane>,
    /// What was missing or damaged in the data this window needed, and filled with what could be
    /// decoded.
    pub notes: Vec<String>,
}

/// What a window still needs from the file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Need {
    /// Ranges to fetch, sorted and apart. All can be fetched at once.
    pub ranges: Vec<Range<u64>>,
    /// Whether these are all: when false, headers are among them and calling again names more.
    pub complete: bool,
}

/// An opened image: the main header and the JP2 boxes, plus a bounded cache of tile headers that
/// every clone shares.
#[derive(Clone)]
pub struct Image {
    inner: Arc<Inner>,
}

struct Inner {
    main: Main,
    /// Where the codestream ends, as far as is known.
    end: u64,
    levels: u8,
    boxes: Boxes,
    notes: Vec<String>,
    index: Mutex<Index>,
    cache: Mutex<Cache>,
}

/// Tiles' packet headers, the least recently used let go first.
#[derive(Default)]
struct Cache {
    tiles: HashMap<u32, Cached>,
    clock: u64,
    bytes: usize,
}

struct Cached {
    packets: Arc<Mutex<Packets>>,
    used: u64,
    bytes: usize,
}

impl Cache {
    fn get(&mut self, tile: u32) -> Option<Arc<Mutex<Packets>>> {
        self.clock += 1;
        let c = self.tiles.get_mut(&tile)?;
        c.used = self.clock;
        Some(c.packets.clone())
    }

    fn remove(&mut self, tile: u32) {
        if let Some(old) = self.tiles.remove(&tile) {
            self.bytes -= old.bytes;
        }
    }

    /// Adds a tile or updates its size, and drops others while that passes the limit.
    fn put(&mut self, tile: u32, packets: &Arc<Mutex<Packets>>, bytes: usize) {
        self.clock += 1;
        let new = Cached { packets: packets.clone(), used: self.clock, bytes };
        if let Some(old) = self.tiles.insert(tile, new) {
            self.bytes -= old.bytes;
        }
        self.bytes += bytes;
        while self.bytes > CACHE && self.tiles.len() > 1 {
            let oldest = self.tiles.iter().min_by_key(|(_, c)| c.used).map(|(&t, _)| t);
            let Some(old) = oldest.and_then(|t| self.tiles.remove(&t)) else { break };
            self.bytes -= old.bytes;
        }
    }
}

/// A request checked against the image.
struct Window {
    /// On the reference grid.
    rect: Rect,
    components: Vec<usize>,
    layers: u16,
    reduce: u8,
    tiles: Vec<u32>,
}

/// One tile's part of a window.
struct Prepared {
    tile: Arc<Tile>,
    work: Work,
    notes: Vec<String>,
}

impl Image {
    /// Reads the JP2 boxes and the codestream's main header, not the tiles.
    pub fn open(src: &dyn Source) -> Result<Image> {
        let container = boxes::read(src)?;
        let mut main = header::main(src, container.start)?;
        let mut notes = container.notes;
        notes.append(&mut main.notes);
        if let Some((h, w, n)) = container.size {
            let siz = &main.siz;
            let coded = (siz.image.height() as u32, siz.image.width() as u32, siz.components.len() as u16);
            if (h, w, n) != coded {
                notes.push(format!(
                    "the JP2 header says {w} x {h} with {n} components; the codestream has {} x {} with {}, which was used",
                    coded.1, coded.0, coded.2
                ));
            }
        }
        let end = match (container.end, src.len()) {
            (Some(a), Some(b)) => {
                if a > b {
                    notes.push(format!("the file is {} bytes shorter than it says", a - b));
                }
                a.min(b)
            }
            (a, b) => a.or(b).unwrap_or(u64::MAX),
        };
        let coded = main.params.cod.as_ref().map_or(0, |c| c.coding.levels);
        let levels =
            (0..main.siz.components.len()).map(|i| main.params.coc.get(&(i as u16)).map_or(coded, |c| c.levels)).min().unwrap_or(0);
        let index = Mutex::new(Index::new(&main, end));
        Ok(Image {
            inner: Arc::new(Inner { main, end, levels, boxes: container.boxes, notes, index, cache: Mutex::new(Cache::default()) }),
        })
    }

    /// Width in full-resolution pixels.
    pub fn width(&self) -> u32 {
        self.inner.main.siz.image.width() as u32
    }

    pub fn height(&self) -> u32 {
        self.inner.main.siz.image.height() as u32
    }

    /// The image's upper left corner on the codestream's reference grid, (0, 0) in most files. It
    /// decides which samples a reduced image keeps.
    pub fn origin(&self) -> (u32, u32) {
        let image = self.inner.main.siz.image;
        (image.x0 as u32, image.y0 as u32)
    }

    pub fn components(&self) -> &[Component] {
        &self.inner.main.siz.components
    }

    /// The largest usable [`Request::reduce`].
    pub fn levels(&self) -> u8 {
        self.inner.levels
    }

    pub fn tile_size(&self) -> (u32, u32) {
        self.inner.main.siz.tile
    }

    /// The number of quality layers.
    pub fn layers(&self) -> u16 {
        self.inner.main.params.cod.as_ref().map_or(1, |c| c.layers)
    }

    pub fn boxes(&self) -> &Boxes {
        &self.inner.boxes
    }

    /// What was assumed or skipped opening the file.
    pub fn notes(&self) -> &[String] {
        &self.inner.notes
    }

    /// The byte ranges [`Image::decode`] reads for this window. [`Error::Missing`] while headers
    /// are still needed.
    pub fn plan(&self, src: &dyn Source, request: &Request) -> Result<Vec<Range<u64>>> {
        let window = self.window(request)?;
        let mut ranges = Vec::new();
        for &tile in &window.tiles {
            self.ranges(src, &window, tile, &mut ranges, &mut Err)?;
        }
        Ok(merge(ranges))
    }

    /// The ranges to fetch next for this window, all at once: fetch them and call again until
    /// [`Need::complete`]. Takes fewer round trips than [`Image::plan`] when the window touches
    /// many tiles. Ranges the source holds already can be among them.
    pub fn probe(&self, src: &dyn Source, request: &Request) -> Result<Need> {
        let window = self.window(request)?;
        let mut ranges = Vec::new();
        // Tiles not found yet are looked for together.
        let mut headers = lock(&self.inner.index).resolve(src, &self.inner.main, self.inner.end, &window.tiles)?;
        for &tile in &window.tiles {
            if !headers.is_empty() && !lock(&self.inner.index).is_found(tile) {
                continue;
            }
            let mut keep = |e: Error| match e {
                Error::Missing { at, len } => {
                    headers.push(at..at.saturating_add(len));
                    Ok(())
                }
                e => Err(e),
            };
            match self.ranges(src, &window, tile, &mut ranges, &mut keep) {
                Ok(()) => {}
                Err(e) => keep(e)?,
            }
        }
        let complete = headers.is_empty();
        ranges.append(&mut headers);
        Ok(Need { ranges: merge(ranges), complete })
    }

    /// Where the tiles are in the file, in a form to keep with the file's address: opening it
    /// again, [`Image::restore_index`] saves following the tiles one by one. `None` until every
    /// tile was found, as after a [`Image::probe`] of the whole image that is complete, and for a
    /// damaged file.
    pub fn save_index(&self) -> Option<Vec<u8>> {
        lock(&self.inner.index).save(&self.inner.main, self.inner.end)
    }

    /// Takes what [`Image::save_index`] gave for the same file. Refuses one for a file of another
    /// length or header; each tile is checked against it when read, and if the file did change
    /// the index is dropped with a note.
    pub fn restore_index(&self, saved: &[u8]) -> Result<()> {
        lock(&self.inner.index).restore(&self.inner.main, self.inner.end, saved)
    }

    /// Decodes a window. A window that passes the image's edge is cut there.
    pub fn decode(&self, src: &dyn Source, request: &Request, control: &Control<'_>) -> Result<Decoded> {
        let window = self.window(request)?;
        let siz = &self.inner.main.siz;
        let reduce = u32::from(window.reduce);
        let rects: Vec<Rect> = window
            .components
            .iter()
            .filter_map(|&c| siz.components.get(c))
            .map(|c| window.rect.subsample(c.dx, c.dy).reduce(reduce))
            .collect();
        let total: u64 = rects.iter().map(|r| r.width() as u64 * r.height() as u64).sum();
        if total > SAMPLES {
            return Err(Error::TooLarge(format!(
                "the window has {total} samples; read it in parts of at most {SAMPLES}, or at a lower resolution"
            )));
        }
        let planes: Vec<Mutex<Grid<i32>>> = rects.iter().map(|r| Ok(Mutex::new(Grid::new(*r)?))).collect::<Result<_>>()?;
        let notes: Mutex<Vec<(u32, String)>> = Mutex::new(Vec::new());
        let all = Run { threads: control.threads.max(1), cancel: control.cancel };
        // Many tiles go one to a thread; the parts of a few are shared out.
        let by_tile = window.tiles.len() >= 2 * all.threads;
        let one = Run { threads: 1, ..all };
        let (outer, inner) = if by_tile { (all, one) } else { (one, all) };
        outer.each(
            window.tiles.len(),
            || (),
            |(), i| {
                let Some(&tile) = window.tiles.get(i) else { return Ok(()) };
                let Some(prepared) = self.prepare(src, &window, tile)? else {
                    lock(&notes).push((tile, "it isn't in the file, and its samples were left at 0".into()));
                    return Ok(());
                };
                lock(&notes).extend(prepared.notes.into_iter().map(|n| (tile, n)));
                if prepared.work.wants.is_empty() {
                    return Ok(());
                }
                let (samples, more) = decode_tile(src, &prepared.tile, &siz.components, &prepared.work, inner)?;
                lock(&notes).extend(more.into_iter().map(|n| (tile, n)));
                for (grid, w) in samples.iter().zip(&prepared.work.wants) {
                    for (plane, _) in planes.iter().zip(&window.components).filter(|(_, c)| **c == w.comp) {
                        let mut plane = lock(plane);
                        let r = grid.rect.intersect(&plane.rect);
                        for y in r.y0..r.y1 {
                            let from = grid.row(y, r.x0, r.x1);
                            let to = plane.row_mut(y, r.x0, r.x1);
                            if from.len() == to.len() {
                                to.copy_from_slice(from);
                            }
                        }
                    }
                }
                Ok(())
            },
        )?;
        let place = window.rect.reduce(reduce);
        let origin = siz.image.reduce(reduce);
        Ok(Decoded {
            x: (place.x0 - origin.x0) as u32,
            y: (place.y0 - origin.y0) as u32,
            width: place.width() as u32,
            height: place.height() as u32,
            planes: planes
                .into_iter()
                .map(|p| {
                    let g = p.into_inner().unwrap_or_else(std::sync::PoisonError::into_inner);
                    Plane { width: g.rect.width() as u32, height: g.rect.height() as u32, data: g.data }
                })
                .collect(),
            notes: self.told(notes.into_inner().unwrap_or_else(std::sync::PoisonError::into_inner)),
        })
    }

    /// Puts the notes of a decode in the tiles' order, the same for any number of threads.
    fn told(&self, mut notes: Vec<(u32, String)>) -> Vec<String> {
        notes.sort();
        notes.dedup();
        let more = notes.len().saturating_sub(NOTES);
        let mut out: Vec<String> = notes.into_iter().take(NOTES).map(|(tile, n)| format!("tile {tile}: {n}")).collect();
        if more > 0 {
            out.push(format!("and {more} more"));
        }
        out.extend(lock(&self.inner.index).notes().take(NOTES).cloned());
        out
    }

    fn window(&self, request: &Request) -> Result<Window> {
        let siz = &self.inner.main.siz;
        let image = siz.image;
        let (x, y) = (image.x0 + i64::from(request.x), image.y0 + i64::from(request.y));
        let rect = Rect::new(x, y, x + i64::from(request.width), y + i64::from(request.height));
        let rect = rect.intersect(&image);
        if rect.is_empty() {
            return Err(Error::Format("the window is empty or outside the image".into()));
        }
        if request.reduce > self.inner.levels {
            return Err(Error::Format(format!("the image can be halved {} times, not {}", self.inner.levels, request.reduce)));
        }
        let count = siz.components.len();
        let components = request.components.clone().unwrap_or_else(|| (0..count).collect());
        if let Some(c) = components.iter().find(|&&c| c >= count) {
            return Err(Error::Format(format!("there is no component {c}; the image has {count}")));
        }
        let index = |v: i64, origin: u32, size: u32| (v - i64::from(origin)) / i64::from(size.max(1));
        let (ox, oy) = siz.tile_origin;
        let (w, h) = siz.tile;
        let mut tiles = Vec::new();
        for q in index(rect.y0, oy, h)..=index(rect.y1 - 1, oy, h) {
            for p in index(rect.x0, ox, w)..=index(rect.x1 - 1, ox, w) {
                tiles.push(q as u32 * siz.tiles_across + p as u32);
            }
        }
        Ok(Window { rect, components, layers: request.layers.unwrap_or(u16::MAX).max(1), reduce: request.reduce, tiles })
    }

    /// The tile's packet headers, as far as they are known. `None`: the file doesn't have it.
    fn packets(&self, src: &dyn Source, tile: u32) -> Result<Option<Arc<Mutex<Packets>>>> {
        if let Some(p) = lock(&self.inner.cache).get(tile) {
            return Ok(Some(p));
        }
        let main = &self.inner.main;
        for _ in 0..2 {
            let (parts, listed) = {
                let mut index = lock(&self.inner.index);
                index.check_packed(src, main, self.inner.end, tile)?;
                (index.tile(src, main, self.inner.end, tile)?, index.is_listed())
            };
            if parts.is_empty() {
                return Ok(None);
            }
            match Packets::open(src, main, tile, &parts, listed)? {
                Ok(p) => {
                    let bytes = p.bytes();
                    let p = Arc::new(Mutex::new(p));
                    lock(&self.inner.cache).put(tile, &p, bytes);
                    return Ok(Some(p));
                }
                Err(_) => {
                    let mut index = lock(&self.inner.index);
                    if index.is_listed() {
                        index.distrust_list(main, self.inner.end);
                    }
                }
            }
        }
        Ok(None)
    }

    fn wants(&self, tile: &Tile, window: &Window) -> Vec<Want> {
        decoded_components(tile, &window.components)
            .into_iter()
            .filter_map(|c| {
                let comp = tile.comps.get(c)?;
                let rect = window.rect.subsample(comp.dx, comp.dy).reduce(u32::from(window.reduce));
                want(comp, c, rect, window.reduce)
            })
            .collect()
    }

    /// Finds a tile's packets for a window; `None` when the file doesn't have the tile.
    fn find(&self, src: &dyn Source, window: &Window, tile: u32) -> Result<Option<Found>> {
        loop {
            let Some(packets) = self.packets(src, tile)? else { return Ok(None) };
            let mut p = lock(&packets);
            let info = p.tile.clone();
            let wants = self.wants(&info, window);
            let keys = precincts(&info, &wants)?;
            let missing = p.locate(src, &keys, window.layers, window.reduce.into())?;
            if missing > 0 && p.ran_out() {
                let parts = p.parts();
                drop(p);
                if lock(&self.inner.index).more(src, &self.inner.main, self.inner.end, tile, parts)? {
                    lock(&self.inner.cache).remove(tile);
                    continue;
                }
                p = lock(&packets);
            }
            let note = (missing > 0).then(|| p.missing(missing));
            drop(p);
            return Ok(Some(Found { packets, info, wants, keys, note }));
        }
    }

    fn prepare(&self, src: &dyn Source, window: &Window, tile: u32) -> Result<Option<Prepared>> {
        let found = match self.find(src, window, tile) {
            Ok(Some(f)) => f,
            Ok(None) => return Ok(None),
            Err(Error::Format(why)) => {
                let tile = Arc::new(Tile::new(&self.inner.main, &header::Params::default(), tile)?);
                let notes = vec![format!("{why}; its samples were left at 0")];
                return Ok(Some(Prepared { tile, work: Work::default(), notes }));
            }
            Err(e) => return Err(e),
        };
        let mut p = lock(&found.packets);
        for key in &found.keys {
            p.load(src, *key, window.layers)?;
        }
        let work = Work::new(&p, found.wants, &found.keys, window.layers);
        let notes = p.notes.iter().cloned().chain(found.note).collect();
        p.shed(CACHE / 2);
        let bytes = p.bytes();
        drop(p);
        lock(&self.inner.cache).put(tile, &found.packets, bytes);
        Ok(Some(Prepared { tile: found.info, work, notes }))
    }

    /// Adds the ranges a tile's part of a window takes; `missing` says what to do about headers
    /// that aren't held.
    fn ranges(
        &self,
        src: &dyn Source,
        window: &Window,
        tile: u32,
        out: &mut Vec<Range<u64>>,
        missing: &mut dyn FnMut(Error) -> Result<()>,
    ) -> Result<()> {
        let found = match self.find(src, window, tile) {
            Ok(Some(f)) => f,
            Ok(None) | Err(Error::Format(_)) => return Ok(()),
            Err(e) => return Err(e),
        };
        let mut p = lock(&found.packets);
        let mut read = Vec::new();
        for key in &found.keys {
            let whole = p.unread(key, window.layers);
            if whole.is_empty() {
                read.push(*key);
            } else if whole.iter().map(|r| r.end - r.start).sum::<u64>() <= WHOLE_PRECINCT {
                out.extend(whole);
            } else {
                match p.load(src, *key, window.layers) {
                    Ok(()) => read.push(*key),
                    Err(e) => missing(e)?,
                }
            }
        }
        out.extend(Work::new(&p, found.wants, &read, window.layers).ranges());
        Ok(())
    }
}

struct Found {
    packets: Arc<Mutex<Packets>>,
    info: Arc<Tile>,
    wants: Vec<Want>,
    keys: Vec<Key>,
    note: Option<String>,
}

/// Sorts ranges and joins those that touch or nearly do.
fn merge(mut ranges: Vec<Range<u64>>) -> Vec<Range<u64>> {
    ranges.retain(|r| r.end > r.start);
    ranges.sort_unstable_by_key(|r| (r.start, r.end));
    let mut out: Vec<Range<u64>> = Vec::new();
    for r in ranges {
        match out.last_mut() {
            Some(last) if r.start <= last.end.saturating_add(GAP) => last.end = last.end.max(r.end),
            _ => out.push(r),
        }
    }
    out
}
