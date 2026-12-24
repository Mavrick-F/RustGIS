//! Data connections (`CIMStandardDataConnection`, `CIMFeatureDatasetDataConnection`,
//! `CIMAGSServiceConnection`, …) as the [`Source`] the engine adds a layer from.

use serde_json::Value;

use super::{Ctx, Source};

pub(super) fn read(_connection: &Value, _ctx: &mut Ctx) -> Source {
    Source::Other { provider: String::new() }
}
