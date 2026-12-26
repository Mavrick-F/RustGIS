//! What lies across each side of a parcel: a neighbour, a street, or neither. Parcels are read
//! from the layer as they are, with streets as the ground between them.

use super::frame::{Frame, long};
use super::grid::{Grid, Shape};
use geo::{Coord, LineString, Polygon};
use rustgis_data::Geometry;
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};

/// How far apart two parcels' shared side may be drawn and still be one, in metres (a foot).
pub const TOUCHING: f64 = 0.3048;
/// The narrowest open ground taken for a street, in metres: 30 feet, as many codes have it, to the
/// nearest foot.
pub const STREET: f64 = 29.5 * 0.3048;
/// How far across open ground is looked for the other side of a street, in metres.
const ACROSS: f64 = 120.0;
/// How far is looked before going on past it, in metres: most streets are narrower.
const STRIDE: f64 = 24.0;
/// How far from a lot the middle of a street along it may be, in metres (150 feet). A line farther
/// across open ground is another place's street.
const TO_LINE: f64 = 45.72;
/// Half widths this near each other, in metres, are one along a side, taken at its middle (1 foot).
const DRIFT: f64 = 0.3048;
/// Half widths this near each other, in metres, are joined where a side's vary by more.
const SAME_WIDTH: f64 = 0.05;
/// How often along a side the width of a street that varies is measured, in metres.
const WIDTH_STEP: f64 = 1.5;
/// Ground across that widens by more than this from one place to the next, in metres of half width
/// (4 feet), is a corner or a street opening there, not a wider street, when it doesn't last.
const OPENS: f64 = 1.22;
/// The longest mouth of a street opposite, corners and all, that a side's street is taken to run on
/// past, in metres (120 feet).
const MOUTH: f64 = 36.6;
/// Pieces of a side shorter than this, in metres, are the drawing's, not the lot's.
const SCRAP: f64 = 0.9;

/// What a stretch of a lot's side faces.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Facing {
    /// Another parcel, by its place in the fabric.
    Lot(u32),
    /// A street; how far its middle is from the side, in metres, when the other side was found.
    Street(Option<f64>),
    /// Open ground too narrow for a street, such as an alley, or that no street runs through.
    Open,
}

/// A stretch of a lot's side with one thing across it, in the lot's own plane, in metres.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Piece {
    pub a: Coord<f64>,
    pub b: Coord<f64>,
    pub facing: Facing,
}

/// A side in the layer's coordinates, its parcel on its left.
#[derive(Clone, Copy)]
struct Segment {
    a: [f64; 2],
    b: [f64; 2],
    parcel: u32,
}

/// Every parcel's sides, found by where they are.
pub struct Fabric {
    segments: Vec<Segment>,
    grid: Grid,
    /// Street centre lines, as segments, when given: open ground is a street only where one runs.
    streets: Option<Box<Fabric>>,
    /// Of parcels on exactly the same ground, as a condominium's units are, the first: only its
    /// sides are kept. A tower's units would each be looked past by all the others.
    same: HashMap<u32, u32>,
}

/// A ring's segments with the parcel on their left: outer rings counterclockwise, holes clockwise.
fn ring_segments(ring: &[rustgis_data::Coord], hole: bool, parcel: u32, out: &mut Vec<Segment>) {
    let Some(first) = ring.first() else { return };
    let doubled: f64 = ring
        .windows(2)
        .map(|w| match w {
            [p, q] => (p.x - first.x) * (q.y - first.y) - (q.x - first.x) * (p.y - first.y),
            _ => 0.0,
        })
        .sum();
    let flip = (doubled < 0.0) != hole;
    for w in ring.windows(2) {
        let [p, q] = w else { continue };
        if p == q || !p.is_finite() || !q.is_finite() {
            continue;
        }
        let (p, q) = if flip { (q, p) } else { (p, q) };
        out.push(Segment { a: [p.x, p.y], b: [q.x, q.y], parcel });
    }
}

/// Settles the width of the street along each stretch of a ring. Where the ground opposite opens up
/// from the width beside it, for no longer than a street's mouth, the street runs on
/// between the widths at its ends. Then joins again the pieces of a side whose widths are the same.
fn even_out(mut ring: Vec<Piece>) -> Vec<Piece> {
    let half = |p: &Piece| if let Facing::Street(Some(h)) = p.facing { Some(h) } else { None };
    let long = |p: &Piece| long(Coord { x: p.b.x - p.a.x, y: p.b.y - p.a.y });
    let straight = |p: &Piece, q: &Piece| {
        let (u, v) = ((p.b.x - p.a.x, p.b.y - p.a.y), (q.b.x - q.a.x, q.b.y - q.a.y));
        // Turning less than 20 degrees.
        u.0 * v.0 + u.1 * v.1 > 0.94 * long(p) * long(q)
    };
    let n = ring.len();
    // The end of a curve along a street looks past the lots across: it is the street's too.
    for backward in [false, true] {
        for k in 0..n {
            let i = if backward { n - 1 - k } else { k };
            let beside = if backward { (i + 1) % n } else { (i + n - 1) % n };
            let ends = ring.get(i).zip(ring.get(beside)).is_some_and(|(p, q)| {
                matches!(p.facing, Facing::Open)
                    && long(p) < 6.0
                    && long(q) < 6.0
                    && half(q).is_some()
                    && if backward { straight(p, q) } else { straight(q, p) }
            });
            if let Some(p) = ring.get_mut(i).filter(|_| ends) {
                p.facing = Facing::Street(Some(f64::NAN));
            }
        }
    }
    // So is a short side cut across a corner between two streets.
    for i in 0..n {
        let street = |k: usize| ring.get(k % n).is_some_and(|q| half(q).is_some());
        let cut = n > 2 && street(i + n - 1) && street(i + 1);
        if let Some(p) = ring.get_mut(i).filter(|p| cut && matches!(p.facing, Facing::Open) && long(p) < 6.0) {
            p.facing = Facing::Street(None);
        }
    }
    // Begin where a street's run does.
    let begin = (0..n)
        .find(|&i| match (ring.get((i + n - 1) % n), ring.get(i)) {
            (Some(p), Some(q)) => half(p).is_none() || !straight(p, q),
            _ => false,
        })
        .unwrap_or(0);
    ring.rotate_left(begin);
    let mut at = 0;
    while at < n {
        let mut end = at + 1;
        while end < n && ring.get(end - 1).zip(ring.get(end)).is_some_and(|(p, q)| half(p).is_some() && half(q).is_some() && straight(p, q))
        {
            end += 1;
        }
        let run = ring.get_mut(at..end).unwrap_or_default();
        at = end;
        let mut i = 0;
        // The last place whose width holds.
        let mut before: Option<f64> = None;
        while let Some(h) = run.get(i).and_then(half) {
            if h.is_finite() && before.is_none_or(|b| h <= b + OPENS) {
                before = Some(h);
                i += 1;
                continue;
            }
            // How far the opening goes, and the width after it.
            let (mut j, mut length) = (i, 0.0);
            let mut after = None;
            while let Some(p) = run.get(j) {
                let w = half(p).unwrap_or(f64::NAN);
                if w.is_finite() && before.is_none_or(|b| w <= b + OPENS) {
                    after = Some(w);
                    break;
                }
                length += long(p);
                j += 1;
            }
            let ends = match (before, after) {
                (Some(b), Some(a)) => Some((b, a)),
                (Some(b), None) => Some((b, b)),
                (None, Some(a)) => Some((a, a)),
                (None, None) => None,
            };
            let mut gone = 0.0;
            let opening = run.get_mut(i..j).unwrap_or_default();
            for p in opening {
                let l = long(p);
                let t = (gone + l * 0.5) / length.max(1e-9);
                gone += l;
                let w = half(p).unwrap_or(f64::NAN);
                p.facing = Facing::Street(match ends {
                    Some((b, a)) if length <= MOUTH || w.is_nan() => Some(b + (a - b) * t),
                    _ => Some(w).filter(|w| w.is_finite()),
                });
            }
            before = after.or(before);
            i = j.max(i + 1);
        }
        // The run began at an opening: one much wider than what follows it is one too.
        let mut length = 0.0;
        for k in 0..run.len().saturating_sub(1) {
            length += run.get(k).map_or(0.0, long);
            if let Some((w, next)) = run.get(k).and_then(half).zip(run.get(k + 1).and_then(half))
                && w > next + OPENS
            {
                if length <= MOUTH {
                    run.iter_mut().take(k + 1).for_each(|p| p.facing = Facing::Street(Some(next)));
                }
                break;
            }
        }
        // A street whose sides are all but parallel has one middle, halfway on the whole.
        let (mut low, mut high, mut sum, mut length) = (f64::INFINITY, f64::NEG_INFINITY, 0.0, 0.0);
        for (h, l) in run.iter().filter_map(|p| Some((half(p)?, long(p)))) {
            (low, high, sum, length) = (low.min(h), high.max(h), sum + h * l, length + l);
        }
        if high - low <= DRIFT && length > 0.0 {
            run.iter_mut().filter(|p| half(p).is_some()).for_each(|p| p.facing = Facing::Street(Some(sum / length)));
        }
    }
    let mut out: Vec<Piece> = Vec::with_capacity(n);
    // The widths of the pieces joined so far, their sum by length.
    let mut joined: Option<(f64, f64, f64, f64)> = None;
    for p in ring {
        let l = long(&p);
        if let (Some(last), Some(h), Some((low, high, sum, length))) = (out.last_mut(), half(&p), joined) {
            let (low, high) = (low.min(h), high.max(h));
            let u = (last.b.x - last.a.x, last.b.y - last.a.y);
            let turn = (u.0 * (p.b.y - p.a.y) - u.1 * (p.b.x - p.a.x)).abs() / (long(last) * l).max(1e-12);
            if last.b == p.a && turn < 1e-6 && high - low <= SAME_WIDTH {
                let (sum, length) = (sum + h * l, length + l);
                last.b = p.b;
                last.facing = Facing::Street(Some(sum / length));
                joined = Some((low, high, sum, length));
                continue;
            }
        }
        joined = half(&p).map(|h| (h, h, h * l, l));
        out.push(p);
    }
    out
}

impl Fabric {
    /// The sides of `parcels`, whose coordinates `frame` turns into metres. `None` items (a row
    /// with no geometry) keep their number.
    pub fn new<'a>(parcels: impl Iterator<Item = Option<&'a Geometry>>, frame: &Frame) -> Fabric {
        let mut segments = Vec::new();
        let (mut firsts, mut same): (HashMap<u64, (u32, &Geometry)>, _) = (HashMap::new(), HashMap::new());
        for (i, g) in parcels.enumerate() {
            if let Some(g @ Geometry::Polygon(polys)) = g {
                let mut hash = DefaultHasher::new();
                g.for_each_coord(|c| (c.x.to_bits(), c.y.to_bits()).hash(&mut hash));
                let first = *firsts.entry(hash.finish()).or_insert((i as u32, g));
                if first.0 != i as u32 && first.1 == g {
                    same.insert(i as u32, first.0);
                    same.insert(first.0, first.0);
                    continue;
                }
                for rings in polys {
                    for (r, ring) in rings.iter().enumerate() {
                        ring_segments(ring, r > 0, i as u32, &mut segments);
                    }
                }
            }
        }
        Fabric { same, ..Self::of(segments, frame) }
    }

    /// The first of the parcels on exactly the ground of `parcel`, where there are others.
    pub fn stack(&self, parcel: u32) -> Option<u32> {
        self.same.get(&parcel).copied()
    }

    /// Adds street centre lines, in the parcels' coordinates.
    pub fn with_streets<'a>(mut self, lines: impl Iterator<Item = &'a Geometry>, frame: &Frame) -> Fabric {
        let mut segments = Vec::new();
        for g in lines {
            if let Geometry::Line(parts) = g {
                for w in parts.iter().flat_map(|p| p.windows(2)) {
                    if let [p, q] = w
                        && p != q
                        && p.is_finite()
                        && q.is_finite()
                    {
                        segments.push(Segment { a: [p.x, p.y], b: [q.x, q.y], parcel: 0 });
                    }
                }
            }
        }
        self.streets = Some(Box::new(Self::of(segments, frame)));
        self
    }

    fn of(segments: Vec<Segment>, frame: &Frame) -> Fabric {
        // Cells of about 15 metres.
        let cell = frame.scale().map(|s| 15.0 / s);
        let grid =
            Grid::new(segments.len(), Shape::Segment, cell, |i| segments.get(i).map_or(([f64::NAN; 2], [f64::NAN; 2]), |s| (s.a, s.b)));
        Fabric { segments, grid, streets: None, same: HashMap::new() }
    }

    /// The nearest crossing, in metres from `from` along the unit vector `along` (both in the
    /// frame's plane), of a segment.
    fn hit(&self, from: Coord<f64>, along: Coord<f64>, reach: f64, frame: &Frame) -> Option<f64> {
        let at = |t: f64| frame.back(Coord { x: from.x + along.x * t, y: from.y + along.y * t });
        let pad = frame.scale().map(|s| 1e-3 / s);
        // Most sides near are wholly to one side of the line, which their own coordinates tell.
        let (o, e) = (at(0.0), at(reach));
        let d = [e[0] - o[0], e[1] - o[1]];
        let rounding = 1e-9 * (d[0].abs() + d[1].abs()).powi(2);
        let off = |c: [f64; 2]| d[0] * (c[1] - o[1]) - d[1] * (c[0] - o[0]);
        let mut nearest: Option<f64> = None;
        let mut seen = 0.0;
        while seen < reach && nearest.is_none_or(|n| n > seen) {
            let end = (seen + STRIDE).min(reach);
            self.grid.visit(at(seen), at(end), pad, Shape::Segment, |i| {
                let Some(s) = self.segments.get(i as usize) else { return };
                let (l, m) = (off(s.a), off(s.b));
                if l.min(m) > rounding || l.max(m) < -rounding {
                    return;
                }
                let (p, q) = (frame.to(s.a), frame.to(s.b));
                let (r, w) = (Coord { x: q.x - p.x, y: q.y - p.y }, Coord { x: p.x - from.x, y: p.y - from.y });
                let across = along.x * r.y - along.y * r.x;
                if across.abs() < 1e-12 {
                    return;
                }
                let (t, u) = ((w.x * r.y - w.y * r.x) / across, (w.x * along.y - w.y * along.x) / across);
                if (0.0..=reach).contains(&t) && (0.0..=1.0).contains(&u) && nearest.is_none_or(|n| t < n) {
                    nearest = Some(t);
                }
            });
            seen = end;
        }
        nearest
    }

    /// What [`hit`](Fabric::hit) finds up to [`ACROSS`] from each of `places`, evenly spaced along a
    /// line and all looking along `outward`, square to it: the sides near are gone over once for all.
    /// A side that lies where the places do is a parcel's over this one (a condominium's units have
    /// the same ground), and hides nothing.
    fn hits(&self, places: &[Coord<f64>], outward: Coord<f64>, parcel: u32, frame: &Frame) -> Vec<Option<f64>> {
        let mut nearest: Vec<Option<f64>> = vec![None; places.len()];
        let (Some(&first), Some(&last)) = (places.first(), places.last()) else { return nearest };
        let along = Coord { x: -outward.y, y: outward.x };
        let on = |c: Coord<f64>| (c.x - first.x) * along.x + (c.y - first.y) * along.y;
        let (low, high) = (on(last).min(0.0), on(last).max(0.0));
        let (length, spacing) = (high - low, on(last) / (places.len().max(2) - 1) as f64);
        let middle = Coord { x: (first.x + last.x) * 0.5, y: (first.y + last.y) * 0.5 };
        let out = |c: Coord<f64>, t: f64| Coord { x: c.x + outward.x * t, y: c.y + outward.y * t };
        let mut seen = 0.0;
        while seen < ACROSS && nearest.iter().any(|n| n.is_none_or(|n| n > seen)) {
            let end = (seen + STRIDE).min(ACROSS);
            // The strip looked at, as the line down its longer way and half its shorter.
            let (from, to, half) = if length > end - seen {
                let m = (seen + end) * 0.5;
                (out(first, m), out(last, m), [outward.x, outward.y].map(|v| v.abs() * (end - seen) * 0.5))
            } else {
                (out(middle, seen), out(middle, end), [along.x, along.y].map(|v| v.abs() * length * 0.5))
            };
            let scale = frame.scale();
            let pad = [(half[0] + 1e-3) / scale[0], (half[1] + 1e-3) / scale[1]];
            self.grid.visit(frame.back(from), frame.back(to), pad, Shape::Segment, |i| {
                let Some(s) = self.segments.get(i as usize).filter(|s| s.parcel != parcel) else { return };
                let (p, q) = (frame.to(s.a), frame.to(s.b));
                let (tp, tq) = (on(p), on(q));
                let (l, h) = (tp.min(tq) - 1e-3, tp.max(tq) + 1e-3);
                // Beside the strip, behind the line, or past the strip, where the next one has it.
                let away = |c: Coord<f64>| (c.x - first.x) * outward.x + (c.y - first.y) * outward.y;
                let (op, oq) = (away(p), away(q));
                if (h < low) | (l > high) | (op.max(oq) <= TOUCHING * 0.5) | (op.min(oq) > end + 1e-3) {
                    return;
                }
                let r = Coord { x: q.x - p.x, y: q.y - p.y };
                let across = outward.x * r.y - outward.y * r.x;
                if across.abs() < 1e-12 {
                    return;
                }
                // The places it is across from.
                let (a, b) = if spacing.abs() > 1e-9 { (l / spacing, h / spacing) } else { (0.0, places.len() as f64) };
                let (a, b) = (a.min(b).ceil().max(0.0) as usize, a.max(b).floor().max(0.0) as usize);
                for (place, nearest) in places.iter().zip(nearest.iter_mut()).take(b.saturating_add(1)).skip(a) {
                    let w = Coord { x: p.x - place.x, y: p.y - place.y };
                    let (t, u) = ((w.x * r.y - w.y * r.x) / across, (w.x * outward.y - w.y * outward.x) / across);
                    if t > TOUCHING && t <= ACROSS && (0.0..=1.0).contains(&u) && nearest.is_none_or(|n| t < n) {
                        *nearest = Some(t);
                    }
                }
            });
            seen = end;
        }
        nearest
    }

    /// The sides of polygon `lot` of `parcel` (in `frame`'s plane, holes clockwise and outer rings
    /// counterclockwise), cut where what they face changes.
    pub fn sides(&self, parcel: u32, lot: &Polygon<f64>, frame: &Frame) -> Vec<Vec<Piece>> {
        let parcel = self.stack(parcel).unwrap_or(parcel);
        std::iter::once(lot.exterior()).chain(lot.interiors()).map(|r| self.ring_sides(parcel, r, frame)).collect()
    }

    fn ring_sides(&self, parcel: u32, ring: &LineString<f64>, frame: &Frame) -> Vec<Piece> {
        let mut out: Vec<Piece> = Vec::with_capacity(ring.0.len());
        for w in ring.0.windows(2) {
            let &[a, b] = w else { continue };
            let run = Coord { x: b.x - a.x, y: b.y - a.y };
            let length = long(run);
            if length < 1e-6 {
                continue;
            }
            let along = Coord { x: run.x / length, y: run.y / length };
            let (from, to) = (frame.back(a), frame.back(b));
            let pad = frame.scale().map(|s| TOUCHING / s);
            let low = [from[0].min(to[0]) - pad[0], from[1].min(to[1]) - pad[1]];
            let high = [from[0].max(to[0]) + pad[0], from[1].max(to[1]) + pad[1]];
            // The stretches (from, to, parcel) of the side another parcel lies along: its own side
            // runs the other way there. One that runs the same way is a parcel over this one, such
            // as a condominium's units, and hides nothing.
            let mut covers: Vec<(f64, f64, u32)> = Vec::new();
            // One found twice covers no more than once.
            self.grid.visit(from, to, pad, Shape::Segment, |i| {
                let Some(s) = self.segments.get(i as usize).filter(|s| s.parcel != parcel) else { return };
                let clear = |k: usize| s.a[k].max(s.b[k]) < low[k] || s.a[k].min(s.b[k]) > high[k];
                if clear(0) || clear(1) {
                    return;
                }
                let (p, q) = (frame.to(s.a), frame.to(s.b));
                let at = |c: Coord<f64>| {
                    let d = Coord { x: c.x - a.x, y: c.y - a.y };
                    (d.x * along.x + d.y * along.y, along.x * d.y - along.y * d.x)
                };
                let ((t0, o0), (t1, o1)) = (at(p), at(q));
                if t1 >= t0 {
                    return;
                }
                let (from, to) = (t1.max(0.0), t0.min(length));
                if to - from <= 0.0 {
                    return;
                }
                let off = |t: f64| o0 + (o1 - o0) * (t - t0) / (t1 - t0);
                if off(from).abs().max(off(to).abs()) <= TOUCHING {
                    covers.push((from, to, s.parcel));
                }
            });
            covers.sort_by(|x, y| x.0.total_cmp(&y.0).then(x.1.total_cmp(&y.1)).then(x.2.cmp(&y.2)));
            let mut at = 0.0;
            let mut cuts: Vec<(f64, f64, Option<u32>)> = Vec::new();
            for (from, to, who) in covers {
                if to <= at + 1e-9 {
                    continue;
                }
                // Gaps no longer than a scrap join the neighbour after them.
                let begins = if from - at > SCRAP.min(length * 0.5) {
                    cuts.push((at, from, None));
                    from
                } else {
                    at
                };
                cuts.push((begins, to, Some(who)));
                at = to;
            }
            if length - at > SCRAP.min(length * 0.5) {
                cuts.push((at, length, None));
            } else if let Some(last) = cuts.last_mut() {
                last.1 = length;
            }
            let point = |t: f64| {
                if t <= 0.0 {
                    a
                } else if t >= length {
                    b
                } else {
                    Coord { x: a.x + along.x * t, y: a.y + along.y * t }
                }
            };
            for (from, to, who) in cuts {
                match who {
                    Some(p) => out.push(Piece { a: point(from), b: point(to), facing: Facing::Lot(p) }),
                    None => self.facing(parcel, point(from), point(to), Coord { x: along.y, y: -along.x }, frame, &mut out),
                }
            }
        }
        even_out(out)
    }

    /// What lies across open ground from the side from `a` to `b`, cut where the width of a street
    /// changes. A place with no width found is `INFINITY` here and one that isn't on a street NaN,
    /// for [`even_out`] to settle from those beside it.
    fn facing(&self, parcel: u32, a: Coord<f64>, b: Coord<f64>, outward: Coord<f64>, frame: &Frame, out: &mut Vec<Piece>) {
        let length = long(Coord { x: b.x - a.x, y: b.y - a.y });
        let at = |t: f64| {
            if t <= 0.0 {
                a
            } else if t >= 1.0 {
                b
            } else {
                Coord { x: a.x + (b.x - a.x) * t, y: a.y + (b.y - a.y) * t }
            }
        };
        let look = |n: usize| -> Vec<f64> {
            let places: Vec<Coord<f64>> = (0..n).map(|k| at((k as f64 + 0.5) / n as f64)).collect();
            let gaps = self.hits(&places, outward, parcel, frame);
            let across = places.iter().zip(gaps).map(|(p, gap)| match self.across(*p, gap, outward, frame) {
                Facing::Street(half) => half.unwrap_or(f64::INFINITY),
                _ => f64::NAN,
            });
            across.collect()
        };
        let places = if length > 6.0 { 5 } else { 1 };
        let first = look(places);
        if first.iter().filter(|h| !h.is_nan()).count() * 2 <= places {
            out.push(Piece { a, b, facing: Facing::Open });
            return;
        }
        let (low, high) = first.iter().fold((f64::INFINITY, f64::NEG_INFINITY), |(l, h), v| (l.min(*v), h.max(*v)));
        if places == 1 || ((high - low <= DRIFT || low == high) && !first.iter().any(|h| h.is_nan())) {
            let half = Some(first.iter().sum::<f64>() / first.len().max(1) as f64);
            out.push(Piece { a, b, facing: Facing::Street(half) });
            return;
        }
        let n = (length / WIDTH_STEP).ceil().clamp(5.0, 600.0);
        for (k, half) in look(n as usize).into_iter().enumerate() {
            let k = k as f64;
            out.push(Piece { a: at(k / n), b: at((k + 1.0) / n), facing: Facing::Street(Some(half)) });
        }
    }

    /// What lies across open ground from `from`, looking along `outward`, where the next parcel is
    /// `gap` away. The middle of a street is
    /// halfway to the other side of it, as codes measure from the middle of the right-of-way; where
    /// no parcel is across, it is the line drawn along it.
    fn across(&self, from: Coord<f64>, gap: Option<f64>, outward: Coord<f64>, frame: &Frame) -> Facing {
        if gap.is_some_and(|g| g < STREET) {
            return Facing::Open;
        }
        match &self.streets {
            Some(s) => match s.hit(from, outward, gap.unwrap_or(ACROSS).min(TO_LINE), frame) {
                Some(line) => Facing::Street(Some(gap.map_or(line, |g| g * 0.5))),
                None => Facing::Open,
            },
            None => Facing::Street(gap.map(|g| g * 0.5)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A ring along a straight street, from half widths over pieces of `step` metres, and back.
    fn along(step: f64, halves: &[f64]) -> Vec<Option<f64>> {
        let at = |i: usize| Coord { x: i as f64 * step, y: 0.0 };
        let mut ring: Vec<Piece> =
            halves.iter().enumerate().map(|(i, &h)| Piece { a: at(i), b: at(i + 1), facing: Facing::Street(Some(h)) }).collect();
        let (end, top) = (at(halves.len()), Coord { x: 0.0, y: 30.0 });
        ring.push(Piece { a: end, b: top, facing: Facing::Lot(1) });
        ring.push(Piece { a: top, b: at(0), facing: Facing::Lot(2) });
        let out = even_out(ring);
        out.iter().filter_map(|p| if let Facing::Street(h) = p.facing { Some(h) } else { None }).collect()
    }

    #[test]
    fn a_street_runs_on_past_the_mouth_of_one_opposite() {
        assert_eq!(along(5.0, &[8.0, 8.0, f64::INFINITY, 30.0, f64::NAN, 8.0]), [Some(8.0)]);
        // At either end of the side too, and where nothing across is ever found it is not known.
        assert_eq!(along(5.0, &[25.0, 8.0, 8.0, 40.0]), [Some(8.0)]);
        assert!(along(5.0, &[f64::INFINITY, f64::INFINITY]).iter().all(Option::is_none));
    }

    #[test]
    fn a_street_that_stays_wider_is_and_one_that_drifts_has_its_middle_width() {
        let wider = along(10.0, &[8.0, 8.0, 8.0, 12.0, 12.0, 12.0, 12.0, 12.0]);
        assert_eq!(wider, [Some(8.0), Some(12.0)]);
        let drifts = along(10.0, &[8.0, 8.1, 8.2]);
        assert!(matches!(drifts[..], [Some(h)] if (h - 8.1).abs() < 1e-9), "{drifts:?}");
    }

    /// Condominium units have the ground they stand on in common: each fronts the street as one
    /// parcel would, however its sides are rounded.
    #[test]
    fn parcels_on_the_same_ground_do_not_hide_the_street() {
        let ring = |x: f64, y: f64, w: f64, d: f64| {
            let (u, v) = (0.8, 0.6);
            let at = |a: f64, b: f64| rustgis_data::Coord::new(x + a * u - b * v, y + a * v + b * u);
            vec![vec![at(0.0, 0.0), at(w, 0.0), at(w, d), at(0.0, d), at(0.0, 0.0)]]
        };
        for x in [0.1, 1.7, 333.33, 7_123_456.789] {
            let lot = Geometry::Polygon(vec![ring(x, 0.7, 31.3, 40.1)]);
            // Across a street 15 metres wide.
            let across = Geometry::Polygon(vec![ring(x + 55.1 * 0.6, 0.7 - 55.1 * 0.8, 31.3, 40.1)]);
            let frame = Frame::plane(x, 0.7, 1.0);
            let fabric = Fabric::new([&lot, &lot, &lot, &across].into_iter().map(Some), &frame);
            let line = LineString::new(ring(x, 0.7, 31.3, 40.1)[0].iter().map(|c| frame.to([c.x, c.y])).collect());
            for unit in 0..3 {
                let sides = fabric.sides(unit, &Polygon::new(line.clone(), Vec::new()), &frame);
                let front = sides[0].iter().find_map(|p| if let Facing::Street(Some(h)) = p.facing { Some(h) } else { None });
                assert!(front.is_some_and(|h| (h - 7.5).abs() < 1e-3), "{x} {front:?}");
            }
        }
    }
}
