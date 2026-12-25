//! ArcGIS documents: Pro's projects, maps, layer files and layouts (JSON, XML or the archive of an
//! `.aprx`), web maps and services' layers, and styles (`.stylx`), whose items are read too.
//!
//! Run so far without coverage guidance only (see `README.md`).
#![no_main]

use libfuzzer_sys::fuzz_target;
use rustgis_map::cim::{self, Report, stylx};

fuzz_target!(|data: &[u8]| {
    let mut images = |_: &str, _: Option<&rustgis_map::qgis::SvgColours>| Err(("", false));
    let mut report = Report::default();
    if stylx::is_style(data) {
        if let Ok((items, _)) = stylx::items(data, |_| true) {
            let mut ctx = cim::Ctx::new("", &mut images, &mut report);
            for item in items.iter().take(200) {
                let _ = (item.style(&mut ctx), item.ramp(&mut ctx));
            }
        }
        return;
    }
    let _ = cim::read_projects(data, "", &mut images, &mut report);
});
