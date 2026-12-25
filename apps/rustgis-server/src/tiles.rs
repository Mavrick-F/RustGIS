//! Vector tiles (Mapbox Vector Tile 2.1) of the layers as they are now, on the WebMercatorQuad
//! grid. Tiles are made when asked for and kept until the next edit.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use rustgis_data::esrijson::esri_rings;
use rustgis_data::loss::LossCode;
use rustgis_data::raster::Crs;
use rustgis_data::{Geometry, ValueRef};
use rustgis_geom::{Coord, Extent};
use rustgis_tiles::mvt::{self, GeomKind};

use crate::world::{Said, Served, World};

/// Half the width of the world in Web Mercator, in metres.
pub const HALF: f64 = 20_037_508.342_789_244;
pub const MAX_ZOOM: u8 = 22;
const EXTENT: f64 = 4096.0;
const BUFFER: f64 = 64.0;
/// Most features and vertices in one tile.
const MAX_FEATURES: usize = 100_000;
const MAX_VERTICES: usize = 4_000_000;
const CACHE_MAX: usize = 64 << 20;

/// A tile, and what was left out of it.
#[derive(Clone)]
pub struct Tile {
    pub bytes: Arc<Vec<u8>>,
    pub losses: Vec<Said>,
}

type Key = (Vec<usize>, u8, u32, u32);

#[derive(Default)]
struct Kept {
    generation: i64,
    size: usize,
    tiles: HashMap<Key, Tile>,
}

#[derive(Default)]
pub struct Cache(Mutex<Kept>);

impl Cache {
    /// The tile of some layers, made if it isn't kept.
    pub fn tile(&self, world: &World, layers: &[&Arc<Served>], z: u8, x: u32, y: u32) -> Result<Tile, String> {
        let key = (layers.iter().map(|l| l.at).collect::<Vec<_>>(), z, x, y);
        let kept = || self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        {
            let held = kept();
            if held.generation == world.generation
                && let Some(t) = held.tiles.get(&key)
            {
                return Ok(t.clone());
            }
        }
        let tile = make(layers, z, x, y)?;
        let mut held = kept();
        // A slow request of an older world leaves the newer one's tiles.
        if held.generation < world.generation || held.size > CACHE_MAX {
            *held = Kept { generation: world.generation, ..Kept::default() };
        }
        if held.generation == world.generation {
            held.size += tile.bytes.len() + 128;
            held.tiles.insert(key, tile.clone());
        }
        Ok(tile)
    }
}

/// Whether a zoom has a tile.
pub fn exists(z: u8, x: u32, y: u32) -> bool {
    z <= MAX_ZOOM && x < 1 << z && y < 1 << z
}

/// A tile's box in Web Mercator.
pub fn bounds(z: u8, x: u32, y: u32) -> Extent {
    let size = 2.0 * HALF / f64::from(1u32 << z);
    let (left, top) = (-HALF + f64::from(x) * size, HALF - f64::from(y) * size);
    Extent { min_x: left, min_y: top - size, max_x: left + size, max_y: top }
}

fn make(layers: &[&Arc<Served>], z: u8, x: u32, y: u32) -> Result<Tile, String> {
    let tile = bounds(z, x, y);
    let unit = tile.width() / EXTENT;
    let around = Extent {
        min_x: tile.min_x - BUFFER * unit,
        min_y: tile.min_y - BUFFER * unit,
        max_x: tile.max_x + BUFFER * unit,
        max_y: tile.max_y + BUFFER * unit,
    };
    let (mut out, mut losses) = (Vec::new(), Vec::new());
    let (mut small, mut over, mut vertices) = (0usize, 0usize, 0usize);
    for l in layers {
        let own = l.crs();
        let to = own.to(Crs::WebMercator)?;
        let near = Crs::WebMercator.to(own)?.extent(&around).padded(0.01, 0.0);
        let env = rustgis_data::query::Env::default();
        let mut features = Vec::new();
        for (row, b) in l.boxes.iter().enumerate() {
            if b.is_empty() || (!near.is_empty() && !near.intersects(b)) {
                continue;
            }
            if l.filter.as_ref().is_some_and(|e| !rustgis_data::query::matches(e, &l.data, row, &env)) {
                continue;
            }
            let Some(g) = l.data.features.geometry(row).and_then(|g| to.whole_geometry(g)) else { continue };
            let e = g.extent();
            if !e.intersects(&around) {
                continue;
            }
            // Smaller than a unit of the grid: there is nothing of it to draw.
            if !matches!(g, Geometry::Point(_) | Geometry::MultiPoint(_)) && e.width().max(e.height()) < unit {
                small += 1;
                continue;
            }
            vertices += g.coord_count();
            if features.len() >= MAX_FEATURES || vertices > MAX_VERTICES {
                over += 1;
                continue;
            }
            let (kind, geometry) =
                shape(&g, &around, |c| [((c.x - tile.min_x) / unit).round() as f32, ((tile.max_y - c.y) / unit).round() as f32]);
            if geometry.is_empty() {
                continue;
            }
            let props = (0..l.data.fields.len())
                .filter_map(|f| property(l.data.features.value(row, f)).map(|v| (l.field_name(f).to_string(), v)))
                .collect();
            features.push(mvt::Feature { id: u64::try_from(l.oid(row)).ok(), kind, geometry, props });
        }
        if !features.is_empty() {
            out.push(mvt::Layer { name: l.slug.clone(), extent: EXTENT as u32, features });
        }
    }
    if over > 0 {
        losses.push(Said { code: LossCode::DroppedOverLimit, text: format!("{over} features are past what one tile holds: zoom in") });
    }
    if small > 0 {
        losses.push(Said { code: LossCode::ApproximatedOverview, text: format!("{small} features are too small to draw at this zoom") });
    }
    Ok(Tile { bytes: Arc::new(mvt::encode(&mvt::Tile { layers: out })), losses })
}

fn property(v: ValueRef<'_>) -> Option<mvt::Value> {
    Some(match v {
        ValueRef::Null => return None,
        ValueRef::Bool(b) => mvt::Value::Bool(b),
        ValueRef::Text(t) => mvt::Value::String(t.to_string()),
        ValueRef::Date(_) | ValueRef::DateTime(_) => mvt::Value::String(v.to_string()),
        ValueRef::Int(n) => mvt::Value::Number(n as f64),
        ValueRef::Float(n) => mvt::Value::Number(n),
    })
}

/// A geometry cut to a box and put on the tile's grid.
fn shape(g: &Geometry, cut: &Extent, on: impl Fn(Coord) -> [f32; 2]) -> (GeomKind, Vec<Vec<[f32; 2]>>) {
    let grid = |part: &[Coord]| {
        let mut out: Vec<[f32; 2]> = Vec::with_capacity(part.len());
        for c in part {
            let at = on(*c);
            if out.last() != Some(&at) {
                out.push(at);
            }
        }
        out
    };
    match g {
        Geometry::Point(c) => (GeomKind::Point, vec![*c].into_iter().filter(|c| cut.contains(*c)).map(|c| vec![on(c)]).collect()),
        Geometry::MultiPoint(p) => (GeomKind::Point, p.iter().filter(|c| cut.contains(**c)).map(|c| vec![on(*c)]).collect()),
        Geometry::Line(parts) => {
            let cut_parts = parts.iter().flat_map(|p| cut_line(p, cut));
            (GeomKind::LineString, cut_parts.map(|p| grid(&p)).filter(|p| p.len() > 1).collect())
        }
        Geometry::Polygon(polygons) => {
            let mut out = Vec::new();
            for polygon in polygons {
                // Clockwise outside, as a tile has it with y downwards, and holes the other way.
                let (rings, _) = esri_rings(std::slice::from_ref(polygon));
                for (at, ring) in rings.iter().enumerate() {
                    let ring = grid(&cut_ring(ring, cut));
                    if ring.len() >= 4 && mvt::ring_area(&ring) != 0.0 {
                        out.push(ring);
                    } else if at == 0 {
                        // Without its outer ring a hole would be read as another polygon's.
                        break;
                    }
                }
            }
            (GeomKind::Polygon, out)
        }
    }
}

/// The parts of a line inside a box (Liang and Barsky's clipping of each segment).
fn cut_line(line: &[Coord], cut: &Extent) -> Vec<Vec<Coord>> {
    let mut out: Vec<Vec<Coord>> = Vec::new();
    let mut going = false;
    for w in line.windows(2) {
        let [a, b] = w else { continue };
        let (dx, dy) = (b.x - a.x, b.y - a.y);
        let (mut t0, mut t1) = (0.0f64, 1.0f64);
        let sides = [(-dx, a.x - cut.min_x), (dx, cut.max_x - a.x), (-dy, a.y - cut.min_y), (dy, cut.max_y - a.y)];
        let inside = sides.iter().all(|&(p, q)| {
            if p == 0.0 {
                return q >= 0.0;
            }
            let r = q / p;
            if p < 0.0 {
                t0 = t0.max(r)
            } else {
                t1 = t1.min(r)
            }
            t0 <= t1
        });
        if !inside {
            going = false;
            continue;
        }
        let at = |t: f64| Coord { x: a.x + t * dx, y: a.y + t * dy };
        let (from, to) = (if t0 > 0.0 { at(t0) } else { *a }, if t1 < 1.0 { at(t1) } else { *b });
        match out.last_mut().filter(|_| going && t0 == 0.0) {
            Some(part) => part.push(to),
            None => out.push(vec![from, to]),
        }
        going = t1 == 1.0;
    }
    out
}

/// A ring cut to a box (Sutherland and Hodgman): closed, or empty.
fn cut_ring(ring: &[Coord], cut: &Extent) -> Vec<Coord> {
    let mut points = ring.to_vec();
    points.pop();
    let sides: [(bool, f64, f64); 4] = [(true, cut.min_x, 1.0), (true, cut.max_x, -1.0), (false, cut.min_y, 1.0), (false, cut.max_y, -1.0)];
    for (is_x, limit, sign) in sides {
        let off = |c: &Coord| (if is_x { c.x } else { c.y } - limit) * sign;
        let mut kept = Vec::with_capacity(points.len() + 4);
        let Some(mut before) = points.last().copied() else { return Vec::new() };
        for &c in &points {
            let (d0, d1) = (off(&before), off(&c));
            if (d0 < 0.0) != (d1 < 0.0) {
                let t = d0 / (d0 - d1);
                kept.push(Coord { x: before.x + t * (c.x - before.x), y: before.y + t * (c.y - before.y) });
            }
            if d1 >= 0.0 {
                kept.push(c);
            }
            before = c;
        }
        points = kept;
    }
    points.extend(points.first().copied());
    points
}

#[cfg(test)]
mod tests {
    use super::*;

    const BOX: Extent = Extent { min_x: 0.0, min_y: 0.0, max_x: 10.0, max_y: 10.0 };

    fn at(p: &[(f64, f64)]) -> Vec<Coord> {
        p.iter().map(|&(x, y)| Coord { x, y }).collect()
    }

    #[test]
    fn a_line_leaving_and_coming_back_is_two_parts() {
        let parts = cut_line(&at(&[(-5.0, 5.0), (5.0, 5.0), (5.0, 15.0), (7.0, 15.0), (7.0, 5.0)]), &BOX);
        assert_eq!(parts, [at(&[(0.0, 5.0), (5.0, 5.0), (5.0, 10.0)]), at(&[(7.0, 10.0), (7.0, 5.0)])]);
        assert!(cut_line(&at(&[(-5.0, -5.0), (-1.0, 20.0)]), &BOX).is_empty());
    }

    #[test]
    fn a_ring_around_the_box_becomes_it_and_one_outside_goes() {
        let around = cut_ring(&at(&[(-5.0, -5.0), (-5.0, 15.0), (15.0, 15.0), (15.0, -5.0), (-5.0, -5.0)]), &BOX);
        assert_eq!(rustgis_data::geometry::ring_area(&around).abs(), 100.0);
        assert!(cut_ring(&at(&[(20.0, 0.0), (21.0, 0.0), (21.0, 1.0), (20.0, 0.0)]), &BOX).is_empty());
    }

    #[test]
    fn the_first_tile_is_the_world_and_there_is_one() {
        assert_eq!(bounds(0, 0, 0).width(), 2.0 * HALF);
        assert!(exists(0, 0, 0) && !exists(0, 1, 0) && !exists(MAX_ZOOM + 1, 0, 0));
    }
}
