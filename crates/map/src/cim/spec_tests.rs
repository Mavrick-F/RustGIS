//! Every type of the specification, put in a document where the specification has it and imported: it
//! is read, or said to be lost with a loss code. Needs the specification itself, which isn't ours to
//! keep: `RUSTGIS_CIM_SPEC` names its folder of versions (`docs`).

use std::collections::{BTreeMap, BTreeSet, BinaryHeap, HashMap};

use serde_json::{Map, Value, json};

use super::types::{READERS, TYPES, fate};
use super::{Ctx, Report, enums, kind, open, structure, unlooked};

/// What a property holds.
#[derive(Clone, Debug, Default)]
struct Held {
    /// The types an object in it can be of; none for a plain value.
    types: Vec<String>,
    /// The type of a plain value (`boolean`, `string`, `double`, or an enumeration's name).
    plain: String,
    many: bool,
}

/// The specification: each type's properties, those of its bases included.
struct Spec(BTreeMap<String, BTreeMap<String, Held>>);

fn word(t: &str) -> String {
    t.split(|c: char| !c.is_alphanumeric() && c != '_').next().unwrap_or("").to_string()
}

impl Spec {
    fn read(docs: &str) -> Spec {
        // What each kind can be (`Color`: `CIMRGBColor` …), and what each type is made on.
        let mut kinds: HashMap<String, BTreeSet<String>> = HashMap::new();
        let mut rows: Vec<(String, String, String)> = Vec::new();
        for version in ["v2", "v3"] {
            for file in std::fs::read_dir(std::path::Path::new(docs).join(version)).unwrap() {
                let file = file.unwrap().path();
                let name = file.file_name().unwrap().to_string_lossy().into_owned();
                let text = String::from_utf8_lossy(&std::fs::read(&file).unwrap()).into_owned();
                let (mut of, mut listing) = (String::new(), false);
                for line in text.lines() {
                    if let Some(h) = line.strip_prefix("### ") {
                        listing = h.starts_with("Enumeration");
                        if name == "Types.md" {
                            of = word(h).to_lowercase();
                        } else if !listing && fate(&of).is_some() && fate(&word(h)).is_some() {
                            kinds.entry(word(h).to_lowercase()).or_default().insert(of.clone());
                        }
                    } else if let Some(h) = line.strip_prefix("## ") {
                        // (`Types.md` ends in a list of every type there is.)
                        (of, listing) = (if name == "Types.md" { String::new() } else { word(h) }, false);
                    } else if name == "Types.md" && !of.is_empty() && line.starts_with('[') {
                        kinds.entry(of.clone()).or_default().insert(word(&line[1..]));
                    } else if let Some(row) = line.strip_prefix('|').filter(|_| !listing && fate(&of).is_some()) {
                        let mut cells = row.split('|').map(str::trim);
                        let (Some(p), Some(t)) = (cells.next(), cells.next()) else { continue };
                        if !p.is_empty() && word(p) == p && p != "Property" {
                            rows.push((of.clone(), p.to_string(), t.to_string()));
                        }
                    }
                }
            }
        }
        let known: HashMap<String, &str> = TYPES.iter().map(|t| (t.name.to_lowercase(), t.name)).collect();
        let mut spec: BTreeMap<String, BTreeMap<String, Held>> = TYPES.iter().map(|t| (t.name.to_string(), BTreeMap::new())).collect();
        for (of, property, t) in rows {
            let inner = t.trim_start_matches('[');
            let mut held = Held { many: t.starts_with("[[") || (t.starts_with('[') && !t.contains("](")), ..Held::default() };
            if let Some(e) = inner.strip_prefix("enumeration ") {
                held.plain = word(e);
            } else {
                let name = word(inner).to_lowercase();
                let mut types: BTreeSet<String> = BTreeSet::new();
                for n in [name.clone(), format!("cim{name}"), name.trim_start_matches("cim").to_string()] {
                    types.extend(known.get(&n).map(|t| t.to_string()));
                    types.extend(kinds.get(&n).into_iter().flatten().filter(|t| fate(t).is_some()).cloned());
                }
                // And what is made on those, the network layers on the feature layer.
                for t in types.clone() {
                    types.extend(kinds.get(&t.to_lowercase()).into_iter().flatten().cloned());
                }
                held.types = types.into_iter().collect();
                held.plain = name;
            }
            spec.get_mut(&of).unwrap().insert(property, held);
        }
        Spec(spec)
    }

    /// A value of its own for each plain property of `of`.
    fn filled(&self, of: &str) -> Map<String, Value> {
        let mut out = Map::new();
        for (name, held) in self.0.get(of).into_iter().flatten().filter(|(_, h)| h.types.is_empty()) {
            let one = match held.plain.as_str() {
                "boolean" => json!(true),
                "string" => json!("x"),
                "double" | "long" | "int" | "float" | "short" | "integer" => json!(7),
                e => match enums::values(e).and_then(|v| v.split(' ').next_back()) {
                    Some(v) => json!(v),
                    None => continue,
                },
            };
            out.insert(name.clone(), if held.many { json!([one, one, one]) } else { one });
        }
        out
    }

    /// For each type, the shortest way to it from a document: what holds it, and at which property.
    /// Through what the readers read where there is such a way.
    fn ways(&self) -> HashMap<String, (String, String)> {
        let mut ways: HashMap<String, (String, String)> = HashMap::new();
        let mut done: BTreeMap<String, usize> = BTreeMap::new();
        let mut todo = BinaryHeap::new();
        for root in ROOTS {
            done.insert(root.to_string(), 0);
            todo.push((std::cmp::Reverse(0), root.to_string()));
        }
        while let Some((std::cmp::Reverse(cost), of)) = todo.pop() {
            if done.get(&of).is_some_and(|c| *c < cost) {
                continue;
            }
            for (property, held) in self.0.get(&of).into_iter().flatten() {
                for t in held.types.iter().filter(|t| belongs(property, t)) {
                    let named = READERS.iter().any(|r| r.contains(&format!("\"{property}\"")));
                    let next = cost
                        + if fate(&of).is_some_and(|f| f.read) || cost == 0 { 1 } else { 50 }
                        + if named { 0 } else { 10 }
                        + if of.ends_with("Layer") && of != "CIMFeatureLayer" || of.ends_with("Table") && of != "CIMFeatureTable" {
                            5
                        } else {
                            0
                        };
                    if done.get(t).is_none_or(|c| next < *c) {
                        done.insert(t.clone(), next);
                        ways.insert(t.clone(), (of.clone(), property.clone()));
                        todo.push((std::cmp::Reverse(next), t.clone()));
                    }
                }
            }
        }
        ways
    }
}

const ROOTS: [&str; 4] = ["CIMLayerDocument", "CIMMapDocument", "CIMLayoutDocument", "CIMGISProject"];
const URI: &str = "CIMPATH=x.json";

/// Whether an object of the type `t` stands at `property`, of those a document's lists of
/// definitions could hold by their type alone.
fn belongs(property: &str, t: &str) -> bool {
    match property {
        "mapDefinitions" => t == "CIMMap",
        "layerDefinitions" => t.ends_with("Layer") && t != "CIMElevationSurfaceLayer",
        "elevationSurfaceLayerDefinitions" => t == "CIMElevationSurfaceLayer",
        // Settled with the layer: any symbol can stand there too.
        "selectionSymbol" | "featureElevationExpressionInfo" | "defaultCamera" => false,
        // Read at the frame of a layout, where the camera is the map's.
        "views" => t != "CIMMapView",
        "tableDefinitions" => t.ends_with("Table"),
        "linkChartDefinitions" => t.contains("LinkChart"),
        "timelineDefinitions" => t.contains("Timeline"),
        "videoDefinitions" => t.contains("Video"),
        _ => true,
    }
}

/// What the holder of a type needs for its reader to come to it.
fn usual(of: &str) -> Value {
    let ring = json!({"rings": [[[1, 1], [1, 5], [6, 5], [6, 1], [1, 1]]]});
    match of {
        "CIMLayerDocument" => json!({"layers": [URI]}),
        "CIMMapDocument" => json!({"mapDefinition": {"type": "CIMMap", "layers": [URI], "standaloneTables": [URI]}}),
        "CIMMap" => json!({"name": "m", "uRI": "CIMPATH=m.json"}),
        "CIMFeatureLayer" => json!({"name": "a", "visibility": true, "uRI": URI,
            "featureTable": {"type": "CIMFeatureTable", "dataConnection": {"type": "CIMStandardDataConnection",
                "workspaceFactory": "FileGDB", "workspaceConnectionString": "DATABASE=b.gdb", "dataset": "a"}},
            "renderer": {"type": "CIMSimpleRenderer", "symbol": {"type": "CIMSymbolReference", "symbol": {"type": "CIMPointSymbol"}}}}),
        "CIMRowTemplate" | "CIMFeatureTemplate" => json!({"name": "a", "defaultValues": {"propertySetItems": ["a", "b"]}}),
        "CIMPopupInfo" => json!({"mediaInfos": [{"type": "CIMTableMediaInfo", "fields": ["a"]}]}),
        "CIMFloorAwareMapProperties" => json!({"siteLayerProperties": {"type": "CIMSiteLayerProperties", "layerURI": URI}}),
        "CIMPopupFieldDescription" => json!({"fieldName": "a", "alias": "b"}),
        "CIMDatumTransform" => json!({"geoTransformation": {"geoTransforms": [{"wkid": 1, "name": "A_To_B"}]}}),
        _ => json!({"frame": ring, "enable": true, "visible": true, "name": "a", "uRI": URI}),
    }
}

fn object(of: &str, with: Value) -> Value {
    let mut out = Map::from_iter([("type".to_string(), json!(of))]);
    out.extend(with.as_object().unwrap().clone());
    Value::Object(out)
}

#[expect(clippy::field_reassign_with_default, reason = "its other fields are its module's own")]
/// What came of importing `doc`: each note, as code and text, what was made, and whether the objects
/// of the type `of` in it were read, passed over, or neither.
fn import(root: &str, doc: &Value, of: &str) -> (Vec<(String, String)>, String, bool, bool) {
    let opened = if root == "CIMGISProject" {
        let mut d = open::Document::default();
        d.root = doc.clone();
        d
    } else {
        open::open(doc.to_string().as_bytes()).unwrap()
    };
    let (mut report, mut images) = (Report::default(), |_: &str, _: Option<&crate::qgis::SvgColours>| Err(("unused", false)));
    let mut ctx = Ctx::new("/x", &mut images, &mut report);
    let made = format!("{:?}", structure::read(&opened, &mut ctx));
    let (mut seen, mut passed) = (false, false);
    let mut todo: Vec<(&Value, bool)> = opened.parts.iter().map(|p| (&p.value, false)).chain([(&opened.root, false)]).collect();
    while let Some((v, within)) = todo.pop() {
        let within = within || ctx.was_passed(v);
        if kind(v) == of {
            (seen, passed) = (seen || ctx.was_seen(v), passed || within);
        }
        match v {
            Value::Array(a) => todo.extend(a.iter().map(|v| (v, within))),
            Value::Object(o) => todo.extend(o.values().map(|v| (v, within))),
            _ => {}
        }
    }
    let notes = report.notes.iter().map(|n| (n.loss.map(|c| c.spec().id.to_string()).unwrap_or_default(), n.text.clone())).collect();
    (notes, made, seen, passed)
}

/// Types that say nothing of a flat map where the specification has them, and why. What isn't here
/// must be read or reported.
const QUIET: &[(&str, &str)] = &[
    (
        "a scene's light, ground and heights, which are noted with the scene",
        "3DLayerProperties LayerElevationSurface IlluminationProperties EditingElevation MapElevationSurface ElevationSurfaceLayer ElevationSource",
    ),
    (
        "how the author edits: snapping, templates' tools, the list of scales",
        "SnappingProperties Scale ScaleFormat LayerScaleVisibilityOptions EditingTemplateToolOptions",
    ),
    (
        "which windows were open, and what they showed of the data",
        "GenericView LayoutView MapTableView ExternalTableView DataEngineeringView \
        DataEngineeringStatisticColumn DataEngineeringFieldStatistics DataEngineeringPreviewChart DataEngineeringStatisticValue",
    ),
    ("the times a view shows, of a map with no layer whose times are used", "MapTimeDisplay"),
    ("a list in a part of a pop-up that is noted itself", "PopupUtilityNetworkAssociation"),
    ("the table behind a raster's classes, which are read", "RasterTable"),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Came {
    Read,
    Reported,
    /// Reported with what holds it.
    Within,
    Quiet,
    Silent,
}

#[test]
#[ignore = "needs Esri's CIM specification"]
fn every_type_is_read_or_reported_with_a_code() {
    let Ok(docs) = std::env::var("RUSTGIS_CIM_SPEC") else { return };
    let spec = Spec::read(&docs);
    let ways = spec.ways();
    let mut came: BTreeMap<&str, Came> = BTreeMap::new();
    let mut paths: BTreeMap<&str, Vec<(&str, &str, bool)>> = BTreeMap::new();
    let (mut nowhere, mut why) = (Vec::new(), BTreeMap::new());
    for t in TYPES {
        if ROOTS.contains(&t.name) {
            came.insert(t.name, Came::Read);
            continue;
        }
        let mut way = vec![];
        let mut at = t.name;
        while let Some((of, property)) = ways.get(at) {
            way.push((of.as_str(), property.as_str(), spec.0[of][property].many));
            at = of;
        }
        let mut full = usual(t.name).as_object().unwrap().clone();
        for (k, v) in spec.filled(t.name) {
            full.entry(k).or_insert(v);
        }
        let own = object(t.name, Value::Object(full));
        let root = way.last().map_or("CIMGISProject", |w| w.0);
        // One the specification has in no document is a part of a project by itself.
        let put = |v: Option<Value>| {
            let mut v = v;
            for (of, property, many) in &way {
                let mut holder = object(of, usual(of));
                match v {
                    Some(v) => holder[*property] = if *many { json!([v]) } else { v },
                    None if *many => holder[*property] = json!([]),
                    None => {}
                }
                v = Some(holder);
            }
            v.unwrap_or_else(|| json!({"type": "CIMGISProject"}))
        };
        let (doc, before) = if way.is_empty() {
            nowhere.push(t.name);
            (json!({"type": "CIMGISProject", "x": own}), put(None))
        } else {
            (put(Some(own)), put(None))
        };
        let (notes, made, seen, passed) = import(root, &doc, t.name);
        let (before, made_before, ..) = import(root, &before, t.name);
        assert!(notes.iter().all(|(code, _)| !code.is_empty()), "{}: a note without a code: {notes:?}", t.name);
        let more = notes.iter().any(|n| !before.contains(n));
        let quiet = QUIET.iter().any(|(_, names)| names.split_whitespace().any(|n| format!("CIM{n}") == t.name || n == t.name));
        let it = match () {
            () if more && !(seen && t.read) => Came::Reported,
            () if seen || made != made_before => Came::Read,
            () if quiet => Came::Quiet,
            () => Came::Silent,
        };
        came.insert(t.name, it);
        why.insert(t.name, passed);
        paths.insert(t.name, way);
    }
    // What an object that isn't read holds goes with it.
    let within: Vec<&str> = came
        .iter()
        .filter(|(_, c)| **c == Came::Silent)
        .map(|(t, _)| *t)
        .filter(|t| paths[t].iter().any(|(of, ..)| came.get(of) == Some(&Came::Reported)))
        .collect();
    within.into_iter().for_each(|t| {
        came.insert(t, Came::Within);
    });
    let count = |c: Came| came.values().filter(|x| **x == c).count();
    let silent: Vec<String> = came
        .iter()
        .filter(|(_, c)| **c == Came::Silent)
        .map(|(t, _)| {
            let path: Vec<String> = paths[t].iter().rev().map(|(of, p, _)| format!("{of}.{p}")).collect();
            format!("{t} (read {}, passed {}) at {}", fate(t).is_some_and(|f| f.read), why[t], path.join(" > "))
        })
        .collect();
    println!(
        "{} types: {} read, {} reported, {} reported with what holds them, {} quiet, {} silent; {} of them in no document of the specification",
        came.len(),
        count(Came::Read),
        count(Came::Reported),
        count(Came::Within),
        count(Came::Quiet),
        silent.len(),
        nowhere.len()
    );
    assert!(silent.is_empty(), "neither read nor reported:\n{}", silent.join("\n"));
}

/// Every plain property of a type the readers read is named by one of them, is an enumeration's (see
/// [`enums`]), or has a row in [`unlooked`].
#[test]
#[ignore = "needs Esri's CIM specification"]
fn every_property_of_a_read_type_is_looked_at_or_has_a_row() {
    let Ok(docs) = std::env::var("RUSTGIS_CIM_SPEC") else { return };
    let spec = Spec::read(&docs);
    let (mut named, mut lost, mut quiet, mut missing) = (0, 0, 0, BTreeMap::new());
    for t in TYPES.iter().filter(|t| t.read) {
        for (p, held) in &spec.0[t.name] {
            // An object of the specification is met by the walk itself.
            if !held.types.is_empty() || p == "type" {
                continue;
            }
            let own = format!("\"{p}\"").to_lowercase();
            if unlooked::lost(t.name, p).is_some() {
                lost += 1;
            } else if unlooked::quiet(t.name, p).is_some() {
                quiet += 1;
            } else if enums::property(t.name, p).is_some() || READERS.iter().any(|r| r.to_lowercase().contains(&own)) {
                named += 1;
            } else {
                missing.entry(p.clone()).or_insert_with(Vec::new).push(t.name);
            }
        }
    }
    println!("{named} looked at, {lost} noted, {quiet} that change nothing");
    assert!(missing.is_empty(), "properties no reader names and unlooked.rs doesn't list: {missing:#?}");
}
