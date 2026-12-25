# rustgis-hdf

HDF5, NetCDF-4 and classic NetCDF files, read in place from the byte ranges the caller holds.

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
error. A text that was never set inside a compound value prints as `""` where `ncdump` has `NIL`.
