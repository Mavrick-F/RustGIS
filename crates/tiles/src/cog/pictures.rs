//! Blocks of a JPEG 2000 picture read in place: the pieces of the file that several blocks asked
//! for at once need are found together and got in as few requests as they make, then each block is
//! decoded.

use std::cell::RefCell;
use std::sync::{Arc, Mutex};

use rustgis_data::raster::cog::{self, Sparse};

use super::{ChunkDone, Info, MAX_AT, RemoteRevision, read};
use crate::address::Reach;
use crate::cache::MAX_BYTES;

/// The most bytes held to read one block, or several together.
const MOST: u64 = if cfg!(target_arch = "wasm32") { 32 << 20 } else { 96 << 20 };
/// Pieces this close in the file are read in one request, with the bytes between them.
const GAP: u64 = 16 << 10;
/// The least one request reads: a tile's header is a few bytes, and what follows it is needed next.
/// This much holds the header and the coarsest resolution of most tiles of a Sentinel-2 band, so
/// that an overview takes one request a tile, not two, for about the same bytes.
const LEAST: u64 = 12 << 10;
/// The blocks read together at most.
const TOGETHER: usize = 64;

/// What the blocks of one read share.
#[derive(Clone)]
struct Of {
    info: Arc<Info>,
    url: String,
    ceiling: Reach,
    still: Option<crate::cache::Still>,
}

impl Of {
    fn same(&self, other: &Of) -> bool {
        let still = match (&self.still, &other.still) {
            (None, None) => true,
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            _ => false,
        };
        still && Arc::ptr_eq(&self.info, &other.info) && self.url == other.url && self.ceiling == other.ceiling
    }
}

/// A block (its level and index) and who waits for it.
type Block = ((usize, u32), ChunkDone);

thread_local! {
    /// The blocks asked for inside [`gather`].
    static ASKED: RefCell<Option<Vec<(Of, Block)>>> = const { RefCell::new(None) };
}

/// Runs `ask`, then reads the blocks of pictures it asked for together.
pub(super) fn gather<T>(ask: impl FnOnce() -> T) -> T {
    let outer = ASKED.with(|a| a.borrow().is_some());
    if outer {
        return ask();
    }
    /// The list is put away however `ask` ends.
    struct Open;
    impl Drop for Open {
        fn drop(&mut self) {
            ASKED.with(|a| a.borrow_mut().take());
        }
    }
    ASKED.with(|a| *a.borrow_mut() = Some(Vec::new()));
    let open = Open;
    let out = ask();
    let asked = ASKED.with(|a| a.borrow_mut().take()).unwrap_or_default();
    drop(open);
    let mut groups: Vec<(Of, Vec<Block>)> = Vec::new();
    for (of, block) in asked {
        match groups.iter_mut().find(|(o, blocks)| o.same(&of) && blocks.len() < TOGETHER) {
            Some((_, blocks)) => blocks.push(block),
            None => groups.push((of, vec![block])),
        }
    }
    for (of, blocks) in groups {
        let have = of.info.header.clone();
        round(of, have, blocks);
    }
    out
}

/// Reads and decodes a block, together with the others asked for in the same [`gather`].
pub(super) fn read_block(info: Arc<Info>, url: String, level: usize, index: u32, ceiling: Reach, done: ChunkDone) {
    let of = Of { info, url, ceiling, still: crate::cache::current_still() };
    let block = ((level, index), done);
    let alone = ASKED.with(|a| match a.borrow_mut().as_mut() {
        Some(asked) => {
            asked.push((of, block));
            None
        }
        None => Some((of, block)),
    });
    if let Some((of, block)) = alone {
        let have = of.info.header.clone();
        round(of, have, vec![block]);
    }
}

/// Decodes the blocks `have` holds enough for, and gets what the others still need: some rounds of
/// it (the tiles' headers are found one from another, and say where the rest is). Each round holds
/// more of the file than the one before, up to [`MOST`], so it ends.
fn round(of: Of, have: Sparse, blocks: Vec<Block>) {
    if let Err(e) = crate::cache::check_still(&of.still).and_then(|()| of.info.remote.check()) {
        return blocks.into_iter().for_each(|(_, done)| done(Err(e.clone())));
    }
    let needs = |(level, index): (usize, u32)| match of.info.layout.needs(&have, level, index) {
        Ok(cog::Needs::Nothing) => Ok(Vec::new()),
        Ok(cog::Needs::Ranges(ranges)) => Ok(ranges),
        Err(e) => Err(e.to_string()),
    };
    let mut ranges = Vec::new();
    let mut waiting: Vec<Block> = Vec::new();
    // What all of them need together, first. A failure there is left to each block to tell.
    let mut blocks = blocks;
    let level = blocks.first().map_or(0, |((l, _), _)| *l);
    if blocks.len() > 1
        && blocks.iter().all(|((l, _), _)| *l == level)
        && let (Some(picture), Some(l)) = (&of.info.layout.picture, of.info.layout.levels.get(level))
    {
        let at: Vec<u32> = blocks.iter().map(|((_, i), _)| *i).collect();
        if let Some(Ok(need)) = picture.blocks_need(&have, l, &at)
            && !need.is_empty()
        {
            ranges.extend(need.into_iter().map(|r| (r.start, r.end)));
            waiting.append(&mut blocks);
        }
    }
    for (at, done) in blocks {
        let need = needs(at).and_then(|need| {
            if !need.is_empty() {
                return Ok(Err(need));
            }
            let tile = if of.info.uses_stored_tiles() {
                cog::CachedTile::stored(&have, &of.info.layout, at.0, at.1, Vec::new())
            } else {
                cog::decode_tile_counted(&have, &of.info.layout, at.0, at.1, Vec::new()).map(cog::CachedTile::from)
            };
            match tile {
                Ok(tile) => Ok(Ok(tile)),
                // The decoder let go of a header it had kept: read again.
                Err(e) => match needs(at) {
                    Ok(need) if !need.is_empty() => Ok(Err(need)),
                    _ => Err(e.to_string()),
                },
            }
        });
        match need {
            Ok(Ok(tile)) => done(Ok(tile)),
            Ok(Err(need)) => {
                ranges.extend(need);
                waiting.push((at, done));
            }
            Err(e) => done(Err(e)),
        }
    }
    if waiting.is_empty() {
        return keep_index(&of.url, &of.info.layout, &of.info.remote);
    }
    let requests = requests(&have, ranges);
    let bytes = requests.iter().fold(0u64, |n, r| n.saturating_add(r.1));
    if requests.is_empty() {
        return waiting.into_iter().for_each(|(_, done)| done(Err("the JPEG 2000 file is cut short".into())));
    }
    if have.held().saturating_add(bytes) > MOST {
        if waiting.len() == 1 {
            let e = format!("a block of this JPEG 2000 file takes more than the {} MB read for one", MOST >> 20);
            return waiting.into_iter().for_each(|(_, done)| done(Err(e.clone())));
        }
        // Too much at once: one half, and the other, each from the start of what it needs.
        let rest = waiting.split_off(waiting.len() / 2);
        let header = of.info.header.clone();
        drop(have);
        round(of.clone(), header.clone(), waiting);
        return round(of, header, rest);
    }
    /// The requests still out, what they gathered, and the first that failed.
    struct Out {
        left: usize,
        held: Option<(Sparse, Vec<Block>)>,
        failed: Option<String>,
    }
    let out = Arc::new(Mutex::new(Out { left: requests.len(), held: Some((have, waiting)), failed: None }));
    for (at, len) in requests {
        let (of, out) = (of.clone(), out.clone());
        let (url, ceiling, remote, still) = (of.url.clone(), of.ceiling, of.info.remote.clone(), of.still.clone());
        let answer = move |r: Result<Vec<u8>, String>| {
            let ended = {
                let mut out = out.lock().unwrap_or_else(|e| e.into_inner());
                out.left = out.left.saturating_sub(1);
                match r {
                    Ok(b) => {
                        if let Some((have, _)) = out.held.as_mut() {
                            // A short answer: the file ends there.
                            let end = at.saturating_add(b.len() as u64);
                            let short = (b.len() as u64) < len && !have.len_known();
                            let mut held = std::mem::take(have).with(at, b);
                            if short {
                                held = held.with_len(end);
                            }
                            *have = held;
                        }
                    }
                    Err(e) => out.failed = out.failed.take().or(Some(e)),
                }
                if out.left > 0 {
                    return;
                }
                out.held.take().map(|held| (held, out.failed.take()))
            };
            match ended {
                Some(((_, blocks), Some(e))) => blocks.into_iter().for_each(|(_, done)| done(Err(e.clone()))),
                Some(((have, blocks), None)) => round(of, have, blocks),
                None => {}
            }
        };
        let ask = || read(&url, at, len, ceiling, remote, Box::new(answer));
        match still {
            Some(still) => crate::cache::with_still(still, ask),
            None => ask(),
        }
    }
}

/// Where the tiles of pictures read lately are in their files, by address and version: a file
/// opened again needn't have them found again.
static INDEXES: Mutex<Vec<(String, String, Vec<u8>)>> = Mutex::new(Vec::new());
const INDEXES_KEPT: usize = 64;

/// What tells a file's versions apart, when its server says.
fn version(remote: &RemoteRevision) -> Option<String> {
    let v = remote.first.get()?;
    let tag = v.etag.as_deref().or(v.last_modified.as_deref()).unwrap_or("");
    (!tag.is_empty() || v.length.is_some()).then(|| format!("{tag} {}", v.length.unwrap_or(0)))
}

fn keep_index(url: &str, layout: &cog::Layout, remote: &RemoteRevision) {
    let Some((picture, version)) = layout.picture.as_ref().zip(version(remote)) else { return };
    let mut kept = INDEXES.lock().unwrap_or_else(|e| e.into_inner());
    if kept.iter().any(|(u, v, _)| u == url && *v == version) {
        return;
    }
    if let Some(index) = picture.save_index() {
        kept.retain(|(u, ..)| u != url);
        kept.push((url.to_string(), version, index));
        let excess = kept.len().saturating_sub(INDEXES_KEPT);
        kept.drain(..excess);
    }
}

/// Gives a picture just opened the places of its tiles found when it was read before. One that
/// isn't this file's is refused by the decoder, and they are found again.
pub(super) fn restore_index(url: &str, layout: &cog::Layout, remote: &RemoteRevision) {
    let Some((picture, version)) = layout.picture.as_ref().zip(version(remote)) else { return };
    let kept = INDEXES.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, _, index)) = kept.iter().find(|(u, v, _)| u == url && *v == version) {
        picture.restore_index(index);
    }
}

/// The requests for `ranges` (first byte, end) of a file: near ones together, none longer than a
/// request may be, none for bytes `have` holds or past the file's known end.
fn requests(have: &Sparse, ranges: Vec<(u64, u64)>) -> Vec<(u64, u64)> {
    let mut out = Vec::new();
    for (a, b) in cog::joined(ranges, GAP) {
        // Up to the next part held, which needn't be read again.
        let room = have.next_start(a).unwrap_or(u64::MAX);
        let end = b.max(a.saturating_add(LEAST).min(room)).min(have.length().unwrap_or(MAX_AT));
        let mut at = a;
        while at < end {
            let len = (end - at).min(MAX_BYTES as u64);
            out.push((at, len));
            at += len;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn near_ranges_are_one_request_and_nothing_is_asked_past_the_end() {
        let have = Sparse::default().with_len(100_000);
        assert_eq!(requests(&have, vec![(50_000, 50_010), (100, 200), (300, 5_000), (50_020, 50_020)]), [(100, 12_288), (50_000, 12_288)]);
        assert_eq!(requests(&have, vec![(99_990, 100_500)]), [(99_990, 10)]);
        // Never into a part held.
        let have = have.with(1_000, vec![0; 10]);
        assert_eq!(requests(&have, vec![(990, 995)]), [(990, 10)]);
    }

    /// 200 × 140 placed pixels of `1000 + 3 x + 7 y` in 12 tiles, each with 60,000 bytes of comment after
    /// its first header: near one another in the pixels, far apart in the file.
    fn spread() -> Vec<u8> {
        let code: &[u8] = include_bytes!("../../../data/testdata/jp2/g16.j2k");
        // The boxes of a placed file, its size changed to this codestream's.
        let placed: &[u8] = include_bytes!("../../../data/testdata/jp2/placed.jp2");
        let find = |kind: &[u8]| placed.windows(4).position(|w| w == kind).unwrap();
        let mut out = placed[..find(b"jp2c") + 4].to_vec();
        out[find(b"ihdr") + 4..find(b"ihdr") + 12].copy_from_slice(&[0, 0, 0, 140, 0, 0, 0, 200]);
        out[find(b"ihdr") + 14] = 15;
        let length = find(b"jp2c") - 4;
        out[length..length + 4].copy_from_slice(&[0; 4]);
        let mut at = code.windows(4).position(|w| w == [0xff, 0x90, 0, 10]).unwrap();
        out.extend_from_slice(&code[..at]);
        while code[at..].starts_with(&[0xff, 0x90]) {
            let len = u32::from_be_bytes(code[at + 6..at + 10].try_into().unwrap()) as usize;
            let part = &code[at..at + len];
            let mut head = part[..12].to_vec();
            head[6..10].copy_from_slice(&(len as u32 + 60_002).to_be_bytes());
            out.extend(head);
            out.extend([0xff, 0x64]);
            out.extend(60_000u16.to_be_bytes());
            out.extend([0; 59_998]);
            out.extend_from_slice(&part[12..]);
            at += len;
        }
        out.extend_from_slice(&code[at..]);
        out
    }

    /// The blocks of one draw are found and read together: a few requests, in few rounds, whatever
    /// their number, and none again once the file's index is kept.
    #[test]
    fn the_blocks_of_a_draw_take_few_requests() {
        let _turn = crate::cache::turn();
        let file = Arc::new(spread());
        let asked: Arc<Mutex<Vec<(u64, u64)>>> = Arc::default();
        let (log, body) = (asked.clone(), file.clone());
        crate::cache::set_fetcher_with_origin(move |address, ceiling, done, _| {
            let (a, b) = crate::cache::split_range(&address).1.unwrap();
            log.lock().unwrap().push((a, b + 1));
            let end = (b as usize + 1).min(body.len());
            done(Ok(crate::cache::Fetched {
                bytes: body[(a as usize).min(end)..end].to_vec(),
                validators: crate::cache::Validators::from_headers(Some("\"one\""), None)
                    .with_content_range(Some(&format!("bytes {a}-{}/{}", end - 1, body.len()))),
                origin: crate::address::Origin::named(&address).narrow_reach(ceiling),
            }));
        });
        let blocks = |url: &'static str, tiles: Option<u32>| {
            let info = super::super::info_blocking(url).unwrap();
            let tiles: Vec<u32> = tiles.map_or_else(|| (0..info.layout.levels[0].tiles()).collect(), |t| vec![t]);
            let (tx, rx) = std::sync::mpsc::channel();
            super::super::fetch_bands(info, url.into(), 0, tiles.clone(), vec![0], None, Box::new(move |r| tx.send(r).unwrap()));
            assert_eq!(rx.recv().unwrap().unwrap().len(), tiles.len());
            super::super::forget_file(url);
            std::mem::take(&mut *asked.lock().unwrap())
        };
        let bytes = |asked: &[(u64, u64)]| asked.iter().map(|(a, b)| b - a).sum::<u64>();
        let whole = file.len() as u64;
        // All of them need all of the file: it is read about once, in few parts.
        let first = blocks("https://pictures.example/a.jp2", None);
        assert!(first.len() <= 24, "{} requests: {first:?}", first.len());
        assert!(bytes(&first) < whole + whole / 10, "{} of {whole}: {first:?}", bytes(&first));
        // Where the tiles are is remembered.
        let second = blocks("https://pictures.example/a.jp2", None);
        assert!(second.len() < first.len(), "{} then {}: {second:?}", first.len(), second.len());
        // One of them, in a file not read before, needs a part of it.
        let one = blocks("https://pictures.example/b.jp2", Some(0));
        assert!(bytes(&one) < whole * 2 / 3, "{} of {whole}: {one:?}", bytes(&one));
    }
}
