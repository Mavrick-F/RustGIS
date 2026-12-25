//! Decoding a window: which precincts and code-blocks it takes, their samples, the inverse
//! wavelet over just that region, and the colour transform.

use std::cmp::Reverse;
use std::collections::HashSet;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use crate::block::{Decoder, Orient, Segment, Word};
use crate::geometry::{Tile, TileComp, bands};
use crate::image::Component;
use crate::progression::Key;
use crate::read::Rect;
use crate::tile::Packets;
use crate::wavelet::{Grid, Irreversible, Kernel, Reversible, Support, support, synthesize};
use crate::{Error, Result, Source};

/// Samples one tile's window may take, all its components together.
const TILE_SAMPLES: usize = 1 << 31;
/// Precincts one tile's window may take.
const PRECINCTS: u64 = 1 << 23;

/// A component's window in one tile.
pub(crate) struct Want {
    pub comp: usize,
    /// The window on the component's reduced grid.
    pub window: Rect,
    /// Halvings past the tile's own levels, made by leaving samples out.
    extra: u32,
    /// The window on the lowest resolution decoded, and that resolution.
    source: Rect,
    top: u8,
    /// What each resolution above the lowest takes, lowest first.
    supports: Vec<Support>,
}

impl Want {
    fn lowest(&self) -> Rect {
        self.supports.first().map_or(self.source, |s| s.bands[0])
    }

    /// The part of band `b` of resolution `r` it takes.
    fn band(&self, r: u8, b: usize) -> Rect {
        match r.checked_sub(1) {
            None => self.lowest(),
            Some(i) => self.supports.get(usize::from(i)).map_or(Rect::default(), |s| s.bands[(b + 1) & 3]),
        }
    }
}

/// The part of `comp`'s reduced window (on its reduced grid) that lies in this tile.
pub(crate) fn want(tile: &TileComp, comp: usize, window: Rect, reduce: u8) -> Option<Want> {
    let own = reduce.min(tile.levels());
    let extra = u32::from(reduce - own);
    let window = window.intersect(&tile.rect.reduce(u32::from(reduce)));
    if window.is_empty() {
        return None;
    }
    let source = if extra == 0 {
        window
    } else {
        let far = |v: i64| ((v - 1) << extra) + 1;
        Rect::new(window.x0 << extra, window.y0 << extra, far(window.x1), far(window.y1))
    };
    let top = tile.levels() - own;
    let margin = if tile.coding.reversible { Reversible::MARGIN } else { Irreversible::MARGIN };
    let mut supports = Vec::new();
    let mut at = source;
    for r in (1..=top).rev() {
        let s = support(at, tile.resolution(r), margin);
        at = s.bands[0];
        supports.push(s);
    }
    supports.reverse();
    Some(Want { comp, window, extra, source, top, supports })
}

/// The precincts that hold any of a window's bands.
pub(crate) fn precincts(tile: &Tile, wants: &[Want]) -> Result<Vec<Key>> {
    let mut out = Vec::new();
    for w in wants {
        let Some(comp) = tile.comps.get(w.comp) else { continue };
        for r in 0..=w.top {
            let p = comp.precincts(r);
            if p.is_empty() {
                continue;
            }
            let shift = u32::from(r > 0);
            let (px, py) = (p.px.saturating_sub(shift), p.py.saturating_sub(shift));
            let mut all: Option<Rect> = None;
            for b in 0..bands(r) {
                let band = w.band(r, b).intersect(&comp.band(r, b));
                if band.is_empty() {
                    continue;
                }
                let cells = Rect::new(
                    (band.x0 >> px) - i64::from(p.x0),
                    (band.y0 >> py) - i64::from(p.y0),
                    ((band.x1 - 1) >> px) + 1 - i64::from(p.x0),
                    ((band.y1 - 1) >> py) + 1 - i64::from(p.y0),
                );
                all =
                    Some(all.map_or(cells, |a| Rect::new(a.x0.min(cells.x0), a.y0.min(cells.y0), a.x1.max(cells.x1), a.y1.max(cells.y1))));
            }
            let Some(all) = all else { continue };
            let all = all.intersect(&Rect::new(0, 0, p.across.into(), p.down.into()));
            if all.width() as u64 * all.height() as u64 + out.len() as u64 > PRECINCTS {
                return Err(Error::TooLarge("the window takes more than 8 million precincts".into()));
            }
            for y in all.y0..all.y1 {
                for x in all.x0..all.x1 {
                    out.push(Key { comp: w.comp as u16, res: r, x: x as u32, y: y as u32 });
                }
            }
        }
    }
    Ok(out)
}

#[derive(Clone, Copy)]
struct Piece {
    at: u64,
    len: u32,
    passes: u8,
    starts: bool,
    cut: bool,
}

/// One code-block to decode.
struct Job {
    want: u32,
    res: u8,
    band: u8,
    rect: Rect,
    zero_planes: u8,
    pieces: std::ops::Range<u32>,
}

/// A tile's part of the window, ready to decode without its packet headers.
#[derive(Default)]
pub(crate) struct Work {
    pub wants: Vec<Want>,
    jobs: Vec<Job>,
    pieces: Vec<Piece>,
}

impl Work {
    pub fn new(packets: &Packets, wants: Vec<Want>, keys: &[Key], layers: u16) -> Self {
        let mut work = Work { wants, ..Work::default() };
        let mut at = 0;
        for key in keys {
            // The keys come in the order of the wants.
            while work.wants.get(at).is_some_and(|w| w.comp != usize::from(key.comp)) {
                at += 1;
            }
            let Some(want) = work.wants.get(at) else { break };
            let Some(precinct) = packets.precincts.get(key) else { continue };
            for (b, band) in precinct.bands.iter().enumerate() {
                let needed = want.band(key.res, b).intersect(&band.cells.rect);
                if needed.is_empty() {
                    continue;
                }
                let c = &band.cells;
                let columns = (needed.x0 >> c.bx) - c.x0..((needed.x1 - 1) >> c.bx) + 1 - c.x0;
                let rows = (needed.y0 >> c.by) - c.y0..((needed.y1 - 1) >> c.by) + 1 - c.y0;
                for j in rows {
                    for i in columns.clone() {
                        let index = j as usize * c.across as usize + i as usize;
                        let Some(block) = band.blocks.get(index) else { continue };
                        let first = work.pieces.len() as u32;
                        work.pieces.extend(precinct.chunks(block).filter(|p| p.layer < layers && p.passes > 0).map(|p| Piece {
                            at: p.at,
                            len: p.len,
                            passes: p.passes,
                            starts: p.starts,
                            cut: p.cut,
                        }));
                        let last = work.pieces.len() as u32;
                        if last > first {
                            work.jobs.push(Job {
                                want: at as u32,
                                res: key.res,
                                band: b as u8,
                                rect: c.block(i as u32, j as u32),
                                zero_planes: block.zero_planes,
                                pieces: first..last,
                            });
                        }
                    }
                }
            }
        }
        work
    }

    /// The bytes its blocks take.
    pub fn ranges(&self) -> impl Iterator<Item = std::ops::Range<u64>> {
        self.pieces.iter().filter(|p| p.len > 0).map(|p| p.at..p.at + u64::from(p.len))
    }
}

/// How to run the parts of a decode.
#[derive(Clone, Copy)]
pub(crate) struct Run<'a> {
    pub threads: usize,
    pub cancel: Option<&'a AtomicBool>,
}

impl Run<'_> {
    pub fn check(&self) -> Result<()> {
        match self.cancel {
            Some(c) if c.load(Ordering::Relaxed) => Err(Error::Cancelled),
            _ => Ok(()),
        }
    }

    /// Runs `f` on each index below `count`, on several threads when there are several to use,
    /// each with its own `state`. Fails with the error of the lowest index that failed.
    pub fn each<S>(&self, count: usize, state: impl Fn() -> S + Sync, f: impl Fn(&mut S, usize) -> Result<()> + Sync) -> Result<()> {
        let threads = self.threads.min(count);
        if threads <= 1 || cfg!(target_arch = "wasm32") {
            let mut s = state();
            for i in 0..count {
                self.check()?;
                f(&mut s, i)?;
            }
            return Ok(());
        }
        let next = AtomicUsize::new(0);
        let failed: Mutex<Option<(usize, Error)>> = Mutex::new(None);
        let worker = || {
            let mut s = state();
            loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                if i >= count {
                    return;
                }
                if let Err(e) = self.check().and_then(|()| f(&mut s, i)) {
                    // Nothing after this index need start; those before it already have.
                    next.store(count, Ordering::Relaxed);
                    let mut failed = lock(&failed);
                    if failed.as_ref().is_none_or(|(at, _)| i < *at) {
                        *failed = Some((i, e));
                    }
                    return;
                }
            }
        };
        std::thread::scope(|scope| {
            for _ in 1..threads {
                // A thread the system refuses costs speed, not the decode.
                if std::thread::Builder::new().name("jpeg2000".into()).spawn_scoped(scope, worker).is_err() {
                    break;
                }
            }
            worker();
        });
        match failed.into_inner().unwrap_or_else(std::sync::PoisonError::into_inner) {
            Some((_, e)) => Err(e),
            None => Ok(()),
        }
    }
}

/// A poisoned lock's data is still whole: writers only copy samples in.
pub(crate) fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// One thread's working memory.
#[derive(Default)]
struct Scratch {
    data: Vec<u8>,
    segments: Vec<Segment>,
    narrow: Decoder<u32>,
    wide: Decoder<u64>,
}

/// How many code-blocks were damaged, and one of them in words, with what it is chosen by.
type Damaged = (usize, Option<((Reverse<u8>, u32, u8, i64, i64), String)>);

/// Rows of a resolution one thread puts together at a time.
const STRIP: usize = 256;

/// The bands of a component, by resolution then band.
type Bands<T> = Vec<Vec<Mutex<Grid<T>>>>;

enum Coefficients {
    Whole(Bands<i32>),
    Real(Bands<f32>),
}

fn grids<T: Copy + Default>(want: &Want) -> Result<Bands<T>> {
    (0..=want.top).map(|r| (0..bands(r)).map(|b| Ok(Mutex::new(Grid::new(want.band(r, b))?))).collect()).collect()
}

/// One component's reconstructed window.
pub(crate) enum Samples {
    Whole(Grid<i32>),
    Real(Grid<f32>),
}

/// Decodes a tile's window. Returns each want's samples, level-shifted and clamped, on the
/// reduced grid, and what went wrong.
pub(crate) fn tile(
    src: &dyn Source,
    tile: &Tile,
    components: &[Component],
    work: &Work,
    run: Run<'_>,
) -> Result<(Vec<Grid<i32>>, Vec<String>)> {
    let mut total = 0usize;
    for w in &work.wants {
        for r in 0..=w.top {
            for b in 0..bands(r) {
                let band = w.band(r, b);
                total = total.saturating_add(band.width().saturating_mul(band.height()));
            }
        }
    }
    if total > TILE_SAMPLES {
        return Err(Error::TooLarge("one tile's part of the window has more than 2 billion samples".into()));
    }
    let comp = |w: &Want| tile.comps.get(w.comp).ok_or_else(|| Error::Format("a component is missing".into()));
    let mut coefficients = Vec::with_capacity(work.wants.len());
    for w in &work.wants {
        coefficients.push(if comp(w)?.coding.reversible { Coefficients::Whole(grids(w)?) } else { Coefficients::Real(grids(w)?) });
    }
    let damaged = Mutex::new((0, None));
    let cut = AtomicUsize::new(0);
    run.each(work.jobs.len(), Scratch::default, |scratch, i| {
        let Some(job) = work.jobs.get(i) else { return Ok(()) };
        let (Some(w), Some(out)) = (work.wants.get(job.want as usize), coefficients.get(job.want as usize)) else {
            return Ok(());
        };
        let pieces = work.pieces.get(job.pieces.start as usize..job.pieces.end as usize).unwrap_or_default();
        block(src, comp(w)?, components.get(w.comp), job, pieces, scratch, out, &damaged, &cut)
    })?;

    let samples: Vec<Mutex<Option<Samples>>> = work.wants.iter().map(|_| Mutex::new(None)).collect();
    let coefficients: Vec<Mutex<Option<Coefficients>>> = coefficients.into_iter().map(|c| Mutex::new(Some(c))).collect();
    run.each(
        work.wants.len(),
        || (),
        |(), i| {
            let (Some(w), Some(c), Some(out)) = (work.wants.get(i), coefficients.get(i), samples.get(i)) else {
                return Ok(());
            };
            let made = match lock(c).take() {
                Some(Coefficients::Whole(b)) => Samples::Whole(reconstruct::<Reversible>(w, b, &run)?),
                Some(Coefficients::Real(b)) => Samples::Real(reconstruct::<Irreversible>(w, b, &run)?),
                None => return Ok(()),
            };
            *lock(out) = Some(made);
            Ok(())
        },
    )?;
    let mut samples: Vec<Samples> =
        samples.into_iter().filter_map(|s| s.into_inner().unwrap_or_else(std::sync::PoisonError::into_inner)).collect();
    let mut notes = Vec::new();
    if tile.transform
        && let Err(why) = unmix(&work.wants, &mut samples)
    {
        notes.push(why);
    }
    let mut out = Vec::with_capacity(samples.len());
    for (s, w) in samples.into_iter().zip(&work.wants) {
        let Some(c) = components.get(w.comp) else { continue };
        out.push(finish(s, w, c)?);
    }
    let cut = cut.into_inner();
    if let (damaged, Some((_, first))) = damaged.into_inner().unwrap_or_else(std::sync::PoisonError::into_inner) {
        notes.push(format!("{damaged} code-blocks are damaged and were decoded as far as possible (such as {first})"));
    }
    if cut > 0 {
        notes.push(format!("{cut} code-blocks are cut off and were decoded as far as possible"));
    }
    Ok((out, notes))
}

fn block(
    src: &dyn Source,
    comp: &TileComp,
    component: Option<&Component>,
    job: &Job,
    pieces: &[Piece],
    scratch: &mut Scratch,
    out: &Coefficients,
    damaged: &Mutex<Damaged>,
    cut: &AtomicUsize,
) -> Result<()> {
    let Scratch { data, segments, narrow, wide } = scratch;
    data.clear();
    segments.clear();
    let mut ends_early = false;
    for p in pieces {
        let start = data.len();
        if p.len > 0 {
            match src.read(p.at, p.len as usize) {
                Ok(bytes) => data.extend_from_slice(&bytes),
                Err(Error::Truncated { .. }) => ends_early = true,
                Err(e) => return Err(e),
            }
        }
        ends_early |= p.cut;
        match segments.last_mut() {
            Some(s) if !p.starts => {
                s.end = data.len();
                s.passes = s.passes.saturating_add(p.passes);
            }
            _ => segments.push(Segment { start, end: data.len(), passes: p.passes }),
        }
        if ends_early {
            break;
        }
    }
    if ends_early {
        cut.fetch_add(1, Ordering::Relaxed);
    }
    let size = (job.rect.width(), job.rect.height());
    let whole_planes = comp.planes(job.res, usize::from(job.band));
    let planes = (whole_planes + u32::from(comp.roi)).saturating_sub(u32::from(job.zero_planes));
    let orient = match (job.res, job.band) {
        (0, _) | (_, 1) => Orient::Low,
        (_, 0) => Orient::HorizontalHigh,
        _ => Orient::Both,
    };
    let style = comp.coding.style;
    let real = match out {
        Coefficients::Whole(_) => None,
        Coefficients::Real(_) => {
            let (e, m) = comp.quant.step(comp.levels(), job.res, usize::from(job.band));
            let gain = match (job.res, job.band) {
                (0, _) => 0,
                (_, 2) => 2,
                _ => 1,
            };
            let range = component.map_or(8, |c| i32::from(c.precision)) + gain;
            Some((1.0 + f32::from(m) / 2048.0) * ((range - e) as f32).exp2() * 0.5)
        }
    };
    let at = (usize::from(job.res), usize::from(job.band));
    let whole = if planes <= u32::PLANES {
        let whole = narrow.decode(size, orient, style, planes, data, segments, ends_early);
        store(narrow, job.rect, out, at, comp.roi, real);
        whole
    } else {
        let whole = wide.decode(size, orient, style, planes, data, segments, ends_early);
        store(wide, job.rect, out, at, comp.roi, real);
        whole
    };
    // More than 64 bits a sample can't be the block's own.
    let too_long = data.len() > size.0 * size.1 * 8 + 256;
    if !whole || too_long {
        let passes: u32 = segments.iter().map(|s| u32::from(s.passes)).sum();
        let mut damaged = lock(damaged);
        damaged.0 += 1;
        // The first at the highest resolution, whichever thread had it.
        let key = (Reverse(job.res), job.want, job.band, job.rect.y0, job.rect.x0);
        let what = format!(
            "component {}, resolution {}, band {}, at {}, {}: {passes} passes for {planes} bit-planes, {} bytes for {} x {} samples",
            job.want,
            job.res,
            job.band,
            job.rect.x0,
            job.rect.y0,
            data.len(),
            size.0,
            size.1
        );
        if damaged.1.as_ref().is_none_or(|(first, _)| key < *first) {
            damaged.1 = Some((key, what));
        }
    }
    Ok(())
}

/// Puts a block's samples in its band.
fn store<W: Word>(decoder: &Decoder<W>, rect: Rect, out: &Coefficients, (r, b): (usize, usize), roi: u8, step: Option<f32>) {
    match out {
        Coefficients::Whole(bands) => {
            let Some(grid) = bands.get(r).and_then(|r| r.get(b)) else { return };
            if roi == 0 {
                put(decoder, rect, grid, W::whole);
            } else {
                put(decoder, rect, grid, |w| {
                    let (v, negative) = unshift(w, roi);
                    let v = (v >> 1).min(i32::MAX as u64) as i32;
                    if negative { -v } else { v }
                });
            }
        }
        Coefficients::Real(bands) => {
            let Some(grid) = bands.get(r).and_then(|r| r.get(b)) else { return };
            let step = step.unwrap_or(1.0);
            if roi == 0 {
                put(decoder, rect, grid, |w| w.real() * step);
            } else {
                put(decoder, rect, grid, |w| {
                    let (v, negative) = unshift(w, roi);
                    let v = v as f32 * step;
                    if negative { -v } else { v }
                });
            }
        }
    }
}

/// Scales a region of interest's samples back (H.1): what is at least 2^shift is inside it.
fn unshift<W: Word>(w: W, shift: u8) -> (u64, bool) {
    let (v, negative) = w.split();
    let inside = shift < 63 && v >> 1 >> shift != 0;
    (if inside { v >> shift } else { v }, negative)
}

fn put<W: Word, T: Copy + Default>(decoder: &Decoder<W>, rect: Rect, grid: &Mutex<Grid<T>>, f: impl Fn(W) -> T) {
    let mut grid = lock(grid);
    let inside = rect.intersect(&grid.rect);
    if inside.is_empty() {
        return;
    }
    let from = (inside.x0 - rect.x0) as usize;
    let mut y = rect.y0;
    for stripe in decoder.stripes() {
        for j in 0..4 {
            if y >= inside.y0 && y < inside.y1 {
                let row = grid.row_mut(y, inside.x0, inside.x1);
                for (out, column) in row.iter_mut().zip(stripe.get(from..).unwrap_or_default()) {
                    *out = f(column[j]);
                }
            }
            y += 1;
        }
    }
}

fn reconstruct<K: Kernel>(want: &Want, bands: Bands<K::Sample>, run: &Run<'_>) -> Result<Grid<K::Sample>> {
    let mut bands = bands.into_iter();
    let take = |g: Option<Mutex<Grid<K::Sample>>>| {
        g.map(|g| g.into_inner().unwrap_or_else(std::sync::PoisonError::into_inner)).unwrap_or_default()
    };
    let mut low = take(bands.next().and_then(|r| r.into_iter().next()));
    for (support, high) in want.supports.iter().zip(bands) {
        run.check()?;
        let mut high = high.into_iter();
        let (hl, lh, hh) = (take(high.next()), take(high.next()), take(high.next()));
        low = in_strips::<K>(support, [&low, &hl, &lh, &hh], run)?;
    }
    Ok(low)
}

/// [`synthesize`], a large resolution cut into strips for the threads. Each strip is a window of
/// the resolution, so it comes out the same.
fn in_strips<K: Kernel>(whole: &Support, bands: [&Grid<K::Sample>; 4], run: &Run<'_>) -> Result<Grid<K::Sample>> {
    let rect = whole.wide;
    let (width, height) = (rect.width(), rect.height());
    if run.threads < 2 || width == 0 || height < 2 * STRIP || width.saturating_mul(height) < STRIP * STRIP * 4 {
        return synthesize::<K>(whole, bands);
    }
    let mut out = Grid::<K::Sample>::new(rect)?;
    let strips: Vec<Mutex<&mut [K::Sample]>> = out.data.chunks_mut(width * STRIP).map(Mutex::new).collect();
    run.each(
        strips.len(),
        || (),
        |(), i| {
            let Some(strip) = strips.get(i) else { return Ok(()) };
            let mut strip = lock(strip);
            let y0 = rect.y0 + (i * STRIP) as i64;
            let inside = Rect::new(rect.x0, y0, rect.x1, (y0 + STRIP as i64).min(rect.y1));
            let part = synthesize::<K>(&support(inside, rect, K::MARGIN), bands)?;
            for (row, y) in strip.chunks_exact_mut(width).zip(inside.y0..) {
                let from = part.row(y, rect.x0, rect.x1);
                if from.len() == row.len() {
                    row.copy_from_slice(from);
                }
            }
            Ok(())
        },
    )?;
    drop(strips);
    Ok(out)
}

/// Undoes the multiple component transform (Annex G) of the first three components.
fn unmix(wants: &[Want], samples: &mut [Samples]) -> std::result::Result<(), String> {
    let (Some([a, b, c]), Some([wa, wb, wc])) = (samples.get_mut(..3), wants.get(..3)) else {
        return Ok(());
    };
    if (wa.comp, wb.comp, wc.comp) != (0, 1, 2) {
        return Ok(());
    }
    let why = || "its first three components differ in size or wavelet, so their colour transform was not undone".to_string();
    if wa.source != wb.source || wa.source != wc.source {
        return Err(why());
    }
    match (a, b, c) {
        (Samples::Whole(a), Samples::Whole(b), Samples::Whole(c)) if a.rect == b.rect && a.rect == c.rect => {
            for ((a, b), c) in a.data.iter_mut().zip(&mut b.data).zip(&mut c.data) {
                let (y, u, v) = (*a, *b, *c);
                let g = y.wrapping_sub(u.wrapping_add(v) >> 2);
                *a = v.wrapping_add(g);
                *b = g;
                *c = u.wrapping_add(g);
            }
            Ok(())
        }
        (Samples::Real(a), Samples::Real(b), Samples::Real(c)) if a.rect == b.rect && a.rect == c.rect => {
            for ((a, b), c) in a.data.iter_mut().zip(&mut b.data).zip(&mut c.data) {
                let (y, u, v) = (*a, *b, *c);
                *a = y + 1.402 * v;
                *b = y - 0.344_13 * u - 0.714_14 * v;
                *c = y + 1.772 * u;
            }
            Ok(())
        }
        _ => Err(why()),
    }
}

/// Level shift, clamp and crop.
fn finish(samples: Samples, want: &Want, c: &Component) -> Result<Grid<i32>> {
    let bits = u32::from(c.precision.clamp(1, 32));
    let (low, high) = if c.signed { (-(1i64 << (bits - 1)), (1i64 << (bits - 1)) - 1) } else { (0, (1i64 << bits) - 1) };
    let shift = if c.signed { 0 } else { 1i64 << (bits - 1) };
    // The range before the shift fits 32 bits whatever the precision.
    let (low, high, shift) = ((low - shift) as i32, (high - shift) as i32, shift as i32);
    let mut out = Grid::<i32>::new(want.window)?;
    let width = want.window.width();
    let s = &want.source;
    let step = 1usize << want.extra.min(31);
    for (i, row) in out.data.chunks_exact_mut(width.max(1)).enumerate() {
        let y = s.y0 + ((i as i64) << want.extra);
        match &samples {
            Samples::Whole(g) => {
                let from = g.row(y, s.x0, s.x1);
                let f = |v: i32| v.max(low).min(high) + shift;
                if step == 1 {
                    for (o, &v) in row.iter_mut().zip(from) {
                        *o = f(v);
                    }
                } else {
                    for (o, &v) in row.iter_mut().zip(from.iter().step_by(step)) {
                        *o = f(v);
                    }
                }
            }
            Samples::Real(g) => {
                let from = g.row(y, s.x0, s.x1).iter().step_by(step);
                if bits <= 20 {
                    // Adding 1.5 * 2^23 leaves the nearest integer, ties to even, in the low bits.
                    const MAGIC: f32 = 12_582_912.0;
                    let (low, high) = (low as f32, high as f32);
                    let f = |v: f32| {
                        let v = if v > low { v } else { low };
                        let v = if v < high { v } else { high };
                        ((v + MAGIC).to_bits() as i32).wrapping_sub(MAGIC.to_bits() as i32) + shift
                    };
                    if step == 1 {
                        for (o, &v) in row.iter_mut().zip(g.row(y, s.x0, s.x1)) {
                            *o = f(v);
                        }
                    } else {
                        for (o, &v) in row.iter_mut().zip(from) {
                            *o = f(v);
                        }
                    }
                } else {
                    for (o, &v) in row.iter_mut().zip(from) {
                        *o = (v.round_ties_even() as i32).max(low).min(high) + shift;
                    }
                }
            }
        }
    }
    Ok(out)
}

/// The components to decode for the ones asked for: with a colour transform, any of the first
/// three takes all three.
pub(crate) fn decoded_components(tile: &Tile, asked: &[usize]) -> Vec<usize> {
    let mut all: Vec<usize> = asked.iter().copied().collect::<HashSet<_>>().into_iter().collect();
    if tile.transform && tile.comps.len() >= 3 && all.iter().any(|&c| c < 3) {
        all.extend([0, 1, 2]);
    }
    all.sort_unstable();
    all.dedup();
    all
}
