//! `labelClasses` (`CIMLabelClass`) with their text symbols and standard or Maplex placement, as
//! a layer's [`Labeling`].

use serde_json::Value;

use super::Ctx;
use crate::symbology::Labeling;
use rustgis_data::GeometryType;

/// `layer` is the layer definition: its `labelClasses` and `labelVisibility`.
pub(super) fn read(_layer: &Value, _geometry: GeometryType, _ctx: &mut Ctx) -> Option<Labeling> {
    None
}
