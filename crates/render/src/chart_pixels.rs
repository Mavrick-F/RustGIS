//! Small pie and bar charts ([`crate::diagrams`]) drawn straight on the pixels, as a
//! [`PixelOp`](crate::bands::PixelOp): each pixel's coverage is worked out from the chart's own
//! shapes instead of filling and stroking paths, which for a chart a few pixels across costs many
//! times the pixels it touches. A county's parcels draw a few hundred thousand of them.
//!
//! A pie's disc covers a pixel by the distance from the pixel's centre to the chart's centre, a
//! pixel's width of blend across the circle. A slice holds the pixels whose centres lie on its side
//! of both its edges (rays from the centre), with a pixel's width of blend across an edge, so two
//! slices sharing an edge add up to the whole pixel, and a slice thinner than a pixel takes its
//! width. An outline covers a pixel by the distance to
//! the slice's two edges and its arc, as wide as the outline (narrower than a pixel, it fades as
//! tiny-skia's hairlines do). A bar chart's boxes cover a pixel by the area they share with it,
//! and their outlines by the area between the box grown and shrunk by half the outline.
//!
//! Each chart's parts are drawn in the order the paths drew them: a background, then each slice or
//! bar filled and outlined. The positions are the frame's own, moved up by whole rows, so a band's
//! pixels are the whole frame's. Where the paths and these pixels differ, it is by an edge pixel's
//! blend: see the tests for how much.

use std::f32::consts::FRAC_1_SQRT_2;

use rustgis_map::Rgba;
use rustgis_map::diagram::MAX_CATEGORIES;
use tiny_skia::PixmapMut;

/// The largest chart, in device pixels (a pie's radius, a bar chart's height), drawn on the pixels:
/// up to it a chart costs a few times less so than with paths; past it, it touches enough pixels
/// that the paths' setup counts for less.
pub(crate) const MAX_SIZE_PX: f32 = 16.0;

/// The widest outline, in device pixels, drawn on the pixels.
pub(crate) const MAX_WIDTH_PX: f32 = 4.0;

/// The most pixels of a row a pie drawn on the pixels covers: its reach each side, and a pixel more
/// each side for where the anchor falls between pixels.
const ROW: usize = (2.0 * (MAX_SIZE_PX + MAX_WIDTH_PX / 2.0 + 1.0)) as usize + 4;

/// Which chart.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum Kind {
    /// Slices clockwise from `start` degrees from north; each part's number is its slice's sweep in
    /// degrees (none drawn for one not above 0).
    Pie { start: f32 },
    /// Bars rising from a baseline; each part's number is its bar's height in pixels.
    Bars,
}

/// One chart to draw on the pixels (see the module).
#[derive(Clone, PartialEq, Debug)]
pub(crate) struct Chart {
    pub(crate) kind: Kind,
    /// Its anchor, in device pixels.
    pub(crate) x: f32,
    pub(crate) y: f32,
    /// A pie's radius or a bar chart's height, in device pixels.
    pub(crate) size: f32,
    /// Its outline's width in pixels; 0 for none.
    pub(crate) width: f32,
    /// The outline's colour and the background's, the layer's opacity in their alpha.
    pub(crate) stroke: Rgba,
    pub(crate) back: Option<Rgba>,
    /// The bars left out (bit `k` for bar `k`): painted over by the charts after it.
    pub(crate) skip: u16,
    /// How many of `parts` it has.
    pub(crate) n: u8,
    /// Each slice's end or bar's height, and its colour (the layer's opacity in its alpha).
    pub(crate) parts: [(f32, Rgba); MAX_CATEGORIES],
}

impl Chart {
    /// It moved right `dx` and down `dy` pixels.
    pub(crate) fn moved(mut self, dx: f32, dy: f32) -> Chart {
        self.x += dx;
        self.y += dy;
        self
    }

    /// The parts it has.
    fn parts(&self) -> &[(f32, Rgba)] {
        self.parts.get(..usize::from(self.n)).unwrap_or_default()
    }

    /// The box it can touch, `[left, top, right, bottom]` in pixels: its shapes, half its outline,
    /// and a pixel of blend.
    pub(crate) fn reach(&self) -> [f32; 4] {
        let past = self.width / 2.0 + 1.0;
        match self.kind {
            Kind::Pie { .. } => {
                let r = self.size + past;
                [self.x - r, self.y - r, self.x + r, self.y + r]
            }
            Kind::Bars => {
                let [l, t, r, b] = crate::diagrams::bar_box(self.x, self.y, self.size, usize::from(self.n));
                [l - past, t - past, r + past, b + past]
            }
        }
    }

    /// Draws it on `pm`, whose first row is the frame's row `top`.
    pub(crate) fn apply(&self, pm: &mut PixmapMut, top: u32) {
        match self.kind {
            Kind::Pie { start } => self.pie(pm, top, start),
            Kind::Bars => self.bars(pm, top),
        }
    }

    /// The frame's pixels (columns, then rows of `pm`) that `[l, t, r, b]` can touch.
    fn span(pm: &PixmapMut, top: u32, [l, t, r, b]: [f32; 4]) -> (std::ops::Range<u32>, std::ops::Range<u32>) {
        let (w, h) = (pm.width() as f32, pm.height() as f32);
        let top = top as f32;
        let within = |v: f32, most: f32| v.max(0.0).min(most) as u32;
        let cols = within(l.floor(), w)..within(r.ceil(), w);
        let rows = within(t.floor() - top, h)..within(b.ceil() - top, h);
        (cols, rows)
    }

    fn pie(&self, pm: &mut PixmapMut, top: u32, start: f32) {
        let (cols, rows) = Self::span(pm, top, self.reach());
        if cols.is_empty() || rows.is_empty() {
            return;
        }
        // Each slice drawn (see `Slice`).
        let mut slices = [Slice::default(); MAX_CATEGORIES];
        let mut count = 0;
        let mut from = start;
        for &(sweep, colour) in self.parts() {
            if sweep > 0.0 {
                let to = from + sweep;
                let dir = |deg: f32| {
                    let a = (deg - 90.0).to_radians();
                    (a.cos(), a.sin())
                };
                if let Some(s) = slices.get_mut(count) {
                    let (u0, u1) = (dir(from), dir(to));
                    *s = Slice {
                        u0,
                        u1,
                        across0: u0.0.abs() + u0.1.abs(),
                        across1: u1.0.abs() + u1.1.abs(),
                        wide: sweep > 180.0,
                        whole: sweep >= 360.0,
                        turn: least(sweep / 360.0, 1.0),
                        colour,
                    };
                    count += 1;
                }
                from = to;
            }
        }
        let slices = slices.get(..count).unwrap_or_default();
        let r = self.size;
        let reach = r + self.width / 2.0 + 1.0;
        let stride = pm.width() as usize * 4;
        let data = pm.data_mut();
        // A row of the chart at a time, its pixels' channels as numbers: every pass below works
        // along the row alone, which the compiler turns into several pixels an instruction.
        let mut ch = [0.0f32; 4 * ROW];
        let (mut px, mut d, mut across, mut disc) = ([0.0f32; ROW], [0.0f32; ROW], [0.0f32; ROW], [0.0f32; ROW]);
        let (mut fill, mut outline) = ([0.0f32; ROW], [0.0f32; ROW]);
        for row in rows {
            let py = (top + row) as f32 + 0.5 - self.y;
            // The columns whose centres lie within `reach` of the centre.
            let half = (reach * reach - py * py).max(0.0).sqrt();
            let from = floor(self.x + 0.5 - half).max(i64::from(cols.start)).min(i64::from(cols.end)) as u32;
            let to = (floor(self.x - 0.5 + half) + 2).min(i64::from(cols.end)).max(i64::from(from)) as u32;
            let n = ((to - from) as usize).min(ROW);
            let at = row as usize * stride + from as usize * 4;
            let Some(pixels) = data.get_mut(at..at + n * 4) else { continue };
            let ch = &mut ch[..n * 4];
            for (c, v) in ch.iter_mut().zip(pixels.iter()) {
                *c = f32::from(*v);
            }
            let (px, d, across, disc) = (&mut px[..n], &mut d[..n], &mut across[..n], &mut disc[..n]);
            let (fill, outline) = (&mut fill[..n], &mut outline[..n]);
            for (k, x) in px.iter_mut().enumerate() {
                *x = (from as usize + k) as f32 + 0.5 - self.x;
            }
            for ((x, d), (across, disc)) in px.iter().zip(d.iter_mut()).zip(across.iter_mut().zip(disc.iter_mut())) {
                *d = (x * x + py * py).sqrt();
                // A pixel's blend across an edge runs as wide as the pixel is across the edge: a
                // pixel's width square on, its diagonal at 45 degrees (at the centre, `NaN`: 1).
                *across = ((x.abs() + py.abs()) / *d).max(1.0);
                *disc = least(most_of(0.5 + (r - *d) / *across, 0.0), 1.0);
            }
            if let Some(back) = self.back {
                layers(ch, back, disc, self.stroke, &[]);
            }
            // An outline's share at a distance from its middle: as much of the pixel's width as the
            // outline holds there, and up to a pixel wide, a pixel-wide line faded to the width, as
            // tiny-skia draws a hairline. That is `lift - fall × distance`, no more than `most`. A
            // hairline's distance is counted across the rows or columns it runs along, as tiny-skia
            // blends it: a slanted one is that much narrower (`slant`, from a direction square to
            // the line).
            let hairline = self.width <= 1.0;
            let (lift, fall, most) = if hairline { (self.width, self.width, self.width) } else { (self.width / 2.0 + 0.5, 1.0, 1.0) };
            let slant = |a: f32, b: f32| if hairline { 1.0 / most_of(a.abs().max(b.abs()), FRAC_1_SQRT_2) } else { 1.0 };
            for s in slices {
                if s.whole {
                    // A disc, outlined along its rim.
                    for (((x, d), disc), (fill, outline)) in
                        px.iter().zip(d.iter()).zip(disc.iter()).zip(fill.iter_mut().zip(outline.iter_mut()))
                    {
                        *fill = *disc;
                        let arc = (d - r).abs() * slant(x / d, py / d);
                        *outline = least(most, most_of(0.0, lift - fall * arc));
                    }
                } else {
                    let (inv0, inv1) = (1.0 / s.across0, 1.0 / s.across1);
                    let (slant0, slant1) = (slant(s.u0.0, s.u0.1), slant(s.u1.0, s.u1.1));
                    for (((x, d), disc), (fill, outline)) in
                        px.iter().zip(d.iter()).zip(disc.iter()).zip(fill.iter_mut().zip(outline.iter_mut()))
                    {
                        let (x, d) = (*x, *d);
                        // How far the centre lies on the inner side of each edge's line, and along it.
                        let (c0, c1) = (s.u0.0 * py - s.u0.1 * x, s.u1.1 * x - s.u1.0 * py);
                        let (a0, a1) = (s.u0.0 * x + s.u0.1 * py, s.u1.0 * x + s.u1.1 * py);
                        // Which side of both edges the centre lies on: a slice past half the turn
                        // holds what its complement doesn't. (Not short-circuited: no branches.)
                        let (i0, i1) = (c0 >= 0.0, c1 >= 0.0);
                        let inside = (s.wide & (i0 | i1)) | (!s.wide & i0 & i1);
                        // How far the centre lies from each edge (a ray from the centre), in pixel
                        // widths, and so how much of the pixel lies on the slice's side of it; the
                        // slice holds what lies on its side of both (for one past half the turn,
                        // what its complement doesn't), so a slice thinner than a pixel takes its
                        // width, and two slices sharing an edge add up to the whole pixel.
                        // Behind one ray while ahead of the other, only the ray ahead cuts the
                        // pixel (so a 180-degree slice does not flip sign along its straight cut).
                        let (in0, in1) = if s.wide { (!i0, !i1) } else { (i0, i1) };
                        let (s0, s1) = if s.wide { (-c0, -c1) } else { (c0, c1) };
                        let e0 = if a0 <= 0.0 { if a1 > 0.0 || in0 { d } else { -d } } else { s0 * inv0 };
                        let e1 = if a1 <= 0.0 { if a0 > 0.0 || in1 { d } else { -d } } else { s1 * inv1 };
                        let h0 = least(most_of(0.5 + e0, 0.0), 1.0);
                        let h1 = least(most_of(0.5 + e1, 0.0), 1.0);
                        let both = most_of(h0 + h1 - 1.0, 0.0);
                        // At the centre, where both edges cross the pixel, the two sides take
                        // less than the slice holds (none at all with the centre on the pixel's
                        // middle): inside the pixel holding the centre, it holds at least its
                        // share of the turn, fading to zero at the pixel's border so it never
                        // spills into a neighbouring pixel on the far side of the apex.
                        let at_centre = most_of(1.0 - 2.0 * most_of(x.abs(), py.abs()), 0.0);
                        let share =
                            if s.wide { 1.0 - most_of(both, (1.0 - s.turn) * at_centre) } else { most_of(both, s.turn * at_centre) };
                        *fill = disc * share;
                        // The outline: the arc between the edges, and both edges as far as the rim.
                        let arc = if inside { (d - r).abs() * slant(x / d, py / d) } else { f32::INFINITY };
                        let (o0, o1) = (a0 - least(most_of(a0, 0.0), r), a1 - least(most_of(a1, 0.0), r));
                        let spokes = least((o0 * o0 + c0 * c0).sqrt() * slant0, (o1 * o1 + c1 * c1).sqrt() * slant1);
                        let near = least(arc, spokes);
                        *outline = least(most, most_of(0.0, lift - fall * near));
                    }
                }
                layers(ch, s.colour, fill, self.stroke, outline);
            }
            for (v, c) in pixels.iter_mut().zip(ch.iter()) {
                // Rounded half up, as `paint` rounds (`f32::round` is a library call).
                *v = (c + 0.5) as u8;
            }
        }
    }

    fn bars(&self, pm: &mut PixmapMut, top: u32) {
        let n = usize::from(self.n);
        let (bar, gap, w) = crate::diagrams::bar_layout(self.size, n);
        let (left, baseline) = (self.x - w / 2.0, self.y + self.size / 2.0);
        if let Some(back) = self.back {
            let b = [left - gap, baseline - self.size - gap, left + w + gap, baseline + gap];
            self.boxed(pm, top, b, back);
        }
        let mut at = left;
        for (k, &(h, colour)) in self.parts().iter().enumerate() {
            if h > 0.0 && !(k < 16 && self.skip & (1 << k) != 0) {
                self.boxed(pm, top, [at, baseline - h, at + bar, baseline], colour);
            }
            at += bar + gap;
        }
    }

    /// Fills box `b` with `fill` (when it shows) and outlines it.
    fn boxed(&self, pm: &mut PixmapMut, top: u32, b: [f32; 4], fill: Rgba) {
        let hw = self.width / 2.0;
        let outer = [b[0] - hw, b[1] - hw, b[2] + hw, b[3] + hw];
        let inner = [b[0] + hw, b[1] + hw, b[2] - hw, b[3] - hw];
        let (cols, rows) = Self::span(pm, top, outer);
        let stride = pm.width() as usize * 4;
        let data = pm.data_mut();
        for row in rows {
            let y = (top + row) as f32;
            for col in cols.clone() {
                let i = row as usize * stride + col as usize * 4;
                let Some(dst) = data.get_mut(i..i + 4) else { continue };
                let x = col as f32;
                if fill.a() > 0 {
                    blend(dst, fill, area(b, x, y));
                }
                if hw > 0.0 {
                    blend(dst, self.stroke, rounded(outer, hw, x, y) - area(inner, x, y));
                }
            }
        }
    }
}

/// A pie's slice as [`Chart::apply`] draws it: its edges as unit directions (screen space, y down)
/// and how wide a pixel is across each, whether it spans more than half the turn, whether the whole turn (a disc, with
/// no edge), and its share of the turn.
#[derive(Clone, Copy)]
struct Slice {
    u0: (f32, f32),
    u1: (f32, f32),
    across0: f32,
    across1: f32,
    wide: bool,
    whole: bool,
    /// Its share of the turn.
    turn: f32,
    colour: Rgba,
}

impl Default for Slice {
    fn default() -> Slice {
        Slice {
            u0: (0.0, 0.0),
            u1: (0.0, 0.0),
            across0: 1.0,
            across1: 1.0,
            wide: false,
            whole: false,
            turn: 0.0,
            colour: Rgba::new(0, 0, 0, 0),
        }
    }
}

/// The smaller of `a` and `b` (`f32::min` also looks for `NaN`, which costs a vector of pixels
/// several instructions).
fn least(a: f32, b: f32) -> f32 {
    if a < b { a } else { b }
}

/// The larger of `a` and `b` (see [`least`]).
fn most_of(a: f32, b: f32) -> f32 {
    if a > b { a } else { b }
}

/// `x` rounded down, as a whole number (`f32::floor` is a library call); far past what an `i64`
/// holds, the nearest it holds.
fn floor(x: f32) -> i64 {
    let t = x as i64;
    if (t as f32) > x { t - 1 } else { t }
}

/// Lays `fill` over the row of premultiplied pixels `ch` (four channels each) at `fill_cover`,
/// then `outline` at `outline_cover` (none past its end), in one pass. A colour at no cover
/// leaves a pixel as it was, exactly.
fn layers(ch: &mut [f32], fill: Rgba, fill_cover: &[f32], outline: Rgba, outline_cover: &[f32]) {
    let channels = |c: Rgba| (f32::from(c.a()) / 255.0, [f32::from(c.r()), f32::from(c.g()), f32::from(c.b()), 255.0]);
    let ((fa, fv), (oa, ov)) = (channels(fill), channels(outline));
    let none = std::iter::repeat(&0.0);
    for ((p, f), o) in ch.as_chunks_mut::<4>().0.iter_mut().zip(fill_cover).zip(outline_cover.iter().chain(none)) {
        let (tf, to) = (fa * f, oa * o);
        for ((c, f), o) in p.iter_mut().zip(fv).zip(ov) {
            let once = f * tf + *c * (1.0 - tf);
            *c = o * to + once * (1.0 - to);
        }
    }
}

/// The share of the pixel with its top left at (`x`, `y`) inside box `b` (none for a box turned
/// inside out).
fn area(b: [f32; 4], x: f32, y: f32) -> f32 {
    (b[2].min(x + 1.0) - b[0].max(x)).max(0.0) * (b[3].min(y + 1.0) - b[1].max(y)).max(0.0)
}

/// The share of the pixel with its top left at (`x`, `y`) inside box `b` with its corners rounded
/// by `round` (an outline's round joins): past both edges at a corner, by the distance from the
/// pixel's centre to the corner's circle.
fn rounded(b: [f32; 4], round: f32, x: f32, y: f32) -> f32 {
    let (cx, cy) = (x + 0.5, y + 0.5);
    let (ix, iy) = (b[0] + round, b[1] + round);
    let (ax, ay) = (b[2] - round, b[3] - round);
    let dx = if cx < ix {
        ix - cx
    } else if cx > ax {
        cx - ax
    } else {
        0.0
    };
    let dy = if cy < iy {
        iy - cy
    } else if cy > ay {
        cy - ay
    } else {
        0.0
    };
    if dx > 0.0 && dy > 0.0 { least(most_of(round + 0.5 - (dx * dx + dy * dy).sqrt(), 0.0), area(b, x, y)) } else { area(b, x, y) }
}

/// Lays `colour` over the premultiplied pixel `d` at `coverage`.
fn blend(d: &mut [u8], colour: Rgba, coverage: f32) {
    if coverage <= 0.0 {
        return;
    }
    // Rounded half up (`f32::round` is a library call; this is the same for what isn't negative).
    let a = (f32::from(colour.a()) * coverage.min(1.0) + 0.5) as u16;
    if a == 0 {
        return;
    }
    let inv = 255 - a;
    for (dc, sc) in d.iter_mut().zip([colour.r(), colour.g(), colour.b()]) {
        *dc = ((u16::from(sc) * a + u16::from(*dc) * inv + 127) / 255) as u8;
    }
    if let Some(da) = d.get_mut(3) {
        *da = (a + (u16::from(*da) * inv + 127) / 255).min(255) as u8;
    }
}
