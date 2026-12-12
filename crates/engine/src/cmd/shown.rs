//! The extent of the features a definition query shows, on a layer read in place (#4301). Its
//! rows are only those a view read, so the extent is measured by the database where it applies
//! the whole query (one `ST_Extent` request). A file isn't read whole to find them: it is zoomed
//! to whole, with a notice. Zoom to Layer, Full Extent and Zoom Frame measure it before they zoom:
//! on the desktop on the read queue ([`ahead`], which the app chooses by [`measures`]) with
//! Cancel, elsewhere as the command runs ([`measure`]). A layer keeps what was measured for its
//! query until the query, its source's opening or its contents change. One that can't be measured
//! is zoomed to whole, and a notice says why.

use rustgis_data::DataError;
use rustgis_map::source::{Measured, ShownMeasure, SourceLayer};
use serde_json::Value;

use crate::Session;
use crate::notice_text::NoticeText;

/// The commands that measure the layers they zoom to.
pub const COMMANDS: [&str; 3] = ["layer.zoomTo", "map.zoomFull", "layout.frameZoom"];

/// A layer to measure: its map, by the map's identity, which a reordering of maps keeps.
struct Needed {
    map: u64,
    layer: u32,
    measure: ShownMeasure,
}

/// What measuring a [`Needed`] gave.
struct Done {
    needed: Needed,
    measured: rustgis_data::Result<Measured>,
}

/// One key for every zoom: what lands is kept by the layers it was measured for, whatever the
/// selection or the active map became meanwhile.
const KEY: &str = "shown extent";

/// The map (its position) and the layers `command` with `p` zooms to.
fn targets(input: &impl super::InputSource, command: &str, p: &Value) -> Option<(usize, Vec<u32>)> {
    let c = input.input_context();
    let active = || c.project.maps.iter().position(|m| std::ptr::eq(m, c.map())).unwrap_or(0);
    match command {
        "layer.zoomTo" => Some((active(), super::layer::layer_ids(&c, p).ok()?)),
        "map.zoomFull" => {
            let m = c.map();
            Some((active(), m.layers.iter().filter(|l| m.shows(l)).map(|l| l.id).collect()))
        }
        "layout.frameZoom" => super::layout::frame_zoom_layers(&c, p),
        _ => None,
    }
}

/// The layers `command` with `p` zooms to that need measuring, with their map's identity.
fn measured_layers<'a>(c: &super::InputContext<'a>, command: &str, p: &Value) -> Vec<(u64, &'a rustgis_map::Layer)> {
    let Some((map, ids)) = targets(c, command, p) else { return Vec::new() };
    let Some(m) = c.project.maps.get(map) else { return Vec::new() };
    ids.iter().filter_map(|id| m.layer(*id)).filter(|l| l.shown_measure().is_some()).map(|l| (m.instance_id(), l)).collect()
}

/// The sources `command` with `p` asks to measure, for what it reaches before it is authorized
/// (a database is sent a request).
pub(crate) fn sources<'a>(c: &super::InputContext<'a>, command: &str, p: &Value) -> Vec<&'a SourceLayer> {
    measured_layers(c, command, p).into_iter().filter_map(|(_, l)| l.source.as_ref()).collect()
}

/// The measures the layers `command` with `p` zooms to need.
fn needed(s: &Session, command: &str, p: &Value) -> Vec<Needed> {
    let c = super::InputSource::input_context(s);
    measured_layers(&c, command, p)
        .into_iter()
        .filter_map(|(map, l)| Some(Needed { map, layer: l.id, measure: l.shown_measure()? }))
        .collect()
}

/// Measures each in turn, stopping at Cancel: looked at before each layer and after it, as a
/// database's one request doesn't stop for it.
fn run(needed: Vec<Needed>) -> Vec<Done> {
    let mut done = Vec::new();
    for needed in needed {
        let measured =
            rustgis_data::progress::check().and_then(|()| needed.measure.run()).and_then(|r| rustgis_data::progress::check().map(|()| r));
        let cancelled = matches!(measured, Err(DataError::Cancelled));
        done.push(Done { needed, measured });
        if cancelled {
            break;
        }
    }
    done
}

/// Whether `command` (Zoom To Layer, Full Extent, Zoom Frame) with `p` measures a layer read in
/// place before it zooms: the desktop then runs it on the read queue.
pub fn measures(s: &Session, command: &str, p: &Value) -> bool {
    COMMANDS.contains(&command) && !needed(s, command, p).is_empty()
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
    let ahead = super::reads::take::<Vec<Done>>(s, KEY);
    let landed = ahead.is_some();
    // Not measured here on the desktop's window thread, which that would hold (a task or script
    // running the command there).
    #[cfg(not(target_arch = "wasm32"))]
    let held = !landed && s.statistics_window_thread == Some(std::thread::current().id());
    #[cfg(target_arch = "wasm32")]
    let held = false;
    let done = match ahead {
        Some(done) => done,
        None if held => Vec::new(),
        None => run(needed(s, command, p)),
    };
    // Cancel keeps nothing measured.
    if done.iter().any(|d| matches!(d.measured, Err(DataError::Cancelled))) {
        return Err(DataError::Cancelled.to_string());
    }
    let (mut failed, mut kept) = (Vec::new(), Vec::new());
    for Done { needed: Needed { map, layer, measure }, measured } in done {
        let Some(l) = s.project.maps.iter_mut().find(|m| m.instance_id() == map).and_then(|m| m.layer_mut(layer)) else { continue };
        match measured {
            // Kept only while the layer's query and source are those measured.
            Ok(measured) => {
                if l.keep_shown(&measure, measured) {
                    kept.push((map, layer));
                }
            }
            // Not kept, and the last measure forgotten: a server too slow this time may answer
            // the next, and its rows may have changed since. A failed measure of a query the
            // layer no longer has leaves what it has.
            Err(e) => {
                if l.forget_shown(&measure) {
                    failed.push(((map, layer), e.to_string()));
                }
            }
        }
    }
    let Some((map, ids)) = targets(&*s, command, p) else { return Ok(()) };
    let Some(m) = s.project.maps.get(map) else { return Ok(()) };
    let map = m.instance_id();
    let mut said = Vec::new();
    for id in &ids {
        let Some(l) = m.layer(*id) else { continue };
        // Said only for a layer zoomed to whole: one with a measure of its query is zoomed to that.
        let Some(unmeasured) = l.shown_unmeasured() else { continue };
        let why: NoticeText = match failed.iter().find(|(at, _)| *at == (map, *id)) {
            Some((_, e)) => e.clone().into(),
            None if kept.contains(&(map, *id)) => unmeasured.into(),
            None if l.shown_measure().is_some() && landed => NoticeText::term("its query or source changed while it was measured"),
            None if l.shown_measure().is_some() && held => NoticeText::term("measuring it here would hold the window"),
            None => unmeasured.into(),
        };
        said.push((l.name.clone(), why));
    }
    let notice = match said.len() {
        0 => return Ok(()),
        1 => {
            let Some((name, why)) = said.pop() else { return Ok(()) };
            NoticeText::format(
                "{name}: zoomed to the whole layer, not only the features its definition query shows, which couldn't be measured: {why}",
                [("name", name.into()), ("why", why)],
            )
        }
        n => NoticeText::format(
            "{count} layers zoomed to whole, not only the features their definition queries show, which couldn't be measured: {layers}",
            [
                ("count", n.to_string().into()),
                (
                    "layers",
                    crate::listed_text(
                        said.into_iter()
                            .map(|(name, why)| NoticeText::format("{name} ({why})", [("name", name.into()), ("why", why)]))
                            .collect(),
                    ),
                ),
            ],
        ),
    };
    s.notify_text(notice, false);
    Ok(())
}
