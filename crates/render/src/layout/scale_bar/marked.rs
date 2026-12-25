//! A scale bar with marks, bar and gaps at sizes of their own ([`ScaleMarks`]): laid from the foot
//! of its box whatever the box's height, its first number starting at the box's left edge.

use super::*;
use rustgis_map::layout::ScaleMarks;

/// How tall a line of its text is, in text sizes.
const LINE: f32 = 1.117;

/// What it draws: its marks' and rows' places, and its texts by the middle of each.
struct Marked {
    /// Where the bar starts, a division's length, and its line's height on the page.
    x0: f32,
    seg: f32,
    line_y: f32,
    texts: Vec<(f32, f32, String)>,
    before: usize,
    divs: usize,
    parts: usize,
}

fn place(r: Rect, ground_per_pt: f64, bar: &BarOptions<'_>, marks: &ScaleMarks, ppp: f64, comma: bool) -> Option<Marked> {
    // The plain layout's bar: its unit, length and divisions.
    let plain = bar_layout(r, ground_per_pt, bar, ppp, comma)?;
    let BarLayout { before, divs, total, unit_m, parts, px, .. } = plain;
    let pt = (ppp * PT_PER_MM * 25.4 / 72.0) as f32;
    let len = (total * unit_m / ground_per_pt * ppp) as f32;
    let seg = len / divs.max(1) as f32;
    let measure = |s: &str| text::measure_in(s, px / 1.33, bar.face);
    let decimals = bar.decimals.map(usize::from);
    let number = |k: f64| {
        let v = total * k / divs.max(1) as f64;
        // Two decimals at most, as many as it needs, unless it says how many.
        match decimals {
            Some(_) => bar_number(v, total, decimals, comma),
            None => bar_number((v * 100.0).round() / 100.0, if v.abs() < 0.01 && v != 0.0 { v } else { 0.01 }, None, comma),
        }
    };
    let first = number(-(before as f64));
    let x0 = r.x() + measure(&first) / 2.0;
    let mark = (marks.division.max(marks.subdivision)) as f32 * pt;
    let body = if bar.style == ScaleBarStyle::Line { mark } else { marks.bar as f32 * pt };
    let (gap, unit_gap, line) = (marks.gap as f32 * pt, marks.unit_gap as f32 * pt, px * LINE);
    let unit = match bar.unit_label {
        Some(t) => t.to_string(),
        None => bar.units.resolve(total * unit_m).1.to_string(),
    };
    let has_unit = !unit.trim().is_empty();
    let at = bar.unit_label_position;
    let under = if has_unit && at == UnitLabelPosition::Below { unit_gap + line } else { 0.0 };
    // From the foot up: the unit's line, then the bar and its numbers in either order.
    let up = bar.label_position == ScaleLabelPosition::Above;
    let (line_y, label_y) = if up {
        let foot = r.bottom() - under;
        (foot, foot - body - gap - line / 2.0)
    } else {
        let label = r.bottom() - under - line / 2.0;
        (label - line / 2.0 - gap - if bar.style == ScaleBarStyle::Line { body } else { 0.0 }, label)
    };
    let mut texts: Vec<(f32, f32, String)> = (0..=divs).map(|j| (x0 + seg * j as f32, label_y, number(j as f64 - before as f64))).collect();
    if marks.midpoint && divs > before {
        texts.insert((before + 1).min(texts.len()), (x0 + seg * (before as f32 + 0.5), label_y, number(0.5)));
    }
    // A number that would run into the one before it is left out, the last aside.
    let last = texts.pop();
    let mut kept: Vec<(f32, f32, String)> = Vec::new();
    let clear = |a: &(f32, f32, String), b: &(f32, f32, String)| a.0 + measure(&a.2) / 2.0 <= b.0 - measure(&b.2) / 2.0;
    for t in texts {
        if kept.last().is_none_or(|k| clear(k, &t)) && last.as_ref().is_none_or(|l| clear(&t, l)) {
            kept.push(t);
        }
    }
    if let Some(l) = last {
        if has_unit {
            let w = measure(&unit) / 2.0;
            let (x, y) = match at {
                UnitLabelPosition::AfterLabels => (l.0 + measure(&l.2) / 2.0 + unit_gap + w, label_y),
                UnitLabelPosition::AfterBar => (x0 + len + unit_gap + w, line_y - body / 2.0),
                UnitLabelPosition::Below => (x0 + len / 2.0, r.bottom() - line / 2.0),
                UnitLabelPosition::Above => (x0 + len / 2.0, label_y - line - unit_gap),
            };
            kept.push((x, y, unit));
        }
        kept.push(l);
    }
    Some(Marked { x0, seg, line_y, texts: kept, before, divs, parts })
}

/// Draws the scale bar `bar` in `r` with its `marks`, as [`scale_bar`] takes the rest.
pub(super) fn draw(
    pm: &mut Canvas,
    r: Rect,
    ground_per_pt: f64,
    (bar, marks): (&BarOptions<'_>, &ScaleMarks),
    (dark, light): (Rgba, Rgba),
    ppp: f64,
    comma: bool,
) {
    let Some(Marked { x0, seg, line_y, texts, before, divs, parts }) = place(r, ground_per_pt, bar, marks, ppp, comma) else { return };
    let pt = (ppp * PT_PER_MM * 25.4 / 72.0) as f32;
    let px = SCALE_BAR_TEXT_PT as f32 * layout_text_scale(bar.text_size, SCALE_BAR_TEXT_PT) as f32 * 1.33 * ppp as f32;
    let left = |x: f32, s: &str| x - text::measure_in(s, px / 1.33, bar.face) / 2.0;
    if let Some(halo) = bar.halo.drawn(dark) {
        for (x, y, s) in &texts {
            text::styled_halo_at(pm, s, left(*x, s), *y, px, bar.face, 0.0, halo, ppp as f32);
        }
    }
    let line = Stroke { width: marks.width as f32 * pt, line_cap: tiny_skia::LineCap::Round, ..Stroke::default() };
    let len = seg * divs as f32;
    if bar.style == ScaleBarStyle::Line {
        // Its marks point at the numbers.
        let toward = if bar.label_position == ScaleLabelPosition::Above { -pt } else { pt };
        let mut path = PathBuilder::new();
        path.move_to(x0, line_y);
        path.line_to(x0 + len, line_y);
        for j in 0..=divs {
            let x = x0 + seg * j as f32;
            for p in 0..if j < divs { parts.max(1) } else { 1 } {
                let tall = if p == 0 { marks.division } else { marks.subdivision } as f32 * toward;
                if tall != 0.0 {
                    let x = x + seg * p as f32 / parts.max(1) as f32;
                    path.move_to(x, line_y);
                    path.line_to(x, line_y + tall);
                }
            }
        }
        if let Some(p) = path.finish() {
            pm.stroke_path(&p, &paint(dark, 1.0), &line, Transform::identity(), None);
        }
    } else {
        let tall = marks.bar as f32 * pt;
        let rows = if marks.double { 2 } else { 1 };
        let row = tall / rows as f32;
        // The first division after zero is cut into its parts, one light, one dark.
        let mut cells = Vec::new();
        for j in 0..divs {
            let cut = if j == before { parts.max(1) } else { 1 };
            cells.extend((0..cut).map(|p| (x0 + seg * (j as f32 + p as f32 / cut as f32), seg / cut as f32)));
        }
        for (i, (x, w)) in cells.into_iter().enumerate() {
            for k in 0..rows {
                let color = if (i + k).is_multiple_of(2) { dark } else { light };
                if let Some(b) = Rect::from_xywh(x, line_y - tall + row * k as f32, w, row) {
                    pm.fill_rect(b, &paint(color, 1.0), Transform::identity(), None);
                }
            }
        }
        if let Some(b) = Rect::from_xywh(x0, line_y - tall, len, tall) {
            pm.stroke_path(&PathBuilder::from_rect(b), &paint(dark, 1.0), &line, Transform::identity(), None);
        }
    }
    for (x, y, s) in &texts {
        text::styled_at(pm, s, left(*x, s), *y, px, dark, bar.face, 0.0);
    }
}
