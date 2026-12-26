//! The shadow an envelope casts on level ground, exactly: a tier's shadow is what its area sweeps
//! as it is moved from where its base's shadow falls to where its top's does, along the sun's
//! direction ([`super::sun::Sun::shadow_per_metre`]).

use super::envelope::Tier;
use geo::{Coord, LineString, MapCoords, MultiPolygon, Polygon};
use rustgis_data::overlay::union_all;

/// The ground the `tiers` shade, their own footprint included where a tier stands on the ground,
/// in the plane the tiers are in; `per_metre` is how far, along that plane's axes, a metre of
/// height throws its shadow.
pub fn cast(tiers: &[Tier], per_metre: (f64, f64)) -> MultiPolygon<f64> {
    let mut parts: Vec<Polygon<f64>> = Vec::new();
    for t in tiers.iter().filter(|t| t.top > t.base && t.base >= 0.0) {
        let from = Coord { x: per_metre.0 * t.base, y: per_metre.1 * t.base };
        let by = Coord { x: per_metre.0 * (t.top - t.base), y: per_metre.1 * (t.top - t.base) };
        for p in &t.area.0 {
            let low = p.map_coords(|c| c + from);
            let high = low.map_coords(|c| c + by);
            for ring in std::iter::once(low.exterior()).chain(low.interiors()) {
                for side in ring.0.windows(2) {
                    let &[a, b] = side else { continue };
                    // A side along the light sweeps no ground.
                    if ((b.x - a.x) * by.y - (b.y - a.y) * by.x).abs() > 1e-12 {
                        parts.push(Polygon::new(LineString::new(vec![a, b, b + by, a + by]), Vec::new()));
                    }
                }
            }
            parts.push(low);
            parts.push(high);
        }
    }
    union_all(&parts)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::zoning::sun::{Day, position};
    use geo::{Area, Contains, Point, polygon};

    fn square(x: f64, y: f64, w: f64) -> MultiPolygon<f64> {
        MultiPolygon::new(vec![polygon![(x: x, y: y), (x: x + w, y: y), (x: x + w, y: y + w), (x: x, y: y + w)]])
    }

    /// A box's shadow is its base plus the base's width across the light times the shadow's length.
    #[test]
    fn a_boxs_shadow_has_the_area_it_must() {
        let sun = position(-90.05, 35.15, Day { year: 2026, month: 12, day: 21 }, 15.0, -6.0);
        let per = sun.shadow_per_metre().unwrap();
        let got = cast(&[Tier { area: square(0.0, 0.0, 10.0), base: 0.0, top: 12.0 }], per);
        let want = 100.0 + 12.0 * 10.0 * (per.0.abs() + per.1.abs());
        assert!((got.unsigned_area() - want).abs() < 1e-4, "{} {want}", got.unsigned_area());
        assert_eq!(got.0.len(), 1);
    }

    #[test]
    fn a_raised_tier_leaves_the_ground_beneath_lit_and_a_court_is_shaded_as_far_as_the_light_reaches() {
        let raised = cast(&[Tier { area: square(0.0, 0.0, 10.0), base: 20.0, top: 21.0 }], (1.0, 0.0));
        assert!(!raised.contains(&Point::new(5.0, 5.0)) && raised.contains(&Point::new(25.0, 5.0)));
        assert!((raised.unsigned_area() - 110.0).abs() < 1e-6);
        let court = MultiPolygon::new(vec![polygon![
            exterior: [(x: 0.0, y: 0.0), (x: 30.0, y: 0.0), (x: 30.0, y: 30.0), (x: 0.0, y: 30.0)],
            interiors: [[(x: 10.0, y: 10.0), (x: 20.0, y: 10.0), (x: 20.0, y: 20.0), (x: 10.0, y: 20.0)]]
        ]]);
        let got = cast(&[Tier { area: court, base: 0.0, top: 4.0 }], (1.0, 0.0));
        assert!(got.contains(&Point::new(13.0, 15.0)) && !got.contains(&Point::new(15.0, 15.0)));
    }
}
