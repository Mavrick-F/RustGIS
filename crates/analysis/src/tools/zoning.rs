//! Zoning capacity: what a rules table lets be built on each parcel, the envelopes it leaves, the
//! shadows they cast and the sun left between them.
use super::hot_spot::single_point;
use super::*;
use crate::zoning::envelope::Tier;
use crate::zoning::frame::Frame;
use crate::zoning::grid::{Grid, Shape};
use crate::zoning::parcels::{Allowed, Districts, Flag, Flat, Names, Setting, Summary, Table, fabric, sum_up};
use crate::zoning::rules::Rules;
use crate::zoning::shadow::cast;
use crate::zoning::site::most;
use crate::zoning::sun::{Day, Sun, parse_hour, position};
use crate::zoning::zones::{Zones, polygons};
use geo::{Coord as GeoCoord, MapCoords};
use rustgis_data::loss::{LossCode, LossMessage};
use std::collections::HashMap;
use std::sync::Mutex;

const FOOT: f64 = 0.3048;
/// Bytes a parcel's figures hold until they are written, besides their words.
const SUMMARY_BYTES: usize = 512;
/// The parcels below which a run stays on one thread: each takes some tens of microseconds.
const FEW: usize = 128;

/// The parcels, their surroundings and the rules a run reads.
struct Plan<'a> {
    ds: &'a Dataset,
    setting: Setting<'a>,
    tables: Vec<Table>,
    rows: Vec<usize>,
    feet: bool,
    messages: Vec<String>,
    /// What a table in another form had that no rule here holds.
    left_out: Vec<String>,
}

fn missing(what: &str) -> String {
    rustgis_data::error::ErrorCode::MissingParameter.message(what)
}

/// Reads the inputs the zoning tools share: `input`, its districts (`districtField`, or `zoning`
/// with `zoning_field`), `streets`, and the tables `rules` names.
fn plan<'a>(inp: &'a dyn Inputs, p: &Json, rules: &[&str]) -> Result<Plan<'a>, String> {
    let ds = input(inp, p, "input")?;
    if ds.geometry_type != GeometryType::Polygon {
        return Err(format!("the parcels are a polygon layer, and '{}' is a {} layer", ds.name, ds.geometry_type.label().to_lowercase()));
    }
    let feet = s(p, "units") != "Meters";
    let mut messages = Vec::new();
    let mut left_out = Vec::new();
    let mut names = Names::default();
    let mut read = Vec::new();
    for key in rules {
        let table = input(inp, p, key)?;
        let rules = Rules::read(table, feet)?;
        if !rules.unread.is_empty() {
            messages.push(format!(
                "Columns of '{}' that aren't rules this tool knows were not read: {}",
                table.name,
                rules.unread.join(", ")
            ));
        }
        let mut notes = rules.notes.iter().cloned();
        messages.extend(notes.next());
        left_out.extend(notes);
        for r in &rules.rules {
            names.of(&r.district);
            for d in &r.abutting {
                names.of(d);
            }
        }
        read.push(rules);
    }
    let flat = match crate::convert::own_unit_m() {
        Some(unit) if unit.is_finite() && unit > 0.0 => Flat::Plane(unit),
        _ => Flat::LonLat,
    };
    let (zoning, field) = (s(p, "zoning").trim(), s(p, "districtField").trim());
    let districts = if zoning.is_empty() {
        if field.is_empty() {
            return Err(missing("choose the parcels' district field, or a layer of zoning districts"));
        }
        Districts::Field(find_field_case_insensitive(ds, field)?)
    } else {
        let layer = input(inp, p, "zoning")?;
        let name = s(p, "zoning_field").trim();
        if name.is_empty() {
            return Err(missing("choose the zoning layer's district field"));
        }
        let column = find_field_case_insensitive(layer, name)?;
        let picked = rows(inp, p, "zoning", layer);
        crate::control::begin(picked.len());
        let mut found: Vec<(u32, &Geometry)> = Vec::new();
        for row in picked {
            let v = layer.value(row, column);
            if let (false, Some(g)) = (v.is_null(), layer.features.geometry(row))
                && let Some(n) = names.of(&v.to_string())
            {
                found.push((n, g));
            }
        }
        if found.is_empty() {
            return Err(format!("the zoning layer '{}' has no polygon with a district in '{name}'", layer.name));
        }
        let at = found.iter().map(|(_, g)| g.extent()).find(|e| e.min_x.is_finite()).map_or((0.0, 0.0), |e| (e.min_x, e.min_y));
        Districts::Zones(Zones::new(found.into_iter(), &flat.at(at.0, at.1), || crate::control::check().map_err(String::from))?)
    };
    let tables = read.into_iter().map(|r| Table::new(r, &names)).collect();
    crate::control::check()?;
    // One step without a look at Cancel: the sides of every parcel put in a grid, about a second
    // for a county.
    let mut fabric = fabric(ds, flat);
    let streets = s(p, "streets").trim();
    if !streets.is_empty() {
        let lines = input(inp, p, "streets")?;
        if lines.geometry_type != GeometryType::Polyline {
            return Err(format!(
                "the street centre lines are a line layer, and '{}' is a {} layer",
                lines.name,
                lines.geometry_type.label().to_lowercase()
            ));
        }
        let at = lines.extent();
        let shapes = (0..lines.features.len()).filter_map(|r| lines.features.geometry(r));
        fabric = fabric.with_streets(shapes, &flat.at(at.min_x, at.min_y));
    }
    crate::control::check()?;
    let rows = rows(inp, p, "input", ds);
    if rows.is_empty() {
        return Err(format!("'{}' has no parcels", ds.name));
    }
    Ok(Plan { ds, setting: Setting::new(ds, flat, fabric, districts, names), tables, rows, feet, messages, left_out })
}

impl Plan<'_> {
    /// Each picked parcel's figures under each table, in order, handed to `sink`.
    fn each(&self, threads: Option<usize>, mut sink: impl FnMut(usize, Vec<Summary>)) -> Result<(), String> {
        let threads =
            threads.unwrap_or_else(|| crate::parallel::threads_for_scratch(self.rows.len(), FEW, crate::parallel::BATCH * SUMMARY_BYTES));
        crate::control::begin(self.rows.len());
        // What parcels on the same ground in the same district have, once one of them is worked out:
        // the same for all of them, whichever it is.
        let stacks: Mutex<HashMap<(u32, Option<u32>), Vec<Summary>>> = Mutex::default();
        let same = |row: usize| Some((self.setting.fabric.stack(u32::try_from(row).ok()?)?, self.setting.district(row)));
        crate::parallel::try_map_runs_on(
            &self.rows,
            threads,
            Vec::new,
            |found: &mut Vec<u32>, _, &row| {
                let stack = same(row);
                if let Some(known) = stack.and_then(|k| stacks.lock().ok()?.get(&k).cloned()) {
                    return Ok(known);
                }
                let mut out = Vec::with_capacity(self.tables.len());
                if let Some(first) = self.tables.first() {
                    let lots = self.setting.read(row, first, found);
                    for t in &self.tables {
                        let allowed: Vec<Allowed<'_>> = lots.iter().map(|l| self.setting.allow(l, t)).collect();
                        out.push(sum_up(&lots, &allowed));
                    }
                }
                if stack.is_some() {
                    for s in &mut out {
                        s.flags.push(Flag::Stacked);
                        s.flags.sort_unstable();
                    }
                }
                if let Some((k, mut stacks)) = stack.zip(stacks.lock().ok()) {
                    stacks.insert(k, out.clone());
                }
                Ok::<_, String>(out)
            },
            |&row, got| {
                sink(row, got);
                Ok(())
            },
        )
    }

    /// Square feet or metres, and cubic, in one square or cubic metre; feet or metres in one metre.
    fn scale(&self) -> (f64, f64, f64) {
        let l = if self.feet { 1.0 / FOOT } else { 1.0 };
        (l, l * l, l * l * l)
    }
}

/// How many parcels each flag is on, and the rules left out.
#[derive(Default)]
struct Tally {
    flags: std::collections::BTreeMap<Flag, usize>,
    /// Parcels that are any of each kind.
    unanswered: usize,
    empty: usize,
    unsure: usize,
    unsupported: std::collections::BTreeMap<String, usize>,
    districts: std::collections::BTreeSet<u32>,
}

impl Tally {
    fn add(&mut self, s: &Summary) {
        for f in &s.flags {
            *self.flags.entry(*f).or_default() += 1;
        }
        if s.flags.contains(&Flag::NoRule) {
            self.districts.extend(&s.districts);
        }
        self.unanswered += usize::from(s.flags.iter().any(|f| f.unanswered()));
        self.empty += usize::from(s.flags.iter().any(|f| f.empty()));
        self.unsure += usize::from(s.flags.iter().any(|f| !f.unanswered() && !f.empty()));
        for u in &s.unsupported {
            *self.unsupported.entry(u.clone()).or_default() += 1;
        }
    }

    fn list(&self, which: impl Fn(Flag) -> bool) -> String {
        let of = self.flags.iter().filter(|(f, _)| which(**f)).map(|(f, n)| format!("{n} {}", f.text()));
        of.collect::<Vec<_>>().join(", ")
    }

    fn losses(&self, plan: &Plan<'_>) -> Vec<LossMessage> {
        let (layer, names, tables) = (&plan.ds.name, &plan.setting.names, &plan.tables);
        let mut out: Vec<LossMessage> =
            plan.left_out.iter().map(|text| LossMessage { code: LossCode::ApproximatedZoningRule, text: text.clone() }).collect();
        if self.unanswered > 0 {
            let without: Vec<&str> = self
                .districts
                .iter()
                .map(|&d| names.name(d))
                .filter(|n| !tables.iter().any(|t| t.rules.of(n).next().is_some()))
                .take(20)
                .collect();
            let without =
                if without.is_empty() { String::new() } else { format!(" (districts not in the rules table: {})", without.join(", ")) };
            let text = format!(
                "{} parcel(s) of '{layer}' have no answer, or none for a part of them: {}{without}",
                self.unanswered,
                self.list(Flag::unanswered)
            );
            out.push(LossMessage { code: LossCode::DroppedZoningParcel, text });
        }
        if self.empty > 0 {
            let text = format!(
                "{} parcel(s) of '{layer}' are allowed nothing, or nothing on a part of them: {}",
                self.empty,
                self.list(Flag::empty)
            );
            out.push(LossMessage { code: LossCode::DroppedBuildableArea, text });
        }
        if self.unsure > 0 {
            let rules: Vec<String> = self.unsupported.iter().map(|(r, n)| format!("{r} ({n} parcel(s))")).collect();
            let rules = if rules.is_empty() { String::new() } else { format!(". Rules not applied: {}", rules.join("; ")) };
            let text = format!(
                "{} parcel(s) of '{layer}' have figures to check against the code: {}{rules}",
                self.unsure,
                self.list(|f| !f.unanswered() && !f.empty())
            );
            out.push(LossMessage { code: LossCode::ApproximatedZoningRule, text });
        }
        out
    }
}

/// The fields Zoning Capacity writes, `zc_` before each.
const FIELDS: [(&str, FieldType); 15] = [
    ("zc_district", FieldType::Text),
    ("zc_lot", FieldType::Text),
    ("zc_lot_area", FieldType::Double),
    ("zc_buildable", FieldType::Double),
    ("zc_footprint", FieldType::Double),
    ("zc_stories", FieldType::Integer),
    ("zc_height", FieldType::Double),
    ("zc_volume", FieldType::Double),
    ("zc_floor_area", FieldType::Double),
    ("zc_floor_limit", FieldType::Text),
    ("zc_floor_kind", FieldType::Text),
    ("zc_units", FieldType::Integer),
    ("zc_units_limit", FieldType::Text),
    ("zc_units_kind", FieldType::Text),
    ("zc_note", FieldType::Text),
];
/// The fields a second table adds.
const CHANGES: [(&str, FieldType); 4] = [
    ("zc_new_floor", FieldType::Double),
    ("zc_new_units", FieldType::Integer),
    ("zc_floor_change", FieldType::Double),
    ("zc_units_change", FieldType::Integer),
];

fn int(v: Option<u64>) -> Value {
    v.map_or(Value::Null, |n| Value::Int(i64::try_from(n).unwrap_or(i64::MAX)))
}
fn float(v: Option<f64>, scale: f64) -> Value {
    v.map_or(Value::Null, |v| Value::Float(v * scale))
}
fn text(v: &str) -> Value {
    if v.is_empty() { Value::Null } else { Value::Text(v.into()) }
}
fn kind_of(s: &Summary) -> &'static str {
    use crate::zoning::lot::Kind;
    match s.lot {
        Some(Kind::Interior) if s.pipe_stem => "Flag",
        Some(Kind::Interior) => "Interior",
        Some(Kind::Corner) => "Corner",
        Some(Kind::Through) => "Through",
        Some(Kind::NoStreet) => "No street",
        None => "",
    }
}

/// Zoning Capacity: each parcel's buildable ground, envelope, floor area and units under a rules
/// table, written as fields of the parcels, with the limit that binds. A second table adds what a
/// rezoning changes.
///
/// The parcels' own rows are kept and shared with the layer: what the run holds is the new fields,
/// the grid of the parcels' sides, and a run of parcels' figures. Parcels are worked on several
/// threads, the same on one; between them it looks at Cancel.
pub(super) fn capacity(inp: &dyn Inputs, p: &Json) -> Result<ToolResult, String> {
    capacity_on(inp, p, None)
}

fn capacity_on(inp: &dyn Inputs, p: &Json, threads: Option<usize>) -> Result<ToolResult, String> {
    let second = !s(p, "newRules").trim().is_empty() || p.get("newRules").is_some_and(Json::is_number);
    let mut plan = plan(inp, p, if second { &["rules", "newRules"] } else { &["rules"] })?;
    let mut messages = std::mem::take(&mut plan.messages);
    let mut out = plan.ds.clone();
    let at = out.ensure_fields(FIELDS);
    let changes = if second { out.ensure_fields(CHANGES).to_vec() } else { Vec::new() };
    let (l, a, v) = plan.scale();
    let mut tally = Tally::default();
    let (mut floor, mut units, mut new_floor, mut new_units) = (0.0f64, 0u64, 0.0f64, 0u64);
    plan.each(threads, |row, got| {
        let Some(g) = got.first() else { return };
        got.iter().for_each(|g| tally.add(g));
        let names: Vec<&str> = g.districts.iter().map(|&d| plan.setting.names.name(d)).collect();
        let notes: Vec<&str> = g.flags.iter().map(|f| f.text()).collect();
        floor += g.floor_area.unwrap_or(0.0);
        units = units.saturating_add(g.units.unwrap_or(0));
        let values = [
            text(&names.join("; ")),
            text(kind_of(g)),
            Value::Float(g.area * a),
            float(g.buildable, a),
            float(g.footprint, a),
            int(g.stories.map(u64::from)),
            float(g.height, l),
            float(g.volume, v),
            float(g.floor_area, a),
            text(&g.floor_limit),
            text(&g.floor_kind),
            int(g.units),
            text(&g.units_limit),
            text(&g.units_kind),
            text(&notes.join("; ")),
        ];
        for (field, value) in at.into_iter().zip(values) {
            out.features.set_value(row, field, value);
        }
        if let Some(n) = got.get(1) {
            new_floor += n.floor_area.unwrap_or(0.0);
            new_units = new_units.saturating_add(n.units.unwrap_or(0));
            let change = n.floor_area.zip(g.floor_area).map(|(n, g)| n - g);
            let more = n
                .units
                .zip(g.units)
                .map(|(n, g)| i64::try_from(n).unwrap_or(i64::MAX).saturating_sub(i64::try_from(g).unwrap_or(i64::MAX)));
            let values = [float(n.floor_area, a), int(n.units), float(change, a), more.map_or(Value::Null, Value::Int)];
            for (field, value) in changes.iter().zip(values) {
                out.features.set_value(row, *field, value);
            }
        }
    })?;
    let unit = if plan.feet { "sq ft" } else { "m²" };
    messages.insert(
        0,
        format!("Zoning Capacity: {} parcel(s) allowed {units} unit(s) and {:.0} {unit} of floor area", plan.rows.len(), floor * a),
    );
    if second {
        messages.push(format!(
            "Under the new rules: {new_units} unit(s) ({:+}) and {:.0} {unit} ({:+.0})",
            i128::from(new_units) - i128::from(units),
            new_floor * a,
            (new_floor - floor) * a
        ));
    }
    let losses = tally.losses(&plan);
    Ok(ToolResult { findings: None, losses, output: Output::Update { layer: plan.ds.name.clone(), dataset: out }, messages })
}

/// Zoning Change By District: a table with each district's parcels, units and floor area under
/// two rules tables and the difference. A parcel a district line splits is counted in the district
/// that has the most of it.
pub(super) fn change(inp: &dyn Inputs, p: &Json) -> Result<ToolResult, String> {
    let mut plan = plan(inp, p, &["rules", "newRules"])?;
    let mut messages = std::mem::take(&mut plan.messages);
    #[derive(Default)]
    struct Sum {
        parcels: i64,
        area: f64,
        floor: [f64; 2],
        units: [u64; 2],
    }
    let mut sums: std::collections::BTreeMap<String, Sum> = std::collections::BTreeMap::new();
    let mut tally = Tally::default();
    plan.each(None, |_, got| {
        let Some(first) = got.first() else { return };
        got.iter().for_each(|g| tally.add(g));
        let name = first.districts.first().map_or("", |&d| plan.setting.names.name(d));
        let sum = sums.entry(name.to_string()).or_default();
        sum.parcels += 1;
        sum.area += first.area;
        for (k, g) in got.iter().enumerate().take(2) {
            sum.floor[k] += g.floor_area.unwrap_or(0.0);
            sum.units[k] = sum.units[k].saturating_add(g.units.unwrap_or(0));
        }
    })?;
    let (_, a, _) = plan.scale();
    let fields = [
        ("district", FieldType::Text),
        ("parcels", FieldType::Integer),
        ("lot_area", FieldType::Double),
        ("units", FieldType::Integer),
        ("new_units", FieldType::Integer),
        ("units_change", FieldType::Integer),
        ("floor_area", FieldType::Double),
        ("new_floor_area", FieldType::Double),
        ("floor_change", FieldType::Double),
    ];
    let name = out_name(p, format!("{}_ZoningChange", plan.ds.name));
    let mut out = Dataset::new(name, GeometryType::None, fields.map(|(n, t)| Field::new(n, t)).to_vec());
    let n = |v: u64| i64::try_from(v).unwrap_or(i64::MAX);
    for (district, s) in &sums {
        out.push_next(
            None,
            vec![
                text(district),
                Value::Int(s.parcels),
                Value::Float(s.area * a),
                Value::Int(n(s.units[0])),
                Value::Int(n(s.units[1])),
                Value::Int(n(s.units[1]).saturating_sub(n(s.units[0]))),
                Value::Float(s.floor[0] * a),
                Value::Float(s.floor[1] * a),
                Value::Float((s.floor[1] - s.floor[0]) * a),
            ],
        );
    }
    messages.insert(0, format!("Zoning Change By District: {} parcel(s) in {} district(s)", plan.rows.len(), sums.len()));
    let losses = tally.losses(&plan);
    Ok(ToolResult { findings: None, losses, output: Output::Table(out), messages })
}

/// Zoning Envelopes: the space each parcel's yards, height and step-backs leave, a polygon for
/// each tier with its base and top in metres, to draw in 3D or cast shadows from.
pub(super) fn envelopes(inp: &dyn Inputs, p: &Json) -> Result<ToolResult, String> {
    let mut plan = plan(inp, p, &["rules"])?;
    let mut messages = std::mem::take(&mut plan.messages);
    let id = s(p, "idField").trim();
    let id = if id.is_empty() { None } else { Some(find_field_case_insensitive(plan.ds, id)?) };
    let id_type = id.and_then(|i| plan.ds.fields.get(i)).map_or(FieldType::Integer, |f| f.ty);
    let fields = [
        ("parcel", id_type),
        ("district", FieldType::Text),
        ("kind", FieldType::Text),
        ("tier", FieldType::Integer),
        ("base_m", FieldType::Double),
        ("top_m", FieldType::Double),
        ("height_m", FieldType::Double),
        ("floor_area", FieldType::Double),
        ("units", FieldType::Integer),
    ];
    let mut out = Dataset::new(
        out_name(p, format!("{}_Envelopes", plan.ds.name)),
        GeometryType::Polygon,
        fields.map(|(n, t)| Field::new(n, t)).to_vec(),
    );
    out.crs = plan.ds.crs;
    let Some(table) = plan.tables.first() else { return Err(missing("choose the rules table")) };
    let (_, a, _) = plan.scale();
    let mut tally = Tally::default();
    let mut unlimited = 0usize;
    let threads = crate::parallel::threads_for_scratch(plan.rows.len(), FEW, 1 << 16);
    crate::control::begin(plan.rows.len());
    crate::parallel::try_map_runs_on(
        &plan.rows,
        threads,
        Vec::new,
        |found: &mut Vec<u32>, _, &row| {
            let lots = plan.setting.read(row, table, found);
            let allowed: Vec<Allowed<'_>> = lots.iter().map(|l| plan.setting.allow(l, table)).collect();
            let mut tiers = Vec::new();
            let mut open = false;
            for (lot, allowed) in lots.iter().zip(&allowed) {
                for (district, _, result) in &allowed.parts {
                    let Some((_, o)) = result.as_ref().ok().and_then(|o| most(o)) else { continue };
                    open |= o.height.is_none();
                    for (n, t) in o.tiers.iter().enumerate() {
                        if let Some(g) = shape(&t.area, &lot.frame).filter(|_| t.top > t.base) {
                            tiers.push((*district, o.rule.kind.clone(), n, t.base, t.top, o.capacity.floor_area, o.capacity.units, g));
                        }
                    }
                }
            }
            Ok::<_, String>((tiers, sum_up(&lots, &allowed), open))
        },
        |&row, (tiers, summary, open)| {
            tally.add(&summary);
            unlimited += usize::from(open);
            for (district, kind, n, base, top, floor, units, g) in tiers {
                let parcel = match id {
                    Some(i) => plan.ds.value(row, i).to_value(),
                    None => Value::Int(i64::try_from(row).unwrap_or(i64::MAX).saturating_add(1)),
                };
                let tier = i64::try_from(n).unwrap_or(i64::MAX).saturating_add(1);
                out.push_next(
                    Some(g),
                    vec![
                        parcel,
                        text(plan.setting.names.name(district)),
                        text(&kind),
                        Value::Int(tier),
                        Value::Float(base),
                        Value::Float(top),
                        Value::Float(top - base),
                        float(floor, a),
                        int(units),
                    ],
                );
            }
            Ok::<_, String>(())
        },
    )?;
    messages.insert(
        0,
        format!(
            "Zoning Envelopes: {} tier(s) for {} parcel(s); draw them in 3D by height_m from base_m",
            out.features.len(),
            plan.rows.len()
        ),
    );
    if unlimited > 0 {
        messages.push(format!("{unlimited} parcel(s) have a district without a height limit, so no envelope"));
    }
    let losses = tally.losses(&plan);
    Ok(ToolResult { findings: None, losses, output: Output::Layer(out), messages })
}

/// Which way is north, at a place of the plane a run's shapes are in.
struct Ground {
    flat: Flat,
    /// To longitude and latitude, for a projected plane.
    to: Option<Transformer>,
}

/// A place on the Earth, and true east and north there as directions in the run's plane, each a unit long.
struct Place {
    at: Coord,
    east: (f64, f64),
    north: (f64, f64),
}

impl Ground {
    fn new(inp: &dyn Inputs) -> Result<Ground, String> {
        Ok(match crate::convert::own_unit_m() {
            Some(unit) if unit.is_finite() && unit > 0.0 => Ground { flat: Flat::Plane(unit), to: Some(inp.work_crs().transformer()?) },
            _ => Ground { flat: Flat::LonLat, to: None },
        })
    }

    fn place(&self, c: Coord) -> Option<Place> {
        let Some(to) = &self.to else { return Some(Place { at: c, east: (1.0, 0.0), north: (0.0, 1.0) }) };
        let at = to.to_lonlat(c)?;
        // North from a step of about 100 m, and east at a right angle to it on the ground.
        let up = to.from_lonlat(Coord::new(at.x, at.y + 1e-3))?;
        let (dx, dy) = (up.x - c.x, up.y - c.y);
        let l = dx.hypot(dy);
        if !(l.is_finite() && l > 0.0) {
            return None;
        }
        let (x, y) = (dx / l, dy / l);
        // East is to the right of north, unless the plane's axes run the other way around.
        let [(xe, xn), (ye, yn)] = crate::convert::run_plane().axes;
        let right = if xe * yn - xn * ye >= 0.0 { 1.0 } else { -1.0 };
        Some(Place { at, east: (y * right, -x * right), north: (x, y) })
    }
}

impl Place {
    /// How far, along the plane's axes in metres, a metre of height throws its shadow under `sun`.
    fn shadow(&self, sun: Sun) -> Option<(f64, f64)> {
        let (e, n) = sun.shadow_per_metre()?;
        Some((e * self.east.0 + n * self.north.0, e * self.east.1 + n * self.north.1))
    }
}

/// The hours of the clock the times are in ahead of UTC: `utcOffset`, else the hour of the
/// longitude, which is said.
fn offset(p: &Json, lon: f64, messages: &mut Vec<String>) -> Result<f64, String> {
    let given = p.get("utcOffset").is_some_and(|v| !v.is_null() && v.as_str().is_none_or(|t| !t.trim().is_empty()));
    if given {
        return num(p, "utcOffset").filter(|h| (-14.0..=14.0).contains(h)).ok_or_else(|| {
            rustgis_data::error::ErrorCode::InvalidParameter.message("the hours from UTC are a number from -14 to 14, such as -5")
        });
    }
    let hours = (lon / 15.0).round();
    messages
        .push(format!("Times are taken as UTC{hours:+} from the longitude; give Hours From UTC for another clock, such as summer time"));
    Ok(hours)
}

/// Shapes that stand between two heights, from a polygon layer's fields.
struct Solids<'a> {
    ds: &'a Dataset,
    rows: Vec<usize>,
    top: usize,
    base: Option<usize>,
    unit: f64,
}

impl<'a> Solids<'a> {
    fn new(inp: &'a dyn Inputs, p: &Json, key: &str, height: &str, base: &str) -> Result<Solids<'a>, String> {
        let ds = input(inp, p, key)?;
        if ds.geometry_type != GeometryType::Polygon {
            return Err(format!(
                "shadows are cast by a polygon layer, and '{}' is a {} layer",
                ds.name,
                ds.geometry_type.label().to_lowercase()
            ));
        }
        let name = s(p, height).trim();
        if name.is_empty() {
            return Err(missing("choose the height field"));
        }
        let base = s(p, base).trim();
        let base = if base.is_empty() { None } else { Some(find_field_case_insensitive(ds, base)?) };
        let unit = if s(p, "heightUnits") == "Feet" { FOOT } else { 1.0 };
        Ok(Solids { ds, rows: rows(inp, p, key, ds), top: find_field_case_insensitive(ds, name)?, base, unit })
    }

    /// Where the shape of `row` starts and ends above the ground, in metres.
    fn heights(&self, row: usize) -> Option<(f64, f64)> {
        let top = self.ds.value(row, self.top).as_f64().filter(|h| h.is_finite())? * self.unit;
        let base = self.base.and_then(|b| self.ds.value(row, b).as_f64()).filter(|h| h.is_finite()).unwrap_or(0.0).max(0.0) * self.unit;
        (top > base).then_some((base, top))
    }
}

/// The height past which a shape isn't a building's, in metres: such a value is in another unit.
const HIGHEST: f64 = 2000.0;

/// Cast Shadows: the ground each polygon standing between two heights shades at a time of a day,
/// exactly, on level ground ([`crate::zoning::shadow`], [`crate::zoning::sun`]).
pub(super) fn shadows(inp: &dyn Inputs, p: &Json) -> Result<ToolResult, String> {
    let solids = Solids::new(inp, p, "input", "heightField", "baseField")?;
    let day = Day::parse(s(p, "date"))?;
    let hour = match p.get("time") {
        Some(Json::Number(n)) => parse_hour(&n.to_string())?,
        _ => parse_hour(s(p, "time"))?,
    };
    let ground = Ground::new(inp)?;
    crate::control::check()?;
    let mut messages = Vec::new();
    let first = |row: &usize| {
        let mut at = None;
        solids.ds.features.geometry(*row)?.for_each_coord(|c| at = at.or_else(|| c.is_finite().then_some(c)));
        at
    };
    let Some(place) = solids.rows.iter().find_map(first).and_then(|c| ground.place(c)) else {
        return Err(format!("'{}' has no polygon with a place on the Earth", solids.ds.name));
    };
    let utc = offset(p, place.at.x, &mut messages)?;
    let sun = position(place.at.x, place.at.y, day, hour, utc);
    if sun.elevation <= 0.0 {
        return Err(format!(
            "the sun is below the horizon at '{}' then ({:.1} degrees), so nothing casts a shadow",
            solids.ds.name, sun.elevation
        ));
    }
    let dissolve = s(p, "dissolve") == "All";
    let fields =
        [("source", FieldType::Integer), ("top_m", FieldType::Double), ("base_m", FieldType::Double), ("shadow_m", FieldType::Double)];
    let mut out = Dataset::new(
        out_name(p, format!("{}_Shadows", solids.ds.name)),
        GeometryType::Polygon,
        fields.map(|(n, t)| Field::new(n, t)).to_vec(),
    );
    out.crs = solids.ds.crs;
    let (mut flat, mut dark, mut tall) = (0usize, 0usize, 0usize);
    let mut all: Vec<geo::Polygon<f64>> = Vec::new();
    let threads = crate::parallel::threads_for_scratch(solids.rows.len(), FEW, 1 << 16);
    crate::control::begin(solids.rows.len());
    // One plane for all where the shadows are merged, so they lie together.
    let shared = solids.rows.iter().find_map(first).map(|c| ground.flat.at(c.x, c.y));
    crate::parallel::try_map_runs_on(
        &solids.rows,
        threads,
        || (),
        |(), _, row| {
            let Some((base, top)) = solids.heights(*row) else { return Ok::<_, String>(Err(false)) };
            let Some((c, g)) = first(row).zip(solids.ds.features.geometry(*row)) else { return Ok(Err(false)) };
            let Some(place) = ground.place(c) else { return Ok(Err(false)) };
            let Some(per) = place.shadow(position(place.at.x, place.at.y, day, hour, utc)) else { return Ok(Err(true)) };
            let frame = ground.flat.at(c.x, c.y);
            let area = MultiPolygon::new(
                polygons(g).into_iter().map(|p| p.map_coords(|c| frame.to([c.x, c.y])).orient(Direction::Default)).collect(),
            );
            let got = cast(&[Tier { area, base, top }], per);
            Ok(Ok((frame, got, base, top, top * per.0.hypot(per.1))))
        },
        |&row, got| {
            let (frame, got, base, top, length) = match got {
                Ok(g) => g,
                Err(down) => {
                    *(if down { &mut dark } else { &mut flat }) += 1;
                    return Ok(());
                }
            };
            tall += usize::from(top > HIGHEST);
            let source = i64::try_from(row).unwrap_or(i64::MAX).saturating_add(1);
            if let (true, Some(shared)) = (dissolve, shared) {
                all.extend(got.0.into_iter().map(|p| p.map_coords(|c| shared.to(frame.back(c)))));
            } else if let Some(g) = shape(&got, &frame) {
                out.push_next(Some(g), vec![Value::Int(source), Value::Float(top), Value::Float(base), Value::Float(length)]);
            }
            Ok::<_, String>(())
        },
    )?;
    if let (true, Some(frame)) = (dissolve, shared) {
        // One union, which doesn't look at Cancel.
        crate::control::check()?;
        if let Some(g) = shape(&union_all(&all), &frame) {
            out.push_next(Some(g), vec![Value::Null; 4]);
        }
    }
    messages.insert(
        0,
        format!(
            "Cast Shadows: the sun is {:.2} degrees up, {:.2} degrees clockwise from north; a metre of height throws {:.2} m",
            sun.elevation,
            sun.azimuth,
            sun.shadow_per_metre().map_or(0.0, |(e, n)| e.hypot(n))
        ),
    );
    messages.push("Shadows are on level ground: the lie of the land is not taken into account".into());
    if tall > 0 {
        messages.push(format!("{tall} shape(s) are over {HIGHEST} m high: check Height Units"));
    }
    let mut losses = Vec::new();
    if flat + dark > 0 {
        let text = format!(
            "Cast Shadows: {} of {} shape(s) cast no shadow: {flat} with no height above their base or no polygon, {dark} with the sun down",
            flat + dark,
            solids.rows.len()
        );
        losses.push(LossMessage { code: LossCode::DroppedCalculationResult, text });
    }
    Ok(ToolResult { findings: None, losses, output: Output::Layer(out), messages })
}

/// Polygons of a lot's plane in the layer's coordinates.
fn shape(area: &MultiPolygon<f64>, frame: &Frame) -> Option<Geometry> {
    let ring = |r: &geo::LineString<f64>| r.0.iter().map(|c| frame.back(*c)).map(|[x, y]| Coord::new(x, y)).collect::<Vec<_>>();
    let polys: Vec<Vec<Vec<Coord>>> =
        area.0.iter().map(|p| std::iter::once(p.exterior()).chain(p.interiors()).map(ring).collect()).collect();
    (!polys.is_empty()).then_some(Geometry::Polygon(polys))
}

/// The most looks at the sun (points times steps of the day) a run takes that can't be cancelled.
const MAX_LOOKS: usize = 5_000_000;

/// Hours Of Sun: for each point, how long over a day the sun reaches it past the polygons that
/// stand around it, from the sun's place at the middle of each step of the day.
pub(super) fn hours(inp: &dyn Inputs, p: &Json) -> Result<ToolResult, String> {
    let ds = input(inp, p, "input")?;
    if ds.geometry_type != GeometryType::Point {
        return Err(format!(
            "the sun is counted at a point layer, and '{}' is a {} layer",
            ds.name,
            ds.geometry_type.label().to_lowercase()
        ));
    }
    let solids = Solids::new(inp, p, "obstacles", "obstacles_height", "obstacles_base")?;
    let day = Day::parse(s(p, "date"))?;
    let step = match p.get("step").filter(|v| !v.is_null()) {
        None => 10.0,
        Some(_) => num(p, "step")
            .filter(|m| (1.0..=60.0).contains(m))
            .ok_or_else(|| rustgis_data::error::ErrorCode::InvalidParameter.message("the step is 1 to 60 minutes"))?,
    };
    let ground = Ground::new(inp)?;
    let rows = rows(inp, p, "input", ds);
    let point = |row: usize| ds.features.geometry(row).and_then(|g| single_point(Some(g)).ok());
    let mut messages = Vec::new();
    let Some(place) = rows.iter().find_map(|&r| point(r)).and_then(|c| ground.place(c)) else {
        return Err(format!("'{}' has no point with a place on the Earth", ds.name));
    };
    let utc = offset(p, place.at.x, &mut messages)?;
    let steps = (24.0 * 60.0 / step).ceil() as usize;
    let hour = |k: usize| (k as f64 + 0.5) * 24.0 / steps as f64;
    let threads = crate::parallel::threads_for_scratch(rows.len(), 16, 1 << 16);
    if rows.len().saturating_mul(steps) > crate::parallel::work_cap(MAX_LOOKS, threads) {
        return Err(format!(
            "{} points at {steps} times of the day are too many for a run that can't be stopped; use a longer step or fewer points{}",
            rows.len(),
            crate::parallel::UNCAPPED_HINT
        ));
    }
    // The shapes with their heights, and where they are.
    let standing: Vec<(usize, f64, f64, Extent)> = solids
        .rows
        .iter()
        .filter_map(|&r| {
            let (base, top) = solids.heights(r)?;
            Some((r, base, top, solids.ds.features.geometry(r)?.extent()))
        })
        .collect();
    let highest = standing.iter().map(|s| s.2).fold(0.0, f64::max);
    let scale = rows.iter().find_map(|&r| point(r)).map_or([1.0; 2], |c| ground.flat.at(c.x, c.y).scale());
    let grid = Grid::new(standing.len(), Shape::Box, scale.map(|s| 50.0 / s), |i| {
        standing.get(i).map_or(([f64::NAN; 2], [f64::NAN; 2]), |s| ([s.3.min_x, s.3.min_y], [s.3.max_x, s.3.max_y]))
    });
    let mut out = ds.clone();
    let [sunny, possible] = out.ensure_fields([("sun_hours", FieldType::Double), ("sun_possible", FieldType::Double)]);
    let mut placeless = 0usize;
    crate::control::begin(rows.len());
    crate::parallel::try_map_runs_on(
        &rows,
        threads,
        || (Vec::<u32>::new(), Vec::<f64>::new(), crate::control::Pace::default()),
        |(found, crossings, pace), _, &row| {
            let Some((c, place)) = point(row).and_then(|c| Some((c, ground.place(c)?))) else { return Ok::<_, String>(None) };
            let frame = ground.flat.at(c.x, c.y);
            let (mut lit, mut up) = (0usize, 0usize);
            for k in 0..steps {
                let Some(per) = place.shadow(position(place.at.x, place.at.y, day, hour(k), utc)) else { continue };
                up += 1;
                // Toward the sun, to where the highest shape would still shade the point.
                let far = GeoCoord { x: -per.0 * highest, y: -per.1 * highest };
                grid.near([c.x, c.y], frame.back(far), [0.0; 2], Shape::Segment, found);
                let mut shaded = false;
                for s in found.iter().filter_map(|&i| standing.get(i as usize)) {
                    if pace.stop(64) {
                        return Err(crate::control::CANCELLED.to_string());
                    }
                    if solids.ds.features.geometry(s.0).is_some_and(|g| blocks(g, &frame, per, s.1, s.2, crossings)) {
                        shaded = true;
                        break;
                    }
                }
                lit += usize::from(!shaded);
            }
            Ok(Some((lit, up)))
        },
        |&row, got| {
            let hours = |n: usize| Value::Float(n as f64 * 24.0 / steps as f64);
            placeless += usize::from(got.is_none());
            let (a, b) = got.map_or((Value::Null, Value::Null), |(lit, up)| (hours(lit), hours(up)));
            out.features.set_value(row, sunny, a);
            out.features.set_value(row, possible, b);
            Ok::<_, String>(())
        },
    )?;
    messages.insert(
        0,
        format!(
            "Hours Of Sun: {} point(s), {} shape(s), the sun's place every {:.4} minutes",
            rows.len(),
            standing.len(),
            1440.0 / steps as f64
        ),
    );
    messages.push("Points and shapes are on level ground: the lie of the land is not taken into account".into());
    let mut losses = Vec::new();
    let flat = solids.rows.len() - standing.len();
    if placeless + flat > 0 {
        let text = format!(
            "Hours Of Sun: {placeless} point(s) with no place have no hours, and {flat} shape(s) with no height above their base or no polygon cast no shadow"
        );
        losses.push(LossMessage { code: LossCode::DroppedCalculationResult, text });
    }
    Ok(ToolResult { findings: None, losses, output: Output::Update { layer: ds.name.clone(), dataset: out }, messages })
}

/// Whether the shape `g` between `base` and `top` metres stands between the origin of `frame` and
/// the sun: the light that reaches the origin is over it at some height it has.
fn blocks(g: &Geometry, frame: &Frame, per: (f64, f64), base: f64, top: f64, crossings: &mut Vec<f64>) -> bool {
    let Geometry::Polygon(polys) = g else { return false };
    // The light's place over the ground is -per * height; a side is crossed at the heights where
    // it is on both.
    crossings.clear();
    for ring in polys.iter().flatten() {
        for w in ring.windows(2) {
            let [a, b] = w else { continue };
            let (a, b) = (frame.to([a.x, a.y]), frame.to([b.x, b.y]));
            // Which side of the light's line each end is on; one end on it counts as one side.
            let (sa, sb) = (per.0 * a.y - per.1 * a.x, per.0 * b.y - per.1 * b.x);
            if (sa > 0.0) == (sb > 0.0) {
                continue;
            }
            let t = sa / (sa - sb);
            let (x, y) = (a.x + (b.x - a.x) * t, a.y + (b.y - a.y) * t);
            crossings.push(-(x * per.0 + y * per.1) / (per.0 * per.0 + per.1 * per.1));
        }
    }
    crossings.sort_by(f64::total_cmp);
    // Between each two crossings the light's line is inside.
    crossings.as_chunks::<2>().0.iter().any(|[from, to]| from.max(base) < to.min(top))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustgis_data::raster::Crs;
    use serde_json::json;

    struct Layers(HashMap<String, Dataset>, Crs);
    impl Inputs for Layers {
        fn dataset(&self, layer: &str) -> Option<&Dataset> {
            self.0.get(layer)
        }
        fn selection(&self, _: &str) -> &[usize] {
            &[]
        }
        fn work_crs(&self) -> Crs {
            self.1
        }
    }

    /// Virginia State Plane North in feet, around a place in Arlington.
    const CRS: Crs = Crs::Epsg(2283);
    const AT: (f64, f64) = (11_880_000.0, 7_010_000.0);

    fn rectangle(x0: f64, y0: f64, x1: f64, y1: f64) -> Geometry {
        let c = |x: f64, y: f64| Coord::new(AT.0 + x, AT.1 + y);
        Geometry::Polygon(vec![vec![vec![c(x0, y0), c(x0, y1), c(x1, y1), c(x1, y0), c(x0, y0)]]])
    }

    /// A block of ten lots of 60 by 100 feet, in two rows back to back, with streets of 50 feet
    /// all around and blocks across them.
    fn parcels() -> Dataset {
        let mut ds = Dataset::new("parcels", GeometryType::Polygon, vec![Field::new("zone", FieldType::Text)]);
        ds.crs = Some(CRS);
        for row in 0..2 {
            for i in 0..5 {
                let (x, y) = (f64::from(i) * 60.0, f64::from(row) * 100.0);
                ds.push(Some(rectangle(x, y, x + 60.0, y + 100.0)), vec![Value::Text(if i == 4 { "C".into() } else { "r-6 ".into() })]);
            }
        }
        for (x0, y0, x1, y1) in
            [(-400.0, -300.0, 700.0, -50.0), (-400.0, 250.0, 700.0, 500.0), (-400.0, -50.0, -50.0, 250.0), (350.0, -50.0, 700.0, 250.0)]
        {
            ds.push(Some(rectangle(x0, y0, x1, y1)), vec![Value::Null]);
        }
        ds
    }

    fn table(name: &str, columns: &[&str], rows: &[&[&str]]) -> Dataset {
        let mut ds = Dataset::new(name, GeometryType::None, columns.iter().map(|c| Field::new(*c, FieldType::Text)).collect());
        for r in rows {
            ds.push(None, r.iter().map(|v| if v.is_empty() { Value::Null } else { Value::Text((*v).into()) }).collect());
        }
        ds
    }

    const COLUMNS: &[&str] = &[
        "district",
        "kind",
        "front",
        "side",
        "side_one",
        "sides_total",
        "rear",
        "rear_corner",
        "max_height",
        "max_coverage",
        "far",
        "max_units",
        "lot_area_per_unit",
    ];

    fn inputs() -> Layers {
        let rules = table(
            "rules",
            COLUMNS,
            &[
                &["R-6", "House", "25", "10", "8", "18", "25", "10", "35", "30", "", "1", ""],
                &["C", "Shop", "10", "", "", "", "", "", "45", "", "1.5", "", ""],
            ],
        );
        let new = table(
            "new",
            COLUMNS,
            &[
                &["R-6", "Flats", "25", "8", "", "", "25", "10", "45", "50", "", "", "1000"],
                &["C", "Shop", "10", "", "", "", "", "", "45", "", "1.5", "", ""],
            ],
        );
        let ds = [parcels(), rules, new];
        Layers(ds.into_iter().map(|d| (d.name.clone(), d)).collect(), CRS)
    }

    fn run(tool: &str, inp: &Layers, p: Json) -> Result<ToolResult, String> {
        let _plane = crate::convert::install(crate::convert::run_plane_for(inp.1));
        crate::run(tool, inp, &p)
    }
    fn made(r: ToolResult) -> Dataset {
        match r.output {
            Output::Update { dataset, .. } | Output::Layer(dataset) | Output::Table(dataset) => dataset,
            other => panic!("{other:?}"),
        }
    }
    fn number(ds: &Dataset, row: usize, field: &str) -> f64 {
        ds.value(row, ds.field_index(field).unwrap()).as_f64().unwrap()
    }
    fn words(ds: &Dataset, row: usize, field: &str) -> String {
        ds.value(row, ds.field_index(field).unwrap()).to_string()
    }

    #[test]
    fn a_blocks_parcels_are_allowed_what_the_rules_say_and_the_rest_are_reported() {
        let inp = inputs();
        let r = run("zoningCapacity", &inp, json!({"input": "parcels", "districtField": "zone", "rules": "rules"})).unwrap();
        let codes: Vec<&str> = r.losses.iter().map(|l| l.code.spec().id).collect();
        assert_eq!(codes, ["dropped.zoning-parcel"], "{:?}", r.losses);
        assert!(r.losses[0].text.starts_with("4 parcel(s)"), "{}", r.losses[0].text);
        let out = made(r);
        // An interior house lot: 42 by 50 feet inside its yards, 1,800 sq ft of it covered. The plane is
        // in US survey feet, longer than the rules' by two in a million.
        assert_eq!(
            (words(&out, 1, "zc_lot"), words(&out, 1, "zc_district"), words(&out, 1, "zc_floor_limit")),
            ("Interior".into(), "R-6".into(), "lot coverage and height".into())
        );
        assert!((number(&out, 1, "zc_buildable") - 2100.0).abs() < 0.05, "{}", number(&out, 1, "zc_buildable"));
        assert!((number(&out, 1, "zc_floor_area") - 5400.0).abs() < 0.05 && (number(&out, 1, "zc_volume") - 73_500.0).abs() < 2.0);
        assert_eq!((number(&out, 1, "zc_units"), words(&out, 1, "zc_units_limit")), (1.0, "units per lot".into()));
        // The corner lot has its front on the 60-foot side, 25 feet on the other street and 10 behind.
        assert_eq!(words(&out, 0, "zc_lot"), "Corner");
        assert!((number(&out, 0, "zc_buildable") - 27.0 * 65.0).abs() < 0.05);
        // A shop, held by its floor area ratio.
        assert_eq!((words(&out, 4, "zc_floor_limit"), number(&out, 4, "zc_floor_area").round()), ("floor area ratio".into(), 9000.0));
        assert!(out.value(10, out.field_index("zc_units").unwrap()).is_null());
    }

    #[test]
    fn a_clean_run_reports_no_loss_and_threads_change_nothing() {
        let mut inp = inputs();
        let whole = inp.0["parcels"].clone();
        let mut many = Dataset::new("parcels", GeometryType::Polygon, whole.fields.clone());
        many.crs = Some(CRS);
        for f in whole.features.rows() {
            many.push(f.geometry().cloned(), vec![Value::Text("R-6".into())]);
        }
        inp.0.insert("parcels".into(), many);
        let p = json!({"input": "parcels", "districtField": "zone", "rules": "rules", "newRules": "new"});
        let r = run("zoningCapacity", &inp, p.clone()).unwrap();
        assert!(r.losses.iter().all(|l| l.code == LossCode::ApproximatedZoningRule), "{:?}", r.losses);
        let _plane = crate::convert::install(crate::convert::run_plane_for(CRS));
        let one = made(capacity_on(&inp, &p, Some(1)).unwrap());
        assert_eq!(one, made(capacity_on(&inp, &p, Some(4)).unwrap()));
        assert_eq!(number(&one, 1, "zc_units_change"), 5.0);
    }

    /// Condominium units drawn on one piece of ground each have what one parcel there would, and the
    /// notice says that totals count the ground again.
    #[test]
    fn parcels_on_the_same_ground_have_the_same_and_say_so() {
        let mut inp = inputs();
        let alone = made(run("zoningCapacity", &inp, json!({"input": "parcels", "districtField": "zone", "rules": "rules"})).unwrap());
        let ds = inp.0.get_mut("parcels").unwrap();
        for _ in 0..3 {
            let unit = ds.features.geometry(1).cloned();
            ds.push(unit, vec![Value::Text("R-6".into())]);
        }
        // The same ground in another district has that district's.
        let unit = ds.features.geometry(1).cloned();
        ds.push(unit, vec![Value::Text("C".into())]);
        let r = run("zoningCapacity", &inp, json!({"input": "parcels", "districtField": "zone", "rules": "rules"})).unwrap();
        assert!(r.losses.iter().any(|l| l.text.contains("5 on the same ground as another")), "{:?}", r.losses);
        let out = made(r);
        for row in [1, 14, 15, 16] {
            assert_eq!(number(&out, row, "zc_floor_area"), number(&alone, 1, "zc_floor_area"));
            assert!(words(&out, row, "zc_note").contains("same ground"));
        }
        assert_eq!(number(&out, 17, "zc_floor_area").round(), 9000.0);
        assert_eq!(number(&out, 2, "zc_floor_area"), number(&alone, 2, "zc_floor_area"));
    }

    #[test]
    fn a_change_is_summed_by_district() {
        let out = made(
            run("zoningChange", &inputs(), json!({"input": "parcels", "districtField": "zone", "rules": "rules", "newRules": "new"}))
                .unwrap(),
        );
        let row = (0..out.features.len()).find(|&r| words(&out, r, "district") == "R-6").unwrap();
        assert_eq!(
            (number(&out, row, "parcels"), number(&out, row, "units"), number(&out, row, "new_units"), number(&out, row, "units_change")),
            (8.0, 8.0, 48.0, 40.0)
        );
    }

    #[test]
    fn a_zoning_layer_gives_the_districts_and_splits_a_lot() {
        let mut inp = inputs();
        let mut zones = Dataset::new("zones", GeometryType::Polygon, vec![Field::new("code", FieldType::Text)]);
        zones.crs = Some(CRS);
        zones.push(Some(rectangle(-10.0, -10.0, 150.0, 210.0)), vec![Value::Text("R-6".into())]);
        zones.push(Some(rectangle(150.0, -10.0, 310.0, 210.0)), vec![Value::Text("C".into())]);
        inp.0.insert("zones".into(), zones);
        let r =
            run("zoningCapacity", &inp, json!({"input": "parcels", "zoning": "zones", "zoning_field": "code", "rules": "rules"})).unwrap();
        assert!(r.losses.iter().any(|l| l.code == LossCode::ApproximatedZoningRule));
        let out = made(r);
        assert_eq!((words(&out, 1, "zc_district"), words(&out, 3, "zc_district")), ("R-6".into(), "C".into()));
        assert_eq!((words(&out, 2, "zc_district"), words(&out, 2, "zc_note")), ("R-6; C".into(), "split by a district line".into()));
        // Half a house lot's coverage on three floors and half a shop lot's floor area ratio.
        assert!((number(&out, 2, "zc_floor_area") - (900.0 * 3.0 + 3000.0 * 1.5)).abs() < 0.1, "{}", number(&out, 2, "zc_floor_area"));
    }

    #[test]
    fn envelopes_cast_shadows_and_take_the_sun_from_points() {
        let mut inp = inputs();
        let envelopes = made(run("zoningEnvelopes", &inp, json!({"input": "parcels", "districtField": "zone", "rules": "rules"})).unwrap());
        assert_eq!(envelopes.features.len(), 10);
        assert!((number(&envelopes, 1, "top_m") - 35.0 * FOOT).abs() < 1e-9 && number(&envelopes, 1, "base_m") == 0.0);
        let mut envelopes = envelopes;
        envelopes.name = "envelopes".into();
        inp.0.insert("envelopes".into(), envelopes);
        let p = json!({"input": "envelopes", "heightField": "top_m", "baseField": "base_m", "date": "2026-12-21", "time": "12:00", "utcOffset": -5});
        let r = run("castShadows", &inp, p).unwrap();
        assert!(r.losses.is_empty() && r.messages[0].contains("degrees up"), "{:?}", r.messages);
        let shadows = made(r);
        assert_eq!(shadows.features.len(), 10);
        // Near noon at 38.9 degrees north in December the sun is 27.6 degrees up.
        let length = number(&shadows, 1, "shadow_m") / (35.0 * FOOT);
        assert!((length - 1.91).abs() < 0.02, "{length}");
        let night = run(
            "castShadows",
            &inp,
            json!({"input": "envelopes", "heightField": "top_m", "date": "2026-12-21", "time": "01:00", "utcOffset": -5}),
        );
        assert!(night.unwrap_err().contains("below the horizon"));

        let mut points = Dataset::new("points", GeometryType::Point, vec![]);
        points.crs = Some(CRS);
        // Just north of a house's envelope, and far from every one.
        for (x, y) in [(90.0, 76.0), (-3000.0, 0.0)] {
            points.push(Some(Geometry::Point(Coord::new(AT.0 + x, AT.1 + y))), vec![]);
        }
        inp.0.insert("points".into(), points);
        let p = json!({"input": "points", "obstacles": "envelopes", "obstacles_height": "top_m", "obstacles_base": "base_m", "date": "2026-12-21", "utcOffset": -5});
        let out = made(run("sunHours", &inp, p).unwrap());
        let possible = number(&out, 1, "sun_possible");
        assert!((possible - 9.35).abs() < 0.2, "{possible}");
        assert!(number(&out, 0, "sun_hours") < 2.0 && number(&out, 1, "sun_hours") > possible - 0.5, "{}", number(&out, 0, "sun_hours"));
    }

    #[test]
    fn a_table_or_a_date_that_cannot_be_read_is_refused() {
        let mut inp = inputs();
        inp.0.insert("bad".into(), table("bad", COLUMNS, &[&["R-6", "", "25ish"]]));
        let e = run("zoningCapacity", &inp, json!({"input": "parcels", "districtField": "zone", "rules": "bad"})).unwrap_err();
        assert!(e.contains("25ish") && e.contains("front"), "{e}");
        let e = run("zoningCapacity", &inp, json!({"input": "parcels", "rules": "rules"})).unwrap_err();
        assert!(e.contains("district"), "{e}");
        let p = json!({"input": "parcels", "heightField": "zone", "date": "2026-02-30", "time": "12:00"});
        assert!(run("castShadows", &inp, p).unwrap_err().contains("not a date"));
    }
}
