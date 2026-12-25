//! The order packets come in (T.800 B.12): which component, resolution, precinct and layer each
//! belongs to. Lazy, so a header claiming billions of precincts costs nothing until data backs it.

use std::collections::HashMap;

use crate::geometry::{Precincts, Tile};
use crate::header::{Order, Volume};

/// One precinct of a tile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) struct Key {
    pub comp: u16,
    pub res: u8,
    pub x: u32,
    pub y: u32,
}

/// Steps that find no packet, over a whole tile, before the header counts as nonsense.
const IDLE: u64 = 1 << 28;

pub(crate) struct Progression {
    volumes: Vec<Volume>,
    volume: usize,
    /// Each component's precinct grids, by resolution.
    grids: Vec<Vec<Precincts>>,
    /// Reference-grid steps to one precinct at resolution r: subsampling and levels.
    scale: Vec<(u32, u32, u8)>,
    origin: (u64, u64),
    end: (u64, u64),
    /// Whether the reduced tile starts inside its first precinct, by component and resolution.
    inside: Vec<Vec<(bool, bool)>>,
    started: bool,
    at: At,
    /// Layers sent already, when several volumes can name the same packet.
    seen: Option<HashMap<Key, u16>>,
    layers: u16,
    idle: u64,
}

#[derive(Debug, Clone, Copy, Default)]
struct At {
    layer: u16,
    res: u8,
    comp: u16,
    px: u32,
    py: u32,
    x: u64,
    y: u64,
    current: Option<Key>,
    inner: usize,
}

impl Progression {
    pub fn new(tile: &Tile) -> Self {
        let mut grids = Vec::with_capacity(tile.comps.len());
        let mut inside = Vec::with_capacity(tile.comps.len());
        for c in &tile.comps {
            let mut g = Vec::new();
            let mut n = Vec::new();
            for r in 0..=c.levels() {
                let p = c.precincts(r);
                let res = c.resolution(r);
                n.push(((i64::from(p.x0) << p.px) < res.x0, (i64::from(p.y0) << p.py) < res.y0));
                g.push(p);
            }
            grids.push(g);
            inside.push(n);
        }
        Self {
            seen: (tile.volumes.len() > 1).then(HashMap::new),
            volumes: tile.volumes.clone(),
            volume: 0,
            grids,
            inside,
            scale: tile.comps.iter().map(|c| (c.dx, c.dy, c.levels())).collect(),
            origin: (tile.rect.x0.max(0) as u64, tile.rect.y0.max(0) as u64),
            end: (tile.rect.x1.max(0) as u64, tile.rect.y1.max(0) as u64),
            started: false,
            at: At::default(),
            layers: tile.layers,
            idle: 0,
        }
    }

    fn grid(&self, comp: u16, res: u8) -> Option<&Precincts> {
        self.grids.get(usize::from(comp))?.get(usize::from(res)).filter(|g| !g.is_empty())
    }

    /// The next packet's precinct and layer.
    pub fn next(&mut self) -> Option<(Key, u16)> {
        loop {
            let v = self.volumes.get(self.volume)?.clone();
            if !self.started {
                self.at = At { res: v.resolutions.start, comp: v.components.start, x: self.origin.0, y: self.origin.1, ..At::default() };
                self.started = true;
            }
            let layers = v.layers.min(self.layers);
            let found = match v.order {
                Order::Lrcp | Order::Rlcp => self.by_layer(&v, layers),
                Order::Rpcl | Order::Pcrl | Order::Cprl => self.by_position(&v, layers),
            };
            let Some((key, layer)) = found else {
                if self.idle >= IDLE {
                    return None;
                }
                self.volume += 1;
                self.started = false;
                continue;
            };
            if let Some(seen) = &mut self.seen {
                let next = seen.entry(key).or_insert(0);
                if layer < *next {
                    self.idle += 1;
                    if self.idle >= IDLE {
                        return None;
                    }
                    continue;
                }
                *next = layer + 1;
            }
            return Some((key, layer));
        }
    }

    /// Layer-resolution-component-precinct and resolution-layer-component-precinct.
    fn by_layer(&mut self, v: &Volume, layers: u16) -> Option<(Key, u16)> {
        loop {
            if self.idle >= IDLE {
                return None;
            }
            let mut a = self.at;
            if a.layer >= layers || a.res >= v.resolutions.end || a.comp >= v.components.end {
                return None;
            }
            let grid = self.grid(a.comp, a.res).copied();
            if let Some(g) = grid
                && a.py < g.down
            {
                let key = Key { comp: a.comp, res: a.res, x: a.px, y: a.py };
                a.px += 1;
                if a.px >= g.across {
                    a.px = 0;
                    a.py += 1;
                }
                self.at = a;
                return Some((key, a.layer));
            }
            self.idle += 1;
            (a.px, a.py) = (0, 0);
            a.comp += 1;
            if a.comp >= v.components.end {
                a.comp = v.components.start;
                if v.order == Order::Lrcp {
                    a.res += 1;
                    if a.res >= v.resolutions.end || usize::from(a.res) >= self.most() {
                        a.res = v.resolutions.start;
                        a.layer += 1;
                    }
                } else {
                    a.layer += 1;
                    if a.layer >= layers {
                        a.layer = 0;
                        a.res += 1;
                    }
                }
            }
            self.at = a;
        }
    }

    /// The most resolutions a component has.
    fn most(&self) -> usize {
        self.grids.iter().map(Vec::len).max().unwrap_or(0)
    }

    fn by_position(&mut self, v: &Volume, layers: u16) -> Option<(Key, u16)> {
        if layers == 0 {
            return None;
        }
        let most = self.most().min(usize::from(v.resolutions.end)) as u8;
        loop {
            if self.idle >= IDLE {
                return None;
            }
            if let Some(key) = self.at.current {
                if self.at.layer < layers {
                    self.at.layer += 1;
                    return Some((key, self.at.layer - 1));
                }
                self.at.current = None;
            }
            // The component and resolution ranges the loops inside the position run over.
            let (comps, ress) = match v.order {
                Order::Rpcl => (v.components.clone(), self.at.res..self.at.res.saturating_add(1).min(most)),
                Order::Cprl => (self.at.comp..self.at.comp.saturating_add(1).min(v.components.end), v.resolutions.start..most),
                _ => (v.components.clone(), v.resolutions.start..most),
            };
            if comps.is_empty() || ress.is_empty() {
                return None;
            }
            let count = comps.len() * ress.len();
            let mut hit = None;
            while self.at.inner < count && hit.is_none() {
                let i = self.at.inner;
                self.at.inner += 1;
                self.idle += 1;
                let comp = comps.start + (i / ress.len()) as u16;
                let res = ress.start + (i % ress.len()) as u8;
                hit = self.precinct_at(comp, res);
            }
            if hit.is_some() {
                self.idle = self.idle.saturating_sub(count as u64);
                self.at.current = hit;
                self.at.layer = 0;
                continue;
            }
            self.at.inner = 0;
            let (x, y) = (self.at.x, self.at.y);
            self.idle += count as u64;
            if let Some(x) = self.after(&comps, &ress, x, false) {
                self.at.x = x;
                continue;
            }
            self.at.x = self.origin.0;
            if let Some(y) = self.after(&comps, &ress, y, true) {
                self.at.y = y;
                continue;
            }
            self.at.y = self.origin.1;
            match v.order {
                Order::Rpcl => self.at.res += 1,
                Order::Cprl => self.at.comp += 1,
                _ => return None,
            }
        }
    }

    /// The reference-grid size of a precinct along one axis.
    fn step(&self, comp: u16, res: u8, g: &Precincts, down: bool) -> u64 {
        let (dx, dy, levels) = self.scale.get(usize::from(comp)).copied().unwrap_or((1, 1, 0));
        let (d, p) = if down { (dy, g.py) } else { (dx, g.px) };
        u64::from(d) << (u32::from(levels.saturating_sub(res)) + p)
    }

    /// The nearest position after `at` where a precinct starts.
    fn after(&self, comps: &std::ops::Range<u16>, ress: &std::ops::Range<u8>, at: u64, down: bool) -> Option<u64> {
        let end = if down { self.end.1 } else { self.end.0 };
        let mut best: Option<u64> = None;
        for comp in comps.clone() {
            for res in ress.clone() {
                let Some(g) = self.grid(comp, res) else { continue };
                let step = self.step(comp, res, g, down);
                let next = (at / step + 1).saturating_mul(step);
                if next < end && best.is_none_or(|b| next < b) {
                    best = Some(next);
                }
            }
        }
        best
    }

    /// The precinct that starts at the current position.
    fn precinct_at(&self, comp: u16, res: u8) -> Option<Key> {
        let g = self.grid(comp, res)?;
        let (ix, iy) = *self.inside.get(usize::from(comp))?.get(usize::from(res))?;
        let index = |at: u64, origin: u64, down: bool, first: u32, count: u32, inside: bool| {
            if at == origin && inside {
                return Some(0);
            }
            let step = self.step(comp, res, g, down);
            if !at.is_multiple_of(step) {
                return None;
            }
            let i = u32::try_from((at / step).checked_sub(u64::from(first))?).ok()?;
            (i < count).then_some(i)
        };
        let x = index(self.at.x, self.origin.0, false, g.x0, g.across, ix)?;
        let y = index(self.at.y, self.origin.1, true, g.y0, g.down, iy)?;
        Some(Key { comp, res, x, y })
    }
}
