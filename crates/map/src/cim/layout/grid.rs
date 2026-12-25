//! A map frame's graticules and grids.

use serde_json::Value;

use super::{APPROXIMATED, DROPPED, FRAME, Units};
use crate::cim::labels::text::{self, LAYOUT_TEXT, Says, flag, list, num, object, word};
use crate::cim::{Ctx, PT, kind};
use crate::layout::{CoordFormat, Grid, GridKind, GridStyle, LabelPosition, MAX_GRATICULE_STEP, MAX_GRIDS, Orientation};

const GRID: Says = Says { what: "grid lines", ..FRAME };

/// The grids of `frame` (`w` millimetres wide, at 1:`scale`), those that show.
pub(super) fn read(frame: &Value, scale: f64, w: f64, units: Units, ctx: &mut Ctx) -> Vec<Grid> {
    let mut out = Vec::new();
    for g in list(frame, "grids").iter().take(50) {
        let measured = match kind(g) {
            "CIMGraticule" => false,
            "CIMMeasuredGrid" => true,
            _ => continue,
        };
        ctx.seen(g);
        settle(g, ctx, 0);
        if !flag(g, "isVisible") {
            continue;
        }
        if out.len() >= MAX_GRIDS {
            ctx.dropped(DROPPED, format!("a map frame's grids past the first {MAX_GRIDS}"));
            break;
        }
        out.push(grid(g, measured, scale * w / 1000.0, units, ctx));
    }
    out
}

/// Marks the small objects of a grid.
fn settle(v: &Value, ctx: &mut Ctx, depth: usize) {
    if depth > 6 {
        return;
    }
    let each: Vec<&Value> = match v {
        Value::Object(o) => o.values().collect(),
        Value::Array(a) => a.iter().take(1000).collect(),
        _ => return,
    };
    for c in each {
        if matches!(kind(c), "CIMGridLine" | "CIMGridPattern" | "CIMExteriorTick" | "CIMGridEndpoint" | "CIMSimpleGridLabelTemplate") {
            ctx.seen(c);
        }
        settle(c, ctx, depth + 1);
    }
}

/// One grid, on a frame `ground` metres wide.
fn grid(g: &Value, measured: bool, ground: f64, units: Units, ctx: &mut Ctx) -> Grid {
    let mut out = Grid { labels: false, halo: crate::layout::TextHalo::default(), ..Grid::default() };
    let (mut lines, mut ticks, mut other) = (false, false, false);
    let (mut across, mut up) = (None, None);
    for l in list(g, "gridLines").iter().filter(|l| kind(l) == "CIMGridLine").take(200) {
        let interval = object(l, "pattern").and_then(|p| num(p, "interval")).filter(|i| *i > 0.0);
        match word(l, "elementType") {
            "Line" => {
                let p = object(l, "symbol").map(|s| text::plain(s, GRID, ctx)).unwrap_or_default();
                if let Some((color, width)) = p.stroke {
                    lines = true;
                    (out.color, out.width) = (color, width * PT);
                }
                // Lines running north–south are a step of longitude (easting) apart.
                let step = if word(l, "gridLineOrientation") == "NorthSouth" { &mut across } else { &mut up };
                *step = step.or(interval);
            }
            "Tick" => {
                for t in ["fromTick", "toTick"].iter().filter_map(|k| object(l, k)).filter(|t| flag(t, "isVisible")) {
                    ticks = true;
                    out.tick_length = (num(t, "length").unwrap_or(0.0).abs() * units.mm).clamp(0.0, crate::layout::MAX_TICK_MM);
                    if !lines && let Some((color, width)) = object(t, "symbol").and_then(|s| text::plain(s, GRID, ctx).stroke) {
                        (out.color, out.width) = (color, width * PT);
                    }
                }
            }
            "Label" => {
                for t in ["fromTick", "toTick"].iter().filter_map(|k| object(l, k)) {
                    labels(t, word(l, "gridLineOrientation") == "EastWest", &mut out, ctx);
                }
            }
            _ => other = true,
        }
    }
    if other {
        ctx.dropped(DROPPED, "a grid's corner labels and intersection points".to_string());
    }
    out.style = match (lines, ticks) {
        (true, true) => GridStyle::LinesAndTicks,
        (false, _) => GridStyle::Ticks,
        (true, false) => GridStyle::Lines,
    };
    if measured {
        out.kind = GridKind::Measured;
        // Metres of the grid's own system, named by its code.
        out.crs = object(g, "projectedCoordinateSystem")
            .and_then(|c| num(c, "latestWkid").or(num(c, "wkid")))
            .filter(|c| *c > 0.0 && *c < 100_000.0)
            .map(|c| format!("EPSG:{c}"));
    }
    // One ArcGIS scales itself keeps the steps it last had, which may be a default never drawn.
    let span = if measured { ground } else { ground / 111_319.49 };
    let most = if measured { crate::layout::MAX_MEASURED_STEP } else { MAX_GRATICULE_STEP };
    let shows = |s: &f64| *s <= most && (!flag(g, "isAutoScaled") || (span / s >= 0.5 && span / s <= 100.0));
    match (across.filter(shows), up.filter(shows)) {
        (Some(x), y) => {
            out.step = x;
            out.step_y = y.filter(|y| (y - x).abs() > 1e-9);
        }
        (None, Some(y)) => out.step = y,
        (None, None) => {
            out.step = 0.0;
            ctx.approximated(APPROXIMATED, "a grid's spacing that ArcGIS chooses as it draws, chosen by RustGIS".to_string());
        }
    }
    out
}

/// The labels at one end of a grid's lines.
fn labels(tick: &Value, level: bool, out: &mut Grid, ctx: &mut Ctx) {
    let Some(end) = object(tick, "gridEndpoint") else { return };
    let Some(template) = object(end, "gridLabelTemplate") else { return };
    out.labels = true;
    out.label_position = LabelPosition::Outside;
    let text = word(template, "dynamicStringTemplate");
    if text.contains("units=\"dms\"") || text.contains("units='dms'") {
        out.format = CoordFormat::Dms;
    }
    out.hemisphere = text.to_ascii_lowercase().contains("showdirections=\"true\"");
    if let Some(s) = object(template, "symbol") {
        let look = text::read(s, LAYOUT_TEXT, ctx);
        out.label_size = look.size;
        if level && look.angle.rem_euclid(180.0) == 90.0 {
            out.label_orientation = Orientation::Vertical;
        }
    }
}
