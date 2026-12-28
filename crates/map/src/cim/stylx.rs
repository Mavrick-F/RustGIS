//! One ITEMS.CONTENT object at a time. Symbol and ramp types follow the
//! Esri CIM v2/v3 symbol and colour specifications, as for layer documents.
use super::{Coverage, Resources, Style, document, renderer};
use crate::{
    color::{CustomRamp, RampKind},
    qgis::Report,
};
use rustgis_data::GeometryType;

pub enum Swatch {
    Symbol(GeometryType, Box<Style>),
    Ramp(CustomRamp),
}

/// Parse only one bounded item. A library never needs its own tree of all symbols.
pub fn swatch(bytes: &[u8], name: &str, resources: Resources, report: &mut Report) -> Result<Swatch, String> {
    document::parse(bytes, |root| {
        let mut c = Coverage { name: name.to_owned(), report, resources, placements: Default::default() };
        let geometry = match root.kind() {
            "CIMLineSymbol" => GeometryType::Polyline,
            "CIMPointSymbol" => GeometryType::Point,
            "CIMPolygonSymbol" => GeometryType::Polygon,
            "CIMLinearContinuousColorRamp" | "CIMMultipartColorRamp" => {
                let parts = if root.kind() == "CIMMultipartColorRamp" {
                    c.rest(root, &["colorRamps"]);
                    root.list("colorRamps")
                } else {
                    vec![root]
                };
                let mut stops = Vec::new();
                for part in parts {
                    super::check()?;
                    if part.kind() != "CIMLinearContinuousColorRamp" || stops.len() >= 256 {
                        return Err("unsupported ramp".into());
                    }
                    c.rest(part, &["fromColor", "toColor"]);
                    for key in ["fromColor", "toColor"] {
                        let color = part.get(key);
                        if !matches!(color.kind(), "CIMRGBColor" | "CIMGrayColor" | "CIMHSVColor" | "CIMCMYKColor") {
                            return Err("unsupported colour space".into());
                        }
                        let ink = renderer::colour(color, &mut c);
                        if key == "fromColor" && !stops.is_empty() {
                            if stops.last() != Some(&(None, ink)) {
                                return Err("discontinuous ramp".into());
                            }
                        } else {
                            stops.push((None, ink));
                        }
                    }
                }
                let ramp = CustomRamp::new(name, RampKind::Sequential, stops)?;
                return Ok(Swatch::Ramp(ramp));
            }
            _ => return Err("unsupported style item".into()),
        };
        let mut style = Style::default();
        style.renderer = renderer::single(root, &mut c, &mut style)?.ok_or("no usable ink").map(Some)?;
        Ok(Swatch::Symbol(geometry, Box::new(style)))
    })
}
