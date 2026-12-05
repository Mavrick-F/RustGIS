//! Browser surface edits use the engine's admitted read, yielding to the host between points.
//! Only the callback slot is filled asynchronously; the UI frame alone lands an edit.
use crate::RustGisApp;
use rustgis_engine::{analysis::control::Control, cmd::reads};
use serde_json::{Value, json};
use std::{collections::VecDeque, sync::Arc};

#[derive(Default)]
pub(crate) struct State {
    pending: VecDeque<Pending>,
}
struct Pending {
    command: &'static str,
    params: Value,
    opened: u64,
    map: u64,
    ahead: Option<reads::ReadAhead>,
    slot: crate::Slot<Result<reads::Read, String>>,
    control: Arc<Control>,
    completed: Option<crate::Slot<crate::Landed>>,
}
impl Drop for Pending {
    fn drop(&mut self) {
        self.control.cancel();
        if let Some(slot) = self.completed.take() {
            *slot.lock().unwrap_or_else(std::sync::PoisonError::into_inner) =
                Some(crate::Landed::NotRun(tl!("Surface edit did not finish; try again.").to_string()));
        }
    }
}
pub(crate) fn busy(app: &RustGisApp) -> bool {
    !app.surface_reads.pending.is_empty()
}
pub(crate) fn start(app: &mut RustGisApp, command: &'static str, params: Value) -> Result<Value, String> {
    start_inner(app, command, params, None)
}
pub(crate) fn start_with_reply(
    app: &mut RustGisApp,
    command: &'static str,
    params: Value,
    completed: crate::Slot<crate::Landed>,
) -> Result<Value, String> {
    start_inner(app, command, params, Some(completed))
}
fn start_inner(
    app: &mut RustGisApp,
    command: &'static str,
    params: Value,
    completed: Option<crate::Slot<crate::Landed>>,
) -> Result<Value, String> {
    let mark = app.session.notice_mark();
    let params = if params.is_null() { json!({}) } else { params };
    let result = (|| {
        // A queue belongs to one project/map. Clear the old queue before admitting a new
        // request, so the old front's next frame cannot discard that new request with it.
        if app.surface_reads.pending.front().is_some_and(|p| p.opened != app.session.opened || p.map != app.session.map().instance_id()) {
            app.surface_reads.pending.clear();
            app.session.notify(tl!("Surface edits discarded: another project or map is open."), false);
        }
        if app.surface_reads.pending.len() >= 16 {
            return Err(tl!("Up to 16 surface edits can wait: let one finish or press Cancel.").to_string());
        }
        let ahead = reads::read_ahead(&mut app.session, command, &params)?;
        let params = ahead.command().map(|(_, p)| p.clone()).unwrap_or(params);
        app.surface_reads.pending.push_back(Pending {
            command,
            params,
            opened: app.session.opened,
            map: app.session.map().instance_id(),
            ahead: Some(ahead),
            slot: crate::Slot::default(),
            control: Control::new(),
            completed,
        });
        launch(app);
        Ok(json!({"started":"Read Surface Elevation"}))
    })();
    result.inspect_err(|error| app.command_failed(command, error, mark))
}
fn launch(app: &mut RustGisApp) {
    let Some(pending) = app.surface_reads.pending.front_mut() else { return };
    let Some(ahead) = pending.ahead.take() else { return };
    let out = pending.slot.clone();
    let control = pending.control.clone();
    #[cfg(target_arch = "wasm32")]
    let ctx = app.frame_ctx.clone();
    #[cfg(target_arch = "wasm32")]
    rustgis_engine::render::rustgis_tiles::cache::with_still(Arc::new(move || !control.is_cancelled()), || {
        ahead.run_async(Box::new(move |answer| {
            *out.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(answer);
            if let Some(ctx) = ctx {
                ctx.request_repaint();
            }
        }));
    });
    // Native tests drive the same queue/landing with the tiny fixture's real admitted read.
    #[cfg(not(target_arch = "wasm32"))]
    {
        *out.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(ahead.run(&control));
    }
}
/// Run from every workspace frame, independently of which pane is open.
pub(crate) fn follow(app: &mut RustGisApp) -> bool {
    let Some(pending) = app.surface_reads.pending.front() else { return false };
    let changed = pending.opened != app.session.opened || pending.map != app.session.map().instance_id();
    let answer = pending.slot.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
    if changed || pending.control.is_cancelled() {
        app.surface_reads.pending.clear();
        app.session.notify(
            if changed { tl!("Surface edits discarded: another project or map is open.") } else { tl!("Surface edits cancelled.") },
            false,
        );
        return false;
    }
    let Some(answer) = answer else { return true };
    let Some(mut pending) = app.surface_reads.pending.pop_front() else { return false };
    let mark = app.session.notice_mark();
    let result = match answer {
        Ok(read) => {
            let result = app.run_read(pending.command, pending.params.clone(), read);
            if result.is_ok() {
                app.map.invalidate();
            }
            crate::Landed::Ran(result)
        }
        Err(error) => {
            app.command_failed(pending.command, &error, mark);
            crate::Landed::NotRun(error)
        }
    };
    if let Some(slot) = pending.completed.take() {
        *slot.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(result);
    }
    launch(app);
    busy(app)
}
pub(crate) fn status(app: &RustGisApp, ui: &mut egui::Ui) {
    let Some(pending) = app.surface_reads.pending.front() else { return };
    ui.spinner();
    if ui.button(tl!("Cancel")).clicked() {
        pending.control.cancel();
    }
    ui.label(tl!("Reading full-resolution surface elevations…"));
}
