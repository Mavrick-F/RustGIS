//! The extent of the features a definition query shows, on a layer read in place (#4301). Its
//! rows are only those a view read, so the extent is measured: by the database where it applies
//! the whole query (one `ST_Extent` request), else by walking every feature of the file. Zoom to
//! Layer, Full Extent and Zoom Frame measure it before they zoom: on the desktop on the read queue
//! ([`ahead`], which the app chooses by [`measures`]) with progress and Cancel, elsewhere as the
//! command runs ([`measure`]). A layer keeps what was measured for its query until the query or
//! its source's opening changes. One that can't be measured is zoomed to whole, and a notice
//! says why.

use rustgis_data::DataError;
use rustgis_map::source::{Measured, ShownMeasure};
use serde_json::Value;

use crate::Session;

/// What was measured, by map position and layer id.
type Done = Vec<(usize, u32, ShownMeasure, rustgis_data::Result<(Measured, usize)>)>;

/// One key for every zoom: what lands is kept by the layers it was measured for, whatever the
/// selection or the active map became meanwhile.
const KEY: &str = "shown extent";

/// The map (its position) and the layers `command` with `p` zooms to.
fn targets(s: &Session, command: &str, p: &Value) -> Option<(usize, Vec<u32>)> {
    let active = || s.project.maps.iter().position(|m| std::ptr::eq(m, s.map())).unwrap_or(0);
    match command {
        "layer.zoomTo" => Some((active(), super::layer::layer_ids(s, p).ok()?)),
        "map.zoomFull" => Some((active(), s.shown_layer_ids())),
        "layout.frameZoom" => super::layout::frame_zoom_layers(s, p),
        _ => None,
    }
}

/// The measures the layers `command` with `p` zooms to need.
fn needed(s: &Session, command: &str, p: &Value) -> Vec<(usize, u32, ShownMeasure)> {
    let Some((map, ids)) = targets(s, command, p) else { return Vec::new() };
    let Some(m) = s.project.maps.get(map) else { return Vec::new() };
    ids.iter().filter_map(|id| Some((map, *id, m.layer(*id)?.shown_measure()?))).collect()
}

/// Measures each in turn, stopping at Cancel: looked at before each layer and after it, as a
/// database's one request doesn't stop for it.
fn run(needed: Vec<(usize, u32, ShownMeasure)>) -> Done {
    let mut done = Done::new();
    for (map, id, m) in needed {
        let measured = rustgis_data::progress::check().and_then(|()| m.run()).and_then(|r| rustgis_data::progress::check().map(|()| r));
        let cancelled = matches!(measured, Err(DataError::Cancelled));
        done.push((map, id, m, measured));
        if cancelled {
            break;
        }
    }
    done
}

/// Whether `command` (Zoom To Layer, Full Extent, Zoom Frame) with `p` measures a layer read in
/// place before it zooms: the desktop then runs it on the read queue.
pub fn measures(s: &Session, command: &str, p: &Value) -> bool {
    !needed(s, command, p).is_empty()
}

/// The read made ahead for `command` with `p`: `None` when none of its layers needs measuring.
pub(crate) fn ahead(s: &Session, command: &str, p: &Value) -> Option<super::reads::ReadWork> {
    let needed = needed(s, command, p);
    if needed.is_empty() {
        return None;
    }
    Some(super::reads::ahead("Measuring the shown features", KEY.into(), move || run(needed)))
}

/// Measures the shown extent of the layers `command` with `p` zooms to that need it, taking what
/// was measured ahead, and keeps it. A layer still zoomed to whole is said, with why, in one
/// notice. An error only for Cancel.
pub(crate) fn measure(s: &mut Session, command: &str, p: &Value) -> Result<(), String> {
    let ahead = super::reads::take::<Done>(s, KEY);
    let landed = ahead.is_some();
    // Not measured here on the desktop's window thread, which that would hold.
    #[cfg(not(target_arch = "wasm32"))]
    let held = !landed && s.statistics_window_thread == Some(std::thread::current().id());
    #[cfg(target_arch = "wasm32")]
    let held = false;
    let done = match ahead {
        Some(done) => done,
        None if held => Done::new(),
        None => run(needed(s, command, p)),
    };
    let mut failed = Vec::new();
    let mut unread = 0usize;
    // Cancel keeps nothing measured.
    if done.iter().any(|(.., measured)| matches!(measured, Err(DataError::Cancelled))) {
        return Err(DataError::Cancelled.to_string());
    }
    for (map, id, m, measured) in done {
        match measured {
            Ok((measured, skipped)) => {
                unread = unread.saturating_add(skipped);
                if let Some(l) = s.project.maps.get_mut(map).and_then(|mp| mp.layer_mut(id)) {
                    l.keep_shown(&m, measured);
                }
            }
            Err(DataError::Cancelled) => return Err(DataError::Cancelled.to_string()),
            // Not kept: a server too slow this time may answer the next.
            Err(e) => failed.push(((map, id), e.to_string())),
        }
    }
    s.notify_counted(
        Some(rustgis_data::loss::LossCode::DroppedFeature),
        "{n} feature(s) that couldn't be read were left out of the extent zoomed to.",
        u32::try_from(unread).unwrap_or(u32::MAX),
    );
    let Some((map, ids)) = targets(s, command, p) else { return Ok(()) };
    let Some(m) = s.project.maps.get(map) else { return Ok(()) };
    let mut said = Vec::new();
    for id in &ids {
        let Some(l) = m.layer(*id) else { continue };
        let why = match failed.iter().find(|(at, _)| *at == (map, *id)) {
            Some((_, e)) => Some(e.clone()),
            None if l.shown_measure().is_some() && landed => Some("its query or source changed while it was measured".into()),
            None if l.shown_measure().is_some() && held => Some("measuring it here would hold the window".into()),
            None => l.shown_unmeasured(),
        };
        if let Some(why) = why {
            said.push((l.name.clone(), why));
        }
    }
    let notice = match said.as_slice() {
        [] => return Ok(()),
        [(name, why)] => {
            format!(
                "{name}: zoomed to the whole layer, not only the features its definition query shows, which couldn't be measured: {why}"
            )
        }
        all => format!(
            "{} layers zoomed to whole, not only the features their definition queries show, which couldn't be measured: {}",
            all.len(),
            all.iter().map(|(name, why)| format!("{name} ({why})")).collect::<Vec<_>>().join("; ")
        ),
    };
    s.notify(notice, false);
    Ok(())
}
