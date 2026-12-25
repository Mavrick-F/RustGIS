//! Prints everything in an HDF5 file as JSON, and writes each dataset's values to a file, to
//! compare with `h5dump`. The crate's README says how to use it.

use std::collections::BTreeMap;
use std::io::{BufWriter, Write};
use std::path::PathBuf;

use rustgis_hdf::hdf5::{Attribute, Class, Datatype, File, Files, Kind, Layout, Object, Order, Target, Value, Values};
use rustgis_hdf::{Control, Error, LocalFile, Source};
use serde_json::{Map, Value as Json, json};

struct Options {
    out: Option<PathBuf>,
    /// The most elements of a dataset to print as JSON.
    values: u64,
    threads: usize,
}

/// The files next to the one being read, for what it keeps in others.
struct Siblings(BTreeMap<String, Vec<u8>>);

impl Files for Siblings {
    fn open(&self, name: &str) -> Result<Option<&dyn Source>, Error> {
        Ok(self.0.get(name).map(|bytes| bytes as &dyn Source))
    }
}

struct Dump<'a> {
    src: &'a dyn Source,
    siblings: Siblings,
    file: File,
    options: Options,
    /// The first path that led to each object.
    seen: BTreeMap<u64, String>,
    objects: Vec<Json>,
    datasets: usize,
    errors: usize,
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let mut options = Options { out: None, values: 0, threads: 1 };
    let mut path = None;
    let mut siblings = Siblings(BTreeMap::new());
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--out" => options.out = args.next().map(PathBuf::from),
            "--values" => options.values = args.next().and_then(|n| n.parse().ok()).unwrap_or(u64::MAX),
            "--threads" => options.threads = args.next().and_then(|n| n.parse().ok()).unwrap_or(1),
            "--sibling" => {
                let sibling = PathBuf::from(args.next().unwrap_or_default());
                let name = sibling.file_name().map(|name| name.to_string_lossy().into_owned());
                siblings.0.insert(name.unwrap_or_default(), std::fs::read(&sibling)?);
            }
            _ => path = Some(arg),
        }
    }
    let Some(path) = path else {
        return Err("usage: h5dump_like FILE [--out DIR] [--values MAX] [--threads N] [--sibling FILE]...".into());
    };
    if let Some(out) = &options.out {
        std::fs::create_dir_all(out)?;
    }
    let bytes = LocalFile::open(std::path::Path::new(&path))?;
    let file = File::open(&bytes)?;
    let (superblock, user_block) = (file.superblock_version(), file.user_block());
    let notes = file.notes().to_vec();
    let mut dump = Dump { src: &bytes, siblings, options, seen: BTreeMap::new(), objects: Vec::new(), datasets: 0, errors: 0, file };
    let root = dump.file.root_address();
    dump.object("/", root);
    let whole = json!({
        "superblock": superblock, "user_block": user_block, "notes": notes,
        "errors": dump.errors, "objects": dump.objects,
    });
    writeln!(std::io::stdout().lock(), "{whole:#}")?;
    if dump.errors > 0 {
        eprintln!("{path}: {} part(s) could not be read", dump.errors);
        std::process::exit(2);
    }
    Ok(())
}

impl Dump<'_> {
    fn failed(&mut self, error: &Error) -> Json {
        self.errors += 1;
        json!(error.to_string())
    }

    fn object(&mut self, path: &str, address: u64) {
        let mut entry = Map::new();
        entry.insert("path".into(), json!(path));
        if let Some(first) = self.seen.get(&address) {
            entry.insert("same_as".into(), json!(first));
            self.objects.push(Json::Object(entry));
            return;
        }
        self.seen.insert(address, path.to_owned());
        entry.insert("address".into(), json!(address));
        let object = match self.file.object_at(self.src, address) {
            Ok(object) => object,
            Err(error) => {
                entry.insert("error".into(), self.failed(&error));
                self.objects.push(Json::Object(entry));
                return;
            }
        };
        let kind = object.kind();
        entry.insert("kind".into(), json!(format!("{kind:?}").to_lowercase()));
        if let Ok(Some(comment)) = object.comment(self.src) {
            entry.insert("comment".into(), json!(comment));
        }
        if let Ok(Some(time)) = object.modified(self.src) {
            entry.insert("modified".into(), json!(time));
        }
        match object.attributes(self.src) {
            Ok(attributes) => {
                let all: Vec<Json> = attributes.iter().map(|a| self.attribute(a)).collect();
                entry.insert("attributes".into(), json!(all));
            }
            Err(error) => {
                entry.insert("attributes_error".into(), self.failed(&error));
            }
        }
        match kind {
            Kind::Dataset => {
                if let Err(error) = self.dataset(&object, &mut entry) {
                    entry.insert("error".into(), self.failed(&error));
                }
            }
            Kind::Datatype => match object.datatype(self.src) {
                Ok(datatype) => {
                    entry.insert("datatype".into(), describe(&datatype));
                }
                Err(error) => {
                    entry.insert("error".into(), self.failed(&error));
                }
            },
            _ => {}
        }
        let links = object.links(self.src);
        let mut next = Vec::new();
        match links {
            Ok(links) => {
                let mut all = Vec::new();
                for link in links {
                    let target = match link.target {
                        Target::Object(address) => {
                            next.push((format!("{}/{}", path.trim_end_matches('/'), link.name), address));
                            json!({ "object": address })
                        }
                        Target::Soft(path) => json!({ "soft": path }),
                        Target::External { file, path } => json!({ "external": [file, path] }),
                        Target::Other { kind, data } => json!({ "type": kind, "data": hex(&data) }),
                    };
                    all.push(json!({ "name": link.name, "order": link.order, "target": target }));
                }
                if kind == Kind::Group {
                    entry.insert("links".into(), json!(all));
                }
            }
            Err(error) => {
                entry.insert("links_error".into(), self.failed(&error));
            }
        }
        self.objects.push(Json::Object(entry));
        for (path, address) in next {
            self.object(&path, address);
        }
    }

    fn attribute(&mut self, attribute: &Attribute) -> Json {
        let mut entry = Map::new();
        entry.insert("name".into(), json!(attribute.name));
        entry.insert("order".into(), json!(attribute.order));
        entry.insert("shape".into(), shape(attribute.space.shape(), attribute.space == rustgis_hdf::hdf5::Dataspace::Null));
        entry.insert("datatype".into(), describe(&attribute.datatype));
        match attribute.read(self.src) {
            Ok(values) => {
                entry.insert("values".into(), self.values(&values));
            }
            Err(error) => {
                entry.insert("error".into(), self.failed(&error));
            }
        }
        Json::Object(entry)
    }

    fn values(&mut self, values: &Values) -> Json {
        let all: Result<Vec<Json>, Error> = values.values().map(|v| v.map(|v| element(&v))).collect();
        match all {
            Ok(all) => json!(all),
            Err(error) => json!({ "error": self.failed(&error) }),
        }
    }

    fn dataset(&mut self, object: &Object, entry: &mut Map<String, Json>) -> Result<(), Error> {
        let dataset = object.dataset_with(self.src, &self.siblings)?;
        let null = *dataset.dataspace() == rustgis_hdf::hdf5::Dataspace::Null;
        entry.insert("shape".into(), shape(dataset.shape(), null));
        entry.insert("max_shape".into(), json!(dataset.max_shape()));
        entry.insert("datatype".into(), describe(dataset.datatype()));
        entry.insert(
            "layout".into(),
            match dataset.layout() {
                Layout::Compact => json!("compact"),
                Layout::Contiguous { address, size } => json!({ "contiguous": { "address": address, "size": size } }),
                Layout::Chunked(chunk) => json!({ "chunked": chunk }),
                Layout::External(files) => {
                    json!({ "external": files.iter().map(|f| json!([f.name, f.offset, f.size])).collect::<Vec<_>>() })
                }
                Layout::Virtual(mappings) => json!({ "virtual": mappings.iter().map(|m| json!([m.file, m.dataset])).collect::<Vec<_>>() }),
            },
        );
        let filters = dataset.filters().iter().map(|f| json!({ "id": f.id, "name": f.name, "client": f.client }));
        entry.insert("filters".into(), filters.collect());
        entry.insert("fill".into(), json!(dataset.fill().value.as_deref().map(hex)));
        let control = Control { threads: self.options.threads, ..Control::default() };
        // In pieces, so that a dataset needs no memory for all of it.
        let count = dataset.shape().iter().product::<u64>();
        let print = count <= self.options.values;
        let names = [format!("{}.bin", self.datasets), format!("{}.le.bin", self.datasets)];
        let failed = |e: std::io::Error| Error::Format(format!("the output can't be written: {e}"));
        let mut files = Vec::new();
        for name in self.options.out.iter().flat_map(|out| names.iter().map(|name| out.join(name))) {
            files.push(BufWriter::new(std::fs::File::create(name).map_err(failed)?));
        }
        let (mut differs, mut little_endian) = (false, true);
        let mut printed = Vec::new();
        let mut notes: Vec<String> = Vec::new();
        for piece in dataset.pieces(64 << 20) {
            let values = dataset.read_with(self.src, &self.siblings, &piece, &control)?;
            notes.extend(values.notes().iter().filter(|note| !notes.contains(note)).cloned().collect::<Vec<_>>());
            if let [stored, little] = files.as_mut_slice() {
                stored.write_all(values.bytes()).map_err(failed)?;
                match values.to_le_bytes() {
                    Ok(bytes) => {
                        differs |= bytes != values.bytes();
                        little.write_all(&bytes).map_err(failed)?;
                    }
                    Err(_) => little_endian = false,
                }
            }
            if print {
                match values.values().map(|v| v.map(|v| element(&v))).collect::<Result<Vec<Json>, Error>>() {
                    Ok(values) => printed.extend(values),
                    Err(error) => printed.push(json!({ "error": self.failed(&error) })),
                }
            }
        }
        for file in &mut files {
            file.flush().map_err(failed)?;
        }
        if !notes.is_empty() {
            entry.insert("notes".into(), json!(notes));
        }
        if let Some(out) = &self.options.out {
            entry.insert("data".into(), json!(names[0]));
            if differs && little_endian {
                entry.insert("data_le".into(), json!(names[1]));
            } else {
                std::fs::remove_file(out.join(&names[1])).map_err(failed)?;
            }
        }
        self.datasets += 1;
        if print {
            entry.insert("values".into(), json!(printed));
        }
        Ok(())
    }
}

fn shape(shape: &[u64], null: bool) -> Json {
    if null { Json::Null } else { json!(shape) }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn number(x: f64) -> Json {
    if x.is_nan() {
        json!("nan")
    } else if x.is_infinite() {
        json!(if x > 0.0 { "inf" } else { "-inf" })
    } else {
        json!(x)
    }
}

fn element(value: &Value) -> Json {
    match value {
        Value::Integer(n) => json!(i64::try_from(*n).map_or_else(|_| json!(n.to_string()), |n| json!(n))),
        Value::Float(x) => number(*x),
        Value::Text(text) => json!(text),
        Value::Unset => Json::Null,
        Value::Bytes(bytes) => json!({ "bytes": hex(bytes) }),
        Value::Enum(n, name) => json!({ "enum": n.to_string(), "name": name }),
        Value::Compound(members) => Json::Array(members.iter().map(|(name, value)| json!([name, element(value)])).collect()),
        Value::List(values) => values.iter().map(element).collect(),
        Value::Complex(re, im) => json!({ "complex": [number(*re), number(*im)] }),
        Value::Object(address) => json!({ "object": address }),
        Value::Region { object, region } => json!({ "region": object, "selection": format!("{region:?}") }),
        Value::Attribute { object, name } => json!({ "attribute": name, "object": object }),
        Value::Elsewhere { file, reference } => json!({ "file": file, "reference": element(reference) }),
    }
}

fn order(order: Order) -> &'static str {
    match order {
        Order::Little => "LE",
        Order::Big => "BE",
        Order::Vax => "VAX",
    }
}

fn describe(datatype: &Datatype) -> Json {
    let class = match &datatype.class {
        Class::Fixed { order: o, signed, offset, precision, .. } => {
            json!({ "integer": order(*o), "signed": signed, "offset": offset, "precision": precision })
        }
        Class::Float(f) => json!({
            "float": order(f.order), "offset": f.offset, "precision": f.precision, "sign": f.sign,
            "exponent": [f.exponent, f.exponent_size, f.bias], "mantissa": [f.mantissa, f.mantissa_size],
            "normalization": format!("{:?}", f.normalization),
        }),
        Class::Time { order: o, precision } => json!({ "time": order(*o), "precision": precision }),
        Class::Text { pad, charset } => json!({ "text": format!("{pad:?}"), "charset": format!("{charset:?}") }),
        Class::Bitfield { order: o, offset, precision, .. } => {
            json!({ "bitfield": order(*o), "offset": offset, "precision": precision })
        }
        Class::Opaque { tag } => json!({ "opaque": tag }),
        Class::Compound(members) => {
            json!({ "compound": members.iter().map(|m| json!([m.name, m.offset, describe(&m.datatype)])).collect::<Vec<_>>() })
        }
        Class::Reference(kind) => json!({ "reference": format!("{kind:?}") }),
        Class::Enum { base, members } => json!({
            "enum": describe(base),
            "members": members.iter().map(|(name, value)| json!([name, hex(value)])).collect::<Vec<_>>(),
        }),
        Class::Sequence(base) => json!({ "vlen": describe(base) }),
        Class::VarText { pad, charset } => json!({ "vlen_text": format!("{pad:?}"), "charset": format!("{charset:?}") }),
        Class::Array { shape, base } => json!({ "array": shape, "of": describe(base) }),
        Class::Complex(base) => json!({ "complex": describe(base) }),
    };
    json!({ "size": datatype.size, "class": class, "named_at": datatype.committed })
}
