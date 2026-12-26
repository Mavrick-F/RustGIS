//! What is left of a lot once its setbacks are taken off, and the envelope standing on it. Work
//! is on a flat plane in metres near the origin ([`super::frame`]).

use super::frame::long;
use geo::{Area, Coord, LineString, MultiPolygon, Orient, Polygon, orient::Direction};
use rustgis_data::overlay::{FillRule, OpType, Overlay as _};

/// How far a chord of a rounded setback may lie from its arc, in metres.
const ARC_SAGITTA: f64 = 0.001;
/// Pieces smaller than this, in square metres, are rounding.
const SCRAP: f64 = 0.001;
/// Setbacks along one line that differ by no more than this, in metres, step without an arc: at a
/// 9 m setback that leaves out at most half a square metre.
const SMALL_STEP: f64 = 0.3049;
/// Sides no longer than this, in metres, are places along a street where its width is measured.
const MEASURED: f64 = 1.51;
/// A ring with more sides than this has its strips made in runs of [`RUN`] sides.
const MANY: usize = 160;
const RUN: usize = 12;
/// Lengths below this, in metres, are rounding.
const TINY: f64 = 1e-6;

/// Each ring's sides' setbacks in metres: `setbacks[ring][i]` is that of the side from vertex `i`
/// to the next, the outer ring first.
pub type Setbacks = Vec<Vec<f64>>;

/// The part of `lot` at least each side's setback away from it. A setback is a distance: a point
/// is out when it is nearer to the side (not to the line it lies on) than its setback, so the
/// setback line runs parallel to a side and rounds the corners that point into the lot.
pub fn buildable(lot: &Polygon<f64>, setbacks: &Setbacks) -> MultiPolygon<f64> {
    by_edges(lot, setbacks).unwrap_or_else(|| by_overlay(lot, setbacks))
}

/// [`buildable`] from the yards' edges ([`direct`]). `None` for a lot that way isn't for.
fn by_edges(lot: &Polygon<f64>, setbacks: &Setbacks) -> Option<MultiPolygon<f64>> {
    /// The most sides of a lot whose edges are looked at one by one.
    const MOST: usize = 4000;
    let mut rings = Vec::new();
    for (k, (ring, distances)) in std::iter::once(lot.exterior()).chain(lot.interiors()).zip(setbacks).enumerate() {
        let sides = sides_of(ring, distances, k > 0);
        if sides.len() < 3 {
            return None;
        }
        rings.push(sides);
    }
    (rings.len() == lot.interiors().len() + 1 && rings.iter().map(Vec::len).sum::<usize>() <= MOST).then(|| direct(&rings))?
}

/// [`buildable`] by taking every strip from the lot: any shape, and some fifty times the work.
fn by_overlay(lot: &Polygon<f64>, setbacks: &Setbacks) -> MultiPolygon<f64> {
    let mut out: Vec<Polygon<f64>> = Vec::new();
    for (k, (ring, distances)) in std::iter::once(lot.exterior()).chain(lot.interiors()).zip(setbacks).enumerate() {
        strips(ring, distances, k > 0, &mut out);
    }
    if out.is_empty() {
        return MultiPolygon::new(vec![lot.clone()]);
    }
    let taken = together(out);
    // Winding tells a hole from ground by its direction.
    let turned = (!lot.interiors().is_empty()).then(|| lot.orient(Direction::Default));
    let mut left = turned.as_ref().unwrap_or(lot).boolean_op_with_fill_rule(&taken, OpType::Difference, FillRule::NonZero);
    // Where a whole side is taken, rounding may leave scraps of it.
    left.0.retain(|p| p.unsigned_area() > SCRAP);
    left
}

fn sub(a: Coord<f64>, b: Coord<f64>) -> Coord<f64> {
    Coord { x: a.x - b.x, y: a.y - b.y }
}

/// A side from its start to its end with its setback.
type Set = (Coord<f64>, Coord<f64>, f64);

/// The strips of a lot as one shape. Those of a line drawn with very many sides come in runs, each
/// lying over the next: neighbours are joined two by two, so what they hide goes early.
fn together(mut strips: Vec<Polygon<f64>>) -> MultiPolygon<f64> {
    if strips.iter().map(|p| p.exterior().0.len()).sum::<usize>() <= MANY * 2 {
        return MultiPolygon::new(strips);
    }
    let mut parts: Vec<MultiPolygon<f64>> = Vec::new();
    while !strips.is_empty() {
        let rest = strips.split_off(strips.len().min(4));
        let of = MultiPolygon::new(std::mem::replace(&mut strips, rest));
        parts.push(of.boolean_op_with_fill_rule(&MultiPolygon::new(Vec::new()), OpType::Union, FillRule::NonZero));
    }
    while parts.len() > 1 {
        parts = parts
            .chunks(2)
            .map(|two| match two {
                [a, b] => a.boolean_op_with_fill_rule(b, OpType::Union, FillRule::NonZero),
                other => other.first().cloned().unwrap_or_else(|| MultiPolygon::new(Vec::new())),
            })
            .collect();
    }
    parts.pop().unwrap_or_else(|| MultiPolygon::new(Vec::new()))
}

/// A ring's sides with the lot to their left, those with no length left out and those that run on
/// under one setback joined.
fn sides_of(ring: &LineString<f64>, distances: &[f64], hole: bool) -> Vec<Set> {
    // Sides with no length have no direction; the corner is then the next side's.
    let mut sides: Vec<Set> = ring
        .0
        .windows(2)
        .zip(distances)
        .filter_map(|(w, &d)| match w {
            &[a, b] if long(sub(b, a)) > TINY => Some((a, b, if d.is_finite() { d.max(0.0) } else { 0.0 })),
            _ => None,
        })
        .collect();
    let doubled: f64 = sides.iter().map(|(a, b, _)| a.x * b.y - b.x * a.y).sum();
    // The lot is on the left of an outer ring wound counterclockwise and of a hole wound clockwise.
    if (doubled >= 0.0) == hole {
        sides.reverse();
        for (a, b, _) in &mut sides {
            std::mem::swap(a, b);
        }
    }
    // One straight line under one setback is one side, however many pieces it is drawn in.
    sides.dedup_by(|next, side| {
        let (u, v) = (sub(side.1, side.0), sub(next.1, next.0));
        let straight = (u.x * v.y - u.y * v.x).abs() <= 1e-9 * (u.x * v.x + u.y * v.y);
        let joins = straight && (next.2 - side.2).abs() <= TINY && side.1 == next.0;
        if joins {
            side.1 = next.1;
        }
        joins
    });
    sides
}

/// Whether a setback steps from `d` to `next` without an arc, at a corner between sides `length`
/// and `l` long that turns by `cross` over `dot` (the sides' directions, the second `l` long).
/// Along one street whose width drifts, or is measured from place to place, the setback line steps
/// with it: an arc would read each step as the end of a deeper yard.
fn gentle(d: f64, next: f64, length: f64, l: f64, cross: f64, dot: f64) -> bool {
    let smooth = dot > 0.0 && cross.abs() < 0.1 * dot && length.min(l) >= d.max(next) * cross.max(0.0) / l;
    smooth && ((d - next).abs() <= SMALL_STEP || length.max(l) <= MEASURED)
}

/// How far into the free ground beside an edge is looked for what covers it, in metres.
const ASIDE: f64 = 1e-9;
/// Ends of free stretches this near each other, in metres, are one corner.
const JOIN: f64 = 2e-4;

/// A convex piece of a yard, as the lines around it: inside is where `x * a + y * b > c` for all.
struct Yard {
    low: Coord<f64>,
    high: Coord<f64>,
    lines: std::ops::Range<usize>,
    /// Of one with an arc: the centre, and the squares of the radii all of the arc's chords lie
    /// between.
    arc: Option<(Coord<f64>, f64, f64)>,
}

/// The yards of a lot and their edges.
#[derive(Default)]
struct Yards {
    yards: Vec<Yard>,
    lines: Vec<(f64, f64, f64)>,
    /// Edges the free ground may end at, with it to their left.
    edges: Vec<(Coord<f64>, Coord<f64>)>,
    /// Where each side's edges end in `edges`: they lie near each other.
    groups: Vec<usize>,
    /// The runs of `edges` that are one arc.
    arcs: Vec<std::ops::Range<usize>>,
}

/// Points of an arc, and how far each is inside a yard.
#[derive(Default)]
struct Points {
    x: Vec<f64>,
    y: Vec<f64>,
    inside: Vec<f64>,
}

impl Yards {
    /// Adds a convex piece given counterclockwise.
    fn add(&mut self, corners: &[Coord<f64>]) {
        let from = self.lines.len();
        let (mut low, mut high) = (Coord { x: f64::INFINITY, y: f64::INFINITY }, Coord { x: f64::NEG_INFINITY, y: f64::NEG_INFINITY });
        for (a, b) in corners.iter().zip(corners.iter().cycle().skip(1)) {
            low = Coord { x: low.x.min(a.x), y: low.y.min(a.y) };
            high = Coord { x: high.x.max(a.x), y: high.y.max(a.y) };
            let e = sub(*b, *a);
            let l = long(e);
            if l > 1e-12 {
                let n = (-e.y / l, e.x / l);
                self.lines.push((n.0, n.1, n.0 * a.x + n.1 * a.y));
            }
        }
        self.yards.push(Yard { low, high, lines: from..self.lines.len(), arc: None });
    }

    /// The yards of a ring's sides, the same ground [`strips`] makes.
    fn ring(&mut self, sides: &[Set]) {
        let n = sides.len();
        // Whether a piece at the corner before a side goes on from its strip's end.
        let mut carried = false;
        let mut first = None;
        for (i, &(a, b, d)) in sides.iter().enumerate() {
            let Some(&(p, q, next)) = sides.get((i + 1) % n) else { continue };
            let run = sub(b, a);
            let length = long(run);
            let along = Coord { x: run.x / length, y: run.y / length };
            let inward = Coord { x: -along.y, y: along.x };
            let at = |c: Coord<f64>| Coord { x: c.x + inward.x * d, y: c.y + inward.y * d };
            let to = sub(q, p);
            let l = long(to);
            let cross = along.x * to.y - along.y * to.x;
            let dot = along.x * to.x + along.y * to.y;
            let inside = std::f64::consts::PI - cross.atan2(dot);
            let half = std::f64::consts::FRAC_PI_2;
            // The corner's piece: whether it carries on from this strip, and from the next.
            let (mut here, mut there) = (false, false);
            if (d - next).abs() <= TINY || gentle(d, next, length, l, cross, dot) {
                let sweep = inside - std::f64::consts::PI;
                if d.max(next) > TINY && sweep > 1e-9 {
                    let piece = if (d - next).abs() <= TINY {
                        let piece = sector(b, d, inward, -sweep);
                        self.arcs.push(self.edges.len()..self.edges.len() + piece.len().saturating_sub(2));
                        piece
                    } else {
                        vec![b, at(b), Coord { x: p.x - to.y / l * next, y: p.y + to.x / l * next }]
                    };
                    self.edges.extend(piece.windows(2).skip(1).filter_map(|w| if let &[a, b] = w { Some((a, b)) } else { None }));
                    self.turned(piece);
                    (here, there) = (true, true);
                }
            } else {
                let sweep = (inside - half).clamp(0.0, std::f64::consts::PI);
                if sweep > 1e-9 && d > next {
                    let piece = sector(b, d, inward, -sweep);
                    self.arcs.push(self.edges.len()..self.edges.len() + piece.len().saturating_sub(2));
                    self.edges.extend(piece.windows(2).skip(1).filter_map(|w| if let &[a, b] = w { Some((a, b)) } else { None }));
                    self.edges.extend(piece.last().map(|&e| (e, b)));
                    self.turned(piece);
                    here = true;
                } else if sweep > 1e-9 {
                    let piece = sector(b, next, Coord { x: -to.y / l, y: to.x / l }, sweep);
                    self.arcs.push(self.edges.len()..self.edges.len() + piece.len().saturating_sub(2));
                    self.edges.extend(piece.windows(2).skip(1).filter_map(|w| if let &[a, b] = w { Some((b, a)) } else { None }));
                    self.edges.extend(piece.last().map(|&e| (b, e)));
                    self.turned(piece);
                    there = true;
                }
            }
            if d > TINY {
                // Its ends first: they leave out the strips beside it.
                self.add(&[at(a), a, b, at(b)]);
                if let Some([_, second, third, _]) = self.yards.last().and_then(|y| self.lines.get_mut(y.lines.clone())) {
                    std::mem::swap(second, third);
                }
                self.edges.push((at(a), at(b)));
                if !here {
                    self.edges.push((at(b), b));
                }
                if i == 0 {
                    first = Some((a, at(a)));
                } else if !carried {
                    self.edges.push((a, at(a)));
                }
            } else {
                // The lot's own line, with a thread of what is past it, which edges end at.
                self.edges.push((a, b));
                let out = |c: Coord<f64>| Coord { x: c.x - inward.x * 1e-5, y: c.y - inward.y * 1e-5 };
                self.add(&[out(a), out(b), b, a]);
            }
            carried = there;
            self.groups.push(self.edges.len());
        }
        if !carried {
            self.edges.extend(first);
        }
        self.groups.push(self.edges.len());
    }

    fn turned(&mut self, mut piece: Vec<Coord<f64>>) {
        let doubled: f64 = piece.iter().zip(piece.iter().cycle().skip(1)).map(|(a, b)| a.x * b.y - b.x * a.y).sum();
        let from = piece.first().copied().unwrap_or(Coord { x: 0.0, y: 0.0 });
        let doubled = if doubled.abs() < 1e-3 {
            // Far from the origin that sum is rounding for a sliver.
            piece
                .windows(2)
                .map(|w| if let &[a, b] = w { (a.x - from.x) * (b.y - from.y) - (b.x - from.x) * (a.y - from.y) } else { 0.0 })
                .sum()
        } else {
            doubled
        };
        if doubled < 0.0 {
            piece.reverse();
            piece.rotate_right(1);
        }
        self.add(&piece);
        // The two lines from the corner first: they leave out most of what isn't inside.
        if let Some([_, second, .., last]) = self.yards.last().and_then(|y| self.lines.get_mut(y.lines.clone())) {
            std::mem::swap(second, last);
        }
        if let (&[centre, a, b, ..], Some(yard)) = (piece.as_slice(), self.yards.last_mut()) {
            let from = |c: Coord<f64>| sub(c, centre).x.powi(2) + sub(c, centre).y.powi(2);
            // Chords of one arc are equally long, so equally far in at their middles.
            let middle = Coord { x: (a.x + b.x) * 0.5, y: (a.y + b.y) * 0.5 };
            let arc = piece.iter().skip(1).all(|c| (from(*c) - from(a)).abs() <= 1e-9 * from(a));
            yard.arc = arc.then(|| (centre, from(middle) * (1.0 - 1e-6), from(a) * (1.0 + 1e-6)));
        }
    }

    /// The stretches of an edge, as shares of its length, whose left no yard covers. A yard that
    /// covers all of it goes first in `near`: it likely covers the next edge too.
    fn free(&self, a: Coord<f64>, b: Coord<f64>, near: &mut [Boxed], out: &mut Vec<(f64, f64)>) {
        out.clear();
        let e = sub(b, a);
        let l = long(e);
        if l < 1e-9 {
            return;
        }
        let a = Coord { x: a.x - e.y / l * ASIDE, y: a.y + e.x / l * ASIDE };
        let b = Coord { x: a.x + e.x, y: a.y + e.y };
        let (low, high) = (Coord { x: a.x.min(b.x), y: a.y.min(b.y) }, Coord { x: a.x.max(b.x), y: a.y.max(b.y) });
        out.push((0.0, 1.0));
        for n in 0..near.len() {
            let Some(b) = near.get(n) else { continue };
            if (b.low.x > high.x) | (b.high.x < low.x) | (b.low.y > high.y) | (b.high.y < low.y) {
                continue;
            }
            let Some(y) = self.yards.get(b.yard) else { continue };
            // How far a place on the edge is from the middle of the yard's arc, squared.
            let away = |centre: Coord<f64>, t: f64| (a.x + e.x * t - centre.x).powi(2) + (a.y + e.y * t - centre.y).powi(2);
            if let Some((centre, _, outer)) = y.arc {
                let nearest = ((e.x * (centre.x - a.x) + e.y * (centre.y - a.y)) / (l * l)).clamp(0.0, 1.0);
                if away(centre, nearest) > outer {
                    continue;
                }
            }
            let (mut from, mut to) = (0.0f64, 1.0f64);
            for (i, &(nx, ny, c)) in self.lines.get(y.lines.clone()).unwrap_or_default().iter().enumerate() {
                if i == 2 && y.arc.is_some_and(|(centre, inner, _)| away(centre, from).max(away(centre, to)) < inner) {
                    // Inside every chord.
                    break;
                }
                let at = nx * a.x + ny * a.y - c;
                let gain = nx * e.x + ny * e.y;
                if gain.abs() < 1e-13 {
                    if at <= 0.0 {
                        to = -1.0;
                    }
                } else if gain > 0.0 {
                    from = from.max(-at / gain);
                } else {
                    to = to.min(-at / gain);
                }
                if to <= from {
                    break;
                }
            }
            if to <= from {
                continue;
            }
            let mut i = 0;
            while let Some(&(s, t)) = out.get(i) {
                if to <= s || from >= t {
                    i += 1;
                    continue;
                }
                out.remove(i);
                if t > to {
                    out.insert(i, (to, t));
                }
                if s < from {
                    out.insert(i, (s, from));
                    i += 1;
                }
            }
            if out.is_empty() {
                near.swap(0, n);
                return;
            }
        }
        out.retain(|(s, t)| (t - s) * l > 5e-6);
    }

    /// Marks those of an arc's edges `of` that one of `near` covers whole, by more than rounding: a
    /// yard has no dents, so one that covers both ends of an edge covers it. The yards that cover
    /// the most go first in `near`: they likely cover the next arc too.
    fn cover(&self, of: std::ops::Range<usize>, near: &mut [Boxed], points: &mut Points, hidden: &mut [bool]) {
        const CLEAR: f64 = 1e-7;
        let edges = self.edges.get(of.clone()).unwrap_or_default();
        let hidden = hidden.get_mut(of).unwrap_or_default();
        // Either end of one edge is an end of the next.
        let onward = edges.get(..2).is_none_or(|e| if let [a, b] = e { a.1 == b.0 } else { true });
        let ends = edges.iter().map(|e| if onward { e.0 } else { e.1 }).chain(edges.last().map(|e| if onward { e.1 } else { e.0 }));
        let Points { x, y, inside } = points;
        x.clear();
        y.clear();
        for c in ends {
            x.push(c.x);
            y.push(c.y);
        }
        let (low, high) = around(edges);
        let mut left = edges.len();
        for n in 0..near.len() {
            let Some(b) = near.get(n) else { continue };
            if (b.low.x > high.x) | (b.high.x < low.x) | (b.low.y > high.y) | (b.high.y < low.y) {
                continue;
            }
            let Some(yard) = self.yards.get(b.yard) else { continue };
            let mut lines = self.lines.get(yard.lines.clone()).unwrap_or_default();
            // How far in each point is, or something below zero for one outside.
            inside.clear();
            if let Some((c, inner, _)) = yard.arc {
                // Inside every chord, or else as good as outside.
                inside.extend(x.iter().zip(&*y).map(|(x, y)| inner - (x - c.x) * (x - c.x) - (y - c.y) * (y - c.y)));
                lines = lines.get(..2).unwrap_or(lines);
            } else {
                inside.resize(x.len(), f64::INFINITY);
            }
            let some = lines.iter().all(|&(nx, ny, c)| {
                let mut most = f64::NEG_INFINITY;
                for ((x, y), inside) in x.iter().zip(&*y).zip(inside.iter_mut()) {
                    let far = nx * x + ny * y - c;
                    *inside = if far < *inside { far } else { *inside };
                    most = if *inside > most { *inside } else { most };
                }
                most > CLEAR
            });
            if !some {
                continue;
            }
            let before = left;
            for (h, w) in hidden.iter_mut().zip(inside.windows(2)) {
                if !*h && w.iter().all(|far| *far > CLEAR) {
                    *h = true;
                    left -= 1;
                }
            }
            if before - left > edges.len() / 2 {
                near.swap(0, n);
            }
            if left == 0 {
                break;
            }
        }
    }

    /// The boxes of the yards, by where they begin, and how wide the widest is.
    fn boxes(&self) -> (Vec<Boxed>, f64) {
        let mut out: Vec<Boxed> = self.yards.iter().enumerate().map(|(yard, y)| Boxed { low: y.low, high: y.high, yard }).collect();
        out.sort_unstable_by(|a, b| a.low.x.total_cmp(&b.low.x).then(a.yard.cmp(&b.yard)));
        let widest = out.iter().map(|b| b.high.x - b.low.x).fold(0.0, f64::max);
        (out, widest)
    }
}

/// A yard's box.
#[derive(Clone, Copy)]
struct Boxed {
    low: Coord<f64>,
    high: Coord<f64>,
    yard: usize,
}

/// The boxes of `all` that come near any of `edges`.
fn near<'a>(edges: &[(Coord<f64>, Coord<f64>)], all: impl Iterator<Item = &'a Boxed>, out: &mut Vec<Boxed>) {
    out.clear();
    let (low, high) = around(edges);
    let meets = |b: &&Boxed| {
        // Without branches: which side a box is missed on can't be foreseen.
        (b.high.x >= low.x - JOIN) & (b.low.x <= high.x + JOIN) & (b.low.y <= high.y + JOIN) & (b.high.y >= low.y - JOIN)
    };
    out.extend(all.filter(meets));
}

/// The box around `edges`.
fn around(edges: &[(Coord<f64>, Coord<f64>)]) -> (Coord<f64>, Coord<f64>) {
    let (mut low, mut high) = (Coord { x: f64::INFINITY, y: f64::INFINITY }, Coord { x: f64::NEG_INFINITY, y: f64::NEG_INFINITY });
    for c in edges.iter().flat_map(|e| [e.0, e.1]) {
        low = Coord { x: low.x.min(c.x), y: low.y.min(c.y) };
        high = Coord { x: high.x.max(c.x), y: high.y.max(c.y) };
    }
    (low, high)
}

/// Rings whose inside is asked for place by place, their sides by the bands of height they cross.
struct Inside {
    bands: Vec<Vec<(Coord<f64>, Coord<f64>)>>,
    low: f64,
    per: f64,
}

impl Inside {
    fn new(sides: &[(Coord<f64>, Coord<f64>)]) -> Inside {
        let (low, high) = sides.iter().fold((f64::INFINITY, f64::NEG_INFINITY), |(l, h), s| (l.min(s.0.y), h.max(s.0.y)));
        let n = (sides.len() / 4).clamp(1, 1024);
        let mut out = Inside { bands: vec![Vec::new(); n], low, per: n as f64 / (high - low).max(1e-9) };
        for s in sides {
            let (a, b) = (out.band(s.0.y.min(s.1.y)), out.band(s.0.y.max(s.1.y)));
            out.bands.iter_mut().take(b + 1).skip(a).for_each(|v| v.push(*s));
        }
        out
    }

    fn band(&self, y: f64) -> usize {
        (((y - self.low) * self.per).max(0.0) as usize).min(self.bands.len().saturating_sub(1))
    }

    fn has(&self, c: Coord<f64>) -> bool {
        let mut inside = false;
        for (a, b) in self.bands.get(self.band(c.y)).into_iter().flatten() {
            if (a.y > c.y) != (b.y > c.y) && c.x < (b.x - a.x) * (c.y - a.y) / (b.y - a.y) + a.x {
                inside = !inside;
            }
        }
        inside
    }
}

/// What the yards leave, found edge by edge: the ground that is left ends where a yard does, so its
/// outline is the stretches of the yards' edges that no other yard covers, linked end to end.
/// `None` when they don't link up into rings, as where two yards only just touch.
fn direct(rings: &[Vec<Set>]) -> Option<MultiPolygon<f64>> {
    /// Edges in a row looked at with the same yards.
    const FEW: usize = 4;
    let sides: usize = rings.iter().map(Vec::len).sum();
    let mut yards = Yards {
        yards: Vec::with_capacity(sides * 2),
        lines: Vec::with_capacity(sides * 8),
        edges: Vec::with_capacity(sides * 8),
        groups: Vec::with_capacity(sides + rings.len()),
        arcs: Vec::with_capacity(sides),
    };
    for r in rings {
        yards.ring(r);
    }
    let inside = Inside::new(&rings.iter().flatten().map(|s| (s.0, s.1)).collect::<Vec<_>>());
    let (boxes, widest) = yards.boxes();
    let mut stretches: Vec<(Coord<f64>, Coord<f64>)> = Vec::new();
    let (mut free, mut beside, mut close) = (Vec::new(), Vec::new(), Vec::new());
    // The edges of arcs that a yard covers whole: most are.
    let mut hidden = vec![false; yards.edges.len()];
    let (mut arcs, mut points) = (yards.arcs.iter().peekable(), Points::default());
    let (mut by_reach, mut shown) = (Vec::new(), Vec::new());
    let mut from = 0;
    for &to in &yards.groups {
        let edges = yards.edges.get(from..to).unwrap_or_default();
        let start = std::mem::replace(&mut from, to);
        let (low, high) = around(edges);
        let begin = boxes.partition_point(|b| b.low.x < low.x - JOIN - widest);
        let end = boxes.partition_point(|b| b.low.x <= high.x + JOIN);
        near(edges, boxes.get(begin..end).unwrap_or_default().iter(), &mut beside);
        while let Some(of) = arcs.next_if(|a| a.end <= to) {
            by_reach.clone_from(&beside);
            yards.cover(of.clone(), &mut by_reach, &mut points, &mut hidden);
        }
        shown.clear();
        shown.extend(edges.iter().zip(hidden.get(start..).unwrap_or_default()).filter(|(_, h)| !**h).map(|(e, _)| *e));
        for few in shown.chunks(FEW) {
            near(few, beside.iter(), &mut close);
            for &(a, b) in few {
                yards.free(a, b, &mut close, &mut free);
                let e = sub(b, a);
                let l = long(e);
                for &(s, t) in &free {
                    let on = |t: f64| Coord { x: a.x + e.x * t, y: a.y + e.y * t };
                    let mid = on(0.5 * (s + t));
                    if inside.has(Coord { x: mid.x - e.y / l * ASIDE, y: mid.y + e.x / l * ASIDE }) {
                        stretches.push((on(s), on(t)));
                    }
                }
            }
        }
    }
    link(stretches)
}

/// Links stretches of outline into rings, ground to their left.
fn link(stretches: Vec<(Coord<f64>, Coord<f64>)>) -> Option<MultiPolygon<f64>> {
    let mut by_x: Vec<usize> = (0..stretches.len()).collect();
    let start = |k: usize| stretches.get(k).map_or(Coord { x: f64::NAN, y: f64::NAN }, |s| s.0);
    by_x.sort_unstable_by(|&a, &b| start(a).x.total_cmp(&start(b).x));
    // What each goes on with: the stretch that starts nearest its end.
    let mut next = Vec::with_capacity(stretches.len());
    let mut taken = vec![false; stretches.len()];
    for (k, &(_, end)) in stretches.iter().enumerate() {
        let from = by_x.partition_point(|&i| start(i).x < end.x - JOIN);
        let near = by_x.iter().skip(from).take_while(|&&i| start(i).x <= end.x + JOIN).filter(|&&i| i != k);
        let near = near.map(|&i| (sub(start(i), end), i)).map(|(v, i)| (long(v), i)).min_by(|a, b| a.0.total_cmp(&b.0));
        let (_, i) = near.filter(|n| n.0 <= JOIN)?;
        let taken = taken.get_mut(i)?;
        if std::mem::replace(taken, true) {
            return None;
        }
        next.push(i);
    }
    let mut done = vec![false; stretches.len()];
    let mut outer: Vec<Polygon<f64>> = Vec::new();
    let mut holes: Vec<LineString<f64>> = Vec::new();
    for k in 0..stretches.len() {
        let mut ring = Vec::new();
        let mut i = k;
        while !std::mem::replace(done.get_mut(i)?, true) {
            ring.push(start(i));
            i = *next.get(i)?;
        }
        let Some(&first) = ring.first() else { continue };
        ring.push(first);
        let doubled: f64 = ring
            .windows(2)
            .map(|w| if let &[a, b] = w { (a.x - first.x) * (b.y - first.y) - (b.x - first.x) * (a.y - first.y) } else { 0.0 })
            .sum();
        if doubled > 2.0 * SCRAP {
            outer.push(Polygon::new(LineString::new(ring), Vec::new()));
        } else if doubled < -2.0 * SCRAP {
            holes.push(LineString::new(ring));
        }
    }
    for hole in holes {
        let at = *hole.0.first()?;
        let holds = |p: &&mut Polygon<f64>| {
            let sides: Vec<_> = p.exterior().0.windows(2).filter_map(|w| if let &[a, b] = w { Some((a, b)) } else { None }).collect();
            Inside::new(&sides).has(at)
        };
        outer.iter_mut().filter(holds).min_by(|a, b| a.unsigned_area().total_cmp(&b.unsigned_area()))?.interiors_push(hole);
    }
    Some(MultiPolygon::new(outer))
}

/// What a ring's setbacks take: the strip along each side, and the sectors around the corners a
/// strip doesn't reach.
///
/// The strips' outlines add up to two paths, the ring and a way back along the setback lines, whose
/// winding is the count of the strips over a place. A ring of very many sides comes in runs instead,
/// each its own outline.
fn strips(ring: &LineString<f64>, distances: &[f64], hole: bool, out: &mut Vec<Polygon<f64>>) {
    let sides = sides_of(ring, distances, hole);
    if sides.iter().all(|s| s.2 <= TINY) {
        return;
    }
    let n = sides.len();
    if n > MANY {
        for from in (0..n).step_by(RUN) {
            let to = (from + RUN).min(n);
            let mut line = Vec::with_capacity(RUN * 3);
            line_back(&sides, from..to, &mut line, out);
            // Up the lot's side and back along the setback line.
            let run = sides.get(from..to).unwrap_or_default();
            let mut whole: Vec<Coord<f64>> = run.iter().map(|s| s.0).collect();
            whole.extend(run.last().map(|s| s.1));
            line.reverse();
            whole.extend(line);
            whole.extend(whole.first().copied());
            out.push(Polygon::new(LineString::new(whole), Vec::new()));
        }
        return;
    }
    let mut line: Vec<Coord<f64>> = Vec::with_capacity(n * 3 + 1);
    line_back(&sides, 0..n, &mut line, out);
    line.reverse();
    line.extend(line.first().copied());
    let mut whole: Vec<Coord<f64>> = sides.iter().map(|s| s.0).collect();
    whole.extend(whole.first().copied());
    out.push(Polygon::new(LineString::new(whole), vec![LineString::new(line)]));
}

/// The way along the setback lines of the sides in `of`, corners after each included, and the
/// sectors at corners between yards that differ.
fn line_back(sides: &[Set], of: std::ops::Range<usize>, line: &mut Vec<Coord<f64>>, out: &mut Vec<Polygon<f64>>) {
    let n = sides.len();
    let last = of.end;
    for (i, &(a, b, d)) in sides.iter().enumerate().take(last).skip(of.start) {
        let run = sub(b, a);
        let length = long(run);
        let along = Coord { x: run.x / length, y: run.y / length };
        let inward = Coord { x: -along.y, y: along.x };
        let at = |c: Coord<f64>| Coord { x: c.x + inward.x * d, y: c.y + inward.y * d };
        line.push(at(a));
        line.push(at(b));
        // A run of less than the ring goes on to where the next one's line starts.
        let ends = i + 1 == last && last - of.start < n;
        // The corner at `b`, between this side and the next.
        let Some(&(p, q, next)) = sides.get((i + 1) % n) else { continue };
        let to = sub(q, p);
        let cross = along.x * to.y - along.y * to.x;
        let dot = along.x * to.x + along.y * to.y;
        // How far the ring turns inward at the corner: positive at an ordinary corner, negative
        // at one that points into the lot. The angle inside is 180° less it.
        let inside = std::f64::consts::PI - cross.atan2(dot);
        let half = std::f64::consts::FRAC_PI_2;
        if (d - next).abs() <= TINY {
            let sweep = inside - std::f64::consts::PI;
            if d > TINY && sweep > 1e-9 {
                // The arc, less its ends, which are the two setback lines'.
                let arc = sector(b, d, inward, -sweep);
                let keep = arc.len().saturating_sub(if ends { 2 } else { 3 });
                line.extend(arc.iter().skip(2).take(keep));
            } else if cross > 0.0 && !ends {
                line.push(b);
            }
            continue;
        }
        if gentle(d, next, length, long(to), cross, dot) {
            if cross > 0.0 {
                line.push(b);
            } else if ends {
                let l = long(to);
                line.push(Coord { x: p.x - to.y / l * next, y: p.y + to.x / l * next });
            }
            continue;
        }
        line.push(b);
        let (radius, from, sweep) = if d > next {
            (d, inward, (inside - half).clamp(0.0, std::f64::consts::PI))
        } else {
            // From the next side's inward normal, back toward this side.
            let l = long(to);
            (next, Coord { x: -to.y / l, y: to.x / l }, -(inside - half).clamp(0.0, std::f64::consts::PI))
        };
        if radius > TINY && sweep.abs() > 1e-9 {
            // The sector opens away from the side it belongs to.
            out.push(ccw(sector(b, radius, from, -sweep)));
        }
    }
}

/// The sector around `centre` from the direction `from`, turned by `sweep` radians
/// (counterclockwise when positive), with the chords inside its arc by at most [`ARC_SAGITTA`].
fn sector(centre: Coord<f64>, radius: f64, from: Coord<f64>, sweep: f64) -> Vec<Coord<f64>> {
    if sweep.abs() < 1e-3 {
        // A curve's own corners: the chord is as good as the arc.
        let (sin, cos) = sweep.sin_cos();
        let to = Coord { x: from.x * cos - from.y * sin, y: from.x * sin + from.y * cos };
        return vec![
            centre,
            Coord { x: centre.x + radius * from.x, y: centre.y + radius * from.y },
            Coord { x: centre.x + radius * to.x, y: centre.y + radius * to.y },
        ];
    }
    let step = 2.0 * (1.0 - (ARC_SAGITTA / radius).min(1.0)).acos();
    let n = (sweep.abs() / step.max(0.01)).ceil().clamp(1.0, 720.0) as usize;
    let mut ring = vec![centre];
    ring.extend((0..=n).map(|i| {
        let (sin, cos) = (sweep * i as f64 / n as f64).sin_cos();
        Coord { x: centre.x + radius * (from.x * cos - from.y * sin), y: centre.y + radius * (from.x * sin + from.y * cos) }
    }));
    ring
}

fn ccw(mut ring: Vec<Coord<f64>>) -> Polygon<f64> {
    let doubled: f64 = ring.iter().zip(ring.iter().cycle().skip(1)).map(|(a, b)| a.x * b.y - b.x * a.y).sum();
    if doubled < 0.0 {
        ring.reverse();
    }
    Polygon::new(LineString::new(ring), Vec::new())
}

/// A storey-high or taller slab of an envelope: `area` from `base` to `top` metres.
#[derive(Clone, Debug, PartialEq)]
pub struct Tier {
    pub area: MultiPolygon<f64>,
    pub base: f64,
    pub top: f64,
}

/// The volume of an envelope's tiers in cubic metres.
pub fn volume(tiers: &[Tier]) -> f64 {
    tiers.iter().map(|t| t.area.unsigned_area() * (t.top - t.base).max(0.0)).sum()
}

#[cfg(test)]
mod tests {
    use super::*;
    use geo::{Contains, Distance, Euclidean, Line, Point};

    fn lot(ring: &[(f64, f64)]) -> Polygon<f64> {
        Polygon::new(LineString::from(ring.to_vec()), vec![])
    }

    /// Checks `buildable` point by point against the distance to each side, which is its definition.
    fn agrees_with_distances(lot: &Polygon<f64>, d: &[f64]) {
        for got in [buildable(lot, &vec![d.to_vec()]), by_overlay(lot, &vec![d.to_vec()])] {
            agrees(lot, d, &got);
        }
    }
    fn agrees(lot: &Polygon<f64>, d: &[f64], got: &MultiPolygon<f64>) {
        let sides: Vec<Line<f64>> = lot.exterior().lines().collect();
        let mut inside = 0;
        for i in 0..160 {
            for j in 0..160 {
                let p = Point::new(-5.0 + i as f64 * 0.3711, -5.0 + j as f64 * 0.3673);
                if !lot.contains(&p) {
                    assert!(!got.contains(&p));
                    continue;
                }
                let clear = sides.iter().zip(d).map(|(s, d)| Euclidean.distance(&p, s) - d).fold(f64::INFINITY, f64::min);
                if clear.abs() > 0.001 {
                    assert_eq!(got.contains(&p), clear > 0.0, "{p:?} {clear}");
                    inside += usize::from(clear > 0.0);
                }
            }
        }
        assert!(inside > 0);
    }

    #[test]
    fn a_rectangle_loses_its_yards_exactly() {
        let l = lot(&[(0.0, 0.0), (20.0, 0.0), (20.0, 40.0), (0.0, 40.0), (0.0, 0.0)]);
        let got = buildable(&l, &vec![vec![9.0, 1.5, 7.5, 1.5]]);
        assert!((got.unsigned_area() - 17.0 * 23.5).abs() < 1e-5, "{}", got.unsigned_area());
        let mut back = l.exterior().0.clone();
        back.reverse();
        let same = buildable(&Polygon::new(LineString::new(back), vec![]), &vec![vec![1.5, 7.5, 1.5, 9.0]]);
        assert!((same.unsigned_area() - 17.0 * 23.5).abs() < 1e-5, "{}", same.unsigned_area());
    }

    #[test]
    fn every_shape_keeps_what_is_far_enough_from_each_side() {
        // Obtuse corners, an L, a dart, a notch.
        for (ring, d) in [
            (vec![(15.0, 0.0), (25.0, 0.0), (45.0, 45.0), (0.0, 45.0), (15.0, 0.0)], vec![9.0, 1.5, 7.5, 3.0]),
            (
                vec![(0.0, 0.0), (45.0, 0.0), (45.0, 20.0), (20.0, 20.0), (20.0, 45.0), (0.0, 45.0), (0.0, 0.0)],
                vec![8.0, 2.0, 6.0, 3.0, 5.0, 1.0],
            ),
            (vec![(0.0, 0.0), (45.0, 0.0), (45.0, 20.0), (20.0, 20.0), (20.0, 45.0), (0.0, 45.0), (0.0, 0.0)], vec![4.0; 6]),
            (vec![(0.0, 0.0), (22.0, 20.0), (45.0, 0.0), (45.0, 45.0), (0.0, 45.0), (0.0, 0.0)], vec![6.0, 2.0, 1.0, 5.0, 3.0]),
        ] {
            let l = lot(&ring);
            agrees_with_distances(&l, &d);
            let (mut back, mut turned) = (ring.clone(), d.clone());
            back.reverse();
            turned.reverse();
            agrees_with_distances(&lot(&back), &turned);
        }
    }

    #[test]
    fn a_curve_tighter_than_its_setback_hides_nothing() {
        // Corners rounded at 4 m under setbacks of 9 and 3 m, in short sides.
        let mut ring = vec![(0.0, 0.0), (40.0, 0.0), (40.0, 36.0)];
        ring.extend((1..=9).map(|i| f64::from(i) * 10.0_f64.to_radians()).map(|t| (36.0 + 4.0 * t.cos(), 36.0 + 4.0 * t.sin())));
        ring.extend([(0.0, 40.0), (0.0, 0.0)]);
        let n = ring.len() - 1;
        agrees_with_distances(&lot(&ring), &vec![9.0; n]);
        agrees_with_distances(&lot(&ring), &vec![3.0; n]);
        let mixed: Vec<f64> = (0..n).map(|i| if (1..6).contains(&i) { 9.0 } else { 7.0 }).collect();
        agrees_with_distances(&lot(&ring), &mixed);
    }

    #[test]
    fn both_ways_to_what_is_left_agree() {
        // A house lot on a bent street, an L whose inner corner a deep yard goes around, a waist
        // that yards part in two, a rounded corner tighter than its yard, and one used up.
        let rect = [(0.0, 0.0), (20.0, 0.0), (20.0, 12.0), (0.0, 12.0)];
        let mut round = vec![(0.0, 0.0), (30.0, 0.0)];
        round.extend((0..=12).map(|i| f64::from(i) * 7.5_f64.to_radians()).map(|t| (30.0 + 4.0 * t.sin(), 4.0 - 4.0 * t.cos())));
        round.extend([(34.0, 40.0), (0.0, 40.0)]);
        let round_yards: Vec<f64> = (0..round.len()).map(|i| if i > 14 { 2.4 } else { 7.6 }).collect();
        let cases: [(&[(f64, f64)], Vec<f64>, usize); 5] = [
            (&[(0.0, 0.0), (10.0, -1.0), (20.0, 0.0), (21.0, 40.0), (-1.0, 40.0)], vec![7.0, 7.0, 3.0, 7.5, 2.4], 1),
            (&[(0.0, 0.0), (45.0, 0.0), (45.0, 20.0), (20.0, 20.0), (20.0, 45.0), (0.0, 45.0)], vec![2.0, 3.0, 6.0, 4.0, 1.0, 0.0], 1),
            (&[(0.0, 0.0), (20.0, 8.0), (40.0, 0.0), (40.0, 20.0), (20.0, 12.0), (0.0, 20.0)], vec![3.0; 6], 2),
            (&round, round_yards, 1),
            (&rect, vec![6.5; 4], 0),
        ];
        for (corners, d, parts) in cases {
            let l = lot(&[corners, &corners[..1]].concat());
            let got = by_edges(&l, &vec![d.clone()]).unwrap();
            let slow = by_overlay(&l, &vec![d]);
            assert_eq!((got.0.len(), slow.0.len()), (parts, parts));
            assert!((got.unsigned_area() - slow.unsigned_area()).abs() < 1e-3, "{} {}", got.unsigned_area(), slow.unsigned_area());
        }
        // A hole's yards go around it.
        let l = Polygon::new(
            lot(&[&rect[..], &rect[..1]].concat()).exterior().clone(),
            vec![LineString::from(vec![(8.0, 5.0), (8.0, 7.0), (10.0, 7.0), (10.0, 5.0), (8.0, 5.0)])],
        );
        let d = vec![vec![0.0; 4], vec![1.0; 4]];
        let (got, slow) = (by_edges(&l, &d).unwrap(), by_overlay(&l, &d));
        assert_eq!(got.0[0].interiors().len(), 1);
        assert!((got.unsigned_area() - slow.unsigned_area()).abs() < 1e-3);
    }

    #[test]
    fn a_line_of_many_sides_is_set_back_in_runs() {
        // A stream's bank, wavy at every size, along a lot's back.
        let mut ring = vec![(0.0, 0.0), (60.0, 0.0)];
        ring.extend((0..=600).map(|i| {
            let t = f64::from(i) * 0.1;
            (60.0 - t, 40.0 + 2.0 * (t * 0.7).sin() + 0.3 * (t * 5.0).sin() + 0.05 * (t * 31.0).cos())
        }));
        ring.push((0.0, 0.0));
        let lot = lot(&ring);
        let mut d = vec![5.0; ring.len() - 1];
        d.iter_mut().skip(300).take(150).for_each(|d| *d = 7.5);
        let sides = sides_of(lot.exterior(), &d, false);
        assert!(sides.len() > MANY);
        // The same strips, one by one.
        let mut single = Vec::new();
        for i in 0..sides.len() {
            let mut line = Vec::new();
            line_back(&sides, i..i + 1, &mut line, &mut single);
            let side = sides[i];
            line.reverse();
            single.push(ccw([vec![side.0, side.1], line, vec![side.0]].concat()));
        }
        let slow = lot.boolean_op_with_fill_rule(&MultiPolygon::new(single), OpType::Difference, FillRule::NonZero);
        let got = buildable(&lot, &vec![d.clone()]);
        assert!((got.unsigned_area() - slow.unsigned_area()).abs() < 1e-3, "{} {}", got.unsigned_area(), slow.unsigned_area());
        assert!(got.unsigned_area() > 1000.0);
    }

    #[test]
    fn a_hole_is_set_back_from_on_its_outside() {
        let hole = LineString::from(vec![(10.0, 10.0), (20.0, 10.0), (20.0, 20.0), (10.0, 20.0), (10.0, 10.0)]);
        let outer = lot(&[(0.0, 0.0), (40.0, 0.0), (40.0, 40.0), (0.0, 40.0), (0.0, 0.0)]).exterior().clone();
        let got = buildable(&Polygon::new(outer, vec![hole]), &vec![vec![0.0; 4], vec![2.0; 4]]).unsigned_area();
        // The hole grown by 2 m, its corners rounded.
        let want = 1600.0 - (100.0 + 4.0 * 20.0 + std::f64::consts::PI * 4.0);
        // Chords leave a little more ground than the arcs they stand for.
        assert!(got >= want - 1e-6 && got - want < 4.0 * std::f64::consts::PI * ARC_SAGITTA, "{got} {want}");
    }

    #[test]
    fn a_lot_narrower_than_its_yards_has_nothing_left() {
        let l = lot(&[(0.0, 0.0), (5.0, 0.0), (5.0, 40.0), (0.0, 40.0), (0.0, 0.0)]);
        assert!(buildable(&l, &vec![vec![9.0, 2.5, 7.5, 2.6]]).unsigned_area() < 1e-6);
        assert!((buildable(&l, &vec![vec![0.0; 4]]).unsigned_area() - 200.0).abs() < 1e-9);
    }
}
