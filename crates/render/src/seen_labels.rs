//! Where a polygon's label goes in the part of it in view, as other programs' maps place it
//! ([`rustgis_map::LabelClass::in_view`]): as high as the middle of that part's area, and halfway
//! along the widest run across it there. Everything here is in screen points, y down.

/// How many rows of the label's height are looked at either side of its middle.
const ROWS: i32 = 5;

type Point = (f64, f64);

/// A part of a polygon where it shows, with the place of its label.
pub(super) struct Seen {
    pub at: Point,
    area: f64,
    rings: Vec<Vec<Point>>,
}

impl Seen {
    /// Whether a box of `w` × `h` round its place is whole inside the part.
    pub(super) fn holds(&self, (w, h): (f64, f64)) -> bool {
        let (left, right) = (self.at.0 - w / 2.0, self.at.0 + w / 2.0);
        band(&self.rings, self.at.1, h).iter().any(|r| r.0 <= left && r.1 >= right)
    }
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
    let widest = |runs: Vec<Point>| runs.into_iter().max_by(|a, b| (a.1 - a.0).total_cmp(&(b.1 - b.0)));
    // Where its whole height has room for it, there; else by its middle alone.
    let (from, to) = widest(band(&rings, y, h)).filter(|r| r.1 - r.0 >= w).or_else(|| widest(runs(&rings, y)))?;
    Some(Seen { at: ((from + to) / 2.0, y), area, rings })
}

/// The stretches inside `rings` on every row of a band `h` high about `y`.
fn band(rings: &[Vec<Point>], y: f64, h: f64) -> Vec<Point> {
    let mut all = runs(rings, y);
    for k in (-ROWS..=ROWS).filter(|k| *k != 0) {
        if all.is_empty() {
            break;
        }
        all = meet(&all, &runs(rings, y + h / 2.0 * f64::from(k) / f64::from(ROWS)));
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

/// The stretches of the row at `y` inside `rings`, from left to right.
fn runs(rings: &[Vec<Point>], y: f64) -> Vec<Point> {
    let mut xs = Vec::new();
    for ring in rings {
        let Some(mut last) = ring.last().copied() else { continue };
        for &p in ring {
            if (last.1 <= y) != (p.1 <= y) {
                xs.push(last.0 + (p.0 - last.0) * (y - last.1) / (p.1 - last.1));
            }
            last = p;
        }
    }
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
        assert_eq!(found.iter().map(|s| s.at).collect::<Vec<_>>(), [(20.0, 20.0), (99.0, 40.0)]);
        assert!(found[0].holds((18.0, 18.0)) && !found[0].holds((22.0, 5.0)) && !found[0].holds((5.0, 22.0)));
    }

    #[test]
    fn bad_coordinates_give_no_place() {
        assert_eq!(at(&[&[(f64::NAN, 0.0), (1.0, f64::INFINITY), (2.0, 2.0)]]), None);
    }
}
