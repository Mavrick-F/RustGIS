//! ArcGIS Pro's files: `project.importArcgis` opens a project (`.aprx`), map (`.mapx`), layer file
//! (`.lyrx`) or layout (`.pagx`) as maps of this project, with their layers, order, visibility and
//! styles, their coordinate system and view. It lands as a QGIS project does ([`super::qgis`]):
//! what couldn't be carried over is said, each with its loss code.

use rustgis_data::GeometryType;
use rustgis_data::loss::LossCode;
use rustgis_map::cim::stylx::{self, ItemKind};
use rustgis_map::cim::{self, Ctx, ProjectLayer, Style};
use rustgis_map::color::CustomRamp;
use rustgis_map::qgis::{App, IMAGE_NOT_LISTED, NoteKind, Report};
use rustgis_map::{Labeling, Ramp};
use serde_json::{Value, json};

use super::qgis::{self, MAX_FILE, Parsed};
use super::{need_layer, ps};
use crate::policy::{Effect, Effects};
use crate::project::StyleItem;
use crate::{CmdResult, CommandSpec as C, Session};

#[cfg(target_arch = "wasm32")]
use super::reads::{no_read as prepare_import, no_read as prepare_style, no_read as prepare_library};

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
                r#"{"path"?: "*.aprx|*.mapx|*.lyrx|*.pagx (ArcGIS Pro), or on the desktop a package of one (*.ppkx|*.mpkx|*.lpkx), unpacked", "text"?: "a .mapx, .lyrx or .pagx file's text, or the JSON of a web map or of a service's layers", "data"?: "any of them, base64", "name"?: "with text or data, the file's name, which names a map the file doesn't", "url"?: "instead of a file, on the desktop: the address of a public web map, layer or other item of an ArcGIS portal, or the item's id, or of a map or feature service or one of its layers", "dir"?: "the folder its relative paths start from (default: the file's)", "map"?: "of a project of several maps, the one to import, by its name or its address in the file (default: all)", "sources"?: {"<a layer's name, or its address in the file (map/roads.json)>": "the file to read it from instead, for data that has moved"}} → the map, or with several maps the first and `maps`; the layers added; the print layouts added (`layouts`, when any); and notes on what wasn't carried over, each with its loss code. A layer whose data isn't found is kept with its style, for Repair Data Source. Passwords a file holds are never read; for Assistant, MCP and plugin calls, pictures named by file aren't read"#,
            ),
        C::new("style.importArcgis", "Import ArcGIS Style", "Style › Styles", import_style)
            .roles(&[])
            .effects(Effects::NONE.with(Effect::Files))
            .when(need_layer)
            .read_ahead("Import ArcGIS Style", false, prepare_style)
            .params(
                r#"{"layer"?, "path"?: "*.lyrx|*.mapx|*.aprx|*.stylx", "text"?: "a .lyrx or .mapx file's text, or a web map's or service layer's JSON", "url"?: "instead of a file, on the desktop: as project.importArcgis takes", "data"?: "any of them, base64", "dir"?: "the folder its relative paths start from (default: the file's)", "from"?: "the name of the file's layer to take the look of, or its place from 1 (default: the one that fits, or the one of the layer's name); of a .stylx, the symbol's name"} → notes on what wasn't carried over; for Assistant, MCP and plugin calls, only pictures embedded in the file are read"#,
            ),
        C::new("style.addArcgis", "Add ArcGIS Style", "Style › Styles", add_library)
            .roles(&[])
            .effects(Effects::NONE.with(Effect::Files))
            .read_ahead("Add ArcGIS Style", true, prepare_library)
            .params(
                r#"{"path"?: "*.stylx", "data"?: "a .stylx file, base64"} → how many of its symbols were added to the project's styles, its colour schemes added to the project's ramps, and notes on what wasn't"#,
            ),
        convert::command(),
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
    #[cfg_attr(target_arch = "wasm32", expect(unused_mut, reason = "the pictures it names are fetched natively"))]
    let mut given = given(p)?;
    #[cfg(not(target_arch = "wasm32"))]
    if !embedded_only && let Some(bytes) = portal::with_pictures(&given.bytes)? {
        given.bytes = bytes;
    }
    let mut images = qgis::marker_images(embedded_only.then_some(IMAGE_NOT_LISTED));
    #[cfg(target_arch = "wasm32")]
    return parse_given(&given, &mut images, None);
    #[cfg(not(target_arch = "wasm32"))]
    {
        let mut finder = beside::Finder::new(&given.dir);
        let mut parsed = parse_given(&given, &mut images, Some(&mut finder))?;
        finder.find(&mut parsed.projects, &mut parsed.report)?;
        Ok(parsed)
    }
}

/// The file a call names, read whole.
struct Given<'p> {
    p: std::borrow::Cow<'p, Value>,
    bytes: Vec<u8>,
    /// The folder its relative paths start from.
    dir: String,
    /// The files like it that its package holds beside it.
    others: usize,
}

/// Reads the file `p` names: of a package, which is unpacked, the one it is made around; of an
/// address (`url`), what it gives, with the name it has there.
fn given(p: &Value) -> Result<Given<'_>, String> {
    use std::borrow::Cow;
    let dir = qgis::project_dir(p).unwrap_or_default();
    if let Some(url) = ps(p, "url").map(str::trim).filter(|u| !u.is_empty()) {
        if ["path", "text", "data"].iter().any(|k| p.get(*k).is_some_and(|v| !v.is_null())) {
            return Err("give one of url, path, text and data".into());
        }
        return fetched(p, url, dir);
    }
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(path) = ps(p, "path").filter(|path| is_package(path)) {
        return packed(Cow::Borrowed(p), path);
    }
    Ok(Given { p: Cow::Borrowed(p), bytes: file_bytes(p)?, dir, others: 0 })
}

/// The document of the package at `path`.
#[cfg(not(target_arch = "wasm32"))]
fn packed<'p>(p: std::borrow::Cow<'p, Value>, path: &str) -> Result<Given<'p>, String> {
    let (file, others) = package_document(path)?;
    let dir = file.parent().map(|d| d.to_string_lossy().into_owned()).unwrap_or_default();
    Ok(Given { p, bytes: qgis::read_file(&file.to_string_lossy())?, dir, others })
}

#[cfg(target_arch = "wasm32")]
fn fetched<'p>(_: &'p Value, _: &str, _: String) -> Result<Given<'p>, String> {
    Err("the web app reads no address here: save the item's JSON as a file and import that".into())
}

#[cfg(not(target_arch = "wasm32"))]
fn fetched<'p>(p: &'p Value, url: &str, dir: String) -> Result<Given<'p>, String> {
    let portal::Fetched { bytes, name } = portal::fetch(url)?;
    let mut p = p.clone();
    if let Some(o) = p.as_object_mut()
        && o.get("name").and_then(Value::as_str).is_none()
    {
        // (A title is no file's name: what follows its last dot is no ending.)
        o.insert("name".into(), json!(if cim::is_file(&name) || is_package(&name) { name.clone() } else { format!("{name}.json") }));
    }
    let p = std::borrow::Cow::Owned(p);
    // A package (a 7z archive) is unpacked from a file: written beside the temporary ones and
    // removed again, what it holds staying in the packages folder.
    if is_package(&name) || bytes.starts_with(b"7z\xbc\xaf\x27\x1c") {
        let stem: String = name.chars().map(|c| if c.is_alphanumeric() || "-_".contains(c) { c } else { '_' }).take(80).collect();
        let folder = portal::Scratch::new()?;
        let file = folder.0.join(format!("{stem}.ppkx"));
        std::fs::write(&file, &bytes).map_err(|e| crate::cmd::exports::io_error(&e, file.display()))?;
        return packed(p, &file.to_string_lossy());
    }
    Ok(Given { p, bytes, dir, others: 0 })
}

/// [`parse`], of the file as read.
fn parse_given<'a, 'i>(
    given: &Given,
    images: &'a mut cim::ReadImage<'i>,
    look: Option<&'a mut (dyn cim::LookUp + 'i)>,
) -> Result<Parsed, String> {
    let Given { p, bytes, dir, others } = given;
    let mut report = Report::of(App::ArcGis);
    if *others > 0 {
        report.lost("", NoteKind::Skipped, LossCode::DroppedPackageDocument, format!("{others} more files like it in the package"));
    }
    rustgis_data::progress::check().map_err(|e| e.to_string())?;
    let mut projects = cim::read_projects_with(bytes, dir, images, look, Some(rustgis_render::symbol_fonts::glyph), &mut report)?;
    if let Some(name) = ps(p, "map").map(str::trim).filter(|n| !n.is_empty()) {
        let Some(at) = projects.iter().position(|m| m.title.eq_ignore_ascii_case(name) || qgis::same_address(&m.uri, name)) else {
            let names: Vec<_> = projects.iter().map(|m| m.title.as_str()).take(20).collect();
            return Err(format!("no map '{name}' in the file; it has: {}", names.join(", ")));
        };
        projects = vec![projects.swap_remove(at)];
    }
    if let Some(sources) = p.get("sources") {
        moved(&mut projects, sources)?;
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

/// Reads the layers `sources` names (by name, or by address in the file) from the files it gives.
/// A name several layers have moves them all.
fn moved(projects: &mut [rustgis_map::qgis::Project], sources: &Value) -> Result<(), String> {
    let sources = sources.as_object().ok_or("sources: expected an object of layers and the files to read them from")?;
    let mut unknown = Vec::new();
    for (layer, path) in sources {
        let path = path.as_str().filter(|p| !p.is_empty()).ok_or_else(|| format!("sources: '{layer}' names no file"))?;
        let mut found = false;
        for l in projects.iter_mut().flat_map(|m| &mut m.layers) {
            if l.name.eq_ignore_ascii_case(layer) || qgis::same_address(&l.id, layer) {
                l.source = cim::Source::File { path: path.to_string(), layer: None, subset: None, ignored: Vec::new() };
                found = true;
            }
        }
        if !found {
            unknown.push(layer.as_str());
        }
    }
    if unknown.is_empty() { Ok(()) } else { Err(format!("sources: no layer {} in the file", listed(unknown.into_iter()))) }
}

/// Opens an ArcGIS Pro file as maps of this project, as [`qgis::import_file`] lands them. Its own
/// work grows with the file: read once (at most [`MAX_FILE`] bytes) and parsed once within the
/// reader's limits; the layers' data as a QGIS project's.
fn import_project(s: &mut Session, p: &Value) -> CmdResult {
    qgis::import_file(s, p, App::ArcGis)
}

// ---- Styles ----------------------------------------------------------------------------------

/// What a style is picked for: the layer that takes it.
#[derive(Clone)]
struct Target {
    name: String,
    /// `None` for a raster.
    geometry: Option<GeometryType>,
}

impl Target {
    fn of(s: &Session, id: u32) -> Result<Target, String> {
        let l = s.map().layer(id).ok_or("no such layer")?;
        Ok(Target { name: l.name.clone(), geometry: l.raster.is_none().then(|| l.geometry_type()) })
    }
}

/// A style file read for a layer.
type StyleRead = Result<(Style, Report), String>;

/// A style read ahead, for the layer it was read for, as it was called then.
struct StyleAhead {
    layer: String,
    read: StyleRead,
}

fn ahead_key(id: u32) -> String {
    format!("style.importArcgis:{id}")
}

/// The most names an error lists.
const MAX_LISTED: usize = 20;

fn listed<'n>(names: impl Iterator<Item = &'n str>) -> String {
    let names: Vec<&str> = names.collect();
    let shown = names.iter().take(MAX_LISTED).copied().collect::<Vec<_>>().join(", ");
    if names.len() > MAX_LISTED { format!("{shown} and {} more", names.len() - MAX_LISTED) } else { shown }
}

/// Reads the look `p` asks for: a layer of a layer file, map or project, or a symbol of a style.
fn read_style(p: &Value, target: &Target, embedded_only: bool) -> StyleRead {
    let from = ps(p, "from").map(str::trim).filter(|f| !f.is_empty());
    let given = given(p)?;
    let bytes = &given.bytes;
    let mut report = Report::of(App::ArcGis);
    let mut images = qgis::marker_images(embedded_only.then_some(IMAGE_NOT_LISTED));
    if stylx::is_style(bytes) {
        let geometry = target.geometry.ok_or("a style's symbols go on a feature layer; this one is a raster")?;
        let (items, _) = stylx::items(bytes, |k| k == ItemKind::Symbol(geometry))?;
        let fitting = || items.iter().filter(|i| i.kind == ItemKind::Symbol(geometry));
        let names = || listed(fitting().map(|i| i.name.as_str()));
        let Some(from) = from else {
            return Err(format!("the style holds several items: name one as \"from\" ({})", names()));
        };
        let item = fitting()
            .find(|i| i.name.eq_ignore_ascii_case(from))
            .ok_or_else(|| format!("no {} symbol '{from}' in the style; it has: {}", geometry.label(), names()))?;
        let mut ctx = Ctx::new("", &mut images, &mut report);
        ctx.glyphs = Some(rustgis_render::symbol_fonts::glyph);
        let style = item.style(&mut ctx).ok_or_else(|| format!("the symbol '{from}' draws nothing RustGIS reads"))?;
        report.rename_layer(&item.name, &target.name);
        return Ok((style, report));
    }
    let parsed = parse_given(&given, &mut images, None)?;
    // The layers with a look that goes on this one: features of its kind, or a raster.
    let all: Vec<&ProjectLayer> = parsed.projects.iter().flat_map(|m| &m.layers).filter(|l| l.kind != "table").collect();
    let fits = |l: &ProjectLayer| match target.geometry {
        None => l.kind == "raster",
        Some(g) => l.vector && l.stand_in.is_none_or(|k| k.geometry == g || k.geometry == GeometryType::None),
    };
    let names = || listed(all.iter().filter(|l| fits(l)).map(|l| l.name.as_str()));
    let picked = match from {
        Some(from) => {
            let named = all.iter().find(|l| l.name.eq_ignore_ascii_case(from) && fits(l));
            // By its place in the file, from 1, when none is called so.
            let placed = || from.parse::<usize>().ok().and_then(|n| n.checked_sub(1)).and_then(|n| all.get(n));
            match named.or_else(placed) {
                Some(l) if fits(l) => l,
                Some(l) => return Err(format!("{} doesn't draw what {} holds", l.name, target.name)),
                None => return Err(format!("no layer '{from}' in the file that fits {}; it has: {}", target.name, names())),
            }
        }
        None => {
            let fitting: Vec<_> = all.iter().filter(|l| fits(l)).collect();
            match fitting.as_slice() {
                [] => return Err(format!("the file has no layer whose look fits {}", target.name)),
                [one] => *one,
                many => many
                    .iter()
                    .find(|l| l.name.eq_ignore_ascii_case(&target.name))
                    .ok_or_else(|| format!("the file has several layers that fit {}: name one as \"from\" ({})", target.name, names()))?,
            }
        }
    };
    // Of what the file loses, only what is of this layer's look.
    for n in parsed.report.notes.iter().filter(|n| n.layer == picked.name) {
        let Some(code) = n.loss.filter(|c| of_a_look(*c)) else { continue };
        for _ in 0..n.count.min(10_000) {
            report.lost(&target.name, n.kind, code, n.text.clone());
        }
    }
    Ok((picked.style.clone(), report))
}

/// Whether a loss is of how a layer looks, not of its data or the project around it.
fn of_a_look(code: LossCode) -> bool {
    let id = code.spec().id;
    ![
        "arcgis-layer",
        "arcgis-type",
        "arcgis-popup",
        "arcgis-element",
        "arcgis-chart",
        "arcgis-editing",
        "arcgis-animation",
        "arcgis-analysis",
        "arcgis-setting",
        "unreadable-layer",
    ]
    .iter()
    .any(|other| id.ends_with(other))
}

#[cfg(not(target_arch = "wasm32"))]
fn prepare_style(s: &mut Session, p: &Value, _: super::reads::ReadContext) -> Result<super::reads::Preparation, String> {
    let work = s.layer_id(p).ok().and_then(|id| Some((id, Target::of(s, id).ok()?))).map(|(id, target)| {
        let p = p.clone();
        let embedded_only = qgis::style_pictures_embedded_only(s);
        super::reads::ahead("Import ArcGIS Style", ahead_key(id), move || StyleAhead {
            read: read_style(&p, &target, embedded_only),
            layer: target.name,
        })
    });
    Ok(work.into())
}

/// Gives a layer the look of a layer of an ArcGIS file, or a style's symbol. Its reads are made
/// before it runs where the app can ([`super::reads`]: the desktop app, with Cancel); run anywhere
/// else it reads here. Its work is bounded by the file: one read of at most [`MAX_FILE`] bytes and
/// one parse within the reader's limits.
fn import_style(s: &mut Session, p: &Value) -> CmdResult {
    let id = s.layer_id(p)?;
    let target = Target::of(s, id)?;
    let (style, mut report) = match super::reads::take::<StyleAhead>(s, &ahead_key(id)) {
        Some(a) if a.layer == target.name => a.read?,
        Some(_) => return Err("the layer was renamed while its style was read: import it again".into()),
        None => read_style(p, &target, qgis::style_pictures_embedded_only(s))?,
    };
    qgis::apply_style(s, id, &target.name, &style, &mut report)?;
    qgis::notify_report(s, &report);
    Ok(json!({"notes": report.notes.iter().map(qgis::note_json).collect::<Vec<_>>()}))
}

/// What a style (`.stylx`) gives a project.
struct Library {
    styles: Vec<StyleItem>,
    ramps: Vec<CustomRamp>,
    report: Report,
}

const LIBRARY_KEY: &str = "style.addArcgis";

fn read_library(p: &Value, embedded_only: bool) -> Result<Library, String> {
    let bytes = file_bytes(p)?;
    if !stylx::is_style(&bytes) {
        return Err("not an ArcGIS Pro style (.stylx): import a layer file, map or project with project.importArcgis".into());
    }
    let (items, past) = stylx::items(&bytes, |k| matches!(k, ItemKind::Symbol(_) | ItemKind::ColourScheme))?;
    let mut report = Report::of(App::ArcGis);
    let mut images = qgis::marker_images(embedded_only.then_some(IMAGE_NOT_LISTED));
    let mut ctx = Ctx::new("", &mut images, &mut report);
    ctx.glyphs = Some(rustgis_render::symbol_fonts::glyph);
    let (mut styles, mut ramps) = (Vec::new(), Vec::new());
    let symbols = items.iter().filter(|i| matches!(i.kind, ItemKind::Symbol(_))).count();
    for item in &items {
        rustgis_data::progress::check().map_err(|e| e.to_string())?;
        ctx.layer.clear();
        match item.kind {
            // More than a file adds: counted once below.
            ItemKind::Symbol(_) if styles.len() >= crate::project::MAX_ITEMS => {}
            ItemKind::Symbol(geometry) => {
                let Some(style) = item.style(&mut ctx) else { continue };
                if style.line_strokes.is_some() || style.fill_layers.is_some() {
                    ctx.approximated(
                        LossCode::ApproximatedArcgisSymbol,
                        "its layers past the main one, which a project's styles don't keep (style.importArcgis gives a layer all of them)",
                    );
                }
                let transparency = style.transparency.unwrap_or(0.0);
                let Some(renderer) = style.renderer else { continue };
                styles.push(StyleItem {
                    name: item.name.clone(),
                    geometry,
                    renderer,
                    labels: Labeling::default_for(&rustgis_data::Dataset::new("", geometry, Vec::new())),
                    transparency,
                    levels_unread: 0,
                    stroke_repairs: Default::default(),
                });
            }
            ItemKind::ColourScheme if ramps.len() >= crate::project::MAX_ITEMS => {
                ctx.dropped(LossCode::DroppedArcgisSymbol, "the style's colour schemes past those a project holds");
            }
            ItemKind::ColourScheme => {
                if let Some(Ramp::Custom(r)) = item.ramp(&mut ctx) {
                    ramps.push(*r);
                }
            }
            ItemKind::Colour => ctx.dropped(LossCode::DroppedArcgisSymbol, "the style's single colours"),
            ItemKind::TextSymbol => ctx.dropped(LossCode::DroppedArcgisLabel, "the style's text symbols"),
            ItemKind::LabelPlacement => ctx.dropped(LossCode::DroppedArcgisLabel, "the style's label placements"),
            ItemKind::LayoutItem => ctx.dropped(LossCode::DroppedArcgisElement, "the style's north arrows, scale bars, legends and grids"),
            ItemKind::Other => ctx.dropped(LossCode::DroppedArcgisSymbol, "the style's items of kinds RustGIS doesn't know"),
        }
    }
    ctx.layer.clear();
    if symbols > crate::project::MAX_ITEMS {
        ctx.dropped(
            LossCode::DroppedArcgisSymbol,
            format!(
                "{} of the style's {symbols} symbols: a project holds {} styles",
                symbols - crate::project::MAX_ITEMS,
                crate::project::MAX_ITEMS
            ),
        );
    }
    if past > 0 {
        ctx.dropped(LossCode::DroppedArcgisSymbol, format!("{past} of the style's items, past those read of one file"));
    }
    Ok(Library { styles, ramps, report })
}

#[cfg(not(target_arch = "wasm32"))]
fn prepare_library(s: &mut Session, p: &Value, _: super::reads::ReadContext) -> Result<super::reads::Preparation, String> {
    let p = p.clone();
    let embedded_only = qgis::style_pictures_embedded_only(s);
    Ok(Some(super::reads::ahead("Add ArcGIS Style", LIBRARY_KEY.into(), move || read_library(&p, embedded_only))).into())
}

/// Adds an ArcGIS Pro style's symbols and colour schemes to the project's: read ahead as
/// [`import_style`]'s file is, else here, one item after another.
fn add_library(s: &mut Session, p: &Value) -> CmdResult {
    let Library { styles, ramps, report } = match super::reads::take::<Result<Library, String>>(s, LIBRARY_KEY) {
        Some(read) => read?,
        None => read_library(p, qgis::style_pictures_embedded_only(s))?,
    };
    let names: Vec<String> = ramps.iter().map(|r| r.name().to_string()).collect();
    let new = names.iter().filter(|n| !s.project.ramps.iter().any(|r| r.name().eq_ignore_ascii_case(n))).count();
    if s.project.ramps.len() + new > crate::project::MAX_ITEMS {
        return Err(format!("a project holds at most {} colour ramps; delete some first", crate::project::MAX_ITEMS));
    }
    let added = super::items::add_file_styles(s, "Add ArcGIS Style", styles);
    for r in ramps {
        s.project.ramps.retain(|t| !t.name().eq_ignore_ascii_case(r.name()));
        s.project.ramps.push(r);
    }
    qgis::notify_report(s, &report);
    Ok(json!({"added": added, "ramps": names, "notes": report.notes.iter().map(qgis::note_json).collect::<Vec<_>>()}))
}

// ---- Packages --------------------------------------------------------------------------------

/// Whether `path` is named like an ArcGIS package.
#[cfg(not(target_arch = "wasm32"))]
fn is_package(path: &str) -> bool {
    cfg!(not(target_arch = "wasm32"))
        && std::path::Path::new(path)
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| rustgis_data::formats::esri_package(&e.to_ascii_lowercase()).is_some())
}

/// The project, map, layer or layout file of the package at `path`, which is unpacked to the
/// packages folder (or found there already), and how many others of its kind lie beside it: the
/// newest version folder's, a project before a map before a layer file.
#[cfg(not(target_arch = "wasm32"))]
fn package_document(path: &str) -> Result<(std::path::PathBuf, usize), String> {
    /// The most files looked at in a folder.
    const MAX_LOOKED: usize = 20_000;
    let unpacked = rustgis_data::package::unpack(std::path::Path::new(path)).map_err(|e| e.to_string())?;
    let files = |dir: &std::path::Path| -> Vec<(std::path::PathBuf, bool)> {
        std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .take(MAX_LOOKED)
            .flatten()
            .filter_map(|e| Some((e.path(), e.file_type().ok()?.is_dir())))
            .collect()
    };
    let mut folders = vec![(u64::MAX, unpacked.folder.clone())];
    for (dir, is_dir) in files(&unpacked.folder) {
        // `p30` before `p20`; ArcMap's `v10` hold other files.
        let version = dir.file_name().and_then(|n| n.to_str()).and_then(|n| n.strip_prefix(['p', 'P'])).and_then(|n| n.parse().ok());
        if let Some(version) = version.filter(|_| is_dir) {
            folders.push((version, dir));
        }
    }
    folders.sort_by(|a, b| b.cmp(a));
    for (_, folder) in folders {
        for ext in cim::EXTENSIONS {
            let mut found: Vec<_> = files(&folder)
                .into_iter()
                .filter(|(f, dir)| !dir && f.extension().is_some_and(|e| e.eq_ignore_ascii_case(ext)))
                .map(|(f, _)| f)
                .collect();
            found.sort();
            if let Some(first) = found.first() {
                return Ok((first.clone(), found.len() - 1));
            }
        }
    }
    let shown = std::path::Path::new(path).file_name().map_or_else(|| path.to_string(), |n| n.to_string_lossy().into_owned());
    Err(format!("{shown} holds no ArcGIS Pro project, map, layer file or layout: add its data with Add Data"))
}

#[cfg(not(target_arch = "wasm32"))]
mod beside;
mod convert;
#[cfg(not(target_arch = "wasm32"))]
mod portal;
#[cfg(test)]
pub(crate) mod tests;
