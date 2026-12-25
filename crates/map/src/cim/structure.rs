//! A map's structure: its layers and groups in drawing order, coordinate system, view,
//! bookmarks and standalone tables, as a [`super::Project`].

use std::collections::{HashMap, HashSet};

use serde_json::Value;

use super::open::{self, Document};
use super::{
    ARCGIS_SCALE, Ctx, Project, ProjectGroup, ProjectLayer, Source, Style, coverage, kind, labels, layout, popup, raster, renderer, source,
    strs, symbol,
};
use crate::design::FeatureTemplate;
use crate::effects::{Blend, DisplayFilter};
use crate::qgis::{MAX_LAYERS, ProjectBookmark, StandIn};
use rustgis_data::GeometryType;
use rustgis_data::loss::LossCode;
use rustgis_data::raster::{Crs, wkt};

/// The most feature templates of a layer read.
const MAX_TEMPLATES: usize = 500;
/// The most maps of one project read, each a map of its own.
pub const MAX_MAPS: usize = 50;
/// The most bookmarks of a map read.
const MAX_BOOKMARKS: usize = 1000;
/// The deepest groups nest: those deeper give their layers to the last kept.
const MAX_DEPTH: usize = 7;
/// The most objects looked at for a layer's kind of geometry.
const MAX_LOOKS: usize = 20_000;
/// The most fields of a layer whose shown names are read, and the longest.
const MAX_FIELDS: usize = 5000;
const MAX_ALIAS: usize = 1000;
/// The most filters between scales of a layer read.
const MAX_FILTERS: usize = 100;

pub(super) fn num(v: &Value, key: &str) -> Option<f64> {
    v.get(key).and_then(Value::as_f64).filter(|n| n.is_finite())
}

/// Whether a setting is on; what the file leaves out is off.
pub(super) fn on(v: &Value, key: &str) -> bool {
    v.get(key).and_then(Value::as_bool).unwrap_or(false)
}

pub(super) fn list<'v>(v: &'v Value, key: &str) -> &'v [Value] {
    v.get(key).and_then(Value::as_array).map_or(&[], Vec::as_slice)
}

/// A coordinate system as an import carries one.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Reference {
    pub crs: Option<String>,
    /// The code the file gives it, for notes.
    pub code: Option<String>,
    pub error: Option<String>,
    pub notes: Vec<rustgis_data::loss::Note>,
}

/// A `SpatialReference` (`{"wkid": …, "latestWkid": …}` or `{"wkt": …}`).
pub(super) fn reference(v: &Value) -> Reference {
    let id = |k: &str| v.get(k).and_then(Value::as_i64).filter(|n| *n > 0);
    let (latest, wkid) = (id("latestWkid"), id("wkid"));
    let code = wkid.or(latest).map(|n| n.to_string());
    let mut errors = Vec::new();
    // Esri's own code for Web Mercator, in files that give no newer one.
    let known = |n: i64| if matches!(n, 102_100 | 102_113) { 3857 } else { n };
    for (authority, n) in [("EPSG", latest), ("EPSG", wkid), ("ESRI", wkid), ("ESRI", latest)] {
        let Some(n) = n.map(known) else { continue };
        let text = format!("{authority}:{n}");
        if Crs::parse(&text).and_then(|c| c.transformer().map(|_| ())).is_ok() {
            return Reference { crs: Some(text), code, ..Reference::default() };
        }
        if authority == "EPSG" && errors.is_empty() {
            errors.push(format!("no system {n} RustGIS knows"));
        }
    }
    if let Some(text) = strs(v, "wkt") {
        match wkt::read_wkt_noted(text) {
            Ok((crs, notes)) => match crs.transformer() {
                Ok(_) => return Reference { crs: Some(crs.definition_text()), code, error: None, notes },
                Err(e) => errors.push(format!("WKT: {e}")),
            },
            Err(e) => errors.push(format!("WKT: {e}")),
        }
    }
    Reference { crs: None, code, error: (!errors.is_empty()).then(|| errors.join("; ")), notes: Vec::new() }
}

/// Reads a document's maps, each a project (a layer file is one, of its layers), in the file's
/// order. The layouts go with the first; what no reader used is noted.
pub(super) fn read(doc: &Document, ctx: &mut Ctx) -> Vec<Project> {
    let mut projects = Vec::new();
    ctx.timed = timed(doc);
    for said in &doc.said {
        said.say(ctx);
    }
    let headings = catalog(doc, ctx);
    for &at in doc.maps.iter().take(MAX_MAPS) {
        let Some(part) = doc.parts.get(at) else { continue };
        let turn = headings.get(&at).copied().or_else(|| num(&part.value, "defaultRotation"));
        ctx.turned = turn.is_some_and(|t| t % 360.0 != 0.0);
        let mut project = map(doc, &part.value, ctx);
        project.uri.clone_from(&part.uri);
        // Turned as its open view was.
        if let Some(turn) = headings.get(&at) {
            project.rotation = *turn;
        }
        projects.push(project);
    }
    for &at in doc.maps.iter().skip(MAX_MAPS) {
        if let Some(part) = doc.parts.get(at) {
            ctx.pass(&part.value);
        }
        ctx.layer.clear();
        ctx.dropped(LossCode::DroppedArcgisSetting, format!("its maps past the first {MAX_MAPS}"));
    }
    if doc.maps.is_empty() && !(doc.layers.is_empty() && doc.tables.is_empty()) {
        // A layer file, named for its one layer.
        let title = match doc.layers.as_slice() {
            [one] => doc.part(one).and_then(|l| strs(l, "name")).unwrap_or_default().to_string(),
            _ => String::new(),
        };
        let mut project = Project { title, ..Project::default() };
        layers(doc, &doc.layers, &doc.tables, 0.0, &mut project, ctx);
        projects.push(project);
    }
    // The name of the group each layer is in, by the layer's address.
    let mut groups: HashMap<String, &str> = HashMap::new();
    if !doc.layouts.is_empty() {
        for group in doc.parts.iter().map(|p| &p.value).filter(|v| is_group(v)) {
            for held in list(group, "layers").iter().filter_map(Value::as_str) {
                groups.entry(open::address(held)).or_insert(strs(group, "name").unwrap_or_default());
            }
        }
    }
    for &at in &doc.layouts {
        let Some(part) = doc.parts.get(at) else { continue };
        ctx.layer = strs(&part.value, "name").unwrap_or_default().to_string();
        if let Some(mut l) = layout::read(&part.value, ctx) {
            for p in &mut l.pictures {
                if let Some(b64) = doc.picture(&p.source) {
                    p.source = format!("base64:{b64}");
                }
            }
            if projects.is_empty() {
                projects.push(Project::default());
            }
            if let Some(p) = projects.first_mut() {
                // A layer in one symbol is listed by that symbol's own label.
                for legend in &mut l.legends {
                    let mut named = "";
                    for listed in legend.layers.iter_mut().filter(|l| l.grouped) {
                        let group = groups.get(&open::address(&listed.uri)).copied().unwrap_or_default();
                        // Once, over the first of those in a row.
                        listed.group = (!group.is_empty() && group != named).then(|| group.chars().take(500).collect());
                        named = group;
                    }
                }
                for listed in l.legends.iter_mut().flat_map(|l| &mut l.layers) {
                    let renderer = doc.part(&listed.uri).and_then(|layer| layer.get("renderer"));
                    let label = renderer.filter(|r| kind(r) == "CIMSimpleRenderer").and_then(|r| r.get("label")).and_then(Value::as_str);
                    if listed.headed {
                        listed.heading = over_classes(doc.part(&listed.uri), ctx);
                    }
                    // A blank one leaves its patch alone; with none, its name is there.
                    listed.label = label.filter(|l| !l.is_empty()).map(|l| l.trim().chars().take(500).collect());
                }
                p.layouts.push(l);
            }
        }
    }
    for part in &doc.parts {
        settle(&part.value, ctx);
    }
    ctx.layer.clear();
    ctx.seen(&doc.root);
    coverage::report_unread(&doc.root, ctx);
    for (name, why) in &doc.unread {
        ctx.dropped(LossCode::DroppedArcgisType, format!("the file's part {name} ({why})"));
    }
    projects
}

/// Whether a layer of the file goes by time.
fn timed(doc: &Document) -> bool {
    let uses = |v: &Value| v.get("timeDefinition").is_some_and(|t| on(t, "useTime"));
    doc.parts.iter().any(|p| uses(&p.value) || p.value.get("featureTable").is_some_and(uses))
}

/// Reads a project's list of items and open views: answers how far its open flat views turn their
/// maps, by the map's place in the document's parts.
fn catalog(doc: &Document, ctx: &mut Ctx) -> HashMap<usize, f64> {
    ctx.layer.clear();
    for item in list(&doc.root, "projectItems") {
        ctx.pass(item);
        let what = match strs(item, "itemType").unwrap_or_default() {
            // The maps and layouts are read; symbols come with the layers that use them; a
            // project's own history and its lists of what can be opened hold nothing of a map.
            "Map" | "Layout" | "Style" | "GPHistory" | "RFxHistory" | "DisplayUnitEnvironment" => continue,
            "GDB" => "geodatabases it lists: a layer's own is opened",
            "FolderConnection" => "folder connections",
            "GP" => "toolboxes",
            "LocatorsConnection" => "locators",
            "RasterFunctionTemplates" => "raster function templates",
            "Notebook" => "notebooks",
            "Task" => "tasks",
            "Report" => "reports",
            "ServerConnection" => "server connections",
            other => {
                let other: String = other.chars().take(40).collect();
                ctx.dropped(LossCode::DroppedArcgisSetting, format!("the project's items of the kind {other}"));
                continue;
            }
        };
        ctx.dropped(LossCode::DroppedArcgisSetting, format!("the project's {what}"));
    }
    let mut headings = HashMap::new();
    for view in list(&doc.root, "views") {
        // Which windows were open, and where: each program's own. What a view of a map shows its own
        // way (effects, times, ranges, floors) is for the closing walk.
        if kind(view) == "CIMMapView" {
            ctx.seen(view);
            pass(view, "camera", ctx);
        } else {
            ctx.pass(view);
        }
        let Some(camera) = view.get("camera").filter(|c| kind(view) == "CIMMapView" && num(c, "pitch") == Some(-90.0)) else { continue };
        if let Some(at) = strs(view, "viewableObjectPath").and_then(|uri| doc.place(uri)) {
            headings.entry(at).or_insert(num(camera, "heading").unwrap_or(0.0) % 360.0);
        }
    }
    headings
}

/// Notes what of a part wasn't read, about the layer, map or layout it is.
fn settle(v: &Value, ctx: &mut Ctx) {
    ctx.layer = strs(v, "name").unwrap_or_default().to_string();
    if kind(v) == "CIMBinaryReference" && !ctx.was_seen(v) && strs(v, "uRI").is_some_and(|u| u.to_ascii_lowercase().contains("metadata")) {
        ctx.pass(v);
        ctx.dropped(LossCode::DroppedArcgisSetting, "layers' metadata");
    }
    coverage::report_unread(v, ctx);
}

/// One `CIMMap`.
fn map(doc: &Document, v: &Value, ctx: &mut Ctx) -> Project {
    let title = strs(v, "name").unwrap_or_default().to_string();
    ctx.layer.clear();
    ctx.seen(v);
    let system = v.get("spatialReference").map(reference).unwrap_or_default();
    let mut project = Project {
        title,
        crs: system.crs,
        crs_authid: system.code,
        crs_error: system.error,
        crs_notes: system.notes,
        rotation: num(v, "defaultRotation").unwrap_or(0.0) % 360.0,
        ..Project::default()
    };
    let scene = strs(v, "defaultViewingMode").is_some_and(|m| m != "Map") || strs(v, "mapType").is_some_and(|m| m == "Scene");
    if scene {
        ctx.approximated(LossCode::DroppedArcgis3d, "the scene, drawn as a flat map, without its ground, heights, light and view");
    }
    ctx.scene = scene;
    // Lighting, a camera over the ground and a globe's look: a flat map uses none of them, and of a
    // scene they went with the note above.
    for key in ["illumination", "defaultCamera", "surfaceColor", "editingElevation"] {
        pass(v, key, ctx);
    }
    datum_transforms(v, ctx);
    // How editing in Pro snaps and how its list of scales reads: no part of the map.
    for key in ["snappingProperties", "scaleFormat", "scales"] {
        pass(v, key, ctx);
    }
    // Maplex or standard: read with each label class.
    if let Some(p) = v.get("generalPlacementProperties") {
        placement(p, ctx);
        ctx.pass(p);
    }
    ctx.maplex = v.get("generalPlacementProperties").is_none_or(|p| kind(p) != "CIMStandardGeneralPlacementProperties");
    if let Some(c) = v.get("backgroundColor") {
        project.background = symbol::colour(c, ctx).filter(|c| c.a() > 0);
    }
    project.extent = v.get("defaultExtent").and_then(|e| envelope(e, project.crs.as_deref()));
    bookmarks(v, &mut project, ctx);
    if strs(v, "clippingMode").is_some_and(|m| m != "None") {
        ctx.dropped(LossCode::DroppedArcgisSetting, "its clipping: the map draws whole");
    }
    let uris = |key: &str| list(v, key).iter().filter_map(Value::as_str).map(str::to_string).collect::<Vec<_>>();
    layers(doc, &uris("layers"), &uris("standaloneTables"), num(v, "referenceScale").unwrap_or(0.0), &mut project, ctx);
    project
}

/// Notes the transformations between datums a map chose, once: RustGIS takes its own, which can put
/// data a metre or so elsewhere. One that changes nothing isn't a choice.
fn datum_transforms(v: &Value, ctx: &mut Ctx) {
    let all = list(v, "datumTransforms");
    all.iter().for_each(|t| ctx.pass(t));
    let names = || {
        let steps = all.iter().filter_map(|t| t.get("geoTransformation")).flat_map(|g| list(g, "geoTransforms"));
        // NAD 1983 and ETRS 1989 to WGS 1984, their shifts all zero.
        steps.filter(|s| !matches!(num(s, "wkid"), Some(1188.0 | 1149.0))).filter_map(|s| strs(s, "name"))
    };
    if let Some(first) = names().next() {
        let first: String = first.chars().take(80).collect();
        ctx.approximated(
            LossCode::DroppedArcgisSetting,
            format!(
                "the datum transformations its map chose ({first}{}): RustGIS's own are used",
                if names().any(|n| n != first) { " and others" } else { "" }
            ),
        );
    }
}

/// The feature templates of a layer or table that give values: the tools and their options are each
/// program's own, and one without values is any new feature.
fn templates(v: &Value, key: &str, ctx: &mut Ctx) -> Vec<FeatureTemplate> {
    let mut out: Vec<FeatureTemplate> = Vec::new();
    for t in list(v, key).iter().filter(|t| matches!(kind(t), "CIMRowTemplate" | "CIMFeatureTemplate" | "CIMBasicFeatureTemplate")) {
        ctx.pass(t);
        if !list(t, "relationships").is_empty() {
            ctx.dropped(LossCode::DroppedArcgisEditing, "related rows its feature templates make");
        }
        let items = t.get("defaultValues").map_or(&[][..], |d| list(d, "propertySetItems"));
        let defaults: Vec<_> = items
            .as_chunks::<2>()
            .0
            .iter()
            .filter_map(|[k, v]| Some((k.as_str()?.to_string(), v)))
            .filter(|(_, v)| !v.is_null())
            .map(|(k, v)| (k, rustgis_data::Value::from_json(v)))
            .collect();
        if defaults.is_empty() {
            continue;
        }
        if out.len() >= MAX_TEMPLATES {
            ctx.dropped(LossCode::DroppedArcgisEditing, format!("its feature templates past the first {MAX_TEMPLATES}"));
            continue;
        }
        let name: String = strs(t, "name").unwrap_or_default().trim().chars().take(200).collect();
        let name = if name.is_empty() { "Template".to_string() } else { name };
        // Two of one name would be one to choose.
        let mut own = name.clone();
        let mut n = 2;
        while out.iter().any(|o| o.name.eq_ignore_ascii_case(&own)) {
            own = format!("{name} ({n})");
            n += 1;
        }
        let description = strs(t, "description").unwrap_or_default().chars().take(500).collect();
        out.push(FeatureTemplate { name: own, description, defaults });
    }
    out
}

/// Whether an object says nothing beyond its type.
pub(super) fn plain(v: &Value) -> bool {
    match v {
        Value::Object(o) => o.iter().all(|(k, v)| k == "type" || v.is_null()),
        Value::Null => true,
        _ => false,
    }
}

/// Settles what `v` holds at `key` as having no part in what RustGIS shows.
fn pass(v: &Value, key: &str, ctx: &mut Ctx) {
    if let Some(v) = v.get(key) {
        ctx.pass(v);
    }
}

/// An `Envelope`'s [xmin, ymin, xmax, ymax] in `crs`: `None` when it is empty or doesn't come
/// into it.
fn envelope(v: &Value, crs: Option<&str>) -> Option<[f64; 4]> {
    let e = [num(v, "xmin")?, num(v, "ymin")?, num(v, "xmax")?, num(v, "ymax")?];
    let [x0, y0, x1, y1] = e;
    if x0 >= x1 || y0 >= y1 {
        return None;
    }
    let own = v.get("spatialReference").map(reference).and_then(|r| r.crs);
    let (Some(own), Some(crs)) = (own, crs) else { return Some(e) };
    if own == crs {
        return Some(e);
    }
    let (from, to) = (Crs::parse(&own).ok()?.transformer().ok()?, Crs::parse(crs).ok()?.transformer().ok()?);
    let mut out = [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];
    for (x, y) in [(x0, y0), (x1, y0), (x0, y1), (x1, y1)] {
        let [ox0, oy0, ox1, oy1] = out;
        let c = to.from_lonlat(from.to_lonlat_unnoted(rustgis_geom::Coord::new(x, y))?)?;
        out = [ox0.min(c.x), oy0.min(c.y), ox1.max(c.x), oy1.max(c.y)];
    }
    out.iter().all(|n| n.is_finite()).then_some(out)
}

fn bookmarks(v: &Value, project: &mut Project, ctx: &mut Ctx) {
    let all = list(v, "bookmarks");
    for b in all.iter().take(MAX_BOOKMARKS) {
        ctx.seen(b);
        let name = strs(b, "name").unwrap_or("Bookmark").to_string();
        pass(b, "camera", ctx);
        match b.get("location").and_then(|e| envelope(e, project.crs.as_deref())) {
            Some(extent) => {
                let rotation = b.get("camera").and_then(|c| num(c, "heading")).unwrap_or(0.0);
                project.bookmarks.push(ProjectBookmark { name, extent, crs: None, rotation });
            }
            None => ctx.dropped(LossCode::DroppedArcgisSetting, "bookmarks with no place on the flat map"),
        }
    }
    for b in all.iter().skip(MAX_BOOKMARKS) {
        ctx.pass(b);
        ctx.dropped(LossCode::DroppedArcgisSetting, format!("its bookmarks past the first {MAX_BOOKMARKS}"));
    }
}

/// What holds a layer in the tree, handed down to it.
#[derive(Clone, Copy)]
struct Place {
    group: Option<usize>,
    /// Every group holding it is on.
    shown: bool,
    /// The groups between it and `group` that weren't kept are on.
    checked: bool,
    depth: usize,
}

/// Reads the layers at `top` (top first) and all they hold, then the standalone tables, into
/// `project`.
fn layers(doc: &Document, top: &[String], tables: &[String], reference_scale: f64, project: &mut Project, ctx: &mut Ctx) {
    if ctx.ranks.is_empty() {
        let classes = doc.parts.iter().flat_map(|p| list(&p.value, "labelClasses"));
        ctx.ranks = classes.filter_map(|c| c.get("priority").and_then(Value::as_f64)).filter(|p| *p >= 0.0).map(|p| p as i64).collect();
        ctx.ranks.sort_unstable();
        ctx.ranks.dedup();
    }
    // Popped from its end: the first of them is read first, a group's before what follows it.
    let mut todo: Vec<(String, Place)> =
        top.iter().rev().map(|u| (u.clone(), Place { group: None, shown: true, checked: true, depth: 0 })).collect();
    // A layer is in one place: one named again (a loop, too) is read once.
    let mut met: HashSet<usize> = HashSet::new();
    while let Some((uri, place)) = todo.pop() {
        ctx.layer.clear();
        let Some(v) = doc.part(&uri) else {
            let name = uri.rsplit('/').next().unwrap_or_default().trim_end_matches(".json").trim_end_matches(".xml");
            ctx.dropped(LossCode::DroppedArcgisLayer, format!("a layer the file names but doesn't hold ({name})"));
            continue;
        };
        if !met.insert(std::ptr::from_ref(v).addr()) {
            continue;
        }
        if project.layers.len() >= MAX_LAYERS || project.groups.len() >= crate::MAX_GROUPS {
            ctx.pass(v);
            ctx.dropped(LossCode::DroppedArcgisLayer, format!("its layers past the first {MAX_LAYERS}"));
            continue;
        }
        ctx.layer = strs(v, "name").unwrap_or_default().to_string();
        ctx.seen(v);
        common(v, ctx);
        let visible = on(v, "visibility");
        let held = list(v, "layers").iter().filter_map(Value::as_str);
        if is_group(v) {
            let inner = if place.depth >= MAX_DEPTH {
                ctx.approximated(
                    LossCode::DroppedArcgisSetting,
                    "its place in groups nested too deep: its layers are in the group holding it",
                );
                Place { shown: place.shown && visible, checked: place.checked && visible, ..place }
            } else {
                project.groups.push(group(v, place, ctx));
                Place { group: Some(project.groups.len() - 1), shown: place.shown && visible, checked: true, depth: place.depth + 1 }
            };
            let held: Vec<_> = held.map(|u| (u.to_string(), inner)).collect();
            todo.extend(held.into_iter().rev());
            continue;
        }
        let mut read = layer(v, &uri, place, reference_scale, ctx);
        if let (Some(l), Some(beside)) = (read.as_mut(), doc.beside.get(&uri)) {
            if let Some(source) = &beside.source {
                l.source = source.clone();
            }
            l.style.cluster.clone_from(&beside.cluster);
            if beside.served {
                l.style.class_order = l.style.renderer.as_ref().map(served_order);
            }
            if let Some(s) = beside.reference_scale {
                l.style.reference_scale = Some(s * ARCGIS_SCALE);
            }
        }
        if let Some(l) = read.as_mut().filter(|l| l.vector) {
            let own = doc.beside.get(&uri).and_then(|b| b.codes.clone());
            let codes = own.or_else(|| ctx.look.as_mut().and_then(|look| look.codes(&l.source)));
            let classes: Vec<&Value> = list(v, "labelClasses").iter().filter(|c| kind(c) == "CIMLabelClass").collect();
            if super::codes::give(&mut l.style, codes.as_ref(), &classes) {
                ctx.dropped(
                    LossCode::DroppedArcgisExpression,
                    "expressions that read its fields' coded values, which its data doesn't give here (or gives too many of to keep)",
                );
            }
        }
        project.layers.extend(read);
    }
    for uri in tables.iter().take(MAX_LAYERS) {
        ctx.layer.clear();
        let Some(v) = doc.part(uri) else {
            ctx.dropped(LossCode::DroppedArcgisLayer, "a table the file names but doesn't hold");
            continue;
        };
        ctx.layer = strs(v, "name").unwrap_or_default().to_string();
        ctx.seen(v);
        pass(v, "sourceModifiedTime", ctx);
        let (at, query) = data(v, ctx);
        project.layers.push(ProjectLayer {
            checked: true,
            visible: true,
            definition_query: query,
            aliases: fields(v, ctx),
            popup: popup::read(v, v, ctx),
            templates: templates(v, "rowTemplates", ctx),
            ..bare(v, uri, "table", at, None)
        });
    }
}

/// A layer that only holds others: a group, or one whose parts are layers of their own.
fn is_group(v: &Value) -> bool {
    kind(v) == "CIMGroupLayer" || (!list(v, "layers").is_empty() && v.get("featureTable").is_none() && v.get("dataConnection").is_none())
}

/// Settles what every kind of layer has that changes nothing of what is drawn here.
fn common(v: &Value, ctx: &mut Ctx) {
    for key in ["sourceModifiedTime", "layerScaleVisibilityOptions"] {
        pass(v, key, ctx);
    }
    // Where a scene stands it and how it is lit there.
    for key in ["layerElevation", "layer3DProperties", "featureElevationExpressionInfo"] {
        pass(v, key, ctx);
    }
}

/// The scales a layer draws between, as RustGIS counts them; 0 is no limit.
fn scales(v: &Value) -> (Option<f64>, Option<f64>) {
    let at = |key: &str| num(v, key).filter(|s| *s > 0.0).map(|s| s * ARCGIS_SCALE);
    (at("minScale"), at("maxScale"))
}

fn transparency(v: &Value) -> Option<f32> {
    num(v, "transparency").filter(|t| *t > 0.0).map(|t| t.min(100.0) as f32)
}

/// A layer's blending with what is beneath it, the nearest RustGIS has noted.
fn blend(v: &Value, ctx: &mut Ctx) -> Option<Blend> {
    let name = strs(v, "blendingMode")?;
    Some(match name {
        "Alpha" => Blend::Normal,
        "Multiply" => Blend::Multiply,
        "Screen" => Blend::Screen,
        "Overlay" => Blend::Overlay,
        "Darken" => Blend::Darken,
        "Lighten" => Blend::Lighten,
        "Difference" => Blend::Difference,
        other => {
            let near = match other {
                "ColorBurn" | "LinearBurn" => Blend::Multiply,
                "ColorDodge" | "Plus" | "Add" | "LinearDodge" => Blend::Screen,
                "SoftLight" | "HardLight" | "VividLight" => Blend::Overlay,
                "Exclusion" => Blend::Difference,
                _ => Blend::Normal,
            };
            let other: String = other.chars().take(40).collect();
            ctx.approximated(LossCode::ApproximatedArcgisRenderer, format!("its {other} blending, drawn as {}", near.label()));
            near
        }
    })
}

fn group(v: &Value, place: Place, ctx: &mut Ctx) -> ProjectGroup {
    let (min_scale, max_scale) = scales(v);
    if blend(v, ctx).is_some_and(|b| b != Blend::Normal) {
        ctx.dropped(LossCode::ApproximatedArcgisRenderer, "a group's blending: its layers blend each on its own");
    }
    ProjectGroup {
        name: strs(v, "name").unwrap_or("Group").to_string(),
        checked: on(v, "visibility") && place.checked,
        expanded: on(v, "expanded"),
        parent: place.group,
        transparency: transparency(v),
        min_scale,
        max_scale,
    }
}

/// A layer or table with nothing set but where its data is.
fn bare(v: &Value, uri: &str, what: &str, source: Source, stand_in: Option<StandIn>) -> ProjectLayer {
    ProjectLayer {
        id: uri.to_string(),
        name: strs(v, "name").unwrap_or("Layer").to_string(),
        provider: String::new(),
        source,
        crs: None,
        crs_authid: None,
        crs_error: None,
        crs_notes: Vec::new(),
        kind: what.to_string(),
        vector: matches!(what, "vector" | "table"),
        visible: false,
        group: None,
        checked: false,
        definition_query: None,
        style: Style::default(),
        annotations: Vec::new(),
        stand_in,
        aliases: Vec::new(),
        display_filters: Vec::new(),
        popup: None,
        templates: Vec::new(),
    }
}

/// The data of a feature layer or table: its connection, and its rows' filter.
fn data(v: &Value, ctx: &mut Ctx) -> (Source, Option<String>) {
    let table = v.get("featureTable").unwrap_or(v);
    if table.is_object() {
        ctx.seen(table);
    }
    let Some(connection) = table.get("dataConnection").or_else(|| v.get("dataConnection")) else {
        return (Source::Other { provider: String::new() }, None);
    };
    source::note_login(connection, ctx);
    let read = source::read(connection, ctx);
    if let Some(e) = table.get("displayExpressionInfo") {
        ctx.pass(e);
        if strs(e, "expression").is_some_and(|e| !e.trim().is_empty()) {
            ctx.dropped(LossCode::DroppedArcgisSetting, "the expression its features go by in lists and popups: a field names them");
        }
    }
    // The definition queries it can switch between: the one on is the layer's own.
    let own = strs(table, "definitionExpression").map(str::to_string);
    for choice in list(table, "definitionFilterChoices") {
        let same = strs(choice, "definitionExpression") == own.as_deref();
        ctx.seen(choice);
        if !same {
            ctx.dropped(LossCode::DroppedArcgisSetting, "definition queries it can switch to: the one in use is kept");
        }
    }
    if on(table, "useSubtypeValue") {
        let value = num(table, "subtypeValue").unwrap_or(0.0);
        ctx.dropped(LossCode::DroppedArcgisSetting, format!("its subtype ({value}): every subtype of its table is shown"));
    }
    if strs(table, "definitionSetURI").is_some_and(|u| !u.is_empty()) {
        ctx.dropped(LossCode::DroppedArcgisSetting, "its set of chosen rows: every row is shown");
    }
    let clauses: Vec<String> = [own, read.filter].into_iter().flatten().map(|c| source::to_sql(c.trim())).collect();
    let query = match clauses.as_slice() {
        [] => None,
        [one] => Some(one.clone()),
        many => Some(many.iter().map(|c| format!("({c})")).collect::<Vec<_>>().join(" AND ")),
    };
    (read.source, query)
}

/// The names a table's fields are shown by, where they aren't their own. How their numbers are
/// written, and those it hides, are noted.
fn fields(table: &Value, ctx: &mut Ctx) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for (i, f) in list(table, "fieldDescriptions").iter().enumerate() {
        ctx.pass(f);
        if i >= MAX_FIELDS {
            ctx.dropped(LossCode::DroppedArcgisSetting, format!("the names its fields past the first {MAX_FIELDS} are shown by"));
            continue;
        }
        if !on(f, "visible") && !strs(f, "fieldName").is_some_and(popup::is_shape) {
            ctx.dropped(
                LossCode::DroppedArcgisSetting,
                "fields hidden in its attribute table: it shows them, and its pop-up leaves them out",
            );
        }
        if f.get("numberFormat").is_some_and(|n| n.is_object() && !default_format(n)) {
            ctx.dropped(LossCode::DroppedArcgisSetting, "how its attribute table writes numbers");
        }
        if let (Some(name), Some(alias)) = (strs(f, "fieldName"), strs(f, "alias"))
            && !alias.trim().is_empty()
            && alias != name
        {
            out.push((name.to_string(), alias.chars().take(MAX_ALIAS).collect()));
        }
    }
    out
}

/// Whether a number is written as Pro does unasked: whole, or to six decimals.
pub(super) fn default_format(n: &Value) -> bool {
    kind(n) == "CIMNumericFormat"
        && matches!(num(n, "roundingValue"), Some(0.0 | 6.0))
        && !["useSeparator", "showPlusSign", "zeroPad"].iter().any(|k| on(n, k))
}

/// What a map asks of the placement of all its labels that RustGIS has no match for.
fn placement(p: &Value, ctx: &mut Ctx) {
    let code = LossCode::DroppedArcgisLabel;
    if on(p, "drawUnplacedLabels") {
        ctx.dropped(code, "labels without room, drawn in a color of their own");
    }
    if on(p, "rotateLabelWithDisplay") {
        ctx.dropped(code, "labels turned with the map");
    }
    if on(p, "allowBorderOverlap") {
        ctx.dropped(code, "labels cut by the map's edge");
    }
    if list(p, "dictionaries").iter().any(|d| !list(d, "maplexDictionary").is_empty()) {
        ctx.dropped(code, "the map's dictionaries of abbreviations for labels");
    }
    // Every map has a group, whose name is in the author's language.
    if list(p, "keyNumberGroups").len() > 1 {
        ctx.dropped(code, "groups of key numbers for labels");
    }
}

/// A layer's filters between scales.
fn display_filters(v: &Value, ctx: &mut Ctx) -> Vec<DisplayFilter> {
    // Either those that go with the scale, or one chosen by hand, which holds at every scale.
    let choice = (strs(v, "displayFiltersType") == Some("ByChoice")).then(|| strs(v, "displayFilterName").unwrap_or_default());
    let (all, other) =
        if choice.is_some() { ("displayFilterChoices", "displayFilters") } else { ("displayFilters", "displayFilterChoices") };
    let all = list(v, all);
    all.iter().chain(list(v, other)).for_each(|f| ctx.pass(f));
    if choice.is_none() && !list(v, other).is_empty() {
        ctx.dropped(LossCode::DroppedArcgisSetting, "display filters to choose by hand");
    }
    if !on(v, "enableDisplayFilters") {
        return Vec::new();
    }
    if all.len() > MAX_FILTERS {
        ctx.dropped(LossCode::DroppedArcgisSetting, format!("its display filters past the first {MAX_FILTERS}"));
    }
    let mut out = Vec::new();
    for f in all.iter().take(MAX_FILTERS) {
        let name = strs(f, "name").unwrap_or_default();
        let Some(clause) = strs(f, "whereClause").map(str::trim).filter(|c| !c.is_empty()) else { continue };
        if choice.is_some_and(|c| c != name) {
            continue;
        }
        let (min_scale, max_scale) = if choice.is_some() { (None, None) } else { scales(f) };
        out.push(DisplayFilter { name: name.to_string(), min_scale, max_scale, where_: source::to_sql(clause) });
    }
    out
}

/// The geometry a layer draws, by its symbols, else its labels: the file doesn't say.
fn geometry(v: &Value) -> GeometryType {
    let mut todo: Vec<&Value> = v.get("renderer").into_iter().collect();
    let mut looks = 0usize;
    // First in, first looked at: a symbol's own kind before those of the markers in it.
    let mut at = 0usize;
    while let Some(&v) = todo.get(at) {
        at += 1;
        looks += 1;
        if looks > MAX_LOOKS {
            break;
        }
        match kind(v) {
            "CIMPointSymbol" | "CIMHeatMapRenderer" => return GeometryType::Point,
            "CIMLineSymbol" => return GeometryType::Polyline,
            "CIMPolygonSymbol" | "CIMMeshSymbol" => return GeometryType::Polygon,
            _ => {}
        }
        match v {
            Value::Array(a) => todo.extend(a),
            Value::Object(o) => todo.extend(o.values().filter(|v| v.is_object() || v.is_array())),
            _ => {}
        }
    }
    let placed = list(v, "labelClasses")
        .iter()
        .find_map(|c| c.get("standardLabelPlacementProperties").or_else(|| c.get("maplexLabelPlacementProperties")))
        .and_then(|p| strs(p, "featureType"));
    match placed {
        Some("Point") => GeometryType::Point,
        Some("Line") => GeometryType::Polyline,
        Some("Polygon") => GeometryType::Polygon,
        _ => GeometryType::None,
    }
}

/// The order a map service of ArcGIS Pro draws `r`'s classes in (measured from services' own
/// pictures): unique values by their value, the last on top, however its legend lists them; class
/// breaks from the highest down.
fn served_order(r: &crate::Renderer) -> crate::ClassOrder {
    match r {
        crate::Renderer::Unique { classes, .. } if classes.len() > 1 && classes.windows(2).all(|w| matches!(w, [a, b] if a.0 > b.0)) => {
            crate::ClassOrder::FirstOnTop
        }
        crate::Renderer::Unique { .. } => crate::ClassOrder::LastOnTop,
        crate::Renderer::Graduated { .. } => crate::ClassOrder::FirstOnTop,
        _ => crate::ClassOrder::Features,
    }
}

/// A layer drawing something of its own.
fn layer(v: &Value, uri: &str, place: Place, reference_scale: f64, ctx: &mut Ctx) -> Option<ProjectLayer> {
    let visible = on(v, "visibility");
    let (min_scale, max_scale) = scales(v);
    let mut style = Style {
        transparency: transparency(v),
        blend: blend(v, ctx).filter(|b| *b != Blend::Normal),
        min_scale: min_scale.map(Some),
        max_scale: max_scale.map(Some),
        ..Style::default()
    };
    let what = kind(v).to_string();
    let mut read = match what.as_str() {
        "CIMRasterLayer" | "CIMMosaicLayer" | "CIMImageServiceLayer" | "CIMImageMosaicSubLayer" => {
            let source = match v.get("dataConnection").or_else(|| v.get("serviceConnection")) {
                Some(c) => source::read(c, ctx).source,
                None => Source::Other { provider: String::new() },
            };
            if let Some(c) = v.get("colorizer") {
                ctx.raster = Some(source.clone());
                raster::read(c, &mut style, ctx);
                ctx.raster = None;
            }
            // How ArcGIS shows its attribute table; the values are the raster's own.
            pass(v, "attributeTable", ctx);
            bare(v, uri, "raster", source, Some(StandIn { geometry: GeometryType::None }))
        }
        "CIMTiledServiceLayer" | "CIMDynamicServiceLayer" | "CIMMapImageLayer" | "CIMWMSLayer" | "CIMWMTSLayer" | "CIMWCSLayer" => {
            let mut source = match v.get("serviceConnection").or_else(|| v.get("dataConnection")) {
                Some(c) => source::read(c, ctx).source,
                None => Source::Other { provider: String::new() },
            };
            sublayers(v, &mut source, ctx);
            // Written for every service, with nothing that says either is used.
            pass(v, "backgroundColor", ctx);
            pass(v, "transparentColor", ctx);
            bare(v, uri, "raster", source, None)
        }
        "CIMVectorTileLayer" => {
            let source = v.get("dataConnection").map_or(Source::Other { provider: String::new() }, |c| source::read(c, ctx).source);
            bare(v, uri, "vector-tile", source, None)
        }
        // (One without a renderer, in a web map, draws as its service says.)
        _ if v.get("featureTable").is_some() && (v.get("renderer").is_some() || what == "CIMFeatureLayer") => {
            let geometry = geometry(v);
            ctx.ground_sizes = on(v, "useRealWorldSymbolSizes");
            renderer::read_layer(v, geometry, &mut style, ctx);
            ctx.ground_sizes = false;
            style.labels = labels::read(v, geometry, ctx);
            feature_settings(v, &mut style, reference_scale, ctx);
            let (source, query) = data(v, ctx);
            if what != "CIMFeatureLayer" && !what.starts_with("CIMLinkChart") {
                ctx.approximated(LossCode::DroppedArcgisLayer, format!("its kind of layer ({what}): read as a feature layer"));
            }
            ProjectLayer {
                definition_query: query,
                aliases: v.get("featureTable").map(|t| fields(t, ctx)).unwrap_or_default(),
                display_filters: display_filters(v, ctx),
                popup: popup::read(v, v.get("featureTable").unwrap_or(&Value::Null), ctx),
                templates: templates(v, "featureTemplates", ctx),
                ..bare(v, uri, "vector", source, Some(StandIn { geometry }))
            }
        }
        _ => {
            ctx.pass(v);
            ctx.dropped(
                super::types::fate(&what).map_or(LossCode::DroppedArcgisLayer, |f| f.code),
                format!("the layer: RustGIS has no {what}"),
            );
            return None;
        }
    };
    read.visible = visible && place.shown;
    read.group = place.group;
    read.checked = visible && place.checked;
    read.style = style;
    Some(read)
}

/// The layers of a map or WMS service it shows: all of them, else said.
fn sublayers(v: &Value, source: &mut Source, ctx: &mut Ctx) {
    let mut names = Vec::new();
    let mut off = 0usize;
    let mut todo: Vec<&Value> = list(v, "subLayers").iter().rev().collect();
    let mut looks = 0usize;
    while let Some(s) = todo.pop() {
        looks += 1;
        if looks > MAX_LAYERS {
            break;
        }
        ctx.seen(s);
        let inner = list(s, "subLayers");
        if !on(s, "visibility") {
            off += 1;
            inner.iter().for_each(|s| ctx.pass(s));
        } else if inner.is_empty() {
            names.extend(strs(s, "subLayerID").or_else(|| strs(s, "name")).map(str::to_string));
        }
        if on(s, "visibility") {
            todo.extend(inner.iter().rev());
        }
    }
    match source {
        // The service draws the ones asked for, the first at the bottom.
        Source::Wms { layer, wmts: false, .. } => {
            if !names.is_empty() {
                names.reverse();
                *layer = names.join(",");
            }
        }
        Source::ArcGis { layer, .. } if layer == "map" && off > 0 => match names.as_slice() {
            [one] if one.chars().all(|c| c.is_ascii_digit()) => *layer = format!("map:{one}"),
            _ => ctx.approximated(
                LossCode::DroppedArcgisLayer,
                format!("the layers of its service that are off ({off}): the whole service is drawn"),
            ),
        },
        _ => {}
    }
}

/// What a feature layer sets besides its renderer and labels.
fn feature_settings(v: &Value, style: &mut Style, reference_scale: f64, ctx: &mut Ctx) {
    if reference_scale > 0.0 && on(v, "scaleSymbols") {
        style.reference_scale = Some(reference_scale * ARCGIS_SCALE);
    }
    // Symbols sized in meters grow with the map whatever its reference scale: a point is a meter
    // at 1:2,835 (72 points to 0.0254 m). Labels are always in points.
    if on(v, "useRealWorldSymbolSizes") {
        style.reference_scale = Some(72.0 / 0.0254 * ARCGIS_SCALE);
        style.fixed_labels = true;
    }
    if strs(v, "featureBlendingMode").is_some_and(|m| m != "Alpha") {
        ctx.dropped(LossCode::ApproximatedArcgisRenderer, "its features' blending with each other");
    }
    // The colour of a selection is each program's own.
    pass(v, "selectionSymbol", ctx);
    let table = v.get("featureTable");
    let time = table.and_then(|t| t.get("timeFields"));
    let used = table.and_then(|t| t.get("timeDefinition")).or_else(|| v.get("timeDefinition")).is_some_and(|t| on(t, "useTime"));
    if let Some(t) = time {
        ctx.seen(t);
        if let Some(field) = strs(t, "startTimeField").filter(|f| used && !f.is_empty()) {
            style.time = Some(field.to_string());
            if let Some(end) = strs(t, "endTimeField").filter(|f| !f.is_empty()) {
                ctx.approximated(LossCode::DroppedArcgisSetting, format!("its time span's end ({end}): shown by its start alone"));
            }
        }
    }
    for holder in [Some(v), table].into_iter().flatten() {
        for key in ["timeDefinition", "timeDisplayDefinition", "timeDimensionFields"] {
            if let Some(t) = holder.get(key)
                && (!used || key == "timeDefinition" || plain(t))
            {
                ctx.pass(t);
            }
        }
    }
}

/// The text a layer's renderer has over its classes in a legend.
fn over_classes(layer: Option<&Value>, ctx: &mut Ctx) -> Option<String> {
    let renderer = layer.and_then(|l| l.get("renderer").or(l.get("colorizer")))?;
    let text = |v: &Value| v.get("heading").and_then(Value::as_str).map(str::trim).filter(|h| !h.is_empty()).map(str::to_string);
    let groups: Vec<String> = renderer.get("groups").and_then(Value::as_array).into_iter().flatten().filter_map(text).collect();
    if groups.len() > 1 {
        ctx.approximated(
            LossCode::ApproximatedArcgisElement,
            "legends of layers with several groups of classes, under the first's heading",
        );
    }
    groups.into_iter().next().or_else(|| text(renderer)).map(|t| t.chars().take(500).collect())
}
