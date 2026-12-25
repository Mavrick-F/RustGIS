//! Times reading whole datasets, file opened anew each time: `hdf_speed FILE REPEATS THREADS PATH...`.
//! Prints the milliseconds of each run by the clock.

use std::path::Path;
use std::time::Instant;

use rustgis_hdf::hdf5::{File, Selection};
use rustgis_hdf::{Control, LocalFile};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [path, repeats, threads, datasets @ ..] = args.as_slice() else {
        return Err("usage: hdf_speed FILE REPEATS THREADS PATH...".into());
    };
    let control = Control { threads: threads.parse()?, ..Control::default() };
    for _ in 0..repeats.parse::<usize>()? {
        let start = Instant::now();
        let src = LocalFile::open(Path::new(path))?;
        let file = File::open(&src)?;
        for name in datasets {
            let dataset = file.object(&src, name)?.dataset(&src)?;
            let values = dataset.read(&src, &Selection::all(dataset.shape()), &control)?;
            std::hint::black_box(values.bytes());
        }
        print!("{:.2} ", start.elapsed().as_secs_f64() * 1000.0);
    }
    println!();
    Ok(())
}
