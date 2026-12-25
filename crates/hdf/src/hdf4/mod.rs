//! HDF4 files, from the HDF4 Specification: scientific datasets of the `SD` interface and the
//! older one, tables, groups and raster images, as the model that NetCDF files have.
//!
//! Datasets, images and tables are variables: a table with several fields is a group with a
//! variable for each. Groups are Vgroups, apart from those that the interfaces keep for themselves.

use std::collections::{HashMap, HashSet};
use std::ops::Range;

mod array;
mod chain;
mod coders;
mod element;
mod table;

use array::{Array, Points, strides};
use coders::Coder;
use element::{Body, CHUNK, Directory, Id, Meta, Record, VDATA, VDATA_BYTES, text};
use table::{Vdata, Vgroup, is_little, number};

use crate::filters::{self, Filter};
use crate::hdf5::Selection;
use crate::netcdf::{Attribute, Dimension, Group, Type, Values, Variable};
use crate::{Control, Error, Result, Source, format_error};

const FILE_LABEL: u16 = 100;
const FILE_DESCRIPTION: u16 = 101;
const OBJECT_LABEL: u16 = 104;
const OBJECT_DESCRIPTION: u16 = 105;
const NUMBER: u16 = 106;
const IMAGE_DIMENSIONS: u16 = 300;
const IMAGE: u16 = 302;
const COMPRESSED_IMAGE: u16 = 303;
const IMAGE_GROUP: u16 = 306;
const OLD_DATA_GROUP: u16 = 700;
const DIMENSIONS: u16 = 701;
const DATA: u16 = 702;
const SCALES: u16 = 703;
const LABELS: u16 = 704;
const UNITS: u16 = 705;
const FORMATS: u16 = 706;
const RANGE: u16 = 707;
const COORDINATES: u16 = 708;
const CALIBRATION: u16 = 731;
const FILL: u16 = 732;
const DATA_GROUP: u16 = 720;
const VGROUP: u16 = 1965;

/// Elements that are read whole when the file is opened, if they are there.
const SMALL: [u16; 9] = [FILE_LABEL, FILE_DESCRIPTION, OBJECT_LABEL, OBJECT_DESCRIPTION, LABELS, UNITS, FORMATS, RANGE, COORDINATES];
/// How the class of a table of chunks starts.
const CHUNK_TABLE: &str = "_HDF_CHK_TBL_";
const ATTRIBUTE: &str = "Attr0.0";
/// The group of all images.
const ALL_IMAGES: &str = "RIG0.0";
const MAX_RANK: u16 = 32;
/// Groups inside groups.
const MAX_DEPTH: usize = 64;

/// A file's description in NetCDF's terms.
#[derive(Debug, Default)]
pub(crate) struct Model {
    pub groups: Vec<Group>,
    pub dimensions: Vec<Dimension>,
    pub variables: Vec<Variable>,
    pub notes: Vec<String>,
    pub store: Store,
}

/// Where the values are.
#[derive(Debug, Clone, Default)]
pub(crate) struct Store {
    directory: Directory,
    /// One for each variable, and whether its numbers are big-endian.
    arrays: Vec<(Array, bool)>,
}

impl Store {
    fn array(&self, variable: usize) -> Result<&(Array, bool)> {
        self.arrays.get(variable).ok_or_else(|| Error::Format(format!("the file has no variable {variable}")))
    }

    pub fn plan(&self, src: &dyn Source, variable: usize, selection: &Selection) -> Result<Vec<Range<u64>>> {
        self.array(variable)?.0.plan(&self.directory, src, selection)
    }

    pub fn read(&self, src: &dyn Source, variable: usize, datatype: Type, selection: &Selection, control: &Control<'_>) -> Result<Values> {
        let (array, big) = self.array(variable)?;
        let bytes = array.read(&self.directory, src, selection, control)?;
        let mut values = Values::none_of(datatype);
        values.reserve(bytes.len() / datatype.size().max(1))?;
        values.extend_bytes(&bytes, *big, 1);
        Ok(values)
    }
}

/// Whether a file starting with `bytes` is an HDF4 file.
pub(crate) fn is_hdf4(bytes: &[u8]) -> bool {
    bytes.starts_with(&[0x0e, 0x03, 0x13, 0x01])
}

pub(crate) fn open(src: &dyn Source) -> Result<Model> {
    let meta = Meta::in_blocks(src);
    let mut directory = Directory::read(&meta)?;
    let described = |id: &&Id| {
        let kinds = [NUMBER, IMAGE_DIMENSIONS, IMAGE_GROUP, OLD_DATA_GROUP, DIMENSIONS, DATA_GROUP, CALIBRATION, FILL, VDATA, VGROUP];
        kinds.contains(&id.0) || directory.get(**id).is_some_and(|p| p.special) && id.0 != CHUNK
    };
    meta.prepare(directory.order.iter().filter(described).filter_map(|id| Some(directory.get(*id)?.range())))?;
    let mut builder = Builder::new(&meta, &directory);
    builder.build()?;
    let (mut model, tables) = (builder.model, builder.tables);
    directory.find_tables(&meta, tables.into_values().filter(|t| t.class.starts_with(CHUNK_TABLE)))?;
    model.store.directory = directory;
    Ok(model)
}

/// What a dataset, table or image needs besides its array.
struct Described {
    name: String,
    group: usize,
    datatype: Type,
    big: bool,
    attributes: Vec<Attribute>,
}

struct Builder<'a> {
    meta: &'a Meta<'a>,
    directory: &'a Directory,
    model: Model,
    vgroups: HashMap<u16, Vgroup>,
    tables: HashMap<u16, Vdata>,
    /// The group that each element a Vgroup names is in.
    places: HashMap<Id, usize>,
    /// The dimension each Vgroup of the `SD` interface stands for.
    dimensions: HashMap<u16, usize>,
    /// The variable made of each group of data.
    made: HashMap<Id, usize>,
    /// Dimensions the file has no name for.
    unnamed: usize,
}

fn characters(name: &str, value: &[u8]) -> Attribute {
    Attribute { name: name.into(), datatype: Type::Char, values: Values::Char(value.to_vec()) }
}

/// Whether a class is one that HDF4's interfaces keep their own records in.
fn is_internal(class: &str) -> bool {
    matches!(
        class,
        ATTRIBUTE | "DimVal0.0" | "DimVal0.1" | "CoordVar" | "SDSVar" | "CDF0.0" | "Var0.0" | "Dim0.0" | "UDim0.0" | ALL_IMAGES | "RI0.0"
    ) || class.starts_with("RIATTR0.0")
        || class.starts_with(CHUNK_TABLE)
}

impl<'a> Builder<'a> {
    fn new(meta: &'a Meta<'a>, directory: &'a Directory) -> Self {
        Self {
            meta,
            directory,
            model: Model::default(),
            vgroups: HashMap::new(),
            tables: HashMap::new(),
            places: HashMap::new(),
            dimensions: HashMap::new(),
            made: HashMap::new(),
            unnamed: 0,
        }
    }

    /// Goes on without a part of the file that is damaged or not read, and says so.
    fn kept<T>(&mut self, result: Result<T>, what: &str) -> Result<Option<T>> {
        match result {
            Ok(value) => Ok(Some(value)),
            Err(error @ (Error::Format(_) | Error::Unsupported(_) | Error::TooLarge(_) | Error::Truncated { .. })) => {
                self.model.notes.push(format!("{what} was left out: {error}"));
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }

    fn build(&mut self) -> Result<()> {
        for reference in self.directory.of(VGROUP) {
            let vgroup = self.directory.bytes(self.meta, (VGROUP, reference)).and_then(|b| Vgroup::parse(&b, reference));
            if let Some(mut vgroup) = self.kept(vgroup, &format!("the group {reference}"))? {
                // Older releases gave the group of all images only its name.
                if vgroup.class.is_empty() && vgroup.name == ALL_IMAGES {
                    vgroup.class = ALL_IMAGES.into();
                }
                self.vgroups.insert(reference, vgroup);
            }
        }
        for reference in self.directory.of(VDATA) {
            let table = self.directory.vdata(self.meta, reference);
            if let Some(table) = self.kept(table, &format!("the table {reference}"))? {
                self.tables.insert(reference, table);
            }
        }
        // Everything the rest needs, but for tables of chunks: those are for the reads.
        let small = self.tables.values().filter(|t| is_internal(&t.class) && !t.class.starts_with(CHUNK_TABLE));
        let small = small.filter_map(|t| self.directory.get((VDATA_BYTES, t.reference))).map(|p| p.range());
        let lists = self.directory.lists(self.meta)?;
        let texts =
            self.directory.order.iter().filter(|id| SMALL.contains(&id.0)).filter_map(|id| self.directory.get(*id)).map(|p| p.range());
        self.meta.prepare(small.chain(lists).chain(texts))?;
        self.model.groups.push(Group { name: "/".into(), path: "/".into(), ..Group::default() });
        self.groups()?;
        self.datasets()?;
        self.old_datasets()?;
        self.images()?;
        self.table_variables()?;
        self.annotations()?;
        self.finish();
        Ok(())
    }

    /// Makes groups of the Vgroups that aren't records of an interface.
    fn groups(&mut self) -> Result<()> {
        let own = |v: &&Vgroup| !is_internal(&v.class);
        let inside: HashSet<u16> =
            self.vgroups.values().filter(own).flat_map(|v| &v.members).filter(|m| m.0 == VGROUP).map(|m| m.1).collect();
        let order: Vec<u16> = self.directory.of(VGROUP).filter(|r| self.vgroups.get(r).as_ref().is_some_and(own)).collect();
        // Those in no other first; then any that are only in each other.
        let mut left: Vec<(u16, usize, usize)> = order.iter().rev().map(|&r| (r, 0, 0)).collect();
        left.extend(order.iter().rev().filter(|r| !inside.contains(r)).map(|&r| (r, 0, 0)));
        let mut again = 0;
        while let Some((reference, parent, depth)) = left.pop() {
            if self.places.contains_key(&(VGROUP, reference)) {
                again += usize::from(depth > 0);
                continue;
            }
            if depth > MAX_DEPTH {
                return format_error(format!("the file's groups are nested over {MAX_DEPTH} deep"));
            }
            let Some(vgroup) = self.vgroups.get(&reference).cloned() else { continue };
            let name = if vgroup.name.is_empty() { format!("group_{reference}") } else { vgroup.name.clone() };
            let group = self.group(&name, parent);
            self.places.insert((VGROUP, reference), group);
            for id in vgroup.attributes {
                self.group_attribute(group, id.1)?;
            }
            for &id in vgroup.members.iter().rev() {
                match id.0 {
                    VGROUP if self.vgroups.get(&id.1).as_ref().is_some_and(own) => left.push((id.1, group, depth + 1)),
                    // An image is a group of its own records.
                    VGROUP => self.place(id, group, &mut again),
                    VDATA if self.tables.get(&id.1).is_some_and(|t| t.class == ATTRIBUTE) => {}
                    _ => self.place(id, group, &mut again),
                }
            }
            for &(tag, reference) in &vgroup.members {
                if tag == VDATA && self.tables.get(&reference).is_some_and(|t| t.class == ATTRIBUTE) {
                    self.group_attribute(group, reference)?;
                }
            }
        }
        if again > 0 {
            self.model.notes.push(format!("{again} members of groups are in another group too: they are shown in one"));
        }
        Ok(())
    }

    fn place(&mut self, id: Id, group: usize, again: &mut usize) {
        // Both kinds of data group stand for the same dataset.
        let id = if id.0 == OLD_DATA_GROUP { (DATA_GROUP, id.1) } else { id };
        *again += usize::from(*self.places.entry(id).or_insert(group) != group);
    }

    fn group(&mut self, name: &str, parent: usize) -> usize {
        let index = self.model.groups.len();
        let path = self.path(parent, name);
        self.model.groups.push(Group { name: name.into(), path: format!("/{path}"), parent: Some(parent), ..Group::default() });
        if let Some(parent) = self.model.groups.get_mut(parent) {
            parent.groups.push(index);
        }
        index
    }

    /// The path of something in a group, without a `/` in front.
    fn path(&self, group: usize, name: &str) -> String {
        match self.model.groups.get(group).map(|g| g.path.trim_start_matches('/')) {
            Some(path) if !path.is_empty() => format!("{path}/{name}"),
            _ => name.into(),
        }
    }

    fn group_attribute(&mut self, group: usize, table: u16) -> Result<()> {
        let attribute = self.attribute(table)?;
        if let (Some(attribute), Some(group)) = (attribute, self.model.groups.get_mut(group)) {
            group.attributes.push(attribute);
        }
        Ok(())
    }

    /// The attribute a table holds.
    fn attribute(&mut self, reference: u16) -> Result<Option<Attribute>> {
        let Some(table) = self.tables.get(&reference) else { return Ok(None) };
        let read = || {
            let Some(field) = table.fields.first() else { return format_error("it has no values") };
            let Some((datatype, _)) = number(field.number) else {
                return Err(Error::Unsupported(format!("its type is unknown ({})", field.number)));
            };
            // Images name the field, everything else the table.
            let name = if table.class.starts_with("RIATTR") || table.name.starts_with("RIATTR") { &field.name } else { &table.name };
            let mut values = Values::none_of(datatype);
            if table.count > 0 && field.size > 0 {
                let bytes = self.directory.bytes(self.meta, (VDATA_BYTES, reference))?;
                let len = (table.count as usize).saturating_mul(field.size);
                let Some(bytes) = bytes.get(..len) else { return format_error("its values end early") };
                values.extend_bytes(bytes, !is_little(field.number), 1);
            }
            Ok(Attribute { name: name.clone(), datatype, values })
        };
        let result = read();
        let name = format!("the attribute \"{}\"", table.name);
        self.kept(result, &name)
    }

    fn number(&self, reference: u16) -> Result<(Type, bool)> {
        let bytes = self.directory.bytes(self.meta, (NUMBER, reference))?;
        let &[_, code, bits, class, ..] = bytes.as_slice() else { return format_error("its type is missing") };
        let Some((datatype, size)) = number(code.into()) else {
            return Err(Error::Unsupported(format!("its type is unknown ({code})")));
        };
        if usize::from(bits) != 8 * size {
            return Err(Error::Unsupported(format!("its numbers have {bits} bits")));
        }
        match class {
            // Images have none, and are big-endian.
            0 => Ok((datatype, true)),
            _ if size == 1 => Ok((datatype, true)),
            1 => Ok((datatype, true)),
            4 => Ok((datatype, false)),
            _ => Err(Error::Unsupported(format!("its numbers are in the form of an old machine ({class})"))),
        }
    }

    /// A dataset's shape, and the types of its values and of the scales along its dimensions.
    fn shape(&self, reference: u16) -> Result<(Vec<u64>, Vec<u16>)> {
        let bytes = self.directory.bytes(self.meta, (DIMENSIONS, reference))?;
        let mut record = Record(&bytes);
        let rank = record.u16()?;
        if rank > MAX_RANK {
            return format_error(format!("it has {rank} dimensions"));
        }
        let shape = (0..rank).map(|_| record.u32().map(u64::from)).collect::<Result<_>>()?;
        let mut types = Vec::new();
        while let Ok(id) = record.id() {
            types.push(id.1);
        }
        Ok((shape, types))
    }

    fn dimension(&mut self, name: String, len: u64, unlimited: bool, group: usize) -> usize {
        let index = self.model.dimensions.len();
        self.model.dimensions.push(Dimension { name, len, unlimited, group });
        if let Some(group) = self.model.groups.get_mut(group) {
            group.dimensions.push(index);
        }
        index
    }

    fn unnamed_dimension(&mut self, len: u64) -> usize {
        let name = format!("fakeDim{}", self.unnamed);
        self.unnamed += 1;
        self.dimension(name, len, false, 0)
    }

    fn add(&mut self, described: Described, dimensions: Vec<usize>, shape: Vec<u64>, body: Body, layout: (u64, Vec<u64>)) -> usize {
        let Described { name, group, datatype, big, attributes } = described;
        let coder = match &body {
            Body::Compressed { coder, .. } => Some(coder),
            Body::Chunked(chunked) => chunked.coder.as_ref(),
            _ => None,
        };
        let filter = |id: u16, name: &str, client: Vec<u32>| vec![Filter { id, name: name.into(), optional: false, client }];
        let filters = match coder {
            None | Some(Coder::None) => Vec::new(),
            Some(Coder::Deflate(level)) => filter(filters::DEFLATE, "deflate", vec![*level]),
            Some(Coder::Rle | Coder::RasterRle) => filter(0, "run lengths", Vec::new()),
            Some(Coder::Huffman(size)) => filter(0, "skipping Huffman", vec![*size as u32]),
            Some(Coder::NBit(nbit)) => filter(filters::NBIT, "n-bit", vec![nbit.start, nbit.count]),
            Some(Coder::Szip(szip)) => filter(filters::SZIP, "szip", vec![szip.mask, szip.block.into()]),
            Some(Coder::Imcomp(_)) => filter(0, "IMCOMP", Vec::new()),
            Some(Coder::Other(name)) => filter(0, name, Vec::new()),
        };
        let chunk_shape = if let Body::Chunked(chunked) = &body { Some(chunked.chunk.clone()) } else { None };
        // The file's own fill value when it is of the same type, or else the type's.
        let fill = attributes.iter().find(|a| a.name == "_FillValue" && a.datatype == datatype).map(|a| a.values.clone());
        // Those of unsigned types have the bits of the signed ones.
        let default = || match datatype {
            Type::UByte => Some(Values::UByte(vec![129])),
            Type::UShort => Some(Values::UShort(vec![32769])),
            Type::UInt => Some(Values::UInt(vec![2_147_483_649])),
            _ => datatype.default_fill(),
        };
        let fill = fill.filter(|v| !v.is_empty()).or_else(default);
        let fill = fill.map(|v| v.first_bytes(big)).unwrap_or_default();
        let (base, strides) = layout;
        let index = self.model.variables.len();
        let file = body.file().map(str::to_owned);
        self.model.store.arrays.push((Array { body, base, strides, size: datatype.size(), fill, points: None }, big));
        let path = self.path(group, &name);
        self.model.variables.push(Variable {
            file,
            name,
            path,
            group,
            dimensions,
            shape,
            datatype,
            attributes,
            chunk_shape,
            filters,
            foreign: false,
        });
        if let Some(group) = self.model.groups.get_mut(group) {
            group.variables.push(index);
        }
        index
    }

    /// The datasets of the `SD` interface: a Vgroup for each, and one of them all.
    fn datasets(&mut self) -> Result<()> {
        let roots: Vec<Vgroup> =
            self.directory.of(VGROUP).filter_map(|r| self.vgroups.get(&r)).filter(|v| v.class == "CDF0.0").cloned().collect();
        let mut listed = HashSet::new();
        for root in roots {
            for (tag, reference) in root.members {
                if tag == VDATA && self.tables.get(&reference).is_some_and(|t| t.class == ATTRIBUTE) {
                    self.group_attribute(0, reference)?;
                }
                let vgroup =
                    self.vgroups.get(&reference).filter(|v| tag == VGROUP && v.class == "Var0.0" && listed.insert(reference)).cloned();
                if let Some(vgroup) = vgroup {
                    let result = self.dataset(&vgroup);
                    self.kept(result, &format!("the dataset \"{}\"", vgroup.name))?;
                }
            }
        }
        Ok(())
    }

    fn dataset(&mut self, vgroup: &Vgroup) -> Result<()> {
        let member = |tag: u16| vgroup.members.iter().rev().find(|m| m.0 == tag).map(|m| m.1);
        let Some((shape, _)) = member(DIMENSIONS).map(|r| self.shape(r)).transpose()? else {
            return format_error("its dimensions are missing");
        };
        let Some((datatype, big)) = member(NUMBER).map(|r| self.number(r)).transpose()? else {
            return format_error("its type is missing");
        };
        let body = member(DATA).map_or(Ok(Body::Empty), |r| self.directory.resolve(self.meta, (DATA, r)))?;
        let group = member(DATA_GROUP).and_then(|r| self.places.get(&(DATA_GROUP, r))).copied();
        let mut attributes = Vec::new();
        let mut named = Vec::new();
        for &(tag, reference) in &vgroup.members {
            if tag == VDATA && self.tables.get(&reference).is_some_and(|t| t.class == ATTRIBUTE) {
                attributes.extend(self.attribute(reference)?);
            }
            if tag == VGROUP && self.vgroups.get(&reference).is_some_and(|v| v.class == "Dim0.0" || v.class == "UDim0.0") {
                named.push(reference);
            }
        }
        let layout = (0, strides(shape.iter().copied(), datatype.size()));
        let mut dimensions = Vec::new();
        for (d, &len) in shape.iter().enumerate() {
            let vgroup = named.get(d).and_then(|r| self.vgroups.get(r)).map(|v| (v.reference, v.name.clone(), v.class == "UDim0.0"));
            let Some((reference, name, unlimited)) = vgroup else {
                dimensions.push(self.unnamed_dimension(len));
                continue;
            };
            // The number of records is known from what was written.
            let row = layout.1.first().copied().unwrap_or(1).max(1);
            let len = if unlimited && d == 0 { len.max(body.len() / row) } else { len };
            let known = self.dimensions.get(&reference).and_then(|&n| Some((n, self.model.dimensions.get_mut(n)?)));
            let index = match known {
                Some((n, dimension)) if unlimited && dimension.unlimited => {
                    dimension.len = dimension.len.max(len);
                    n
                }
                Some((n, dimension)) if dimension.len == len => n,
                _ => {
                    let n = self.dimension(name, len, unlimited && d == 0, 0);
                    self.dimensions.insert(reference, n);
                    n
                }
            };
            dimensions.push(index);
        }
        let described = Described { name: vgroup.name.clone(), group: group.unwrap_or(0), datatype, big, attributes };
        let index = self.add(described, dimensions, shape, body, layout);
        if let Some(reference) = member(DATA_GROUP) {
            self.made.insert((DATA_GROUP, reference), index);
        }
        Ok(())
    }

    /// The datasets of the older interfaces, which have no Vgroups.
    fn old_datasets(&mut self) -> Result<()> {
        let mut order: Vec<u16> = Vec::new();
        for id in self.directory.order.iter().filter(|id| id.0 == DATA_GROUP || id.0 == OLD_DATA_GROUP) {
            if !order.contains(&id.1) && !self.made.contains_key(&(DATA_GROUP, id.1)) {
                order.push(id.1);
            }
        }
        // The `SD` interface makes a group of each dataset it has, so one it left out is damaged.
        for reference in order {
            let result = self.old_dataset(reference);
            self.kept(result, &format!("the dataset {reference}"))?;
        }
        Ok(())
    }

    fn members(&self, id: Id) -> Result<HashMap<u16, u16>> {
        let bytes = self.directory.bytes(self.meta, id)?;
        let mut record = Record(&bytes);
        let mut out = HashMap::new();
        while let Ok((tag, reference)) = record.id() {
            out.insert(tag, reference);
        }
        Ok(out)
    }

    fn old_dataset(&mut self, reference: u16) -> Result<()> {
        let tag = if self.directory.get((DATA_GROUP, reference)).is_some() { DATA_GROUP } else { OLD_DATA_GROUP };
        let members = self.members((tag, reference))?;
        let member = |tag: u16| members.get(&tag).map(|&r| (tag, r)).filter(|&id| self.directory.get(id).is_some());
        let bytes = |tag: u16| member(tag).map(|id| self.directory.bytes(self.meta, id)).transpose();
        let Some((_, dimensions)) = member(DIMENSIONS) else { return format_error("its dimensions are missing") };
        let (shape, types) = self.shape(dimensions)?;
        let Some(&number) = types.first() else { return format_error("its type is missing") };
        let (datatype, big) = self.number(number)?;
        let body = member(DATA).map_or(Ok(Body::Empty), |id| self.directory.resolve(self.meta, id))?;
        // Texts for the values, and then for each dimension.
        let mut texts = vec![Vec::new(); shape.len() + 1];
        for (tag, name) in [(LABELS, "long_name"), (UNITS, "units"), (FORMATS, "format")] {
            let list = bytes(tag)?.unwrap_or_default();
            for (part, to) in list.split(|&b| b == 0).zip(&mut texts).filter(|(part, _)| !part.is_empty()) {
                to.push(characters(name, text(part).as_bytes()));
            }
        }
        let mut attributes = std::mem::take(texts.first_mut().unwrap_or(&mut Vec::new()));
        if let Some(system) = bytes(COORDINATES)? {
            attributes.push(characters("coordsys", text(&system).as_bytes()));
        }
        let numbers = |name: &str, bytes: &[u8], datatype: Type, big: bool| {
            let mut values = Values::none_of(datatype);
            values.extend_bytes(bytes, big, 1);
            Attribute { name: name.into(), datatype, values }
        };
        if let Some(fill) = bytes(FILL)? {
            attributes.push(numbers("_FillValue", &fill, datatype, big));
        }
        if let Some(range) = bytes(RANGE)?.filter(|r| r.len() == 2 * datatype.size()) {
            // The greatest comes first.
            let (greatest, least) = range.split_at(datatype.size());
            attributes.push(numbers("valid_range", &[least, greatest].concat(), datatype, big));
        }
        if let Some(calibration) = bytes(CALIBRATION)? {
            let names = ["scale_factor", "scale_factor_err", "add_offset", "add_offset_err"];
            for (name, value) in names.into_iter().zip(calibration.as_chunks::<8>().0) {
                attributes.push(numbers(name, value, Type::Double, true));
            }
            attributes.push(numbers("calibrated_nt", calibration.get(32..).unwrap_or_default(), Type::Int, true));
        }
        let scales = member(SCALES).map(|id| self.directory.resolve(self.meta, id)).transpose()?;
        let flags = match &scales {
            Some(Body::Plain(range)) if range.end - range.start >= shape.len() as u64 => {
                self.meta.bytes(range.start, shape.len() as u64)?
            }
            _ => Vec::new(),
        };
        let group = self.places.get(&(DATA_GROUP, reference)).copied().unwrap_or(0);
        let mut dimensions = Vec::new();
        // The scales follow a byte for each dimension that says whether it has one.
        let mut base = shape.len() as u64;
        for (d, &len) in shape.iter().enumerate() {
            let index = self.unnamed_dimension(len);
            dimensions.push(index);
            let mut texts = std::mem::take(texts.get_mut(d + 1).unwrap_or(&mut Vec::new()));
            let scaled = flags.get(d).is_some_and(|&f| f != 0);
            if !scaled && texts.is_empty() {
                continue;
            }
            let (datatype, big) = types.get(d + 1).map_or(Ok((datatype, big)), |&r| self.number(r))?;
            let name = self.model.dimensions.get(index).map(|d| d.name.clone()).unwrap_or_default();
            let described = Described { name, group: 0, datatype, big, attributes: std::mem::take(&mut texts) };
            let body = scales.clone().filter(|_| scaled).unwrap_or(Body::Empty);
            self.add(described, vec![index], vec![len], body, (base, vec![datatype.size() as u64]));
            if scaled {
                base = base.saturating_add(len.saturating_mul(datatype.size() as u64));
            }
        }
        let layout = (0, strides(shape.iter().copied(), datatype.size()));
        let described = Described { name: format!("Data-Set-{reference}"), group, datatype, big, attributes };
        let index = self.add(described, dimensions, shape, body, layout);
        self.made.insert((DATA_GROUP, reference), index);
        Ok(())
    }

    fn images(&mut self) -> Result<()> {
        let mut named = HashSet::new();
        let mut count = 0;
        let vgroups: Vec<Vgroup> =
            self.directory.of(VGROUP).filter_map(|r| self.vgroups.get(&r)).filter(|v| v.class == "RI0.0").cloned().collect();
        for vgroup in vgroups {
            count += 1;
            named.extend(vgroup.members.iter().copied());
            let mut attributes = Vec::new();
            for &(tag, reference) in vgroup.members.iter().chain(&vgroup.attributes) {
                if tag == VDATA {
                    attributes.extend(self.attribute(reference)?);
                }
            }
            let members = vgroup.members.iter().copied().collect();
            let group = self.places.get(&(VGROUP, vgroup.reference)).copied();
            let group = group.or_else(|| vgroup.members.iter().find_map(|m| self.places.get(m)).copied()).unwrap_or(0);
            let result = self.image(&vgroup.name, group, &members, attributes);
            self.kept(result, &format!("the image \"{}\"", vgroup.name))?;
        }
        // What is said of all images is about the file.
        let groups = self.directory.of(VGROUP).filter_map(|r| self.vgroups.get(&r)).filter(|v| v.class == ALL_IMAGES);
        let all: Vec<Id> = groups.flat_map(|v| v.members.iter().chain(&v.attributes)).copied().collect();
        for (_, reference) in all.into_iter().filter(|m| m.0 == VDATA) {
            self.group_attribute(0, reference)?;
        }
        for reference in self.directory.of(IMAGE_GROUP) {
            let members = self.members((IMAGE_GROUP, reference));
            // The library numbers those it has a name for too.
            let number = count;
            count += 1;
            let Some(members) = self.kept(members, &format!("the image {reference}"))? else { continue };
            if members.iter().any(|(&tag, &r)| (tag == IMAGE || tag == COMPRESSED_IMAGE) && named.contains(&(tag, r))) {
                continue;
            }
            let group = self.places.get(&(IMAGE_GROUP, reference)).copied().unwrap_or(0);
            let result = self.image(&format!("Raster Image #{number}"), group, &members, Vec::new());
            self.kept(result, &format!("the image {reference}"))?;
        }
        Ok(())
    }

    fn image(&mut self, name: &str, group: usize, members: &HashMap<u16, u16>, attributes: Vec<Attribute>) -> Result<()> {
        let Some(&dimensions) = members.get(&IMAGE_DIMENSIONS) else { return format_error("its dimensions are missing") };
        let bytes = self.directory.bytes(self.meta, (IMAGE_DIMENSIONS, dimensions))?;
        let mut record = Record(&bytes);
        let (width, height) = (u64::from(record.u32()?), u64::from(record.u32()?));
        let (_, number) = record.id()?;
        let (bands, interlace) = (u64::from(record.u16()?), record.u16()?);
        let (compression, _) = record.id()?;
        let (datatype, big) = self.number(number)?;
        let id = [IMAGE, COMPRESSED_IMAGE].into_iter().find_map(|tag| members.get(&tag).map(|&r| (tag, r)));
        let mut body = id.map_or(Ok(Body::Empty), |id| self.directory.resolve(self.meta, id))?;
        let size = datatype.size() as u64;
        if matches!(body, Body::Plain(_)) {
            let coder = match compression {
                0 | 1 => None,
                11 => Some(Coder::RasterRle),
                12 => Some(Coder::Imcomp(width)),
                13..=16 => Some(Coder::Other("JPEG".into())),
                n => Some(Coder::Other(format!("the unknown coder {n}"))),
            };
            if let Some(coder) = coder {
                let len = [width, height, bands].into_iter().fold(size, u64::saturating_mul);
                body = Body::Compressed { len, coder, stored: Box::new(body) };
            }
        }
        // The colours of a point are together, or in rows of one colour, or in whole images of one.
        let (row, column, band) = match interlace {
            0 => (width.saturating_mul(bands), bands, 1),
            1 => (width.saturating_mul(bands), 1, width),
            2 => (width, 1, width.saturating_mul(height)),
            n => return format_error(format!("its colours are in an unknown order ({n})")),
        };
        let mut shape = vec![height, width];
        let mut steps = vec![row.saturating_mul(size), column.saturating_mul(size)];
        if bands != 1 {
            shape.push(bands);
            steps.push(band.saturating_mul(size));
        }
        let names = ["rows", "columns", "colours"];
        let dimensions = names.iter().zip(&shape).map(|(kind, &len)| self.dimension(format!("{name}_{kind}"), len, false, group)).collect();
        let point = usize::try_from(size.saturating_mul(bands)).unwrap_or(usize::MAX);
        // Points nobody wrote are what this attribute says, or else zero.
        let fill =
            attributes.iter().find(|a| a.name == "FillValue" && a.datatype == datatype).map(|a| a.values.bytes_of(bands as usize, big));
        let fill = fill.filter(|f| f.len() == point).unwrap_or_default();
        let mut points = None;
        if matches!(body, Body::Empty | Body::Chunked(_)) {
            if let Body::Chunked(chunked) = &mut body {
                if chunked.shape != [width, height] {
                    return format_error("its chunks are of another size");
                }
                // The library goes by what the chunks say here, mostly one byte for all.
                if let &[byte] = chunked.fill.as_slice() {
                    chunked.fill = vec![byte; point.min(chunked.size)];
                }
            }
            let strides = strides([width, height].into_iter(), point);
            let array = Array { body: body.clone(), base: 0, strides, size: point, fill, points: None };
            points = Some(Box::new(Points { width, height, array }));
        }
        let described = Described { name: name.into(), group, datatype, big, attributes };
        let index = self.add(described, dimensions, shape, body, (0, steps));
        if points.is_some()
            && let (Some((array, _)), Some(variable)) = (self.model.store.arrays.get_mut(index), self.model.variables.get_mut(index))
        {
            (array.points, array.body) = (points, Body::Empty);
            // Theirs is of the points as the file counts them, which isn't a shape in the image.
            variable.chunk_shape = None;
        }
        Ok(())
    }

    /// Makes variables of the fields of tables.
    fn table_variables(&mut self) -> Result<()> {
        for reference in self.directory.of(VDATA) {
            let Some(table) = self.tables.get(&reference).filter(|t| !is_internal(&t.class)).cloned() else { continue };
            let result = self.table(&table);
            self.kept(result, &format!("the table \"{}\"", table.name))?;
        }
        Ok(())
    }

    fn table(&mut self, table: &Vdata) -> Result<()> {
        let name = if table.name.is_empty() { format!("table_{}", table.reference) } else { table.name.clone() };
        let mut group = self.places.get(&(VDATA, table.reference)).copied().unwrap_or(0);
        let body = self.directory.resolve(self.meta, (VDATA_BYTES, table.reference))?;
        let mut attributes: Vec<Vec<Attribute>> = vec![Vec::new(); table.fields.len()];
        let mut own = Vec::new();
        for &(field, id) in &table.attributes {
            let attribute = self.attribute(id.1)?;
            match field.and_then(|f| attributes.get_mut(f)) {
                Some(to) => to.extend(attribute),
                None => own.extend(attribute),
            }
        }
        let count = u64::from(table.count);
        let single = table.fields.len() == 1 && table.fields.first().is_some_and(|f| f.name == name);
        let records = if single {
            if let Some(first) = attributes.first_mut() {
                first.append(&mut own);
            }
            self.dimension(format!("{name}_records"), count, false, group)
        } else {
            group = self.group(&name, group);
            if let Some(group) = self.model.groups.get_mut(group) {
                group.attributes = own;
            }
            self.dimension("records".into(), count, false, group)
        };
        for (field, attributes) in table.fields.iter().zip(attributes) {
            let Some((datatype, size)) = number(field.number).filter(|(_, size)| size * usize::from(field.order) == field.size) else {
                let error = Error::Unsupported(format!("its type is unknown ({})", field.number));
                self.kept::<()>(Err(error), &format!("the field \"{}\" of the table \"{name}\"", field.name))?;
                continue;
            };
            let (base, step) = table.places(field);
            let (mut dimensions, mut shape, mut steps) = (vec![records], vec![count], vec![step]);
            if field.order != 1 {
                let len = u64::from(field.order);
                dimensions.push(self.dimension(format!("{}_values", field.name), len, false, group));
                shape.push(len);
                steps.push(size as u64);
            }
            let described = Described { name: field.name.clone(), group, datatype, big: !is_little(field.number), attributes };
            self.add(described, dimensions, shape, body.clone(), (base, steps));
        }
        Ok(())
    }

    /// Labels and descriptions, as attributes with the names and the order of HDF4's own `SD`
    /// interface.
    fn annotations(&mut self) -> Result<()> {
        let mut left = 0;
        let mut counts: HashMap<(&str, Id), u32> = HashMap::new();
        for (tag, name) in [(OBJECT_DESCRIPTION, "remarks"), (OBJECT_LABEL, "anno_label")] {
            let order: Vec<Id> = self.directory.order.iter().rev().filter(|id| id.0 == tag).copied().collect();
            for id in order {
                let bytes = self.directory.bytes(self.meta, id);
                let Some(bytes) = self.kept(bytes, "an annotation")? else { continue };
                let mut words = Record(&bytes);
                let (tag, reference) = words.id().unwrap_or_default();
                let old = tag == OLD_DATA_GROUP && self.directory.get((DATA_GROUP, reference)).is_none();
                let about = (if old { DATA_GROUP } else { tag }, reference);
                match self.made.get(&about).and_then(|&n| self.model.variables.get_mut(n)) {
                    Some(variable) => {
                        let count = counts.entry((name, about)).or_default();
                        *count += 1;
                        variable.attributes.push(characters(&format!("{name}-{count}"), words.0));
                    }
                    None => left += 1,
                }
            }
        }
        for (tag, name) in [(FILE_LABEL, "file_label"), (FILE_DESCRIPTION, "file_description")] {
            let order: Vec<Id> = self.directory.order.iter().filter(|id| id.0 == tag).copied().collect();
            for id in order {
                let bytes = self.directory.bytes(self.meta, id);
                if let (Some(bytes), Some(root)) = (self.kept(bytes, "an annotation")?, self.model.groups.first_mut()) {
                    root.attributes.push(characters(name, &bytes));
                }
            }
        }
        if left > 0 {
            self.model.notes.push(format!("{left} labels or descriptions are about things that aren't variables: they were left out"));
        }
        Ok(())
    }

    /// What is only known once every variable is.
    fn finish(&mut self) {
        let model = &mut self.model;
        let mut seen: HashMap<String, usize> = HashMap::new();
        for variable in &mut model.variables {
            for (len, &d) in variable.shape.iter_mut().zip(&variable.dimensions) {
                *len = model.dimensions.get(d).map_or(*len, |d| d.len);
            }
            *seen.entry(variable.path.clone()).or_default() += 1;
        }
        let same: usize = seen.values().filter(|&&n| n > 1).sum();
        if same > 0 {
            model.notes.push(format!("{same} variables share a name with another"));
        }
        let palettes = self.directory.of(301).count();
        if palettes > 0 {
            model.notes.push(format!("{palettes} palettes of images were left out"));
        }
        let old = self.directory.order.iter().filter(|id| (202..=203).contains(&id.0)).count();
        let whole = self.directory.of(IMAGE_GROUP).count();
        if old > whole {
            model.notes.push(format!("{} images in an older form were left out", old - whole));
        }
    }
}
