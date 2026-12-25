//! HDF5 files, from the HDF5 File Format Specification version 3.
//!
//! [`File::open`] reads the superblock; [`File::object`] finds an [`Object`] by its path, and a
//! dataset's [`Dataset`] says which chunks a [`Selection`] needs ([`Dataset::plan`]) and reads
//! them ([`Dataset::read`]). Every call takes the [`Source`](crate::Source) again and holds none
//! of its bytes, so a call that fails with [`Error::Missing`](crate::Error::Missing) is repeated
//! once the bytes are there.

mod btree1;
mod btree2;
mod bytes;
mod chunks;
mod convert;
mod dataset;
mod datatype;
mod file;
mod fractal;
mod header;
mod heap;
mod object;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod parallel;
mod region;
mod space;
mod values;
mod virtual_data;

pub use convert::Order;
pub use dataset::{Chunk, Dataset, ExternalFile, Fill, FillTime, Layout, Selection};
pub use datatype::{Charset, Class, Datatype, FloatLayout, Member, Normalization, ReferenceKind, StringPad};
pub use file::File;
pub use object::{Attribute, Kind, Link, Object, Target};
pub use region::{Along, Region};
pub use space::Dataspace;
pub use values::{Value, Values};
pub use virtual_data::{Files, Mapping};
