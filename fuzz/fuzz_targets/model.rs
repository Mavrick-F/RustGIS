//! What the NetCDF and HDF4 targets do with an open file.
use rustgis_hdf::hdf5::Selection;
use rustgis_hdf::netcdf::{File, Files, cf};
use rustgis_hdf::{Control, Result, Source, eos};

/// Every other file that the input names is the input.
struct Same(Vec<u8>);

impl Files for Same {
    fn open(&self, _: &str) -> Result<Option<&dyn Source>> {
        Ok(Some(&self.0))
    }
}

pub fn look(data: &[u8]) {
    let data = data.to_vec();
    let files = Same(data.clone());
    let Ok(file) = File::open_with(&data, Some(&files)) else { return };
    let control = Control { max_bytes: 1 << 22, ..Control::default() };
    for (i, variable) in file.variables.iter().enumerate().take(64) {
        let shape = &variable.shape;
        let start: Vec<u64> = shape.iter().map(|n| n / 2).collect();
        let count = shape.iter().map(|n| (n - n / 2).min(3)).collect();
        let mut stepped = Selection::new(vec![0; shape.len()], shape.iter().map(|&n| n.min(9).div_ceil(2)).collect());
        stepped.step = vec![2; shape.len()];
        let packing = cf::Packing::of(variable);
        let _ = (cf::flags(variable), cf::axis(variable));
        let _ = (cf::coordinates(&file, i), cf::bounds(&file, i), cf::grid_mappings(&file, i));
        let time = cf::Time::of(variable);
        for selection in [Selection::new(start, count), stepped] {
            let _ = file.plan(&data, i, &selection);
            let Ok((values, _)) = file.read_with(&data, Some(&files), i, &selection, &control) else { continue };
            let wanted = selection.count.iter().product::<u64>();
            assert_eq!(values.len() as u64, wanted, "a read of another length than asked for");
            let numbers = packing.unpack(&values).unwrap_or_default();
            let _ = cf::even_spacing(&numbers);
            if let Some(time) = &time {
                for &n in numbers.iter().take(20) {
                    let _ = time.date(n).map(|date| (time.value(&date), date.to_string()));
                }
            }
        }
    }
    for d in 0..file.dimensions.len().min(64) {
        let _ = cf::coordinate_variable(&file, d);
    }
    if let Ok(Some(eos)) = eos::Eos::read(&data, &file) {
        for grid in &eos.grids {
            let _ = grid.geo_transform();
        }
        for i in 0..file.variables.len().min(64) {
            let _ = (eos.grid_of(&file, i).is_some(), eos.swath_of(&file, i).is_some());
        }
    }
}
