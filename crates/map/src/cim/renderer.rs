//! A feature layer's `renderer` (simple, unique values, class breaks, proportional, heat map,
//! dot density, chart, dictionary) with its visual variables, onto a [`Style`].

use serde_json::Value;

use super::{Ctx, Style};
use rustgis_data::GeometryType;

pub(super) fn read(_v: &Value, _geometry: GeometryType, _style: &mut Style, _ctx: &mut Ctx) {}
