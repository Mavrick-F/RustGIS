//! Getting a long chain of blocks of data descriptors in few round trips.
//!
//! A file with tens of thousands of chunks has hundreds of these blocks, spread over all of it, and
//! only a block says where the next one is. A source that fetches would take a round trip for each.
//! So here the places of many are guessed, and what holds them is asked for together. The guesses
//! only decide what is fetched early: the directory is still read along the chain itself.
//!
//! What the guesses go by: a block is written right before the first of the elements it lists, and
//! blocks list equally many. A compressed chunk has a small header with a reference number, which
//! mostly goes up by one from chunk to chunk. A few of these headers, from anywhere in the file,
//! tell how many chunks there are up to that place, and so between which of them a block has to be.

use std::collections::BTreeMap;
use std::ops::Range;

use super::element::{COMPRESSED, Record};
use crate::{Error, Result, Source};

/// Chains with fewer blocks left than this are followed one by one.
const MIN_BLOCKS: u64 = 8;
/// The end of a file, where most of what describes it is.
const TAIL: u64 = 1 << 18;
const MAX_SAMPLES: u64 = 128;
/// The most bytes to look for a block in: more of them wait until its place is better known.
const MAX_WINDOW: u64 = 1 << 15;
/// The most chunks that a guess allows for others of a dataset's elements among them.
const MAX_SLACK: u64 = 2;
const MAX_ROUNDS: usize = 1000;
/// Bytes of a compressed element's header with the parameters of the coders that matter here.
const HEADER: u64 = 16;

struct Block {
    next: u64,
    /// The first compressed chunk it lists, and the one after its last.
    chunks: Option<Range<u64>>,
}

struct Chain<'a> {
    src: &'a dyn Source,
    len: u64,
    /// Descriptors in each block, and the bytes of one.
    count: u16,
    size: u64,
    blocks: BTreeMap<u64, Block>,
    /// The places where chunks start, by number.
    marks: BTreeMap<u64, u64>,
}

/// Asks the source for the blocks after the first one, which is at `first`. Returns without an
/// error when there is nothing more to ask, or no use in it.
pub(super) fn prefetch(src: &dyn Source, first: u64) -> Result<()> {
    let Some(len) = src.len() else { return Ok(()) };
    let Ok(head) = src.read(first, 6) else { return Ok(()) };
    let mut head = Record(&head);
    let (count, next) = (head.u16()?, u64::from(head.u32()?));
    let size = 6 + 12 * u64::from(count);
    let span = next.saturating_sub(first);
    let left = len.saturating_sub(next) / span.max(1);
    if span == 0 || count < 2 || left < MIN_BLOCKS {
        return Ok(());
    }
    let mut chain = Chain { src, len, count, size, blocks: BTreeMap::new(), marks: BTreeMap::new() };
    // Together with the next block, pieces from all over the file, each of a few chunks.
    let samples = (left / 2).clamp(4, MAX_SAMPLES);
    let piece = (span / u64::from(count) * 10).clamp(1 << 12, 1 << 16);
    let step = (len - next) / samples;
    let mut wanted = vec![first..first + size, next..next + size, len.saturating_sub(TAIL)..len];
    wanted.extend((0..samples).map(|n| next + step / 2 + n * step).map(|at| at..at + piece));
    let mut asked: Vec<Range<u64>> = Vec::new();
    for _ in 0..MAX_ROUNDS {
        wanted.iter_mut().for_each(|r| r.end = r.end.min(len));
        wanted.retain(|r| r.start < r.end && !asked.contains(r));
        let Some(first) = wanted.first() else { break };
        src.prepare(&wanted)?;
        if matches!(chain.held(first), Err(Error::Missing { .. })) {
            // This source gets one range at a time, so guesses would only cost more.
            break;
        }
        wanted.iter().for_each(|r| chain.learn(r));
        asked.append(&mut wanted);
        wanted = chain.wanted();
    }
    Ok(())
}

impl Chain<'_> {
    fn held(&self, range: &Range<u64>) -> Result<std::borrow::Cow<'_, [u8]>> {
        self.src.read(range.start, usize::try_from(range.end - range.start).unwrap_or(usize::MAX))
    }

    /// Looks for blocks and for headers of chunks.
    fn learn(&mut self, range: &Range<u64>) {
        let Ok(bytes) = self.held(range).map(|b| b.into_owned()) else { return };
        let count = self.count.to_be_bytes();
        let mut before: Option<(u64, u64)> = None;
        for (at, start) in (range.start..).zip(0..bytes.len()) {
            let rest = bytes.get(start..).unwrap_or_default();
            if rest.starts_with(&count) {
                self.block(at, rest);
            }
            let Some(chunk) = header(rest) else { continue };
            // Two in a row aren't there by accident.
            if let Some((place, last)) = before
                && last + 1 == chunk
            {
                self.marks.extend([(last, place), (chunk, at)]);
            }
            before = Some((at, chunk));
        }
    }

    fn block(&mut self, at: u64, bytes: &[u8]) {
        let Some(list) = bytes.get(6..self.size as usize) else { return };
        let next = Record(bytes.get(2..).unwrap_or_default()).u32().map_or(0, u64::from);
        if next != 0 && (next <= at || next >= self.len) {
            return;
        }
        let mut list = Record(list);
        let (mut chunks, mut marks): (Option<Range<u64>>, _) = (None, Vec::new());
        for n in 0..self.count {
            let (Ok((tag, reference)), Ok(place), Ok(_)) = (list.id(), list.u32(), list.u32()) else { return };
            // Its first element follows it. This also tells a block from other bytes.
            if n == 0 && at > 4 && u64::from(place) != at + self.size {
                return;
            }
            if tag == COMPRESSED {
                let chunk = u64::from(reference);
                chunks = Some(chunks.map_or(chunk, |c| c.start)..chunk + 1);
                marks.push((chunk, u64::from(place).saturating_sub(HEADER)));
            }
        }
        self.marks.extend(marks);
        self.blocks.insert(at, Block { next, chunks });
    }

    /// The blocks that a known one leads to, and pieces of the file that have others in them.
    fn wanted(&self) -> Vec<Range<u64>> {
        let ahead = self.blocks.values().map(|b| b.next).filter(|next| *next != 0 && !self.blocks.contains_key(next));
        let mut out: Vec<Range<u64>> = ahead.map(|at| at..at + self.size).collect();
        // Numbers only help where they go up.
        let mut marks: Vec<(u64, u64)> = Vec::new();
        for (&chunk, &place) in &self.marks {
            if marks.last().is_none_or(|m| m.1 < place) {
                marks.push((chunk, place));
            }
        }
        let each = u64::from(self.count) / 2;
        for (block, (&at, after)) in self.blocks.values().zip(self.blocks.iter().skip(1)) {
            let (Some(before), Some(after)) = (&block.chunks, &after.chunks) else { continue };
            if block.next >= at || after.start <= before.end {
                continue;
            }
            // Between them are some full blocks. Where a dataset ends one lists other things too, so
            // that it has fewer chunks: such ends are taken to be spread evenly.
            let chunks = after.start - before.end;
            let blocks = (chunks + each / 2) / each;
            let slack = (chunks.abs_diff(blocks * each) / 2).min(MAX_SLACK);
            for n in 1..blocks {
                let chunk = before.end + chunks * n / blocks;
                let (Some(from), Some(to)) = (place(&marks, chunk.saturating_sub(slack)), place(&marks, chunk + slack)) else { continue };
                let window = from.0.saturating_sub(from.1)..to.0 + to.1 + self.size;
                if window.end - window.start <= MAX_WINDOW + self.size {
                    out.push(window);
                }
            }
        }
        out
    }
}

/// The reference number in the header of a compressed chunk, if there is one at the start.
fn header(bytes: &[u8]) -> Option<u64> {
    match bytes {
        &[0, 3, 0, 0, a, b, c, d, high, low, 0, 0, 0, 0..=7, ..] if [a, b, c, d] != [0; 4] => Some(u16::from_be_bytes([high, low]).into()),
        _ => None,
    }
}

/// About where a chunk starts, and how far off that can be, from the nearest ones on both sides.
fn place(marks: &[(u64, u64)], chunk: u64) -> Option<(u64, u64)> {
    let n = marks.partition_point(|m| m.0 < chunk);
    let (&(low, from), &(high, to)) = (marks.get(n.checked_sub(1)?)?, marks.get(n)?);
    let share = |n: u64| (to - from) / (high - low).max(1) * n;
    let nearest = share((chunk - low).min(high - chunk));
    Some((from + share(chunk - low), 512 + nearest / 16))
}
