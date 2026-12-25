//! Zstandard, from RFC 8878: frames of blocks, each some literal bytes (often Huffman coded) and
//! a list of sequences (coded with finite state entropy) that say how many literals to copy and
//! what to repeat from earlier output.

use std::sync::LazyLock;

use super::lz::copy_back;
use super::{bad, buffer, too_large, u32_le};
use crate::{Error, Result};

const MAGIC: u32 = 0xFD2F_B528;
/// The most a block unpacks to.
const MAX_BLOCK: usize = 128 << 10;
/// Bits that pick an entry of a Huffman table; no code is longer.
const HUFFMAN_BITS: u32 = 11;
/// Room after the literals, so short copies can take a fixed number of bytes.
const SPARE: usize = 16;

/// Why a block can't be unpacked.
#[derive(Debug)]
enum Stop {
    Damaged(&'static str),
    Other(Error),
    /// There is no room for all of its bytes.
    Full,
}

type Step<T> = std::result::Result<T, Stop>;

const EARLY: Stop = Stop::Damaged("its Zstandard data ends early");
const SEQUENCES: Stop = Stop::Damaged("its Zstandard sequences are not valid");
const LITERALS: Stop = Stop::Damaged("its Zstandard literals are not valid");
const TABLE: Stop = Stop::Damaged("a Zstandard table is not valid");

impl From<Error> for Stop {
    fn from(error: Error) -> Self {
        Self::Other(error)
    }
}

impl Stop {
    fn error(self) -> Error {
        match self {
            Self::Damaged(what) => bad(what),
            Self::Other(error) => error,
            Self::Full => bad("its Zstandard frame holds more than it should"),
        }
    }
}

/// What a state of one of the three sequence codes means, and where it goes next.
#[derive(Debug, Clone, Copy, Default)]
struct State {
    /// The value, to which `extra` more bits are added.
    base: u32,
    /// The next state, to which `bits` more bits are added.
    next: u16,
    extra: u8,
    bits: u8,
}

const STATES: usize = 512;

/// A code's states, and how many bits pick the first.
#[derive(Clone)]
struct Code {
    log: u8,
    states: [State; STATES],
}

/// One of the three things a sequence is made of.
#[derive(Clone, Copy, PartialEq)]
enum Part {
    Literals,
    Offset,
    Match,
}

static DEFAULTS: LazyLock<[Option<Code>; 3]> = LazyLock::new(|| {
    let mut literals = [2_i16; 36];
    literals[0] = 4;
    literals[1] = 3;
    literals[25] = 3;
    literals[13..16].fill(1);
    literals[27..32].fill(1);
    literals[32..].fill(-1);
    let mut offsets = [1_i16; 29];
    offsets[6..9].fill(2);
    offsets[24..].fill(-1);
    let mut matches = [1_i16; 53];
    matches[1..9].copy_from_slice(&[4, 3, 2, 2, 2, 2, 2, 2]);
    matches[46..].fill(-1);
    [Code::new(Part::Literals, &literals, 6).ok(), Code::new(Part::Offset, &offsets, 5).ok(), Code::new(Part::Match, &matches, 6).ok()]
});

impl Part {
    /// The largest number of bits that pick a state.
    fn max_log(self) -> u8 {
        if self == Self::Offset { 8 } else { 9 }
    }

    /// The least value a symbol stands for, and how many bits are added to it.
    fn meaning(self, symbol: u8) -> Option<(u32, u8)> {
        const LITERALS: [(u32, u8); 9] = [(16, 1), (18, 1), (20, 1), (22, 1), (24, 2), (28, 2), (32, 3), (40, 3), (48, 4)];
        const MATCHES: [(u32, u8); 11] =
            [(35, 1), (37, 1), (39, 1), (41, 1), (43, 2), (47, 2), (51, 3), (59, 3), (67, 4), (83, 4), (99, 5)];
        let code = u32::from(symbol);
        match self {
            Self::Offset => (symbol <= 31).then(|| (1 << symbol, symbol)),
            Self::Literals => match symbol {
                0..=15 => Some((code, 0)),
                16..=24 => LITERALS.get(usize::from(symbol) - 16).copied(),
                25..=35 => Some((1 << (code - 19), symbol - 19)),
                _ => None,
            },
            Self::Match => match symbol {
                0..=31 => Some((code + 3, 0)),
                32..=42 => MATCHES.get(usize::from(symbol) - 32).copied(),
                43..=52 => Some(((1 << (code - 36)) + 3, symbol - 36)),
                _ => None,
            },
        }
    }
}

impl Code {
    /// The states of symbols with these shares of all `1 << log` of them; -1 is less than one.
    fn new(part: Part, shares: &[i16], log: u8) -> Step<Self> {
        let mut code = Self { log, states: [State::default(); STATES] };
        spread(shares, log, |at, symbol, next, bits| {
            let (base, extra) = part.meaning(symbol).ok_or(TABLE)?;
            *code.states.get_mut(at).ok_or(TABLE)? = State { base, next, extra, bits };
            Ok(())
        })?;
        Ok(code)
    }

    /// A code with one symbol, which takes no bits.
    fn single(part: Part, symbol: u8) -> Step<Self> {
        let (base, extra) = part.meaning(symbol).ok_or(TABLE)?;
        Ok(Self { log: 0, states: [State { base, extra, next: 0, bits: 0 }; STATES] })
    }
}

/// Lays symbols out over the states of a finite state entropy code, and calls `set` with each
/// state's place, symbol, next state and the bits to add to that.
fn spread(shares: &[i16], log: u8, mut set: impl FnMut(usize, u8, u16, u8) -> Step<()>) -> Step<()> {
    let size = 1_usize << log;
    let mut symbols = [0_u8; STATES];
    let mut counts = [0_u16; 256];
    let symbols = symbols.get_mut(..size).ok_or(TABLE)?;
    let mut top = size;
    for ((symbol, &share), count) in (0..=255_u8).zip(shares).zip(&mut counts) {
        *count = share.unsigned_abs();
        if share < 0 {
            top = top.checked_sub(1).ok_or(TABLE)?;
            *symbols.get_mut(top).ok_or(TABLE)? = symbol;
        }
    }
    let step = size / 2 + size / 8 + 3;
    let mut at = 0;
    for (symbol, &share) in (0..=255_u8).zip(shares) {
        for _ in 0..share.max(0) {
            if at >= top {
                return Err(TABLE);
            }
            *symbols.get_mut(at).ok_or(TABLE)? = symbol;
            at = (at + step) & (size - 1);
            // The step shares no factor with the size, so this comes past every state.
            while at >= top && at != 0 {
                at = (at + step) & (size - 1);
            }
        }
    }
    if at != 0 {
        return Err(TABLE);
    }
    for (at, &symbol) in symbols.iter().enumerate() {
        let count = counts.get_mut(usize::from(symbol)).ok_or(TABLE)?;
        let high = count.checked_ilog2().ok_or(TABLE)? as u8;
        let bits = log.checked_sub(high).ok_or(TABLE)?;
        let next = (usize::from(*count) << bits).checked_sub(size).ok_or(TABLE)?;
        *count += 1;
        set(at, symbol, next as u16, bits)?;
    }
    Ok(())
}

/// Reads the shares of a code's symbols: the number of symbols, `log`, and the bytes used.
fn read_shares(data: &[u8], shares: &mut [i16], max_log: u8) -> Step<(usize, u8, usize)> {
    let mut at = 0_usize;
    let mut peek = |len: u32, used: u32| {
        let bytes = data.get(at / 8..).unwrap_or_default();
        let mut word = [0; 4];
        for (to, from) in word.iter_mut().zip(bytes) {
            *to = *from;
        }
        let value = u32::from_le_bytes(word) >> (at % 8) & ((1 << len) - 1);
        at += used as usize;
        value
    };
    let log = peek(4, 4) as u8 + 5;
    if log > max_log {
        return Err(TABLE);
    }
    let mut left = 1_u32 << log;
    let mut count = 0;
    while left > 0 {
        // A number up to `left + 1`; the lowest ones take a bit less than the others.
        let bits = (left + 1).ilog2() + 1;
        let short = (1 << bits) - (left + 2);
        let mut value = peek(bits, 0);
        let low = value & ((1 << (bits - 1)) - 1);
        if low < short {
            value = low;
            peek(0, bits - 1);
        } else {
            if value >= 1 << (bits - 1) {
                value -= short;
            }
            peek(0, bits);
        }
        let share = value as i16 - 1;
        *shares.get_mut(count).ok_or(TABLE)? = share;
        count += 1;
        left = left.checked_sub(u32::from(share.unsigned_abs())).ok_or(TABLE)?;
        if share == 0 {
            loop {
                let more = peek(2, 2);
                for _ in 0..more {
                    *shares.get_mut(count).ok_or(TABLE)? = 0;
                    count += 1;
                }
                if more < 3 {
                    break;
                }
            }
        }
    }
    let used = at.div_ceil(8);
    if used > data.len() { Err(EARLY) } else { Ok((count, log, used)) }
}

/// Bits read from the last to the first, as Zstandard writes its streams.
#[derive(Clone, Copy)]
struct Bits<'a> {
    data: &'a [u8],
    /// Bits left. It wraps round to a huge number when more are taken than there are.
    left: usize,
}

impl<'a> Bits<'a> {
    /// The highest bit set in the last byte marks where the stream ends.
    fn new(data: &'a [u8]) -> Option<Self> {
        let mark = data.last()?.checked_ilog2()? as usize;
        Some(Self { data, left: (data.len() - 1) * 8 + mark })
    }

    /// The next bits, highest first: at least 57, with zeros after the stream's end.
    #[inline(always)]
    fn peek(&self) -> u64 {
        let end = self.left.wrapping_add(7) >> 3;
        let word = self.data.get(end.wrapping_sub(8)..end).and_then(|b| b.first_chunk());
        let word = word.map_or_else(|| self.peek_last(end), |b| u64::from_le_bytes(*b));
        word << (self.left.wrapping_neg() & 7)
    }

    #[cold]
    fn peek_last(&self, end: usize) -> u64 {
        let bytes = self.data.get(..end).unwrap_or_default();
        bytes.iter().rev().take(8).fold((0, 56), |(word, at), &b| (word | u64::from(b) << at, at.max(8) - 8)).0
    }

    fn take(&mut self, count: u32) -> usize {
        let value = self.peek() >> 1 >> (63 - count);
        self.left = self.left.wrapping_sub(count as usize);
        value as usize
    }

    fn is_over(&self) -> bool {
        self.left > self.data.len() * 8
    }
}

/// For every value of the next 11 bits, the symbol they start with and, in the high byte, how
/// many bits it takes.
type Huffman = [u16; 1 << HUFFMAN_BITS];

#[inline(always)]
fn symbol(table: &Huffman, word: &mut u64, taken: &mut usize) -> u8 {
    let entry = table[(*word >> (64 - HUFFMAN_BITS)) as usize];
    let bits = entry >> 8;
    *word <<= bits & 63;
    *taken += usize::from(bits);
    entry as u8
}

/// Decodes a stream that must fill `out` and end there.
fn one_stream(table: &Huffman, bits: &mut Bits<'_>, out: &mut [u8]) -> Step<()> {
    for part in out.chunks_mut(5) {
        let (mut word, mut taken) = (bits.peek(), 0);
        for byte in part {
            *byte = symbol(table, &mut word, &mut taken);
        }
        bits.left = bits.left.checked_sub(taken).ok_or(LITERALS)?;
    }
    if bits.left == 0 { Ok(()) } else { Err(LITERALS) }
}

/// Decodes four streams side by side, which keeps the processor busier than one after another.
fn four_streams(table: &Huffman, data: &[u8], out: &mut [u8]) -> Step<()> {
    let (sizes, data) = data.split_first_chunk::<6>().ok_or(EARLY)?;
    let size = |i: usize| usize::from(sizes.get(i).copied().unwrap_or(0)) | usize::from(sizes.get(i + 1).copied().unwrap_or(0)) << 8;
    let (first, data) = data.split_at_checked(size(0)).ok_or(EARLY)?;
    let (second, data) = data.split_at_checked(size(2)).ok_or(EARLY)?;
    let (third, fourth) = data.split_at_checked(size(4)).ok_or(EARLY)?;
    let stream = |data| Bits::new(data).ok_or(LITERALS);
    let (mut a, mut b, mut c, mut d) = (stream(first)?, stream(second)?, stream(third)?, stream(fourth)?);
    let each = out.len().div_ceil(4);
    let (out_a, out) = out.split_at_mut_checked(each).ok_or(LITERALS)?;
    let (out_b, out) = out.split_at_mut_checked(each).ok_or(LITERALS)?;
    let (out_c, out_d) = out.split_at_mut_checked(each).ok_or(LITERALS)?;
    let mut done = 0;
    let parts = out_a.as_chunks_mut::<5>().0.iter_mut().zip(out_b.as_chunks_mut::<5>().0);
    let parts = parts.zip(out_c.as_chunks_mut::<5>().0.iter_mut().zip(out_d.as_chunks_mut::<5>().0));
    for ((to_a, to_b), (to_c, to_d)) in parts {
        // Five symbols take at most 55 bits, so nothing goes below zero.
        if a.left < 64 || b.left < 64 || c.left < 64 || d.left < 64 {
            break;
        }
        let (mut word_a, mut word_b, mut word_c, mut word_d) = (a.peek(), b.peek(), c.peek(), d.peek());
        let (mut taken_a, mut taken_b, mut taken_c, mut taken_d) = (0, 0, 0, 0);
        for i in 0..5 {
            to_a[i] = symbol(table, &mut word_a, &mut taken_a);
            to_b[i] = symbol(table, &mut word_b, &mut taken_b);
            to_c[i] = symbol(table, &mut word_c, &mut taken_c);
            to_d[i] = symbol(table, &mut word_d, &mut taken_d);
        }
        a.left -= taken_a;
        b.left -= taken_b;
        c.left -= taken_c;
        d.left -= taken_d;
        done += 5;
    }
    for (bits, out) in [(&mut a, out_a), (&mut b, out_b), (&mut c, out_c), (&mut d, out_d)] {
        one_stream(table, bits, out.get_mut(done..).ok_or(LITERALS)?)?;
    }
    Ok(())
}

/// What blocks of a frame, and frames after each other, use again.
pub(super) struct Decoder {
    huffman: Box<Huffman>,
    has_huffman: bool,
    /// The codes of literal lengths, offsets and match lengths.
    codes: Box<[Option<Code>; 3]>,
    /// The last three offsets.
    recent: [usize; 3],
    literals: Vec<u8>,
}

impl Decoder {
    pub(super) fn new() -> Self {
        Self {
            huffman: Box::new([0; 1 << HUFFMAN_BITS]),
            has_huffman: false,
            codes: Box::new([None, None, None]),
            recent: [1, 4, 8],
            literals: Vec::new(),
        }
    }

    /// Unpacks every frame of `input`, to at most `limit` bytes.
    pub(super) fn decode(&mut self, input: &[u8], hint: usize, limit: usize) -> Result<Vec<u8>> {
        // The first frame mostly says how much it holds.
        let size = Frame::read(input).ok().flatten().and_then(|f| f.0.size).unwrap_or(hint.min(limit) as u64);
        let size = usize::try_from(size).unwrap_or(usize::MAX);
        if size > limit {
            return Err(too_large(limit));
        }
        // A size no block could reach is not worth believing.
        let most = input.len().div_ceil(4).saturating_mul(MAX_BLOCK);
        let mut out = buffer(size.min(most), limit)?;
        let made = self.frames(input, &mut out, |out, at| {
            let len = out.len().saturating_mul(2).max(at.saturating_add(MAX_BLOCK)).min(limit);
            if len <= out.len() {
                return Err(too_large(limit).into());
            }
            out.try_reserve_exact(len - out.len()).map_err(|_| too_large(limit))?;
            out.resize(len, 0);
            Ok(())
        });
        out.truncate(made.map_err(Stop::error)?);
        Ok(out)
    }

    /// Unpacks frames that hold exactly as many bytes as `out`.
    pub(super) fn decode_into(&mut self, input: &[u8], mut out: &mut [u8]) -> Result<()> {
        let made = self.frames(input, &mut out, |_, _| Err(Stop::Full)).map_err(Stop::error)?;
        if made == out.len() { Ok(()) } else { Err(bad("a Zstandard frame has the wrong size")) }
    }

    fn frames<O: AsMut<[u8]>>(&mut self, mut input: &[u8], out: &mut O, mut grow: impl FnMut(&mut O, usize) -> Step<()>) -> Step<usize> {
        let mut at = 0;
        while !input.is_empty() {
            let Some((frame, mut rest)) = Frame::read(input)? else {
                let size = u32_le(input, 4).ok_or(EARLY)? as usize;
                input = input.get(8..).and_then(|rest| rest.get(size..)).ok_or(EARLY)?;
                continue;
            };
            let start = at;
            self.has_huffman = false;
            *self.codes = [None, None, None];
            self.recent = [1, 4, 8];
            loop {
                let (head, body) = rest.split_first_chunk::<3>().ok_or(EARLY)?;
                let head = u32::from_le_bytes([head[0], head[1], head[2], 0]);
                let (kind, size) = (head >> 1 & 3, (head >> 3) as usize);
                let (body, after) = body.split_at_checked(if kind == 1 { 1 } else { size }).ok_or(EARLY)?;
                if size > MAX_BLOCK {
                    return Err(Stop::Damaged("a Zstandard block is too large"));
                }
                let recent = self.recent;
                loop {
                    let to = out.as_mut().get_mut(start..).unwrap_or_default();
                    match self.block(kind, size, body, to, at - start) {
                        Ok(end) => {
                            at = start + end;
                            break;
                        }
                        Err(Stop::Full) => {
                            self.recent = recent;
                            grow(out, at)?;
                        }
                        Err(stop) => return Err(stop),
                    }
                }
                rest = after;
                if head & 1 == 1 {
                    break;
                }
            }
            if frame.size.is_some_and(|size| size != (at - start) as u64) {
                return Err(Stop::Damaged("a Zstandard frame doesn't hold what it says"));
            }
            if frame.has_checksum {
                let sum = u32_le(rest, 0).ok_or(EARLY)?;
                rest = rest.get(4..).unwrap_or_default();
                if xxh64(out.as_mut().get(start..at).unwrap_or_default()) as u32 != sum && !cfg!(fuzzing) {
                    return Err(Stop::Damaged("its Zstandard checksum is wrong"));
                }
            }
            input = rest;
        }
        Ok(at)
    }

    /// Unpacks a block to `at` in `out`, which starts where the frame does, and gives its end.
    fn block(&mut self, kind: u32, size: usize, body: &[u8], out: &mut [u8], at: usize) -> Step<usize> {
        match kind {
            0 | 1 => {
                let end = at.saturating_add(size);
                let to = out.get_mut(at..end).ok_or(Stop::Full)?;
                if kind == 0 {
                    to.copy_from_slice(body);
                } else {
                    to.fill(body.first().copied().unwrap_or(0));
                }
                Ok(end)
            }
            2 => {
                let mut literals = std::mem::take(&mut self.literals);
                literals.resize(MAX_BLOCK + SPARE, 0);
                let end = self.read_literals(body, &mut literals).and_then(|(count, rest)| {
                    let literals = literals.get(..count + SPARE).ok_or(LITERALS)?;
                    self.sequences(rest, literals, out, at)
                });
                self.literals = literals;
                end
            }
            _ => Err(Stop::Damaged("a Zstandard block is of an unknown kind")),
        }
    }

    /// Reads a block's literals: how many there are, and the bytes after them.
    fn read_literals<'a>(&mut self, data: &'a [u8], out: &mut [u8]) -> Step<(usize, &'a [u8])> {
        let first = *data.first().ok_or(EARLY)?;
        let (kind, format) = (first & 3, first >> 2 & 3);
        let mut head = [0; 8];
        for (to, from) in head.iter_mut().zip(data.iter().take(5)) {
            *to = *from;
        }
        let head = u64::from_le_bytes(head);
        let field = |from: u32, bits: u32| (head >> from & ((1 << bits) - 1)) as usize;
        if kind < 2 {
            let (len, count) = match format {
                0 | 2 => (1, field(3, 5)),
                1 => (2, field(4, 12)),
                _ => (3, field(4, 20)),
            };
            let data = data.get(len..).ok_or(EARLY)?;
            let (body, rest) = data.split_at_checked(if kind == 0 { count } else { 1 }).ok_or(EARLY)?;
            let to = out.get_mut(..count).filter(|_| count <= MAX_BLOCK).ok_or(LITERALS)?;
            if kind == 0 {
                to.copy_from_slice(body);
            } else {
                to.fill(body.first().copied().unwrap_or(0));
            }
            return Ok((count, rest));
        }
        let (len, bits) = match format {
            0 | 1 => (3, 10),
            2 => (4, 14),
            _ => (5, 18),
        };
        let (count, size) = (field(4, bits), field(4 + bits, bits));
        let (mut body, rest) = data.get(len..).and_then(|d| d.split_at_checked(size)).ok_or(EARLY)?;
        let to = out.get_mut(..count).filter(|_| count <= MAX_BLOCK).ok_or(LITERALS)?;
        if kind == 2 {
            body = self.read_huffman(body)?;
        } else if !self.has_huffman {
            return Err(LITERALS);
        }
        if format == 0 {
            one_stream(&self.huffman, &mut Bits::new(body).ok_or(LITERALS)?, to)?;
        } else {
            four_streams(&self.huffman, body, to)?;
        }
        Ok((count, rest))
    }

    /// Reads a Huffman table, and gives the bytes after it.
    fn read_huffman<'a>(&mut self, data: &'a [u8]) -> Step<&'a [u8]> {
        let (&head, data) = data.split_first().ok_or(EARLY)?;
        // Each symbol's weight: 0 for one that isn't used, and more for shorter codes.
        let mut weights = [0_u8; 256];
        let (mut count, rest);
        if head < 128 {
            let (body, after) = data.split_at_checked(usize::from(head)).ok_or(EARLY)?;
            count = read_weights(body, &mut weights)?;
            rest = after;
        } else {
            count = usize::from(head) - 127;
            let (body, after) = data.split_at_checked(count.div_ceil(2)).ok_or(EARLY)?;
            for (pair, byte) in weights.chunks_mut(2).zip(body) {
                for (to, half) in pair.iter_mut().zip([byte >> 4, byte & 15]) {
                    *to = half;
                }
            }
            // An odd number of weights leaves half a byte over.
            if let Some(over) = weights.get_mut(count) {
                *over = 0;
            }
            rest = after;
        }
        if weights.iter().any(|&w| u32::from(w) > HUFFMAN_BITS) {
            return Err(TABLE);
        }
        // The last weight isn't stored: it is what makes the sum a power of two.
        let sum: u32 = weights.iter().filter(|&&w| w > 0).map(|&w| 1 << (w - 1)).sum();
        let longest = sum.checked_ilog2().ok_or(TABLE)? + 1;
        let missing = (1 << longest) - sum;
        if longest > HUFFMAN_BITS || !missing.is_power_of_two() {
            return Err(TABLE);
        }
        *weights.get_mut(count).ok_or(TABLE)? = missing.ilog2() as u8 + 1;
        count += 1;
        // Codes go up from the longest ones, and among those as long from the lowest symbol. All
        // are widened to 11 bits.
        self.has_huffman = false;
        let mut left = self.huffman.as_mut_slice();
        for weight in 1..=longest {
            let entries = 1_usize << (weight - 1 + HUFFMAN_BITS - longest);
            let bits = (longest + 1 - weight) as u16;
            for (symbol, _) in (0..=255_u16).zip(weights.iter().take(count)).filter(|(_, w)| u32::from(**w) == weight) {
                let (part, after) = std::mem::take(&mut left).split_at_mut_checked(entries).ok_or(TABLE)?;
                part.fill(symbol | bits << 8);
                left = after;
            }
        }
        if !left.is_empty() {
            return Err(TABLE);
        }
        self.has_huffman = true;
        Ok(rest)
    }

    /// Reads a block's sequences and does what they say, writing from `at` in `out`.
    fn sequences(&mut self, data: &[u8], literals: &[u8], out: &mut [u8], mut at: usize) -> Step<usize> {
        let (&first, mut data) = data.split_first().ok_or(EARLY)?;
        let byte = |data: &mut &[u8]| data.split_off_first().copied().map(usize::from).ok_or(EARLY);
        let count = match usize::from(first) {
            255 => byte(&mut data)? + (byte(&mut data)? << 8) + 0x7F00,
            n @ 128.. => ((n - 128) << 8) + byte(&mut data)?,
            n => n,
        };
        let end = literals.len().saturating_sub(SPARE);
        let mut from = 0;
        if count > 0 {
            let modes = byte(&mut data)?;
            for (i, part) in [Part::Literals, Part::Offset, Part::Match].into_iter().enumerate() {
                let code = self.codes.get_mut(i).ok_or(TABLE)?;
                match modes >> (6 - 2 * i) & 3 {
                    0 => *code = DEFAULTS.get(i).cloned().flatten(),
                    1 => *code = Some(Code::single(part, byte(&mut data)? as u8)?),
                    2 => {
                        let mut shares = [0; 64];
                        let (count, log, used) = read_shares(data, &mut shares, part.max_log())?;
                        *code = Some(Code::new(part, shares.get(..count).ok_or(TABLE)?, log)?);
                        data = data.get(used..).ok_or(EARLY)?;
                    }
                    _ => {}
                }
            }
            let [Some(by_literals), Some(by_offset), Some(by_match)] = &*self.codes else { return Err(TABLE) };
            let mut bits = Bits::new(data).ok_or(SEQUENCES)?;
            let mut literal_state = bits.take(by_literals.log.into());
            let mut offset_state = bits.take(by_offset.log.into());
            let mut match_state = bits.take(by_match.log.into());
            let mut recent = self.recent;
            for i in (0..count).rev() {
                let for_literals = by_literals.states[literal_state % STATES];
                let for_offset = by_offset.states[offset_state % STATES];
                let for_match = by_match.states[match_state % STATES];
                let mut word = bits.peek();
                let mut taken = 0;
                let mut take = |word: &mut u64, count: u8| {
                    let value = *word >> 1 >> ((63 - count) & 63);
                    *word <<= count & 63;
                    taken += usize::from(count);
                    value as usize
                };
                let offset = for_offset.base as usize + take(&mut word, for_offset.extra);
                let match_len = for_match.base as usize + take(&mut word, for_match.extra);
                // The states take up to 26 bits more.
                if for_offset.extra + for_match.extra + for_literals.extra > 57 - 26 {
                    let used = usize::from(for_offset.extra + for_match.extra);
                    word = Bits { data: bits.data, left: bits.left.wrapping_sub(used) }.peek();
                }
                let literal_len = for_literals.base as usize + take(&mut word, for_literals.extra);
                if i > 0 {
                    literal_state = usize::from(for_literals.next) + take(&mut word, for_literals.bits);
                    match_state = usize::from(for_match.next) + take(&mut word, for_match.bits);
                    offset_state = usize::from(for_offset.next) + take(&mut word, for_offset.bits);
                }
                bits.left = bits.left.wrapping_sub(taken);

                let offset = if offset > 3 {
                    recent = [offset - 3, recent[0], recent[1]];
                    offset - 3
                } else {
                    // One of the last three, or a bit less than the last when no literals come
                    // before it.
                    let offset = match offset + usize::from(literal_len == 0) {
                        1 => recent[0],
                        2 => {
                            recent = [recent[1], recent[0], recent[2]];
                            recent[0]
                        }
                        n => {
                            let offset = if n == 3 { recent[2] } else { recent[0].wrapping_sub(1) };
                            recent = [offset, recent[0], recent[1]];
                            offset
                        }
                    };
                    if offset == 0 {
                        return Err(SEQUENCES);
                    }
                    offset
                };
                if bits.is_over() || literal_len > end - from {
                    return Err(SEQUENCES);
                }
                // Most copies are short, and one of a fixed size is much faster.
                match (literals.get(from..from + 16), out.get_mut(at..at + 16)) {
                    (Some(from), Some(to)) if literal_len <= 16 => to.copy_from_slice(from),
                    _ => {
                        let to = out.get_mut(at..at + literal_len).ok_or(Stop::Full)?;
                        to.copy_from_slice(literals.get(from..from + literal_len).ok_or(SEQUENCES)?);
                    }
                }
                from += literal_len;
                at += literal_len;
                let start = at.checked_sub(offset).ok_or(SEQUENCES)?;
                let after = at + match_len;
                if after > out.len() {
                    return Err(Stop::Full);
                }
                if offset >= 16 && match_len <= 64 && after + 16 <= out.len() {
                    let mut done = 0;
                    while done < match_len {
                        out.copy_within(start + done..start + done + 16, at + done);
                        done += 16;
                    }
                } else {
                    copy_back(out, at, offset, match_len).ok_or(SEQUENCES)?;
                }
                at = after;
            }
            if bits.left != 0 {
                return Err(SEQUENCES);
            }
            self.recent = recent;
        } else if !data.is_empty() {
            return Err(SEQUENCES);
        }
        let last = literals.get(from..end).ok_or(SEQUENCES)?;
        let after = at + last.len();
        out.get_mut(at..after).ok_or(Stop::Full)?.copy_from_slice(last);
        Ok(after)
    }
}

/// Reads weights coded with finite state entropy, two states taking turns.
fn read_weights(data: &[u8], weights: &mut [u8; 256]) -> Step<usize> {
    let mut shares = [0; 16];
    let (count, log, used) = read_shares(data, &mut shares, 6)?;
    let mut states = [(0_u8, 0_u16, 0_u8); 64];
    spread(shares.get(..count).ok_or(TABLE)?, log, |at, symbol, next, bits| {
        *states.get_mut(at).ok_or(TABLE)? = (symbol, next, bits);
        Ok(())
    })?;
    let mut bits = Bits::new(data.get(used..).ok_or(EARLY)?).ok_or(TABLE)?;
    let mut now = bits.take(log.into());
    let mut other = bits.take(log.into());
    if bits.is_over() {
        return Err(TABLE);
    }
    let mut made = 0;
    let mut put = |weight: u8| {
        // The last symbol's weight is worked out from the others, so 255 is the most.
        *weights.get_mut(made).filter(|_| made < 255).ok_or(TABLE)? = weight;
        made += 1;
        Ok::<_, Stop>(made)
    };
    loop {
        let (weight, next, more) = states[now % 64];
        put(weight)?;
        now = usize::from(next) + bits.take(more.into());
        if bits.is_over() {
            return put(states[other % 64].0);
        }
        std::mem::swap(&mut now, &mut other);
    }
}

/// What a frame says about itself.
struct Frame {
    size: Option<u64>,
    has_checksum: bool,
}

impl Frame {
    /// The frame `input` starts with and the bytes after its header; none for one to skip.
    fn read(input: &[u8]) -> Step<Option<(Self, &[u8])>> {
        let magic = u32_le(input, 0).ok_or(EARLY)?;
        if magic & !15 == 0x184D_2A50 {
            return Ok(None);
        }
        if magic != MAGIC {
            return Err(Stop::Damaged("it is not a Zstandard frame"));
        }
        let (&flags, mut rest) = input.get(4..).and_then(<[u8]>::split_first).ok_or(EARLY)?;
        if flags & 8 != 0 {
            return Err(Stop::Damaged("a Zstandard frame sets a bit that means nothing"));
        }
        let is_single = flags & 32 != 0;
        let mut number = |len: usize| {
            let (bytes, after) = rest.split_at_checked(len).ok_or(EARLY)?;
            rest = after;
            Ok::<_, Stop>(bytes.iter().rev().fold(0_u64, |n, &b| n << 8 | u64::from(b)))
        };
        // How far back offsets may go matters only to a reader that keeps less than everything.
        number(usize::from(!is_single))?;
        let dictionary = number([0, 1, 2, 4][usize::from(flags & 3)])?;
        if dictionary != 0 {
            return Err(Error::Unsupported("Zstandard chunks packed with a dictionary".into()).into());
        }
        let size = match flags >> 6 {
            0 if is_single => Some(number(1)?),
            0 => None,
            1 => Some(number(2)? + 256),
            2 => Some(number(4)?),
            _ => Some(number(8)?),
        };
        Ok(Some((Self { size, has_checksum: flags & 4 != 0 }, rest)))
    }
}

/// The 64-bit xxHash of some bytes, with the seed 0.
fn xxh64(data: &[u8]) -> u64 {
    const P: [u64; 5] = [0x9E37_79B1_85EB_CA87, 0xC2B2_AE3D_27D4_EB4F, 0x1656_67B1_9E37_79F9, 0x85EB_CA77_C2B2_AE63, 0x27D4_EB2F_1656_67C5];
    let round = |sum: u64, word: u64| sum.wrapping_add(word.wrapping_mul(P[1])).rotate_left(31).wrapping_mul(P[0]);
    let (stripes, rest) = data.as_chunks::<32>();
    let mut hash = P[4];
    if !stripes.is_empty() {
        let mut sums = [P[0].wrapping_add(P[1]), P[1], 0, P[0].wrapping_neg()];
        for stripe in stripes {
            for (sum, word) in sums.iter_mut().zip(stripe.as_chunks().0) {
                *sum = round(*sum, u64::from_le_bytes(*word));
            }
        }
        hash = sums.iter().zip([1, 7, 12, 18]).fold(0, |h: u64, (s, by)| h.wrapping_add(s.rotate_left(by)));
        for sum in sums {
            hash = (hash ^ round(0, sum)).wrapping_mul(P[0]).wrapping_add(P[3]);
        }
    }
    hash = hash.wrapping_add(data.len() as u64);
    let (words, rest) = rest.as_chunks();
    for word in words {
        hash = (hash ^ round(0, u64::from_le_bytes(*word))).rotate_left(27).wrapping_mul(P[0]).wrapping_add(P[3]);
    }
    let (halves, rest) = rest.as_chunks();
    for half in halves {
        let half = u64::from(u32::from_le_bytes(*half)).wrapping_mul(P[0]);
        hash = (hash ^ half).rotate_left(23).wrapping_mul(P[1]).wrapping_add(P[2]);
    }
    for &byte in rest {
        hash = (hash ^ u64::from(byte).wrapping_mul(P[4])).rotate_left(11).wrapping_mul(P[0]);
    }
    hash = (hash ^ hash >> 33).wrapping_mul(P[1]);
    hash = (hash ^ hash >> 29).wrapping_mul(P[2]);
    hash ^ hash >> 32
}
