//! A variable's stored values as a raster's cells: scale and offset, missing values and the valid
//! range, with what `f32` doesn't hold counted.
//!
//! [`Unpack::cell`] says what one value becomes. The faster ways here give the same: one- and
//! two-byte values are looked up in a table [`Unpack::cell`] fills, and unscaled Float32 is copied.

use super::super::Exact;
use super::{DType, Kind};

/// How a variable's stored values become cells.
pub(super) struct Unpack {
    /// Values meaning "no data", as stored.
    pub missing: Vec<Exact>,
    /// The least and largest stored values that are valid.
    pub valid: Option<[f64; 2]>,
    pub scale: f64,
    pub offset: f64,
}

/// What was counted of a run of cells.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Counts {
    /// Values outside the valid range, left empty.
    pub invalid: u64,
    /// Values `f32` doesn't hold exactly: stored ones (Int32 or Int64 past 16,777,216, Float64
    /// digits), or scaled ones whose `f32` no longer gives back the stored value.
    pub rounded: u64,
}

impl std::ops::AddAssign for Counts {
    fn add_assign(&mut self, o: Counts) {
        self.invalid += o.invalid;
        self.rounded += o.rounded;
    }
}

/// A cell's marks in a [`Table`].
const INVALID: u8 = 1;
const ROUNDED: u8 = 2;

/// What every value of a one- or two-byte type becomes, by its bytes as a little-endian number.
pub(super) struct Table {
    cells: Vec<f32>,
    /// Each value's marks; empty when none has any.
    marks: Vec<u8>,
}

/// Runs of cells shorter than this aren't worth a table of 65,536 values.
const TABLE_CELLS: usize = 1 << 18;

impl Unpack {
    pub fn scaled(&self) -> bool {
        self.scale != 1.0 || self.offset != 0.0
    }

    /// The cell a stored value (exactly `dt.size` bytes) becomes, and its marks.
    #[inline]
    fn cell(&self, dt: DType, b: &[u8]) -> (f32, u8) {
        let v = dt.value(b);
        let whole = dt.whole(b);
        // Whole numbers are compared exactly: past 2^53 `v` has already been rounded.
        let value = whole.map_or(Exact::Float(v), Exact::Whole);
        if v.is_nan() || self.missing.iter().any(|m| m.same(value)) {
            return (f32::NAN, 0);
        }
        if self.valid.is_some_and(|[lo, hi]| v < lo || v > hi) {
            return (f32::NAN, INVALID);
        }
        let x = v * self.scale + self.offset;
        let f = x as f32;
        // A packed whole number is held when unscaling its f32 gives it back exactly. Float32 or
        // narrower storage states no more precision than f32 holds, so scaling it is counted only
        // when it leaves f32's range (overflowing to infinity, or a nonzero value to 0). A scaled
        // Float64 (or anything scaled by 0) is held when f32 holds the scaled value.
        let held = match whole {
            _ if !self.scaled() => dt.held_as_f32(b),
            // A finite stored value scaled past f32's range (or f64's) is counted, whatever its
            // type; a stored infinity stays one.
            _ if v.is_finite() && f.is_infinite() => false,
            Some(i) if self.scale != 0.0 => ((f64::from(f) - self.offset) / self.scale).round() as i128 == i,
            None if dt.size <= 4 => !(f == 0.0 && x != 0.0),
            _ => f64::from(f) == x,
        };
        (f, if held { 0 } else { ROUNDED })
    }

    /// The table for values of type `dt`, when there are `cells` enough of them to be worth it.
    pub fn table(&self, dt: DType, cells: usize) -> Option<Table> {
        let values = match dt.size {
            1 => 1usize << 8,
            2 if cells >= TABLE_CELLS => 1 << 16,
            _ => return None,
        };
        let (mut out, mut marks) = (Vec::with_capacity(values), Vec::with_capacity(values));
        for raw in 0..=u16::MAX {
            if out.len() == values {
                break;
            }
            let (f, m) = self.cell(dt, raw.to_le_bytes().get(..dt.size)?);
            out.push(f);
            marks.push(m);
        }
        if marks.iter().all(|m| *m == 0) {
            marks.clear();
        }
        Some(Table { cells: out, marks })
    }

    /// Fills `out` from the values in `bytes`, one every `stride` values from its start. A cell
    /// whose value lies past the end of `bytes` is left as it is.
    pub fn row(&self, dt: DType, table: Option<&Table>, bytes: &[u8], stride: usize, out: &mut [f32]) -> Counts {
        let mut n = Counts::default();
        let size = dt.size.max(1);
        let Some(step) = stride.max(1).checked_mul(size) else { return n };
        // Slices of their full length, so looking a value up needs no check.
        if let (Some(t), 1, 2) = (table, stride, size)
            && let Ok(cells) = <&[f32; 1 << 16]>::try_from(t.cells.as_slice())
        {
            let values = bytes.as_chunks::<2>().0;
            for (o, v) in out.iter_mut().zip(values) {
                if let Some(f) = cells.get(usize::from(u16::from_le_bytes(*v))) {
                    *o = *f;
                }
            }
            if !t.marks.is_empty() {
                n += t.count(values.iter().take(out.len()).map(|v| usize::from(u16::from_le_bytes(*v))));
            }
            return n;
        }
        if let (Some(t), 1, 1) = (table, stride, size)
            && let Ok(cells) = <&[f32; 1 << 8]>::try_from(t.cells.as_slice())
        {
            for (o, v) in out.iter_mut().zip(bytes) {
                if let Some(f) = cells.get(usize::from(*v)) {
                    *o = *f;
                }
            }
            if !t.marks.is_empty() {
                n += t.count(bytes.iter().take(out.len()).map(|v| usize::from(*v)));
            }
            return n;
        }
        if stride == 1 && size == 4 && dt.kind == Kind::Float && !self.scaled() {
            // Every value is held: only the missing and the invalid change.
            // A whole number no f64 holds is no Float32's either.
            let missing: Vec<f64> = self.missing.iter().filter(|m| Exact::Float(m.wide()).same(**m)).map(|m| m.wide()).collect();
            let [lo, hi] = self.valid.unwrap_or([f64::NEG_INFINITY, f64::INFINITY]);
            for (o, v) in out.iter_mut().zip(bytes.as_chunks::<4>().0) {
                let f = if dt.little { f32::from_le_bytes(*v) } else { f32::from_be_bytes(*v) };
                let v = f64::from(f);
                let gone = missing.iter().fold(v.is_nan(), |gone, m| gone | (*m == v));
                let outside = !gone & ((v < lo) | (v > hi));
                n.invalid += u64::from(outside);
                // Adding 0 makes a -0 a 0, as scaling by 1 does.
                *o = if gone | outside { f32::NAN } else { f + 0.0 };
            }
            return n;
        }
        for (o, at) in out.iter_mut().zip((0usize..).step_by(step)) {
            let Some(b) = at.checked_add(size).and_then(|end| bytes.get(at..end)) else { break };
            let (f, m) = self.cell(dt, b);
            n.invalid += u64::from(m & INVALID != 0);
            n.rounded += u64::from(m & ROUNDED != 0);
            *o = f;
        }
        n
    }
}

impl Table {
    fn count(&self, values: impl Iterator<Item = usize>) -> Counts {
        let mut n = Counts::default();
        for v in values {
            let m = self.marks.get(v).copied().unwrap_or(0);
            n.invalid += u64::from(m & INVALID);
            n.rounded += u64::from(m >> 1);
        }
        n
    }
}

/// `work` on each of `items` (its result in their order), on up to `threads` threads, this one
/// among them; a thread the OS refuses costs speed. The first item that fails gives the error,
/// as it would on one thread: items are taken in order, so those before it are always made.
pub(super) fn each<I: Send, T: Send>(
    items: impl ExactSizeIterator<Item = I> + Send,
    threads: usize,
    work: impl Fn(I) -> super::Result<T> + Sync,
) -> super::Result<Vec<T>> {
    use std::sync::{Mutex, PoisonError};
    if threads <= 1 || items.len() <= 1 {
        return items.map(work).collect();
    }
    let queue = Mutex::new((items.enumerate(), false));
    let made = Mutex::new(Vec::new());
    let probe = crate::progress::current();
    let run = || {
        let _probe = crate::progress::install(probe.clone());
        loop {
            let next = {
                let mut q = queue.lock().unwrap_or_else(PoisonError::into_inner);
                if q.1 { None } else { q.0.next() }
            };
            let Some((at, item)) = next else { break };
            let out = work(item);
            if out.is_err() {
                queue.lock().unwrap_or_else(PoisonError::into_inner).1 = true;
            }
            made.lock().unwrap_or_else(PoisonError::into_inner).push((at, out));
        }
    };
    std::thread::scope(|scope| {
        let others: Vec<_> = (1..threads).filter_map(|_| std::thread::Builder::new().spawn_scoped(scope, run).ok()).collect();
        run();
        for h in others {
            if let Err(p) = h.join() {
                std::panic::resume_unwind(p);
            }
        }
    });
    let mut made = made.into_inner().unwrap_or_else(PoisonError::into_inner);
    made.sort_unstable_by_key(|(at, _)| *at);
    made.into_iter().map(|(_, out)| out).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What [`Unpack::cell`] is held to: each step in turn, as the reader first made its cells.
    fn plainly(u: &Unpack, dt: DType, b: &[u8]) -> (f32, Counts) {
        let v = dt.value(b);
        let value = dt.whole(b).map_or(Exact::Float(v), Exact::Whole);
        let is_missing = u.missing.iter().any(|m| m.same(value));
        let mut n = Counts::default();
        let scaled = u.scale != 1.0 || u.offset != 0.0;
        let out = if v.is_nan() || is_missing {
            f32::NAN
        } else if u.valid.is_some_and(|[lo, hi]| v < lo || v > hi) {
            n.invalid = 1;
            f32::NAN
        } else {
            let x = v * u.scale + u.offset;
            let f = x as f32;
            let held = match dt.whole(b) {
                _ if !scaled => dt.held_as_f32(b),
                _ if v.is_finite() && f.is_infinite() => false,
                Some(i) if u.scale != 0.0 => ((f64::from(f) - u.offset) / u.scale).round() as i128 == i,
                None if dt.size <= 4 => !(f == 0.0 && x != 0.0),
                _ => f64::from(f) == x,
            };
            n.rounded = u64::from(!held);
            f
        };
        (out, n)
    }

    /// Scales, offsets, missing values and valid ranges, MODIS's among them.
    fn unpacks() -> Vec<Unpack> {
        let mut all = Vec::new();
        for (scale, offset) in [(1.0, 0.0), (0.0001, 0.0), (0.02, 0.0), (1e-9, 273.15), (1e36, 0.0), (1e-44, 0.0), (0.0, 5.0), (-2.5, 1e6)]
        {
            for missing in [vec![], vec![Exact::Whole(-3000)], vec![Exact::Float(255.0), Exact::Whole(65535), Exact::Float(0.5)]] {
                for valid in [None, Some([-2000.0, 10000.0]), Some([0.0, f64::INFINITY])] {
                    all.push(Unpack { missing: missing.clone(), valid, scale, offset });
                }
            }
        }
        all
    }

    fn check(dt: DType, bytes: &[u8]) {
        for u in unpacks() {
            let want: Vec<(f32, Counts)> = bytes.chunks_exact(dt.size).map(|b| plainly(&u, dt, b)).collect();
            let mut count = Counts::default();
            want.iter().for_each(|(_, n)| count += *n);
            let table = u.table(dt, usize::MAX);
            assert_eq!(table.is_some(), dt.size <= 2);
            for table in [None, table.as_ref()] {
                let mut out = vec![-1.0f32; want.len()];
                assert_eq!(u.row(dt, table, bytes, 1, &mut out), count, "{dt:?} by {} {} {:?}", u.scale, u.offset, u.valid);
                assert!(out.iter().zip(&want).all(|(a, (b, _))| a.to_bits() == b.to_bits()), "{dt:?} by {} {}", u.scale, u.offset);
                // Every third value, and past the end nothing changes.
                let mut out = vec![-1.0f32; want.len()];
                u.row(dt, table, bytes, 3, &mut out);
                let spaced = want.iter().step_by(3).map(|(f, _)| *f).chain(std::iter::repeat(-1.0));
                assert!(out.iter().zip(spaced).all(|(a, b)| a.to_bits() == b.to_bits()), "{dt:?} spaced");
            }
        }
    }

    #[test]
    fn every_small_value_becomes_what_it_did() {
        let all: Vec<u8> = (0..=u16::MAX).flat_map(u16::to_le_bytes).collect();
        for little in [true, false] {
            for kind in [Kind::Int, Kind::UInt, Kind::Float] {
                check(DType { kind, size: 2, little }, &all);
            }
            for kind in [Kind::Int, Kind::UInt, Kind::Bool] {
                check(DType { kind, size: 1, little }, &(0..=u8::MAX).collect::<Vec<_>>());
            }
        }
    }

    #[test]
    fn wide_values_become_what_they_did() {
        // Bits spread over each type's range, and the ones at its edges.
        let mut x = 0x9e37_79b9_7f4a_7c15u64;
        let mut bits: Vec<u64> = (0..5000)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                x
            })
            .collect();
        bits.extend([0, 1, 1 << 63, u64::MAX, (1 << 24) + 1, (1 << 53) + 1, u64::from(255f32.to_bits()), u64::from((-3000f32).to_bits())]);
        bits.extend([0x7f80_0000u64, 0xff80_0000, 0x7fc0_0001, 0x8000_0000, 1.0f64.to_bits(), f64::NAN.to_bits(), f64::INFINITY.to_bits()]);
        bits.extend([(-3000i64) as u64, 65535, 255]);
        for little in [true, false] {
            for kind in [Kind::Int, Kind::UInt, Kind::Float] {
                for size in [4, 8] {
                    let bytes: Vec<u8> = bits
                        .iter()
                        .flat_map(|b| {
                            let mut b = b.to_le_bytes()[..size].to_vec();
                            if !little {
                                b.reverse();
                            }
                            b
                        })
                        .collect();
                    check(DType { kind, size, little }, &bytes);
                }
            }
        }
    }

    #[test]
    fn the_first_item_that_fails_gives_the_error() {
        for threads in [1, 4] {
            let out = each(0..100, threads, |i| if i >= 20 { Err(super::super::bad(format!("item {i}"))) } else { Ok(i) });
            assert!(out.unwrap_err().to_string().contains("item 20"));
            assert_eq!(each(0..100, threads, |i| Ok(i * 2)).unwrap(), (0..100).map(|i| i * 2).collect::<Vec<_>>());
        }
    }
}
