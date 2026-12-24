//! Raster colorizers (`CIMRasterStretchColorizer`, `…ClassifyColorizer`, `…UniqueValueColorizer`,
//! `…RGBColorizer`, …) onto a [`Style`]'s raster settings.

use serde_json::Value;

use super::{Ctx, Style};

pub(super) fn read(_colorizer: &Value, _style: &mut Style, _ctx: &mut Ctx) {}
