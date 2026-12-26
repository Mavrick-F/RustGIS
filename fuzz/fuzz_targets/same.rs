//! HDF4 files read whole and a range at a time: the results have to be the same.
use super::hdf::hdf5::Selection;
use super::hdf::netcdf::File;
use super::hdf::{Control, eos};
use super::remote::Remote;

pub fn same(data: &Vec<u8>, listens: bool, most: usize) {
    let shown = |f: &File| format!("{:?} {:?} {:?} {:?}", f.variables, f.groups, f.dimensions, f.notes);
    let plain = File::open(data);
    let far = Remote::new(data, listens);
    let opened = far.run(most, || File::open(&far));
    let Some(opened) = opened else { return };
    let (plain, opened) = match (plain, opened) {
        (Ok(a), Ok(b)) => (a, b),
        (a, b) => {
            assert_eq!(a.err(), b.err(), "opening gives another error");
            return;
        }
    };
    assert_eq!(shown(&plain), shown(&opened), "another file");
    let control = Control { max_bytes: 1 << 21, ..Control::default() };
    for (i, variable) in plain.variables.iter().enumerate().take(12) {
        let start: Vec<u64> = variable.shape.iter().map(|n| n / 3).collect();
        let count = variable.shape.iter().zip(&start).map(|(n, s)| (n - s).min(5)).collect();
        let window = Selection::new(start, count);
        let a = plain.read(data, i, &window, &control);
        let Some(b) = far.run(most, || opened.read(&far, i, &window, &control)) else { continue };
        // NaN isn't equal to itself.
        assert_eq!(format!("{a:?}"), format!("{b:?}"), "other values in {i}");
    }
    let a = eos::Eos::read(data, &plain);
    if let Some(b) = far.run(most, || eos::Eos::read(&far, &opened)) {
        assert_eq!(format!("{a:?}"), format!("{b:?}"), "other metadata");
    }
}
