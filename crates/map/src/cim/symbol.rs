//! `CIMPointSymbol`, `CIMLineSymbol`, `CIMPolygonSymbol` and their symbol layers, effects and
//! marker placements, as RustGIS's symbol with its stacked strokes and fills.

use serde_json::Value;

use super::Ctx;
use crate::Rgba;
use crate::fills::FillLayer;
use crate::symbology::{LineStroke, Symbol};
use rustgis_data::GeometryType;

/// A CIM symbol as RustGIS draws it. Strokes and fills are bottom first and empty when `symbol`
/// alone draws the same.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Drawn {
    pub symbol: Symbol,
    pub strokes: Vec<LineStroke>,
    pub fills: Vec<FillLayer>,
}

/// Reads a symbol, or a `CIMSymbolReference` around one, for features of `geometry`.
pub(super) fn read(_v: &Value, _geometry: GeometryType, _ctx: &mut Ctx) -> Option<Drawn> {
    None
}

/// Reads a colour of any colour model (`CIMRGBColor`, `CIMCMYKColor`, …).
pub(super) fn colour(_v: &Value, _ctx: &mut Ctx) -> Option<Rgba> {
    None
}
