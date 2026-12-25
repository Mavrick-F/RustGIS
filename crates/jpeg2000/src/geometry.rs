//! Where a tile's resolutions, bands, precincts and code-blocks lie (T.800 Annex B).

use std::sync::Arc;

use crate::header::{Coding, Main, Params, Quant, Volume};
use crate::read::{Rect, ceil_shift};
use crate::{Error, Result};

/// One tile's parameters: the main header's with the tile's own on top.
pub(crate) struct Tile {
    pub rect: Rect,
    pub layers: u16,
    pub transform: bool,
    pub volumes: Vec<Volume>,
    pub comps: Vec<TileComp>,
}

/// One component of one tile.
#[derive(Clone)]
pub(crate) struct TileComp {
    /// The component's samples in this tile.
    pub rect: Rect,
    pub dx: u32,
    pub dy: u32,
    pub coding: Arc<Coding>,
    pub quant: Arc<Quant>,
    /// The region of interest's shift.
    pub roi: u8,
}

/// The precincts of one resolution: the first one's position on the precinct grid, and how many.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Precincts {
    /// Log2 of the size.
    pub px: u32,
    pub py: u32,
    pub x0: u32,
    pub y0: u32,
    pub across: u32,
    pub down: u32,
}

impl Precincts {
    pub fn is_empty(&self) -> bool {
        self.across == 0 || self.down == 0
    }
}

/// One precinct's part of one band, and its code-blocks.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct BandCells {
    pub rect: Rect,
    /// Log2 of the code-block size.
    pub bx: u32,
    pub by: u32,
    /// The first block on the code-block grid.
    pub x0: i64,
    pub y0: i64,
    pub across: u32,
    pub down: u32,
}

impl BandCells {
    pub fn count(&self) -> usize {
        self.across as usize * self.down as usize
    }

    /// A block's rectangle in the band.
    pub fn block(&self, i: u32, j: u32) -> Rect {
        let x = (self.x0 + i64::from(i)) << self.bx;
        let y = (self.y0 + i64::from(j)) << self.by;
        Rect::new(x, y, x + (1 << self.bx), y + (1 << self.by)).intersect(&self.rect)
    }
}

/// How many bands a resolution adds.
pub(crate) fn bands(r: u8) -> usize {
    if r == 0 { 1 } else { 3 }
}

/// Band `b` of resolution `r`, as (horizontally, vertically) high-pass.
pub(crate) fn high(r: u8, b: usize) -> (bool, bool) {
    if r == 0 { (false, false) } else { (b != 1, b != 0) }
}

impl TileComp {
    pub fn levels(&self) -> u8 {
        self.coding.levels
    }

    pub fn resolution(&self, r: u8) -> Rect {
        self.rect.reduce(u32::from(self.levels().saturating_sub(r)))
    }

    pub fn band(&self, r: u8, b: usize) -> Rect {
        if r == 0 {
            return self.resolution(0);
        }
        let n = u32::from(self.levels().saturating_sub(r)) + 1;
        let (hx, hy) = high(r, b);
        let half = 1i64 << (n - 1);
        let side = |v: i64, high: bool| ceil_shift(if high { v - half } else { v }, n);
        Rect::new(side(self.rect.x0, hx), side(self.rect.y0, hy), side(self.rect.x1, hx), side(self.rect.y1, hy))
    }

    pub fn precincts(&self, r: u8) -> Precincts {
        let (px, py) = self.coding.precinct(r);
        let res = self.resolution(r);
        if res.is_empty() {
            return Precincts { px, py, x0: 0, y0: 0, across: 0, down: 0 };
        }
        let (x0, y0) = (res.x0 >> px, res.y0 >> py);
        Precincts {
            px,
            py,
            x0: x0 as u32,
            y0: y0 as u32,
            across: (ceil_shift(res.x1, px) - x0) as u32,
            down: (ceil_shift(res.y1, py) - y0) as u32,
        }
    }

    /// Precinct (`i`, `j`) of resolution `r` in band `b`.
    pub fn cells(&self, r: u8, b: usize, i: u32, j: u32) -> BandCells {
        let p = self.precincts(r);
        let shift = u32::from(r > 0);
        let (px, py) = (p.px.saturating_sub(shift), p.py.saturating_sub(shift));
        let x = (i64::from(p.x0) + i64::from(i)) << px;
        let y = (i64::from(p.y0) + i64::from(j)) << py;
        let rect = Rect::new(x, y, x + (1 << px), y + (1 << py)).intersect(&self.band(r, b));
        let bx = u32::from(self.coding.block.0).min(px);
        let by = u32::from(self.coding.block.1).min(py);
        if rect.is_empty() {
            return BandCells { rect: Rect::default(), bx, by, ..BandCells::default() };
        }
        let (x0, y0) = (rect.x0 >> bx, rect.y0 >> by);
        BandCells { rect, bx, by, x0, y0, across: (ceil_shift(rect.x1, bx) - x0) as u32, down: (ceil_shift(rect.y1, by) - y0) as u32 }
    }

    /// The magnitude bit-planes of a band (T.800 E-2), without a region of interest's.
    pub fn planes(&self, r: u8, b: usize) -> u32 {
        let (e, _) = self.quant.step(self.levels(), r, b);
        (i32::from(self.quant.guard) + e - 1).max(0) as u32
    }
}

impl Tile {
    pub fn new(main: &Main, own: &Params, tile: u32) -> Result<Tile> {
        let siz = &main.siz;
        let rect = siz.tile_rect(tile);
        let Some(cod) = own.cod.as_ref().or(main.params.cod.as_ref()) else {
            return Err(Error::Format("a tile has no coding defaults".into()));
        };
        let same = |list: &mut Vec<Arc<Coding>>, v: &Coding| {
            list.iter().find(|c| ***c == *v).cloned().unwrap_or_else(|| {
                let v = Arc::new(v.clone());
                list.push(v.clone());
                v
            })
        };
        let (mut codings, mut quants) = (Vec::new(), Vec::<Arc<Quant>>::new());
        let mut comps = Vec::with_capacity(siz.components.len());
        for (i, c) in siz.components.iter().enumerate() {
            let i = i as u16;
            // The most specific wins: tile COC, tile COD, main COC, main COD.
            let coding = own.coc.get(&i).or(own.cod.as_ref().map(|c| &c.coding)).or(main.params.coc.get(&i)).unwrap_or(&cod.coding);
            let Some(quant) = own.qcc.get(&i).or(own.qcd.as_ref()).or(main.params.qcc.get(&i)).or(main.params.qcd.as_ref()) else {
                return Err(Error::Format(format!("component {i} has no quantization")));
            };
            let quant = match quants.iter().find(|q| ***q == *quant) {
                Some(q) => q.clone(),
                None => {
                    quants.push(Arc::new(quant.clone()));
                    Arc::new(quant.clone())
                }
            };
            comps.push(TileComp {
                rect: rect.subsample(c.dx, c.dy),
                dx: c.dx,
                dy: c.dy,
                coding: same(&mut codings, coding),
                quant,
                roi: own.rgn.get(&i).or(main.params.rgn.get(&i)).copied().unwrap_or(0),
            });
        }
        let volumes = if !own.poc.is_empty() {
            own.poc.clone()
        } else if !main.params.poc.is_empty() {
            main.params.poc.clone()
        } else {
            vec![Volume { order: cod.order, resolutions: 0..33, components: 0..siz.components.len() as u16, layers: cod.layers }]
        };
        Ok(Tile { rect, layers: cod.layers, transform: cod.transform, volumes, comps })
    }
}
