//! The arithmetic (MQ) decoder (T.800 Annex C) and the raw bit reader of bypassed passes.
//!
//! The usual case, a likely symbol that needs no renormalization, costs one subtraction and one
//! test: `gap` is how far both the code register is above the interval's split and the interval
//! above its renormalization limit, whichever is nearer (Taubman & Marcellin, "JPEG2000: Image
//! Compression Fundamentals", 17.1.1).

/// Probability states (Table C.2): estimate, next after a likely and an unlikely symbol, and
/// whether an unlikely one swaps the likely symbol.
const STATES: [(u16, u8, u8, bool); 47] = [
    (0x5601, 1, 1, true),
    (0x3401, 2, 6, false),
    (0x1801, 3, 9, false),
    (0x0ac1, 4, 12, false),
    (0x0521, 5, 29, false),
    (0x0221, 38, 33, false),
    (0x5601, 7, 6, true),
    (0x5401, 8, 14, false),
    (0x4801, 9, 14, false),
    (0x3801, 10, 14, false),
    (0x3001, 11, 17, false),
    (0x2401, 12, 18, false),
    (0x1c01, 13, 20, false),
    (0x1601, 29, 21, false),
    (0x5601, 15, 14, true),
    (0x5401, 16, 14, false),
    (0x5101, 17, 15, false),
    (0x4801, 18, 16, false),
    (0x3801, 19, 17, false),
    (0x3401, 20, 18, false),
    (0x3001, 21, 19, false),
    (0x2801, 22, 19, false),
    (0x2401, 23, 20, false),
    (0x2201, 24, 21, false),
    (0x1c01, 25, 22, false),
    (0x1801, 26, 23, false),
    (0x1601, 27, 24, false),
    (0x1401, 28, 25, false),
    (0x1201, 29, 26, false),
    (0x1101, 30, 27, false),
    (0x0ac1, 31, 28, false),
    (0x09c1, 32, 29, false),
    (0x08a1, 33, 30, false),
    (0x0521, 34, 31, false),
    (0x0441, 35, 32, false),
    (0x02a1, 36, 33, false),
    (0x0221, 37, 34, false),
    (0x0141, 38, 35, false),
    (0x0111, 39, 36, false),
    (0x0085, 40, 37, false),
    (0x0049, 41, 38, false),
    (0x0025, 42, 39, false),
    (0x0015, 43, 40, false),
    (0x0009, 44, 41, false),
    (0x0005, 45, 42, false),
    (0x0001, 45, 43, false),
    (0x5601, 46, 46, false),
];

/// A context: its estimate in the top half, its state and likely symbol (bit 0) below.
pub(crate) type Context = u32;

const fn context(state: usize, mps: u32) -> Context {
    ((STATES[state].0 as u32) << 16) | ((state as u32) << 1) | mps
}

/// The context after a likely (0..128) or an unlikely (128..256) symbol.
const NEXT: [Context; 256] = {
    let mut t = [0; 256];
    let mut i = 0;
    while i < 47 {
        let (_, likely, unlikely, swap) = STATES[i];
        let mut mps = 0;
        while mps < 2 {
            t[i * 2 + mps] = context(likely as usize, mps as u32);
            t[128 + i * 2 + mps] = context(unlikely as usize, mps as u32 ^ swap as u32);
            mps += 1;
        }
        i += 1;
    }
    t
};

/// Context labels: 0..9 significance, 9..14 sign, 14..17 refinement, then run and uniform.
pub(crate) const RUN: usize = 17;
pub(crate) const UNIFORM: usize = 18;
/// 19 are used; 32 lets a masked index skip its bounds check.
pub(crate) type Contexts = [Context; 32];

pub(crate) const INITIAL: Contexts = {
    let mut t = [context(0, 0); 32];
    t[0] = context(4, 0);
    t[RUN] = context(3, 0);
    t[UNIFORM] = context(46, 0);
    t
};

#[derive(Clone, Copy)]
pub(crate) struct Mq<'a> {
    data: &'a [u8],
    at: usize,
    gap: u32,
    /// The interval and code registers, less `gap`, scaled by 2^16.
    interval: u32,
    code: u32,
    count: u32,
}

impl<'a> Mq<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        let mut mq = Self { data, at: 0, gap: 0, interval: 0, code: 0, count: 0 };
        let mut c = u32::from(mq.byte(0)) << 16;
        mq.fill(&mut c);
        c <<= 7;
        mq.count -= 7;
        mq.sync(0x8000_0000, c);
        mq
    }

    /// Past the segment's end the decoder reads 1 bits (C.3.4).
    #[inline(always)]
    fn byte(&self, at: usize) -> u8 {
        self.data.get(at).copied().unwrap_or(0xff)
    }

    /// Whether every byte has been read, and more asked for.
    pub fn is_past_end(&self) -> bool {
        self.at >= self.data.len()
    }

    /// BYTEIN.
    #[inline(always)]
    fn fill(&mut self, c: &mut u32) {
        let next = u32::from(self.byte(self.at + 1));
        if self.byte(self.at) == 0xff {
            if next > 0x8f {
                *c = c.wrapping_add(0xff00);
                self.count = 8;
            } else {
                self.at += 1;
                *c = c.wrapping_add(next << 9);
                self.count = 7;
            }
        } else {
            self.at += 1;
            *c = c.wrapping_add(next << 8);
            self.count = 8;
        }
    }

    #[inline(always)]
    fn sync(&mut self, a: u32, c: u32) {
        self.gap = c.min(a.wrapping_sub(0x8000_0000));
        self.interval = a.wrapping_sub(self.gap);
        self.code = c.wrapping_sub(self.gap);
    }

    /// One symbol.
    #[inline(always)]
    pub fn decode(&mut self, cx: &mut Context) -> u32 {
        let state = *cx;
        self.gap = self.gap.wrapping_sub(state & 0xffff_0000);
        if self.gap as i32 >= 0 {
            return state & 1;
        }
        self.slow(cx, state)
    }

    #[inline(always)]
    fn slow(&mut self, cx: &mut Context, state: u32) -> u32 {
        let q = state & 0xffff_0000;
        let mut a = self.interval.wrapping_add(self.gap);
        let mut c = self.code.wrapping_add(self.gap).wrapping_add(q);
        // Unlikely: the code is in the lower part, or in the upper one while that is the smaller.
        let lower = c < q;
        let unlikely = lower != (a < q);
        if lower {
            a = q;
        } else {
            c = c.wrapping_sub(q);
        }
        let i = (state & 0x7f) | (u32::from(unlikely) << 7);
        *cx = NEXT[(i & 0xff) as usize];
        let mut n = a.leading_zeros();
        a <<= n & 31;
        while n > self.count {
            c <<= self.count;
            n -= self.count;
            self.fill(&mut c);
        }
        c <<= n;
        self.count -= n;
        self.sync(a, c);
        (state & 1) ^ u32::from(unlikely)
    }
}

/// The bits of a pass that bypasses the arithmetic coder (D.6).
#[derive(Clone, Copy)]
pub(crate) struct Raw<'a> {
    data: &'a [u8],
    at: usize,
    byte: u32,
    left: u32,
}

impl<'a> Raw<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self { data, at: 0, byte: 0, left: 0 }
    }

    #[inline]
    pub fn bit(&mut self) -> u32 {
        if self.left == 0 {
            self.left = if self.byte == 0xff { 7 } else { 8 };
            self.byte = self.data.get(self.at).copied().map_or(0xff, u32::from);
            self.at += 1;
        }
        self.left -= 1;
        (self.byte >> self.left) & 1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The test sequence of T.88 H.2, which the same decoder reads: 256 bits in one context.
    #[test]
    fn the_standards_test_sequence_decodes() {
        let coded = [
            0x84, 0xc7, 0x3b, 0xfc, 0xe1, 0xa1, 0x43, 0x04, 0x02, 0x20, 0x00, 0x00, 0x41, 0x0d, 0xbb, 0x86, 0xf4, 0x31, 0x7f, 0xff, 0x88,
            0xff, 0x37, 0x47, 0x1a, 0xdb, 0x6a, 0xdf, 0xff, 0xac,
        ];
        let want: [u8; 32] = [
            0x00, 0x02, 0x00, 0x51, 0x00, 0x00, 0x00, 0xc0, 0x03, 0x52, 0x87, 0x2a, 0xaa, 0xaa, 0xaa, 0xaa, 0x82, 0xc0, 0x20, 0x00, 0xfc,
            0xd7, 0x9e, 0xf6, 0xbf, 0x7f, 0xed, 0x90, 0x4f, 0x46, 0xa3, 0xbf,
        ];
        let mut mq = Mq::new(&coded);
        let mut cx = context(0, 0);
        let got: Vec<u8> = (0..32).map(|_| (0..8).fold(0, |v, _| (v << 1) | mq.decode(&mut cx) as u8)).collect();
        assert_eq!(got, want);
    }
}
