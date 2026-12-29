//! Recover the ordinates of an output from the source paths that pass through it.

use crate::extent_index::ExtentIndex;
use crate::heights::{self, Taken};
use rustgis_data::loss::{LossCode, LossMessage};
use rustgis_data::{Coord, Dataset, Geometry, HowMany, RowRef, Zm};
use rustgis_geom::Extent;
use std::{borrow::Cow, cmp::Ordering, ops::Range};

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

fn parts<E>(geometry: &Geometry, mut visit: impl FnMut(&[Coord], bool) -> Result<(), E>) -> Result<(), E> {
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum RingEnd {
    Start,
    Close,
}

impl RingEnd {
    fn reversed(self) -> Self {
        match self {
            Self::Start => Self::Close,
            Self::Close => Self::Start,
        }
    }
}

/// The previous and next positions of a path vertex, including directions around its closure.
fn adjacent(part: &[Coord], i: usize, ring: bool) -> ([Option<usize>; 2], Option<RingEnd>) {
    let closed = ring && part.first() == part.last();
    let previous = i.checked_sub(1).or_else(|| if ring { part.len().checked_sub(if closed { 2 } else { 1 }) } else { None });
    let next = part.get(i + 1).map(|_| i + 1);
    let closes = closed && next.is_none();
    let next = next.or_else(|| {
        let first = usize::from(closed);
        (ring && first < part.len()).then_some(first)
    });
    let end = if closes && part.len() > 1 {
        Some(RingEnd::Close)
    } else if closed && i == 0 && part.len() > 1 {
        Some(RingEnd::Start)
    } else {
        None
    };
    ([previous, next], end)
}

struct Vertex {
    at: Coord,
    adjacent: [Option<Coord>; 2],
    values: [f64; 2],
    next_values: Option<[f64; 2]>,
    dimensions: [bool; 2],
    source: usize,
    ring: bool,
    end: Option<RingEnd>,
}

// Vertex records, packed tree construction and a worst-case candidate list.
const SOURCE_VERTEX_BYTES: usize = 2 * size_of::<Vertex>() + 72;

impl Vertex {
    fn extent(&self) -> Extent {
        let [_, next] = self.adjacent;
        Extent::from_points(self.at, self.next_values.and(next).unwrap_or(self.at))
    }
}

/// A source search may omit edges that cannot reach the output, even with overlay rounding.
/// The neighboring directions and endpoint ordinates are kept for every edge that can.
#[derive(Clone, Copy)]
struct Window<'a> {
    extent: Option<Extent>,
    limit: usize,
    points: Option<&'a OutputPoints>,
}

/// Query the narrower of the two sorted coordinate ranges. In particular, an edge along
/// a long horizontal or vertical boundary need not scan all the points along that boundary.
struct OutputPoints {
    axes: [Vec<(f64, f64)>; 2],
    radius: f64,
}

impl OutputPoints {
    fn new(made: &Geometry, project: &impl Fn(Coord) -> Coord, radius: f64) -> Result<Self, RestoreError> {
        let mut axes = [Vec::new(), Vec::new()];
        for axis in &mut axes {
            axis.try_reserve_exact(made.coord_count())?;
        }
        parts(made, |part, _| {
            for (i, &c) in part.iter().enumerate() {
                if i.is_multiple_of(4096) {
                    crate::control::check()?;
                }
                let at = project(c);
                if at.is_finite() {
                    axes[0].push((at.x, at.y));
                    axes[1].push((at.y, at.x));
                }
            }
            Ok::<_, RestoreError>(())
        })?;
        for axis in &mut axes {
            axis.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
        }
        Ok(Self { axes, radius })
    }

    fn reaches(&self, at: Coord, next: Coord) -> Result<bool, RestoreError> {
        if !at.is_finite() {
            return Ok(false);
        }
        // The lookup expands the query point, while we expand the edge's box. Allow for
        // roundoff when doing those additions in the other order.
        let padding = self.radius + coordinate_roundoff(at).max(coordinate_roundoff(next)).max(4.0 * f64::EPSILON * self.radius);
        let edge = Extent::from_points(at, next).padded(0.0, padding);
        let range = |axis: &[(f64, f64)], low, high| axis.partition_point(|p| p.0 < low)..axis.partition_point(|p| p.0 <= high);
        let x = range(&self.axes[0], edge.min_x, edge.max_x);
        let y = range(&self.axes[1], edge.min_y, edge.max_y);
        let (points, low, high) =
            if x.len() <= y.len() { (self.axes[0].get(x), edge.min_y, edge.max_y) } else { (self.axes[1].get(y), edge.min_x, edge.max_x) };
        for (i, &(_, value)) in points.into_iter().flatten().enumerate() {
            if i.is_multiple_of(4096) && i != 0 {
                crate::control::check()?;
            }
            if low <= value && value <= high {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

#[derive(Debug)]
enum RestoreError {
    Capacity,
    Failed(String),
}

impl From<std::collections::TryReserveError> for RestoreError {
    fn from(_: std::collections::TryReserveError) -> Self {
        Self::Capacity
    }
}

impl From<String> for RestoreError {
    fn from(error: String) -> Self {
        Self::Failed(error)
    }
}

impl From<crate::control::Cancelled> for RestoreError {
    fn from(error: crate::control::Cancelled) -> Self {
        Self::Failed(error.into())
    }
}

#[derive(Clone, Copy)]
enum Precision {
    Exact,
    Overlay(f64),
    ComputedPoint,
}

fn coordinate_roundoff(c: Coord) -> f64 {
    4.0 * f64::EPSILON * c.x.abs().max(c.y.abs())
}

impl Precision {
    fn search_radius(self, at: Coord) -> f64 {
        match self {
            Self::Exact => 0.0,
            Self::Overlay(radius) => radius,
            Self::ComputedPoint => coordinate_roundoff(at),
        }
    }

    fn vertex_radius(self) -> f64 {
        match self {
            Self::Overlay(radius) => radius,
            _ => 0.0,
        }
    }

    fn on_edge(self, a: Coord, b: Coord, at: Coord) -> Option<(f64, f64)> {
        match self {
            Self::ComputedPoint => on_edge(a, b, at, 0.0).or_else(|| {
                // The projection onto the edge can subtract coordinates much larger than
                // the centroid, for example on a segment that crosses near the origin.
                let roundoff = coordinate_roundoff(at).max(coordinate_roundoff(a)).max(coordinate_roundoff(b));
                on_edge(a, b, at, roundoff)
            }),
            Self::Exact => on_edge(a, b, at, 0.0),
            Self::Overlay(radius) => on_edge(a, b, at, radius),
        }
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
        window: Window<'_>,
    ) -> Result<(), RestoreError> {
        if window.extent.is_none() && window.points.is_none() {
            let count = geometry.coord_count();
            if vertices.len().saturating_add(count) > window.limit {
                return Err(RestoreError::Capacity);
            }
            vertices.try_reserve(count)?;
        }
        let source = vertices.len();
        let mut offset = 0;
        parts(geometry, |part, ring| {
            let result = Self::add_part(vertices, part, ring, ordinates, (source, offset), &project, window);
            offset += part.len();
            result
        })
    }

    fn add_part(
        vertices: &mut Vec<Vertex>,
        part: &[Coord],
        ring: bool,
        ordinates: [Option<&[f64]>; 2],
        (source, offset): (usize, usize),
        project: impl Fn(Coord) -> Coord,
        window: Window<'_>,
    ) -> Result<(), RestoreError> {
        let dimensions = ordinates.map(|list| list.is_some());
        let values_at = |i| ordinates.map(|list| list.and_then(|v| v.get(offset + i)).copied().unwrap_or(f64::NAN));
        for (i, &coord) in part.iter().enumerate() {
            if i.is_multiple_of(4096) {
                crate::control::check()?;
            }
            let at = project(coord);
            let (positions, end) = adjacent(part, i, ring);
            let neighbors = positions.map(|n| n.and_then(|n| part.get(n)).map(|&p| project(p)).filter(|p| p.is_finite()));
            let [_, after] = neighbors;
            let edge_end = (end != Some(RingEnd::Close)).then_some(after).flatten();
            if window.extent.is_some_and(|query| !at.is_finite() || !Extent::from_points(at, edge_end.unwrap_or(at)).intersects(&query)) {
                continue;
            }
            if let Some(points) = window.points
                && !points.reaches(at, edge_end.unwrap_or(at))?
            {
                continue;
            }
            let values = values_at(i);
            let [_, next] = positions;
            let next_values = edge_end.and(next).map(values_at);
            if vertices.len() >= window.limit {
                return Err(RestoreError::Capacity);
            }
            vertices.try_reserve(1)?;
            vertices.push(Vertex { at, adjacent: neighbors, values, next_values, dimensions, source, ring, end });
        }
        Ok(())
    }

    fn indexed(vertices: Vec<Vertex>) -> Result<Self, RestoreError> {
        let index = ExtentIndex::build(
            vertices.iter().map(|v| if v.at.is_finite() { v.extent() } else { Extent::EMPTY }),
            false,
            crate::control::check,
        )?;
        if index.cell_size().is_none() && vertices.len() > 32 {
            return Err(RestoreError::Capacity);
        }
        Ok(Self { vertices, index })
    }

    fn locate(&self, site: Site, precision: Precision, candidates: &mut Vec<usize>) -> Result<Placed, String> {
        let query = Extent::from_points(site.at, site.at).padded(0.0, precision.search_radius(site.at));
        self.index.checked_candidates_into(&query, candidates)?;
        let mut placed = Placed::default();
        let mut row = RowMatches::default();
        let mut start = 0;
        let mut source = 0;
        for (k, &id) in candidates.iter().enumerate() {
            if k.is_multiple_of(4096) {
                crate::control::check()?;
            }
            let Some(v) = self.vertices.get(id).filter(|v| v.at.is_finite()) else { continue };
            if source != v.source {
                placed.add(row, start..k);
                row = RowMatches::default();
                source = v.source;
                start = k;
            }
            if let Some(matched) = v.match_at(site, precision) {
                row.add(matched);
            }
        }
        placed.add(row, start..candidates.len());
        Ok(placed)
    }
}

#[derive(Clone, Copy)]
struct Site {
    at: Coord,
    neighbors: [Option<Coord>; 2],
    end: Option<RingEnd>,
}

impl Vertex {
    fn match_at(&self, site: Site, precision: Precision) -> Option<Match> {
        if !self.at.is_finite() {
            return None;
        }
        let Site { at, neighbors, end } = site;
        let d = distance(self.at, at);
        if d <= precision.vertex_radius() {
            let (along, reversed) = path_alignment(at, neighbors, self.at, self.adjacent, self.ring);
            let end_matches = end.is_some_and(|end| Some(if reversed { end.reversed() } else { end }) == self.end);
            return Some(Match {
                vertex: true,
                vertex_dimensions: self.dimensions,
                along,
                distance: d,
                values: self.values,
                between: false,
                offers_value: true,
                roundoff: [0.0; 2],
                end_matches,
            });
        }
        let ([_, Some(b)], Some([b_z, b_m])) = (self.adjacent, self.next_values) else { return None };
        let (d, t) = precision.on_edge(self.at, b, at)?;
        let [a_z, a_m] = self.values;
        let blend = |a: f64, b: f64| if a == b { a } else { a * (1.0 - t) + b * t };
        // Subtraction, two multiplies and the final addition can each round. Both
        // endpoint magnitudes matter even if their contributions nearly cancel.
        let error = |a: f64, b: f64| if a == b { 0.0 } else { (4.0 * f64::EPSILON) * a.abs().max(b.abs()) };
        let (along, _) = path_alignment(at, neighbors, at, [Some(self.at), Some(b)], self.ring);
        Some(Match {
            vertex: false,
            vertex_dimensions: [false; 2],
            along,
            distance: d,
            values: [blend(a_z, b_z), blend(a_m, b_m)],
            between: true,
            // If rounding brought the point within reach of the edge's end, that
            // endpoint offers its own value. The near-end interpolation is the same visit.
            offers_value: distance(b, at) > precision.vertex_radius(),
            roundoff: [error(a_z, b_z), error(a_m, b_m)],
            end_matches: false,
        })
    }
}

struct RowMatches {
    best: Option<Match>,
    first: [f64; 2],
    differs: [bool; 2],
}

impl Default for RowMatches {
    fn default() -> Self {
        Self { best: None, first: [f64::NAN; 2], differs: [false; 2] }
    }
}

impl RowMatches {
    fn add(&mut self, matched: Match) {
        for ((first, differs), value) in self.first.iter_mut().zip(&mut self.differs).zip(matched.values) {
            if matched.offers_value && value.is_finite() {
                if first.is_nan() {
                    *first = value;
                } else {
                    *differs |= *first != value;
                }
            }
        }
        if self.best.as_ref().is_none_or(|best| matched.cmp(best).is_gt()) {
            self.best = Some(matched);
        }
    }
}

struct Placed {
    values: [f64; 2],
    between: [bool; 2],
    vertex_dimensions: [bool; 2],
    conflict: bool,
    roundoff: [f64; 2],
    offers: [Range<usize>; 2],
}

impl Default for Placed {
    fn default() -> Self {
        Self {
            values: [f64::NAN; 2],
            between: [false; 2],
            vertex_dimensions: [false; 2],
            conflict: false,
            roundoff: [0.0; 2],
            offers: [0..0, 0..0],
        }
    }
}

impl Placed {
    fn add(&mut self, row: RowMatches, candidates: Range<usize>) {
        let Some(found) = row.best else { return };
        for (dimension, matched) in self.vertex_dimensions.iter_mut().zip(found.vertex_dimensions) {
            *dimension |= matched;
        }
        let slots = self.values.iter_mut().zip(&mut self.between).zip(&mut self.offers).zip(&mut self.roundoff);
        for (((((slot, between), offers), roundoff), (value, error)), differs) in
            slots.zip(found.values.into_iter().zip(found.roundoff)).zip(row.differs)
        {
            if slot.is_nan() && value.is_finite() {
                *slot = value;
                *between = found.between;
                *roundoff = error;
                if differs {
                    *offers = candidates.clone();
                }
            } else if slot.is_finite() && value.is_finite() && *slot != value {
                let blend_vs_vertex = *between != found.between;
                // Keep a difference of one thousandth visible even where large ordinates
                // give the interpolation a wider floating-point error bound.
                let allowance = (*roundoff + error).min(0.0005);
                self.conflict |= !blend_vs_vertex || (*slot - value).abs() > allowance;
            }
        }
    }
}

/// Only competing values from the winning row are recorded. A visit elsewhere in the output
/// can retain one of these values at the same XY, even when this visit picked a different value.
struct Offer {
    at: Coord,
    axis: usize,
    value: f64,
    kept: bool,
}

fn place_order(a: Coord, b: Coord) -> Ordering {
    // Signed zeros are the same location.
    let order = |a: f64, b: f64| if a == b { Ordering::Equal } else { a.total_cmp(&b) };
    order(a.x, b.x).then_with(|| order(a.y, b.y))
}

fn count_unkept(
    made: &Geometry,
    values: &Zm,
    mut offers: Vec<Offer>,
    project: &impl Fn(Coord) -> Coord,
    made_point: Option<Coord>,
) -> Result<usize, RestoreError> {
    if offers.is_empty() {
        return Ok(0);
    }
    let order = |a: &Offer, b: &Offer| {
        place_order(a.at, b.at)
            .then_with(|| a.axis.cmp(&b.axis))
            .then_with(|| if a.value == b.value { Ordering::Equal } else { a.value.total_cmp(&b.value) })
    };
    offers.sort_unstable_by(order);
    offers.dedup_by(|a, b| order(a, b).is_eq());
    let mut ordinal = 0;
    parts(made, |part, _| {
        for (i, &c) in part.iter().enumerate() {
            if i.is_multiple_of(4096) {
                crate::control::check()?;
            }
            let at = made_point.unwrap_or_else(|| project(c));
            for (axis, list) in [values.z(), values.m()].into_iter().enumerate() {
                if let Some(&value) = list.and_then(|list| list.get(ordinal)).filter(|v| v.is_finite()) {
                    let key = Offer { at, axis, value, kept: false };
                    if let Ok(i) = offers.binary_search_by(|offer| order(offer, &key))
                        && let Some(offer) = offers.get_mut(i)
                    {
                        offer.kept = true;
                    }
                }
            }
            ordinal += 1;
        }
        Ok::<_, RestoreError>(())
    })?;
    let mut previous = None;
    let mut count = 0;
    for offer in offers.into_iter().filter(|offer| !offer.kept) {
        if previous != Some(offer.at) {
            previous = Some(offer.at);
            count += 1;
        }
    }
    Ok(count)
}

struct Match {
    vertex: bool,
    vertex_dimensions: [bool; 2],
    along: f64,
    distance: f64,
    values: [f64; 2],
    between: bool,
    offers_value: bool,
    roundoff: [f64; 2],
    end_matches: bool,
}

impl Match {
    fn cmp(&self, other: &Self) -> Ordering {
        self.vertex
            .cmp(&other.vertex)
            .then_with(|| (self.distance == 0.0).cmp(&(other.distance == 0.0)))
            .then_with(|| self.along.total_cmp(&other.along))
            .then_with(|| self.end_matches.cmp(&other.end_matches))
            .then_with(|| other.distance.total_cmp(&self.distance))
    }
}

fn distance(a: Coord, b: Coord) -> f64 {
    (a.x - b.x).hypot(a.y - b.y)
}

/// Match incoming and outgoing directions as a pair. Lines keep their traversal direction;
/// an overlay can wind a ring the other way.
fn path_alignment(at: Coord, neighbors: [Option<Coord>; 2], source: Coord, ends: [Option<Coord>; 2], ring: bool) -> (f64, bool) {
    let score =
        |ends: [Option<Coord>; 2]| neighbors.into_iter().zip(ends).filter_map(|(n, e)| Some(alignment(source, e?, at, n?))).sum::<f64>();
    let forward = score(ends);
    let [before, after] = ends;
    let reverse = if ring { score([after, before]) } else { 0.0 };
    if reverse > forward { (reverse, true) } else { (forward, false) }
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
    if within == 0.0 {
        use geo::kernels::{Kernel, Orientation, RobustKernel};
        let coord = |c: Coord| geo::Coord { x: c.x, y: c.y };
        if RobustKernel::orient2d(coord(a), coord(b), coord(p)) != Orientation::Collinear {
            return None;
        }
        let dx = b.x - a.x;
        let dy = b.y - a.y;
        let t = if dx.abs() >= dy.abs() { (p.x - a.x) / dx } else { (p.y - a.y) / dy };
        return (0.0 < t && t < 1.0).then_some((0.0, t));
    }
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

pub(crate) fn search_extent(piece: Extent, domain: Extent) -> Extent {
    piece.padded(0.0, overlay_tolerance(domain))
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

/// A whole replacement line can reverse a part without losing its repeated vertex positions.
fn replacement_line_order(own: &Geometry, made: &Geometry, tool: &str) -> Result<Option<Vec<usize>>, String> {
    let (Geometry::Line(own), Geometry::Line(made)) = (own, made) else { return Ok(None) };
    if own.len() != made.len() || own == made {
        return Ok(None);
    }
    let mut positions = Vec::new();
    for (source, output) in own.iter().zip(made) {
        crate::control::check()?;
        if source.len() != output.len() {
            return Ok(None);
        }
        let (mut same, mut reversed) = (true, true);
        for (i, ((out, before), after)) in output.iter().zip(source).zip(source.iter().rev()).enumerate() {
            if i.is_multiple_of(4096) {
                crate::control::check()?;
            }
            same &= out == before;
            reversed &= out == after;
            if !same && !reversed {
                return Ok(None);
            }
        }
        let start = positions.len();
        let range = start..start + source.len();
        positions.try_reserve(source.len()).map_err(|e| heights::no_memory(tool, &e))?;
        if same {
            positions.extend(range);
        } else {
            positions.extend(range.rev());
        }
    }
    Ok(Some(positions))
}

#[derive(Default)]
struct RestoreWindow<'a> {
    extent: Option<Extent>,
    blocked: Option<&'a Zm>,
    filter_edges: bool,
}

fn has_blocked_value(blocked: &Zm, kept: [f64; 2], vertex: usize) -> bool {
    [blocked.z(), blocked.m()]
        .into_iter()
        .zip(kept)
        .any(|(offered, kept)| !kept.is_finite() && offered.and_then(|values| values.get(vertex)).is_some_and(|v| v.is_finite()))
}

#[derive(Clone, Default)]
pub(crate) struct Notices {
    interpolated: usize,
    missing: usize,
    coincident: usize,
    incompatible: usize,
    oversized: usize,
    removed_features: usize,
    removed_line_vertices: usize,
    removed_polygon_vertices: usize,
    conflicts: Option<usize>,
}

impl Notices {
    pub(crate) fn placed_counts(&self) -> (usize, usize) {
        (self.interpolated, self.missing)
    }

    pub(crate) fn coincident_values_lost(&mut self, n: usize) {
        self.coincident += n;
    }

    pub(crate) fn removed_line_vertices(&mut self, n: usize) {
        self.removed_line_vertices += n;
    }

    pub(crate) fn removed_polygon_vertices(&mut self, n: usize) {
        self.removed_polygon_vertices += n;
    }

    pub(crate) fn removed_features(&mut self, n: usize) {
        self.removed_features += n;
    }

    pub(crate) fn with_conflicts() -> Self {
        Self { conflicts: Some(0), ..Self::default() }
    }

    pub(crate) fn oversized(&mut self) {
        self.oversized += 1;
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
        let conflict = self
            .conflicts
            .filter(|&n| n > 0)
            .map(|n| format!("{n} point(s) keep the first input row's height or measure where the source values disagree"));
        let coincident = (self.coincident > 0)
            .then(|| format!("{} point(s) lost a height or measure where coincident source values disagreed", self.coincident));
        let incompatible = (self.incompatible > 0).then(|| {
            format!(
                "{} point(s) could not take a height or measure because the input and overlay vertical systems differ or are unrecorded",
                self.incompatible
            )
        });
        let oversized = (self.oversized > 0).then(|| {
            let advice = if tool == "Dissolve" {
                "dissolve by a field or use fewer input features"
            } else {
                "use fewer input features or split a large feature"
            };
            format!(
                "{} feature(s) were too large to keep heights and measures in the memory planned. To keep them, {advice}",
                self.oversized
            )
        });
        let removed = (self.removed_features > 0)
            .then(|| format!("{} feature(s) lost their Z or M values because their geometry was left out", self.removed_features));
        let removed_line_vertices = (self.removed_line_vertices > 0).then(|| {
            format!("{} source vertex position(s) lost a height or measure with discarded line parts", self.removed_line_vertices)
        });
        let removed_polygon_vertices = (self.removed_polygon_vertices > 0).then(|| {
            format!("{} source vertex position(s) lost a height or measure with discarded polygon rings", self.removed_polygon_vertices)
        });
        let text = missing
            .into_iter()
            .chain(coincident)
            .chain(incompatible)
            .chain(conflict)
            .chain(oversized)
            .chain(removed)
            .chain(removed_line_vertices)
            .chain(removed_polygon_vertices)
            .collect::<Vec<_>>();
        (!text.is_empty()).then(|| LossMessage { code: LossCode::DroppedZm, text: format!("{tool}: {}", text.join("; ")) })
    }

    /// Union keeps the input's ordinates when the overlay has a different vertical system.
    /// Look up the blocked source only to report the output vertices where it could fill a gap.
    pub(crate) fn restore_with_blocked_overlay(
        &mut self,
        made: &Geometry,
        input: RowRef<'_>,
        mask: RowRef<'_>,
        (domain, scope): (Extent, Extent),
        tool: &str,
    ) -> Result<Option<Zm>, String> {
        let mut lookup = Self::default();
        let blocked = lookup.restore_near(made, std::iter::once(mask), domain, scope, tool)?;
        let window = RestoreWindow { extent: Some(scope), blocked: blocked.as_ref(), ..RestoreWindow::default() };
        let previous = self.oversized;
        let restored = self.restore_rows(made, std::iter::once(input), domain, window, crate::convert::to_plane, tool)?;
        if restored.is_none() && lookup.oversized > 0 && self.oversized == previous {
            self.oversized();
        }
        Ok(restored)
    }

    /// Sources are in precedence order. The first candidate providing an ordinate wins.
    /// `domain` is the bounds of the overlay in its working plane, and `scope` the piece's own
    /// ([`search_extent`]): only source edges that can reach it are looked up.
    pub(crate) fn restore_near<'a>(
        &mut self,
        made: &Geometry,
        rows: impl Iterator<Item = RowRef<'a>>,
        domain: Extent,
        scope: Extent,
        tool: &str,
    ) -> Result<Option<Zm>, String> {
        let window = RestoreWindow { extent: Some(scope), ..RestoreWindow::default() };
        self.restore_rows(made, rows, domain, window, crate::convert::to_plane, tool)
    }

    fn restore_rows<'a>(
        &mut self,
        made: &Geometry,
        rows: impl Iterator<Item = RowRef<'a>>,
        domain: Extent,
        window: RestoreWindow<'_>,
        project: impl Fn(Coord) -> Coord,
        tool: &str,
    ) -> Result<Option<Zm>, String> {
        self.restore_with_domain(made, rows, (Some(domain), window, None), project, tool)
    }

    pub(crate) fn restore_dissolve<'a>(
        &mut self,
        made: &Geometry,
        rows: impl Iterator<Item = RowRef<'a>>,
        domain: Option<Extent>,
        source_count: usize,
    ) -> Result<Option<Zm>, String> {
        // Try the point index whenever the full lookup would exceed scratch, or when
        // a much smaller result makes the point index cheap beside the source index.
        let full_limit = rustgis_data::memory::thread_scratch() / SOURCE_VERTEX_BYTES;
        let filter_edges = source_count > full_limit || source_count >= made.coord_count().saturating_mul(8).max(4096);
        let project = |c| if domain.is_some() { crate::convert::to_plane(c) } else { c };
        let window = RestoreWindow { filter_edges, ..RestoreWindow::default() };
        self.restore_with_domain(made, rows, (domain, window, None), project, "Dissolve")
    }

    /// The output never passed through an overlay grid. Only coincident vertices and points
    /// lying on a source edge can take a value.
    pub(crate) fn restore_unrounded<'a>(
        &mut self,
        made: &Geometry,
        rows: impl Iterator<Item = RowRef<'a>>,
        project: impl Fn(Coord) -> Coord,
        tool: &str,
    ) -> Result<Option<Zm>, String> {
        self.restore_with_domain(made, rows, (None, RestoreWindow::default(), None), project, tool)
    }

    pub(crate) fn restore_unrounded_point(
        &mut self,
        made: &Geometry,
        row: RowRef<'_>,
        in_plane: Coord,
        tool: &str,
    ) -> Result<Option<Zm>, String> {
        self.restore_with_domain(
            made,
            std::iter::once(row),
            (None, RestoreWindow::default(), Some(in_plane)),
            crate::convert::to_plane,
            tool,
        )
    }

    pub(crate) fn restore_shapes<'a>(
        &mut self,
        made: &Geometry,
        inputs: impl Iterator<Item = Option<(Cow<'a, Geometry>, Cow<'a, Zm>)>>,
        domain: Extent,
        project: impl Fn(Coord) -> Coord,
        tool: &str,
    ) -> Result<Option<Zm>, String> {
        self.restore_shapes_in(
            made,
            inputs,
            (Precision::Overlay(overlay_tolerance(domain)), None),
            project,
            tool,
            (false, None, RestoreWindow::default()),
        )
    }

    /// The replacement already knows which output vertex each supplied value belongs to.
    /// Only its empty positions can take values from the previous shape.
    pub(crate) fn restore_replacement(
        &mut self,
        made: &Geometry,
        previous: (Cow<'_, Geometry>, Cow<'_, Zm>),
        explicit: Option<&Zm>,
        tool: &str,
    ) -> Result<Option<Zm>, String> {
        let previous = if let Some(order) = replacement_line_order(&previous.0, made, tool)? {
            (Cow::Borrowed(made), Cow::Owned(heights::picked(&previous.1, &order, tool)?))
        } else {
            previous
        };
        self.restore_shapes_in(
            made,
            std::iter::once(Some(previous)),
            (Precision::Exact, None),
            std::convert::identity,
            tool,
            (true, explicit, RestoreWindow::default()),
        )
    }

    fn restore_with_domain<'a>(
        &mut self,
        made: &Geometry,
        rows: impl Iterator<Item = RowRef<'a>>,
        (domain, window, made_point): (Option<Extent>, RestoreWindow<'_>, Option<Coord>),
        project: impl Fn(Coord) -> Coord,
        tool: &str,
    ) -> Result<Option<Zm>, String> {
        // The overlay can round twice and change grid size between those rounds.
        let precision = if made_point.is_some() {
            Precision::ComputedPoint
        } else {
            domain.map_or(Precision::Exact, |area| Precision::Overlay(overlay_tolerance(area)))
        };
        self.restore_shapes_in(
            made,
            rows.map(|row| row.geometry().zip(row.zm())),
            (precision, made_point),
            project,
            tool,
            (self.conflicts.is_none(), None, window),
        )
    }

    fn with_capacity_fallback(
        &mut self,
        restore: impl FnOnce(&mut Self) -> Result<Option<Zm>, RestoreError>,
    ) -> Result<Option<Zm>, String> {
        let mut attempt = self.clone();
        match restore(&mut attempt) {
            Ok(values) => {
                *self = attempt;
                Ok(values)
            }
            Err(RestoreError::Capacity) => {
                crate::control::check()?;
                self.oversized();
                Ok(None)
            }
            Err(RestoreError::Failed(error)) => Err(error),
        }
    }

    fn restore_shapes_in<'a>(
        &mut self,
        made: &Geometry,
        inputs: impl Iterator<Item = Option<(Cow<'a, Geometry>, Cow<'a, Zm>)>>,
        location: (Precision, Option<Coord>),
        project: impl Fn(Coord) -> Coord,
        tool: &str,
        options: (bool, Option<&Zm>, RestoreWindow<'_>),
    ) -> Result<Option<Zm>, String> {
        self.with_capacity_fallback(|attempt| attempt.try_restore_shapes(made, inputs, location, project, tool, options))
    }

    fn try_restore_shapes<'a>(
        &mut self,
        made: &Geometry,
        inputs: impl Iterator<Item = Option<(Cow<'a, Geometry>, Cow<'a, Zm>)>>,
        (precision, made_point): (Precision, Option<Coord>),
        project: impl Fn(Coord) -> Coord,
        tool: &str,
        (prefer_whole, explicit, RestoreWindow { extent: scope, blocked, filter_edges }): (bool, Option<&Zm>, RestoreWindow<'_>),
    ) -> Result<Option<Zm>, RestoreError> {
        let mut vertices = Vec::new();
        let mut window = None;
        let mut points = None;
        let mut dimensions = [explicit.and_then(Zm::z).is_some(), explicit.and_then(Zm::m).is_some()];
        let mut whole = None;
        let mut kept = [false; 2];
        let mut rows = inputs.peekable();
        while let Some(row) = rows.next() {
            crate::control::check()?;
            let Some((g, zm)) = row else { continue };
            if whole.is_none() && vertices.is_empty() && (prefer_whole || rows.peek().is_none()) {
                let place = if !matches!(precision, Precision::Overlay(_)) {
                    // Converting a multipoint to a point may choose one of several
                    // coincident values. A true whole feature keeps every occurrence.
                    heights::whole(&g, made)
                } else {
                    heights::retained_vertices(&g, made, tool)?
                };
                if let Some(place) = place {
                    let values = match place {
                        heights::Whole::Same => zm,
                        heights::Whole::Vertices(at) => Cow::Owned(heights::picked(&zm, &at, tool)?),
                    };
                    let lists = [values.z(), values.m()];
                    for (active, list) in dimensions.iter_mut().zip(lists) {
                        *active |= list.is_some();
                    }
                    // A whole feature keeps its vertex order. A compatible later source can
                    // still fill gaps in one of its ordinate arrays.
                    let fallback = rows.peek().is_some();
                    kept = lists.map(|list| list.is_some_and(|list| !fallback || list.iter().all(|v| v.is_finite())));
                    whole = Some(values);
                    continue;
                }
            }
            // Whole-feature arrays already follow stored vertex order. Index later sources
            // only for dimensions with gaps or without an array.
            let [z, m] = kept;
            let ordinates = [(!z).then_some(zm.z()).flatten(), (!m).then_some(zm.m()).flatten()];
            if ordinates.iter().all(Option::is_none) {
                continue;
            }
            for (active, supplied) in dimensions.iter_mut().zip(ordinates) {
                *active |= supplied.is_some();
            }
            let (budget, limit) = if let Some(window) = window {
                window
            } else {
                let available = rustgis_data::memory::thread_scratch();
                let point_bytes = made.coord_count().saturating_mul(2 * size_of::<(f64, f64)>());
                if filter_edges && point_bytes <= available / 8 {
                    points = Some(OutputPoints::new(made, &project, precision.search_radius(Coord::new(0.0, 0.0)))?);
                }
                let budget = if points.is_some() { available - point_bytes } else { available };
                (budget, budget / SOURCE_VERTEX_BYTES)
            };
            window = Some((budget, limit));
            Source::add(&mut vertices, &g, ordinates, &project, Window { extent: scope, limit, points: points.as_ref() })?;
        }
        let whole_dimensions = whole.as_deref().map_or([false; 2], |zm| [zm.z().is_some(), zm.m().is_some()]);
        if vertices.is_empty() && explicit.is_none() && dimensions == whole_dimensions {
            if let Some(blocked) = blocked {
                let kept = whole.as_deref().map_or([None; 2], |zm| [zm.z(), zm.m()]);
                for i in 0..blocked.vertices() {
                    if i.is_multiple_of(4096) {
                        crate::control::check()?;
                    }
                    let values = kept.map(|list| list.and_then(|v| v.get(i)).copied().unwrap_or(f64::NAN));
                    self.incompatible += usize::from(has_blocked_value(blocked, values, i));
                }
            }
            return Ok(whole.map(Cow::into_owned));
        }
        self.restore_paths(
            made,
            (vertices, window.map_or(0, |(budget, _)| budget)),
            (dimensions, whole.as_deref(), explicit, blocked),
            (precision, made_point),
            project,
            tool,
        )
        .map(Some)
    }

    pub(crate) fn scratch_was_refused(&self) -> bool {
        self.oversized > 0
    }

    pub(crate) fn restore_line_part(
        &mut self,
        made: &[Coord],
        original: &[Coord],
        zm: &Zm,
        offset: usize,
        project: impl Fn(Coord) -> Coord,
        tool: &str,
    ) -> Result<Option<Zm>, String> {
        self.with_capacity_fallback(|attempt| {
            let dimensions = [zm.z().is_some(), zm.m().is_some()];
            let mut vertices = Vec::new();
            let budget = rustgis_data::memory::thread_scratch();
            let limit = budget / SOURCE_VERTEX_BYTES;
            if original.len() > limit {
                return Err(RestoreError::Capacity);
            }
            vertices.try_reserve_exact(original.len())?;
            Source::add_part(
                &mut vertices,
                original,
                false,
                [zm.z(), zm.m()],
                (0, offset),
                &project,
                Window { extent: None, points: None, limit },
            )?;
            let mut part = Vec::new();
            part.try_reserve_exact(made.len())?;
            part.extend_from_slice(made);
            let geometry = Geometry::Line(vec![part]);
            attempt
                .restore_paths(&geometry, (vertices, budget), (dimensions, None, None, None), (Precision::Exact, None), project, tool)
                .map(Some)
        })
    }

    fn restore_paths(
        &mut self,
        made: &Geometry,
        (vertices, budget): (Vec<Vertex>, usize),
        (dimensions, whole, explicit, blocked): ([bool; 2], Option<&Zm>, Option<&Zm>, Option<&Zm>),
        (precision, made_point): (Precision, Option<Coord>),
        project: impl Fn(Coord) -> Coord,
        tool: &str,
    ) -> Result<Zm, RestoreError> {
        let offer_limit = budget.saturating_sub(vertices.len().saturating_mul(SOURCE_VERTEX_BYTES)) / (2 * size_of::<Offer>());
        let source = (!vertices.is_empty()).then(|| Source::indexed(vertices)).transpose()?;
        let [z, m] = dimensions;
        let (old_z, old_m) = (whole.and_then(Zm::z), whole.and_then(Zm::m));
        let (new_z, new_m) = (explicit.and_then(Zm::z), explicit.and_then(Zm::m));
        let mut ordinal = 0;
        let mut taken = Taken::with_vertex_capacity(z, m, made.coord_count())?;
        let mut candidates = Vec::new();
        let mut offers = Vec::new();
        if let Some(source) = &source {
            candidates.try_reserve_exact(source.vertices.len())?;
        }
        parts(made, |part, ring| {
            for (i, &c) in part.iter().enumerate() {
                if i.is_multiple_of(4096) {
                    crate::control::check()?;
                }
                let lookup = |new: Option<&[f64]>, old: Option<&[f64]>| -> Result<Option<f64>, String> {
                    let slot = |values: &[f64]| values.get(ordinal).copied().ok_or_else(|| heights::misplaced(tool));
                    match new.map(slot).transpose()?.filter(|v| v.is_finite()) {
                        Some(value) => Ok(Some(value)),
                        None => Ok(old.map(slot).transpose()?.filter(|v| v.is_finite())),
                    }
                };
                let pinned = [lookup(new_z, old_z)?, lookup(new_m, old_m)?];
                let mut placed = Placed::default();
                if let Some(source) = &source
                    && dimensions.into_iter().zip(pinned).any(|(active, v)| active && v.is_none())
                {
                    let at = made_point.unwrap_or_else(|| project(c));
                    let (positions, end) = adjacent(part, i, ring);
                    let candidates_at = positions.map(|pos| pos.and_then(|pos| part.get(pos)).map(|&p| project(p)));
                    let neighbors = candidates_at.map(|p| p.filter(|p| p.is_finite() && *p != at));
                    let site = Site { at, neighbors, end };
                    placed = source.locate(site, precision, &mut candidates)?;
                    for (axis, (range, pinned)) in placed.offers.iter().zip(pinned).enumerate() {
                        if pinned.is_some() || range.is_empty() {
                            continue;
                        }
                        for (i, &id) in candidates.get(range.clone()).into_iter().flatten().enumerate() {
                            if i.is_multiple_of(4096) {
                                crate::control::check()?;
                            }
                            let Some(matched) =
                                source.vertices.get(id).and_then(|v| v.match_at(site, precision)).filter(|m| m.offers_value)
                            else {
                                continue;
                            };
                            let Some(value) = matched.values.get(axis).copied().filter(|value| value.is_finite()) else { continue };
                            if offers.len() == offer_limit {
                                return Err(RestoreError::Capacity);
                            }
                            offers.try_reserve(1)?;
                            offers.push(Offer { at, axis, value, kept: false });
                        }
                    }
                }
                let mut interpolated = false;
                let mut missing = false;
                for ((((value, pinned), active), has_old), (between, at_vertex)) in placed
                    .values
                    .iter_mut()
                    .zip(pinned)
                    .zip(dimensions)
                    .zip([old_z.is_some(), old_m.is_some()])
                    .zip(placed.between.into_iter().zip(placed.vertex_dimensions))
                {
                    if let Some(pinned) = pinned {
                        *value = pinned;
                    } else {
                        interpolated |= between;
                        missing |= active && !has_old && !at_vertex && value.is_nan();
                    }
                }
                // Attribute the loss to the vertical-system mismatch once per point,
                // even where the input edges could not supply a value either.
                let incompatible = blocked.is_some_and(|v| has_blocked_value(v, placed.values, ordinal));
                ordinal += 1;
                self.interpolated += usize::from(interpolated);
                self.incompatible += usize::from(incompatible);
                self.missing += usize::from(missing && !incompatible);
                if let Some(conflicts) = &mut self.conflicts {
                    *conflicts += usize::from(placed.conflict);
                }
                taken.take_values(placed.values, tool)?;
            }
            Ok::<_, RestoreError>(())
        })?;
        let values = taken.zm(tool)?;
        self.coincident += count_unkept(made, &values, offers, &project, made_point)?;
        Ok(values)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    impl Notices {
        /// [`Notices::restore_near`] looking up every source edge.
        pub(crate) fn restore_in<'a>(
            &mut self,
            made: &Geometry,
            rows: impl Iterator<Item = RowRef<'a>>,
            domain: Extent,
            project: impl Fn(Coord) -> Coord,
            tool: &str,
        ) -> Result<Option<Zm>, String> {
            self.restore_rows(made, rows, domain, RestoreWindow::default(), project, tool)
        }
    }

    #[test]
    fn refusing_an_ordinate_lookup_preserves_cancellation() {
        let c = Coord::new;
        let source = source_fixture(Geometry::Line(vec![vec![c(0.0, 0.0), c(2.0, 0.0)]]), Some(vec![0.0; 2]), None);
        let made = Geometry::Line(vec![vec![c(1.0, 0.0), c(2.0, 0.0)]]);
        let control = crate::control::Control::cancelled_at_look(2);
        let _installed = crate::control::install(Some(control));
        let mut notices = Notices::default();
        let result = rustgis_data::threads::within_share(1, 600, || {
            notices.restore_unrounded(&made, source.features.rows(), std::convert::identity, "Dissolve")
        });
        assert_eq!(result.unwrap_err(), crate::control::CANCELLED);
        assert!(notices.losses("Dissolve").next().is_none());
    }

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
    fn overlay_zm_whole_feature_uses_compatible_values_at_missing_slots() {
        use rustgis_data::{GeometryType, Shape};
        let c = Coord::new;
        let line = Geometry::Line(vec![vec![c(0.0, 0.0), c(10.0, 0.0)]]);
        let build = |name, z, m| {
            let mut ds = Dataset::new(name, GeometryType::Polyline, vec![]);
            let values = Zm::new(Some(z), Some(m)).unwrap();
            ds.push_next_shape(Some(Shape::with_zm(line.clone(), values).unwrap()), vec![]);
            ds
        };
        let input = build("line", vec![f64::NAN, 10.0], vec![5.0, f64::NAN]);
        let mask = build("compatible source", vec![100.0, 90.0], vec![50.0, 60.0]);
        let domain = line.extent();
        let cut = Geometry::Line(vec![vec![c(0.0, 0.0), c(5.0, 0.0)]]);
        for (made, z, m, interpolated) in [(&line, [100.0, 10.0], [5.0, 60.0], false), (&cut, [100.0, 95.0], [5.0, 55.0], true)] {
            let mut notices = Notices::default();
            let values = notices
                .restore_in(made, input.features.rows().chain(mask.features.rows()), domain, std::convert::identity, "Clip")
                .unwrap()
                .unwrap();
            assert_eq!(values.z().unwrap(), z, "{interpolated}");
            assert_eq!(values.m().unwrap(), m, "{interpolated}");
            let loss = notices.losses("Clip").map(|loss| loss.code).collect::<Vec<_>>();
            assert_eq!(loss, if interpolated { vec![LossCode::ApproximatedZm] } else { vec![] });
        }
    }

    fn source_fixture(geometry: Geometry, z: Option<Vec<f64>>, m: Option<Vec<f64>>) -> Dataset {
        use rustgis_data::{GeometryType, Shape};
        let mut ds = Dataset::new("source", GeometryType::Polyline, vec![]);
        ds.push_next_shape(Some(Shape::with_zm(geometry, Zm::new(z, m).unwrap()).unwrap()), vec![]);
        ds
    }

    #[test]
    fn union_counts_each_blocked_vertex_once_when_input_edges_cannot_supply_values() {
        let c = Coord::new;
        let square = |a, b| Geometry::Polygon(vec![vec![vec![c(a, a), c(b, a), c(b, b), c(a, b), c(a, a)]]]);
        let outer = square(0.0, 10.0);
        let domain = outer.extent();
        let inner = square(2.0, 4.0);
        let scope = search_extent(inner.extent(), domain);
        let source = source_fixture(outer, Some(vec![10.0; 5]), None);
        for measure in [None, Some(vec![40.0; 5])] {
            let mask = source_fixture(inner.clone(), Some(vec![30.0; 5]), measure);
            let mut notices = Notices::default();
            let zm = notices
                .restore_with_blocked_overlay(
                    &inner,
                    source.features.row(0).unwrap(),
                    mask.features.row(0).unwrap(),
                    (domain, scope),
                    "Union",
                )
                .unwrap()
                .unwrap();
            assert!(zm.z().unwrap().iter().all(|v| v.is_nan()));
            assert!(zm.m().is_none());
            assert_eq!(notices.incompatible, 5);
            assert_eq!(notices.missing, 0);
        }
    }

    #[test]
    fn overlay_zm_whole_mask_keeps_all_active_dimensions() {
        let c = Coord::new;
        let square = |a, b| Geometry::Polygon(vec![vec![vec![c(a, a), c(b, a), c(b, b), c(a, b), c(a, a)]]]);
        let outer = square(0.0, 10.0);
        let domain = outer.extent();
        let input = source_fixture(outer, Some(vec![0.0, -2.0, 5.0, 1.0, 0.0]), None);
        let inside = square(2.0, 4.0);
        let m = vec![12.0, 10.0, 8.0, 6.0, 12.0];
        let mask = source_fixture(inside.clone(), None, Some(m.clone()));
        let mut notices = Notices::default();
        let zm = notices
            .restore_rows(
                &inside,
                input.features.rows().chain(mask.features.rows()),
                domain,
                RestoreWindow { extent: Some(search_extent(inside.extent(), domain)), ..RestoreWindow::default() },
                std::convert::identity,
                "Clip",
            )
            .unwrap()
            .unwrap();
        assert_eq!(zm.m().unwrap(), m);
        assert!(zm.z().is_some_and(|z| z.len() == 5 && z.iter().all(|v| v.is_nan())), "{zm:?}");
        let losses = notices.losses("Clip").collect::<Vec<_>>();
        assert!(matches!(&losses[..], [loss] if loss.code == LossCode::DroppedZm && loss.text.contains("5 point(s)")), "{losses:?}");
    }

    #[test]
    fn overlay_zm_ignores_coincident_losses_in_unused_mask_values() {
        let c = Coord::new;
        let input = source_fixture(
            Geometry::Line(vec![vec![c(-2.0, 0.0), c(0.0, 0.0), c(2.0, 0.0)]]),
            Some(vec![-2.0, 0.0, 2.0]),
            Some(vec![12.0, 10.0, 8.0]),
        );
        let mask = source_fixture(
            Geometry::Line(vec![vec![c(0.0, -1.0), c(0.0, 0.0), c(0.0, 0.0), c(0.0, 1.0)]]),
            Some(vec![20.0, 30.0, 40.0, 50.0]),
            Some(vec![40.0, 30.0, 20.0, 10.0]),
        );
        let made = Geometry::Line(vec![vec![c(-1.0, 0.0), c(0.0, 0.0), c(1.0, 0.0)]]);
        let mut notices = Notices::default();
        let values = notices
            .restore_in(&made, input.features.rows().chain(mask.features.rows()), made.extent(), std::convert::identity, "Clip")
            .unwrap()
            .unwrap();
        assert_eq!(values.z().unwrap(), [-1.0, 0.0, 1.0]);
        assert_eq!(values.m().unwrap(), [11.0, 10.0, 9.0]);
        let notices = notices.losses("Clip").collect::<Vec<_>>();
        assert!(!notices.iter().any(|loss| loss.code == LossCode::DroppedZm), "{notices:?}");
    }

    #[test]
    fn overlay_zm_says_when_a_rotated_ring_loses_its_closing_value() {
        let c = Coord::new;
        let a = c(0.0, 0.0);
        let source = Geometry::Polygon(vec![vec![vec![a, c(10.0, 0.0), c(10.0, 10.0), c(0.0, 10.0), a]]]);
        let made = Geometry::Polygon(vec![vec![vec![c(5.0, 0.0), c(5.0, 10.0), c(0.0, 10.0), a, c(5.0, 0.0)]]]);
        for close in [0.0, 13.0] {
            let (_, notices) = overlay_fixture(source.clone(), vec![0.0, -5.0, 20.0, 15.0, close], vec![12.0, 10.0, 8.0, 6.0, 12.0], &made);
            let losses = notices.losses("Clip").filter(|loss| loss.code == LossCode::DroppedZm).collect::<Vec<_>>();
            if close == 0.0 {
                assert!(losses.is_empty(), "{losses:?}");
            } else {
                assert!(
                    matches!(&losses[..], [loss] if loss.text.contains("1 point(s)") && loss.text.contains("coincident")),
                    "{losses:?}"
                );
            }
        }
    }

    #[test]
    fn overlay_zm_keeps_both_ring_ends_when_the_cut_keeps_their_order() {
        let c = Coord::new;
        let a = c(0.0, 0.0);
        let source = Geometry::Polygon(vec![vec![vec![a, c(10.0, 0.0), c(10.0, 10.0), c(0.0, 10.0), a]]]);
        let ring = vec![a, c(5.0, 0.0), c(5.0, 10.0), c(0.0, 10.0), a];
        for reversed in [false, true] {
            let mut piece = ring.clone();
            if reversed {
                piece.reverse();
            }
            let (values, notices) = overlay_fixture(
                source.clone(),
                vec![0.0, -5.0, 20.0, 15.0, 13.0],
                vec![12.0, 10.0, 8.0, 6.0, 4.0],
                &Geometry::Polygon(vec![vec![piece]]),
            );
            let (z, m) = if reversed { ([13.0, 0.0], [4.0, 12.0]) } else { ([0.0, 13.0], [12.0, 4.0]) };
            let edges = |values: &[f64]| [*values.first().unwrap(), *values.last().unwrap()];
            assert_eq!(edges(values.z().unwrap()), z, "{values:?}");
            assert_eq!(edges(values.m().unwrap()), m, "{values:?}");
            assert!(!notices.losses("Clip").any(|loss| loss.code == LossCode::DroppedZm));
        }
    }

    #[test]
    fn overlay_zm_indexes_only_edges_that_can_reach_the_piece() {
        let c = Coord::new;
        let own = Geometry::Line(vec![(0..10_000).map(|i| c(f64::from(i), f64::from(i))).collect()]);
        let z: Vec<f64> = (0..10_000).map(f64::from).collect();
        let m: Vec<f64> = z.iter().map(|v| 10_000.0 - v).collect();
        let made = Geometry::Line(vec![vec![c(23.25, 23.25), c(24.75, 24.75)]]);
        let scope = search_extent(made.extent(), own.extent());
        let mut records = Vec::new();
        Source::add(
            &mut records,
            &own,
            [Some(&z), Some(&m)],
            std::convert::identity,
            Window { extent: Some(scope), limit: 4, points: None },
        )
        .unwrap();
        let positions = records.iter().map(|v| v.at).collect::<Vec<_>>();
        assert_eq!(positions, [c(23.0, 23.0), c(24.0, 24.0)]);
        let source = Source::indexed(records).unwrap();
        let matched =
            source.locate(Site { at: c(24.75, 24.75), neighbors: [None; 2], end: None }, Precision::Exact, &mut Vec::new()).unwrap();
        assert!((matched.values[0] - 24.75).abs() < 1e-10);
        assert!((matched.values[1] - 9975.25).abs() < 1e-10);
    }

    #[test]
    fn dissolve_ignores_blend_roundoff_but_counts_a_real_height_difference() {
        let c = Coord::new;
        let a = c(0.0, 0.0);
        let b = c(10.0, 0.0);
        let cut = c(3.0, 0.0);
        let (start, end, t) = (1.0, 0.3, 0.3);
        // Two ways to evaluate the same sloping plane's height at x=3.
        let stored = start + (end - start) * t;
        let blended = start * (1.0 - t) + end * t;
        assert_ne!(stored, blended);
        let edge = source_fixture(Geometry::Line(vec![vec![a, b]]), Some(vec![start, end]), None);
        let made = Geometry::Line(vec![vec![cut, b]]);
        for (height, count) in [(stored, 0), (stored + 0.001, 1)] {
            let vertex = source_fixture(Geometry::Point(cut), Some(vec![height]), None);
            for edge_first in [true, false] {
                let (first, next) = if edge_first { (&edge, &vertex) } else { (&vertex, &edge) };
                let mut notices = Notices::with_conflicts();
                let values = notices
                    .restore_unrounded(&made, first.features.rows().chain(next.features.rows()), std::convert::identity, "Dissolve")
                    .unwrap()
                    .unwrap();
                assert_eq!(values.z().unwrap()[0], if edge_first { blended } else { height });
                assert_eq!(notices.conflicts, Some(count));
            }
        }
    }

    #[test]
    fn dissolve_boundary_index_matches_full_lookup() {
        let c = Coord::new;
        let mut seed = 723_u32;
        let mut random = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            f64::from((seed >> 16) % 20)
        };
        for scene in 0..192 {
            let mut source = Dataset::new("source", rustgis_data::GeometryType::Polyline, vec![]);
            let mut output = Vec::new();
            let mut area = Extent::EMPTY;
            for i in 0..40 {
                let (x, y) = (random(), random());
                let (a, b, d) = (c(x, y), c(x + 2.0, y + 2.0), c(x + 4.0, y));
                let tree =
                    if scene % 2 == 0 { Geometry::Line(vec![vec![a, b, d, a]]) } else { Geometry::Polygon(vec![vec![vec![a, b, d, a]]]) };
                area = area.union(&tree.extent());
                let z = vec![random(), random(), random(), random()];
                let m = vec![random(), random(), f64::NAN, random()];
                source.push_next_shape(Some(rustgis_data::Shape::with_zm(tree, Zm::new(Some(z), Some(m)).unwrap()).unwrap()), vec![]);
                if i % 9 == scene % 9 {
                    let at = c(x + 1.0, if scene % 3 == 0 { (y + 1.0).next_up() } else { y + 1.0 });
                    output.push(vec![a, at, b, d, a]);
                }
            }
            let made = if scene % 2 == 0 {
                Geometry::Line(output)
            } else {
                Geometry::Polygon(output.into_iter().map(|ring| vec![ring]).collect())
            };
            let restore = |filter_edges| {
                let mut notices = Notices::with_conflicts();
                let domain = (scene % 3 != 1).then_some(area);
                let place = RestoreWindow { filter_edges, ..RestoreWindow::default() };
                let values = notices
                    .restore_with_domain(&made, source.features.rows(), (domain, place, None), std::convert::identity, "Dissolve")
                    .unwrap();
                (values, notices.losses("Dissolve").map(|loss| (loss.code, loss.text)).collect::<Vec<_>>())
            };
            assert_eq!(restore(true), restore(false), "scene {scene}");
        }
    }

    #[test]
    fn dissolve_boundary_index_uses_the_same_scratch_as_source_edges() {
        let c = Coord::new;
        let mut source = Dataset::new("source", rustgis_data::GeometryType::Polygon, vec![]);
        let boundary = vec![c(0.0, 0.0), c(10.0, 0.0), c(10.0, 10.0), c(0.0, 10.0), c(0.0, 0.0)];
        let made = Geometry::Polygon(vec![vec![boundary]]);
        let interior = vec![c(3.0, 3.0), c(4.0, 3.0), c(4.0, 4.0), c(3.0, 4.0), c(3.0, 3.0)];
        let add = |dataset: &mut Dataset, geometry: Geometry, z| {
            let zm = Zm::new(Some(vec![z; geometry.coord_count()]), None).unwrap();
            dataset.push_next_shape(Some(rustgis_data::Shape::with_zm(geometry, zm).unwrap()), vec![]);
        };
        add(&mut source, made.clone(), 7.0);
        for _ in 0..18 {
            add(&mut source, Geometry::Polygon(vec![vec![interior.clone()]]), 20.0);
        }
        let result = |scratch| {
            rustgis_data::threads::within_share(1, scratch, || {
                let mut notices = Notices::with_conflicts();
                let value = notices.restore_dissolve(&made, source.features.rows(), Some(made.extent()), 95).unwrap();
                (value, notices.oversized)
            })
        };
        let (restored, oversized) = result(4 * 1024);
        assert_eq!(restored.unwrap().z().unwrap(), [7.0; 5]);
        assert_eq!(oversized, 0);
        let (restored, oversized) = result(600);
        assert!(restored.is_none());
        assert_eq!(oversized, 1);
    }

    #[test]
    fn overlay_only_checks_coincident_values_from_the_selected_input() {
        let c = Coord::new;
        let repeated = Geometry::Line(vec![vec![c(0.0, 0.0), c(10.0, 0.0), c(0.0, 0.0)]]);
        let made = Geometry::Line(vec![vec![c(0.0, 0.0), c(10.0, 0.0)]]);
        let input = source_fixture(repeated.clone(), Some(vec![0.0, 10.0, 20.0]), None);
        let mask = source_fixture(repeated, Some(vec![100.0, 110.0, 120.0]), None);
        let mut notices = Notices::default();
        let restored = notices
            .restore_in(&made, input.features.rows().chain(mask.features.rows()), made.extent(), std::convert::identity, "Clip")
            .unwrap()
            .unwrap();
        assert_eq!(restored.z().unwrap(), [0.0, 10.0]);
        assert_eq!(notices.coincident, 1);
        let mut whole = Notices::default();
        let geometry = input.features.geometry(0).unwrap();
        let restored = whole
            .restore_in(&geometry, input.features.rows().chain(mask.features.rows()), made.extent(), std::convert::identity, "Clip")
            .unwrap()
            .unwrap();
        assert_eq!(restored.z().unwrap(), [0.0, 10.0, 20.0]);
        assert_eq!(whole.coincident, 0);
    }

    #[test]
    fn a_rebuilt_crossing_is_quiet_only_if_both_values_survive() {
        let c = Coord::new;
        let origin = c(0.0, 0.0);
        let line = Geometry::Line(vec![vec![c(-4.0, -4.0), origin, c(4.0, 4.0), c(-4.0, 4.0), origin, c(4.0, -4.0)]]);
        let source = source_fixture(line, Some(vec![1.0, 2.0, 3.0, 49.0, 50.0, 51.0]), None);
        for (second, expected, lost) in
            [(vec![c(-2.0, 2.0), origin, c(2.0, -2.0)], 50.0, 0), (vec![c(-2.0, -2.0), origin, c(2.0, 2.0)], 2.0, 1)]
        {
            let made = Geometry::Line(vec![vec![c(-2.0, -2.0), origin, c(2.0, 2.0)], second]);
            let mut notices = Notices::default();
            let values = notices.restore_unrounded(&made, source.features.rows(), std::convert::identity, "Clip").unwrap().unwrap();
            assert_eq!(values.z().unwrap()[1], 2.0);
            assert_eq!(values.z().unwrap()[4], expected);
            assert_eq!(notices.coincident, lost);
        }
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
