//! Data connections (`CIMStandardDataConnection`, `CIMFeatureDatasetDataConnection`,
//! `CIMAGSServiceConnection`, …) as the [`Source`] the engine adds a layer from.

use serde_json::Value;

use super::{Ctx, NoteKind, Source, kind, strs};
use crate::qgis::WebOptions;
use rustgis_data::loss::LossCode;

/// The deepest a join's tables nest before the rest is left out.
const MAX_JOINS: usize = 8;
/// The deepest a layer's parts nest where its fields' names are looked for (a file nests less).
const MAX_NESTED: usize = 64;

/// Where a layer's data is, and what its connection sets besides.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Connection {
    pub source: Source,
    /// The `WHERE` clause of a query layer, besides the layer's own definition query.
    pub filter: Option<String>,
}

impl Connection {
    fn of(source: Source) -> Connection {
        Connection { source, filter: None }
    }

    fn other(provider: impl Into<String>) -> Connection {
        Connection::of(Source::Other { provider: provider.into() })
    }
}

pub(super) fn read(connection: &Value, ctx: &mut Ctx) -> Connection {
    let mut v = connection;
    // A join: the layer is its source table's rows.
    for _ in 0..MAX_JOINS {
        if kind(v) != "CIMRelQueryTableDataConnection" {
            break;
        }
        ctx.seen(v);
        if let Some(to) = v.get("destinationTable") {
            seen_whole(to, ctx);
            let name = strs(to, "dataset").unwrap_or("another table");
            ctx.dropped(LossCode::DroppedArcgisSetting, format!("its join to {name}: the layer has its own fields only"));
        }
        let Some(from) = v.get("sourceTable") else { break };
        v = from;
    }
    ctx.seen(v);
    if let Some(server) = v.get("serverConnection") {
        ctx.seen(server);
    }
    match kind(v) {
        "CIMStandardDataConnection" | "CIMFeatureDatasetDataConnection" | "CIMTableQueryNameDataConnection" => {
            standard(v, strs(v, "dataset").or_else(|| strs(v, "tables")).unwrap_or_default(), ctx)
        }
        "CIMSqlQueryDataConnection" => {
            let query = strs(v, "sqlQuery").unwrap_or_default();
            let (table, filter) = match simple_query(query) {
                Some((table, filter)) => (table, filter),
                None => {
                    if !query.trim().is_empty() {
                        ctx.approximated(LossCode::ApproximatedArcgisRenderer, "its SQL query, read as the whole table it is made from");
                    }
                    (strs(v, "dataset").unwrap_or_default(), None)
                }
            };
            Connection { filter: filter.map(str::to_string), ..standard(v, table, ctx) }
        }
        "CIMXYEventDataConnection" => {
            let Some(table) = v.get("xYEventTableDataConnection") else { return Connection::other("XY event") };
            let at = read_table(table, ctx);
            let path = match at.source {
                Source::File { path, .. } | Source::Csv { path, .. } => path,
                other => return Connection::of(other),
            };
            let crs = v.get("spatialReference").and_then(|r| super::structure::reference(r).crs);
            let field = |k: &str| strs(v, k).map(str::to_string);
            Connection::of(Source::Csv { path, x: field("xFieldName"), y: field("yFieldName"), wkt: None, crs })
        }
        "CIMAGSServiceConnection" => Connection::of(map_service(v)),
        "CIMStandardServiceConnection" => {
            let url = strs(v, "url").unwrap_or_default();
            if url.contains("{col}") || url.contains("{x}") {
                let url = url.replace("{level}", "{z}").replace("{col}", "{x}").replace("{row}", "{y}").replace("{subDomain}", "{s}");
                Connection::of(Source::Xyz { url, zmin: None, zmax: None, vector: false, style: None })
            } else {
                Connection::of(service(url, None))
            }
        }
        "CIMVectorTileDataConnection" | "CIMOGCAPIServiceConnection" => {
            let url = strs(v, "uRI").or_else(|| strs(v, "url")).unwrap_or_default();
            match url.to_ascii_lowercase().find("/vectortileserver") {
                Some(i) => {
                    let url = url.get(..i + "/vectortileserver".len()).unwrap_or(url).to_string();
                    let options = WebOptions::default();
                    Connection::of(Source::ArcGis { url, layer: "style".into(), features: false, style: false, options })
                }
                None if url.contains("://") => Connection::of(Source::MapStyle { url: url.to_string() }),
                None if url.to_ascii_lowercase().ends_with(".vtpk") => Connection::other("vector tile package"),
                None => Connection::other("vector tile"),
            }
        }
        k @ ("CIMWMSServiceConnection" | "CIMWMTSServiceConnection" | "CIMWFSServiceConnection" | "CIMWCSServiceConnection") => {
            let server = v.get("serverConnection").and_then(|s| strs(s, "url")).or_else(|| strs(v, "url")).unwrap_or_default();
            // The service's address: what it is asked for is worked out again.
            let url = server.split('?').next().unwrap_or_default().to_string();
            let layer = strs(v, "layerName").or_else(|| strs(v, "coverageName")).unwrap_or_default().to_string();
            let options = WebOptions::default();
            Connection::of(match k {
                "CIMWFSServiceConnection" => Source::Wfs { url, layer, ogc_api: false, filter: None, options },
                "CIMWCSServiceConnection" => Source::Wcs { url, coverage: layer, options },
                _ => Source::Wms { url, layer, crs: None, wmts: k == "CIMWMTSServiceConnection", options },
            })
        }
        k if k.starts_with("CIMKnowledgeGraph") => Connection::other("knowledge graph"),
        "" => Connection::other("unnamed"),
        k => Connection::other(k.strip_prefix("CIM").unwrap_or(k).trim_end_matches("DataConnection").to_string()),
    }
}

/// The tables whose rows a layer or table is made of, each its data's source: a join's first.
fn first_table(connection: &Value) -> Option<&str> {
    let mut v = connection;
    for _ in 0..MAX_JOINS {
        if kind(v) != "CIMRelQueryTableDataConnection" {
            break;
        }
        v = v.get("sourceTable")?;
    }
    strs(v, "dataset")
}

/// Names the fields of a joined layer's own table as that table does: a join calls each
/// `table.field` in the layer's symbols, labels, queries and expressions, and the layer here has
/// its own fields only.
pub(super) fn unjoin(part: &mut Value) {
    let table = part.get("featureTable").unwrap_or(part);
    let Some(connection) = table.get("dataConnection").filter(|c| kind(c) == "CIMRelQueryTableDataConnection") else { return };
    let Some(name) = first_table(connection).filter(|n| !n.trim().is_empty()) else { return };
    // `database.owner.roads` is also `roads`; a file's ending isn't part of its fields' names.
    let ends = [".shp", ".dbf", ".csv", ".txt"];
    let name = ends.iter().find_map(|e| ending(name, e)).unwrap_or(name);
    let mut prefixes = vec![format!("{name}.")];
    if let Some((_, last)) = name.rsplit_once('.') {
        prefixes.push(format!("{last}."));
    }
    if let Some(o) = part.as_object_mut() {
        o.iter_mut().filter(|(k, _)| !matches!(k.as_str(), "dataConnection" | "name" | "uRI" | "description")).for_each(|(_, v)| {
            strip_names(v, &prefixes, 0);
        });
    }
}

/// `name` without `end`, in any case, when it ends so.
fn ending<'n>(name: &'n str, end: &str) -> Option<&'n str> {
    let at = name.len().checked_sub(end.len())?;
    name.get(at..).filter(|e| e.eq_ignore_ascii_case(end)).and(name.get(..at))
}

/// Takes `prefixes` off the names in every text of `v`, outside its connections.
fn strip_names(v: &mut Value, prefixes: &[String], depth: usize) {
    if depth > MAX_NESTED {
        return;
    }
    match v {
        Value::String(t) => {
            for p in prefixes {
                if let Some(new) = without_prefix(t, p) {
                    *t = new;
                }
            }
        }
        Value::Array(a) => a.iter_mut().for_each(|v| strip_names(v, prefixes, depth + 1)),
        Value::Object(o) => o
            .iter_mut()
            .filter(|(k, _)| !matches!(k.as_str(), "dataConnection" | "type" | "url" | "text" | "label" | "alias"))
            .for_each(|(_, v)| strip_names(v, prefixes, depth + 1)),
        _ => {}
    }
}

/// `text` without `prefix` (any case) where it starts a name; `None` when it is nowhere.
fn without_prefix(text: &str, prefix: &str) -> Option<String> {
    let word = |c: char| c.is_alphanumeric() || c == '_';
    let mut out = String::new();
    let (mut rest, mut before) = (text, None::<char>);
    let mut found = false;
    while let Some(c) = rest.chars().next() {
        let starts = before.is_none_or(|b| !word(b) && b != '.' && b != '$');
        if starts
            && let Some(after) = rest.get(..prefix.len()).filter(|p| p.eq_ignore_ascii_case(prefix)).and(rest.get(prefix.len()..))
            && after.starts_with(word)
        {
            found = true;
            rest = after;
            before = Some('.');
            // (The name itself follows: it isn't a prefix again.)
            continue;
        }
        out.push(c);
        before = Some(c);
        rest = rest.get(c.len_utf8()..).unwrap_or_default();
    }
    found.then_some(out)
}

/// The table an XY event layer's points are read from.
fn read_table(v: &Value, ctx: &mut Ctx) -> Connection {
    ctx.seen(v);
    standard(v, strs(v, "dataset").unwrap_or_default(), ctx)
}

/// Marks a connection left out with what holds it, which is noted already.
fn seen_whole(v: &Value, ctx: &mut Ctx) {
    ctx.seen(v);
}

/// A workspace (`DATABASE=…`, `URL=…`, a server) and the dataset in it.
fn standard(v: &Value, dataset: &str, ctx: &mut Ctx) -> Connection {
    let text = strs(v, "workspaceConnectionString").unwrap_or_default();
    let settings = settings(text);
    let get = |k: &str| settings.iter().find(|(n, _)| n.eq_ignore_ascii_case(k)).map(|(_, v)| *v).filter(|v| !v.is_empty());
    let folder = get("DATABASE").map(|d| path(d, &ctx.dir));
    // `main.%roads`, `main."my roads"`: a table of a GeoPackage as a query layer names it.
    let table = dataset.rsplit_once('%').map_or(dataset, |(_, t)| t);
    let factory = strs(v, "workspaceFactory").unwrap_or_default();
    let file = |path: String, layer: Option<&str>| {
        Connection::of(Source::File { path, layer: layer.map(str::to_string), subset: None, ignored: Vec::new() })
    };
    match (factory, folder) {
        (
            "Shapefile" | "ArcInfo" | "Raster" | "Cad" | "DelimitedTextFile" | "NetCDF" | "Las" | "LASDataset" | "FileSystem",
            Some(folder),
        ) => {
            // A table beside the shapefiles is a `.dbf`, named with its extension or not.
            let extension = match factory {
                "Shapefile" if strs(v, "datasetType") == Some("esriDTTable") => ".dbf",
                "Shapefile" => ".shp",
                _ => "",
            };
            let has = dataset
                .rsplit_once('.')
                .is_some_and(|(_, e)| ["shp", "dbf", "txt", "csv", "tab"].iter().any(|k| e.eq_ignore_ascii_case(k)));
            // A drawing's class within its file (`plan.dwg\Polyline`).
            let dataset = dataset.replace('\\', "/");
            let (name, layer) = match dataset.split_once('/') {
                Some((name, class)) if factory == "Cad" => (name.to_string(), Some(class.to_string())),
                _ => (dataset, None),
            };
            let name = if has || extension.is_empty() { name } else { format!("{name}{extension}") };
            let folder = folder.trim_end_matches('/');
            // Some connections name the file itself as their workspace.
            let whole = if name.is_empty() || folder.to_lowercase().ends_with(&format!("/{}", name.to_lowercase())) {
                folder.to_string()
            } else {
                format!("{folder}/{name}")
            };
            file(whole, layer.as_deref())
        }
        ("FileGDB" | "Access" | "AccessGDB", Some(gdb)) => file(gdb, Some(dataset)),
        ("Sql" | "SQLite", Some(db)) => {
            let table = table.strip_prefix("main.").unwrap_or(table).trim_matches('"');
            file(db, Some(table))
        }
        // A workbook's sheet (`Sheet1$`).
        ("Excel", Some(book)) => {
            let sheet = dataset.trim_matches('\'').trim_end_matches('$');
            file(book, Some(sheet))
        }
        ("FeatureService", _) => match get("URL") {
            Some(url) => Connection::of(service(url, Some(dataset))),
            None => Connection::other("feature service"),
        },
        ("InMemoryDB" | "InMemory", _) => Connection::other("in-memory"),
        ("SDE" | "Sql" | "SQLite", _) => database(&get, dataset, &settings),
        ("", Some(path)) => file(path, Some(dataset).filter(|d| !d.is_empty())),
        ("", None) => Connection::other("unnamed"),
        (other, _) => Connection::other(other.to_string()),
    }
}

/// A table of an enterprise geodatabase or database, by the servers RustGIS connects to. Of its
/// login, only the user's name is kept: never a password, encrypted or not.
fn database<'a>(get: &impl Fn(&str) -> Option<&'a str>, table: &str, settings: &[(&str, &str)]) -> Connection {
    let instance = get("INSTANCE").unwrap_or_default();
    // `sde:postgresql:host`, `sde:sqlserver:host\name`.
    let mut parts = instance.splitn(3, ':');
    let (_, from_instance, server) = (parts.next(), parts.next().unwrap_or_default(), parts.next());
    let client = get("DBCLIENT").unwrap_or(from_instance).to_ascii_lowercase();
    let host = get("DB_CONNECTION_PROPERTIES").or(server).or_else(|| get("SERVER")).unwrap_or_default();
    let (host, port) = host.split_once(',').map_or((host, None), |(h, p)| (h, Some(p)));
    if host.is_empty() || !matches!(client.as_str(), "postgresql" | "sqlserver") {
        let what = if client.is_empty() { "enterprise geodatabase".to_string() } else { format!("{client} enterprise geodatabase") };
        return Connection::other(what);
    }
    let mut connection = Vec::new();
    for (key, value) in [("host", Some(host)), ("port", port), ("dbname", get("DATABASE")), ("user", get("USER"))] {
        if let Some(value) = value.map(str::trim).filter(|v| !v.is_empty()) {
            let plain =
                !value.contains(|c: char| c.is_whitespace() || c == '\'' || c == '\\') || client == "sqlserver" && !value.contains('\'');
            let value = if plain { value.to_string() } else { format!("'{}'", value.replace('\\', "\\\\").replace('\'', "\\'")) };
            connection.push(format!("{key}={value}"));
        }
    }
    let connection = connection.join(" ");
    // `database.schema.table`: the connection names the database already.
    let table = match (table.splitn(3, '.').collect::<Vec<_>>().as_slice(), get("DATABASE")) {
        ([db, schema, t], Some(d)) if db.eq_ignore_ascii_case(d) => format!("{schema}.{t}"),
        _ => table.to_string(),
    };
    // A versioned geodatabase shows one version's rows: named, as a connection keeps none.
    let dropped = settings
        .iter()
        .filter(|(k, v)| k.eq_ignore_ascii_case("VERSION") && !v.is_empty() && !v.eq_ignore_ascii_case("sde.DEFAULT"))
        .map(|(k, _)| k.to_ascii_lowercase())
        .take(1)
        .collect();
    Connection::of(if client == "postgresql" {
        Source::Postgres { connection, table, dropped }
    } else {
        Source::SqlServer { connection, table, dropped }
    })
}

/// A connection string's settings (`KEY=value;KEY="a;b"`), as they are written.
fn settings(text: &str) -> Vec<(&str, &str)> {
    let mut out = Vec::new();
    let mut rest = text;
    while !rest.is_empty() && out.len() < 64 {
        let Some((key, after)) = rest.split_once('=') else { break };
        let (value, next) = match after.strip_prefix('"').and_then(|q| q.split_once('"')) {
            Some((value, next)) => (value, next.trim_start_matches(';')),
            None => after.split_once(';').unwrap_or((after, "")),
        };
        out.push((key.trim(), value.trim()));
        rest = next;
    }
    out
}

/// A path as ArcGIS writes it (Windows, often relative to the document), from `dir`.
pub(super) fn path(text: &str, dir: &str) -> String {
    let text = text.trim();
    let share = text.starts_with("\\\\");
    let mut p = text.replace('\\', "/");
    if share || crate::paths::is_absolute_local(&p) || p.contains("://") {
        return p;
    }
    while let Some(rest) = p.strip_prefix("./") {
        p = rest.to_string();
    }
    if p == "." {
        p.clear();
    }
    if dir.is_empty() || dir == "." {
        return if p.is_empty() { ".".into() } else { p };
    }
    // Resolved here, as `..` past a folder that isn't there finds nothing on Linux.
    crate::paths::resolve(dir, &p).unwrap_or_else(|| format!("{}/{p}", dir.trim_end_matches('/')))
}

/// A `SELECT … FROM table [WHERE clause]` of one table: its name and clause.
fn simple_query(query: &str) -> Option<(&str, Option<&str>)> {
    let lower = query.to_ascii_lowercase();
    if lower.len() != query.len() || !lower.trim_start().starts_with("select ") {
        return None;
    }
    let from = lower.find(" from ")? + " from ".len();
    let rest = query.get(from..)?.trim_start();
    let end = match rest.strip_prefix('"') {
        Some(q) => q.find('"')? + 2,
        None => {
            // `main."my roads"`
            match rest.find('"').filter(|&i| rest.get(..i).is_some_and(|s| s.ends_with('.') && !s.contains(char::is_whitespace))) {
                Some(i) => i + 2 + rest.get(i + 1..)?.find('"')?,
                None => rest.find(char::is_whitespace).unwrap_or(rest.len()),
            }
        }
    };
    let (table, after) = (rest.get(..end)?, rest.get(end..)?.trim());
    if after.is_empty() {
        return Some((table, None));
    }
    let clause = after.get(..6).filter(|w| w.eq_ignore_ascii_case("where ")).and(after.get(6..))?;
    let words = clause.to_ascii_lowercase();
    if [" group by ", " order by ", " limit ", " union ", ";"].iter().any(|w| words.contains(w)) {
        return None;
    }
    Some((table, Some(clause.trim())))
}

/// An ArcGIS service a layer draws whole (`CIMAGSServiceConnection`), by its REST address.
fn map_service(v: &Value) -> Source {
    let url = strs(v, "url").unwrap_or_default();
    if url.to_ascii_lowercase().contains("/rest/") {
        return service(url, None);
    }
    // The server's address (`…/arcgis/services`) and the service's name in it.
    let server = v.get("serverConnection").and_then(|s| strs(s, "url")).unwrap_or(url);
    let base = server.trim_end_matches('/');
    let base = base.strip_suffix("/services").unwrap_or(base);
    match (strs(v, "objectName"), strs(v, "objectType")) {
        (Some(name), Some(what)) if !base.is_empty() => service(&format!("{base}/rest/services/{name}/{what}"), None),
        _ => service(url, None),
    }
}

/// A service by its address and, of a feature service, the layer in it.
fn service(url: &str, dataset: Option<&str>) -> Source {
    let url = url.split('?').next().unwrap_or_default().trim_end_matches('/');
    let lower = url.to_ascii_lowercase();
    let options = WebOptions::default();
    for (server, whole) in [("/featureserver", "0"), ("/mapserver", "map"), ("/imageserver", "image"), ("/vectortileserver", "style")] {
        let Some(at) = lower.find(server) else { continue };
        let end = at + server.len();
        let (base, rest) = (url.get(..end).unwrap_or(url), url.get(end..).unwrap_or_default().trim_matches('/'));
        let number = |t: &str| {
            let digits: String = t.trim_start_matches('L').chars().take_while(char::is_ascii_digit).collect();
            (!digits.is_empty()).then_some(digits)
        };
        // A feature layer of either kind of service, by its number.
        let id = dataset.and_then(number).or_else(|| number(rest));
        let features = dataset.is_some() || (server == "/featureserver");
        let layer = match id {
            Some(id) if features => id,
            Some(id) if server == "/mapserver" => format!("map:{id}"),
            _ => whole.to_string(),
        };
        return Source::ArcGis { url: base.to_string(), layer, features, style: false, options };
    }
    Source::Other { provider: if url.is_empty() { "unnamed service".into() } else { "service".into() } }
}

/// Esri's SQL as RustGIS's `WHERE` language takes it: a field in brackets in double quotes, a
/// date literal's keyword (`date '2024-01-31'`) and a national text's `N` left out. Quoted text is
/// never changed.
pub(super) fn to_sql(clause: &str) -> String {
    let mut out = String::with_capacity(clause.len());
    let mut rest = clause;
    // Whether the character before ends a word, so a keyword may start.
    let mut apart = true;
    while let Some(c) = rest.chars().next() {
        if c == '\'' || c == '"' {
            let end = rest.get(1..).and_then(|r| r.find(c)).map_or(rest.len(), |i| i + 2);
            out.push_str(rest.get(..end).unwrap_or(rest));
            rest = rest.get(end..).unwrap_or_default();
            apart = false;
            continue;
        }
        if c == '['
            && let Some((name, after)) = rest.get(1..).and_then(|r| r.split_once(']'))
            && !name.contains(['"', '\''])
        {
            out.push('"');
            out.push_str(name);
            out.push('"');
            rest = after;
            apart = false;
            continue;
        }
        if apart {
            let skip = ["timestamp", "date", "n"].iter().find_map(|word| {
                let after = rest.get(..word.len()).filter(|w| w.eq_ignore_ascii_case(word)).and(rest.get(word.len()..))?;
                let text = if *word == "n" { after } else { after.trim_start() };
                text.starts_with('\'').then(|| rest.len() - text.len())
            });
            if let Some(n) = skip {
                rest = rest.get(n..).unwrap_or_default();
                continue;
            }
        }
        out.push(c);
        apart = !(c.is_alphanumeric() || c == '_');
        rest = rest.get(c.len_utf8()..).unwrap_or_default();
    }
    out
}

/// Says a connection's secrets are never carried over; used by the notes of a layer whose login
/// the document holds.
pub(super) fn note_login(connection: &Value, ctx: &mut Ctx) {
    let text = strs(connection, "workspaceConnectionString").unwrap_or_default();
    if settings(text).iter().any(|(k, v)| k.to_ascii_uppercase().contains("PASSWORD") && !v.is_empty()) {
        ctx.lost(NoteKind::Skipped, LossCode::DroppedArcgisSetting, "its connection's saved password");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::qgis::Report;
    use serde_json::json;

    fn at(v: Value) -> (Connection, Report) {
        let (mut report, mut images) = (Report::default(), |_: &str, _: Option<&crate::qgis::SvgColours>| Err(("unused", false)));
        let mut ctx = Ctx::new("/data/project", &mut images, &mut report);
        let c = read(&v, &mut ctx);
        (c, report)
    }

    fn standard_at(factory: &str, text: &str, dataset: &str) -> Source {
        at(json!({"type": "CIMStandardDataConnection", "workspaceFactory": factory, "workspaceConnectionString": text, "dataset": dataset}))
            .0
            .source
    }

    fn file(path: &str, layer: Option<&str>) -> Source {
        Source::File { path: path.into(), layer: layer.map(str::to_string), subset: None, ignored: vec![] }
    }

    #[test]
    fn files_are_found_from_the_documents_folder() {
        assert_eq!(standard_at("FileGDB", "DATABASE=..\\base.gdb", "roads"), file("/data/base.gdb", Some("roads")));
        assert_eq!(standard_at("Shapefile", "DATABASE=.", "towns"), file("/data/project/towns.shp", None));
        assert_eq!(standard_at("Shapefile", "DATABASE=.\\shp", "towns.shp"), file("/data/project/shp/towns.shp", None));
        assert_eq!(standard_at("Raster", "DATABASE=C:\\img\\", "dem.tif"), file("C:/img/dem.tif", None));
        assert_eq!(
            standard_at("Sql", "AUTHENTICATION_MODE=OSA;DATABASE=a.gpkg", "main.%\"my roads\""),
            file("/data/project/a.gpkg", Some("my roads"))
        );
        assert_eq!(standard_at("Excel", "DATABASE=.\\t.xlsx", "Sheet1$"), file("/data/project/t.xlsx", Some("Sheet1")));
    }

    #[test]
    fn services_are_found_by_their_address() {
        let Source::ArcGis { url, layer, features, .. } =
            standard_at("FeatureService", "URL=https://e.org/arcgis/rest/services/a/FeatureServer", "11")
        else {
            panic!()
        };
        assert_eq!((url.as_str(), layer.as_str(), features), ("https://e.org/arcgis/rest/services/a/FeatureServer", "11", true));
        let (c, _) = at(json!({"type": "CIMAGSServiceConnection", "objectName": "Base/Hill", "objectType": "MapServer",
            "serverConnection": {"type": "CIMInternetServerConnection", "url": "https://e.org/arcgis/services"}}));
        let Source::ArcGis { url, layer, features, .. } = c.source else { panic!() };
        assert_eq!((url.as_str(), layer.as_str(), features), ("https://e.org/arcgis/rest/services/Base/Hill/MapServer", "map", false));
        let (c, _) = at(json!({"type": "CIMStandardServiceConnection", "url": "https://t.org/{level}/{col}/{row}.png"}));
        assert!(matches!(c.source, Source::Xyz { url, .. } if url == "https://t.org/{z}/{x}/{y}.png"));
    }

    #[test]
    fn a_databases_password_is_never_kept() {
        let text = "ENCRYPTED_PASSWORD=00aa;SERVER=db;INSTANCE=sde:postgresql:db;DBCLIENT=postgresql;DB_CONNECTION_PROPERTIES=db,5433;DATABASE=gis;USER=me";
        let source = standard_at("SDE", text, "gis.public.roads");
        assert_eq!(
            source,
            Source::Postgres { connection: "host=db port=5433 dbname=gis user=me".into(), table: "public.roads".into(), dropped: vec![] }
        );
        assert!(matches!(standard_at("SDE", "", "x"), Source::Other { .. }));
    }

    #[test]
    fn a_query_layer_is_its_table_with_its_clause() {
        let q = |sql: &str| {
            at(json!({"type": "CIMSqlQueryDataConnection", "workspaceFactory": "Sql", "dataset": "main.%q",
                "workspaceConnectionString": "DATABASE=a.gpkg", "sqlQuery": sql}))
        };
        let (c, report) = q("select a,b from main.\"my roads\" where a > 1");
        assert_eq!((c.source, c.filter.as_deref()), (file("/data/project/a.gpkg", Some("my roads")), Some("a > 1")));
        assert!(report.notes.is_empty());
        let (c, report) = q("select a from t join u on t.a = u.a");
        assert_eq!((c.filter, report.notes.len()), (None, 1));
    }

    #[test]
    fn a_joined_layers_names_are_its_own_tables() {
        let join = json!({"type": "CIMRelQueryTableDataConnection",
            "sourceTable": {"type": "CIMStandardDataConnection", "dataset": "db.own.Roads"},
            "destinationTable": {"type": "CIMStandardDataConnection", "dataset": "Counts"}});
        let mut v = json!({"type": "CIMFeatureLayer", "name": "Roads.x",
            "featureTable": {"dataConnection": join, "definitionExpression": "Roads.CLASS = 'Roads.CLASS' AND db.own.Roads.N > 1"},
            "renderer": {"fields": ["ROADS.CLASS", "Counts.N", "OldRoads.N"]},
            "labelClasses": [{"expression": "$feature['Roads.NAME'] + [Roads.N]"}]});
        unjoin(&mut v);
        assert_eq!(v["name"], "Roads.x");
        // (A value written like a name goes with them.)
        assert_eq!(v["featureTable"]["definitionExpression"], "CLASS = 'CLASS' AND N > 1");
        assert_eq!(v["renderer"]["fields"], json!(["CLASS", "Counts.N", "OldRoads.N"]));
        assert_eq!(v["labelClasses"][0]["expression"], "$feature['NAME'] + [N]");
        assert_eq!(v["featureTable"]["dataConnection"]["sourceTable"]["dataset"], "db.own.Roads");
        // A layer of one table is left as it is.
        let mut plain = json!({"type": "CIMFeatureLayer", "featureTable": {"dataConnection":
            {"type": "CIMStandardDataConnection", "dataset": "Roads"}, "definitionExpression": "Roads.N > 1"}});
        let was = plain.clone();
        unjoin(&mut plain);
        assert_eq!(plain, was);
    }

    #[test]
    fn a_join_is_said_and_its_first_table_read() {
        let (c, report) = at(json!({"type": "CIMRelQueryTableDataConnection",
            "sourceTable": {"type": "CIMStandardDataConnection", "workspaceFactory": "FileGDB", "workspaceConnectionString": "DATABASE=a.gdb", "dataset": "t"},
            "destinationTable": {"type": "CIMStandardDataConnection", "dataset": "other"}}));
        assert_eq!(c.source, file("/data/project/a.gdb", Some("t")));
        assert_eq!(report.notes.iter().map(|n| n.loss).collect::<Vec<_>>(), [Some(LossCode::DroppedArcgisSetting)]);
    }

    #[test]
    fn esri_sql_reads_in_rustgis() {
        assert_eq!(to_sql("[POP] > 5 AND name = N'date ''x'''"), "\"POP\" > 5 AND name = 'date ''x'''");
        assert_eq!(to_sql("built >= date '2024-01-31' AND update = 'N''a'"), "built >= '2024-01-31' AND update = 'N''a'");
        assert_eq!(to_sql("\"a [b]\" = timestamp '2024-01-31 00:00:00'"), "\"a [b]\" = '2024-01-31 00:00:00'");
    }
}
