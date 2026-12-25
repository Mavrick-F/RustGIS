//! NetCDF-4: the model found in an HDF5 file, by the conventions NetCDF writes it with and its
//! rules for HDF5 files from other programs.

use std::collections::HashMap;

use super::{Attribute, Dimension, File, Format, Group, Member, Store, Type, UserKind, UserType, Values, Variable};
use crate::hdf5::{self, Class, Dataset, Datatype, Files, Kind, Object, Order, Selection, Target, Value};
use crate::{Control, Error, Result, Source, format_error};

const MAX_DEPTH: usize = 64;
/// About how many bytes of a variable are read before they are made into numbers.
const PIECE: u64 = 64 << 20;
/// The most objects a file's groups may name, which bounds what links that go round add up to.
const MAX_OBJECTS: usize = 1 << 20;
/// About what an object's header takes, for asking for many at once.
const HEADER_LEN: u64 = 512;
/// The name of a dimension that has no variable starts with this in the scale's `NAME`.
const ONLY_DIMENSION: &str = "This is a netCDF dimension but not a netCDF variable";
/// In front of the name of a variable that has a dimension's name but isn't its coordinate.
const NOT_COORDINATE: &str = "_nc4_non_coord_";

const LATIN1: &str = "names that aren't UTF-8 read as Latin-1";

/// Attributes NetCDF keeps for itself.
const HIDDEN: &[&str] =
    &["CLASS", "DIMENSION_LIST", "NAME", "REFERENCE_LIST", "_Netcdf4Coordinates", "_Netcdf4Dimid", "_NCProperties", "_nc3_strict"];

/// A dataset, before its dimensions are known.
struct Found {
    group: usize,
    name: String,
    address: u64,
    dataset: Dataset,
    attributes: Vec<hdf5::Attribute>,
    /// Whether it is a dimension scale, and whether it is only that.
    is_scale: bool,
    only_dimension: bool,
    /// The dimension it is the scale of.
    scale_of: Option<usize>,
    /// How many of the file's types were read before it.
    types_before: usize,
}

/// A dimension with NetCDF's number for it.
struct Numbered {
    id: u64,
    dimension: Dimension,
}

struct Reader<'a> {
    src: &'a dyn Source,
    files: Option<&'a dyn Files>,
    file: hdf5::File,
    groups: Vec<Group>,
    types: Vec<(UserType, Datatype)>,
    found: Vec<Found>,
    /// Those of each group, read once all types are known. In the order of `groups`.
    group_attributes: Vec<Vec<hdf5::Attribute>>,
    dimensions: Vec<Numbered>,
    notes: Notes,
    objects: usize,
}

/// Things left out, counted by what they are.
#[derive(Default)]
struct Notes {
    all: Vec<String>,
    counted: Vec<(String, usize, String)>,
}

impl Notes {
    fn count(&mut self, what: &str, name: &str) {
        match self.counted.iter_mut().find(|(w, ..)| w == what) {
            Some((_, n, _)) => *n += 1,
            None => self.counted.push((what.to_owned(), 1, name.to_owned())),
        }
    }

    fn finish(mut self) -> Vec<String> {
        self.all.extend(self.counted.into_iter().map(|(what, n, first)| format!("{what}: {n}, the first is \"{first}\"")));
        self.all
    }
}

pub(super) fn open(src: &dyn Source, files: Option<&dyn Files>) -> Result<File> {
    let file = hdf5::File::open(src)?;
    let root = file.root(src)?;
    let notes = Notes { all: file.notes().to_vec(), ..Notes::default() };
    let mut reader = Reader {
        src,
        files,
        file,
        groups: Vec::new(),
        types: Vec::new(),
        found: Vec::new(),
        group_attributes: Vec::new(),
        dimensions: Vec::new(),
        notes,
        objects: 0,
    };
    reader.group(&root, "/".into(), None, &mut Vec::new())?;
    let root_attributes = root.attributes(src)?;
    let own = |name: &str| root_attributes.iter().find(|a| a.name == name);
    let format = if own("_nc3_strict").is_some() { Format::NetCdf4Classic } else { Format::NetCdf4 };
    let properties = match own("_NCProperties") {
        Some(attribute) => attribute.read(src)?.strings().ok().and_then(|mut s| s.pop()),
        None => None,
    };
    reader.scales()?;
    reader.finish(format, properties)
}

impl Reader<'_> {
    /// Reads a group and what is in it: its own datasets and types first, then its groups.
    fn group(&mut self, object: &Object, name: String, parent: Option<usize>, above: &mut Vec<u64>) -> Result<()> {
        if above.len() > MAX_DEPTH {
            return format_error("groups are nested too deeply");
        }
        let index = self.groups.len();
        let path = match parent.and_then(|p| self.groups.get(p)) {
            None => "/".to_owned(),
            Some(parent) if parent.path == "/" => format!("/{name}"),
            Some(parent) => format!("{}/{name}", parent.path),
        };
        self.groups.push(Group { name, path: path.clone(), parent, ..Group::default() });
        if let Some(parent) = parent.and_then(|p| self.groups.get_mut(p)) {
            parent.groups.push(index);
        }
        let mut links = object.links(self.src)?;
        if links.iter().all(|link| link.order.is_some()) {
            links.sort_by_key(|link| link.order);
        }
        self.objects += links.len();
        if self.objects > MAX_OBJECTS {
            return Err(Error::TooLarge(format!("the file's groups name over {MAX_OBJECTS} objects")));
        }
        let headers = links.iter().filter_map(|link| match link.target {
            Target::Object(address) => Some((address, HEADER_LEN)),
            _ => None,
        });
        let mut headers: Vec<(u64, u64)> = headers.collect();
        headers.sort_unstable();
        self.prepare(headers)?;
        let mut children = Vec::new();
        for link in links {
            if link.charset == hdf5::Charset::Latin1 {
                self.notes.count(LATIN1, &link.name);
            }
            let path = if path == "/" { link.name.clone() } else { format!("{path}/{}", link.name) };
            let child = match &link.target {
                Target::Object(address) => self.file.object_at(self.src, *address),
                Target::Soft(target) => {
                    let from_root = target.starts_with('/');
                    let whole = if from_root { target.clone() } else { format!("{}/{target}", self.path_of(index)) };
                    match self.file.object(self.src, &whole) {
                        Err(Error::Format(_) | Error::Unsupported(_)) => {
                            self.notes.count("links left out because they lead nowhere", &path);
                            continue;
                        }
                        result => result,
                    }
                }
                Target::External { .. } | Target::Other { .. } => {
                    self.notes.count("links to other files left out", &path);
                    continue;
                }
            }?;
            match child.kind() {
                Kind::Group => children.push((link.name, child)),
                Kind::Dataset => self.dataset(index, link.name, &child)?,
                Kind::Datatype => {
                    let datatype = child.datatype(self.src)?;
                    self.named_type(index, link.name, datatype);
                }
                Kind::Unknown => self.notes.count("objects of an unknown kind left out", &path),
            }
        }
        let attributes = object.attributes(self.src)?;
        self.group_attributes.push(attributes);
        above.push(object.address());
        for (name, child) in children {
            if above.contains(&child.address()) {
                self.notes.count("links back to a group around them left out", &name);
                continue;
            }
            self.group(&child, name, Some(index), above)?;
        }
        above.pop();
        Ok(())
    }

    fn path_of(&self, group: usize) -> &str {
        self.groups.get(group).map_or("/", |g| &g.path)
    }

    /// Asks for headers all at once. An address outside the file is for the read to report.
    fn prepare(&self, headers: Vec<(u64, u64)>) -> Result<()> {
        let end = self.src.len().unwrap_or(u64::MAX);
        let shared = &self.file.shared;
        let headers = headers
            .into_iter()
            .filter(|&(at, len)| shared.position(at).ok().and_then(|at| at.checked_add(len)).is_some_and(|stop| stop <= end));
        shared.prepare(self.src, headers)
    }

    fn dataset(&mut self, group: usize, name: String, object: &Object) -> Result<()> {
        let dataset = match self.files {
            Some(files) => object.dataset_with(self.src, files),
            None => object.dataset(self.src),
        }?;
        for note in dataset.notes() {
            self.notes.count(note, &name);
        }
        let attributes = object.attributes(self.src)?;
        let text = |name: &str| -> Result<Option<String>> {
            match attributes.iter().find(|a| a.name == name) {
                Some(a) => Ok(a.read(self.src)?.strings().ok().and_then(|mut s| s.pop())),
                None => Ok(None),
            }
        };
        let is_scale = text("CLASS")?.is_some_and(|c| c == "DIMENSION_SCALE");
        let only_dimension = is_scale && text("NAME")?.is_some_and(|n| n.starts_with(ONLY_DIMENSION));
        let name = name.strip_prefix(NOT_COORDINATE).map_or(name.clone(), str::to_owned);
        let types_before = self.types.len();
        self.found.push(Found {
            group,
            name,
            address: object.address(),
            dataset,
            attributes,
            is_scale,
            only_dimension,
            scale_of: None,
            types_before,
        });
        Ok(())
    }

    /// Makes a dimension of each dimension scale.
    fn scales(&mut self) -> Result<()> {
        let mut next = 0;
        for found in self.found.iter_mut().filter(|f| f.is_scale) {
            let own = found.attributes.iter().find(|a| a.name == "_Netcdf4Dimid");
            let id = match own {
                Some(a) => a.read(self.src)?.to_i128().ok().and_then(|n| u64::try_from(*n.first()?).ok()),
                None => None,
            };
            let id = id.unwrap_or(next);
            next = next.max(id.saturating_add(1));
            let dimension = Dimension {
                name: found.name.clone(),
                len: found.dataset.shape().first().copied().unwrap_or(1),
                unlimited: found.dataset.max_shape().first() == Some(&None),
                group: found.group,
            };
            found.scale_of = Some(self.dimensions.len());
            self.dimensions.push(Numbered { id, dimension });
        }
        Ok(())
    }

    fn finish(mut self, format: Format, properties: Option<String>) -> Result<File> {
        for (index, attributes) in std::mem::take(&mut self.group_attributes).into_iter().enumerate() {
            let path = self.path_of(index).trim_start_matches('/').to_owned();
            let attributes = self.attributes(attributes, index, &path)?;
            if let Some(group) = self.groups.get_mut(index) {
                group.attributes = attributes;
            }
        }
        let found = std::mem::take(&mut self.found);
        // The first name wins for a scale with several.
        let by_address: HashMap<u64, usize> = found.iter().rev().filter_map(|f| Some((f.address, f.scale_of?))).collect();
        let by_id: HashMap<u64, usize> = self.dimensions.iter().enumerate().map(|(i, d)| (d.id, i)).collect();
        let mut variables: Vec<(Variable, Found)> = Vec::new();
        let mut places: Vec<Vec<Option<usize>>> = Vec::new();
        for f in found.into_iter().filter(|f| !f.only_dimension) {
            let group = f.group;
            let path = match self.path_of(group) {
                "/" => f.name.clone(),
                path => format!("{}/{}", path.trim_start_matches('/'), f.name),
            };
            let Some((datatype, foreign)) = self.datatype(f.dataset.datatype(), group, Some(f.types_before), &path) else {
                self.notes.count("variables of a type NetCDF has no form for left out", &path);
                continue;
            };
            if *f.dataset.dataspace() == hdf5::Dataspace::Null {
                self.notes.count("variables with no values or shape left out", &path);
                continue;
            }
            places.push(self.named_dimensions(&f, &by_address, &by_id, &path)?);
            let attributes = self.attributes(f.attributes.clone(), group, &path)?;
            let variable = Variable {
                name: f.name.clone(),
                path,
                group,
                dimensions: Vec::new(),
                shape: f.dataset.shape().to_vec(),
                datatype,
                attributes,
                chunk_shape: f.dataset.chunk_shape().map(<[u64]>::to_vec),
                filters: f.dataset.filters().to_vec(),
                foreign,
            };
            variables.push((variable, f));
        }
        self.make_up_dimensions(&variables, &mut places);

        // NetCDF lists dimensions by their numbers.
        let mut order: Vec<usize> = (0..self.dimensions.len()).collect();
        order.sort_by_key(|&i| self.dimensions.get(i).map(|d| d.id));
        let mut place_of = vec![0; order.len()];
        for (place, &i) in order.iter().enumerate() {
            if let Some(p) = place_of.get_mut(i) {
                *p = place;
            }
        }
        let mut dimensions: Vec<Dimension> = order.iter().filter_map(|&i| self.dimensions.get(i)).map(|d| d.dimension.clone()).collect();
        let mut datasets = Vec::with_capacity(variables.len());
        let mut described = Vec::with_capacity(variables.len());
        for ((mut variable, found), places) in variables.into_iter().zip(places) {
            variable.dimensions = places.into_iter().flatten().filter_map(|i| place_of.get(i).copied()).collect();
            // An unlimited dimension is as long as the longest of its variables.
            for (&d, &len) in variable.dimensions.iter().zip(&variable.shape) {
                if let Some(d) = dimensions.get_mut(d).filter(|d| d.unlimited) {
                    d.len = d.len.max(len);
                }
            }
            described.push(variable);
            datasets.push(found.dataset);
        }
        for variable in &mut described {
            for (d, len) in variable.dimensions.iter().zip(&mut variable.shape) {
                if let Some(d) = dimensions.get(*d).filter(|d| d.unlimited) {
                    *len = d.len;
                }
            }
        }
        for (i, d) in dimensions.iter().enumerate() {
            if let Some(group) = self.groups.get_mut(d.group) {
                group.dimensions.push(i);
            }
        }
        for (i, v) in described.iter().enumerate() {
            if let Some(group) = self.groups.get_mut(v.group) {
                group.variables.push(i);
            }
        }
        let types: Vec<UserType> = self.types.into_iter().map(|(t, ..)| t).collect();
        for (i, t) in types.iter().enumerate() {
            if let Some(group) = self.groups.get_mut(t.group) {
                group.types.push(i);
            }
        }
        Ok(File {
            format,
            groups: self.groups,
            dimensions,
            variables: described,
            types,
            notes: self.notes.finish(),
            properties,
            store: Store::Hdf5(datasets),
        })
    }

    /// The dimensions a dataset says it has, none where it doesn't.
    fn named_dimensions(
        &mut self,
        f: &Found,
        by_address: &HashMap<u64, usize>,
        by_id: &HashMap<u64, usize>,
        path: &str,
    ) -> Result<Vec<Option<usize>>> {
        let rank = f.dataset.shape().len();
        let mut places = vec![None; rank];
        let attribute = |name: &str| f.attributes.iter().find(|a| a.name == name);
        if let Some(ids) = attribute("_Netcdf4Coordinates") {
            // A coordinate variable of several dimensions, which a scale can't say.
            let ids = ids.read(self.src)?.to_i128().unwrap_or_default();
            if ids.len() == rank {
                places = ids.iter().map(|&id| by_id.get(&u64::try_from(id).ok()?).copied()).collect();
            }
        } else if let Some(list) = attribute("DIMENSION_LIST") {
            for (place, item) in places.iter_mut().zip(list.read(self.src)?.values()) {
                let Value::List(scales) = item? else { continue };
                *place = scales.iter().find_map(|scale| match scale {
                    Value::Object(Some(address)) => by_address.get(address).copied(),
                    _ => None,
                });
            }
        }
        if let (Some(own), Some(first)) = (f.scale_of, places.first_mut())
            && first.is_none()
        {
            *first = Some(own);
        }
        // A scale of another size can't be what indexes the values.
        for (place, &len) in places.iter_mut().zip(f.dataset.shape()) {
            let fits = place.and_then(|i| self.dimensions.get(i)).is_none_or(|d| d.dimension.unlimited || d.dimension.len == len);
            if !fits {
                *place = None;
                self.notes.count("dimension scales left out because their size isn't their dataset's", path);
            }
        }
        Ok(places)
    }

    /// Gives the sizes no scale names a dimension: one of the group's that has the size, or a new
    /// one. NetCDF's library does the same, groups inside before the group around them.
    fn make_up_dimensions(&mut self, variables: &[(Variable, Found)], places: &mut [Vec<Option<usize>>]) {
        let mut next = self.dimensions.iter().map(|d| d.id.saturating_add(1)).max().unwrap_or(0);
        for foreign in [false, true] {
            for group in self.innermost_first() {
                let own = variables.iter().zip(places.iter_mut()).filter(|((v, _), _)| v.group == group && v.foreign == foreign);
                for ((_, f), places) in own {
                    for i in 0..places.len() {
                        if places.get(i).is_some_and(Option::is_some) {
                            continue;
                        }
                        let len = f.dataset.shape().get(i).copied().unwrap_or(0);
                        let unlimited = f.dataset.max_shape().get(i) == Some(&None);
                        let same = self.dimensions.iter().enumerate().position(|(n, d)| {
                            let d = &d.dimension;
                            d.group == group && d.len == len && d.unlimited == unlimited && !places.contains(&Some(n))
                        });
                        let place = same.unwrap_or_else(|| {
                            // NetCDF takes a size of 0 for one that can grow.
                            let unlimited = unlimited || len == 0;
                            let dimension = Dimension { name: format!("phony_dim_{next}"), len, unlimited, group };
                            self.dimensions.push(Numbered { id: next, dimension });
                            next = next.saturating_add(1);
                            self.dimensions.len() - 1
                        });
                        if let Some(p) = places.get_mut(i) {
                            *p = Some(place);
                        }
                    }
                }
            }
        }
    }

    fn innermost_first(&self) -> Vec<usize> {
        let mut order = Vec::with_capacity(self.groups.len());
        // Each group is put after a mark that says its groups are done.
        let mut todo = vec![(0, false)];
        while let Some((group, done)) = todo.pop() {
            if done {
                order.push(group);
                continue;
            }
            todo.push((group, true));
            if let Some(g) = self.groups.get(group) {
                todo.extend(g.groups.iter().rev().map(|&g| (g, false)));
            }
        }
        order
    }

    /// The attributes a user should see, with their values.
    fn attributes(&mut self, attributes: Vec<hdf5::Attribute>, group: usize, owner: &str) -> Result<Vec<Attribute>> {
        let mut seen = Vec::new();
        for a in attributes {
            if HIDDEN.contains(&a.name.as_str()) {
                continue;
            }
            let path = format!("{owner}:{}", a.name);
            if a.charset == hdf5::Charset::Latin1 {
                self.notes.count(LATIN1, &path);
            }
            let scalar = a.space.shape().is_empty();
            let datatype = match &a.datatype.class {
                Class::Text { .. } if scalar => Some((Type::Char, false)),
                _ => self.datatype(&a.datatype, group, None, &path),
            };
            let Some((datatype, _)) = datatype else {
                self.notes.count("attributes of a type NetCDF has no form for left out", &path);
                continue;
            };
            if a.space.shape().len() > 1 {
                self.notes.count("attributes of several dimensions read as lists", &path);
            }
            let read = a.read(self.src)?;
            for note in read.notes() {
                self.notes.count(note, &path);
            }
            let mut values = Values::none_of(datatype);
            extend(&mut values, read, datatype)?;
            seen.push(Attribute { name: a.name, values, datatype });
        }
        Ok(seen)
    }

    fn named_type(&mut self, group: usize, name: String, datatype: Datatype) {
        match self.user_kind(&datatype, group, 0) {
            Some(kind) => self.types.push((UserType { name, group, kind, named: true }, datatype)),
            None => self.notes.count("named types NetCDF has no form for left out", &name),
        }
    }

    /// NetCDF's type for an HDF5 one, and whether NetCDF's own library doesn't read it: it knows
    /// a type of the file's own only from a name read before the variable, `types_before` of
    /// them. None is for an attribute, which it reads later.
    fn datatype(&mut self, datatype: &Datatype, group: usize, types_before: Option<usize>, name: &str) -> Option<(Type, bool)> {
        if let Some(simple) = simple(datatype) {
            let odd = match &datatype.class {
                Class::Float(_) => datatype.size > 8,
                Class::Fixed { .. } => datatype.size > 8,
                _ => false,
            };
            if odd {
                self.notes.count("numbers of more than 64 bits read as the nearest 64-bit ones", name);
            }
            let foreign = matches!(datatype.class, Class::Bitfield { .. } | Class::Time { .. });
            // A single character is a character, but a list of them in an attribute is texts.
            let simple = if types_before.is_none() && simple == Type::Char { Type::String } else { simple };
            return Some((simple, foreign));
        }
        let place = self.user_type(datatype, group, 0)?;
        let foreign = self.types.get(place).is_none_or(|(t, ..)| !t.named) || types_before.is_some_and(|n| place >= n);
        Some((Type::User(place), foreign))
    }

    /// The place of the type among the file's own, made up if none of them is it.
    fn user_type(&mut self, datatype: &Datatype, group: usize, depth: usize) -> Option<usize> {
        // As NetCDF does, the first named type that holds the same, whatever its bytes' order.
        let same = |named: bool| self.types.iter().position(|(t, d)| t.named == named && holds_same(d, datatype, 0));
        if let Some(place) = same(true).or_else(|| same(false)) {
            return Some(place);
        }
        let kind = self.user_kind(datatype, group, depth)?;
        let what = match kind {
            UserKind::Compound(_) => "compound",
            UserKind::Enum { .. } => "enum",
            UserKind::Vlen(_) => "vlen",
            UserKind::Opaque(_) => "opaque",
        };
        let name = format!("unnamed_{what}_{}", self.types.len());
        self.types.push((UserType { name, group, kind, named: false }, datatype.clone()));
        Some(self.types.len() - 1)
    }

    fn user_kind(&mut self, datatype: &Datatype, group: usize, depth: usize) -> Option<UserKind> {
        if depth > MAX_DEPTH {
            return None;
        }
        let mut part = |d: &Datatype| match simple(d) {
            Some(simple) => Some(simple),
            None => self.user_type(d, group, depth + 1).map(Type::User),
        };
        Some(match &datatype.class {
            Class::Compound(members) => UserKind::Compound(
                members
                    .iter()
                    .map(|m| {
                        let (shape, base) = match &m.datatype.class {
                            Class::Array { shape, base } => (shape.clone(), base.as_ref()),
                            _ => (Vec::new(), &m.datatype),
                        };
                        Some(Member { name: m.name.clone(), datatype: part(base)?, shape })
                    })
                    .collect::<Option<_>>()?,
            ),
            Class::Enum { base, members } => {
                let base_type = simple(base).filter(|t| t.is_number() && !t.is_float())?;
                let members = members.iter().map(|(name, bytes)| Some((name.clone(), integer(base, bytes)?)));
                UserKind::Enum { base: base_type, members: members.collect::<Option<_>>()? }
            }
            Class::Sequence(base) => UserKind::Vlen(part(base)?),
            Class::Opaque { .. } => UserKind::Opaque(datatype.size),
            _ => return None,
        })
    }
}

/// Whether values of two types are the same once read, however the file stores them.
fn holds_same(a: &Datatype, b: &Datatype, depth: usize) -> bool {
    let same = |a: &Datatype, b: &Datatype| depth < MAX_DEPTH && holds_same(a, b, depth + 1);
    match (&a.class, &b.class) {
        (Class::Compound(a), Class::Compound(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| a.name == b.name && same(&a.datatype, &b.datatype))
        }
        (Class::Enum { base: x, members: a }, Class::Enum { base: y, members: b }) => {
            let equal = |(a, b): (&(String, Vec<u8>), &(String, Vec<u8>))| a.0 == b.0 && integer(x, &a.1) == integer(y, &b.1);
            same(x, y) && a.len() == b.len() && a.iter().zip(b).all(equal)
        }
        (Class::Sequence(a), Class::Sequence(b)) => same(a, b),
        (Class::Array { shape: x, base: a }, Class::Array { shape: y, base: b }) => x == y && same(a, b),
        (Class::Opaque { .. } | Class::Text { .. }, _) => a.size == b.size && a.class == b.class,
        (Class::VarText { .. }, Class::VarText { .. }) => true,
        (a_class, b_class) => {
            let kinds = std::mem::discriminant(a_class) == std::mem::discriminant(b_class);
            kinds && simple(a).is_some() && simple(a) == simple(b)
        }
    }
}

/// NetCDF's type for numbers and text: for integers the smallest that holds the bits they use.
fn simple(datatype: &Datatype) -> Option<Type> {
    let size = datatype.size;
    let bits = match &datatype.class {
        Class::Fixed { precision, .. } if size <= 16 => usize::from(*precision),
        _ => size.checked_mul(8)?,
    };
    Some(match &datatype.class {
        Class::Fixed { signed: true, .. } | Class::Time { .. } => match bits {
            0..=8 => Type::Byte,
            9..=16 => Type::Short,
            17..=32 => Type::Int,
            33..=128 => Type::Int64,
            _ => return None,
        },
        Class::Fixed { signed: false, .. } | Class::Bitfield { .. } => match bits {
            0..=8 => Type::UByte,
            9..=16 => Type::UShort,
            17..=32 => Type::UInt,
            33..=128 => Type::UInt64,
            _ => return None,
        },
        Class::Float(_) => match size {
            1..=4 => Type::Float,
            5..=16 => Type::Double,
            _ => return None,
        },
        Class::Text { .. } if size == 1 => Type::Char,
        Class::Text { .. } | Class::VarText { .. } => Type::String,
        _ => return None,
    })
}

/// An enumeration member's value.
fn integer(base: &Datatype, bytes: &[u8]) -> Option<i128> {
    let Class::Fixed { order, signed, .. } = &base.class else { return None };
    let mut bytes = bytes.to_vec();
    if *order == Order::Big {
        bytes.reverse();
    }
    let value = bytes.iter().rev().try_fold(0_i128, |n, &b| Some(n.checked_mul(256)? + i128::from(b)))?;
    let bits = u32::try_from(bytes.len()).ok()?.checked_mul(8).filter(|&b| b < 127)?;
    let negative = *signed && value >> (bits.checked_sub(1)?) & 1 == 1;
    Some(if negative { value - (1 << bits) } else { value })
}

/// Text up to its first zero, read as Latin-1 when it isn't UTF-8.
fn until_zero(bytes: &[u8]) -> String {
    let text = bytes.split(|&b| b == 0).next().unwrap_or_default();
    std::str::from_utf8(text).map_or_else(|_| text.iter().map(|&b| char::from(b)).collect(), str::to_owned)
}

/// Adds values read from HDF5 to those of NetCDF's type for them.
fn extend(out: &mut Values, values: hdf5::Values, datatype: Type) -> Result<()> {
    let from = values.datatype();
    if let Some(big_endian) = plain_order(from, datatype) {
        out.extend_bytes(values.bytes(), big_endian, 1);
    } else {
        out.append(convert(values, datatype)?);
    }
    Ok(())
}

/// Whether numbers have the highest byte first, when they are otherwise as the machine's are.
fn plain_order(from: &Datatype, datatype: Type) -> Option<bool> {
    let order = match &from.class {
        Class::Fixed { order, offset: 0, precision, .. } if usize::from(*precision) == from.size * 8 => order,
        Class::Float(f) if is_ieee(f) => &f.order,
        _ => return None,
    };
    let is_plain = matches!(order, Order::Little | Order::Big) && from.size == datatype.size();
    is_plain.then_some(*order == Order::Big)
}

/// Values read from HDF5 as NetCDF's type for them.
fn convert(values: hdf5::Values, datatype: Type) -> Result<Values> {
    let from = values.datatype();
    let size = from.size;
    Ok(match &from.class {
        Class::Text { .. } if datatype == Type::Char => Values::Char(values.into_bytes()),
        Class::Text { pad: hdf5::StringPad::SpacePadded, .. } => {
            // NetCDF's library keeps the spaces, which may mean something.
            Values::String(values.bytes().chunks_exact(size.max(1)).map(|text| Some(until_zero(text))).collect())
        }
        Class::Text { .. } => Values::String(values.strings()?.into_iter().map(Some).collect()),
        Class::VarText { .. } => {
            // A length, the address of the text, and an index there. Address 0 is no text.
            let address = 4..size.saturating_sub(4).max(4);
            let unset: Vec<bool> = values
                .bytes()
                .chunks_exact(size.max(1))
                .map(|element| element.get(address.clone()).is_none_or(|a| a.iter().all(|&b| b == 0)))
                .collect();
            let texts = values.strings()?.into_iter().zip(unset);
            Values::String(texts.map(|(text, unset)| (!unset).then_some(text)).collect())
        }
        Class::Float(_) if datatype == Type::Float => Values::Float(values.to_f64()?.into_iter().map(|n| n as f32).collect()),
        Class::Float(_) => Values::Double(values.to_f64()?),
        Class::Fixed { .. } | Class::Bitfield { .. } | Class::Time { .. } => Values::from_integers(datatype, values.to_i128()?.into_iter()),
        _ => Values::User(values.values().collect::<Result<_>>()?),
    })
}

fn is_ieee(f: &hdf5::FloatLayout) -> bool {
    let parts = (f.precision, f.sign, f.exponent, f.exponent_size, f.mantissa_size, f.bias);
    let plain = matches!(parts, (32, 31, 23, 8, 23, 127) | (64, 63, 52, 11, 52, 1023));
    plain && f.offset == 0 && f.mantissa == 0 && f.normalization == hdf5::Normalization::Implied && f.order != Order::Vax
}

/// The part of a selection its dataset has. Along an unlimited dimension a variable may have
/// been written less far than others.
pub(super) fn written(dataset: &Dataset, selection: &Selection) -> Selection {
    let mut part = selection.clone();
    for (i, &len) in dataset.shape().iter().enumerate() {
        let step = selection.step.get(i).copied().unwrap_or(1).max(1);
        if let (Some(start), Some(count)) = (part.start.get_mut(i), part.count.get_mut(i)) {
            *count = (*count).min(len.saturating_sub(*start).div_ceil(step));
            *start = (*start).min(len);
        }
    }
    part
}

pub(super) fn read(
    (src, files): (&dyn Source, Option<&dyn Files>),
    variable: &Variable,
    dataset: &Dataset,
    selection: &Selection,
    control: &Control<'_>,
) -> Result<(Values, Vec<String>)> {
    let part = written(dataset, selection);
    let (values, notes) = read_written((src, files), variable, dataset, &part, control)?;
    if part.count == selection.count {
        return Ok((values, notes));
    }
    let len = selection.count.iter().try_fold(1_u64, |n, &c| n.checked_mul(c));
    let size = variable.datatype.size().max(8) as u64;
    let len = len.filter(|len| len.checked_mul(size).is_some_and(|n| n <= control.max_bytes)).and_then(|n| usize::try_from(n).ok());
    let Some(len) = len else {
        return Err(Error::TooLarge(format!("the selection is over the limit of {} bytes: read a smaller part", control.max_bytes)));
    };
    let fill = match (variable.attribute("_FillValue"), &dataset.fill().value) {
        (Some(fill), _) if fill.len() == 1 && same_type(fill, &values) => Some(fill.clone()),
        (_, Some(_)) => None,
        _ => variable.datatype.default_fill(),
    };
    // A dataset's own fill value is the type's default when NetCDF made it, and is what the
    // missing values would have been once the dataset had grown.
    let fill = match fill {
        Some(fill) => fill,
        None => dataset_fill(dataset, variable.datatype).or_else(|| variable.datatype.default_fill()).unwrap_or(Values::User(Vec::new())),
    };
    let fill = if fill.is_empty() { Values::User(vec![Value::Bytes(Vec::new())]) } else { fill };
    let mut all = fill.repeated(len)?;
    all.overlay(&selection.count, values, &part.count);
    Ok((all, notes))
}

/// Reads a selection the dataset has all of. A large one goes in pieces, so the bytes and the
/// numbers made of them aren't all held at once.
fn read_written(
    (src, files): (&dyn Source, Option<&dyn Files>),
    variable: &Variable,
    dataset: &Dataset,
    selection: &Selection,
    control: &Control<'_>,
) -> Result<(Values, Vec<String>)> {
    let read_bytes = |selection: &Selection| match files {
        Some(files) => dataset.read_with(src, files, selection, control),
        None => dataset.read(src, selection, control),
    };
    let datatype = variable.datatype;
    let mut out = Values::none_of(datatype);
    let count = selection.count.iter().try_fold(1_u64, |n, &c| n.checked_mul(c)).unwrap_or(u64::MAX);
    let size = dataset.datatype().size.max(datatype.size()) as u64;
    let axis = selection.count.iter().position(|&n| n > 1);
    let total = count.saturating_mul(size);
    let mut notes: Vec<String> = Vec::new();
    let Some(axis) = axis.filter(|_| total > PIECE) else {
        let values = read_bytes(selection)?;
        notes.extend_from_slice(values.notes());
        out.reserve(values.len())?;
        extend(&mut out, values, datatype)?;
        return Ok((out, notes));
    };
    let values = usize::try_from(count).ok().filter(|_| total <= control.max_bytes);
    let Some(values) = values else {
        return Err(Error::TooLarge(format!("the selection is over the limit of {} bytes: read a smaller part", control.max_bytes)));
    };
    let ranges: Vec<_> = dataset.plan(src, selection)?.into_iter().map(|c| c.range).collect();
    src.prepare(&ranges)?;
    out.reserve(values)?;
    let along = |list: &[u64], none: u64| list.get(axis).copied().unwrap_or(none);
    let (start, all, step) = (along(&selection.start, 0), along(&selection.count, 1), along(&selection.step, 1).max(1));
    let chunk = dataset.chunk_shape().map_or(1, |c| along(c, 1)).max(1);
    let reach = (PIECE / (total / all).max(1)).max(1).saturating_mul(step);
    let mut done = 0;
    while done < all {
        // Up to the end of a chunk, so none is unpacked twice.
        let from = start.saturating_add(done.saturating_mul(step));
        let end = from.saturating_add(reach).div_ceil(chunk).saturating_mul(chunk);
        let count = (end - from).div_ceil(step).min(all - done);
        let mut piece = selection.clone();
        if let (Some(s), Some(c)) = (piece.start.get_mut(axis), piece.count.get_mut(axis)) {
            (*s, *c) = (from, count);
        }
        let values = read_bytes(&piece)?;
        for note in values.notes() {
            if !notes.contains(note) {
                notes.push(note.clone());
            }
        }
        extend(&mut out, values, datatype)?;
        done += count;
    }
    Ok((out, notes))
}

fn same_type(a: &Values, b: &Values) -> bool {
    std::mem::discriminant(a) == std::mem::discriminant(b)
}

/// A dataset's fill value, for the types that are plain numbers.
fn dataset_fill(dataset: &Dataset, datatype: Type) -> Option<Values> {
    let bytes = dataset.fill().value.as_ref()?;
    let big_endian = match &dataset.datatype().class {
        Class::Fixed { order, offset: 0, precision, .. } if usize::from(*precision) == bytes.len() * 8 => *order == Order::Big,
        Class::Float(f) if is_ieee(f) => f.order == Order::Big,
        _ => return None,
    };
    let mut fill = Values::none_of(datatype);
    fill.extend_bytes(bytes, big_endian, 1);
    Some(fill).filter(|v| v.len() == 1)
}
