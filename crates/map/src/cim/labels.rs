//! Label classes, text symbols and placement from the CIM v2/v3
//! specifications (https://github.com/Esri/cim-spec). No script execution.
use super::{Coverage, Item, check, renderer};
use crate::{
    Rgba,
    symbology::{
        HALO_WIDTH, LABEL_SIZE, LabelClass, LabelPlacement, Labeling, MAX_LABEL_CLASS_NAME, MAX_LABEL_CLASSES, font_name, label_class_name,
    },
};
use rustgis_data::{
    Dataset, GeometryType,
    loss::LossCode::{ApproximatedArcgisLabel as APPROX, DroppedArcgisExpression as EXPR, DroppedArcgisLabel as DROP},
};

fn ink(v: Item<'_>, c: &mut Coverage<'_>) -> Result<Option<Rgba>, String> {
    if !v.present() {
        return Ok(None);
    }
    c.rest(v, &["symbolLayers"]);
    let mut color = None;
    for part in v.list("symbolLayers") {
        check()?;
        if !part.get("enable").enabled() {
            continue;
        }
        if part.kind() == "CIMSolidFill" && color.is_none() {
            c.rest(part, &["enable", "color"]);
            color = Some(renderer::colour(part.get("color"), c));
        } else {
            c.lost(DROP, part.kind());
        }
    }
    if color.is_none() {
        c.lost(APPROX, "label colour");
    }
    Ok(color)
}

fn length(v: Item<'_>, key: &str, range: std::ops::RangeInclusive<f64>, default: f64, c: &mut Coverage<'_>) -> f32 {
    let item = v.get(key);
    let n = item.num().unwrap_or(default);
    if item.present() && (item.num().is_none() || !range.contains(&n)) {
        c.lost(APPROX, key);
    }
    n.clamp(*range.start(), *range.end()) as f32
}

fn text(reference: Item<'_>, class: &mut LabelClass, c: &mut Coverage<'_>) -> Result<(), String> {
    let v = if reference.kind() == "CIMSymbolReference" || reference.get("symbol").kind() == "CIMTextSymbol" {
        c.rest(reference, &["symbol"]);
        reference.get("symbol")
    } else {
        reference
    };
    if !v.present() {
        if reference.present() {
            c.lost(DROP, "textSymbol");
        }
        return Ok(());
    }
    c.rest(v, &["fontFamilyName", "fontStyleName", "height", "symbol", "haloSymbol", "haloSize"]);
    let family = v.get("fontFamilyName").text();
    if !family.is_empty() {
        class.font = font_name(family);
        if class.font.as_deref() != Some(family) || !(c.resources.font)(family) {
            c.lost(APPROX, "fontFamilyName");
        }
    }
    match v.get("fontStyleName").text() {
        "" | "Regular" | "Normal" => {}
        "Bold" => class.bold = true,
        "Italic" => class.italic = true,
        "Bold Italic" | "BoldItalic" => {
            class.bold = true;
            class.italic = true;
        }
        _ => c.lost(APPROX, "fontStyleName"),
    }
    class.size = length(v, "height", LABEL_SIZE, 10., c);
    if let Some(color) = ink(v.get("symbol"), c)? {
        class.color = color;
    }
    // CIMSymbols.md, CIMTextSymbol: the polygon symbol paints the halo.
    // Pro also serializes a size on text without a halo symbol.
    let halo = v.get("haloSymbol");
    if halo.present() {
        let width = length(v, "haloSize", HALO_WIDTH, 0., c);
        if width > 0. {
            class.halo_color = ink(halo, c)?;
            class.halo_width = Some(width);
            class.halo = class.halo_color.is_some();
        }
    }
    Ok(())
}

// CIM v2/v3 CIMLabelPlacement.md, CIMMaplexLabelPlacementProperties:
// point, line and polygon methods are independent settings. The provider
// supplies the actual geometry only after translation, including for a map
// read on a worker. Retain fixed-size choices, never another document tree.
#[derive(Clone, Copy)]
enum Method {
    Absent,
    Fixed(LabelPlacement),
    Around,
    Unsupported,
}

#[derive(Default)]
pub struct Placements {
    methods: std::collections::HashMap<String, Vec<[Method; 3]>>,
    engine: Engine,
}

#[derive(Default)]
enum Engine {
    #[default]
    Unspecified,
    Maplex,
    Standard,
}

// CIMMap.md and CIMLabelPlacement.md v2/v3: the concrete type of the
// map's general properties selects which class settings are in effect.
pub(super) fn map_engine(props: Item<'_>, c: &mut Coverage<'_>) {
    c.placements.engine = match props.kind() {
        "CIMMaplexGeneralPlacementProperties" => Engine::Maplex,
        "CIMStandardGeneralPlacementProperties" => Engine::Standard,
        _ => {
            c.omitted("generalPlacementProperties", props);
            return;
        }
    };
    c.rest(props, &[]);
}

impl Placements {
    pub fn apply(&self, id: &str, layer: &mut crate::Layer, report: &mut crate::qgis::Report) {
        use crate::qgis::NoteKind;
        let Some(methods) = self.methods.get(id) else { return };
        let (slot, key) = match layer.geometry_type() {
            GeometryType::Point => (0, "pointPlacementMethod"),
            GeometryType::Polyline => (1, "linePlacementMethod"),
            GeometryType::Polygon => (2, "polygonPlacementMethod"),
            GeometryType::None => return,
        };
        let labels = &mut layer.labels;
        let enabled = labels.enabled;
        let classes = labels.classes.iter_mut().chain(std::iter::once(&mut labels.default));
        for (class, choices) in classes.zip(methods) {
            match choices.get(slot) {
                Some(Method::Fixed(at)) => class.placement = *at,
                Some(Method::Around) => {
                    class.placement = LabelPlacement::AboveRight;
                    class.other_positions = true;
                    if enabled {
                        report.lost(&layer.name, NoteKind::Approximated, APPROX, key);
                    }
                }
                Some(Method::Unsupported) if enabled => report.lost(&layer.name, NoteKind::Skipped, DROP, key),
                _ => {}
            }
        }
    }
}

fn placement(v: Item<'_>, class: &mut LabelClass, c: &mut Coverage<'_>) -> [Method; 3] {
    use LabelPlacement as At;
    let keys = ["pointPlacementMethod", "linePlacementMethod", "polygonPlacementMethod"];
    if !v.present() {
        return [Method::Absent; 3];
    }
    c.rest(v, &["pointPlacementMethod", "linePlacementMethod", "polygonPlacementMethod", "canStackLabel"]);
    class.stack = v.get("canStackLabel").is_true();
    keys.map(|key| {
        let value = v.get(key);
        if !value.present() {
            return Method::Absent;
        }
        Method::Fixed(match (key, value.text()) {
            ("pointPlacementMethod", "CenteredOnPoint" | "OnTopPoint")
            | ("linePlacementMethod", "CenteredHorizontalOnLine")
            | ("polygonPlacementMethod", "HorizontalInPolygon" | "AlwaysHorizontal") => At::Center,
            ("pointPlacementMethod", "NorthOfPoint") => At::Above,
            ("pointPlacementMethod", "SouthOfPoint") => At::Below,
            ("pointPlacementMethod", "EastOfPoint") => At::Right,
            ("pointPlacementMethod", "WestOfPoint") => At::Left,
            ("pointPlacementMethod", "NorthEastOfPoint") => At::AboveRight,
            ("pointPlacementMethod", "NorthWestOfPoint") => At::AboveLeft,
            ("pointPlacementMethod", "SouthEastOfPoint") => At::BelowRight,
            ("pointPlacementMethod", "SouthWestOfPoint") => At::BelowLeft,
            ("linePlacementMethod", "CenteredStraightOnLine") => At::Parallel,
            ("linePlacementMethod", "CenteredCurvedOnLine") => At::Curved,
            ("pointPlacementMethod", "AroundPoint") => return Method::Around,
            _ => return Method::Unsupported,
        })
    })
}

// Keep only comparisons whose meaning is shared by the SQL dialects.
// The landing path checks them again against the layer's actual fields.
fn comparison(sql: &str) -> bool {
    let Some(at) = sql.find(['=', '<', '>']) else { return false };
    let (field, rest) = sql.split_at(at);
    let field = field.trim();
    let Some(first) = field.chars().next() else { return false };
    if !(first.is_ascii_alphabetic() || first == '_') || !field.chars().all(|x| x.is_ascii_alphanumeric() || x == '_') {
        return false;
    }
    let Some(value) = ["<=", ">=", "<>", "=", "<", ">"].iter().find_map(|op| rest.strip_prefix(op)) else { return false };
    let value = value.trim();
    value.parse::<f64>().is_ok_and(f64::is_finite)
        || value.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')).is_some_and(|v| !v.contains(['\'', '\\']))
}

fn rule(v: Item<'_>, class: &mut LabelClass, c: &mut Coverage<'_>) -> Result<[Method; 3], String> {
    c.rest(
        v,
        &[
            "name",
            "expression",
            "expressionEngine",
            "visibility",
            "whereClause",
            "textSymbol",
            "minimumScale",
            "maximumScale",
            "maplexLabelPlacementProperties",
            "standardLabelPlacementProperties",
        ],
    );
    class.visible = v.get("visibility").is_true();
    let expr = v.get("expression").text().trim();
    let field =
        expr.strip_prefix('[').and_then(|v| v.strip_suffix(']')).filter(|f| !f.is_empty() && f.len() <= 2048 && !f.contains(['[', ']']));
    let parsed = if let Some(field) = field { Some((field.to_owned(), None)) } else { renderer::expression(expr) };
    match parsed {
        Some((field, by)) => {
            class.field = field;
            class.by.text = by;
        }
        None => {
            class.visible = false;
            c.lost(EXPR, "label expression");
        }
    }
    let sql = v.get("whereClause").text().trim();
    if !sql.is_empty() {
        if sql.len() <= 2048 && comparison(sql) {
            class.where_ = Some(sql.into());
        } else {
            class.visible = false;
            c.lost(EXPR, "label filter");
        }
    }
    for (key, slot) in [("minimumScale", &mut class.min_scale), ("maximumScale", &mut class.max_scale)] {
        let value = v.get(key);
        match value.num() {
            Some(n) if n > 0. => *slot = Some(n * crate::qgis::QGIS_SCALE),
            Some(0.) => {}
            _ if value.present() => c.lost(DROP, key),
            _ => {}
        }
    }
    text(v.get("textSymbol"), class, c)?;
    let maplex = v.get("maplexLabelPlacementProperties");
    let standard = v.get("standardLabelPlacementProperties");
    let active = match c.placements.engine {
        Engine::Standard => standard,
        Engine::Maplex => maplex,
        Engine::Unspecified if maplex.present() => maplex,
        Engine::Unspecified => standard,
    };
    Ok(placement(active, class, c))
}

pub(super) fn read(layer: Item<'_>, id: &str, c: &mut Coverage<'_>) -> Result<Option<Labeling>, String> {
    // Retain the rules for later use, including the geometry-dependent
    // placements. An unread rule still matters when labelling is off.
    let inactive = !layer.get("labelVisibility").enabled();
    let list = layer.list("labelClasses");
    if list.is_empty() {
        if layer.get("labelVisibility").is_true() || layer.get("labelClasses").present() && !layer.get("labelClasses").array() {
            c.lost(DROP, "labelClasses");
        }
        return Ok(None);
    }
    let mut classes = Vec::new();
    let mut methods = Vec::new();
    let mut names = std::collections::BTreeSet::new();
    let base = LabelClass::default_for(&Dataset::new("", GeometryType::Point, vec![]));
    for (i, v) in list.into_iter().enumerate() {
        check()?;
        if classes.len() >= MAX_LABEL_CLASSES || v.kind() != "CIMLabelClass" {
            c.lost(DROP, "label class");
            if v.get("expression").present() {
                c.lost(EXPR, "omitted label expression");
            }
            if !v.get("whereClause").text().is_empty() {
                c.lost(EXPR, "omitted label filter");
            }
            continue;
        }
        let mut class = base.clone();
        class.halo = false;
        let original = v.get("name").text();
        let name = label_class_name(original);
        class.name = if name.is_empty() { format!("Class {}", i + 1) } else { name };
        if !names.insert(class.name.to_ascii_lowercase()) {
            let stem: String = class.name.chars().take(MAX_LABEL_CLASS_NAME - 4).collect();
            for suffix in 2..=MAX_LABEL_CLASSES + 1 {
                class.name = format!("{stem} {suffix}");
                if names.insert(class.name.to_ascii_lowercase()) {
                    break;
                }
            }
        }
        if !inactive && class.name != original {
            c.lost(APPROX, "class name");
        }
        if inactive {
            let mut quiet = crate::qgis::Report::default();
            std::mem::swap(c.report, &mut quiet);
            let result = rule(v, &mut class, c);
            std::mem::swap(c.report, &mut quiet);
            for note in quiet.notes.iter().filter(|n| n.loss == Some(EXPR)) {
                for _ in 0..note.count {
                    check()?;
                    c.lost(EXPR, &note.text);
                }
            }
            methods.push(result?);
        } else {
            methods.push(rule(v, &mut class, c)?);
        }
        classes.push(class);
    }
    c.placements.methods.insert(id.to_owned(), methods);
    // RustGIS visits the named default last. Use the final CIM class there
    // so the order, names and filters survive without an extra catch-all.
    Ok(classes.pop().map(|default| Labeling { enabled: layer.get("labelVisibility").is_true(), default, classes, obstacle_weight: 0 }))
}
