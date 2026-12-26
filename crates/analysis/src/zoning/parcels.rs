//! The rules applied over a layer of parcels: each parcel's lots read once, then let have what a
//! rules table allows, and one line of it summed up.

use super::capacity::Ground;
use super::fabric::{Fabric, Facing};
use super::frame::{Frame, long};
use super::lot::{Kind, Lot, Side, read};
use super::rules::Rules;
use super::site::{Outcome, Refusal, Site, most};
use super::zones::{STRIP, Zoned, Zones, polygons};
use geo::{Area, Coord, LineString, MapCoords, MultiPolygon, Orient, Polygon, orient::Direction};
use rustgis_data::{Dataset, Geometry};
use std::cell::OnceCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};

/// How a layer's coordinates are laid flat.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Flat {
    /// Degrees, by the lengths of a degree at each lot.
    LonLat,
    /// A projected plane whose unit is this many metres.
    Plane(f64),
}

impl Flat {
    /// The plane around a place of the layer.
    pub fn at(self, x: f64, y: f64) -> Frame {
        match self {
            Flat::LonLat => Frame::lonlat(x, y),
            Flat::Plane(unit) => Frame::plane(x, y, unit),
        }
    }
}

/// Where each parcel's district is found.
pub enum Districts {
    /// In a field of the parcels, by its column.
    Field(usize),
    /// By where the parcel is in a layer of districts.
    Zones(Zones),
}

/// The districts' names, each with a number.
#[derive(Default)]
pub struct Names {
    pub names: Vec<String>,
    by_name: HashMap<String, u32>,
}

impl Names {
    /// The number of `name`, whatever its case and the spaces around it; `None` for no name.
    pub fn of(&mut self, name: &str) -> Option<u32> {
        let key = name.trim().to_uppercase();
        if key.is_empty() {
            return None;
        }
        let next = self.names.len() as u32;
        let n = *self.by_name.entry(key).or_insert(next);
        if n == next {
            self.names.push(name.trim().to_string());
        }
        Some(n)
    }
    pub fn find(&self, name: &str) -> Option<u32> {
        self.by_name.get(&name.trim().to_uppercase()).copied()
    }
    /// Whether `name` is the district `n`.
    fn is(&self, n: u32, name: &str) -> bool {
        let own = self.name(n);
        // The usual case, without making a key of it.
        if own.is_ascii() && name.is_ascii() { own.eq_ignore_ascii_case(name.trim()) } else { self.find(name) == Some(n) }
    }
    pub fn name(&self, n: u32) -> &str {
        self.names.get(n as usize).map_or("", String::as_str)
    }
}

/// A rules table with its rows by district number.
pub struct Table {
    pub rules: Rules,
    rows: Vec<Vec<usize>>,
}

impl Table {
    pub fn new(rules: Rules, names: &Names) -> Table {
        let mut rows = vec![Vec::new(); names.names.len()];
        for (i, r) in rules.rules.iter().enumerate() {
            if let Some(at) = names.find(&r.district).and_then(|n| rows.get_mut(n as usize)) {
                at.push(i);
            }
        }
        Table { rules, rows }
    }
    fn of(&self, district: u32) -> impl Iterator<Item = &super::rules::Rule> {
        self.rows.get(district as usize).into_iter().flatten().filter_map(|&i| self.rules.rules.get(i))
    }
}

/// Parcels with what is around them.
pub struct Setting<'a> {
    pub parcels: &'a Dataset,
    pub flat: Flat,
    pub fabric: Fabric,
    pub districts: Districts,
    pub names: Names,
    /// Each parcel's main district once a neighbour asked for it: 0 not yet, 1 none, else its number and 2.
    main: Vec<AtomicU32>,
}

/// One lot of a parcel (most have one), read.
pub struct Read {
    pub lot: Lot,
    pub area: f64,
    pub zoned: Zoned,
    pub frame: Frame,
    /// The district across each side, once a rule asks.
    beside: OnceCell<Vec<Vec<Option<u32>>>>,
}

/// What each part of a lot is let have, by district.
pub struct Allowed<'r> {
    pub parts: Vec<(u32, f64, Result<Vec<Outcome<'r>>, Refusal>)>,
}

impl<'a> Setting<'a> {
    pub fn new(parcels: &'a Dataset, flat: Flat, fabric: Fabric, districts: Districts, names: Names) -> Setting<'a> {
        // A field is read as fast as this would be.
        let n = if matches!(districts, Districts::Zones(_)) { parcels.features.len() } else { 0 };
        Setting { parcels, flat, fabric, districts, names, main: std::iter::repeat_with(AtomicU32::default).take(n).collect() }
    }

    /// The plane at parcel `row`, and its polygons there, outer rings counterclockwise.
    fn ground(&self, row: usize) -> Option<(Frame, Vec<Polygon<f64>>)> {
        let g = self.parcels.features.geometry(row)?;
        let mut at = None;
        g.for_each_coord(|c| at = at.or_else(|| c.is_finite().then_some(c)));
        let at = at?;
        let frame = self.flat.at(at.x, at.y);
        let polys = polygons(g)
            .into_iter()
            .map(|p| tidy(p.map_coords(|c| frame.to([c.x, c.y]))).orient(Direction::Default))
            .filter(|p| p.unsigned_area() > 0.01);
        Some((frame, polys.collect()))
    }

    fn zoned(&self, row: usize, lot: &Polygon<f64>, frame: &Frame, found: &mut Vec<u32>) -> Zoned {
        match &self.districts {
            Districts::Field(i) => {
                let v = self.parcels.value(row, *i);
                if v.is_null() { Zoned::Nowhere } else { self.names.find(&v.to_string()).map_or(Zoned::Nowhere, Zoned::Whole) }
            }
            Districts::Zones(z) => z.of(lot, frame, found),
        }
    }

    /// The district most of parcel `row` is in.
    pub fn district(&self, row: usize) -> Option<u32> {
        if let Districts::Field(_) = self.districts {
            // Its place doesn't matter.
            return self
                .zoned(row, &Polygon::new(LineString::new(Vec::new()), Vec::new()), &Frame::plane(0.0, 0.0, 1.0), &mut Vec::new())
                .main();
        }
        // Every thread finds the same district, so whichever writes it first is right.
        let kept = self.main.get(row)?;
        let known = kept.load(Ordering::Relaxed);
        if known > 0 {
            return known.checked_sub(2);
        }
        let find = || {
            let (frame, polys) = self.ground(row)?;
            let largest = polys.iter().max_by(|a, b| a.unsigned_area().total_cmp(&b.unsigned_area()))?;
            self.zoned(row, largest, &frame, &mut Vec::new()).main()
        };
        let got = find();
        kept.store(got.map_or(1, |d| d.saturating_add(2)), Ordering::Relaxed);
        got
    }

    /// The lots of parcel `row`: one for each of its polygons, none for a parcel with no ground.
    pub fn read(&self, row: usize, table: &Table, found: &mut Vec<u32>) -> Vec<Read> {
        let Some((frame, polys)) = self.ground(row) else { return Vec::new() };
        polys
            .into_iter()
            .map(|p| {
                let area = p.unsigned_area();
                let zoned = self.zoned(row, &p, &frame, found);
                let least = zoned.main().into_iter().flat_map(|d| table.of(d)).filter_map(|r| r.min_width).reduce(f64::min);
                let lot = read(&self.fabric.sides(row as u32, &p, &frame), area, least);
                Read { lot, area, zoned, frame, beside: OnceCell::new() }
            })
            .collect()
    }

    /// The district across a side from its middle, past where the two maps' lines may disagree: a
    /// district may end in the parcel next door.
    fn beside(&self, side: &Side, frame: &Frame) -> Option<u32> {
        let Facing::Lot(p) = side.facing else { return None };
        if let Districts::Zones(z) = &self.districts {
            let (x, y) = (side.b.x - side.a.x, side.b.y - side.a.y);
            // The ground is to the left of a ring's sides, so the way out is to the right.
            let far = STRIP / x.hypot(y).max(1e-9);
            let place = Coord { x: (side.a.x + side.b.x) * 0.5 + y * far, y: (side.a.y + side.b.y) * 0.5 - x * far };
            if let Some(d) = z.at(place, frame, &mut Vec::new()) {
                return Some(d);
            }
        }
        self.district(p as usize)
    }

    /// What `table` lets a lot have.
    pub fn allow<'r>(&self, lot: &Read, table: &'r Table) -> Allowed<'r> {
        let across = || lot.lot.rings.iter().map(|r| r.iter().map(|s| self.beside(s, &lot.frame)).collect()).collect();
        let beside = |ring: usize, side: usize, list: &[String]| {
            let d = lot.beside.get_or_init(across).get(ring).and_then(|r| r.get(side)).copied().flatten();
            d.is_some_and(|d| list.iter().any(|n| self.names.is(d, n)))
        };
        let one = |d: u32, part: Option<&MultiPolygon<f64>>| {
            let ground = Ground { lot: lot.area, part: part.map_or(lot.area, |p| p.unsigned_area()) };
            (d, ground.part, Site { lot: &lot.lot, ground, part, beside: &beside }.outcomes(table.of(d)))
        };
        let parts = match &lot.zoned {
            Zoned::Nowhere => Vec::new(),
            Zoned::Whole(d) => vec![one(*d, None)],
            Zoned::Split(parts) => parts.iter().map(|(d, p)| one(*d, Some(p))).collect(),
        };
        Allowed { parts }
    }
}

/// `p` without vertices that repeat the one before, which have no side between them.
fn tidy(p: Polygon<f64>) -> Polygon<f64> {
    let ring = |r: &LineString<f64>| {
        let mut out: Vec<Coord<f64>> = Vec::with_capacity(r.0.len());
        for &c in &r.0 {
            if out.last().is_none_or(|l| long(Coord { x: l.x - c.x, y: l.y - c.y }) > 1e-4) {
                out.push(c);
            }
        }
        LineString::new(out)
    };
    Polygon::new(ring(p.exterior()), p.interiors().iter().map(ring).collect())
}

/// Why a parcel's figures are less sure than the code's own words, or why it has none.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Flag {
    NoShape,
    NoDistrict,
    NoRule,
    NoStreet,
    TooSmall,
    TooNarrow,
    NothingBuildable,
    Undersized,
    Split,
    Multipart,
    Stacked,
    EvenFronts,
    StreetWidth,
    Unsupported,
}

impl Flag {
    /// The flag in words, as the results have it.
    pub fn text(self) -> &'static str {
        match self {
            Flag::NoShape => "no polygon",
            Flag::NoDistrict => "in no district",
            Flag::NoRule => "no rule for its district",
            Flag::NoStreet => "on no street",
            Flag::TooSmall => "smaller than the smallest lot",
            Flag::TooNarrow => "narrower than the narrowest lot",
            Flag::NothingBuildable => "nothing buildable inside its setbacks",
            Flag::Undersized => "built on as a lot of record",
            Flag::Split => "split by a district line",
            Flag::Multipart => "more than one lot",
            Flag::Stacked => "on the same ground as another, so totals count it again",
            Flag::EvenFronts => "corner lot with equal fronts",
            Flag::StreetWidth => "street width not found",
            Flag::Unsupported => "rules the table can't hold",
        }
    }
    /// The parcel has no figures.
    pub fn unanswered(self) -> bool {
        matches!(self, Flag::NoShape | Flag::NoDistrict | Flag::NoRule | Flag::NoStreet)
    }
    /// The parcel is allowed nothing, by its size or its yards.
    pub fn empty(self) -> bool {
        matches!(self, Flag::TooSmall | Flag::TooNarrow | Flag::NothingBuildable)
    }
}

/// A parcel's figures under one table, in metres, square and cubic metres.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Summary {
    /// The districts, the largest part's first.
    pub districts: Vec<u32>,
    /// `None` for no answer; what kind of building allows the most floor area, and its figures.
    pub floor_area: Option<f64>,
    pub floor_limit: String,
    pub floor_kind: String,
    pub buildable: Option<f64>,
    pub footprint: Option<f64>,
    pub stories: Option<u32>,
    pub height: Option<f64>,
    pub volume: Option<f64>,
    /// The kind that allows the most units.
    pub units: Option<u64>,
    pub units_limit: String,
    pub units_kind: String,
    pub lot: Option<Kind>,
    pub pipe_stem: bool,
    pub area: f64,
    /// In order, each once.
    pub flags: Vec<Flag>,
    /// The rows of the table with rules it can't hold, by their place in it.
    pub unsupported: Vec<String>,
}

/// Joins `more` to a list written with semicolons, once.
fn also(list: &mut String, more: &str) {
    if !more.is_empty() && !list.split("; ").any(|l| l == more) {
        if !list.is_empty() {
            list.push_str("; ");
        }
        list.push_str(more);
    }
}

/// The figures of a parcel whose `lots` were let have `allowed`, in the same order.
pub fn sum_up(lots: &[Read], allowed: &[Allowed<'_>]) -> Summary {
    let mut out = Summary { lot: lots.first().map(|l| l.lot.kind), pipe_stem: lots.iter().any(|l| l.lot.pipe_stem), ..Summary::default() };
    let add = |to: &mut Option<f64>, v: Option<f64>| {
        if let Some(v) = v {
            *to = Some(to.unwrap_or(0.0) + v);
        }
    };
    let mut flags = Vec::new();
    if lots.is_empty() {
        flags.push(Flag::NoShape);
    }
    if lots.len() > 1 {
        flags.push(Flag::Multipart);
    }
    let mut shares: Vec<(u32, f64)> = Vec::new();
    for (lot, allowed) in lots.iter().zip(allowed) {
        out.area += lot.area;
        if allowed.parts.is_empty() {
            flags.push(Flag::NoDistrict);
        }
        if allowed.parts.len() > 1 {
            flags.push(Flag::Split);
        }
        // A limit of so many units on a lot is the lot's, whatever districts it is in.
        let mut per_lot: u64 = 0;
        for (district, area, result) in &allowed.parts {
            shares.push((*district, *area));
            let outcomes = match result {
                Ok(o) => o,
                Err(why) => {
                    flags.push(match why {
                        Refusal::NoRule => Flag::NoRule,
                        Refusal::NoStreet => Flag::NoStreet,
                        Refusal::TooSmall => Flag::TooSmall,
                        Refusal::TooNarrow => Flag::TooNarrow,
                    });
                    if matches!(why, Refusal::TooSmall | Refusal::TooNarrow) {
                        for v in [&mut out.floor_area, &mut out.buildable, &mut out.footprint, &mut out.volume] {
                            add(v, Some(0.0));
                        }
                        out.units = Some(out.units.unwrap_or(0));
                        let limit = if *why == Refusal::TooSmall { "smallest lot" } else { "narrowest lot" };
                        also(&mut out.floor_limit, limit);
                        also(&mut out.units_limit, limit);
                    }
                    continue;
                }
            };
            let Some((by_units, by_floor)) = most(outcomes) else { continue };
            if lot.lot.even_fronts {
                flags.push(Flag::EvenFronts);
            }
            let c = &by_floor.capacity;
            add(&mut out.floor_area, c.floor_area);
            add(&mut out.buildable, Some(c.buildable));
            add(&mut out.footprint, Some(c.footprint));
            add(&mut out.volume, c.volume);
            out.stories = out.stories.max(c.stories);
            out.height = match (out.height, by_floor.height) {
                (Some(a), Some(b)) => Some(a.max(b)),
                (a, b) => a.or(b),
            };
            also(&mut out.floor_limit, c.floor_limit);
            also(&mut out.floor_kind, &by_floor.rule.kind);
            if c.buildable <= 0.0 {
                flags.push(Flag::NothingBuildable);
            }
            let u = &by_units.capacity;
            if let Some(n) = u.units {
                if u.units_limit == "units per lot" {
                    per_lot = per_lot.max(n);
                } else {
                    out.units = Some(out.units.unwrap_or(0).saturating_add(n));
                }
                out.units = Some(out.units.unwrap_or(0));
                also(&mut out.units_kind, &by_units.rule.kind);
            }
            also(&mut out.units_limit, u.units_limit);
            for o in [by_units, by_floor] {
                if o.undersized {
                    flags.push(Flag::Undersized);
                }
                if o.width_unknown {
                    flags.push(Flag::StreetWidth);
                }
                if !o.rule.unsupported.is_empty() {
                    flags.push(Flag::Unsupported);
                    if !out.unsupported.contains(&o.rule.unsupported) {
                        out.unsupported.push(o.rule.unsupported.clone());
                    }
                }
            }
        }
        if per_lot > 0 {
            out.units = Some(out.units.unwrap_or(0).saturating_add(per_lot));
        }
    }
    shares.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
    for (d, _) in shares {
        if !out.districts.contains(&d) {
            out.districts.push(d);
        }
    }
    flags.sort_unstable();
    flags.dedup();
    out.flags = flags;
    out
}

/// The fabric of `parcels`, each row a parcel, for a layer laid flat as `flat`.
pub fn fabric(parcels: &Dataset, flat: Flat) -> Fabric {
    let geometry = |row: usize| parcels.features.geometry(row);
    let mut at = None;
    for row in 0..parcels.features.len() {
        if let Some(g) = geometry(row) {
            g.for_each_coord(|c| at = at.or_else(|| c.is_finite().then_some(c)));
        }
        if at.is_some() {
            break;
        }
    }
    let frame = at.map_or(Frame::plane(0.0, 0.0, 1.0), |c| flat.at(c.x, c.y));
    let shapes: Box<dyn Iterator<Item = Option<&Geometry>>> = Box::new((0..parcels.features.len()).map(geometry));
    Fabric::new(shapes, &frame)
}
