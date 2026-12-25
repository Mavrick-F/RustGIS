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
#[cfg(test)]
mod raster_tests;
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

use std::collections::{HashMap, HashSet};
pub use symbol::{FindGlyph, FontGlyph, Seg as GlyphSeg};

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
    /// Looks in the layers' data, where whoever reads the document can.
    pub look: Option<&'a mut (dyn LookUp + 'i)>,
    /// The data of the raster layer being read.
    pub raster: Option<Source>,
    /// Finds characters in the fonts installed here, where whoever reads the document can look.
    pub glyphs: Option<symbol::FindGlyph>,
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
    /// The layer being read sizes its symbols in metres on the ground, which its reference scale
    /// carries.
    pub ground_sizes: bool,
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
            look: None,
            raster: None,
            glyphs: None,
            dir: dir.to_string(),
            maplex: true,
            ranks: Vec::new(),
            seen: HashSet::new(),
            passed: HashSet::new(),
            scene: false,
            ground_sizes: false,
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
    read_projects_with(bytes, dir, images, None, None, report)
}

/// Looks in the data of a document's layers for what the document leaves to it.
pub trait LookUp {
    /// The coded values and subtypes of the table a source names.
    fn codes(&mut self, source: &Source) -> Option<rustgis_data::arcade::Codes>;

    /// The cell values each value of `field` (as [`table_value`] writes it) stands for in a raster's
    /// attribute table; `None` without the table or the field.
    fn cells(&mut self, source: &Source, field: &str) -> Option<HashMap<String, Vec<f64>>>;
}

/// A value of a raster's attribute table as classes and table are matched by it: a number however
/// it is written, else the text without the spaces round it.
pub fn table_value(text: &str) -> String {
    let text = text.trim();
    text.parse::<f64>().ok().filter(|n| n.is_finite()).map_or_else(|| text.to_string(), |n| (n + 0.0).to_string())
}

/// [`read_projects`], its labels and scripts given the coded values `look` finds, and its
/// character markers the shapes `glyphs` finds in the fonts installed here.
pub fn read_projects_with<'a, 'i>(
    bytes: &[u8],
    dir: &str,
    images: &'a mut ReadImage<'i>,
    look: Option<&'a mut (dyn LookUp + 'i)>,
    glyphs: Option<symbol::FindGlyph>,
    report: &'a mut Report,
) -> Result<Vec<Project>, String> {
    let mut doc = open::open(bytes)?;
    doc.parts.iter_mut().for_each(|p| source::unjoin(&mut p.value));
    report.app = App::ArcGis;
    let mut ctx = Ctx::new(dir, images, report);
    ctx.look = look;
    ctx.glyphs = glyphs;
    let projects = structure::read(&doc, &mut ctx);
    if projects.is_empty() { Err("the file holds no map, layer or layout".into()) } else { Ok(projects) }
}

#[cfg(test)]
mod tests;
