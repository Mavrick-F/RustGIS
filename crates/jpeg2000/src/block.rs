//! Code-block decoding (T.800 Annex D): three passes a bit-plane over stripes of four rows.
//!
//! Each column of a stripe has one flag word with everything its four samples' contexts need: the
//! significance of the 3 by 6 samples around them (bits 0 to 17, row by row), the signs of the
//! column with the sample above and below it (18 to 23), which samples were refined before (24 to
//! 27), and which this bit-plane's earlier passes coded (28 to 31).

use crate::header::{BYPASS, CAUSAL, RESET, SEGSYM};
use crate::mq::{Contexts, INITIAL, Mq, RUN, Raw, UNIFORM};

const AROUND: u32 = 0x1ef;
const SELF: u32 = 0x10;
const SELVES: u32 = 0x2490;
const CODED: u32 = 0xf000_0000;

/// The significance context of a sample from the 3 by 3 significance bits around it (Table D.1),
/// for bands LL and LH, then HL, then HH.
static ZERO: [[u8; 512]; 3] = {
    let mut t = [[0; 512]; 3];
    let mut i = 0;
    while i < 512 {
        let h = ((i >> 3) & 1) + ((i >> 5) & 1);
        let v = ((i >> 1) & 1) + ((i >> 7) & 1);
        let d = (i & 1) + ((i >> 2) & 1) + ((i >> 6) & 1) + ((i >> 8) & 1);
        t[0][i] = side(h, v, d);
        t[1][i] = side(v, h, d);
        t[2][i] = diagonal(h + v, d);
        i += 1;
    }
    t
};

const fn side(h: usize, v: usize, d: usize) -> u8 {
    match (h, v, d) {
        (2, _, _) => 8,
        (1, 1.., _) => 7,
        (1, 0, 1..) => 6,
        (1, 0, 0) => 5,
        (0, 2, _) => 4,
        (0, 1, _) => 3,
        (0, 0, 2..) => 2,
        (0, 0, 1) => 1,
        _ => 0,
    }
}

const fn diagonal(hv: usize, d: usize) -> u8 {
    match (d, hv) {
        (3.., _) => 8,
        (2, 1..) => 7,
        (2, 0) => 6,
        (1, 2..) => 5,
        (1, 1) => 4,
        (1, 0) => 3,
        (0, 2..) => 2,
        (0, 1) => 1,
        _ => 0,
    }
}

/// The sign context (Tables D.2 and D.3) and, in bit 7, the flip. The index has the
/// significance of the samples above, left, right and below in bits 1, 3, 5 and 7, and their
/// signs in bits 0, 4, 6 and 2, as the flag words give them.
static SIGN: [u8; 256] = {
    let mut t = [0; 256];
    let mut i = 0;
    while i < 256 {
        let v = part(i, 1, 0) + part(i, 7, 2);
        let h = part(i, 3, 4) + part(i, 5, 6);
        t[i] = match (h.signum(), v.signum()) {
            (1, 1) => 13,
            (1, 0) => 12,
            (1, -1) => 11,
            (0, 1) => 10,
            (0, 0) => 9,
            (0, -1) => 10 | 128,
            (-1, 1) => 11 | 128,
            (-1, 0) => 12 | 128,
            _ => 13 | 128,
        };
        i += 1;
    }
    t
};

const fn part(i: usize, significant: u32, negative: u32) -> i32 {
    if (i >> significant) & 1 == 0 {
        0
    } else if (i >> negative) & 1 == 0 {
        1
    } else {
        -1
    }
}

/// A decoded sample: its magnitude times two, with half of the last bit-plane decoded added, and
/// its sign in the top bit.
pub(crate) trait Word: Copy + Default + Send + 'static {
    /// The most significant bit-planes it holds.
    const PLANES: u32;
    /// A sample found significant in bit-plane `p`.
    fn found(p: u32, negative: u32) -> Self;
    /// Refines by `bit` in bit-plane `p`.
    fn refine(self, p: u32, bit: u32) -> Self;
    /// The doubled magnitude and the sign.
    fn split(self) -> (u64, bool);
    /// The value, the added half dropped.
    fn whole(self) -> i32;
    /// Twice the value.
    fn real(self) -> f32;
}

impl Word for u32 {
    const PLANES: u32 = 30;
    #[inline(always)]
    fn found(p: u32, negative: u32) -> Self {
        (3 << (p & 31)) | (negative << 31)
    }
    #[inline(always)]
    fn refine(self, p: u32, bit: u32) -> Self {
        let half = 1u32 << (p & 31);
        self.wrapping_sub(half).wrapping_add((bit << 1) << (p & 31))
    }
    fn split(self) -> (u64, bool) {
        (u64::from(self & 0x7fff_ffff), self >> 31 != 0)
    }
    #[inline(always)]
    fn whole(self) -> i32 {
        let sign = self as i32 >> 31;
        (((self & 0x7fff_ffff) >> 1) as i32 ^ sign).wrapping_sub(sign)
    }
    #[inline(always)]
    fn real(self) -> f32 {
        let v = (self & 0x7fff_ffff) as i32 as f32;
        f32::from_bits(v.to_bits() | (self & 0x8000_0000))
    }
}

impl Word for u64 {
    const PLANES: u32 = 62;
    #[inline(always)]
    fn found(p: u32, negative: u32) -> Self {
        (3 << (p & 63)) | (u64::from(negative) << 63)
    }
    #[inline(always)]
    fn refine(self, p: u32, bit: u32) -> Self {
        let half = 1u64 << (p & 63);
        self.wrapping_sub(half).wrapping_add((u64::from(bit) << 1) << (p & 63))
    }
    fn split(self) -> (u64, bool) {
        (self & (u64::MAX >> 1), self >> 63 != 0)
    }
    fn whole(self) -> i32 {
        let (v, negative) = self.split();
        let v = (v >> 1).min(i32::MAX as u64) as i32;
        if negative { -v } else { v }
    }
    fn real(self) -> f32 {
        let (v, negative) = self.split();
        if negative { -(v as f32) } else { v as f32 }
    }
}

/// One codeword segment.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Segment {
    pub start: usize,
    pub end: usize,
    pub passes: u8,
}

/// Which band a block is in, for its contexts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Orient {
    Low = 0,
    HorizontalHigh = 1,
    Both = 2,
}

/// The working memory of one thread.
#[derive(Default)]
pub(crate) struct Decoder<W> {
    flags: Vec<u32>,
    samples: Vec<[W; 4]>,
    width: usize,
    height: usize,
}

/// The three rows of flags one stripe touches, and its samples.
struct Stripe<'a, W> {
    above: &'a mut [u32],
    flags: &'a mut [u32],
    below: &'a mut [u32],
    samples: &'a mut [[W; 4]],
}

impl<W: Word> Stripe<'_, W> {
    /// Marks sample `j` of column `c` (from 1) significant: its own word `f`, and its
    /// neighbours'.
    #[inline(always)]
    fn mark<const CAUSAL_: bool>(&mut self, f: &mut u32, c: usize, j: u32, negative: u32) {
        *f |= (SELF << (3 * j)) | (negative << (19 + j));
        if let Some([left, _, right]) = self.flags.get_mut(c - 1..c + 2).and_then(|s| <&mut [u32; 3]>::try_from(s).ok()) {
            *left |= 0x20 << (3 * j);
            *right |= 0x08 << (3 * j);
        }
        if j == 0 && !CAUSAL_ {
            if let Some([l, m, r]) = self.above.get_mut(c - 1..c + 2).and_then(|s| <&mut [u32; 3]>::try_from(s).ok()) {
                *l |= 1 << 17;
                *m |= (1 << 16) | (negative << 23);
                *r |= 1 << 15;
            }
        } else if j == 3
            && let Some([l, m, r]) = self.below.get_mut(c - 1..c + 2).and_then(|s| <&mut [u32; 3]>::try_from(s).ok())
        {
            *l |= 1 << 2;
            *m |= (1 << 1) | (negative << 18);
            *r |= 1;
        }
    }

    /// The index into [`SIGN`] of sample `j` of column `c`.
    #[inline(always)]
    fn sign_index(&self, f: u32, c: usize, j: u32) -> usize {
        let left = self.flags.get(c - 1).copied().unwrap_or(0);
        let right = self.flags.get(c + 1).copied().unwrap_or(0);
        (((f >> (3 * j)) & 0xaa) | ((f >> (18 + j)) & 5) | (((left >> (19 + j)) & 1) << 4) | (((right >> (19 + j)) & 1) << 6)) as usize
    }

    #[inline(always)]
    fn sign(&self, f: u32, c: usize, j: u32, mq: &mut Mq<'_>, cx: &mut Contexts) -> u32 {
        let e = SIGN[self.sign_index(f, c, j) & 255];
        mq.decode(&mut cx[usize::from(e & 31)]) ^ u32::from(e >> 7)
    }
}

impl<W: Word> Decoder<W> {
    /// Decodes a block of `width` by `height` samples whose most significant coded bit-plane is
    /// `planes - 1`. With `cut`, the data ends early: passes stop where it does. False when the segments hold more passes than there are bit-planes.
    pub fn decode(
        &mut self,
        (width, height): (usize, usize),
        orient: Orient,
        style: u8,
        planes: u32,
        data: &[u8],
        segments: &[Segment],
        cut: bool,
    ) -> bool {
        let stripes = height.div_ceil(4);
        let stride = width + 2;
        (self.width, self.height) = (width, height);
        self.flags.clear();
        self.flags.resize(stride * (stripes + 2), 0);
        self.samples.clear();
        self.samples.resize(width * stripes, [W::default(); 4]);
        let partial = height % 4;
        if partial > 0 {
            // Rows past the block's end count as coded already.
            let dead = CODED & (CODED << partial);
            let from = stride * stripes;
            if let Some(last) = self.flags.get_mut(from..from + stride) {
                last.fill(dead);
            }
        }
        if planes == 0 || planes > W::PLANES {
            return segments.is_empty();
        }
        let zero = &ZERO[orient as usize];
        let mut cx = INITIAL;
        let mut plane = planes - 1;
        // The first pass of the first bit-plane is a cleanup.
        let mut kind = 2;
        let mut pass = 0u32;
        for s in segments {
            let data = data.get(s.start..s.end).unwrap_or_default();
            let raw = style & BYPASS != 0 && pass >= 10 && kind != 2;
            if raw {
                let mut bits = Raw::new(data);
                for _ in 0..s.passes {
                    match kind {
                        0 if style & CAUSAL != 0 => self.significance_raw::<true>(plane, &mut bits),
                        0 => self.significance_raw::<false>(plane, &mut bits),
                        1 => self.refinement_raw(plane, &mut bits),
                        _ => return false,
                    }
                    kind += 1;
                    pass += 1;
                }
                continue;
            }
            let mut mq = Mq::new(data);
            for _ in 0..s.passes {
                match kind {
                    0 if style & CAUSAL != 0 => self.significance::<true>(plane, zero, &mut mq, &mut cx),
                    0 => self.significance::<false>(plane, zero, &mut mq, &mut cx),
                    1 => self.refinement(plane, &mut mq, &mut cx),
                    _ => {
                        if style & CAUSAL != 0 {
                            self.cleanup::<true>(plane, zero, &mut mq, &mut cx);
                        } else {
                            self.cleanup::<false>(plane, zero, &mut mq, &mut cx);
                        }
                        if style & SEGSYM != 0 {
                            for _ in 0..4 {
                                mq.decode(&mut cx[UNIFORM]);
                            }
                        }
                    }
                }
                pass += 1;
                if cut && mq.is_past_end() {
                    return true;
                }
                if style & RESET != 0 {
                    cx = INITIAL;
                }
                if kind == 2 {
                    kind = 0;
                    if plane == 0 {
                        return pass == segments.iter().map(|s| u32::from(s.passes)).sum::<u32>();
                    }
                    plane -= 1;
                } else {
                    kind += 1;
                }
            }
        }
        true
    }

    /// The decoded samples, by stripe and column.
    #[inline]
    pub fn stripes(&self) -> impl Iterator<Item = &[[W; 4]]> {
        self.samples.chunks_exact(self.width.max(1))
    }

    /// Runs `f` over the stripes from the top.
    #[inline(always)]
    fn each(&mut self, mut f: impl FnMut(Stripe<'_, W>)) {
        let stride = self.width + 2;
        let mut flags = self.flags.as_mut_slice();
        for samples in self.samples.chunks_exact_mut(self.width.max(1)) {
            let Some((above, rest)) = flags.split_at_mut_checked(stride) else { return };
            let Some((mid, rest)) = rest.split_at_mut_checked(stride) else { return };
            let Some(below) = rest.get_mut(..stride) else { return };
            f(Stripe { above, flags: mid, below, samples });
            flags = match flags.get_mut(stride..) {
                Some(f) => f,
                None => return,
            };
        }
    }

    fn significance<const CAUSAL_: bool>(&mut self, plane: u32, zero: &[u8; 512], mq: &mut Mq<'_>, contexts: &mut Contexts) {
        let (mut m, mut cx) = (*mq, *contexts);
        self.each(|mut s| {
            for i in 0..s.samples.len() {
                let c = i + 1;
                let mut f = s.flags[c];
                if f & 0x3ffff == 0 || f & SELVES == SELVES {
                    continue;
                }
                for j in 0..4u32 {
                    let near = f >> (3 * j);
                    if near & SELF != 0 || near & AROUND == 0 || f & (1 << (28 + j)) != 0 {
                        continue;
                    }
                    let label = zero[(near & AROUND) as usize];
                    if m.decode(&mut cx[usize::from(label & 31)]) != 0 {
                        let negative = s.sign(f, c, j, &mut m, &mut cx);
                        s.samples[i][j as usize & 3] = W::found(plane, negative);
                        s.mark::<CAUSAL_>(&mut f, c, j, negative);
                    }
                    f |= 1 << (28 + j);
                }
                s.flags[c] = f;
            }
        });
        (*mq, *contexts) = (m, cx);
    }

    fn refinement(&mut self, plane: u32, mq: &mut Mq<'_>, contexts: &mut Contexts) {
        let (mut m, mut cx) = (*mq, *contexts);
        self.each(|s| {
            for (f, samples) in s.flags.iter_mut().skip(1).zip(s.samples) {
                let word = *f;
                if word & SELVES == 0 {
                    continue;
                }
                let mut refined = 0;
                for j in 0..4u32 {
                    let near = word >> (3 * j);
                    if near & SELF == 0 || word & (1 << (28 + j)) != 0 {
                        continue;
                    }
                    let label = if word & (1 << (24 + j)) != 0 { 16 } else { 14 + usize::from(near & AROUND != 0) };
                    let bit = m.decode(&mut cx[label]);
                    let v = &mut samples[j as usize & 3];
                    *v = v.refine(plane, bit);
                    refined |= 1 << (24 + j);
                }
                *f = word | refined;
            }
        });
        (*mq, *contexts) = (m, cx);
    }

    fn cleanup<const CAUSAL_: bool>(&mut self, plane: u32, zero: &[u8; 512], mq: &mut Mq<'_>, contexts: &mut Contexts) {
        let (mut m, mut cx) = (*mq, *contexts);
        let dead = match self.height % 4 {
            0 => 0,
            n => CODED & (CODED << n),
        };
        let mut left = self.height.div_ceil(4);
        self.each(|mut s| {
            left -= 1;
            let dead = if left == 0 { dead } else { 0 };
            for i in 0..s.samples.len() {
                let c = i + 1;
                let mut f = s.flags[c];
                let mut from = 0;
                let mut found = false;
                if f == 0 {
                    if m.decode(&mut cx[RUN]) == 0 {
                        continue;
                    }
                    from = m.decode(&mut cx[UNIFORM]) << 1;
                    from |= m.decode(&mut cx[UNIFORM]);
                    found = true;
                }
                for j in from..4u32 {
                    let near = f >> (3 * j);
                    if !found {
                        if near & SELF != 0 || f & (1 << (28 + j)) != 0 {
                            continue;
                        }
                        let label = zero[(near & AROUND) as usize];
                        if m.decode(&mut cx[usize::from(label & 31)]) == 0 {
                            continue;
                        }
                    }
                    found = false;
                    let negative = s.sign(f, c, j, &mut m, &mut cx);
                    s.samples[i][j as usize & 3] = W::found(plane, negative);
                    s.mark::<CAUSAL_>(&mut f, c, j, negative);
                }
                s.flags[c] = (f & !CODED) | dead;
            }
        });
        (*mq, *contexts) = (m, cx);
    }

    fn significance_raw<const CAUSAL_: bool>(&mut self, plane: u32, bits: &mut Raw<'_>) {
        self.each(|mut s| {
            for i in 0..s.samples.len() {
                let c = i + 1;
                let mut f = s.flags[c];
                if f & 0x3ffff == 0 {
                    continue;
                }
                for j in 0..4u32 {
                    let near = f >> (3 * j);
                    if near & SELF != 0 || near & AROUND == 0 || f & (1 << (28 + j)) != 0 {
                        continue;
                    }
                    if bits.bit() != 0 {
                        let negative = bits.bit();
                        s.samples[i][j as usize & 3] = W::found(plane, negative);
                        s.mark::<CAUSAL_>(&mut f, c, j, negative);
                    }
                    f |= 1 << (28 + j);
                }
                s.flags[c] = f;
            }
        });
    }

    fn refinement_raw(&mut self, plane: u32, bits: &mut Raw<'_>) {
        self.each(|s| {
            for (f, samples) in s.flags.iter_mut().skip(1).zip(s.samples) {
                for j in 0..4u32 {
                    if (*f >> (3 * j)) & SELF == 0 || *f & (1 << (28 + j)) != 0 {
                        continue;
                    }
                    let v = &mut samples[j as usize & 3];
                    *v = v.refine(plane, bits.bit());
                    *f |= 1 << (24 + j);
                }
            }
        });
    }
}
