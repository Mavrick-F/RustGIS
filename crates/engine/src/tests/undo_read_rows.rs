//! Undo and Redo keep the rows a layer read in place has read for the view when they put back a
//! version of it that reads its source as the one they replace does (#4302): a database layer read
//! again for each Undo of a layout change took seconds. Whatever else changed is shown as after
//! the same change made by hand.

use super::*;
use rustgis_data::source::{Batch, FeatureSource, Request, SourceInfo};
use rustgis_data::{Coord, Dataset, Extent, Field, FieldType, Geometry, GeometryType, Value as V};
use rustgis_map::source::SourceLayer;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

/// A source that counts how often it is read.
struct Counted {
    info: SourceInfo,
    ds: Dataset,
    reads: Arc<AtomicUsize>,
}

impl FeatureSource for Counted {
    fn info(&self) -> &SourceInfo {
        &self.info
    }
    fn read(&self, _: &Request) -> rustgis_data::Result<Batch> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        let n = self.ds.features.len() as u64;
        Ok(Batch { features: self.ds.features.to_vec(), matched: n, complete: true, ..Default::default() })
    }
}

/// A layer's source of four points (two of kind "a"), read in place, counting its reads in
/// `reads`.
fn parcels(reads: &Arc<AtomicUsize>) -> SourceLayer {
    let fields = vec![Field::new("kind", FieldType::Text)];
    let mut ds = Dataset::new("parcels", GeometryType::Point, fields.clone());
    for (x, kind) in [(1.0, "a"), (2.0, "b"), (3.0, "a"), (4.0, "b")] {
        ds.push(Some(Geometry::Point(Coord::new(x, 1.0))), vec![V::Text(kind.into())]);
    }
    let info = SourceInfo {
        name: ds.name.clone(),
        format: "test",
        geometry_type: ds.geometry_type,
        fields,
        extent: ds.extent(),
        count: Some(4),
        crs: "EPSG:4326".into(),
        indexed: true,
        notes: Default::default(),
        zm_dropped: false,
    };
    SourceLayer::from_path("parcels.fgb", None, Box::new(Counted { info, ds, reads: reads.clone() }))
}

/// A session with one layer of [`parcels`], drawn once, the source's read counter and the layer's
/// id.
fn session() -> (Session, Arc<AtomicUsize>, u32) {
    let reads = Arc::new(AtomicUsize::new(0));
    let mut s = Session::new(Project::default());
    let id = s.map_mut().add_streamed("Parcels", parcels(&reads));
    draw(&mut s);
    assert_eq!(reads.load(Ordering::SeqCst), 1);
    (s, reads, id)
}

/// Keeps the layers read in place up with a view of them, as drawing the map does.
fn draw(s: &mut Session) {
    s.map_mut().sync_sources(&Extent::new(-10.0, -10.0, 10.0, 10.0), 100_000.0, true);
}

/// The rows of the layer `id` drawn, and the rows it holds.
fn shown(s: &Session, id: u32) -> (usize, usize) {
    let l = s.map().layer(id).unwrap();
    (l.drawn_rows(100_000.0).iter().filter(|d| **d).count(), l.dataset.features.len())
}

fn history(s: &mut Session, command: &str) {
    s.run(command, &json!({})).unwrap();
    draw(s);
}

#[test]
fn undoing_a_layout_change_reads_no_layer_again() {
    let (mut s, reads, id) = session();
    s.run("select.rows", &json!({"layer": id, "rows": [2]})).unwrap();
    s.run("layout.new", &json!({"name": "Page"})).unwrap();
    draw(&mut s);
    history(&mut s, "edit.undo");
    assert_eq!((reads.load(Ordering::SeqCst), shown(&s, id)), (1, (4, 4)));
    assert!(s.project.layouts.is_empty());
    assert_eq!(s.map().layer(id).unwrap().selection, [2]);
    // The Redo step holds the layer as an Undo step does, without the rows read.
    let step = &s.redo.last().unwrap().0;
    assert_eq!(step.maps[0].layer(id).unwrap().dataset.features.len(), 0);
    history(&mut s, "edit.redo");
    assert_eq!((reads.load(Ordering::SeqCst), shown(&s, id)), (1, (4, 4)));
    assert_eq!(s.project.layouts.len(), 1);
    assert_eq!(s.map().layer(id).unwrap().selection, [2]);
}

/// Selecting is an Undo step: the rows kept take the selection of the project put back, by the
/// features' ids.
#[test]
fn undoing_a_selection_on_rows_kept_puts_the_selection_back() {
    let (mut s, reads, id) = session();
    s.run("select.rows", &json!({"layer": id, "rows": [1]})).unwrap();
    s.run("select.byAttributes", &json!({"layer": id, "where": "kind = 'a'"})).unwrap();
    assert_eq!(s.map().layer(id).unwrap().selection, [0, 2]);
    history(&mut s, "edit.undo");
    assert_eq!(s.map().layer(id).unwrap().selection, [1]);
    history(&mut s, "edit.undo");
    assert!(s.map().layer(id).unwrap().selection.is_empty());
    history(&mut s, "edit.redo");
    history(&mut s, "edit.redo");
    assert_eq!(s.map().layer(id).unwrap().selection, [0, 2]);
    assert_eq!((reads.load(Ordering::SeqCst), shown(&s, id)), (1, (4, 4)));
}

#[test]
fn undoing_a_definition_query_shows_the_rows_it_let_through() {
    let (mut s, reads, id) = session();
    s.run("layer.definitionQuery", &json!({"layer": id, "where": "kind = 'a'"})).unwrap();
    draw(&mut s);
    assert_eq!(shown(&s, id), (2, 4));
    history(&mut s, "edit.undo");
    assert_eq!(s.map().layer(id).unwrap().definition_query, None);
    assert_eq!(shown(&s, id), (4, 4));
    history(&mut s, "edit.redo");
    assert_eq!(shown(&s, id), (2, 4));
    // The query is applied to the rows as they are drawn: none needed reading again.
    assert_eq!(reads.load(Ordering::SeqCst), 1);
}

#[test]
fn undoing_a_symbology_change_keeps_the_rows() {
    let (mut s, reads, id) = session();
    s.run("layer.symbology", &json!({"layer": id, "type": "unique", "field": "kind"})).unwrap();
    draw(&mut s);
    assert!(matches!(s.map().layer(id).unwrap().renderer, rustgis_map::Renderer::Unique { .. }));
    history(&mut s, "edit.undo");
    assert!(matches!(s.map().layer(id).unwrap().renderer, rustgis_map::Renderer::Single(_)));
    assert_eq!((reads.load(Ordering::SeqCst), shown(&s, id)), (1, (4, 4)));
}

#[test]
fn undoing_adding_a_layer_keeps_the_rows_and_undoing_a_removal_reads_them() {
    let (mut s, reads, id) = session();
    let point = r#"{"type":"Feature","geometry":{"type":"Point","coordinates":[5,5]},"properties":{}}"#;
    s.run("layer.addDataText", &json!({"fileName": "notes.geojson", "text": point})).unwrap();
    history(&mut s, "edit.undo");
    assert_eq!((reads.load(Ordering::SeqCst), shown(&s, id)), (1, (4, 4)));
    // A layer put back by Undo has no rows of its own to keep: its view is read.
    s.run("layer.remove", &json!({"layer": id})).unwrap();
    draw(&mut s);
    assert!(s.map().layer(id).is_none());
    history(&mut s, "edit.undo");
    assert_eq!((reads.load(Ordering::SeqCst), shown(&s, id)), (2, (4, 4)));
}

/// A script's step opens another project: Undo goes back to the first, whose layers have no rows
/// of the other's to keep.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn undoing_a_new_project_reads_the_layers_put_back() {
    let (mut s, reads, id) = session();
    s.run("script.run", &json!({"script": "project.new {\"name\":\"Other\"}"})).unwrap();
    draw(&mut s);
    assert!(s.map().layer(id).is_none_or(|l| !l.is_streamed()));
    history(&mut s, "edit.undo");
    assert_eq!((reads.load(Ordering::SeqCst), shown(&s, id)), (2, (4, 4)));
}

#[test]
fn undoing_loading_a_layer_whole_reads_it_in_place_again() {
    let (mut s, reads, id) = session();
    s.run("layer.loadAll", &json!({"layer": id})).unwrap();
    draw(&mut s);
    assert!(!s.map().layer(id).unwrap().is_streamed());
    s.run("edit.setValue", &json!({"layer": id, "row": 0, "field": "kind", "value": "c"})).unwrap();
    history(&mut s, "edit.undo");
    history(&mut s, "edit.undo");
    let l = s.map().layer(id).unwrap();
    assert!(l.is_streamed());
    assert_eq!(l.dataset.features.value(0, 0), &V::Text("a".into()));
    assert_eq!(shown(&s, id), (4, 4));
    assert!(reads.load(Ordering::SeqCst) >= 2);
}

#[test]
fn a_source_opened_again_is_read_again_after_undo() {
    let (mut s, reads, id) = session();
    s.run("select.rows", &json!({"layer": id, "rows": [3]})).unwrap();
    s.run("layout.new", &json!({"name": "Page"})).unwrap();
    // As `layer.reloadData` does: the same file opened again, read by another handle.
    s.map_mut().layer_mut(id).unwrap().source = Some(parcels(&reads));
    draw(&mut s);
    assert_eq!(reads.load(Ordering::SeqCst), 2);
    history(&mut s, "edit.undo");
    assert_eq!((reads.load(Ordering::SeqCst), shown(&s, id)), (3, (4, 4)));
    // The selection of the project put back, found again among the rows read.
    assert_eq!(s.map().layer(id).unwrap().selection, [3]);
}
