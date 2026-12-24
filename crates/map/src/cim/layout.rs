//! Page layouts (`CIMLayout`, `.pagx`): page, map frames, legends, scale bars, north arrows,
//! text, pictures, graphics, tables and map series, as [`ProjectLayout`]s.

use serde_json::Value;

use super::{Ctx, ProjectLayout};

pub(super) fn read(_layout: &Value, _ctx: &mut Ctx) -> Option<ProjectLayout> {
    None
}
