//! Pixels of strokes fitted to their line's ends and of the fills drawn from a polygon's edge.
use super::*;
use rustgis_data::geometry::Geometry;
use rustgis_data::{Dataset, GeometryType};
use rustgis_map::fills::{FillLayer, FillPattern};
use rustgis_map::symbology::Dash;
use rustgis_map::{Basemap, Camera, DashEnds, LineCap, LineFit, LineJoin, LineStroke, Map, Marker, Renderer, Symbol};

const RED: Rgba = Rgba::rgb(255, 0, 0);

/// A 100 by 60 point map at one pixel a point, one map unit a pixel, of one feature.
fn frame(g: Geometry, gt: GeometryType, change: impl FnOnce(&mut rustgis_map::Layer)) -> Pixmap {
    let d = 111_319.490_793;
    let to = |c: Coord| Coord { x: c.x / d, y: -c.y / d };
    let ring = |r: Vec<Coord>| r.into_iter().map(to).collect::<Vec<_>>();
    let g = match g {
        Geometry::Line(l) => Geometry::Line(l.into_iter().map(ring).collect()),
        Geometry::Polygon(p) => Geometry::Polygon(p.into_iter().map(|p| p.into_iter().map(ring).collect()).collect()),
        g => g,
    };
    let mut ds = Dataset::new("t", gt, vec![]);
    ds.push(Some(g), vec![]);
    let mut m = Map::new("t");
    m.basemap = Basemap::Blank;
    let id = m.add_dataset(ds);
    let l = m.layer_mut(id).unwrap();
    let none = Rgba::TRANSPARENT;
    l.renderer = Renderer::Single(Symbol { fill: none, stroke: none, stroke_width: 0.0, size: 6.0, marker: Marker::Circle });
    change(l);
    let camera = Camera { center: Coord { x: 50.0, y: -30.0 }, res: 1.0, bearing: 0.0, pitch: 0.0 };
    let view = View { width: 100.0, height: 60.0, pixels_per_point: 1.0, camera, sky: false };
    let Some(RenderOutput::Cpu(r)) = render_backend(&mut m, &view, Backend::Cpu) else { panic!("no frame") };
    r.pixmap
}

fn at(x: f64, y: f64) -> Coord {
    Coord { x, y }
}

fn row(dash: Option<Dash>, fit: Option<LineFit>) -> Vec<bool> {
    let line = Geometry::Line(vec![vec![at(10.0, 30.0), at(90.0, 30.0)]]);
    let s =
        LineStroke { color: Some(RED), width: Some(4.0), cap: LineCap::Butt, join: LineJoin::Miter, dash, fit, ..LineStroke::default() };
    let pm = frame(line, GeometryType::Polyline, |l| l.line_strokes = vec![s]);
    (0..100).map(|x| red(&pm, x, 30)).collect()
}

fn red(pm: &Pixmap, x: u32, y: u32) -> bool {
    pm.pixel(x, y).is_some_and(|p| p.red() > 200 && p.green() < 100)
}

fn runs(r: &[bool]) -> Vec<usize> {
    r.chunk_by(|a, b| a == b).filter(|c| c[0]).map(<[bool]>::len).collect()
}

#[test]
fn a_dash_pattern_meets_the_lines_ends_as_its_fit_says() {
    let dash = Dash::new(&[10.0, 6.0]);
    // Free: from the start, cut where the line ends: 5 rounds of 16.
    let free = row(dash, None);
    assert_eq!(runs(&free), [10, 10, 10, 10, 10]);
    assert!(!free[89], "the last gap is at the end");
    // Half a dash at each end: 5 rounds, the pattern as it is.
    let half = row(dash, Some(LineFit { ends: DashEnds::HalfDash, ..LineFit::default() }));
    assert_eq!(runs(&half), [5, 10, 10, 10, 10, 5]);
    let gap = row(dash, Some(LineFit { ends: DashEnds::HalfGap, ..LineFit::default() }));
    assert!(!gap[10] && !gap[89], "{gap:?}");
    assert_eq!(runs(&gap), [10, 10, 10, 10, 10]);
    let full = row(dash, Some(LineFit { ends: DashEnds::FullDash, ..LineFit::default() }));
    assert!(full[10] && full[89], "{full:?}");
    // Started 4 points into the pattern.
    let moved = row(dash, Some(LineFit { dash_offset: 4.0, ..LineFit::default() }));
    assert_eq!(runs(&moved)[0], 6);
}

#[test]
fn corners_hold_a_dash_pattern() {
    // 40 points across, 30 down, 34 back and open: three sides, a pattern of 16.
    let line = Geometry::Line(vec![vec![at(20.0, 10.0), at(60.0, 10.0), at(60.0, 40.0), at(26.0, 40.0)]]);
    let of = |fit: LineFit, line: &Geometry, ty: GeometryType| {
        let s = LineStroke {
            color: Some(RED),
            width: Some(4.0),
            cap: LineCap::Butt,
            join: LineJoin::Miter,
            dash: Dash::new(&[10.0, 6.0]),
            fit: Some(fit),
            ..LineStroke::default()
        };
        frame(line.clone(), ty, |l| match ty {
            GeometryType::Polygon => {
                l.fill_layers = vec![FillLayer { color: None, pattern: FillPattern::Outline { stroke: s }, level: None }];
            }
            _ => l.line_strokes = vec![s],
        })
    };
    let held = LineFit { ends: DashEnds::HalfDash, corner: Some(60.0), corner_ends: DashEnds::HalfDash, ..LineFit::default() };
    let pm = of(held, &line, GeometryType::Polyline);
    // Three rounds (40 / 16, rounded) on the first side, half a dash at each end, its corner whole.
    let top: Vec<bool> = (20..62).map(|x| red(&pm, x, 10)).collect();
    assert_eq!(runs(&top).len(), 4, "{top:?}");
    assert!(red(&pm, 61, 8), "the corner's outer point");
    // Two rounds on the second: the same from either end.
    let side: Vec<bool> = (12..38).map(|y| red(&pm, 60, y)).collect();
    assert!(side.iter().eq(side.iter().rev()), "{side:?}");
    // Not held by a turn past it.
    let free = of(LineFit { corner: Some(100.0), ..held }, &line, GeometryType::Polyline);
    let side: Vec<bool> = (12..38).map(|y| red(&free, 60, y)).collect();
    assert!(!side.iter().eq(side.iter().rev()), "{side:?}");
    // A ring has all its corners whole, the one it starts at too.
    let ring = vec![at(20.0, 10.0), at(60.0, 10.0), at(60.0, 40.0), at(20.0, 40.0), at(20.0, 10.0)];
    let pm = of(held, &Geometry::Polygon(vec![vec![ring]]), GeometryType::Polygon);
    for (x, y) in [(18, 8), (61, 8), (61, 41), (18, 41)] {
        assert!(red(&pm, x, y), "{x} {y}");
    }
}

/// Between an end that holds a whole dash and a corner that holds half of one, 100 long with
/// dashes and gaps of 10: rounds of 20 and half a dash more.
#[test]
fn a_pattern_meets_two_ends_that_ask_for_different_things() {
    use crate::edge::pattern_fit;
    let (full, half) = (DashEnds::FullDash, DashEnds::HalfDash);
    let fit = |ends, len| pattern_fit(ends, &[10.0, 10.0], 0.0, len, false);
    let near =
        |(s, k): (f64, f64), (start, stretch): (f64, f64)| assert!((s - start).abs() < 1e-9 && (k - stretch).abs() < 1e-9, "{s} {k}");
    // (100 - 5) / 20 is 4.75, five rounds: 105 of the pattern in 100.
    near(fit([full, half], 100.0), (0.0, 100.0 / 105.0));
    near(fit([half, full], 100.0), (5.0 * 100.0 / 105.0, 100.0 / 105.0));
    // One too short for a round is all dash, between two half dashes never.
    near(fit([full, half], 14.0), (0.0, 14.0 / 5.0));
    near(fit([half, half], 4.0), (1.0, 4.0 / 20.0));
    near(fit([DashEnds::Free, half], 50.0), (0.0, 1.0));
}

#[test]
fn a_lines_ends_are_left_undrawn() {
    let r = row(None, Some(LineFit { trim: [8.0, 20.0], ..LineFit::default() }));
    assert_eq!(runs(&r), [52]);
    assert!(!r[17] && r[18] && r[69] && !r[70]);
}

fn square(pattern: FillPattern) -> Pixmap {
    let ring = vec![at(20.0, 10.0), at(80.0, 10.0), at(80.0, 50.0), at(20.0, 50.0), at(20.0, 10.0)];
    frame(Geometry::Polygon(vec![vec![ring]]), GeometryType::Polygon, |l| {
        l.fill_layers = vec![FillLayer { color: Some(RED), pattern, level: None }]
    })
}

#[test]
fn an_outline_as_a_fill_is_centred_on_the_edge_or_moved_from_it() {
    let on = |offset: f32| {
        let stroke = LineStroke { color: Some(RED), width: Some(4.0), offset, join: LineJoin::Miter, ..LineStroke::default() };
        square(FillPattern::Outline { stroke })
    };
    let across = |pm: &Pixmap| (0..40).filter(|x| red(pm, *x, 30)).collect::<Vec<_>>();
    assert_eq!(across(&on(0.0)), [18, 19, 20, 21]);
    // Out of the polygon and into it, whichever way its ring runs.
    assert_eq!(across(&on(-4.0)), [14, 15, 16, 17]);
    assert_eq!(across(&on(4.0)), [22, 23, 24, 25]);
}

#[test]
fn a_grown_fill_reaches_past_the_edge_and_a_shrunk_one_stops_short() {
    let first = |pm: &Pixmap| (0..100).find(|x| red(pm, *x, 30));
    assert_eq!(first(&square(FillPattern::Grown { distance: 5.0 })), Some(15));
    assert_eq!(first(&square(FillPattern::Grown { distance: -5.0 })), Some(25));
}

#[test]
fn a_marker_in_the_middle_is_there() {
    let p = FillPattern::Center {
        marker: Marker::Square,
        // Nine tenths of it: a square's width.
        size: 10.0 / 0.9,
        outline: None,
        outline_width: 0.0,
        offset: [0.0; 2],
        angle: 0.0,
        clip: false,
    };
    let pm = square(p);
    assert_eq!((0..100).filter(|x| red(&pm, *x, 30)).collect::<Vec<_>>(), (45..55).collect::<Vec<_>>());
    assert_eq!((0..60).filter(|y| red(&pm, 50, *y)).count(), 10);
}

#[test]
fn dashed_hatch_lines_are_dashed() {
    let stroke =
        LineStroke { color: Some(RED), width: Some(2.0), cap: LineCap::Butt, dash: Dash::new(&[6.0, 6.0]), ..LineStroke::default() };
    let pm = square(FillPattern::Lines { angle: 0.0, spacing: 10.0, offset: 0.0, stroke });
    let inked = (10..50).filter(|y| (20..80).any(|x| red(&pm, x, *y))).collect::<Vec<_>>();
    assert_eq!(inked.len(), 8, "{inked:?}");
    let n = (20..80).filter(|x| red(&pm, *x, inked[0])).count();
    assert!((26..=34).contains(&n), "{n}");
    assert!(!red(&pm, 10, inked[0]), "cut at the edge");
}
