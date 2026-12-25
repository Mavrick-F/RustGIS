//! Codestream marker segments (T.800 Annex A): the main header and tile-part headers.

use std::collections::BTreeMap;

use crate::image::Component;
use crate::read::{Cur, Rect, need};
use crate::{Error, Result, Source};

const HINT: u64 = 64 << 10;
/// Marker segments in one header; more is a damaged or hostile file.
const SEGMENTS: usize = 1 << 17;

pub(crate) const SOT: u16 = 0xff90;
pub(crate) const SOD: u16 = 0xff93;

/// Image and tile size (SIZ).
#[derive(Debug, Clone)]
pub(crate) struct Siz {
    pub image: Rect,
    pub tile: (u32, u32),
    pub tile_origin: (u32, u32),
    pub tiles_across: u32,
    pub tiles_down: u32,
    pub components: Vec<Component>,
}

impl Siz {
    /// A tile's rectangle on the reference grid.
    pub fn tile_rect(&self, tile: u32) -> Rect {
        let across = self.tiles_across.max(1);
        let (p, q) = (i64::from(tile % across), i64::from(tile / across));
        let (w, h) = (i64::from(self.tile.0), i64::from(self.tile.1));
        let x0 = i64::from(self.tile_origin.0) + p * w;
        let y0 = i64::from(self.tile_origin.1) + q * h;
        Rect::new(x0, y0, x0 + w, y0 + h).intersect(&self.image)
    }

    pub fn tiles(&self) -> u32 {
        self.tiles_across.saturating_mul(self.tiles_down)
    }
}

/// How one component's code-blocks and wavelet are coded (the SP part of COD and COC).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Coding {
    pub levels: u8,
    /// Log2 of the code-block size.
    pub block: (u8, u8),
    pub style: u8,
    pub reversible: bool,
    /// Log2 of the precinct size at each resolution, lowest first; empty for 2^15.
    pub precincts: Vec<(u8, u8)>,
}

impl Coding {
    pub fn precinct(&self, resolution: u8) -> (u32, u32) {
        self.precincts.get(usize::from(resolution)).or(self.precincts.last()).map_or((15, 15), |&(x, y)| (u32::from(x), u32::from(y)))
    }
}

pub(crate) const BYPASS: u8 = 1;
pub(crate) const RESET: u8 = 2;
pub(crate) const TERMALL: u8 = 4;
pub(crate) const CAUSAL: u8 = 8;
pub(crate) const SEGSYM: u8 = 32;

/// Quantization (QCD and QCC).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Quant {
    pub guard: u8,
    /// One step for the lowest band, the others derived from it.
    pub derived: bool,
    /// Exponent and mantissa of each band.
    pub steps: Vec<(u8, u16)>,
}

impl Quant {
    /// The exponent and mantissa of a band: resolution `r` of `levels`, and `b` 0 for the lowest
    /// resolution's only band and otherwise 0, 1, 2 for HL, LH, HH.
    pub fn step(&self, levels: u8, r: u8, b: usize) -> (i32, u16) {
        let index = if r == 0 { 0 } else { 3 * (usize::from(r) - 1) + 1 + b };
        if self.derived {
            let (e, m) = self.steps.first().copied().unwrap_or((0, 0));
            let level = if r == 0 { i32::from(levels) } else { i32::from(levels) - i32::from(r) + 1 };
            return ((i32::from(e) - i32::from(levels) + level).max(0), m);
        }
        let (e, m) = self.steps.get(index).or(self.steps.last()).copied().unwrap_or((0, 0));
        (i32::from(e), m)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Order {
    Lrcp,
    Rlcp,
    Rpcl,
    Pcrl,
    Cprl,
}

impl Order {
    fn new(code: u8) -> Result<Self> {
        Ok(match code {
            0 => Self::Lrcp,
            1 => Self::Rlcp,
            2 => Self::Rpcl,
            3 => Self::Pcrl,
            4 => Self::Cprl,
            _ => return Err(Error::Format(format!("{code} is not a progression order"))),
        })
    }
}

/// One progression: the packets of these resolutions, components and layers in this order.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Volume {
    pub order: Order,
    pub resolutions: std::ops::Range<u8>,
    pub components: std::ops::Range<u16>,
    pub layers: u16,
}

/// The COD fields that aren't a component's.
#[derive(Debug, Clone)]
pub(crate) struct Defaults {
    pub order: Order,
    pub layers: u16,
    pub transform: bool,
    pub coding: Coding,
}

/// The coding parameters one header sets; a tile's override the main header's.
#[derive(Debug, Clone, Default)]
pub(crate) struct Params {
    pub cod: Option<Defaults>,
    pub coc: BTreeMap<u16, Coding>,
    pub qcd: Option<Quant>,
    pub qcc: BTreeMap<u16, Quant>,
    pub rgn: BTreeMap<u16, u8>,
    pub poc: Vec<Volume>,
}

impl Params {
    /// Reads a segment both kinds of header can hold; false for another kind.
    pub fn read(&mut self, marker: u16, body: &[u8], components: usize) -> Result<bool> {
        let mut c = Cur::new(body);
        let wide = if components < 257 { 1 } else { 2 };
        match marker {
            // COD
            0xff52 => {
                let scod = c.u8()?;
                let order = Order::new(c.u8()?)?;
                let layers = c.u16()?;
                let transform = c.u8()?;
                if layers == 0 {
                    return Err(Error::Format("the codestream has no quality layers".into()));
                }
                if transform & 0xfe != 0 {
                    return Err(Error::Unsupported("Part 2 component transforms are not read".into()));
                }
                let coding = coding(&mut c, scod & 1 != 0)?;
                self.cod = Some(Defaults { order, layers, transform: transform & 1 != 0, coding });
            }
            // COC
            0xff53 => {
                let component = c.uint(wide)? as u16;
                let scoc = c.u8()?;
                let coding = coding(&mut c, scoc & 1 != 0)?;
                self.coc.insert(component, coding);
            }
            // QCD
            0xff5c => self.qcd = Some(quant(&mut c)?),
            // QCC
            0xff5d => {
                let component = c.uint(wide)? as u16;
                self.qcc.insert(component, quant(&mut c)?);
            }
            // RGN
            0xff5e => {
                let component = c.uint(wide)? as u16;
                if c.u8()? != 0 {
                    return Err(Error::Unsupported("Part 2 regions of interest are not read".into()));
                }
                self.rgn.insert(component, c.u8()?);
            }
            // POC
            0xff5f => {
                while !c.is_empty() {
                    let r0 = c.u8()?;
                    let c0 = c.uint(wide)? as u16;
                    let layers = c.u16()?;
                    let r1 = c.u8()?;
                    let mut c1 = c.uint(wide)? as u16;
                    if c1 == 0 {
                        c1 = if wide == 1 { 256 } else { 16384 };
                    }
                    let order = Order::new(c.u8()?)?;
                    let end = c1.min(components.min(16384) as u16);
                    self.poc.push(Volume { order, resolutions: r0..r1.min(33), components: c0..end, layers });
                }
            }
            _ => return Ok(false),
        }
        Ok(true)
    }
}

fn coding(c: &mut Cur<'_>, precincts: bool) -> Result<Coding> {
    let levels = c.u8()?;
    let (x, y) = (c.u8()? & 15, c.u8()? & 15);
    let style = c.u8()?;
    let transform = c.u8()?;
    if levels > 32 {
        return Err(Error::Format(format!("{levels} decomposition levels; 32 is the most")));
    }
    if x > 8 || y > 8 || x + y > 8 {
        return Err(Error::Format("a code-block is larger than 4,096 samples".into()));
    }
    if style & 0x40 != 0 {
        return Err(Error::Unsupported(
            "this is a High-Throughput JPEG 2000 file (HTJ2K, Part 15), which this reader does not support".into(),
        ));
    }
    if transform > 1 {
        return Err(Error::Unsupported("Part 2 wavelet transforms are not read".into()));
    }
    let mut sizes = Vec::new();
    if precincts {
        for (i, &b) in c.take(usize::from(levels) + 1)?.iter().enumerate() {
            let (px, py) = (b & 15, b >> 4);
            if i > 0 && (px == 0 || py == 0) {
                return Err(Error::Format("a precinct is too small to hold its bands".into()));
            }
            sizes.push((px, py));
        }
    }
    Ok(Coding { levels, block: (x + 2, y + 2), style, reversible: transform == 1, precincts: sizes })
}

fn quant(c: &mut Cur<'_>) -> Result<Quant> {
    let s = c.u8()?;
    let mut steps = Vec::new();
    let style = s & 31;
    match style {
        0 => steps.extend(c.data.iter().map(|b| (b >> 3, 0))),
        1 | 2 => {
            while c.len() >= 2 {
                let v = c.u16()?;
                steps.push(((v >> 11) as u8, v & 0x7ff));
            }
        }
        _ => return Err(Error::Unsupported("Part 2 quantization is not read".into())),
    }
    if steps.is_empty() {
        return Err(Error::Format("a quantization segment has no step sizes".into()));
    }
    Ok(Quant { guard: s >> 5, derived: style == 1, steps })
}

/// Numbered pieces of one long segment (PPM, PPT, PLM, PLT, TLM).
#[derive(Debug, Default)]
pub(crate) struct Pieces(Vec<(u8, Vec<u8>)>);

impl Pieces {
    pub fn push(&mut self, body: &[u8]) -> Result<()> {
        let mut c = Cur::new(body);
        let index = c.u8()?;
        self.0.push((index, c.data.to_vec()));
        Ok(())
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// In the order of their numbers; more than 256 wrap, so equal numbers keep the file's order.
    pub fn sorted(mut self) -> Vec<Vec<u8>> {
        if self.0.len() <= 256 {
            self.0.sort_by_key(|p| p.0);
        }
        self.0.into_iter().map(|p| p.1).collect()
    }

    pub fn joined(self) -> Vec<u8> {
        self.sorted().concat()
    }
}

/// One tile-part as TLM lists it.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Listed {
    pub tile: u32,
    pub len: u32,
}

/// The main header.
pub(crate) struct Main {
    pub siz: Siz,
    pub params: Params,
    pub tlm: Vec<Listed>,
    /// Packed packet headers of each tile-part, in the codestream's order.
    pub ppm: Option<Vec<Vec<u8>>>,
    /// Packet lengths (still encoded) of each tile-part, in the codestream's order.
    pub plm: Vec<Vec<u8>>,
    /// Where the first tile-part starts.
    pub end: u64,
    pub notes: Vec<String>,
}

/// Reads one marker segment: its marker, its body, and where the next starts.
pub(crate) fn segment(src: &dyn Source, at: u64, hint: u64) -> Result<(u16, Vec<u8>, u64)> {
    let head = need(src, at, 2, hint)?;
    let marker = Cur::new(&head).u16()?;
    // Markers without a segment.
    if marker == SOD || marker == 0xff4f || marker == 0xffd9 || (0xff30..=0xff3f).contains(&marker) {
        return Ok((marker, Vec::new(), at + 2));
    }
    if marker < 0xff00 {
        return Err(Error::Format(format!("there is no marker at byte {at} of the codestream's header")));
    }
    let len = Cur::new(&need(src, at + 2, 2, hint)?).u16()?;
    if len < 2 {
        return Err(Error::Format("a marker segment is shorter than its length field".into()));
    }
    let body = need(src, at + 4, usize::from(len) - 2, hint)?;
    Ok((marker, body.into_owned(), at + 2 + u64::from(len)))
}

pub(crate) fn main(src: &dyn Source, start: u64) -> Result<Main> {
    let (marker, _, mut at) = segment(src, start, HINT)?;
    if marker != 0xff4f {
        return Err(Error::Format("the codestream doesn't start with its SOC marker".into()));
    }
    let mut siz: Option<Siz> = None;
    let mut params = Params::default();
    let (mut tlm, mut ppm, mut plm) = (Pieces::default(), Pieces::default(), Pieces::default());
    let mut notes = Vec::new();
    for _ in 0..SEGMENTS {
        let (marker, body, next) = segment(src, at, HINT)?;
        match marker {
            SOT => {
                let Some(siz) = siz else {
                    return Err(Error::Format("the codestream has no SIZ marker".into()));
                };
                if params.cod.is_none() || (params.qcd.is_none() && params.qcc.len() < siz.components.len()) {
                    return Err(Error::Format("the main header lacks its coding or quantization defaults".into()));
                }
                let tlm = listed(tlm).unwrap_or_else(|_| {
                    notes.push("the tile-part list (TLM) is damaged and was ignored".into());
                    Vec::new()
                });
                let ppm = if ppm.is_empty() { None } else { Some(packed(ppm)?) };
                let plm = lengths(plm).unwrap_or_else(|_| {
                    notes.push("the packet length list (PLM) is damaged and was ignored".into());
                    Vec::new()
                });
                return Ok(Main { siz, params, tlm, ppm, plm, end: at, notes });
            }
            0xffd9 | SOD => return Err(Error::Format("the codestream has no tiles".into())),
            0xff51 => {
                if siz.is_none() {
                    siz = Some(read_siz(&body)?);
                }
            }
            0xff50 => {
                // CAP: bit 14 (from the left, 15) of Pcap says Part 15 is needed.
                let pcap = Cur::new(&body).u32()?;
                if pcap & (1 << 17) != 0 {
                    return Err(Error::Unsupported(
                        "this is a High-Throughput JPEG 2000 file (HTJ2K, Part 15), which this reader does not support".into(),
                    ));
                }
            }
            0xff55 => tlm.push(&body)?,
            0xff60 => ppm.push(&body)?,
            0xff57 => plm.push(&body)?,
            _ => {
                let Some(siz) = &siz else {
                    return Err(Error::Format("the SIZ marker is not the first".into()));
                };
                params.read(marker, &body, siz.components.len())?;
            }
        }
        at = next;
    }
    Err(Error::Format("the main header doesn't end".into()))
}

fn read_siz(body: &[u8]) -> Result<Siz> {
    let mut c = Cur::new(body);
    c.u16()?;
    let mut v = [0u32; 8];
    for v in &mut v {
        *v = c.u32()?;
    }
    let [x1, y1, x0, y0, tw, th, tx, ty] = v;
    if x0 >= x1 || y0 >= y1 {
        return Err(Error::Format("the image is empty".into()));
    }
    let first_tile_reaches = |o: u32, size: u32, start: u32| o <= start && u64::from(o) + u64::from(size) > u64::from(start);
    if tw == 0 || th == 0 || !first_tile_reaches(tx, tw, x0) || !first_tile_reaches(ty, th, y0) {
        return Err(Error::Format("the first tile doesn't reach the image".into()));
    }
    let image = Rect::new(x0.into(), y0.into(), x1.into(), y1.into());
    let count = c.u16()?;
    if count == 0 || count > 16384 {
        return Err(Error::Format(format!("{count} components; 1 to 16,384 are allowed")));
    }
    let mut components = Vec::with_capacity(usize::from(count));
    for _ in 0..count {
        let depth = c.u8()?;
        let (dx, dy) = (u32::from(c.u8()?), u32::from(c.u8()?));
        if dx == 0 || dy == 0 {
            return Err(Error::Format("a component's subsampling is 0".into()));
        }
        let precision = (depth & 0x7f) + 1;
        let signed = depth & 0x80 != 0;
        if precision > 38 {
            return Err(Error::Format(format!("{precision} bits a sample; 38 is the most")));
        }
        if precision > if signed { 32 } else { 31 } {
            return Err(Error::Unsupported(format!("{precision}-bit samples don't fit the 32-bit output")));
        }
        let r = image.subsample(dx, dy);
        components.push(Component { width: r.width() as u32, height: r.height() as u32, dx, dy, precision, signed });
    }
    let tiles_across = (x1 - tx).div_ceil(tw);
    let tiles_down = (y1 - ty).div_ceil(th);
    if u64::from(tiles_across) * u64::from(tiles_down) > 65535 {
        return Err(Error::Format("there are more than 65,535 tiles".into()));
    }
    Ok(Siz { image, tile: (tw, th), tile_origin: (tx, ty), tiles_across, tiles_down, components })
}

fn listed(tlm: Pieces) -> Result<Vec<Listed>> {
    let mut out = Vec::new();
    for piece in tlm.sorted() {
        let mut c = Cur::new(&piece);
        let s = c.u8()?;
        let (tile, len) = (usize::from((s >> 4) & 3), if s & 0x40 != 0 { 4 } else { 2 });
        while !c.is_empty() {
            let tile = if tile == 0 { out.len() as u32 } else { c.uint(tile)? as u32 };
            out.push(Listed { tile, len: c.uint(len)? as u32 });
        }
    }
    Ok(out)
}

fn packed(ppm: Pieces) -> Result<Vec<Vec<u8>>> {
    let all = ppm.joined();
    let mut c = Cur::new(&all);
    let mut out = Vec::new();
    while !c.is_empty() {
        let n = c.u32()? as usize;
        let n = n.min(c.len());
        out.push(c.take(n)?.to_vec());
    }
    Ok(out)
}

fn lengths(plm: Pieces) -> Result<Vec<Vec<u8>>> {
    let all = plm.joined();
    let mut c = Cur::new(&all);
    let mut out = Vec::new();
    while !c.is_empty() {
        let n = usize::from(c.u8()?);
        out.push(c.take(n)?.to_vec());
    }
    Ok(out)
}

/// Decodes the 7-bit groups PLT and PLM pack packet lengths into.
pub(crate) fn packet_lengths(data: &[u8]) -> Result<Vec<u32>> {
    let mut out = Vec::new();
    let mut v = 0u32;
    let mut open = false;
    for &b in data {
        if v >> 25 != 0 {
            return Err(Error::Format("a packet length doesn't fit 32 bits".into()));
        }
        v = (v << 7) | u32::from(b & 0x7f);
        open = b & 0x80 != 0;
        if !open {
            out.push(v);
            v = 0;
        }
    }
    if open {
        return Err(Error::Format("a packet length is cut off".into()));
    }
    Ok(out)
}
