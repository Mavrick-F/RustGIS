//! Classic NetCDF files: CDF-1, the 64-bit offsets of CDF-2 and the 64-bit data of CDF-5, from
//! the NetCDF Classic Format Specification.
//!
//! [`File::open`] reads the header, which says where every value is, so [`File::plan`] and
//! [`File::read`] touch just the bytes of a window.

use std::borrow::Cow;
use std::ops::Range;

use crate::hdf5::Selection;
use crate::netcdf::{Type, Values};
use crate::{Control, Error, Result, Source, format_error};

/// The most bytes of a run to read at once.
const PIECE: u64 = 1 << 20;
/// The first look at a header, which grows until the header fits.
const HEAD: u64 = 64 * 1024;
const MAX_HEAD: u64 = 1 << 28;
const MAX_RANK: usize = 1024;
/// The most ranges a plan names. Past it, they take in the gaps between them.
const MAX_RANGES: usize = 1 << 16;

/// Which of the three layouts a file has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Version {
    Cdf1,
    Cdf2,
    Cdf5,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dimension {
    pub name: String,
    /// The number of records for the record dimension.
    pub len: u64,
    pub is_record: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Attribute {
    pub name: String,
    pub datatype: Type,
    pub values: Values,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Variable {
    pub name: String,
    /// Indexes into [`File::dimensions`].
    pub dimensions: Vec<usize>,
    pub shape: Vec<u64>,
    pub datatype: Type,
    pub attributes: Vec<Attribute>,
    begin: u64,
    /// Bytes from one record to the next; none for a variable that has no records.
    record: Option<u64>,
}

/// An open classic file. It holds the header and none of the values.
#[derive(Debug, Clone, PartialEq)]
pub struct File {
    pub version: Version,
    pub dimensions: Vec<Dimension>,
    pub attributes: Vec<Attribute>,
    pub variables: Vec<Variable>,
    /// What was assumed or looks wrong.
    pub notes: Vec<String>,
    /// The file's length, where the source knew it.
    len: Option<u64>,
}

/// Bytes of the header, taken from the front.
struct Head<'a> {
    bytes: &'a [u8],
    at: usize,
    version: Version,
}

/// Why a header couldn't be read: more of the file is needed, or it is wrong.
enum Stop {
    More,
    Wrong(Error),
}

impl From<Error> for Stop {
    fn from(error: Error) -> Self {
        Self::Wrong(error)
    }
}

type Parsed<T> = std::result::Result<T, Stop>;

fn wrong<T>(text: impl Into<String>) -> Parsed<T> {
    Err(Stop::Wrong(Error::Format(text.into())))
}

impl<'a> Head<'a> {
    fn take(&mut self, len: usize) -> Parsed<&'a [u8]> {
        let end = self.at.checked_add(len).ok_or(Stop::More)?;
        let bytes = self.bytes.get(self.at..end).ok_or(Stop::More)?;
        self.at = end;
        Ok(bytes)
    }

    fn u32(&mut self) -> Parsed<u32> {
        let bytes = self.take(4)?;
        Ok(bytes.iter().fold(0, |n, &b| n << 8 | u32::from(b)))
    }

    fn u64(&mut self) -> Parsed<u64> {
        Ok(u64::from(self.u32()?) << 32 | u64::from(self.u32()?))
    }

    /// A count or length: 4 bytes, or 8 in CDF-5.
    fn count(&mut self) -> Parsed<u64> {
        if self.version == Version::Cdf5 { self.u64() } else { self.u32().map(u64::from) }
    }

    /// Bytes padded with zeros to a multiple of 4.
    fn padded(&mut self, len: u64) -> Parsed<&'a [u8]> {
        if len > MAX_HEAD {
            return wrong(format!("a header entry says it takes {len} bytes"));
        }
        let len = len as usize;
        let whole = self.take(len.next_multiple_of(4))?;
        Ok(whole.get(..len).unwrap_or(whole))
    }

    fn name(&mut self) -> Parsed<String> {
        let len = self.count()?;
        // Some programs count zeros at the end of a name, which is over at the first.
        let name = self.padded(len)?.split(|&b| b == 0).next().unwrap_or_default();
        Ok(String::from_utf8_lossy(name).into_owned())
    }

    /// The number of entries of a list that starts with `tag`, or with anything when it is empty.
    fn list(&mut self, tag: u32, what: &str) -> Parsed<u64> {
        let found = self.u32()?;
        let count = self.count()?;
        if found != tag && count != 0 {
            return wrong(format!("the list of {what} doesn't start with its tag"));
        }
        Ok(count)
    }

    fn datatype(&mut self) -> Parsed<Type> {
        let code = self.u32()?;
        let datatype = Type::from_code(code).filter(|t| *t != Type::String);
        // The unsigned and 64-bit types came with CDF-5.
        match datatype.filter(|_| code <= 6 || self.version == Version::Cdf5) {
            Some(datatype) => Ok(datatype),
            None => wrong(format!("the header names the unknown type {code}")),
        }
    }

    fn attributes(&mut self) -> Parsed<Vec<Attribute>> {
        let count = self.list(12, "attributes")?;
        let mut attributes = Vec::new();
        for _ in 0..count {
            let name = self.name()?;
            let datatype = self.datatype()?;
            let len = self.count()?;
            let Some(len) = len.checked_mul(datatype.size() as u64) else {
                return wrong(format!("the attribute \"{name}\" is too long"));
            };
            let mut values = Values::none_of(datatype);
            values.extend_bytes(self.padded(len)?, true, 1);
            attributes.push(Attribute { name, datatype, values });
        }
        Ok(attributes)
    }

    fn file(&mut self, len: Option<u64>) -> Parsed<File> {
        self.take(4)?;
        let records = self.count()?;
        // All ones: the writer didn't come back to say how many there are.
        let streaming = records == if self.version == Version::Cdf5 { u64::MAX } else { u64::from(u32::MAX) };
        let mut dimensions = Vec::new();
        for _ in 0..self.list(10, "dimensions")? {
            let name = self.name()?;
            let len = self.count()?;
            if len == 0 && dimensions.iter().any(|d: &Dimension| d.is_record) {
                return wrong("the file has two record dimensions");
            }
            dimensions.push(Dimension { name, len, is_record: len == 0 });
        }
        let attributes = self.attributes()?;
        let mut variables = Vec::new();
        for _ in 0..self.list(11, "variables")? {
            variables.push(self.variable(&dimensions)?);
        }
        let mut file = File { version: self.version, dimensions, attributes, variables, notes: Vec::new(), len };
        file.lay_out(records, streaming, len, self.at as u64)?;
        Ok(file)
    }

    fn variable(&mut self, all: &[Dimension]) -> Parsed<Variable> {
        let name = self.name()?;
        let rank = self.count()?;
        if rank > MAX_RANK as u64 {
            return wrong(format!("the variable \"{name}\" has {rank} dimensions"));
        }
        let (mut dimensions, mut shape) = (Vec::new(), Vec::new());
        let mut has_records = false;
        for place in 0..rank {
            let id = usize::try_from(self.count()?).unwrap_or(usize::MAX);
            let Some(dimension) = all.get(id) else {
                return wrong(format!("the variable \"{name}\" has a dimension the file doesn't define"));
            };
            if dimension.is_record && place > 0 {
                return wrong(format!("the variable \"{name}\" has records along an inner dimension"));
            }
            has_records |= dimension.is_record;
            dimensions.push(id);
            shape.push(dimension.len);
        }
        let attributes = self.attributes()?;
        let datatype = self.datatype()?;
        // The stored size can't hold large ones, so it is worked out from the shape instead.
        self.count()?;
        let begin = if self.version == Version::Cdf1 { u64::from(self.u32()?) } else { self.u64()? };
        Ok(Variable { name, dimensions, shape, datatype, attributes, begin, record: has_records.then_some(0) })
    }
}

impl Variable {
    /// The bytes of the whole variable, or of one record, without padding.
    fn slab(&self) -> Option<u64> {
        let inner = self.shape.iter().skip(usize::from(self.record.is_some()));
        inner.copied().try_fold(self.datatype.size() as u64, u64::checked_mul)
    }
}

impl File {
    /// Whether a file starting with `bytes` is a classic NetCDF file.
    pub fn is_classic(bytes: &[u8]) -> bool {
        matches!(bytes, [b'C', b'D', b'F', 1 | 2 | 5, ..])
    }

    pub fn open(src: &dyn Source) -> Result<Self> {
        let total = src.len();
        let version = match *read_up_to(src, 4)? {
            [b'C', b'D', b'F', 1] => Version::Cdf1,
            [b'C', b'D', b'F', 2] => Version::Cdf2,
            [b'C', b'D', b'F', 5] => Version::Cdf5,
            _ => return format_error("this isn't a classic NetCDF file: it doesn't start with CDF"),
        };
        let mut want = HEAD;
        loop {
            let bytes = read_up_to(src, want)?;
            let whole = (bytes.len() as u64) < want || total == Some(bytes.len() as u64);
            match (Head { bytes: &bytes, at: 0, version }).file(total) {
                Ok(file) => return Ok(file),
                Err(Stop::Wrong(error)) => return Err(error),
                Err(Stop::More) if whole => return Err(Error::Truncated { at: bytes.len() as u64 }),
                Err(Stop::More) if want >= MAX_HEAD => {
                    return Err(Error::TooLarge(format!("the header is over {MAX_HEAD} bytes")));
                }
                Err(Stop::More) => want *= 4,
            }
        }
    }

    /// Works out the distance between records and how many there are.
    fn lay_out(&mut self, records: u64, streaming: bool, len: Option<u64>, head: u64) -> Result<()> {
        let too_large = |v: &Variable| Error::Format(format!("the variable \"{}\" is larger than any file", v.name));
        let with_records: Vec<&Variable> = self.variables.iter().filter(|v| v.record.is_some()).collect();
        let mut stride = 0_u64;
        for v in &with_records {
            let slab = v.slab().ok_or_else(|| too_large(v))?;
            // Each variable's part of a record is padded, but for one that is alone.
            let padded = if with_records.len() == 1 { Some(slab) } else { slab.checked_next_multiple_of(4) };
            stride = padded.and_then(|n| stride.checked_add(n)).ok_or_else(|| too_large(v))?;
        }
        let first = with_records.iter().map(|v| v.begin).min();
        let count = if streaming {
            let Some(len) = len else {
                return Err(Error::Unsupported("the file doesn't say how many records it has, and its length isn't known".into()));
            };
            let found = first.and_then(|at| len.saturating_sub(at).checked_div(stride)).unwrap_or(0);
            self.notes.push(format!("the file doesn't say how many records it has: its length gives {found}"));
            found
        } else {
            records
        };
        for d in self.dimensions.iter_mut().filter(|d| d.is_record) {
            d.len = count;
        }
        let mut end = head;
        for v in &mut self.variables {
            let slab = v.slab().ok_or_else(|| too_large(v))?;
            let mut size = slab;
            if let (Some(record), Some(rows)) = (v.record.as_mut(), v.shape.first_mut()) {
                *record = stride;
                *rows = count;
                size = match count.checked_sub(1) {
                    Some(before) => before.checked_mul(stride).and_then(|n| n.checked_add(slab)).ok_or_else(|| too_large(v))?,
                    None => 0,
                };
            }
            let stop = v.begin.checked_add(size).ok_or_else(|| too_large(v))?;
            if size > 0 {
                end = end.max(stop);
            }
        }
        if let Some(len) = len.filter(|&len| len < end) {
            self.notes.push(format!("the file is {len} bytes long but its header needs {end}: the values after its end read as 0"));
        }
        Ok(())
    }

    /// The bytes a window of a variable needs, in the order of its values.
    pub fn plan(&self, variable: usize, selection: &Selection) -> Result<Vec<Range<u64>>> {
        let window = self.window(variable, selection)?;
        let mut ranges: Vec<Range<u64>> = Vec::new();
        // When there are too many, one range for each index of the outer dimensions.
        let mut depth = window.outer.len();
        while window.count(depth) > MAX_RANGES as u64 {
            depth -= 1;
        }
        let end = self.len.unwrap_or(u64::MAX);
        window.each(depth, &mut |at, len| {
            let stop = at.saturating_add(len).min(end);
            match ranges.last_mut() {
                Some(last) if last.end == at => last.end = stop.max(at),
                _ if at < stop => ranges.push(at..stop),
                _ => {}
            }
            Ok(())
        })?;
        Ok(ranges)
    }

    /// Reads a window of a variable, and counts its values that are 0 because the file ends before
    /// them, as it may when they were never written.
    pub fn read(&self, src: &dyn Source, variable: usize, selection: &Selection, control: &Control<'_>) -> Result<(Values, u64)> {
        control.check()?;
        let window = self.window(variable, selection)?;
        let datatype = self.variable(variable)?.datatype;
        let size = datatype.size();
        let total = selection.count.iter().try_fold(size as u64, |n, &c| n.checked_mul(c));
        let total = total.filter(|&n| n <= control.max_bytes).and_then(|n| usize::try_from(n).ok());
        let Some(total) = total else {
            return Err(Error::TooLarge(format!("the selection is over the limit of {} bytes: read a smaller part", control.max_bytes)));
        };
        src.prepare(&self.plan(variable, selection)?)?;
        let mut out = Values::none_of(datatype);
        let values = total / size.max(1);
        out.reserve(values)?;
        let step = usize::try_from(window.step).unwrap_or(1).max(1);
        // Whole steps, so each piece starts with a value that is wanted.
        let piece = PIECE / (size * step) as u64 * (size * step) as u64;
        let mut runs = 0_u32;
        let end = self.len.unwrap_or(u64::MAX);
        let mut absent = 0;
        window.each(window.outer.len(), &mut |mut from, mut len| {
            while len > 0 {
                runs = runs.wrapping_add(1);
                if len > piece || runs.is_multiple_of(256) {
                    control.check()?;
                }
                let part = len.min(piece);
                let there = part.min(end.saturating_sub(from));
                let bytes = if there == 0 { Cow::default() } else { src.read(from, there as usize)? };
                if there == part {
                    out.extend_bytes(&bytes, true, step);
                } else {
                    let mut padded = bytes.into_owned();
                    padded.resize(part as usize, 0);
                    let before = out.len();
                    out.extend_bytes(&padded, true, step);
                    let whole = there.div_ceil((size * step) as u64);
                    absent += ((out.len() - before) as u64).saturating_sub(whole);
                    // A value cut in two is missing too.
                    absent += u64::from(there % (size * step) as u64 != 0 && there % ((size * step) as u64) < size as u64);
                }
                from += part;
                len -= part;
            }
            Ok(())
        })?;
        if out.len() != values {
            return format_error("a window doesn't add up to its rows");
        }
        Ok((out, absent))
    }

    fn variable(&self, index: usize) -> Result<&Variable> {
        self.variables.get(index).ok_or_else(|| Error::Format(format!("the file has no variable {index}")))
    }

    fn window(&self, index: usize, selection: &Selection) -> Result<Window> {
        let v = self.variable(index)?;
        check_selection(selection, &v.shape)?;
        let step = |i: usize| selection.step.get(i).copied().unwrap_or(1);
        let element = v.datatype.size() as u64;
        // Bytes from one index to the next along each dimension; the sizes were checked.
        let mut strides = vec![0; v.shape.len()];
        let mut stride = element;
        for (i, &len) in v.shape.iter().enumerate().rev() {
            let Some(s) = strides.get_mut(i) else { continue };
            *s = match v.record {
                Some(record) if i == 0 => record,
                _ => stride,
            };
            stride = stride.saturating_mul(len);
        }
        let mut axes: Vec<Axis> = Vec::with_capacity(v.shape.len());
        let mut begin = v.begin;
        for (i, &stride) in strides.iter().enumerate() {
            let (start, count) = (selection.start.get(i).copied().unwrap_or(0), selection.count.get(i).copied().unwrap_or(1));
            begin = begin.saturating_add(start.saturating_mul(stride));
            axes.push(Axis { count, stride: stride.saturating_mul(step(i)) });
        }
        if axes.iter().any(|a| a.count == 0) {
            return Ok(Window { begin, outer: vec![Axis { count: 0, stride: 0 }], run: 0, step: 1 });
        }
        // Inner dimensions that follow on without a gap make one run.
        let mut run = element;
        let mut by = 1;
        if let Some(last) = axes.pop_if(|a| a.stride % element == 0) {
            let gap = last.stride / element.max(1);
            if last.count == 1 {
                run = element;
            } else if gap <= 64 {
                by = gap;
                run = (last.count - 1).saturating_mul(last.stride).saturating_add(element);
            } else {
                axes.push(last);
            }
        }
        while by == 1
            && let Some(last) = axes.pop_if(|a| a.stride == run || a.count == 1)
        {
            run = run.saturating_mul(last.count);
        }
        Ok(Window { begin, outer: axes, run, step: by })
    }
}

/// Checks that a selection has a dataset's rank and lies inside it.
pub(crate) fn check_selection(selection: &Selection, shape: &[u64]) -> Result<()> {
    let rank = shape.len();
    let Selection { start, count, step } = selection;
    if start.len() != rank || count.len() != rank || !(step.is_empty() || step.len() == rank) {
        return format_error(format!("a selection of {} dimensions doesn't fit a variable of {rank}", count.len()));
    }
    for (i, ((&start, &count), &len)) in start.iter().zip(count).zip(shape).enumerate() {
        let step = step.get(i).copied().unwrap_or(1);
        let last = count.checked_sub(1).map(|n| n.checked_mul(step).and_then(|n| n.checked_add(start)));
        let inside = match last {
            None => start <= len,
            Some(last) => last.is_some_and(|last| last < len),
        };
        if step == 0 || !inside {
            return format_error(format!("a selection reaches outside dimension {i}, which has {len} values"));
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Copy)]
struct Axis {
    count: u64,
    stride: u64,
}

/// A selection as runs of bytes: one for every index of the outer axes.
struct Window {
    begin: u64,
    outer: Vec<Axis>,
    /// Bytes of a run.
    run: u64,
    /// Values from one wanted value of a run to the next.
    step: u64,
}

impl Window {
    /// The runs when only the first `depth` outer axes are walked.
    fn count(&self, depth: usize) -> u64 {
        self.outer.iter().take(depth).fold(1, |n, a| n.saturating_mul(a.count))
    }

    /// Calls `run` with the place and length of the bytes at each index of the first `depth`
    /// outer axes.
    fn each(&self, depth: usize, run: &mut dyn FnMut(u64, u64) -> Result<()>) -> Result<()> {
        let (walked, spanned) = self.outer.split_at_checked(depth).unwrap_or((&self.outer, &[]));
        let len = spanned.iter().fold(self.run, |n, a| n.saturating_add(a.count.saturating_sub(1).saturating_mul(a.stride)));
        if self.run == 0 || self.outer.iter().any(|a| a.count == 0) {
            return Ok(());
        }
        let mut place = vec![0_u64; walked.len()];
        let mut at = self.begin;
        loop {
            if at.checked_add(len).is_none() {
                return Err(Error::Truncated { at });
            }
            run(at, len)?;
            let mut moved = false;
            for (p, axis) in place.iter_mut().zip(walked).rev() {
                *p += 1;
                at = at.saturating_add(axis.stride);
                if *p < axis.count {
                    moved = true;
                    break;
                }
                at = at.saturating_sub(axis.stride.saturating_mul(axis.count));
                *p = 0;
            }
            if !moved {
                return Ok(());
            }
        }
    }
}

/// The file's first bytes, fewer when it ends before.
pub(crate) fn read_up_to(src: &dyn Source, len: u64) -> Result<Cow<'_, [u8]>> {
    let len = src.len().map_or(len, |end| end.min(len));
    match src.read(0, usize::try_from(len).unwrap_or(usize::MAX)) {
        Err(Error::Missing { .. }) if len < HEAD => {
            // Ask for enough to go on with.
            Err(Error::Missing { at: 0, len: src.len().map_or(HEAD, |end| end.min(HEAD)) })
        }
        result => result,
    }
}
