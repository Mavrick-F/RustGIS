//! Bzip2: a Burrows-Wheeler transform, move-to-front and Huffman codes, in blocks of up to
//! 900,000 bytes.

use super::bits::Bits;
use super::{bad, too_large};
use crate::{Error, Result};

const BLOCK_MAGIC: u64 = 0x3141_5926_5359;
const END_MAGIC: u64 = 0x1772_4538_5090;
const MAX_CODE: usize = 20;
/// Symbols between changes of Huffman table.
const GROUP: usize = 50;

pub(super) fn decode(input: &[u8], hint: usize, limit: usize) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    out.try_reserve(hint.min(limit)).map_err(|_| too_large(limit))?;
    let mut bits = Bits::new(input);
    if bits.take(24) != 0x42_5a68 {
        return Err(bad("its bzip2 header is missing"));
    }
    let level = bits.take(8);
    if !(0x31..=0x39).contains(&level) {
        return Err(bad("its bzip2 block size is out of range"));
    }
    let most = (level as usize - 0x30) * 100_000;
    let table = crc_table();
    loop {
        match bits.take(48) {
            BLOCK_MAGIC => block(&mut bits, most, &table, &mut out, limit)?,
            END_MAGIC => break,
            _ => return Err(bad("a bzip2 block's header is not valid")),
        }
        bits.check()?;
    }
    Ok(out)
}

/// One Huffman table: codes of each length in order, as the format assigns them.
struct Codes {
    /// For each length, one past the last code, aligned to the top of `MAX_CODE` bits.
    ends: [u32; MAX_CODE + 1],
    /// For each length, what to add to a code to find its symbol.
    base: [i32; MAX_CODE + 1],
    symbols: Vec<u16>,
}

impl Codes {
    fn new(lengths: &[u8]) -> Option<Self> {
        let mut symbols = Vec::with_capacity(lengths.len());
        let (mut ends, mut base) = ([0; MAX_CODE + 1], [0; MAX_CODE + 1]);
        let mut code = 0u32;
        for len in 1..=MAX_CODE {
            code <<= 1;
            base[len] = symbols.len() as i32 - code as i32;
            for (symbol, _) in lengths.iter().enumerate().filter(|&(_, &l)| usize::from(l) == len) {
                symbols.push(symbol as u16);
                code += 1;
            }
            if code > 1 << len {
                return None;
            }
            ends[len] = code << (MAX_CODE - len);
        }
        Some(Self { ends, base, symbols })
    }

    #[inline(always)]
    fn read(&self, bits: &mut Bits) -> Option<u16> {
        let peek = bits.peek(MAX_CODE as u32) as u32;
        let len = (1..=MAX_CODE).find(|&l| peek < self.ends[l])?;
        bits.take(len as u32);
        let at = (peek >> (MAX_CODE - len)) as i32 + self.base[len];
        self.symbols.get(usize::try_from(at).ok()?).copied()
    }
}

fn block(bits: &mut Bits, most: usize, crcs: &[u32; 256], out: &mut Vec<u8>, limit: usize) -> Result<()> {
    let damaged = || bad("its bzip2 codes are not valid");
    let crc = bits.take(32) as u32;
    if bits.take(1) == 1 {
        return Err(Error::Unsupported("bzip2 blocks of the old randomised kind".into()));
    }
    let origin = bits.take(24) as usize;

    let groups = bits.take(16);
    let mut front = Vec::with_capacity(256);
    for g in 0..16u8 {
        if groups >> (15 - g) & 1 == 1 {
            let used = bits.take(16);
            front.extend((0..16u8).filter(|b| used >> (15 - b) & 1 == 1).map(|b| g * 16 + b));
        }
    }
    let tables = bits.take(3) as usize;
    let selectors = bits.take(15) as usize;
    if front.is_empty() || !(2..=6).contains(&tables) || selectors == 0 {
        return Err(damaged());
    }
    let mut order: [u8; 6] = [0, 1, 2, 3, 4, 5];
    let mut chosen = Vec::with_capacity(selectors);
    for _ in 0..selectors {
        let j = bits.ones(5).ok_or_else(damaged)? as usize;
        if j >= tables {
            return Err(damaged());
        }
        order[..=j].rotate_right(1);
        chosen.push(order[0]);
    }
    let alphabet = front.len() + 2;
    let mut codes = Vec::with_capacity(tables);
    for _ in 0..tables {
        let mut len = bits.take(5) as i32;
        let mut lengths = Vec::with_capacity(alphabet);
        for _ in 0..alphabet {
            loop {
                if !(1..=MAX_CODE as i32).contains(&len) {
                    return Err(damaged());
                }
                match bits.take(1) {
                    0 => break,
                    _ if bits.take(1) == 0 => len += 1,
                    _ => len -= 1,
                }
            }
            lengths.push(len as u8);
        }
        codes.push(Codes::new(&lengths).ok_or_else(damaged)?);
    }
    bits.check()?;

    // The transformed block; the low byte of each entry, the links above it come later.
    let mut data: Vec<u32> = Vec::new();
    let mut counts = [0u32; 256];
    let end = (alphabet - 1) as u16;
    let (mut run, mut weight) = (0usize, 1usize);
    'symbols: for &table in &chosen {
        let table = codes.get(usize::from(table)).ok_or_else(damaged)?;
        for _ in 0..GROUP {
            let symbol = table.read(bits).ok_or_else(damaged)?;
            if symbol <= 1 {
                // Runs of the front byte, in digits of 1 and 2, the lowest first.
                run += weight << symbol;
                weight *= 2;
                if run > most {
                    return Err(damaged());
                }
                continue;
            }
            if run > 0 {
                let byte = *front.first().ok_or_else(damaged)?;
                if data.len() + run > most {
                    return Err(damaged());
                }
                data.resize(data.len() + run, u32::from(byte));
                counts[usize::from(byte)] += run as u32;
                (run, weight) = (0, 1);
            }
            if symbol == end {
                break 'symbols;
            }
            let j = usize::from(symbol) - 1;
            let byte = *front.get(j).ok_or_else(damaged)?;
            front.copy_within(0..j, 1);
            if let Some(f) = front.first_mut() {
                *f = byte;
            }
            if data.len() >= most {
                return Err(damaged());
            }
            data.push(u32::from(byte));
            counts[usize::from(byte)] += 1;
        }
        bits.check()?;
    }
    bits.check()?;
    if run > 0 || origin >= data.len() {
        return Err(damaged());
    }

    // Each entry's link to the byte that follows it in the original.
    let mut next = [0u32; 256];
    let mut sum = 0;
    for (n, c) in next.iter_mut().zip(counts) {
        *n = sum;
        sum += c;
    }
    for i in 0..data.len() {
        let byte = data[i] as u8;
        let slot = &mut next[usize::from(byte)];
        if let Some(d) = data.get_mut(*slot as usize) {
            *d |= (i as u32) << 8;
        }
        *slot += 1;
    }
    // Four equal bytes are followed by how many more of them there are.
    let mut sum = u32::MAX;
    let mut at = data.get(origin).ok_or_else(damaged)? >> 8;
    let (mut last, mut same) = (0u8, 0);
    let mut add = |byte: u8, n: usize| {
        for _ in 0..n {
            sum = sum << 8 ^ crcs[usize::from((sum >> 24) as u8 ^ byte)];
        }
        if out.len() + n > limit {
            return Err(too_large(limit));
        }
        if n == 1 {
            out.push(byte);
        } else {
            out.resize(out.len() + n, byte);
        }
        Ok(())
    };
    for _ in 0..data.len() {
        let entry = *data.get(at as usize).ok_or_else(damaged)?;
        at = entry >> 8;
        let byte = entry as u8;
        if same == 4 {
            add(last, usize::from(byte))?;
            same = 0;
            continue;
        }
        same = if byte == last && same > 0 { same + 1 } else { 1 };
        last = byte;
        add(byte, 1)?;
    }
    if !sum != crc && !cfg!(fuzzing) {
        return Err(bad("its bzip2 checksum doesn't match its bytes"));
    }
    Ok(())
}

fn crc_table() -> [u32; 256] {
    std::array::from_fn(|i| (0..8).fold((i as u32) << 24, |c, _| c << 1 ^ if c >> 31 == 1 { 0x04c1_1db7 } else { 0 }))
}
