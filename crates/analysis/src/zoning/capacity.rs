//! How much a rule allows on a lot: the floor area and units under every limit it sets, with the
//! limit that binds.

use super::envelope::{Tier, volume};
use super::rules::Rule;
use geo::Area;

/// The height taken for a storey where neither the rule nor the run gives one: 10 feet.
pub const STORY: f64 = 3.048;

/// What a rule allows on one lot.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Capacity {
    /// Ground the yards leave, m².
    pub buildable: f64,
    /// Ground buildings may cover: the buildable area under the coverage limit, m².
    pub footprint: f64,
    pub stories: Option<u32>,
    /// Floor area allowed, m²; `None` where the rule limits neither height nor floor area.
    pub floor_area: Option<f64>,
    /// `None` where the rule sets no limit on units.
    pub units: Option<u64>,
    pub volume: Option<f64>,
    /// The limits that set the floor area and the units.
    pub floor_limit: &'static str,
    pub units_limit: &'static str,
}

/// A count that a rounding error just below a whole number doesn't lose one of.
fn whole(v: f64) -> u64 {
    // Lot areas are good to about 1e-9 of themselves; one unit in a million is far past that.
    (v * (1.0 + 1e-9) + 1e-9).floor().clamp(0.0, 1e15) as u64
}

/// The part of a lot a rule is for.
#[derive(Clone, Copy, Debug)]
pub struct Ground {
    /// The whole lot's area, m².
    pub lot: f64,
    /// The area of the lot in the rule's district: all of it but for a lot a district line splits.
    pub part: f64,
}

/// The capacity of `ground` under `rule` with a building `height` metres high (`None` where the
/// rule sets no height) whose envelope is `tiers`; `buildable` is the ground its yards leave.
pub fn capacity(rule: &Rule, ground: Ground, buildable: f64, height: Option<f64>, tiers: &[Tier]) -> Capacity {
    let story = rule.story_height.unwrap_or(STORY);
    let by_height = height.map(|h| whole(h / story));
    let by_count = rule.stories.map(whole);
    let stories = match (by_height, by_count) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
    .map(|s| s.min(1000) as u32);
    // The share of the lot that may be covered is the lot's, and a part has its share of that. A
    // limit in ground is on a building, whatever part it stands on.
    let share = if ground.lot > 0.0 { ground.part / ground.lot } else { 0.0 };
    let covered = rule.coverage.map(|c| match rule.coverage_lot.filter(|l| *l > ground.lot) {
        // A lot smaller than the standard one may cover what the standard one may: a limit in ground.
        Some(standard) => c * standard,
        None => c * ground.lot * share,
    });
    let covered = match (covered, rule.max_footprint) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    };
    let lot_area = ground.part;
    let footprint = covered.map_or(buildable, |c| c.min(buildable));
    let mut out = Capacity { buildable, footprint, stories, ..Capacity::default() };
    out.volume = height.is_some().then(|| volume(tiers));

    // Each storey takes what the envelope leaves at its ceiling, under the coverage limit.
    let stacked = stories.map(|n| {
        (0..n)
            .map(|i| {
                let ceiling = f64::from(i + 1) * story - 1e-6;
                let area = tiers.iter().find(|t| ceiling <= t.top).map_or(0.0, |t| t.area.unsigned_area());
                covered.map_or(area, |c| c.min(area))
            })
            .sum::<f64>()
    });
    let by_ratio = rule.far.map(|f| f * lot_area);
    (out.floor_area, out.floor_limit) = match (stacked, by_ratio) {
        _ if buildable <= 0.0 => (Some(0.0), "setbacks"),
        (Some(s), Some(r)) if r <= s => (Some(r), "floor area ratio"),
        (None, Some(r)) => (Some(r), "floor area ratio"),
        (Some(s), _) => (Some(s), if covered.is_some_and(|c| c < buildable) { "lot coverage and height" } else { "setbacks and height" }),
        (None, None) => (None, "none"),
    };

    // The least of the limits on units; of equal ones, the first here.
    let limits = [
        (rule.max_units.map(whole), "units per lot"),
        (rule.density.map(|d| whole(d * lot_area)), "density"),
        (rule.area_per_unit.map(|a| whole(lot_area / a)), "lot area per unit"),
        (rule.unit_size.zip(out.floor_area).map(|(size, area)| whole(area / size)), "floor area"),
    ];
    for (limit, name) in limits {
        if let Some(n) = limit
            && out.units.is_none_or(|u| n < u)
        {
            (out.units, out.units_limit) = (Some(n), name);
        }
    }
    if out.units.is_none() {
        // A kind of building the code says dwellings may be in without a limit, or one it says nothing of.
        out.units_limit = if rule.any_units { "no limit" } else { "none" };
    } else if buildable <= 0.0 {
        (out.units, out.units_limit) = (Some(0), "setbacks");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use geo::{MultiPolygon, polygon};

    const SF: f64 = 0.3048 * 0.3048;
    const FT: f64 = 0.3048;

    fn slab(w: f64, d: f64, top: f64) -> Vec<Tier> {
        let area = MultiPolygon::new(vec![polygon![(x: 0.0, y: 0.0), (x: w * FT, y: 0.0), (x: w * FT, y: d * FT), (x: 0.0, y: d * FT)]]);
        vec![Tier { area, base: 0.0, top: top * FT }]
    }
    fn on(lot: f64) -> Ground {
        Ground { lot: lot * SF, part: lot * SF }
    }

    /// 60 by 100 feet with 25-foot front and rear yards and side yards of 8 and 10: 42 by 50 feet
    /// of buildable ground, 30% of 6,000 sf covered, three storeys of ten feet under 35.
    #[test]
    fn a_house_lot_is_held_by_its_coverage() {
        let rule = Rule {
            height: Some(35.0 * FT),
            coverage: Some(0.3),
            max_units: Some(1.0),
            max_footprint: Some(2520.0 * SF),
            ..Rule::default()
        };
        let c = capacity(&rule, on(6000.0), 2100.0 * SF, rule.height, &slab(42.0, 50.0, 35.0));
        assert!((c.footprint / SF - 1800.0).abs() < 1e-6 && (c.floor_area.unwrap() / SF - 5400.0).abs() < 1e-6);
        assert_eq!((c.units, c.units_limit, c.floor_limit), (Some(1), "units per lot", "lot coverage and height"));
        assert!((c.volume.unwrap() / (FT * SF) - 73500.0).abs() < 1e-3);
        // A smaller lot of record is allowed the coverage of a full one.
        let small = Rule { coverage_lot: Some(6000.0 * SF), ..rule };
        let c = capacity(&small, on(5000.0), 1700.0 * SF, small.height, &slab(34.0, 50.0, 35.0));
        assert!((c.footprint / SF - 1700.0).abs() < 1e-6);
        assert_eq!(c.floor_limit, "setbacks and height");
    }

    #[test]
    fn the_least_limit_binds_and_is_named() {
        let rule = Rule {
            height: Some(45.0 * FT),
            far: Some(1.5),
            density: Some(20.0 / crate::zoning::rules::ACRE),
            area_per_unit: Some(1800.0 * SF),
            ..Rule::default()
        };
        let c = capacity(&rule, on(18000.0), 18000.0 * SF, rule.height, &slab(180.0, 100.0, 45.0));
        assert!((c.floor_area.unwrap() / SF - 27000.0).abs() < 1e-6);
        assert_eq!((c.floor_limit, c.units, c.units_limit), ("floor area ratio", Some(8), "density"));
        let c = capacity(&rule, on(18000.0), 0.0, rule.height, &[]);
        assert_eq!((c.floor_area, c.units, c.units_limit), (Some(0.0), Some(0), "setbacks"));
        let free = capacity(&Rule::default(), on(18000.0), 100.0, None, &[]);
        assert_eq!((free.floor_area, free.units, free.volume), (None, None, None));
    }
}
