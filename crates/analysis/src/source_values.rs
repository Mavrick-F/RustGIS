//! Recover the ordinates of an output from the source paths that pass through it.

use crate::extent_index::ExtentIndex;
use crate::heights::{self, Taken};
use rustgis_data::loss::{LossCode, LossMessage};
use rustgis_data::{Coord, Dataset, Geometry, HowMany, RowRef, Zm};
use rustgis_geom::Extent;
use std::{borrow::Cow, cmp::Ordering};

pub(crate) fn same_vertical(a: &Dataset, b: &Dataset) -> bool {
    let (Some(left), Some(right)) = (&a.crs_block, &b.crs_block) else { return false };
    if left.is_unknown() || right.is_unknown() {
        return false;
    }
    if left.is_ellipsoidal() && right.is_ellipsoidal() {
        return crate::same_ellipsoid(a.held_in, b.held_in);
    }
    left.same_system(right)
}

pub(crate) fn has_values(layer: &Dataset) -> bool {
    let count = layer.features.layer_zm();
    count.z != HowMany::None || count.m != HowMany::None
}

fn parts(geometry: &Geometry, mut visit: impl FnMut(&[Coord], bool) -> Result<(), String>) -> Result<(), String> {
    match geometry {
        Geometry::Point(c) => visit(std::slice::from_ref(c), false)?,
        Geometry::MultiPoint(points) => {
            for point in points {
                visit(std::slice::from_ref(point), false)?;
            }
        }
        Geometry::Line(lines) => {
            for line in lines {
                visit(line, false)?;
            }
        }
        Geometry::Polygon(polygons) => {
            for ring in polygons.iter().flatten() {
                visit(ring, true)?;
            }
        }
    }
    Ok(())
}

/// The previous and next positions of a path vertex, including directions around its closure.
fn adjacent(part: &[Coord], i: usize, ring: bool) -> ([Option<usize>; 2], bool) {
    let closed = ring && part.first() == part.last();
    let previous = i.checked_sub(1).or_else(|| if ring { part.len().checked_sub(if closed { 2 } else { 1 }) } else { None });
    let next = part.get(i + 1).map(|_| i + 1);
    let closes = closed && next.is_none();
    let next = next.or_else(|| {
        let first = usize::from(closed);
        (ring && first < part.len()).then_some(first)
    });
    ([previous, next], closes)
}

struct Vertex {
    at: Coord,
    adjacent: [Option<usize>; 2],
    values: [f64; 2],
    dimensions: [bool; 2],
    source: usize,
    ring: bool,
    closes: bool,
}

impl Vertex {
    fn edge_end<'a>(&self, vertices: &'a [Self]) -> Option<&'a Self> {
        let [_, next] = self.adjacent;
        (!self.closes).then_some(next).flatten().and_then(|i| vertices.get(i)).filter(|end| end.at.is_finite())
    }

    fn extent(&self, vertices: &[Self]) -> Extent {
        Extent::from_points(self.at, self.edge_end(vertices).map_or(self.at, |next| next.at))
    }

    fn directions(&self, vertices: &[Self]) -> [Option<Coord>; 2] {
        self.adjacent.map(|n| n.and_then(|n| vertices.get(n)).map(|v| v.at).filter(|p| p.is_finite() && *p != self.at))
    }

    fn has_coincident_difference(&self, vertices: &[Self]) -> bool {
        self.adjacent.into_iter().flatten().filter_map(|n| vertices.get(n)).any(|other| {
            self.at == other.at && self.values.into_iter().zip(other.values).any(|(a, b)| a.is_finite() && b.is_finite() && a != b)
        })
    }
}

struct Source {
    vertices: Vec<Vertex>,
    index: ExtentIndex,
}

impl Source {
    fn add(
        vertices: &mut Vec<Vertex>,
        geometry: &Geometry,
        ordinates: [Option<&[f64]>; 2],
        project: impl Fn(Coord) -> Coord,
        tool: &str,
    ) -> Result<(), String> {
        let source = vertices.len();
        let dimensions = ordinates.map(|list| list.is_some());
        vertices.try_reserve(geometry.coord_count()).map_err(|e| heights::no_memory(tool, &e))?;
        parts(geometry, |part, ring| {
            let start = vertices.len();
            for (i, &coord) in part.iter().enumerate() {
                if i.is_multiple_of(4096) {
                    crate::control::check()?;
                }
                let (adjacent, closes) = adjacent(part, i, ring);
                let values = ordinates.map(|list| list.and_then(|v| v.get(start + i - source)).copied().unwrap_or(f64::NAN));
                vertices.push(Vertex {
                    at: project(coord),
                    adjacent: adjacent.map(|i| i.map(|i| start + i)),
                    ring,
                    closes,
                    values,
                    dimensions,
                    source,
                });
            }
            Ok(())
        })
    }

    fn indexed(vertices: Vec<Vertex>, tool: &str) -> Result<Self, String> {
        let index = ExtentIndex::build(
            vertices.iter().map(|v| if v.at.is_finite() { v.extent(&vertices) } else { Extent::EMPTY }),
            false,
            crate::control::check,
        )?;
        if index.cell_size().is_none() && vertices.len() > 32 {
            return Err(format!(
                "{tool}: not enough scratch memory to index source vertices for heights and measures; use fewer input features or split a large one"
            ));
        }
        Ok(Self { vertices, index })
    }

    fn locate(
        &self,
        at: Coord,
        neighbors: [Option<Coord>; 2],
        coincident: bool,
        within: f64,
        candidates: &mut Vec<usize>,
    ) -> Result<Placed, String> {
        let query = Extent::new(at.x - within, at.y - within, at.x + within, at.y + within);
        self.index.checked_candidates_into(&query, candidates)?;
        let mut placed = Placed::default();
        let mut best: Option<Match> = None;
        let mut source = 0;
        for (k, &id) in candidates.iter().enumerate() {
            if k.is_multiple_of(4096) {
                crate::control::check()?;
            }
            let Some(v) = self.vertices.get(id).filter(|v| v.at.is_finite()) else { continue };
            let d = distance(v.at, at);
            let matched = if d <= within {
                let along = path_alignment(at, neighbors, v.at, v.directions(&self.vertices), v.ring);
                let coincident_loss = !coincident && v.has_coincident_difference(&self.vertices);
                Match {
                    vertex: true,
                    vertex_dimensions: v.dimensions,
                    along,
                    distance: d,
                    values: v.values,
                    between: false,
                    coincident_loss,
                }
            } else {
                let Some(end) = v.edge_end(&self.vertices) else { continue };
                let b = end.at;
                let Some((d, t)) = on_edge(v.at, b, at, within) else { continue };
                let [a_z, a_m] = v.values;
                let [b_z, b_m] = end.values;
                let blend = |a: f64, b: f64| a * (1.0 - t) + b * t;
                let along = path_alignment(at, neighbors, at, [Some(v.at), Some(b)], v.ring);
                Match {
                    vertex: false,
                    vertex_dimensions: [false; 2],
                    along,
                    distance: d,
                    values: [blend(a_z, b_z), blend(a_m, b_m)],
                    between: true,
                    coincident_loss: false,
                }
            };
            if source != v.source {
                placed.add(best.take());
                source = v.source;
            }
            if best.as_ref().is_none_or(|best| matched.cmp(best).is_gt()) {
                best = Some(matched);
            }
        }
        placed.add(best);
        Ok(placed)
    }
}

struct Placed {
    values: [f64; 2],
    between: bool,
    vertex_dimensions: [bool; 2],
    coincident_loss: bool,
}

impl Default for Placed {
    fn default() -> Self {
        Self { values: [f64::NAN; 2], between: false, vertex_dimensions: [false; 2], coincident_loss: false }
    }
}

impl Placed {
    fn add(&mut self, found: Option<Match>) {
        let Some(found) = found else { return };
        self.coincident_loss |= found.coincident_loss;
        for (dimension, matched) in self.vertex_dimensions.iter_mut().zip(found.vertex_dimensions) {
            *dimension |= matched;
        }
        for (slot, value) in self.values.iter_mut().zip(found.values) {
            if slot.is_nan() && value.is_finite() {
                *slot = value;
                self.between |= found.between;
            }
        }
    }
}

struct Match {
    vertex: bool,
    vertex_dimensions: [bool; 2],
    along: f64,
    distance: f64,
    values: [f64; 2],
    between: bool,
    coincident_loss: bool,
}

impl Match {
    fn cmp(&self, other: &Self) -> Ordering {
        self.vertex
            .cmp(&other.vertex)
            .then_with(|| (self.distance == 0.0).cmp(&(other.distance == 0.0)))
            .then_with(|| self.along.total_cmp(&other.along))
            .then_with(|| other.distance.total_cmp(&self.distance))
    }
}

fn distance(a: Coord, b: Coord) -> f64 {
    (a.x - b.x).hypot(a.y - b.y)
}

/// Match incoming and outgoing directions as a pair. Lines keep their traversal direction;
/// an overlay can wind a ring the other way.
fn path_alignment(at: Coord, neighbors: [Option<Coord>; 2], source: Coord, ends: [Option<Coord>; 2], ring: bool) -> f64 {
    let score =
        |ends: [Option<Coord>; 2]| neighbors.into_iter().zip(ends).filter_map(|(n, e)| Some(alignment(source, e?, at, n?))).sum::<f64>();
    let forward = score(ends);
    if ring { forward.max(score([ends[1], ends[0]])) } else { forward }
}

fn alignment(a: Coord, b: Coord, p: Coord, n: Coord) -> f64 {
    let ab = distance(a, b);
    let pn = distance(p, n);
    if ab == 0.0 || pn == 0.0 {
        return 0.0;
    }
    ((b.x - a.x) / ab * ((n.x - p.x) / pn) + (b.y - a.y) / ab * ((n.y - p.y) / pn)).max(0.0)
}

fn on_edge(a: Coord, b: Coord, p: Coord, within: f64) -> Option<(f64, f64)> {
    let length = distance(a, b);
    if length == 0.0 {
        return None;
    }
    let t = ((p.x - a.x) * ((b.x - a.x) / length) + (p.y - a.y) * ((b.y - a.y) / length)) / length;
    if !(0.0 < t && t < 1.0) {
        return None;
    }
    let q = Coord::new(a.x + t * (b.x - a.x), a.y + t * (b.y - a.y));
    let d = distance(p, q);
    (d <= within).then_some((d, t))
}

fn overlay_tolerance(domain: Extent) -> f64 {
    let corners = [(domain.min_x, domain.min_y), (domain.max_x, domain.max_y)];
    let step_of = |e: Extent| rustgis_data::overlay::grid_step([(e.min_x, e.min_y), (e.max_x, e.max_y)].into_iter());
    step_of(domain).map_or(0.0, |step| {
        let grid = step.max(step_of(domain.padded(0.0, step)).unwrap_or(step)) * std::f64::consts::SQRT_2;
        // A tiny cut far from the origin can have a grid finer than the numbers that hold
        // its coordinates. Allow for rounding during the cut and when testing the edge.
        let magnitude = corners.into_iter().map(|(x, y)| x.abs().max(y.abs())).fold(0.0, f64::max);
        grid.max(4.0 * f64::EPSILON * magnitude)
    })
}

#[derive(Default)]
pub(crate) struct Notices {
    interpolated: usize,
    missing: usize,
    coincident: usize,
}

impl Notices {
    pub(crate) fn losses(&self, tool: &str) -> impl Iterator<Item = LossMessage> {
        [
            (self.interpolated > 0).then(|| LossMessage {
                code: LossCode::ApproximatedZm,
                text: format!("{tool}: {} point(s) have heights or measures interpolated along source edges", self.interpolated),
            }),
            self.dropped(tool),
        ]
        .into_iter()
        .flatten()
    }

    fn dropped(&self, tool: &str) -> Option<LossMessage> {
        let missing = (self.missing > 0)
            .then(|| format!("{} point(s) have a missing height or measure because the source edges could not supply it", self.missing));
        let coincident = (self.coincident > 0)
            .then(|| format!("{} point(s) lost a height or measure where coincident source vertices disagreed", self.coincident));
        let text = missing.into_iter().chain(coincident).collect::<Vec<_>>();
        (!text.is_empty()).then(|| LossMessage { code: LossCode::DroppedZm, text: format!("{tool}: {}", text.join("; ")) })
    }

    /// Sources are in precedence order. The first candidate providing an ordinate wins.
    /// `domain` is the bounds of the overlay in its working plane.
    pub(crate) fn restore<'a>(
        &mut self,
        made: &Geometry,
        rows: impl Iterator<Item = RowRef<'a>>,
        domain: Extent,
        tool: &str,
    ) -> Result<Option<Zm>, String> {
        self.restore_in(made, rows, domain, crate::convert::to_plane, tool)
    }

    pub(crate) fn restore_in<'a>(
        &mut self,
        made: &Geometry,
        rows: impl Iterator<Item = RowRef<'a>>,
        domain: Extent,
        project: impl Fn(Coord) -> Coord,
        tool: &str,
    ) -> Result<Option<Zm>, String> {
        let mut vertices = Vec::new();
        let mut reserved = 0usize;
        let mut limit = None;
        let mut dimensions = [false; 2];
        let mut whole = None;
        let mut kept = [false; 2];
        for row in rows {
            crate::control::check()?;
            let (Some(zm), Some(g)) = (row.zm(), row.geometry()) else { continue };
            if whole.is_none() && vertices.is_empty() {
                let place = heights::retained_vertices(&g, made, tool)?;
                if let Some(place) = place {
                    kept = [zm.z().is_some(), zm.m().is_some()];
                    dimensions = kept;
                    whole = Some(match place {
                        heights::Whole::Same => zm,
                        heights::Whole::Vertices(at) => Cow::Owned(heights::picked(&zm, &at, tool)?),
                    });
                    continue;
                }
            }
            // Whole-feature arrays already follow the stored vertex order, including coincident
            // vertices. Later sources can supply dimensions the whole feature does not carry.
            let [z, m] = kept;
            let ordinates = [(!z).then_some(zm.z()).flatten(), (!m).then_some(zm.m()).flatten()];
            if ordinates.iter().all(Option::is_none) {
                continue;
            }
            for (active, supplied) in dimensions.iter_mut().zip(ordinates) {
                *active |= supplied.is_some();
            }
            // Vertex records, packed tree construction and a worst-case candidate list.
            reserved = reserved.saturating_add(g.coord_count().saturating_mul(2 * size_of::<Vertex>() + 72));
            if reserved > *limit.get_or_insert_with(rustgis_data::memory::thread_scratch) {
                return Err(format!(
                    "{tool}: source edges need too much scratch memory to restore heights and measures; work on fewer features at once"
                ));
            }
            Source::add(&mut vertices, &g, ordinates, &project, tool)?;
        }
        if vertices.is_empty() {
            return Ok(whole.map(Cow::into_owned));
        }
        let source = Source::indexed(vertices, tool)?;
        // Each overlay round moves each axis by at most half a step. Two rounds can move a
        // vertex by sqrt(2) steps. A preparatory union can also move the domain's bounds across
        // a grid-size threshold, so allow the step of the bounds padded by one original step.
        let within = overlay_tolerance(domain);
        let [z, m] = dimensions;
        let preserved = [whole.as_deref().and_then(Zm::z), whole.as_deref().and_then(Zm::m)];
        let mut ordinal = 0;
        let mut taken = Taken::new(z, m);
        let mut candidates = Vec::new();
        candidates.try_reserve_exact(source.vertices.len()).map_err(|e| heights::no_memory(tool, &e))?;
        parts(made, |part, ring| {
            for (i, &c) in part.iter().enumerate() {
                if i.is_multiple_of(4096) {
                    crate::control::check()?;
                }
                let at = project(c);
                let (positions, _) = adjacent(part, i, ring);
                let candidates_at = positions.map(|pos| pos.and_then(|pos| part.get(pos)).map(|&p| project(p)));
                let coincident = candidates_at.contains(&Some(at));
                let neighbors = candidates_at.map(|p| p.filter(|p| p.is_finite() && *p != at));
                let mut placed = source.locate(at, neighbors, coincident, within, &mut candidates)?;
                for (value, old) in placed.values.iter_mut().zip(preserved) {
                    if let Some(old) = old {
                        *value = *old.get(ordinal).ok_or_else(|| heights::misplaced(tool))?;
                    }
                }
                self.coincident += usize::from(placed.coincident_loss);
                ordinal += 1;
                self.interpolated += usize::from(placed.between);
                // A missing value at a source vertex was already missing only if the matched
                // vertex carried that dimension. A mask vertex may supply M and still lack Z.
                self.missing += usize::from(
                    dimensions
                        .into_iter()
                        .zip(kept)
                        .zip(placed.vertex_dimensions)
                        .zip(placed.values)
                        .any(|(((active, kept), existed), value)| active && !kept && !existed && value.is_nan()),
                );
                taken.take_values(placed.values, tool)?;
            }
            Ok(())
        })?;
        Ok(Some(taken.zm(tool)?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn overlay_fixture(own: Geometry, z: Vec<f64>, m: Vec<f64>, made: &Geometry) -> (Zm, Notices) {
        use rustgis_data::{GeometryType, Shape};
        let domain = own.extent().union(&made.extent());
        let mut ds = Dataset::new("source", GeometryType::Polyline, vec![]);
        let values = Zm::new(Some(z), Some(m)).unwrap();
        ds.push_next_shape(Some(Shape::with_zm(own, values).unwrap()), vec![]);
        let mut notices = Notices::default();
        let output = notices.restore_in(made, ds.features.rows(), domain, std::convert::identity, "Clip").unwrap().unwrap();
        (output, notices)
    }

    #[test]
    fn overlay_zm_follows_a_closed_rings_neighbours_at_its_start() {
        let c = Coord::new;
        let shell = vec![c(0.0, 0.0), c(10.0, 0.0), c(10.0, 10.0), c(0.0, 10.0), c(0.0, 0.0)];
        let hole = vec![c(2.0, 6.0), c(6.0, 2.0), c(0.0, 0.0), c(2.0, 6.0)];
        let own = Geometry::Polygon(vec![vec![shell, hole]]);
        for reverse in [false, true] {
            let mut clipped = vec![c(9.0, 0.0), c(9.0, 10.0), c(0.0, 10.0), c(0.0, 0.0), c(9.0, 0.0)];
            if reverse {
                clipped.reverse();
            }
            let corner = clipped.iter().position(|p| *p == c(0.0, 0.0)).unwrap();
            let made = Geometry::Polygon(vec![vec![clipped]]);
            let (values, _) = overlay_fixture(
                own.clone(),
                vec![0.0, 5.0, 50.0, 60.0, 0.0, 900.0, 901.0, 902.0, 900.0],
                vec![20.0, 16.0, 10.0, 5.0, 20.0, 800.0, 801.0, 802.0, 800.0],
                &made,
            );
            assert_eq!(values.z().unwrap()[corner], 0.0, "{values:?}");
            assert_eq!(values.m().unwrap()[corner], 20.0, "{values:?}");
        }
    }

    #[test]
    fn overlay_zm_follows_both_directions_of_a_line_that_turns_back() {
        let c = Coord::new;
        let own = Geometry::Line(vec![vec![c(0.0, 0.0), c(10.0, 0.0), c(0.0, 0.0)]]);
        let check =
            |part: Vec<Coord>| overlay_fixture(own.clone(), vec![0.0, 10.0, 20.0], vec![30.0, 20.0, 10.0], &Geometry::Line(vec![part])).0;
        let close = |actual: &[f64], expected: [f64; 3]| {
            assert!(actual.iter().zip(expected).all(|(a, b)| (*a - b).abs() < 1e-10), "{actual:?}");
        };
        let inside = check(vec![c(2.0, 0.0), c(10.0, 0.0), c(2.0, 0.0)]);
        close(inside.z().unwrap(), [2.0, 10.0, 18.0]);
        close(inside.m().unwrap(), [28.0, 20.0, 12.0]);
        let ends = check(vec![c(0.0, 0.0), c(2.0, 0.0), c(0.0, 0.0)]);
        assert_eq!(ends.z().unwrap().first(), Some(&0.0));
        assert_eq!(ends.z().unwrap().last(), Some(&20.0));
    }

    #[test]
    fn overlay_zm_says_when_a_vertical_step_loses_a_value() {
        let c = Coord::new;
        let own = Geometry::Line(vec![vec![c(0.0, 0.0), c(5.0, 0.0), c(5.0, 0.0), c(10.0, 0.0)]]);
        let made = Geometry::Line(vec![vec![c(2.0, 0.0), c(5.0, 0.0), c(8.0, 0.0)]]);
        for different in [true, false] {
            let (_, notices) =
                overlay_fixture(own.clone(), vec![0.0, 10.0, if different { 50.0 } else { 10.0 }, 60.0], vec![9.0, 6.0, 6.0, 4.0], &made);
            let loss = notices.losses("Clip").filter(|loss| loss.code == LossCode::DroppedZm).collect::<Vec<_>>();
            if different {
                assert!(
                    matches!(loss.as_slice(), [loss] if loss.text.contains("1 point(s)") && loss.text.contains("coincident")),
                    "{loss:?}"
                );
            } else {
                assert!(loss.is_empty(), "{loss:?}");
            }
        }
    }

    #[test]
    fn overlay_zm_looks_past_coordinate_roundoff_on_a_short_cut() {
        let c = Coord::new;
        let low = 4_500_000.0;
        let mid = low + 0.005_f64;
        let high = low + 0.010;
        let own = Geometry::Line(vec![vec![c(low, low), c(high, high)]]);
        let made = Geometry::Line(vec![vec![c(mid, mid.next_up()), c(high, high)]]);
        let (values, notices) = overlay_fixture(own, vec![0.0, 10.0], vec![30.0, 20.0], &made);
        assert!((values.z().unwrap()[0] - 5.0).abs() < 1e-5, "{values:?}");
        assert!((values.m().unwrap()[0] - 25.0).abs() < 1e-5, "{values:?}");
        assert!(!notices.losses("Clip").any(|loss| loss.code == LossCode::DroppedZm));
    }

    #[test]
    fn overlay_zm_whole_source_skips_index() {
        let g = Geometry::Line(vec![(0..100_000).map(|i| Coord::new(f64::from(i), 0.0)).collect()]);
        let values = Zm::new(Some(vec![1.0; 100_000]), None).unwrap();
        let mut ds = Dataset::new("line", rustgis_data::GeometryType::Polyline, vec![]);
        ds.push_next_shape(Some(rustgis_data::Shape::with_zm(g.clone(), values.clone()).unwrap()), vec![]);
        let mut other = Dataset::new("mask", rustgis_data::GeometryType::Point, vec![]);
        let alt = Zm::new(Some(vec![-1.0]), None).unwrap();
        other.push_next_shape(Some(rustgis_data::Shape::with_zm(Geometry::Point(Coord::new(0.0, 0.0)), alt).unwrap()), vec![]);
        let projected = std::cell::Cell::new(0usize);
        let kept = Notices::default()
            .restore_in(
                &g,
                ds.features.rows().chain(other.features.rows()),
                Extent::EMPTY,
                |c| {
                    projected.set(projected.get() + 1);
                    c
                },
                "Clip",
            )
            .unwrap()
            .unwrap();
        assert_eq!(kept, values);
        assert_eq!(projected.get(), 0, "a whole feature should not build a source index");
    }
}
