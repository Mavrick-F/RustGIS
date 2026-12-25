//! Prints a NetCDF file as `ncdump` does (NetCDF 4.9), to compare the two byte for byte:
//! `ncdump_like [-h] [-p FLOAT_DIGITS[,DOUBLE_DIGITS]] [-v NAME,...] [-n NAME] FILE`.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Mutex;

use rustgis_hdf::hdf5::Files;
use rustgis_hdf::netcdf::{Attribute, Dimension, File, Format, Selection, Type, UserKind, Value, Values, Variable};
use rustgis_hdf::{Control, Error, Source};

type Failure = Box<dyn std::error::Error>;

const USAGE: &str = "usage: ncdump_like [-h] [-p FLOAT_DIGITS[,DOUBLE_DIGITS]] [-v NAME,...] [-n NAME] FILE";
const SECTIONS: [&str; 5] = ["types", "dimensions", "variables", "data", "group"];
/// A line is broken before a value that would take it past this.
const LINE: usize = 78;
/// About how many bytes of a variable are held at once.
const PIECE: u64 = 32 << 20;

/// The other files that the one being read names, found from its folder.
struct Siblings {
    folder: PathBuf,
    read: Mutex<BTreeMap<String, Option<&'static Vec<u8>>>>,
}

impl Siblings {
    fn of(path: &Path) -> Self {
        Self { folder: path.parent().unwrap_or(Path::new("")).to_owned(), read: Mutex::default() }
    }
}

impl Files for Siblings {
    fn open(&self, name: &str) -> Result<Option<&dyn Source>, Error> {
        let mut read = self.read.lock().map_err(|_| Error::Read("a thread stopped".into()))?;
        let bytes = read.entry(name.to_owned()).or_insert_with(|| {
            let bytes = fs::read(self.folder.join(name)).ok()?;
            // Kept until the program ends, like the file itself.
            Some(&*Box::leak(Box::new(bytes)))
        });
        Ok((*bytes).map(|bytes| bytes as &dyn Source))
    }
}

struct Options {
    header_only: bool,
    float_digits: Option<usize>,
    double_digits: Option<usize>,
    only: Option<Vec<String>>,
}

impl Options {
    fn float_digits(&self) -> usize {
        self.float_digits.unwrap_or(7)
    }

    fn double_digits(&self) -> usize {
        self.double_digits.unwrap_or(15)
    }
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("ncdump_like: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), Failure> {
    let mut options = Options { header_only: false, float_digits: None, double_digits: None, only: None };
    let (mut path, mut name) = (None, None);
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = || args.next().ok_or(USAGE);
        match arg.as_str() {
            "-h" => options.header_only = true,
            "-p" => {
                let digits = value()?;
                let (float, double) = digits.split_once(',').unwrap_or((&digits, ""));
                options.float_digits = Some(float.parse()?);
                if !double.is_empty() {
                    options.double_digits = Some(double.parse()?);
                }
            }
            "-v" => options.only = Some(value()?.split(',').map(str::to_owned).collect()),
            "-n" => name = Some(value()?),
            _ if arg.starts_with('-') => return Err(USAGE.into()),
            _ => path = Some(arg),
        }
    }
    let path = path.ok_or(USAGE)?;
    let stem = Path::new(&path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let stem = stem.rsplit_once('.').map_or(stem.as_str(), |(stem, _)| stem).to_owned();
    let bytes = fs::read(&path)?;
    let siblings = Siblings::of(Path::new(&path));
    let file = File::open_with(&bytes, Some(&siblings))?;
    for note in &file.notes {
        eprintln!("note: {note}");
    }
    let mut dump = Dump { file: &file, src: &bytes, files: &siblings, options, out: BufWriter::new(io::stdout().lock()), column: 0 };
    writeln!(dump.out, "netcdf {} {{", escape_name(&name.unwrap_or(stem)))?;
    dump.group(0, 0)?;
    writeln!(dump.out, "}}")?;
    dump.out.flush()?;
    Ok(())
}

struct Dump<'a> {
    file: &'a File,
    src: &'a dyn Source,
    files: &'a dyn Files,
    options: Options,
    out: BufWriter<io::StdoutLock<'a>>,
    /// Where `ncdump` takes the line to be: it goes on counting from one attribute to the next.
    column: usize,
}

impl Dump<'_> {
    fn group(&mut self, index: usize, depth: usize) -> Result<(), Failure> {
        let file = self.file;
        let group = &file.groups[index];
        let pad = " ".repeat(2 * depth);
        let types: Vec<usize> = group.types.iter().copied().filter(|&t| file.types[t].named).collect();
        if !types.is_empty() {
            writeln!(self.out, "{pad}types:")?;
            for t in types {
                let text = self.type_text(t, &pad);
                writeln!(self.out, "{text}")?;
            }
        }
        if !group.dimensions.is_empty() {
            let used = |d: usize| {
                let made_up = file.dimensions[d].name.starts_with("phony_dim_");
                !made_up || file.variables.iter().any(|v| !v.foreign && v.dimensions.contains(&d))
            };
            let dimensions: Vec<&Dimension> = group.dimensions.iter().filter(|&&d| used(d)).map(|&d| &file.dimensions[d]).collect();
            if !dimensions.is_empty() {
                writeln!(self.out, "{pad}dimensions:")?;
            }
            for d in dimensions {
                let name = escape_name(&d.name);
                if d.unlimited {
                    writeln!(self.out, "{pad}\t{name} = UNLIMITED ; // ({} currently)", d.len)?;
                } else {
                    writeln!(self.out, "{pad}\t{name} = {} ;", d.len)?;
                }
            }
        }
        let variables: Vec<usize> = group.variables.iter().copied().filter(|&v| !file.variables[v].foreign).collect();
        if !variables.is_empty() {
            writeln!(self.out, "{pad}variables:")?;
        }
        for &v in &variables {
            let v = &file.variables[v];
            let name = escape_name(&v.name);
            write!(self.out, "{pad}\t{} {name}", self.type_name(v.datatype, index))?;
            if !v.dimensions.is_empty() {
                let names: Vec<String> = v.dimensions.iter().map(|&d| self.dimension_name(index, d)).collect();
                write!(self.out, "({})", names.join(", "))?;
            }
            writeln!(self.out, " ;")?;
            for a in &v.attributes {
                self.attribute(&pad, &name, index, a)?;
            }
        }
        if group.attributes.iter().any(|a| self.is_shown(a)) {
            let what = if depth == 0 { "global" } else { "group" };
            writeln!(self.out, "\n{pad}// {what} attributes:")?;
            for a in &group.attributes {
                self.attribute(&pad, "", index, a)?;
            }
        }
        if !self.options.header_only {
            let wanted = |v: &Variable| {
                self.options
                    .only
                    .as_ref()
                    .is_none_or(|only| only.iter().any(|name| *name == v.name || name.trim_start_matches('/') == v.path))
            };
            let wanted: Vec<usize> = variables.into_iter().filter(|&v| wanted(&file.variables[v])).collect();
            if !wanted.is_empty() {
                writeln!(self.out, "{pad}data:")?;
                for v in wanted {
                    self.data(v, &pad)?;
                }
            }
        }
        for &child in &group.groups {
            writeln!(self.out, "\n{pad}group: {} {{", escape_name(&file.groups[child].name))?;
            self.group(child, depth + 1)?;
            writeln!(self.out, "{pad}  }} // group {}", escape_name(&file.groups[child].name))?;
        }
        Ok(())
    }

    /// A type's name, with its path when the group it is used in isn't inside the type's.
    fn type_name(&self, datatype: Type, group: usize) -> String {
        match datatype {
            Type::User(t) => {
                let t = &self.file.types[t];
                let named =
                    |g: &usize| self.file.groups[*g].types.iter().any(|&n| self.file.types[n].named && self.file.types[n].name == t.name);
                let nearest = std::iter::successors(Some(group), |&g| self.file.groups[g].parent).find(named);
                // One with the same content there does as well.
                let same = |g: usize| {
                    self.file.groups[g].types.iter().map(|&n| &self.file.types[n]).any(|n| n.named && n.name == t.name && n.kind == t.kind)
                };
                if nearest.is_some_and(same) {
                    return escape_name(&t.name);
                }
                let path = &self.file.groups[t.group].path;
                format!("{}/{}", if path == "/" { "" } else { path }, escape_name(&t.name))
            }
            simple => simple.name().to_owned(),
        }
    }

    fn type_text(&self, index: usize, pad: &str) -> String {
        let t = &self.file.types[index];
        let name = escape_name(&t.name);
        match &t.kind {
            UserKind::Compound(members) => {
                let mut text = format!("{pad}  compound {name} {{\n");
                for m in members {
                    let shape: Vec<String> = m.shape.iter().map(u32::to_string).collect();
                    let shape = if shape.is_empty() { String::new() } else { format!("({})", shape.join(", ")) };
                    text += &format!("{pad}    {} {}{shape} ;\n", self.type_name(m.datatype, t.group), escape_name(&m.name));
                }
                text + &format!("{pad}  }}; // {name}")
            }
            UserKind::Enum { base, members } => {
                let shown = |value: i128| if *base == Type::UInt64 { value as i64 as i128 } else { value };
                let members: Vec<String> =
                    members.iter().map(|(name, value)| format!("{} = {}", escape_name(name), shown(*value))).collect();
                let start = format!("{pad}  {} enum {name} {{", base.name());
                let mut text = Vec::new();
                let mut lines = Lines { out: &mut text, at: start.len(), pad: pad.len() + 2 };
                for (i, member) in members.iter().enumerate() {
                    lines.value(member, i + 1 == members.len());
                }
                format!("{start}{}}} ;", String::from_utf8_lossy(&text))
            }
            UserKind::Vlen(base) => format!("{pad}  {}(*) {name} ;", self.type_name(*base, t.group)),
            UserKind::Opaque(size) => format!("{pad}  opaque({size}) {name} ;"),
        }
    }

    /// A dimension's name, with its path when a nearer group has one of the same name.
    fn dimension_name(&self, group: usize, dimension: usize) -> String {
        let d = &self.file.dimensions[dimension];
        let mut at = Some(group);
        while let Some(g) = at {
            let group = &self.file.groups[g];
            if let Some(&nearest) = group.dimensions.iter().find(|&&n| self.file.dimensions[n].name == d.name) {
                if nearest == dimension {
                    return escape_name(&d.name);
                }
                break;
            }
            at = group.parent;
        }
        let path = &self.file.groups[d.group].path;
        format!("{}/{}", if path == "/" { "" } else { path }, escape_name(&d.name))
    }

    fn is_shown(&self, a: &Attribute) -> bool {
        !matches!(a.datatype, Type::User(t) if !self.file.types[t].named)
    }

    fn attribute(&mut self, pad: &str, owner: &str, group: usize, a: &Attribute) -> Result<(), Failure> {
        if !self.is_shown(a) {
            return Ok(());
        }
        let name = escape_name(&a.name);
        write!(self.out, "{pad}\t\t")?;
        if a.datatype == Type::String || matches!(a.datatype, Type::User(_)) && !a.values.is_empty() {
            write!(self.out, "{} ", self.type_name(a.datatype, group))?;
        }
        // A word that starts a section would be taken for one next to a colon.
        let gap = if SECTIONS.contains(&owner) { " " } else { "" };
        write!(self.out, "{owner}{gap}:{name} = ")?;
        if let Values::Char(text) = &a.values {
            // Classic files' text is shown a line at a time.
            let split = !matches!(self.file.format, Format::NetCdf4);
            self.out.write_all(&quote(text, split.then_some("\n\t\t\t"), false))?;
        } else if a.values.is_empty() {
            write!(self.out, "\"\"")?;
        } else {
            let count = a.values.len();
            let kind = if let Type::User(t) = a.datatype { Some(&self.file.types[t].kind) } else { None };
            let wraps = matches!(kind, Some(UserKind::Compound(_) | UserKind::Vlen(_)));
            let mut text_out = Vec::new();
            let mut lines = Lines { out: &mut text_out, at: self.column, pad: pad.len() };
            for i in 0..count {
                let text = match &a.values {
                    Values::Byte(v) => format!("{}b", v[i]),
                    Values::Short(v) => format!("{}s", v[i]),
                    Values::Int(v) => v[i].to_string(),
                    Values::UByte(v) => format!("{}UB", v[i]),
                    Values::UShort(v) => format!("{}US", v[i]),
                    Values::UInt(v) => format!("{}U", v[i]),
                    Values::Int64(v) => format!("{}LL", v[i]),
                    Values::UInt64(v) => format!("{}ULL", v[i]),
                    Values::Float(v) => format!("{}f", with_point(general(v[i].into(), self.options.float_digits()))),
                    Values::Double(v) => with_point(general(v[i], self.options.double_digits())),
                    Values::String(v) => string_text(v[i].as_deref()),
                    Values::User(v) => self.value(&v[i], a.datatype),
                    Values::Char(_) => String::new(),
                };
                if wraps {
                    lines.value(&text, i + 1 == count);
                } else {
                    lines.raw(&text);
                    lines.raw(if i + 1 < count { ", " } else { "" });
                }
            }
            self.column = lines.at;

            self.out.write_all(&text_out)?;
        }
        writeln!(self.out, " ;")?;
        Ok(())
    }

    /// A value of one of the file's own types, or a part of one.
    fn value(&self, value: &Value, datatype: Type) -> String {
        let user = match datatype {
            Type::User(t) => Some(&self.file.types[t].kind),
            _ => None,
        };
        match (value, user) {
            (Value::Compound(parts), Some(UserKind::Compound(members))) => {
                let parts = parts.iter().zip(members).map(|((_, part), member)| match part {
                    Value::List(list) if !member.shape.is_empty() => {
                        if member.datatype == Type::Char {
                            // Rows of text.
                            let bytes: Vec<u8> = list
                                .iter()
                                .map(|c| match c {
                                    Value::Text(c) => char_byte(c),
                                    _ => 0,
                                })
                                .collect();
                            let row = member.shape.last().map_or(1, |&n| n.max(1) as usize);
                            let rows: Vec<String> =
                                bytes.chunks(row).map(|r| String::from_utf8_lossy(&quote(r, None, true)).into_owned()).collect();
                            return format!("{{{}}}", rows.join(", "));
                        }
                        let list: Vec<String> = list.iter().map(|v| self.value(v, member.datatype)).collect();
                        format!("{{{}}}", list.join(", "))
                    }
                    part => self.value(part, member.datatype),
                });
                format!("{{{}}}", parts.collect::<Vec<_>>().join(", "))
            }
            (Value::List(list), Some(UserKind::Vlen(base))) => {
                let list = list.iter().map(|v| match v {
                    // Characters in a list have no quotes.
                    Value::Text(c) if *base == Type::Char => {
                        let text = String::from_utf8_lossy(&escape(&[char_byte(c)], true)).into_owned();
                        text.trim_start_matches('"').trim_end_matches('"').to_owned()
                    }
                    v => self.value(v, *base),
                });
                let list: Vec<String> = list.collect();
                format!("{{{}}}", list.join(", "))
            }
            (Value::Enum(_, name), _) => name.clone().unwrap_or_else(|| "_UNDEFINED".into()),
            (Value::Bytes(bytes), _) => format!("0X{}", bytes.iter().map(|b| format!("{b:02X}")).collect::<String>()),
            (Value::Text(text), _) => string_text(Some(text)),
            (Value::Unset, _) => string_text(None),
            (Value::Integer(n), _) => n.to_string(),
            (Value::Float(n), _) if datatype == Type::Float => float_data(*n, self.options.float_digits()),
            (Value::Float(n), _) => general(*n, self.options.double_digits()),
            (value, _) => format!("{value:?}"),
        }
    }

    fn data(&mut self, index: usize, pad: &str) -> Result<(), Failure> {
        let v = &self.file.variables[index];
        // A variable with no values isn't mentioned.
        if v.shape.contains(&0) {
            return Ok(());
        }
        let name = escape_name(&v.name);
        let rank = v.shape.len();
        write!(self.out, "\n{pad} {name} =")?;
        let mut text = Vec::new();
        let mut lines = Lines { out: &mut text, at: pad.len() + v.name.len() + 4, pad: pad.len() };
        if rank <= 1 {
            lines.raw(" ");
        }
        let formats = Formats::new(v, &self.options);
        let row = v.shape.last().copied().unwrap_or(1);
        let unlimited: Vec<bool> = v.dimensions.iter().map(|&d| self.file.dimensions[d].unlimited).collect();
        let rows = v.shape.iter().rev().skip(1).product::<u64>();
        let mut row_text = RowText::default();
        let mut done = 0_u64;
        // Where in its row the next value is.
        let mut at = 0_u64;
        // Values of the file's own types take several times what they do in the file.
        let element = match v.datatype {
            Type::User(_) => self.file.dataset(index).map_or(64, |d| d.datatype().size.saturating_mul(16)),
            Type::String => 64,
            simple => simple.size(),
        };
        for selection in pieces(v, element) {
            let (values, notes) = self.file.read_with(self.src, Some(self.files), index, &selection, &Control::default())?;
            for note in notes {
                eprintln!("note: {}: {note}", v.path);
            }
            for i in 0..values.len() {
                if at == 0 {
                    if rank > 1 {
                        lines.new_row();
                    }
                    let braces = edges(&v.shape, &unlimited, done, false);
                    lines.raw(&"{".repeat(braces));
                    lines.at += braces;
                }
                at += 1;
                let last = at == row;
                let ends = if last { edges(&v.shape, &unlimited, done, true) } else { 0 };
                if let Values::Char(bytes) = &values {
                    row_text.push(bytes[i], lines.out);
                    if last {
                        row_text.end(lines.out);
                        lines.raw(&"}".repeat(ends));
                    }
                } else {
                    let mut text = formats.text(self, &values, i, v.datatype);
                    text += &"}".repeat(ends);
                    lines.value(&text, last);
                }
                if last {
                    at = 0;
                    done += 1;
                    if done < rows {
                        lines.raw(",");
                    }
                }
                if lines.out.len() > 1 << 16 {
                    self.out.write_all(lines.out)?;
                    lines.out.clear();
                }
            }
        }
        self.column = lines.at;
        self.out.write_all(lines.out)?;
        writeln!(self.out, " ;")?;
        Ok(())
    }
}

/// A row of characters as it is written, so a long one is never held.
#[derive(Default)]
struct RowText {
    started: bool,
    /// Zeros that count only if something follows them.
    zeros: u64,
    /// Whether the last character ended a line.
    line_ended: bool,
}

impl RowText {
    fn push(&mut self, byte: u8, out: &mut Vec<u8>) {
        if !self.started {
            out.push(b'"');
            self.started = true;
        }
        if byte == 0 {
            self.zeros += 1;
            return;
        }
        for _ in 0..std::mem::take(&mut self.zeros) {
            self.write(0, out);
        }
        self.write(byte, out);
    }

    fn write(&mut self, byte: u8, out: &mut Vec<u8>) {
        if std::mem::take(&mut self.line_ended) {
            out.extend(b"\",\n    \"");
        }
        escape_byte(byte, true, out);
        self.line_ended = byte == b'\n';
    }

    fn end(&mut self, out: &mut Vec<u8>) {
        if std::mem::take(&mut self.line_ended) {
            out.extend(b"\",\n    \"");
        }
        out.push(b'"');
        *self = Self::default();
    }
}

/// A variable in pieces that follow each other in its order, each of a limited size and of whole
/// chunks where that fits.
fn pieces(v: &Variable, element: usize) -> impl Iterator<Item = Selection> + use<> {
    let shape = v.shape.clone();
    let size = element.max(16) as u64;
    let rank = shape.len();
    // The outermost dimension to cut: an index of the one before it is too much for a piece.
    let inner = |axis: usize| shape.iter().skip(axis + 1).fold(size, |n, &len| n.saturating_mul(len));
    let axis = (0..rank).find(|&axis| inner(axis) <= PIECE);
    let cut = axis.map(|axis| {
        let step = (PIECE / inner(axis)).max(1);
        let chunk = v.chunk_shape.as_ref().map_or(1, |c| c[axis].max(1));
        (axis, if chunk <= step { step / chunk * chunk } else { step })
    });
    let mut next = Some(vec![0; rank]);
    std::iter::from_fn(move || {
        let start = next.take()?;
        let mut selection = Selection::all(&shape);
        let Some((axis, step)) = cut else { return Some(selection) };
        selection.count.iter_mut().take(axis).for_each(|n| *n = 1);
        selection.count[axis] = step.min(shape[axis] - start[axis]);
        selection.start.clone_from(&start);
        // The next start, carried over to the dimensions before.
        let mut start = start;
        start[axis] += step;
        for i in (0..=axis).rev() {
            if start[i] < shape[i] {
                next = Some(start);
                break;
            }
            start[i] = 0;
            if i > 0 {
                start[i - 1] += 1;
            }
        }
        Some(selection)
    })
}

/// How many unlimited dimensions after the first start, or end, at a row: each is in braces.
fn edges(shape: &[u64], unlimited: &[bool], row: u64, end: bool) -> usize {
    let mut row = row;
    let mut count = 0;
    let mut at_edge = true;
    for i in (1..shape.len()).rev() {
        if !at_edge {
            break;
        }
        if unlimited[i] {
            count += 1;
        }
        // Whether the next dimension out is also at its edge.
        let len = shape[i - 1];
        at_edge = row % len == if end { len - 1 } else { 0 };
        row /= len;
    }
    count
}

/// Values of a variable broken into lines.
struct Lines<'a> {
    out: &'a mut Vec<u8>,
    at: usize,
    pad: usize,
}

impl Lines<'_> {
    fn raw(&mut self, text: &str) {
        self.out.extend(text.as_bytes());
    }

    fn new_row(&mut self) {
        self.raw("\n  ");
        self.at = 2 + self.pad;
    }

    fn value(&mut self, text: &str, last: bool) {
        // The comma and space count, and what is as short as they are never starts a line.
        let len = text.len() + if last { 0 } else { 2 };
        if self.at + len > LINE && len > 2 {
            self.raw("\n    ");
            self.raw(&" ".repeat(self.pad));
            self.at = 4 + self.pad;
        }
        self.raw(text);
        if !last {
            self.raw(", ");
        }
        self.at += len;
    }
}

/// How a variable's values are written.
struct Formats {
    float_digits: usize,
    double_digits: usize,
    /// The variable's `C_format`, such as `%.2f`. Digits given to the program go before it.
    format: Option<CFormat>,
    fill: Option<Values>,
}

impl Formats {
    fn new(v: &Variable, options: &Options) -> Self {
        let given = match v.datatype {
            Type::Float => options.float_digits.is_some(),
            Type::Double => options.double_digits.is_some(),
            _ => false,
        };
        let format = v.attribute("C_format").and_then(Values::text).filter(|_| !given).map(|f| CFormat::parse(&f));
        let fill = match v.attribute("_FillValue") {
            Some(fill) => Some(fill.clone()),
            // Every byte is a value unless the file says otherwise.
            None if matches!(v.datatype, Type::Byte | Type::UByte) => None,
            None => v.datatype.default_fill(),
        };
        Self { float_digits: options.float_digits(), double_digits: options.double_digits(), format, fill }
    }

    fn text(&self, dump: &Dump<'_>, values: &Values, i: usize, datatype: Type) -> String {
        // `ncdump` takes the number next to the fill value for it as well.
        macro_rules! is_fill {
            ($v:expr, $fill:expr, $t:ident) => {
                $fill == $v || $fill.is_nan() && $v.is_nan() || ($v - $fill).abs() <= $t::EPSILON * $v.abs().min($fill.abs())
            };
        }
        macro_rules! or_fill {
            ($v:expr, $variant:ident, $text:expr) => {
                match &self.fill {
                    Some(Values::$variant(fill)) if fill.first() == Some(&$v[i]) => "_".to_owned(),
                    _ => $text,
                }
            };
        }
        let integer = |n: i128, wide: bool| match &self.format {
            Some(format) => format.integer(n, wide),
            None => n.to_string(),
        };
        match values {
            Values::Byte(v) => or_fill!(v, Byte, integer(v[i].into(), false)),
            Values::Short(v) => or_fill!(v, Short, integer(v[i].into(), false)),
            Values::Int(v) => or_fill!(v, Int, integer(v[i].into(), false)),
            Values::UByte(v) => or_fill!(v, UByte, integer(v[i].into(), false)),
            Values::UShort(v) => or_fill!(v, UShort, integer(v[i].into(), false)),
            Values::UInt(v) => or_fill!(v, UInt, integer(v[i].into(), false)),
            Values::Int64(v) => or_fill!(v, Int64, integer(v[i].into(), true)),
            Values::UInt64(v) => or_fill!(v, UInt64, integer(v[i].into(), true)),
            Values::Float(v) => match (&self.fill, &self.format) {
                (Some(Values::Float(fill)), _) if fill.first().is_some_and(|&f| is_fill!(v[i], f, f32)) => "_".into(),
                (_, Some(format)) => format.float(v[i].into()),
                _ => float_data(v[i].into(), self.float_digits),
            },
            Values::Double(v) => match (&self.fill, &self.format) {
                (Some(Values::Double(fill)), _) if fill.first().is_some_and(|&f| is_fill!(v[i], f, f64)) => "_".into(),
                (_, Some(format)) => format.float(v[i]),
                _ => general(v[i], self.double_digits),
            },
            Values::String(v) => or_fill!(v, String, string_text(v[i].as_deref())),
            Values::User(v) => or_fill!(v, User, dump.value(&v[i], datatype)),
            Values::Char(v) => (v[i] as char).to_string(),
        }
    }
}

/// A format of C's `printf` for one number.
struct CFormat {
    before: String,
    after: String,
    flags: String,
    width: usize,
    precision: Option<usize>,
    long: bool,
    conversion: char,
}

impl CFormat {
    fn parse(text: &str) -> Self {
        let (before, rest) = text.split_once('%').unwrap_or((text, ""));
        let take = |text: &str, wanted: fn(char) -> bool| {
            let end = text.find(|c| !wanted(c)).unwrap_or(text.len());
            (text[..end].to_owned(), text[end..].to_owned())
        };
        let (flags, rest) = take(rest, |c| "-+ 0#".contains(c));
        let (width, rest) = take(&rest, |c| c.is_ascii_digit());
        let (precision, rest) = match rest.strip_prefix('.') {
            Some(rest) => {
                let (digits, rest) = take(rest, |c| c.is_ascii_digit());
                (Some(digits.parse().unwrap_or(0).min(1000)), rest)
            }
            None => (None, rest),
        };
        let (length, rest) = take(&rest, |c| "hlLqjzt".contains(c));
        let conversion = rest.chars().next();
        Self {
            before: before.to_owned(),
            after: conversion.map_or("", |c| &rest[c.len_utf8()..]).to_owned(),
            flags,
            width: width.parse().unwrap_or(0).min(1000),
            precision,
            long: length.contains(['l', 'j', 'z', 't', 'q']),
            conversion: conversion.unwrap_or('\0'),
        }
    }

    fn pad(&self, negative: bool, prefix: &str, digits: &str, zeros: bool) -> String {
        let sign = match negative {
            true => "-",
            false if self.flags.contains('+') => "+",
            false if self.flags.contains(' ') => " ",
            false => "",
        };
        let missing = self.width.saturating_sub(sign.len() + prefix.len() + digits.len());
        let (left, zero, right) = match () {
            () if self.flags.contains('-') => (0, 0, missing),
            () if self.flags.contains('0') && zeros => (0, missing, 0),
            () => (missing, 0, 0),
        };
        let (left, zero, right) = (" ".repeat(left), "0".repeat(zero), " ".repeat(right));
        format!("{}{left}{sign}{prefix}{zero}{digits}{right}{}", self.before, self.after)
    }

    fn float(&self, n: f64) -> String {
        let precision = self.precision.unwrap_or(6);
        let size = n.abs();
        let digits = match self.conversion.to_ascii_lowercase() {
            _ if !n.is_finite() => if n.is_nan() { "nan" } else { "inf" }.to_owned(),
            'f' => format!("{size:.precision$}"),
            'g' => general(size, precision),
            'e' => {
                let text = format!("{size:.precision$e}");
                let (mantissa, exponent) = text.split_once('e').unwrap_or((&text, "0"));
                let (sign, exponent) = exponent.strip_prefix('-').map_or(('+', exponent), |e| ('-', e));
                format!("{mantissa}e{sign}{exponent:0>2}")
            }
            _ => return String::new(),
        };
        let digits = if self.conversion.is_ascii_uppercase() { digits.to_uppercase() } else { digits };
        self.pad(n.is_sign_negative() && !n.is_nan(), "", &digits, n.is_finite())
    }

    fn integer(&self, n: i128, wide: bool) -> String {
        // As the machine passes it: 32 bits, or 64.
        let low = n as u32;
        let bits = if wide && self.long { n as u64 } else { low.into() };
        let sharp = self.flags.contains('#') && bits != 0;
        let (negative, prefix, digits) = match self.conversion {
            'd' | 'i' => {
                let n = if self.long { i128::from(bits as i64) } else { i128::from(low as i32) };
                (n < 0, "", n.unsigned_abs().to_string())
            }
            'u' => (false, "", bits.to_string()),
            'x' => (false, if sharp { "0x" } else { "" }, format!("{bits:x}")),
            'X' => (false, if sharp { "0X" } else { "" }, format!("{bits:X}")),
            'o' => (false, if sharp { "0" } else { "" }, format!("{bits:o}")),
            _ => return String::new(),
        };
        let digits = format!("{digits:0>width$}", width = self.precision.unwrap_or(1));
        self.pad(negative, prefix, &digits, self.precision.is_none())
    }
}

/// The byte of one character, 0 when it is empty.
fn char_byte(text: &str) -> u8 {
    text.chars().next().and_then(|c| u8::try_from(u32::from(c)).ok()).unwrap_or(0)
}

fn float_data(n: f64, digits: usize) -> String {
    let text = general(n, digits);
    if n.is_finite() { text } else { text + "f" }
}

/// A number as C's `%.{digits}g` writes it.
fn general(n: f64, digits: usize) -> String {
    if n.is_nan() {
        return "NaN".into();
    }
    if n.is_infinite() {
        return if n > 0.0 { "Infinity".into() } else { "-Infinity".into() };
    }
    let digits = digits.max(1);
    let exact = format!("{:.*e}", digits - 1, n);
    let (mantissa, exponent) = exact.split_once('e').unwrap_or((&exact, "0"));
    let exponent: i32 = exponent.parse().unwrap_or(0);
    let trim = |text: &str| {
        if text.contains('.') { text.trim_end_matches('0').trim_end_matches('.').to_owned() } else { text.to_owned() }
    };
    if exponent < -4 || exponent >= digits as i32 {
        let sign = if exponent < 0 { '-' } else { '+' };
        return format!("{}e{sign}{:02}", trim(mantissa), exponent.abs());
    }
    trim(&format!("{:.*}", (digits as i32 - 1 - exponent).max(0) as usize, n))
}

/// A number in an attribute always has a point, which tells it from an integer.
fn with_point(text: String) -> String {
    if text.contains('.') || !text.ends_with(|c: char| c.is_ascii_digit()) {
        return text;
    }
    match text.split_once('e') {
        Some((mantissa, exponent)) => format!("{mantissa}.e{exponent}"),
        None => text + ".",
    }
}

fn string_text(text: Option<&str>) -> String {
    match text {
        Some(text) => String::from_utf8_lossy(&escape(text.as_bytes(), false)).into_owned(),
        None => "NIL".into(),
    }
}

/// Text in quotes, without the zeros that pad it; broken after each line's end when there is
/// something to put there.
fn quote(text: &[u8], line_end: Option<&str>, ascii: bool) -> Vec<u8> {
    let end = text.iter().rposition(|&b| b != 0).map_or(0, |at| at + 1);
    let text = &text[..end];
    let Some(line_end) = line_end else { return escape(text, ascii) };
    let mut out = Vec::new();
    for (i, line) in text.split(|&b| b == b'\n').enumerate() {
        if i > 0 {
            out.pop();
            out.extend(b"\\n\",");
            out.extend(line_end.as_bytes());
        }
        out.extend(escape(line, ascii));
    }
    out
}

fn escape(text: &[u8], ascii: bool) -> Vec<u8> {
    let mut out = vec![b'"'];
    text.iter().for_each(|&b| escape_byte(b, ascii, &mut out));
    out.push(b'"');
    out
}

fn escape_byte(b: u8, ascii: bool, out: &mut Vec<u8>) {
    match b {
        b'\n' => out.extend(b"\\n"),
        b'\t' => out.extend(b"\\t"),
        b'\r' => out.extend(b"\\r"),
        0x08 => out.extend(b"\\b"),
        0x0c => out.extend(b"\\f"),
        0x0b => out.extend(b"\\v"),
        b'\\' | b'"' | b'\'' => out.extend([b'\\', b]),
        0..0x20 | 0x7f => out.extend(format!("\\{b:03o}").as_bytes()),
        0x80.. if ascii => out.extend(format!("\\{b:03o}").as_bytes()),
        _ => out.push(b),
    }
}

/// A name with what CDL gives a meaning escaped.
fn escape_name(name: &str) -> String {
    let mut out = String::new();
    for (i, c) in name.chars().enumerate() {
        if c.is_ascii_control() {
            out += &format!("\\%{:02x}", u32::from(c));
            continue;
        }
        let special = " !\"#$&'()*,:;<=>?[]\\^`{|}~".contains(c);
        if special || (i == 0 && c.is_ascii_digit()) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}
