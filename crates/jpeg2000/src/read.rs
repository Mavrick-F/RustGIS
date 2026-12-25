//! Small helpers for reading: byte cursors that can't pass their end, and source reads that ask
//! for generous ranges so a remote file takes few round trips.

use std::borrow::Cow;

use crate::{Error, Result, Source};

/// Reads exactly `len` bytes; when they aren't held, asks for at least `hint` bytes.
pub(crate) fn need<'a>(src: &'a dyn Source, at: u64, len: usize, hint: u64) -> Result<Cow<'a, [u8]>> {
    match src.read(at, len) {
        Err(Error::Missing { at: from, len: least }) => {
            let least_end = from.saturating_add(least);
            let mut end = least_end.max(at.saturating_add(hint));
            if let Some(total) = src.len() {
                end = end.min(total).max(least_end);
            }
            Err(Error::Missing { at: from, len: end.saturating_sub(from).max(1) })
        }
        other => other,
    }
}

/// A cursor over bytes held in memory: every read says when it runs out.
#[derive(Clone)]
pub(crate) struct Cur<'a> {
    pub data: &'a [u8],
}

impl<'a> Cur<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self { data }
    }

    pub fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let (head, tail) = self.data.split_at_checked(n).ok_or_else(short)?;
        self.data = tail;
        Ok(head)
    }

    pub fn u8(&mut self) -> Result<u8> {
        self.take(1)?.first().copied().ok_or_else(short)
    }

    pub fn u16(&mut self) -> Result<u16> {
        Ok(self.uint(2)? as u16)
    }

    pub fn u32(&mut self) -> Result<u32> {
        Ok(self.uint(4)? as u32)
    }

    /// A big-endian unsigned integer of up to 8 bytes.
    pub fn uint(&mut self, bytes: usize) -> Result<u64> {
        Ok(self.take(bytes)?.iter().fold(0u64, |v, &b| (v << 8) | u64::from(b)))
    }

    pub fn is_empty(&self) -> bool {
        self.data.is_empty()
    }

    pub fn len(&self) -> usize {
        self.data.len()
    }
}

fn short() -> Error {
    Error::Format("a header field runs past the end of its segment".into())
}

/// `ceil(v / 2^n)` for signed values.
pub(crate) fn ceil_shift(v: i64, n: u32) -> i64 {
    if n >= 62 {
        return i64::from(v > 0);
    }
    v.saturating_add((1i64 << n) - 1) >> n
}

/// A half-open rectangle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct Rect {
    pub x0: i64,
    pub y0: i64,
    pub x1: i64,
    pub y1: i64,
}

impl Rect {
    pub fn new(x0: i64, y0: i64, x1: i64, y1: i64) -> Self {
        Self { x0, y0, x1, y1 }
    }

    pub fn width(&self) -> usize {
        usize::try_from(self.x1.saturating_sub(self.x0)).unwrap_or(0)
    }

    pub fn height(&self) -> usize {
        usize::try_from(self.y1.saturating_sub(self.y0)).unwrap_or(0)
    }

    pub fn is_empty(&self) -> bool {
        self.x1 <= self.x0 || self.y1 <= self.y0
    }

    pub fn intersect(&self, o: &Rect) -> Rect {
        Rect::new(self.x0.max(o.x0), self.y0.max(o.y0), self.x1.min(o.x1), self.y1.min(o.y1))
    }

    /// The rectangle on a grid subsampled by `dx`, `dy`.
    pub fn subsample(&self, dx: u32, dy: u32) -> Rect {
        let div = |v: i64, d: u32| {
            let d = i64::from(d.max(1));
            v.saturating_add(d - 1).div_euclid(d)
        };
        Rect::new(div(self.x0, dx), div(self.y0, dy), div(self.x1, dx), div(self.y1, dy))
    }

    /// The rectangle on a grid halved `n` times.
    pub fn reduce(&self, n: u32) -> Rect {
        Rect::new(ceil_shift(self.x0, n), ceil_shift(self.y0, n), ceil_shift(self.x1, n), ceil_shift(self.y1, n))
    }
}
