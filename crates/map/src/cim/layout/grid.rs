//! A map frame's graticules and grids.

use serde_json::Value;

use super::{APPROXIMATED, DROPPED, FRAME, Units, settle};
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
        // Corner labels and points, which aren't drawn, are said as it is read.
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

/// One grid, on a frame `ground` metres wide.
fn grid(g: &Value, measured: bool, ground: f64, units: Units, ctx: &mut Ctx) -> Grid {
    let mut out = Grid { labels: false, halo: crate::layout::TextHalo::default(), ..Grid::default() };
    let (mut lines, mut ticks, mut other) = (false, false, false);
    // The steps of its lines, and of its ticks, which stand for those of a grid with no lines.
    let (mut steps, mut tick_steps) = ([None; 2], [None; 2]);
    for l in list(g, "gridLines").iter().filter(|l| kind(l) == "CIMGridLine").take(200) {
        let interval = object(l, "pattern").filter(|p| kind(p) == "CIMGridPattern").and_then(|p| num(p, "interval")).filter(|i| *i > 0.0);
        match word(l, "elementType") {
            "Line" => {
                let p = object(l, "symbol").map(|s| text::plain(s, GRID, ctx)).unwrap_or_default();
                if let Some((color, width)) = p.stroke {
                    lines = true;
                    (out.color, out.width) = (color, width * PT);
                }
                step(&mut steps, l, interval);
            }
            "Tick" => {
                step(&mut tick_steps, l, interval);
                for t in ["fromTick", "toTick"]
                    .iter()
                    .filter_map(|k| object(l, k).filter(|t| kind(t) == "CIMExteriorTick"))
                    .filter(|t| flag(t, "isVisible"))
                {
                    ticks = true;
                    out.tick_length = (num(t, "length").unwrap_or(0.0).abs() * units.mm).clamp(0.0, crate::layout::MAX_TICK_MM);
                    if !lines && let Some((color, width)) = object(t, "symbol").and_then(|s| text::plain(s, GRID, ctx).stroke) {
                        (out.color, out.width) = (color, width * PT);
                    }
                }
            }
            "Label" => {
                for t in ["fromTick", "toTick"].iter().filter_map(|k| object(l, k).filter(|t| kind(t) == "CIMExteriorTick")) {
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
    let [across, up] = [0, 1].map(|i: usize| steps.get(i).copied().flatten().or(tick_steps.get(i).copied().flatten()).filter(shows));
    match (across, up) {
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

/// Keeps the first step of `line`'s direction: lines running north–south are a step of longitude
/// (easting) apart, the first of `steps`.
fn step([across, up]: &mut [Option<f64>; 2], line: &Value, interval: Option<f64>) {
    let own = if word(line, "gridLineOrientation") == "NorthSouth" { across } else { up };
    *own = own.or(interval);
}

/// The labels at one end of a grid's lines.
fn labels(tick: &Value, level: bool, out: &mut Grid, ctx: &mut Ctx) {
    let Some(end) = object(tick, "gridEndpoint").filter(|e| kind(e) == "CIMGridEndpoint") else { return };
    let Some(template) = object(end, "gridLabelTemplate").filter(|t| kind(t) == "CIMSimpleGridLabelTemplate") else { return };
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

#[cfg(test)]
mod tests {
    use super::super::tests::{frame, layout};
    use super::*;
    use crate::layout::{ElementKind, Layout};
    use serde_json::json;

    fn graticule(interval: f64, automatic: bool) -> Value {
        let label = json!({"type": "CIMExteriorTick", "isVisible": false, "gridEndpoint": {"type": "CIMGridEndpoint",
            "gridLabelTemplate": {"type": "CIMSimpleGridLabelTemplate", "symbol": {"type": "CIMSymbolReference", "symbol": {"type": "CIMTextSymbol", "height": 8, "angle": 90}},
                "dynamicStringTemplate": "<dyn type=\"grid\" units=\"dms\" showDirections=\"true\"/>"}}});
        let tick = json!({"type": "CIMExteriorTick", "isVisible": true, "length": 0.1});
        let pattern = json!({"type": "CIMGridPattern", "interval": interval});
        let line = |element: &str, tick: &Value| json!({"type": "CIMGridLine", "elementType": element, "gridLineOrientation": "EastWest", "pattern": pattern, "fromTick": tick, "toTick": tick});
        json!({"type": "CIMGraticule", "isVisible": true, "isAutoScaled": automatic, "gridLines": [line("Tick", &tick), line("Label", &label)]})
    }

    /// The grids of a map frame 10 inches wide at 1:10,000,000, about 23° across.
    fn grids(all: Value) -> (Vec<Grid>, usize) {
        let mut f = frame("Main");
        f["grids"] = all;
        f["view"]["camera"]["scale"] = json!(1e7);
        let (l, notes) = layout(json!([f]));
        let of = |l: &Layout| match &l.elements[0].kind {
            ElementKind::MapFrame { grid, grids, .. } => grid.iter().chain(grids).cloned().collect(),
            _ => Vec::new(),
        };
        (of(&l.layout), notes)
    }

    #[test]
    fn a_graticule_keeps_its_steps_ticks_and_labels() {
        let (all, notes) = grids(json!([graticule(5.0, true)]));
        let [g] = all.as_slice() else { panic!("one grid") };
        assert_eq!((notes, g.step, g.style, g.labels, g.hemisphere), (0, 5.0, GridStyle::Ticks, true, true));
        assert!((g.tick_length - 2.54).abs() < 1e-9 && g.label_size == 8.0 && g.format == CoordFormat::Dms);
        assert_eq!(g.label_orientation, Orientation::Vertical);
    }

    #[test]
    fn a_spacing_never_drawn_is_chosen_and_said() {
        // An automatic one wider than the map; a fixed one is kept however wide.
        let (all, notes) = grids(json!([graticule(80.0, true)]));
        assert_eq!((all[0].step, notes), (0.0, 1));
        let (all, notes) = grids(json!([graticule(80.0, false)]));
        assert_eq!((all[0].step, notes), (80.0, 0));
    }

    #[test]
    fn hidden_and_extra_grids_are_left_out() {
        let mut hidden = graticule(5.0, true);
        hidden["isVisible"] = json!(false);
        assert_eq!(grids(json!([hidden, 3, null, {"type": "CIMGraticule", "isVisible": true, "gridLines": 4}])).0.len(), 1);
        let (all, notes) = grids(Value::Array(vec![graticule(5.0, true); 9]));
        assert_eq!((all.len(), notes), (MAX_GRIDS, 1));
    }
}
