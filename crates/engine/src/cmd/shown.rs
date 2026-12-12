//! The extent of the features a definition query shows, on a layer read in place (#4301). Its
//! rows are only those a view read, so the extent is measured: by the database where it applies
//! the whole query (one `ST_Extent` request), else by walking every feature of the file. Zoom to
//! Layer, Full Extent and Zoom Frame measure it before they zoom, on the desktop on a thread of
//! their own ([`ahead`]) with progress and Cancel, elsewhere as the command runs ([`measure`]).
//! A layer keeps what was measured for its query until the query or its source's opening
//! changes. One that can't be measured is zoomed to whole, and a notice says why.

use rustgis_data::DataError;
use rustgis_map::source::{Measured, ShownMeasure};

use crate::Session;

/// What was measured ahead for each layer, by id.
type Done = Vec<(u32, ShownMeasure, rustgis_data::Result<Measured>)>;

/// The measures the layers `ids` of the map at `map` need.
fn needed(s: &Session, map: usize, ids: &[u32]) -> Vec<(u32, ShownMeasure)> {
    let Some(m) = s.project.maps.get(map) else { return Vec::new() };
    ids.iter().filter_map(|id| Some((*id, m.layer(*id)?.shown_measure()?))).collect()
}

fn key(map: usize, ids: &[u32]) -> String {
    format!("shown extent {map} {ids:?}")
}

/// Measures each in turn, stopping at Cancel.
fn run(needed: Vec<(u32, ShownMeasure)>) -> Done {
    let mut done = Done::new();
    for (id, m) in needed {
        let measured = m.run();
        let cancelled = matches!(measured, Err(DataError::Cancelled));
        done.push((id, m, measured));
        if cancelled {
            break;
        }
    }
    done
}

/// The position of the active map in the project.
pub(crate) fn active_map(s: &Session) -> usize {
    s.project.maps.iter().position(|m| std::ptr::eq(m, s.map())).unwrap_or(0)
}

/// The read made ahead for a command that zooms to the layers `ids` of the map at `map`: `None`
/// when none of them needs measuring.
pub(crate) fn ahead(s: &Session, map: usize, ids: &[u32]) -> Option<super::reads::ReadWork> {
    let needed = needed(s, map, ids);
    if needed.is_empty() {
        return None;
    }
    Some(super::reads::ahead("Measuring the shown features", key(map, ids), move || run(needed)))
}

/// Measures the shown extent of the layers `ids` of the map at `map` that need it, taking what was
/// measured ahead, and keeps it. A layer still zoomed to whole gets a notice saying why. An error
/// only for Cancel.
pub(crate) fn measure(s: &mut Session, map: usize, ids: &[u32]) -> Result<(), String> {
    let done = match super::reads::take::<Done>(s, &key(map, ids)) {
        Some(done) => done,
        None => run(needed(s, map, ids)),
    };
    let mut failed = Vec::new();
    for (id, m, measured) in done {
        match measured {
            Ok(measured) => {
                if let Some(l) = s.project.maps.get_mut(map).and_then(|mp| mp.layer_mut(id)) {
                    l.keep_shown(&m, measured);
                }
            }
            Err(DataError::Cancelled) => return Err(DataError::Cancelled.to_string()),
            // Not kept: a server too slow this time may answer the next.
            Err(e) => failed.push((id, e.to_string())),
        }
    }
    let Some(m) = s.project.maps.get(map) else { return Ok(()) };
    let mut notices = Vec::new();
    for id in ids {
        let Some(l) = m.layer(*id) else { continue };
        let why = failed.iter().find(|(f, _)| f == id).map(|(_, e)| e.clone()).or_else(|| l.shown_unmeasured());
        if let Some(why) = why {
            notices.push(format!(
                "{}: zoomed to the whole layer, not only the features its definition query shows, which couldn't be measured: {why}",
                l.name
            ));
        }
    }
    for n in notices {
        s.notify(n, false);
    }
    Ok(())
}
