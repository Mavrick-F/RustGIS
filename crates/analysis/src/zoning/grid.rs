//! Which of many sides or boxes are near a place: a uniform grid over them.

/// The most cells a grid is made of.
const MOST_CELLS: usize = 1 << 26;

/// Items by the cells they lie in, in the items' own coordinates.
pub struct Grid {
    /// The items of cell `c` are `start[c]..start[c + 1]` of `held`.
    start: Vec<u32>,
    held: Vec<u32>,
    origin: [f64; 2],
    cell: [f64; 2],
    size: [usize; 2],
}

/// What an item is between its two corners.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Shape {
    Segment,
    Box,
}

impl Grid {
    /// The grid of `n` items, `item(i)` giving two opposite corners of each, in cells of about
    /// `cell` (each way), larger where they would be too many for the items. An item with a
    /// corner that isn't finite is in no cell.
    pub fn new(n: usize, shape: Shape, cell: [f64; 2], item: impl Fn(usize) -> ([f64; 2], [f64; 2])) -> Grid {
        let finite = |(a, b): &([f64; 2], [f64; 2])| a.iter().chain(b).all(|v| v.is_finite());
        let (mut lo, mut hi) = ([f64::INFINITY; 2], [f64::NEG_INFINITY; 2]);
        for (a, b) in (0..n).map(&item).filter(finite) {
            for k in 0..2 {
                lo[k] = lo[k].min(a[k]).min(b[k]);
                hi[k] = hi[k].max(a[k]).max(b[k]);
            }
        }
        if !(0..2).all(|k| lo[k].is_finite() && hi[k].is_finite()) {
            (lo, hi) = ([0.0; 2], [0.0; 2]);
        }
        let most = n.saturating_mul(2).clamp(1024, MOST_CELLS) as f64;
        let mut cell = cell.map(|c| if c.is_finite() && c > 0.0 { c } else { 1.0 });
        let count = |c: [f64; 2]| (0..2).map(|k| ((hi[k] - lo[k]) / c[k]).floor() + 1.0).product::<f64>();
        while count(cell) > most && cell[0] < 1e300 && cell[1] < 1e300 {
            cell = cell.map(|c| c * 1.5);
        }
        let size = [0, 1].map(|k| (((hi[k] - lo[k]) / cell[k]).floor().max(0.0) as usize + 1).min(MOST_CELLS));
        let mut grid = Grid { start: Vec::new(), held: Vec::new(), origin: lo, cell, size };
        let mut start = vec![0u32; size[0].saturating_mul(size[1]).min(2 * MOST_CELLS) + 1];
        for (a, b) in (0..n).map(&item).filter(finite) {
            grid.cells(a, b, [0.0; 2], shape, |c| {
                if let Some(n) = start.get_mut(c + 1) {
                    *n = n.saturating_add(1);
                }
            });
        }
        let mut sum = 0u32;
        for n in &mut start {
            sum = sum.saturating_add(*n);
            *n = sum;
        }
        let mut held = vec![0u32; sum as usize];
        let mut next = start.clone();
        for i in 0..n {
            let ends = item(i);
            if !finite(&ends) {
                continue;
            }
            grid.cells(ends.0, ends.1, [0.0; 2], shape, |c| {
                if let Some(at) = next.get_mut(c) {
                    if let Some(h) = held.get_mut(*at as usize) {
                        *h = i as u32;
                    }
                    *at = at.saturating_add(1);
                }
            });
        }
        (grid.start, grid.held) = (start, held);
        grid
    }

    /// The items that may come within `pad` (each way) of the segment or box from `a` to `b`, each
    /// once, in order.
    pub fn near(&self, a: [f64; 2], b: [f64; 2], pad: [f64; 2], shape: Shape, found: &mut Vec<u32>) {
        found.clear();
        self.visit(a, b, pad, shape, |i| found.push(i));
        found.sort_unstable();
        found.dedup();
    }

    /// Goes over the items [`near`](Grid::near) finds, in no order and some more than once.
    pub fn visit(&self, a: [f64; 2], b: [f64; 2], pad: [f64; 2], shape: Shape, mut f: impl FnMut(u32)) {
        if self.held.is_empty() || !a.iter().chain(&b).all(|v| v.is_finite()) {
            return;
        }
        // Past the grid there is nothing.
        let outside = |k: usize| {
            let end = self.origin[k] + self.cell[k] * self.size[k] as f64;
            a[k].max(b[k]) + pad[k] < self.origin[k] || a[k].min(b[k]) - pad[k] > end
        };
        if outside(0) || outside(1) {
            return;
        }
        self.cells(a, b, pad, shape, |c| {
            if let (Some(&from), Some(&to)) = (self.start.get(c), self.start.get(c + 1)) {
                self.held.get(from as usize..to as usize).unwrap_or_default().iter().for_each(|&i| f(i));
            }
        });
    }

    /// The cells the item from `a` to `b`, grown by `pad`, reaches.
    fn cells(&self, a: [f64; 2], b: [f64; 2], pad: [f64; 2], shape: Shape, mut f: impl FnMut(usize)) {
        let range = |k: usize| {
            let at = |v: f64| (((v - self.origin[k]) / self.cell[k]).floor().max(0.0) as usize).min(self.size[k] - 1);
            (at(a[k].min(b[k]) - pad[k]), at(a[k].max(b[k]) + pad[k]))
        };
        let ((x0, x1), (y0, y1)) = (range(0), range(1));
        // A long segment is in few of its box's cells: only those it comes near are taken.
        let look = shape == Shape::Segment && (x1 - x0 + 1).saturating_mul(y1 - y0 + 1) > 4;
        for y in y0..=y1 {
            for x in x0..=x1 {
                if !look || self.passes(a, b, pad, x, y) {
                    f(y * self.size[0] + x);
                }
            }
        }
    }

    /// Whether the line through `a` and `b` passes within `pad` of a cell's box.
    fn passes(&self, a: [f64; 2], b: [f64; 2], pad: [f64; 2], x: usize, y: usize) -> bool {
        let centre = [self.origin[0] + (x as f64 + 0.5) * self.cell[0], self.origin[1] + (y as f64 + 0.5) * self.cell[1]];
        let half = [self.cell[0] * 0.5 + pad[0], self.cell[1] * 0.5 + pad[1]];
        let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
        let off = (dx * (centre[1] - a[1]) - dy * (centre[0] - a[0])).abs();
        off <= (dx.abs() * half[1] + dy.abs() * half[0]) * (1.0 + 1e-9)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_item_near_a_place_is_found_once_and_few_others() {
        let items: Vec<([f64; 2], [f64; 2])> = (0..400)
            .map(|i| {
                let (x, y) = ((i % 20) as f64 * 10.0, (i / 20) as f64 * 10.0);
                ([x, y], [x + 25.0, y + 13.0])
            })
            .collect();
        for shape in [Shape::Segment, Shape::Box] {
            let grid = Grid::new(items.len(), shape, [7.0, 7.0], |i| items[i]);
            let mut found = Vec::new();
            grid.near([50.0, 50.0], [52.0, 51.0], [0.5, 0.5], Shape::Box, &mut found);
            for (i, (a, _)) in items.iter().enumerate() {
                // The middle of the item in the box asked for: it must be found.
                let (x, y) = (a[0] + 12.5, a[1] + 6.5);
                if (49.5..52.5).contains(&x) && (49.5..51.5).contains(&y) {
                    assert!(found.contains(&(i as u32)));
                }
            }
            assert!(!found.is_empty() && found.len() < 60 && found.windows(2).all(|w| w[0] < w[1]));
            grid.near([5000.0, 0.0], [5001.0, 0.0], [1.0, 1.0], Shape::Box, &mut found);
            assert!(found.is_empty());
        }
        let mut found = vec![1];
        Grid::new(0, Shape::Box, [1.0, 1.0], |_| ([0.0; 2], [0.0; 2])).near([0.0; 2], [1.0; 2], [0.0; 2], Shape::Box, &mut found);
        assert!(found.is_empty());
    }
}
