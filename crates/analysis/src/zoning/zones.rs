//! The zoning district a lot is in, or the districts that split it, from a layer of districts.

use super::envelope::buildable;
use super::frame::Frame;
use super::grid::{Grid, Shape};
use geo::{
    Area, BoundingRect, Centroid, Contains, Coord, Distance, Euclidean, InteriorPoint, LineString, MapCoords, MultiPolygon, Polygon, Rect,
};
use rustgis_data::Geometry;
use rustgis_data::overlay::{FillRule, OpType, Overlay as _};

/// A district line this near a lot line, in metres, is the lot line (10 feet, as codes that say so
/// have it): a strip of another district narrower than it is the maps' disagreement.
pub const STRIP: f64 = 10.0 * 0.3048;
/// Districts are cut into pieces of at most about this many vertices, so a lot is compared with
/// the part of a district around it.
const PIECE: usize = 64;

struct Piece {
    district: u32,
    area: Polygon<f64>,
    bounds: Rect<f64>,
}

pub struct Zones {
    pieces: Vec<Piece>,
    grid: Grid,
}

/// The districts a lot is in.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Zoned {
    /// None.
    #[default]
    Nowhere,
    /// All of it in one.
    Whole(u32),
    /// Split by a district line: each district once with its part, in the lot's plane.
    Split(Vec<(u32, MultiPolygon<f64>)>),
}

impl Zoned {
    /// The district that has the most of the lot.
    pub fn main(&self) -> Option<u32> {
        match self {
            Zoned::Nowhere => None,
            Zoned::Whole(d) => Some(*d),
            Zoned::Split(parts) => {
                let mut best: Option<(u32, f64)> = None;
                for (d, p) in parts {
                    let a = p.unsigned_area();
                    if best.is_none_or(|(_, b)| a > b) {
                        best = Some((*d, a));
                    }
                }
                best.map(|(d, _)| d)
            }
        }
    }
}

/// Rings of the layer as `geo` polygons in the layer's own coordinates.
pub fn polygons(g: &Geometry) -> Vec<Polygon<f64>> {
    let Geometry::Polygon(polys) = g else { return Vec::new() };
    let ring =
        |r: &Vec<rustgis_data::Coord>| LineString::new(r.iter().filter(|c| c.is_finite()).map(|c| Coord { x: c.x, y: c.y }).collect());
    polys
        .iter()
        .filter_map(|rings| {
            let outer = rings.first().filter(|r| r.len() >= 3)?;
            Some(Polygon::new(ring(outer), rings.iter().skip(1).filter(|r| r.len() >= 3).map(ring).collect()))
        })
        .collect()
}

fn vertices(p: &Polygon<f64>) -> usize {
    p.exterior().0.len() + p.interiors().iter().map(|r| r.0.len()).sum::<usize>()
}

impl Zones {
    /// The districts of a layer: each feature's geometry with its district's number. `stop` ends
    /// the work with its error between features.
    pub fn new<'a, E>(
        features: impl Iterator<Item = (u32, &'a Geometry)>,
        frame: &Frame,
        mut stop: impl FnMut() -> Result<(), E>,
    ) -> Result<Zones, E> {
        let mut pieces = Vec::new();
        for (district, g) in features {
            stop()?;
            for p in polygons(g) {
                cut(district, p, 24, &mut pieces, &mut stop)?;
            }
        }
        let cell = frame.scale().map(|s| 200.0 / s);
        let grid = Grid::new(pieces.len(), Shape::Box, cell, |i| {
            pieces.get(i).map_or(([f64::NAN; 2], [f64::NAN; 2]), |p: &Piece| (p.bounds.min().x_y().into(), p.bounds.max().x_y().into()))
        });
        Ok(Zones { pieces, grid })
    }

    /// The district a place in `frame`'s plane is in.
    pub fn at(&self, place: Coord<f64>, frame: &Frame, found: &mut Vec<u32>) -> Option<u32> {
        let back = frame.back(place);
        self.grid.near(back, back, [0.0; 2], Shape::Box, found);
        let at = Coord { x: back[0], y: back[1] };
        found.iter().filter_map(|&i| self.pieces.get(i as usize)).find(|p| p.area.contains(&at)).map(|p| p.district)
    }

    /// The districts of `lot`, in `frame`'s plane.
    pub fn of(&self, lot: &Polygon<f64>, frame: &Frame, found: &mut Vec<u32>) -> Zoned {
        let Some(b) = lot.bounding_rect() else { return Zoned::Nowhere };
        self.grid.near(frame.back(b.min()), frame.back(b.max()), [0.0; 2], Shape::Box, found);
        let to_plane = |p: &Polygon<f64>| p.map_coords(|c| frame.to([c.x, c.y]));
        let near: Vec<(u32, &Piece, Rect<f64>)> = found
            .iter()
            .filter_map(|&i| self.pieces.get(i as usize))
            .map(|p| {
                let r = Rect::new(frame.to(p.bounds.min().x_y().into()), frame.to(p.bounds.max().x_y().into()));
                (p.district, p, r)
            })
            .filter(|(_, _, r)| r.min().x <= b.max().x && r.max().x >= b.min().x && r.min().y <= b.max().y && r.max().y >= b.min().y)
            .collect();
        let Some(&(first, ..)) = near.first() else { return Zoned::Nowhere };
        if near.iter().all(|(d, ..)| *d == first) {
            // One district near: the lot is in it where its middle is.
            let inside = lot.interior_point().is_some_and(|at| near.iter().any(|(_, p, _)| to_plane(&p.area).contains(&at)));
            return if inside { Zoned::Whole(first) } else { Zoned::Nowhere };
        }
        let mut districts: Vec<u32> = near.iter().map(|(d, ..)| *d).collect();
        districts.sort_unstable();
        districts.dedup();
        let mut parts: Vec<(u32, MultiPolygon<f64>)> = Vec::new();
        for d in districts {
            let whole = MultiPolygon::new(near.iter().filter(|n| n.0 == d).map(|n| to_plane(&n.1.area)).collect());
            let part = lot.boolean_op_with_fill_rule(&whole, OpType::Intersection, FillRule::NonZero);
            // Shrunk by half a strip from every side, a strip is gone.
            let kept: Vec<Polygon<f64>> = part.0.into_iter().filter(|p| !strip(p)).collect();
            if !kept.is_empty() {
                parts.push((d, MultiPolygon::new(kept)));
            }
        }
        match parts.as_slice() {
            // A lot narrower than a strip is in the district of its middle.
            [] => {
                let at = lot.interior_point();
                let inside = |p: &Polygon<f64>| at.is_some_and(|at| to_plane(p).contains(&at));
                near.iter().find(|(_, p, _)| inside(&p.area)).map_or(Zoned::Nowhere, |(d, ..)| Zoned::Whole(*d))
            }
            [(d, _)] => Zoned::Whole(*d),
            _ => Zoned::Split(parts),
        }
    }
}

/// Whether `p` is nowhere as wide as [`STRIP`]: shrunk by half of that from every side, it is gone.
fn strip(p: &Polygon<f64>) -> bool {
    let sides = || std::iter::once(p.exterior()).chain(p.interiors());
    // A place that far from every side settles it, and most parts have one near their middle.
    let clear = |c: Coord<f64>| {
        p.contains(&c) && sides().flat_map(|r| r.lines()).all(|l| Euclidean.distance(&l, &geo::Point(c)) > STRIP * 0.5 + 1e-3)
    };
    if p.centroid().into_iter().chain(p.interior_point()).any(|c| clear(c.0)) {
        return false;
    }
    let half: Vec<Vec<f64>> = sides().map(|r| vec![STRIP * 0.5; r.0.len().saturating_sub(1)]).collect();
    buildable(p, &half).0.is_empty()
}

/// Cuts `p` in halves until each has few vertices.
fn cut<E>(district: u32, p: Polygon<f64>, depth: usize, out: &mut Vec<Piece>, stop: &mut impl FnMut() -> Result<(), E>) -> Result<(), E> {
    let Some(bounds) = p.bounding_rect() else { return Ok(()) };
    if vertices(&p) <= PIECE || depth == 0 {
        out.push(Piece { district, area: p, bounds });
        return Ok(());
    }
    stop()?;
    let (lo, hi) = (bounds.min(), bounds.max());
    let halves = if bounds.width() > bounds.height() {
        let x = (lo.x + hi.x) * 0.5;
        [Rect::new(lo, Coord { x, y: hi.y }), Rect::new(Coord { x, y: lo.y }, hi)]
    } else {
        let y = (lo.y + hi.y) * 0.5;
        [Rect::new(lo, Coord { x: hi.x, y }), Rect::new(Coord { x: lo.x, y }, hi)]
    };
    for half in halves {
        for q in p.boolean_op_with_fill_rule(&half.to_polygon(), OpType::Intersection, FillRule::EvenOdd) {
            cut(district, q, depth - 1, out, stop)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustgis_data::Coord as C;

    fn rectangle(x0: f64, y0: f64, x1: f64, y1: f64) -> Geometry {
        Geometry::Polygon(vec![vec![vec![C::new(x0, y0), C::new(x1, y0), C::new(x1, y1), C::new(x0, y1), C::new(x0, y0)]]])
    }
    fn lot(x0: f64, y0: f64, x1: f64, y1: f64) -> Polygon<f64> {
        Rect::new(Coord { x: x0, y: y0 }, Coord { x: x1, y: y1 }).to_polygon()
    }

    #[test]
    fn a_lot_is_whole_in_a_district_split_between_two_or_in_none() {
        // A round district of many vertices beside a square one.
        let round: Vec<C> = (0..=2000)
            .map(|i| (i as f64 * std::f64::consts::TAU / 2000.0).sin_cos())
            .map(|(s, c)| C::new(1000.0 * c - 1000.0, 1000.0 * s))
            .collect();
        let layer = [(7, Geometry::Polygon(vec![vec![round]])), (3, rectangle(0.0, -1000.0, 500.0, 1000.0))];
        let frame = Frame::plane(0.0, 0.0, 1.0);
        let zones = Zones::new(layer.iter().map(|(d, g)| (*d, g)), &frame, || Ok::<_, String>(())).unwrap();
        assert!(zones.pieces.len() > 20);
        let mut found = Vec::new();
        let mut of = |p: &Polygon<f64>| zones.of(p, &frame, &mut found);
        assert_eq!(of(&lot(-800.0, 0.0, -700.0, 100.0)), Zoned::Whole(7));
        assert_eq!(of(&lot(100.0, 0.0, 130.0, 40.0)), Zoned::Whole(3));
        // Two metres past the line is the line.
        assert_eq!(of(&lot(-2.0, -10.0, 30.0, 10.0)), Zoned::Whole(3));
        assert_eq!(of(&lot(900.0, 0.0, 930.0, 40.0)), Zoned::Nowhere);
        let Zoned::Split(parts) = of(&lot(-30.0, -10.0, 20.0, 10.0)) else { panic!("not split") };
        assert_eq!(parts.iter().map(|p| p.0).collect::<Vec<_>>(), [3, 7]);
        assert!((parts[0].1.unsigned_area() - 400.0).abs() < 1e-3 && (parts[1].1.unsigned_area() - 600.0).abs() < 2.0);
    }
}
