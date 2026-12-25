//! ArcGIS Pro's files (`.aprx`, `.mapx`, `.lyrx`, `.pagx`, `.stylx`) and ArcGIS web maps read into
//! RustGIS, following Esri's published Cartographic Information Model specification
//! (<https://github.com/Esri/cim-spec>, CC BY-ND 4.0: implemented here, not copied).
//!
//! The reader makes the same neutral types as the QGIS importer ([`Project`], [`Style`]), so the
//! engine adds its layers, groups and layouts, and says its [`Report`], through one path.
//!
//! Every object of a document that has a `type` is either read (marked through [`Ctx::seen`]) or
//! reported once per kind with the loss code [`types::fate`] gives it: [`coverage::report_unread`]
//! walks the document last, so nothing is left out silently.
//!
//! The files are hostile input: sizes, depth and counts are bounded, and lookups never panic.

mod codes;
pub mod coverage;
mod enums;
#[cfg(test)]
mod hostile_tests;
mod labels;
mod layout;
mod open;
mod popup;
#[cfg(test)]
mod popup_tests;
mod raster;
mod renderer;
mod source;
#[cfg(test)]
mod spec_tests;
mod structure;
#[cfg(test)]
mod style_tests;
pub mod stylx;
mod symbol;
pub mod types;
mod unlooked;
mod webmap;
mod xml;
mod xml_text;

use std::collections::HashSet;

use serde_json::Value;

pub use crate::qgis::{App, NoteKind, Project, ProjectGroup, ProjectLayer, ProjectLayout, ReadImage, Report, Source, Style};
use rustgis_data::loss::LossCode;

/// RustGIS's points (1/96 inch) to an ArcGIS point (1/72 inch), in which the CIM gives sizes.
pub const PT: f64 = 96.0 / 72.0;

/// ArcGIS works a map's scale out at 96 dots to the inch and RustGIS at OGC's 0.28 mm pixel: an
/// ArcGIS scale denominator times this is the RustGIS one showing the same view.
pub const ARCGIS_SCALE: f64 = crate::qgis::QGIS_SCALE;

/// What the readers share while a document is read.
pub struct Ctx<'a, 'i> {
    /// The layer (or class, or layout) being read, which notes are about; empty for the map.
    pub layer: String,
    pub report: &'a mut Report,
    /// Turns an image (`base64:…`) into one RustGIS keeps, or says why not.
    pub images: &'a mut ReadImage<'i>,
    /// Finds the coded values of the table a layer's data is in, where whoever reads the document
    /// can look.
    pub codes: Option<&'a mut FindCodes<'i>>,
    /// The folder relative paths start from.
    pub dir: String,
    /// The map being read labels with the Maplex engine, ArcGIS Pro's default, rather than the
    /// standard one (its `generalPlacementProperties`).
    pub maplex: bool,
    /// The priorities of the file's label classes that have one, each once, most important first.
    pub ranks: Vec<i64>,
    /// The addresses of the objects read so far (each a node of the document, which doesn't move
    /// while it is read).
    seen: HashSet<usize>,
    /// Those settled with all they hold ([`Ctx::pass`]).
    passed: HashSet<usize>,
    /// The map being read is a scene: what a flat map has no use for is a loss of one.
    pub scene: bool,
    /// The map being read opens turned from north up.
    pub turned: bool,
    /// A layer of the file goes by time: the settings of its maps' time sliders mean something.
    pub timed: bool,
}

impl<'a, 'i> Ctx<'a, 'i> {
    pub fn new(dir: &str, images: &'a mut ReadImage<'i>, report: &'a mut Report) -> Self {
        Ctx {
            layer: String::new(),
            report,
            images,
            codes: None,
            dir: dir.to_string(),
            maplex: true,
            ranks: Vec::new(),
            seen: HashSet::new(),
            passed: HashSet::new(),
            scene: false,
            turned: false,
            timed: false,
        }
    }

    /// Marks `v` as read (or already noted): the closing walk doesn't report it. What it holds is
    /// marked on its own.
    pub fn seen(&mut self, v: &Value) {
        self.seen.insert(std::ptr::from_ref(v).addr());
    }

    pub fn was_seen(&self, v: &Value) -> bool {
        self.seen.contains(&std::ptr::from_ref(v).addr())
    }

    /// Settles `v` with all it holds: what it sets changes nothing of what is drawn, or was noted
    /// as a whole. The closing walk doesn't look into it.
    pub fn pass(&mut self, v: &Value) {
        self.passed.insert(std::ptr::from_ref(v).addr());
    }

    pub fn was_passed(&self, v: &Value) -> bool {
        self.passed.contains(&std::ptr::from_ref(v).addr())
    }

    /// Forgets which objects were read: before a document of its own is, whose objects may stand
    /// where the last one's did.
    fn forget(&mut self) {
        self.seen.clear();
        self.passed.clear();
    }

    /// Notes a loss about the layer being read.
    pub fn lost(&mut self, kind: NoteKind, code: LossCode, text: impl Into<String>) {
        let layer = std::mem::take(&mut self.layer);
        self.report.lost(&layer, kind, code, text);
        self.layer = layer;
    }

    pub fn dropped(&mut self, code: LossCode, text: impl Into<String>) {
        self.lost(NoteKind::Skipped, code, text);
    }

    pub fn approximated(&mut self, code: LossCode, text: impl Into<String>) {
        self.lost(NoteKind::Approximated, code, text);
    }
}

/// An object's `type`, such as `CIMSolidFill`; empty when it has none.
/// A field's own `type` (`esriFieldTypeDouble`), where a table's columns are listed, names no object.
pub fn kind(v: &Value) -> &str {
    v.get("type").and_then(Value::as_str).filter(|t| !t.starts_with("esri")).unwrap_or_default()
}

/// The text `v` holds at `key`.
fn strs<'v>(v: &'v Value, key: &str) -> Option<&'v str> {
    v.get(key).and_then(Value::as_str)
}

/// The kinds of file read here, by their extensions.
pub const EXTENSIONS: [&str; 4] = ["aprx", "mapx", "lyrx", "pagx"];

/// The kinds of file `project.importArcgis` opens on the desktop: those, and the packages of them.
pub const DESKTOP_EXTENSIONS: [&str; 7] = ["aprx", "mapx", "lyrx", "pagx", "ppkx", "mpkx", "lpkx"];

/// Whether a file name or path is one of theirs, ignoring case.
pub fn is_file(name: &str) -> bool {
    name.rsplit_once('.').is_some_and(|(_, e)| EXTENSIONS.iter().any(|x| e.trim_end().eq_ignore_ascii_case(x)))
}

/// Reads an ArcGIS Pro file (`.lyrx`, `.mapx`, `.pagx`, `.aprx`, told by its content): its maps,
/// each a project of its own, a layer file one of its layers. `dir` is the folder it is in, which
/// its relative paths start from; `images` reads its symbols' pictures. What can't be carried over
/// goes to `report`.
pub fn read_projects(bytes: &[u8], dir: &str, images: &mut ReadImage, report: &mut Report) -> Result<Vec<Project>, String> {
    read_projects_with(bytes, dir, images, None, report)
}

/// Finds the coded values and subtypes of the table a source names.
pub type FindCodes<'i> = dyn FnMut(&Source) -> Option<rustgis_data::arcade::Codes> + 'i;

/// [`read_projects`], its labels and scripts given the coded values `codes` finds.
pub fn read_projects_with<'a, 'i>(
    bytes: &[u8],
    dir: &str,
    images: &'a mut ReadImage<'i>,
    codes: Option<&'a mut FindCodes<'i>>,
    report: &'a mut Report,
) -> Result<Vec<Project>, String> {
    let mut doc = open::open(bytes)?;
    doc.parts.iter_mut().for_each(|p| source::unjoin(&mut p.value));
    report.app = App::ArcGis;
    let mut ctx = Ctx::new(dir, images, report);
    ctx.codes = codes;
    let projects = structure::read(&doc, &mut ctx);
    if projects.is_empty() { Err("the file holds no map, layer or layout".into()) } else { Ok(projects) }
}

#[cfg(test)]
mod tests;
