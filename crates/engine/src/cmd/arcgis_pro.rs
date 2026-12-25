//! ArcGIS Pro's files: `project.importArcgis` opens a project (`.aprx`), map (`.mapx`), layer file
//! (`.lyrx`) or layout (`.pagx`) as maps of this project, with their layers, order, visibility and
//! styles, their coordinate system and view. It lands as a QGIS project does ([`super::qgis`]):
//! what couldn't be carried over is said, each with its loss code.

use rustgis_map::cim;
use rustgis_map::qgis::{App, IMAGE_NOT_LISTED, Report};
use serde_json::Value;

use super::ps;
use super::qgis::{self, MAX_FILE, Parsed};
use crate::policy::{Effect, Effects};
use crate::{CmdResult, CommandSpec as C, Session};

#[cfg(target_arch = "wasm32")]
use super::reads::no_read as prepare_import;

#[cfg(not(target_arch = "wasm32"))]
fn prepare_import(s: &mut Session, p: &Value, ctx: super::reads::ReadContext) -> Result<super::reads::Preparation, String> {
    Ok(qgis::import_ahead(s, p, App::ArcGis, ctx.native).into())
}

pub fn commands() -> Vec<C> {
    vec![
        C::new("project.importArcgis", "Import ArcGIS Project", "Project › Import", import_project)
            .roles(&[])
            .effects(Effects::NONE.with(Effect::Reserved).with(Effect::Files).with(Effect::Network))
            .read_ahead("Import ArcGIS Project", true, prepare_import)
            .params(
                r#"{"path"?: "*.aprx|*.mapx|*.lyrx|*.pagx (ArcGIS Pro)", "text"?: "a .mapx, .lyrx or .pagx file's text", "data"?: "any of them, base64", "name"?: "with text or data, the file's name, which names a map the file doesn't", "dir"?: "the folder its relative paths start from (default: the file's)", "map"?: "of a project of several maps, the one to import, by its name (default: all)"} → the map, or with several maps the first and `maps`; the layers added; the print layouts added (`layouts`, when any); and notes on what wasn't carried over, each with its loss code. A layer whose data isn't found is kept with its style, for Repair Data Source. Passwords a file holds are never read; for Assistant, MCP and plugin calls, pictures named by file aren't read"#,
            ),
    ]
}

/// The file `p` gives, whole: by its path (at most [`MAX_FILE`] bytes), its text or its base64.
fn file_bytes(p: &Value) -> Result<Vec<u8>, String> {
    match (ps(p, "data"), ps(p, "text"), ps(p, "path")) {
        (Some(d), ..) => {
            // Base64 is 4 characters for 3 bytes: a payload past the file limit isn't decoded.
            if d.len() as u64 > MAX_FILE / 3 * 4 + 4 {
                return Err("data is too large for an ArcGIS file".into());
            }
            use base64::Engine;
            base64::engine::general_purpose::STANDARD.decode(d.trim()).map_err(|_| "data must be base64".to_string())
        }
        (None, Some(t), _) => Ok(t.as_bytes().to_vec()),
        (None, None, Some(path)) => qgis::read_file(path),
        _ => Err("path, text or data is required".into()),
    }
}

/// Reads and parses the file `p` names, its symbols' pictures read (only those embedded in it when
/// `embedded_only`), keeping the one map `p` asks for when it asks for one.
pub(super) fn parse(p: &Value, embedded_only: bool) -> Result<Parsed, String> {
    let bytes = file_bytes(p)?;
    rustgis_data::progress::check().map_err(|e| e.to_string())?;
    let dir = qgis::project_dir(p).unwrap_or_default();
    let mut report = Report::of(App::ArcGis);
    let mut images = qgis::marker_images(embedded_only.then_some(IMAGE_NOT_LISTED));
    let mut projects = cim::read_projects(&bytes, &dir, &mut images, &mut report)?;
    if let Some(name) = ps(p, "map").map(str::trim).filter(|n| !n.is_empty()) {
        let Some(at) = projects.iter().position(|m| m.title.eq_ignore_ascii_case(name)) else {
            let names: Vec<_> = projects.iter().map(|m| m.title.as_str()).take(20).collect();
            return Err(format!("no map '{name}' in the file; it has: {}", names.join(", ")));
        };
        projects = vec![projects.swap_remove(at)];
    }
    // A file named for nothing gives its map the file's name.
    if let [only] = projects.as_mut_slice()
        && only.title.is_empty()
        && let Some(stem) = ps(p, "name")
            .or_else(|| ps(p, "path"))
            .and_then(|p| std::path::Path::new(p).file_stem())
            .map(|s| s.to_string_lossy().into_owned())
    {
        only.title = stem;
    }
    Ok(Parsed { projects, report })
}

/// Opens an ArcGIS Pro file as maps of this project, as [`qgis::import_file`] lands them. Its own
/// work grows with the file: read once (at most [`MAX_FILE`] bytes) and parsed once within the
/// reader's limits; the layers' data as a QGIS project's.
fn import_project(s: &mut Session, p: &Value) -> CmdResult {
    qgis::import_file(s, p, App::ArcGis)
}

#[cfg(test)]
mod tests;
