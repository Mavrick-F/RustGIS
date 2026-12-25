//! Reading a window of an array of numbers, however its element is stored.

use std::ops::Range;

use super::element::{Body, Chunked, Directory, Id, Meta, check_ends};
use crate::hdf5::Selection;
use crate::{Control, Error, Result, Source, format_error, zeroed};

/// The most chunks one read may touch.
const MAX_CHUNKS: u64 = 1 << 24;
/// The most bytes to read at once when there is a choice, and the most places to read from.
const PIECE: u64 = 1 << 20;
const MAX_RUNS: u64 = 1 << 20;

/// An array of numbers in an element.
#[derive(Debug, Clone)]
pub(super) struct Array {
    pub body: Body,
    /// Bytes before the first value, and between neighbours along each dimension.
    pub base: u64,
    pub strides: Vec<u64>,
    /// Bytes of one value.
    pub size: usize,
    /// The value that ones nobody wrote have.
    pub fill: Vec<u8>,
    /// For an image whose points aren't simply in rows; the body here is then empty.
    pub points: Option<Box<Points>>,
}

/// An image in chunks. HDF4 counts its points along the rows, and then takes that count apart as if
/// the image were as many rows high as it is wide.
#[derive(Debug, Clone)]
pub(super) struct Points {
    pub width: u64,
    pub height: u64,
    /// The points, all colours of one together, in that array of `width` rows.
    pub array: Array,
}

/// The values wanted along one dimension: at least one.
#[derive(Debug, Clone, Copy)]
struct Along {
    start: u64,
    count: u64,
    step: u64,
}

impl Along {
    fn last(&self) -> u64 {
        self.start.saturating_add(self.step.saturating_mul(self.count - 1))
    }
}

/// The values wanted from one chunk, along one dimension.
#[derive(Debug, Clone, Copy)]
struct Part {
    /// The chunk's place in the grid.
    chunk: u64,
    /// The first value's place in the output and in the chunk.
    to: u64,
    from: u64,
    count: u64,
}

/// The dimensions of a selection; none for an empty one.
fn along(selection: &Selection) -> Option<Vec<Along>> {
    let dimensions = selection.start.iter().zip(&selection.count).enumerate();
    let along = dimensions.map(|(d, (&start, &count))| Along { start, count, step: selection.step.get(d).copied().unwrap_or(1) });
    let along: Vec<Along> = along.collect();
    along.iter().all(|a| a.count > 0).then_some(along)
}

/// Bytes between neighbours along each dimension of an array stored in order.
pub(super) fn strides(shape: impl DoubleEndedIterator<Item = u64>, size: usize) -> Vec<u64> {
    let mut stride = size as u64;
    let mut out = Vec::new();
    for n in shape.rev() {
        out.push(stride);
        stride = stride.saturating_mul(n);
    }
    out.reverse();
    out
}

/// Copies a box of values between two arrays: `counts` along each dimension, `from` and `to` the
/// byte of the first, and the bytes from one to the next.
struct Copy<'a> {
    counts: &'a [u64],
    from_strides: &'a [u64],
    to_strides: &'a [u64],
    size: usize,
}

impl Copy<'_> {
    fn run(&self, from: &[u8], start: u64, to: &mut [u8], to_start: u64) {
        self.dimension(0, from, start as usize, to, to_start as usize);
    }

    fn dimension(&self, d: usize, from: &[u8], start: usize, to: &mut [u8], to_start: usize) {
        let (Some(&count), Some(&step), Some(&to_step)) = (self.counts.get(d), self.from_strides.get(d), self.to_strides.get(d)) else {
            let from = from.get(start..start.saturating_add(self.size));
            if let (Some(from), Some(to)) = (from, to.get_mut(to_start..to_start.saturating_add(self.size))) {
                to.copy_from_slice(from);
            }
            return;
        };
        let (count, step, to_step) = (count as usize, step as usize, to_step as usize);
        if d + 1 < self.counts.len() {
            for n in 0..count {
                self.dimension(
                    d + 1,
                    from,
                    start.saturating_add(n.saturating_mul(step)),
                    to,
                    to_start.saturating_add(n.saturating_mul(to_step)),
                );
            }
            return;
        }
        let to = to.get_mut(to_start..to_start.saturating_add(count.saturating_mul(to_step))).unwrap_or_default();
        let from = from.get(start..).unwrap_or_default();
        if step == self.size && to_step == self.size {
            if let Some(from) = from.get(..to.len()) {
                to.copy_from_slice(from);
            }
            return;
        }
        for (from, to) in from.chunks(step.max(1)).zip(to.chunks_exact_mut(to_step.max(1))) {
            if let (Some(from), Some(to)) = (from.get(..self.size), to.get_mut(..self.size)) {
                to.copy_from_slice(from);
            }
        }
    }
}

impl Points {
    /// The part of the array that holds some rows and columns of the image, and the count of its
    /// first point and of points from one of its rows to the next.
    fn part(&self, along: &[Along]) -> Result<(Selection, u64, u64)> {
        let [rows, columns, ..] = along else { return format_error("an image has no rows and columns") };
        if self.width == self.height {
            let len = columns.last() - columns.start + 1;
            let part = Selection::new(vec![rows.start, columns.start], vec![rows.last() - rows.start + 1, len]);
            return Ok((part, rows.start * self.width + columns.start, len));
        }
        // As a count of points a few whole rows of one are a few whole rows of the other.
        let first = rows.start.saturating_mul(self.width).saturating_add(columns.start) / self.height;
        let last = rows.last().saturating_mul(self.width).saturating_add(columns.last()) / self.height;
        Ok((Selection::new(vec![first, 0], vec![last - first + 1, self.height]), first * self.height, self.width))
    }
}

impl Array {
    /// The bytes of the file that a selection needs.
    pub fn plan(&self, directory: &Directory, src: &dyn Source, selection: &Selection) -> Result<Vec<Range<u64>>> {
        let Some(along) = along(selection) else { return Ok(Vec::new()) };
        if let Some(points) = &self.points {
            return points.array.plan(directory, src, &points.part(&along)?.0);
        }
        match &self.body {
            Body::Chunked(chunked) => self.chunk_ranges(directory, src, &self.pieces(directory, src, chunked, &along)?),
            body => {
                let mut out = Vec::new();
                let (depth, span) = self.runs(&along);
                self.each_run(&along, depth, |at, _| {
                    let len = out.len();
                    body.ranges(at..at.saturating_add(span), &mut out);
                    // A compressed element is needed whole, once.
                    if matches!(body, Body::Compressed { .. }) && len > 0 {
                        out.truncate(len);
                    }
                    Ok(())
                })?;
                Ok(out)
            }
        }
    }

    /// The bytes of a selection's values, in order.
    pub fn read(&self, directory: &Directory, src: &dyn Source, selection: &Selection, control: &Control<'_>) -> Result<Vec<u8>> {
        let Some(along) = along(selection) else { return Ok(Vec::new()) };
        let total = along.iter().try_fold(self.size as u64, |n, a| n.checked_mul(a.count));
        let Some(total) = total.filter(|&n| n <= control.max_bytes).and_then(|n| usize::try_from(n).ok()) else {
            return Err(Error::TooLarge(format!("the selection is over the limit of {} bytes: read a smaller part", control.max_bytes)));
        };
        let counts: Vec<u64> = along.iter().map(|a| a.count).collect();
        let to_strides = strides(counts.iter().copied(), self.size);
        let steps = |strides: &[u64]| -> Vec<u64> { strides.iter().zip(&along).map(|(s, a)| s.saturating_mul(a.step)).collect() };
        let from_strides = steps(&self.strides);
        if let Some(points) = &self.points {
            let (part, first, row) = points.part(&along)?;
            let bytes = points.array.read(directory, src, &part, control)?;
            let mut out = zeroed(total)?;
            let point = points.array.size as u64;
            let of = |rows: u64, columns: u64, colours: u64| -> Vec<u64> {
                let steps = [rows.saturating_mul(row), columns, colours];
                steps.into_iter().zip([point, point, self.size as u64]).take(along.len()).map(|(n, size)| n.saturating_mul(size)).collect()
            };
            let step = |d: usize| along.get(d).map_or(1, |a| a.step);
            let start = |d: usize| along.get(d).map_or(0, |a| a.start);
            let at = (start(0) * points.width + start(1) - first) * point + start(2) * self.size as u64;
            let from_strides = of(step(0), step(1), step(2));
            Copy { counts: &counts, from_strides: &from_strides, to_strides: &to_strides, size: self.size }.run(&bytes, at, &mut out, 0);
            return Ok(out);
        }
        match &self.body {
            Body::Chunked(chunked) => {
                let pieces = self.pieces(directory, src, chunked, &along)?;
                let ranges = self.chunk_ranges(directory, src, &pieces)?;
                check_ends(src, &ranges)?;
                src.prepare(&ranges)?;
                let mut out = self.filled(total, &chunked.fill)?;
                let len = self.chunk_len(chunked)?;
                let inner = strides(chunked.chunk.iter().copied(), self.size);
                let inner_steps = steps(&inner);
                let decode = |(id, _): &(Id, Vec<Part>)| {
                    control.check()?;
                    directory.resolve(&Meta::exact(src), *id)?.in_this_file()?.load(src, len, control).map(std::borrow::Cow::Owned)
                };
                let mut place = |n: usize, bytes: &[u8]| {
                    let Some((_, parts)) = pieces.get(n) else { return };
                    let start =
                        |strides: &[u64], at: fn(&Part) -> u64| strides.iter().zip(parts).map(|(s, p)| s.saturating_mul(at(p))).sum();
                    let counts: Vec<u64> = parts.iter().map(|p| p.count).collect();
                    let copy = Copy { counts: &counts, from_strides: &inner_steps, to_strides: &to_strides, size: self.size };
                    copy.run(bytes, start(&inner, |p| p.from), &mut out, start(&to_strides, |p| p.to));
                };
                #[cfg(not(target_arch = "wasm32"))]
                if control.threads > 1 && pieces.len() > 1 && chunked.coder.is_some() {
                    crate::hdf5::parallel::each(&pieces, control.threads, &decode, place)?;
                    return Ok(out);
                }
                for (n, piece) in pieces.iter().enumerate() {
                    place(n, &decode(piece)?);
                }
                Ok(out)
            }
            body @ Body::Compressed { .. } => {
                let ranges = self.plan(directory, src, selection)?;
                check_ends(src, &ranges)?;
                src.prepare(&ranges)?;
                // It unpacks from the front, wherever the values are.
                let at = |place: fn(&Along) -> u64| {
                    self.strides.iter().zip(&along).fold(self.base, |at, (s, a)| at.saturating_add(s.saturating_mul(place(a))))
                };
                let end = usize::try_from(at(Along::last).saturating_add(self.size as u64)).unwrap_or(usize::MAX);
                let bytes = body.load(src, end, control)?;
                let mut out = zeroed(total)?;
                let copy = Copy { counts: &counts, from_strides: &from_strides, to_strides: &to_strides, size: self.size };
                copy.run(&bytes, at(|a| a.start), &mut out, 0);
                Ok(out)
            }
            body => {
                let ranges = self.plan(directory, src, selection)?;
                check_ends(src, &ranges)?;
                src.prepare(&ranges)?;
                let mut out = self.filled(total, &self.fill)?;
                let (depth, span) = self.runs(&along);
                if depth == 0 && span == total as u64 && from_strides == to_strides {
                    body.read_into(src, self.first(&along), &mut out)?;
                    return Ok(out);
                }
                if span > control.max_bytes {
                    return Err(Error::TooLarge(format!("the selection reaches over {span} bytes: read a smaller part")));
                }
                let mut run = self.filled(span as usize, &self.fill)?;
                let inner = |list: &[u64]| list.get(depth..).unwrap_or_default().to_vec();
                let row = depth.checked_sub(1).and_then(|d| to_strides.get(d)).copied().unwrap_or(0);
                let (counts, from_strides, to_strides) = (inner(&counts), inner(&from_strides), inner(&to_strides));
                let copy = Copy { counts: &counts, from_strides: &from_strides, to_strides: &to_strides, size: self.size };
                self.each_run(&along, depth, |at, n| {
                    if n % 256 == 0 {
                        control.check()?;
                    }
                    // Past the end of an element that can still grow there is only the fill value.
                    if at.saturating_add(span) > body.len() {
                        run = self.filled(span as usize, &self.fill)?;
                    }
                    body.read_into(src, at, &mut run)?;
                    copy.run(&run, 0, &mut out, row.saturating_mul(n));
                    Ok(())
                })?;
                Ok(out)
            }
        }
    }

    fn filled(&self, len: usize, value: &[u8]) -> Result<Vec<u8>> {
        let mut out = zeroed(len)?;
        if value.len() == self.size && value.iter().any(|&b| b != 0) {
            out.chunks_exact_mut(self.size).for_each(|v| v.copy_from_slice(value));
        }
        Ok(out)
    }

    /// The byte of the first value.
    fn first(&self, along: &[Along]) -> u64 {
        self.strides.iter().zip(along).fold(self.base, |at, (s, a)| at.saturating_add(s.saturating_mul(a.start)))
    }

    /// How to read values that aren't compressed: the number of outer dimensions to walk, and the
    /// bytes to read at each step. Those take in what is between the values when it is little.
    fn runs(&self, along: &[Along]) -> (usize, u64) {
        let (mut depth, mut span, mut wanted) = (along.len(), self.size as u64, self.size as u64);
        let mut runs = along.iter().fold(1_u64, |n, a| n.saturating_mul(a.count));
        for (a, &stride) in along.iter().zip(&self.strides).rev() {
            let more = span.saturating_add(stride.saturating_mul(a.last() - a.start));
            wanted = wanted.saturating_mul(a.count);
            let near =
                more <= wanted.saturating_mul(2).max(4096) && (more <= PIECE || depth == along.len() || more == wanted && runs == a.count);
            if !near && runs <= MAX_RUNS {
                break;
            }
            span = more;
            depth -= 1;
            runs /= a.count;
        }
        (depth, span)
    }

    fn each_run(&self, along: &[Along], depth: usize, mut run: impl FnMut(u64, u64) -> Result<()>) -> Result<()> {
        let outer: Vec<(u64, u64)> = self.strides.iter().zip(along).take(depth).map(|(s, a)| (s.saturating_mul(a.step), a.count)).collect();
        let mut place = vec![0_u64; depth];
        let mut at = self.first(along);
        for n in 0.. {
            run(at, n)?;
            let mut moved = false;
            for (p, &(stride, count)) in place.iter_mut().zip(&outer).rev() {
                *p += 1;
                at = at.saturating_add(stride);
                if *p < count {
                    moved = true;
                    break;
                }
                at = at.saturating_sub(stride.saturating_mul(count));
                *p = 0;
            }
            if !moved {
                break;
            }
        }
        Ok(())
    }

    fn chunk_len(&self, chunked: &Chunked) -> Result<usize> {
        let len = chunked.chunk.iter().try_fold(self.size as u64, |n, &c| n.checked_mul(c));
        match len.and_then(|n| usize::try_from(n).ok()) {
            Some(len) if chunked.size == self.size && chunked.chunk.len() == self.strides.len() => Ok(len),
            _ => format_error("an array's chunks don't fit its values"),
        }
    }

    fn chunk_ranges(&self, directory: &Directory, src: &dyn Source, pieces: &[(Id, Vec<Part>)]) -> Result<Vec<Range<u64>>> {
        let mut out = Vec::new();
        directory.prepare_headers(src, pieces.iter().map(|(id, _)| *id))?;
        pieces.iter().try_for_each(|(id, _)| directory.chunk_ranges(&Meta::exact(src), *id, &mut out))?;
        Ok(out)
    }

    /// The chunks a selection touches, but for those nobody wrote, and what it wants of each.
    fn pieces(&self, directory: &Directory, src: &dyn Source, chunked: &Chunked, along: &[Along]) -> Result<Vec<(Id, Vec<Part>)>> {
        self.chunk_len(chunked)?;
        let touched = along.iter().zip(&chunked.chunk).map(|(a, c)| (a.last() / c - a.start / c + 1).min(a.count));
        let touched = touched.fold(1_u64, u64::saturating_mul);
        if touched > MAX_CHUNKS {
            return Err(Error::TooLarge(format!("the selection touches {touched} chunks: read a smaller part")));
        }
        let table = directory.chunk_table(&Meta::exact(src), chunked)?;
        let mut parts = Vec::new();
        for (a, &chunk) in along.iter().zip(&chunked.chunk) {
            let mut list = Vec::new();
            let mut to = 0;
            while to < a.count {
                let at = a.start.saturating_add(to.saturating_mul(a.step));
                let from = at % chunk;
                let count = ((chunk - 1 - from) / a.step + 1).min(a.count - to);
                list.push(Part { chunk: at / chunk, to, from, count });
                to += count;
            }
            parts.push(list);
        }
        let mut out = Vec::new();
        let mut place = vec![0_usize; parts.len()];
        loop {
            let piece: Vec<Part> = parts.iter().zip(&place).filter_map(|(list, &n)| list.get(n).copied()).collect();
            let id = table.get(&piece.iter().map(|p| p.chunk).collect::<Vec<u64>>());
            if let Some(&id) = id.filter(|&&id| directory.get(id).is_some_and(|p| !p.range().is_empty())) {
                out.push((id, piece));
            }
            let mut moved = false;
            for (n, list) in place.iter_mut().zip(&parts).rev() {
                *n += 1;
                if *n < list.len() {
                    moved = true;
                    break;
                }
                *n = 0;
            }
            if !moved {
                return Ok(out);
            }
        }
    }
}
