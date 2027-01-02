use crate::common::plugin_fixture::plugin;
use crate::common::raster_fixture::grib1_grid_message;
use crate::common::raster_fixture::grib1_message;
use crate::common::temp_dir::temp_path;
use crate::common::{new_session, world};
use crate::process_fixture::isolate_process_test;
use crate::range_server_fixture::{read_request_head, serve_gated, serve_ranges, serve_refusing_first, serve_with_revision};
use rustgis_engine::{Project, Session};
use serde_json::{Value, json};

/// One answer must never combine a cached header/tile with a replaced remote object.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn remote_raster_ranges_check_the_header_version() {
    if isolate_process_test("cog_workflows::remote_raster_ranges_check_the_header_version") {
        return;
    }
    use rustgis_engine::render::rustgis_tiles::cog;
    use std::sync::{Arc, Mutex};
    for validator in ["ETag: \"one\"\r\n", "Last-Modified: Wed, 02 Dec 2026 12:00:00 GMT\r\n", ""] {
        let file = rustgis_data::raster::cog::example(64, 16);
        let revision = Arc::new(Mutex::new((file.clone(), validator.to_string())));
        let (base, _) = serve_with_revision(file, true, None, 0, 0, Some(revision.clone()));
        let url = format!("{base}/scene.tif");
        let info = cog::info_blocking(&url).unwrap();
        let reader = cog::area::Reader::new(info.clone(), url.clone()).unwrap();
        assert_eq!(reader.tile_blocking(0).unwrap().raster.bands[0].data[1], 1.0);
        assert_eq!(reader.tile_blocking(1).unwrap().raster.bands[0].data[1], 17.0, "unchanged object");
        {
            let mut replaced = revision.lock().unwrap();
            for level in &info.layout.levels {
                for (&at, &len) in level.offsets.iter().zip(&level.counts) {
                    replaced.0[at as usize..(at + len) as usize].fill(99);
                }
            }
        }
        // Both the bytes and validator change, with exactly the same layout.
        revision.lock().unwrap().1 = if validator.starts_with("ETag") {
            "ETag: \"two\"\r\n".into()
        } else if validator.is_empty() {
            String::new()
        } else {
            "Last-Modified: Thu, 03 Dec 2026 12:00:00 GMT\r\n".into()
        };
        let answer = reader.tile_blocking(2);
        if validator.is_empty() {
            assert_eq!(answer.unwrap().raster.bands[0].data[1], 99.0, "no validator keeps reading");
        } else {
            assert!(answer.is_err_and(|e| e.contains("changed")), "a replaced object must fail");
            assert!(reader.tile_blocking(0).is_err_and(|e| e.contains("changed")), "old cached tile is retired too");
            let fresh = cog::info_blocking(&url).unwrap();
            let fresh_reader = cog::area::Reader::new(fresh, url.clone()).unwrap();
            assert_eq!(fresh_reader.tile_blocking(0).unwrap().raster.bands[0].data[1], 99.0, "new header cannot reuse old decoded tiles");
            // Every later range still requires the validator, inside the freshness window too.
            revision.lock().unwrap().1.clear();
            assert!(fresh_reader.tile_blocking(1).is_err_and(|e| e.contains("changed")), "a missing validator also fails");
        }
    }
}

/// The fixture server reads a request head that arrives in pieces to its end, so a ranged request
/// is not answered with the whole file because the `Range` header was still on its way.
#[test]
fn fixture_server_reads_a_request_head_that_arrives_in_pieces() {
    use std::io::Write;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let (consumed_tx, consumed_rx) = std::sync::mpsc::channel::<usize>();
    let (head_tx, head_rx) = std::sync::mpsc::channel::<String>();
    std::thread::Builder::new()
        .spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut buf = [0u8; 8192];
            let read = read_request_head(&mut s, &mut buf, |n| {
                let _ = consumed_tx.send(n);
            });
            let _ = head_tx.send(String::from_utf8_lossy(&buf[..read]).into_owned());
        })
        .unwrap();
    let first = b"GET /f HTTP/1.1\r\nHost: x\r\n";
    let mut c = std::net::TcpStream::connect(addr).unwrap();
    c.write_all(first).unwrap();
    c.flush().unwrap();
    // The second fragment goes out only once the server has consumed the whole first one, so the
    // head cannot arrive in a single read.
    let deadline = std::time::Duration::from_secs(10);
    let mut consumed = 0;
    while consumed < first.len() {
        consumed = consumed_rx.recv_timeout(deadline).expect("the server read the first fragment");
    }
    c.write_all(b"Range: bytes=10-19\r\n\r\n").unwrap();
    let head = head_rx.recv_timeout(deadline).expect("the server read the whole request head");
    assert!(head.ends_with("Range: bytes=10-19\r\n\r\n"), "{head}");
}

/// A view of a GeoTIFF read in place zoomed in past its overview shows the level zoomed from while
/// its own tiles are on their way: no holes, no blocks of the overview, then its own pixels.
#[test]
fn cog_windows_stand_in_the_level_kept_until_their_tiles_arrive() {
    // Tests that clear the process-wide tile cache could remove the fallback overview between
    // adding the layer and checking its window.
    #[cfg(not(target_arch = "wasm32"))]
    if isolate_process_test("cog_workflows::cog_windows_stand_in_the_level_kept_until_their_tiles_arrive") {
        return;
    }
    use rustgis_engine::render::rustgis_tiles::cog::raster::window;
    use std::sync::atomic::{AtomicBool, Ordering};
    let gate = std::sync::Arc::new(AtomicBool::new(true));
    let (base, _) = serve_gated(rustgis_data::raster::cog::example(2048, 256), true, Some(gate.clone()));
    let url = format!("{base}/scene.tif");
    let mut s = new_session(Project::default());
    // Its overview: level 1 (1024 pixels a side), whose tiles are kept.
    s.run("layer.addUrl", &json!({"url": url})).unwrap();
    // Level 0's tiles held back: a window of it is whole, from level 1, and still to come.
    gate.store(false, Ordering::Relaxed);
    let (cols, rows) = ((1000, 1100), (900, 960));
    let gray = rustgis_data::raster::ColorHint::Gray;
    let w = window(&url, 0, cols, rows, &[0], gray.clone()).unwrap();
    let part = w.raster.unwrap();
    assert!(w.pending);
    let v = |r: &rustgis_data::raster::Raster, x: u32, y: u32| r.bands[0].data[((y - rows.0) * (cols.1 - cols.0) + (x - cols.0)) as usize];
    assert!(part.bands[0].data.iter().all(|v| v.is_finite()), "no holes");
    // Level 1's pixel under (1001, 901) is (500, 450): full pixel (1000, 900), (1000 + 900) % 256.
    assert_eq!(v(&part, 1001, 901), ((1000 + 900) % 256) as f32);
    // Its own tiles arrive: its own pixels, (x + y) % 256.
    gate.store(true, Ordering::Relaxed);
    let mut done = None;
    for _ in 0..200 {
        let w = window(&url, 0, cols, rows, &[0], gray.clone()).unwrap();
        if !w.pending {
            done = w.raster;
            break;
        }
        rustgis_engine::render::rustgis_tiles::cache::wait(std::time::Duration::from_millis(50));
    }
    let part = done.expect("its tiles never came");
    assert_eq!(v(&part, 1001, 901), ((1001 + 901) % 256) as f32);
}

/// A Shaded Relief's detail on flat ground (#3143) drawn from a GeoTIFF read in place, zoomed in
/// past its overview, is the same at the view's edges as further in: the part in view is read
/// with the neighbourhood around it, so a small view is the middle of a larger one.
#[test]
fn flat_ground_detail_read_in_place_has_no_step_at_the_views_edges() {
    let (base, _) = serve_ranges(rustgis_data::raster::cog::example(2048, 256));
    let mut s = new_session(Project::default());
    s.run("layer.addUrl", &json!({"url": format!("{base}/scene.tif")})).unwrap();
    s.map_mut().camera.center = rustgis_geom::lonlat_to_merc(rustgis_geom::Coord::new(10.5, 45.5));
    s.map_mut().camera.res = 25.0;
    // A GeoTIFF of the view: its layers alone, without the scale bar and credits.
    let tif = std::env::temp_dir().join(format!("rustgis-flats-in-place-{}.tif", std::process::id()));
    let drawn = |s: &mut Session, side: u32| {
        s.view_size = (f64::from(side), f64::from(side));
        s.run("share.exportMap", &json!({"path": tif.to_string_lossy(), "width": side, "height": side})).unwrap();
        rustgis_data::raster::geotiff::read(std::io::Cursor::new(std::fs::read(&tif).unwrap()), "view").unwrap()
    };
    for flats in [json!(false), json!({"amount": 1, "size": 6})] {
        s.run("raster.symbology", &json!({"type": "shadedRelief", "flats": flats})).unwrap();
        let (small, large) = (drawn(&mut s, 64), drawn(&mut s, 128));
        let at = |b: usize, x: usize, y: usize, r: &rustgis_data::raster::Raster| r.bands[b].data[y * r.width as usize + x];
        let differ =
            (0..3 * 64 * 64).filter(|i| at(i / 4096, i % 64, i / 64 % 64, &small) != at(i / 4096, i % 64 + 32, i / 64 % 64 + 32, &large));
        assert_eq!(differ.count(), 0, "{flats}: pixels of the small view drawn otherwise");
    }
    let _ = std::fs::remove_file(&tif);
}

/// A whole-turn GeoTIFF stored from 0 to 360°, read in place and seen across its seam zoomed in
/// past its overview (#3345), is drawn as the same places stored from −180°, whose middle the view
/// is: the strip each side of the seam sees the other, so its light, bilinear sampling, flat
/// ground's detail and generalisation draw no line along it, and the generalised relief isn't flat.
#[test]
fn a_whole_turn_read_in_place_draws_no_line_along_its_seam() {
    use rustgis_data::raster::cog::{Example, example_with};
    let tif = std::env::temp_dir().join(format!("rustgis-seam-in-place-{}.tif", std::process::id()));
    let drawn = |west: f64, size: u32, relief: &Value| {
        let (base, _) = serve_ranges(example_with(&Example { size, tile: 256, global: Some(west), ..Example::default() }));
        let mut s = new_session(Project::default());
        s.run("layer.addUrl", &json!({"url": format!("{base}/world.tif")})).unwrap();
        let mut p = json!({"type": "shadedRelief"});
        p.as_object_mut().unwrap().extend(relief.as_object().unwrap().clone());
        s.run("raster.symbology", &p).unwrap();
        // About 9° across 0° longitude, at 8 km a pixel: finer than the file's cells (0.18°, about
        // 20 km, at 2048 columns; 10 km at 4096).
        s.map_mut().camera.center = rustgis_geom::lonlat_to_merc(rustgis_geom::Coord::new(0.0, 10.0));
        s.map_mut().camera.res = 8000.0;
        s.view_size = (128.0, 128.0);
        s.run("share.exportMap", &json!({"path": tif.to_string_lossy(), "width": 128, "height": 128})).unwrap();
        rustgis_data::raster::geotiff::read(std::io::Cursor::new(std::fs::read(&tif).unwrap()), "view").unwrap()
    };
    // The light alone, flat ground's detail (#3143), and a generalisation of about a cell (#3145),
    // whose blocks are then single cells, laid out alike in both windows.
    for (size, relief) in [(2048, json!({})), (2048, json!({"flats": {"amount": 1, "size": 6}})), (4096, json!({"generalize": 10000}))] {
        let flats = &relief;
        let (across, whole) = (drawn(0.0, size, &relief), drawn(-180.0, size, &relief));
        assert_eq!((across.width, across.height), (whole.width, whole.height));
        let n = (across.width * across.height) as usize;
        // Drawn otherwise, by column.
        let mut columns = std::collections::BTreeSet::new();
        for b in 0..3 {
            for i in 0..n {
                if across.bands[b].data[i] != whole.bands[b].data[i] {
                    columns.insert(i % across.width as usize);
                }
            }
        }
        assert!(columns.is_empty(), "{flats}: columns drawn otherwise across the seam: {columns:?}");
        // A relief was drawn: not one colour.
        assert!(whole.bands[0].data.iter().any(|v| *v != whole.bands[0].data[0]), "{flats}: a flat picture");
    }
    let _ = std::fs::remove_file(&tif);
}

/// A generalised relief (#3145) whose reach past the view is more than the tiles kept can read at
/// the level the view needs is read there with as much of its reach as fits, rather than from a
/// coarser level, and says so by its generalisation, not as a view too large (#3434 review). One
/// whose reach fits draws as before.
#[test]
fn a_generalisation_reaching_past_what_fits_is_cut_at_the_level_needed_and_said() {
    use rustgis_data::raster::cog::{Example, example_with};
    let (base, _) = serve_ranges(example_with(&Example { size: 4096, tile: 256, bands: 3, ..Example::default() }));
    let mut s = new_session(Project::default());
    s.run("layer.addUrl", &json!({"url": format!("{base}/scene.tif")})).unwrap();
    s.map_mut().camera.center = rustgis_geom::lonlat_to_merc(rustgis_geom::Coord::new(10.5, 45.5));
    s.map_mut().camera.res = 25.0;
    s.view_size = (768.0, 768.0);
    let png = std::env::temp_dir().join(format!("rustgis-generalize-cut-{}.png", std::process::id()));
    let export = |s: &mut Session, metres: f64| {
        s.run("raster.symbology", &json!({"type": "shadedRelief", "generalize": metres})).unwrap();
        s.run("share.exportMap", &json!({"path": png.to_string_lossy(), "width": 768, "height": 768}))
    };
    assert!(export(&mut s, 1000.0).is_ok());
    let e = export(&mut s, 10_000.0).unwrap_err().to_string();
    assert!(e.contains("generalisation") && !e.contains("too large a part"), "{e}");
    let _ = std::fs::remove_file(&png);
}

/// A tile a sparse file leaves out (GDAL's: no bytes) is empty, not waited for: a window over it
/// is whole at once and asks for nothing more, and an export of the view over it is written rather
/// than refused after waiting for the tile.
#[test]
fn a_tile_a_sparse_file_leaves_out_is_0_and_not_waited_for() {
    use rustgis_data::raster::cog::{Example, example_with};
    use rustgis_engine::render::rustgis_tiles::cog::raster::window;
    use std::sync::atomic::Ordering;
    let (base, sent) = serve_ranges(example_with(&Example { size: 2048, tile: 256, sparse: true, ..Example::default() }));
    let url = format!("{base}/scene.tif");
    let mut s = new_session(Project::default());
    // Its overview is level 1 (1024 pixels a side); level 0's first tile has no bytes.
    let r = s.run("layer.addUrl", &json!({"url": url.clone(), "name": "Scene"})).unwrap();
    assert_eq!(r["width"], 1024, "{r}");
    // Nothing is assumed of it: it is what GDAL reads (#2761).
    assert!(!s.notices_since(0).iter().any(|n| n.text.contains("tiles or strips")), "{:?}", s.notices_since(0));
    let before = sent.load(Ordering::Relaxed);
    let gray = rustgis_data::raster::ColorHint::Gray;
    for _ in 0..2 {
        let w = window(&url, 0, (0, 64), (0, 64), &[0], gray.clone()).unwrap();
        assert!(!w.pending, "an empty tile isn't waited for");
        assert!(w.raster.unwrap().bands[0].data.iter().all(|v| *v == 0.0), "0, as the file gives no no-data value");
    }
    assert_eq!(sent.load(Ordering::Relaxed), before, "nothing is fetched for it");
    // The view over it (the image's north-west corner), zoomed in past the overview: written.
    s.view_size = (64.0, 64.0);
    s.zoom_to(&rustgis_geom::Extent::new(10.02, 45.92, 10.08, 45.98));
    s.map_mut().camera.res = 12.0;
    let png = std::env::temp_dir().join(format!("rustgis-sparse-{}.png", std::process::id()));
    s.run("share.exportMap", &json!({"path": png.to_string_lossy(), "width": 64, "height": 64})).unwrap();
    assert!(png.exists());
    let _ = std::fs::remove_file(png);
}

/// A GeoTIFF whose server refuses its header with a 429 or 503 and a `Retry-After` fails to be
/// added, saying when to ask again, and is read again on a draw once the wait is over. (That it
/// isn't asked for before then, and that the map is asked to draw again by then, so the layer
/// doesn't stay failed until something else draws it: `rustgis_tiles::cog`'s
/// `a_header_refused_with_retry_after_has_the_map_drawn_again_then`, where the gate's state and
/// the alarm can be read; here another test may empty the cache meanwhile.)
#[test]
fn a_header_refused_with_retry_after_is_read_again_when_it_says() {
    use rustgis_engine::render::rustgis_tiles::{cache, cog};
    use std::sync::atomic::Ordering;
    use std::time::Duration;
    // Refused once (busy: ask again in a second), answered after.
    let (base, sent) = serve_refusing_first(rustgis_data::raster::cog::example(512, 256), 1);
    let url = format!("{base}/scene.tif");
    let mut s = new_session(Project::default());
    let e = s.run("layer.addUrl", &json!({"url": url.clone(), "name": "Scene"})).unwrap_err();
    assert!(e.contains("retry after 1 s"), "{e}");
    assert_eq!(sent.load(Ordering::Relaxed), 0, "refused: nothing sent");
    // Its wait over, it is read again on a draw, and answered.
    let start = std::time::Instant::now();
    let mut read = None;
    while read.is_none() && start.elapsed() < Duration::from_secs(10) {
        let _ = cache::generation();
        if let Ok(Some(info)) = cog::info(&url) {
            read = Some(info);
        }
        cache::wait(Duration::from_millis(50));
    }
    let width = read.as_ref().and_then(|i| i.layout.levels.first()).map(|l| l.width);
    assert_eq!(width, Some(512), "not read again once its wait was over");
    assert!(sent.load(Ordering::Relaxed) > 0);
}

/// A turned layer read in place is drawn from its overview: zoomed in past it, an export is
/// refused rather than written from the overview; zoomed out, it is written.
#[test]
fn a_turned_in_place_layer_is_not_exported_past_its_overview() {
    let (base, _) = serve_ranges(rustgis_data::raster::cog::example(2048, 256));
    let mut s = new_session(Project::default());
    let r = s.run("layer.addUrl", &json!({"url": format!("{base}/scene.tif"), "name": "Scene"})).unwrap();
    assert_eq!(r["width"], 1024, "{r}");
    let id = s.map().layer_by_name("Scene").unwrap().id;
    s.map_mut().layer_mut(id).and_then(|l| l.raster.as_mut()).unwrap().style.rotation = 15.0;
    let png = std::env::temp_dir().join(format!("rustgis-turned-{}.png", std::process::id()));
    // Zoomed in past the overview (its pixels are about 50 m): refused.
    s.map_mut().camera.res = 12.0;
    s.view_size = (64.0, 64.0);
    let e = s.run("share.exportMap", &json!({"path": png.to_string_lossy(), "width": 64, "height": 64})).unwrap_err();
    assert!(e.contains("turned") && e.contains("isn't written"), "{e}");
    // Zoomed out to the overview's resolution and beyond: written.
    s.map_mut().camera.res = 200.0;
    s.run("share.exportMap", &json!({"path": png.to_string_lossy(), "width": 64, "height": 64})).unwrap();
    assert!(png.exists());
}

/// An address look naming bands the file hasn't (`#bands=9,8,7` on a 3-band file), or two bands
/// (`#bands=1,2`, which no raster look draws), is said, and the layer draws in its own look; its
/// range is kept.
#[test]
fn a_look_naming_bands_the_file_hasnt_is_said() {
    use rustgis_data::raster::cog::{Example, example_with};
    use rustgis_map::raster::{RasterRenderer, Stretch};
    let (base, _) = serve_ranges(example_with(&Example { size: 512, tile: 256, bands: 3, ..Example::default() }));
    let mut s = new_session(Project::default());
    s.run("layer.addUrl", &json!({"url": format!("{base}/scene.tif#bands=9,8,7&range=10,200"), "name": "Scene"})).unwrap();
    let said = |s: &Session| s.notices.iter().filter(|n| n.text.contains("asks for band(s) 9, 8, 7")).count();
    assert_eq!(said(&s), 1, "{:?}", s.notices);
    let rl = s.map().layer_by_name("Scene").and_then(|l| l.raster.as_ref()).unwrap();
    assert_eq!(rl.style.renderer, RasterRenderer::Rgb { red: 0, green: 1, blue: 2 }, "the file's own look: three grey bands as RGB");
    assert_eq!(rl.style.stretch, Stretch::custom(10.0, 200.0));
    s.run("map.zoomIn", &Value::Null).unwrap();
    assert_eq!(said(&s), 1);
    // Two bands: neither grey nor RGB, said as such.
    s.run("layer.addUrl", &json!({"url": format!("{base}/scene.tif#bands=1,2&range=10,200"), "name": "Pair"})).unwrap();
    assert_eq!(s.notices.iter().filter(|n| n.text.contains("Pair") && n.text.contains("asks for 2 bands")).count(), 1, "{:?}", s.notices);
    let rl = s.map().layer_by_name("Pair").and_then(|l| l.raster.as_ref()).unwrap();
    assert_eq!(rl.style.renderer, RasterRenderer::Rgb { red: 0, green: 1, blue: 2 });
    assert_eq!(rl.style.stretch, Stretch::custom(10.0, 200.0));
    // A palette image: in grey with the range, as its tile layer draws one whose address names
    // bands (its colours are of one band alone), not in its colours without the range.
    let (classes, _) = serve_ranges(example_with(&Example { size: 512, tile: 256, classes: true, ..Example::default() }));
    s.run("layer.addUrl", &json!({"url": format!("{classes}/classes.tif#bands=9,8,7&range=10,200"), "name": "Classes"})).unwrap();
    let said = s
        .notices
        .iter()
        .filter(|n| n.text.contains("Classes") && n.text.contains("asks for band(s) 9, 8, 7") && n.text.contains("drawn in grey"));
    assert_eq!(said.count(), 1, "{:?}", s.notices);
    let rl = s.map().layer_by_name("Classes").and_then(|l| l.raster.as_ref()).unwrap();
    assert!(matches!(rl.style.renderer, RasterRenderer::Stretch { band: 0, .. }), "{:?}", rl.style.renderer);
    assert_eq!(rl.style.stretch, Stretch::custom(10.0, 200.0));
}

/// A file without overviews whose only image has more tiles than the fetch queue holds (small
/// tiles) is read in place all the same: its overview is asked for a batch at a time, and a tile
/// the queue dropped is asked for again, so the layer lands rather than failing with "dropped".
#[test]
fn an_overview_of_more_tiles_than_the_fetch_queue_holds_lands() {
    // This fixture fills the shared native queue; other tests must keep their own requests.
    #[cfg(not(target_arch = "wasm32"))]
    if isolate_process_test("cog_workflows::an_overview_of_more_tiles_than_the_fetch_queue_holds_lands") {
        return;
    }
    use rustgis_data::raster::cog::{Example, example_with};
    let (base, _) = serve_ranges(example_with(&Example { size: 1024, tile: 32, no_overviews: true, ..Example::default() }));
    let mut s = new_session(Project::default());
    s.run("layer.addUrl", &json!({"url": format!("{base}/flat.tif"), "name": "Flat"})).unwrap();
    let rl = s.map().layer_by_name("Flat").and_then(|l| l.raster.as_ref()).unwrap();
    assert!(rl.in_place);
    let d = rl.preview_ok("test fixture").unwrap();
    assert_eq!((d.width, d.height), (1024, 1024));
    // Every tile, not a stand-in: pixel (x, y) of band 0 is (x + y) % 256.
    let at = |x: u32, y: u32| d.bands[0].data[(y * d.width + x) as usize];
    assert_eq!((at(0, 1), at(1023, 1023), at(500, 700)), (1.0, 254.0, 176.0));
}

/// A palette image's overview without a colour table under a grey full image is read as the full
/// image is, in grey, and nothing is said: a file is what its full image says (as `main` reads a
/// grey full image with a stray colour table as grey), a window over it is read the same way, and
/// the overview's own say is the one thing the reader doesn't take over the full image's.
#[test]
fn a_palette_overview_under_a_grey_full_image_is_read_grey_as_the_full_image_is() {
    use rustgis_data::raster::cog::{Example, example_with};
    use rustgis_map::raster::RasterRenderer;
    // 4096 × 4096 in 256 px tiles: the overview held is the 1024 × 1024 one (a palette image
    // without a table), not the full image (grey, 16 M samples).
    let file = example_with(&Example { size: 4096, tile: 256, classes: true, stray: true, no_table: true, ..Example::default() });
    let (base, _) = serve_ranges(file);
    let mut s = new_session(Project::default());
    s.run("layer.addUrl", &json!({"url": format!("{base}/stray.tif"), "name": "Stray"})).unwrap();
    let rl = s.map().layer_by_name("Stray").and_then(|l| l.raster.as_ref()).unwrap();
    let d = rl.preview_ok("test fixture").unwrap();
    assert_eq!((d.width, d.overview), (1024, Some((4096, 4096))), "the overview held");
    assert!(matches!(rl.style.renderer, RasterRenderer::Stretch { band: 0, .. }), "{:?}", rl.style.renderer);
    assert!(!s.notices.iter().any(|n| n.text.contains("colour table")), "{:?}", s.notices);
}

/// Where the session waits for reads in place (the command line, Python), a failed overview is
/// read again by the next command run once its wait is over, and waited for: a long-lived session
/// that doesn't draw has nothing else to ask again.
#[test]
fn a_waiting_sessions_next_command_reads_a_failed_overview_again() {
    use std::sync::atomic::Ordering;
    use std::time::Duration;
    let (base, sent) = serve_refusing_first(rustgis_data::raster::cog::example(512, 256), 1);
    let mut s = new_session(Project::default());
    s.map_mut().add_raster("Scene".to_string(), rustgis_map::raster::RasterLayer::unread_in_place(format!("{base}/scene.tif")));
    let text = serde_json::to_string(&s.project).unwrap();
    let mut s = new_session(Project::default());
    s.run("project.openText", &json!({"text": text})).unwrap();
    let layer = |s: &Session| s.map().layer_by_name("Scene").and_then(|l| l.raster.clone()).unwrap();
    assert_eq!(layer(&s).read_failure().map(|(_, _, failures)| failures), Some(1), "{:?}", layer(&s).error);
    let said = |s: &Session| {
        s.notices
            .iter()
            .filter(|n| {
                n.loss() == Some(rustgis_data::loss::LossCode::DroppedUnreadableLayer)
                    && !n.error
                    && n.text.contains("Scene: couldn't be read in place")
            })
            .count()
    };
    assert_eq!(said(&s), 1, "{:?}", s.notices);
    // A command run before its wait is over doesn't read it.
    s.run("info.project", &json!({})).unwrap();
    assert!(layer(&s).data.is_none() && layer(&s).read_failure().is_some());
    assert_eq!(sent.load(Ordering::Relaxed), 0, "read again before its wait was over");
    // One run after does, waiting for it: the layer holds its overview as the command answers.
    std::thread::sleep(Duration::from_millis(1100)); // test-wait: cross the failed-overview retry backoff
    s.run("info.project", &json!({})).unwrap();
    let rl = layer(&s);
    assert!(rl.data.is_some(), "{:?}", rl.error);
    assert!(rl.error.is_none() && rl.read_failure().is_none());
    assert!(sent.load(Ordering::Relaxed) > 0);
    assert_eq!(said(&s), 1, "{:?}", s.notices);
}

/// A tile layer's file whose header gives only its bands' wavelengths says they aren't drawn
/// with it, as it says of band and class names.
#[test]
fn a_tile_layer_says_its_wavelengths_need_a_window() {
    use rustgis_data::raster::cog::{Example, example_with};
    let file = example_with(&Example { size: 512, bands: 3, wavelengths: true, ..Example::default() });
    let (base, _) = serve_ranges(file);
    let mut s = new_session(Project::default());
    let mark = s.notice_mark();
    s.run("layer.addUrl", &json!({"url": format!("{base}/cube-2020.tif"), "cube": true})).unwrap();
    let tail = "drawn in place without its band names, class names, wavelengths or RGB interpretations: a window (\"bbox\") reads them";
    let said = |s: &Session| s.notices_since(mark).iter().filter(|n| n.text.ends_with(tail)).count();
    assert_eq!(said(&s), 1, "{:?}", s.notices_since(mark));
    // Said as it was added, so not again as the map draws.
    s.notice_landed_rasters();
    s.notice_landed_rasters();
    assert_eq!(said(&s), 1, "{:?}", s.notices_since(mark));
}

/// A layer read in place says its statistics and tools read an overview: once when added, once
/// when a project with it opens (its pixels landing then), and not again for the same pixels.
#[test]
fn in_place_layers_say_their_overview_once() {
    let (base, _) = serve_ranges(rustgis_data::raster::cog::example(2048, 256));
    let said = |s: &Session| s.notices.iter().filter(|n| n.text.contains("raster tools read a 1024 × 1024 overview")).count();
    let mut s = new_session(Project::default());
    let r = s.run("layer.addUrl", &json!({"url": format!("{base}/scene.tif")})).unwrap();
    // The result names the full size, as a file opened from an overview's does.
    assert_eq!((r["width"].clone(), r["overviewOf"].clone()), (json!(1024), json!([2048, 2048])), "{r}");
    s.run("map.zoomIn", &Value::Null).unwrap();
    assert_eq!(said(&s), 1, "{:?}", s.notices.last());
    let text = serde_json::to_string(&s.project).unwrap();
    let mut s = new_session(Project::default());
    s.run("project.openText", &json!({"text": text})).unwrap();
    s.notice_landed_rasters();
    assert_eq!(said(&s), 1, "{:?}", s.notices.last());
}

#[test]
fn opening_or_importing_says_once_which_cogs_ignore_tms() {
    let (base, _) = serve_ranges(rustgis_data::raster::cog::example(512, 256));
    let text = include_str!("../../../../schema/fixtures/tile_cog_tms.rgis").replace("https://rows.example", &base);
    let map = serde_json::from_str::<Value>(&text).unwrap()["maps"][0].to_string();
    let path = temp_path(&format!("rustgis-cog-tms-{}.rgis", std::process::id()));
    std::fs::write(&path, &text).unwrap();
    let mut reports = Vec::new();
    for (cmd, args) in
        [("project.open", json!({"path": path})), ("map.import", json!({"text": text})), ("map.import", json!({"text": map}))]
    {
        let mut s = new_session(Project::default());
        let mark = s.notice_mark();
        s.run(cmd, &args).unwrap();
        let m = s.project.maps.iter().find(|m| m.name == "Scenes").unwrap();
        for name in ["Scene", "Clean"] {
            assert!(m.layer_by_name(name).unwrap().raster.is_some());
        }
        assert!(m.tiles.iter().any(|t| t.name == "Series" && t.tms));
        let mut said = Vec::new();
        for n in s.notices_since(mark).iter().filter(|n| n.text.contains("ignored tms")) {
            assert!(!n.error && n.loss().is_none(), "{n:?}");
            said.push(n.text.clone());
        }
        said.sort();
        reports.push(said);
    }
    std::fs::remove_file(path).unwrap();
    let expected =
        ["Scene", "Series"].map(|name| format!("'{name}': ignored tms because this layer does not use a tile address template."));
    assert_eq!(reports, vec![expected; 3]);
}

/// A server answering every request with `body`, logging each as `HEAD`, `GET` or `GET <range>`.
/// Its HEAD answers carry `announce` as `X-TIFF-Header-Length`, `kind` as `Content-Type` and,
/// with `ranges`, `Accept-Ranges: bytes`.
fn serve_logged(
    body: Vec<u8>,
    announce: Option<&'static str>,
    kind: Option<&'static str>,
    ranges: bool,
) -> (String, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let kept = log.clone();
    std::thread::Builder::new()
        .spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut s) = stream else { continue };
                let mut buf = [0u8; 4096];
                let read = s.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..read]).to_ascii_lowercase();
                let mut headers = String::new();
                if let Some(k) = kind {
                    headers.push_str(&format!("Content-Type: {k}\r\n"));
                }
                if req.starts_with("head ") {
                    kept.lock().unwrap().push("HEAD".to_string());
                    if let Some(n) = announce {
                        headers.push_str(&format!("X-TIFF-Header-Length: {n}\r\n"));
                    }
                    if ranges {
                        headers.push_str("Accept-Ranges: bytes\r\n");
                    }
                    let _ = write!(s, "HTTP/1.1 200 OK\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                    continue;
                }
                let range = req.lines().find_map(|l| l.strip_prefix("range: bytes=")).map(|r| r.trim().to_string());
                kept.lock().unwrap().push(range.as_ref().map_or("GET".to_string(), |r| format!("GET {r}")));
                let bounds = range.as_deref().and_then(|r| {
                    let (a, b) = r.split_once('-')?;
                    let a = a.parse::<usize>().ok()?;
                    Some((a, if b.is_empty() { body.len().saturating_sub(1) } else { b.parse::<usize>().ok()? }))
                });
                let (status, part) = match bounds {
                    Some((a, b)) if a < body.len() => ("206 Partial Content", &body[a..=b.min(body.len() - 1)]),
                    _ => ("200 OK", &body[..]),
                };
                let _ = write!(s, "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", part.len());
                let _ = s.write_all(part);
            }
        })
        .unwrap();
    (format!("http://{addr}"), log)
}

/// A GeoTIFF made on request (Vantor's Transform API) says how long its header is in its HEAD
/// answer (`X-TIFF-Header-Length`): the header is read in that one request. Without a usable
/// length, the first 64 KiB are read as for any file; a HEAD answer saying JSON skips the
/// GeoTIFF read and downloads it.
#[test]
fn announced_tiff_header_lengths_read_the_header_in_one_request() {
    let file = rustgis_data::raster::cog::example(2048, 256);
    let mut s = new_session(Project::default());
    let (base, log) = serve_logged(file.clone(), Some("8192"), Some("image/tiff"), true);
    let r = s.run("layer.addUrl", &json!({"url": format!("{base}/transform/geotiff?id=1"), "name": "Announced"})).unwrap();
    assert_eq!(r["inPlace"], true, "{r}");
    let asked = log.lock().unwrap().clone();
    assert_eq!(asked.first().map(String::as_str), Some("HEAD"), "{asked:?}");
    assert_eq!(asked.get(1).map(String::as_str), Some("GET 0-8191"), "the header in one read of its announced length: {asked:?}");
    // A length that isn't one: the usual first read.
    let (base, log) = serve_logged(file.clone(), Some("lots"), None, true);
    let r = s.run("layer.addUrl", &json!({"url": format!("{base}/transform/geotiff?id=2"), "name": "Unannounced"})).unwrap();
    assert_eq!(r["inPlace"], true, "{r}");
    assert_eq!(log.lock().unwrap().get(1).map(String::as_str), Some("GET 0-65535"));
    // A file named .tif isn't asked for its headers.
    let (base, log) = serve_logged(file.clone(), Some("8192"), None, true);
    s.run("layer.addUrl", &json!({"url": format!("{base}/scene.tif"), "name": "Named"})).unwrap();
    assert!(!log.lock().unwrap().iter().any(|r| r == "HEAD"), "{:?}", log.lock().unwrap());
    // A GeoTIFF labelled as text by a server that answers ranges is still read in place.
    let (base, log) = serve_logged(file, None, Some("text/plain"), true);
    let r = s.run("layer.addUrl", &json!({"url": format!("{base}/transform/geotiff?id=3"), "name": "Mislabelled"})).unwrap();
    assert_eq!(r["inPlace"], true, "{r}");
    assert_eq!(log.lock().unwrap().get(1).map(String::as_str), Some("GET 0-65535"));
    // JSON by its HEAD answer, from a server that doesn't say it answers ranges: no GeoTIFF
    // read, downloaded and added.
    let geojson = br#"{"type": "Feature", "properties": {}, "geometry": {"type": "Point", "coordinates": [1, 2]}}"#.to_vec();
    let (base, log) = serve_logged(geojson, None, Some("application/geo+json"), false);
    let r = s.run("layer.addUrl", &json!({"url": format!("{base}/api/feature"), "name": "Feature"})).unwrap();
    assert_eq!(r["features"], 1, "{r}");
    assert_eq!(*log.lock().unwrap(), ["HEAD", "GET"], "no GeoTIFF read, then the download");
}

/// A file in strips without overviews: a cellSize coarser than its cells takes one strip and
/// column in so many (#2592), each value the middle cell of its block, the raster's cells that
/// much larger, and says so.
#[test]
fn a_cell_size_steps_over_the_strips_of_a_file_in_strips() {
    // 300 × 200 cells of 0.01° (1,113.2 m) from 10° E, 46° N, a row a strip; cell (x, y) is
    // 7 x − 3 y.
    let (base, _) = serve_ranges(rustgis_data::raster::cog::example_strips(300, 200, 1));
    let mut s = world();
    let url = format!("{base}/cbers.tif");
    let mark = s.notice_mark();
    let r =
        s.run("layer.addUrl", &json!({"url": url, "bbox": [10.505, 45.005, 11.005, 45.505], "cellSize": 4000, "name": "Coarse"})).unwrap();
    let at = |k: &str, i: usize| u32::try_from(r["window"][k][i].as_u64().unwrap()).unwrap();
    let (c0, c1, r0, r1) = (at("columns", 0), at("columns", 1), at("rows", 0), at("rows", 1));
    let w = s.map().layer_by_name("Coarse").and_then(|l| l.raster.as_ref()?.preview_ok("test fixture").cloned()).unwrap();
    assert_eq!((w.width, w.height), ((c1 - c0).div_ceil(3), (r1 - r0).div_ceil(3)), "one cell in 3: {r}");
    assert!((w.transform.pixel_width - 0.03).abs() < 1e-9 && (w.transform.pixel_height + 0.03).abs() < 1e-9);
    assert!((w.transform.origin_x - (10.0 + 0.01 * f64::from(c0))).abs() < 1e-9);
    assert!((w.transform.origin_y - (46.0 - 0.01 * f64::from(r0))).abs() < 1e-9);
    for (x, y) in [(0, 0), (4, 7), (w.width - 2, w.height - 2)] {
        let (cx, cy) = (i64::from(c0 + 3 * x + 1), i64::from(r0 + 3 * y + 1));
        assert_eq!(w.value(0, x.into(), y.into()), Some((7 * cx - 3 * cy) as f32), "value ({x}, {y})");
    }
    assert!((r["window"]["cellSize"].as_f64().unwrap() - 3339.6).abs() < 0.1, "{r}");
    let said: Vec<String> = s.notices_since(mark).iter().map(|n| n.text.clone()).collect();
    assert!(said.iter().any(|n| n.contains("17 × 17 window of the full image (one strip and column in 3)")), "{said:?}");
}

/// The rows of a box of a GRIB record keep where they were read from (#3055): the address, the
/// range and the box are saved with the box's cells and required by name, so a project opened
/// again holds the same window and says where it came from, with nothing asked of the server. A
/// key in the address is withheld from a saved file, as any other address's.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn the_rows_of_a_box_keep_their_address_range_and_box() {
    let mut file = grib1_message(1, 2);
    file.extend(grib1_grid_message());
    let (base, sent) = serve_ranges(file);
    let count = || sent.load(std::sync::atomic::Ordering::Relaxed);
    let mut s = new_session(Project::default());
    let url = format!("{base}/run/PREC.grb");
    let bbox = [10.6, 22.7, 12.4, 25.3];
    let r = s.run("layer.addUrl", &json!({"url": url, "bytes": [88, 4971], "bbox": bbox, "name": "Rain"})).unwrap();
    let id = r["layer"].as_u64().unwrap() as u32;
    let rows = |s: &Session| s.map().layers.iter().find_map(|l| l.raster.as_ref()?.rows.clone());
    let cells = |s: &Session| {
        let d = s.map().layers.iter().find_map(|l| l.raster.as_ref()?.preview_ok("test fixture").cloned()).unwrap();
        (d.width, d.height, d.transform.origin_x, d.transform.origin_y, d.bands[0].data.clone())
    };
    assert_eq!(rows(&s), Some(rustgis_map::RowsOf { url: url.clone(), bytes: [88, 4971], bbox }));
    let window = cells(&s);
    assert_eq!(window, (2, 3, 10.5, 25.5, vec![2101.0, 2102.0, 2161.0, 2162.0, 2221.0, 2222.0]));
    // Copy Path gives the address the rows came from.
    assert_eq!(s.run("layer.copyPath", &json!({"layer": id})).unwrap()["text"], json!(url));
    // Saved: the box's cells, and the address, range and box beside them, required by name.
    let text = serde_json::to_string(&s.project).unwrap();
    let saved: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(saved["requires"], json!(["grib-rows-source"]));
    let kept = saved["maps"][0]["layers"][0]["raster"]["rows"].clone();
    assert_eq!(kept, json!({"url": url, "bytes": [88, 4971], "bbox": bbox}));
    // Opened again: the same window and where it came from, read from the project alone.
    let asked = count();
    let mut t = new_session(Project::default());
    t.run("project.openText", &json!({"text": text})).unwrap();
    assert_eq!((rows(&t), cells(&t)), (rows(&s), window));
    assert_eq!(count(), asked);
    // And saved again unchanged.
    let again: Value = serde_json::from_str(&serde_json::to_string(&t.project).unwrap()).unwrap();
    assert_eq!((&again["requires"], &again["maps"][0]["layers"][0]["raster"]["rows"]), (&saved["requires"], &kept));
    // The fixture beside the schema opens the same way.
    let mut f = new_session(Project::default());
    f.run("project.openText", &json!({"text": include_str!("../../../../schema/fixtures/grib_rows_source.rgis")})).unwrap();
    let fixture = rustgis_map::RowsOf { url: "https://data.example.org/run/PREC.grb".into(), bytes: [88, 4971], bbox };
    assert_eq!((rows(&f), cells(&f)), (Some(fixture), cells(&s)));
    // A login binding written into the file's address is no authority here: opened, it is cleared,
    // as it is from any other address the layer is read from.
    let fixture_text = include_str!("../../../../schema/fixtures/grib_rows_source.rgis");
    let public = "https://data.example.org/run/PREC.grb";
    let bound = rustgis_data::login_address::bind("0123456789abcdef", "https://data.example.org", public).unwrap();
    let mut b = new_session(Project::default());
    b.run("project.openText", &json!({"text": fixture_text.replace(public, &bound)})).unwrap();
    assert_eq!(rows(&b).map(|g| g.url), Some(public.to_string()));
    // So it is from a layer file holding it.
    let layer = serde_json::from_str::<Value>(fixture_text).unwrap()["maps"][0]["layers"][0].to_string();
    let mut l = new_session(Project::default());
    l.run("layer.addLayerFile", &json!({"text": layer.replace(public, &bound)})).unwrap();
    assert_eq!(rows(&l).map(|g| g.url), Some(public.to_string()));
    // A range read whole keeps no box, and needs nothing more of a reader.
    let mut u = new_session(Project::default());
    u.run("layer.addUrl", &json!({"url": url, "bytes": [0, 87]})).unwrap();
    let text = serde_json::to_string(&u.project).unwrap();
    assert!(!text.contains("\"rows\"") && !text.contains("grib-rows-source"), "{text}");
    // A key in the address stays out of a saved file.
    let mut k = new_session(Project::default());
    let keyed = format!("{url}?api_key=RGSYNTH_rows");
    k.run("layer.addUrl", &json!({"url": keyed, "bytes": [88, 4971], "bbox": bbox})).unwrap();
    // Removed however the test ends.
    struct Dir(std::path::PathBuf);
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let dir = Dir(std::env::temp_dir().join(format!("rustgis-grib-rows-{}", std::process::id())));
    std::fs::create_dir_all(&dir.0).unwrap();
    let path = dir.0.join("rows.rgis");
    // Copy Path gives it without the key too.
    let copied = k.run("layer.copyPath", &json!({})).unwrap()["text"].as_str().unwrap().to_string();
    assert!(copied.contains("PREC.grb") && !copied.contains("RGSYNTH_rows"), "{copied}");
    k.run("project.saveAs", &json!({"path": path.display().to_string()})).unwrap();
    let file = std::fs::read_to_string(&path).unwrap();
    assert!(file.contains("PREC.grb") && file.contains("grib-rows-source") && !file.contains("RGSYNTH_rows"), "{file}");
    // Opened from that file and saved again: the source is kept, still without the key.
    let mut o = new_session(Project::default());
    o.run("project.open", &json!({"path": path.display().to_string()})).unwrap();
    assert_eq!(rows(&o).map(|g| (g.bytes, g.bbox)), Some(([88, 4971], bbox)));
    let again = dir.0.join("again.rgis");
    o.run("project.saveAs", &json!({"path": again.display().to_string()})).unwrap();
    let file = std::fs::read_to_string(&again).unwrap();
    assert!(file.contains("PREC.grb") && file.contains("grib-rows-source") && !file.contains("RGSYNTH_rows"), "{file}");
}

/// `layer.addUrl` with `"bytes"` and `"bbox"` (#3055) asks for the record's first 4,096 octets,
/// then for the rows of the box only, and adds the cells the box touches, saying how much it
/// read. A record that can't be read by rows is downloaded whole and cut to the box, and said.
/// A plugin's command leaves them to the app ([`a_plugin_commands_grib_rows_are_read_off_the_frame`]).
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn the_rows_of_a_box_of_a_grib_record_are_asked_for_alone() {
    let mut file = grib1_message(1, 2);
    file.extend(grib1_grid_message());
    let (base, sent) = serve_ranges(file.clone());
    let count = || sent.load(std::sync::atomic::Ordering::Relaxed);
    let mut s = new_session(Project::default());
    let url = format!("{base}/run/PREC.grb");
    let cells = |s: &Session, r: &Value| {
        let raster = s
            .map()
            .layer(r["layer"].as_u64().unwrap() as u32)
            .unwrap()
            .raster
            .as_ref()
            .unwrap()
            .preview_ok("test fixture")
            .cloned()
            .unwrap();
        (raster.width, raster.height, raster.transform.origin_x, raster.transform.origin_y, raster.bands[0].data.clone())
    };
    // Rows 35 to 37 of 40, columns 1 and 2: the record's first 4,096 octets and three rows of 120.
    let mark = s.notice_mark();
    let r = s.run("layer.addUrl", &json!({"url": url, "bytes": [88, 4971], "bbox": [10.6, 22.7, 12.4, 25.3], "name": "Rain"})).unwrap();
    assert_eq!(cells(&s, &r), (2, 3, 10.5, 25.5, vec![2101.0, 2102.0, 2161.0, 2162.0, 2221.0, 2222.0]));
    assert_eq!(count(), 4096 + 360);
    let said: Vec<String> = s.notices_since(mark).iter().map(|n| n.text.clone()).collect();
    assert!(said.contains(&"Rain: read 3 of 40 rows (5 kB of 5 kB)".to_string()), "{said:?}");
    assert!(!said.iter().any(|n| n.contains("whole record")), "{said:?}");
    // Rows the first read holds already, and a record no longer than it, are asked for once.
    let r = s.run("layer.addUrl", &json!({"url": url, "bytes": [88, 4971], "bbox": [10.6, 56.7, 12.4, 59.3]})).unwrap();
    assert_eq!(cells(&s, &r).4, vec![61.0, 62.0, 121.0, 122.0, 181.0, 182.0]);
    let r = s.run("layer.addUrl", &json!({"url": url, "bytes": [0, 87], "bbox": [9.6, 59.6, 10.4, 60.4]})).unwrap();
    assert_eq!(cells(&s, &r).4, vec![1.0]);
    assert_eq!(count(), 4096 + 360 + 4096 + 88);
    // `"bbox": false` is no box: the range is read as the file, as before boxes.
    let r = s.run("layer.addUrl", &json!({"url": url, "bytes": [0, 87], "bbox": false})).unwrap();
    assert_eq!(cells(&s, &r).4, vec![1.0, 2.0]);
    assert_eq!(count(), 4096 + 360 + 4096 + 88 + 88);
    // Without a range too: the file is downloaded whole, never read as a window of a GeoTIFF.
    s.run("layer.addUrl", &json!({"url": url, "bbox": false})).unwrap();
    assert_eq!(count(), 4096 + 360 + 4096 + 88 + 88 + 4972);
    // Two messages in the range: the rest downloaded after the first read (never its octets
    // again), cut to the box, and said.
    let mark = s.notice_mark();
    let r = s.run("layer.addUrl", &json!({"url": url, "bytes": [0, 4971], "bbox": [9.6, 59.6, 10.4, 60.4], "name": "Two"})).unwrap();
    assert_eq!(cells(&s, &r).4, vec![1.0]);
    assert_eq!(count(), 4096 + 360 + 4096 + 88 + 88 + 4972 + 4972);
    let said: Vec<String> = s.notices_since(mark).iter().map(|n| n.text.clone()).collect();
    let whole = "Two: a range that isn't one whole message of one field can't be read row by row: the whole record was downloaded (5 kB) and cut to the box";
    assert!(said.contains(&whole.to_string()), "{said:?}");
    // Refused before anything is fetched.
    let before = count();
    for (bbox, more, said) in [
        (json!("here"), json!(null), "bbox is [west, south, east, north]"),
        (json!([170, 0, -190, 10]), json!(null), "bbox is [west, south, east, north]"),
        (json!([170, 10, -170, 0]), json!(null), "bbox is [west, south, east, north]"),
        (json!([180, 0, -180, 10]), json!(null), "bbox is [west, south, east, north]"),
        (json!([10.6, 56.7, 12.4, 59.3]), json!(1000), "doesn't go with \"cellSize\""),
    ] {
        let e = s.run("layer.addUrl", &json!({"url": url, "bytes": [88, 4971], "bbox": bbox, "cellSize": more})).unwrap_err();
        assert!(e.contains(said), "{bbox}: {e}");
    }
    // Keys the rows of a box don't read are refused, never left out unsaid.
    let asked = json!({"url": url, "bytes": [88, 4971], "bbox": [10.6, 56.7, 12.4, 59.3], "crs": "EPSG:4674", "layer": "2"});
    let e = s.run("layer.addUrl", &asked).unwrap_err();
    assert!(e.contains("the rows of a box (\"bbox\" with \"bytes\") don't read layer, crs: leave it out"), "{e}");
    assert_eq!(count(), before);
    // A box outside the record, known from its headers.
    let e = s.run("layer.addUrl", &json!({"url": url, "bytes": [88, 4971], "bbox": [10, 70, 12, 80]})).unwrap_err();
    assert!(e.contains("the box's latitudes (70° to 80°) are outside the record's grid (20.5° to 60.5°)"), "{e}");
    assert_eq!(count(), before + 4096);
    // A box across the antimeridian (west greater than east): read by rows, the grid's cells east
    // of its west edge (the grid ends at 69.5° E, short of the antimeridian), and said.
    let mark = s.notice_mark();
    let r = s.run("layer.addUrl", &json!({"url": url, "bytes": [88, 4971], "bbox": [60.6, 22.7, -170, 25.3], "name": "Across"})).unwrap();
    let (w, h, x0, _, data) = cells(&s, &r);
    assert_eq!((w, h, x0), (9, 3, 60.5));
    assert_eq!(&data[..2], &[2151.0, 2152.0]);
    let said: Vec<String> = s.notices_since(mark).iter().map(|n| n.text.clone()).collect();
    assert!(said.iter().any(|n| n.contains("the box reaches past the record's grid")), "{said:?}");
    assert!(said.contains(&"Across: read 3 of 40 rows (5 kB of 5 kB)".to_string()), "{said:?}");
    // A box whose two sides both reach the grid but don't meet in one grid (the grid ends at
    // 69.5° E, then begins again at 9.5° E 360° on): the side of fewer columns is left out, and the
    // notice carries its code for `--strict`, Python and MCP.
    let mark = s.notice_mark();
    let r = s.run("layer.addUrl", &json!({"url": url, "bytes": [88, 4971], "bbox": [60.6, 22.7, 12.4, 25.3], "name": "Both"})).unwrap();
    assert_eq!(cells(&s, &r).0, 9);
    let left: Vec<(String, Option<rustgis_data::loss::LossCode>)> =
        s.notices_since(mark).iter().filter(|n| n.text.contains("left out")).map(|n| (n.text.clone(), n.loss())).collect();
    let said = "Both: 3 columns of the record's grid inside the box (9.5° to 12.5°) left out: they don't meet the box's other columns across the antimeridian in one grid; ask for a box on each side of it";
    assert_eq!(left, vec![(said.to_string(), Some(rustgis_data::loss::LossCode::DroppedCells))]);
    // As the notice says, a box on their side of the antimeridian has them.
    let r = s.run("layer.addUrl", &json!({"url": url, "bytes": [88, 4971], "bbox": [-180, 22.7, 12.4, 25.3], "name": "West"})).unwrap();
    let (w, _, x0, _, _) = cells(&s, &r);
    assert_eq!((w, x0), (3, 9.5));
    // The app's check of a range takes the box: its rows are read off the frame.
    let asked = json!({"url": url, "bytes": [88, 4971], "bbox": [10.6, 56.7, 12.4, 59.3]});
    assert_eq!(rustgis_engine::cmd::layer::byte_range(&asked, &url), Ok(Some((88, 4971))));
    assert!(rustgis_engine::cmd::layer::asks_rows(&asked));
    assert!(!rustgis_engine::cmd::layer::asks_rows(&json!({"url": url, "bytes": [88, 4971], "bbox": false})));
}

/// A window of the view that is being read joins a command asking for it again in the same view;
/// asked in another view, or with a box, it is another request (#1330).
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_window_of_the_view_being_read_joins_only_the_same_view() {
    let mut s = world();
    plugin("eng-window-flight", &["edit", "network"]);
    let ask = |s: &mut Session, bbox: Value| {
        let p = json!({"op": "layer.addUrl", "params": {"url": "https://x.org/scene.tif", "bbox": bbox, "name": "Window"}});
        s.run_leaving_downloads("plugin:eng-window-flight/f", &p).unwrap();
        s.take_url_requests()
    };
    s.run("map.zoomToExtent", &json!({"extent": [10.0, 45.0, 11.0, 46.0]})).unwrap();
    let first = ask(&mut s, json!("view"));
    assert_eq!(first.len(), 1);
    s.download_started_for(&first[0]).unwrap();
    // While it is read: the same view joins it.
    assert!(ask(&mut s, json!("view")).is_empty(), "the same view's window is read once");
    // Another view: another request, for that view.
    s.run("map.zoomToExtent", &json!({"extent": [20.0, 45.0, 21.0, 46.0]})).unwrap();
    let other = ask(&mut s, json!("view"));
    assert_eq!(other.len(), 1);
    assert!(other[0].view_asked().is_some() && other[0].view_asked() != first[0].view_asked());
    // A box: another request, with no view.
    let boxed = ask(&mut s, json!([10.25, 45.5, 10.5, 45.75]));
    assert_eq!(boxed.len(), 1);
    assert_eq!(boxed[0].view_asked(), None);
}
