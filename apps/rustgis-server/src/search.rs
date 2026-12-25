//! Finding, ordering and summing up a layer's rows, for both families of protocols.

use std::cmp::Ordering;
use std::collections::HashMap;

use geo::{Contains, Intersects};
use rustgis_data::esripbf_write::OutValue;
use rustgis_data::query::{self, Env, Expr};
use rustgis_data::raster::{Crs, Reprojection};
use rustgis_data::value::cmp_values;
use rustgis_data::{Dataset, Geometry, Value};
use rustgis_engine::analysis::convert::to_geo;
use rustgis_geom::{Coord, Extent};

use crate::world::Served;

/// Rows below which one thread looks at them all.
const SPLIT_FROM: usize = 50_000;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Relation {
    Intersects,
    /// Their boxes meet.
    Boxes,
    /// The shape contains the feature.
    Contains,
    /// The feature contains the shape.
    Within,
}

/// A place to look in, in a system of its own.
pub struct Area {
    shape: Geometry,
    solid: geo::Geometry<f64>,
    /// The shape itself is a box, which a test is quick for.
    is_box: Option<Extent>,
    relation: Relation,
    /// From the layer's coordinates to the shape's; `None` when they are the same.
    to_shape: Option<Reprojection>,
    /// The shape's box in the layer's coordinates, a little larger where they differ.
    around: Extent,
}

/// Several points nearer than this to a shape's outline make no sense to look for one by one.
const MAX_SHAPE: usize = 20_000;

impl Area {
    pub fn new(layer: &Served, shape: Geometry, crs: Crs, relation: Relation) -> Result<Area, String> {
        if shape.coord_count() > MAX_SHAPE {
            return Err(format!("the query's geometry has more than {MAX_SHAPE} vertices"));
        }
        let own = layer.crs();
        let extent = shape.extent();
        let (to_shape, around) = if crs == own {
            (None, extent)
        } else {
            // The box turned into the layer's system may bulge between its sampled edges.
            (Some(own.to(crs)?), crs.to(own)?.extent(&extent).padded(0.01, 0.0))
        };
        // A place on the box's edge comes out of a conversion a hair to either side of it.
        let hair = if to_shape.is_some() {
            1e-12 * [extent.min_x, extent.min_y, extent.max_x, extent.max_y].map(f64::abs).into_iter().fold(0.0, f64::max)
        } else {
            0.0
        };
        let is_box = box_of(&shape).map(|b| b.padded(0.0, hair));
        Ok(Area { solid: to_geo(&shape), shape, is_box, relation, to_shape, around })
    }

    fn holds(&self, geometry: Option<&Geometry>, bounds: &Extent) -> bool {
        // An empty box in the layer's system (a place its projection doesn't reach) rules nothing out.
        if bounds.is_empty() || (!self.around.is_empty() && !self.around.intersects(bounds)) {
            return false;
        }
        let Some(g) = geometry else { return false };
        let converted;
        let g = match &self.to_shape {
            None => g,
            Some(to) => match to.whole_geometry(g) {
                Some(there) => {
                    converted = there;
                    &converted
                }
                None => return false,
            },
        };
        match (self.relation, self.is_box) {
            (Relation::Boxes, _) => g.extent().intersects(&self.shape.extent()),
            (Relation::Intersects, Some(b)) => g.intersects_extent(&b),
            (Relation::Contains, Some(b)) => {
                let e = g.extent();
                b.contains(Coord { x: e.min_x, y: e.min_y }) && b.contains(Coord { x: e.max_x, y: e.max_y })
            }
            (Relation::Intersects, None) => to_geo(g).intersects(&self.solid),
            (Relation::Contains, None) => self.solid.contains(&to_geo(g)),
            (Relation::Within, _) => to_geo(g).contains(&self.solid),
        }
    }
}

/// The box a polygon is, if it is one.
fn box_of(g: &Geometry) -> Option<Extent> {
    let Geometry::Polygon(polygons) = g else { return None };
    let [rings] = polygons.as_slice() else { return None };
    let [ring] = rings.as_slice() else { return None };
    let e = g.extent();
    let corner = |c: &Coord| (c.x == e.min_x || c.x == e.max_x) && (c.y == e.min_y || c.y == e.max_y);
    (ring.len() == 5 && ring.iter().all(corner) && ring.windows(2).all(|w| (w[0].x == w[1].x) != (w[0].y == w[1].y))).then_some(e)
}

#[derive(Default)]
pub struct Filter {
    pub clause: Option<Expr>,
    pub area: Option<Area>,
    /// Object ids; an id the layer doesn't have finds nothing.
    pub ids: Option<Vec<i64>>,
}

/// Reads a `where` clause as Esri's clients write one: SQL's `DATE '…'` and `TIMESTAMP '…'` are
/// text RustGIS compares with dates as it is.
pub fn clause(text: &str, ds: &Dataset) -> Result<Option<Expr>, String> {
    let plain: String = text.split_whitespace().collect();
    if plain.is_empty() || plain == "1=1" {
        return Ok(None);
    }
    query::parse(&without_date_words(text), ds).map(Some)
}

fn without_date_words(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut quote: Option<char> = None;
    for c in text.chars() {
        if let Some(q) = quote {
            quote = (c != q).then_some(q);
        } else if c == '\'' || c == '"' {
            if c == '\'' {
                let before = out.trim_end();
                for word in ["timestamp", "date"] {
                    let start = before.len().wrapping_sub(word.len());
                    let alone = |i: usize| !before.get(..i).unwrap_or_default().ends_with(|c: char| c.is_alphanumeric() || c == '_');
                    if before.get(start..).is_some_and(|w| w.eq_ignore_ascii_case(word)) && alone(start) {
                        out.truncate(start);
                        break;
                    }
                }
            }
            quote = Some(c);
        }
        out.push(c);
    }
    out
}

/// The rows a filter leaves, in the layer's order.
pub fn rows(layer: &Served, filter: &Filter) -> Vec<usize> {
    let env = Env::default();
    let ds = &layer.data;
    let keep = |row: usize| {
        let bounds = layer.boxes.get(row).copied().unwrap_or_default();
        filter.area.as_ref().is_none_or(|a| a.holds(ds.features.geometry(row), &bounds))
            && filter.clause.as_ref().is_none_or(|e| query::matches(e, ds, row, &env))
            && layer.filter.as_ref().is_none_or(|e| query::matches(e, ds, row, &env))
    };
    if let Some(ids) = &filter.ids {
        let mut found: Vec<usize> = ids.iter().filter_map(|&id| layer.row_of(id)).collect();
        found.sort_unstable();
        found.dedup();
        found.retain(|&row| keep(row));
        return found;
    }
    let all = layer.len();
    if filter.area.is_none() && filter.clause.is_none() && layer.filter.is_none() {
        return (0..all).collect();
    }
    let threads = if all < SPLIT_FROM { 1 } else { rustgis_data::threads::max() };
    if threads < 2 {
        return (0..all).filter(|&r| keep(r)).collect();
    }
    let size = all.div_ceil(threads);
    let part = |at: usize| (at * size..((at + 1) * size).min(all)).filter(|&r| keep(r)).collect::<Vec<usize>>();
    std::thread::scope(|scope| {
        let part = &part;
        // A thread the system refuses leaves its part to this one.
        let started: Vec<_> = (0..threads).map(|at| (at, std::thread::Builder::new().spawn_scoped(scope, move || part(at)).ok())).collect();
        started.into_iter().flat_map(|(at, t)| t.and_then(|t| t.join().ok()).unwrap_or_else(|| part(at))).collect()
    })
}

/// A field named by a client, in any case.
pub fn field(ds: &Dataset, name: &str) -> Result<usize, String> {
    let name = name.trim().trim_matches('"');
    ds.fields.iter().position(|f| f.name.eq_ignore_ascii_case(name)).ok_or_else(|| format!("there is no field '{name}'"))
}

/// Reads `name ASC, other DESC` as fields and whether each goes down.
pub fn order_by(text: &str, find: impl Fn(&str) -> Result<usize, String>) -> Result<Vec<(usize, bool)>, String> {
    text.split(',')
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(|t| {
            let (name, way) = t.rsplit_once(char::is_whitespace).unwrap_or((t, ""));
            match way.to_ascii_lowercase().as_str() {
                "asc" => find(name).map(|f| (f, false)),
                "desc" => find(name).map(|f| (f, true)),
                _ => find(t).map(|f| (f, false)),
            }
        })
        .collect()
}

pub fn sort(ds: &Dataset, rows: &mut [usize], by: &[(usize, bool)]) {
    if by.is_empty() {
        return;
    }
    rows.sort_by(|&a, &b| {
        by.iter()
            .map(|&(f, down)| {
                let o = cmp_values(ds.features.value(a, f), ds.features.value(b, f));
                if down { o.reverse() } else { o }
            })
            .find(|o| *o != Ordering::Equal)
            .unwrap_or(Ordering::Equal)
    });
}

/// The box around rows, in the layer's coordinates.
pub fn extent(layer: &Served, rows: &[usize]) -> Extent {
    rows.iter().filter_map(|&r| layer.boxes.get(r)).filter(|b| !b.is_empty()).fold(Extent::default(), |all, b| all.union(b))
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Sum {
    Count,
    Total,
    Min,
    Max,
    Average,
    Deviation,
    Variance,
}

impl Sum {
    pub fn read(name: &str) -> Result<Sum, String> {
        Ok(match name.to_ascii_lowercase().as_str() {
            "count" => Sum::Count,
            "sum" => Sum::Total,
            "min" => Sum::Min,
            "max" => Sum::Max,
            "avg" => Sum::Average,
            "stddev" => Sum::Deviation,
            "var" => Sum::Variance,
            other => return Err(format!("the statistic '{other}' isn't supported")),
        })
    }
}

/// Numbers seen of one group, summed as they come (Welford's running variance).
#[derive(Clone, Default)]
struct Running {
    count: i64,
    mean: f64,
    squares: f64,
    sum: f64,
    least: Option<Value>,
    most: Option<Value>,
}

impl Running {
    fn see(&mut self, v: Value) {
        if v.is_null() {
            return;
        }
        self.count += 1;
        if let Some(n) = v.as_f64() {
            let off = n - self.mean;
            self.mean += off / self.count as f64;
            self.squares += off * (n - self.mean);
            self.sum += n;
        }
        if self.least.as_ref().is_none_or(|m| cmp_values(&v, m) == Ordering::Less) {
            self.least = Some(v.clone());
        }
        if self.most.as_ref().is_none_or(|m| cmp_values(&v, m) == Ordering::Greater) {
            self.most = Some(v);
        }
    }

    fn give(&self, what: Sum) -> OutValue {
        let of = |v: &Option<Value>| v.as_ref().map_or(OutValue::Null, |v| crate::world::out_value(v.view()));
        let number = |n: f64, least: i64| if self.count >= least { OutValue::Double(n) } else { OutValue::Null };
        match what {
            Sum::Count => OutValue::Int(self.count),
            Sum::Total => number(self.sum, 1),
            Sum::Average => number(self.mean, 1),
            Sum::Min => of(&self.least),
            Sum::Max => of(&self.most),
            Sum::Variance => number(self.squares / (self.count - 1).max(1) as f64, 2),
            Sum::Deviation => number((self.squares / (self.count - 1).max(1) as f64).sqrt(), 2),
        }
    }
}

/// Most groups of an answer.
const MAX_GROUPS: usize = 100_000;

/// Statistics of rows by group: each group's values, then its statistics, in the order the
/// groups were met.
pub fn summed(ds: &Dataset, rows: &[usize], groups: &[usize], wanted: &[(Sum, usize)]) -> Result<Vec<Vec<OutValue>>, String> {
    let mut found: HashMap<Vec<String>, usize> = HashMap::new();
    let mut out: Vec<(Vec<OutValue>, Vec<Running>)> = Vec::new();
    if groups.is_empty() {
        found.insert(Vec::new(), 0);
        out.push((Vec::new(), vec![Running::default(); wanted.len()]));
    }
    for &row in rows {
        let key: Vec<String> = groups.iter().map(|&g| format!("{:?}", ds.features.value(row, g))).collect();
        let at = *found.entry(key).or_insert(out.len());
        if at == out.len() {
            if at >= MAX_GROUPS {
                return Err(format!("the statistics have more than {MAX_GROUPS} groups"));
            }
            let values = groups.iter().map(|&g| crate::world::out_value(ds.features.value(row, g))).collect();
            out.push((values, vec![Running::default(); wanted.len()]));
        }
        if let Some((_, running)) = out.get_mut(at) {
            for (r, &(_, field)) in running.iter_mut().zip(wanted) {
                r.see(ds.features.value(row, field).to_value());
            }
        }
    }
    Ok(out
        .into_iter()
        .map(|(mut values, running)| {
            values.extend(running.iter().zip(wanted).map(|(r, &(what, _))| r.give(what)));
            values
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn date_words_go_and_text_stays() {
        for (given, want) in [
            ("d >= timestamp '2020-01-01 00:00:00'", "d >= '2020-01-01 00:00:00'"),
            ("d >= DATE'2020-01-01' AND n = 'date ''x'''", "d >= '2020-01-01' AND n = 'date ''x'''"),
            ("\"date\" = '1' or update '2'", "\"date\" = '1' or update '2'"),
            ("é = date 'é'", "é = 'é'"),
        ] {
            assert_eq!(without_date_words(given), want);
        }
    }

    #[test]
    fn a_box_is_told_from_other_polygons() {
        let ring = |p: &[(f64, f64)]| Geometry::Polygon(vec![vec![p.iter().map(|&(x, y)| Coord { x, y }).collect()]]);
        assert!(box_of(&ring(&[(0., 0.), (0., 2.), (3., 2.), (3., 0.), (0., 0.)])).is_some());
        assert!(box_of(&ring(&[(0., 0.), (3., 2.), (0., 2.), (3., 0.), (0., 0.)])).is_none());
        assert!(box_of(&ring(&[(0., 0.), (1., 2.), (3., 2.), (3., 0.), (0., 0.)])).is_none());
    }
}
