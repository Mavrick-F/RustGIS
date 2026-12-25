//! Where each tile's parts are in the codestream.
//!
//! Without a list of them (TLM), each tile-part only says where the next starts, so finding one in
//! the middle of a remote file takes a round trip for each before it. To take fewer, a scan reads
//! a stretch near where the tiles wanted should be, up to the first tile-part marker in it
//! (packet data can't hold one: after 0xFF its bytes stay below 0x90), and a second chain goes on
//! from there. A chain that starts at a marker found so is trusted once the part it names ends
//! where another starts, and dropped if the chain before it passes over its start. The bytes
//! scanned are bounded, and a source that holds the file already is never scanned.

use std::collections::{HashMap, HashSet};
use std::ops::Range;

use crate::header::{Main, SOT};
use crate::read::{Cur, need};
use crate::{Error, Result, Source};

/// What a tile-part's header is fetched with while following a chain: the header and, in most
/// files, its packet lengths.
const HOP: u64 = 512;
/// What may be scanned: this share of the codestream, or the least below if that is more.
const SCAN_SHARE: u64 = 80;
const SCAN_LEAST: u64 = 1024 << 10;
/// A chain this many tiles from what is wanted is followed without scanning.
const NEAR: u32 = 6;
/// Scans at once.
const SCANS: u64 = 16;
/// The saved form's first bytes: a name and a version.
const MAGIC: &[u8; 8] = b"RGJ2KIX\x01";

/// One tile-part.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Part {
    pub at: u64,
    /// Where it ends, at most the codestream's end.
    pub end: u64,
    /// Its place in the codestream, for the packed headers of the main header.
    pub ordinal: u32,
    pub number: u8,
    /// Whether it has no length of its own and runs to the codestream's end.
    pub open: bool,
}

#[derive(Debug, Clone, Copy)]
struct Entry {
    tile: u32,
    part: Part,
    /// The number of parts its tile says it has; 0 for not said.
    count: u8,
}

/// Tile-parts that follow each other.
struct Chain {
    start: u64,
    entries: Vec<Entry>,
    next: u64,
    ended: bool,
    /// Tile-parts left out: their tiles don't exist.
    skipped: u32,
    /// How many entries [`Index::parts`] has.
    trusted: usize,
    notes: Vec<String>,
}

impl Chain {
    fn new(start: u64) -> Self {
        Self { start, entries: Vec::new(), next: start, ended: false, skipped: 0, trusted: 0, notes: Vec::new() }
    }

    fn end(&mut self, why: &str) {
        self.ended = true;
        self.notes.push(format!("{why} (at byte {}); later tiles are missing", self.next));
    }

    fn last_tile(&self) -> Option<u32> {
        self.entries.last().map(|e| e.tile)
    }
}

/// A stretch being searched for a tile-part's start.
struct Scan {
    at: u64,
    /// Where the chain after it starts.
    until: u64,
    chunk: u64,
    /// Bytes it may still read: twice what a tile-part takes, which finds the next one unless the
    /// tiles are very uneven.
    left: u64,
}

/// Every tile-part found so far.
pub(crate) struct Index {
    /// By where they start; the first starts at the first tile-part.
    chains: Vec<Chain>,
    scans: Vec<Scan>,
    parts: HashMap<u32, Vec<Part>>,
    counts: HashMap<u32, u8>,
    /// Tiles with more parts than they say: only the whole codestream shows them all.
    miscounted: HashSet<u32>,
    /// Bytes that may still be scanned; a scan that started may take a little more.
    budget: u64,
    /// The chains come from a list, not from the tile-parts themselves.
    listed: bool,
    /// Whether [`Index::check_packed`] is done.
    checked: bool,
}

impl Index {
    pub fn new(main: &Main, end: u64) -> Self {
        let mut index = Self::walking(main, end);
        let tiles = main.siz.tiles();
        let total: u64 = main.tlm.iter().map(|l| u64::from(l.len)).sum();
        let fits = main.end.saturating_add(total) <= end;
        if !main.tlm.is_empty() && fits && main.tlm.iter().all(|l| l.len >= 14 && l.tile < tiles) {
            index.list(main.tlm.iter().map(|l| (l.tile, l.len, 0, 0)));
        }
        index
    }

    fn walking(main: &Main, end: u64) -> Self {
        // Packed headers in the main header go by a part's place, which only the plain walk knows.
        let scans = end < u64::MAX && main.ppm.is_none() && main.plm.is_empty();
        let budget = if scans { ((end - main.end.min(end)) / SCAN_SHARE).max(SCAN_LEAST) } else { 0 };
        Self {
            chains: vec![Chain::new(main.end)],
            scans: Vec::new(),
            parts: HashMap::new(),
            counts: HashMap::new(),
            miscounted: HashSet::new(),
            budget,
            listed: false,
            checked: false,
        }
    }

    /// Takes the tile-parts from a list of tile, length, number and count.
    fn list(&mut self, parts: impl Iterator<Item = (u32, u32, u8, u8)>) {
        let Some(chain) = self.chains.first_mut() else { return };
        for (i, (tile, len, number, count)) in parts.enumerate() {
            let end = chain.next + u64::from(len);
            let part = Part { at: chain.next, end, ordinal: i as u32, number, open: false };
            chain.entries.push(Entry { tile, part, count });
            chain.next = end;
        }
        chain.ended = true;
        self.listed = true;
        self.trust();
    }

    /// What was wrong with the codestream, as far as it was followed.
    pub fn notes(&self) -> impl Iterator<Item = &String> {
        self.chains.iter().take(1).flat_map(|c| &c.notes)
    }

    /// Whether the parts come from a list that each part's header must confirm.
    pub fn is_listed(&self) -> bool {
        self.listed
    }

    /// The list was wrong: walk instead.
    pub fn distrust_list(&mut self, main: &Main, end: u64) {
        *self = Self::walking(main, end);
        if let Some(c) = self.chains.first_mut() {
            c.notes.push("the list of tile-parts doesn't match the file and was ignored".into());
        }
    }

    fn done(&self) -> bool {
        self.chains.len() == 1 && self.chains.first().is_some_and(|c| c.ended)
    }

    fn resolved(&self, tile: u32) -> bool {
        self.done()
            || (!self.miscounted.contains(&tile)
                && self.counts.get(&tile).is_some_and(|&n| n > 0 && self.parts.get(&tile).map_or(0, Vec::len) >= usize::from(n)))
    }

    /// The parts of a tile, in the file's order.
    pub fn tile(&mut self, src: &dyn Source, main: &Main, end: u64, tile: u32) -> Result<Vec<Part>> {
        match self.resolve(src, main, end, &[tile])?.first() {
            Some(r) => Err(Error::Missing { at: r.start, len: r.end - r.start }),
            None => {
                // `Packets` puts them in order.
                let mut parts = self.parts.get(&tile).cloned().unwrap_or_default();
                parts.sort_by_key(|p| p.at);
                Ok(parts)
            }
        }
    }

    pub fn is_found(&self, tile: u32) -> bool {
        self.resolved(tile)
    }

    /// The tile's packets go on past its last part: some writers declare one part too few. Looks
    /// through the whole codestream for more, and says whether there are any.
    pub fn more(&mut self, src: &dyn Source, main: &Main, end: u64, tile: u32, known: usize) -> Result<bool> {
        if !self.done() {
            self.miscounted.insert(tile);
        }
        Ok(self.tile(src, main, end, tile)?.len() > known)
    }

    /// Packed packet headers in the main header go to the tile-parts by place: with another number
    /// of parts than there are headers for, they can be another part's. Follows the whole
    /// codestream, and says so in the notes.
    pub fn check_packed(&mut self, src: &dyn Source, main: &Main, end: u64, tile: u32) -> Result<()> {
        let Some(ppm) = &main.ppm else { return Ok(()) };
        if self.checked {
            return Ok(());
        }
        self.miscounted.insert(tile);
        self.tile(src, main, end, tile)?;
        self.checked = true;
        if let Some(c) = self.chains.first_mut()
            && c.entries.len() + c.skipped as usize != ppm.len()
        {
            c.notes.push(format!(
                "the main header has packet headers for {} tile-parts and the file has {}; samples may be wrong",
                ppm.len(),
                c.entries.len() + c.skipped as usize
            ));
        }
        Ok(())
    }

    /// Finds the parts of these tiles (in ascending order) as far as the source holds what that
    /// takes. Returns the ranges to fetch next, the most useful first; none once all are found.
    pub fn resolve(&mut self, src: &dyn Source, main: &Main, end: u64, tiles: &[u32]) -> Result<Vec<Range<u64>>> {
        loop {
            let left: Vec<u32> = tiles.iter().copied().filter(|&t| !self.resolved(t)).collect();
            if left.is_empty() {
                return Ok(Vec::new());
            }
            let mut wanted = Vec::new();
            let mut moved = false;
            for i in self.relevant(&left, main) {
                // One step a turn, so that a chain stops once the tiles are found.
                let Some(chain) = self.chains.get_mut(i) else { continue };
                match step(chain, src, main, end) {
                    Ok(()) => moved = true,
                    Err(Error::Missing { at, len }) => wanted.push(at..at.saturating_add(len)),
                    Err(e) => return Err(e),
                }
            }
            if moved {
                self.join();
                continue;
            }
            if self.scan(src, main, end)? {
                self.join();
                continue;
            }
            if self.scans.is_empty() {
                self.aim(&left, main, end);
                if !self.scans.is_empty() && self.scan(src, main, end)? {
                    continue;
                }
            }
            for s in &self.scans {
                wanted.push(s.at..(s.at + s.chunk).min(s.until));
            }
            return Ok(wanted);
        }
    }

    /// The chains that lead to the tiles left, taking tiles to come in ascending order; if that
    /// leaves none, all that go on.
    fn relevant(&self, left: &[u32], main: &Main) -> Vec<usize> {
        let open = |i: &usize| self.chains.get(*i).is_some_and(|c| !c.ended);
        let mut out: Vec<usize> = (0..self.chains.len())
            .filter(open)
            .filter(|&i| {
                let from = self.chains.get(i).and_then(Chain::last_tile);
                let to = self.first_tile_after(i, main);
                left.iter().any(|&t| from.is_none_or(|f| t >= f) && t < to)
            })
            .collect();
        if out.is_empty() || !self.miscounted.is_empty() {
            out = (0..self.chains.len()).filter(open).collect();
        }
        out
    }

    fn first_tile_after(&self, i: usize, main: &Main) -> u32 {
        self.chains.get(i + 1).and_then(|c| c.entries.first()).map_or(main.siz.tiles(), |e| e.tile)
    }

    /// Joins chains that met, drops those another passed over, and adds what is certain.
    fn join(&mut self) {
        let mut i = 0;
        while i + 1 < self.chains.len() {
            let (Some(a), Some(b)) = (self.chains.get(i), self.chains.get(i + 1)) else { break };
            if a.next == b.start && !a.ended {
                let b = self.chains.remove(i + 1);
                if let Some(a) = self.chains.get_mut(i) {
                    let sure = a.trusted == a.entries.len();
                    a.trusted += if sure { b.trusted } else { 0 };
                    let base = a.entries.len() as u32;
                    a.entries.extend(b.entries);
                    a.next = b.next;
                    a.ended = b.ended;
                    a.notes.extend(b.notes);
                    if !sure || i == 0 {
                        // Rebuilt below with every part's place.
                        for (n, e) in a.entries.iter_mut().enumerate().skip(base as usize) {
                            e.part.ordinal = n as u32;
                        }
                        self.rebuild();
                    }
                }
                self.scans.retain(|s| s.until != b.start);
            } else if a.next > b.start || a.ended {
                // What looked like a tile-part inside another wasn't one.
                let false_start = self.chains.remove(i + 1).start;
                self.scans.retain(|s| s.until != false_start);
                self.budget = 0;
                self.rebuild();
            } else {
                i += 1;
            }
        }
        let ascending = |c: &Chain| c.entries.windows(2).all(|w| matches!(w, [a, b] if a.tile <= b.tile));
        // Out of order, positions don't tell tiles.
        if self.budget > 0 && self.chains.len() == 1 && !self.chains.first().is_none_or(ascending) {
            self.budget = 0;
            self.scans.clear();
        }
        self.trust();
    }

    fn rebuild(&mut self) {
        self.parts.clear();
        self.counts.clear();
        for c in &mut self.chains {
            c.trusted = 0;
        }
    }

    /// Adds the parts that are certain: all of the first chain, and of the others those that end
    /// where another part starts.
    fn trust(&mut self) {
        for (i, c) in self.chains.iter_mut().enumerate() {
            let sure = if i == 0 || c.ended { c.entries.len() } else { c.entries.len().saturating_sub(1) };
            for e in c.entries.get(c.trusted..sure).unwrap_or_default() {
                self.parts.entry(e.tile).or_default().push(e.part);
                if e.count > 0 {
                    self.counts.insert(e.tile, e.count);
                }
            }
            c.trusted = c.trusted.max(sure);
        }
    }

    /// Searches what the source holds of the stretches scanned; says whether a chain started.
    fn scan(&mut self, src: &dyn Source, main: &Main, end: u64) -> Result<bool> {
        let mut found = Vec::new();
        let mut failed = None;
        self.scans.retain_mut(|s| {
            loop {
                let to = (s.at + s.chunk).min(s.until);
                if to <= s.at + 12 {
                    return false;
                }
                let bytes = match src.read(s.at, (to - s.at) as usize) {
                    Ok(b) => b,
                    Err(Error::Missing { .. }) => return true,
                    Err(e) => {
                        failed = Some(e);
                        return false;
                    }
                };
                if let Some(n) = first_part(&bytes, s.at, end, main.siz.tiles()) {
                    found.push(s.at + n as u64);
                    return false;
                }
                // The next stretch starts where a header could be cut off.
                s.at = to - 11;
                if s.left < s.chunk {
                    return false;
                }
                s.left -= s.chunk;
                self.budget = self.budget.saturating_sub(s.chunk);
            }
        });
        if let Some(e) = failed
            && !matches!(e, Error::Truncated { .. })
        {
            return Err(e);
        }
        let any = !found.is_empty();
        for start in found {
            let mut chain = Chain::new(start);
            // Its header was just read.
            step(&mut chain, src, main, end)?;
            let at = self.chains.partition_point(|c| c.start < start);
            if self.chains.get(at).is_none_or(|c| c.start != start) {
                self.chains.insert(at, chain);
            }
        }
        Ok(any)
    }

    /// Chooses where to scan: before the tiles left that are far from any chain.
    fn aim(&mut self, left: &[u32], main: &Main, end: u64) {
        if self.budget == 0 || !self.miscounted.is_empty() {
            return;
        }
        let size = |t: u32| {
            let r = main.siz.tile_rect(t);
            (r.width() * r.height()) as u64
        };
        for i in 0..self.chains.len() {
            let Some(chain) = self.chains.get(i) else { return };
            if chain.ended {
                continue;
            }
            // The gap: from the next part to the chain after, or the codestream's end.
            let from = chain.last_tile().map_or(0, |t| t + 1);
            let to = self.first_tile_after(i, main);
            let (start, stop) = (chain.next, self.chains.get(i + 1).map_or(end, |c| c.start));
            let gap: Vec<u32> = left.iter().copied().filter(|t| (from..to).contains(t)).collect();
            let Some(&last) = gap.last() else { continue };
            if last - from <= NEAR || stop <= start {
                continue;
            }
            let area: u64 = (from..to).map(size).sum();
            let spacing = ((stop - start) / u64::from(to - from)).max(1);
            // While many tiles are wanted the chains go on meanwhile, so small reads that waste
            // less cost no time.
            let parts = if gap.len() > 16 { 8 } else { 3 };
            let chunk = (spacing / parts).clamp(4 << 10, 1 << 20);
            // A scan reads half a tile-part and half a chunk on average.
            let most = (self.budget * 2 / (spacing + chunk)).clamp(1, SCANS) as u32;
            let far = ((last - from) / (most + 1)).max(NEAR);
            let mut reached = from;
            for &t in &gap {
                if t - reached <= far || self.budget < spacing / 2 {
                    continue;
                }
                // Early rather than late: from a tile too far the way back is a scan, and from one
                // too near a few steps.
                let aim = t.saturating_sub(1 + (t - from) / 24).max(from + 1);
                reached = t;
                let before: u64 = (from..aim).map(size).sum();
                let at = start + (u128::from(stop - start) * u128::from(before) / u128::from(area.max(1))) as u64;
                if self.scans.last().is_some_and(|s| at < s.at + s.chunk) {
                    continue;
                }
                self.budget = self.budget.saturating_sub(chunk);
                self.scans.push(Scan { at, until: stop, chunk, left: spacing.saturating_mul(2) });
            }
        }
        // Each scan ends where the next begins.
        let starts: Vec<u64> = self.scans.iter().map(|s| s.at).collect();
        for (s, &next) in self.scans.iter_mut().zip(starts.iter().skip(1)) {
            s.until = s.until.min(next + 11);
        }
    }

    /// Whether every tile was found, by one chain from the first tile-part.
    fn complete(&self, main: &Main) -> bool {
        self.done() || (self.chains.len() == 1 && (0..main.siz.tiles()).all(|t| self.resolved(t)))
    }

    /// The complete index in a form to keep, or `None` before every tile was found.
    pub fn save(&self, main: &Main, end: u64) -> Option<Vec<u8>> {
        let chain = self.chains.first().filter(|_| self.complete(main))?;
        if !chain.notes.is_empty() || chain.entries.iter().any(|e| e.part.open) {
            return None;
        }
        let mut out = Vec::with_capacity(28 + chain.entries.len() * 8);
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&end.to_be_bytes());
        out.extend_from_slice(&main.end.to_be_bytes());
        out.extend_from_slice(&(chain.entries.len() as u32).to_be_bytes());
        for e in &chain.entries {
            out.extend_from_slice(&(e.tile as u16).to_be_bytes());
            out.extend_from_slice(&((e.part.end - e.part.at) as u32).to_be_bytes());
            out.extend_from_slice(&[e.part.number, e.count]);
        }
        Some(out)
    }

    /// Takes a saved index of the same file.
    pub fn restore(&mut self, main: &Main, end: u64, saved: &[u8]) -> Result<()> {
        let wrong = || Error::Format("the saved tile index is for another file or version".into());
        let mut c = Cur::new(saved);
        if c.take(8)? != MAGIC || c.uint(8)? != end || c.uint(8)? != main.end {
            return Err(wrong());
        }
        let count = c.u32()? as usize;
        if c.len() != count.saturating_mul(8) {
            return Err(wrong());
        }
        let mut parts = Vec::with_capacity(count);
        let mut total = main.end;
        while !c.is_empty() {
            let (tile, len, number, count) = (u32::from(c.u16()?), c.u32()?, c.u8()?, c.u8()?);
            total = total.saturating_add(u64::from(len));
            if len < 14 || tile >= main.siz.tiles() {
                return Err(wrong());
            }
            parts.push((tile, len, number, count));
        }
        if total > end {
            return Err(wrong());
        }
        let mut index = Self::walking(main, end);
        index.list(parts.into_iter());
        *self = index;
        Ok(())
    }
}

/// Follows a chain by one tile-part.
fn step(chain: &mut Chain, src: &dyn Source, main: &Main, end: u64) -> Result<()> {
    let at = chain.next;
    if at.saturating_add(2) > end {
        chain.end("the codestream ends without its end marker");
        return Ok(());
    }
    let read = |len: usize| match need(src, at, len, HOP) {
        Err(Error::Truncated { .. }) => Ok(None),
        other => other.map(Some),
    };
    let marker = match read(2)? {
        Some(b) => Cur::new(&b).u16()?,
        None => {
            chain.end("the file ends early");
            return Ok(());
        }
    };
    if marker != SOT {
        if marker == 0xffd9 {
            chain.ended = true;
        } else {
            chain.end("there is no tile-part where one should start");
        }
        return Ok(());
    }
    let Some(head) = read(12)? else {
        chain.end("the file ends early");
        return Ok(());
    };
    let mut c = Cur::new(&head);
    c.take(4)?;
    let (tile, len, number, count) = (u32::from(c.u16()?), c.u32()?, c.u8()?, c.u8()?);
    if len != 0 && len < 14 {
        chain.end("a tile-part is shorter than its header");
        return Ok(());
    }
    let open = len == 0;
    let mut part_end = if open { end } else { at + u64::from(len) };
    if part_end > end {
        part_end = end;
        chain.notes.push(format!("the file ends inside tile {tile}"));
    }
    if tile < main.siz.tiles() {
        let part = Part { at, end: part_end, ordinal: chain.entries.len() as u32 + chain.skipped, number, open };
        chain.entries.push(Entry { tile, part, count });
    } else {
        chain.skipped += 1;
        chain.notes.push(format!("a tile-part names tile {tile}, which the image doesn't have"));
    }
    chain.next = part_end;
    chain.ended = open || part_end >= end;
    Ok(())
}

/// The first place in `bytes` (which start at `at`) that can be a tile-part's start.
fn first_part(bytes: &[u8], at: u64, end: u64, tiles: u32) -> Option<usize> {
    bytes.windows(12).position(|w| {
        let &[0xff, 0x90, 0, 10, t1, t0, l3, l2, l1, l0, number, count] = w else { return false };
        let tile = u32::from(u16::from_be_bytes([t1, t0]));
        let len = u32::from_be_bytes([l3, l2, l1, l0]);
        tile < tiles && len >= 14 && at.saturating_add(u64::from(len)) <= end && (count == 0 || number <= count)
    })
}
