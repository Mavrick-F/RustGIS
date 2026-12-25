//! Where a label class's labels go: the properties of ArcGIS's two label engines, of which the
//! map uses one ([`Ctx::maplex`]).

use serde_json::Value;

use super::expression::field_name;
use super::text::{flag, list, num, object, word};
use crate::cim::{Ctx, kind};
use crate::layout::TextAlign;
use crate::symbology::{
    DEFAULT_LABEL_DUPLICATES, LABEL_CLEARANCE, LABEL_DUPLICATES, LABEL_OFFSET, LABEL_OVERRUN, LABEL_SIZE, LabelClass, LabelParts,
    LabelPlacement, label_repeat,
};
use rustgis_data::GeometryType;
use rustgis_data::loss::LossCode;

const APPROXIMATED: LossCode = LossCode::ApproximatedArcgisLabel;
const DROPPED: LossCode = LossCode::DroppedArcgisLabel;

/// The room RustGIS itself leaves between a point's marker and its label, in points.
const POINT_GAP: f64 = 1.5;
/// The least distance off a line: 0 would put the label on it.
const LEAST_OFFSET: f64 = 0.1;

/// Sets `class`'s placement, and gives how much labels keep off the layer's features (0 to 10).
pub(super) fn read(c: &Value, geometry: GeometryType, class: &mut LabelClass, ctx: &mut Ctx) -> u8 {
    let maplex = object(c, "maplexLabelPlacementProperties").filter(|m| kind(m) == "CIMMaplexLabelPlacementProperties");
    let standard = object(c, "standardLabelPlacementProperties").filter(|m| kind(m) == "CIMStandardLabelPlacementProperties");
    // Both are always there: the engine the map doesn't use changes nothing.
    for p in [maplex, standard].into_iter().flatten() {
        ctx.seen(p);
        settle(p, ctx);
    }
    match (maplex, standard) {
        (Some(m), _) if ctx.maplex || standard.is_none() => read_maplex(m, geometry, class, ctx),
        (_, Some(s)) => read_standard(s, geometry, class, ctx),
        _ => {
            default_placement(geometry, class);
            0
        }
    }
}

/// Marks the small objects of either engine's properties, whose settings are read here or stay
/// at values that change nothing.
fn settle(p: &Value, ctx: &mut Ctx) {
    let Some(all) = p.as_object() else { return };
    for v in all.values() {
        if matches!(
            kind(v),
            "CIMMaplexExternalZonePriorities"
                | "CIMMaplexInternalZonePriorities"
                | "CIMMaplexLabelStackingProperties"
                | "CIMMaplexOffsetAlongLineProperties"
                | "CIMMaplexRotationProperties"
                | "CIMMaplexStrategyPriorities"
                | "CIMStandardLineLabelPosition"
                | "CIMStandardLineLabelPriorities"
                | "CIMStandardPointPlacementPriorities"
        ) {
            ctx.seen(v);
        }
        for s in list(v, "separators").iter().filter(|s| kind(s) == "CIMMaplexStackingSeparator") {
            ctx.seen(s);
        }
    }
}

fn default_placement(geometry: GeometryType, class: &mut LabelClass) {
    match geometry {
        GeometryType::Point => {
            class.placement = LabelPlacement::AboveRight;
            class.other_positions = true;
        }
        GeometryType::Polyline => {
            class.placement = LabelPlacement::Curved;
            class.line_offset = 1.0;
        }
        _ => (class.placement, class.in_view) = (LabelPlacement::Auto, Some(LabelParts::Largest)),
    }
}

/// The zones round a point, in the order they are tried when equal.
const ZONES: [(&str, LabelPlacement); 8] = [
    ("aboveRight", LabelPlacement::AboveRight),
    ("aboveCenter", LabelPlacement::Above),
    ("centerRight", LabelPlacement::Right),
    ("aboveLeft", LabelPlacement::AboveLeft),
    ("belowRight", LabelPlacement::BelowRight),
    ("centerLeft", LabelPlacement::Left),
    ("belowCenter", LabelPlacement::Below),
    ("belowLeft", LabelPlacement::BelowLeft),
];

/// The zone tried first (the lowest number from 1; 0 is never used), and whether others may be.
fn first_zone(zones: Option<&Value>) -> (LabelPlacement, bool) {
    let rank = |key: &str| zones.and_then(|z| num(z, key)).filter(|r| *r >= 1.0);
    let mut best: Option<(f64, LabelPlacement)> = None;
    let mut open = 0;
    for (key, at) in ZONES {
        if let Some(r) = rank(key) {
            open += 1;
            if best.is_none_or(|(b, _)| r < b) {
                best = Some((r, at));
            }
        }
    }
    best.map_or((LabelPlacement::AboveRight, true), |(_, at)| (at, open > 1))
}

/// How a block's lines line up on the side of the point it is.
fn side_align(at: LabelPlacement) -> TextAlign {
    match at {
        LabelPlacement::AboveRight | LabelPlacement::Right | LabelPlacement::BelowRight => TextAlign::Left,
        LabelPlacement::AboveLeft | LabelPlacement::Left | LabelPlacement::BelowLeft => TextAlign::Right,
        _ => TextAlign::Center,
    }
}

/// Moves a point's label from RustGIS's own gap to one of `gap` points.
fn point_gap(gap: f64, class: &mut LabelClass) {
    let off = gap - POINT_GAP;
    if off.abs() < 1.0 {
        return;
    }
    let (across, down) = match class.placement {
        LabelPlacement::AboveRight => (1.0, -1.0),
        LabelPlacement::Above => (0.0, -1.0),
        LabelPlacement::Right => (1.0, 0.0),
        LabelPlacement::AboveLeft => (-1.0, -1.0),
        LabelPlacement::BelowRight => (1.0, 1.0),
        LabelPlacement::Left => (-1.0, 0.0),
        LabelPlacement::Below => (0.0, 1.0),
        LabelPlacement::BelowLeft => (-1.0, 1.0),
        _ => return,
    };
    let [x, y] = class.offset;
    let clamp = |v: f64| v.clamp(*LABEL_OFFSET.start(), *LABEL_OFFSET.end()) as f32;
    class.offset = [clamp(f64::from(x) + across * off), clamp(f64::from(y) + down * off)];
}

/// `key`'s length in points; one in map units is noted (as `what`) and gives none.
fn points(v: &Value, key: &str, unit: &str, what: &str, ctx: &mut Ctx) -> Option<f64> {
    let n = num(v, key).filter(|n| *n > 0.0)?;
    if matches!(word(v, unit), "" | "Point") {
        return Some(n);
    }
    ctx.approximated(APPROXIMATED, format!("{what} given in map units or a percentage, drawn with RustGIS's own"));
    None
}

fn read_maplex(m: &Value, geometry: GeometryType, class: &mut LabelClass, ctx: &mut Ctx) -> u8 {
    let height = f64::from(class.size);
    let buffer = num(m, "labelBuffer").unwrap_or(0.0).max(0.0) / 100.0 * height;
    class.clearance = buffer.clamp(*LABEL_CLEARANCE.start(), *LABEL_CLEARANCE.end()) as f32;
    class.show_all = flag(m, "neverRemoveLabel");
    let along = geometry == GeometryType::Polyline;
    match geometry {
        GeometryType::Point => maplex_point(m, class, ctx),
        GeometryType::Polyline => maplex_line(m, class, ctx),
        _ => maplex_polygon(m, class, ctx),
    }
    if flag(m, "thinDuplicateLabels") {
        // A distance of 0 thins over the whole map.
        let within = match num(m, "thinningDistance").filter(|d| *d > 0.0) {
            None => *LABEL_DUPLICATES.end(),
            Some(_) => points(m, "thinningDistance", "thinningDistanceUnit", "the distance duplicate labels are thinned within", ctx)
                .unwrap_or(f64::from(DEFAULT_LABEL_DUPLICATES)),
        };
        class.remove_duplicates = Some(within.clamp(*LABEL_DUPLICATES.start(), *LABEL_DUPLICATES.end()) as f32);
    }
    if !along && flag(m, "canStackLabel") {
        class.stack = true;
        let stacking = object(m, "labelStackingProperties");
        match stacking.map(|s| word(s, "stackAlignment")).unwrap_or_default() {
            "ConstrainLeft" => class.line_align = TextAlign::Left,
            "ConstrainRight" => class.line_align = TextAlign::Right,
            "ConstrainCenter" => class.line_align = TextAlign::Center,
            _ => class.line_align = side_align(class.placement),
        }
        if let Some(s) = stacking.filter(|s| flag(s, "preferToStackLongLabels")) {
            class.wrap_length = num(s, "maximumNumberOfCharsPerLine").unwrap_or(0.0).clamp(0.0, 200.0) as u32;
        }
    }
    if flag(m, "canReduceFontSize") {
        if along {
            ctx.dropped(DROPPED, "shrinking a line's label to fit".to_string());
        } else {
            let least = num(m, "fontHeightReductionLimit").unwrap_or(4.0).clamp(*LABEL_SIZE.start(), *LABEL_SIZE.end());
            class.min_size = (least < height).then_some(least as f32);
        }
    }
    if let Some(r) = object(m, "rotationProperties").filter(|r| flag(r, "enable")) {
        rotation(r, num(r, "additionalAngle").unwrap_or(0.0), class, ctx);
    }
    kinds(m, along, geometry == GeometryType::Polygon, ctx);
    let mut left = Vec::new();
    for (on, what) in [
        (flag(m, "canAbbreviateLabel"), "abbreviated"),
        (flag(m, "canTruncateLabel"), "truncated"),
        (flag(m, "canKeyNumberLabel"), "replaced by key numbers"),
        (flag(m, "canUseAlternateLabelExpression"), "given an alternate text"),
        (flag(m, "graticuleAlignment"), "aligned to a graticule"),
        (num(m, "minimumSizeForLabeling").is_some_and(|s| s > 0.0), "left off small features"),
        (along && (flag(m, "spreadCharacters") || flag(m, "spreadWords")), "spread along their lines"),
    ] {
        if on {
            left.push(what);
        }
    }
    if !left.is_empty() {
        ctx.dropped(DROPPED, format!("labels {}", left.join(", ")));
    }
    match num(m, "featureWeight").unwrap_or(0.0) {
        w if w >= 1000.0 => 10,
        // As heavy as a label, so labels keep off it.
        w if w >= 500.0 => 5,
        _ => 0,
    }
}

fn maplex_point(m: &Value, class: &mut LabelClass, ctx: &mut Ctx) {
    let fixed = match word(m, "pointPlacementMethod") {
        "CenteredOnPoint" => Some(LabelPlacement::Center),
        "NorthOfPoint" => Some(LabelPlacement::Above),
        "NorthEastOfPoint" => Some(LabelPlacement::AboveRight),
        "EastOfPoint" => Some(LabelPlacement::Right),
        "SouthEastOfPoint" => Some(LabelPlacement::BelowRight),
        "SouthOfPoint" => Some(LabelPlacement::Below),
        "SouthWestOfPoint" => Some(LabelPlacement::BelowLeft),
        "WestOfPoint" => Some(LabelPlacement::Left),
        "NorthWestOfPoint" => Some(LabelPlacement::AboveLeft),
        _ => None,
    };
    (class.placement, class.other_positions) = match fixed {
        Some(at) => (at, flag(m, "canShiftPointLabel")),
        None if flag(m, "enablePointPlacementPriorities") => first_zone(object(m, "pointExternalZonePriorities")),
        None => (LabelPlacement::AboveRight, true),
    };
    let gap = match num(m, "primaryOffset") {
        Some(g) if g > 0.0 => points(m, "primaryOffset", "primaryOffsetUnit", "the distance from a point to its label", ctx),
        _ => Some(0.0),
    };
    point_gap(gap.unwrap_or(POINT_GAP), class);
}

/// Says which of Maplex's rules for a kind of feature are drawn as the general ones.
fn kinds(m: &Value, along: bool, area: bool, ctx: &mut Ctx) {
    let is = |key: &str, all: &[&str]| all.contains(&word(m, key));
    let contour = along && is("lineFeatureType", &["Contour"]);
    let anchored = area && flag(m, "enablePolygonFixedPosition");
    for (on, what) in [
        (
            contour && is("contourAlignmentType", &["Uphill", "Downhill"]),
            "contour labels turned up or down their slopes, drawn upright on the page",
        ),
        (contour && is("contourLadderType", &["Straight", "Curved"]), "contour labels in ladders, each placed on its own"),
        (
            along && is("lineFeatureType", &["Street", "StreetAddressRange", "River"]),
            "street, address and river labels, placed as other lines'",
        ),
        (
            area && is("polygonFeatureType", &["LandParcel", "River", "Boundary"]),
            "land parcel, river and boundary labels, placed as other polygons'",
        ),
        (
            anchored && !is("polygonAnchorPointType", &["", "GeometricCenter"]),
            "labels anchored to a set point of their polygon, placed by its middle",
        ),
        (area && flag(m, "preferHorizontalPlacement"), "labels level where they fit, drawn as the class's placement says"),
        (flag(m, "backgroundLabel"), "background labels, which others can cover, placed with the others"),
        (area && is("multiPartOption", &["OneLabelPerSegment"]), "labels for each segment, drawn once a feature"),
    ] {
        if on {
            ctx.approximated(APPROXIMATED, what.to_string());
        }
    }
}

fn maplex_line(m: &Value, class: &mut LabelClass, ctx: &mut Ctx) {
    let method = word(m, "linePlacementMethod");
    class.placement = match method {
        "CenteredStraightOnLine" | "OffsetStraightFromLine" => LabelPlacement::Parallel,
        "CenteredHorizontalOnLine" | "OffsetHorizontalFromLine" => LabelPlacement::Center,
        "CenteredPerpendicularOnLine" | "OffsetPerpendicularFromLine" => {
            ctx.approximated(APPROXIMATED, "labels across their lines, drawn level".to_string());
            LabelPlacement::Center
        }
        _ => LabelPlacement::Curved,
    };
    class.other_positions = true;
    class.line_align = TextAlign::Center;
    if !method.starts_with("Centered") {
        let gap = match num(m, "primaryOffset") {
            Some(g) if g > 0.0 => points(m, "primaryOffset", "primaryOffsetUnit", "the distance from a line to its label", ctx),
            _ => None,
        };
        let gap = gap.unwrap_or(LEAST_OFFSET).clamp(LEAST_OFFSET, *LABEL_OFFSET.end()) as f32;
        class.line_offset = if word(m, "constrainOffset") == "BelowLine" { -gap } else { gap };
        if class.placement == LabelPlacement::Center {
            class.placement = if class.line_offset < 0.0 { LabelPlacement::Below } else { LabelPlacement::Above };
            class.line_offset = 0.0;
        }
        if matches!(word(m, "constrainOffset"), "LeftOfLine" | "RightOfLine") {
            ctx.approximated(APPROXIMATED, "labels kept left or right of their lines, drawn above them".to_string());
        }
    }
    class.overrun = Some(0.0);
    if flag(m, "canOverrunFeature") {
        let most = points(m, "maximumLabelOverrun", "maximumLabelOverrunUnit", "how far a label may run past its line", ctx);
        class.overrun = most.map(|o| o.min(*LABEL_OVERRUN.end()) as f32).or(class.overrun);
    }
    if flag(m, "repeatLabel") {
        let every = points(m, "minimumRepetitionInterval", "repetitionIntervalUnit", "how often a label repeats along its line", ctx);
        class.repeat = every.and_then(label_repeat);
    }
    let along = object(m, "offsetAlongLineProperties").map(|o| word(o, "placementMethod")).unwrap_or_default();
    if !matches!(along, "" | "BestPositionAlongLine") {
        ctx.approximated(APPROXIMATED, "labels at a set place along their lines, drawn at the best one".to_string());
    }
}

fn maplex_polygon(m: &Value, class: &mut LabelClass, ctx: &mut Ctx) {
    class.line_align = TextAlign::Center;
    class.placement = match word(m, "polygonPlacementMethod") {
        "CurvedInPolygon" => LabelPlacement::Curved,
        "StraightInPolygon" => {
            ctx.approximated(APPROXIMATED, "labels straight along their polygons, drawn along the polygon's centre line".to_string());
            LabelPlacement::Curved
        }
        "RepeatAlongBoundary" => {
            ctx.approximated(APPROXIMATED, "labels repeated along polygon boundaries, drawn once inside".to_string());
            LabelPlacement::Auto
        }
        "HorizontalAroundPolygon" | "CurvedAroundPolygon" => {
            ctx.approximated(APPROXIMATED, "labels placed around their polygons, drawn inside where they fit".to_string());
            LabelPlacement::Auto
        }
        _ => LabelPlacement::Auto,
    };
    let fixed = flag(m, "enablePolygonFixedPosition");
    class.other_positions = !fixed;
    // One that may go outside its polygon goes round it, not near its place inside.
    let outside = flag(m, "canPlaceLabelOutsidePolygon");
    class.in_view = (!fixed && !outside).then(|| parts(word(m, "multiPartOption")));
}

/// Which parts of a polygon are labelled, as either engine names it.
fn parts(option: &str) -> LabelParts {
    if option == "OneLabelPerPart" { LabelParts::Each } else { LabelParts::Largest }
}

fn read_standard(s: &Value, geometry: GeometryType, class: &mut LabelClass, ctx: &mut Ctx) -> u8 {
    let buffer = num(s, "bufferRatio").unwrap_or(0.0).max(0.0) * f64::from(class.size);
    class.clearance = buffer.clamp(*LABEL_CLEARANCE.start(), *LABEL_CLEARANCE.end()) as f32;
    class.show_all = flag(s, "allowOverlappingLabels");
    if word(s, "numLabelsOption") == "OneLabelPerName" {
        class.remove_duplicates = Some(*LABEL_DUPLICATES.end() as f32);
    }
    match geometry {
        GeometryType::Point => standard_point(s, class, ctx),
        GeometryType::Polyline => standard_line(s, class, ctx),
        _ => {
            class.placement = LabelPlacement::Auto;
            class.line_align = TextAlign::Center;
            class.in_view = Some(parts(word(s, "numLabelsOption")));
            class.other_positions = true;
            if word(s, "polygonPlacementMethod") == "AlwaysStraight" {
                ctx.approximated(APPROXIMATED, "labels straight along their polygons, drawn along the polygon's centre line".to_string());
                class.placement = LabelPlacement::Curved;
            }
        }
    }
    match word(s, "featureWeight") {
        "High" => 10,
        "Medium" => 5,
        _ => 0,
    }
}

fn standard_point(s: &Value, class: &mut LabelClass, ctx: &mut Ctx) {
    match word(s, "pointPlacementMethod") {
        "OnTopPoint" => class.placement = LabelPlacement::Center,
        "SpecifiedAngles" => {
            let angles = list(s, "pointPlacementAngles");
            let first = angles.first().and_then(Value::as_f64).filter(|a| a.is_finite()).unwrap_or(0.0).rem_euclid(360.0);
            // Anticlockwise from the east, in eighths of a turn.
            class.placement = match (first / 45.0).round() as u32 {
                1 => LabelPlacement::AboveRight,
                2 => LabelPlacement::Above,
                3 => LabelPlacement::AboveLeft,
                4 => LabelPlacement::Left,
                5 => LabelPlacement::BelowLeft,
                6 => LabelPlacement::Below,
                7 => LabelPlacement::BelowRight,
                _ => LabelPlacement::Right,
            };
            class.other_positions = angles.len() > 1;
            if first % 45.0 != 0.0 {
                ctx.approximated(
                    APPROXIMATED,
                    "labels at a set angle from their points, drawn at the nearest eighth of a turn".to_string(),
                );
            }
        }
        "RotationField" => {
            class.placement = LabelPlacement::Center;
            rotation(s, 0.0, class, ctx);
        }
        _ => (class.placement, class.other_positions) = first_zone(object(s, "pointPlacementPriorities")),
    }
    class.line_align = side_align(class.placement);
}

/// Turns the labels by a field.
fn rotation(r: &Value, more: f64, class: &mut LabelClass, ctx: &mut Ctx) {
    let field = word(r, "rotationField").trim_matches(['[', ']', ' ']).trim_start_matches("$feature.");
    if field.is_empty() {
        if r.get("rotationExpressionInfo").is_some_and(Value::is_object) {
            ctx.dropped(LossCode::DroppedArcgisExpression, "the angle of labels, from an expression".to_string());
        }
        return;
    }
    let more = more + if flag(r, "perpendicularToAngle") { 90.0 } else { 0.0 };
    let field = field_name(field);
    // RustGIS turns clockwise from level; ArcGIS's angles run anticlockwise from the east, or
    // clockwise from the north.
    class.by.angle = Some(match word(r, "rotationType") {
        "Geographic" | "AV3" => format!("{field} - {}", 90.0 + more),
        "Radians" => format!("0 - {field} * 57.29577951308232 - {more}"),
        _ => format!("0 - {field} - {more}"),
    });
    ctx.approximated(APPROXIMATED, "labels turned by a field, drawn turned about their middle".to_string());
}

fn standard_line(s: &Value, class: &mut LabelClass, ctx: &mut Ctx) {
    let p = object(s, "lineLabelPosition");
    let on = |key: &str| p.is_some_and(|p| flag(p, key));
    class.line_align = TextAlign::Center;
    class.other_positions = true;
    let above = on("above") || on("left");
    let below = on("below") || on("right");
    if on("horizontal") || on("perpendicular") {
        class.placement = match (above, below) {
            (true, _) => LabelPlacement::Above,
            (_, true) => LabelPlacement::Below,
            _ => LabelPlacement::Center,
        };
        if on("perpendicular") {
            ctx.approximated(APPROXIMATED, "labels across their lines, drawn level".to_string());
        }
        return;
    }
    class.placement = if on("produceCurvedLabels") { LabelPlacement::Curved } else { LabelPlacement::Parallel };
    let gap = p.and_then(|p| num(p, "offset")).or(num(s, "lineOffset")).unwrap_or(0.0).abs();
    let gap = gap.clamp(LEAST_OFFSET, *LABEL_OFFSET.end()) as f32;
    class.line_offset = match (above, below) {
        (true, _) => gap,
        (_, true) => -gap,
        _ => 0.0,
    };
    if (on("atStart") || on("atEnd")) && !on("inLine") {
        ctx.approximated(APPROXIMATED, "labels at the ends of their lines, drawn at the best place along them".to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{class, with_ctx};
    use super::*;
    use crate::symbology::Labeling;
    use serde_json::json;

    fn labels(maplex: bool, geometry: GeometryType, more: Value) -> (Labeling, usize) {
        let mut p = json!({"type": if maplex { "CIMMaplexLabelPlacementProperties" } else { "CIMStandardLabelPlacementProperties" }});
        p.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        let key = if maplex { "maplexLabelPlacementProperties" } else { "standardLabelPlacementProperties" };
        let layer = json!({"labelClasses": [class("$feature.A", json!({key: p}))]});
        with_ctx(|ctx| {
            ctx.maplex = maplex;
            super::super::read(&layer, geometry, ctx).unwrap()
        })
    }

    #[test]
    fn maplex_points_follow_their_method_and_zones() {
        let (l, n) =
            labels(true, GeometryType::Point, json!({"pointPlacementMethod": "AroundPoint", "canStackLabel": true, "labelBuffer": 15}));
        assert_eq!((l.default.placement, l.default.other_positions, l.default.stack, n), (LabelPlacement::AboveRight, true, true, 0));
        assert!(l.default.hugs);
        assert_eq!((l.default.clearance, l.default.line_align), (1.5, TextAlign::Left));
        let zones = json!({"type": "CIMMaplexExternalZonePriorities", "aboveLeft": 1, "aboveRight": 5});
        let (l, _) =
            labels(true, GeometryType::Point, json!({"enablePointPlacementPriorities": true, "pointExternalZonePriorities": zones}));
        assert_eq!(l.default.placement, LabelPlacement::AboveLeft);
        let (l, n) = labels(
            true,
            GeometryType::Point,
            json!({"pointPlacementMethod": "SouthOfPoint", "primaryOffset": 20, "primaryOffsetUnit": "Point"}),
        );
        assert_eq!((l.default.placement, l.default.offset, n), (LabelPlacement::Below, [0.0, 18.5], 0));
        let (_, n) = labels(true, GeometryType::Point, json!({"primaryOffset": 20, "primaryOffsetUnit": "Map"}));
        assert_eq!(n, 1);
    }

    #[test]
    fn maplex_lines_sit_on_or_off_the_line() {
        let more = json!({"linePlacementMethod": "OffsetCurvedFromLine", "primaryOffset": 1, "canOverrunFeature": true,
            "maximumLabelOverrun": 36, "thinDuplicateLabels": true, "canStackLabel": true});
        let (l, n) = labels(true, GeometryType::Polyline, more);
        let c = &l.default;
        assert_eq!(
            (c.placement, c.line_offset, c.overrun, c.remove_duplicates, c.stack, n),
            (LabelPlacement::Curved, 1.0, Some(36.0), Some(2000.0), false, 0)
        );
        let (l, _) = labels(true, GeometryType::Polyline, json!({"linePlacementMethod": "CenteredStraightOnLine", "primaryOffset": 1}));
        assert_eq!((l.default.placement, l.default.line_offset), (LabelPlacement::Parallel, 0.0));
        let (l, _) =
            labels(true, GeometryType::Polyline, json!({"linePlacementMethod": "OffsetCurvedFromLine", "constrainOffset": "BelowLine"}));
        assert!(l.default.line_offset < 0.0);
    }

    #[test]
    fn maplex_polygons_and_weights() {
        let (l, n) = labels(
            true,
            GeometryType::Polygon,
            json!({"polygonPlacementMethod": "HorizontalInPolygon", "featureWeight": 1000, "neverRemoveLabel": true}),
        );
        assert_eq!((l.default.placement, l.default.show_all, l.obstacle_weight, n), (LabelPlacement::Auto, true, 10, 0));
        assert_eq!(l.default.parts_in_view(), Some(LabelParts::Largest));
        // Each part; none for one set at a fixed place, or that may go outside.
        let of = |more| labels(true, GeometryType::Polygon, more).0.default.parts_in_view();
        assert_eq!(of(json!({"multiPartOption": "OneLabelPerPart"})), Some(LabelParts::Each));
        assert_eq!(of(json!({"enablePolygonFixedPosition": true})), None);
        assert_eq!(of(json!({"canPlaceLabelOutsidePolygon": true})), None);
        let (_, n) =
            labels(true, GeometryType::Polygon, json!({"polygonPlacementMethod": "RepeatAlongBoundary", "canTruncateLabel": true}));
        assert_eq!(n, 2);
    }

    #[test]
    fn standard_labels() {
        let zones = json!({"type": "CIMStandardPointPlacementPriorities", "aboveRight": 1, "aboveLeft": 2});
        let (l, n) = labels(
            false,
            GeometryType::Point,
            json!({"pointPlacementMethod": "AroundPoint", "pointPlacementPriorities": zones, "numLabelsOption": "OneLabelPerName"}),
        );
        assert_eq!(
            (l.default.placement, l.default.remove_duplicates, l.default.clearance, n),
            (LabelPlacement::AboveRight, Some(2000.0), 0.0, 0)
        );
        let (l, n) = labels(false, GeometryType::Point, json!({"pointPlacementMethod": "SpecifiedAngles", "pointPlacementAngles": [270]}));
        assert_eq!((l.default.placement, l.default.other_positions, n), (LabelPlacement::Below, false, 0));
        let at = json!({"type": "CIMStandardLineLabelPosition", "above": true, "inLine": true, "parallel": true});
        let (l, n) = labels(false, GeometryType::Polyline, json!({"lineLabelPosition": at}));
        assert_eq!((l.default.placement, n), (LabelPlacement::Parallel, 0));
        assert!(l.default.line_offset > 0.0);
        let (l, _) = labels(
            false,
            GeometryType::Point,
            json!({"pointPlacementMethod": "RotationField", "rotationField": "Turn", "rotationType": "Geographic"}),
        );
        assert_eq!(l.default.by.angle.as_deref(), Some("\"Turn\" - 90"));
    }

    #[test]
    fn the_maps_engine_decides() {
        let layer = json!({"labelClasses": [class("$feature.A", json!({
            "maplexLabelPlacementProperties": {"type": "CIMMaplexLabelPlacementProperties", "pointPlacementMethod": "CenteredOnPoint"},
            "standardLabelPlacementProperties": {"type": "CIMStandardLabelPlacementProperties", "pointPlacementMethod": "AroundPoint"},
        }))]});
        for (maplex, at) in [(true, LabelPlacement::Center), (false, LabelPlacement::AboveRight)] {
            let (l, _) = with_ctx(|ctx| {
                ctx.maplex = maplex;
                super::super::read(&layer, GeometryType::Point, ctx).unwrap()
            });
            assert_eq!(l.default.placement, at);
        }
    }
}
