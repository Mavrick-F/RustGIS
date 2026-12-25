//! The filters HDF5 passes chunks through, in the reading direction. A chunk goes through its
//! filters last to first: [`decode`] runs the whole list, [`apply`] one of them.

use std::borrow::Cow;

use crate::{Error, Result};

mod bits;
mod bitshuffle;
mod blosc;
mod bzip2;
mod lz;
mod nbit;
mod scaleoffset;
mod szip;

pub const DEFLATE: u16 = 1;
pub const SHUFFLE: u16 = 2;
pub const FLETCHER32: u16 = 3;
pub const SZIP: u16 = 4;
pub const NBIT: u16 = 5;
pub const SCALEOFFSET: u16 = 6;
pub const BZIP2: u16 = 307;
pub const LZF: u16 = 32000;
pub const BLOSC: u16 = 32001;
pub const SNAPPY: u16 = 32003;
pub const LZ4: u16 = 32004;
pub const BITSHUFFLE: u16 = 32008;
pub const ZSTD: u16 = 32015;
/// Lossy rounding done before writing: reading needs nothing undone.
pub const BITGROOM: u16 = 32022;
/// As [`BITGROOM`].
pub const GRANULAR_BITROUND: u16 = 32023;

/// One entry of a dataset's filter pipeline.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Filter {
    pub id: u16,
    /// The name the file gives it, often empty.
    pub name: String,
    /// Whether the writer could store a chunk without it.
    pub optional: bool,
    /// The filter's parameters ("client data").
    pub client: Vec<u32>,
}

/// The common name of a registered filter.
pub fn name(id: u16) -> Option<&'static str> {
    Some(match id {
        DEFLATE => "deflate",
        SHUFFLE => "shuffle",
        FLETCHER32 => "Fletcher-32",
        SZIP => "szip",
        NBIT => "n-bit",
        SCALEOFFSET => "scale-offset",
        305 => "LZO",
        BZIP2 => "bzip2",
        LZF => "LZF",
        BLOSC => "Blosc",
        32002 => "MAFISC",
        SNAPPY => "Snappy",
        LZ4 => "LZ4",
        32005 => "APAX",
        32006 => "CBF",
        32007 => "JPEG XR",
        BITSHUFFLE => "bitshuffle",
        32009 => "SPDP",
        32010 => "LPC-Rice",
        32011 => "CCSDS-123",
        32012 => "JPEG-LS",
        32013 => "ZFP",
        32014 => "fpzip",
        ZSTD => "Zstandard",
        32016 => "B3D",
        32017 => "SZ",
        32018 => "FCIDECOMP",
        32019 => "JPEG",
        32020 => "VBZ",
        32021 => "FAPEC",
        BITGROOM => "BitGroom",
        GRANULAR_BITROUND => "Granular BitRound",
        32024 => "SZ3",
        32025 => "Delta-Rice",
        32026 => "Blosc2",
        32027 => "FLAC",
        _ => return None,
    })
}

/// Whether [`apply`] knows the filter.
pub fn supported(id: u16) -> bool {
    matches!(
        id,
        DEFLATE
            | SHUFFLE
            | FLETCHER32
            | SZIP
            | NBIT
            | SCALEOFFSET
            | BZIP2
            | LZF
            | BLOSC
            | SNAPPY
            | LZ4
            | BITSHUFFLE
            | ZSTD
            | BITGROOM
            | GRANULAR_BITROUND
    )
}

fn bad(what: &str) -> Error {
    Error::Format(format!("a compressed chunk is damaged: {what}"))
}

fn too_large(limit: usize) -> Error {
    Error::TooLarge(format!("a compressed chunk unpacks to more than {limit} bytes"))
}

/// A zeroed buffer of `len` bytes, or an error when it passes `limit` or memory runs out.
fn buffer(len: usize, limit: usize) -> Result<Vec<u8>> {
    if len > limit {
        return Err(too_large(limit));
    }
    // `vec![0; len]` gets pages the system already zeroed, but aborts when there are none.
    let mut probe = Vec::<u8>::new();
    probe.try_reserve_exact(len).map_err(|_| Error::TooLarge(format!("not enough memory for a chunk of {len} bytes")))?;
    drop(probe);
    Ok(vec![0; len])
}

fn u32_be(data: &[u8], at: usize) -> Option<u32> {
    data.get(at..at.checked_add(4)?)?.try_into().ok().map(u32::from_be_bytes)
}

fn u32_le(data: &[u8], at: usize) -> Option<u32> {
    data.get(at..at.checked_add(4)?)?.try_into().ok().map(u32::from_le_bytes)
}

fn u64_be(data: &[u8], at: usize) -> Option<u64> {
    data.get(at..at.checked_add(8)?)?.try_into().ok().map(u64::from_be_bytes)
}

/// Undoes a whole pipeline: `filters` in the order the file lists them, `filter_mask` with a bit
/// set for each one this chunk skipped. The result is exactly `expected_len` bytes.
pub fn decode<'a>(filters: &[Filter], filter_mask: u32, input: Cow<'a, [u8]>, expected_len: usize, limit: usize) -> Result<Cow<'a, [u8]>> {
    if expected_len > limit {
        return Err(too_large(limit));
    }
    // A checksum in the middle of the pipeline adds a few bytes to what later filters saw.
    let limit = expected_len.saturating_add(4 * filters.len()).max(input.len());
    let mut data = input;
    for (i, filter) in filters.iter().enumerate().rev() {
        let skipped = u32::try_from(i).ok().and_then(|i| filter_mask.checked_shr(i)).is_some_and(|m| m & 1 == 1);
        if !skipped {
            data = apply(filter.id, &filter.client, data, expected_len, limit)?;
        }
    }
    if data.len() != expected_len {
        return Err(bad(&format!("it holds {} bytes, not {expected_len}", data.len())));
    }
    Ok(data)
}

/// Undoes one filter. `client` holds its parameters, `expected_len` the chunk's size once every
/// filter is undone (the likely size of the result), and `limit` the most bytes to produce.
pub fn apply<'a>(id: u16, client: &[u32], input: Cow<'a, [u8]>, expected_len: usize, limit: usize) -> Result<Cow<'a, [u8]>> {
    Ok(match id {
        DEFLATE => inflate(&input, expected_len, limit)?.into(),
        SHUFFLE => {
            let size = client.first().copied().unwrap_or(0) as usize;
            if size <= 1 || size > input.len() { input } else { unshuffle(size, &input).into() }
        }
        FLETCHER32 => check_fletcher32(input)?,
        SZIP => szip::decode(client, &input, limit)?.into(),
        NBIT => match nbit::decode(client, &input, limit)? {
            Some(out) => out.into(),
            None => input,
        },
        SCALEOFFSET => scaleoffset::decode(client, &input, limit)?.into(),
        BZIP2 => bzip2::decode(&input, expected_len, limit)?.into(),
        LZF => {
            let len = client.get(2).map_or(expected_len, |&n| n as usize);
            lz::lzf(&input, len, limit)?.into()
        }
        BLOSC => blosc::decode(&input, limit)?.into(),
        SNAPPY => lz::snappy(&input, limit)?.into(),
        LZ4 => lz::lz4_framed(&input, limit)?.into(),
        BITSHUFFLE => bitshuffle::decode(client, &input, limit)?.into(),
        ZSTD => zstd(&input, expected_len, limit)?.into(),
        BITGROOM | GRANULAR_BITROUND => input,
        _ => {
            return Err(Error::Unsupported(match name(id) {
                Some(name) => format!("chunks compressed with {name} (filter {id}) can't be read"),
                None => format!("chunks compressed with the unknown filter {id} can't be read"),
            }));
        }
    })
}

/// Inflates a zlib stream into a buffer of `hint` bytes, or a larger one up to `limit`.
fn inflate(input: &[u8], hint: usize, limit: usize) -> Result<Vec<u8>> {
    let mut len = hint.clamp(1, limit.max(1));
    loop {
        let mut out = buffer(len, limit.max(1))?;
        match inflate_into(input, &mut out)? {
            Some(n) => {
                out.truncate(n);
                return Ok(out);
            }
            // From the start again: the crate loses track of its checksum when a stream that
            // stopped in the middle of a run goes on in a larger buffer. It costs at most as
            // much again, and only when a chunk's size isn't what the dataset says.
            None if len < limit => len = len.saturating_mul(2).min(limit),
            None => return Err(too_large(limit)),
        }
    }
}

/// The number of bytes the stream unpacked to, or `None` when `out` is too small.
fn inflate_into(input: &[u8], out: &mut [u8]) -> Result<Option<usize>> {
    let mut inflater = fdeflate::Decompressor::new();
    let (mut from, mut at) = (0usize, 0usize);
    loop {
        let rest = input.get(from..).unwrap_or_default();
        let (used, made) = inflater.read(rest, out, at, true).map_err(|e| bad(&format!("its deflate stream is not valid ({e:?})")))?;
        from = from.saturating_add(used);
        at = at.saturating_add(made).min(out.len());
        if inflater.is_done() {
            return Ok(Some(at));
        }
        if used == 0 && made == 0 {
            return if at == out.len() { Ok(None) } else { Err(bad("its deflate stream ends early")) };
        }
    }
}

fn zstd(input: &[u8], hint: usize, limit: usize) -> Result<Vec<u8>> {
    use std::io::Read;
    let mut decoder =
        ruzstd::decoding::StreamingDecoder::new(input).map_err(|e| bad(&format!("its Zstandard frame is not valid ({e})")))?;
    let mut out = Vec::new();
    out.try_reserve(hint.min(limit).saturating_add(1)).map_err(|_| too_large(limit))?;
    decoder
        .by_ref()
        .take((limit as u64).saturating_add(1))
        .read_to_end(&mut out)
        .map_err(|e| bad(&format!("its Zstandard frame is not valid ({e})")))?;
    if out.len() > limit {
        return Err(too_large(limit));
    }
    Ok(out)
}

/// Puts back together values whose first bytes, second bytes and so on were stored apart. Bytes
/// past the last whole value were left where they are.
pub(crate) fn unshuffle(size: usize, input: &[u8]) -> Vec<u8> {
    let mut out = vec![0; input.len()];
    unshuffle_into(size, input, &mut out);
    out
}

fn unshuffle_into(size: usize, input: &[u8], out: &mut [u8]) {
    let count = input.len().checked_div(size).unwrap_or(0);
    if size <= 1 || count == 0 {
        if let Some(out) = out.get_mut(..input.len()) {
            out.copy_from_slice(input);
        }
        return;
    }
    let whole = count * size;
    let (Some(planes), Some(rest)) = (input.get(..whole), input.get(whole..)) else { return };
    let Some((values, out_rest)) = out.split_at_mut_checked(whole) else { return };
    if let Some(out_rest) = out_rest.get_mut(..rest.len()) {
        out_rest.copy_from_slice(rest);
    }
    match size {
        2 => gather::<2>(planes, count, values),
        4 => gather::<4>(planes, count, values),
        8 => gather::<8>(planes, count, values),
        _ => {
            // A block of values at a time, so that the planes of wide types stay in the cache.
            const BLOCK: usize = 512;
            for (b, block) in values.chunks_mut(BLOCK * size).enumerate() {
                for (byte, plane) in planes.chunks_exact(count).enumerate() {
                    let plane = plane.get(b * BLOCK..).unwrap_or_default();
                    for (value, &p) in block.chunks_exact_mut(size).zip(plane) {
                        if let Some(v) = value.get_mut(byte) {
                            *v = p;
                        }
                    }
                }
            }
        }
    }
}

/// Interleaves `N` planes, a power of two of them up to 8, in blocks that stay in the cache.
fn gather<const N: usize>(planes: &[u8], count: usize, values: &mut [u8]) {
    const BLOCK: usize = 1024;
    let mut split = planes.chunks_exact(count);
    let planes: [&[u8]; N] = std::array::from_fn(|_| split.next().unwrap_or_default());
    let (mut now, mut next) = ([0u8; BLOCK * 8], [0u8; BLOCK * 8]);
    for (i, out) in values.chunks_mut(BLOCK * N).enumerate() {
        let len = out.len() / N;
        for (plane, now) in planes.iter().zip(now.chunks_exact_mut(len)) {
            if let Some(part) = plane.get(i * BLOCK..i * BLOCK + len) {
                now.copy_from_slice(part);
            }
        }
        if let (Some(now), Some(next)) = (now.get_mut(..out.len()), next.get_mut(..out.len())) {
            interleave(N, now, next, out);
        }
    }
}

/// Writes the first byte of each of `n` rows, then the second bytes and so on; `n` is a power of
/// two. Each step merges the first half of the rows with the second, a loop that compilers turn
/// into vector shuffles. `now` holds the rows, and it and `next` are overwritten.
#[inline]
fn interleave(n: usize, now: &mut [u8], next: &mut [u8], out: &mut [u8]) {
    let (mut now, mut next) = (now, next);
    let mut left = n;
    while left > 2 {
        zip(now, next);
        std::mem::swap(&mut now, &mut next);
        left /= 2;
    }
    if left == 2 { zip(now, out) } else { out.copy_from_slice(now) }
}

#[inline]
fn zip(rows: &[u8], out: &mut [u8]) {
    let (a, b) = rows.split_at(rows.len() / 2);
    for (pair, (&a, &b)) in out.as_chunks_mut::<2>().0.iter_mut().zip(a.iter().zip(b)) {
        *pair = [a, b];
    }
}

/// HDF5's Fletcher-32: sums over big-endian 16-bit words, both starting at zero, with 0 for
/// either one's complement form of zero (0 and 65535).
fn fletcher32(data: &[u8]) -> u32 {
    let (mut a, mut b) = (0u64, 0u64);
    // Over a block of n words b grows by n times the old a, plus each word times the number of
    // words from it to the block's end.
    const WORDS: usize = 256;
    let (blocks, rest) = data.as_chunks::<{ 2 * WORDS }>();
    for block in blocks {
        let (mut sum, mut weighted) = (0u32, 0u32);
        for (i, w) in block.as_chunks::<2>().0.iter().enumerate() {
            let w = u32::from(u16::from_be_bytes(*w));
            sum += w;
            // At most 65535 * (1 + 2 + ... + 256), which fits.
            weighted += w * (WORDS - i) as u32;
        }
        b = (b + WORDS as u64 * a + u64::from(weighted)) % 65535;
        a = (a + u64::from(sum)) % 65535;
    }
    for w in rest.chunks(2) {
        let high = w.first().copied().unwrap_or(0);
        let low = w.get(1).copied().unwrap_or(0);
        a += u64::from(u16::from_be_bytes([high, low]));
        b += a;
    }
    (((b % 65535) as u32) << 16) | (a % 65535) as u32
}

fn check_fletcher32(input: Cow<'_, [u8]>) -> Result<Cow<'_, [u8]>> {
    let len = input.len().checked_sub(4).ok_or_else(|| bad("its checksum is missing"))?;
    let (Some(data), Some(stored)) = (input.get(..len), u32_le(&input, len)) else {
        return Err(bad("its checksum is missing"));
    };
    let sum = fletcher32(data);
    // HDF5 before 1.6.3 swapped the bytes of each half on little-endian machines.
    let swapped = ((sum & 0x00ff_00ff) << 8) | ((sum >> 8) & 0x00ff_00ff);
    // The two forms of zero in one's complement are the same sum.
    let same = |a: u32, b: u32| {
        let half = |v: u32| if v == 0xffff { 0 } else { v };
        half(a & 0xffff) == half(b & 0xffff) && half(a >> 16) == half(b >> 16)
    };
    if !same(stored, sum) && !same(stored, swapped) {
        return Err(bad("its Fletcher-32 checksum doesn't match its bytes"));
    }
    Ok(match input {
        Cow::Borrowed(all) => Cow::Borrowed(all.get(..len).unwrap_or_default()),
        Cow::Owned(mut all) => {
            all.truncate(len);
            Cow::Owned(all)
        }
    })
}

#[cfg(test)]
mod tests;
