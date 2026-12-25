//! NetCDF files of every kind as one model: dimensions, variables, attributes, groups and types.
//!
//! [`File::open`] reads a classic file's header, or finds the model in an HDF5 file by NetCDF-4's
//! conventions: dimensions are dimension scales, and what NetCDF keeps for itself is left out as
//! NetCDF's own tools leave it out. An HDF5 file from another program opens too, with a made-up
//! dimension for each size. HDF4 files, such as those of NASA's MODIS, are put in the same form.
//! [`File::plan`] says which bytes a window needs, and [`File::read`]
//! reads it.

use std::ops::Range;

pub mod cf;
mod enhanced;
mod values;

pub use crate::hdf5::{Files, Selection, Value};
pub use values::{Type, Values};

use crate::classic::{self, check_selection};
use crate::filters::Filter;
use crate::{Control, Error, Result, Source, format_error, hdf4, hdf5};

/// How a file is stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    /// Classic, with 32-bit offsets (CDF-1).
    Classic,
    /// Classic, with 64-bit offsets (CDF-2).
    Offset64,
    /// Classic, with 64-bit sizes and more types (CDF-5).
    Data64,
    /// HDF5.
    NetCdf4,
    /// HDF5, kept to what classic files can hold.
    NetCdf4Classic,
    /// HDF4, which isn't NetCDF but fits its model.
    Hdf4,
}

impl Format {
    /// The name NetCDF's `ncdump -k` gives it.
    pub fn name(self) -> &'static str {
        match self {
            Self::Classic => "classic",
            Self::Offset64 => "64-bit offset",
            Self::Data64 => "cdf5",
            Self::NetCdf4 => "netCDF-4",
            Self::NetCdf4Classic => "netCDF-4 classic model",
            Self::Hdf4 => "HDF4",
        }
    }
}

/// An open file: its description, with none of the values. It can be shared between threads.
#[derive(Debug, Clone)]
pub struct File {
    pub format: Format,
    /// The first is the root; the others come after the group they are in.
    pub groups: Vec<Group>,
    pub dimensions: Vec<Dimension>,
    pub variables: Vec<Variable>,
    pub types: Vec<UserType>,
    /// What was left out, assumed or looks wrong.
    pub notes: Vec<String>,
    /// The program that made a NetCDF-4 file, as it says in `_NCProperties`.
    pub properties: Option<String>,
    store: Store,
}

#[derive(Debug, Clone)]
enum Store {
    Classic(classic::File),
    /// The dataset of each variable.
    Hdf5(Vec<hdf5::Dataset>),
    Hdf4(hdf4::Store),
}

/// A group, with indexes into the file's lists of what is right inside it.
#[derive(Debug, Clone, Default)]
pub struct Group {
    /// `/` for the root.
    pub name: String,
    /// The path from the root, such as `/a/b`; `/` for the root.
    pub path: String,
    pub parent: Option<usize>,
    pub groups: Vec<usize>,
    pub dimensions: Vec<usize>,
    pub variables: Vec<usize>,
    pub types: Vec<usize>,
    pub attributes: Vec<Attribute>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dimension {
    pub name: String,
    /// The size now, for an unlimited one.
    pub len: u64,
    /// Whether it can still grow.
    pub unlimited: bool,
    /// The group it is defined in; groups inside that one can use it too.
    pub group: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Attribute {
    pub name: String,
    pub values: Values,
    /// The type of the values.
    pub datatype: Type,
}

#[derive(Debug, Clone)]
pub struct Variable {
    pub name: String,
    /// The path from the root, such as `a/temperature`; the name alone for the root's own.
    pub path: String,
    pub group: usize,
    /// Indexes into [`File::dimensions`].
    pub dimensions: Vec<usize>,
    /// The size along each dimension.
    pub shape: Vec<u64>,
    pub datatype: Type,
    pub attributes: Vec<Attribute>,
    /// The shape of the pieces it is stored in, when it is.
    pub chunk_shape: Option<Vec<u64>>,
    /// How the pieces are compressed; empty when they aren't.
    pub filters: Vec<Filter>,
    /// Whether NetCDF's own library leaves the variable out, for a type it doesn't know. HDF5
    /// files from other programs have these.
    pub foreign: bool,
    /// The other file it is in, when a link leads there. Reading it takes [`File::read_with`].
    pub file: Option<String>,
}

/// A type the file defines.
#[derive(Debug, Clone, PartialEq)]
pub struct UserType {
    pub name: String,
    pub group: usize,
    pub kind: UserKind,
    /// Whether the file gives it the name; if not, only the variables that use it say what it is.
    pub named: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum UserKind {
    Compound(Vec<Member>),
    /// Names for integers.
    Enum {
        base: Type,
        members: Vec<(String, i128)>,
    },
    /// A list of its own length for every value.
    Vlen(Type),
    /// Bytes with no meaning the file tells.
    Opaque(usize),
}

/// A part of a compound type.
#[derive(Debug, Clone, PartialEq)]
pub struct Member {
    pub name: String,
    pub datatype: Type,
    /// The shape of an array; empty for one value.
    pub shape: Vec<u32>,
}

impl Variable {
    pub fn attribute(&self, name: &str) -> Option<&Values> {
        find(&self.attributes, name)
    }
}

impl Group {
    pub fn attribute(&self, name: &str) -> Option<&Values> {
        find(&self.attributes, name)
    }
}

fn find<'a>(attributes: &'a [Attribute], name: &str) -> Option<&'a Values> {
    attributes.iter().find(|a| a.name == name).map(|a| &a.values)
}

impl Variable {
    /// Where its values are: in the file itself, or in the one that [`file`](Self::file) names.
    fn source<'a>(&self, src: &'a dyn Source, files: Option<&'a dyn Files>) -> Result<&'a dyn Source> {
        let Some(name) = &self.file else { return Ok(src) };
        let found = files.map(|files| files.open(name)).transpose()?.flatten();
        found.ok_or_else(|| Error::Unsupported(format!("the variable's values are in \"{name}\", which isn't there")))
    }
}

impl File {
    /// Whether a file starting with `bytes` may be one this reads. An HDF5 file can have its
    /// signature further on.
    pub fn is_netcdf(bytes: &[u8]) -> bool {
        classic::File::is_classic(bytes) || hdf4::is_hdf4(bytes) || hdf5::File::is_hdf5(bytes)
    }

    pub fn open(src: &dyn Source) -> Result<Self> {
        Self::open_with(src, None)
    }

    /// Opens a file that may have parts in others: a virtual dataset can be as long as they make
    /// it, and links may lead there. Without `files`, such links are left out, with a note.
    pub fn open_with(src: &dyn Source, files: Option<&dyn Files>) -> Result<Self> {
        let head = classic::read_up_to(src, 4)?;
        if classic::File::is_classic(&head) {
            return Ok(Self::from_classic(classic::File::open(src)?));
        }
        if hdf4::is_hdf4(&head) {
            return Ok(Self::from_hdf4(hdf4::open(src)?));
        }
        drop(head);
        enhanced::open(src, files)
    }

    fn from_hdf4(model: hdf4::Model) -> Self {
        let hdf4::Model { groups, dimensions, variables, notes, store } = model;
        let types = Vec::new();
        Self { format: Format::Hdf4, groups, dimensions, variables, types, notes, properties: None, store: Store::Hdf4(store) }
    }

    fn from_classic(file: classic::File) -> Self {
        let attributes = |list: &[classic::Attribute]| {
            list.iter().map(|a| Attribute { name: a.name.clone(), datatype: a.datatype, values: a.values.clone() }).collect::<Vec<_>>()
        };
        let root = Group {
            name: "/".into(),
            path: "/".into(),
            dimensions: (0..file.dimensions.len()).collect(),
            variables: (0..file.variables.len()).collect(),
            attributes: attributes(&file.attributes),
            ..Group::default()
        };
        let dimensions = file.dimensions.iter().map(|d| Dimension { name: d.name.clone(), len: d.len, unlimited: d.is_record, group: 0 });
        let variables = file.variables.iter().map(|v| Variable {
            name: v.name.clone(),
            path: v.name.clone(),
            group: 0,
            dimensions: v.dimensions.clone(),
            shape: v.shape.clone(),
            datatype: v.datatype,
            attributes: attributes(&v.attributes),
            chunk_shape: None,
            filters: Vec::new(),
            foreign: false,
            file: None,
        });
        Self {
            format: match file.version {
                classic::Version::Cdf1 => Format::Classic,
                classic::Version::Cdf2 => Format::Offset64,
                classic::Version::Cdf5 => Format::Data64,
            },
            groups: vec![root],
            dimensions: dimensions.collect(),
            variables: variables.collect(),
            types: Vec::new(),
            notes: file.notes.clone(),
            properties: None,
            store: Store::Classic(file),
        }
    }

    /// The root group's attributes, those of the whole file.
    pub fn attributes(&self) -> &[Attribute] {
        self.groups.first().map_or(&[], |root| &root.attributes)
    }

    /// The index of the variable at a path such as `a/temperature`, with or without a `/` in
    /// front.
    pub fn find_variable(&self, path: &str) -> Option<usize> {
        let path = path.trim_start_matches('/');
        self.variables.iter().position(|v| v.path == path)
    }

    /// The variable that a name used in `group` means: one in the group, or in the nearest group
    /// around it.
    pub fn resolve(&self, group: usize, name: &str) -> Option<usize> {
        if name.starts_with('/') {
            return self.find_variable(name);
        }
        let mut at = Some(group);
        // Parents come before their groups, so this ends.
        while let Some(group) = at.and_then(|g| self.groups.get(g)) {
            let path = if group.path == "/" { name.to_owned() } else { format!("{}/{name}", group.path) };
            if let Some(found) = self.find_variable(&path) {
                return Some(found);
            }
            at = group.parent;
        }
        None
    }

    fn variable(&self, index: usize) -> Result<&Variable> {
        self.variables.get(index).ok_or_else(|| Error::Format(format!("the file has no variable {index}")))
    }

    /// The bytes a window of a variable needs from the file, or from [`Variable::file`] where that
    /// says so: `src` is then that file. A chunk nobody wrote isn't there.
    pub fn plan(&self, src: &dyn Source, variable: usize, selection: &Selection) -> Result<Vec<Range<u64>>> {
        match &self.store {
            Store::Classic(file) => file.plan(variable, selection),
            Store::Hdf4(store) => {
                check_selection(selection, &self.variable(variable)?.shape)?;
                store.plan(src, variable, selection)
            }
            Store::Hdf5(datasets) => {
                check_selection(selection, &self.variable(variable)?.shape)?;
                let Some(dataset) = datasets.get(variable) else {
                    return format_error(format!("the file has no variable {variable}"));
                };
                let chunks = dataset.plan(src, &enhanced::written(dataset, selection))?;
                Ok(chunks.into_iter().map(|c| c.range).collect())
            }
        }
    }

    /// Reads a window of a variable. Values nobody wrote are the variable's fill value.
    pub fn read(&self, src: &dyn Source, variable: usize, selection: &Selection, control: &Control<'_>) -> Result<Values> {
        self.read_with(src, None, variable, selection, control).map(|(values, _)| values)
    }

    /// [`read`](Self::read), with the values that virtual datasets keep in other files taken from
    /// `files`. Also gives what was assumed about the values, to show with them: parts whose file
    /// is missing, or text that isn't UTF-8. Mostly nothing.
    pub fn read_with(
        &self,
        src: &dyn Source,
        files: Option<&dyn Files>,
        variable: usize,
        selection: &Selection,
        control: &Control<'_>,
    ) -> Result<(Values, Vec<String>)> {
        match &self.store {
            Store::Classic(file) => {
                let (values, absent) = file.read(src, variable, selection, control)?;
                let note = (absent > 0).then(|| format!("{absent} values are 0 because the file ends before them"));
                Ok((values, note.into_iter().collect()))
            }
            Store::Hdf4(store) => {
                let description = self.variable(variable)?;
                check_selection(selection, &description.shape)?;
                let src = description.source(src, files)?;
                Ok((store.read(src, variable, description.datatype, selection, control)?, Vec::new()))
            }
            Store::Hdf5(datasets) => {
                let description = self.variable(variable)?;
                check_selection(selection, &description.shape)?;
                let Some(dataset) = datasets.get(variable) else {
                    return format_error(format!("the file has no variable {variable}"));
                };
                let src = description.source(src, files)?;
                enhanced::read((src, files), description, dataset, selection, control)
            }
        }
    }

    /// The HDF5 dataset behind a variable; none in a classic or HDF4 file.
    pub fn dataset(&self, variable: usize) -> Option<&hdf5::Dataset> {
        match &self.store {
            Store::Classic(_) | Store::Hdf4(_) => None,
            Store::Hdf5(datasets) => datasets.get(variable),
        }
    }
}

#[cfg(test)]
mod tests;
