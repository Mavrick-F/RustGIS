//! ArcGIS Pro documents use the project import worker without a service-login scan.
use super::{ps, qgis};
use crate::{
    CommandSpec, Session,
    notice_text::NoticeText,
    policy::{Effect, Effects},
};
use base64::Engine;
use rustgis_map::{cim, qgis::Report};
use serde_json::Value;

pub(super) mod styles;
pub(crate) const ID: &str = "project.importArcgisPro";
pub(super) const LABEL: &str = "Import ArcGIS Pro Layers";

pub(super) fn command() -> CommandSpec {
    CommandSpec::new(ID, LABEL, "Project › Import", |s,p| qgis::import_document(s,p,Some(parse)))
        .roles(&[])
        .effects(Effects::NONE.with(Effect::Reserved).with(Effect::Files))
        .read_ahead(LABEL,true,prepare)
        .params(r#"{"path"?: "*.lyrx|*.mapx|*.aprx|*.ppkx|*.mpkx|*.lpkx", "text"?: "ArcGIS Pro layer or map document, JSON or XML", "data"?: "base64 document", "dir"?: "folder for relative data paths, defaulting to the document's folder", "map"?: "project map name or CIMPATH", "document"?: "relative document path inside a desktop package"} → {map, layers, notes}. Reads local files named by the document on desktop."#)
}

#[cfg(target_arch = "wasm32")]
use super::reads::no_read as prepare;

#[cfg(not(target_arch = "wasm32"))]
fn prepare(s: &mut Session, p: &Value, ctx: super::reads::ReadContext) -> Result<super::reads::Preparation, String> {
    check_size(p)?;
    Ok(ctx.native.then(|| qgis::import_worker(s, p.clone(), None)).into())
}

pub(crate) fn check_size(p: &Value) -> Result<(), String> {
    if ps(p, "text").is_some_and(|s| s.len() > cim::MAX_BYTES)
        || ["dir", "path", "map", "document", "from"].iter().any(|k| ps(p, k).is_some_and(|s| s.len() > 4096))
    {
        return Err(cim::TOO_LARGE.into());
    }
    // UEs is the base64 prefix of a ZIP local file header (PK 03).
    // Limit before cloning parameters, then check decoded bytes again.
    if let Some(data) = ps(p, "data")
        && data.len() > cim::MAX_BYTES.div_ceil(3) * 4
    {
        if data.len() > cim::archive_limit().div_ceil(3) * 4 {
            return Err(cim::ARCHIVE_TOO_LARGE.into());
        }
        if !data.starts_with("UEs") {
            return Err(cim::TOO_LARGE.into());
        }
    }
    for key in ["map", "document"] {
        if p.get(key).is_some_and(|v| v.as_str().is_none_or(|s| s.trim().is_empty())) {
            return Err("Use a non-empty map name or document path".into());
        }
    }
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
mod package;

fn read_path(path: &std::path::Path) -> Result<Vec<u8>, String> {
    if path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("aprx")) {
        let limit = cim::archive_limit() as u64;
        if path.metadata().is_ok_and(|meta| meta.len() > limit) {
            return Err(cim::ARCHIVE_TOO_LARGE.into());
        }
        // The shared reader also checks the opened handle and bounds the read.
        crate::project::read_file(path, limit)
    } else {
        crate::project::read_file(path, cim::MAX_BYTES as u64)
    }
}

pub(super) fn parse(_session: &Session, p: &Value) -> Result<qgis::Parsed, String> {
    check_size(p)?;
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(path) = ps(p, "path")
        && ps(p, "text").is_none()
        && ps(p, "data").is_none()
        && path
            .rsplit_once('.')
            .is_some_and(|(_, ext)| matches!(ext.to_ascii_lowercase().as_str(), "ppkx" | "mpkx" | "lpkx" | "mpk" | "lpk"))
    {
        return package::open(_session, p, path);
    }
    if p.get("document").is_some() {
        return Err("Choose a document only with a package path on desktop".into());
    }
    let owned;
    let bytes = match (ps(p, "text"), ps(p, "data"), ps(p, "path")) {
        (Some(t), None, None) => t.as_bytes(),
        (None, Some(d), None) => {
            owned = base64::engine::general_purpose::STANDARD.decode(d.trim()).map_err(|_| "Invalid base64 document")?;
            &owned
        }
        (None, None, Some(path)) => {
            owned = read_path(std::path::Path::new(path))?;
            &owned
        }
        _ => return Err("Give one of path, text or data".into()),
    };
    parse_bytes(bytes, qgis::project_dir(p).as_deref().unwrap_or_default(), ps(p, "map"), Report::default())
}

fn parse_bytes(bytes: &[u8], dir: &str, map: Option<&str>, mut report: Report) -> Result<qgis::Parsed, String> {
    let resources = resources();
    let (project, placements) = if bytes.starts_with(b"PK") {
        cim::read_archive(bytes, dir, map, &mut report, resources)?
    } else if map.is_some() {
        return Err("Choose a map only in an ArcGIS project".into());
    } else {
        cim::read(bytes, dir, &mut report, resources)?
    };
    Ok(qgis::Parsed { project, report, placements })
}

fn resources() -> cim::Resources {
    cim::Resources {
        image: |data| rustgis_render::picture_marker_check(data).ok(),
        font: |name| rustgis_render::families::find(name).is_some(),
    }
}

/// Verify the requested colour table against the loaded pixels.
pub(super) fn check_palette(layer: &mut rustgis_map::raster::RasterLayer, name: &str, report: &mut Report) {
    use rustgis_map::raster::RasterRenderer;
    if matches!(layer.style.renderer, RasterRenderer::Colormap { .. })
        && let Some(grid) = layer.drawing_grid().cloned()
        && !matches!(grid.color, rustgis_data::raster::ColorHint::Palette(_))
    {
        layer.style.repair(&grid);
        report.lost(
            name,
            rustgis_map::qgis::NoteKind::Skipped,
            rustgis_data::loss::LossCode::DroppedArcgisSetting,
            "CIMRasterColorMapColorizer",
        );
    }
}

/// One translated notice per code, with an exact total. The result lists every affected layer.
pub(super) fn notify(s: &mut Session, report: &Report) {
    use rustgis_data::loss::LossCode;
    use std::collections::{BTreeMap, BTreeSet};
    let mut groups = BTreeMap::new();
    for (i, n) in report.notes.iter().enumerate() {
        let count = report.unnotified_count(i);
        if count == 0 {
            continue;
        }
        let code = n.loss.unwrap_or(LossCode::DroppedArcgisSetting);
        let (_, total, names) = groups.entry(code.spec().id).or_insert_with(|| (code, 0usize, BTreeSet::new()));
        *total += count;
        names.insert(if n.layer.is_empty() { "ArcGIS Pro" } else { &n.layer });
    }
    for (code, count, names) in groups.into_values() {
        let template = match (code, count) {
            (LossCode::DroppedArcgisDocument, 1) => "The import left out 1 document or project part ({names}).",
            (LossCode::DroppedArcgisDocument, _) => "The import left out {count} documents or project parts ({names}).",
            (LossCode::DroppedArcgisLabel, 1) => "The import skipped 1 label class or setting in {names}.",
            (LossCode::DroppedArcgisLabel, _) => "The import skipped {count} label classes or settings in {names}.",
            (LossCode::ApproximatedArcgisLabel, 1) => "The import approximated 1 label setting in {names}.",
            (LossCode::ApproximatedArcgisLabel, _) => "The import approximated {count} label settings in {names}.",
            (LossCode::DroppedArcgisPopup, 1) => "The import skipped 1 pop-up in {names}.",
            (LossCode::DroppedArcgisPopup, _) => "The import skipped {count} pop-ups in {names}.",
            (LossCode::DroppedArcgisLayer, 1) => "The import could not read 1 layer or data source in {names}.",
            (LossCode::DroppedArcgisLayer, _) => "The import could not read {count} layers or data sources in {names}.",
            (LossCode::DroppedArcgisExpression, 1) => "The import skipped 1 expression in {names}.",
            (LossCode::DroppedArcgisExpression, _) => "The import skipped {count} expressions in {names}.",
            (LossCode::DroppedArcgisSymbol, 1) => "The import skipped 1 symbol detail in {names}.",
            (LossCode::DroppedArcgisSymbol, _) => "The import skipped {count} symbol details in {names}.",
            (LossCode::ApproximatedArcgisSymbol, 1) => "The import approximated 1 symbol detail in {names}.",
            (LossCode::ApproximatedArcgisSymbol, _) => "The import approximated {count} symbol details in {names}.",
            (LossCode::ApproximatedMapProjection, 1) => "The import approximated 1 map projection in {names}.",
            (LossCode::ApproximatedMapProjection, _) => "The import approximated {count} map projections in {names}.",
            (_, 1) => "The import skipped 1 setting in {names}.",
            _ => "The import skipped {count} settings in {names}.",
        };
        let names = NoticeText::list_capped(names.into_iter().map(|name| name.chars().take(100).collect::<String>().into()).collect());
        s.notify_loss(code, NoticeText::format(template, [("count", count.to_string().into()), ("names", names)]));
    }
}

/// Distinguish a missing file geodatabase from an existing directory
/// without a readable table. Recheck only after a failed open and under
/// the same path guard. Do not echo connection strings in diagnostics.
pub(super) fn source_failure(layer: &rustgis_map::qgis::ProjectLayer) -> &'static str {
    if let rustgis_map::qgis::Source::File { path, .. } = &layer.source
        && rustgis_data::source::is_gdb_name(path)
    {
        let path = std::path::Path::new(path);
        if rustgis_data::open_guard::check(path).is_ok() && matches!(path.try_exists(), Ok(false)) {
            return rustgis_data::error::ErrorCode::FileNotFound.spec().id;
        }
        if !layer.vector {
            return "FileGDB raster (requires GDAL 3.7+ with OpenFileGDB)";
        }
    }
    "dataConnection"
}

/// A missing file must not take the layer and its appearance with it.
pub(super) fn placeholder(s: &mut Session, layer: &rustgis_map::qgis::ProjectLayer) -> Result<String, String> {
    use rustgis_data::GeometryType;
    let geometry = match layer.style.renderer.as_ref().map(|r| r.base_symbol()) {
        Some(sym) if sym.size == 0. && sym.fill.a() == 0 => GeometryType::Polyline,
        Some(sym) if sym.size == 0. => GeometryType::Polygon,
        _ => GeometryType::Point,
    };
    let id = super::layer::add_dataset(s, rustgis_data::Dataset::new(&layer.name, geometry, vec![]));
    let added = s.map_mut().layer_mut(id).ok_or("Missing imported layer")?;
    layer.style.apply(added);
    Ok(added.name.clone())
}

#[cfg(test)]
mod tests;

#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
mod archive_tests;
