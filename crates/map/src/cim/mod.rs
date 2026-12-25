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

pub mod coverage;
mod labels;
mod layout;
mod open;
mod raster;
mod renderer;
mod source;
mod structure;
#[cfg(test)]
mod style_tests;
mod symbol;
pub mod types;
mod webmap;

use std::collections::HashSet;

use serde_json::Value;

pub use crate::qgis::{NoteKind, Project, ProjectGroup, ProjectLayer, ProjectLayout, ReadImage, Report, Source, Style};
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
    /// The folder relative paths start from.
    pub dir: String,
    /// The map being read labels with the Maplex engine, ArcGIS Pro's default, rather than the
    /// standard one (its `generalPlacementProperties`).
    pub maplex: bool,
    /// The addresses of the objects read so far (each a node of the document, which doesn't move
    /// while it is read).
    seen: HashSet<usize>,
}

impl<'a, 'i> Ctx<'a, 'i> {
    pub fn new(dir: &str, images: &'a mut ReadImage<'i>, report: &'a mut Report) -> Self {
        Ctx { layer: String::new(), report, images, dir: dir.to_string(), maplex: true, seen: HashSet::new() }
    }

    /// Marks `v` as read (or already noted): the closing walk doesn't report it. What it holds is
    /// marked on its own.
    pub fn seen(&mut self, v: &Value) {
        self.seen.insert(std::ptr::from_ref(v).addr());
    }

    pub fn was_seen(&self, v: &Value) -> bool {
        self.seen.contains(&std::ptr::from_ref(v).addr())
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
pub fn kind(v: &Value) -> &str {
    v.get("type").and_then(Value::as_str).unwrap_or_default()
}
