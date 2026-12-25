//! The geometry of a vector marker's graphics (Esri's JSON geometry: rings and paths with
//! circular arcs, ellipses and Bézier curves) as paths of lines and cubics, in points, y up.

use std::f64::consts::{PI, TAU};
use std::fmt::Write;

use serde_json::Value;

use super::value::{get, list, num, number};

/// The most segments one marker's shapes are read from.
pub(super) const MAX_SEGMENTS: usize = 20_000;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Seg {
    Move([f64; 2]),
    Line([f64; 2]),
    Cubic([f64; 2], [f64; 2], [f64; 2]),
    Close,
}

/// A 2D affine transform, `[a, b, c, d, e, f]`: x' = a x + c y + e, y' = b x + d y + f.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Affine(pub [f64; 6]);

impl Affine {
    pub const ONE: Affine = Affine([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);

    pub fn shift(x: f64, y: f64) -> Affine {
        Affine([1.0, 0.0, 0.0, 1.0, x, y])
    }

    pub fn scale(x: f64, y: f64) -> Affine {
        Affine([x, 0.0, 0.0, y, 0.0, 0.0])
    }

    /// Turned `degrees` anticlockwise (y up).
    pub fn turn(degrees: f64) -> Affine {
        let (sin, cos) = degrees.to_radians().sin_cos();
        Affine([cos, sin, -sin, cos, 0.0, 0.0])
    }

    /// This, then `next`.
    pub fn then(self, next: Affine) -> Affine {
        let [a, b, c, d, e, f] = self.0;
        let [p, q, r, s, t, u] = next.0;
        Affine([a * p + b * r, a * q + b * s, c * p + d * r, c * q + d * s, e * p + f * r + t, e * q + f * s + u])
    }

    pub fn on(self, [x, y]: [f64; 2]) -> [f64; 2] {
        let [a, b, c, d, e, f] = self.0;
        [a * x + c * y + e, b * x + d * y + f]
    }

    /// How much longer it makes lengths, overall.
    pub fn size(self) -> f64 {
        let [a, b, c, d, ..] = self.0;
        (a * d - b * c).abs().sqrt()
    }

    /// How far it turns the x axis, in degrees anticlockwise.
    pub fn angle(self) -> f64 {
        self.0[1].atan2(self.0[0]).to_degrees()
    }
}

/// A box: left, bottom, right, top.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Bounds(pub [f64; 4]);

impl Bounds {
    pub fn around(points: impl IntoIterator<Item = [f64; 2]>) -> Option<Bounds> {
        points.into_iter().fold(None, |b: Option<Bounds>, [x, y]| {
            Some(match b {
                None => Bounds([x, y, x, y]),
                Some(Bounds([l, o, r, t])) => Bounds([l.min(x), o.min(y), r.max(x), t.max(y)]),
            })
        })
    }

    pub fn with(self, o: Bounds) -> Bounds {
        let (a, b) = (self.0, o.0);
        Bounds([a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])])
    }

    pub fn grown(self, by: f64) -> Bounds {
        let [l, b, r, t] = self.0;
        Bounds([l - by, b - by, r + by, t + by])
    }

    pub fn width(self) -> f64 {
        self.0[2] - self.0[0]
    }

    pub fn height(self) -> f64 {
        self.0[3] - self.0[1]
    }

    pub fn middle(self) -> [f64; 2] {
        [(self.0[0] + self.0[2]) / 2.0, (self.0[1] + self.0[3]) / 2.0]
    }

    /// Read from an object's `xmin`, `ymin`, `xmax` and `ymax`, if it has a size.
    pub fn read(v: &Value) -> Option<Bounds> {
        let b = Bounds([num(v, "xmin")?, num(v, "ymin")?, num(v, "xmax")?, num(v, "ymax")?]);
        (b.width() > 0.0 && b.height() > 0.0).then_some(b)
    }
}

pub(super) type Path = Vec<Seg>;

pub(super) fn moved(path: &[Seg], t: Affine) -> Path {
    path.iter()
        .map(|s| match *s {
            Seg::Move(p) => Seg::Move(t.on(p)),
            Seg::Line(p) => Seg::Line(t.on(p)),
            Seg::Cubic(a, b, p) => Seg::Cubic(t.on(a), t.on(b), t.on(p)),
            Seg::Close => Seg::Close,
        })
        .collect()
}

/// The box round a path (round its curves, not their control points).
pub(super) fn bounds(path: &[Seg]) -> Option<Bounds> {
    let mut at = [0.0; 2];
    let mut points = Vec::with_capacity(path.len());
    for s in path {
        match *s {
            Seg::Move(p) | Seg::Line(p) => {
                points.push(p);
                at = p;
            }
            Seg::Cubic(a, b, p) => {
                points.push(p);
                for axis in 0..2 {
                    let v = [at, a, b, p].map(|q| q.get(axis).copied().unwrap_or(0.0));
                    points.extend(turning(v).into_iter().flatten().map(|t| bezier([at, a, b, p], t)));
                }
                at = p;
            }
            Seg::Close => {}
        }
    }
    Bounds::around(points)
}

/// Where between 0 and 1 a cubic of these values stops rising or falling.
fn turning([p0, p1, p2, p3]: [f64; 4]) -> [Option<f64>; 2] {
    let (a, b, c) = (p3 - 3.0 * p2 + 3.0 * p1 - p0, 2.0 * (p2 - 2.0 * p1 + p0), p1 - p0);
    let within = |t: f64| (t > 0.0 && t < 1.0).then_some(t);
    if a.abs() < 1e-12 {
        return [(b.abs() > 1e-12).then(|| -c / b).and_then(within), None];
    }
    let d = b * b - 4.0 * a * c;
    if d < 0.0 {
        return [None, None];
    }
    [within((-b + d.sqrt()) / (2.0 * a)), within((-b - d.sqrt()) / (2.0 * a))]
}

fn bezier([p0, p1, p2, p3]: [[f64; 2]; 4], t: f64) -> [f64; 2] {
    let u = 1.0 - t;
    let mix = |a: f64, b: f64, c: f64, d: f64| u * u * u * a + 3.0 * u * u * t * b + 3.0 * u * t * t * c + t * t * t * d;
    [mix(p0[0], p1[0], p2[0], p3[0]), mix(p0[1], p1[1], p2[1], p3[1])]
}

/// The path's data as an SVG has it (y down).
pub(super) fn svg(path: &[Seg]) -> String {
    let mut s = String::with_capacity(path.len() * 16);
    let n = |v: f64| {
        let r = (v * 1e4).round() / 1e4;
        if r == 0.0 { 0.0 } else { r }
    };
    for seg in path {
        let _ = match *seg {
            Seg::Move([x, y]) => write!(s, "M{} {}", n(x), n(-y)),
            Seg::Line([x, y]) => write!(s, "L{} {}", n(x), n(-y)),
            Seg::Cubic(a, b, p) => {
                write!(s, "C{} {} {} {} {} {}", n(a[0]), n(-a[1]), n(b[0]), n(-b[1]), n(p[0]), n(-p[1]))
            }
            Seg::Close => write!(s, "Z"),
        };
    }
    s
}

/// The `[x, y]` of a coordinate.
fn point(v: &Value) -> Option<[f64; 2]> {
    let a = v.as_array()?;
    Some([number(a.first()?)?, number(a.get(1)?)?])
}

/// A graphic's geometry: closed rings or open paths; an envelope as its rectangle. `None` for one
/// that isn't lines or an area ([`points`] reads the rest).
pub(super) fn path(geometry: &Value) -> Option<Path> {
    let mut out = Vec::new();
    for (key, closed) in [("rings", true), ("curveRings", true), ("paths", false), ("curvePaths", false)] {
        for part in list(geometry, key) {
            let mut at: Option<[f64; 2]> = None;
            for v in part.as_array().map(Vec::as_slice).unwrap_or_default() {
                if out.len() >= MAX_SEGMENTS {
                    break;
                }
                let next = match (point(v), at) {
                    (Some(p), None) => {
                        out.push(Seg::Move(p));
                        Some(p)
                    }
                    (Some(p), Some(_)) => {
                        out.push(Seg::Line(p));
                        Some(p)
                    }
                    (None, Some(from)) => curve(v, from, &mut out),
                    (None, None) => None,
                };
                at = next.or(at);
            }
            if closed && at.is_some() {
                out.push(Seg::Close);
            }
        }
    }
    if out.is_empty()
        && let Some(Bounds([l, b, r, t])) = Bounds::read(geometry)
    {
        out = vec![Seg::Move([l, b]), Seg::Line([l, t]), Seg::Line([r, t]), Seg::Line([r, b]), Seg::Close];
    }
    (!out.is_empty()).then_some(out)
}

/// A point geometry's points: one, or a multipoint's.
pub(super) fn points(geometry: &Value) -> Vec<[f64; 2]> {
    if let (Some(x), Some(y)) = (num(geometry, "x"), num(geometry, "y")) {
        return vec![[x, y]];
    }
    list(geometry, "points").iter().take(1000).filter_map(point).collect()
}

/// A curve segment from `from`: `{"c": [end, through]}` a circular arc through a point,
/// `{"a": [end, center, minor, clockwise, rotation, axis, ratio]}` an arc of a circle or an
/// ellipse, `{"b": [end, control, control]}` a cubic Bézier curve. Gives its end.
fn curve(v: &Value, from: [f64; 2], out: &mut Path) -> Option<[f64; 2]> {
    if let Some(b) = get(v, "b").and_then(Value::as_array) {
        let (end, c1, c2) = (point(b.first()?)?, point(b.get(1)?)?, point(b.get(2)?)?);
        out.push(Seg::Cubic(c1, c2, end));
        return Some(end);
    }
    if let Some(c) = get(v, "c").and_then(Value::as_array) {
        let end = point(c.first()?)?;
        let Some((centre, clockwise)) = c.get(1).and_then(point).and_then(|mid| through(from, mid, end)) else {
            out.push(Seg::Line(end));
            return Some(end);
        };
        arc(from, end, centre, clockwise, None, out);
        return Some(end);
    }
    let a = get(v, "a")?.as_array()?;
    let end = point(a.first()?)?;
    let Some(centre) = a.get(1).and_then(point) else {
        out.push(Seg::Line(end));
        return Some(end);
    };
    let flag = |i: usize| a.get(i).and_then(|v| v.as_bool().or_else(|| Some(number(v)? != 0.0)));
    let ellipse = match (a.get(4).and_then(number), a.get(5).and_then(number), a.get(6).and_then(number)) {
        (Some(turn), Some(axis), Some(ratio)) if axis > 0.0 && ratio > 0.0 => Some((turn, axis, ratio)),
        _ => None,
    };
    let clockwise = match (flag(2), flag(3)) {
        (_, Some(cw)) => cw,
        // No direction given: the shorter way when it is the minor arc.
        (minor, None) => {
            let (u, w) = ([from[0] - centre[0], from[1] - centre[1]], [end[0] - centre[0], end[1] - centre[1]]);
            (u[0] * w[1] - u[1] * w[0] < 0.0) == minor.unwrap_or(true)
        }
    };
    arc(from, end, centre, clockwise, ellipse, out);
    Some(end)
}

/// The centre of the circle through three points, and whether going through them turns clockwise.
fn through(a: [f64; 2], b: [f64; 2], c: [f64; 2]) -> Option<([f64; 2], bool)> {
    let (p, q) = ([b[0] - a[0], b[1] - a[1]], [c[0] - a[0], c[1] - a[1]]);
    if p.iter().chain(&q).all(|v| v.abs() < 1e-12) {
        return None;
    }
    // A whole circle: its end is its start, the point given across it.
    if q[0].hypot(q[1]) < 1e-9 {
        return Some(([a[0] + p[0] / 2.0, a[1] + p[1] / 2.0], true));
    }
    let d = 2.0 * (p[0] * q[1] - p[1] * q[0]);
    if d.abs() < 1e-9 * (p[0].hypot(p[1]) * q[0].hypot(q[1])).max(1e-12) {
        return None;
    }
    let (pp, qq) = (p[0] * p[0] + p[1] * p[1], q[0] * q[0] + q[1] * q[1]);
    let centre = [a[0] + (q[1] * pp - p[1] * qq) / d, a[1] + (p[0] * qq - q[0] * pp) / d];
    Some((centre, d < 0.0))
}

/// An arc round `centre` as cubics of at most an eighth of a turn; of the ellipse `(rotation of
/// its major axis in radians, semi-major axis, minor over major)` where given.
fn arc(from: [f64; 2], end: [f64; 2], centre: [f64; 2], clockwise: bool, ellipse: Option<(f64, f64, f64)>, out: &mut Path) {
    let r = (from[0] - centre[0]).hypot(from[1] - centre[1]);
    let (turn, axis, ratio) = ellipse.unwrap_or((0.0, r, 1.0));
    let (sin, cos) = turn.sin_cos();
    // To the unit circle and back.
    let on = |p: [f64; 2]| {
        let (x, y) = (p[0] - centre[0], p[1] - centre[1]);
        ((y * cos - x * sin) / (axis * ratio)).atan2((x * cos + y * sin) / axis)
    };
    let back = |x: f64, y: f64| {
        let (x, y) = (x * axis, y * axis * ratio);
        [centre[0] + x * cos - y * sin, centre[1] + x * sin + y * cos]
    };
    if !(axis > 0.0 && axis.is_finite()) {
        out.push(Seg::Line(end));
        return;
    }
    let (a0, a1) = (on(from), on(end));
    let same = (from[0] - end[0]).hypot(from[1] - end[1]) < 1e-9 * axis.max(1.0);
    let mut sweep = if same { TAU } else { (a1 - a0).rem_euclid(TAU) };
    if clockwise {
        sweep = if same { -TAU } else { sweep - TAU };
    }
    let n = (sweep.abs() / (PI / 4.0) - 1e-9).ceil().clamp(1.0, 8.0);
    let step = sweep / n;
    let k = 4.0 / 3.0 * (step / 4.0).tan();
    for i in 0..n as usize {
        let (s, e) = (a0 + step * i as f64, a0 + step * (i + 1) as f64);
        let last = i + 1 == n as usize;
        out.push(Seg::Cubic(
            back(s.cos() - k * s.sin(), s.sin() + k * s.cos()),
            back(e.cos() + k * e.sin(), e.sin() - k * e.cos()),
            if last { end } else { back(e.cos(), e.sin()) },
        ));
    }
}

/// The middle and diameter of a path that is one whole circle; within a thousandth of its size.
pub(super) fn circle(path: &[Seg]) -> Option<([f64; 2], f64)> {
    let b = bounds(path)?;
    let (d, c) = (b.width(), b.middle());
    if !(d > 0.0 && (b.height() - d).abs() < 2e-3 * d) || moves(path) != 1 {
        return None;
    }
    let mut at = [0.0; 2];
    let mut last = false;
    let on = |p: [f64; 2]| ((p[0] - c[0]).hypot(p[1] - c[1]) - d / 2.0).abs() < 2e-3 * d;
    for s in path {
        match *s {
            Seg::Move(p) => at = p,
            Seg::Cubic(a, b, p) => {
                if ![0.25, 0.5, 0.75, 1.0].iter().all(|t| on(bezier([at, a, b, p], *t))) {
                    return None;
                }
                at = p;
                last = true;
            }
            // Closing a ring already closed.
            Seg::Line(p) if (p[0] - at[0]).hypot(p[1] - at[1]) < 1e-3 * d => {}
            // A circle some files write as many short sides.
            Seg::Line(p) if path.len() >= 24 && on(p) && (p[0] - at[0]).hypot(p[1] - at[1]) < 0.3 * d => {
                at = p;
                last = true;
            }
            Seg::Line(_) => return None,
            Seg::Close => {}
        }
    }
    last.then_some((c, d))
}

/// The middle and side of a path that is one upright square.
pub(super) fn square(path: &[Seg]) -> Option<([f64; 2], f64)> {
    let b = bounds(path)?;
    let side = b.width();
    if !(side > 0.0 && (b.height() - side).abs() < 1e-3 * side) || moves(path) != 1 {
        return None;
    }
    let near = |v: f64, w: f64| (v - w).abs() < 1e-3 * side;
    let mut corners: Vec<[f64; 2]> = Vec::new();
    for s in path {
        match *s {
            Seg::Move(p) | Seg::Line(p) => {
                let on = (near(p[0], b.0[0]) || near(p[0], b.0[2])) && (near(p[1], b.0[1]) || near(p[1], b.0[3]));
                if !on {
                    return None;
                }
                if corners.last().is_none_or(|q| !(near(q[0], p[0]) && near(q[1], p[1]))) {
                    corners.push(p);
                }
            }
            Seg::Cubic(..) => return None,
            Seg::Close => {}
        }
    }
    let closed = corners.len() == 5 && corners.first().zip(corners.last()).is_some_and(|(a, z)| near(a[0], z[0]) && near(a[1], z[1]));
    let square = corners.windows(2).all(|w| matches!(w, [p, q] if near(p[0], q[0]) != near(p[1], q[1])));
    (square && (closed || corners.len() == 4)).then_some((b.middle(), side))
}

fn moves(path: &[Seg]) -> usize {
    path.iter().filter(|s| matches!(s, Seg::Move(_))).count()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn an_arc_ring_is_a_circle() {
        for ring in [
            json!([[0, 2], {"a": [[0, 2], [0, 0], 0, 1]}]),
            json!([[0, 2], {"a": [[0, -2], [0, 0], 0, 1]}, {"a": [[0, 2], [0, 0], 0, 1]}]),
            json!([[0, 2], {"c": [[0, -2], [2, 0]]}, {"c": [[0, 2], [-2, 0]]}]),
        ] {
            let p = path(&json!({"curveRings": [ring]})).unwrap();
            let (c, d) = circle(&p).unwrap();
            assert!(c[0].abs() < 1e-3 && c[1].abs() < 1e-3 && (d - 4.0).abs() < 1e-2, "{c:?} {d}");
            assert_eq!(square(&p), None);
        }
        // Half of one isn't.
        let half = path(&json!({"curveRings": [[[0, 2], {"a": [[0, -2], [0, 0], 0, 1]}]]})).unwrap();
        assert_eq!(circle(&half), None);
        let b = bounds(&half).unwrap();
        assert!((b.0[2] - 2.0).abs() < 1e-3 && b.0[0].abs() < 1e-9, "clockwise from the top is by the right: {b:?}");
    }

    #[test]
    fn an_ellipse_keeps_its_axes() {
        let p = path(&json!({"curveRings": [[[4, 0], {"a": [[4, 0], [0, 0], 0, 1, 0.0, 4, 0.5]}]]})).unwrap();
        let b = bounds(&p).unwrap();
        assert!((b.width() - 8.0).abs() < 0.01 && (b.height() - 4.0).abs() < 0.01, "{b:?}");
        assert_eq!(circle(&p), None);
    }

    #[test]
    fn a_square_is_told_from_other_rings() {
        let ring = |r: Value| path(&json!({"rings": [r]})).unwrap();
        assert_eq!(square(&ring(json!([[-1, -1], [-1, 1], [1, 1], [1, -1], [-1, -1]]))), Some(([0.0, 0.0], 2.0)));
        assert_eq!(square(&ring(json!([[0, -1], [-1, 0], [0, 1], [1, 0], [0, -1]]))), None);
        assert_eq!(square(&ring(json!([[-1, -1], [1, 1], [1, -1], [-1, -1]]))), None);
        assert_eq!(square(&ring(json!([[-1, -1], [-1, 1], [1, 1], [2, 0], [1, -1], [-1, -1]]))), None);
    }

    #[test]
    fn hostile_geometry_reads_or_not_without_a_panic() {
        for g in [
            json!({"curveRings": [[{"a": []}, [1], [0, 0], {"a": [[0, 0]]}, {"c": [[1, 1]]}, {"b": [[1, 1]]}]]}),
            json!({"rings": "no"}),
            json!({"curvePaths": [[[0, 0], {"a": [[1, 1], [0, 0], 0, 1, 1, 0, 0]}]]}),
            json!({"rings": [[[1e300, 1], [1, "x"]]]}),
            json!([]),
        ] {
            if let Some(p) = path(&g) {
                let _ = (bounds(&p), circle(&p), square(&p), svg(&p));
            }
        }
    }

    #[test]
    fn transforms_run_in_order() {
        let t = Affine::scale(2.0, 2.0).then(Affine::turn(90.0)).then(Affine::shift(1.0, 0.0));
        let [x, y] = t.on([1.0, 0.0]);
        assert!((x - 1.0).abs() < 1e-9 && (y - 2.0).abs() < 1e-9);
        assert!((t.angle() - 90.0).abs() < 1e-9 && (t.size() - 2.0).abs() < 1e-9);
    }
}
