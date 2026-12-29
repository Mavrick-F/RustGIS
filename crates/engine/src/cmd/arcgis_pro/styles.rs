//! ArcGIS Pro style libraries. The existing SQLite reader visits rows in
//! rowid order. Keep one decoded item at a time and only the output styles.
use super::{CommandSpec, Effect, Effects, Report, Session, Value, cim, ps, qgis};
use crate::{
    CmdResult,
    cmd::{need_layer, reads},
    project::StyleItem,
};
use base64::Engine;
use rustgis_data::{
    GeometryType,
    loss::LossCode,
    progress,
    sqlite::{Db, Val},
};
use rustgis_map::{
    cim::stylx::{Swatch, swatch},
    color::CustomRamp,
    qgis::{NoteKind, Style},
};
use serde_json::json;
use std::{collections::BTreeMap, ops::ControlFlow};

const ADD: &str = "style.addArcgis";
const APPLY: &str = "style.importArcgis";
const ROWS: usize = 2048;
const ADD_LABEL: &str = "Add ArcGIS Style";
const APPLY_LABEL: &str = "Import ArcGIS Style";

pub(in crate::cmd) fn commands() -> [CommandSpec; 2] {
    let files = Effects::NONE.with(Effect::Files);
    [
        CommandSpec::new(ADD,ADD_LABEL,"Style › Styles",|s,p| run(s,p,false))
            .roles(&[]).effects(files)
            .read_ahead(ADD_LABEL,true,|s,p,_|prepare(s,p,false))
            .params(r#"{"path"?: "*.stylx", "data"?: "base64 ArcGIS Pro style library"} → added symbols, colour ramps and counted losses"#),
        CommandSpec::new(APPLY,APPLY_LABEL,"Style › Styles",|s,p| run(s,p,true))
            .roles(&[]).effects(files).when(need_layer)
            .read_ahead(APPLY_LABEL,false,|s,p,_|prepare(s,p,true))
            .params(r#"{"layer"?, "path"?: "*.stylx", "data"?: "base64 ArcGIS Pro style library", "from"?: "exact symbol name, default first compatible symbol"} → counted losses"#),
    ]
}

#[derive(Default)]
struct Library {
    styles: BTreeMap<String, StyleItem>,
    ramps: BTreeMap<String, CustomRamp>,
    selected: Option<Box<Style>>,
    report: Report,
}

fn target(s: &Session, p: &Value, apply: bool) -> Result<(String, Option<GeometryType>), String> {
    super::check_size(p)?;
    if !apply {
        return Ok((ADD.into(), None));
    }
    if p.get("from").is_some_and(|v| v.as_str().is_none_or(|name| name.trim().is_empty())) {
        return Err("Give a non-empty symbol name".into());
    }
    let id = s.layer_id(p)?;
    let l = s.map().layer(id).ok_or("Choose a layer")?;
    if l.graphics || l.is_raster() || l.geometry_type() == GeometryType::None {
        return Err("Choose a feature layer".into());
    }
    Ok((format!("{APPLY}:{id}:{:?}", l.geometry_type()), Some(l.geometry_type())))
}

fn prepare(s: &mut Session, p: &Value, apply: bool) -> Result<reads::Preparation, String> {
    let (key, geometry) = target(s, p, apply)?;
    let p = p.clone();
    Ok(Some(reads::ahead(if apply { APPLY_LABEL } else { ADD_LABEL }, key, move || read(&p, geometry))).into())
}

fn skip(report: &mut Report, name: &str, reason: &str) {
    report.lost(name, NoteKind::Skipped, LossCode::DroppedArcgisSymbol, reason);
}

// The numbered classes below are the ITEMS.CLASS values paired with
// CIM*Symbol objects in the Packt exercise libraries. Verify against the
// actual object too. A different class cannot masquerade as a line symbol.
fn class(n: i64) -> Option<GeometryType> {
    match n {
        3 => Some(GeometryType::Point),
        4 => Some(GeometryType::Polyline),
        5 => Some(GeometryType::Polygon),
        _ => None,
    }
}

fn read(p: &Value, target: Option<GeometryType>) -> Result<Library, String> {
    progress::check().map_err(|e| e.to_string())?;
    let bytes = match (ps(p, "path"), ps(p, "data")) {
        (Some(path), None) => crate::project::read_file(path.as_ref(), cim::MAX_BYTES as u64)?,
        (None, Some(data)) => base64::engine::general_purpose::STANDARD.decode(data.trim()).map_err(|_| "Invalid base64 style")?,
        _ => return Err("Give either path or data for a .stylx library".into()),
    };
    if bytes.len() > cim::MAX_BYTES {
        return Err(cim::TOO_LARGE.into());
    }
    let db = Db::open(bytes)?;
    let table = db.table("ITEMS")?;
    let column = |name: &str| table.columns.iter().position(|x| x.name.eq_ignore_ascii_case(name)).ok_or("Missing .stylx column");
    let (title, kind, content) = (column("NAME")?, column("CLASS")?, column("CONTENT")?);
    let mut lib = Library::default();
    let mut remaining = rustgis_data::memory::planned(1 << 20, 16 << 20, 64);
    let mut seen = 0usize;
    let mut past = 0usize;
    let mut error = None;
    let mut visit = |row: &[Val]| -> Result<(), String> {
        progress::check().map_err(|e| e.to_string())?;
        seen += 1;
        if seen > ROWS {
            past += 1;
            skip(&mut lib.report, "ArcGIS Pro style", "row beyond the 2048-item limit");
            return Ok(());
        }
        if lib.selected.is_some() {
            return Ok(());
        }
        let full = match row.get(title) {
            Some(Val::Text(text)) => text.as_str(),
            _ => "",
        };
        let n = match row.get(kind) {
            Some(Val::Int(n)) => *n,
            _ => 0,
        };
        if target.is_some() && (target != class(n) || ps(p, "from").is_some_and(|name| name != full)) {
            return Ok(());
        }
        let name: String = full.trim().chars().take(200).collect();
        if name.is_empty() || (class(n).is_none() && n != 2) {
            skip(&mut lib.report, &name, "unnamed or unsupported library item");
            return Ok(());
        }
        let raw = match row.get(content) {
            // Some older libraries include the C string terminator in
            // SQLite TEXT. Never split at an embedded NUL or trim a ZIP.
            Some(Val::Text(t)) => t.strip_suffix('\0').unwrap_or(t).as_bytes(),
            Some(Val::Blob(b)) => b.as_slice(),
            _ => &[],
        };
        let decoded;
        let bytes = if raw.starts_with(b"PK") {
            let limit = remaining.min(cim::MAX_BYTES);
            let item = rustgis_data::zip::document_parts(raw, limit, 1).and_then(|parts| {
                let [part] = parts.as_slice() else {
                    return Err("Expected one style object".into());
                };
                remaining = remaining.saturating_sub(part.expanded_size());
                part.read(limit)
            });
            let Ok(data) = item else {
                progress::check().map_err(|e| e.to_string())?;
                skip(&mut lib.report, &name, "damaged or oversized archived item");
                return Ok(());
            };
            decoded = data;
            decoded.as_slice()
        } else {
            let Some(left) = remaining.checked_sub(raw.len()) else {
                skip(&mut lib.report, &name, "style item exceeds remaining expansion budget");
                return Ok(());
            };
            remaining = left;
            raw
        };
        let key = name.to_ascii_lowercase();
        match swatch(bytes, &name, super::resources(), &mut lib.report) {
            Ok(Swatch::Symbol(geometry, style)) if class(n) == Some(geometry) => {
                if target.is_some() {
                    lib.selected = Some(style);
                    return Ok(());
                }
                if lib.styles.len() >= 1000 {
                    skip(&mut lib.report, &name, "past 1000 project styles");
                    return Ok(());
                }
                if style.line_strokes.is_some() || style.fill_layers.is_some() {
                    skip(&mut lib.report, &name, "project style keeps only the base symbol");
                }
                let mut unique = name.clone();
                let mut key = key;
                // Keep the suffix within the project name limit, including
                // for two source names with the same 200-character prefix.
                for n in 1..=lib.styles.len() {
                    if !lib.styles.contains_key(&key) {
                        break;
                    }
                    progress::check().map_err(|e| e.to_string())?;
                    let kind = geometry.label();
                    let suffix = if n == 1 { format!(" ({kind})") } else { format!(" ({kind} {n})") };
                    let stem: String = name.chars().take(200usize.saturating_sub(suffix.len())).collect();
                    unique = stem + &suffix;
                    key = unique.to_ascii_lowercase();
                }
                if unique != name {
                    lib.report.lost(
                        &name,
                        NoteKind::Approximated,
                        LossCode::ApproximatedArcgisSymbol,
                        format!("duplicate symbol renamed to {unique}"),
                    );
                }
                let renderer = style.renderer.ok_or("Missing symbol")?;
                let item = StyleItem {
                    name: unique,
                    geometry,
                    renderer,
                    labels: rustgis_map::Labeling::default_for(&rustgis_data::Dataset::new("", geometry, Vec::new())),
                    transparency: 0.,
                    stroke_repairs: Default::default(),
                    levels_unread: 0,
                };
                lib.styles.insert(key, item);
            }
            Ok(Swatch::Ramp(ramp)) if n == 2 => {
                if lib.ramps.insert(key, ramp).is_some() {
                    skip(&mut lib.report, &name, "duplicate ramp replaced");
                }
            }
            _ => {
                skip(&mut lib.report, &name, "unreadable or unsupported style item");
                return Ok(());
            }
        }
        if name != full {
            skip(&mut lib.report, &name, "shortened style name");
        }
        Ok(())
    };
    db.rows(&table, |_, row| match visit(row) {
        Ok(()) => ControlFlow::Continue(()),
        Err(e) => {
            error = Some(e);
            ControlFlow::Break(())
        }
    })?;
    if let Some(e) = error {
        return Err(e);
    }
    progress::check().map_err(|e| e.to_string())?;
    if target.is_some() && lib.selected.is_none() {
        if past > 0 {
            return Err(format!("Style search incomplete: {past} rows beyond the scan limit. Export fewer items."));
        }
        return Err("Compatible symbol not found in this style".into());
    }
    if target.is_none() && lib.styles.is_empty() && lib.ramps.is_empty() {
        return Err(format!(
            "No usable symbols or colour ramps in {seen} items ({past} past the scan limit). Export a smaller library with compatible symbols."
        ));
    }
    Ok(lib)
}

fn run(s: &mut Session, p: &Value, apply: bool) -> CmdResult {
    let (key, geometry) = target(s, p, apply)?;
    let Library { styles, ramps, selected, mut report } =
        reads::take::<Result<Library, String>>(s, &key).unwrap_or_else(|| read(p, geometry))?;
    let added = styles.len();
    let count = ramps.len();
    if let Some(style) = selected {
        let id = s.layer_id(p)?;
        let name = s.map().layer(id).ok_or("Choose a layer")?.name.clone();
        if !qgis::apply_style(s, id, &name, &style, &mut report)? {
            return Err("Cannot apply this symbol to this layer".into());
        }
    } else {
        let existing = s.project.ramps.iter().filter(|r| !ramps.contains_key(&r.name().to_ascii_lowercase())).count();
        if existing + count > crate::project::MAX_ITEMS {
            return Err("Too many colour ramps. Delete some ramps first.".into());
        }
        s.project.styles.retain(|item| !styles.contains_key(&item.name.to_ascii_lowercase()));
        s.project.styles.extend(styles.into_values());
        s.project.ramps.retain(|r| !ramps.contains_key(&r.name().to_ascii_lowercase()));
        s.project.ramps.extend(ramps.into_values());
    }
    super::notify(s, &report);
    Ok(json!({"added":added,"ramps":count,"notes":report.notes.iter().map(qgis::note_json).collect::<Vec<_>>()}))
}
