//! The inverse wavelet transforms (T.800 Annex F) over a window of a resolution.
//!
//! A window is widened by [`Kernel::MARGIN`] samples, transformed as if it were the whole
//! resolution, and only its inside used: the edges the widening adds reach no further than that.
//! Rows run through the vertical lifting steps as soon as their neighbours are ready, whole rows
//! at a time, so the compiler vectorizes them and few rows are in the cache at once.

use crate::read::{Rect, ceil_shift};
use crate::{Error, Result};

/// Samples of a rectangle, row by row.
#[derive(Debug, Clone, Default)]
pub(crate) struct Grid<T> {
    pub rect: Rect,
    pub data: Vec<T>,
}

impl<T: Copy + Default> Grid<T> {
    pub fn new(rect: Rect) -> Result<Self> {
        let n = rect.width().checked_mul(rect.height()).ok_or_else(too_large)?;
        let mut data = Vec::new();
        data.try_reserve_exact(n).map_err(|_| too_large())?;
        data.resize(n, T::default());
        Ok(Self { rect, data })
    }

    /// The samples `x0..x1` of row `y`; empty when they aren't all held.
    #[inline]
    pub fn row(&self, y: i64, x0: i64, x1: i64) -> &[T] {
        self.range(y, x0, x1).and_then(|r| self.data.get(r)).unwrap_or_default()
    }

    #[inline]
    pub fn row_mut(&mut self, y: i64, x0: i64, x1: i64) -> &mut [T] {
        match self.range(y, x0, x1) {
            Some(r) => self.data.get_mut(r).unwrap_or_default(),
            None => &mut [],
        }
    }

    fn range(&self, y: i64, x0: i64, x1: i64) -> Option<std::ops::Range<usize>> {
        let r = &self.rect;
        if y < r.y0 || y >= r.y1 || x0 < r.x0 || x1 > r.x1 || x1 < x0 {
            return None;
        }
        let from = (y - r.y0) as usize * r.width() + (x0 - r.x0) as usize;
        Some(from..from + (x1 - x0) as usize)
    }
}

fn too_large() -> Error {
    Error::TooLarge("the window needs more memory than there is".into())
}

/// The part of a resolution to compute for a window of it, and the parts of the four bands below
/// that takes: LL, HL, LH, HH.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Support {
    pub wide: Rect,
    pub bands: [Rect; 4],
}

pub(crate) fn support(window: Rect, resolution: Rect, margin: i64) -> Support {
    let w = &window;
    let wide = Rect::new(w.x0 - margin, w.y0 - margin, w.x1 + margin, w.y1 + margin).intersect(&resolution);
    let low = |v: i64| ceil_shift(v, 1);
    let high = |v: i64| v >> 1;
    let r = &wide;
    Support {
        wide,
        bands: [
            Rect::new(low(r.x0), low(r.y0), low(r.x1), low(r.y1)),
            Rect::new(high(r.x0), low(r.y0), high(r.x1), low(r.y1)),
            Rect::new(low(r.x0), high(r.y0), low(r.x1), high(r.y1)),
            Rect::new(high(r.x0), high(r.y0), high(r.x1), high(r.y1)),
        ],
    }
}

/// A wavelet: how a sample changes by its two neighbours at each lifting step.
pub(crate) trait Kernel {
    type Sample: Copy + Default + Send + Sync + 'static;
    /// How far a wrong sample reaches.
    const MARGIN: i64;
    /// Lifting steps; even ones change even samples.
    const STEPS: usize;
    fn lift(step: usize, row: &mut [Self::Sample], before: &[Self::Sample], after: &[Self::Sample]);
    /// Scales a band's samples before lifting.
    fn scale(high: bool, row: &mut [Self::Sample]);
    /// What becomes of a resolution one sample wide (or high) at an odd position.
    fn single(v: Self::Sample) -> Self::Sample;
}

/// The reversible 5/3 (F.3.8.2).
pub(crate) struct Reversible;

impl Kernel for Reversible {
    type Sample = i32;
    const MARGIN: i64 = 2;
    const STEPS: usize = 2;

    #[inline(always)]
    fn lift(step: usize, row: &mut [i32], before: &[i32], after: &[i32]) {
        let all = row.iter_mut().zip(before).zip(after);
        if step == 0 {
            for ((v, &a), &b) in all {
                *v = v.wrapping_sub(a.wrapping_add(b).wrapping_add(2) >> 2);
            }
        } else {
            for ((v, &a), &b) in all {
                *v = v.wrapping_add(a.wrapping_add(b) >> 1);
            }
        }
    }

    #[inline(always)]
    fn scale(_: bool, _: &mut [i32]) {}

    fn single(v: i32) -> i32 {
        // Odd only in files whose encoder didn't double it; OpenJPEG rounds those towards 0.
        v / 2
    }
}

/// The irreversible 9/7 (F.3.8.1, Table F.4).
pub(crate) struct Irreversible;

const LIFT: [f32; 4] = [0.443_506_852_f64 as f32, 0.882_911_075_f64 as f32, -0.052_980_118_f64 as f32, -1.586_134_342_f64 as f32];
const K: f32 = 1.230_174_105_f64 as f32;
/// 1/K to 13 bits (13318 / 2^14). The standard says 0.812 893 1; this 0.003 % off is what the
/// results of OpenJPEG fit, so lossy files read the same in both.
const INVERSE_K: f32 = 13318.0 / 16384.0;

impl Kernel for Irreversible {
    type Sample = f32;
    const MARGIN: i64 = 4;
    const STEPS: usize = 4;

    #[inline(always)]
    fn lift(step: usize, row: &mut [f32], before: &[f32], after: &[f32]) {
        let k = LIFT[step & 3];
        for ((v, &a), &b) in row.iter_mut().zip(before).zip(after) {
            *v -= k * (a + b);
        }
    }

    #[inline(always)]
    fn scale(high: bool, row: &mut [f32]) {
        let k = if high { INVERSE_K } else { K };
        for v in row {
            *v *= k;
        }
    }

    fn single(v: f32) -> f32 {
        v * 0.5
    }
}

/// One row's working memory: the low and high samples, each with one more at both ends.
struct Lines<T> {
    low: Vec<T>,
    high: Vec<T>,
}

/// Puts a row together from its low and high halves; `x0` is the first sample's position.
#[inline]
fn horizontal<K: Kernel>(out: &mut [K::Sample], x0: i64, low: &[K::Sample], high: &[K::Sample], lines: &mut Lines<K::Sample>) {
    let odd = (x0 & 1) as usize;
    if out.len() == 1 {
        if let Some(v) = out.first_mut() {
            *v = if odd == 0 { low.first().copied().unwrap_or_default() } else { K::single(high.first().copied().unwrap_or_default()) };
        }
        return;
    }
    let (nl, nh) = (low.len(), high.len());
    let (Some(l), Some(h)) = (lines.low.get_mut(..nl + 2), lines.high.get_mut(..nh + 2)) else { return };
    let (Some(lm), Some(hm)) = (l.get_mut(1..=nl), h.get_mut(1..=nh)) else { return };
    lm.copy_from_slice(low);
    hm.copy_from_slice(high);
    K::scale(false, lm);
    K::scale(true, hm);
    for step in 0..K::STEPS {
        // Low sample n lies between high samples n-1 and n, or n and n+1 when the row starts odd;
        // high sample n between low samples n and n+1, or n-1 and n. Both ends mirror.
        let (row, other, n, shift) = if step % 2 == 0 { (&mut *l, &mut *h, nh, odd) } else { (&mut *h, &mut *l, nl, 1 - odd) };
        if let (Some(&a), Some(&b)) = (other.get(1), other.get(n)) {
            other[0] = a;
            other[n + 1] = b;
        }
        let end = row.len() - 1;
        let count = end - 1;
        if let (Some(row), Some(before), Some(after)) =
            (row.get_mut(1..end), other.get(shift..shift + count), other.get(shift + 1..shift + 1 + count))
        {
            K::lift(step, row, before, after);
        }
    }
    let (Some(l), Some(h)) = (l.get(1..=nl), h.get(1..=nh)) else { return };
    let (first, second, out) = if odd == 0 {
        (l, h, out)
    } else {
        let Some((v, rest)) = out.split_first_mut() else { return };
        let Some((&a, h)) = h.split_first() else { return };
        *v = a;
        (l, h, rest)
    };
    let (pairs, last) = out.as_chunks_mut::<2>();
    for ((p, &a), &b) in pairs.iter_mut().zip(first).zip(second) {
        *p = [a, b];
    }
    if let (Some(v), Some(&a)) = (last.first_mut(), first.get(second.len().min(first.len().wrapping_sub(1)))) {
        *v = a;
    }
}

/// Puts a window of a resolution together from the bands below it.
pub(crate) fn synthesize<K: Kernel>(s: &Support, bands: [&Grid<K::Sample>; 4]) -> Result<Grid<K::Sample>> {
    let mut out = Grid::<K::Sample>::new(s.wide)?;
    let (width, height) = (s.wide.width(), s.wide.height());
    if width == 0 || height == 0 {
        return Ok(out);
    }
    let half = width / 2 + 3;
    let mut lines = Lines { low: vec![Default::default(); half], high: vec![Default::default(); half] };
    let y0 = s.wide.y0;
    let [ll, hl, lh, hh] = bands;
    let [rl, rh, ..] = s.bands;
    let row = |out: &mut [K::Sample], y: i64, lines: &mut Lines<K::Sample>| {
        let n = y >> 1;
        let odd = y & 1 != 0;
        let (low, high) = if odd { (lh, hh) } else { (ll, hl) };
        horizontal::<K>(out, s.wide.x0, low.row(n, rl.x0, rl.x1), high.row(n, rh.x0, rh.x1), lines);
        if height > 1 {
            K::scale(odd, out);
        }
    };
    if height == 1 {
        row(&mut out.data, y0, &mut lines);
        if y0 & 1 != 0 {
            for v in &mut out.data {
                *v = K::single(*v);
            }
        }
        return Ok(out);
    }
    for i in 0..height + K::STEPS {
        if i < height
            && let Some(line) = out.data.get_mut(i * width..(i + 1) * width)
        {
            row(line, y0 + i as i64, &mut lines);
        }
        // Step `n` runs on row i-1-n, whose neighbours have both been through step n-1.
        for step in 0..K::STEPS {
            let Some(at) = (i).checked_sub(step + 1) else { break };
            if at >= height || (y0 + at as i64) & 1 != (step & 1) as i64 {
                continue;
            }
            vertical::<K>(&mut out.data, width, height, at, step);
        }
    }
    Ok(out)
}

#[inline]
fn vertical<K: Kernel>(data: &mut [K::Sample], width: usize, height: usize, at: usize, step: usize) {
    let (before, rest) = data.split_at_mut(at * width);
    let Some((row, after)) = rest.split_at_mut_checked(width) else { return };
    let up = before.len().checked_sub(width).and_then(|s| before.get(s..));
    let down = if at + 1 < height { after.get(..width) } else { None };
    // The edges mirror.
    match (up, down) {
        (Some(a), Some(b)) => K::lift(step, row, a, b),
        (Some(a), None) => K::lift(step, row, a, a),
        (None, Some(b)) => K::lift(step, row, b, b),
        (None, None) => {}
    }
}
