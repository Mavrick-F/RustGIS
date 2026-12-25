//! Finding a tile's packets. What is found is kept, a step at a time, so [`Error::Missing`] loses
//! no work.

use std::collections::HashMap;
use std::sync::Arc;

use crate::geometry::Tile;
use crate::header::{Main, Params, Pieces, SOD, SOT, packet_lengths, segment};
use crate::index::Part;
use crate::packet::{Precinct, ReadStop, Stop};
use crate::progression::{Key, Progression};
use crate::read::{Cur, need};
use crate::{Error, Result, Source};

/// What a tile-part's header is fetched with: enough for the packet lengths after it.
const PART_HINT: u64 = 4 << 10;
/// Packet headers are read from the file this many bytes at a time.
const HEADER: u64 = 1 << 10;
/// Packets one tile may have; more is refused.
const PACKETS: usize = 1 << 25;

/// A tile-part's packets.
struct Body {
    at: u64,
    end: u64,
    open: bool,
    /// Packet lengths, when listed.
    lengths: Vec<u32>,
}

#[derive(Clone, Copy)]
struct Packet {
    at: u64,
    len: u32,
    next: u32,
}

#[derive(Clone, Copy)]
struct Chain {
    first: u32,
    last: u32,
    layers: u16,
}

const RAN_OUT: &str = "the tile's data ends first";
const HOLE: &str = "one of its tile-parts is missing";

/// What is known of one tile's packets.
pub(crate) struct Packets {
    pub tile: Arc<Tile>,
    bodies: Vec<Body>,
    order: Progression,
    pending: Option<(Key, u16)>,
    /// Packet headers kept apart from the bodies (PPM, PPT), and how far they are read.
    packed: Option<(Vec<u8>, usize)>,
    /// Whether every packet's length is listed, so any can be read without those before it.
    listed: bool,
    part: usize,
    in_part: usize,
    at: u64,
    over: bool,
    packets: Vec<Packet>,
    chains: HashMap<Key, Chain>,
    pub precincts: HashMap<Key, Precinct>,
    held: usize,
    /// Tile-parts there are, those after a missing one included.
    parts: usize,
    /// Whether the bodies stop before a missing tile-part.
    hole: bool,
    /// Why no more packets can be found.
    why: Option<&'static str>,
    pub notes: Vec<String>,
}

/// The tile-part headers don't match what the main header's list says.
pub(crate) struct Mismatch;

/// Puts a tile's parts in order by their numbers, and cuts them off before a missing one: where
/// the packets after it belong can't be told. Says whether it did. Numbers that can't be right
/// while every part is there leave the file's order, with a note.
fn arrange(parts: &mut Vec<(Part, u64, u8)>, counts: &[u8], notes: &mut Vec<String>) -> bool {
    parts.sort_by_key(|p| p.0.at);
    // What most of them say; one may be damaged, and 0 is not said.
    let times = |n: u8| counts.iter().filter(|&&c| c == n).count();
    let count = counts.iter().copied().filter(|&c| c > 0).max_by_key(|&c| (times(c), c)).map_or(0, usize::from);
    let mut numbers: Vec<u8> = parts.iter().map(|p| p.2).collect();
    numbers.sort_unstable();
    let sound = numbers.iter().enumerate().all(|(i, &n)| usize::from(n) == i);
    let unique = numbers.windows(2).all(|w| matches!(w, [a, b] if a != b));
    if sound {
        parts.sort_by_key(|p| p.2);
        return false;
    }
    if unique && (count == 0 || parts.len() < count) {
        parts.sort_by_key(|p| p.2);
        let whole = parts.iter().enumerate().take_while(|(i, p)| usize::from(p.2) == *i).count();
        parts.truncate(whole);
        return true;
    }
    // More than 256 parts wrap round, and some writers number them all 0.
    if unique {
        notes.push("its tile-parts are numbered with a gap; they were read in the file's order, and one may be missing".into());
    } else if parts.len() < count {
        notes.push(format!("it has {} of the {count} tile-parts it says, and its samples may be wrong", parts.len()));
    }
    false
}

impl Packets {
    /// Reads the headers of a tile's parts.
    pub fn open(src: &dyn Source, main: &Main, tile: u32, parts: &[Part], listed: bool) -> Result<std::result::Result<Self, Mismatch>> {
        let mut params = Params::default();
        let mut notes = Vec::new();
        let mut bodies = Vec::new();
        let mut packed: Option<Vec<u8>> = None;
        let hint = |part: &Part| PART_HINT.min(part.end.saturating_sub(part.at));
        let mut found = Vec::with_capacity(parts.len());
        let mut counts = Vec::with_capacity(parts.len());
        for part in parts {
            let (marker, body, next) = match segment(src, part.at, hint(part)) {
                Err(Error::Format(_) | Error::Truncated { .. }) if listed => return Ok(Err(Mismatch)),
                other => other?,
            };
            let mut c = Cur::new(&body);
            let (own, len, number, count) = (c.u16()?, c.u32()?, c.u8()?, c.u8()?);
            if listed && (marker != SOT || u32::from(own) != tile || u64::from(len) != part.end - part.at) {
                return Ok(Err(Mismatch));
            }
            found.push((*part, next, number));
            counts.push(count);
        }
        let hole = arrange(&mut found, &counts, &mut notes);
        if hole && listed {
            // The file may have the part that the list lacks.
            return Ok(Err(Mismatch));
        }
        for (part, mut at, _) in found {
            let hint = hint(&part);
            let (mut plt, mut ppt) = (Pieces::default(), Pieces::default());
            loop {
                if at >= part.end {
                    return Err(Error::Format(format!("the header of tile {tile} doesn't end")));
                }
                let (marker, body, next) = segment(src, at, hint)?;
                at = next;
                match marker {
                    SOD => break,
                    0xff58 => plt.push(&body)?,
                    0xff61 => ppt.push(&body)?,
                    _ => {
                        params.read(marker, &body, main.siz.components.len())?;
                    }
                }
            }
            if let Some(ppm) = &main.ppm {
                let own = ppm.get(part.ordinal as usize).map(Vec::as_slice).unwrap_or_default();
                packed.get_or_insert_default().extend_from_slice(own);
            }
            if !ppt.is_empty() {
                packed.get_or_insert_default().extend_from_slice(&ppt.joined());
            }
            let listed = if plt.is_empty() {
                main.plm.get(part.ordinal as usize).map(|b| packet_lengths(b))
            } else {
                Some(packet_lengths(&plt.joined()))
            };
            let size = part.end.saturating_sub(at);
            let lengths = match listed {
                Some(Ok(l)) => {
                    let sum: u64 = l.iter().map(|&n| u64::from(n)).sum();
                    // An unsized last part runs over the end marker too.
                    if sum == size || (part.open && sum <= size) {
                        l
                    } else {
                        if sum < size {
                            notes.push("its packet lengths don't add up and were ignored".into());
                        }
                        Vec::new()
                    }
                }
                Some(Err(_)) => {
                    notes.push("its packet lengths are damaged and were ignored".into());
                    Vec::new()
                }
                None => Vec::new(),
            };
            bodies.push(Body { at, end: part.end, open: part.open, lengths });
        }
        let info = Arc::new(Tile::new(main, &params, tile)?);
        Ok(Ok(Self {
            order: Progression::new(&info),
            tile: info,
            listed: packed.is_none() && !bodies.is_empty() && bodies.iter().all(|b| !b.lengths.is_empty() || b.at >= b.end),
            at: bodies.first().map_or(0, |b| b.at),
            bodies,
            pending: None,
            packed: packed.map(|p| (p, 0)),
            parts: parts.len(),
            hole,
            part: 0,
            in_part: 0,
            over: false,
            packets: Vec::new(),
            chains: HashMap::new(),
            precincts: HashMap::new(),
            held: 0,
            why: None,
            notes,
        }))
    }

    /// A rough size in memory.
    pub fn bytes(&self) -> usize {
        1024 + self.held
            + self.packets.capacity() * size_of::<Packet>()
            + self.chains.len() * 48
            + self.bodies.iter().map(|b| b.lengths.len() * 4).sum::<usize>()
            + self.packed.as_ref().map_or(0, |p| p.0.len())
            + self.tile.comps.len() * 256
    }

    fn layers_of(&self, key: &Key) -> u16 {
        if self.listed { self.chains.get(key).map_or(0, |c| c.layers) } else { self.precincts.get(key).map_or(0, |p| p.layers) }
    }

    /// Finds the first `layers` packets of each of these precincts, as far as the file has them.
    /// `share` is the log2 of how small a part of the tile they are likely to take. Returns how
    /// many of the precincts lack packets.
    pub fn locate(&mut self, src: &dyn Source, keys: &[Key], layers: u16, share: u32) -> Result<usize> {
        let layers = layers.min(self.tile.layers);
        let mut left: std::collections::HashSet<Key> = keys.iter().filter(|k| self.layers_of(k) < layers).copied().collect();
        while !left.is_empty() && !self.over {
            let Some((key, layer)) = self.step(src, share)? else { break };
            if layer + 1 >= layers {
                left.remove(&key);
            }
        }
        Ok(left.len())
    }

    /// Whether the packets ended because the tile-parts found did.
    pub fn ran_out(&self) -> bool {
        self.why == Some(RAN_OUT)
    }

    pub fn parts(&self) -> usize {
        self.parts
    }

    /// What to say about precincts that lack packets.
    pub fn missing(&self, precincts: usize) -> String {
        let why = self.why.unwrap_or("its progression doesn't reach them");
        format!("the packets of {precincts} of the precincts needed are missing or incomplete ({why})")
    }

    fn step(&mut self, src: &dyn Source, share: u32) -> Result<Option<(Key, u16)>> {
        let Some((key, layer)) = self.pending.take().or_else(|| self.order.next()) else {
            self.over = true;
            return Ok(None);
        };
        self.pending = Some((key, layer));
        let read = if self.listed { self.step_listed(key)? } else { self.step_walking(src, key, layer, share)? };
        self.pending = None;
        if !read {
            self.over = true;
            return Ok(None);
        }
        Ok(Some((key, layer)))
    }

    /// The next packet by its listed length.
    fn step_listed(&mut self, key: Key) -> Result<bool> {
        let len = loop {
            let Some(body) = self.bodies.get(self.part) else {
                self.why = Some(if self.hole { HOLE } else { RAN_OUT });
                return Ok(false);
            };
            if let Some(&len) = body.lengths.get(self.in_part) {
                self.in_part += 1;
                break len;
            }
            self.part += 1;
            self.in_part = 0;
            self.at = self.bodies.get(self.part).map_or(0, |b| b.at);
        };
        if self.packets.len() >= PACKETS {
            return Err(Error::TooLarge("a tile has more than 33 million packets".into()));
        }
        let id = self.packets.len() as u32;
        self.packets.push(Packet { at: self.at, len, next: u32::MAX });
        self.at += u64::from(len);
        let chain = self.chains.entry(key).or_insert(Chain { first: id, last: id, layers: 0 });
        if chain.layers > 0
            && let Some(p) = self.packets.get_mut(chain.last as usize)
        {
            p.next = id;
        }
        chain.last = id;
        chain.layers = chain.layers.saturating_add(1);
        Ok(true)
    }

    /// The next packet by reading its header.
    fn step_walking(&mut self, src: &dyn Source, key: Key, layer: u16, share: u32) -> Result<bool> {
        let (start, end) = loop {
            let Some(body) = self.bodies.get(self.part) else {
                self.why = Some(if self.hole { HOLE } else { RAN_OUT });
                return Ok(false);
            };
            if self.at < body.end {
                break (self.at, body.end);
            }
            if self.part + 1 >= self.bodies.len() && self.packed.is_some() {
                // Packets without a body can follow the last one that has one.
                break (self.at, body.end);
            }
            self.part += 1;
            self.at = self.bodies.get(self.part).map_or(0, |b| b.at);
        };
        let hint = ((end - start) >> (2 * share).min(40)).saturating_mul(2).clamp(16 << 10, 1 << 20);
        let hint = hint.min(end - start);
        // An SOP marker segment may come first, wherever the headers are.
        let mut at = start;
        let first = match need(src, at, 2.min((end - at) as usize), hint) {
            Ok(b) => b.into_owned(),
            Err(Error::Truncated { .. }) => {
                self.why = Some("the file ends first");
                return Ok(false);
            }
            Err(e) => return Err(e),
        };
        if first == [0xff, 0x91] {
            at += 6;
        }
        let Some(tile_comp) = self.tile.comps.get(usize::from(key.comp)) else { return Ok(false) };
        let precinct = self.precincts.entry(key).or_default();
        let before = precinct.bytes();
        let place = (key.res, key.x, key.y);
        let result = if let Some((packed, used)) = &mut self.packed {
            let rest = packed.get(*used..).unwrap_or_default();
            match precinct.read(rest, |_| at, end, tile_comp, place, layer) {
                Ok((n, body)) => {
                    *used += n;
                    if rest.get(n..n + 2) == Some(&[0xff, 0x92]) {
                        *used += 2;
                    }
                    Ok(at + body)
                }
                Err(ReadStop::Error(e)) => return Err(e),
                Err(_) => Err(()),
            }
        } else {
            match read_header(src, precinct, (at, end), tile_comp, place, layer, hint) {
                Ok(Some((header, body))) => Ok(at + header + body),
                Ok(None) => Err(()),
                Err(e) => return Err(e),
            }
        };
        if precinct.layers >= self.tile.layers {
            precinct.finish();
        }
        self.held += precinct.bytes().saturating_sub(before);
        match result {
            Ok(next) => {
                self.at = next;
                if next > end {
                    self.why = Some("a packet runs past its tile-part");
                    self.over = true;
                }
                Ok(true)
            }
            Err(()) => {
                let open = self.bodies.get(self.part).is_some_and(|b| b.open);
                self.why = Some(if open { RAN_OUT } else { "a packet header before them is damaged" });
                Ok(false)
            }
        }
    }

    /// Reads the headers of a precinct's packets that [`Packets::locate`] found by their lengths.
    pub fn load(&mut self, src: &dyn Source, key: Key, layers: u16) -> Result<()> {
        if !self.listed {
            return Ok(());
        }
        let Some(chain) = self.chains.get(&key).copied() else { return Ok(()) };
        let Some(tile_comp) = self.tile.comps.get(usize::from(key.comp)) else { return Ok(()) };
        let known = self.precincts.get(&key).map_or(0, |p| p.layers);
        if known >= layers.min(chain.layers) {
            return Ok(());
        }
        let mut id = chain.first;
        for layer in 0..layers.min(chain.layers) {
            let Some(packet) = self.packets.get(id as usize).copied() else { break };
            id = packet.next;
            if layer < known {
                continue;
            }
            let end = packet.at + u64::from(packet.len);
            let mut at = packet.at;
            let hint = HEADER.min(u64::from(packet.len));
            if packet.len >= 6 && need(src, at, 2, hint)?.as_ref() == [0xff, 0x91] {
                at += 6;
            }
            let precinct = self.precincts.entry(key).or_default();
            let before = precinct.bytes();
            let place = (key.res, key.x, key.y);
            let read = read_header(src, precinct, (at, end), tile_comp, place, layer, hint);
            let ok = match read {
                Ok(Some((header, body))) => at + header + body <= end,
                Ok(None) => false,
                Err(e) => return Err(e),
            };
            if precinct.layers >= self.tile.layers {
                precinct.finish();
            }
            self.held += precinct.bytes().saturating_sub(before);
            if !ok {
                precinct.layers = u16::MAX;
                self.notes.push("a packet header is damaged; its precinct was skipped".into());
                break;
            }
        }
        Ok(())
    }

    /// The whole packets of a precinct, while that is all that is known of them.
    pub fn unread(&self, key: &Key, layers: u16) -> Vec<std::ops::Range<u64>> {
        let mut out = Vec::new();
        let Some(chain) = self.chains.get(key) else { return out };
        if self.precincts.get(key).is_some_and(|p| p.layers >= layers.min(chain.layers)) {
            return out;
        }
        let mut id = chain.first;
        for _ in 0..layers.min(chain.layers) {
            let Some(p) = self.packets.get(id as usize) else { break };
            out.push(p.at..p.at + u64::from(p.len));
            id = p.next;
        }
        out
    }

    /// Lets go of what can be read again.
    pub fn shed(&mut self, limit: usize) {
        if self.listed && self.held > limit {
            self.precincts = HashMap::new();
            self.held = 0;
        }
    }
}

/// Reads one packet header from the file between `span`: its length with an EPH marker, and its
/// body's length. `None` for a damaged one.
fn read_header(
    src: &dyn Source,
    precinct: &mut Precinct,
    span: (u64, u64),
    comp: &crate::geometry::TileComp,
    place: (u8, u32, u32),
    layer: u16,
    hint: u64,
) -> Result<Option<(u64, u64)>> {
    let (at, end) = span;
    let end = src.len().map_or(end, |n| n.min(end));
    let all = end.saturating_sub(at);
    let mut size = HEADER.min(all);
    loop {
        if size == 0 {
            return Ok(None);
        }
        let last = size >= all;
        let data = match need(src, at, size as usize, hint) {
            Ok(d) => d,
            Err(Error::Truncated { .. }) => return Ok(None),
            Err(e) => return Err(e),
        };
        // A header longer than what was read starts over from the precinct as it was.
        let saved = (!last && precinct.layers > 0).then(|| precinct.clone());
        let eph = |n: usize| data.get(n..n + 2) == Some(&[0xff, 0x92]);
        let body_at = |n: usize| at + n as u64 + if eph(n) { 2 } else { 0 };
        match precinct.read(&data, body_at, end, comp, place, layer) {
            Ok((n, _)) if n + 2 > data.len() && !last => {}
            Ok((n, body)) => return Ok(Some((n as u64 + if eph(n) { 2 } else { 0 }, body))),
            Err(ReadStop::Stop(Stop::Short)) if !last => {}
            Err(ReadStop::Error(e)) => return Err(e),
            Err(_) => return Ok(None),
        }
        *precinct = saved.unwrap_or_default();
        size = size.saturating_mul(8).min(all);
    }
}
