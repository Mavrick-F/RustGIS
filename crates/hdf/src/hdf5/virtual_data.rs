//! Virtual datasets, whose elements are those of other datasets, and values kept in other files.

use std::borrow::Cow;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use super::bytes::{checked, text};
use super::chunks::MAX_CHUNKS;
use super::dataset::{Axis, Dataset, ExternalFile, Window, advance};
use super::file::{self, File, Shared};
use super::heap::GlobalHeap;
use super::region::{Along, Picked, Region, Steps};
use super::values::{converter, points_at_heap};
use crate::{Control, Error, Result, Source, format_error, zeroed};

/// Virtual datasets may be made of virtual datasets, this deep.
const MAX_DEPTH: u8 = 8;

/// The most sources one call looks up, those of nested virtual datasets included.
const MAX_SOURCES: u32 = 1 << 18;

/// The files next to the one being read, for links, virtual datasets and values that lead there.
pub trait Files: Sync {
    /// The file with a name as the first file gives it, or none when there is no such file.
    fn open(&self, name: &str) -> Result<Option<&dyn Source>>;
}

/// Where a read's bytes come from.
#[derive(Clone, Copy)]
pub(crate) struct Place<'a> {
    pub src: &'a dyn Source,
    pub files: Option<&'a dyn Files>,
    pub depth: u8,
    /// The sources looked up so far, by the whole call.
    looked_up: &'a AtomicU32,
}

impl<'a> Place<'a> {
    /// `looked_up` starts at zero.
    pub fn new(src: &'a dyn Source, files: Option<&'a dyn Files>, looked_up: &'a AtomicU32) -> Self {
        Self { src, files, depth: 0, looked_up }
    }

    /// Counts the elements a selection lists one by one, 64 of them as one source.
    fn list(&self, region: &Region) -> Result<()> {
        let work = u32::try_from(region.listed() / 64).unwrap_or(u32::MAX).min(MAX_SOURCES + 1);
        if self.looked_up.fetch_add(work, Ordering::Relaxed).saturating_add(work) > MAX_SOURCES {
            return Err(Error::TooLarge("a virtual dataset of too many scattered elements: read a smaller part".into()));
        }
        Ok(())
    }
}

/// One of the pieces a virtual dataset is made of.
#[derive(Debug, Clone, PartialEq)]
pub struct Mapping {
    /// The other file's name, none for a dataset of this one.
    pub file: Option<String>,
    /// The dataset's path. In a mapping without end, `%b` stands for the number of the block.
    pub dataset: String,
    pub source: Region,
    pub target: Region,
}

impl Mapping {
    /// Reads the list of pieces from the global heap.
    pub(crate) fn read_all(shared: &Shared, src: &dyn Source, address: u64, index: u32) -> Result<Vec<Self>> {
        let mut heap = GlobalHeap::default();
        heap.load(shared, src, &[address])?;
        let block = heap.get(address, index)?;
        let mut c = shared.cursor(checked(block, "a virtual dataset's list")?);
        let version = c.u8()?;
        if version > 1 {
            return Err(Error::Unsupported(format!("a virtual dataset's list of version {version}")));
        }
        let count = c.length()?;
        if count > c.remaining() as u64 {
            return format_error("a virtual dataset's list is longer than its bytes");
        }
        let mut all: Vec<Self> = Vec::new();
        for _ in 0..count {
            // From version 1, the flags say which names are those of an earlier piece.
            let flags = if version == 0 { 0 } else { c.u8()? };
            let earlier = |all: &[Self], n: u64| -> Result<Self> {
                let found = usize::try_from(n).ok().and_then(|n| all.get(n)).cloned();
                found.ok_or_else(|| Error::Format("a virtual dataset's list refers past its end".into()))
            };
            let file = if flags & 4 != 0 {
                None
            } else if flags & 1 != 0 {
                earlier(&all, c.length()?)?.file
            } else {
                Some(text(c.text()?)).filter(|name| name != ".")
            };
            let dataset = if flags & 2 != 0 { earlier(&all, c.length()?)?.dataset } else { text(c.text()?) };
            let source = Region::parse(&mut c)?;
            let target = Region::parse(&mut c)?;
            all.push(Self { file, dataset, source, target });
        }
        Ok(all)
    }

    /// The dimension of the virtual dataset a mapping goes along without end.
    fn endless(&self) -> Option<(usize, Along)> {
        endless(&self.target)
    }

    /// The mapping of block `n` of one whose source is a dataset for each block.
    fn block(&self, n: u64) -> Option<Self> {
        let Region::Regular(along) = &self.target else { return None };
        let mut along = along.clone();
        let one = along.iter_mut().find(|a| a.is_endless())?;
        one.start = one.start.checked_add(n.checked_mul(one.stride)?)?;
        one.count = Some(1);
        Some(Self {
            file: self.file.as_deref().map(|name| numbered(name, n)),
            dataset: numbered(&self.dataset, n),
            source: self.source.clone(),
            target: Region::Regular(along),
        })
    }
}

fn endless(region: &Region) -> Option<(usize, Along)> {
    let Region::Regular(along) = region else { return None };
    along.iter().copied().enumerate().find(|(_, a)| a.is_endless())
}

/// A name with `%b` replaced by a number, and `%%` by a percent sign.
fn numbered(name: &str, n: u64) -> String {
    let mut out = String::new();
    let mut rest = name;
    while let Some((before, after)) = rest.split_once('%') {
        out.push_str(before);
        rest = if let Some(after) = after.strip_prefix('b') {
            out.push_str(&n.to_string());
            after
        } else {
            out.push('%');
            after.strip_prefix('%').unwrap_or(after)
        };
    }
    out + rest
}

/// What a mapping's source is.
enum Found<'a> {
    Dataset(Box<Dataset>, Place<'a>),
    /// There is no such file or dataset: its elements are the fill value.
    Nothing,
}

fn find<'a>(shared: &Arc<Shared>, place: Place<'a>, mapping: &Mapping) -> Result<Found<'a>> {
    if place.depth >= MAX_DEPTH {
        return format_error("virtual datasets are made of each other");
    }
    if place.looked_up.fetch_add(1, Ordering::Relaxed) >= MAX_SOURCES {
        return Err(Error::TooLarge("a virtual dataset of too many parts: read a smaller part".into()));
    }
    let mut place = Place { depth: place.depth + 1, ..place };
    let other;
    let shared = match &mapping.file {
        None => shared,
        Some(name) => {
            let Some(files) = place.files else {
                return Err(Error::Unsupported(format!("the values are in another file, \"{name}\"")));
            };
            let Some(src) = files.open(name)? else { return Ok(Found::Nothing) };
            place.src = src;
            other = File::open(src)?.shared;
            &other
        }
    };
    match file::find(shared, place.src, &mapping.dataset)? {
        Some(object) => {
            let dataset = object.dataset_in(place)?;
            if mapping.file.is_some() && points_at_heap(dataset.datatype()) {
                let why = "a virtual dataset of text or lists of any length kept in another file";
                return Err(Error::Unsupported(why.into()));
            }
            Ok(Found::Dataset(Box::new(dataset), place))
        }
        None => Ok(Found::Nothing),
    }
}

/// The shape of a virtual dataset, which follows its sources along dimensions without end.
pub(crate) fn extent(shared: &Arc<Shared>, place: Place<'_>, mappings: &[Mapping], shape: &mut [u64], max: &[Option<u64>]) -> Result<()> {
    let mut grown: Vec<Option<u64>> = vec![None; shape.len()];
    for mapping in mappings {
        let Some((d, along)) = mapping.endless() else {
            // The others take the size to at least where they end.
            if let Region::Regular(along) = &mapping.target {
                for (slot, along) in grown.iter_mut().zip(along) {
                    let len = along.count.zip(along.block).and_then(|(count, block)| count.checked_mul(block));
                    *slot = (*slot).max(len.map(|len| along.extent_of(len)));
                }
            }
            continue;
        };
        let size = if let Some((from, source)) = endless(&mapping.source) {
            match find(shared, place, mapping)? {
                Found::Dataset(dataset, _) => {
                    let size = dataset.shape().get(from).copied().unwrap_or(0);
                    along.extent_of(source.clip(size)?.total)
                }
                Found::Nothing => 0,
            }
        } else {
            let mut blocks = 0;
            while let Some(one) = mapping.block(blocks)
                && matches!(find(shared, place, &one)?, Found::Dataset(..))
            {
                blocks += 1;
                if blocks > MAX_CHUNKS || one.dataset == mapping.dataset && one.file == mapping.file {
                    return format_error("a virtual dataset has no end");
                }
            }
            along.extent_of(blocks.saturating_mul(along.block.unwrap_or(0)))
        };
        if let Some(slot) = grown.get_mut(d) {
            *slot = (*slot).max(Some(size));
        }
    }
    if mappings.iter().any(|m| m.endless().is_some()) {
        for ((size, grown), max) in shape.iter_mut().zip(grown).zip(max) {
            if max.is_none()
                && let Some(grown) = grown
            {
                *size = grown;
            }
        }
    }
    Ok(())
}

/// Elements that adjoin both in a window and in its source.
struct Piece {
    /// Elements from the window's first.
    to: u64,
    from: Vec<u64>,
    len: u64,
}

/// Calls `visit` with the pieces of `window` that `target` maps from `source`.
fn pieces(window: &Window, target: &Picked, source: &Picked, visit: &mut dyn FnMut(Piece)) -> Result<()> {
    let axes = &window.axes;
    // Where a place is in the window's own order.
    let to = |place: &[u64]| place.iter().zip(axes).fold(0, |n, (at, axis)| n * axis.count + (at - axis.start));
    let mut follow = |mut to: u64, mut n: u64, mut len: u64| {
        while len > 0
            && let Some((from, run)) = source.place(n)
        {
            let run = run.min(len);
            visit(Piece { to, from, len: run });
            (to, n, len) = (to + run, n + run, len - run);
        }
    };
    match target {
        Picked::List { rank, places } => {
            for (n, place) in places.chunks_exact((*rank).max(1)).enumerate() {
                if place.iter().zip(axes).all(|(&at, a)| at >= a.start && at - a.start < a.count) {
                    follow(to(place), n as u64, 1);
                }
            }
        }
        Picked::Grid(steps) => {
            let spans: Vec<(Steps, u64, u64)> =
                steps.iter().zip(axes).map(|(s, a)| (*s, s.before(a.start), s.before(a.start + a.count))).collect();
            let Some(((last, first, end), outer)) = spans.split_last() else { return Ok(()) };
            let total = outer.iter().try_fold(1_u64, |n, s| n.checked_mul(s.2 - s.1));
            let total = total.ok_or_else(|| Error::TooLarge("a virtual dataset of too many pieces".into()))?;
            if first == end {
                return Ok(());
            }
            let mut turn = vec![0; outer.len()];
            for _ in 0..total {
                let mut place = Vec::with_capacity(steps.len());
                let mut number = 0;
                for (n, (steps, first, _)) in turn.iter().zip(outer) {
                    place.push(steps.at(first + n));
                    number = number * steps.total + first + n;
                }
                let mut n = *first;
                while n < *end {
                    let run = last.run(n).min(end - n);
                    place.push(last.at(n));
                    follow(to(&place), number * last.total + n, run);
                    place.pop();
                    n += run;
                }
                advance(&mut turn, |d| outer.get(d).map_or(1, |s| s.2 - s.1));
            }
        }
    }
    Ok(())
}

/// A part of a virtual dataset's window, with the part of its source it needs.
pub(crate) struct Part<'a> {
    pub dataset: Box<Dataset>,
    pub place: Place<'a>,
    /// The source's elements to read.
    pub window: Window,
    target: Picked,
    source: Picked,
}

/// The parts of a window, in the order they are laid over each other.
pub(crate) fn parts<'a>(
    shared: &Arc<Shared>,
    place: Place<'a>,
    mappings: &[Mapping],
    shape: &[u64],
    window: &Window,
    notes: &mut Vec<String>,
) -> Result<Vec<Part<'a>>> {
    if window.axes.iter().try_fold(1_u64, |n, a| n.checked_mul(a.count)).is_none() {
        return Err(Error::TooLarge("the selection has more elements than 64 bits count: read a smaller part".into()));
    }
    let mut parts = Vec::new();
    // How many sources aren't there, and the first of them.
    let mut missing: Option<(usize, String)> = None;
    let mut add = |mapping: &Mapping| -> Result<()> {
        place.list(&mapping.target)?;
        let target = mapping.target.resolve(shape)?;
        // Whether the window has any of it, before looking for the source.
        let mut any = false;
        let whole = Picked::Grid(vec![Steps { start: 0, stride: u64::MAX, block: u64::MAX, total: u64::MAX }]);
        pieces(window, &target, &whole, &mut |_| any = true)?;
        if !any {
            return Ok(());
        }
        let (dataset, place) = match find(shared, place, mapping)? {
            Found::Dataset(dataset, place) => (dataset, place),
            Found::Nothing => {
                let file = mapping.file.as_ref().map_or_else(String::new, |f| format!(" in \"{f}\""));
                missing.get_or_insert_with(|| (0, format!("\"{}\"{file}", mapping.dataset))).0 += 1;
                return Ok(());
            }
        };
        let mut sizes = dataset.shape().to_vec();
        if sizes.is_empty() {
            sizes.push(1);
        }
        place.list(&mapping.source)?;
        let source = mapping.source.resolve(&sizes)?;
        let mut bounds: Option<Vec<(u64, u64)>> = None;
        pieces(window, &target, &source, &mut |piece| {
            let ends = piece.from.iter().enumerate();
            let last = piece.from.len() - 1;
            let ends = ends.map(|(d, &at)| (at, if d == last { at + piece.len } else { at + 1 }));
            bounds = Some(match bounds.take() {
                None => ends.collect(),
                Some(old) => old.iter().zip(ends).map(|(a, b)| (a.0.min(b.0), a.1.max(b.1))).collect(),
            });
        })?;
        let Some(bounds) = bounds else { return Ok(()) };
        if bounds.len() != sizes.len() {
            return format_error("a virtual dataset's source has another number of dimensions");
        }
        // A source that has shrunk has nothing past its end.
        let axes =
            bounds.iter().zip(&sizes).map(|(&(start, end), &size)| Axis { start, count: end.min(size).saturating_sub(start), step: 1 });
        let source_window = Window { axes: axes.collect() };
        if !source_window.is_empty() {
            parts.push(Part { dataset, place, window: source_window, target, source });
        }
        Ok(())
    };
    for mapping in mappings {
        match mapping.endless() {
            Some((d, along)) if endless(&mapping.source).is_none() => {
                let Some(axis) = window.axes.get(d) else { return format_error("a virtual dataset's list doesn't fit it") };
                let stride = along.stride.max(1);
                let first = (axis.start.saturating_sub(along.start) / stride).saturating_sub(1);
                let last = (axis.start + axis.count).saturating_sub(along.start).div_ceil(stride);
                if last - first > MAX_CHUNKS {
                    return Err(Error::TooLarge("the selection touches too many datasets: read a smaller part".into()));
                }
                for n in first..last {
                    if let Some(one) = mapping.block(n) {
                        add(&one)?;
                    }
                }
            }
            _ => add(mapping)?,
        }
    }
    match missing {
        None => {}
        Some((1, first)) => notes.push(format!("{first} isn't there: its values read as the fill value")),
        Some((count, first)) => {
            notes.push(format!("{first} and {} more sources aren't there: their values read as the fill value", count - 1));
        }
    }
    Ok(parts)
}

impl Part<'_> {
    /// Reads the part and puts it in its place in the window's elements.
    pub fn read(&self, window: &Window, into: &Dataset, control: &Control<'_>, out: &mut [u8], notes: &mut Vec<String>) -> Result<()> {
        let bytes = self.dataset.read_bytes(self.place, &self.window, control, notes)?;
        let (from, to) = (self.dataset.datatype(), into.datatype());
        let size = to.size;
        let bytes: Cow<'_, [u8]> = if from.class == to.class && from.size == size {
            Cow::Owned(bytes)
        } else {
            let convert = converter(from, to)?;
            let mut converted = zeroed((bytes.len() / from.size).saturating_mul(size))?;
            for (from, to) in bytes.chunks_exact(from.size).zip(converted.chunks_exact_mut(size)) {
                convert(from, to);
            }
            Cow::Owned(converted)
        };
        let axes = &self.window.axes;
        pieces(window, &self.target, &self.source, &mut |piece| {
            let mut from = 0;
            for (&at, axis) in piece.from.iter().zip(axes) {
                if at < axis.start || at - axis.start >= axis.count {
                    return;
                }
                from = from * axis.count + (at - axis.start);
            }
            let left = axes.last().zip(piece.from.last()).map_or(0, |(a, at)| a.start + a.count - at);
            let len = piece.len.min(left) as usize * size;
            let (from, to) = (from as usize * size, piece.to as usize * size);
            if let (Some(part), Some(place)) = (bytes.get(from..from + len), out.get_mut(to..to + len)) {
                place.copy_from_slice(part);
            }
        })
    }
}

/// Reads bytes `at` on of a dataset kept in other files, one after the other. What is past a
/// file's end is zeros.
pub(crate) fn read_external(place: Place<'_>, files: &[ExternalFile], at: u64, out: &mut [u8]) -> Result<()> {
    let names = || files.iter().map(|f| f.name.as_str()).collect::<Vec<&str>>().join(", ");
    let Some(others) = place.files else {
        return Err(Error::Unsupported(format!("the dataset's values are in other files: {}", names())));
    };
    let (mut at, mut out) = (at, out);
    for file in files {
        let size = file.size.unwrap_or(u64::MAX);
        if at >= size {
            at -= size;
            continue;
        }
        let len = usize::try_from(size - at).unwrap_or(usize::MAX).min(out.len());
        let (part, rest) = std::mem::take(&mut out).split_at_mut(len);
        out = rest;
        let Some(src) = others.open(&file.name)? else {
            return Err(Error::Unsupported(format!("the dataset's values are in \"{}\", which isn't there", file.name)));
        };
        let start = file.offset.saturating_add(at);
        let held = src.len().map_or(len, |end| usize::try_from(end.saturating_sub(start)).unwrap_or(len).min(len));
        if let Some(part) = part.get_mut(..held) {
            part.copy_from_slice(&src.read(start, held)?);
        }
        at = 0;
        if out.is_empty() {
            return Ok(());
        }
    }
    format_error(format!("the files with the dataset's values are too small: {}", names()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Many parts, each a list of millions of elements, took a fuzzer's small file 17 seconds.
    #[test]
    fn the_parts_together_list_only_so_much() {
        let (count, src) = (AtomicU32::new(0), Vec::new());
        let place = Place::new(&src, None, &count);
        let region = Region::Blocks(vec![(vec![0, 0], vec![1999, 1999])]);
        assert_eq!((0..100).take_while(|_| place.list(&region).is_ok()).count(), 4);
        let count = AtomicU32::new(0);
        let place = Place { looked_up: &count, ..place };
        assert!((0..10_000).all(|_| place.list(&Region::Blocks(vec![(vec![5, 0], vec![5, 60])])).is_ok()));
        assert!(place.list(&Region::Blocks(vec![(vec![0], vec![u64::MAX])])).is_err());
    }
}
