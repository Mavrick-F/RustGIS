//! A layer definition's `labelClasses`.

pub(super) mod expression;
mod placement;
pub(super) mod text;

use serde_json::Value;

use super::{ARCGIS_SCALE, Ctx, kind};
use crate::layout::{MAX_LETTER_SPACING, MIN_LETTER_SPACING, TextAlign};
use crate::symbology::{
    DEFAULT_LABEL_CLASS, DEFAULT_LABEL_CLEARANCE, DEFAULT_LABEL_WEIGHT, LABEL_OFFSET, LABEL_SIZE, LabelClass, LabelPlacement, Labeling,
    MAX_LABEL_CLASSES,
};
use rustgis_data::GeometryType;
use rustgis_data::loss::LossCode;
use text::{LABELS, num, object, word};

/// The classes a layer labels with, in order; `None` for a layer with none.
pub(super) fn read(layer: &Value, geometry: GeometryType, ctx: &mut Ctx) -> Option<Labeling> {
    let classes = text::list(layer, "labelClasses");
    if classes.is_empty() || geometry == GeometryType::None {
        return None;
    }
    let mut obstacle_weight = 0;
    let mut made: Vec<LabelClass> = Vec::new();
    for c in classes.iter().filter(|c| kind(c) == "CIMLabelClass").take(MAX_LABEL_CLASSES - 1) {
        ctx.seen(c);
        let (mut class, weight) = read_class(c, geometry, ctx);
        class.name = unused_name(&class.name, &made);
        obstacle_weight = obstacle_weight.max(weight);
        made.push(class);
    }
    if classes.len() > MAX_LABEL_CLASSES - 1 {
        ctx.dropped(
            LossCode::DroppedArcgisLabel,
            format!("{} label classes past the first {}", classes.len() + 1 - MAX_LABEL_CLASSES, MAX_LABEL_CLASSES - 1),
        );
    }
    let enabled = text::flag(layer, "labelVisibility");
    let mut classes = made;
    // One class that takes every feature is the layer's default class.
    let default = if classes.len() == 1 {
        LabelClass { name: DEFAULT_LABEL_CLASS.to_string(), ..classes.pop()? }
    } else {
        LabelClass { name: DEFAULT_LABEL_CLASS.to_string(), visible: false, where_: None, ..classes.first()?.clone() }
    };
    Some(Labeling { enabled, default, classes, obstacle_weight })
}

/// `name`, or `name 2`, … when a class (or the default one) has it, in any letter case.
fn unused_name(name: &str, made: &[LabelClass]) -> String {
    let name = if name.trim().is_empty() { "Class" } else { name.trim() };
    let name: String = name.chars().filter(|c| !c.is_control()).take(200).collect();
    let used = |n: &str| {
        let n = n.to_lowercase();
        n == DEFAULT_LABEL_CLASS.to_lowercase() || made.iter().any(|c| c.name.to_lowercase() == n)
    };
    if !used(&name) {
        return name;
    }
    (2..=MAX_LABEL_CLASSES + 2).map(|i| format!("{name} {i}")).find(|n| !used(n)).unwrap_or(name)
}

/// One class, and how much labels keep off the layer's features for it.
fn read_class(c: &Value, geometry: GeometryType, ctx: &mut Ctx) -> (LabelClass, u8) {
    let look = object(c, "textSymbol").map(|t| text::read(t, LABELS, ctx)).unwrap_or_default();
    let said = expression::read(word(c, "expressionEngine"), word(c, "expression"));
    if said.unread {
        let (engine, shown) = (word(c, "expressionEngine"), expression::shown(word(c, "expression")));
        if said.field.is_empty() {
            ctx.dropped(LossCode::DroppedArcgisExpression, format!("a label expression in {engine} that isn't read: {shown}"));
        } else {
            ctx.dropped(
                LossCode::DroppedArcgisExpression,
                format!("a label expression in {engine} that isn't read, labelled by \"{}\" alone: {shown}", said.field),
            );
        }
    }
    if said.tags > 0 {
        ctx.dropped(LossCode::DroppedArcgisLabel, "text formatting tags inside a label expression".to_string());
    }
    if !matches!(word(c, "featuresToLabel"), "" | "AllVisibleFeatures") {
        ctx.dropped(LossCode::DroppedArcgisLabel, "labelling only the features of one representation or symbol class".to_string());
    }
    let mut expr = said.expr;
    if look.capitals {
        let text = expr.take().unwrap_or_else(|| expression::field_name(&said.field));
        expr = Some(format!("upper({text})"));
    }
    let too_long = |t: &String| t.len() > rustgis_data::query::MAX_LEN;
    if expr.as_ref().is_some_and(too_long) {
        ctx.dropped(LossCode::DroppedArcgisExpression, "a label expression too long to keep".to_string());
        expr = None;
    }
    let mut where_ = Some(word(c, "whereClause").trim().to_string()).filter(|w| !w.is_empty());
    let mut visible = c.get("visibility").and_then(Value::as_bool).unwrap_or(false) && (expr.is_some() || !said.field.is_empty());
    if where_.as_ref().is_some_and(too_long) {
        ctx.dropped(LossCode::DroppedArcgisExpression, "a label class whose clause is too long to keep, left hidden".to_string());
        (where_, visible) = (None, false);
    }
    let size = look.size.clamp(*LABEL_SIZE.start(), *LABEL_SIZE.end());
    if (size - look.size).abs() > 1e-6 {
        let text = format!("labels {} points high, drawn at {size}", look.size);
        ctx.approximated(LossCode::ApproximatedArcgisLabel, text);
    }
    let offset = |v: f64| v.clamp(*LABEL_OFFSET.start(), *LABEL_OFFSET.end()) as f32;
    let scale = |key: &str| num(c, key).filter(|s| *s > 0.0).map(|s| s * ARCGIS_SCALE);
    let mut class = LabelClass {
        name: word(c, "name").to_string(),
        visible,
        where_,
        field: said.field,
        size: size as f32,
        color: look.color,
        halo: look.halo.is_some(),
        bold: look.bold || said.bold,
        min_scale: scale("minimumScale"),
        max_scale: scale("maximumScale"),
        closest: None,
        farthest: None,
        placement: LabelPlacement::Auto,
        other_positions: false,
        in_view: None,
        hugs: geometry == GeometryType::Point,
        stack: false,
        min_size: None,
        italic: look.italic || said.italic,
        font: look.font,
        halo_color: look.halo.map(|(c, _)| c),
        halo_width: look.halo.map(|(_, w)| w),
        spacing: look.spacing.clamp(MIN_LETTER_SPACING, MAX_LETTER_SPACING) as f32,
        offset: look.offset.map(offset),
        background: look.background,
        wrap_char: None,
        wrap_length: 0,
        line_align: match look.across.as_str() {
            "Center" => TextAlign::Center,
            "Right" => TextAlign::Right,
            _ => TextAlign::Left,
        },
        repeat: None,
        line_offset: 0.0,
        overrun: None,
        show_all: false,
        weight: class_weight(num(c, "priority"), &ctx.ranks),
        priority: None,
        priority_reversed: false,
        clearance: DEFAULT_LABEL_CLEARANCE,
        remove_duplicates: None,
        callout: look.leader,
        repel: None,
        callout_from: None,
        square_to: None,
        guide: None,
        fit: Default::default(),
        abbreviations: Default::default(),
        stretch: None,
        moved: Vec::new(),
        by: crate::label_by::LabelBy { text: expr, angle: (look.angle != 0.0).then(|| format!("{}", -look.angle)), ..Default::default() },
        callout_dot: false,
        line_style: Default::default(),
    };
    let weight = placement::read(c, geometry, &mut class, ctx);
    (class, weight)
}

/// ArcGIS ranks a map's label classes from 0, the most important; -1 is unranked, after those that
/// have one of `ranks`. Up to nine ranks keep their order apart; more share weights.
fn class_weight(priority: Option<f64>, ranks: &[i64]) -> u8 {
    let priority = priority.filter(|p| *p >= 0.0);
    if !ranks.is_empty() {
        let Some(at) = priority.and_then(|p| ranks.binary_search(&(p as i64)).ok()) else { return 1 };
        let down = if ranks.len() <= 9 { at } else { at * 8 / (ranks.len() - 1) };
        return 10 - down.min(8) as u8;
    }
    match priority {
        Some(p) if p >= 0.0 => (10.0 - (p.min(20.0) / 2.0).floor()) as u8,
        _ => DEFAULT_LABEL_WEIGHT,
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::qgis::Report;
    use serde_json::json;

    /// What `f` gives, and how many notes it made.
    pub(in crate::cim) fn with_ctx<T>(f: impl FnOnce(&mut Ctx) -> T) -> (T, usize) {
        let (mut report, mut images) = (Report::default(), |_: &str, _: Option<&crate::qgis::SvgColours>| Err(("unused", false)));
        let out = f(&mut Ctx::new("", &mut images, &mut report));
        (out, report.notes.len())
    }

    /// A class labelling by `expression`, with `more` over its defaults.
    pub(in crate::cim) fn class(expression: &str, more: Value) -> Value {
        let mut v = json!({
            "type": "CIMLabelClass", "name": "Class 1", "expression": expression, "expressionEngine": "Arcade",
            "featuresToLabel": "AllVisibleFeatures", "visibility": true, "priority": -1,
            "textSymbol": {"type": "CIMSymbolReference", "symbol": {
                "type": "CIMTextSymbol", "fontFamilyName": "Tahoma", "fontStyleName": "Regular", "height": 10
            }}
        });
        if let (Some(a), Some(b)) = (v.as_object_mut(), more.as_object()) {
            a.extend(b.clone());
        }
        v
    }

    #[test]
    fn one_class_is_the_default_one() {
        let layer = json!({"labelVisibility": true, "labelClasses": [
            class("$feature.Town", json!({"minimumScale": 5000, "whereClause": "Pop > 5", "priority": 2}))
        ]});
        let (l, notes) = with_ctx(|ctx| read(&layer, GeometryType::Point, ctx).unwrap());
        assert_eq!((notes, l.enabled, l.classes.len(), l.default.visible), (0, true, 0, true));
        assert_eq!((l.default.field.as_str(), l.default.where_.as_deref()), ("Town", Some("Pop > 5")));
        assert_eq!((l.default.min_scale, l.default.max_scale, l.default.weight), (Some(5000.0 * ARCGIS_SCALE), None, 9));
        assert_eq!((l.default.size, l.default.halo, l.default.font.as_deref()), (10.0, false, Some("Tahoma")));
    }

    #[test]
    fn several_classes_keep_their_order_and_get_names_of_their_own() {
        let layer = json!({"labelClasses": [
            class("$feature.A", json!({})), class("$feature.B", json!({"visibility": false})), class("$feature.C", json!({"name": "Default"}))
        ]});
        let (l, _) = with_ctx(|ctx| read(&layer, GeometryType::Polyline, ctx).unwrap());
        let got: Vec<_> = l.classes.iter().map(|c| (c.name.as_str(), c.field.as_str(), c.visible)).collect();
        assert_eq!(got[..2], [("Class 1", "A", true), ("Class 1 2", "B", false)]);
        assert_eq!((got[2].1, got[2].0.eq_ignore_ascii_case(DEFAULT_LABEL_CLASS)), ("C", false));
        assert!(!l.enabled && !l.default.visible);
    }

    #[test]
    fn classes_weigh_by_their_rank_in_the_file() {
        let of = |p: f64, ranks: &[i64]| class_weight(Some(p), ranks);
        assert_eq!((of(4.0, &[4, 5]), of(5.0, &[4, 5]), of(-1.0, &[4, 5])), (10, 9, 1));
        let many: Vec<i64> = (0..100).collect();
        assert_eq!((of(0.0, &many), of(99.0, &many)), (10, 2));
        assert_eq!(class_weight(None, &[]), DEFAULT_LABEL_WEIGHT);
    }

    #[test]
    fn a_script_that_isnt_read_is_said() {
        let more = json!({"expressionEngine": "Python"});
        let layer = json!({"labelClasses": [class("def FindLabel ( [A] ):\n  for x in [A]:\n    pass\n  return x", more)]});
        let (l, notes) = with_ctx(|ctx| read(&layer, GeometryType::Point, ctx).unwrap());
        assert_eq!((l.default.field.as_str(), l.default.visible, notes), ("A", true, 1));
    }

    #[test]
    fn capitals_are_in_the_text() {
        let mut c = class("$feature.A", json!({}));
        c["textSymbol"]["symbol"]["textCase"] = json!("Allcaps");
        let (l, notes) = with_ctx(|ctx| read(&json!({"labelClasses": [c]}), GeometryType::Point, ctx).unwrap());
        assert_eq!((l.default.by.text.as_deref(), notes), (Some("upper(\"A\")"), 0));
    }

    #[test]
    fn no_classes_is_no_labels() {
        let read_it = |v: Value| with_ctx(|ctx| read(&v, GeometryType::Point, ctx).is_none());
        assert_eq!(read_it(json!({})), (true, 0));
        assert_eq!(read_it(json!({"labelClasses": 3})), (true, 0));
        assert_eq!(read_it(json!({"labelClasses": [null, 4]})), (true, 0));
    }
}
