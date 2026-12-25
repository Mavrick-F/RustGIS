//! What an ArcGIS web address names, fetched for the importer: a portal's item (a web map, a layer
//! file, a map or project of ArcGIS Pro, a feature collection, or the service an item points to)
//! or a map or feature service. Asked without a login: what is public. Desktop and command line;
//! in the browser the caller gives the JSON itself (`text`).

use std::collections::HashMap;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};

use super::MAX_FILE;
use crate::render::rustgis_tiles::cache::{BLOCKING_TIMEOUT, download_blocking_within};

/// The portal of an item named by its id alone.
const ONLINE: &str = "https://www.arcgis.com";
/// The most bytes of one description read.
const MAX_DESCRIPTION: usize = 64 << 20;

/// What an address gave: the document to import, and what it is called.
pub(super) struct Fetched {
    pub bytes: Vec<u8>,
    pub name: String,
}

/// What an address is.
#[derive(Debug, PartialEq)]
pub(super) enum Address {
    /// An item of a portal (its address up to `/home` or `/sharing`).
    Item { portal: String, id: String },
    /// A group of a portal's items.
    Group { portal: String, id: String },
    /// A map or feature service, or one of its layers.
    Service(String),
    /// Anything else: a file at an address.
    File(String),
}

/// An item's or group's id: 32 hexadecimal digits.
fn is_id(t: &str) -> bool {
    t.len() == 32 && t.bytes().all(|c| c.is_ascii_hexdigit())
}

/// What `text`, an address or an item's id, names.
pub(super) fn address(text: &str) -> Result<Address, String> {
    let text = text.trim();
    if is_id(text) {
        return Ok(Address::Item { portal: ONLINE.into(), id: text.to_string() });
    }
    if !(text.starts_with("https://") || text.starts_with("http://")) {
        return Err("the address must start with https:// or be an item's id".into());
    }
    let lower = text.to_ascii_lowercase();
    let path = lower.split(['?', '#']).next().unwrap_or_default();
    if let Some(end) =
        ["/mapserver", "/featureserver"].iter().find_map(|k| path.find(k).map(|i| i + k.len())).filter(|_| path.contains("/rest/services/"))
    {
        // The service, or the layer after it (`…/MapServer/3`).
        let layer: String =
            text.get(end..).and_then(|t| t.strip_prefix('/')).unwrap_or_default().chars().take_while(char::is_ascii_digit).collect();
        let base = text.get(..end).unwrap_or(text);
        return Ok(Address::Service(if layer.is_empty() { base.to_string() } else { format!("{base}/{layer}") }));
    }
    let portal = ["/home/", "/sharing/", "/apps/"].iter().find_map(|k| path.find(k)).and_then(|i| text.get(..i));
    let id = text.split(|c: char| !c.is_ascii_alphanumeric()).find(|t| is_id(t));
    match (portal, id) {
        (Some(portal), Some(id)) => {
            let (portal, id) = (portal.to_string(), id.to_string());
            Ok(if path.contains("group") { Address::Group { portal, id } } else { Address::Item { portal, id } })
        }
        _ => Ok(Address::File(text.to_string())),
    }
}

fn get(url: &str, most: usize) -> Result<Vec<u8>, String> {
    rustgis_data::progress::check().map_err(|e| e.to_string())?;
    download_blocking_within(url, most, BLOCKING_TIMEOUT).map_err(|e| crate::sources::message_with_address(url, &e))
}

/// An answer in JSON; a service's own error is one.
fn get_json(url: &str) -> Result<Value, String> {
    let bytes = get(url, MAX_DESCRIPTION)?;
    let v: Value = serde_json::from_slice(&bytes).map_err(|_| "the answer isn't JSON: is this an ArcGIS portal or service?".to_string())?;
    match v.get("error").filter(|e| e.is_object()) {
        Some(e) => {
            let code = e.get("code").and_then(Value::as_i64).unwrap_or_default();
            let said: Option<String> = e.get("message").and_then(Value::as_str).map(|m| m.chars().take(300).collect());
            if matches!(code, 401 | 403 | 498 | 499) {
                // Its own reason too: a cancelled subscription is refused as a private item is.
                let said = said.map(|m| format!(" (it answered: {m})")).unwrap_or_default();
                return Err(format!("it isn't public: RustGIS asks for it without a login; save it as a file and import that{said}"));
            }
            Err(said.unwrap_or_else(|| "the service answered an error".to_string()))
        }
        None => Ok(v),
    }
}

/// The most pictures fetched for one document, and the most bytes of one.
const MAX_PICTURES: usize = 200;
const MAX_PICTURE: usize = 1 << 20;

/// A web map or service's layer whose picture symbols name their images by address alone, with
/// those images in it, as ArcGIS's own viewers fetch them: `None` where it has none. One that
/// can't be fetched is left as it is, which the reader says.
pub(super) fn with_pictures(bytes: &[u8]) -> Result<Option<Vec<u8>>, String> {
    with_pictures_from(bytes, &mut |url| get(url, MAX_PICTURE))
}

fn with_pictures_from(bytes: &[u8], fetch: &mut dyn FnMut(&str) -> Result<Vec<u8>, String>) -> Result<Option<Vec<u8>>, String> {
    let holds = |what: &[u8]| bytes.windows(what.len()).any(|w| w == what);
    if !(holds(b"esriPMS") || holds(b"esriPFS")) {
        return Ok(None);
    }
    let Ok(mut doc) = serde_json::from_slice::<Value>(bytes) else { return Ok(None) };
    let mut known: HashMap<String, Option<String>> = HashMap::new();
    let mut found = false;
    let mut waiting = vec![&mut doc];
    while let Some(v) = waiting.pop() {
        let o = match v {
            Value::Array(a) => {
                waiting.extend(a);
                continue;
            }
            Value::Object(o) => o,
            _ => continue,
        };
        let of = |k: &str| o.get(k).and_then(Value::as_str).unwrap_or_default();
        let web = ["http://", "https://"].iter().any(|p| of("url").starts_with(p));
        if matches!(of("type"), "esriPMS" | "esriPFS") && of("imageData").is_empty() && web {
            let url = of("url").to_string();
            if !known.contains_key(&url) && known.len() < MAX_PICTURES {
                rustgis_data::progress::check().map_err(|e| e.to_string())?;
                let image = fetch(&url).ok().filter(|b| !b.is_empty());
                known.insert(url.clone(), image.map(|b| STANDARD.encode(b)));
            }
            if let Some(Some(data)) = known.get(&url) {
                o.insert("imageData".into(), Value::String(data.clone()));
                found = true;
            }
        }
        waiting.extend(o.values_mut());
    }
    rustgis_data::progress::check().map_err(|e| e.to_string())?;
    if !found {
        return Ok(None);
    }
    serde_json::to_vec(&doc).map(Some).map_err(|e| e.to_string())
}

/// Fetches the document `text` names.
pub(super) fn fetch(text: &str) -> Result<Fetched, String> {
    match address(text)? {
        Address::Item { portal, id } => {
            let item = get_json(&format!("{portal}/sharing/rest/content/items/{id}?f=json"))?;
            self::item(&portal, &item)
        }
        Address::Group { .. } => Err("this is a group of items: project.convertArcgis converts all it holds".into()),
        Address::Service(url) => service(&url, None),
        Address::File(url) => {
            let name = url.split(['?', '#']).next().and_then(|u| u.rsplit('/').next()).unwrap_or_default().to_string();
            Ok(Fetched { bytes: get(&url, usize::try_from(MAX_FILE).unwrap_or(usize::MAX))?, name })
        }
    }
}

/// The address of an item's page.
pub(super) fn item_page(portal: &str, id: &str) -> String {
    format!("{portal}/home/item.html?id={id}")
}

/// The kinds of item read here, as a portal names them.
pub(super) const ITEM_TYPES: [&str; 13] = [
    "Web Map",
    "Web Scene",
    "Feature Collection",
    "Map Service",
    "Feature Service",
    "Pro Map",
    "Layer",
    "Layout",
    "Project Package",
    "Map Package",
    "Layer Package",
    "Pro Project",
    "Layer File",
];

/// The document of a portal's `item`, as the portal describes it.
pub(super) fn item(portal: &str, item: &Value) -> Result<Fetched, String> {
    let of = |k: &str| item.get(k).and_then(Value::as_str).unwrap_or_default();
    let (id, title, kind) = (of("id"), of("title"), of("type"));
    if !is_id(id) {
        return Err("the portal's answer names no item".into());
    }
    match kind {
        "Map Service" | "Feature Service" if !of("url").is_empty() => service(of("url").trim_end_matches('/'), Some(title)),
        "Web Map" | "Web Scene" | "Feature Collection" => {
            let mut v = get_json(&format!("{portal}/sharing/rest/content/items/{id}/data?f=json"))?;
            if let Some(o) = v.as_object_mut() {
                o.insert("title".into(), json!(title));
            }
            Ok(Fetched { bytes: v.to_string().into_bytes(), name: title.to_string() })
        }
        k if ITEM_TYPES.contains(&k) => {
            let bytes = get(&format!("{portal}/sharing/rest/content/items/{id}/data"), usize::try_from(MAX_FILE).unwrap_or(usize::MAX))?;
            let name = if of("name").is_empty() { title } else { of("name") };
            Ok(Fetched { bytes, name: name.to_string() })
        }
        k => Err(format!("an item of the kind {:?} holds no map RustGIS imports", k.chars().take(60).collect::<String>())),
    }
}

/// A service's layers, or one layer, with the address they are at.
fn service(url: &str, title: Option<&str>) -> Result<Fetched, String> {
    let one = url.rsplit('/').next().is_some_and(|t| !t.is_empty() && t.bytes().all(|c| c.is_ascii_digit()));
    let mut v = get_json(&if one { format!("{url}?f=json") } else { format!("{url}/layers?f=json") })?;
    // `…/rest/services/Folder/Name/MapServer`
    let own = || url.split("/rest/services/").nth(1).and_then(|t| t.split('/').rev().nth(1)).unwrap_or_default().replace('_', " ");
    let name = title.map(str::to_string).filter(|t| !t.trim().is_empty()).unwrap_or_else(own);
    if let Some(o) = v.as_object_mut() {
        o.insert("url".into(), json!(url));
    }
    Ok(Fetched { bytes: v.to_string().into_bytes(), name })
}

/// A folder of its own among the temporary ones, removed with what it holds when dropped.
pub(super) struct Scratch(pub std::path::PathBuf);

impl Scratch {
    pub(super) fn new() -> Result<Self, String> {
        let mut b = [0u8; 8];
        getrandom::fill(&mut b).map_err(|e| format!("no random numbers for a temporary folder: {e}"))?;
        let random: String = b.iter().map(|x| format!("{x:02x}")).collect();
        let dir = std::env::temp_dir().join(format!("rustgis-arcgis-{}-{random}", std::process::id()));
        #[cfg_attr(not(unix), expect(unused_mut, reason = "the folder's mode is set on Unix only"))]
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder.create(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        Ok(Scratch(dir))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The most items of a group or search looked at.
pub(super) const MAX_ITEMS: usize = 10_000;

/// The items a group holds, as the portal describes each (public ones), and how many it says
/// there are.
pub(super) fn group(portal: &str, id: &str) -> Result<(Vec<Value>, usize), String> {
    let mut items = Vec::new();
    let (mut start, mut total) = (1i64, 0usize);
    while items.len() < MAX_ITEMS {
        let mut page = get_json(&format!("{portal}/sharing/rest/content/groups/{id}/search?f=json&num=100&start={start}"))?;
        total = page.get("total").and_then(Value::as_u64).and_then(|n| usize::try_from(n).ok()).unwrap_or(total);
        let next = page.get("nextStart").and_then(Value::as_i64).unwrap_or(-1);
        if let Some(Value::Array(a)) = page.get_mut("results").map(Value::take) {
            items.extend(a);
        }
        if next <= start {
            break;
        }
        start = next;
    }
    items.truncate(MAX_ITEMS);
    let total = total.max(items.len());
    Ok((items, total))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pictures_named_by_address_are_brought_in() {
        let doc = serde_json::json!({"a": [
            {"type": "esriPMS", "url": "https://example.com/pin.png"}, {"type": "esriPMS", "url": "https://example.com/pin.png"},
            {"type": "esriPMS", "url": "https://example.com/gone.png"}, {"type": "esriPMS", "url": "0a1b", "imageData": "x"}]});
        let mut asked = Vec::new();
        let mut fetch = |url: &str| {
            asked.push(url.to_string());
            if url.contains("pin") { Ok(vec![1, 2, 3]) } else { Err("gone".to_string()) }
        };
        let out = with_pictures_from(&serde_json::to_vec(&doc).unwrap(), &mut fetch).unwrap().unwrap();
        let out: Value = serde_json::from_slice(&out).unwrap();
        let data: Vec<_> = (0..4).map(|i| out["a"][i]["imageData"].as_str()).collect();
        assert_eq!(data, [Some("AQID"), Some("AQID"), None, Some("x")]);
        assert_eq!(asked.len(), 2);
        assert_eq!(with_pictures_from(b"{}", &mut |_| Err(String::new())), Ok(None));
    }

    #[test]
    fn addresses_are_told_apart() {
        let id = "0123456789abcdef0123456789abcdef";
        let item = |portal: &str| Address::Item { portal: portal.into(), id: id.into() };
        assert_eq!(address(id).unwrap(), item(ONLINE));
        assert_eq!(address(&format!("https://maps.e.org/portal/home/item.html?id={id}")).unwrap(), item("https://maps.e.org/portal"));
        assert_eq!(address(&format!("https://e.org/home/webmap/viewer.html?webmap={id}&extent=1")).unwrap(), item("https://e.org"));
        assert_eq!(address(&format!("https://e.org/apps/mapviewer/index.html?webmap={id}")).unwrap(), item("https://e.org"));
        assert_eq!(address(&format!("https://e.org/sharing/rest/content/items/{id}/data")).unwrap(), item("https://e.org"));
        let group = Address::Group { portal: "https://e.org".into(), id: id.into() };
        assert_eq!(address(&format!("https://e.org/home/group.html?id={id}#overview")).unwrap(), group);
        let service = "https://e.org/arcgis/rest/services/A/B/MapServer";
        assert_eq!(address(&format!("{service}/3?f=json")).unwrap(), Address::Service(format!("{service}/3")));
        assert_eq!(address(&format!("{service}/layers?f=pjson")).unwrap(), Address::Service(service.into()));
        assert_eq!(address("https://e.org/x/roads.lyrx").unwrap(), Address::File("https://e.org/x/roads.lyrx".into()));
        assert!(address("roads.lyrx").is_err());
    }
}
