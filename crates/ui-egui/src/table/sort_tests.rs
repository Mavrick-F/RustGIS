//! Sorting by several columns: a Shift-click on a header sorts within the columns before it
//! (#5419).

use egui::{Modifiers, vec2};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use rustgis_engine::data::{Dataset, Field, FieldType, GeometryType, Value as V};

use crate::RustGisApp;

type Table = Harness<'static, RustGisApp>;

/// The table docked under the map, showing five cities in no order. Rows 1 and 4 tie on
/// Continent and Pop, so only Name can order them.
fn table() -> Table {
    let mut app = RustGisApp::new(rustgis_engine::Session::new(rustgis_engine::Project::default()));
    let fields = vec![Field::new("Continent", FieldType::Text), Field::new("Pop", FieldType::Integer), Field::new("Name", FieldType::Text)];
    let mut ds = Dataset::new("Cities", GeometryType::Point, fields);
    for (continent, pop, name) in [("Europe", 10, "a"), ("Asia", 30, "b"), ("Europe", 50, "c"), ("Asia", 20, "d"), ("Asia", 30, "e")] {
        ds.push(None, vec![V::Text(continent.into()), V::Int(pop), V::Text(name.into())]);
    }
    let id = app.session.map_mut().add_dataset(ds);
    app.session.table_layer = Some(id);
    let mut h = Harness::builder().with_size(vec2(1400.0, 1000.0)).build_ui_state(
        |ui, app: &mut RustGisApp| {
            app.logic(&ui.ctx().clone());
            super::show(app, ui);
        },
        app,
    );
    h.run_steps(3);
    h
}

/// Clicks the widget labelled `header` and lets the table redraw.
fn click(h: &mut Table, header: &str) {
    h.get_by_label(header).click();
    h.run_steps(3);
}

/// Clicks the widget labelled `header` with Shift held.
fn shift_click(h: &mut Table, header: &str) {
    h.get_by_label(header).click_modifiers(Modifiers::SHIFT);
    h.run_steps(3);
}

/// The rows as the sorted table shows them.
fn rows(h: &Table) -> &[usize] {
    &h.state().table.row_order.as_ref().expect("the rows are sorted").indices
}

/// Shift-click adds, reverses and removes a column of the sort; a plain click starts over.
#[test]
fn shift_click_sorts_within_the_first_column() {
    let mut h = table();
    click(&mut h, "Continent");
    assert_eq!(rows(&h), [1, 3, 4, 0, 2]);

    // Added last, ascending: each arrow has its place in the order.
    shift_click(&mut h, "Pop");
    assert_eq!(rows(&h), [3, 1, 4, 0, 2], "by population within each continent");
    h.get_by_label("Continent ↑1");
    h.get_by_label("Pop ↑2");

    // A third column orders what ties on both.
    shift_click(&mut h, "Name");
    shift_click(&mut h, "Name ↑3");
    assert_eq!(rows(&h), [3, 4, 1, 0, 2]);
    shift_click(&mut h, "Name ↓3");
    assert_eq!(rows(&h), [3, 1, 4, 0, 2]);
    h.get_by_label("Name");

    // Shift-clicked again a column is reversed, and once more it leaves the sort.
    shift_click(&mut h, "Pop ↑2");
    assert_eq!(rows(&h), [1, 4, 3, 2, 0]);
    shift_click(&mut h, "Pop ↓2");
    assert_eq!(rows(&h), [1, 3, 4, 0, 2]);
    h.get_by_label("Continent ↑");
    h.get_by_label("Pop");

    // A plain click after a sort by several columns sorts by its column alone, ascending.
    shift_click(&mut h, "Pop");
    click(&mut h, "Continent ↑1");
    assert_eq!(rows(&h), [1, 3, 4, 0, 2]);
    h.get_by_label("Continent ↑");
    h.get_by_label("Pop");
    shift_click(&mut h, "Pop");
    click(&mut h, "Pop ↑2");
    assert_eq!(rows(&h), [0, 3, 1, 4, 2]);
    h.get_by_label("Pop ↑");
    h.get_by_label("Continent");

    // With nothing sorted, a Shift-click does what a click does.
    click(&mut h, "Pop ↑");
    click(&mut h, "Pop ↓");
    assert!(h.state().table.row_order.is_none(), "unsorted");
    shift_click(&mut h, "Name");
    assert_eq!(rows(&h), [0, 1, 2, 3, 4]);
    h.get_by_label("Name ↑");
}

/// Hide Column takes only the hidden column out of the sort.
#[test]
fn hiding_a_sorted_column_keeps_the_rest_of_the_sort() {
    let mut h = table();
    click(&mut h, "Continent");
    shift_click(&mut h, "Pop");
    h.get_by_label("Continent ↑1").click_secondary();
    h.run_steps(2);
    click(&mut h, "Hide Column");
    assert_eq!(rows(&h), [0, 3, 1, 4, 2], "still by population");
    h.get_by_label("Pop ↑").click_secondary();
    h.run_steps(2);
    click(&mut h, "Hide Column");
    assert!(h.state().table.row_order.is_none(), "no sorted column is left");
}

/// A Shift-click on a header sorts without extending a text selection onto it.
#[test]
fn shift_click_on_a_header_selects_no_text() {
    let mut h = table();
    click(&mut h, "Continent");
    shift_click(&mut h, "Pop");
    let selected = h.ctx.with_plugin(|s: &mut egui::text_selection::LabelSelectionState| s.has_selection());
    assert_eq!(selected, Some(false), "no header text is highlighted");
}

/// A table of more rows than a frame sorts, docked under the map, its values in no order. Row 0
/// holds the greatest, so sorted up it goes last.
#[cfg(not(target_arch = "wasm32"))]
fn long_table() -> (Table, u32) {
    let mut app = RustGisApp::new(rustgis_engine::Session::new(rustgis_engine::Project::default()));
    let n = super::SORT_ON_FRAME + 1;
    let mut ds = Dataset::new("Long", GeometryType::Point, vec![Field::new("Code", FieldType::Text)]);
    for i in 0..n {
        // A scramble of the rows, every value its own.
        ds.push(None, vec![V::Text(format!("k{:07}", n - 1 - (i * 7919) % n))]);
    }
    let id = app.session.map_mut().add_dataset(ds);
    app.session.table_layer = Some(id);
    let mut h = Harness::builder().with_size(vec2(1400.0, 1000.0)).with_step_dt(1.0 / 60.0).build_ui_state(
        |ui, app: &mut RustGisApp| {
            app.logic(&ui.ctx().clone());
            super::show(app, ui);
        },
        app,
    );
    h.run_steps(3);
    (h, id)
}

/// Clicks the header to sort, the job held unfinished, then waits out the click's double-click
/// window. Gives back the rows sorted, to finish the job with.
#[cfg(not(target_arch = "wasm32"))]
fn sort_held(h: &mut Table, id: u32) -> Vec<usize> {
    h.get_by_label("Code").click();
    h.step();
    h.step();
    let order = h.state_mut().table.row_order.as_mut().expect("the rows are sorted");
    let job = order.pending.as_mut().expect("the sort runs off the frame");
    job.slot = crate::Slot::default();
    h.run_steps(30);
    let ds = h.state().session.map().layer(id).map(|l| l.dataset.clone()).expect("the layer");
    let mut rows: Vec<usize> = (0..ds.features.len()).collect();
    super::sort_on_frame(&ds, &mut rows, &[(0, true)]).unwrap();
    rows
}

/// Finishes the held sort with `rows`, without a frame.
#[cfg(not(target_arch = "wasm32"))]
fn finish(h: &mut Table, rows: Vec<usize>) {
    let order = h.state_mut().table.row_order.as_mut().expect("the rows are sorted");
    let job = order.pending.as_ref().expect("still held");
    *job.slot.lock().unwrap() = Some(Ok(rows));
}

/// Presses and releases the primary button at `at`, where the pointer is, a frame each.
#[cfg(not(target_arch = "wasm32"))]
fn click_at(h: &mut Table, at: egui::Pos2) {
    for pressed in [true, false] {
        h.event(egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE });
        h.step();
    }
}

/// The features selected in layer `id`.
#[cfg(not(target_arch = "wasm32"))]
fn selected(h: &Table, id: u32) -> Vec<usize> {
    h.state().session.map().layer(id).map(|l| l.selection.clone()).unwrap_or_default()
}

/// A sort that finishes just before a press, or between the two clicks of a double-click, doesn't
/// land under it: the feature clicked on the rows shown is the one selected, and the sort lands
/// after.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_sort_landing_doesnt_move_the_row_under_a_click() {
    for double in [false, true] {
        let (mut h, id) = long_table();
        // Row 0 shows first until the sort lands, which puts another row there.
        let at = h.get_by_label(&format!("k{:07}", super::SORT_ON_FRAME)).rect().center();
        let rows = sort_held(&mut h, id);
        assert_ne!(rows.first(), Some(&0));
        h.hover_at(at);
        h.step();
        if double {
            click_at(&mut h, at);
            finish(&mut h, rows.clone());
            click_at(&mut h, at);
        } else {
            finish(&mut h, rows.clone());
            click_at(&mut h, at);
        }
        assert_eq!(selected(&h, id), [0], "double-click {double}: the row under the click");
        h.state_mut().table.editing = None;
        h.run_steps(40);
        let first = h.state().table.row_order.as_ref().and_then(|order| order.indices.first().copied());
        assert_eq!(first, rows.first().copied(), "double-click {double}: the sort landed after");
    }
}

/// A sort whose thread can't start is said without another input: the frame that started it,
/// and each after it until it is said, wakes the window to look again (#5758).
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_sort_whose_thread_is_refused_is_said_without_another_input() {
    let (mut h, _) = long_table();
    let mark = h.state().session.notice_mark();
    h.get_by_label("Code").click();
    for _ in 0..4 {
        h.step();
        if h.state().table.row_order.as_ref().is_some_and(|order| order.pending.is_some()) {
            break;
        }
    }
    // What a refused thread leaves (`work_off_frame` fills the job's slot before the frame ends).
    let order = h.state_mut().table.row_order.as_mut().expect("the rows are sorted");
    let job = order.pending.as_mut().expect("the sort runs off the frame");
    job.slot = crate::Slot::default();
    *job.slot.lock().unwrap() = Some(Err(super::SortStopped::Failed("worker start refused for test".into())));
    let said = |h: &Table| h.state().session.notices_since(mark).iter().any(|n| n.text.contains("refused for test"));
    for frame in 0..60 {
        h.step();
        // The causes of the frame before this one, which woke it.
        let woken = h.ctx.repaint_causes().iter().any(|cause| cause.file.ends_with("table.rs"));
        assert!(woken, "frame {frame}: the table woke the window");
        if said(&h) {
            break;
        }
    }
    assert!(said(&h), "the refusal is said");
    assert!(h.state().table.sort.is_empty(), "the headers show no sort");
}
