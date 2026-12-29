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

struct Vertex {
    at: Coord,
    before: Option<Coord>,
    after: Option<(Coord, usize)>,
    values: [f64; 2],
    dimensions: [bool; 2],
    source: usize,
}

impl Vertex {
    fn extent(&self) -> Extent {
        Extent::from_points(self.at, self.after.map_or(self.at, |(b, _)| b))
    }
}

struct Source {
    vertices: Vec<Vertex>,
    index: ExtentIndex,
}

impl Source {
    fn add(vertices: &mut Vec<Vertex>, geometry: &Geometry, zm: &Zm, project: impl Fn(Coord) -> Coord, tool: &str) -> Result<(), String> {
        let source = vertices.len();
        vertices.try_reserve(geometry.coord_count()).map_err(|e| heights::no_memory(tool, &e))?;
        let mut offset = 0;
        parts(geometry, |part, ring| {
            let result = Self::add_part(vertices, part, ring, zm, source, offset, &project);
            offset += part.len();
            result
        })
    }

    fn add_part(
        vertices: &mut Vec<Vertex>,
        part: &[Coord],
        ring: bool,
        zm: &Zm,
        source: usize,
        offset: usize,
        project: impl Fn(Coord) -> Coord,
    ) -> Result<(), String> {
        let dimensions = [zm.z().is_some(), zm.m().is_some()];
        let start = vertices.len();
        let open = ring && part.first() != part.last();
        for (i, &coord) in part.iter().enumerate() {
            if i.is_multiple_of(4096) {
                crate::control::check()?;
            }
            let previous = i.checked_sub(1).and_then(|p| part.get(p)).or_else(|| open.then(|| part.last()).flatten());
            let next = part.get(i + 1).map(|c| (c, start + i + 1)).or_else(|| if open { part.first().map(|c| (c, start)) } else { None });
            let values = [zm.z(), zm.m()].map(|list| list.and_then(|v| v.get(offset + i)).copied().unwrap_or(f64::NAN));
            vertices.push(Vertex {
                at: project(coord),
                before: previous.map(|&c| project(c)).filter(|c| c.is_finite()),
                after: next.map(|(&c, n)| (project(c), n)).filter(|(c, _)| c.is_finite()),
                values,
                dimensions,
                source,
            });
        }
        Ok(())
    }

    fn indexed(vertices: Vec<Vertex>, tool: &str) -> Result<Self, String> {
        let index = ExtentIndex::build(
            vertices.iter().map(|v| if v.at.is_finite() { v.extent() } else { Extent::EMPTY }),
            false,
            crate::control::check,
        )?;
        if index.cell_size().is_none() && vertices.len() > 32 {
            return Err(format!("{tool}: not enough scratch memory to index source vertices for heights and measures"));
        }
        Ok(Self { vertices, index })
    }

    fn locate(&self, at: Coord, neighbors: [Option<Coord>; 2], within: f64, candidates: &mut Vec<usize>) -> Result<Placed, String> {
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
                let along = neighbors
                    .iter()
                    .flatten()
                    .map(|&n| {
                        v.before.into_iter().chain(v.after.map(|(c, _)| c)).map(|end| alignment(v.at, end, at, n)).fold(0.0, f64::max)
                    })
                    .sum::<f64>();
                Match { vertex: true, along, distance: d, values: v.values, between: false, dimensions: v.dimensions }
            } else {
                let Some((b, end)) = v.after else { continue };
                let Some((d, t)) = on_edge(v.at, b, at, within) else { continue };
                let Some(end) = self.vertices.get(end) else { continue };
                let [a_z, a_m] = v.values;
                let [b_z, b_m] = end.values;
                let blend = |a: f64, b: f64| a * (1.0 - t) + b * t;
                let along = neighbors.iter().flatten().map(|&n| alignment(v.at, b, at, n).max(alignment(b, v.at, at, n))).sum::<f64>();
                Match {
                    vertex: false,
                    along,
                    distance: d,
                    values: [blend(a_z, b_z), blend(a_m, b_m)],
                    between: true,
                    dimensions: v.dimensions,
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
}

impl Default for Placed {
    fn default() -> Self {
        Self { values: [f64::NAN; 2], between: false, vertex_dimensions: [false; 2] }
    }
}

impl Placed {
    fn add(&mut self, found: Option<Match>) {
        let Some(found) = found else { return };
        if found.vertex {
            for (had, matched) in self.vertex_dimensions.iter_mut().zip(found.dimensions) {
                *had |= matched;
            }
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
    along: f64,
    distance: f64,
    values: [f64; 2],
    between: bool,
    dimensions: [bool; 2],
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
    if within == 0.0 {
        use geo::kernels::{Kernel, Orientation, RobustKernel};
        let geo = |c: Coord| geo::Coord { x: c.x, y: c.y };
        return (RobustKernel::orient2d(geo(a), geo(b), geo(p)) == Orientation::Collinear).then_some((0.0, t));
    }
    let q = Coord::new(a.x + t * (b.x - a.x), a.y + t * (b.y - a.y));
    let d = distance(p, q);
    (d <= within).then_some((d, t))
}

#[derive(Default)]
pub(crate) struct Notices {
    interpolated: usize,
    missing: usize,
    removed_features: usize,
}

impl Notices {
    pub(crate) fn placed_counts(&self) -> (usize, usize) {
        (self.interpolated, self.missing)
    }

    pub(crate) fn removed_features(&mut self, n: usize) {
        self.removed_features += n;
    }

    pub(crate) fn losses(&self, tool: &str) -> impl Iterator<Item = LossMessage> {
        [
            (self.interpolated > 0).then(|| LossMessage {
                code: LossCode::ApproximatedZm,
                text: format!("{tool}: {} point(s) have Z or M values interpolated along source edges", self.interpolated),
            }),
            self.dropped(tool),
        ]
        .into_iter()
        .flatten()
    }

    fn dropped(&self, tool: &str) -> Option<LossMessage> {
        let missing = (self.missing > 0).then(|| {
            format!(
                "{} point(s) have a missing Z or M value (height or measure) because the source edges could not supply it",
                self.missing
            )
        });
        let removed = (self.removed_features > 0)
            .then(|| format!("{} feature(s) lost their Z or M values because their geometry was left out", self.removed_features));
        let text = missing.into_iter().chain(removed).collect::<Vec<_>>();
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
        self.restore_shapes(made, rows.map(|row| row.geometry().zip(row.zm())), domain, project, tool)
    }

    pub(crate) fn restore_shapes<'a>(
        &mut self,
        made: &Geometry,
        inputs: impl Iterator<Item = Option<(Cow<'a, Geometry>, Cow<'a, Zm>)>>,
        domain: Extent,
        project: impl Fn(Coord) -> Coord,
        tool: &str,
    ) -> Result<Option<Zm>, String> {
        let mut vertices = Vec::new();
        let mut reserved = 0usize;
        let mut limit = None;
        let mut dimensions = [false; 2];
        let mut rows = inputs.peekable();
        while let Some(row) = rows.next() {
            crate::control::check()?;
            let Some((g, zm)) = row else { continue };
            if vertices.is_empty() && rows.peek().is_none() {
                match heights::whole(&g, made) {
                    Some(heights::Whole::Same) => return Ok(Some(zm.into_owned())),
                    Some(heights::Whole::Rings(at)) => return heights::picked(&zm, &at, tool).map(Some),
                    None => {}
                }
            }
            dimensions[0] |= zm.z().is_some();
            dimensions[1] |= zm.m().is_some();
            // Vertex records, packed tree construction and a worst-case candidate list.
            reserved = reserved.saturating_add(g.coord_count().saturating_mul(2 * size_of::<Vertex>() + 72));
            if reserved > *limit.get_or_insert_with(rustgis_data::memory::thread_scratch) {
                return Err(format!(
                    "{tool}: source edges need too much scratch memory to restore heights and measures; work on fewer features at once"
                ));
            }
            Source::add(&mut vertices, &g, &zm, &project, tool)?;
        }
        if vertices.is_empty() {
            return Ok(None);
        }
        // The overlay rounds each axis by at most half a step. Half a step on each axis gives
        // a distance of sqrt(2)/2 steps. Allow two rounds for unions before the cut.
        let step =
            rustgis_data::overlay::grid_step([(domain.min_x, domain.min_y), (domain.max_x, domain.max_y)].into_iter()).unwrap_or(0.0);
        let within = step * std::f64::consts::SQRT_2;
        self.restore_paths(made, vertices, dimensions, within, project, tool).map(Some)
    }

    pub(crate) fn restore_line_part(
        &mut self,
        made: &[Coord],
        original: &[Coord],
        zm: &Zm,
        offset: usize,
        project: impl Fn(Coord) -> Coord,
        tool: &str,
    ) -> Result<Zm, String> {
        let dimensions = [zm.z().is_some(), zm.m().is_some()];
        let mut vertices = Vec::new();
        let bytes = original.len().saturating_mul(2 * size_of::<Vertex>() + 72);
        if bytes > rustgis_data::memory::thread_scratch() {
            return Err(format!(
                "{tool}: source edges need too much scratch memory to restore heights and measures; work on shorter lines"
            ));
        }
        vertices.try_reserve_exact(original.len()).map_err(|e| heights::no_memory(tool, &e))?;
        Source::add_part(&mut vertices, original, false, zm, 0, offset, &project)?;
        let geometry = Geometry::Line(vec![made.to_vec()]);
        self.restore_paths(&geometry, vertices, dimensions, 0.0, project, tool)
    }

    fn restore_paths(
        &mut self,
        made: &Geometry,
        vertices: Vec<Vertex>,
        dimensions: [bool; 2],
        within: f64,
        project: impl Fn(Coord) -> Coord,
        tool: &str,
    ) -> Result<Zm, String> {
        let source = Source::indexed(vertices, tool)?;
        let [z, m] = dimensions;
        let mut taken = Taken::new(z, m);
        let mut candidates = Vec::new();
        candidates.try_reserve_exact(source.vertices.len()).map_err(|e| heights::no_memory(tool, &e))?;
        parts(made, |part, ring| {
            let open = ring && part.first() != part.last();
            for (i, &c) in part.iter().enumerate() {
                if i.is_multiple_of(4096) {
                    crate::control::check()?;
                }
                let at = project(c);
                let previous = i.checked_sub(1).and_then(|j| part.get(j)).or_else(|| open.then(|| part.last()).flatten());
                let next = part.get(i + 1).or_else(|| open.then(|| part.first()).flatten());
                let neighbors = [previous, next].map(|c| c.map(|&c| project(c)).filter(|c| c.is_finite() && *c != at));
                let placed = source.locate(at, neighbors, within, &mut candidates)?;
                self.interpolated += usize::from(placed.between);
                self.missing += usize::from(
                    dimensions
                        .into_iter()
                        .zip(placed.vertex_dimensions)
                        .zip(placed.values)
                        .any(|((active, at_vertex), value)| active && !at_vertex && value.is_nan()),
                );
                taken.take_values(placed.values, tool)?;
            }
            Ok(())
        })?;
        taken.zm(tool)
    }
}
