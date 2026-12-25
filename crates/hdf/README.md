# rustgis-hdf

HDF5, NetCDF-4 and classic NetCDF files, read in place from the byte ranges the caller holds.

## HDF5

`hdf5::File` reads the format of versions 0 to 3 of the superblock, written by any release of the
library, from the [HDF5 File Format Specification](https://support.hdfgroup.org/documentation/hdf5/latest/_f_m_t3.html).
It does no I/O of its own:

```rust
use rustgis_hdf::{Control, Error, LocalFile, hdf5::{File, Selection}};

let src = LocalFile::open(path)?;             // or any `Source`, such as ranges fetched so far
let file = File::open(&src)?;
let dataset = file.object(&src, "/science/temperature")?.dataset(&src)?;
let window = Selection::new(vec![0, 100, 200], vec![1, 256, 256]);
for chunk in dataset.plan(&src, &window)? {   // the exact bytes the window needs
    println!("{:?} holds the elements from {:?}", chunk.range, chunk.origin);
}
let values = dataset.read(&src, &window, &Control::default())?.to_f64()?;
```

- A call that needs bytes the source doesn't hold fails with `Error::Missing`: fetch at least that
  range, then call again. `Source::prepare` names all the ranges of a step, to fetch them at once.
- Only the parts of a chunk index that the window needs are read. `Dataset::chunk_at` finds one
  chunk, and `Dataset::decode_chunk` decodes it from its bytes alone.
- `File`, `Dataset` and `Values` can be shared between threads. `Control::threads` decodes chunks
  on several, with the same output.
- `File::notes`, `Dataset::notes` and `Values::notes` say what was assumed. Show them.
- Virtual datasets and external storage read other files through `Dataset::read_with`. Without
  them, values in other files are an error that names the files.

Not read: the parts of family and multi-file storage as one file, references
in a compound in a list, and the filters `filters::supported` refuses.

### Checking against h5dump

`examples/h5dump_like.rs` prints everything in a file as JSON, and writes each dataset's elements
to a file:

```sh
cargo run --release -p rustgis-hdf --example h5dump_like -- file.h5 --out ours --values 1000 > ours.json
h5dump -d /path -b LE -o theirs.bin file.h5
cmp ours/0.bin theirs.bin
```

- `--out DIR` writes `N.bin`, the elements as the file's type stores them, which each dataset in
  the JSON names as `data`. Where little-endian machines hold them otherwise there is also
  `N.le.bin`, named as `data_le`: compare that with `h5dump -b LE` when there is one.
- `--values MAX` also prints the values of datasets of up to `MAX` elements. Attributes always are.
- `--threads N` decodes on several threads.
- `--sibling FILE`, any number of times, gives a file that virtual datasets or external storage
  may name.
- It exits with 2 when some part couldn't be read; each such part has an `error`.

`examples/hdf_speed.rs` times whole reads: `hdf_speed FILE REPEATS THREADS PATH...`.

### Test files

`tests/data` holds small files made by `make_fixtures.c` (libhdf5 1.10.10) and `make_fixtures.py`
(h5py 3.16), which also writes down in the `.tsv` files what HDF5's own library reads in them.
`tests/hdf5.rs` compares every dataset with that, any window with the whole, and what a read
fetches with its plan, and reads damaged copies. `HDF_ROUNDS=50` makes it damage 50 times as many.

### Why not a published crate

Measured in December 2026 on nine NOAA, NASA and climate-model files (224 datasets without
variable-length values), one thread, seconds to read them all, one run on a busy machine:

| | hdf5-reader 0.13.1 | hdf5-pure 0.49.0-rc.1 |
|---|---|---|
| Datasets identical to libhdf5 | 224 of 224 | 224 of 224 |
| ABI L2 full disk, 353 MB | 1.66 | 1.38 |
| VIIRS geolocation, 169 MB | 0.66 | 0.36 |
| VIIRS band, 49 MB | 0.32 | 0.20 |
| ABI L1b, 45 MB | 0.24 | 0.09 |
| Lines of Rust | 33,500 | about 430,000 in 11 crates |
| Lines with `unsafe` | about 55 | about 15 |
| Reads ranges | yes | yes |
| Virtual datasets | no | no |
| Licence | MIT or Apache-2.0 | MIT or Apache-2.0 |

Both are correct on ordinary files. hdf5-pure also lacks SZIP, which NASA's files use, and region
references. Neither gives the exact ranges of a window together with a way to decode one chunk from
its bytes, which the map's chunk cache needs. netcdf-reader 0.13.1 is built on hdf5-reader and
wasn't run; none of the three was tried in the browser.

## NetCDF

`netcdf::File` reads classic NetCDF (CDF-1, CDF-2 and CDF-5) and NetCDF-4, and any other HDF5 file
as NetCDF's own library would show it: groups, dimensions, variables, attributes and types.

```rust
use rustgis_hdf::{Control, hdf5::Selection, netcdf::{File, cf}};

let file = File::open(&bytes)?;               // any `Source`: a slice, or ranges fetched so far
let i = file.find_variable("group/temperature").ok_or("no such variable")?;
let window = Selection::new(vec![0, 100, 200], vec![1, 256, 256]);
let stored = file.read(&bytes, i, &window, &Control::default())?;
let kelvin = cf::Packing::of(&file.variables[i]).unpack(&stored);   // NaN where there is no value
```

- `File::notes` says what was left out or assumed. Show it.
- `File::plan` gives the byte ranges a read needs. When the source doesn't hold them, a call fails
  with `Error::Missing`: fetch, then call again.
- Virtual datasets, external storage and links lead to other files. `File::open_with` and
  `File::read_with` take them through the `Files` trait; `read_with` also gives notes about the
  values read. A variable behind a link names its file in `Variable::file`.
- Values a classic file ends before read as 0, as in NetCDF's library, and a note counts them.
- `netcdf::cf` reads what the Climate and Forecast conventions say: packed, missing and unsigned
  values, which variables are coordinates and what they measure, map projections, flags, and dates
  in all six calendars.
- A dataset with no named dimensions gets `phony_dim_0`, `phony_dim_1` and so on, numbered as
  NetCDF's library numbers them. Variables of a type that library can't show have `foreign` set.

### Checking against ncdump

`examples/ncdump_like.rs` prints a file as `ncdump` 4.9.2 does, byte for byte:

```sh
cargo run --release -p rustgis-hdf --example ncdump_like -- -p 9,17 file.nc > ours.cdl
ncdump -p 9,17 file.nc > theirs.cdl
diff ours.cdl theirs.cdl
```

It takes `-h`, `-p`, `-v` and `-n`, which mean what they do for `ncdump`; notes go to standard
error. Files that the one given leads to are looked up from its folder. Known differences:

- text of a fixed length over 1 inside a compound or a list, which `ncdump` takes for single
  characters;
- names that aren't UTF-8, which are shown as Latin-1.
