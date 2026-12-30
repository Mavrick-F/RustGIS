//! ArcGIS Pro layer and map documents. Independent implementation of the
//! Cartographic Information Model v2/v3 (https://github.com/Esri/cim-spec).
//! JSON and XML share the same borrowed view, type dispatch and coverage walk.
mod archive;
pub use archive::{ARCHIVE_TOO_LARGE, archive_limit, read_archive};
mod document;
mod labels;
pub use labels::Placements;
mod markers;
mod quiet;
mod raster;
mod renderer;
pub mod stylx;

use crate::qgis::{self, NoteKind, Project, ProjectGroup, ProjectLayer, Report, Source, Style};
use document::Item;
use rustgis_data::{GeometryType, loss::LossCode};
use std::collections::{HashMap, HashSet};

pub const MAX_BYTES: usize = 8 << 20;
pub const TOO_LARGE: &str = "ArcGIS Pro document exceeds the import limits. Export fewer layers in a separate file.";

pub fn is_file(name: &str) -> bool {
    name.rsplit_once('.')
        .is_some_and(|(_, e)| e.eq_ignore_ascii_case("lyrx") || e.eq_ignore_ascii_case("mapx") || e.eq_ignore_ascii_case("aprx"))
}

fn check() -> Result<(), String> {
    rustgis_data::progress::check().map_err(|e| e.to_string())
}

// Hand-selected type names from the CIM v2/v3 layer, rendering and popup
// specifications. These are the categories this reader distinguishes when
// an object is skipped, not a generated inventory of vendor types.
fn code(name: &str) -> LossCode {
    match name {
        "CIMPopupInfo" | "CIMPopupMediaInfo" => LossCode::DroppedArcgisPopup,
        "CIMExpressionInfo" | "CIMLabelClassExpressionEngine" => LossCode::DroppedArcgisExpression,
        "CIMFeatureLayer"
        | "CIMGroupLayer"
        | "CIMRasterLayer"
        | "CIMStandaloneTable"
        | "CIMStandardDataConnection"
        | "CIMFeatureDatasetDataConnection" => LossCode::DroppedArcgisLayer,
        "CIMSymbolReference"
        | "CIMSolidFill"
        | "CIMSolidStroke"
        | "CIMVectorMarker"
        | "CIMPictureMarker"
        | "CIMCharacterMarker"
        | "CIMSimpleRenderer"
        | "CIMUniqueValueRenderer"
        | "CIMClassBreaksRenderer" => LossCode::DroppedArcgisSymbol,
        _ => LossCode::DroppedArcgisSetting,
    }
}

/// Decoding and installed fonts belong to the renderer, supplied by the engine.
#[derive(Clone, Copy)]
pub struct Resources {
    pub image: fn(&str) -> Option<f32>,
    pub font: fn(&str) -> bool,
}

struct Coverage<'a> {
    reference_scale: bool,
    name: String,
    report: &'a mut Report,
    resources: Resources,
    placements: Placements,
}

impl Coverage<'_> {
    fn lost(&mut self, code: LossCode, what: &str) {
        let kind = if matches!(code, LossCode::ApproximatedArcgisSymbol | LossCode::ApproximatedArcgisLabel) {
            NoteKind::Approximated
        } else {
            NoteKind::Skipped
        };
        self.report.lost(&self.name, kind, code, what.chars().take(120).collect::<String>());
    }

    /// Count each object of an omitted array. A skipped object owns its
    /// children, except expressions and pop-ups which get their own counts.
    fn omitted(&mut self, key: &str, item: Item<'_>) {
        let mut pending = vec![(key, item, false)];
        while let Some((key, v, inside)) = pending.pop() {
            // The enclosing reader propagates cancellation at its next boundary.
            if rustgis_data::progress::check().is_err() {
                return;
            }
            if !v.present() {
                continue;
            }
            let name = v.kind();
            let what = if name.starts_with("CIM") { name } else { key };
            let expression = key.eq_ignore_ascii_case("expression") || key.eq_ignore_ascii_case("valueExpression");
            let loss = if key == "layer" && !inside {
                LossCode::DroppedArcgisLayer
            } else if expression {
                LossCode::DroppedArcgisExpression
            } else {
                code(what)
            };
            let array = v.array();
            if !array && (!inside || matches!(loss, LossCode::DroppedArcgisExpression | LossCode::DroppedArcgisPopup)) {
                self.lost(loss, what);
            }
            if loss == LossCode::DroppedArcgisExpression {
                continue;
            }
            for (k, child) in v.children() {
                pending.push((if array { key } else { k }, child, inside || !array));
            }
        }
    }
    fn rest(&mut self, item: Item<'_>, used: &[&str]) {
        for (k, v) in item.children() {
            if !self.reference_scale && k.eq_ignore_ascii_case("scaleSymbols") && item.kind().ends_with("Layer") {
                continue;
            }
            if k == "type" || used.iter().any(|s| s.eq_ignore_ascii_case(k)) || quiet::quiet(item, k, v) {
                continue;
            }
            // CIM v2/v3 layer and symbol properties. Ignore only explicit
            // settings equivalent to the imported layer's own defaults.
            match item.kind() {
                "CIMFeatureLayer" if k.eq_ignore_ascii_case("selectable") && v.is_true() => continue,
                "CIMFeatureLayer" | "CIMGroupLayer" if k.eq_ignore_ascii_case("refreshRate") && matches!(v.num(), Some(-1. | 0.)) => {
                    continue;
                }
                "CIMSymbolReference" if k.eq_ignore_ascii_case("minScale") || k.eq_ignore_ascii_case("maxScale") => {
                    if v.num() != Some(0.) && v.present() {
                        self.lost(LossCode::DroppedArcgisSymbol, k);
                    }
                }
                _ => self.omitted(k, v),
            }
        }
    }
}

fn address(s: &str) -> String {
    let s = s.trim().replace('\\', "/").to_ascii_lowercase();
    s.strip_prefix("cimpath=").unwrap_or(&s).trim_start_matches('/').into()
}

// Web Mercator aliases follow RustGIS's existing ArcGIS service reader
// (rustgis_data::ogc). High vendor WKIDs are not EPSG identifiers.
fn epsg(crs: Item<'_>) -> Option<u32> {
    ["latestWkid", "wkid"].into_iter().find_map(|key| {
        let n = crs.get(key).num()?;
        if n.fract() != 0. {
            return None;
        }
        match n as u32 {
            102100 | 102113 | 900913 => Some(3857),
            code @ 1..=99999 => Some(code),
            _ => None,
        }
    })
}

pub fn read(bytes: &[u8], dir: &str, report: &mut Report, resources: Resources) -> Result<(Project, crate::cim::Placements), String> {
    document::parse(bytes, |root| {
        let mut c = Coverage { reference_scale: false, name: "ArcGIS Pro".into(), report, resources, placements: Default::default() };
        let map = match root.kind() {
            "CIMLayerDocument" => root,
            "CIMMapDocument" => root.get("mapDefinition"),
            _ => return Err("Expected a CIMLayerDocument or CIMMapDocument".into()),
        };
        let version = root.get("version").text();
        if !version.is_empty() && !matches!(version.split('.').next(), Some("2" | "3")) {
            return Err("Unsupported ArcGIS Pro document version".into());
        }
        if !map.present() {
            return Err("Missing map definition".into());
        }
        let mut project = Project::default();
        let title = map.get("name").text();
        if title.len() > 256 {
            return Err(TOO_LARGE.into());
        }
        project.title = if title.is_empty() { "ArcGIS Pro".into() } else { title.into() };
        c.name.clone_from(&project.title);
        if root.kind() == "CIMMapDocument" {
            c.rest(root, &["version", "mapDefinition", "layerDefinitions"]);
            map_settings(map, &mut project, &mut c);
        } else {
            c.rest(root, &["name", "layers", "version", "layerDefinitions"])
        }
        let layers = root.list("layerDefinitions");
        if layers.len() > 512 {
            return Err(TOO_LARGE.into());
        }
        let mut defs = HashMap::new();
        let mut order = Vec::new();
        let mut members = HashSet::new();
        rustgis_data::progress::begin(layers.len());
        for (i, v) in layers.into_iter().enumerate() {
            check()?;
            let uri = v.get("uRI").text();
            if uri.len() > 4096 || v.get("name").text().len() > 256 {
                return Err(TOO_LARGE.into());
            }
            let id = if uri.is_empty() { format!("#{i}") } else { address(uri) };
            if defs.insert(id.clone(), v).is_some() {
                return Err("Duplicate ArcGIS Pro layer address".into());
            }
            rustgis_data::progress::step(1).map_err(|e| e.to_string())?;
            order.push(id);
            if v.kind() == "CIMGroupLayer" {
                members.extend(v.list("layers").iter().map(|v| address(v.text())));
            }
        }
        let mut top: Vec<_> = map.list("layers").iter().map(|v| address(v.text())).collect();
        if top.is_empty() && root.kind() == "CIMLayerDocument" {
            top = order.iter().filter(|id| !members.contains(*id)).cloned().collect();
        }
        // Remove on first visit, so cycles and repeated references cannot expand.
        let mut todo: Vec<_> = top.into_iter().rev().map(|id| (id, None, true, 0usize)).collect();
        while let Some((id, parent, shown, depth)) = todo.pop() {
            check()?;
            let Some(v) = defs.remove(&id) else {
                c.name.clone_from(&project.title);
                c.lost(LossCode::DroppedArcgisLayer, &id);
                continue;
            };
            add_layer(v, (id, parent, shown, depth), &mut todo, dir, &mut c, &mut project)?;
        }
        for id in order {
            check()?;
            if let Some(v) = defs.get(&id) {
                c.name = v.get("name").text().into();
                c.omitted("layer", *v);
            }
        }
        check()?;
        if project.layers.is_empty() {
            return Err("No supported layers in this ArcGIS Pro document".into());
        }
        Ok((project, c.placements))
    })
}

// CIMVectorLayers, CIMFieldDescription. Like edit.fieldAlias, retain
// the physical name and limit display names to 255 characters.
fn field_display(table: Item<'_>, c: &mut Coverage<'_>) -> Result<std::collections::BTreeMap<String, qgis::FieldDisplay>, String> {
    let mut fields = std::collections::BTreeMap::<String, qgis::FieldDisplay>::new();
    for d in table.list("fieldDescriptions") {
        check()?;
        let field = d.get("fieldName").text();
        let alias = d.get("alias").text().trim();
        let renamed = !alias.is_empty() && alias != field;
        let hidden = !d.get("visible").enabled();
        if hidden || renamed {
            if field.is_empty() || field.len() > 4096 {
                if renamed {
                    c.lost(LossCode::DroppedArcgisSetting, "field alias");
                }
                if hidden {
                    c.lost(LossCode::DroppedArcgisSetting, "hidden field");
                }
            } else {
                let display = fields.entry(field.to_ascii_lowercase()).or_default();
                display.hidden |= hidden;
                if renamed {
                    if alias.chars().nth(255).is_some() || display.alias.is_some() {
                        c.lost(LossCode::DroppedArcgisSetting, "field alias");
                    } else {
                        display.alias = Some(alias.into());
                    }
                }
            }
        }
        let format = d.get("numberFormat");
        if format.present() && !quiet::plain_number(format) {
            c.lost(LossCode::DroppedArcgisSetting, "field number format");
        }
        c.rest(d, &["fieldName", "alias", "visible", "numberFormat"]);
    }
    Ok(fields)
}

/// Missing data still leaves an editable layer, including on the web.
fn empty(render: Item<'_>) -> Source {
    let geometry = match render.get("symbol").get("symbol").kind() {
        "CIMPolygonSymbol" => GeometryType::Polygon,
        "CIMLineSymbol" => GeometryType::Polyline,
        _ => GeometryType::Point,
    };
    Source::Memory {
        geometry,
        crs: None,
        fields: vec![],
        as_text: Default::default(),
        cut: 0,
        unnamed: 0,
        taken: 0,
        zm: false,
        curved: None,
        unknown_geometry: None,
    }
}

/// Only local file workspaces. Never send a connection string to a provider
/// or include one in a notice (it can contain credentials).
fn connection(v: Item<'_>, dir: &str, raster: bool, c: &mut Coverage<'_>) -> Option<Source> {
    if cfg!(target_arch = "wasm32")
        || !matches!(v.kind(), "CIMStandardDataConnection" | "CIMFeatureDatasetDataConnection" | "DataConnection" | "")
    {
        return None;
    }
    // FileGDB resolves feature classes by their database-wide name. The
    // containing feature dataset is neither a path nor part of that name.
    if v.kind() == "CIMFeatureDatasetDataConnection" {
        c.rest(v, &["workspaceConnectionString", "workspaceFactory", "dataset", "datasetType", "featureDataset"]);
    } else {
        c.rest(v, &["workspaceConnectionString", "workspaceFactory", "dataset", "datasetType"]);
    }
    let mut database = "";
    for pair in v.get("workspaceConnectionString").text().split(';').filter(|s| !s.trim().is_empty()) {
        let (k, val) = pair.split_once('=')?;
        if !k.trim().eq_ignore_ascii_case("DATABASE") || !database.is_empty() {
            return None;
        }
        database = val.trim().trim_matches('"');
    }
    let dataset = v.get("dataset").text();
    if database.len() + dataset.len() > 4096 || dataset.contains(['/', '\\', ':']) || database.contains("://") {
        return None;
    }
    let mut path = database.replace('\\', "/");
    if path.starts_with("//") || path.contains('|') || dataset.contains('|') || qgis::is_drive_relative(&path) {
        return None;
    }
    if path.is_empty() || qgis::is_relative(&path) {
        if dir.is_empty() {
            return None;
        }
        path = std::path::Path::new(dir).join(path).to_string_lossy().into_owned();
    }
    let factory = v.get("workspaceFactory").text();
    // Add Data interprets an empty selector as the entire database.
    // Require a single named raster and leave the path at the .gdb folder.
    if raster && factory == "FileGDB" {
        if dataset.trim().is_empty() || !rustgis_data::source::is_gdb_name(&path) {
            return None;
        }
        return Some(Source::File { path, layer: Some(dataset.to_owned()), subset: None, ignored: vec![] });
    }
    if raster && !matches!(factory, "Raster" | "FileSystem" | "") {
        return None;
    }
    let table = match factory {
        "FileGDB" | "SQLite" | "GeoPackage" => Some(dataset.to_owned()),
        factory @ ("Shapefile" | "FileSystem" | "DelimitedTextFile" | "" | "Raster") if raster || factory != "Raster" => {
            if !dataset.is_empty() && !path.to_ascii_lowercase().ends_with(&format!("/{}", dataset.to_ascii_lowercase())) {
                path = std::path::Path::new(&path).join(dataset).to_string_lossy().into_owned();
            }
            if factory == "Shapefile" && !path.to_ascii_lowercase().ends_with(".shp") {
                path.push_str(".shp")
            }
            None
        }
        _ => return None,
    };
    let ext = path.rsplit_once('.')?.1.to_ascii_lowercase();
    if raster {
        if !matches!(ext.as_str(), "tif" | "tiff" | "asc") {
            return None;
        }
    } else if !matches!(ext.as_str(), "shp" | "geojson" | "json" | "gpkg" | "gdb" | "csv" | "fgb" | "sqlite" | "parquet") {
        return None;
    }
    Some(Source::File { path, layer: table, subset: None, ignored: vec![] })
}

fn map_settings(map: Item<'_>, project: &mut Project, c: &mut Coverage<'_>) {
    c.reference_scale = map.get("referenceScale").num().is_some_and(|x| x > 0.);
    let crs = map.get("spatialReference");
    if let Some(wkid) = epsg(crs) {
        project.crs = Some(format!("EPSG:{wkid}"));
        // Horizontal grid metadata and the alternate spelling of the
        // resolved CRS. Datum transforms and vertical systems still count.
        c.rest(
            crs,
            &[
                "latestWkid",
                "wkid",
                "wkt",
                "wkt2",
                "xOrigin",
                "yOrigin",
                "zOrigin",
                "mOrigin",
                "xyScale",
                "zScale",
                "mScale",
                "xyTolerance",
                "zTolerance",
                "mTolerance",
                "highPrecision",
            ],
        );
    } else {
        c.omitted("spatialReference", crs)
    }
    labels::map_engine(map.get("generalPlacementProperties"), c);
    c.rest(map, &["name", "layers", "spatialReference", "uRI", "generalPlacementProperties"]);
}

// Address, parent group, inherited visibility and group depth.
type Place = (String, Option<usize>, bool, usize);

fn add_layer(
    v: Item<'_>,
    (id, parent, shown, depth): Place,
    todo: &mut Vec<Place>,
    dir: &str,
    c: &mut Coverage<'_>,
    project: &mut Project,
) -> Result<(), String> {
    let name = v.get("name").text();
    c.name = if name.is_empty() { id.chars().take(100).collect() } else { name.into() };
    let checked = v.get("visibility").enabled();
    let visible = shown && checked;
    let transparency = v.get("transparency").num().map(|n| n as f32);
    if transparency.is_some_and(|n| !(0. ..=100.).contains(&n)) {
        return Err("Invalid layer transparency".into());
    }
    match v.kind() {
        "CIMGroupLayer" => {
            if depth >= crate::MAX_GROUP_DEPTH || project.groups.len() >= crate::MAX_GROUPS {
                return Err(TOO_LARGE.into());
            }
            c.rest(v, &["uRI", "name", "visibility", "layers", "expanded", "transparency"]);
            let group = project.groups.len();
            project.groups.push(ProjectGroup {
                name: c.name.clone(),
                checked,
                expanded: v.get("expanded").enabled(),
                parent,
                transparency,
                min_scale: None,
                max_scale: None,
            });
            for child in v.list("layers").into_iter().rev() {
                check()?;
                todo.push((address(child.text()), Some(group), visible, depth + 1));
            }
        }
        "CIMFeatureLayer" | "CIMRasterLayer" => {
            let vector = v.kind() == "CIMFeatureLayer";
            let (source, mut style) = if vector {
                c.rest(v, &["uRI", "name", "visibility", "renderer", "featureTable", "transparency", "labelClasses", "labelVisibility"]);
                let table = v.get("featureTable");
                c.rest(table, &["dataConnection", "fieldDescriptions"]);
                let render = v.get("renderer");
                let mut style = Style { field_display: field_display(table, c)?, labels: labels::read(v, &id, c)?, ..Default::default() };
                let renderer = renderer::read(render, c, &mut style)?;
                let categories_by = renderer.as_ref().and_then(|r| {
                    r.expression().map(|e| qgis::CategoriesBy { qgis: e.to_owned(), first: Some((r.base_symbol(), vec![], vec![])) })
                });
                style.renderer = renderer;
                style.categories_by = categories_by;

                let source = connection(table.get("dataConnection"), dir, false, c).unwrap_or_else(|| {
                    c.lost(LossCode::DroppedArcgisLayer, "dataConnection");
                    empty(render)
                });

                (source, style)
            } else {
                c.rest(v, &["uRI", "name", "visibility", "dataConnection", "colorizer", "transparency"]);
                let Some(source) = connection(v.get("dataConnection"), dir, true, c) else {
                    c.lost(LossCode::DroppedArcgisLayer, "raster dataConnection");
                    c.omitted("colorizer", v.get("colorizer"));
                    return Ok(());
                };
                (source, Style { raster: raster::read(v.get("colorizer"), c)?, ..Default::default() })
            };
            style.transparency = transparency;
            project.layers.push(ProjectLayer {
                id,
                name: c.name.clone(),
                provider: if vector { "ogr" } else { "gdal" }.into(),
                source,
                crs: None,
                crs_authid: None,
                crs_error: None,
                crs_notes: vec![],
                kind: if vector { "vector" } else { "raster" }.into(),
                vector,
                visible,
                group: parent,
                checked,
                definition_query: None,
                style,
                annotations: vec![],
            });
        }
        _ => c.omitted("layer", v),
    }
    Ok(())
}
