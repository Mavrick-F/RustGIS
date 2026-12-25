//! LZF, LZ4 in HDF5's framing, and Snappy.

use super::{bad, buffer, too_large, u32_be, u64_be};
use crate::Result;

/// Copies `len` bytes from `distance` back, which may overlap what is being written.
pub(super) fn copy_back(out: &mut [u8], at: usize, distance: usize, len: usize) -> Option<()> {
    let from = at.checked_sub(distance)?;
    let end = at.checked_add(len)?;
    if distance == 0 || end > out.len() {
        return None;
    }
    if distance >= len {
        out.copy_within(from..from + len, at);
    } else if distance == 1 {
        let byte = *out.get(from)?;
        out.get_mut(at..end)?.fill(byte);
    } else {
        // The run repeats: each copy doubles what can be copied next.
        let mut done = 0;
        while done < len {
            let n = (distance + done).min(len - done);
            out.copy_within(from..from + n, at + done);
            done += n;
        }
    }
    Some(())
}

/// Copies `len` literal bytes from the input.
pub(super) fn literals(out: &mut [u8], at: usize, input: &[u8], from: usize, len: usize) -> Option<()> {
    let source = input.get(from..from.checked_add(len)?)?;
    out.get_mut(at..at.checked_add(len)?)?.copy_from_slice(source);
    Some(())
}

/// Marc Lehmann's LZF stream, which doesn't say its unpacked size: `hint` starts the buffer.
pub(super) fn lzf(input: &[u8], hint: usize, limit: usize) -> Result<Vec<u8>> {
    let mut len = hint.clamp(1, limit.max(1));
    loop {
        let mut out = buffer(len, limit.max(1))?;
        match lzf_into(input, &mut out) {
            Lzf::Done(n) => {
                out.truncate(n);
                return Ok(out);
            }
            Lzf::Full if len < limit => len = len.saturating_mul(2).min(limit),
            Lzf::Full => return Err(too_large(limit)),
            Lzf::Damaged => return Err(bad("its LZF stream is not valid")),
        }
    }
}

enum Lzf {
    Done(usize),
    Full,
    Damaged,
}

fn lzf_into(input: &[u8], out: &mut [u8]) -> Lzf {
    let (mut from, mut at) = (0usize, 0usize);
    while let Some(&control) = input.get(from) {
        from += 1;
        let control = usize::from(control);
        if control < 32 {
            let len = control + 1;
            if from + len > input.len() {
                return Lzf::Damaged;
            }
            if literals(out, at, input, from, len).is_none() {
                return Lzf::Full;
            }
            from += len;
            at += len;
            continue;
        }
        let mut len = control >> 5;
        if len == 7 {
            let Some(&more) = input.get(from) else { return Lzf::Damaged };
            len += usize::from(more);
            from += 1;
        }
        let Some(&low) = input.get(from) else { return Lzf::Damaged };
        from += 1;
        let distance = ((control & 31) << 8 | usize::from(low)) + 1;
        let len = len + 2;
        if distance > at {
            return Lzf::Damaged;
        }
        if copy_back(out, at, distance, len).is_none() {
            return Lzf::Full;
        }
        at += len;
    }
    Lzf::Done(at)
}

/// One LZ4 block that must unpack to exactly `out`.
pub(super) fn lz4_block(input: &[u8], out: &mut [u8]) -> Result<()> {
    match lz4_flex::block::decompress_into(input, out) {
        Ok(n) if n == out.len() => Ok(()),
        _ => Err(bad("an LZ4 block is not valid")),
    }
}

/// The LZ4 filter: the unpacked size (8 bytes) and block size (4), then for each block its
/// packed size (4) and bytes, all big-endian. A block that didn't shrink is stored as it is.
pub(super) fn lz4_framed(input: &[u8], limit: usize) -> Result<Vec<u8>> {
    let early = || bad("it ends early");
    let len = usize::try_from(u64_be(input, 0).ok_or_else(early)?).map_err(|_| too_large(limit))?;
    let block = u32_be(input, 8).ok_or_else(early)? as usize;
    let mut out = buffer(len, limit)?;
    if len > 0 && block == 0 {
        return Err(bad("its LZ4 block size is zero"));
    }
    let mut at = 12;
    for dest in out.chunks_mut(block.max(1)) {
        let packed = u32_be(input, at).ok_or_else(early)? as usize;
        at += 4;
        let end = at.checked_add(packed).ok_or_else(early)?;
        let source = input.get(at..end).ok_or_else(early)?;
        if packed == dest.len() {
            dest.copy_from_slice(source);
        } else {
            lz4_block(source, dest)?;
        }
        at = end;
    }
    Ok(out)
}

pub(super) fn snappy(input: &[u8], limit: usize) -> Result<Vec<u8>> {
    let damaged = |_| bad("its Snappy stream is not valid");
    let mut out = buffer(snap::raw::decompress_len(input).map_err(damaged)?, limit)?;
    let n = snap::raw::Decoder::new().decompress(input, &mut out).map_err(damaged)?;
    out.truncate(n);
    Ok(out)
}
