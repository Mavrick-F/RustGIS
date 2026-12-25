//! A feature layer's `renderer` (simple, unique values, class breaks, proportional, heat map,
//! dot density, chart, dictionary) with its visual variables, onto a [`Style`].

use std::collections::{BTreeMap, BTreeSet, HashSet};

use serde_json::Value;

use super::symbol::{self, Drawn, Levels, flag, get, list, num, num_or, ramp, text, word};
use super::{Ctx, PT, Style, kind};
use crate::fills::{FillLayer, FillPattern};
use crate::symbol_by::SymbolBy;
use crate::symbology::{ClassMethod, LineStroke, MAX_EXPRESSION_CLASSES, MAX_PICTURE_BYTES, MarkerRotation, OPEN_BELOW, Renderer};
use crate::{Ramp, Rgba};
use rustgis_data::GeometryType;
use rustgis_data::loss::LossCode;

const APPROXIMATED: LossCode = LossCode::ApproximatedArcgisRenderer;
const DROPPED: LossCode = LossCode::DroppedArcgisRenderer;
/// The most classes read of one renderer.
const MAX_CLASSES: usize = 10_000;
/// Set by the reader of map services: its features are drawn in the data's order, not by class.
pub(super) const DATA_ORDER: &str = "rustgisDataOrder";
/// The shapes a legend draws a class's symbol on (`LegendItemPatch`).
const PATCHES: &[&str] = &[
    "Default",
    "Point",
    "LineHorizontal",
    "LineZigZag",
    "LineAngles",
    "LineArc",
    "LineCurve",
    "LineTrail",
    "LineHydro",
    "LineVertical3D",
    "LineZigZag3D",
    "LineCorkscrew3D",
    "AreaRectangle",
    "AreaRoundedRectangle",
    "AreaPolygon",
    "AreaCircle",
    "AreaEllipse",
    "AreaFootprint",
    "AreaBoundary",
    "AreaHydroPoly",
    "AreaNaturalPoly",
    "AreaSquare",
    "AreaHexagonFlat",
    "AreaHexagonPointy",
    "AreaTrapezium",
    "Custom",
];
/// The classes colours blended along a ramp are drawn in.
const UNCLASSED: usize = 64;

/// Reads a feature layer's renderer, its symbols' layers drawn in the order the layer sets
/// (`symbolLayerDrawing`) where it sets one.
pub(super) fn read_layer(layer: &Value, geometry: GeometryType, style: &mut Style, ctx: &mut Ctx) {
    let Some(v) = get(layer, "renderer") else { return };
    let mut levels = None;
    if let Some(d) = get(layer, "symbolLayerDrawing").filter(|d| kind(d) == "CIMSymbolLayerDrawing") {
        ctx.seen(d);
        let named = list(d, "symbolLayers");
        for l in named {
            if kind(l) == "CIMSymbolLayerIdentifier" {
                ctx.seen(l);
            }
        }
        if flag(d, "useSymbolLayerDrawing") && !named.is_empty() {
            // Listed top first.
            let n = named.len();
            let known: Levels =
                named.iter().enumerate().map(|(i, l)| (text(l, "symbolLayerName").to_string(), (n - 1 - i).min(255) as u8)).collect();
            levels = Some(known);
        }
    }
    read_with(v, geometry, levels.as_ref(), style, ctx);
}

pub(super) fn read(v: &Value, geometry: GeometryType, style: &mut Style, ctx: &mut Ctx) {
    read_with(v, geometry, None, style, ctx);
}

/// Whether the renderer draws sized symbols of polygons above all the map's layers.
fn above_layers(v: &Value) -> bool {
    let sizes = text(v, "classBreakType") == "GraduatedSymbol" && flag(v, "drawGraduatedSymbolsAboveAllLayers");
    let variable = |vv: &Value| kind(vv) == "CIMSizeClassBreaksVisualVariable" && flag(vv, "drawSizeMarkerSymbolsAboveAllLayers");
    sizes || flag(v, "drawProportionalSymbolsAboveAllLayers") || list(v, "visualVariables").iter().any(variable)
}

fn read_with(v: &Value, geometry: GeometryType, levels: Option<&Levels>, style: &mut Style, ctx: &mut Ctx) {
    let mut r = Reader { geometry, levels, style, ctx };
    for k in ["patch", "defaultSymbolPatch"] {
        r.patch(v, k);
    }
    match kind(v) {
        "CIMSimpleRenderer" => {
            r.ctx.seen(v);
            let drawn = r.symbol(get(v, "symbol"));
            r.single(drawn);
        }
        "CIMUniqueValueRenderer" => r.unique(v),
        "CIMClassBreaksRenderer" => r.breaks(v),
        "CIMProportionalRenderer" => r.proportional(v),
        "CIMHeatMapRenderer" => r.heat(v),
        "CIMDotDensityRenderer" | "CIMChartRenderer" | "CIMDictionaryRenderer" => {
            // What lies under its dots, charts or symbols is drawn.
            let (what, base) = match kind(v) {
                "CIMDotDensityRenderer" => ("dot density", get(v, "backgroundSymbol")),
                "CIMChartRenderer" => ("charts on features", get(v, "baseSymbol").or_else(|| get(v, "backgroundSymbol"))),
                _ => ("symbols from a dictionary", None),
            };
            r.ctx.seen(v);
            r.ctx.dropped(DROPPED, format!("{what}, drawn without"));
            if let Some(base) = base {
                let drawn = r.symbol(Some(base));
                r.single(drawn);
            }
        }
        _ => return,
    }
    for vv in list(v, "visualVariables").iter().take(64) {
        r.variable(vv, v);
    }
    if geometry == GeometryType::Polygon && above_layers(v) {
        r.ctx.approximated(APPROXIMATED, "symbols of areas drawn above every layer, drawn with their own");
    }
    r.style.symbol_by.get_or_insert_with(SymbolBy::default);
    r.style.size_by.get_or_insert(None);
    r.style.stroke_levels = Some(levels.is_some());
    // ArcGIS Pro draws unique values class by class, the last on top (and classes of numbers in
    // the data's order), but its older engine didn't ([`DATA_ORDER`]).
    let by_class = matches!(r.style.renderer, Some(Renderer::Unique { .. })) && !flag(v, DATA_ORDER);
    r.style.class_order = Some(if by_class { crate::ClassOrder::LastOnTop } else { crate::ClassOrder::Features });
    r.style.domain_patterns = Some(geometry == GeometryType::Polygon);
    r.style.marker_rotation.get_or_insert(None);
}

struct Reader<'s, 'c, 'a, 'i> {
    geometry: GeometryType,
    levels: Option<&'s Levels>,
    style: &'s mut Style,
    ctx: &'c mut Ctx<'a, 'i>,
}

/// The number `v` holds as `k`: 0 where it has none, as ArcGIS's files leave a 0 out.
pub(super) fn number_kept(v: &Value, k: &str) -> Option<f64> {
    if v.get(k).is_none() { Some(0.0) } else { num(v, k) }
}

impl Reader<'_, '_, '_, '_> {
    /// A symbol, or nothing drawn where there is none.
    fn symbol(&mut self, v: Option<&Value>) -> Drawn {
        v.and_then(|v| symbol::read_at(v, self.geometry, self.levels, self.ctx)).unwrap_or_else(Drawn::hidden)
    }

    fn single(&mut self, d: Drawn) {
        if !d.draws(self.geometry) {
            self.style.draws_nothing = true;
        }
        self.style.renderer = Some(Renderer::Single(d.symbol));
        self.style.line_strokes = Some(d.strokes);
        self.style.fill_layers = Some(d.fills);
    }

    /// Notes a legend patch of another shape than the usual.
    fn patch(&mut self, v: &Value, k: &str) {
        if !matches!(word(v, k, PATCHES, LossCode::ApproximatedArcgisElement, self.ctx), "" | "Default") {
            self.ctx.approximated(LossCode::ApproximatedArcgisElement, "legend patches of other shapes, drawn as the usual one");
        }
    }

    /// The symbol of what is in no class: none where the renderer doesn't draw it.
    fn default_symbol(&mut self, v: &Value) -> Option<Drawn> {
        let s = get(v, "defaultSymbol")?;
        if !flag(v, "useDefaultSymbol") || get(v, "isDefaultSymbolVisible") == Some(&Value::Bool(false)) {
            symbol::off(s, self.ctx, 0);
            return None;
        }
        Some(self.symbol(Some(s))).filter(|d| d.draws(self.geometry))
    }

    /// Unique Values by `field` or `expression`: classes of (value, symbol, label, whether shown).
    fn classes(
        &mut self,
        field: String,
        expression: Option<String>,
        classes: Vec<(String, Drawn, String, bool)>,
        other: Option<Drawn>,
        other_label: Option<String>,
        colours: Ramp,
    ) {
        let mut class_strokes: BTreeMap<String, Vec<LineStroke>> = BTreeMap::new();
        let mut class_fills: BTreeMap<String, Vec<FillLayer>> = BTreeMap::new();
        let mut class_labels = BTreeMap::new();
        let mut off = BTreeSet::new();
        let mut drawn = Vec::with_capacity(classes.len());
        for (key, d, label, shown) in classes {
            let d = if shown { d } else { Drawn::hidden() };
            if !shown {
                off.insert(key.clone());
            }
            if !d.strokes.is_empty() {
                class_strokes.insert(key.clone(), d.strokes);
            }
            if !d.fills.is_empty() {
                class_fills.insert(key.clone(), d.fills);
            }
            if !label.is_empty() && label != key {
                class_labels.insert(key.clone(), label);
            }
            drawn.push((key, d.symbol));
        }
        let other_off = other.is_none();
        let rest = other.unwrap_or_else(Drawn::hidden);
        self.style.other_values |= !other_off;
        self.style.line_strokes = Some(Vec::new());
        self.style.fill_layers = Some(Vec::new());
        self.style.renderer = Some(Renderer::Unique {
            field,
            classes: drawn,
            other: rest.symbol,
            ramp: colours,
            class_labels,
            other_label: other_label.filter(|l| !l.is_empty()),
            class_strokes,
            other_strokes: rest.strokes,
            class_fills,
            other_fills: rest.fills,
            expression,
            keep_order: true,
            off,
            other_off,
        });
    }

    fn unique(&mut self, v: &Value) {
        self.ctx.seen(v);
        let fields: Vec<&str> = list(v, "fields").iter().filter_map(Value::as_str).filter(|f| !f.is_empty()).collect();
        let delimiter = Some(text(v, "fieldDelimiter")).filter(|d| !d.is_empty()).unwrap_or(", ");
        let by = value_of(v, None, self.ctx);
        let (field, expression) = match (fields.as_slice(), get(v, "valueExpressionInfo").and(by)) {
            (_, Some(e)) => (String::new(), Some(e)),
            ([one], None) => (one.to_string(), None),
            (many, None) => (String::new(), Some(joined(many, delimiter))),
        };
        let mut classes: Vec<(String, Drawn, String, bool)> = Vec::new();
        let mut keys = HashSet::new();
        let groups = list(v, "groups");
        if groups.iter().filter(|g| !list(g, "classes").is_empty()).count() > 1 {
            self.ctx.approximated(APPROXIMATED, "groups of unique values, listed as one");
        }
        'all: for g in groups {
            if kind(g) == "CIMUniqueValueGroup" {
                self.ctx.seen(g);
            }
            for c in list(g, "classes") {
                if kind(c) != "CIMUniqueValueClass" {
                    continue;
                }
                self.ctx.seen(c);
                self.patch(c, "patch");
                let drawn = self.symbol(get(c, "symbol"));
                let shown = get(c, "visible").and_then(Value::as_bool) != Some(false);
                for value in list(c, "values") {
                    if kind(value) == "CIMUniqueValue" {
                        self.ctx.seen(value);
                    }
                    let parts: Vec<String> = list(value, "fieldValues").iter().map(printed).collect();
                    let key = parts.join(delimiter);
                    if classes.len() >= MAX_CLASSES {
                        self.ctx.dropped(DROPPED, format!("unique values past the first {MAX_CLASSES}"));
                        break 'all;
                    }
                    // A value twice is drawn as its first class.
                    if keys.insert(key.clone()) {
                        classes.push((key, drawn.clone(), text(c, "label").to_string(), shown));
                    }
                }
            }
        }
        let other = self.default_symbol(v);
        let label = Some(text(v, "defaultLabel").to_string());
        let colours = self.ramp(get(v, "colorRamp"));
        if classes.is_empty() {
            // Everything is in no class.
            self.single(other.unwrap_or_else(Drawn::hidden));
            return;
        }
        if expression.as_ref().is_some_and(|e| e.chars().count() > rustgis_data::query::MAX_LEN) {
            self.ctx.dropped(LossCode::DroppedArcgisExpression, "an expression longer than RustGIS reads, its classes not drawn");
        }
        self.classes(field, expression, classes, other, label, colours);
    }

    fn ramp(&mut self, v: Option<&Value>) -> Ramp {
        // (Random colours: each class keeps its own; only new ones would take others.)
        v.and_then(|r| ramp(r, text(r, "name"), self.ctx)).unwrap_or_default()
    }

    fn breaks(&mut self, v: &Value) {
        self.ctx.seen(v);
        for k in ["authoringInfo", "numberFormat"] {
            if let Some(a) = get(v, k) {
                symbol::off(a, self.ctx, 0);
            }
        }
        let under = get(v, "backgroundSymbol").map(|b| self.symbol(Some(b)));
        let mut found: Vec<(f64, Drawn, String)> = Vec::new();
        for b in list(v, "breaks").iter().take(MAX_CLASSES) {
            if kind(b) != "CIMClassBreak" {
                continue;
            }
            self.ctx.seen(b);
            self.patch(b, "patch");
            let mut d = self.symbol(get(b, "symbol"));
            if let Some(under) = under.as_ref().filter(|_| self.geometry == GeometryType::Polygon) {
                d = over(d, under);
            }
            let Some(bound) = number_kept(b, "upperBound") else { continue };
            found.push((bound, d, text(b, "label").to_string()));
        }
        found.sort_by(|a, b| a.0.total_cmp(&b.0));
        found.dedup_by(|b, a| a.0 == b.0);
        let rest = self.default_symbol(v);
        if let Some(s) = get(v, "exclusionSymbol") {
            symbol::off(s, self.ctx, 0);
        }
        let colours = self.ramp(get(v, "colorRamp"));
        if found.is_empty() {
            self.single(rest.unwrap_or_else(Drawn::hidden));
            return;
        }
        let kind_of =
            word(v, "classBreakType", &["GraduatedColor", "GraduatedSymbol", "UnclassedColor", "Unknown"], APPROXIMATED, self.ctx);
        if kind_of == "UnclassedColor"
            && let Some(vv) = list(v, "visualVariables").iter().find(|vv| kind(vv) == "CIMColorVisualVariable")
            && self.unclassed(vv, v, &found, rest.as_ref())
        {
            return;
        }
        if get(v, "showInAscendingOrder").and_then(Value::as_bool) == Some(false) {
            self.ctx.approximated(APPROXIMATED, "classes listed from the highest, listed from the lowest");
        }
        let low = number_kept(v, "minimumBreak").filter(|m| found.first().is_some_and(|f| *m <= f.0)).unwrap_or(OPEN_BELOW);
        let excluded = text(v, "exclusionClause").trim();
        let Some(by) = value_of(v, None, self.ctx) else {
            self.ctx.dropped(DROPPED, "classes of no field or expression");
            self.single(found.into_iter().next().map_or_else(Drawn::hidden, |f| f.1));
            return;
        };
        let field = plain_field(&by);
        if let Some(field) = field.filter(|_| excluded.is_empty()) {
            self.graduated(field, found, low, rest, colours);
            return;
        }
        // By an expression: each class a WHEN.
        let mut when = String::from("CASE");
        if !excluded.is_empty() {
            when.push_str(&format!(" WHEN {excluded} THEN NULL"));
        }
        if low != OPEN_BELOW {
            when.push_str(&format!(" WHEN {by} < {low} THEN NULL"));
        }
        for (i, (bound, ..)) in found.iter().enumerate() {
            when.push_str(&format!(" WHEN {by} <= {bound} THEN '{}'", i + 1));
        }
        when.push_str(" END");
        if found.len() > MAX_EXPRESSION_CLASSES || when.chars().count() > rustgis_data::query::MAX_LEN {
            self.ctx.dropped(
                LossCode::DroppedArcgisExpression,
                "classes by an expression longer than RustGIS reads, drawn with the first class's symbol",
            );
            self.single(found.into_iter().next().map_or_else(Drawn::hidden, |f| f.1));
            return;
        }
        let classes = found.into_iter().enumerate().map(|(i, (_, d, label))| ((i + 1).to_string(), d, label, true)).collect();
        self.classes(String::new(), Some(when), classes, rest, Some(text(v, "defaultLabel").to_string()), colours);
    }

    fn graduated(&mut self, field: String, found: Vec<(f64, Drawn, String)>, low: f64, rest: Option<Drawn>, colours: Ramp) {
        let mut class_strokes = BTreeMap::new();
        let mut class_fills = BTreeMap::new();
        let mut class_labels = BTreeMap::new();
        for (i, (_, d, label)) in found.iter().enumerate() {
            if !d.strokes.is_empty() {
                class_strokes.insert(i, d.strokes.clone());
            }
            if !d.fills.is_empty() {
                class_fills.insert(i, d.fills.clone());
            }
            if !label.is_empty() {
                class_labels.insert(i, label.clone());
            }
        }
        if rest.as_ref().is_some_and(|r| !r.strokes.is_empty() || !r.fills.is_empty()) {
            self.ctx.approximated(APPROXIMATED, "the symbol of values out of every class, drawn plainer");
        }
        self.style.line_strokes = Some(Vec::new());
        self.style.fill_layers = Some(Vec::new());
        self.style.renderer = Some(Renderer::Graduated {
            field,
            breaks: found.iter().map(|f| f.0).collect(),
            symbols: found.iter().map(|f| f.1.symbol).collect(),
            ramp: colours,
            method: ClassMethod::Manual,
            min: low,
            classes: found.len(),
            class_labels,
            class_strokes,
            class_fills,
            off: BTreeSet::new(),
            // ArcGIS draws what is in no class with this, or not at all.
            rest: Some(rest.unwrap_or_else(Drawn::hidden).symbol),
        });
    }

    /// Colours blended along a ramp from a value to another, as many classes of one colour each.
    /// False when it can't be read so.
    fn unclassed(&mut self, vv: &Value, v: &Value, found: &[(f64, Drawn, String)], rest: Option<&Drawn>) -> bool {
        let Some(shades) = get(vv, "colorRamp").and_then(|r| ramp(r, "", self.ctx)) else { return false };
        let (lo, hi) = (num_or(vv, "minValue", 0.0), num_or(vv, "maxValue", 0.0));
        let Some(field) = value_of(vv, Some(v), self.ctx).filter(|_| hi > lo) else { return false };
        let Some((_, base, _)) = found.first() else { return false };
        self.ctx.seen(vv);
        self.ctx.approximated(APPROXIMATED, format!("unclassed colors, drawn in {UNCLASSED} classes"));
        let mut target = |v: &Value| word(v, "polygonSymbolColorTarget", &["Fill", "Outline", "FillOutline"], APPROXIMATED, self.ctx);
        let target = Some(target(vv)).filter(|t| !t.is_empty()).unwrap_or_else(|| target(v));
        let class = |i: usize| {
            let t = i as f64 / (UNCLASSED - 1) as f64;
            let bound = lo + (hi - lo) * (i + 1) as f64 / UNCLASSED as f64;
            // Past either end, the end's colour.
            (
                if i + 1 == UNCLASSED { crate::symbology::OPEN_ABOVE } else { bound },
                coloured(base, self.geometry, target, shades.at(t)),
                String::new(),
            )
        };
        let classes: Vec<_> = (0..UNCLASSED).map(class).collect();
        match plain_field(&field) {
            Some(f) => self.graduated(f, classes, OPEN_BELOW, rest.cloned(), shades.clone()),
            None => {
                // The class worked out from the value.
                let by = format!("floor(({field} - {lo}) * {UNCLASSED} / {})", hi - lo);
                let last = UNCLASSED - 1;
                let when = format!("CASE WHEN {by} <= 0 THEN '0' WHEN {by} >= {last} THEN '{last}' ELSE to_string(to_int({by})) END");
                let classes = classes.into_iter().enumerate().map(|(i, (_, d, _))| (i.to_string(), d, String::new(), true)).collect();
                self.classes(String::new(), Some(when), classes, rest.cloned(), None, shades.clone());
            }
        }
        true
    }

    fn proportional(&mut self, v: &Value) {
        self.ctx.seen(v);
        let mut d = self.symbol(get(v, "minSymbol"));
        if let Some(b) = get(v, "backgroundSymbol") {
            let under = self.symbol(Some(b));
            if self.geometry == GeometryType::Polygon {
                d = over(d, &under);
            }
        }
        for k in ["defaultSymbol", "exclusionSymbol"] {
            if let Some(s) = get(v, k) {
                symbol::off(s, self.ctx, 0);
            }
        }
        if get(v, "defaultSymbol").is_some() && flag(v, "useDefaultSymbol") {
            self.ctx.approximated(APPROXIMATED, "features without a value under proportional symbols, drawn at the smallest size");
        }
        if num(v, "minDataValue").is_none_or(|m| m <= 0.0) && !sizes(v) {
            self.ctx.approximated(APPROXIMATED, "proportional symbols of no smallest value, all one size");
        }
        let by = value_of(v, None, self.ctx);
        self.single(d);
        // Areas in proportion to the value, the smallest value at the symbol's own size.
        if let (Some(by), Some(min), false) = (by, num(v, "minDataValue").filter(|m| *m > 0.0), sizes(v)) {
            self.sized(&format!("sqrt(max({by}, 0) / {min})"), None);
        }
    }

    /// Sizes the layer's markers, or its lines' widths, by an expression: a factor of their own
    /// size or, `from` to `to` points, a size.
    fn sized(&mut self, by: &str, range: Option<(f64, f64)>) {
        // Beside classes a size of its own fits each; a factor needs the one symbol it's of.
        let s = match (&self.style.renderer, range) {
            (Some(Renderer::Single(s)), _) => *s,
            (Some(Renderer::Unique { .. } | Renderer::Graduated { .. }), Some(_)) => {
                crate::symbology::Symbol::default_for(self.geometry, 0)
            }
            _ => {
                self.ctx.approximated(APPROXIMATED, "sizes by a value beside classes, drawn at each class's size");
                return;
            }
        };
        let stacked = self.style.line_strokes.as_ref().is_some_and(|s| !s.is_empty())
            || self.style.renderer.as_ref().is_some_and(|r| r.any_class_strokes(|s| !s.is_empty()));
        let (own, line) = match self.geometry {
            GeometryType::Polygon | GeometryType::None => {
                self.ctx.approximated(APPROXIMATED, "sizes by a value on polygons, drawn at one size");
                return;
            }
            GeometryType::Polyline => (f64::from(s.stroke_width), true),
            GeometryType::Point => (f64::from(s.size), false),
        };
        // A point's marks grow with it.
        if stacked && line {
            self.ctx.approximated(APPROXIMATED, "widths by a value of symbols of several layers, drawn at one size");
            return;
        }
        let sized = match range {
            Some(_) => format!("({by}) * {PT:.6}"),
            None => format!("({by}) * {own:.4}"),
        };
        let set = self.style.symbol_by.get_or_insert_with(SymbolBy::default);
        if line { set.stroke_width = Some(sized) } else { set.size = Some(sized) }
    }

    fn heat(&mut self, v: &Value) {
        self.ctx.seen(v);
        if self.geometry != GeometryType::Point {
            return;
        }
        let (lo, hi) = crate::effects::HEAT_RADIUS_POINTS;
        self.style.heat = Some(crate::effects::HeatMap {
            radius: (num_or(v, "radius", 25.0) * PT).clamp(lo, hi),
            weight: Some(text(v, "field").to_string()).filter(|f| !f.is_empty()),
            ramp: get(v, "colorScheme").and_then(|r| ramp(r, "", self.ctx)).unwrap_or(Ramp::Inferno),
            ..crate::effects::HeatMap::default()
        });
        self.ctx.approximated(APPROXIMATED, "heat maps, their densest color at the view's densest place");
    }

    /// A visual variable of the renderer `r`.
    /// Sizes by classes of a second value, each its break's symbol's size. False when it has none
    /// that can be read.
    fn size_classes(&mut self, v: &Value, r: &Value) -> bool {
        let own = word(v, "variableType", &["None", "Expression", "Random", "Proportional", "Graduated"], APPROXIMATED, self.ctx);
        let breaks: Vec<(f64, f64)> = list(v, "breaks")
            .iter()
            .take(65)
            .filter_map(|b| {
                let s = get(b, "symbol").map(|s| get(s, "symbol").unwrap_or(s))?;
                let size = list(s, "symbolLayers").iter().filter_map(|l| num(l, "size")).fold(0.0, f64::max);
                Some((number_kept(b, "upperBound")?, size)).filter(|b| b.0.is_finite() && b.1 > 0.0)
            })
            .collect();
        if own != "Expression" && (breaks.is_empty() || breaks.len() > 64) {
            return false;
        }
        let Some(by) = value_of(v, Some(r), self.ctx) else { return false };
        self.ctx.seen(v);
        // What it holds of the breaks beyond their sizes is their legend's.
        for k in ["breaks", "templateSymbol", "numberFormat", "defaultSymbol"] {
            if let Some(held) = get(v, k) {
                symbol::off(held, self.ctx, 0);
            }
        }
        let by = if own == "Expression" {
            by
        } else {
            let whens: String = breaks.iter().map(|(to, size)| format!(" WHEN {by} <= {to} THEN {size}")).collect();
            format!("CASE{whens} END")
        };
        self.sized(&by, Some((0.0, 0.0)));
        true
    }

    fn variable(&mut self, v: &Value, r: &Value) {
        if self.ctx.was_seen(v) {
            return;
        }
        if let Some(a) = get(v, "authoringInfo") {
            symbol::off(a, self.ctx, 0);
        }
        match kind(v) {
            "CIMSizeVisualVariable" => {
                self.ctx.seen(v);
                let Some(by) = value_of(v, Some(r), self.ctx) else { return };
                let how = word(v, "variableType", &["None", "Expression", "Random", "Proportional", "Graduated"], APPROXIMATED, self.ctx);
                match how {
                    "None" => return,
                    // The value is the size.
                    "Expression" => return self.sized(&by, Some((0.0, 0.0))),
                    "Random" => {
                        self.ctx.approximated(APPROXIMATED, "random sizes, drawn at one size");
                        return;
                    }
                    "Proportional" => self.ctx.approximated(APPROXIMATED, "sizes in proportion to a value, drawn between two sizes"),
                    _ => {}
                }
                let (a, b) = (num_or(v, "minSize", 0.0), num_or(v, "maxSize", 0.0));
                let (lo, hi) = (num_or(v, "minValue", 0.0), num_or(v, "maxValue", 0.0));
                if !(hi > lo && b > 0.0) {
                    self.ctx.approximated(APPROXIMATED, "sizes by a value without a range, drawn at one size");
                    return;
                }
                if text(v, "target").eq_ignore_ascii_case("outline") {
                    if self.geometry == GeometryType::Polygon && matches!(self.style.renderer, Some(Renderer::Single(_))) {
                        let set = self.style.symbol_by.get_or_insert_with(SymbolBy::default);
                        set.stroke_width = Some(format!("scale_linear({by}, {lo}, {hi}, {a}, {b}) * {PT:.6}"));
                    } else {
                        self.ctx.approximated(APPROXIMATED, "outline widths by a value, drawn at one width");
                    }
                    return;
                }
                self.sized(&format!("scale_linear({by}, {lo}, {hi}, {a}, {b})"), Some((a, b)));
            }
            "CIMRotationVisualVariable" => {
                self.ctx.seen(v);
                for k in ["visualVariableInfoX", "visualVariableInfoY"] {
                    if let Some(i) = get(v, k) {
                        symbol::off(i, self.ctx, 0);
                    }
                }
                let Some(info) = get(v, "visualVariableInfoZ") else { return };
                if kind(info) == "CIMVisualVariableInfo" {
                    self.ctx.seen(info);
                }
                let Some(by) = value_of(info, None, self.ctx) else { return };
                if self.geometry != GeometryType::Point {
                    self.ctx.approximated(APPROXIMATED, "symbols other than points turned by a value, drawn unturned");
                    return;
                }
                // Clockwise from north, or anticlockwise from east.
                let arithmetic = word(v, "rotationTypeZ", &["Geographic", "Arithmetic"], APPROXIMATED, self.ctx) == "Arithmetic";
                match plain_field(&by).filter(|_| !arithmetic) {
                    Some(field) => self.style.marker_rotation = Some(Some(MarkerRotation { field, counterclockwise: false })),
                    None => {
                        let set = self.style.symbol_by.get_or_insert_with(SymbolBy::default);
                        set.angle = Some(if arithmetic { format!("90 - ({by})") } else { by });
                    }
                }
            }
            "CIMColorVisualVariable" => {
                let base = match &self.style.renderer {
                    Some(Renderer::Single(s)) => Drawn {
                        symbol: *s,
                        strokes: self.style.line_strokes.clone().unwrap_or_default(),
                        fills: self.style.fill_layers.clone().unwrap_or_default(),
                    },
                    _ => {
                        self.ctx.seen(v);
                        self.ctx.approximated(APPROXIMATED, "colors by a value beside classes, drawn in each class's color");
                        return;
                    }
                };
                if !self.unclassed(v, r, &[(0.0, base, String::new())], None) {
                    self.ctx.seen(v);
                    self.ctx.approximated(APPROXIMATED, "colors by a value RustGIS can't read, drawn in one color");
                }
            }
            "CIMTransparencyVisualVariable" => {
                self.ctx.seen(v);
                self.ctx.approximated(APPROXIMATED, "transparency by a value, drawn as the symbols have it");
            }
            "CIMSizeClassBreaksVisualVariable" if self.geometry == GeometryType::Point && self.size_classes(v, r) => {}
            "CIMSizeClassBreaksVisualVariable" | "CIMMultilevelColorVisualVariable" | "CIMColorClassBreaksVisualVariable" => {
                self.ctx.seen(v);
                self.ctx.approximated(APPROXIMATED, "classes of sizes or colors by a second value, not drawn");
            }
            _ => {}
        }
    }
}

/// Whether a renderer's sizes come from a size visual variable.
fn sizes(v: &Value) -> bool {
    list(v, "visualVariables")
        .iter()
        .any(|vv| kind(vv) == "CIMSizeVisualVariable" && num_or(vv, "maxValue", 0.0) > num_or(vv, "minValue", 0.0))
}

/// `top` over the polygon `under`.
fn over(top: Drawn, under: &Drawn) -> Drawn {
    let as_fills = |d: &Drawn| {
        let mut fills = d.fills.clone();
        if fills.is_empty() && d.symbol.fill.a() > 0 {
            fills.push(FillLayer { color: Some(d.symbol.fill), pattern: FillPattern::Solid, level: None });
        }
        if d.symbol.stroke.a() > 0 && d.symbol.stroke_width > 0.0 {
            let stroke = LineStroke { color: Some(d.symbol.stroke), width: Some(d.symbol.stroke_width), ..LineStroke::default() };
            fills.push(FillLayer { color: Some(d.symbol.stroke), pattern: FillPattern::Outline { stroke }, level: None });
        }
        fills
    };
    let mut fills = as_fills(under);
    fills.extend(as_fills(&top));
    let mut out = top;
    out.symbol.stroke = Rgba::TRANSPARENT;
    out.symbol.stroke_width = 0.0;
    out.fills = fills;
    out
}

/// `d` in the colour `c`: its area's (or, by `target`, its edge's, or both), a line's or a marker's.
fn coloured(d: &Drawn, geometry: GeometryType, target: &str, c: Rgba) -> Drawn {
    let mut d = d.clone();
    if geometry == GeometryType::Polygon && target.contains("Outline") {
        d.symbol.stroke = c;
        for f in &mut d.fills {
            if let FillPattern::Outline { stroke } = &mut f.pattern {
                (f.color, stroke.color) = (Some(c), Some(c));
            }
        }
        if target == "Outline" {
            return d;
        }
    }
    if geometry == GeometryType::Polyline {
        d.symbol.stroke = c;
        if let Some(top) = d.strokes.last_mut() {
            top.color = Some(c);
        }
        return d;
    }
    d.symbol.fill = c;
    if let Some(f) = d.fills.iter_mut().rev().find(|f| f.pattern == FillPattern::Solid) {
        f.color = Some(c);
    }
    if let Some(s) = d.strokes.last_mut() {
        s.color = Some(c);
    }
    d
}

/// A unique value as RustGIS prints the attribute.
fn printed(v: &Value) -> String {
    match v {
        Value::Null => "<Null>".into(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

pub(super) fn quoted(field: &str) -> String {
    format!("\"{}\"", field.replace('"', "\"\""))
}

/// Several fields' values as text with `delimiter` between, null as ArcGIS writes it.
fn joined(fields: &[&str], delimiter: &str) -> String {
    let text = |f: &&str| format!("coalesce(to_string({}), '<Null>')", quoted(f));
    let between = format!(", '{}', ", delimiter.replace('\'', "''"));
    format!("concat({})", fields.iter().map(text).collect::<Vec<_>>().join(&between))
}

/// The field an expression is alone.
fn plain_field(by: &str) -> Option<String> {
    let inner = by.strip_prefix('"')?.strip_suffix('"')?;
    let name = inner.replace("\"\"", "\u{0}");
    (!name.contains('"')).then(|| name.replace('\u{0}', "\""))
}

/// The value a renderer or visual variable goes by, in RustGIS's expression language: its Arcade
/// expression, `[field]` expression or field, normalized; `outer`'s where it has none of its own.
fn value_of(v: &Value, outer: Option<&Value>, ctx: &mut Ctx) -> Option<String> {
    let by = source(v, ctx).or_else(|| outer.and_then(|o| source(o, ctx)))?;
    let of = if get(v, "normalizationType").is_some() { v } else { outer.unwrap_or(v) };
    Some(match word(of, "normalizationType", &["Field", "Log", "PercentOfTotal", "Nothing"], APPROXIMATED, ctx) {
        "Field" => match Some(text(of, "normalizationField")).filter(|f| !f.is_empty()) {
            Some(n) => format!("{by} / nullif({}, 0)", quoted(n)),
            None => by,
        },
        "Log" => format!("log10({by})"),
        "PercentOfTotal" => match num(of, "normalizationTotal").filter(|t| *t != 0.0) {
            Some(total) => format!("{by} * 100 / {total}"),
            None => by,
        },
        _ => by,
    })
}

fn source(v: &Value, ctx: &mut Ctx) -> Option<String> {
    if let Some(info) = get(v, "valueExpressionInfo") {
        if kind(info) == "CIMExpressionInfo" {
            ctx.seen(info);
        }
        let e = text(info, "expression").trim();
        if !e.is_empty() && e.len() <= MAX_PICTURE_BYTES {
            return Some(match arcade_field(e) {
                Some(f) => quoted(f),
                None => format!("arcade('{}')", e.replace('\'', "''")),
            });
        }
    }
    let e = text(v, "expression").trim();
    if !e.is_empty() {
        let name = e.strip_prefix('[').and_then(|e| e.strip_suffix(']')).filter(|e| !e.contains(['[', ']']));
        return match name {
            Some(f) => Some(quoted(f)),
            None => arcade_field(e).map(quoted).or_else(|| Some(format!("arcade('{}')", e.replace('\'', "''")))),
        };
    }
    Some(text(v, "field")).filter(|f| !f.is_empty()).map(quoted)
}

/// The field an Arcade expression is no more than: `$feature.name` or `$feature["name"]`.
fn arcade_field(e: &str) -> Option<&str> {
    let e = e.trim().trim_end_matches(';').trim();
    let rest = e.strip_prefix("$feature")?;
    if let Some(name) = rest.strip_prefix('.') {
        return (!name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || c == '_')).then_some(name);
    }
    let inner = rest.strip_prefix('[')?.strip_suffix(']')?.trim();
    let q = inner.chars().next().filter(|c| matches!(c, '"' | '\''))?;
    inner.strip_prefix(q)?.strip_suffix(q).filter(|n| !n.is_empty() && !n.contains(['"', '\'', '\\']))
}
