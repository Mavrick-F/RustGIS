//! A stroke run along its line's own length ([`rustgis_map::LineFit`]): a dash pattern moved or
//! made to come out even at the line's ends, and ends left undrawn; and a polygon's edge drawn as
//! one of its stacked fills ([`FillPattern::Outline`], [`FillPattern::Grown`],
//! [`FillPattern::Center`]).

use rustgis_geom::Coord;
use rustgis_map::fills::FillPattern;
use rustgis_map::{DashEnds, LineFit, LineMark, LineMarkers, LineStroke, Rgba, Symbol};
use tiny_skia::{BlendMode, FillRule, LineCap, LineJoin, Paint, Path, PathBuilder, Pixmap, PixmapPaint, Stroke, StrokeDash, Transform};

use crate::line_markers::{Pass, Run};
use crate::{Canvas, Ctx, DashStarts, paint};

/// Where a pattern of `steps` (dash, gap, …; even) starts and how much it is stretched to meet the
/// two ends of a line `len` long as `ends` asks of each: how far into the stretched pattern, and
/// the factor.
pub(crate) fn pattern_fit(ends: [DashEnds; 2], steps: &[f32], offset: f64, len: f64, closed: bool) -> (f64, f64) {
    let period: f64 = steps.iter().map(|v| f64::from(*v)).sum();
    let first = f64::from(steps.first().copied().unwrap_or(0.0));
    let last = f64::from(steps.last().copied().unwrap_or(0.0));
    // Where in the pattern the line starts and where it ends. Where a ring closes, its two ends are
    // one.
    let place = |end: DashEnds, starts: bool| match end {
        DashEnds::Free => None,
        DashEnds::HalfDash => Some(first / 2.0),
        DashEnds::HalfGap => Some(period - last / 2.0),
        DashEnds::FullDash => Some(if starts || closed { 0.0 } else { first }),
        DashEnds::FullGap => Some(if starts && !closed { period - last } else { period }),
    };
    let (Some(start), Some(end)) = (place(ends[0], true), place(ends[1], false)) else { return (offset, 1.0) };
    if !(period > 0.0 && len > 0.0) {
        return (0.0, 1.0);
    }
    // What the ends take besides whole rounds. A line too short for a round is one dash where both
    // its ends are ink.
    let extra = (end - start).rem_euclid(period);
    let ink = |e: DashEnds| matches!(e, DashEnds::FullDash | DashEnds::HalfDash);
    let fewest = if extra > 0.0 && ends.into_iter().all(ink) { 0.0 } else { 1.0 };
    let rounds = ((len - extra) / period).round().max(fewest);
    let k = len / (rounds * period + extra);
    (start * k, k)
}

/// `runs` (lines in device pixels, whole) as the pieces near a picture of `size` (grown `reach`
/// pixels on every side) that a stroke of `fit` draws, each with its dash: what is trimmed off the
/// ends left out, and the pattern (`steps`, in pixels) where it falls along the whole line. `None`
/// for a pattern too fine to draw, or with too many dashes ([`crate::MAX_DASHES`]).
fn pieces(
    runs: &[Run],
    fit: &LineFit,
    steps: Option<&[f32]>,
    ppp: f32,
    size: (f64, f64),
    reach: f64,
) -> Option<Vec<(Path, Option<StrokeDash>)>> {
    let mut out = Vec::new();
    let mut dashes = 0.0;
    for run in runs {
        let pts = run.points();
        let closed = pts.len() > 3 && pts.first() == pts.last();
        let [cut0, cut1] = fit.trim.map(|t| f64::from(t * ppp));
        let (from, to) = (cut0, run.length() - cut1);
        if to - from <= 1e-6 {
            continue;
        }
        let whole = closed && cut0 == 0.0 && cut1 == 0.0;
        let laid = steps.map(|steps| {
            let (start, k) = pattern_fit([fit.ends; 2], steps, f64::from(fit.dash_offset * ppp), to - from, whole);
            (start, steps.iter().map(|v| (f64::from(*v) * k) as f32).collect::<Vec<f32>>())
        });
        let mut push = |piece: &[(f64, f64)], at: f64, len: f64, close: bool| -> bool {
            let mut pb = PathBuilder::new();
            for (i, (x, y)) in piece.iter().enumerate() {
                if i == 0 { pb.move_to(*x as f32, *y as f32) } else { pb.line_to(*x as f32, *y as f32) }
            }
            if close {
                pb.close();
            }
            let Some(path) = pb.finish() else { return true };
            let dash = match &laid {
                Some((start, steps)) => {
                    let period: f32 = steps.iter().sum();
                    dashes += len / f64::from(period) * (steps.len() / 2) as f64;
                    if !(period >= 1.0 && dashes <= f64::from(crate::MAX_DASHES)) {
                        return false;
                    }
                    let offset = (start + at - from).rem_euclid(f64::from(period));
                    StrokeDash::new(steps.clone(), offset as f32)
                }
                None => None,
            };
            out.push((path, dash));
            true
        };
        // The run cut to `from..to`, its segments near the picture gathered into pieces.
        let near = |a: (f64, f64), b: (f64, f64)| {
            a.0.max(b.0) >= -reach && a.0.min(b.0) <= size.0 + reach && a.1.max(b.1) >= -reach && a.1.min(b.1) <= size.1 + reach
        };
        let mut piece: Vec<(f64, f64)> = Vec::new();
        let (mut start, mut end) = (from, from);
        let mut all = true;
        for (i, w) in pts.windows(2).enumerate() {
            let ([a, b], Some((d0, d1))) = (w, run.span(i)) else { continue };
            if d1 <= from || d0 >= to {
                continue;
            }
            let on = |d: f64| {
                let t = if d1 > d0 { ((d - d0) / (d1 - d0)).clamp(0.0, 1.0) } else { 0.0 };
                (a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t)
            };
            let (s, e) = (from.max(d0), to.min(d1));
            let (p, q) = (on(s), on(e));
            if near(p, q) {
                if piece.is_empty() {
                    piece.push(p);
                    start = s;
                }
                piece.push(q);
                end = e;
            } else {
                all = false;
                if !piece.is_empty() && !push(&std::mem::take(&mut piece), start, end - start, false) {
                    return None;
                }
            }
        }
        if !piece.is_empty() {
            let close = whole && all;
            if close {
                piece.pop();
            }
            if !push(&piece, start, end - start, close) {
                return None;
            }
        }
    }
    Some(out)
}

/// The dashes of `steps` (in pixels) on `runs` for a `fit` whose corners hold the pattern, those near
/// the picture as one path; `None` with too many ([`crate::MAX_DASHES`]). A dash that ends at a
/// corner and the one that starts there are one, so the corner is drawn whole.
fn cornered(runs: &[Run], fit: &LineFit, steps: &[f32], ppp: f32, size: (f64, f64), reach: f64) -> Option<Option<Path>> {
    let turn = f64::from(fit.corner.unwrap_or(180.0)).to_radians();
    let period: f64 = steps.iter().map(|v| f64::from(*v)).sum();
    let mut pb = PathBuilder::new();
    let mut dashes = 0.0;
    for run in runs {
        let pts = run.points();
        let closed = pts.len() > 3 && pts.first() == pts.last();
        let held = |a: &(f64, f64), b: &(f64, f64), c: &(f64, f64)| {
            let (u, v) = ((b.0 - a.0, b.1 - a.1), (c.0 - b.0, c.1 - b.1));
            (u.0 * v.1 - u.1 * v.0).atan2(u.0 * v.0 + u.1 * v.1).abs() > turn
        };
        // A ring starts at its first corner.
        let inner = |p: &[(f64, f64)]| p.windows(3).position(|w| matches!(w, [a, b, c] if held(a, b, c)));
        let turned = if closed { inner(pts) } else { None }.and_then(|i| {
            let ring = pts.get(..pts.len() - 1)?;
            Run::new(ring.iter().cycle().skip(i + 1).take(pts.len()).copied())
        });
        let run = turned.as_ref().unwrap_or(run);
        let pts = run.points();
        let [cut0, cut1] = if closed { [0.0; 2] } else { fit.trim.map(|t| f64::from(t * ppp)) };
        let (from, to) = (cut0, run.length() - cut1);
        if to - from <= 1e-6 {
            continue;
        }
        let end = |corner: bool| if corner { fit.corner_ends } else { fit.ends };
        // Its corners, between its two ends.
        let mut stops = vec![(from, end(turned.is_some()))];
        for (i, w) in pts.windows(3).enumerate() {
            if let ([a, b, c], Some((_, d))) = (w, run.span(i))
                && d > from
                && d < to
                && held(a, b, c)
            {
                stops.push((d, fit.corner_ends));
            }
        }
        stops.push((to, end(turned.is_some())));
        // Where there is ink, along the line.
        let mut on: Vec<(f64, f64)> = Vec::new();
        for w in stops.windows(2) {
            let [(a, starts), (b, ends)] = w else { continue };
            let len = b - a;
            let whole = closed && turned.is_none();
            let (start, k) = pattern_fit([*starts, *ends], steps, f64::from(fit.dash_offset * ppp), len, whole);
            let round = period * k;
            dashes += len / round * (steps.len() / 2) as f64;
            if !(round.is_finite() && dashes <= f64::from(crate::MAX_DASHES)) {
                return None;
            }
            let mut put = |s: f64, e: f64| {
                let (s, e) = (s.max(*a), e.min(*b));
                match on.last_mut() {
                    Some(last) if s - last.1 <= 1e-6 => last.1 = last.1.max(e),
                    _ if e - s > 1e-6 => on.push((s, e)),
                    _ => {}
                }
            };
            // One too fine to see is solid.
            if round < 1.0 {
                put(*a, *b);
                continue;
            }
            let mut at = a - start.rem_euclid(round);
            while at < *b {
                for d in steps.chunks_exact(2) {
                    let [ink, gap] = d else { continue };
                    let ink = f64::from(*ink) * k;
                    if ink > 0.0 {
                        put(at, at + ink);
                    }
                    at += ink + f64::from(*gap) * k;
                }
            }
        }
        // Each dash through the vertices it covers; a ring's last runs on into its first.
        let between = |s: f64, e: f64| -> Vec<(f64, f64)> {
            let place = |d: f64, i: usize| {
                let (([a, b], Some((d0, d1))), true) = ((pts.get(i..i + 2).unwrap_or_default(), run.span(i)), i + 1 < pts.len()) else {
                    return pts.last().copied();
                };
                let t = if d1 > d0 { ((d - d0) / (d1 - d0)).clamp(0.0, 1.0) } else { 0.0 };
                Some((a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t))
            };
            let first = run.segment(s);
            let mut out: Vec<(f64, f64)> = place(s, first).into_iter().collect();
            let mut i = first;
            while let Some((_, d1)) = run.span(i).filter(|(_, d1)| *d1 < e) {
                if d1 > s {
                    out.extend(pts.get(i + 1));
                }
                i += 1;
            }
            out.extend(place(e, i));
            out
        };
        let joined = closed && on.len() > 1 && on.first().is_some_and(|f| f.0 <= 1e-6) && on.last().is_some_and(|l| to - l.1 <= 1e-6);
        let head = if joined { on.first().copied() } else { None };
        let last = on.len().saturating_sub(1);
        for (i, (s, e)) in on.iter().enumerate().skip(usize::from(joined)) {
            let mut line = between(*s, *e);
            if let Some((s, e)) = head.filter(|_| i == last) {
                line.extend(between(s, e).into_iter().skip(1));
            }
            let side = |f: fn(&(f64, f64)) -> f64| {
                line.iter().map(f).fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), v| (lo.min(v), hi.max(v)))
            };
            let ((x0, x1), (y0, y1)) = (side(|p| p.0), side(|p| p.1));
            if x1 < -reach || x0 > size.0 + reach || y1 < -reach || y0 > size.1 + reach {
                continue;
            }
            for (n, (x, y)) in line.iter().enumerate() {
                if n == 0 { pb.move_to(*x as f32, *y as f32) } else { pb.line_to(*x as f32, *y as f32) }
            }
        }
    }
    Some(pb.finish())
}

/// Draws `runs` as the stroke `st` of colour `c`, `width` device pixels wide, run as its
/// [`LineStroke::fit`] says. Gives whether its dashes were drawn solid, too fine or too many.
pub(crate) fn fitted(pm: &mut Canvas, runs: &[Run], st: &LineStroke, fit: &LineFit, c: Rgba, width: f32, ppp: f32) -> bool {
    let steps: Option<Vec<f32>> = st.dash.map(|d| d.even_steps().iter().map(|v| v * ppp).collect());
    let reach = f64::from(width * fit.miter.unwrap_or(4.0).max(1.5) + (st.offset * ppp).abs() * 4.0) + 2.0;
    let size = (f64::from(pm.width()), f64::from(pm.height()));
    let held = steps.as_deref().filter(|_| fit.corner.is_some()).map(|steps| cornered(runs, fit, steps, ppp, size, reach));
    let (drawn, solid) = match held {
        Some(Some(path)) => (path.map(|p| (p, None)).into_iter().collect(), false),
        Some(None) => (pieces(runs, fit, None, ppp, size, reach).unwrap_or_default(), true),
        None => match pieces(runs, fit, steps.as_deref(), ppp, size, reach) {
            Some(p) => (p, false),
            None => (pieces(runs, fit, None, ppp, size, reach).unwrap_or_default(), true),
        },
    };
    let stroke = crate::line_stroke(st, width);
    for (path, dash) in drawn {
        let path = if st.offset == 0.0 { Some(path) } else { crate::offset_path(&path, st.offset * ppp) };
        if let Some(path) = path {
            pm.stroke_path(&path, &paint(c, 1.0), &Stroke { dash, ..stroke.clone() }, Transform::identity(), None);
        }
    }
    solid
}

/// Twice the area `ring` encloses, signed: positive anticlockwise with y up, as on the map.
fn signed_area(ring: &[Coord]) -> f64 {
    let Some(o) = ring.first() else { return 0.0 };
    ring.iter()
        .zip(ring.iter().cycle().skip(1))
        .map(|(a, b)| (a.x - o.x) * (b.y - o.y) - (b.x - o.x) * (a.y - o.y))
        .filter(|v| v.is_finite())
        .sum()
}

/// `path`'s surroundings on `pm`, `grow` pixels wider: where on it a picture of them goes and the
/// picture, clear; `None` when they miss it or it can't be had.
fn patch(pm: &Canvas, path: &Path, grow: f32) -> Option<(i32, i32, Pixmap)> {
    let (b, past) = (path.bounds(), pm.drawn_past());
    let x0 = (b.left() - grow).floor().max(-(past.left as f32));
    let y0 = (b.top() - grow).floor().max(-(past.top as f32));
    let x1 = (b.right() + grow).ceil().min(pm.width() as f32 + past.right as f32);
    let y1 = (b.bottom() + grow).ceil().min(pm.height() as f32 + past.bottom as f32);
    if !(x1 > x0 && y1 > y0) {
        return None;
    }
    let made = Pixmap::new((x1 - x0) as u32, (y1 - y0) as u32)?;
    Some((x0 as i32, y0 as i32, made))
}

/// A paint that puts opaque ink down, or takes ink away.
fn ink(blend_mode: BlendMode) -> Paint<'static> {
    Paint { blend_mode, anti_alias: crate::antialiased(), ..Paint::default() }
}

/// Fills what lies between `from` and `to` pixels in from `path`'s edge (negative: outside it) in
/// `c`; `to` infinite is all the inside past `from`.
fn band(pm: &mut Canvas, path: &Path, (from, to): (f32, f32), c: Rgba, join: rustgis_map::LineJoin) {
    let Some((x, y, mut own)) = patch(pm, path, (-from).max(0.0) * 4.0 + 1.0) else { return };
    let at = Transform::from_translate(-(x as f32), -(y as f32));
    let line_join = match join {
        rustgis_map::LineJoin::Miter => LineJoin::Miter,
        rustgis_map::LineJoin::Bevel => LineJoin::Bevel,
        rustgis_map::LineJoin::Round => LineJoin::Round,
    };
    // What lies within `w` of the edge, on both sides.
    let along = |w: f32| Stroke { width: 2.0 * w, line_join, ..Stroke::default() };
    let (over, off) = (ink(BlendMode::SourceOver), ink(BlendMode::DestinationOut));
    if to > 0.0 {
        // The inside as far as `to`, less that short of `from`.
        own.fill_path(path, &over, FillRule::EvenOdd, at, None);
        if to.is_finite() {
            let Some(mut near) = Pixmap::new(own.width(), own.height()) else { return };
            near.stroke_path(path, &over, &along(to), at, None);
            let keep = PixmapPaint { blend_mode: BlendMode::DestinationIn, ..PixmapPaint::default() };
            own.draw_pixmap(0, 0, near.as_ref(), &keep, Transform::identity(), None);
        }
        if from > 0.0 {
            own.stroke_path(path, &off, &along(from), at, None);
        }
    }
    if from < 0.0 {
        // The outside as far as `-from`, less that short of `-to`.
        let Some(mut out) = Pixmap::new(own.width(), own.height()) else { return };
        out.stroke_path(path, &over, &along(-from), at, None);
        if to < 0.0 {
            out.stroke_path(path, &off, &along(-to), at, None);
        }
        if to <= 0.0 {
            out.fill_path(path, &off, FillRule::EvenOdd, at, None);
        } else if -from > to {
            // (Within `to` of the edge it may cover both sides: no seam along the edge.)
            let Some(mut deep) = Pixmap::new(own.width(), own.height()) else { return };
            deep.fill_path(path, &over, FillRule::EvenOdd, at, None);
            deep.stroke_path(path, &off, &along(to), at, None);
            let less = PixmapPaint { blend_mode: BlendMode::DestinationOut, ..PixmapPaint::default() };
            out.draw_pixmap(0, 0, deep.as_ref(), &less, Transform::identity(), None);
        }
        own.draw_pixmap(0, 0, out.as_ref(), &PixmapPaint::default(), Transform::identity(), None);
    }
    // The shape in the colour asked for.
    if let Some(r) = tiny_skia::Rect::from_xywh(0.0, 0.0, own.width() as f32, own.height() as f32) {
        let tint = Paint { blend_mode: BlendMode::SourceIn, ..paint(c, 1.0) };
        own.fill_rect(r, &tint, Transform::identity(), None);
    }
    pm.draw_pixmap(x, y, own.as_ref(), &PixmapPaint::default(), Transform::identity(), None);
}

impl Ctx<'_> {
    /// Draws a polygon's edge as `stroke` ([`FillPattern::Outline`]), a positive offset into it.
    pub(crate) fn edge(&self, pm: &mut Canvas, polys: &[Vec<Vec<Coord>>], path: &Path, s: &Symbol, stroke: LineStroke) {
        let plain = stroke.markers.is_none() && stroke.arrow.is_none();
        if plain && stroke.dash.is_none() && stroke.offset != 0.0 {
            // A band beside the edge, at its true distance from it at every corner and inlet.
            let (c, w) = stroke.resolve(s);
            if c.a() > 0 && w > 0.0 {
                let (mid, half) = (stroke.offset * self.ppp, (w * self.ppp).max(crate::MIN_STROKE_PX) / 2.0);
                band(pm, path, (mid - half, mid + half), c, stroke.join);
            }
            return;
        }
        let own_length = stroke.fit.is_some_and(|f| f.needs_length(stroke.dash.is_some()));
        if plain && stroke.offset == 0.0 && !own_length {
            self.stacked_path(pm, Some(path), s, &[stroke], &DashStarts::default(), &[], Pass::Ink);
            return;
        }
        // Its rings: those the offset shifts right of (into the polygon) and left of.
        let (mut right, mut left) = (Vec::new(), Vec::new());
        for part in polys {
            for (i, ring) in part.iter().enumerate() {
                let mut ring = ring.clone();
                if ring.first() != ring.last() {
                    ring.extend(ring.first().copied());
                }
                // The inside is right of a clockwise outer ring, and of an anticlockwise hole.
                if (signed_area(&ring) < 0.0) == (i == 0) { right.push(ring) } else { left.push(ring) }
            }
        }
        for (rings, offset) in [(right, stroke.offset), (left, -stroke.offset)] {
            if rings.is_empty() {
                continue;
            }
            let mut pb = PathBuilder::new();
            for r in &rings {
                self.ring_path(&mut pb, r, true);
            }
            let own = pb.finish();
            self.stacked_path(pm, own.as_ref(), s, &[LineStroke { offset, ..stroke }], &DashStarts::default(), &rings, Pass::Ink);
        }
    }

    /// Fills a polygon grown by `distance` points on every side, or shrunk ([`FillPattern::Grown`]).
    pub(crate) fn grown(&self, pm: &mut Canvas, path: &Path, distance: f32, c: Rgba) {
        band(pm, path, (-distance * self.ppp, f32::INFINITY), c, rustgis_map::LineJoin::Round);
    }

    /// Draws a [`FillPattern::Center`]'s marker in each part of a polygon.
    pub(crate) fn centred(&self, pm: &mut Canvas, polys: &[Vec<Vec<Coord>>], pattern: &FillPattern, c: Rgba) {
        let FillPattern::Center { marker, size, outline, outline_width, offset, angle, clip } = *pattern else { return };
        let mark = LineMarkers { mark: LineMark::Marker(marker), size, angle, outline, ..LineMarkers::default() };
        let stroke = LineStroke { color: Some(c), width: Some(outline_width), markers: Some(mark), ..LineStroke::default() };
        let s = Symbol { fill: c, stroke: outline.unwrap_or(Rgba::TRANSPARENT), stroke_width: outline_width, size, marker };
        for part in polys {
            let Some((x, y)) = self.middle(part) else { continue };
            let (x, y) = (x as f32 + offset[0] * self.ppp, y as f32 + offset[1] * self.ppp);
            let reach = (size * 2.0 * crate::marker_reach(marker).max(0.6) + outline_width) * self.ppp + 2.0;
            if crate::off_the_map(pm, f64::from(x), f64::from(y), f64::from(reach)) {
                continue;
            }
            let draw = |pm: &mut Canvas, x: f32, y: f32| {
                crate::point_marks::draw(pm, x, y, &s, &[stroke], 0.0, None, self.ppp);
            };
            let within = clip.then(|| self.polygon_path(std::slice::from_ref(part))).flatten();
            let Some(path) = within else {
                draw(pm, x, y);
                continue;
            };
            let side = (2.0 * reach).ceil().clamp(1.0, 4096.0) as u32;
            let Some(mut own) = Canvas::new(side, side) else { continue };
            let (x0, y0) = ((x - reach).floor(), (y - reach).floor());
            draw(&mut own, x - x0, y - y0);
            let mut own = own.into_pixmap();
            if let Some(mut mask) = tiny_skia::Mask::new(own.width(), own.height()) {
                mask.fill_path(&path, FillRule::EvenOdd, crate::antialiased(), Transform::from_translate(-x0, -y0));
                own.apply_mask(&mask);
            }
            pm.draw_pixmap(x0 as i32, y0 as i32, own.as_ref(), &PixmapPaint::default(), Transform::identity(), None);
        }
    }

    /// A place inside the polygon `part` (its rings, the first the outer) in device pixels: its
    /// centroid where that is inside, else the middle of the widest stretch of it level with that.
    fn middle(&self, part: &[Vec<Coord>]) -> Option<(f64, f64)> {
        let Some(rings) = part.iter().map(|r| self.device_ring(r)).collect::<Option<Vec<_>>>() else {
            // On the globe, the middle of what shows of it.
            let b = self.polygon_path(&[part.to_vec()])?.bounds();
            return Some((f64::from(b.left() + b.right()) / 2.0, f64::from(b.top() + b.bottom()) / 2.0));
        };
        let c = self.device_centroid(part.first()?)?;
        let (cx, cy) = (f64::from(c.x), f64::from(c.y));
        let mut across: Vec<f64> = Vec::new();
        for ring in &rings {
            for (a, b) in ring.iter().zip(ring.iter().cycle().skip(1)) {
                if (a.1 > cy) != (b.1 > cy) {
                    across.push(a.0 + (cy - a.1) / (b.1 - a.1) * (b.0 - a.0));
                }
            }
        }
        across.sort_by(f64::total_cmp);
        let mut widest: Option<(f64, f64)> = None;
        for (a, b) in across.chunks_exact(2).filter_map(|w| Some((*w.first()?, *w.get(1)?))) {
            if (a..=b).contains(&cx) {
                return Some((cx, cy));
            }
            if widest.is_none_or(|(p, q)| b - a > q - p) {
                widest = Some((a, b));
            }
        }
        Some(widest.map_or((cx, cy), |(a, b)| ((a + b) / 2.0, cy)))
    }
}

/// Draws a hatch line's one round of dashes on its tile: along the tile's middle, `width` pixels
/// wide, the dash's points `k` pixels.
pub(crate) fn hatch_line(pm: &mut Canvas, st: &LineStroke, c: Rgba, width: f32, k: f32) {
    let (w, h) = (pm.width() as f32, pm.height() as f32);
    let mut pb = PathBuilder::new();
    // From a whole round before the tile to one past it, so what reaches over its edges repeats.
    pb.move_to(-w, h / 2.0);
    pb.line_to(2.0 * w, h / 2.0);
    let Some(path) = pb.finish() else { return };
    let dash = st.dash.and_then(|d| {
        let steps: Vec<f32> = d.even_steps().iter().map(|v| v * k).collect();
        let start = st.fit.map_or(0.0, |f| f.dash_offset * k).rem_euclid(steps.iter().sum::<f32>().max(1e-3));
        StrokeDash::new(steps, start)
    });
    let line_cap = if dash.is_some() { crate::line_stroke(st, width).line_cap } else { LineCap::Butt };
    pm.stroke_path(&path, &paint(c, 1.0), &Stroke { width, line_cap, dash, ..Stroke::default() }, Transform::identity(), None);
}
