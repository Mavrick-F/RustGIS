//! Blosc 1 containers: a header, then blocks that are shuffled and packed on their own.
//!
//! The header is 16 bytes: container version, packer version, flags, value size, unpacked size,
//! block size and packed size. After it comes where each block starts. A block may be split into
//! one stream for each byte of its values, each with its packed size before it.

use super::bitshuffle::unbitshuffle;
use super::lz::{copy_back, literals, lz4_block, snappy};
use super::{bad, buffer, inflate, u32_le, unshuffle_into, zstd::Decoder};
use crate::{Error, Result};

const HEADER: usize = 16;
const BYTE_SHUFFLE: u8 = 1;
const STORED: u8 = 2;
const BIT_SHUFFLE: u8 = 4;
const NOT_SPLIT: u8 = 16;
/// Blocks are split only for values this narrow, and when each stream has this many bytes.
const MAX_SPLITS: usize = 16;
const MIN_STREAM: usize = 128;

pub(super) fn decode(input: &[u8], limit: usize) -> Result<Vec<u8>> {
    let early = || bad("it ends early");
    let &[version, _, flags, size, ..] = input else { return Err(early()) };
    if version == 0 || version > 2 {
        return Err(Error::Unsupported(format!("Blosc container version {version}")));
    }
    let size = usize::from(size).max(1);
    let len = u32_le(input, 4).ok_or_else(early)? as usize;
    let block = u32_le(input, 8).ok_or_else(early)? as usize;
    u32_le(input, 12).ok_or_else(early)?;
    let mut out = buffer(len, limit)?;
    if len == 0 {
        return Ok(out);
    }
    if flags & STORED != 0 {
        let end = HEADER.checked_add(len).ok_or_else(early)?;
        out.copy_from_slice(input.get(HEADER..end).ok_or_else(early)?);
        return Ok(out);
    }
    if block == 0 {
        return Err(bad("its Blosc block size is zero"));
    }
    let codec = flags >> 5;
    let mut unpacked = Vec::new();
    let mut zstd = None;
    for (i, dest) in out.chunks_mut(block).enumerate() {
        let mut at = u32_le(input, HEADER + 4 * i).ok_or_else(early)? as usize;
        let split = flags & NOT_SPLIT == 0 && size <= MAX_SPLITS && block / size >= MIN_STREAM && dest.len() == block;
        let streams = if split { size } else { 1 };
        unpacked.resize(dest.len(), 0u8);
        let stream = dest.len() / streams;
        if stream * streams != dest.len() {
            return Err(bad("its Blosc block size doesn't fit its values"));
        }
        for part in unpacked.chunks_mut(stream) {
            let packed = u32_le(input, at).ok_or_else(early)? as usize;
            at = at.checked_add(4).ok_or_else(early)?;
            let end = at.checked_add(packed).ok_or_else(early)?;
            let source = input.get(at..end).ok_or_else(early)?;
            at = end;
            if packed == part.len() {
                part.copy_from_slice(source);
            } else {
                unpack(codec, source, part, &mut zstd)?;
            }
        }
        if flags & BYTE_SHUFFLE != 0 && size > 1 {
            unshuffle_into(size, &unpacked, dest);
        } else if flags & BIT_SHUFFLE != 0 && dest.len() % (8 * size) == 0 {
            // A block that isn't whole groups of 8 values was left as it was.
            unbitshuffle(size, &unpacked, dest);
        } else {
            dest.copy_from_slice(&unpacked);
        }
    }
    Ok(out)
}

fn unpack(codec: u8, input: &[u8], out: &mut [u8], zstd: &mut Option<Decoder>) -> Result<()> {
    let whole = match codec {
        0 => return blosclz(input, out).ok_or_else(|| bad("a BloscLZ block is not valid")),
        1 => return lz4_block(input, out),
        2 => snappy(input, out.len())?,
        3 => inflate(input, out.len(), out.len())?,
        4 => return zstd.get_or_insert_with(Decoder::new).decode_into(input, out),
        _ => {
            return Err(Error::Unsupported(format!("Blosc chunks packed with the codec {codec}")));
        }
    };
    if whole.len() != out.len() {
        return Err(bad("a Blosc block has the wrong size"));
    }
    out.copy_from_slice(&whole);
    Ok(())
}

/// BloscLZ, a stream of FastLZ's second kind: a control byte below 32 starts that many literal
/// bytes plus one; others hold a length (3 bits, more in bytes that follow while they are 255)
/// and a distance (13 bits, or 16 more after the largest of those).
fn blosclz(input: &[u8], out: &mut [u8]) -> Option<()> {
    let mut from = 1;
    let mut at = 0usize;
    // The first byte holds the format's level above its first run of literals.
    let mut control = usize::from(*input.first()? & 31);
    loop {
        if control < 32 {
            let len = control + 1;
            literals(out, at, input, from, len)?;
            from += len;
            at += len;
        } else {
            let mut byte = || {
                let b = input.get(from).copied().map(usize::from);
                from += 1;
                b
            };
            let mut len = (control >> 5) + 2;
            if len == 9 {
                loop {
                    let more = byte()?;
                    len = len.checked_add(more)?;
                    if more != 255 {
                        break;
                    }
                }
            }
            let high = control & 31;
            let low = byte()?;
            let distance = if high == 31 && low == 255 { (byte()? << 8 | byte()?) + 8191 + 1 } else { (high << 8 | low) + 1 };
            copy_back(out, at, distance, len)?;
            at += len;
        }
        match input.get(from) {
            Some(&next) => control = usize::from(next),
            None => break,
        }
        from += 1;
    }
    (at == out.len()).then_some(())
}
