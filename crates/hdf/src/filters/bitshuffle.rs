//! Bitshuffle: the first bits of a block's values together, then the second bits and so on, with
//! or without LZ4 or Zstandard after it.

use super::lz::lz4_block;
use super::{bad, buffer, interleave, too_large, u32_be, u64_be, unshuffle_into, zstd};
use crate::{Error, Result};

/// The block size bitshuffle picks when the parameters leave it open, in bytes.
const TARGET_BLOCK: usize = 8192;

/// Parameters: version (2 numbers), value size, block size in values (0 for the default), and
/// the packing after it (0 none, 2 LZ4, 3 Zstandard).
pub(super) fn decode(client: &[u32], input: &[u8], limit: usize) -> Result<Vec<u8>> {
    let size = client.get(2).copied().unwrap_or(0) as usize;
    if size == 0 || size > 1 << 20 {
        return Err(bad("the bitshuffle filter's value size is out of range"));
    }
    let mut block = client.get(3).copied().unwrap_or(0) as usize;
    let packing = client.get(4).copied().unwrap_or(0);
    let early = || bad("it ends early");
    let (len, mut at) = match packing {
        0 => (input.len(), 0),
        2 | 3 => {
            let len = u64_be(input, 0).ok_or_else(early)?;
            // The block size is in bytes here.
            block = u32_be(input, 8).ok_or_else(early)? as usize / size;
            (usize::try_from(len).map_err(|_| too_large(limit))?, 12)
        }
        _ => {
            return Err(Error::Unsupported(format!("bitshuffle chunks packed with the unknown method {packing}")));
        }
    };
    if block == 0 {
        block = (TARGET_BLOCK / size / 8 * 8).max(128);
    }
    if !block.is_multiple_of(8) {
        return Err(bad("its bitshuffle block size is not a multiple of 8"));
    }
    let mut out = buffer(len, limit)?;
    // Whole groups of 8 values are shuffled; the last few values follow as they are.
    let shuffled = len / size / 8 * 8 * size;
    let (body, tail) = out.split_at_mut(shuffled);
    let block_len = block.saturating_mul(size);
    let mut unpacked = Vec::new();
    for dest in body.chunks_mut(block_len) {
        if packing == 0 {
            let end = at + dest.len();
            unbitshuffle(size, input.get(at..end).ok_or_else(early)?, dest);
            at = end;
            continue;
        }
        let packed = u32_be(input, at).ok_or_else(early)? as usize;
        at += 4;
        let end = at.checked_add(packed).ok_or_else(early)?;
        let source = input.get(at..end).ok_or_else(early)?;
        at = end;
        if packing == 2 {
            unpacked.resize(dest.len(), 0);
            lz4_block(source, &mut unpacked)?;
        } else {
            unpacked = zstd(source, dest.len(), dest.len())?;
            if unpacked.len() != dest.len() {
                return Err(bad("a Zstandard block has the wrong size"));
            }
        }
        unbitshuffle(size, &unpacked, dest);
    }
    let end = at + tail.len();
    tail.copy_from_slice(input.get(at..end).ok_or_else(early)?);
    Ok(out)
}

/// Undoes the shuffle of one block: a whole number of groups of 8 values of `size` bytes.
pub(super) fn unbitshuffle(size: usize, input: &[u8], out: &mut [u8]) {
    let values = input.len() / size.max(1);
    let row = values / 8;
    if row == 0 {
        return;
    }
    // First the bits of each byte of the values, which gives the shuffled bytes, then those.
    const BLOCK: usize = 512;
    let mut bytes = vec![0u8; input.len()];
    let (mut now, mut next) = ([0u8; 8 * BLOCK], [0u8; 8 * BLOCK]);
    for (rows, plane) in input.chunks_exact(8 * row).zip(bytes.chunks_exact_mut(8 * row)) {
        for (i, out) in plane.chunks_mut(8 * BLOCK).enumerate() {
            let len = out.len() / 8;
            for (row, now) in rows.chunks_exact(row).zip(now.chunks_exact_mut(len)) {
                if let Some(part) = row.get(i * BLOCK..i * BLOCK + len) {
                    now.copy_from_slice(part);
                }
            }
            if let (Some(now), Some(next)) = (now.get_mut(..out.len()), next.get_mut(..out.len())) {
                transpose(now);
                interleave(8, now, next, out);
            }
        }
    }
    unshuffle_into(size, &bytes, out);
}

/// Swaps rows and columns of 8 by 8 matrices of bits: byte `i` of each of the 8 rows makes the
/// matrix `i`. Halves, quarters and eighths trade places in turn.
fn transpose(rows: &mut [u8]) {
    let len = rows.len() / 8;
    for (apart, mask) in [(4, 0x0f), (2, 0x33), (1, 0x55)] {
        for group in rows.chunks_exact_mut(2 * apart * len) {
            let (a, b) = group.split_at_mut(apart * len);
            for (a, b) in a.iter_mut().zip(b) {
                let t = ((*a >> apart) ^ *b) & mask;
                *b ^= t;
                *a ^= t << apart;
            }
        }
    }
}
