use crate::common::is_warning;
use crate::common::{new_session, world};
use crate::range_server_fixture::serve_files;
use rustgis_engine::Project;
use serde_json::json;

/// The `x` and `y` given to `layer.addUrl` reach the tables of a zip it answers with (#3062).
#[test]
fn add_url_of_a_zip_gives_its_tables_the_columns_given() {
    let book = rustgis_data::sheets::xlsx(&[("ALL", &[&["id", "LongitudeOR", "LatitudeOR"], &["4", "13", "23"]])]);
    let zip = rustgis_data::zip::write(&[
        ("a.csv".into(), b"id,LongitudeOR,LatitudeOR\n1,10,20\n2,11,21\n".to_vec()),
        ("book.xlsx".into(), book),
        ("notes.csv".into(), b"id,name\n5,x\n".to_vec()),
    ])
    .unwrap();
    let (base, _) = serve_files(vec![("/d/x.zip".into(), zip)]);
    let mut s = new_session(Project::default());
    let mark = s.notice_mark();
    s.run("layer.addUrl", &json!({"url": format!("{base}/d/x.zip"), "x": "LongitudeOR", "y": "LatitudeOR"})).unwrap();
    let mut layers: Vec<(String, usize)> = s.map().layers.iter().map(|l| (l.dataset.name.clone(), l.dataset.features.len())).collect();
    layers.sort();
    assert_eq!(layers.iter().map(|(_, n)| *n).collect::<Vec<_>>(), [2, 1], "{layers:?}");
    assert!(s.project.tables.iter().any(|t| t.dataset.name == "notes"));
    let said = s.notices_since(mark);
    assert!(
        said.iter().any(|n| n.text.contains(
            "used by 2 of 3 tables; the rest were read without them, lacking a column named: notes.csv (no x column 'LongitudeOR')"
        )),
        "{said:?}"
    );
}

/// Opening a project from text with no folder and more than `MAX_TILE_LAYERS` (32) unbound
/// relative tile links counts only the retained 32 layers in the `dropped.unreadable-layer`
/// notice, while the excess layers are removed and reported by the tile-cap notice; clean web tile
/// links past the cap emit no unreadable notice (#4792).
#[test]
fn unbound_relative_tile_links_past_limit_count_only_kept_tiles() {
    use rustgis_data::loss::LossCode::DroppedUnreadableLayer;
    use rustgis_map::tiles::{MAX_TILE_LAYERS, TileKind, TileLayer};

    let count = MAX_TILE_LAYERS + 3;
    let mut lossy = Project::default();
    lossy.maps[0].tiles =
        (0..count).map(|i| TileLayer::new(format!("Tiles {i}"), TileKind::PmTiles, format!("tiles/layer-{i}.pmtiles"))).collect();
    let text = serde_json::to_string(&lossy).unwrap();
    let mut s = new_session(Project::default());
    s.run("project.openText", &json!({"text": text})).unwrap();

    assert_eq!(s.map().tiles.len(), MAX_TILE_LAYERS);
    let coded: Vec<_> = s.notices.iter().filter(|n| n.loss() == Some(DroppedUnreadableLayer)).collect();
    assert_eq!(coded.len(), 1, "{:?}", s.notices);
    assert!(is_warning(&s, coded[0]), "{coded:?}");
    assert!(!coded[0].error, "{coded:?}");
    assert!(
        coded[0].text.contains(&format!("{MAX_TILE_LAYERS} tile layers' files could not be opened")),
        "expected only the {MAX_TILE_LAYERS} retained unbound tile layers counted: {}",
        coded[0].text
    );
    assert!(s.notices.iter().any(|n| n.text.contains("3 tile layer(s) beyond")), "existing tile cap handling must stay: {:?}", s.notices);

    // Clean input: web tiles past the cap emit no unreadable-layer notice.
    let mut clean = Project::default();
    clean.maps[0].tiles = (0..count)
        .map(|i| TileLayer::new(format!("Web {i}"), TileKind::Raster, format!("https://example.com/{i}/{{z}}/{{x}}/{{y}}.png")))
        .collect();
    let clean_text = serde_json::to_string(&clean).unwrap();
    let mut clean_s = new_session(Project::default());
    clean_s.run("project.openText", &json!({"text": clean_text})).unwrap();
    assert!(!clean_s.notices.iter().any(|n| n.loss() == Some(DroppedUnreadableLayer)), "{:?}", clean_s.notices);
}

/// Data added by address while a drawing's map is in view goes on a map of its own, as data
/// from a file does, rather than being refused as another map's (#5183).
#[test]
fn an_address_added_beside_a_drawing_goes_on_a_map_of_its_own() {
    let mut s = world();
    s.map_mut().projection = rustgis_map::Projection::Engineering;
    s.run("layer.addUrl", &json!({"url": "https://example.invalid/tiles.pmtiles"})).unwrap();
    assert_eq!((s.project.maps.len(), s.map().tiles.first().map(|t| t.kind.code())), (2, Some("pmtiles")));
}
