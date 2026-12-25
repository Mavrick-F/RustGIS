//! ArcGIS Pro's styles (`.stylx`): an SQLite database whose `ITEMS` table holds a CIM object a
//! row, with its name, category and class number.

use std::ops::ControlFlow;

use serde_json::{Value, json};

use super::{Ctx, Style, coverage, renderer};
use rustgis_data::GeometryType;
use rustgis_data::loss::LossCode;
use rustgis_data::sqlite::{Db, Val};

/// The most items of a style looked at, and the longest names kept.
const MAX_ITEMS: usize = 200_000;
const MAX_NAME: usize = 200;
/// The most bytes of the items kept to be read.
const MAX_KEPT: usize = 256 << 20;

/// What an item of a style is, by its class number.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ItemKind {
    Colour,
    ColourScheme,
    Symbol(GeometryType),
    TextSymbol,
    LabelPlacement,
    /// A north arrow, scale bar, legend, grid or another part of a layout.
    LayoutItem,
    Other,
}

impl ItemKind {
    fn of(class: i64) -> ItemKind {
        match class {
            1 => ItemKind::Colour,
            2 => ItemKind::ColourScheme,
            3 => ItemKind::Symbol(GeometryType::Point),
            4 => ItemKind::Symbol(GeometryType::Polyline),
            5 => ItemKind::Symbol(GeometryType::Polygon),
            6 => ItemKind::TextSymbol,
            9 | 10 => ItemKind::LabelPlacement,
            7 | 8 | 11..=20 => ItemKind::LayoutItem,
            _ => ItemKind::Other,
        }
    }

    /// Its name in an answer.
    pub fn id(self) -> &'static str {
        match self {
            ItemKind::Colour => "color",
            ItemKind::ColourScheme => "colorScheme",
            ItemKind::Symbol(GeometryType::Point) => "pointSymbol",
            ItemKind::Symbol(GeometryType::Polyline) => "lineSymbol",
            ItemKind::Symbol(_) => "polygonSymbol",
            ItemKind::TextSymbol => "textSymbol",
            ItemKind::LabelPlacement => "labelPlacement",
            ItemKind::LayoutItem => "layoutItem",
            ItemKind::Other => "other",
        }
    }
}

/// One item of a style, its object read when asked for ([`Item::object`]).
#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub name: String,
    pub category: String,
    pub kind: ItemKind,
    content: Vec<u8>,
}

/// Whether a file is an SQLite database, as a style is.
pub fn is_style(bytes: &[u8]) -> bool {
    bytes.starts_with(b"SQLite format 3\0")
}

/// A style's items, in its order; with how many more it holds past those looked at. Those of a
/// kind `want` refuses are listed without what they hold.
pub fn items(bytes: &[u8], want: impl Fn(ItemKind) -> bool) -> Result<(Vec<Item>, usize), String> {
    let db = Db::open(bytes)?;
    let table = db.table("ITEMS").map_err(|_| "not an ArcGIS Pro style (.stylx): it has no ITEMS table".to_string())?;
    let at = |name: &str| table.columns.iter().position(|c| c.name.eq_ignore_ascii_case(name));
    let (Some(class), Some(name), Some(content)) = (at("CLASS"), at("NAME"), at("CONTENT")) else {
        return Err("not an ArcGIS Pro style (.stylx): its ITEMS table has other columns".into());
    };
    let category = at("CATEGORY");
    let text = |row: &[Val], at: Option<usize>| {
        at.and_then(|i| row.get(i)).and_then(Val::text).map(|t| t.trim().chars().take(MAX_NAME).collect::<String>()).unwrap_or_default()
    };
    let (mut out, mut past, mut kept) = (Vec::new(), 0usize, 0usize);
    db.rows(&table, |_, row| {
        if rustgis_data::progress::check().is_err() {
            return ControlFlow::Break(());
        }
        let kind = ItemKind::of(match row.get(class) {
            Some(Val::Int(n)) => *n,
            _ => 0,
        });
        let held = match row.get(content) {
            _ if !want(kind) => Vec::new(),
            Some(Val::Text(t)) => t.as_bytes().to_vec(),
            Some(Val::Blob(b) | Val::BadText(b)) => b.clone(),
            _ => Vec::new(),
        };
        kept = kept.saturating_add(held.len());
        if out.len() >= MAX_ITEMS || kept > MAX_KEPT {
            past += 1;
        } else {
            out.push(Item { name: text(row, Some(name)), category: text(row, category), kind, content: held });
        }
        ControlFlow::Continue(())
    })?;
    rustgis_data::progress::check().map_err(|e| e.to_string())?;
    Ok((out, past))
}

impl Item {
    /// The CIM object it holds: JSON, in a zip archive or as it is.
    fn object(&self) -> Result<Value, String> {
        if self.content.starts_with(b"PK") {
            let (_, bytes) = rustgis_data::zip::read_matching_within(&self.content, |_| true, super::open::MAX_PART)?
                .into_iter()
                .next()
                .ok_or("its archive is empty")?;
            return super::open::part(&bytes);
        }
        super::open::part(&self.content)
    }

    /// The symbol it holds as a layer's style of one symbol; what isn't carried over goes to
    /// `ctx`'s report. `None` for an item that isn't a symbol, or doesn't read (noted).
    pub fn style(&self, ctx: &mut Ctx) -> Option<Style> {
        let ItemKind::Symbol(geometry) = self.kind else { return None };
        ctx.layer.clone_from(&self.name);
        let symbol = match self.object() {
            Ok(v) => v,
            Err(e) => {
                ctx.dropped(LossCode::DroppedArcgisSymbol, format!("the symbol ({e})"));
                return None;
            }
        };
        let whole = json!({"type": "CIMSimpleRenderer", "symbol": {"type": "CIMSymbolReference", "symbol": symbol}});
        let mut style = Style::default();
        renderer::read(&whole, geometry, &mut style, ctx);
        coverage::report_unread(&whole, ctx);
        // (The next object may stand where this one stood.)
        ctx.forget();
        style.renderer.is_some().then_some(style)
    }

    /// The colour scheme it holds.
    pub fn ramp(&self, ctx: &mut Ctx) -> Option<crate::Ramp> {
        if self.kind != ItemKind::ColourScheme {
            return None;
        }
        ctx.layer.clone_from(&self.name);
        let v = match self.object() {
            Ok(v) => v,
            Err(e) => {
                ctx.dropped(LossCode::DroppedArcgisSymbol, format!("the colour scheme ({e})"));
                return None;
            }
        };
        let ramp = super::symbol::ramp(&v, &self.name, ctx);
        coverage::report_unread(&v, ctx);
        ctx.forget();
        ramp
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::qgis::Report;

    // (A whole one is read by the engine's tests, which can write SQLite.)
    #[test]
    fn what_is_no_style_is_refused() {
        assert!(items(b"SQLite format 3\0 but cut", |_| true).is_err());
        assert!(items(b"{}", |_| true).is_err());
        assert!(!is_style(b"PK"));
    }

    #[test]
    fn a_symbol_reads_as_a_style_and_one_that_doesnt_is_noted() {
        let (mut report, mut images) = (Report::default(), |_: &str, _: Option<&crate::qgis::SvgColours>| Err(("unused", false)));
        let mut ctx = Ctx::new("", &mut images, &mut report);
        let bad = Item {
            name: "Pin".into(),
            category: String::new(),
            kind: ItemKind::Symbol(GeometryType::Point),
            content: b"{\"type\": ".to_vec(),
        };
        assert!(bad.style(&mut ctx).is_none());
        assert_eq!(report.notes.len(), 1);
        assert_eq!(report.notes[0].layer, "Pin");
        assert_eq!(report.notes[0].loss, Some(LossCode::DroppedArcgisSymbol));
    }
}
