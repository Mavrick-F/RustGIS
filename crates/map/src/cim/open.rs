//! Opening the files themselves: JSON, the XML of ArcGIS Pro 2 brought to the same JSON, and the
//! archives (`.aprx`, `.ppkx`, `.mpkx`, `.lpkx`) and SQLite databases (`.stylx`) that hold them.

use std::collections::HashMap;

use serde_json::Value;

use super::kind;

/// The most bytes of one JSON or XML part read: its tree is several times larger than its text.
pub const MAX_PART: usize = 64 << 20;
/// The most bytes of an archive's parts read in all.
const MAX_PARTS: usize = 128 << 20;

/// One object of a file with an address of its own (`CIMPATH=map/roads.json`): a map, a layer, a
/// standalone table, a layout, or the project.
#[derive(Clone, Debug)]
pub struct Part {
    pub uri: String,
    pub value: Value,
}

/// An ArcGIS file read into its parts, before anything is made of them. Its parts don't move while
/// it is read (what was read of them is known by address, [`super::Ctx::seen`]).
#[derive(Clone, Debug, Default)]
pub struct Document {
    pub(super) parts: Vec<Part>,
    /// Where each part is in `parts`, by its address as [`address`] writes it.
    index: HashMap<String, usize>,
    /// What isn't a part of its own: the document around the parts (`CIMLayerDocument`), with the
    /// parts taken out of it, or a project (`CIMGISProject`).
    pub(super) root: Value,
    /// The maps of the file, by their place in `parts`, in the file's order.
    pub(super) maps: Vec<usize>,
    /// The layouts, likewise.
    pub(super) layouts: Vec<usize>,
    /// A layer file's top layers and its tables, by address.
    pub(super) layers: Vec<String>,
    pub(super) tables: Vec<String>,
    /// A project archive's pictures, by address.
    pictures: HashMap<String, Vec<u8>>,
    /// What a web map's layers have beside their parts, by address, and what was lost of it as its
    /// parts were made.
    pub(super) beside: HashMap<String, super::webmap::Beside>,
    pub(super) said: Vec<super::webmap::Said>,
    /// Members of an archive that didn't read, with why.
    pub(super) unread: Vec<(String, String)>,
}

/// An address as it is looked up: without its `CIMPATH=`, slashes one way, in lower case (Pro
/// writes one part's address in more than one case).
pub(super) fn address(uri: &str) -> String {
    let uri = uri.trim();
    let uri = match uri.get(..8) {
        Some(p) if p.eq_ignore_ascii_case("CIMPATH=") => uri.get(8..).unwrap_or_default(),
        _ => uri,
    };
    uri.replace('\\', "/").trim_start_matches('/').to_lowercase()
}

impl Document {
    /// The part at `uri`.
    pub(super) fn part(&self, uri: &str) -> Option<&Value> {
        self.index.get(&address(uri)).and_then(|&i| self.parts.get(i)).map(|p| &p.value)
    }

    /// Where the part at `uri` is among the parts.
    pub(super) fn place(&self, uri: &str) -> Option<usize> {
        self.index.get(&address(uri)).copied()
    }

    /// The picture at `uri`, in base64: a file of the archive, or one the document holds.
    pub(super) fn picture(&self, uri: &str) -> Option<String> {
        use base64::Engine;
        if let Some(bytes) = self.pictures.get(&address(uri)) {
            return Some(base64::engine::general_purpose::STANDARD.encode(bytes));
        }
        let held = self.part(uri).filter(|p| kind(p) == "CIMBinaryReference")?;
        let data = held.get("data").and_then(Value::as_str)?.trim();
        Some(data.rsplit_once(";base64,").map_or(data, |(_, d)| d).to_string())
    }

    /// The part at `uri`, to change.
    pub(super) fn part_mut(&mut self, uri: &str) -> Option<&mut Value> {
        let at = self.place(uri)?;
        self.parts.get_mut(at).map(|p| &mut p.value)
    }

    /// Adds a part.
    pub(super) fn push(&mut self, uri: &str, value: Value) {
        let at = self.parts.len();
        // One without an address, or with one another part has, is kept: it is still reported.
        let key = if uri.trim().is_empty() { format!("\0{at}") } else { address(uri) };
        self.index.entry(key).or_insert(at);
        self.parts.push(Part { uri: uri.to_string(), value });
    }

    /// Notes the maps and layouts among the parts, in the order `order` gives their addresses
    /// (those it doesn't name after, in the file's order).
    pub(super) fn list_views(&mut self, order: &[String]) {
        let place: HashMap<String, usize> = order.iter().enumerate().rev().map(|(i, u)| (address(u), i)).collect();
        let of = |name: &str| {
            let mut v: Vec<(usize, usize)> = self
                .parts
                .iter()
                .enumerate()
                .filter(|(_, p)| kind(&p.value) == name)
                .map(|(i, p)| (place.get(&address(&p.uri)).copied().unwrap_or(usize::MAX), i))
                .collect();
            v.sort_unstable();
            v.into_iter().map(|(_, i)| i).collect::<Vec<_>>()
        };
        (self.maps, self.layouts) = (of("CIMMap"), of("CIMLayout"));
    }
}

/// Reads an ArcGIS file, told by its content: a JSON document (`.lyrx`, `.mapx`, `.pagx`), or a
/// project's archive (`.aprx`).
pub fn open(bytes: &[u8]) -> Result<Document, String> {
    if bytes.starts_with(b"PK") {
        return archive(bytes);
    }
    if bytes.starts_with(b"SQLite format 3\0") {
        return Err("an ArcGIS style (.stylx) holds symbols, not a map: add it with style.addArcgis".into());
    }
    if bytes.starts_with(b"7z\xBC\xAF") {
        return Err("an ArcGIS package compressed with 7-Zip: open it by its path, which unpacks it".into());
    }
    document(part(bytes)?)
}

/// A part's text as JSON: JSON as it is, ArcGIS Pro 2's XML brought to the same shape.
pub(super) fn part(bytes: &[u8]) -> Result<Value, String> {
    if bytes.len() > MAX_PART {
        return Err(format!("larger than the {} MiB an ArcGIS file is read at", MAX_PART >> 20));
    }
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    // (A style's content ends in a NUL.)
    let end = bytes.iter().rposition(|b| *b != 0).map_or(0, |i| i + 1);
    let bytes = bytes.get(..end).unwrap_or_default();
    let first = bytes.iter().find(|b| !b.is_ascii_whitespace());
    match first {
        Some(b'{') => serde_json::from_slice(bytes).map_err(|e| format!("not readable as an ArcGIS file: {e}")),
        Some(b'<') => {
            let text = std::str::from_utf8(bytes).map_err(|_| "not an ArcGIS file (its XML isn't UTF-8 text)".to_string())?;
            super::xml::to_json(text)
        }
        _ => Err("not an ArcGIS file (neither JSON nor XML)".into()),
    }
}

/// A single JSON document's parts: a layer file, a map or a layout, or one bare object of them.
fn document(mut root: Value) -> Result<Document, String> {
    let mut doc = Document::default();
    let name = kind(&root).to_string();
    let mut take = |key: &str| root.get_mut(key).map(Value::take).unwrap_or(Value::Null);
    let list = |v: Value| match v {
        Value::Array(a) => a,
        _ => Vec::new(),
    };
    match name.as_str() {
        "CIMLayerDocument" | "CIMMapDocument" | "CIMLayoutDocument" => {}
        // A bare map, layout or layer, as an archive's part or a service gives one.
        "CIMMap" | "CIMLayout" => {
            let uri = root.get("uRI").and_then(Value::as_str).unwrap_or("root").to_string();
            doc.push(&uri, root);
            doc.list_views(&[]);
            return Ok(doc);
        }
        n if n.starts_with("CIM") && n.ends_with("Layer") => {
            let uri = root.get("uRI").and_then(Value::as_str).unwrap_or("root").to_string();
            doc.layers.push(uri.clone());
            doc.push(&uri, root);
            return Ok(doc);
        }
        // A service calls its layers "Feature Layer".
        n if !n.starts_with("CIM") && super::webmap::is(&root) => return super::webmap::document(root),
        "" => return Err("not an ArcGIS Pro file: it has no type".into()),
        n => {
            let n: String = n.chars().take(80).collect();
            return Err(format!("not a map, layer or layout of ArcGIS Pro ({n})"));
        }
    }
    for key in ["mapDefinition", "layoutDefinition"] {
        let v = take(key);
        if v.is_object() {
            let uri = v.get("uRI").and_then(Value::as_str).unwrap_or(key).to_string();
            doc.push(&uri, v);
        }
    }
    let mut defined: Vec<Vec<String>> = Vec::new();
    for key in ["mapDefinitions", "layerDefinitions", "tableDefinitions", "elevationSurfaceLayerDefinitions", "binaryReferences"] {
        let mut uris = Vec::new();
        for (i, v) in list(take(key)).into_iter().enumerate() {
            let uri = v.get("uRI").and_then(Value::as_str).map_or_else(|| format!("{key}/{i}"), str::to_string);
            uris.push(uri.clone());
            doc.push(&uri, v);
        }
        defined.push(uris);
    }
    let strings = |v: Value| list(v).into_iter().filter_map(|v| v.as_str().map(str::to_string)).collect::<Vec<_>>();
    doc.layers = strings(take("layers"));
    doc.tables = strings(take("tables"));
    if name == "CIMLayerDocument" {
        if doc.layers.is_empty() {
            // Those no other holds.
            let held: std::collections::HashSet<String> = doc
                .parts
                .iter()
                .filter_map(|p| p.value.get("layers").and_then(Value::as_array))
                .flatten()
                .filter_map(Value::as_str)
                .map(address)
                .collect();
            doc.layers = defined.get(1).into_iter().flatten().filter(|u| !held.contains(&address(u))).cloned().collect();
        }
        if doc.tables.is_empty() {
            doc.tables = defined.get(2).cloned().unwrap_or_default();
        }
    }
    doc.root = root;
    doc.list_views(&[]);
    Ok(doc)
}

/// A project's archive (`.aprx`): each member a part, by its name.
fn archive(bytes: &[u8]) -> Result<Document, String> {
    let wanted = |name: &str| {
        let lower = name.replace('\\', "/").to_ascii_lowercase();
        if lower.starts_with("pictures/") {
            return true;
        }
        (lower.ends_with(".json") || lower.ends_with(".xml"))
            && !lower.starts_with("metadata/")
            && !matches!(lower.as_str(), "index.json" | "index.xml" | "documentinfo.xml")
    };
    let entries = rustgis_data::zip::read_matching_each_within(bytes, wanted, MAX_PARTS, MAX_PART)?;
    let mut doc = Document::default();
    for (name, bytes) in entries {
        if address(&name).starts_with("pictures/") {
            doc.pictures.insert(address(&name), bytes);
            continue;
        }
        match part(&bytes) {
            Ok(v) if kind(&v) == "CIMGISProject" => doc.root = v,
            Ok(v) if !kind(&v).is_empty() => doc.push(&name, v),
            // A part of another kind of JSON (a style's resource) isn't an object of the CIM.
            Ok(_) => {}
            Err(e) => doc.unread.push((name, e)),
        }
    }
    if doc.root.is_null() {
        // A package zipped rather than compressed with 7-Zip holds its project as a file.
        return Err("the archive holds no ArcGIS project (GISProject)".into());
    }
    // In the order the project lists them in its Catalog pane.
    let order: Vec<String> = doc
        .root
        .get("projectItems")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|i| matches!(i.get("itemType").and_then(Value::as_str), Some("Map" | "Layout")))
        .filter_map(|i| i.get("catalogPath").and_then(Value::as_str))
        .map(str::to_string)
        .collect();
    doc.list_views(&order);
    Ok(doc)
}
