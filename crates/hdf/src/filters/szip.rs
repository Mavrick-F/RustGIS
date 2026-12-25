//! Szip: the adaptive entropy coder of CCSDS 121.0-B (extended Rice coding) in HDF5's framing.
//!
//! Parameters: option bits, pixels per block, bits per pixel and pixels per scanline. A chunk is
//! its unpacked size in 4 bytes, then one bit stream. Values of 32 and 64 bits are stored with
//! their first bytes, second bytes and so on apart, coded as 8-bit pixels. A scanline that
//! doesn't fill its last block is padded.

use super::bits::Bits;
use super::{bad, buffer, u32_le, unshuffle};
use crate::Result;

const MSB: u32 = 16;
/// Values are coded as differences from the one before.
const NEAREST_NEIGHBOUR: u32 = 32;
/// Blocks in the runs that a "rest of segment" code covers.
const SEGMENT: usize = 64;
const MAX_BLOCK: usize = 64;
const MAX_LINE: usize = 1 << 20;

pub(super) fn decode(client: &[u32], input: &[u8], limit: usize) -> Result<Vec<u8>> {
    let &[options, block, pixel_bits, line, ..] = client else {
        return Err(bad("the szip filter's parameters end early"));
    };
    let (block, line) = (block as usize, line as usize);
    if block == 0 || block > MAX_BLOCK || block % 2 == 1 || line == 0 || line > MAX_LINE {
        return Err(bad("the szip filter's block or line size is out of range"));
    }
    let (n, apart) = match pixel_bits {
        1..=24 => (pixel_bits, 1),
        32 => (8, 4),
        64 => (8, 8),
        _ => return Err(bad("the szip filter's pixel size is out of range")),
    };
    let len = u32_le(input, 0).ok_or_else(|| bad("it ends early"))? as usize;
    let mut out = buffer(len, limit)?;
    let mut coder = Coder {
        bits: Bits::new(input.get(4..).unwrap_or_default()),
        n,
        id_bits: if n <= 8 {
            3
        } else if n <= 16 {
            4
        } else {
            5
        },
        block,
        reference: options & NEAREST_NEIGHBOUR != 0,
    };
    let big_endian = options & MSB != 0;
    let pixel = if n <= 8 {
        1
    } else if n <= 16 {
        2
    } else {
        4
    };
    // One reference interval holds one scanline.
    let mut samples = vec![0u32; line.div_ceil(block) * block];
    let top = u32::MAX >> (32 - n);
    for row in out.chunks_mut(line.saturating_mul(pixel)) {
        coder.interval(&mut samples)?;
        if coder.reference {
            restore(&mut samples, top);
        }
        match pixel {
            1 => {
                for (d, &s) in row.iter_mut().zip(&samples) {
                    *d = s as u8;
                }
            }
            2 => {
                for (d, &s) in row.as_chunks_mut::<2>().0.iter_mut().zip(&samples) {
                    *d = if big_endian { (s as u16).to_be_bytes() } else { (s as u16).to_le_bytes() };
                }
            }
            _ => {
                for (d, &s) in row.as_chunks_mut::<4>().0.iter_mut().zip(&samples) {
                    *d = if big_endian { s.to_be_bytes() } else { s.to_le_bytes() };
                }
            }
        }
    }
    coder.bits.check()?;
    Ok(if apart > 1 { unshuffle(apart, &out) } else { out })
}

/// Turns coded differences back into values: the first is a value as it is, each of the rest the
/// folded difference from the one before.
fn restore(samples: &mut [u32], top: u32) {
    let mut iter = samples.iter_mut();
    let Some(first) = iter.next() else { return };
    let mut last = (*first).min(top);
    for s in iter {
        let d = *s;
        // The room on the nearer side of the last value: differences up to it alternate in sign,
        // and larger ones can only go the other way.
        let room = last.min(top - last);
        last = if d <= room.saturating_mul(2) {
            if d & 1 == 0 { last + d / 2 } else { last.wrapping_sub(d / 2 + 1) }
        } else if room == last {
            d.min(top)
        } else {
            top - d.min(top)
        };
        *s = last;
    }
}

struct Coder<'a> {
    bits: Bits<'a>,
    /// Bits per sample.
    n: u32,
    id_bits: u32,
    block: usize,
    reference: bool,
}

impl Coder<'_> {
    /// Reads one reference interval, `samples` long, a whole number of blocks.
    fn interval(&mut self, samples: &mut [u32]) -> Result<()> {
        let damaged = || bad("its szip codes are not valid");
        let raw = (1u32 << self.id_bits) - 1;
        let blocks = samples.len() / self.block;
        let mut b = 0;
        while b < blocks {
            let start = b * self.block;
            // The first sample of the interval is stored whole, after the block's option.
            let whole = usize::from(self.reference && b == 0);
            let id = self.bits.take(self.id_bits) as u32;
            if id == 0 {
                let second_extension = self.bits.take(1) == 1;
                let reference = if whole == 1 { self.bits.take(self.n) as u32 } else { 0 };
                if second_extension {
                    let block = samples.get_mut(start..start + self.block).ok_or_else(damaged)?;
                    self.pairs(block, whole).ok_or_else(damaged)?;
                    b += 1;
                } else {
                    // A run of blocks of zeros: 1 to 4, the rest of the segment, then 5 and up.
                    let run = match self.bits.zeros(SEGMENT as u32 + 1).ok_or_else(damaged)? as usize {
                        z @ 0..=3 => z + 1,
                        4 => (SEGMENT - b % SEGMENT).min(blocks - b),
                        z => z,
                    };
                    let end = start + run * self.block;
                    samples.get_mut(start..end).ok_or_else(damaged)?.fill(0);
                    b += run;
                }
                if whole == 1
                    && let Some(s) = samples.get_mut(start)
                {
                    *s = reference;
                }
                continue;
            }
            let block = samples.get_mut(start..start + self.block).ok_or_else(damaged)?;
            if id == raw {
                for s in block {
                    *s = self.bits.take(self.n) as u32;
                }
            } else {
                let k = id - 1;
                if k >= self.n {
                    return Err(damaged());
                }
                let (first, rest) = block.split_at_mut(whole);
                for s in first {
                    *s = self.bits.take(self.n) as u32;
                }
                let most = (u32::MAX >> (32 - self.n)) >> k;
                for s in rest.iter_mut() {
                    *s = self.bits.zeros(most).ok_or_else(damaged)? << k;
                }
                if k > 0 {
                    for s in rest {
                        *s |= self.bits.take(k) as u32;
                    }
                }
            }
            b += 1;
        }
        self.bits.check()
    }

    /// A block of small values, coded two at a time: a pair (a, b) as (a+b)(a+b+1)/2 + b.
    fn pairs(&mut self, block: &mut [u32], whole: usize) -> Option<()> {
        let mut skip = whole == 1;
        for pair in block.as_chunks_mut::<2>().0 {
            let code = self.bits.zeros(4096)?;
            let mut sum = 0u32;
            while (sum + 1) * (sum + 2) / 2 <= code {
                sum += 1;
            }
            let b = code - sum * (sum + 1) / 2;
            let [first, second] = pair;
            // The reference sample stands where the first value of its pair would.
            if !skip {
                *first = sum - b;
            }
            *second = b;
            skip = false;
        }
        Some(())
    }
}
