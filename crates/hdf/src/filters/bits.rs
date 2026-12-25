//! Reading bits, most significant first.

use super::bad;
use crate::Result;

pub(super) struct Bits<'a> {
    data: &'a [u8],
    at: usize,
    /// The next bits, from the top; those below `held` are zero or a peek at what follows.
    window: u64,
    held: u32,
    /// Zero bits handed out past the end of the data.
    past: u32,
}

impl<'a> Bits<'a> {
    pub(super) fn new(data: &'a [u8]) -> Self {
        Self { data, at: 0, window: 0, held: 0, past: 0 }
    }

    /// Tops the window up to at least 56 bits, with zeros past the end.
    #[inline(always)]
    fn refill(&mut self) {
        if let Some(next) = self.data.get(self.at..).and_then(|d| d.first_chunk::<8>()) {
            self.window |= u64::from_be_bytes(*next) >> self.held;
            let bytes = (63 - self.held) >> 3;
            self.at += bytes as usize;
            self.held += bytes << 3;
        } else {
            self.refill_end();
        }
    }

    #[cold]
    fn refill_end(&mut self) {
        // The window may hold a peek past `held`; what is added is the same bits.
        while self.held <= 56 {
            let byte = self.data.get(self.at).copied();
            if byte.is_some() {
                self.at += 1;
            } else {
                self.past = self.past.saturating_add(8);
            }
            self.window |= u64::from(byte.unwrap_or(0)) << (56 - self.held);
            self.held += 8;
        }
    }

    /// `n` bits, at most 56. Past the end they are zeros, which [`check`](Self::check) reports.
    #[inline(always)]
    pub(super) fn take(&mut self, n: u32) -> u64 {
        debug_assert!(n <= 56);
        if n == 0 {
            return 0;
        }
        if self.held < n {
            self.refill();
        }
        let v = self.window >> (64 - n);
        self.window <<= n;
        self.held -= n;
        v
    }

    /// The next `n` bits, 1 to 56, left where they are.
    #[inline(always)]
    pub(super) fn peek(&mut self, n: u32) -> u64 {
        if self.held < n {
            self.refill();
        }
        self.window >> (64 - n)
    }

    /// The number of ones before the next zero, which is taken too; `None` past `max` of them.
    pub(super) fn ones(&mut self, max: u32) -> Option<u32> {
        (0..=max).find(|_| self.take(1) == 0)
    }

    /// `n` bits, at most 64.
    #[inline(always)]
    pub(super) fn take_wide(&mut self, n: u32) -> u64 {
        if n <= 32 {
            self.take(n)
        } else {
            let high = self.take(n - 32);
            (high << 32) | self.take(32)
        }
    }

    /// The number of zeros before the next one, which is taken too; `None` past `max` of them or
    /// at the end of the data.
    #[inline(always)]
    pub(super) fn zeros(&mut self, max: u32) -> Option<u32> {
        let mut count = 0u32;
        loop {
            if self.held == 0 {
                self.refill();
            }
            let n = self.window.leading_zeros();
            if n < self.held {
                self.window = (self.window << n) << 1;
                self.held -= n + 1;
                count += n;
                return (count <= max).then_some(count);
            }
            count += self.held;
            self.window = 0;
            self.held = 0;
            if count > max || self.past > 0 {
                return None;
            }
        }
    }

    /// An error if more bits were taken than the data holds.
    pub(super) fn check(&self) -> Result<()> {
        if self.past > self.held { Err(bad("it ends early")) } else { Ok(()) }
    }
}
