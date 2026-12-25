//! The n-bit filter: values stored without their padding bits, one after another.
//!
//! The parameters are the number of them, whether the chunk was left as it was, the number of
//! elements, then the element's type as a tree: a class, the size and, for a number, its byte
//! order, precision and bit offset; for an array its base type; for a compound its members.

use super::bits::Bits;
use super::{bad, buffer, too_large};
use crate::{Error, Result};

const ATOMIC: u32 = 1;
const ARRAY: u32 = 2;
const COMPOUND: u32 = 3;
const NO_OP: u32 = 4;
const MAX_DEPTH: usize = 32;
const MAX_FIELDS: usize = 1 << 20;

/// A number, or bytes kept whole, somewhere in an element.
#[derive(Clone, Copy)]
struct Field {
    at: usize,
    size: usize,
    big_endian: bool,
    precision: u32,
    offset: u32,
    raw: bool,
}

struct Params<'a> {
    rest: std::slice::Iter<'a, u32>,
}

impl Params<'_> {
    fn next(&mut self) -> Result<usize> {
        self.rest.next().map(|&v| v as usize).ok_or_else(|| bad("the n-bit filter's parameters end early"))
    }
}

fn fields(params: &mut Params, at: usize, room: usize, depth: usize, out: &mut Vec<Field>) -> Result<usize> {
    if depth > MAX_DEPTH {
        return Err(bad("the n-bit filter's type is nested too deeply"));
    }
    let class = params.next()? as u32;
    let size = params.next()?;
    if size == 0 || size > room {
        return Err(bad("the n-bit filter's type doesn't fit its element"));
    }
    if out.len() >= MAX_FIELDS {
        return Err(Error::TooLarge("an n-bit element has too many parts".into()));
    }
    match class {
        ATOMIC => {
            let order = params.next()?;
            let precision = params.next()?;
            let offset = params.next()?;
            if order > 1 {
                return Err(Error::Unsupported("n-bit chunks in VAX byte order".into()));
            }
            let bits = size.saturating_mul(8);
            if precision == 0 || precision.saturating_add(offset) > bits {
                return Err(bad("the n-bit filter's precision doesn't fit its type"));
            }
            out.push(Field { at, size, big_endian: order == 1, precision: precision as u32, offset: offset as u32, raw: false });
        }
        ARRAY => {
            let start = out.len();
            let base = fields(params, at, size, depth + 1, out)?;
            let count = size.checked_div(base).unwrap_or(0);
            let parts = out.len() - start;
            if parts.saturating_mul(count).saturating_add(start) > MAX_FIELDS {
                return Err(Error::TooLarge("an n-bit element has too many parts".into()));
            }
            for i in 1..count {
                for part in start..start + parts {
                    if let Some(mut field) = out.get(part).copied() {
                        field.at += i * base;
                        out.push(field);
                    }
                }
            }
        }
        COMPOUND => {
            let members = params.next()?;
            for _ in 0..members {
                let offset = params.next()?;
                let room = size.checked_sub(offset).ok_or_else(|| bad("an n-bit member lies outside its compound"))?;
                fields(params, at + offset, room, depth + 1, out)?;
            }
        }
        NO_OP => out.push(Field { at, size, big_endian: false, precision: 0, offset: 0, raw: true }),
        _ => return Err(bad("the n-bit filter names an unknown type class")),
    }
    Ok(size)
}

/// The unpacked chunk, or `None` when the filter left it as it was.
pub(super) fn decode(client: &[u32], input: &[u8], limit: usize) -> Result<Option<Vec<u8>>> {
    let mut params = Params { rest: client.iter() };
    params.next()?;
    if params.next()? != 0 {
        return Ok(None);
    }
    let count = params.next()?;
    let mut parts = Vec::new();
    let size = fields(&mut params, 0, limit.max(1), 0, &mut parts)?;
    let len = count.checked_mul(size).ok_or_else(|| too_large(limit))?;
    let mut out = buffer(len, limit)?;
    let mut bits = Bits::new(input);
    match (parts.as_slice(), size) {
        (&[f], 1) if !f.raw => {
            for v in &mut out {
                *v = (bits.take(f.precision) << f.offset) as u8;
            }
        }
        (&[f], 2) if !f.raw && f.size == 2 => {
            for v in out.as_chunks_mut::<2>().0 {
                let n = (bits.take(f.precision) << f.offset) as u16;
                *v = if f.big_endian { n.to_be_bytes() } else { n.to_le_bytes() };
            }
        }
        (&[f], 4) if !f.raw && f.size == 4 => {
            for v in out.as_chunks_mut::<4>().0 {
                let n = (bits.take(f.precision) << f.offset) as u32;
                *v = if f.big_endian { n.to_be_bytes() } else { n.to_le_bytes() };
            }
        }
        _ => {
            for (i, element) in out.chunks_exact_mut(size.max(1)).enumerate() {
                for f in &parts {
                    if let Some(dest) = element.get_mut(f.at..f.at + f.size) {
                        unpack(&mut bits, f, dest);
                    }
                }
                if i % 1024 == 0 {
                    bits.check()?;
                }
            }
        }
    }
    bits.check()?;
    Ok(Some(out))
}

fn unpack(bits: &mut Bits, f: &Field, dest: &mut [u8]) {
    if f.raw {
        for d in dest {
            *d = bits.take(8) as u8;
        }
        return;
    }
    let size = dest.len();
    if size <= 8 {
        let bytes = (bits.take_wide(f.precision) << f.offset).to_le_bytes();
        for (i, &b) in bytes.iter().take(size).enumerate() {
            let at = if f.big_endian { size - 1 - i } else { i };
            if let Some(d) = dest.get_mut(at) {
                *d = b;
            }
        }
        return;
    }
    // Wider than a register: from the top byte down, each byte's part of the kept bits.
    let end = f.offset + f.precision;
    for i in (0..size).rev() {
        let low = (i as u32) * 8;
        let from = f.offset.max(low);
        let to = end.min(low + 8);
        if from < to {
            let b = (bits.take(to - from) << (from - low)) as u8;
            let at = if f.big_endian { size - 1 - i } else { i };
            if let Some(d) = dest.get_mut(at) {
                *d = b;
            }
        }
    }
}
