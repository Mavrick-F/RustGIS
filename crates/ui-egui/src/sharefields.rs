//! Share Web Map and Share Web Layer: which fields of each layer the files have, asked before the
//! file is picked.
use egui::Ui;
use rustgis_engine::{
    Session,
    cmd::sharing::fields::{Fields, LayerFields, to_choose},
    map::Layer,
};
use serde_json::json;

use crate::{RustGisApp, i18n};

/// Each share that asks, and its dialog.
pub(crate) const DIALOGS: [(&str, &str); 2] = [("webMap", "shareWebMap"), ("webLayer", "shareWebLayer")];

pub struct Form {
    /// The layer of Share Web Layer: its id and live instance.
    layer: Option<(u32, u64)>,
    /// The session's revision `fields` was read at.
    revision: u64,
    pub(crate) fields: Fields,
    /// Layers hidden since the dialog opened, with what was ticked, for when they are shown again.
    hidden: Vec<LayerFields>,
}

impl Form {
    pub(crate) fn new(s: &Session, layer: Option<&Layer>) -> Result<Self, String> {
        let fields = to_choose(s, layer.map(|l| l.id))?;
        Ok(Self { layer: layer.map(|l| (l.id, l.instance_id())), revision: s.revision, fields, hidden: Vec::new() })
    }

    /// What there is to choose from now. An error when the layer is gone.
    fn now(&self, s: &Session) -> Result<Fields, String> {
        if let Some((id, instance)) = self.layer
            && s.map().layer(id).is_none_or(|l| l.instance_id() != instance)
        {
            return Err(tl!("The layer is no longer on the map.").to_string());
        }
        to_choose(s, self.layer.map(|l| l.0))
    }

    /// What is chosen, also for the layers hidden since the dialog opened.
    pub(crate) fn asked(&self, s: &Session) -> Fields {
        self.fields.clone().with_hidden(s, &self.hidden)
    }

    /// Takes up what the map's layers are now, as the dialog doesn't stop work on the map. What was
    /// ticked stays so; a field new to a layer some were left out of starts left out.
    pub(crate) fn follow(&mut self, s: &Session) -> Result<(), String> {
        if self.revision == s.revision && self.fields.same_map(s) {
            return Ok(());
        }
        let now = self.now(s)?;
        let mut was: Vec<LayerFields> = std::mem::take(&mut self.hidden);
        let last = std::mem::replace(&mut self.fields, now);
        if last.same_map(s) {
            was.extend(last.layers);
            for l in &mut self.fields.layers {
                if let Some(i) = was.iter().position(|w| w.same_layer(l)) {
                    l.follow(&was.swap_remove(i));
                }
            }
            self.hidden = was;
        }
        self.revision = s.revision;
        Ok(())
    }
}

/// Whether the map still has the layers and fields that `asked` was chosen from, hidden ones too.
pub(crate) fn still_shown(app: &RustGisApp, asked: &Fields) -> bool {
    let s = &app.session;
    let now = app.dialogs.share_fields.as_ref().and_then(|form| Some(form.now(s).ok()?.with_hidden(s, &form.hidden)));
    now.is_some_and(|now| now.same_fields(asked))
}

/// The dialog's contents; returns whether it should close.
pub(crate) fn show(app: &mut RustGisApp, ui: &mut Ui) -> bool {
    let Some(mut form) = app.dialogs.share_fields.take() else { return true };
    let gone = form.follow(&app.session).err();
    if let Some(gone) = &gone {
        ui.label(gone);
    } else if form.fields.layers.iter().all(|l| l.fields.is_empty()) {
        ui.label(tl!("The layers shown have no attributes to choose from."));
    } else if form.layer.is_some() {
        ui.label(tl!("Choose the attributes to share. The ones you untick aren't in any of the files."));
    } else {
        ui.label(tl!("Choose the attributes people see when they click a feature. The ones you untick aren't in the page at all."));
    }
    let open = form.fields.layers.len() == 1;
    // What is ticked while its file is picked isn't what that file gets.
    let picking = app.dialogs.export_picking;
    egui::ScrollArea::vertical().max_height(320.0).auto_shrink([false, true]).show(ui, |ui| {
        for l in form.fields.layers.iter_mut().filter(|l| gone.is_none() && !l.fields.is_empty()) {
            let (kept, total) = (l.fields.iter().filter(|f| f.on).count().to_string(), l.fields.len().to_string());
            let title = i18n::fmt("{layer}: {kept} of {total} attributes", &[("layer", &l.name), ("kept", &kept), ("total", &total)]);
            egui::CollapsingHeader::new(title).id_salt(("share_fields", l.layer)).default_open(open).show(ui, |ui| {
                if picking {
                    ui.disable();
                }
                ui.horizontal(|ui| {
                    for (label, on) in [(tl!("All"), true), (tl!("None"), false)] {
                        if ui.small_button(label).clicked() {
                            l.fields.iter_mut().for_each(|f| f.on = on);
                        }
                    }
                });
                for f in &mut l.fields {
                    ui.horizontal(|ui| {
                        ui.checkbox(&mut f.on, i18n::shaped(&f.name));
                        if f.drawn && !f.on {
                            ui.weak(tl!("still sets the symbols, which can tell its values"));
                        }
                    });
                }
            });
        }
    });
    let mut params = match form.layer {
        Some((id, _)) => json!({"kind": "webLayer", "layer": id, "fields": form.fields.given_for_layer()}),
        None => json!({"kind": "webMap", "fields": form.asked(&app.session).given_for_map()}),
    };
    app.dialogs.share_fields = Some(form);
    let web = app.services.download.is_some();
    let (mut started, mut offered) = (false, false);
    let can = gone.is_none() && !picking;
    let done = crate::dialogs::buttons_enabled(app, ui, if web { "Download" } else { "Share…" }, can, |app| {
        app.dialogs.error = None;
        let answer = app.run("ui.share", params.take())?;
        offered = web && answer.get("offered").is_none();
        started = true;
        Ok(())
    });
    // Waiting for its file, or refused once it was picked or downloaded: it stays, with what was
    // ticked. A share that started has closed it.
    done && (!started || offered)
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::accesskit::Role;
    use egui_kittest::{Harness, kittest::Queryable};

    /// The app with the dialog the ribbon's button for `kind` opens, Cities' fields unfolded.
    fn opened(kind: &str) -> Harness<'static, RustGisApp> {
        let mut app = RustGisApp::with_sample();
        for l in &mut app.session.map_mut().layers {
            l.visible = l.name == "Cities";
        }
        app.session.active_layer = app.session.map().layer_by_name("Cities").map(|l| l.id);
        app.run("ui.share", json!({"kind": kind})).unwrap();
        assert_eq!(app.dialogs.open, DIALOGS.iter().find(|d| d.0 == kind).map(|d| d.1));
        let mut fonts = false;
        let mut h = Harness::builder().with_size(egui::vec2(1480.0, 900.0)).build_ui_state(
            move |ui, app: &mut RustGisApp| {
                if !fonts {
                    crate::theme::install_fonts(ui.ctx(), &[], None);
                    fonts = true;
                    return;
                }
                app.ui(ui);
            },
            app,
        );
        h.run_steps(4);
        h
    }

    fn cities(h: &Harness<'_, RustGisApp>) -> Vec<String> {
        h.state().session.map().layer_by_name("Cities").unwrap().dataset.fields.iter().map(|f| f.name.clone()).collect()
    }

    fn untick(h: &mut Harness<'_, RustGisApp>, field: &str) {
        h.get_by_role_and_label(Role::CheckBox, field).click();
        h.run_steps(4);
    }

    fn press(h: &mut Harness<'_, RustGisApp>, button: &str) {
        h.get_by_role_and_label(Role::Button, button).click();
        h.run_steps(4);
    }

    fn ticked(h: &Harness<'_, RustGisApp>) -> Vec<String> {
        let form = h.state().dialogs.share_fields.as_ref().unwrap();
        form.fields.layers[0].fields.iter().filter(|f| f.on).map(|f| f.name.clone()).collect()
    }

    #[test]
    fn unticked_fields_are_not_in_what_is_shared() {
        for (kind, file) in [("webMap", "map.html"), ("webLayer", "layer.zip")] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join(file);
            let mut h = opened(kind);
            let names = cities(&h);
            untick(&mut h, &names[1]);

            // No file picked: the dialog stays, with what was ticked.
            crate::dialogs::PICKED.with(|p| *p.borrow_mut() = None);
            press(&mut h, "Share…");
            assert!(h.state().dialogs.open.is_some() && !ticked(&h).contains(&names[1]));

            crate::dialogs::PICKED.with(|p| *p.borrow_mut() = Some(path.display().to_string()));
            press(&mut h, "Share…");
            let end = std::time::Instant::now() + std::time::Duration::from_secs(60);
            while h.state().session.project.shared.is_empty() {
                assert!(std::time::Instant::now() < end, "never shared: {:?}", h.state().dialogs.error);
                h.run_steps(1);
                std::thread::sleep(std::time::Duration::from_millis(5)); // test-wait: polling for the background share
            }
            assert_eq!(h.state().dialogs.open, None);
            let listed = h.state_mut().run("share.jobs", json!({})).unwrap()["items"][0]["fields"].clone();
            let listed = if kind == "webMap" { listed[0]["fields"].clone() } else { listed };
            let kept: Vec<&String> = names.iter().filter(|n| **n != names[1]).collect();
            assert_eq!(listed, json!(kept), "{kind}");

            // Either dialog starts from what was last left out of the layer.
            h.state_mut().run("ui.share", json!({"kind": "webMap"})).unwrap();
            h.run_steps(4);
            assert_eq!(ticked(&h).iter().collect::<Vec<_>>(), kept);
        }
    }

    #[test]
    fn ticks_hold_while_the_file_is_picked() {
        let mut h = opened("webMap");
        let all = cities(&h);
        for picking in [true, false] {
            h.state_mut().dialogs.export_picking = picking;
            h.run_steps(2);
            untick(&mut h, &all[1]);
            assert_eq!(ticked(&h) == all, picking);
            press(&mut h, "None");
            assert_eq!(ticked(&h).is_empty(), !picking);
        }
    }

    #[test]
    fn a_dialog_that_cant_open_leaves_the_one_that_is() {
        use rustgis_engine::data::raster::{ColorHint, Crs, GeoTransform, Raster};
        use rustgis_engine::map::RasterLayer;
        let mut app = RustGisApp::with_sample();
        let gt = GeoTransform { origin_x: 0.0, origin_y: 1.0, pixel_width: 1.0, pixel_height: -1.0 };
        let dem = Raster::new("dem", 1, 1, vec![vec![1.0]], gt, Crs::LonLat, None, ColorHint::Gray, "Float32").unwrap();
        app.session.active_layer = Some(app.session.map_mut().add_raster("dem", RasterLayer::from_path(dem, "dem.tif")));
        app.run("ui.dialog", json!({"name": "bookmark"})).unwrap();
        app.dialogs.text = "Draft".into();
        assert!(app.run("ui.share", json!({"kind": "webLayer"})).unwrap_err().contains("not rasters"));
        assert_eq!((app.dialogs.open, app.dialogs.text.as_str()), (Some("bookmark"), "Draft"));
    }

    #[test]
    fn what_was_ticked_follows_the_map() {
        let mut h = opened("webMap");
        let first = cities(&h)[0].clone();
        untick(&mut h, &first);
        h.state_mut().run("edit.addField", json!({"layer": "Cities", "name": "secret", "type": "text"})).unwrap();
        h.run_steps(4);
        let kept = ticked(&h);
        assert!(!kept.is_empty() && !kept.contains(&"secret".to_string()) && !kept.contains(&first), "{kept:?}");

        // Hidden for a while, it keeps what was unticked.
        for on in [false, true] {
            h.state_mut().run("layer.visibility", json!({"layer": "Cities", "visible": on})).unwrap();
            h.run_steps(4);
        }
        assert_eq!(ticked(&h), kept);
    }

    #[test]
    fn what_was_ticked_for_a_layer_hidden_since_holds_once_it_is_shown() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("map.html");
        let mut h = opened("webMap");
        let first = cities(&h)[0].clone();
        untick(&mut h, &first);
        h.state_mut().run("layer.visibility", json!({"layer": "Cities", "visible": false})).unwrap();
        h.run_steps(4);
        crate::dialogs::PICKED.with(|p| *p.borrow_mut() = Some(path.display().to_string()));
        press(&mut h, "Share…");
        let end = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while h.state().session.project.shared.is_empty() {
            assert!(std::time::Instant::now() < end, "never shared: {:?}", h.state().dialogs.error);
            h.run_steps(1);
            std::thread::sleep(std::time::Duration::from_millis(5)); // test-wait: polling for the background share
        }
        h.state_mut().run("layer.visibility", json!({"layer": "Cities", "visible": true})).unwrap();
        h.state_mut().run("ui.share", json!({"kind": "webMap"})).unwrap();
        h.run_steps(4);
        let kept = ticked(&h);
        assert!(!kept.is_empty() && !kept.contains(&first), "{kept:?}");
    }

    #[test]
    fn a_refused_download_keeps_the_dialog() {
        for works in [false, true] {
            let mut h = opened("webLayer");
            let first = cities(&h)[0].clone();
            untick(&mut h, &first);
            let download = move |_: &str, _| if works { Ok(()) } else { Err("the browser refused it".to_string()) };
            h.state_mut().services.download = Some(Box::new(download));
            h.run_steps(2);
            press(&mut h, "Download");
            assert_eq!(h.state().dialogs.open.is_none(), works);
            if works {
                // The next one starts from it, as on the desktop.
                h.state_mut().run("ui.share", json!({"kind": "webMap"})).unwrap();
            }
            assert!(!ticked(&h).contains(&first));
        }
    }
}
