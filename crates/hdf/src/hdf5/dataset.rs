//! Datasets: what storage a window of one needs, and reading it.

use std::borrow::Cow;
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::AtomicU32;

use super::bytes::Cursor;
use super::chunks::{Found, Grid, Index, Request, Span};
use super::datatype::Datatype;
use super::file::Shared;
use super::header::{self, Header};
use super::heap::LocalHeap;
use super::space::Dataspace;
use super::values::Values;
use super::virtual_data::{self, Files, Mapping, Place};
use crate::filters::{self, Filter};
use crate::{Control, Error, Result, Source, format_error, zeroed};

/// The most byte ranges a plan names for storage without chunks. Past it, the ranges take in the
/// gaps between them.
const MAX_RUNS: u64 = 1 << 16;

/// A window of a dataset: `count` elements along each dimension from `start`, `step` apart.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Selection {
    pub start: Vec<u64>,
    pub count: Vec<u64>,
    /// Empty for every element.
    pub step: Vec<u64>,
}

impl Selection {
    pub fn new(start: Vec<u64>, count: Vec<u64>) -> Self {
        Self { start, count, step: Vec::new() }
    }

    pub fn all(shape: &[u64]) -> Self {
        Self::new(vec![0; shape.len()], shape.to_vec())
    }
}

/// How a dataset's bytes are stored.
#[derive(Debug, Clone, PartialEq)]
pub enum Layout {
    /// In the dataset's own header.
    Compact,
    /// In one piece; the address is none before anything is written.
    Contiguous { address: Option<u64>, size: u64 },
    /// In chunks of this shape.
    Chunked(Vec<u64>),
    /// In other files.
    External(Vec<ExternalFile>),
    /// Mapped from other datasets.
    Virtual(Vec<Mapping>),
}

/// A part of a dataset that is kept outside the file.
#[derive(Debug, Clone, PartialEq)]
pub struct ExternalFile {
    pub name: String,
    pub offset: u64,
    /// None when the rest of the dataset goes here.
    pub size: Option<u64>,
}

/// What elements nobody wrote read as.
#[derive(Debug, Clone, PartialEq)]
pub struct Fill {
    /// The bytes of one element. None when the writer set none, which reads as zeros.
    pub value: Option<Vec<u8>>,
    /// Whether the writer marked the fill value as undefined.
    pub undefined: bool,
    pub time: FillTime,
}

/// When storage is filled before the data is written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FillTime {
    OnAllocation,
    Never,
    IfSet,
}

/// Bytes a selection needs from the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chunk {
    /// Where the bytes are in the source.
    pub range: Range<u64>,
    /// The filters that weren't applied to this chunk: bit `n` for the `n`th.
    pub filter_mask: u32,
    /// The first element, along each dimension.
    pub origin: Vec<u64>,
    /// Whether the bytes are a whole chunk, for [`Dataset::decode_chunk`]. If not, they are
    /// elements from `origin` on, as they are in memory.
    pub chunked: bool,
}

#[derive(Debug, Clone)]
enum Storage {
    Compact(Arc<[u8]>),
    Contiguous { address: Option<u64>, size: u64 },
    Chunked { index: Index, whole_edges: bool },
    External(Vec<ExternalFile>),
    Virtual(Arc<[Mapping]>),
}

/// A dataset's description. It holds no data, and can be kept and used from several threads.
#[derive(Debug, Clone)]
pub struct Dataset {
    shared: Arc<Shared>,
    space: Dataspace,
    datatype: Arc<Datatype>,
    storage: Storage,
    /// The shape of a chunk, or of the whole dataset.
    chunk: Vec<u64>,
    filters: Vec<Filter>,
    fill: Fill,
    notes: Vec<String>,
}

impl Dataset {
    pub(crate) fn read_header(shared: &Arc<Shared>, place: Place<'_>, header: &Header) -> Result<Self> {
        let src = place.src;
        let need = |kind, what: &str| header.find(shared, src, kind)?.ok_or_else(|| Error::Format(format!("a dataset has no {what}")));
        let datatype = need(header::DATATYPE, "datatype")?;
        let mut parsed = Datatype::parse(&mut shared.cursor(&datatype.data))?;
        parsed.committed = datatype.committed;
        let mut space = Dataspace::parse(shared, &need(header::DATASPACE, "shape")?.data)?;
        let filters = match header.find(shared, src, header::FILTERS)? {
            Some(message) => parse_filters(&mut shared.cursor(&message.data))?,
            None => Vec::new(),
        };
        let fill = Fill::read(shared, src, header, parsed.size)?;
        let layout = need(header::LAYOUT, "layout")?;
        let (mut storage, chunk) = parse_layout(shared, src, &layout.data, &space, parsed.size)?;
        if let Some(message) = header.find(shared, src, header::EXTERNAL_FILES)? {
            storage = Storage::External(external_files(shared, src, &message.data)?);
        }
        let mut notes = Vec::new();
        let mut chunk = chunk;
        if let (Storage::Virtual(mappings), Dataspace::Simple { shape, max }) = (&storage, &mut space) {
            match virtual_data::extent(shared, place, mappings, shape, max) {
                Err(Error::Unsupported(why)) => {
                    notes.push(format!("the dataset's size is the one it had when it was made: {why}"));
                }
                result => result?,
            }
            chunk.clone_from(shape);
        }
        let datatype = Arc::new(parsed);
        Ok(Self { shared: shared.clone(), space, datatype, storage, chunk, filters, fill, notes })
    }

    /// The size along each dimension; empty for one element.
    pub fn shape(&self) -> &[u64] {
        self.space.shape()
    }

    pub fn max_shape(&self) -> &[Option<u64>] {
        self.space.max_shape()
    }

    pub fn dataspace(&self) -> &Dataspace {
        &self.space
    }

    pub fn datatype(&self) -> &Datatype {
        &self.datatype
    }

    pub fn filters(&self) -> &[Filter] {
        &self.filters
    }

    pub fn fill(&self) -> &Fill {
        &self.fill
    }

    /// What was assumed about the dataset.
    pub fn notes(&self) -> &[String] {
        &self.notes
    }

    pub fn layout(&self) -> Layout {
        match &self.storage {
            Storage::Compact(_) => Layout::Compact,
            Storage::Contiguous { address, size } => Layout::Contiguous { address: *address, size: *size },
            Storage::Chunked { .. } => Layout::Chunked(self.chunk.clone()),
            Storage::External(files) => Layout::External(files.clone()),
            Storage::Virtual(mappings) => Layout::Virtual(mappings.to_vec()),
        }
    }

    /// The shape of a chunk, none when the dataset isn't in chunks.
    pub fn chunk_shape(&self) -> Option<&[u64]> {
        matches!(self.storage, Storage::Chunked { .. }).then_some(&self.chunk)
    }

    /// One element of what nobody wrote.
    pub fn fill_bytes(&self) -> Vec<u8> {
        self.fill.value.clone().unwrap_or_else(|| vec![0; self.datatype.size])
    }

    fn chunk_bytes(&self) -> Result<u64> {
        self.chunk
            .iter()
            .try_fold(self.datatype.size as u64, |n, &d| n.checked_mul(d))
            .ok_or_else(|| Error::Format("a chunk's size is past 64 bits".into()))
    }

    /// The bytes `selection` needs, in the order of its elements. A chunk nobody wrote isn't
    /// there: it reads as the fill value.
    ///
    /// For a virtual dataset these are the bytes of its sources in this file, each with its place
    /// in its own dataset.
    pub fn plan(&self, src: &dyn Source, selection: &Selection) -> Result<Vec<Chunk>> {
        self.plan_window(Place::new(src, None, &AtomicU32::new(0)), &Window::new(self, selection)?)
    }

    fn plan_window(&self, place: Place<'_>, window: &Window) -> Result<Vec<Chunk>> {
        if window.is_empty() {
            return Ok(Vec::new());
        }
        match &self.storage {
            Storage::Compact(_) | Storage::Contiguous { address: None, .. } => Ok(Vec::new()),
            Storage::Contiguous { address: Some(address), size } => self.runs(*address, *size, window),
            Storage::Chunked { index, .. } => self.chunks(place.src, index, window),
            Storage::External(files) => {
                let names: Vec<&str> = files.iter().map(|f| f.name.as_str()).collect();
                Err(Error::Unsupported(format!("the dataset's values are in other files: {}", names.join(", "))))
            }
            Storage::Virtual(mappings) => {
                let window = window.covering();
                let parts = virtual_data::parts(&self.shared, place, mappings, self.shape(), &window, &mut Vec::new())?;
                let plans = parts.iter().map(|part| part.dataset.plan_window(part.place, &part.window));
                Ok(plans.collect::<Result<Vec<_>>>()?.concat())
            }
        }
    }

    /// Selections that cover the dataset one after the other, in the order of its elements, each
    /// of at most `most` bytes (or one element). They end where chunks do when that many bytes
    /// hold whole rows of chunks; with fewer, neighbouring pieces decode the same chunks again.
    pub fn pieces(&self, most: u64) -> impl Iterator<Item = Selection> + use<> {
        let shape = self.shape().to_vec();
        let mut done = self.space == Dataspace::Null || shape.contains(&0);
        // The dimension the pieces go along: all that is past it fits in one.
        let mut inner = self.datatype.size as u64;
        let mut along = shape.len().saturating_sub(1);
        while along > 0
            && let Some(more) = shape.get(along).and_then(|n| n.checked_mul(inner)).filter(|&n| n <= most)
        {
            inner = more;
            along -= 1;
        }
        let chunk = self.chunk.get(along).copied().unwrap_or(1).max(1);
        let fits = (most / inner.max(1)).max(1);
        let step = if fits >= chunk { fits - fits % chunk } else { fits };
        let mut start = vec![0; shape.len()];
        std::iter::from_fn(move || {
            if done {
                return None;
            }
            let count = shape.iter().zip(&start).enumerate().map(|(d, (&size, &at))| match d.cmp(&along) {
                std::cmp::Ordering::Less => 1,
                std::cmp::Ordering::Equal => step.min(size - at),
                std::cmp::Ordering::Greater => size,
            });
            let piece = Selection::new(start.clone(), count.collect());
            done = true;
            for (d, (at, &size)) in start.iter_mut().zip(&shape).enumerate().take(along + 1).rev() {
                *at = at.saturating_add(if d == along { step } else { 1 });
                if *at < size {
                    done = false;
                    break;
                }
                *at = 0;
            }
            Some(piece)
        })
    }

    /// The chunk that starts at `place` times the chunk shape, or none when nobody wrote it.
    pub fn chunk_at(&self, src: &dyn Source, place: &[u64]) -> Result<Option<Chunk>> {
        if place.len() != self.shape().len() || self.chunk_shape().is_none() {
            return format_error("a chunk was asked for where there are none");
        }
        let start: Option<Vec<u64>> = place.iter().zip(&self.chunk).map(|(at, size)| at.checked_mul(*size)).collect();
        let Some(start) = start.filter(|s| s.iter().zip(self.shape()).all(|(at, size)| at < size)) else {
            return Ok(None);
        };
        Ok(self.plan(src, &Selection::new(start, vec![1; place.len()]))?.pop())
    }

    fn chunks(&self, src: &dyn Source, index: &Index, window: &Window) -> Result<Vec<Chunk>> {
        let most = self.space.max_shape().iter().zip(&self.chunk).map(|(max, chunk)| Some(max.as_ref()?.div_ceil(*chunk)));
        let mut most: Vec<Option<u64>> = most.collect();
        if most.is_empty() {
            most.push(Some(1));
        }
        let spans = window.axes.iter().zip(&self.chunk);
        let request = Request {
            shared: &self.shared,
            src,
            grid: Grid { chunk: &self.chunk, most, bytes: self.chunk_bytes()? },
            spans: spans.map(|(a, &chunk)| Span { start: a.start, count: a.count, step: a.step, chunk }).collect(),
            filtered: !self.filters.is_empty(),
        };
        let found = request.find(index)?;
        found
            .into_iter()
            .map(|Found { at, address, size, mask }| {
                Ok(Chunk {
                    range: self.shared.range(address, size)?,
                    filter_mask: mask,
                    origin: at.iter().zip(&self.chunk).map(|(at, size)| at.saturating_mul(*size)).collect(),
                    chunked: true,
                })
            })
            .collect()
    }

    /// The runs of bytes of a window of storage without chunks.
    fn runs(&self, address: u64, size: u64, window: &Window) -> Result<Vec<Chunk>> {
        let (runs, len) = window.runs(self.datatype.size as u64, &self.chunk, MAX_RUNS)?;
        let mut chunks: Vec<Chunk> = Vec::with_capacity(runs.len());
        for (at, origin) in runs {
            let start = address.checked_add(at).ok_or(Error::Truncated { at })?;
            if at.checked_add(len).is_none_or(|end| end > size) {
                return format_error("a dataset is larger than the storage it has");
            }
            let range = self.shared.range(start, len)?;
            match chunks.last_mut() {
                Some(last) if last.range.end == range.start => last.range.end = range.end,
                _ => chunks.push(Chunk { range, filter_mask: 0, origin, chunked: false }),
            }
        }
        Ok(chunks)
    }

    /// Whether a chunk reaches past the dataset's end.
    fn is_edge(&self, origin: &[u64]) -> bool {
        let ends = origin.iter().zip(&self.chunk).map(|(at, size)| at.saturating_add(*size));
        ends.zip(self.shape()).any(|(end, &size)| end > size)
    }

    /// The elements of a whole chunk, from the bytes [`Dataset::plan`] says are the chunk's.
    pub fn decode_chunk<'a>(
        &self,
        raw: impl Into<Cow<'a, [u8]>>,
        filter_mask: u32,
        origin: &[u64],
        control: &Control<'_>,
    ) -> Result<Cow<'a, [u8]>> {
        self.decode(raw.into(), filter_mask, origin, control)
    }

    fn decode<'a>(&self, raw: Cow<'a, [u8]>, mask: u32, origin: &[u64], control: &Control<'_>) -> Result<Cow<'a, [u8]>> {
        let size = self.chunk_bytes()?;
        if size > control.max_bytes {
            return Err(Error::TooLarge(format!("a chunk of {size} bytes")));
        }
        let size = usize::try_from(size).map_err(|_| Error::TooLarge(format!("a chunk of {size} bytes")))?;
        let unfiltered = matches!(self.storage, Storage::Chunked { whole_edges: true, .. }) && self.is_edge(origin);
        // Deflate takes at least a byte for 1032 of them: with too few there is no use in memory
        // for the chunk that a damaged file declares.
        let times = self.filters.iter().enumerate().fold(1_usize, |times, (n, f)| {
            let applied = f.id == filters::DEFLATE && !unfiltered && (n >= 32 || mask & 1 << n == 0);
            if applied { times.saturating_mul(1032) } else { times }
        });
        let plain = self.filters.iter().all(|f| matches!(f.id, filters::DEFLATE | filters::SHUFFLE | filters::FLETCHER32));
        if plain && raw.len().saturating_mul(times) < size {
            return format_error(format!("{} bytes are too few for a chunk of {size}", raw.len()));
        }
        let bytes = if self.filters.is_empty() || unfiltered { raw } else { filters::decode(&self.filters, mask, raw, size, size)? };
        if bytes.len() == size { Ok(bytes) } else { format_error(format!("a chunk holds {} bytes instead of {size}", bytes.len())) }
    }

    /// Reads a window. Elements nobody wrote are the fill value.
    pub fn read(&self, src: &dyn Source, selection: &Selection, control: &Control<'_>) -> Result<Values> {
        self.read_in(Place::new(src, None, &AtomicU32::new(0)), selection, control)
    }

    /// Reads a window, with the values that virtual datasets and external storage keep in other
    /// files taken from `files`.
    pub fn read_with(&self, src: &dyn Source, files: &dyn Files, selection: &Selection, control: &Control<'_>) -> Result<Values> {
        self.read_in(Place::new(src, Some(files), &AtomicU32::new(0)), selection, control)
    }

    fn read_in(&self, place: Place<'_>, selection: &Selection, control: &Control<'_>) -> Result<Values> {
        control.check()?;
        let window = Window::new(self, selection)?;
        let mut notes = self.notes.clone();
        let bytes = self.read_bytes(place, &window, control, &mut notes)?;
        let shape = if self.shape().is_empty() { Vec::new() } else { selection.count.clone() };
        Ok(Values::load(&self.shared, place.src, self.datatype.clone(), shape, bytes)?.with_notes(notes))
    }

    pub(super) fn read_bytes(&self, place: Place<'_>, window: &Window, control: &Control<'_>, notes: &mut Vec<String>) -> Result<Vec<u8>> {
        let src = place.src;
        let element = self.datatype.size;
        let total = window.axes.iter().try_fold(element as u64, |n, axis| n.checked_mul(axis.count));
        let Some(total) = total.filter(|&n| n <= control.max_bytes) else {
            return Err(Error::TooLarge(format!("the selection is over the limit of {} bytes: read a smaller part", control.max_bytes)));
        };
        let total = usize::try_from(total).map_err(|_| Error::TooLarge(format!("{total} bytes")))?;
        if total == 0 {
            return Ok(Vec::new());
        }
        match &self.storage {
            Storage::Compact(bytes) => {
                let mut out = zeroed(total)?;
                let whole = self.chunk_bytes()? as usize;
                let Some(bytes) = bytes.get(..whole) else {
                    return format_error("a dataset is larger than the storage it has");
                };
                window.copy(bytes, &vec![0; self.chunk.len()], &self.chunk, element, &mut out);
                Ok(out)
            }
            Storage::Contiguous { address: None, .. } => self.filled(total),
            Storage::Contiguous { address: Some(address), size } => self.read_contiguous(src, (*address, *size), window, total, control),
            Storage::Chunked { index, .. } => {
                let chunks = self.chunks(src, index, window)?;
                let ranges: Vec<Range<u64>> = chunks.iter().map(|c| c.range.clone()).collect();
                check_ends(src, &ranges)?;
                src.prepare(&ranges)?;
                let mut out = if chunks.len() as u64 == window.chunks_touched(&self.chunk) { zeroed(total)? } else { self.filled(total)? };
                self.read_chunks(src, &chunks, window, &mut out, control)?;
                Ok(out)
            }
            Storage::External(files) => {
                let mut out = zeroed(total)?;
                let (runs, len) = window.runs(element as u64, &self.chunk, u64::MAX)?;
                let len = usize::try_from(len).map_err(|_| Error::TooLarge(format!("a row of {len} bytes")))?;
                let step = window.axes.last().map_or(1, |axis| axis.step as usize);
                let mut row = zeroed(len)?;
                for ((at, _), out) in runs.into_iter().zip(out.chunks_mut(len.div_ceil(element * step) * element)) {
                    control.check()?;
                    virtual_data::read_external(place, files, at, &mut row)?;
                    for (from, to) in row.chunks(element * step).zip(out.chunks_exact_mut(element)) {
                        if let Some(from) = from.get(..element) {
                            to.copy_from_slice(from);
                        }
                    }
                }
                Ok(out)
            }
            Storage::Virtual(mappings) => {
                let whole = window.covering();
                if whole.axes.iter().zip(&window.axes).any(|(a, b)| a.count != b.count) {
                    let bytes = self.read_bytes(place, &whole, control, notes)?;
                    let (origin, shape): (Vec<u64>, Vec<u64>) = whole.axes.iter().map(|a| (a.start, a.count)).unzip();
                    let mut out = zeroed(total)?;
                    window.copy(&bytes, &origin, &shape, element, &mut out);
                    return Ok(out);
                }
                let mut out = self.filled(total)?;
                let parts = virtual_data::parts(&self.shared, place, mappings, self.shape(), window, notes)?;
                for part in parts {
                    part.read(window, self, control, &mut out, notes)?;
                }
                Ok(out)
            }
        }
    }

    fn filled(&self, total: usize) -> Result<Vec<u8>> {
        let mut out = zeroed(total)?;
        if let Some(value) = self.fill.value.as_ref().filter(|v| v.iter().any(|&b| b != 0)) {
            // Twice as much each time: element by element took longer than decoding the rest.
            let mut done = value.len().min(total);
            if let (Some(first), Some(value)) = (out.get_mut(..done), value.get(..done)) {
                first.copy_from_slice(value);
            }
            while done > 0 && done < total {
                let more = done.min(total - done);
                out.copy_within(..more, done);
                done += more;
            }
        }
        Ok(out)
    }

    fn read_contiguous(
        &self,
        src: &dyn Source,
        (address, size): (u64, u64),
        window: &Window,
        total: usize,
        control: &Control<'_>,
    ) -> Result<Vec<u8>> {
        let ranges: Vec<Range<u64>> = self.runs(address, size, window)?.into_iter().map(|c| c.range).collect();
        check_ends(src, &ranges)?;
        src.prepare(&ranges)?;
        let element = self.datatype.size;
        // One run for each row, however many, so the output is in order.
        let (runs, len) = window.runs(element as u64, &self.chunk, u64::MAX)?;
        let len = usize::try_from(len).map_err(|_| Error::TooLarge(format!("a row of {len} bytes")))?;
        let step = window.axes.last().map_or(1, |axis| axis.step as usize);
        let row = len.div_ceil(element.saturating_mul(step)).saturating_mul(element);
        if row.checked_mul(runs.len()) != Some(total) {
            return format_error("a dataset's storage doesn't hold its elements");
        }
        let mut out = zeroed(total)?;
        for (n, ((at, _), out)) in runs.into_iter().zip(out.chunks_mut(row.max(1))).enumerate() {
            if n % 256 == 0 {
                control.check()?;
            }
            let at = self.shared.position(address.saturating_add(at))?;
            if step == 1 {
                src.read_into(at, out)?;
            } else {
                let bytes = src.read(at, len)?;
                for (from, to) in bytes.chunks(element.saturating_mul(step)).zip(out.chunks_exact_mut(element)) {
                    if let Some(from) = from.get(..element) {
                        to.copy_from_slice(from);
                    }
                }
            }
        }
        Ok(out)
    }

    fn read_chunks(&self, src: &dyn Source, chunks: &[Chunk], window: &Window, out: &mut [u8], control: &Control<'_>) -> Result<()> {
        let element = self.datatype.size;
        let decode = |chunk: &Chunk| {
            control.check()?;
            let len =
                usize::try_from(chunk.range.end - chunk.range.start).map_err(|_| Error::TooLarge("a chunk larger than memory".into()))?;
            let raw = src.read(chunk.range.start, len)?;
            self.decode(raw, chunk.filter_mask, &chunk.origin, control)
        };
        #[cfg(not(target_arch = "wasm32"))]
        if control.threads > 1 && chunks.len() > 1 && !self.filters.is_empty() {
            let copy = |n: usize, bytes: &[u8]| {
                if let Some(chunk) = chunks.get(n) {
                    window.copy(bytes, &chunk.origin, &self.chunk, element, out);
                }
            };
            return super::parallel::each(chunks, control.threads, &decode, copy);
        }
        for chunk in chunks {
            window.copy(&decode(chunk)?, &chunk.origin, &self.chunk, element, out);
        }
        Ok(())
    }
}

/// Refuses bytes past the file's end, before memory is asked for the values.
fn check_ends(src: &dyn Source, ranges: &[Range<u64>]) -> Result<()> {
    match src.len().and_then(|len| ranges.iter().find(|range| range.end > len)) {
        Some(range) => Err(Error::Truncated { at: range.start }),
        None => Ok(()),
    }
}

/// One dimension of a window.
#[derive(Debug, Clone, Copy)]
pub(super) struct Axis {
    pub start: u64,
    pub count: u64,
    pub step: u64,
}

/// A selection checked against its dataset, with a dimension of 1 for a scalar.
pub(super) struct Window {
    pub axes: Vec<Axis>,
}

impl Window {
    fn new(dataset: &Dataset, selection: &Selection) -> Result<Self> {
        let shape = dataset.space.shape();
        let rank = shape.len();
        let steps = selection.step.len();
        if selection.start.len() != rank || selection.count.len() != rank || steps != rank && steps != 0 {
            return format_error(format!("a selection with the wrong number of dimensions: the dataset has {rank}"));
        }
        if shape.is_empty() {
            let count = u64::from(dataset.space != Dataspace::Null);
            return Ok(Self { axes: vec![Axis { start: 0, count, step: 1 }] });
        }
        let mut axes = Vec::with_capacity(rank);
        for (d, ((&start, &count), &size)) in selection.start.iter().zip(&selection.count).zip(shape).enumerate() {
            let step = selection.step.get(d).copied().unwrap_or(1).max(1);
            let end = match count.checked_sub(1) {
                None => Some(start),
                Some(last) => last.checked_mul(step).and_then(|n| n.checked_add(start)?.checked_add(1)),
            };
            if end.is_none_or(|end| end > size) {
                return format_error(format!("a selection of {count} from {start} along dimension {d}, which has {size}"));
            }
            axes.push(Axis { start, count, step });
        }
        Ok(Self { axes })
    }

    /// The window with the elements it steps over.
    fn covering(&self) -> Self {
        let whole = |a: &Axis| Axis { start: a.start, count: a.count.saturating_sub(1) * a.step + a.count.min(1), step: 1 };
        Self { axes: self.axes.iter().map(whole).collect() }
    }

    pub fn is_empty(&self) -> bool {
        self.axes.iter().any(|axis| axis.count == 0)
    }

    /// How many chunks hold a part of the window.
    fn chunks_touched(&self, chunk: &[u64]) -> u64 {
        self.axes.iter().zip(chunk).fold(1, |n: u64, (axis, &size)| {
            let last = axis.start + (axis.count - 1) * axis.step;
            let along = if axis.step > size { axis.count } else { last / size - axis.start / size + 1 };
            n.saturating_mul(along)
        })
    }

    /// The window's runs of adjoining elements in an array of `shape`: where each starts, in
    /// bytes and as a place, and the length they share. Past `most` runs, whole planes with the
    /// gaps in them.
    fn runs(&self, element: u64, shape: &[u64], most: u64) -> Result<(Vec<(u64, Vec<u64>)>, u64)> {
        let too_large = || Error::Format("a dataset's size is past 64 bits".into());
        let rank = self.axes.len();
        // Bytes from one element to the next along each dimension.
        let mut strides = vec![element; rank];
        for d in (0..rank.saturating_sub(1)).rev() {
            let next = strides.get(d + 1).zip(shape.get(d + 1)).and_then(|(s, n)| s.checked_mul(*n));
            if let Some(stride) = strides.get_mut(d) {
                *stride = next.ok_or_else(too_large)?;
            }
        }
        let axis = |d: usize| self.axes.get(d).copied().unwrap_or(Axis { start: 0, count: 1, step: 1 });
        // The outermost dimension a run goes along.
        let mut along = rank - 1;
        while along > 0
            && self.axes.get(along).zip(shape.get(along)).is_some_and(|(a, &n)| a.count == n && a.step == 1)
            && axis(along - 1).step == 1
        {
            along -= 1;
        }
        let count = |along: usize| self.axes.iter().take(along).try_fold(1_u64, |n, a| n.checked_mul(a.count));
        while along > 0 && count(along).is_none_or(|n| n > most) {
            along -= 1;
        }
        let axes: Vec<Axis> = self.axes.iter().take(along).copied().collect();
        // From the first element of a run to its last.
        let mut first = 0_u64;
        let mut len = element;
        for (d, &stride) in strides.iter().enumerate().skip(along) {
            let a = axis(d);
            let add = |sum: u64, n: u64| n.checked_mul(stride).and_then(|n| sum.checked_add(n));
            first = add(first, a.start).ok_or_else(too_large)?;
            len = add(len, a.count.saturating_sub(1).saturating_mul(a.step)).ok_or_else(too_large)?;
        }
        let total = count(along)
            .filter(|&n| n <= 1 << 24)
            .ok_or_else(|| Error::TooLarge("the selection is in too many pieces: read a smaller part".into()))?;
        let mut runs = Vec::new();
        runs.try_reserve(total as usize).map_err(|_| Error::TooLarge(format!("no memory for {total} pieces")))?;
        let mut turn = vec![0_u64; along];
        for _ in 0..total {
            let mut place: Vec<u64> = turn.iter().zip(&axes).map(|(n, a)| a.start + n * a.step).collect();
            let start = place.iter().zip(&strides).try_fold(first, |sum, (n, s)| sum.checked_add(n.checked_mul(*s)?));
            place.extend(self.axes.iter().skip(along).map(|a| a.start));
            runs.push((start.ok_or_else(too_large)?, place));
            advance(&mut turn, |d| axes.get(d).map_or(1, |a| a.count));
        }
        Ok((runs, len))
    }

    /// Copies the part of a block of elements that is in the window to its place in `out`.
    fn copy(&self, block: &[u8], origin: &[u64], shape: &[u64], element: usize, out: &mut [u8]) {
        struct Dim {
            count: usize,
            from: usize,
            to: usize,
        }
        let rank = self.axes.len();
        let mut dims = Vec::with_capacity(rank);
        let (mut from, mut to) = (0, 0);
        let (mut from_stride, mut to_stride) = (element, element);
        for ((axis, &origin), &size) in self.axes.iter().zip(origin).zip(shape).rev() {
            // The window's elements numbered `first` to `end` are in the block.
            let first = origin.saturating_sub(axis.start).div_ceil(axis.step);
            let past = origin.saturating_add(size).saturating_sub(axis.start).div_ceil(axis.step).min(axis.count);
            if past <= first {
                return;
            }
            from += (axis.start + first * axis.step - origin) as usize * from_stride;
            to += first as usize * to_stride;
            dims.push(Dim { count: (past - first) as usize, from: axis.step as usize * from_stride, to: to_stride });
            from_stride *= size as usize;
            to_stride *= axis.count as usize;
        }
        // Dimensions that adjoin in both places copy as one run; `dims` has the last one first.
        let mut run = element;
        let mut outer = 0;
        for dim in &dims {
            if dim.from != run || dim.to != run {
                break;
            }
            run *= dim.count;
            outer += 1;
        }
        let dims = dims.get(outer..).unwrap_or_default();
        copy_dims(block, from, out, to, run, dims.iter().map(|d| (d.count, d.from, d.to)).collect::<Vec<_>>().as_slice());
    }
}

/// Copies runs of `run` bytes along `dims`: a count and the steps in both places, the innermost
/// first.
fn copy_dims(block: &[u8], from: usize, out: &mut [u8], to: usize, run: usize, dims: &[(usize, usize, usize)]) {
    let Some((&(count, from_step, to_step), outer)) = dims.split_first() else {
        if let (Some(part), Some(place)) = (block.get(from..from + run), out.get_mut(to..to + run)) {
            place.copy_from_slice(part);
        }
        return;
    };
    let total: usize = outer.iter().map(|d| d.0).product();
    let mut turn = vec![0_u64; outer.len()];
    for _ in 0..total {
        let place = |of: fn(&(usize, usize, usize)) -> usize| -> usize { turn.iter().zip(outer).map(|(&n, d)| n as usize * of(d)).sum() };
        let (mut from, mut to) = (from + place(|d| d.1), to + place(|d| d.2));
        for _ in 0..count {
            if let (Some(part), Some(place)) = (block.get(from..from + run), out.get_mut(to..to + run)) {
                place.copy_from_slice(part);
            }
            from += from_step;
            to += to_step;
        }
        turn.reverse();
        advance(&mut turn, |d| outer.get(outer.len() - 1 - d).map_or(1, |d| d.0 as u64));
        turn.reverse();
    }
}

/// Moves `turn` on by one, the last dimension fastest.
pub(super) fn advance(turn: &mut [u64], count: impl Fn(usize) -> u64) {
    for (d, n) in turn.iter_mut().enumerate().rev() {
        *n += 1;
        if *n < count(d) {
            return;
        }
        *n = 0;
    }
}

impl Fill {
    fn read(shared: &Shared, src: &dyn Source, header: &Header, element: usize) -> Result<Self> {
        let mut fill = Self { value: None, undefined: false, time: FillTime::IfSet };
        let mut size = None;
        if let Some(message) = header.find(shared, src, header::FILL)? {
            let mut c = shared.cursor(&message.data);
            let version = c.u8()?;
            let (time, defined) = match version {
                1 | 2 => {
                    c.skip(1)?;
                    let time = c.u8()?;
                    let defined = c.u8()? != 0;
                    fill.undefined = !defined;
                    (time, defined || version == 1)
                }
                3 => {
                    let flags = c.u8()?;
                    fill.undefined = flags & 0x10 != 0;
                    (flags >> 2 & 3, flags & 0x20 != 0)
                }
                v => return Err(Error::Unsupported(format!("fill value version {v} isn't one this reader knows"))),
            };
            fill.time = match time {
                0 => FillTime::OnAllocation,
                1 => FillTime::Never,
                _ => FillTime::IfSet,
            };
            if defined && c.remaining() >= 4 {
                // Version 1 writes -1 for an undefined value.
                size = Some(c.u32()?).filter(|&n| n != 0 && n != u32::MAX).map(|n| (n, c.rest().to_vec()));
            }
        }
        if size.is_none()
            && !fill.undefined
            && let Some(message) = header.find(shared, src, header::FILL_OLD)?
        {
            let mut c = shared.cursor(&message.data);
            size = Some(c.u32()?).filter(|&n| n != 0).map(|n| (n, c.rest().to_vec()));
        }
        if let Some((size, mut value)) = size {
            if size as usize != element || value.len() < element {
                return format_error("a dataset's fill value isn't the size of an element");
            }
            value.truncate(element);
            fill.value = Some(value);
        }
        Ok(fill)
    }
}

pub(super) fn parse_filters(c: &mut Cursor<'_>) -> Result<Vec<Filter>> {
    let version = c.u8()?;
    let count = c.u8()?;
    match version {
        1 => c.skip(6)?,
        2 => {}
        v => return Err(Error::Unsupported(format!("filter message version {v} isn't one this reader knows"))),
    }
    if count > 32 {
        return format_error("a dataset has more filters than HDF5 allows");
    }
    (0..count)
        .map(|_| {
            let id = c.u16()?;
            let name_len = if version == 1 || id >= 256 { usize::from(c.u16()?) } else { 0 };
            let optional = c.u16()? & 1 != 0;
            let values = usize::from(c.u16()?);
            let name = c.bytes(if version == 1 { name_len.next_multiple_of(8) } else { name_len })?;
            let name = super::bytes::text(name.split(|&b| b == 0).next().unwrap_or_default());
            let client = (0..values).map(|_| c.u32()).collect::<Result<Vec<u32>>>()?;
            if version == 1 && values % 2 == 1 {
                c.skip(4)?;
            }
            Ok(Filter { id, name, optional, client })
        })
        .collect()
}

fn parse_layout(shared: &Shared, src: &dyn Source, message: &[u8], space: &Dataspace, element: usize) -> Result<(Storage, Vec<u64>)> {
    let mut c = shared.cursor(message);
    let version = c.u8()?;
    let mut whole = space.shape().to_vec();
    if whole.is_empty() {
        whole.push(1);
    }
    let rank = whole.len();
    // The sizes in a chunk's shape end with the size of an element.
    let chunk = |mut sizes: Vec<u64>| {
        let last = sizes.pop();
        if sizes.len() != rank || sizes.contains(&0) || last != Some(element as u64) {
            return format_error("a dataset's chunks don't fit its shape");
        }
        Ok(sizes)
    };
    let compact = |c: &mut Cursor<'_>, size: usize| Ok(Storage::Compact(c.bytes(size)?.into()));
    match version {
        1 | 2 => {
            let count = usize::from(c.u8()?);
            let class = c.u8()?;
            c.skip(5)?;
            let address = if class == 0 { None } else { c.address()? };
            let sizes = (0..count).map(|_| Ok(u64::from(c.u32()?))).collect::<Result<Vec<u64>>>()?;
            match class {
                0 => {
                    let size = c.u32()? as usize;
                    Ok((compact(&mut c, size)?, whole))
                }
                1 => {
                    let size = space.len().and_then(|n| n.checked_mul(element as u64));
                    let size = size.ok_or_else(|| Error::Format("a dataset's size is past 64 bits".into()))?;
                    Ok((Storage::Contiguous { address, size }, whole))
                }
                2 => {
                    let mut sizes = sizes;
                    if sizes.len() == rank {
                        sizes.push(c.u32()?.into());
                    }
                    let index = address.map_or(Index::None, Index::BTree1);
                    Ok((Storage::Chunked { index, whole_edges: false }, chunk(sizes)?))
                }
                class => Err(Error::Unsupported(format!("layout class {class} isn't one this reader knows"))),
            }
        }
        3..=5 => match c.u8()? {
            0 => {
                let size = usize::from(c.u16()?);
                Ok((compact(&mut c, size)?, whole))
            }
            1 => Ok((Storage::Contiguous { address: c.address()?, size: c.length()? }, whole)),
            2 if version == 3 => {
                let count = c.u8()?;
                let address = c.address()?;
                let sizes = (0..count).map(|_| Ok(u64::from(c.u32()?))).collect::<Result<Vec<u64>>>()?;
                let index = address.map_or(Index::None, Index::BTree1);
                Ok((Storage::Chunked { index, whole_edges: false }, chunk(sizes)?))
            }
            2 => {
                let flags = c.u8()?;
                let count = c.u8()?;
                let width = usize::from(c.u8()?);
                if !(1..=8).contains(&width) {
                    return format_error("a chunk's sizes have no width");
                }
                let sizes = (0..count).map(|_| c.uint(width)).collect::<Result<Vec<u64>>>()?;
                let kind = c.u8()?;
                let mut filtered = None;
                match kind {
                    1 if flags & 2 != 0 => filtered = Some((c.length()?, c.u32()?)),
                    1 | 2 => {}
                    3 => c.skip(1)?,
                    4 => c.skip(5)?,
                    5 => c.skip(6)?,
                    kind => {
                        return Err(Error::Unsupported(format!("chunk index type {kind} isn't one this reader knows")));
                    }
                }
                let index = match (c.address()?, kind) {
                    (None, _) => Index::None,
                    (Some(address), 1) => Index::Single { address, filtered },
                    (Some(address), 2) => Index::Implicit(address),
                    (Some(address), 3) => Index::FixedArray(address),
                    (Some(address), 4) => Index::ExtensibleArray(address),
                    (Some(address), _) => Index::BTree2(address),
                };
                Ok((Storage::Chunked { index, whole_edges: flags & 1 != 0 }, chunk(sizes)?))
            }
            3 if version >= 4 => {
                let mappings = match c.address()? {
                    Some(address) => Mapping::read_all(shared, src, address, c.u32()?)?,
                    None => Vec::new(),
                };
                Ok((Storage::Virtual(mappings.into()), whole))
            }
            class => Err(Error::Unsupported(format!("layout class {class} isn't one this reader knows"))),
        },
        v => Err(Error::Unsupported(format!("layout version {v} isn't one this reader knows"))),
    }
}

fn external_files(shared: &Shared, src: &dyn Source, message: &[u8]) -> Result<Vec<ExternalFile>> {
    let mut c = shared.cursor(message);
    c.version("external file list", 1)?;
    c.skip(3 + 2)?;
    let count = c.u16()?;
    let Some(heap) = c.address()? else { return format_error("a list of external files has no names") };
    let heap = LocalHeap::read(shared, src, heap)?;
    let unlimited = u64::MAX >> (64 - 8 * u32::from(shared.widths.length));
    (0..count)
        .map(|_| {
            let name = super::bytes::text(heap.text(c.length()?)?);
            let offset = c.length()?;
            let size = Some(c.length()?).filter(|&n| n != unlimited);
            Ok(ExternalFile { name, offset, size })
        })
        .collect()
}
