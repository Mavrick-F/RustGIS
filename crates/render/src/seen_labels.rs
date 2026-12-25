//! Where a polygon's label goes in the part of it in view, as other programs' maps place it
//! ([`rustgis_map::LabelClass::in_view`]): as high as the middle of that part's area, and halfway
//! along the widest run across it there. Everything here is in screen points, y down.

/// How many rows of the label's height are looked at either side of its middle.
const ROWS: i32 = 5;

/// How much of a label's box its letters take.
const LETTERS: f64 = 0.7;

/// How far from its place, in its heights, the outline is kept to look for others: three rows of
/// letters and half a box.
const REACH: f64 = 3.0;

/// The most other places tried: with its own, few enough for a lock to number them in every form
/// a label takes.
pub(super) const OTHERS: usize = 12;

type Point = (f64, f64);

/// A side of a ring.
type Edge = (Point, Point);

/// A part of a polygon where it shows, with the place of its label.
pub(super) struct Seen {
    pub at: Point,
    area: f64,
    /// Its sides near its label ([`REACH`]).
    near: Vec<Edge>,
}

impl Seen {
    /// Whether a box of `w` × `h` round its place is whole inside the part.
    pub(super) fn holds(&self, size: (f64, f64)) -> bool {
        self.holds_at(self.at, size)
    }

    fn holds_at(&self, (x, y): Point, (w, h): (f64, f64)) -> bool {
        band(&self.near, y, h).iter().any(|r| r.0 <= x - w / 2.0 && r.1 >= x + w / 2.0)
    }

    /// Other places for its label of `w` × `h` in a view of `view`, where another label has its own:
    /// over and under it and beside it, those where it is whole inside first, then the nearest.
    pub(super) fn others(&self, view: (f64, f64), (w, h): (f64, f64)) -> Vec<Point> {
        let line = h * LETTERS;
        let mut found: Vec<(bool, f64, Point)> = Vec::new();
        for row in [0.0, -1.0, 1.0, -2.0, 2.0, -3.0, 3.0] {
            let y = self.at.1 + row * line;
            let level = runs(&self.near, y);
            let Some((from, to)) = widest(&level) else { continue };
            let beside = [-2.0, -1.0, 0.0, 1.0, 2.0].map(|n| self.at.0 + n * w);
            for x in beside.into_iter().chain([(from + to) / 2.0]) {
                let at = inside_view((x, y), view, (w, h));
                let off = (at.0 - self.at.0).hypot(at.1 - self.at.1);
                let new = off > line / 2.0 && found.iter().all(|f| (f.2.0 - at.0).abs() + (f.2.1 - at.1).abs() > 1.0);
                if new && level.iter().any(|r| r.0 < at.0 && at.0 < r.1) {
                    found.push((!self.holds_at(at, (w, line)), off, at));
                }
            }
        }
        found.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)));
        found.into_iter().take(OTHERS).map(|f| f.2).collect()
    }
}

/// `at` moved in from the view's edge, a label's letters whole there (its box has room over and
/// under them).
fn inside_view(at: Point, view: (f64, f64), (w, h): (f64, f64)) -> Point {
    let within = |at: f64, half: f64, side: f64| if half * 2.0 < side { at.clamp(half, side - half) } else { at };
    (within(at.0, w / 2.0, view.0), within(at.1, h * LETTERS / 2.0, view.1))
}

/// The places of a label `w` × `h` on the parts of a polygon, each part its rings on the screen (the
/// outline first), in a view of `size`: one for each part that shows, the largest there first.
pub(super) fn places(parts: Vec<Vec<Vec<Point>>>, size: (f64, f64), (w, h): (f64, f64)) -> Vec<Seen> {
    let mut found: Vec<Seen> = parts.into_iter().filter_map(|part| place(&part, size, (w, h))).collect();
    found.sort_by(|a, b| b.area.total_cmp(&a.area));
    found
}

fn place(part: &[Vec<Point>], size: (f64, f64), (w, h): (f64, f64)) -> Option<Seen> {
    let rings: Vec<Vec<Point>> = part.iter().map(|r| cut(r, size)).collect();
    // The holes' areas and moments off the outline's.
    let (mut area, mut moment) = (0.0, 0.0);
    for (i, ring) in rings.iter().enumerate() {
        let (a, m) = measure(ring);
        let sign = if i == 0 { a.signum() } else { -a.signum() };
        (area, moment) = (area + sign * a, moment + sign * m);
    }
    if !(area.is_finite() && area > 0.0) {
        return None;
    }
    let y = moment / area;
    let near: Vec<Edge> = rings
        .iter()
        .flat_map(|ring| ring.last().copied().into_iter().chain(ring.iter().copied()).zip(ring.iter().copied()))
        .filter(|(a, b)| a.1.min(b.1) <= y + h * REACH && a.1.max(b.1) >= y - h * REACH)
        .collect();
    // Where its whole height has room for it, there; else by its middle alone.
    let (from, to) = widest(&band(&near, y, h)).filter(|r| r.1 - r.0 >= w).or_else(|| widest(&runs(&near, y)))?;
    Some(Seen { at: inside_view(((from + to) / 2.0, y), size, (w, h)), area, near })
}

/// The longest of the stretches of a row.
fn widest(runs: &[Point]) -> Option<Point> {
    runs.iter().copied().max_by(|a, b| (a.1 - a.0).total_cmp(&(b.1 - b.0)))
}

/// The stretches inside the sides `near` on every row of a band `h` high about `y`.
fn band(near: &[Edge], y: f64, h: f64) -> Vec<Point> {
    let mut all = runs(near, y);
    for k in (-ROWS..=ROWS).filter(|k| *k != 0) {
        if all.is_empty() {
            break;
        }
        all = meet(&all, &runs(near, y + h / 2.0 * f64::from(k) / f64::from(ROWS)));
    }
    all
}

/// `ring` cut to the view (Sutherland and Hodgman 1974).
fn cut(ring: &[Point], (w, h): (f64, f64)) -> Vec<Point> {
    let mut out: Vec<Point> = ring.iter().copied().filter(|p| p.0.is_finite() && p.1.is_finite()).collect();
    if out.iter().all(|p| (0.0..=w).contains(&p.0) && (0.0..=h).contains(&p.1)) {
        return out;
    }
    // How far inside each side a point is.
    let sides: [&dyn Fn(Point) -> f64; 4] = [&|p| p.0, &|p| w - p.0, &|p| p.1, &|p| h - p.1];
    for inside in sides {
        let Some(mut last) = out.last().copied() else { return out };
        let mut kept = Vec::with_capacity(out.len() + 4);
        for p in out {
            let (a, b) = (inside(last), inside(p));
            if (a < 0.0) != (b < 0.0) {
                let t = a / (a - b);
                kept.push((last.0 + (p.0 - last.0) * t, last.1 + (p.1 - last.1) * t));
            }
            if b >= 0.0 {
                kept.push(p);
            }
            last = p;
        }
        out = kept;
    }
    out
}

/// A ring's signed area, and that times the height of its middle.
fn measure(ring: &[Point]) -> (f64, f64) {
    let Some(mut last) = ring.last().copied() else { return (0.0, 0.0) };
    let (mut area, mut moment) = (0.0, 0.0);
    for &p in ring {
        let cross = last.0 * p.1 - p.0 * last.1;
        area += cross / 2.0;
        moment += cross * (last.1 + p.1) / 6.0;
        last = p;
    }
    (area, moment)
}

/// The stretches of the row at `y` between the sides `near`, from left to right.
fn runs(near: &[Edge], y: f64) -> Vec<Point> {
    let mut xs: Vec<f64> =
        near.iter().filter(|(a, b)| (a.1 <= y) != (b.1 <= y)).map(|(a, b)| a.0 + (b.0 - a.0) * (y - a.1) / (b.1 - a.1)).collect();
    xs.sort_by(f64::total_cmp);
    xs.chunks_exact(2).filter_map(|c| Some((*c.first()?, *c.get(1)?))).filter(|r| r.1 > r.0).collect()
}

/// The stretches in both `a` and `b`, each from left to right.
fn meet(a: &[Point], b: &[Point]) -> Vec<Point> {
    let (mut i, mut j, mut out) = (0, 0, Vec::new());
    while let (Some(p), Some(q)) = (a.get(i), b.get(j)) {
        let (from, to) = (p.0.max(q.0), p.1.min(q.1));
        if to > from {
            out.push((from, to));
        }
        if p.1 < q.1 {
            i += 1;
        } else {
            j += 1;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const VIEW: (f64, f64) = (100.0, 80.0);

    fn at(rings: &[&[Point]]) -> Option<Point> {
        places(vec![rings.iter().map(|r| r.to_vec()).collect()], VIEW, (10.0, 8.0)).first().map(|s| s.at)
    }

    fn near(a: Option<Point>, b: Point) -> bool {
        a.is_some_and(|a| (a.0 - b.0).abs() < 1e-6 && (a.1 - b.1).abs() < 1e-6)
    }

    #[test]
    fn a_label_is_in_the_middle_of_what_shows() {
        // The left half is out of view.
        let square = [(-60.0, 10.0), (60.0, 10.0), (60.0, 50.0), (-60.0, 50.0)];
        assert!(near(at(&[&square]), (30.0, 30.0)));
        assert_eq!(at(&[&[(200.0, 0.0), (300.0, 0.0), (300.0, 9.0)]]), None);
        assert_eq!(at(&[&[]]), None);
    }

    #[test]
    fn it_takes_the_widest_run_beside_a_hole() {
        let outer = [(0.0, 0.0), (100.0, 0.0), (100.0, 40.0), (0.0, 40.0)];
        let hole = [(20.0, 10.0), (20.0, 30.0), (40.0, 30.0), (40.0, 10.0)];
        assert!(near(at(&[&outer, &hole]), (70.0, 20.0)));
    }

    #[test]
    fn its_whole_height_has_room() {
        // A wedge open to the right: at the rows over its middle it starts later.
        let wedge = [(0.0, 40.0), (60.0, 10.0), (60.0, 70.0)];
        let (x, y) = at(&[&wedge]).unwrap();
        assert!((y - 40.0).abs() < 1e-6 && (x - 34.0).abs() < 1e-6, "{x} {y}");
    }

    #[test]
    fn the_largest_part_in_view_is_first() {
        let near_part = vec![vec![(10.0, 10.0), (30.0, 10.0), (30.0, 30.0), (10.0, 30.0)]];
        // Larger, but less of it shows.
        let far_part = vec![vec![(98.0, 0.0), (900.0, 0.0), (900.0, 80.0), (98.0, 80.0)]];
        let found = places(vec![far_part, near_part], VIEW, (5.0, 5.0));
        assert_eq!(found.len(), 2);
        assert!(near(found.first().map(|s| s.at), (20.0, 20.0)) && near(found.get(1).map(|s| s.at), (97.5, 40.0)));
        assert!(found[0].holds((18.0, 18.0)) && !found[0].holds((22.0, 5.0)) && !found[0].holds((5.0, 22.0)));
    }

    #[test]
    fn other_places_are_inside_first_and_in_view() {
        let square = vec![vec![(0.0, 0.0), (100.0, 0.0), (100.0, 80.0), (0.0, 80.0)]];
        let found = places(vec![square], VIEW, (10.0, 10.0));
        let others = found[0].others(VIEW, (10.0, 10.0));
        assert_eq!((others.len(), others[0]), (OTHERS, (50.0, 33.0)));
        assert!(others.iter().all(|p| found[0].holds_at(*p, (10.0, 7.0)) && *p != found[0].at));
        // A strip too low for a second row: beside its own place only.
        let strip = vec![vec![(0.0, 36.0), (100.0, 36.0), (100.0, 44.0), (0.0, 44.0)]];
        let found = places(vec![strip], VIEW, (10.0, 10.0));
        assert!(found[0].others(VIEW, (10.0, 10.0)).iter().all(|p| p.1 == 40.0));
    }

    #[test]
    fn bad_coordinates_give_no_place() {
        assert_eq!(at(&[&[(f64::NAN, 0.0), (1.0, f64::INFINITY), (2.0, 2.0)]]), None);
    }
}
