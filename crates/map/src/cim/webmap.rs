//! ArcGIS web maps (an item's JSON) and map service layers' `drawingInfo`, in the JSON of the
//! ArcGIS REST API and web map specification.
//!
//! A web map is brought to the parts a map of ArcGIS Pro has ([`Document`]), in the CIM's own JSON,
//! so one set of readers draws both and says what either loses. What a part has that nothing here
//! or there reads is noted by its name. A layer's features kept in the map itself come beside its
//! part ([`Beside`]).

mod draw;
mod features;
mod labels;
mod popup;

use serde_json::{Map, Value, json};

use super::open::Document;
use super::{Ctx, Source, strs};
use crate::effects::Cluster;
use crate::qgis::MAX_LAYERS;
use rustgis_data::loss::LossCode;

const SETTING: LossCode = LossCode::DroppedArcgisSetting;
const LAYER: LossCode = LossCode::DroppedArcgisLayer;
/// The deepest groups of layers nest.
const MAX_DEPTH: usize = 16;

/// What a layer has that its part, in the CIM's JSON, has no place for.
#[derive(Clone, Debug, Default)]
pub(super) struct Beside {
    pub source: Option<Source>,
    pub cluster: Option<Cluster>,
    /// What its fields' codes stand for, as its service describes them.
    pub codes: Option<rustgis_data::arcade::Codes>,
    /// The scale its symbols are drawn at their own size at, growing and shrinking with the map's.
    pub reference_scale: Option<f64>,
    /// Whether a map service draws it: unique values lie by their value and the
    /// lowest class break on top, where ArcGIS's own maps draw the last value listed there and
    /// class breaks in the features' order.
    pub served: bool,
}

/// Whether a map service draws the layer with ArcGIS Pro's engine (a feature service has no
/// `canModifyLayer`).
fn served(def: &Value) -> bool {
    def.get("canModifyLayer").is_some() && !old_engine(def)
}

/// Whether a map service published from ArcMap draws the layer, whose engine draws all in the
/// data's order: a service from ArcGIS Pro gives its CIM version.
fn old_engine(def: &Value) -> bool {
    let old = num(def, "currentVersion").is_some_and(|v| v < 11.0) && def.get("canModifyLayer").is_some();
    old && word(def, "cimVersion").is_none()
}

/// The reference scale of a layer as its service describes it.
fn reference_scale(def: &Value) -> Option<f64> {
    let scaled = object(def, "drawingInfo").and_then(|d| flag(d, "scaleSymbols")).unwrap_or(false);
    num(def, "referenceScale").filter(|s| scaled && *s > 0.0)
}

/// A loss met while a web map is brought to parts: its layer, whether it is only drawn
/// otherwise, its code and what it is.
#[derive(Clone, Debug)]
pub(super) struct Said {
    pub layer: String,
    pub approximated: bool,
    pub code: LossCode,
    pub text: String,
}

impl Said {
    pub(super) fn say(&self, ctx: &mut Ctx) {
        ctx.layer.clone_from(&self.layer);
        if self.approximated { ctx.approximated(self.code, self.text.clone()) } else { ctx.dropped(self.code, self.text.clone()) }
    }
}

/// The losses of the layer being read.
#[derive(Default)]
struct Notes {
    layer: String,
    said: Vec<Said>,
}

impl Notes {
    fn add(&mut self, approximated: bool, code: LossCode, text: impl Into<String>) {
        self.said.push(Said { layer: self.layer.clone(), approximated, code, text: text.into() });
    }

    fn dropped(&mut self, code: LossCode, text: impl Into<String>) {
        self.add(false, code, text);
    }

    fn approximated(&mut self, code: LossCode, text: impl Into<String>) {
        self.add(true, code, text);
    }

    /// Names what `v` sets that isn't in `known`: `of` it, such as `its renderer`.
    fn rest(&mut self, v: &Value, known: &[&str], of: &str, code: LossCode) {
        let Some(o) = v.as_object() else { return };
        for (key, value) in o.iter().take(500) {
            let empty = match value {
                Value::Null | Value::Bool(false) => true,
                Value::String(s) => s.is_empty(),
                Value::Array(a) => a.is_empty(),
                Value::Object(o) => o.is_empty(),
                _ => false,
            };
            if !empty && !known.contains(&key.as_str()) {
                let key: String = key.chars().take(60).collect();
                self.dropped(code, format!("{of}{key}, not read"));
            }
        }
    }
}

fn num(v: &Value, key: &str) -> Option<f64> {
    v.get(key).and_then(Value::as_f64).filter(|n| n.is_finite())
}

fn list<'v>(v: &'v Value, key: &str) -> &'v [Value] {
    v.get(key).and_then(Value::as_array).map_or(&[], Vec::as_slice)
}

fn flag(v: &Value, key: &str) -> Option<bool> {
    v.get(key).and_then(Value::as_bool)
}

/// The text at `key`, with something in it.
fn word<'v>(v: &'v Value, key: &str) -> Option<&'v str> {
    strs(v, key).map(str::trim).filter(|s| !s.is_empty())
}

/// An object, else nothing.
fn object<'v>(v: &'v Value, key: &str) -> Option<&'v Value> {
    v.get(key).filter(|o| o.is_object())
}

/// Whether `v`, which has no `type` of the CIM's, is a web map or a service's description.
pub(super) fn is(v: &Value) -> bool {
    let layered = |v: &Value| list(v, "layers").iter().any(|l| l.get("layerDefinition").is_some() || service_layer(l));
    v.get("operationalLayers").is_some_and(Value::is_array)
        || object(v, "baseMap").is_some()
        || service_layer(v)
        || layered(v)
        || object(v, "featureCollection").is_some_and(layered)
        // A service's own error, which says what went wrong better than "not an ArcGIS file".
        || object(v, "error").is_some()
}

/// Whether `v` is a layer as a map or feature service describes it.
fn service_layer(v: &Value) -> bool {
    v.get("drawingInfo").is_some() || strs(v, "type").is_some_and(|t| matches!(t, "Feature Layer" | "Group Layer" | "Raster Layer"))
}

/// Builds the parts of a web map.
struct Build {
    doc: Document,
    notes: Notes,
    count: usize,
}

impl Build {
    /// Adds a layer's part and gives its address; past the most layers a map takes, none.
    fn part(&mut self, mut v: Value, beside: Beside) -> Option<String> {
        if self.count >= MAX_LAYERS {
            self.notes.dropped(LAYER, format!("its layers past the first {MAX_LAYERS}"));
            return None;
        }
        self.count += 1;
        let uri = format!("web/{}", self.count);
        if let Some(o) = v.as_object_mut() {
            o.insert("uRI".into(), json!(uri));
        }
        self.doc.beside.insert(uri.clone(), beside);
        self.doc.push(&uri, v);
        Some(uri)
    }
}

/// Reads a web map (or scene), a feature collection, or a map or feature service's layers into parts.
pub(super) fn document(mut root: Value) -> Result<Document, String> {
    if let Some(e) = object(&root, "error") {
        let why: String = strs(e, "message").unwrap_or("no reason given").chars().take(300).collect();
        return Err(format!("the service's answer is an error, not a map: {why}"));
    }
    if let Some(inner) = root.get_mut("featureCollection").map(Value::take).filter(Value::is_object) {
        root = inner;
    }
    let mut b = Build { doc: Document::default(), notes: Notes::default(), count: 0 };
    if root.get("operationalLayers").is_some() || root.get("baseMap").is_some() {
        web_map(root, &mut b);
    } else if service_layer(&root) {
        let url = word(&root, "url").map(str::to_string);
        let top: Vec<String> = described(&root, url.as_deref(), &mut b).into_iter().collect();
        b.doc.layers = top;
    } else if list(&root, "layers").iter().any(|l| l.get("layerDefinition").is_some()) {
        let mut top = Vec::new();
        for l in taken(&mut root, "layers").into_iter().rev() {
            b.notes.layer = l.get("layerDefinition").and_then(|d| word(d, "name")).unwrap_or("Layer").to_string();
            top.extend(collected(l, &json!({"visibility": true}), &mut b));
        }
        b.doc.layers = top;
    } else {
        service(&root, &mut b);
    }
    b.doc.said = b.notes.said;
    b.doc.list_views(&[]);
    Ok(b.doc)
}

/// The list at `key`, taken out of `v`.
fn taken(v: &mut Value, key: &str) -> Vec<Value> {
    match v.get_mut(key).map(Value::take) {
        Some(Value::Array(a)) => a,
        _ => Vec::new(),
    }
}

// ---- Web maps ----------------------------------------------------------------------------------

fn web_map(mut root: Value, b: &mut Build) {
    // How the page around the map behaves, and who made it.
    const KNOWN: [&str; 20] = [
        "operationalLayers",
        "baseMap",
        "spatialReference",
        "authoringApp",
        "authoringAppVersion",
        "version",
        "initialState",
        "timeZone",
        "applicationProperties",
        "tables",
        "bookmarks",
        "showLegend",
        "viewingMode",
        "background",
        "title",
        "name",
        "_ssl",
        "mapOptions",
        "transportationNetworks",
        "utilityNetworks",
    ];
    b.notes.rest(&root, &KNOWN, "the map's ", SETTING);
    for (key, what) in [("transportationNetworks", "transportation networks"), ("utilityNetworks", "utility networks")] {
        if !list(&root, key).is_empty() {
            b.notes.dropped(LossCode::DroppedArcgisAnalysis, format!("the map's {what}"));
        }
    }
    let mut above = Vec::new();
    let mut below = Vec::new();
    for l in root.get_mut("baseMap").map(|m| taken(m, "baseMapLayers")).unwrap_or_default().into_iter().rev() {
        let over = flag(&l, "isReference") == Some(true);
        let at = layer(l, 0, b);
        if over { above.extend(at) } else { below.extend(at) }
    }
    let mut top = above;
    // Listed bottom first; ArcGIS Pro lists its layers top first.
    for l in taken(&mut root, "operationalLayers").into_iter().rev() {
        top.extend(layer(l, 0, b));
    }
    top.extend(below);
    let mut tables = Vec::new();
    for t in taken(&mut root, "tables") {
        b.notes.layer = title(&t);
        let table = json!({"type": "CIMStandaloneTable", "name": b.notes.layer,
            "definitionExpression": definition(&t).and_then(|d| word(d, "definitionExpression")),
            "dataConnection": word(&t, "url").map(feature_connection)});
        tables.extend(b.part(table, Beside::default()));
    }
    b.notes.layer.clear();
    let view = object(&root, "initialState").and_then(|s| object(s, "viewpoint"));
    let mut bookmarks = Vec::new();
    for m in list(&root, "bookmarks") {
        let at = object(m, "viewpoint").and_then(|v| object(v, "targetGeometry")).or_else(|| object(m, "extent"));
        let turn = object(m, "viewpoint").and_then(|v| num(v, "rotation")).unwrap_or(0.0);
        bookmarks.push(json!({"type": "CIMBookmark", "name": word(m, "name").or_else(|| word(m, "title")).unwrap_or("Bookmark"),
            "location": at, "camera": {"type": "CIMViewCamera", "heading": turn}}));
    }
    let scene = root.get("ground").is_some() || strs(&root, "viewingMode").is_some();
    let mut map = json!({"type": "CIMMap", "name": word(&root, "title").or_else(|| word(&root, "name")).unwrap_or_default(),
        "layers": top, "standaloneTables": tables, "bookmarks": bookmarks,
        "spatialReference": root.get("spatialReference").cloned().unwrap_or_else(|| json!({"wkid": 102100, "latestWkid": 3857})),
        "defaultRotation": view.and_then(|v| num(v, "rotation")).unwrap_or(0.0),
        "defaultViewingMode": if scene { "Global" } else { "Map" }});
    if let Some(o) = map.as_object_mut() {
        if let Some(e) = view.and_then(|v| object(v, "targetGeometry")) {
            o.insert("defaultExtent".into(), extent(e, view.and_then(|v| num(v, "scale"))));
        }
        if let Some(c) = object(&root, "background").and_then(|b| b.get("color")) {
            o.insert("backgroundColor".into(), draw::colour(Some(c), &mut b.notes));
        }
    }
    b.doc.push("web/map", map);
}

/// A view's extent; one given as a point and a scale, that of a window of 1200 by 800 pixels.
fn extent(e: &Value, scale: Option<f64>) -> Value {
    let (Some(x), Some(y), Some(scale)) = (num(e, "x"), num(e, "y"), scale) else { return e.clone() };
    let [w, h] = [600.0, 400.0].map(|p| p * scale * 0.0254 / 96.0);
    json!({"xmin": x - w, "ymin": y - h, "xmax": x + w, "ymax": y + h, "spatialReference": e.get("spatialReference")})
}

fn title(l: &Value) -> String {
    let own = || object(l, "layerDefinition").and_then(|d| word(d, "name"));
    let named = word(l, "title").or_else(|| word(l, "name")).or_else(own).or_else(|| word(l, "id")).unwrap_or("Layer");
    named.chars().take(500).collect()
}

fn definition(l: &Value) -> Option<&Value> {
    object(l, "layerDefinition")
}

/// What every layer sets, in the CIM's words: `more` gets it.
fn common(l: &Value, more: Value, notes: &mut Notes) -> Value {
    let def = definition(l).unwrap_or(&Value::Null);
    let drawing = object(def, "drawingInfo").or_else(|| object(l, "drawingInfo"));
    let transparency = match num(l, "opacity") {
        Some(o) => (1.0 - o.clamp(0.0, 1.0)) * 100.0,
        None => drawing.and_then(|d| num(d, "transparency")).unwrap_or(0.0).clamp(0.0, 100.0),
    };
    // (A layer's own scales, else those it was given where it was made.)
    let scale = |key: &str| num(l, key).filter(|s| *s > 0.0).or_else(|| num(def, key)).unwrap_or(0.0);
    let shown = flag(l, "visibility").or_else(|| flag(l, "defaultVisibility")).unwrap_or(true);
    let mut out = json!({"name": title(l), "visibility": shown, "expanded": false, "transparency": transparency,
        "minScale": scale("minScale"), "maxScale": scale("maxScale")});
    let blend = word(l, "blendMode").filter(|b| *b != "normal").map(|b| {
        let words = b.split('-').map(|w| {
            let mut c = w.chars();
            c.next().map(|f| f.to_uppercase().chain(c).collect::<String>()).unwrap_or_default()
        });
        words.collect::<String>()
    });
    if let (Some(o), Value::Object(more)) = (out.as_object_mut(), more) {
        if let Some(b) = blend {
            o.insert("blendingMode".into(), json!(b));
        }
        o.extend(more);
    }
    for at in [l, def] {
        if at.get("effect").is_some_and(|e| !e.is_null()) || at.get("featureEffect").is_some_and(|e| !e.is_null()) {
            notes.dropped(LossCode::DroppedArcgisRenderer, "its effects (blur, shadow, bloom, …), drawn without");
        }
    }
    if num(l, "refreshInterval").is_some_and(|r| r > 0.0) {
        notes.dropped(SETTING, "its being read again every few minutes");
    }
    out
}

/// What layers of every kind may set that is read, or that no map drawn from it shows.
const COMMON: [&str; 38] = [
    "id",
    "title",
    "name",
    "layerType",
    "type",
    "url",
    "itemId",
    "opacity",
    "visibility",
    "defaultVisibility",
    "minScale",
    "maxScale",
    "blendMode",
    "effect",
    "featureEffect",
    "refreshInterval",
    "showLegend",
    "layerDefinition",
    "popupInfo",
    "disablePopup",
    "showLabels",
    "capabilities",
    "isReference",
    "attribution",
    "copyright",
    "listMode",
    "legendEnabled",
    "timeAnimation",
    "resourceInfo",
    "layers",
    "visibilityTimeExtent",
    "fullExtent",
    "initialExtent",
    "mode",
    "charts",
    "formInfo",
    "editingInfo",
    "customParameters",
];

/// One layer of a web map as a part; its address.
fn layer(mut l: Value, depth: usize, b: &mut Build) -> Option<String> {
    b.notes.layer = title(&l);
    let url = word(&l, "url").unwrap_or_default().to_string();
    let kind = word(&l, "layerType").or_else(|| word(&l, "type")).unwrap_or_default().to_string();
    // Older maps leave a service layer's kind out.
    let kind = match kind.as_str() {
        "" if url.contains("/FeatureServer") => "ArcGISFeatureLayer",
        "" if url.contains("/ImageServer") => "ArcGISImageServiceLayer",
        "" if url.contains("/VectorTileServer") => "VectorTileLayer",
        "" if url.trim_end_matches('/').ends_with(|c: char| c.is_ascii_digit()) && url.contains("/MapServer/") => "ArcGISFeatureLayer",
        "" if url.contains("/MapServer") => "ArcGISMapServiceLayer",
        "" if l.get("featureCollection").is_some() => "ArcGISFeatureLayer",
        k => k,
    };
    if object(&l, "customParameters").is_some() {
        b.notes.dropped(SETTING, "the parameters it adds to its service's address, which may be keys");
    }
    let server = |url: &str| json!({"type": "CIMAGSServiceConnection", "url": url});
    let made = match kind {
        "GroupLayer" | "SubtypeGroupLayer" => {
            b.notes.rest(&l, &[&COMMON[..], &["visibilityMode", "subtypeField"]].concat(), "its ", SETTING);
            if word(&l, "visibilityMode").is_some_and(|m| m != "independent") {
                b.notes.dropped(SETTING, "a group showing one of its layers at a time");
            }
            let held = taken(&mut l, "layers");
            let group = common(&l, json!({"type": "CIMGroupLayer"}), &mut b.notes);
            if depth >= MAX_DEPTH {
                b.notes.dropped(LAYER, "groups of layers nested too deep");
                return None;
            }
            let mut uris = Vec::new();
            for mut inner in held.into_iter().rev() {
                if kind == "SubtypeGroupLayer"
                    && let Some(o) = inner.as_object_mut()
                {
                    o.entry("url").or_insert_with(|| json!(url));
                    o.insert("layerType".into(), json!("ArcGISFeatureLayer"));
                    o.entry("subtypeField").or_insert_with(|| l.get("subtypeField").cloned().unwrap_or_default());
                }
                uris.extend(layer(inner, depth + 1, b));
            }
            let mut group = group;
            if let Some(o) = group.as_object_mut() {
                o.insert("layers".into(), json!(uris));
            }
            return b.part(group, Beside::default());
        }
        "ArcGISFeatureLayer" | "WFS" | "OGCFeatureLayer" | "GeoJSON" | "CSV" | "KML" | "GeoRSS" => {
            if let Some(mut c) = l.get_mut("featureCollection").map(Value::take).filter(Value::is_object) {
                return collection(&mut c, &l, depth, b);
            }
            return feature_layer(&l, kind, &url, b);
        }
        "ArcGISMapServiceLayer" | "ArcGISTiledMapServiceLayer" => {
            b.notes.rest(&l, &[&COMMON[..], &["visibleLayers", "timeInfo"]].concat(), "its ", SETTING);
            let at = sublayers(&l, &url, &mut b.notes);
            json!({"type": "CIMDynamicServiceLayer", "serviceConnection": server(&at)})
        }
        "ArcGISImageServiceLayer" | "ArcGISImageServiceVectorLayer" | "ArcGISTiledImageServiceLayer" => {
            b.notes.rest(
                &l,
                &[&COMMON[..], &["format", "compressionQuality"]].concat(),
                "its image service's ",
                LossCode::DroppedArcgisRenderer,
            );
            json!({"type": "CIMImageServiceLayer", "dataConnection": server(&url)})
        }
        "VectorTileLayer" => {
            b.notes.rest(&l, &[&COMMON[..], &["styleUrl"]].concat(), "its ", SETTING);
            let style = match (word(&l, "styleUrl"), word(&l, "itemId")) {
                (Some(s), _) => s.to_string(),
                (None, _) if !url.is_empty() => url,
                // A style kept as an item has it in one place.
                (None, Some(id)) if id.chars().all(|c| c.is_ascii_alphanumeric()) => {
                    format!("https://www.arcgis.com/sharing/rest/content/items/{id}/resources/styles/root.json")
                }
                _ => String::new(),
            };
            json!({"type": "CIMVectorTileLayer", "dataConnection": {"type": "CIMVectorTileDataConnection", "uRI": style}})
        }
        "WebTiledLayer" | "OpenStreetMap" => {
            b.notes.rest(
                &l,
                &[&COMMON[..], &["templateUrl", "subDomains", "tileInfo", "wmtsInfo", "tileServers"]].concat(),
                "its ",
                SETTING,
            );
            let mut at = word(&l, "templateUrl").unwrap_or_default().to_string();
            if kind == "OpenStreetMap" {
                at = "https://tile.openstreetmap.org/{level}/{col}/{row}.png".into();
            }
            let sub = list(&l, "subDomains").first().and_then(Value::as_str).unwrap_or("a");
            at = at.replace("{subDomain}", sub);
            let system = object(&l, "tileInfo").and_then(|t| object(t, "spatialReference"));
            let id = system.and_then(|s| num(s, "latestWkid").or_else(|| num(s, "wkid")));
            if id.is_some_and(|i| ![3857.0, 102_100.0, 102_113.0, 900_913.0].contains(&i)) {
                b.notes.dropped(LAYER, "the layer: its tiles aren't in Web Mercator");
                return None;
            }
            json!({"type": "CIMTiledServiceLayer", "serviceConnection": {"type": "CIMStandardServiceConnection", "url": at}})
        }
        "WMS" => {
            b.notes.rest(
                &l,
                &[&COMMON[..], &["mapUrl", "visibleLayers", "version", "format", "extent", "spatialReferences", "dpi"]].concat(),
                "its ",
                SETTING,
            );
            let mut names: Vec<&str> = list(&l, "visibleLayers").iter().filter_map(Value::as_str).collect();
            if names.is_empty() {
                names = list(&l, "layers").iter().filter_map(|s| word(s, "name")).collect();
            }
            json!({"type": "CIMWMSLayer", "serviceConnection": {"type": "CIMWMSServiceConnection", "layerName": names.join(","),
                "serverConnection": {"type": "CIMInternetServerConnection", "url": url}}})
        }
        other => {
            let other: String = other.chars().take(60).collect();
            let deep = ["Scene", "Mesh", "PointCloud", "Voxel", "Elevation"].iter().any(|k| other.contains(k));
            let what = if other.is_empty() { "a kind it doesn't name".into() } else { other };
            b.notes.dropped(if deep { LossCode::DroppedArcgis3d } else { LAYER }, format!("the layer: RustGIS doesn't read {what}"));
            return None;
        }
    };
    let part = common(&l, made, &mut b.notes);
    b.part(part, Beside::default())
}

/// The layers of its map service a layer shows: the address to ask, one layer's own where only
/// one is shown.
fn sublayers(l: &Value, url: &str, notes: &mut Notes) -> String {
    let changed = list(l, "layers");
    for s in changed {
        let def = definition(s).unwrap_or(&Value::Null);
        if object(def, "drawingInfo").is_some_and(|d| d.get("renderer").is_some() || d.get("labelingInfo").is_some()) {
            notes.dropped(LossCode::DroppedArcgisRenderer, "how the map draws layers of its service, drawn as the service does");
        }
        if word(def, "definitionExpression").is_some() {
            notes.dropped(SETTING, "the map's filters on layers of its service, drawn whole");
        }
        if object(s, "popupInfo").is_some() && flag(s, "disablePopup") != Some(true) {
            notes.dropped(LossCode::DroppedArcgisPopup, "pop-ups of layers of its service");
        }
    }
    let shown: Vec<i64> = list(l, "visibleLayers").iter().filter_map(Value::as_i64).filter(|i| (0..=1_000_000).contains(i)).collect();
    // A group shown is listed with what it shows.
    let group = |id: i64| changed.iter().any(|s| s.get("id").and_then(Value::as_i64) == Some(id) && !list(s, "subLayerIds").is_empty());
    let mut own = shown.iter().copied().filter(|i| !group(*i));
    match (l.get("visibleLayers").is_some_and(Value::is_array), own.next(), own.next()) {
        (false, ..) => url.to_string(),
        (true, Some(one), None) => format!("{}/{one}", url.trim_end_matches('/')),
        _ => {
            notes.approximated(LAYER, format!("which layers of its service it shows ({}): the whole service is drawn", shown.len()));
            url.to_string()
        }
    }
}

/// The connection to a layer of a feature or map service, by its address (`…/FeatureServer/0`).
fn feature_connection(url: &str) -> Value {
    let url = url.split('?').next().unwrap_or_default().trim_end_matches('/');
    let (base, id) = match url.rsplit_once('/') {
        Some((base, id)) if !id.is_empty() && id.bytes().all(|c| c.is_ascii_digit()) => (base, id),
        _ => (url, "0"),
    };
    json!({"type": "CIMStandardDataConnection", "workspaceFactory": "FeatureService", "dataset": id,
        "workspaceConnectionString": format!("URL=\"{}\"", base.replace('"', ""))})
}

/// What a layer's definition may say that is read, or that describes its data and its service.
const DEFINITION: [&str; 48] = [
    "drawingInfo",
    "definitionExpression",
    "minScale",
    "maxScale",
    "geometryType",
    "objectIdField",
    "fields",
    "name",
    "type",
    "id",
    "templates",
    "types",
    "typeIdField",
    "subtypes",
    "subtypeField",
    "defaultSubtypeCode",
    "displayField",
    "featureReduction",
    "timeInfo",
    "fieldConfigurations",
    "extent",
    "spatialReference",
    "currentVersion",
    "capabilities",
    "hasAttachments",
    "hasZ",
    "hasM",
    "effect",
    "featureEffect",
    "globalIdField",
    "description",
    "copyrightText",
    "defaultVisibility",
    "maxRecordCount",
    "relationships",
    "indexes",
    "advancedQueryCapabilities",
    "htmlPopupType",
    "attachmentInfos",
    "source",
    "visibilityField",
    "standardMaxRecordCount",
    "url",
    "tileMaxRecordCount",
    "supportedQueryFormats",
    "geometryProperties",
    "allowGeometryUpdates",
    "overrideSymbols",
];

/// The part of a layer of features: `def`, its definition (its `drawingInfo` and what filters
/// it), over `l`, the layer's settings.
fn features_part(l: &Value, def: &Value, connection: Option<Value>, notes: &mut Notes) -> (Value, Option<Cluster>) {
    // (What a service can do is no part of a map.)
    if let Some(o) = def.as_object() {
        let known = |k: &str| DEFINITION.contains(&k) || k.starts_with("supports") || k.starts_with("is") || k.starts_with("has");
        let rest: Map<String, Value> =
            o.iter().filter(|(k, _)| !known(k) && !service_word(k)).map(|(k, v)| (k.clone(), v.clone())).take(100).collect();
        notes.rest(&Value::Object(rest), &["elevationInfo"], "its definition's ", SETTING);
    }
    let drawing = object(def, "drawingInfo").unwrap_or(&Value::Null);
    notes.rest(
        drawing,
        &["renderer", "labelingInfo", "transparency", "showLabels", "scaleSymbols", "fixedSymbols"],
        "its drawing's ",
        LossCode::DroppedArcgisRenderer,
    );
    let geometry = strs(def, "geometryType").unwrap_or_default();
    let mut table = json!({"type": "CIMFeatureTable", "definitionExpression": word(def, "definitionExpression")});
    let aliases: Vec<Value> = list(def, "fields")
        .iter()
        .take(5000)
        .filter_map(|f| {
            let (name, alias) = (word(f, "name")?, word(f, "alias")?);
            (name != alias).then(|| json!({"type": "CIMFieldDescription", "fieldName": name, "alias": alias, "visible": true}))
        })
        .collect();
    if let Some(o) = table.as_object_mut() {
        o.insert("fieldDescriptions".into(), json!(aliases));
        if let Some(c) = connection {
            o.insert("dataConnection".into(), c);
        }
    }
    let mut more = json!({"type": "CIMFeatureLayer", "featureTable": table});
    let reduced = object(def, "featureReduction").filter(|r| strs(r, "type") != Some("none"));
    let labelled = flag(l, "showLabels").or_else(|| flag(drawing, "showLabels")).unwrap_or(true);
    let labels = labels::classes(list(drawing, "labelingInfo"), geometry, notes);
    if let Some(o) = more.as_object_mut() {
        if let Some(r) = object(drawing, "renderer") {
            let mut made = draw::renderer(r, geometry, notes);
            if let Some(m) = made.as_object_mut().filter(|_| old_engine(def)) {
                m.insert(super::renderer::DATA_ORDER.into(), json!(true));
            }
            o.insert("renderer".into(), made);
        }
        if !labels.is_empty() {
            o.insert("labelVisibility".into(), json!(labelled));
            o.insert("labelClasses".into(), json!(labels));
        }
        if let Some(p) = popup::read(l, notes) {
            o.insert("popupInfo".into(), p);
        }
    }
    let ordered = [l, def].iter().any(|v| !list(v, "orderBy").is_empty());
    if ordered {
        notes.dropped(LossCode::DroppedArcgisRenderer, "the order its features are drawn in");
    }
    let mut merged = l.clone();
    if let (Some(o), None) = (merged.as_object_mut(), definition(l)) {
        // (Its own transparency and scales.)
        let kept: Map<String, Value> =
            ["drawingInfo", "minScale", "maxScale"].iter().filter_map(|k| Some((k.to_string(), def.get(*k)?.clone()))).collect();
        o.insert("layerDefinition".into(), Value::Object(kept));
    }
    let part = common(&merged, more, notes);
    (part, reduced.and_then(|r| clusters(r, notes)))
}

/// Words with which a service describes itself, not its drawing.
fn service_word(k: &str) -> bool {
    [
        "syncEnabled",
        "editFieldsInfo",
        "editingInfo",
        "ownershipBasedAccessControlForFeatures",
        "serviceItemId",
        "parentLayer",
        "subLayers",
        "canModifyLayer",
        "cimVersion",
        "canScaleSymbols",
        "sourceSpatialReference",
        "dateFieldsTimeReference",
        "preferredTimeReference",
        "datesInUnknownTimezone",
        "useStandardizedQueries",
        "maxSelectionCount",
        "minExtentScale",
        "clusteringInfo",
        "useDatumTransformations",
        "archivingInfo",
        "collation",
        "uniqueIdField",
        "zDefault",
        "enableZDefaults",
        "enabledZDefaults",
        "layerId",
        "parentLayerId",
        "visibility",
        "popupInfo",
        "title",
        "cacheMaxAge",
        "parent",
        "sublayers",
        "sourceHeightModelInfo",
        "heightModelInfo",
        "orderBy",
        "defaultSubtypeCode",
        "supportedAppendFormats",
        "supportedExportFormats",
        "supportedContingentValuesFormats",
        "supportedConvertFileFormats",
        "supportedConvertContentFormats",
        "supportedAppendSourceFilterFormats",
        "supportedSpatialRelationships",
        "supportedSyncDataOptions",
        "geometryField",
        "infoInEstimates",
        "changeTrackingInfo",
        "viewSourceHasAttachments",
        "sourceSchemaChangesAllowed",
        "maxRecordCountFactor",
        "standardMaxRecordCountNoGeometry",
        "floorInfo",
        "layerOverrides",
        "lastEditDate",
        "schemaLastEditDate",
        "opacity",
        "subtypeCode",
        "changeTrackingInfo",
        "ownerInfo",
        "assetType",
        "attributeRules",
        "timeReferences",
        "referenceScale",
        "status",
        "layers",
        "tables",
    ]
    .contains(&k)
}

/// Its points in clusters.
fn clusters(r: &Value, notes: &mut Notes) -> Option<Cluster> {
    let renderer = LossCode::DroppedArcgisRenderer;
    if strs(r, "type") != Some("cluster") {
        let what: String = strs(r, "type").unwrap_or("a kind it doesn't name").chars().take(40).collect();
        notes.dropped(renderer, format!("how it thins its features ({what}), every one drawn"));
        return None;
    }
    if num(r, "maxScale").is_some_and(|s| s > 0.0) {
        notes.approximated(LossCode::ApproximatedArcgisRenderer, "clusters only out to a scale, drawn at every scale");
    }
    let own = object(r, "drawingInfo").and_then(|d| object(d, "renderer")).and_then(|d| object(d, "symbol"));
    // Its circles take from the smallest to the largest size by how many points they hold.
    let (small, large) = (num(r, "clusterMinSize").unwrap_or(9.0), num(r, "clusterMaxSize").unwrap_or(37.5));
    if (large - small).abs() > 1.0 || own.is_some() {
        notes
            .approximated(LossCode::ApproximatedArcgisRenderer, "clusters' symbols and sizes by their count, drawn as circles of one size");
    }
    let bound = |v: f64, (lo, hi): (f64, f64)| (v * super::PT).clamp(lo, hi);
    let radius = num(r, "clusterRadius").unwrap_or(60.0);
    if radius * super::PT > crate::effects::CLUSTER_DISTANCE_POINTS.1 {
        notes.approximated(LossCode::ApproximatedArcgisRenderer, "clusters gathered from farther than RustGIS does");
    }
    let c = Cluster {
        distance: bound(radius, crate::effects::CLUSTER_DISTANCE_POINTS),
        size: bound((small + large) / 2.0, crate::effects::CLUSTER_SIZE_POINTS),
        outline: crate::Rgba::rgb(255, 255, 255),
        ..Cluster::default()
    };
    c.check().ok().map(|()| c)
}

/// A layer of a feature service, or features at an address of another kind.
fn feature_layer(l: &Value, kind: &str, url: &str, b: &mut Build) -> Option<String> {
    let known = [
        "wfsInfo",
        "locationInfo",
        "columnDelimiter",
        "collectionId",
        "subtypeCode",
        "subtypeField",
        "featureCollectionType",
        "orderBy",
        "spatialReference",
        "screenSizePerspective",
        "syncEnabled",
        "floorInfo",
    ];
    b.notes.rest(l, &[&COMMON[..], &known].concat(), "its ", SETTING);
    let mut beside = Beside::default();
    let connection = match kind {
        "WFS" => {
            let name = object(l, "wfsInfo").and_then(|i| word(i, "name")).unwrap_or_default();
            Some(json!({"type": "CIMWFSServiceConnection", "layerName": name,
                "serverConnection": {"type": "CIMInternetServerConnection", "url": url}}))
        }
        "OGCFeatureLayer" => {
            beside.source = Some(Source::Wfs {
                url: url.split('?').next().unwrap_or_default().to_string(),
                layer: word(l, "collectionId").unwrap_or_default().to_string(),
                ogc_api: true,
                filter: None,
                options: Default::default(),
            });
            None
        }
        "GeoJSON" | "CSV" | "KML" | "GeoRSS" => {
            let at = object(l, "locationInfo");
            let field = |key: &str| at.and_then(|a| word(a, key)).map(str::to_string);
            beside.source = Some(Source::Web { url: url.to_string(), x: field("longitudeFieldName"), y: field("latitudeFieldName") });
            None
        }
        _ => Some(feature_connection(url)),
    };
    let empty = json!({});
    let def = definition(l).unwrap_or(&empty);
    let (mut part, cluster) = features_part(l, def, connection, &mut b.notes);
    beside.cluster = cluster;
    if let Some(code) = l.get("subtypeCode").filter(|c| c.is_number())
        && let Some(table) = part.get_mut("featureTable").and_then(Value::as_object_mut)
    {
        match word(l, "subtypeField").filter(|f| !f.contains('"')) {
            Some(field) => {
                let own = format!("\"{field}\" = {code}");
                let both = match table.get("definitionExpression").and_then(Value::as_str) {
                    Some(e) => format!("({e}) AND ({own})"),
                    None => own,
                };
                table.insert("definitionExpression".into(), json!(both));
            }
            None => {
                table.insert("useSubtypeValue".into(), json!(true));
                table.insert("subtypeValue".into(), code.clone());
            }
        }
    }
    b.part(part, beside)
}

/// Layers whose features are in the map itself: one, or a group of them.
fn collection(c: &mut Value, l: &Value, depth: usize, b: &mut Build) -> Option<String> {
    let mut held = taken(c, "layers");
    if held.len() == 1 {
        return held.pop().and_then(|one| collected(one, l, b));
    }
    if held.is_empty() || depth >= MAX_DEPTH {
        b.notes.dropped(LAYER, "the layer: it holds no features");
        return None;
    }
    // The layer's own look goes with the group.
    let group = common(l, json!({"type": "CIMGroupLayer"}), &mut b.notes);
    let name = b.notes.layer.clone();
    let mut uris = Vec::new();
    for one in held.into_iter().rev() {
        let own = definition(&one).and_then(|d| word(d, "name")).unwrap_or(&name).to_string();
        b.notes.layer.clone_from(&own);
        uris.extend(collected(one, &json!({"title": own, "visibility": true, "popupInfo": l.get("popupInfo")}), b));
    }
    b.notes.layer = name;
    let mut group = group;
    if let Some(o) = group.as_object_mut() {
        o.insert("layers".into(), json!(uris));
    }
    b.part(group, Beside::default())
}

/// One layer of a feature collection, `l` the map's settings over it.
fn collected(mut one: Value, l: &Value, b: &mut Build) -> Option<String> {
    let mut def = one.get_mut("layerDefinition").map(Value::take).unwrap_or_default();
    // What the map says of the layer goes over what the collection does.
    if let (Some(own), Some(over)) = (def.as_object_mut(), definition(l).and_then(Value::as_object)) {
        own.extend(over.iter().map(|(k, v)| (k.clone(), v.clone())));
    }
    let set = one.get_mut("featureSet").map(Value::take).unwrap_or_default();
    let name = if l.get("title").is_some() { title(l) } else { word(&def, "name").unwrap_or("Layer").to_string() };
    b.notes.layer.clone_from(&name);
    let dataset = features::read(set, &mut def, &name, &mut b.notes);
    let mut over = l.clone();
    if let Some(o) = over.as_object_mut() {
        o.insert("title".into(), json!(name));
        o.remove("layerDefinition");
        if o.get("popupInfo").is_none_or(Value::is_null)
            && let Some(p) = one.get_mut("popupInfo").map(Value::take)
        {
            o.insert("popupInfo".into(), p);
        }
    }
    let (part, cluster) = features_part(&over, &def, None, &mut b.notes);
    let source = Some(Source::Features(std::sync::Arc::new(dataset)));
    b.part(
        part,
        Beside { source, cluster, codes: super::codes::of_service(&def), reference_scale: reference_scale(&def), served: served(&def) },
    )
}

// ---- Services ----------------------------------------------------------------------------------

/// A service's layers (`…/MapServer/layers`), top first, its groups holding theirs. `url`, where
/// the text has one, is the service's own address.
fn service(root: &Value, b: &mut Build) {
    let url = word(root, "url").map(str::to_string);
    let all = list(root, "layers");
    let id = |v: &Value| v.get("id").and_then(Value::as_i64);
    let mut top = Vec::new();
    // Each layer's part, then who holds it: a group's layers follow it.
    let mut made: Vec<(i64, Option<i64>, String)> = Vec::new();
    for l in all.iter().take(MAX_LAYERS) {
        let parent = object(l, "parentLayer").and_then(id).or_else(|| l.get("parentLayerId").and_then(Value::as_i64)).filter(|p| *p >= 0);
        let Some(at) = described(l, url.as_deref(), b) else { continue };
        match parent.filter(|p| Some(*p) != id(l) && made.iter().any(|(i, ..)| i == p)) {
            Some(p) => made.push((id(l).unwrap_or(-1), Some(p), at)),
            None => {
                top.push(at.clone());
                made.push((id(l).unwrap_or(-1), None, at));
            }
        }
    }
    if all.len() > MAX_LAYERS {
        b.notes.dropped(LAYER, format!("its layers past the first {MAX_LAYERS}"));
    }
    for (group, _, at) in &made {
        let held: Vec<&String> = made.iter().filter(|(_, p, _)| p == &Some(*group)).map(|(.., at)| at).collect();
        if !held.is_empty()
            && let Some(o) = b.doc.part_mut(at).and_then(Value::as_object_mut)
        {
            o.insert("layers".into(), json!(held));
        }
    }
    if !list(root, "tables").is_empty() {
        b.notes.layer.clear();
        b.notes.dropped(LAYER, "tables of the service");
    }
    b.doc.layers = top;
}

/// A layer as its service describes it.
fn described(l: &Value, url: Option<&str>, b: &mut Build) -> Option<String> {
    b.notes.layer = title(l);
    let at = l.get("id").and_then(Value::as_i64).zip(url).map(|(id, url)| {
        let url = url.split('?').next().unwrap_or_default().trim_end_matches('/');
        // (One layer's own address has its number already.)
        if url.ends_with(&format!("/{id}")) { url.to_string() } else { format!("{url}/{id}") }
    });
    let kind = strs(l, "type").unwrap_or("Feature Layer");
    if kind == "Group Layer" {
        let part = common(l, json!({"type": "CIMGroupLayer"}), &mut b.notes);
        return b.part(part, Beside::default());
    }
    if kind == "Raster Layer" || (kind != "Feature Layer" && l.get("drawingInfo").is_none()) {
        let part = common(
            l,
            json!({"type": "CIMDynamicServiceLayer", "serviceConnection": {"type": "CIMAGSServiceConnection", "url": at.unwrap_or_default()}}),
            &mut b.notes,
        );
        return b.part(part, Beside::default());
    }
    let (part, cluster) = features_part(l, l, at.as_deref().map(feature_connection), &mut b.notes);
    b.part(
        part,
        Beside { source: None, cluster, codes: super::codes::of_service(l), reference_scale: reference_scale(l), served: served(l) },
    )
}

#[cfg(test)]
mod tests;
