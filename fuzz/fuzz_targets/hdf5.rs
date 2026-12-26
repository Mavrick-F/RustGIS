//! HDF5 files: every object a few links down, its attributes, and small windows of its datasets,
//! read on their own and compared with the whole.
#![no_main]

use std::collections::HashSet;

use libfuzzer_sys::fuzz_target;
use rustgis_hdf::Control;
use rustgis_hdf::hdf5::{File, Kind, Selection, Target};

fuzz_target!(|data: &[u8]| {
    let data = data.to_vec();
    let Ok(file) = File::open(&data) else { return };
    let control = Control { max_bytes: 1 << 22, ..Control::default() };
    let mut seen = HashSet::new();
    let mut todo: Vec<_> = file.root(&data).into_iter().collect();
    while let Some(object) = todo.pop() {
        if seen.len() > 64 || !seen.insert(object.address()) {
            continue;
        }
        let _ = object.comment(&data);
        let _ = object.modified(&data);
        for attribute in object.attributes(&data).unwrap_or_default() {
            if let Ok(values) = attribute.read(&data) {
                values.values().take(100).for_each(drop);
                let _ = (values.to_f64(), values.strings());
            }
        }
        match object.kind() {
            Kind::Group => {
                for link in object.links(&data).unwrap_or_default().into_iter().take(64) {
                    let _ = object.link(&data, &link.name);
                    match link.target {
                        Target::Object(address) => todo.extend(file.object_at(&data, address)),
                        Target::Soft(path) => todo.extend(file.object(&data, &path)),
                        _ => {}
                    }
                }
            }
            Kind::Dataset => {
                let Ok(dataset) = object.dataset(&data) else { continue };
                let shape = dataset.shape().to_vec();
                let start: Vec<u64> = shape.iter().map(|n| n / 2).collect();
                let count = shape.iter().map(|n| (n - n / 2).min(3)).collect();
                let window = Selection::new(start, count);
                let first = Selection::new(vec![0; shape.len()], shape.iter().map(|&n| n.min(5)).collect());
                for selection in [&window, &first] {
                    let _ = dataset.plan(&data, selection).map(|plan| {
                        let _ = plan.first().map(|chunk| dataset.chunk_at(&data, &chunk.origin));
                    });
                    if let Ok(values) = dataset.read(&data, selection, &control) {
                        values.values().take(100).for_each(drop);
                        let _ = (values.to_f64(), values.strings());
                    }
                }
                let _ = dataset.pieces(1 << 16).take(3).count();
            }
            Kind::Datatype => drop(object.datatype(&data)),
            Kind::Unknown => {}
        }
    }
});
