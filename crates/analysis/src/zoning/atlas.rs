//! A rules table in the field layout of the National Zoning Atlas: one row for each district, with
//! a set of columns for each number of homes in a building. It is turned into the rows
//! [`super::rules`] reads, one for each housing type the district allows by right.
//!
//! The fields are those of the atlas's own export (`1-Family Min. Lot`), of its editor's table
//! (`family1_minlotacres`) and of its methodology: Bronin and Ilyankou, "How to Make a Zoning
//! Atlas", <https://ssrn.com/abstract=3996609>. It is the source of what they mean:
//! `Allowed/Conditional` needs no public hearing, lots are in acres to the hundredth, coverage is a
//! whole percentage, and a cell is empty where the code is silent.

use super::rules::{ACRE, Rule, Rules};
use rustgis_data::Dataset;
use std::collections::{BTreeMap, HashMap};

const FOOT: f64 = 0.3048;
/// The longest a cell's words are repeated, in characters.
const WORDS: usize = 160;
const TYPES: [(&str, Option<f64>); 4] = [("1-Family", Some(1.0)), ("2-Family", Some(2.0)), ("3-Family", Some(3.0)), ("4+-Family", None)];

/// A figure of the atlas for a housing type: its columns after the type's name (the export's, the
/// methodology's where it differs, the editor's), what it is called here, and the unit it is in.
struct Figure {
    columns: &'static [&'static str],
    label: &'static str,
    /// Empty for a ratio, whose label says nothing.
    unit: &'static str,
}

const LOT: Figure = Figure { columns: &["minlot", "minlotacres"], label: "smallest lot", unit: "acres" };
const FRONT: Figure = Figure { columns: &["frontsetback", "frontsetbackft"], label: "front setback", unit: "feet" };
const SIDE: Figure = Figure { columns: &["sidesetback", "sidesetbackft"], label: "side setback", unit: "feet" };
const REAR: Figure = Figure { columns: &["rearsetback", "rearsetbackft"], label: "rear setback", unit: "feet" };
const COVERAGE: Figure =
    Figure { columns: &["maxlotcoveragebuildings", "maxlotcoveragebuilding"], label: "building coverage", unit: "percent" };
const HEIGHT: Figure = Figure { columns: &["maxheight", "maxheightoffeet", "maxheightft"], label: "height", unit: "feet" };
const STORIES: Figure = Figure { columns: &["maxstories", "maxheightofstories"], label: "stories", unit: "stories" };
const FAR: Figure = Figure { columns: &["floortoarearatio", "floorarearatio"], label: "floor area ratio", unit: "" };
const DENSITY: Figure = Figure { columns: &["maxdensity", "maxunitsperacre"], label: "density", unit: "units per acre" };
const UNIT_SIZE: Figure = Figure { columns: &["minunitsize", "minunitsqft"], label: "unit size", unit: "square feet" };

/// Figures the rules table has no column for, repeated in words.
const IN_WORDS: &[(&[&str], &str)] = &[
    (
        &["maxlotcoveragebuildingsimpervioussurface", "maxlotcoveragebuildingsandimpervioussurface", "maxlotcoveragebuildingimpervious"],
        "percent of the lot under buildings and paving, at most",
    ),
    (&["minparkingspaces", "minparking"], "parking spaces, at least"),
    (&["minparkingspacesperstudioor1br", "minparking1br"], "parking spaces for a studio or one bedroom, at least"),
    (&["minparkingspacesper2br", "minparking2br"], "parking spaces for two or more bedrooms, at least"),
    (&["maxbedrooms", "maxbedroomsperunit"], "bedrooms in a unit, at most"),
    (&["maxunits", "maxunitsperbuilding", "maxunitsperbldg"], "units in a building, at most"),
];

/// Conditions that hold where the cell says yes.
const CONDITIONS: &[(&[&str], &str)] = &[
    (&["affordablehousingonly", "affordableonly"], "affordable housing only"),
    (&["elderlyhousingonly", "elderlyonly"], "elderly housing only"),
    (&["connectiontosewerandorwaterrequired", "waterrequired"], "connection to sewer or water required"),
    (&["connectionorproximitytopublictransitrequired", "transitrequired"], "public transit nearby required"),
];

/// The housing the atlas has besides, which isn't converted: its treatment column and its name.
const OTHER_HOUSING: &[(&[&str], &str)] = &[
    (&["accessorydwellingunitadutreatment", "accessorytreatment"], "accessory dwelling units"),
    (&["affordablehousingahtreatment", "affordabletreatment"], "affordable housing"),
    (&["plannedresidentialdevelopmentprdtreatment", "plannedresidentialtreatment"], "planned residential development"),
];

/// Columns about the row, not the code, and those read without being rules.
const ABOUT: &[&str] = &[
    "lastupdated",
    "status",
    "jurisdictionstatus",
    "jurisdictionlastupdated",
    "state",
    "county",
    "jurisdiction",
    "parentjurisdiction",
    "abbreviateddistrictname",
    "fulldistrictname",
    "effectivestartdate",
    "changedorexpired",
    "districtmapped",
    "districtmappedbutextinct",
    "overlay",
    "typeofzoningdistrict",
    "affordablehousingdistrict",
    "elderlyhousingdistrict",
    "specialnotes",
    "tooltipnotes",
    "mobileormanufacturedhomepark",
    "id",
    "created",
    "updated",
    "expired",
    "type",
    "abbrvname",
    "name",
    "mapped",
    "extinct",
    "jurisdictionid",
    "specialnotes",
    "affordabledistrict",
    "elderlydistrict",
    "effectivedate",
    "acres",
    "govtype",
    "haszoning",
    "zoningcodepages",
    "countyid",
    "objectid",
];

/// A column's name as it is told apart: exports differ in case, spaces and punctuation, and some
/// put a letter before a name that starts with a digit (`F1_Family_Min__Lot`).
fn plain(name: &str) -> String {
    let s: String = name.chars().filter(char::is_ascii_alphanumeric).map(|c| c.to_ascii_lowercase()).collect();
    match s.strip_prefix('f') {
        Some(rest) if rest.starts_with(|c: char| c.is_ascii_digit()) => rest.to_string(),
        _ => s,
    }
}

fn keys(n: usize, column: &str) -> [String; 2] {
    [format!("{n}family{column}"), format!("family{n}{column}")]
}

/// The table's columns by their plain names.
struct Columns<'a> {
    table: &'a Dataset,
    by_name: HashMap<String, usize>,
}

impl Columns<'_> {
    fn of(table: &Dataset) -> Columns<'_> {
        let mut by_name = HashMap::new();
        for (i, f) in table.fields.iter().enumerate() {
            by_name.entry(plain(&f.name)).or_insert(i);
        }
        Columns { table, by_name }
    }
    /// The cell of the first of `names` the table has, empty where it says there is none.
    fn text(&self, row: usize, names: &[&str]) -> String {
        names.iter().find_map(|n| self.by_name.get(*n)).map_or_else(String::new, |&i| self.cell(row, i))
    }
    fn cell(&self, row: usize, column: usize) -> String {
        let v = self.table.value(row, column);
        let s = if v.is_null() { String::new() } else { v.to_string() };
        let s = s.trim();
        if s.eq_ignore_ascii_case("na") || s.eq_ignore_ascii_case("n/a") { String::new() } else { s.to_string() }
    }
    /// A housing type's cell and the unit beside it.
    fn typed(&self, row: usize, n: usize, columns: &[&str]) -> (String, String) {
        for key in columns.iter().flat_map(|c| keys(n, c)) {
            if let Some(&i) = self.by_name.get(&key) {
                let unit = self.by_name.get(&format!("{key}units")).map_or_else(String::new, |&u| self.cell(row, u));
                return (self.cell(row, i), unit);
            }
        }
        Default::default()
    }
}

fn yes(s: &str) -> bool {
    ["yes", "true", "1"].iter().any(|y| s.eq_ignore_ascii_case(y))
}

/// Words of a cell on one line, cut where they go on and on.
fn words(s: &str) -> String {
    let line = s.split_whitespace().collect::<Vec<_>>().join(" ");
    match line.char_indices().nth(WORDS) {
        Some((at, _)) => format!("{}… (cut)", line.get(..at).unwrap_or_default()),
        None => line,
    }
}

/// How a figure's unit is given.
#[derive(PartialEq)]
enum Unit {
    Its,
    /// The code has others besides, which the atlas's notes explain.
    Alternatives,
    Another,
}

impl Figure {
    fn unit(&self, given: &str) -> Unit {
        let given = given.trim().to_ascii_lowercase();
        if given == "alternatives" || given == "contextual" {
            return Unit::Alternatives;
        }
        // The lot of a building of two homes is in "Acres per 2-Family".
        let per_building = self.unit == "acres" && given.starts_with("acres per ") && given.ends_with("-family");
        if self.unit.is_empty() || given.is_empty() || given == "number" || given == self.unit || per_building {
            Unit::Its
        } else {
            Unit::Another
        }
    }

    /// The figure of housing type `n` in `row`; what isn't one number in the unit it should be in
    /// goes to `rest` in the table's words.
    fn read(&self, columns: &Columns<'_>, row: usize, n: usize, rest: &mut Vec<String>) -> Option<f64> {
        let (cell, given) = columns.typed(row, n, self.columns);
        if cell.is_empty() {
            return None;
        }
        let unit = self.unit(&given);
        let most = if self.unit == "percent" { 1.0..=100.0 } else { 0.0..=1e9 };
        // A share of the lot under one percent is a fraction, or no code's.
        let number = cell.parse::<f64>().ok().filter(|v| (*v == 0.0 || most.contains(v)) && unit != Unit::Another);
        match number {
            Some(v) => {
                if unit == Unit::Alternatives {
                    rest.push(format!("{} {} has alternatives", self.label, words(&cell)));
                }
                Some(v)
            }
            None => {
                let given = if given.is_empty() { String::new() } else { format!(" ({})", words(&given)) };
                rest.push(format!("{} {}{given}", self.label, words(&cell)));
                None
            }
        }
    }

    /// The same for what is at most the figure. Tables have a 0 there for a code that gives none,
    /// and nothing could be built under it, so it is no limit but is told.
    fn most(&self, columns: &Columns<'_>, row: usize, n: usize, rest: &mut Vec<String>) -> Option<f64> {
        let v = self.read(columns, row, n, rest)?;
        if v > 0.0 {
            return Some(v);
        }
        rest.push(format!("{} given as 0, taken as none", self.label));
        None
    }
}

/// The least area, m², of a lot the atlas gives as `acres`. It rounds to the hundredth of an acre,
/// so a code's 10,000 square feet are 0.23 (10,019), which the lots made to that code are under: a
/// lot that rounds to the figure has it.
fn least_lot(acres: f64) -> f64 {
    let rounded = ((acres * 100.0).round() - acres * 100.0).abs() < 1e-6;
    (if rounded { acres - 0.005 } else { acres }) * ACRE
}

/// Whether `table` is laid out as the atlas's: it has a column for how each housing type is treated
/// and none called `district`.
pub fn is_atlas(table: &Dataset) -> bool {
    let has = |name: &str| table.fields.iter().any(|f| plain(&f.name) == name);
    !has("district")
        && (1..=TYPES.len()).any(|n| keys(n, "treatment").iter().any(|k| has(k)) || (has(&format!("{n}f")) && has(&format!("{n}mls"))))
}

/// The rows of an atlas table as rules, one for each housing type a district allows by right.
pub fn read(table: &Dataset) -> Result<Rules, String> {
    let columns = Columns::of(table);
    let has = |names: &[&str]| names.iter().any(|n| columns.by_name.contains_key(*n));
    if !(1..=TYPES.len()).any(|n| keys(n, "treatment").iter().any(|k| has(&[k]))) {
        return Err(format!(
            "the rules table '{}' is the National Zoning Atlas's web map file, which has no setbacks or heights and gives lot sizes only in ranges; use the export with columns such as '1-Family Treatment' and '1-Family Min. Lot'",
            table.name
        ));
    }
    let (short, full) = (["abbreviateddistrictname", "abbrvname"], ["fulldistrictname", "name"]);
    if !has(&short) && !has(&full) {
        return Err(format!("the rules table '{}' has the National Zoning Atlas's columns but no 'Abbreviated District Name'", table.name));
    }

    let mut out = Rules { unread: unread(table), ..Rules::default() };
    let mut places: HashMap<String, String> = HashMap::new();
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut districts = 0usize;
    let mut rounded = 0usize;
    for row in 0..table.features.len() {
        crate::control::check().map_err(String::from)?;
        let mut count = |what: String| *counts.entry(what).or_default() += 1;
        let mut district = columns.text(row, &short);
        if district.is_empty() {
            district = columns.text(row, &full);
            if district.is_empty() {
                count("row(s) have no district name and were not read".into());
                continue;
            }
            count("district(s) have no abbreviated name and go by the full one".into());
        }
        if yes(&columns.text(row, &["overlay"])) {
            count("overlay district(s) were not read: their empty cells stand for the district under them".into());
            continue;
        }
        // The atlas covers many places, whose codes use the same letters for other rules.
        let place = [["state"], ["county"], ["jurisdiction"]].map(|c| columns.text(row, &c)).join(", ");
        let first = places.entry(district.to_uppercase()).or_insert_with(|| place.clone());
        if *first != place {
            return Err(format!(
                "the rules table '{}' has district '{}' in more than one jurisdiction ({} and {}); keep one jurisdiction's rows",
                table.name,
                words(&district),
                words(first),
                words(&place)
            ));
        }
        districts += 1;
        for (names, what) in OTHER_HOUSING {
            let treated = plain(&columns.text(row, names));
            if treated.starts_with("allowed") || treated.ends_with("hearing") {
                count(format!("district(s) also allow {what}, which was not read"));
            }
        }
        let mut shared = Vec::new();
        for (names, what) in [
            (["affordablehousingdistrict", "affordabledistrict"], "affordable housing district"),
            (["elderlyhousingdistrict", "elderlydistrict"], "elderly housing district"),
        ] {
            if yes(&columns.text(row, &names)) {
                shared.push(what.to_string());
            }
        }
        if yes(&columns.text(row, &["districtmappedbutextinct", "extinct"])) {
            shared.push("the district is on the map but no longer in the code".into());
        }
        let expired = columns.text(row, &["changedorexpired", "expired"]);
        if !expired.is_empty() && !["no", "false"].iter().any(|n| expired.eq_ignore_ascii_case(n)) {
            shared.push(format!("changed or expired: {}", words(&expired)));
        }
        for names in ["specialnotes", "tooltipnotes"] {
            let note = columns.text(row, &[names]);
            if !note.is_empty() {
                shared.push(format!("note: {}", words(&note)));
            }
        }

        for (i, (kind, units)) in TYPES.iter().enumerate() {
            let n = i + 1;
            let (treatment, _) = columns.typed(row, n, &["treatment"]);
            match plain(&treatment).as_str() {
                "allowedconditional" | "allowed" => {}
                "prohibited" => continue,
                "publichearing" | "hearing" => {
                    count(format!("district(s) allow {kind} housing only after a public hearing: not by right, so not read"));
                    continue;
                }
                "" => {
                    count(format!("district(s) don't say how {kind} housing is treated: not read"));
                    continue;
                }
                _ => {
                    count(format!("district(s) treat {kind} housing as '{}', which isn't by right: not read", words(&treatment)));
                    continue;
                }
            }
            let mut rest = Vec::new();
            let lot = LOT.read(&columns, row, n, &mut rest).filter(|a| *a > 0.0);
            rounded += usize::from(lot.is_some_and(|a| least_lot(a) < a * ACRE));
            let length = |f: &Figure, rest: &mut Vec<String>| f.read(&columns, row, n, rest).unwrap_or(0.0) * FOOT;
            let rule = Rule {
                district: district.clone(),
                kind: (*kind).to_string(),
                min_area: lot.map(least_lot),
                front: length(&FRONT, &mut rest),
                side: length(&SIDE, &mut rest),
                rear: length(&REAR, &mut rest),
                coverage: COVERAGE.most(&columns, row, n, &mut rest).map(|p| p / 100.0),
                height: HEIGHT.most(&columns, row, n, &mut rest).map(|h| h * FOOT),
                stories: STORIES.most(&columns, row, n, &mut rest),
                far: FAR.most(&columns, row, n, &mut rest),
                density: DENSITY.most(&columns, row, n, &mut rest).map(|d| d / ACRE),
                unit_size: UNIT_SIZE.read(&columns, row, n, &mut rest).filter(|a| *a > 0.0).map(|a| a * FOOT * FOOT),
                max_units: *units,
                any_units: units.is_none(),
                ..Rule::default()
            };
            for (names, what) in IN_WORDS {
                let (cell, _) = columns.typed(row, n, names);
                if !cell.is_empty() && cell.parse::<f64>() != Ok(0.0) {
                    rest.push(format!("{what}: {}", words(&cell)));
                }
            }
            for (names, what) in CONDITIONS {
                if yes(&columns.typed(row, n, names).0) {
                    rest.push((*what).to_string());
                }
            }
            rest.extend(shared.iter().cloned());
            out.rules.push(Rule { unsupported: rest.join("; "), ..rule });
        }
    }
    if out.rules.is_empty() {
        return Err(format!(
            "the rules table '{}' has the National Zoning Atlas's columns, but none of its {districts} district(s) allows housing by right",
            table.name
        ));
    }
    out.notes.push(format!("'{}' was read as a National Zoning Atlas table, in acres and feet: {} kind(s) of housing allowed by right in {districts} district(s)", table.name, out.rules.len()));
    out.notes.extend(counts.into_iter().map(|(what, n)| format!("'{}': {n} {what}", table.name)));
    if rounded > 0 {
        out.notes.push(format!("'{}': {rounded} smallest lot(s) are rounded to a hundredth of an acre; a lot up to 218 square feet under one is taken to meet it", table.name));
    }
    Ok(out)
}

/// The columns that are none of the atlas's.
fn unread(table: &Dataset) -> Vec<String> {
    let known = |name: &str| {
        let name = plain(name);
        let name = name.strip_suffix("units").filter(|n| !n.ends_with("max")).unwrap_or(&name);
        // Housing that isn't converted is counted by its treatment.
        if ABOUT.contains(&name)
            || ["ah", "adu", "prd", "accessory", "affordable", "plannedresidential"].iter().any(|p| name.starts_with(p))
        {
            return true;
        }
        let figures = [&LOT, &FRONT, &SIDE, &REAR, &COVERAGE, &HEIGHT, &STORIES, &FAR, &DENSITY, &UNIT_SIZE];
        let mut all =
            figures.iter().flat_map(|f| f.columns).chain(IN_WORDS.iter().chain(CONDITIONS).flat_map(|(c, _)| *c)).chain(&["treatment"]);
        all.any(|c| (1..=TYPES.len()).any(|n| keys(n, c).iter().any(|k| k == name)))
    };
    table.fields.iter().map(|f| f.name.trim()).filter(|n| !known(n)).map(String::from).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustgis_data::{Field, FieldType, GeometryType, Value};

    fn table(columns: &[&str], rows: &[&[&str]]) -> Dataset {
        let mut ds = Dataset::new("atlas", GeometryType::None, columns.iter().map(|c| Field::new(*c, FieldType::Text)).collect());
        for r in rows {
            ds.push(None, r.iter().map(|v| if v.is_empty() { Value::Null } else { Value::Text((*v).into()) }).collect());
        }
        ds
    }

    /// One row as a table of (column, cell).
    fn one(cells: &[(&str, &str)]) -> Dataset {
        let (columns, row): (Vec<&str>, Vec<&str>) = cells.iter().copied().unzip();
        table(&columns, &[&row])
    }

    fn near(a: Option<f64>, b: f64) -> bool {
        a.is_some_and(|a| (a - b).abs() < 1e-9 * b.max(1.0))
    }

    #[test]
    fn a_district_gives_a_rule_for_each_type_allowed_by_right() {
        let t = table(
            &[
                "Jurisdiction",
                "Abbreviated District Name",
                "Full District Name",
                "Overlay",
                "1-Family Treatment",
                "2-Family Treatment",
                "3-Family Treatment",
                "4+-Family Treatment",
                "1-Family Min. Lot",
                "1-Family Min. Lot Units",
                "1-Family Front Setback",
                "1-Family Front Setback Units",
                "1-Family Side Setback",
                "1-Family Side Setback Units",
                "1-Family Rear Setback",
                "1-Family Max. Lot Coverage - Buildings",
                "1-Family Max. Lot Coverage - Buildings Units",
                "1-Family Max. Stories",
                "1-Family Max. Height",
                "2-Family Min. Lot",
                "2-Family Min. Lot Units",
                "4+-Family Max. Density",
                "4+-Family Max. Density Units",
                "4+-Family Floor to Area Ratio",
                "4+-Family Min. Unit Size",
                "4+-Family Min. Unit Size Units",
            ],
            &[
                &[
                    "Irving",
                    "R-6",
                    "Single family",
                    "No",
                    "Allowed/Conditional",
                    "Public Hearing",
                    "Prohibited",
                    "Prohibited",
                    "0.17",
                    "Acres",
                    "25",
                    "Feet",
                    "6",
                    "Feet",
                    "20",
                    "40",
                    "Percent",
                    "2.5",
                    "35",
                    "",
                    "N/A",
                    "",
                    "N/A",
                    "",
                    "",
                    "N/A",
                ],
                &[
                    "Irving",
                    "R-MF",
                    "Apartments",
                    "No",
                    "Prohibited",
                    "Allowed/Conditional",
                    "Prohibited",
                    "Allowed/Conditional",
                    "",
                    "N/A",
                    "",
                    "N/A",
                    "",
                    "N/A",
                    "",
                    "",
                    "N/A",
                    "",
                    "",
                    "0.125",
                    "Acres per 2-Family",
                    "18",
                    "Units per Acre",
                    "1.5",
                    "700",
                    "Square Feet",
                ],
                &[
                    "Irving",
                    "H-O",
                    "Historic",
                    "Yes",
                    "Allowed/Conditional",
                    "Overlay",
                    "Overlay",
                    "Overlay",
                    "",
                    "N/A",
                    "",
                    "N/A",
                    "",
                    "N/A",
                    "",
                    "",
                    "N/A",
                    "",
                    "",
                    "",
                    "N/A",
                    "",
                    "N/A",
                    "",
                    "",
                    "N/A",
                ],
            ],
        );
        assert!(is_atlas(&t));
        // The hook sends it here whatever unit the run is in.
        let r = Rules::read(&t, false).unwrap();
        let kinds: Vec<_> = r.rules.iter().map(|r| (r.district.as_str(), r.kind.as_str(), r.max_units)).collect();
        assert_eq!(kinds, [("R-6", "1-Family", Some(1.0)), ("R-MF", "2-Family", Some(2.0)), ("R-MF", "4+-Family", None)]);
        let (house, flats) = (&r.rules[0], &r.rules[2]);
        assert!(
            near(house.min_area, 0.165 * ACRE)
                && near(house.coverage, 0.4)
                && near(house.height, 35.0 * FOOT)
                && house.stories == Some(2.5)
        );
        assert!(near(Some(house.front), 25.0 * FOOT) && near(Some(house.side), 6.0 * FOOT) && near(Some(house.rear), 20.0 * FOOT));
        assert_eq!((house.unsupported.as_str(), house.far, house.density), ("", None, None));
        assert!(near(r.rules[1].min_area, 0.125 * ACRE));
        assert!(
            near(flats.density, 18.0 / ACRE)
                && near(flats.far, 1.5)
                && near(flats.unit_size, 700.0 * FOOT * FOOT)
                && flats.min_area.is_none()
        );
        assert!(r.unread.is_empty(), "{:?}", r.unread);
        let notes = r.notes.join("\n");
        for part in [
            "3 kind(s)",
            "1 overlay district(s)",
            "1 district(s) allow 2-Family housing only after a public hearing",
            "1 smallest lot(s) are rounded",
        ] {
            assert!(notes.contains(part), "{part} in {notes}");
        }
    }

    #[test]
    fn a_lot_made_to_the_codes_square_feet_meets_the_rounded_acres() {
        const SF: f64 = FOOT * FOOT;
        for (feet, acres) in [(5000.0, 0.11), (6000.0, 0.14), (10000.0, 0.23), (20000.0, 0.46), (40000.0, 0.92), (43560.0, 1.0)] {
            assert!(least_lot(acres) <= feet * SF && least_lot(acres) > (feet - 436.0) * SF, "{feet}");
        }
        assert_eq!(least_lot(0.115), 0.115 * ACRE);
        assert!(least_lot(0.01) > 0.0);
    }

    #[test]
    fn what_the_rules_have_no_column_for_is_said() {
        let r = read(&one(&[
            ("Abbreviated District Name", "A"),
            ("4+-Family Treatment", "Allowed/Conditional"),
            ("4+-Family Elderly Housing Only", "Yes"),
            ("4+-Family Affordable Housing Only", "No"),
            ("4+-Family Connection to Sewer and/or Water Required", "Yes"),
            ("4+-Family Min. Parking Spaces Per 2+ BR", "2"),
            ("4+-Family Max. Units", "12"),
            ("4+-Family Max. Stories", "3"),
            ("4+-Family Max. Stories Units", "Alternatives"),
            ("4+-Family Side Setback", "20, 25"),
            ("4+-Family Side Setback Units", "Alternatives"),
            ("Tooltip Notes", "Upper\nstories only."),
            ("Accessory Dwelling Unit (ADU) Treatment", "Allowed/Conditional"),
            ("Shade", "blue"),
        ]))
        .unwrap();
        let rule = &r.rules[0];
        assert_eq!(
            rule.unsupported,
            "side setback 20, 25 (Alternatives); stories 3 has alternatives; parking spaces for two or more bedrooms, at least: 2; units in a building, at most: 12; elderly housing only; connection to sewer or water required; note: Upper stories only."
        );
        assert_eq!((rule.side, rule.stories, rule.max_units), (0.0, Some(3.0), None));
        assert_eq!(r.unread, ["Shade"]);
        assert!(r.notes.iter().any(|n| n.contains("1 district(s) also allow accessory dwelling units")), "{:?}", r.notes);
    }

    #[test]
    fn the_editors_and_a_geodatabases_names_are_read_too() {
        let r = read(&one(&[
            ("abbrvname", "R1"),
            ("family1_treatment", "allowed"),
            ("family2_treatment", "hearing"),
            ("family1_minlotacres", "0.5"),
            ("family1_minlotacres_units", "number"),
            ("family1_maxheightft", "35"),
        ]))
        .unwrap();
        assert!(r.rules.len() == 1 && near(r.rules[0].min_area, 0.495 * ACRE) && near(r.rules[0].height, 35.0 * FOOT));
        let r = read(&one(&[
            ("Abbreviated District Name", "R1"),
            ("F1_Family_Treatment", "Allowed/Conditional"),
            ("F1_Family_Front_Setback", "30"),
            ("F1_Family_Front_Setback_Units", "Feet"),
            ("F4__Family_Treatment", "Prohibited"),
        ]))
        .unwrap();
        assert!(r.rules.len() == 1 && near(Some(r.rules[0].front), 30.0 * FOOT) && r.unread.is_empty());
    }

    #[test]
    fn hostile_cells_set_no_limit_and_are_repeated() {
        let long = "é".repeat(5000);
        for cell in ["-5", "NaN", "inf", "1e300", "5 ft", long.as_str()] {
            let r = read(&one(&[
                ("Abbreviated District Name", "R1"),
                ("1-Family Treatment", "Allowed/Conditional"),
                ("1-Family Min. Lot", cell),
                ("1-Family Rear Setback", cell),
                ("1-Family Max. Lot Coverage - Buildings", cell),
                ("1-Family Max. Height", cell),
            ]))
            .unwrap();
            let rule = &r.rules[0];
            assert_eq!((rule.min_area, rule.rear, rule.coverage, rule.height), (None, 0.0, None, None), "{cell}");
            assert!(rule.unsupported.contains("rear setback") && rule.unsupported.chars().count() < 900);
        }
        // Another unit, a fraction for a percentage, and the zeros of a code that gives no figures.
        let r = read(&one(&[
            ("Abbreviated District Name", "R1"),
            ("1-Family Treatment", "Allowed/Conditional"),
            ("1-Family Min. Lot", "5000"),
            ("1-Family Min. Lot Units", "Square Feet"),
            ("1-Family Max. Lot Coverage - Buildings", "0.4"),
            ("1-Family Max. Height", "0"),
            ("1-Family Front Setback", "0"),
        ]))
        .unwrap();
        assert_eq!((r.rules[0].min_area, r.rules[0].coverage, r.rules[0].height), (None, None, None));
        assert_eq!(r.rules[0].unsupported, "smallest lot 5000 (Square Feet); building coverage 0.4; height given as 0, taken as none");
    }

    #[test]
    fn a_table_that_would_mislead_is_refused() {
        let columns = ["Jurisdiction", "Abbreviated District Name", "1-Family Treatment"];
        let e = read(&table(&columns, &[&["Norfolk", "R-1", "Allowed/Conditional"], &["Hampton", "r-1", "Prohibited"]])).unwrap_err();
        assert!(e.contains("more than one jurisdiction"), "{e}");
        let e = read(&table(&columns, &[&["Norfolk", "R-1", "Public Hearing"], &["Norfolk", "R-2", "whatever"]])).unwrap_err();
        assert!(e.contains("none of its 2 district(s)"), "{e}");
        let e = read(&one(&[("1-Family Treatment", "Allowed/Conditional")])).unwrap_err();
        assert!(e.contains("Abbreviated District Name"), "{e}");
        let map = one(&[("Z", "R-1"), ("1F", "A"), ("1MLS", "B")]);
        assert!(is_atlas(&map) && read(&map).unwrap_err().contains("only in ranges"));
        assert!(!is_atlas(&one(&[("district", "R-1"), ("1-Family Treatment", "Allowed/Conditional")])));
    }
}
