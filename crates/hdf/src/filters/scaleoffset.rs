//! The scale-offset filter: numbers stored as their difference from the chunk's least value, in
//! as few bits as the largest difference takes.
//!
//! Parameters: scale type (0 decimal digits of a float, 1 the unused "E" scaling, 2 integer),
//! scale factor, element count, class (0 integer, 1 float), size, sign, byte order, whether a
//! fill value is defined, and the fill value in 32-bit pieces. A chunk starts with the number of
//! bits (4 bytes), the width of the least value (1 byte) and the least value; the packed bits
//! start at byte 21.

use super::bits::Bits;
use super::{bad, buffer, too_large, u32_le};
use crate::{Error, Result};

const HEADER: usize = 21;

pub(super) fn decode(client: &[u32], input: &[u8], limit: usize) -> Result<Vec<u8>> {
    let param = |i: usize| client.get(i).copied().ok_or_else(|| bad("the scale-offset filter's parameters end early"));
    let scale_type = param(0)?;
    let scale = param(1)? as i32;
    let count = param(2)? as usize;
    let float = match param(3)? {
        0 => false,
        1 => true,
        _ => return Err(bad("the scale-offset filter names an unknown type class")),
    };
    let size = param(4)? as usize;
    let big_endian = param(6)? == 1;
    let fill = (param(7)? != 0).then(|| {
        let part = |i: usize| u64::from(client.get(i).copied().unwrap_or(0));
        part(8) | (part(9) << 32)
    });
    if !matches!(size, 1 | 2 | 4 | 8) || (float && size < 4) {
        return Err(bad("the scale-offset filter names a type of an unusual size"));
    }
    if float && scale_type != 0 {
        return Err(Error::Unsupported("chunks packed with scale-offset's E scaling".into()));
    }
    let len = count.checked_mul(size).ok_or_else(|| too_large(limit))?;
    let full = size as u32 * 8;

    let bits = u32_le(input, 0).ok_or_else(|| bad("it ends early"))?;
    let width = input.get(4).copied().ok_or_else(|| bad("it ends early"))?;
    let mut least = [0u8; 8];
    let width = usize::from(width).min(8);
    let stored = input.get(5..5 + width).ok_or_else(|| bad("it ends early"))?;
    for (l, s) in least.iter_mut().zip(stored) {
        *l = *s;
    }
    let least = u64::from_le_bytes(least);
    if bits > full {
        return Err(bad("its scale-offset values are wider than their type"));
    }
    let mut out = buffer(len, limit)?;
    let packed = input.get(HEADER..).unwrap_or_default();
    if bits == full {
        // Nothing would have been saved: the values follow whole, in the byte order of the
        // machine that wrote them, which files don't say and has long been little-endian.
        let whole = packed.get(..len).ok_or_else(|| bad("it ends early"))?;
        out.copy_from_slice(whole);
        if big_endian {
            out.chunks_exact_mut(size).for_each(<[u8]>::reverse);
        }
        return Ok(out);
    }
    // The largest code stands for the fill value.
    let fill = fill.filter(|_| bits > 0).map(|v| ((1u64 << bits) - 1, v));
    let mut reader = Bits::new(packed);
    match (size, float) {
        (1, _) => unpack(&mut out, &mut reader, bits, |v| [int(v, least, fill) as u8]),
        (2, _) => unpack(&mut out, &mut reader, bits, |v| order((int(v, least, fill) as u16).to_le_bytes(), big_endian)),
        (4, false) => unpack(&mut out, &mut reader, bits, |v| order((int(v, least, fill) as u32).to_le_bytes(), big_endian)),
        (8, false) => unpack(&mut out, &mut reader, bits, |v| order(int(v, least, fill).to_le_bytes(), big_endian)),
        (4, true) => {
            let least = f32::from_bits(least as u32);
            let scale = power(scale) as f32;
            unpack(&mut out, &mut reader, bits, |v| {
                let n = match fill {
                    Some((code, fill)) if v == code => fill as u32,
                    // In single precision, with the code as a signed integer of the type's width.
                    _ => (v as u32 as i32 as f32 / scale + least).to_bits(),
                };
                order(n.to_le_bytes(), big_endian)
            });
        }
        _ => {
            let least = f64::from_bits(least);
            let scale = power(scale);
            unpack(&mut out, &mut reader, bits, |v| {
                let n = match fill {
                    Some((code, fill)) if v == code => fill,
                    _ => (v as i64 as f64 / scale + least).to_bits(),
                };
                order(n.to_le_bytes(), big_endian)
            });
        }
    }
    reader.check()?;
    Ok(out)
}

#[inline(always)]
fn int(v: u64, least: u64, fill: Option<(u64, u64)>) -> u64 {
    match fill {
        Some((code, fill)) if v == code => fill,
        _ => v.wrapping_add(least),
    }
}

#[inline(always)]
fn unpack<const N: usize>(out: &mut [u8], reader: &mut Bits, bits: u32, value: impl Fn(u64) -> [u8; N]) {
    for dest in out.as_chunks_mut::<N>().0 {
        *dest = value(reader.take_wide(bits));
    }
}

#[inline(always)]
fn order<const N: usize>(mut bytes: [u8; N], big_endian: bool) -> [u8; N] {
    if big_endian {
        bytes.reverse();
    }
    bytes
}

/// 10 to the power of `n`; exact, or correctly rounded, as far as real scale factors go.
fn power(n: i32) -> f64 {
    let whole = 10f64.powi(n.unsigned_abs().min(400) as i32);
    if n < 0 { 1.0 / whole } else { whole }
}
