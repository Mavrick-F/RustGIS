//! Which of a lot's sides are its front, side streets, sides and rear.
//!
//! The definitions are those zoning ordinances share, in the wording of the Arlington County,
//! Virginia, Zoning Ordinance (§3.1.7, §3.1.8 and §18.2): the front lot line is the line, or
//! segments of one, along a street; on a corner lot the shortest of them. The rear lot line is the
//! one most distant from the front and most nearly parallel to it, and where those are two lines
//! the one that makes the lot deeper. Every other line is a side line. Depth joins the middles of
//! the front and rear lines, and width is the area over the depth.

use super::fabric::{Facing, Piece};
use super::frame::long;
use geo::{Coord, LineString, Polygon};
use std::f64::consts::PI;

const FOOT: f64 = 0.3048;
/// Two streets meet at a corner where a lot's line turns by at least this along them: an angle
/// between the streets of up to 135°.
const CORNER: f64 = PI / 4.0;
/// How long the rounding of a corner may be, in metres.
const ROUNDING: f64 = 60.0 * FOOT;
/// A turn between two pieces that goes on with a curve, in radians.
const BEND: f64 = 2.5 * PI / 180.0;
/// Sides that turn less than this at the point where they meet are one lot line.
const ONE_LINE: f64 = 20.0 * PI / 180.0;
/// The least lot width where a district has none, in metres.
const LEAST_WIDTH: f64 = 50.0 * FOOT;
/// A step in a rear line no longer than this, in metres, doesn't end it.
const STEP: f64 = 20.0 * FOOT;
/// Lines shorter than this, in metres, are a jog, not a rear lot line, unless there is no other.
const JOG: f64 = 10.0 * FOOT;

/// What a side of a lot is to its yards.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Front,
    /// A side of a corner or through lot along a street that isn't its front.
    SideStreet,
    /// A side line, to the left of someone in the street facing the lot, or to the right.
    Left,
    Right,
    Rear,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Interior,
    Corner,
    /// Along two streets that don't meet at the lot.
    Through,
    /// On no street: it has no front, so no yard can be told from another.
    NoStreet,
}

/// One side of a lot with what it is.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Side {
    pub a: Coord<f64>,
    pub b: Coord<f64>,
    pub role: Role,
    pub facing: Facing,
    /// On the wide part of a pipe-stem (flag) lot, past its stem.
    pub past_stem: bool,
    /// A side street's, where that street meets the lot's front.
    pub at_corner: bool,
}

/// A lot read.
#[derive(Clone, Debug, PartialEq)]
pub struct Lot {
    /// The sides ring by ring, the outer ring first.
    pub rings: Vec<Vec<Side>>,
    pub kind: Kind,
    /// Reached by a stem narrower than the lot.
    pub pipe_stem: bool,
    /// The straight line between the ends of the front.
    pub frontage: f64,
    /// `None` for a lot with no rear line to measure to.
    pub depth: Option<f64>,
    pub width: Option<f64>,
    /// The middles of the front and the rear, which the depth runs between, with the way the rear
    /// line runs.
    pub depth_line: Option<(Coord<f64>, Coord<f64>, Coord<f64>)>,
    /// A corner lot whose streets it fronts as far on one as on the other, where the code asks
    /// which street more lots front on: the first was taken.
    pub even_fronts: bool,
}

fn sub(a: Coord<f64>, b: Coord<f64>) -> Coord<f64> {
    Coord { x: a.x - b.x, y: a.y - b.y }
}
fn length(p: &Piece) -> f64 {
    distance(p.a, p.b)
}
fn distance(a: Coord<f64>, b: Coord<f64>) -> f64 {
    long(sub(b, a))
}
/// How far left the way from `a`'s direction to `b`'s turns, in radians.
fn turn(a: &Piece, b: &Piece) -> f64 {
    let (u, v) = (sub(a.b, a.a), sub(b.b, b.a));
    (u.x * v.y - u.y * v.x).atan2(u.x * v.x + u.y * v.y)
}

/// The point halfway along a run of pieces.
fn middle(run: &[Piece]) -> Option<Coord<f64>> {
    let mut left = run.iter().map(length).sum::<f64>() * 0.5;
    for p in run {
        let l = length(p);
        if left <= l && l > 0.0 {
            let t = left / l;
            return Some(Coord { x: p.a.x + (p.b.x - p.a.x) * t, y: p.a.y + (p.b.y - p.a.y) * t });
        }
        left -= l;
    }
    run.last().map(|p| p.b)
}

/// One street's line along a lot.
struct Frontage {
    run: Vec<usize>,
    /// Its length less the rounding of a corner at either end, which both streets share.
    straight: f64,
}

/// The frontages of a run of pieces along streets: cut where the lot turns a corner. The street
/// along a corner's rounding is as wide as beside it, where it can be measured across.
fn at_corners(run: Vec<usize>, pieces: &mut [Piece]) -> Vec<Frontage> {
    let (cuts, mut lengths, widths) = corners(&run, pieces);
    for (i, f) in widths {
        if let Some(p) = pieces.get_mut(i) {
            p.facing = f;
        }
    }
    let mut out = Vec::new();
    let mut rest = run;
    for cut in cuts.into_iter().rev() {
        out.push(rest.split_off(cut));
    }
    out.push(rest);
    out.reverse();
    lengths.resize(out.len(), 0.0);
    out.into_iter().zip(lengths).map(|(run, straight)| Frontage { run, straight }).filter(|f| !f.run.is_empty()).collect()
}

/// Where to cut `run` at corners, how long each part is without their rounding, and what the
/// rounding's pieces face.
fn corners(run: &[usize], pieces: &[Piece]) -> (Vec<usize>, Vec<f64>, Vec<(usize, Facing)>) {
    let of = |k: usize| run.get(k).and_then(|&i| pieces.get(i));
    // Each piece's direction from the first's, turning left.
    let mut heading = vec![0.0];
    for k in 1..run.len() {
        let t = of(k - 1).zip(of(k)).map_or(0.0, |(a, b)| turn(a, b));
        heading.push(heading.last().copied().unwrap_or(0.0) + t);
    }
    let mut cuts = Vec::new();
    let mut from = 0;
    while from < run.len() {
        // The first two pieces the lot turns a corner between, over no more than a corner's rounding.
        let mut found = None;
        'search: for j in from + 1..run.len() {
            let mut between = 0.0;
            for i in (from..j).rev() {
                let turned = heading.get(j).zip(heading.get(i)).map_or(0.0, |(b, a)| b - a);
                if turned >= CORNER {
                    found = Some((i, j));
                    break 'search;
                }
                between += of(i).map_or(0.0, length);
                if between > ROUNDING {
                    break;
                }
            }
        }
        let Some((i, mut j)) = found else { break };
        // The rounding goes on as long as it turns the same way within its length.
        let mut between: f64 = (i + 1..j).filter_map(of).map(length).sum();
        while j + 1 < run.len() {
            between += of(j).map_or(0.0, length);
            let more = heading.get(j + 1).zip(heading.get(j)).map_or(0.0, |(b, a)| b - a);
            if between > ROUNDING || more <= 1e-3 {
                break;
            }
            j += 1;
        }
        // Each street has the half of the rounding on its side.
        let half = heading.get(i).zip(heading.get(j)).map_or(0.0, |(a, b)| (a + b) * 0.5);
        let cut = (i + 1..=j).find(|&k| heading.get(k).is_some_and(|&h| h > half - 1e-9)).unwrap_or(j);
        cuts.push(cut);
        from = cut;
    }
    // The rounding at each cut: the short pieces each way from it that go on turning.
    let mut lengths = vec![0.0; cuts.len() + 1];
    let mut widths = Vec::new();
    let mut whole: Vec<f64> = Vec::new();
    for (k, l) in lengths.iter_mut().enumerate() {
        let from = if k == 0 { 0 } else { cuts.get(k - 1).copied().unwrap_or(0) };
        let to = cuts.get(k).copied().unwrap_or(run.len());
        *l = (from..to).filter_map(of).map(length).sum();
        whole.push(*l);
    }
    for (k, &cut) in cuts.iter().enumerate() {
        let from = if k == 0 { 0 } else { cuts.get(k - 1).copied().unwrap_or(0) };
        let to = cuts.get(k + 1).copied().unwrap_or(run.len());
        let turns = |i: usize, j: usize| of(i).zip(of(j)).is_some_and(|(a, b)| turn(a, b).abs() > BEND);
        let round = |i: usize| of(i).is_some_and(|p| length(p) < ROUNDING * 0.5);
        let mut back = cut;
        while back > from && round(back - 1) && turns(back - 1, back) && (back - 1 == from || turns(back - 2, back - 1)) {
            back -= 1;
        }
        let mut on = cut;
        while on < to && round(on) && (on == cut || turns(on - 1, on)) && (on + 1 >= to || turns(on, on + 1)) {
            on += 1;
        }
        for (range, beside, which) in
            [(back..cut, back.checked_sub(1).filter(|b| *b >= from), k), (cut..on, Some(on).filter(|o| *o < to), k + 1)]
        {
            let curve: f64 = range.clone().filter_map(of).map(length).sum();
            if curve > ROUNDING {
                continue;
            }
            if let Some(l) = lengths.get_mut(which) {
                *l -= curve;
            }
            if let Some(f) = beside.and_then(of).map(|p| p.facing) {
                widths.extend(range.filter_map(|r| run.get(r)).map(|&i| (i, f)));
            }
        }
    }
    (cuts, lengths, widths)
}

/// A lot line other than a street's: a run of pieces with where it stands against the front.
struct Line {
    run: Vec<usize>,
    length: f64,
    middle: Coord<f64>,
    /// How far its middle is behind the frontage.
    behind: f64,
    /// Its angle to the frontage, 0 for parallel.
    angle: f64,
    /// It faces away from the front rather than toward it.
    faces_back: bool,
}

/// Reads the lot whose sides are `rings` ([`super::fabric::Fabric::sides`]) and whose area is
/// `area` m². `min_width` is the district's least lot width where it has one: a front narrower
/// than it, at the end of a stem, makes a pipe-stem lot.
pub fn read(rings: &[Vec<Piece>], area: f64, min_width: Option<f64>) -> Lot {
    let mut outer: Vec<Piece> = rings.first().cloned().unwrap_or_default();
    let n = outer.len();
    let street: Vec<bool> = outer.iter().map(|p| matches!(p.facing, Facing::Street(_))).collect();
    let on_street = |i: usize| street.get(i).copied().unwrap_or(false);
    // A courtyard in a lot (a hole) is set back as a side line, whatever is in it.
    let holes = || rings.iter().skip(1).map(|r| r.iter().map(|p| side_of(p, Role::Left)).collect::<Vec<_>>());
    let none = |sides: &[Piece], kind| Lot {
        rings: std::iter::once(sides.iter().map(|p| side_of(p, Role::Left)).collect()).chain(holes()).collect(),
        kind,
        pipe_stem: false,
        frontage: 0.0,
        depth: None,
        width: None,
        depth_line: None,
        even_fronts: false,
    };
    if n == 0 || !(0..n).any(on_street) {
        return none(&outer, Kind::NoStreet);
    }

    // The frontages, each a run around the ring; all around when the lot is a whole block.
    let start = (0..n).find(|&i| on_street(i) && !on_street((i + n - 1) % n)).unwrap_or_else(|| {
        // No side to begin after: begin at the sharpest turn.
        (0..n)
            .max_by(|&i, &j| {
                let at = |i: usize| outer.get((i + n - 1) % n).zip(outer.get(i)).map_or(0.0, |(a, b)| turn(a, b));
                at(i).total_cmp(&at(j)).then(j.cmp(&i))
            })
            .unwrap_or(0)
    });
    let mut runs: Vec<Vec<usize>> = Vec::new();
    for k in 0..n {
        let i = (start + k) % n;
        if on_street(i) {
            if k > 0 && on_street((i + n - 1) % n) {
                if let Some(run) = runs.last_mut() {
                    run.push(i);
                }
            } else {
                runs.push(vec![i]);
            }
        }
    }
    let whole_runs = runs.len();
    let mut fronts: Vec<Frontage> = Vec::new();
    for run in runs {
        fronts.extend(at_corners(run, &mut outer));
    }
    let outer = outer.as_slice();
    let run_length = |r: &[usize]| r.iter().filter_map(|&i| outer.get(i)).map(length).sum::<f64>();
    // The end of a corner's rounding, or a scrap of street at the edge of the drawing, is no
    // frontage beside a real one.
    let longest = fronts.iter().map(|f| f.straight).fold(0.0, f64::max);
    let real: Vec<&Frontage> = fronts.iter().filter(|f| f.straight >= JOG.min(longest)).collect();
    let corner = real.len() > whole_runs || (real.len() > 1 && whole_runs == 1);
    let mut front: &[usize] = &[];
    let mut least = f64::INFINITY;
    for f in &real {
        if f.straight < least - 0.5 * FOOT {
            (front, least) = (&f.run, f.straight);
        }
    }
    let even_fronts = corner && real.iter().filter(|f| (f.straight - least).abs() <= 0.5 * FOOT).count() > 1;
    let kind = if real.len() < 2 {
        Kind::Interior
    } else if corner {
        Kind::Corner
    } else {
        Kind::Through
    };

    let ends = front.first().and_then(|&i| outer.get(i)).zip(front.last().and_then(|&i| outer.get(i)));
    let Some((first, last)) = ends else { return none(outer, Kind::NoStreet) };
    let (from, to) = (first.a, last.b);
    let frontage = distance(from, to);
    // The frontage is a straight line; a front that comes back on itself has only its own direction.
    let chord = if frontage > 0.01 { sub(to, from) } else { sub(first.b, first.a) };
    let unit = long(chord).max(1e-9);
    let along = Coord { x: chord.x / unit, y: chord.y / unit };
    // The ring runs counterclockwise, so the lot is to the left of its front.
    let inward = Coord { x: -along.y, y: along.x };
    let front_pieces: Vec<Piece> = front.iter().filter_map(|&i| outer.get(i)).copied().collect();
    let straight = Coord { x: (from.x + to.x) * 0.5, y: (from.y + to.y) * 0.5 };
    let front_middle = if front_pieces.len() > 1 { middle(&front_pieces).unwrap_or(straight) } else { straight };

    // The lot lines that aren't on a street, in order around the lot from the front.
    let after = front.last().map_or(0, |&i| i + 1);
    let mut lines: Vec<Vec<usize>> = Vec::new();
    let mut before: Option<usize> = None;
    for k in 0..n {
        let i = (after + k) % n;
        if on_street(i) {
            before = None;
            continue;
        }
        let same = before.and_then(|b| outer.get(b)).zip(outer.get(i)).is_some_and(|(a, b)| turn(a, b).abs() < ONE_LINE);
        match lines.last_mut() {
            Some(line) if same => line.push(i),
            _ => lines.push(vec![i]),
        }
        before = Some(i);
    }
    let lines: Vec<Line> = lines
        .into_iter()
        .filter_map(|run| {
            let pieces: Vec<Piece> = run.iter().filter_map(|&i| outer.get(i)).copied().collect();
            let (a, b) = (pieces.first()?.a, pieces.last()?.b);
            let way = sub(b, a);
            let mid = middle(&pieces)?;
            let across = way.x * inward.x + way.y * inward.y;
            let with = way.x * along.x + way.y * along.y;
            Some(Line {
                length: run_length(&run),
                run,
                middle: mid,
                behind: sub(mid, from).x * inward.x + sub(mid, from).y * inward.y,
                angle: across.abs().atan2(with.abs()),
                faces_back: with < 0.0,
            })
        })
        .collect();

    // The rear: of the lines that face away from the front, and more along it than across where
    // any is, the most distant and the most nearly parallel, and of those two the one that makes
    // the lot deeper.
    let facing_back = |long: bool, l: &Line| l.faces_back && l.behind > 0.0 && (!long || l.length >= JOG);
    let any_along = |long: bool| lines.iter().any(|l| facing_back(long, l) && l.angle < CORNER);
    let candidates = |long: bool| {
        let along = any_along(long);
        lines.iter().enumerate().filter(move |(_, l)| facing_back(long, l) && (!along || l.angle < CORNER))
    };
    let any_long = candidates(true).next().is_some();
    let deep = |l: &Line| distance(front_middle, l.middle);
    // A whole-block lot, or one with a street behind it, has its rear there and none of its own.
    let street_behind = real.iter().any(|f| {
        let pieces: Vec<Piece> = f.run.iter().filter_map(|&i| outer.get(i)).copied().collect();
        let way = pieces.first().zip(pieces.last()).map(|(a, b)| sub(b.b, a.a)).unwrap_or(chord);
        let with = way.x * along.x + way.y * along.y;
        let across = way.x * inward.x + way.y * inward.y;
        with < 0.0 && across.abs().atan2(with.abs()) < CORNER
    });
    let far = candidates(any_long).max_by(|a, b| a.1.behind.total_cmp(&b.1.behind).then(b.0.cmp(&a.0)));
    let parallel = candidates(any_long).min_by(|a, b| a.1.angle.total_cmp(&b.1.angle).then(a.0.cmp(&b.0)));
    let rear = match (far, parallel) {
        _ if street_behind => None,
        (Some(f), Some(p)) if deep(p.1) > deep(f.1) => Some(p),
        (f, _) => f,
    };
    // Two lines as far from the front and as nearly parallel to it as each other are both the rear.
    let twin = rear.and_then(|(at, r)| {
        candidates(any_long).find(|(i, l)| *i != at && (l.behind - r.behind).abs() <= FOOT && (l.angle - r.angle).abs() <= PI / 180.0)
    });
    // The rear goes on past a small step, in a line that runs the same way.
    let mut back: Vec<usize> = rear.iter().chain(twin.iter()).map(|(at, _)| *at).collect();
    if let (Some((at, r)), None) = (rear, twin) {
        let like = |k: usize| lines.get(k).is_some_and(|l| l.faces_back && l.behind > 0.0 && (l.angle - r.angle).abs() < ONE_LINE);
        let meets = |k: usize, m: usize| {
            let (k, m) = (k.min(m), k.max(m));
            lines.get(k).zip(lines.get(m)).is_some_and(|(a, b)| a.run.last().zip(b.run.first()).is_some_and(|(x, y)| (x + 1) % n == *y))
        };
        for up in [true, false] {
            let next = |k: usize| if up { Some(k + 1) } else { k.checked_sub(1) };
            let mut k = at;
            while let Some(m) = next(k).filter(|&m| meets(k, m) && lines.get(m).is_some_and(|l| l.length <= STEP)) {
                if let Some(past) = next(m).filter(|&p| meets(m, p) && like(p)) {
                    back.extend([m, past]);
                    k = past;
                } else if lines.get(m).is_some_and(|l| l.faces_back && l.behind > 0.0 && l.angle < CORNER) {
                    // Its last piece, bent toward the side.
                    back.push(m);
                    k = m;
                } else {
                    break;
                }
            }
        }
        back.sort_unstable();
    }
    let rear_middle = match (rear, twin) {
        (Some((_, r)), Some((_, t))) => {
            // Where the two meet stands for the middle of the rear.
            let end =
                |l: &Line| l.run.first().and_then(|&i| outer.get(i)).zip(l.run.last().and_then(|&i| outer.get(i))).map(|(a, b)| (a.a, b.b));
            end(r).zip(end(t)).map(|((ra, rb), (ta, tb))| if distance(rb, ta) <= distance(tb, ra) { rb } else { tb })
        }
        (Some(_), None) => middle(
            &back.iter().filter_map(|&k| lines.get(k)).flat_map(|l| &l.run).filter_map(|&i| outer.get(i)).copied().collect::<Vec<_>>(),
        ),
        _ => {
            // Through lots run from street to street.
            real.iter()
                .filter(|f| f.run.as_slice() != front)
                .filter_map(|f| middle(&f.run.iter().filter_map(|&i| outer.get(i)).copied().collect::<Vec<_>>()))
                .max_by(|a, b| distance(front_middle, *a).total_cmp(&distance(front_middle, *b)))
        }
    };
    let depth = rear_middle.map(|m| distance(front_middle, m)).filter(|d| *d > 0.01);
    let width = depth.map(|d| area / d);
    // A rear that is a point or a street behind is cut parallel to the front.
    let rear_way = rear
        .filter(|_| twin.is_none())
        .and_then(|(_, l)| l.run.first().and_then(|&i| outer.get(i)).zip(l.run.last().and_then(|&i| outer.get(i))))
        .map(|(a, b)| sub(b.b, a.a))
        .filter(|w| long(*w) > 0.01)
        .unwrap_or(along);
    let depth_line = rear_middle.filter(|_| depth.is_some()).map(|m| (front_middle, m, rear_way));

    // Each side's role.
    let mut roles = vec![Role::Left; n];
    let mut set = |i: usize, r: Role| {
        if let Some(role) = roles.get_mut(i) {
            *role = r;
        }
    };
    let axis = rear_middle.map(|m| sub(m, front_middle)).unwrap_or(inward);
    let is_rear = |k: usize| back.contains(&k);
    // Going around from the front's end, the sides before the rear are the right-hand ones of
    // someone facing the lot from the street.
    let rear_first = (0..lines.len()).find(|&k| is_rear(k));
    for (k, line) in lines.iter().enumerate() {
        let role = if is_rear(k) {
            Role::Rear
        } else {
            let right = match rear_first {
                Some(r) => k < r,
                None => {
                    let to = sub(line.middle, front_middle);
                    axis.x * to.y - axis.y * to.x < 0.0
                }
            };
            if right { Role::Right } else { Role::Left }
        };
        line.run.iter().for_each(|&i| set(i, role));
    }
    for i in (0..n).filter(|&i| on_street(i)) {
        set(i, Role::SideStreet);
    }
    front.iter().for_each(|&i| set(i, Role::Front));

    let mut sides: Vec<Side> = outer.iter().zip(&roles).map(|(p, &r)| side_of(p, r)).collect();
    // The streets that go on from the front without a break.
    for (end, step) in [(front.last(), 1), (front.first(), n - 1)] {
        let Some(&end) = end else { continue };
        for k in 1..n {
            let Some(s) = sides.get_mut((end + k * step) % n).filter(|s| s.role == Role::SideStreet) else { break };
            s.at_corner = true;
        }
    }
    // Frontages around a bend that are short together don't make a corner lot of one reached by its stem.
    let narrow = min_width.unwrap_or(LEAST_WIDTH);
    let reached = kind == Kind::Interior || (kind == Kind::Corner && real.iter().map(|f| f.straight).sum::<f64>() < narrow);
    let pipe_stem = reached && stem(&mut sides, from, inward, frontage, area, min_width);
    let rings = std::iter::once(sides).chain(holes()).collect();
    let kind = if pipe_stem { Kind::Interior } else { kind };
    Lot { rings, kind, pipe_stem, frontage, depth, width, depth_line, even_fronts }
}

impl Lot {
    /// Whether the lot, `outline` of `area` m², is `least` wide: its area over its depth, and with
    /// `middle` also the ground across the middle of its depth line. A larger lot than `front`
    /// may measure both in a front part of that area, cut parallel to its rear.
    pub fn wide(&self, outline: &Polygon<f64>, area: f64, least: f64, front: Option<f64>, middle: bool) -> bool {
        let (Some(width), Some((from, to, way))) = (self.width, self.depth_line) else { return true };
        if width >= least && (!middle || across(outline, from, to).is_none_or(|w| w >= least)) {
            return true;
        }
        let Some(part) = front.filter(|p| *p < area) else { return false };
        // The cut slides from the rear line toward the front until the part in front is as large as asked.
        let unit = long(way);
        let normal = Coord { x: -way.y / unit, y: way.x / unit };
        let off = |c: Coord<f64>| (c.x - from.x) * normal.x + (c.y - from.y) * normal.y;
        let sign = if off(to) < 0.0 { -1.0 } else { 1.0 };
        let (mut near, mut far) = (0.0, outline.exterior().0.iter().map(|c| off(*c) * sign).fold(0.0, f64::max));
        for _ in 0..50 {
            let half = (near + far) * 0.5;
            *(if in_front(outline, &|c| off(c) * sign - half) > part { &mut far } else { &mut near }) = half;
        }
        // Where the cut crosses the lot: the stretch nearest the depth line.
        let at = |c: Coord<f64>| Coord { x: from.x + c.x, y: from.y + c.y };
        let along = Coord { x: way.x / unit, y: way.y / unit };
        let start = at(Coord { x: normal.x * near * sign, y: normal.y * near * sign });
        let d = sub(to, from);
        let down = (d.x * normal.x + d.y * normal.y) * sign;
        if down <= 0.0 {
            return false;
        }
        let through = at(Coord { x: d.x * near / down, y: d.y * near / down });
        let want = sub(through, start).x * along.x + sub(through, start).y * along.y;
        let Some((a, b)) = stretch(outline, start, along, want) else { return false };
        let cut = Coord { x: start.x + along.x * (a + b) * 0.5, y: start.y + along.y * (a + b) * 0.5 };
        let depth = distance(from, cut);
        depth > 0.01 && part / depth >= least && (!middle || across(outline, from, cut).is_none_or(|w| w >= least))
    }
}

/// The ground of `outline` where `past` is negative, in m².
fn in_front(outline: &Polygon<f64>, past: &dyn Fn(Coord<f64>) -> f64) -> f64 {
    let ring = |r: &LineString<f64>| {
        let mut kept: Vec<Coord<f64>> = Vec::with_capacity(r.0.len() + 4);
        for w in r.0.windows(2) {
            let &[a, b] = w else { continue };
            let (pa, pb) = (past(a), past(b));
            if pa <= 0.0 {
                kept.push(a);
            }
            if pa * pb < 0.0 {
                let t = pa / (pa - pb);
                kept.push(Coord { x: a.x + (b.x - a.x) * t, y: a.y + (b.y - a.y) * t });
            }
        }
        let first = kept.first().copied().unwrap_or_default();
        kept.windows(2)
            .map(|w| if let &[a, b] = w { (a.x - first.x) * (b.y - first.y) - (b.x - first.x) * (a.y - first.y) } else { 0.0 })
            .sum::<f64>()
            .abs()
            * 0.5
    };
    ring(outline.exterior()) - outline.interiors().iter().map(ring).sum::<f64>()
}

/// The stretch of the line through `at` along `along` inside `outline` that holds `want` metres
/// along it, or is nearest to it.
fn stretch(outline: &Polygon<f64>, at: Coord<f64>, along: Coord<f64>, want: f64) -> Option<(f64, f64)> {
    let mut cuts: Vec<f64> = Vec::new();
    for r in std::iter::once(outline.exterior()).chain(outline.interiors()) {
        for w in r.0.windows(2) {
            let &[a, b] = w else { continue };
            let off = |c: Coord<f64>| along.x * (c.y - at.y) - along.y * (c.x - at.x);
            let (oa, ob) = (off(a), off(b));
            if (oa <= 0.0) != (ob <= 0.0) {
                let t = oa / (oa - ob);
                cuts.push((a.x + (b.x - a.x) * t - at.x) * along.x + (a.y + (b.y - a.y) * t - at.y) * along.y);
            }
        }
    }
    cuts.sort_by(f64::total_cmp);
    let far = |(a, b): (f64, f64)| (a - want).max(want - b).max(0.0);
    cuts.as_chunks::<2>().0.iter().map(|&[a, b]| (a, b)).min_by(|x, y| far(*x).total_cmp(&far(*y)))
}

/// The ground across the middle of the way from `from` to `to`, at right angles to it.
fn across(outline: &Polygon<f64>, from: Coord<f64>, to: Coord<f64>) -> Option<f64> {
    let d = sub(to, from);
    let l = long(d);
    let middle = Coord { x: (from.x + to.x) * 0.5, y: (from.y + to.y) * 0.5 };
    (l > 0.0).then(|| stretch(outline, middle, Coord { x: -d.y / l, y: d.x / l }, 0.0)).flatten().map(|(a, b)| b - a)
}

fn side_of(p: &Piece, role: Role) -> Side {
    Side { a: p.a, b: p.b, role, facing: p.facing, past_stem: false, at_corner: false }
}

/// Whether the lot is a pipe-stem one, its sides past the stem marked, cut where the stem ends.
/// The stem is the part in front of a corner that points into the lot beside or across from its
/// other side, at least as long as it is wide.
fn stem(sides: &mut Vec<Side>, from: Coord<f64>, inward: Coord<f64>, frontage: f64, area: f64, min_width: Option<f64>) -> bool {
    let narrow = min_width.unwrap_or(LEAST_WIDTH);
    if frontage >= narrow || frontage <= 0.01 {
        return false;
    }
    let behind = |c: Coord<f64>| sub(c, from).x * inward.x + sub(c, from).y * inward.y;
    let n = sides.len();
    let mut end: Option<f64> = None;
    // The lines the lot widens along, which are the wide part's.
    let mut shoulders = Vec::new();
    for i in 0..n {
        let (Some(a), Some(b)) = (sides.get(i), sides.get((i + 1) % n)) else { continue };
        if matches!(a.role, Role::Front | Role::SideStreet) || matches!(b.role, Role::Front | Role::SideStreet) {
            continue;
        }
        let as_piece = |s: &Side| Piece { a: s.a, b: s.b, facing: s.facing };
        // The lot widens: it turns away from itself by 45° or more.
        if turn(&as_piece(a), &as_piece(b)) <= -CORNER {
            let d = behind(a.b);
            if d >= frontage {
                // The stem runs in along one side and back out along the other.
                shoulders.push(if d > behind(a.a) + 0.5 * (d - behind(b.b)).abs() { (i + 1) % n } else { i });
                end = Some(end.map_or(d, |e| e.min(d)));
            }
        }
    }
    let Some(end) = end else { return false };
    // A stem holds little of its lot: an L-shaped lot with a wide front leg isn't one.
    if frontage * end > 0.4 * area {
        return false;
    }
    let mut out = Vec::with_capacity(n + 2);
    for (i, s) in sides.iter().enumerate() {
        let (da, db) = (behind(s.a), behind(s.b));
        if matches!(s.role, Role::Front | Role::SideStreet) {
            out.push(*s);
        } else if shoulders.contains(&i) {
            out.push(Side { past_stem: true, ..*s });
        } else if (da - end) * (db - end) < 0.0 && (da - end).abs().min((db - end).abs()) > 0.05 {
            let t = (end - da) / (db - da);
            let cut = Coord { x: s.a.x + (s.b.x - s.a.x) * t, y: s.a.y + (s.b.y - s.a.y) * t };
            out.push(Side { b: cut, past_stem: da > end, ..*s });
            out.push(Side { a: cut, past_stem: db > end, ..*s });
        } else {
            out.push(Side { past_stem: da.max(db) > end + 0.05, ..*s });
        }
    }
    *sides = out;
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A lot from its corners (feet, counterclockwise), `street` naming the sides on one.
    fn lot(corners: &[(f64, f64)], street: &[usize]) -> Lot {
        let at = |i: usize| {
            let (x, y) = corners[i % corners.len()];
            Coord { x: x * FOOT, y: y * FOOT }
        };
        let pieces: Vec<Piece> = (0..corners.len())
            .map(|i| Piece { a: at(i), b: at(i + 1), facing: if street.contains(&i) { Facing::Street(None) } else { Facing::Lot(9) } })
            .collect();
        let area = pieces.iter().map(|p| p.a.x * p.b.y - p.b.x * p.a.y).sum::<f64>() * 0.5;
        read(&[pieces], area, Some(60.0 * FOOT))
    }
    fn roles(l: &Lot) -> Vec<Role> {
        l.rings[0].iter().map(|s| s.role).collect()
    }
    use Role::*;

    #[test]
    fn an_interior_lot_has_a_front_a_rear_and_two_sides() {
        let l = lot(&[(0.0, 0.0), (60.0, 0.0), (60.0, 100.0), (0.0, 100.0)], &[0]);
        assert_eq!((roles(&l), l.kind), (vec![Front, Right, Rear, Left], Kind::Interior));
        assert!((l.depth.unwrap() / FOOT - 100.0).abs() < 1e-9 && (l.width.unwrap() / FOOT - 60.0).abs() < 1e-9);
    }

    #[test]
    fn a_corner_lot_fronts_its_shorter_street() {
        let l = lot(&[(0.0, 0.0), (120.0, 0.0), (120.0, 60.0), (0.0, 60.0)], &[0, 1]);
        assert_eq!((roles(&l), l.kind), (vec![SideStreet, Front, Right, Rear], Kind::Corner));
        // The same with the corner cut by a rounding of three sides.
        let l = lot(&[(0.0, 0.0), (100.0, 0.0), (112.0, 4.0), (118.0, 10.0), (120.0, 20.0), (120.0, 60.0), (0.0, 60.0)], &[0, 1, 2, 3, 4]);
        assert_eq!(l.kind, Kind::Corner);
        assert_eq!((roles(&l)[0], roles(&l)[4], roles(&l)[6]), (SideStreet, Front, Rear));
        let even = lot(&[(0.0, 0.0), (60.0, 0.0), (60.0, 60.0), (0.0, 60.0)], &[0, 1]);
        assert!(even.even_fronts);
    }

    #[test]
    fn a_curved_front_is_one_front_and_a_through_lot_has_no_rear_of_its_own() {
        let bulb = lot(&[(0.0, 0.0), (15.0, 8.0), (35.0, 8.0), (50.0, 0.0), (90.0, 100.0), (-40.0, 100.0)], &[0, 1, 2]);
        assert_eq!((roles(&bulb), bulb.kind), (vec![Front, Front, Front, Right, Rear, Left], Kind::Interior));
        let through = lot(&[(0.0, 0.0), (60.0, 0.0), (60.0, 100.0), (0.0, 100.0)], &[0, 2]);
        assert_eq!((roles(&through), through.kind), (vec![Front, Right, SideStreet, Left], Kind::Through));
        assert!((through.width.unwrap() / FOOT - 60.0).abs() < 1e-9);
    }

    #[test]
    fn a_lot_off_every_street_has_no_front() {
        assert_eq!(lot(&[(0.0, 0.0), (60.0, 0.0), (60.0, 100.0), (0.0, 100.0)], &[]).kind, Kind::NoStreet);
    }

    #[test]
    fn a_flag_lot_is_told_by_its_stem() {
        let l = lot(&[(0.0, 0.0), (20.0, 0.0), (20.0, 100.0), (90.0, 100.0), (90.0, 200.0), (0.0, 200.0)], &[0]);
        assert!(l.pipe_stem);
        let past: Vec<(Role, bool)> = l.rings[0].iter().map(|s| (s.role, s.past_stem)).collect();
        // The line the stem opens along is the wide part's.
        assert_eq!(past, [(Front, false), (Right, false), (Right, true), (Right, true), (Rear, true), (Left, true), (Left, false)]);
        assert!(!lot(&[(0.0, 0.0), (60.0, 0.0), (60.0, 100.0), (0.0, 100.0)], &[0]).pipe_stem);
    }

    #[test]
    fn a_pointed_rear_has_two_lines_and_a_jog_is_not_the_rear() {
        let l = lot(&[(0.0, 0.0), (60.0, 0.0), (60.0, 100.0), (30.0, 125.0), (0.0, 100.0)], &[0]);
        assert_eq!(roles(&l), [Front, Right, Rear, Rear, Left]);
        assert!((l.depth.unwrap() / FOOT - 125.0).abs() < 1e-9);
        let l = lot(&[(0.0, 0.0), (60.0, 0.0), (60.0, 60.0), (55.0, 60.0), (55.0, 100.0), (0.0, 100.0)], &[0]);
        assert_eq!(roles(&l), [Front, Right, Right, Right, Rear, Left]);
    }

    #[test]
    fn a_rear_goes_on_over_a_small_step_and_is_never_a_line_that_runs_away_from_the_street() {
        let l = lot(&[(0.0, 0.0), (80.0, 0.0), (80.0, 90.0), (40.0, 90.0), (40.0, 100.0), (0.0, 100.0)], &[0]);
        assert_eq!(roles(&l), [Front, Right, Rear, Rear, Rear, Left]);
        // A steep line whose middle is the farthest back is a side beside one along the rear.
        let l = lot(&[(0.0, 0.0), (80.0, 0.0), (80.0, 80.0), (30.0, 80.0), (10.0, 130.0), (0.0, 60.0)], &[0]);
        assert_eq!(roles(&l)[2..4], [Rear, Left]);
    }

    #[test]
    fn only_a_street_that_meets_the_front_makes_the_corner() {
        let l = lot(&[(0.0, 0.0), (60.0, 0.0), (60.0, 100.0), (0.0, 100.0)], &[0, 2, 3]);
        let meets: Vec<bool> = l.rings[0].iter().map(|s| s.at_corner).collect();
        // Of the two 60-foot sides the front is the first of the run, the third; the other two go on from it.
        assert_eq!(meets, [true, false, false, true]);
        let l = lot(&[(0.0, 0.0), (60.0, 0.0), (60.0, 100.0), (0.0, 100.0)], &[0, 2]);
        assert!(l.rings[0].iter().all(|s| !s.at_corner));
    }
}
