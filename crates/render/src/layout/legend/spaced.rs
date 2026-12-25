//! A legend with gaps of its own ([`LegendSpacing`]): its rows as tall as their patch or text, the
//! gaps between them as given, all drawn smaller together where they don't fit the box.

use super::*;
use rustgis_map::layout::LegendSpacing;

/// How tall a line of its text is, in text sizes.
const LINE: f32 = 1.2;
/// The sizes tried between whole and the smallest.
const STEPS: usize = 200;

/// One row's sides at full size, in pixels: its height, its symbol's side, its text's width and
/// size, and the gap over it.
struct Side {
    height: f32,
    symbol: f32,
    text: f32,
    px: f32,
    over: f32,
    /// Whether a column can start here: not at the class right under its layer's name.
    opens: bool,
}

/// A legend's columns at a size: the rows each starts at, how wide each is, and whether they fit.
struct Fit {
    k: f32,
    starts: Vec<usize>,
    widths: Vec<f32>,
    whole: bool,
}

/// Draws the legend's `rows` in `r` under its `title`, and what they were drawn at.
pub(super) fn draw(
    pm: &mut Canvas,
    r: Rect,
    map: &Map,
    (title, columns, fit): (&str, usize, LegendFit),
    rows: &[LegendRow],
    (opts, spacing): (&LegendOptions, &LegendSpacing),
    ink: Rgba,
    ppp: f32,
) -> Option<Fitted> {
    // A point of the page, grown with the legend's text.
    let pt = (f64::from(ppp) * PT_PER_MM * 25.4 / 72.0) as f32;
    let grown = (opts.text_size / spacing.text_size) as f32 * pt;
    let [title_gap, name_gap, class_gap, item_gap, patch_gap, column_gap, over_gap] =
        [spacing.title, spacing.name, spacing.class, spacing.item, spacing.patch, spacing.column, spacing.over_gap]
            .map(|g| g as f32 * grown);
    let look = opts.look();
    let across = PatchSize { straight: true, ..opts.patch.across(opts.size, ppp) };
    // A row without a name over it has its label's look; so does a layer in one symbol.
    let words = |row: &'_ LegendRow| match row {
        LegendRow::Plain(..) => {
            let pt = LEGEND_LABEL_PT * opts.size * opts.styles.label.factor();
            (pt, level_face(opts.styles.label, opts.face, false), opts.styles.label.color.unwrap_or(ink))
        }
        LegendRow::Heading(_) => {
            let pt = opts.size * LEGEND_TEXT_PT as f32 * (spacing.over_text / spacing.text_size) as f32;
            (pt, opts.face, opts.styles.layer.color.unwrap_or(ink))
        }
        LegendRow::Head(_) => {
            let (_, pt, face) = row.label(opts.size, look).unwrap_or(("", 0.0, opts.face));
            (pt, face, opts.styles.layer.color.unwrap_or(ink))
        }
        _ => {
            let (_, pt, face) = row.label(opts.size, look).unwrap_or(("", 0.0, opts.face));
            (pt, face, opts.styles.label.color.unwrap_or(ink))
        }
    };
    let shown = |row: &LegendRow| row.label(opts.size, look).map_or_else(String::new, |(s, ..)| s.to_string());
    let mut sides: Vec<Side> = Vec::with_capacity(rows.len());
    for row in rows {
        let (size, face, _) = words(row);
        let symbol = row.symbol_side(opts.scale) * ppp;
        let px = size * 1.33 * ppp;
        let line = px * LINE;
        let named = matches!(row, LegendRow::Head(_) | LegendRow::Heading(_));
        let under_name = matches!(sides.len().checked_sub(1).and_then(|i| rows.get(i)), Some(LegendRow::Head(_) | LegendRow::Heading(_)));
        let height = match row {
            LegendRow::Head(_) | LegendRow::Heading(_) => line,
            LegendRow::Plain(..) | LegendRow::Class(..) => line.max(across.height).max(symbol),
            LegendRow::Picture(p) => picture_size(p).1 * opts.size * ppp,
            LegendRow::Heat(..) => HEAT_ROWS * line,
            _ => row.height_beside(symbol / ppp, opts.size, look) * ppp,
        };
        let over = match row {
            _ if sides.is_empty() => 0.0,
            _ if matches!(rows.get(sides.len() - 1), Some(LegendRow::Heading(_))) => over_gap,
            _ if under_name => name_gap,
            LegendRow::Class(..) => class_gap,
            _ => item_gap,
        };
        let text = text::measure_in(&shown(row), px / 1.33, face).max(row.text_width(opts.size, look) * if named { ppp } else { 0.0 });
        sides.push(Side { height, symbol, text, px, over, opens: !under_name });
    }
    let patch = sides.iter().map(|s| s.symbol).fold(across.width, f32::max);
    // The title at its own size.
    let title_px = LEGEND_TITLE_PT * opts.size * opts.styles.title.factor() * 1.33 * ppp;
    let title_h = if title.is_empty() { 0.0 } else { title_px * LINE + title_gap };
    let width = |i: usize| match (rows.get(i), sides.get(i)) {
        (Some(LegendRow::Head(_) | LegendRow::Heading(_) | LegendRow::Picture(_)), Some(s)) => s.text,
        (Some(_), Some(s)) => patch + patch_gap + s.text,
        _ => 0.0,
    };
    // The rows in `columns` columns at `k` times their size, each filled down the box.
    let lay = |k: f32, columns: usize, room: f32| {
        let (mut starts, mut widths, mut y, mut whole) = (vec![0usize], vec![0.0f32], 0.0f32, true);
        for (i, s) in sides.iter().enumerate() {
            let first = starts.last() == Some(&i);
            let mut need = s.height + if first { 0.0 } else { s.over };
            // A name takes the row under it along.
            let ahead = match (rows.get(i), sides.get(i + 1)) {
                (Some(LegendRow::Head(_) | LegendRow::Heading(_)), Some(next)) => next.over + next.height,
                _ => 0.0,
            };
            if !first && s.opens && (y + need + ahead) * k > room && starts.len() < columns {
                starts.push(i);
                widths.push(0.0);
                (y, need) = (0.0, s.height);
            }
            y += need;
            whole &= y * k <= room * 1.001;
            if let Some(w) = widths.last_mut() {
                *w = w.max(width(i));
            }
        }
        let across = widths.iter().sum::<f32>() + column_gap * (widths.len() - 1) as f32;
        whole &= across * k <= r.width() * 1.001;
        Fit { k, starts, widths, whole }
    };
    let columns = legend_columns_in_range(columns);
    let most = if matches!(fit, LegendFit::AdjustColumns | LegendFit::AdjustColumnsAndSize) { MAX_LEGEND_COLUMNS } else { columns };
    // Never smaller than its smallest text.
    let least = sides.iter().filter(|s| s.text > 0.0).map(|s| s.px).fold(f32::INFINITY, f32::min);
    let floor = if least.is_finite() { (spacing.min_text as f32 * pt / least).clamp(0.05, 1.0) } else { 1.0 };
    let shrinks = matches!(fit, LegendFit::AdjustSize | LegendFit::AdjustColumnsAndSize);
    let mut best = lay(1.0, columns, r.height() - title_h);
    if !best.whole {
        // The largest size at which it fits, in the fewest columns that reach it.
        'sizes: for step in 0..=if shrinks { STEPS } else { 0 } {
            let k = 1.0 - (1.0 - floor) * step as f32 / STEPS as f32;
            for c in if most > columns { 1..=most } else { columns..=columns } {
                let tried = lay(k, c, r.height() - title_h * k);
                if tried.whole {
                    best = tried;
                    break 'sizes;
                }
            }
            if step == STEPS {
                best = lay(floor, columns, r.height() - title_h * floor);
            }
        }
    }
    let Fit { k, starts, widths, whole } = best;
    let size = opts.size * k;
    let fitted = Fitted {
        columns: starts.len(),
        size,
        text_size: opts.text_size * f64::from(k),
        too_wide: false,
        too_tall: !whole,
        starts: starts.clone(),
    };
    let passes: &[Pass] = if opts.halo.on { &[Pass::Halos, Pass::Ink] } else { &[Pass::Ink] };
    let (patch_px, across) = (patch * k, PatchSize { straight: true, ..opts.patch.across(size, ppp) });
    for &pass in passes {
        let said = (pass, opts.halo, ppp);
        if !title.is_empty() {
            let face = level_face(opts.styles.title, opts.face, true);
            let at = (r.x(), r.y() + title_px * k * LINE / 2.0);
            legend_line(pm, title, at, title_px * k, opts.styles.title.color.unwrap_or(ink), face, said);
        }
        let mut x = r.x();
        for ((start, end), width) in starts.iter().zip(starts.iter().skip(1).chain([&rows.len()])).zip(&widths) {
            let mut y = r.y() + title_h * k;
            for (i, (row, s)) in rows.iter().zip(&sides).enumerate().skip(*start).take(end.saturating_sub(*start)) {
                y += if i == *start { 0.0 } else { s.over * k };
                let h = s.height * k;
                let (_, face, color) = words(row);
                let middle = y + h / 2.0;
                let beside = x + patch_px + patch_gap * k;
                let mut swatch = |l: &rustgis_map::Layer, (sym, strokes, fills), own| {
                    if pass == Pass::Ink {
                        let ((sym, strokes, fills), gt) = patched((sym, strokes, fills), own, l.geometry_type());
                        let room = (ppp, across, (0.0, patch_gap * k));
                        swatch_as(pm, (x, y, patch_px, h), (l, gt), (&sym, strokes, fills), map.layer_opacity(l), opts.scale, room);
                    }
                };
                let (words, left) = match row {
                    LegendRow::Plain(l, name, own) => {
                        let sym = l.renderer.symbol_for(&l.dataset, 0);
                        swatch(l, (sym, l.line_strokes.as_slice(), l.fill_layers.as_slice()), *own);
                        (name.as_ref(), beside)
                    }
                    LegendRow::Class(l, en, given) => {
                        swatch(l, (en.symbol, row_strokes(l, en), row_fills(l, en)), given.patch);
                        (en.label.as_str(), beside)
                    }
                    LegendRow::Head(name) | LegendRow::Heading(name) => (name.as_ref(), x),
                    LegendRow::Heat(l, heat) => {
                        if pass == Pass::Ink {
                            heat_bar(pm, (x, y, across.width, h), &heat.ramp, map.layer_opacity(l), ppp);
                        }
                        let (high, low) = heat_ends(heat);
                        let end = h / HEAT_ROWS / 2.0;
                        legend_line(pm, &high, (beside, y + end), s.px * k, color, face, said);
                        legend_line(pm, low, (beside, y + h - end), s.px * k, color, face, said);
                        ("", beside)
                    }
                    LegendRow::Picture(p) => {
                        if let (rustgis_tiles::cache::Payload::Image(pic), Some(room)) =
                            (&**p, Rect::from_ltrb(x, y, r.right().max(x + 1.0), r.bottom().max(y + 1.0)))
                        {
                            legend_picture(pm, room, y, pic, ppp * size, pass);
                        }
                        ("", x)
                    }
                    LegendRow::Sizes(..) | LegendRow::Break | LegendRow::OneRow | LegendRow::Under => ("", x),
                };
                if !words.trim().is_empty() {
                    legend_line(pm, words, (left, middle), s.px * k, color, face, said);
                }
                y += h;
            }
            x += (width + column_gap) * k;
        }
    }
    Some(fitted)
}
