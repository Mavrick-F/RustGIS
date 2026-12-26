//! The rules table: one row for each district, or for each kind of building a district allows,
//! with the dimensions its code sets. An empty cell is a limit the code doesn't set.

use rustgis_data::{Dataset, ValueRef};

/// Square metres in an acre (43,560 square feet of 0.3048 m).
pub const ACRE: f64 = 4_046.856_422_4;

/// One row of the table, its lengths in metres and areas in square metres.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Rule {
    pub district: String,
    /// The kind of building or lot the row is for, such as "Townhouse"; empty where a district has one row.
    pub kind: String,
    pub front: f64,
    /// The yard on a side street of a corner lot; the front yard's where the table has none.
    pub street_side: Option<f64>,
    pub side: f64,
    /// What both side yards must add up to, where that is more than twice `side`.
    pub sides_total: Option<f64>,
    /// What one of the two side yards may be cut to, less than `side`.
    pub side_one: Option<f64>,
    pub rear: f64,
    /// The rear yard of a corner lot, where the code sets another.
    pub rear_corner: Option<f64>,
    /// How wide a corner lot may be; past it the rear setback is `rear`.
    pub corner_width: Option<f64>,
    /// The side yards of a pipe-stem (flag) lot past its stem, where the code sets others.
    pub flag_side: Option<f64>,
    /// How far from the middle of a street a building stands, at least.
    pub street_center: Option<f64>,
    /// The same as a share of the building's height.
    pub center_ratio: Option<f64>,
    /// What the building's height adds to the side yards; the rear yard is then at least as deep.
    pub growth: Growth,
    /// Districts beside which a side or rear yard is at least `abutting_yard` and what
    /// `abutting_growth` adds to it.
    pub abutting: Vec<String>,
    pub abutting_yard: f64,
    pub abutting_growth: Growth,
    /// The row is for lots from the first area up to, not at, the second.
    pub lot_from: Option<f64>,
    pub lot_to: Option<f64>,
    /// Lots under the smallest area or width may still be built on, as lots of record.
    pub undersized: bool,
    pub min_area: Option<f64>,
    pub min_width: Option<f64>,
    /// The lot must be that wide halfway back too.
    pub width_middle: bool,
    /// The width may be a front part's, as large as `min_area`.
    pub width_front: bool,
    pub height: Option<f64>,
    pub stories: Option<f64>,
    /// How high a storey is taken to be, to tell how many fit under `height`.
    pub story_height: Option<f64>,
    /// The share of the lot buildings may cover, 0 to 1.
    pub coverage: Option<f64>,
    /// The lot area `coverage` is figured on for a smaller lot.
    pub coverage_lot: Option<f64>,
    /// The most ground buildings may cover, whatever the lot's area.
    pub max_footprint: Option<f64>,
    pub far: Option<f64>,
    /// Units per square metre of lot.
    pub density: Option<f64>,
    /// Lot area each unit needs.
    pub area_per_unit: Option<f64>,
    pub max_units: Option<f64>,
    /// `max_units` is "no limit": dwellings are allowed, however many.
    pub any_units: bool,
    /// Floor area each unit takes, where units are held to the floor area allowed.
    pub unit_size: Option<f64>,
    /// Above this height the envelope steps back by the three below, beyond its yards.
    pub step_height: Option<f64>,
    pub step_front: f64,
    pub step_side: f64,
    pub step_rear: f64,
    /// Rules of the code the columns can't hold, in words: counted and reported, never guessed.
    pub unsupported: String,
}

/// A yard that grows with the building: `add` more for each `step` of height, or part of one,
/// above `above`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Growth {
    pub above: f64,
    pub step: f64,
    pub add: f64,
}

impl Growth {
    /// What a building `height` metres high adds.
    pub fn at(&self, height: f64) -> f64 {
        if self.add <= 0.0 || self.step <= 0.0 {
            return 0.0;
        }
        // A height that is a whole number of steps but for rounding is that number of them.
        self.add * ((height - self.above) / self.step - 1e-6).ceil().max(0.0)
    }
}

impl Rule {
    /// Whether the yards depend on how high the building is.
    pub fn yards_grow(&self) -> bool {
        self.growth.add > 0.0 || self.center_ratio.is_some_and(|r| r > 0.0) || (self.abutting_growth.add > 0.0 && !self.abutting.is_empty())
    }
}

/// The table's columns with what each holds, for the tool's help and to tell a column it doesn't read.
pub const COLUMNS: &[(&str, &str)] = &[
    ("district", "the district's code, as the parcels have it (required)"),
    ("kind", "the building or lot type a row is for, where a district has several rows"),
    ("front", "front setback"),
    ("street_side", "setback from a side street on a corner lot; the front setback when empty"),
    ("side", "side setback, each"),
    ("sides_total", "both side setbacks together, at least"),
    ("side_one", "what one of the two side setbacks may be cut to, where the code allows it"),
    ("rear", "rear setback"),
    ("rear_corner", "rear setback of a corner lot, where it differs"),
    (
        "corner_width",
        "how wide a corner lot may be: the rear setback of the ground past it is an interior lot's; the whole lot is one when empty",
    ),
    ("flag_side", "side setback of a flag (pipe-stem) lot past its stem, where it differs"),
    ("street_center", "setback from the middle of each street"),
    ("street_center_ratio", "the same as a share of the building's height, such as 0.5"),
    ("side_above", "building height above which the side setbacks grow (the rear is then at least as deep)"),
    ("side_step", "height each growth of them is for, or part of it"),
    ("side_add", "what each adds"),
    ("abutting", "districts beside which a side or rear setback is at least abutting_yard, separated by semicolons"),
    ("abutting_yard", "that setback"),
    ("abutting_above", "building height above which it grows"),
    ("abutting_step", "height each growth of it is for, or part of it"),
    ("abutting_add", "what each adds"),
    ("lot_from", "the row is for lots of at least this area"),
    ("lot_to", "the row is for lots under this area"),
    ("undersized", "yes where a lot under the smallest area or width may be built on as a lot of record"),
    ("min_lot_area", "smallest lot, in square feet or square metres"),
    ("min_lot_width", "narrowest lot"),
    ("width_middle", "yes where the lot must also be that wide halfway back, across its depth line, and not only on average"),
    ("width_front", "yes where the width may be that of a front part of the lot as large as min_lot_area"),
    ("max_height", "building height"),
    ("max_stories", "storeys"),
    ("story_height", "height taken for a storey when max_height limits them"),
    ("max_coverage", "percent of the lot buildings may cover"),
    ("coverage_lot", "lot area max_coverage is figured on for a smaller lot"),
    ("max_footprint", "ground buildings may cover, whatever the lot"),
    ("far", "floor area as a multiple of the lot's"),
    ("density", "units an acre (a hectare with metres)"),
    ("lot_area_per_unit", "lot area each unit needs"),
    ("max_units", "units on a lot, or the words no limit where the code allows dwellings and sets none"),
    ("unit_size", "floor area each unit takes"),
    ("stepback_height", "height above which the building steps back"),
    ("stepback_front", "step-back from the front and side-street setbacks"),
    ("stepback_side", "step-back from the side setbacks"),
    ("stepback_rear", "step-back from the rear setback"),
    ("unsupported", "rules these columns can't hold, in words"),
];

/// Columns read and passed over without a word: notes to people.
const SILENT: &[&str] = &["note", "notes", "description", "name", "source", "section", "citation"];

/// The table read, and what of it wasn't.
#[derive(Debug, Default)]
pub struct Rules {
    pub rules: Vec<Rule>,
    /// Columns that are none of [`COLUMNS`].
    pub unread: Vec<String>,
    /// What a table in the National Zoning Atlas's layout has that wasn't made rules, with counts.
    pub notes: Vec<String>,
}

impl Rules {
    /// Reads every row of `table`, whose lengths are in feet or metres (`feet`). A cell that holds
    /// no number, or one no code could mean (negative, past sense), refuses the table and says
    /// where: a limit read as absent would allow what the code doesn't.
    pub fn read(table: &Dataset, feet: bool) -> Result<Rules, String> {
        if super::atlas::is_atlas(table) {
            return super::atlas::read(table);
        }
        let column = |name: &str| table.fields.iter().position(|f| f.name.trim().eq_ignore_ascii_case(name));
        let index: Vec<Option<usize>> = COLUMNS.iter().map(|(name, _)| column(name)).collect();
        let at = |name: &str| COLUMNS.iter().position(|(n, _)| *n == name).and_then(|i| index.get(i).copied().flatten());
        let Some(district) = at("district") else {
            return Err(format!("the rules table '{}' has no 'district' column", table.name));
        };
        let known = |n: &str| COLUMNS.iter().any(|(c, _)| n.eq_ignore_ascii_case(c)) || SILENT.iter().any(|c| n.eq_ignore_ascii_case(c));
        let unread = table.fields.iter().map(|f| f.name.trim()).filter(|n| !known(n)).map(String::from).collect();
        let (length, per_acre) = if feet { (0.3048, 1.0 / ACRE) } else { (1.0, 1e-4) };
        let area = length * length;
        let mut rules = Vec::new();
        for row in 0..table.features.len() {
            let text = |i: Option<usize>| i.map(|i| table.value(row, i)).map(text_of).unwrap_or_default();
            let name = text(Some(district));
            if name.is_empty() {
                continue;
            }
            let number = |column: &str, scale: f64| -> Result<Option<f64>, String> {
                let Some(i) = at(column) else { return Ok(None) };
                let value = table.value(row, i);
                let shown = text_of(value);
                if shown.is_empty() {
                    return Ok(None);
                }
                let got = value.as_f64().or_else(|| shown.parse().ok()).filter(|v| (0.0..=1e9).contains(v));
                got.map(|v| Some(v * scale)).ok_or_else(|| {
                    format!("the rules table '{}' has '{shown}' as {column} of district '{name}' (row {}), where a number of 0 or more belongs; leave it empty for no limit and put rules in words in 'unsupported'", table.name, row + 1)
                })
            };
            let coverage = number("max_coverage", 0.01)?;
            if coverage.is_some_and(|c| c > 1.0) {
                return Err(format!(
                    "the rules table '{}' has a max_coverage over 100 percent for district '{name}' (row {})",
                    table.name,
                    row + 1
                ));
            }
            let positive = |column: &str, scale: f64| -> Result<Option<f64>, String> {
                match number(column, scale)? {
                    Some(v) if v <= 0.0 => Err(format!(
                        "the rules table '{}' has a {column} of 0 for district '{name}' (row {}); leave it empty for no limit",
                        table.name,
                        row + 1
                    )),
                    v => Ok(v),
                }
            };
            let growth = |name: &str| -> Result<Growth, String> {
                let add = number(&format!("{name}_add"), length)?.unwrap_or(0.0);
                let step = positive(&format!("{name}_step"), length)?;
                if add > 0.0 && step.is_none() {
                    return Err(format!(
                        "the rules table '{}' has {name}_add but no {name}_step for district '{}' (row {})",
                        table.name,
                        text(Some(district)),
                        row + 1
                    ));
                }
                Ok(Growth { above: number(&format!("{name}_above"), length)?.unwrap_or(0.0), step: step.unwrap_or(0.0), add })
            };
            let yes = |column: &str| match text(at(column)).to_ascii_lowercase().as_str() {
                "" | "no" | "false" | "0" | "n" => Ok(false),
                "yes" | "true" | "1" | "y" => Ok(true),
                other => Err(format!(
                    "the rules table '{}' has '{other}' as {column} of district '{}' (row {}); write yes or no",
                    table.name,
                    text(Some(district)),
                    row + 1
                )),
            };
            let any_units = text(at("max_units")).eq_ignore_ascii_case("no limit");
            rules.push(Rule {
                side_one: number("side_one", length)?,
                rear_corner: number("rear_corner", length)?,
                corner_width: number("corner_width", length)?,
                flag_side: number("flag_side", length)?,
                street_center: number("street_center", length)?,
                center_ratio: number("street_center_ratio", 1.0)?,
                growth: growth("side")?,
                abutting: text(at("abutting")).split([';', ',']).map(|d| d.trim().to_string()).filter(|d| !d.is_empty()).collect(),
                abutting_yard: number("abutting_yard", length)?.unwrap_or(0.0),
                abutting_growth: growth("abutting")?,
                lot_from: number("lot_from", area)?,
                lot_to: number("lot_to", area)?,
                undersized: yes("undersized")?,
                width_middle: yes("width_middle")?,
                width_front: yes("width_front")?,
                coverage_lot: number("coverage_lot", area)?,
                max_footprint: number("max_footprint", area)?,
                kind: text(at("kind")),
                front: number("front", length)?.unwrap_or(0.0),
                street_side: number("street_side", length)?,
                side: number("side", length)?.unwrap_or(0.0),
                sides_total: number("sides_total", length)?,
                rear: number("rear", length)?.unwrap_or(0.0),
                min_area: number("min_lot_area", area)?,
                min_width: number("min_lot_width", length)?,
                height: number("max_height", length)?,
                stories: number("max_stories", 1.0)?,
                story_height: positive("story_height", length)?,
                coverage,
                far: number("far", 1.0)?,
                density: number("density", per_acre)?,
                area_per_unit: positive("lot_area_per_unit", area)?,
                max_units: if any_units { None } else { number("max_units", 1.0)? },
                any_units,
                unit_size: positive("unit_size", area)?,
                step_height: number("stepback_height", length)?,
                step_front: number("stepback_front", length)?.unwrap_or(0.0),
                step_side: number("stepback_side", length)?.unwrap_or(0.0),
                step_rear: number("stepback_rear", length)?.unwrap_or(0.0),
                unsupported: text(at("unsupported")),
                district: name.clone(),
            });
        }
        if rules.is_empty() {
            return Err(format!("the rules table '{}' has no row with a district", table.name));
        }
        Ok(Rules { rules, unread, notes: Vec::new() })
    }

    /// The rows for `district`, matched without regard to case or spaces around it.
    pub fn of<'a>(&'a self, district: &'a str) -> impl Iterator<Item = &'a Rule> {
        let district = district.trim();
        self.rules.iter().filter(move |r| r.district.eq_ignore_ascii_case(district))
    }
}

fn text_of(v: ValueRef<'_>) -> String {
    if v.is_null() { String::new() } else { v.to_string().trim().to_string() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_growth_counts_each_part_of_a_step() {
        let g = Growth { above: 25.0, step: 2.5, add: 1.0 };
        assert_eq!([20.0, 25.0, 26.0, 27.5, 27.6, 35.0].map(|h| g.at(h)), [0.0, 0.0, 1.0, 1.0, 2.0, 4.0]);
    }
}
