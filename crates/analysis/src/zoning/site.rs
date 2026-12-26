//! A district's rules applied to one lot: the yard each side takes, the envelope they leave under
//! the height limit, and what fits in it.

use super::capacity::{Capacity, Ground, STORY, capacity};
use super::envelope::{Setbacks, Tier, buildable};
use super::fabric::Facing;
use super::lot::{Kind, Lot, Role, Side};
use super::rules::Rule;
use geo::{Area, LineString, MultiPolygon, Polygon};
use rustgis_data::overlay::{FillRule, OpType, Overlay as _};

/// What a lot is let have under one row of the rules table.
#[derive(Clone, Debug)]
pub struct Outcome<'r> {
    pub rule: &'r Rule,
    pub capacity: Capacity,
    /// The envelope, lowest tier first; empty where the rule sets no height.
    pub tiers: Vec<Tier>,
    /// The ground the yards leave.
    pub ground: MultiPolygon<f64>,
    /// The building height the yards are for, in metres.
    pub height: Option<f64>,
    /// The lot is smaller or narrower than the row asks, and built on as a lot of record.
    pub undersized: bool,
    /// A setback from the middle of a street whose width wasn't found was left out.
    pub width_unknown: bool,
}

/// The outcome with the most units, and the one with the most floor area; of equal ones the first.
pub fn most<'a, 'r>(outcomes: &'a [Outcome<'r>]) -> Option<(&'a Outcome<'r>, &'a Outcome<'r>)> {
    // No limit is more than any.
    let units = |o: &Outcome| o.capacity.units.unwrap_or(if o.capacity.units_limit == "none" { 0 } else { u64::MAX });
    let floor = |o: &Outcome| o.capacity.floor_area.unwrap_or(f64::INFINITY);
    let mut by_units = outcomes.first()?;
    let mut by_floor = by_units;
    for o in outcomes.iter().skip(1) {
        if units(o) > units(by_units) || (units(o) == units(by_units) && by_units.capacity.units.is_none() && o.capacity.units.is_some()) {
            by_units = o;
        }
        if floor(o) > floor(by_floor) * (1.0 + 1e-9) {
            by_floor = o;
        }
    }
    Some((by_units, by_floor))
}

/// How much narrower than its district asks a lot may measure, in metres (0.05 feet): what a parcel
/// map's own rounding makes of a lot platted at just that width.
const ROUNDING: f64 = 0.0152;

/// Why no row of the table could be applied.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// The district has no row, or none for a lot of this area.
    NoRule,
    /// The lot is on no street, so its yards can't be told apart.
    NoStreet,
    /// Smaller than every row asks.
    TooSmall,
    /// Narrower than every row it is large enough for asks.
    TooNarrow,
}

/// One lot, or the part of one in a district, to apply rules to.
pub struct Site<'a> {
    pub lot: &'a Lot,
    pub ground: Ground,
    /// The part of the lot in the district, where a district line splits it.
    pub part: Option<&'a MultiPolygon<f64>>,
    /// Whether the parcel of this number is in one of the districts of a list.
    pub beside: &'a dyn Fn(usize, usize, &[String]) -> bool,
}

/// The lot's outline with a vertex wherever what it faces changes, matching its sides.
fn outline(lot: &Lot) -> Polygon<f64> {
    let mut rings = lot.rings.iter().map(|r| {
        let mut c: Vec<_> = r.iter().map(|s| s.a).collect();
        c.extend(r.first().map(|s| s.a));
        LineString::new(c)
    });
    let outer = rings.next().unwrap_or_else(|| LineString::new(Vec::new()));
    Polygon::new(outer, rings.collect())
}

/// How much deeper each yard is above the step-back height.
#[derive(Clone, Copy, Default)]
struct Step {
    street: f64,
    side: f64,
    rear: f64,
}

impl Site<'_> {
    /// What the lot may have under each of `rules` it qualifies for, in their order, or why there
    /// is none.
    pub fn outcomes<'r>(&self, rules: impl Iterator<Item = &'r Rule>) -> Result<Vec<Outcome<'r>>, Refusal> {
        if self.lot.kind == Kind::NoStreet {
            return Err(Refusal::NoStreet);
        }
        let outline = outline(self.lot);
        let area = self.ground.lot;
        let mut out: Vec<Outcome<'r>> = Vec::new();
        let mut refusal = Refusal::NoRule;
        for rule in rules {
            // Areas and widths are good to about a part in a million; a lot drawn to the minimum meets it.
            let least = |have: f64, want: Option<f64>| want.is_none_or(|w| have >= w * (1.0 - 1e-6));
            if !least(area, rule.lot_from) || rule.lot_to.is_some_and(|t| area >= t * (1.0 - 1e-6)) {
                continue;
            }
            let large = least(area, rule.min_area);
            let wide = rule
                .min_width
                .is_none_or(|w| self.lot.wide(&outline, area, w - ROUNDING, rule.min_area.filter(|_| rule.width_front), rule.width_middle));
            if !(large && wide) && !rule.undersized {
                // The nearest to passing is the one to name.
                refusal = if large || refusal == Refusal::TooNarrow { Refusal::TooNarrow } else { Refusal::TooSmall };
                continue;
            }
            // A code's corner lot is no wider than so much: the ground past it is an interior lot's.
            let past = rule
                .rear_corner
                .and(rule.corner_width)
                .filter(|w| self.lot.kind == Kind::Corner && self.lot.width.is_some_and(|have| have > w * (1.0 + 1e-6)));
            let past = past.map(|w| self.past(&outline, w));
            let mut got = self.apply(rule, &outline, past.as_ref());
            got.undersized = !(large && wide);
            out.push(got);
        }
        if out.is_empty() { Err(refusal) } else { Ok(out) }
    }

    /// The heights to try, tallest first: the limit, and where the yards grow with the building
    /// each lower whole storey, since a lower building may hold more.
    fn heights(rule: &Rule) -> Vec<Option<f64>> {
        let story = rule.story_height.unwrap_or(STORY);
        let Some(most) = rule.height.or(rule.stories.map(|s| s * story)) else { return vec![None] };
        let mut out = vec![Some(most)];
        if rule.yards_grow() {
            let whole = (most / story * (1.0 + 1e-9)).floor().min(200.0) as u32;
            out.extend((1..=whole).rev().map(|k| f64::from(k) * story).filter(|h| *h < most - 1e-6).map(Some));
        }
        out
    }

    /// The most `rule` allows here, over the building heights and side yard arrangements it leaves open.
    fn apply<'r>(&self, rule: &'r Rule, outline: &Polygon<f64>, past: Option<&MultiPolygon<f64>>) -> Outcome<'r> {
        let mut best: Option<Outcome<'r>> = None;
        let mut tried: Vec<Setbacks> = Vec::new();
        for height in Self::heights(rule) {
            let h = height.unwrap_or(0.0);
            let (first, unknown) = self.yards(rule, h, false, Step::default());
            // Lower than a building the same yards already allow.
            if tried.contains(&first) {
                continue;
            }
            let mut ground = self.ground(rule, outline, &first, past);
            let mut swapped = false;
            let (second, _) = self.yards(rule, h, true, Step::default());
            if second != first {
                let other = self.ground(rule, outline, &second, past);
                // Rounding doesn't choose between two equal arrangements.
                if other.unsigned_area() > ground.unsigned_area() * (1.0 + 1e-6) {
                    (ground, swapped) = (other, true);
                }
            }
            tried.push(first);
            let mut tiers = Vec::new();
            if height.is_some() {
                match rule.step_height.filter(|s| *s < h) {
                    Some(at) => {
                        let step = Step { street: rule.step_front, side: rule.step_side, rear: rule.step_rear };
                        let (upper, _) = self.yards(rule, h, swapped, step);
                        tiers.push(Tier { area: ground.clone(), base: 0.0, top: at });
                        tiers.push(Tier { area: self.ground(rule, outline, &upper, past), base: at, top: h });
                    }
                    None => tiers.push(Tier { area: ground.clone(), base: 0.0, top: h }),
                }
            }
            let capacity = capacity(rule, self.ground, ground.unsigned_area(), height, &tiers);
            // No height allows more than the floor area ratio does.
            let full = capacity.floor_limit == "floor area ratio";
            let floor = |c: &Capacity| c.floor_area.unwrap_or(0.0);
            if best.as_ref().is_none_or(|b| floor(&capacity) > floor(&b.capacity) * (1.0 + 1e-9)) {
                best = Some(Outcome { rule, capacity, tiers, ground, height, undersized: false, width_unknown: unknown });
            }
            if full {
                break;
            }
        }
        best.unwrap_or_else(|| Outcome {
            rule,
            capacity: Capacity::default(),
            tiers: Vec::new(),
            ground: MultiPolygon::new(Vec::new()),
            height: None,
            undersized: false,
            width_unknown: false,
        })
    }

    /// The part of a corner lot more than `width` from the side streets that meet its front.
    fn past(&self, outline: &Polygon<f64>, width: f64) -> MultiPolygon<f64> {
        let from: Setbacks = self.lot.rings.iter().map(|r| r.iter().map(|s| if s.at_corner { width } else { 0.0 }).collect()).collect();
        buildable(outline, &from)
    }

    /// The ground `yards` leave, with an interior lot's rear yard in the part `past` a corner lot's
    /// width.
    fn ground(&self, rule: &Rule, outline: &Polygon<f64>, yards: &Setbacks, past: Option<&MultiPolygon<f64>>) -> MultiPolygon<f64> {
        let ground = buildable(outline, yards);
        let ground = match past.filter(|p| !p.0.is_empty()) {
            Some(past) => {
                let more = |s: &Side, y: f64| if s.role == Role::Rear { y.max(rule.rear) } else { y };
                let interior: Setbacks =
                    self.lot.rings.iter().zip(yards).map(|(r, y)| r.iter().zip(y).map(|(s, y)| more(s, *y)).collect()).collect();
                let lost = past.boolean_op_with_fill_rule(&buildable(outline, &interior), OpType::Difference, FillRule::NonZero);
                ground.boolean_op_with_fill_rule(&lost, OpType::Difference, FillRule::NonZero)
            }
            None => ground,
        };
        self.within(ground)
    }

    fn within(&self, ground: MultiPolygon<f64>) -> MultiPolygon<f64> {
        match self.part {
            Some(part) => ground.boolean_op_with_fill_rule(part, OpType::Intersection, FillRule::NonZero),
            None => ground,
        }
    }

    /// Each side's yard for a building `height` metres high, `step` further in; `swapped` puts the
    /// narrower of two uneven side yards on the right rather than the left, or on a corner lot on
    /// the lot line rather than the side street. Also whether a street's
    /// width was needed and not known.
    fn yards(&self, rule: &Rule, height: f64, swapped: bool, step: Step) -> (Setbacks, bool) {
        let corner = self.lot.kind == Kind::Corner;
        let mut unknown = false;
        let mut street = |yard: f64, half: Option<f64>| {
            let from_middle = rule.street_center.unwrap_or(0.0).max(rule.center_ratio.unwrap_or(0.0) * height);
            if from_middle <= 0.0 {
                return yard;
            }
            unknown |= half.is_none();
            half.map_or(yard, |h| yard.max(from_middle - h))
        };
        let grown = rule.growth.at(height);
        let one = rule.side_one.map_or(rule.side, |o| o.min(rule.side));
        let total = rule.sides_total.unwrap_or(0.0);
        // Beside a side street the street's yard is one of the two, and the deeper of them may be
        // either.
        let beside_street = if corner && swapped { total - one } else { 0.0 };
        let (left, right) = if corner {
            let other = rule.street_side.unwrap_or(rule.front);
            let side = if swapped { one } else { one.max(total - other) };
            (side, side)
        } else {
            let wide = rule.side.max(total - one);
            if swapped { (wide, one) } else { (one, wide) }
        };
        let rear = if corner { rule.rear_corner.unwrap_or(rule.rear) } else { rule.rear };
        let rear = if rule.growth.add > 0.0 { rear.max(rule.side + grown) } else { rear };
        let mut yard = |s: &Side, ring: usize, at: usize| {
            let half = match s.facing {
                Facing::Street(h) => h,
                _ => None,
            };
            let side = |base: f64| match rule.flag_side {
                Some(f) if s.past_stem => f.max(base),
                _ => base,
            };
            let (yard, more) = match s.role {
                Role::Front => (street(rule.front, half), step.street),
                Role::SideStreet => (street(rule.street_side.unwrap_or(rule.front), half).max(beside_street), step.street),
                Role::Rear => (rear, step.rear),
                _ if ring > 0 => (rule.side + grown, step.side),
                Role::Left => (side(left + grown), step.side),
                Role::Right => (side(right + grown), step.side),
            };
            let beside = match s.facing {
                Facing::Lot(_) if !rule.abutting.is_empty() && !matches!(s.role, Role::Front | Role::SideStreet) => {
                    (self.beside)(ring, at, &rule.abutting)
                }
                _ => false,
            };
            let yard = if beside { yard.max(rule.abutting_yard + rule.abutting_growth.at(height)) } else { yard };
            yard + more
        };
        let setbacks = self.lot.rings.iter().enumerate().map(|(k, r)| r.iter().enumerate().map(|(i, s)| yard(s, k, i)).collect()).collect();
        (setbacks, unknown)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::zoning::fabric::Piece;
    use crate::zoning::rules::Growth;
    use geo::Coord;

    const FT: f64 = 0.3048;
    const SF: f64 = FT * FT;

    /// A rectangular lot in feet, `streets` with their half widths by side number (0 is the south).
    fn rectangle(w: f64, d: f64, streets: &[(usize, f64)]) -> Lot {
        let c = [(0.0, 0.0), (w, 0.0), (w, d), (0.0, d)].map(|(x, y)| Coord { x: x * FT, y: y * FT });
        let pieces: Vec<Piece> = (0..4)
            .map(|i| Piece {
                a: c[i],
                b: c[(i + 1) % 4],
                facing: streets.iter().find(|s| s.0 == i).map_or(Facing::Lot(i as u32), |s| Facing::Street(Some(s.1 * FT))),
            })
            .collect();
        crate::zoning::lot::read(&[pieces], w * d * SF, Some(60.0 * FT))
    }
    fn apply<'r>(lot: &Lot, w: f64, d: f64, rules: &'r [Rule]) -> Result<Outcome<'r>, Refusal> {
        let area = w * d * SF;
        Site { lot, ground: Ground { lot: area, part: area }, part: None, beside: &|_, i, _| i == 1 }
            .outcomes(rules.iter())
            .map(|mut o| o.remove(0))
    }
    fn house() -> Rule {
        Rule {
            front: 25.0 * FT,
            side: 10.0 * FT,
            side_one: Some(8.0 * FT),
            sides_total: Some(18.0 * FT),
            rear: 25.0 * FT,
            rear_corner: Some(10.0 * FT),
            height: Some(35.0 * FT),
            max_units: Some(1.0),
            min_area: Some(6000.0 * SF),
            ..Rule::default()
        }
    }

    #[test]
    fn a_house_lot_keeps_what_its_yards_leave() {
        let rules = [house()];
        let got = apply(&rectangle(60.0, 100.0, &[(0, 25.0)]), 60.0, 100.0, &rules).unwrap();
        assert!((got.capacity.buildable / SF - 42.0 * 50.0).abs() < 1e-3, "{}", got.capacity.buildable / SF);
        // On a corner the street's yard is one side yard, and the rear yard is the corner's.
        let got = apply(&rectangle(100.0, 60.0, &[(0, 25.0), (1, 25.0)]), 100.0, 60.0, &rules).unwrap();
        assert!(
            (got.capacity.buildable / SF - (100.0 - 25.0 - 10.0) * (60.0 - 25.0 - 8.0)).abs() < 1e-3,
            "{}",
            got.capacity.buildable / SF
        );
    }

    #[test]
    fn past_a_corner_lots_width_the_rear_is_an_interior_lots() {
        let rules = [Rule { corner_width: Some(100.0 * FT), ..house() }];
        let wide = apply(&rectangle(100.0, 140.0, &[(0, 25.0), (1, 25.0)]), 100.0, 140.0, &rules).unwrap();
        // 100 feet wide is no wider than the code's corner lot.
        assert!(
            (wide.capacity.buildable / SF - (100.0 - 25.0 - 8.0) * (140.0 - 25.0 - 10.0)).abs() < 1e-3,
            "{}",
            wide.capacity.buildable / SF
        );
        let wide = apply(&rectangle(130.0, 140.0, &[(0, 25.0), (1, 25.0)]), 130.0, 140.0, &rules).unwrap();
        // From the side street 100 feet has the corner's 10-foot rear; the 22 feet left to the side yard 25.
        let expect = (130.0 - 25.0 - 8.0) * (140.0 - 25.0 - 10.0) - (130.0 - 100.0 - 8.0) * 15.0;
        assert!((wide.capacity.buildable / SF - expect).abs() < 0.5, "{} {expect}", wide.capacity.buildable / SF);
    }

    #[test]
    fn a_lot_too_small_is_refused_unless_it_may_be_a_lot_of_record() {
        let small = rectangle(50.0, 100.0, &[(0, 25.0)]);
        assert_eq!(apply(&small, 50.0, 100.0, &[house()]).unwrap_err(), Refusal::TooSmall);
        let rules = [Rule { undersized: true, ..house() }];
        assert!(apply(&small, 50.0, 100.0, &rules).unwrap().undersized);
        assert_eq!(apply(&rectangle(60.0, 100.0, &[]), 60.0, 100.0, &rules).unwrap_err(), Refusal::NoStreet);
    }

    /// Yards 50 feet from the street's middle, 10 feet at the sides and a foot more for each 2.5
    /// feet above 25: a 100-foot lot is worth its fourth storey, a 45-foot one isn't.
    #[test]
    fn a_wide_lot_goes_up_and_a_narrow_one_stays_low() {
        let rule = Rule {
            front: 25.0 * FT,
            street_center: Some(50.0 * FT),
            center_ratio: Some(0.5),
            side: 10.0 * FT,
            growth: Growth { above: 25.0 * FT, step: 2.5 * FT, add: FT },
            rear: 25.0 * FT,
            height: Some(40.0 * FT),
            area_per_unit: Some(1200.0 * SF),
            ..Rule::default()
        };
        let rules = [rule];
        let got = apply(&rectangle(100.0, 150.0, &[(0, 20.0)]), 100.0, 150.0, &rules).unwrap();
        // Front 50 - 20 = 30; at 40 feet the sides are 16 each.
        assert!((got.capacity.floor_area.unwrap() / SF - 4.0 * 68.0 * 95.0).abs() < 1e-2);
        assert_eq!((got.capacity.units, got.capacity.stories), (Some(12), Some(4)));
        let got = apply(&rectangle(45.0, 150.0, &[(0, 20.0)]), 45.0, 150.0, &rules).unwrap();
        // 4 x 13, 3 x 21 (sides 12), 2 x 25 feet of width.
        assert!((got.capacity.floor_area.unwrap() / SF - 3.0 * 21.0 * 95.0).abs() < 1e-2);
        assert_eq!(got.capacity.stories, Some(3));
    }

    #[test]
    fn a_side_beside_a_listed_district_has_that_yard() {
        let rules = [Rule {
            street_center: Some(40.0 * FT),
            abutting: vec!["R-6".into()],
            abutting_yard: 8.0 * FT,
            abutting_growth: Growth { above: 10.0 * FT, step: 10.0 * FT, add: 2.0 * FT },
            height: Some(45.0 * FT),
            far: Some(1.5),
            ..Rule::default()
        }];
        let got = apply(&rectangle(100.0, 100.0, &[(0, 30.0)]), 100.0, 100.0, &rules).unwrap();
        // 45 feet high: 8 + 2 x 4 beside parcel 1, on the east; 10 in front.
        assert!((got.capacity.buildable / SF - 84.0 * 90.0).abs() < 1e-3);
        assert_eq!(got.capacity.floor_limit, "floor area ratio");
    }

    #[test]
    fn a_split_lot_has_each_part_under_its_own_rules() {
        let lot = rectangle(60.0, 100.0, &[(0, 25.0)]);
        let half: MultiPolygon<f64> = geo::Rect::new(Coord { x: -1.0, y: -1.0 }, Coord { x: 70.0, y: 50.0 * FT }).to_polygon().into();
        let rules = [Rule { coverage: Some(0.3), ..house() }];
        let ground = Ground { lot: 6000.0 * SF, part: 3000.0 * SF };
        let got = Site { lot: &lot, ground, part: Some(&half), beside: &|_, _, _| false }.outcomes(rules.iter()).unwrap().remove(0);
        assert!((got.capacity.buildable / SF - 42.0 * 25.0).abs() < 1e-3 && (got.capacity.footprint / SF - 900.0).abs() < 1e-6);
    }
}
