//! Packet headers (T.800 B.10): which code-blocks a packet adds passes to, and how many bytes.

use crate::geometry::{BandCells, TileComp, bands};
use crate::header::{BYPASS, TERMALL};
use crate::{Error, Result};

/// The end of a linked list.
const NONE: u32 = u32::MAX;
/// More blocks than this in one precinct is refused.
const BLOCKS: usize = 1 << 22;

/// Why a header didn't parse.
pub(crate) enum Stop {
    /// The bytes given end inside it.
    Short,
    /// It breaks the rules.
    Damaged,
}

/// Reads bits, skipping the 0 stuffed after an 0xFF byte.
struct Bits<'a> {
    data: &'a [u8],
    at: usize,
    byte: u32,
    left: u32,
}

impl<'a> Bits<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, at: 0, byte: 0, left: 0 }
    }

    #[inline]
    fn bit(&mut self) -> std::result::Result<u32, Stop> {
        if self.left == 0 {
            let next = u32::from(*self.data.get(self.at).ok_or(Stop::Short)?);
            self.left = if self.byte == 0xff { 7 } else { 8 };
            self.byte = next;
            self.at += 1;
        }
        self.left -= 1;
        Ok((self.byte >> self.left) & 1)
    }

    fn bits(&mut self, n: u32) -> std::result::Result<u32, Stop> {
        let mut v = 0;
        for _ in 0..n {
            v = (v << 1) | self.bit()?;
        }
        Ok(v)
    }

    /// Where the bytes after the header start.
    fn finish(self) -> std::result::Result<usize, Stop> {
        if self.byte == 0xff {
            if self.at >= self.data.len() {
                return Err(Stop::Short);
            }
            return Ok(self.at + 1);
        }
        Ok(self.at)
    }
}

/// A tag tree (B.10.2): each node holds the least of its four children, and only what a threshold
/// asks is read.
#[derive(Clone, Default)]
struct TagTree {
    /// Each level's width and first node, leaves first.
    levels: Vec<(u32, u32)>,
    /// The bound known so far, twice, plus 1 once it is the value.
    nodes: Vec<u32>,
}

impl TagTree {
    fn new(w: u32, h: u32) -> Self {
        let (mut w, mut h) = (w.max(1), h.max(1));
        let mut levels = Vec::new();
        let mut first = 0;
        loop {
            levels.push((w, first));
            first += w * h;
            if w == 1 && h == 1 {
                break;
            }
            (w, h) = (w.div_ceil(2), h.div_ceil(2));
        }
        Self { levels, nodes: vec![0; first as usize] }
    }

    /// The leaf's value when it is below `threshold`.
    fn below(&mut self, x: u32, y: u32, threshold: u32, bits: &mut Bits<'_>) -> std::result::Result<Option<u32>, Stop> {
        let mut low = 0;
        let mut known = false;
        for (level, &(w, first)) in self.levels.iter().enumerate().rev() {
            let i = first + (y >> level) * w + (x >> level);
            let Some(node) = self.nodes.get_mut(i as usize) else { return Err(Stop::Damaged) };
            known = *node & 1 != 0;
            low = low.max(*node >> 1);
            while !known && low < threshold {
                if bits.bit()? == 1 {
                    known = true;
                } else {
                    low += 1;
                }
            }
            *node = (low << 1) | u32::from(known);
        }
        Ok((known && low < threshold).then_some(low))
    }
}

/// Coded bytes one packet adds to a block.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Chunk {
    pub at: u64,
    pub len: u32,
    next: u32,
    pub layer: u16,
    pub passes: u8,
    /// Whether these passes start a new codeword segment.
    pub starts: bool,
    /// Whether the file ends before all its bytes.
    pub cut: bool,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Block {
    pub zero_planes: u8,
    included: bool,
    lblock: u8,
    passes: u8,
    first: u32,
    last: u32,
}

const EMPTY: Block = Block { zero_planes: 0, included: false, lblock: 3, passes: 0, first: NONE, last: NONE };

/// One band's part of a precinct.
#[derive(Clone)]
pub(crate) struct PrecinctBand {
    pub cells: BandCells,
    pub blocks: Vec<Block>,
    inclusion: TagTree,
    zeros: TagTree,
}

/// What a precinct's packets have said so far.
#[derive(Clone, Default)]
pub(crate) struct Precinct {
    pub bands: Vec<PrecinctBand>,
    chunks: Vec<Chunk>,
    /// Packets read.
    pub layers: u16,
    /// Whether the tag trees were dropped, every packet being read.
    done: bool,
}

/// How many passes the codeword segment starting at pass `pass` holds.
fn segment_passes(style: u8, pass: u8) -> u8 {
    if style & TERMALL != 0 {
        1
    } else if style & BYPASS != 0 {
        match pass {
            0..10 => 10 - pass,
            // From the fifth plane on: two raw passes, then one arithmetic-coded.
            p => match (p - 10) % 3 {
                0 => 2,
                _ => 1,
            },
        }
    } else {
        u8::MAX
    }
}

impl Precinct {
    /// A rough size in memory.
    pub fn bytes(&self) -> usize {
        let blocks: usize = self.bands.iter().map(|b| b.blocks.len()).sum();
        128 + blocks * (size_of::<Block>() + 12) + self.chunks.len() * size_of::<Chunk>()
    }

    /// The chunks of a block, in order.
    pub fn chunks(&self, block: &Block) -> impl Iterator<Item = &Chunk> {
        let mut at = block.first;
        std::iter::from_fn(move || {
            let c = self.chunks.get(at as usize)?;
            at = c.next;
            Some(c)
        })
    }

    fn fill(&mut self, comp: &TileComp, res: u8, i: u32, j: u32) -> Result<()> {
        let mut total = 0usize;
        for b in 0..bands(res) {
            let cells = comp.cells(res, b, i, j);
            total = total.saturating_add(cells.count());
            if total > BLOCKS {
                return Err(Error::TooLarge("a precinct has more than 4 million code-blocks".into()));
            }
            self.bands.push(PrecinctBand {
                cells,
                blocks: vec![EMPTY; cells.count()],
                inclusion: TagTree::new(cells.across, cells.down),
                zeros: TagTree::new(cells.across, cells.down),
            });
        }
        Ok(())
    }

    /// Forgets the tag trees once every layer is read.
    pub fn finish(&mut self) {
        self.done = true;
        for b in &mut self.bands {
            b.inclusion = TagTree::default();
            b.zeros = TagTree::default();
        }
    }

    /// Reads one packet's header from `data`. `at` maps an offset past the header to where the
    /// packet's body starts in the file, and the body can't pass `end`. Returns the header's length
    /// and the body's. A header that fails adds nothing.
    pub fn read(
        &mut self,
        data: &[u8],
        body_at: impl Fn(usize) -> u64,
        end: u64,
        comp: &TileComp,
        key: (u8, u32, u32),
        layer: u16,
    ) -> std::result::Result<(usize, u64), ReadStop> {
        let first = self.chunks.len();
        let read = self.header(data, comp, key, layer);
        let start = read.as_ref().map_or(0, |r| body_at(r.0));
        for c in self.chunks.iter_mut().skip(first) {
            if read.is_err() {
                (c.len, c.passes) = (0, 0);
                continue;
            }
            c.at = c.at.saturating_add(start);
            let room = end.saturating_sub(c.at);
            if u64::from(c.len) > room {
                c.len = room as u32;
                c.cut = true;
            }
        }
        read
    }

    /// The header itself: offsets are from the body's start.
    fn header(&mut self, data: &[u8], comp: &TileComp, key: (u8, u32, u32), layer: u16) -> std::result::Result<(usize, u64), ReadStop> {
        if self.done {
            return Err(ReadStop::Stop(Stop::Damaged));
        }
        let mut bits = Bits::new(data);
        self.layers = layer.saturating_add(1);
        if bits.bit()? == 0 {
            let n = bits.finish()?;
            return Ok((n, 0));
        }
        if self.bands.is_empty() {
            self.fill(comp, key.0, key.1, key.2).map_err(ReadStop::Error)?;
        }
        let style = comp.coding.style;
        let mut body = 0u64;
        for band in &mut self.bands {
            let across = band.cells.across;
            if across == 0 {
                continue;
            }
            for (index, block) in band.blocks.iter_mut().enumerate() {
                let (x, y) = (index as u32 % across, index as u32 / across);
                if block.included {
                    if bits.bit()? == 0 {
                        continue;
                    }
                } else {
                    if band.inclusion.below(x, y, u32::from(layer) + 1, &mut bits)?.is_none() {
                        continue;
                    }
                    let zeros = band.zeros.below(x, y, 80, &mut bits)?.ok_or(Stop::Damaged)?;
                    block.zero_planes = zeros as u8;
                    block.included = true;
                }
                let mut passes = passes(&mut bits)?;
                while bits.bit()? == 1 {
                    block.lblock = block.lblock.saturating_add(1);
                    if block.lblock > 32 {
                        return Err(Stop::Damaged.into());
                    }
                }
                while passes > 0 {
                    // The segment the next pass belongs to, and what is left of it.
                    let (starts, room) = room(style, block.passes);
                    let n = passes.min(room);
                    let width = u32::from(block.lblock) + n.ilog2();
                    if width > 32 {
                        return Err(Stop::Damaged.into());
                    }
                    let len = bits.bits(width)?;
                    let id = self.chunks.len() as u32;
                    self.chunks.push(Chunk { at: body, len, next: NONE, layer, passes: n, starts, cut: false });
                    match self.chunks.get_mut(block.last as usize) {
                        Some(last) if block.last != NONE => last.next = id,
                        _ => block.first = id,
                    }
                    block.last = id;
                    block.passes = block.passes.checked_add(n).ok_or(Stop::Damaged)?;
                    body += u64::from(len);
                    passes -= n;
                }
            }
        }
        let n = bits.finish()?;
        Ok((n, body))
    }
}

/// For a block with `done` passes: whether the next starts a segment, and how many passes that
/// segment can still take.
fn room(style: u8, done: u8) -> (bool, u8) {
    if style & (TERMALL | BYPASS) == 0 {
        return (done == 0, u8::MAX);
    }
    let whole = segment_passes(style, done);
    let starts = done == 0 || style & TERMALL != 0 || (done >= 10 && (done - 10) % 3 != 1);
    (starts, whole)
}

/// The number of coding passes (Table B.4).
fn passes(bits: &mut Bits<'_>) -> std::result::Result<u8, Stop> {
    if bits.bit()? == 0 {
        return Ok(1);
    }
    if bits.bit()? == 0 {
        return Ok(2);
    }
    let v = bits.bits(2)?;
    if v < 3 {
        return Ok(3 + v as u8);
    }
    let v = bits.bits(5)?;
    if v < 31 {
        return Ok(6 + v as u8);
    }
    Ok((37 + bits.bits(7)?) as u8)
}

/// Why a packet wasn't read.
pub(crate) enum ReadStop {
    Stop(Stop),
    Error(Error),
}

impl From<Stop> for ReadStop {
    fn from(s: Stop) -> Self {
        Self::Stop(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bypass_segments_are_ten_then_two_one() {
        let mut done = 0u8;
        let mut sizes = Vec::new();
        while done < 19 {
            let (starts, n) = room(BYPASS, done);
            assert!(starts);
            sizes.push(n);
            done += n;
        }
        assert_eq!(sizes, [10, 2, 1, 2, 1, 2, 1]);
        // A segment cut between layers carries on.
        assert_eq!(room(BYPASS, 4), (false, 6));
        assert_eq!(room(BYPASS, 11), (false, 1));
        assert_eq!(room(BYPASS, 12), (true, 1));
        assert_eq!(room(BYPASS | TERMALL, 4), (true, 1));
    }

    #[test]
    fn a_stuffed_bit_is_skipped() {
        let mut b = Bits::new(&[0xff, 0x7f, 0x80]);
        assert!(matches!(b.bits(15), Ok(0x7fff)));
        assert!(matches!(b.bit(), Ok(1)));
    }
}
