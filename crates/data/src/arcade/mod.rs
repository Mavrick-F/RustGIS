//! Arcade: Esri's expression language, in which ArcGIS maps write their labels, classes, sizes and
//! pop-ups. A native interpreter for it, so an imported map keeps them.
//!
//! [`compile`] reads a script into a [`Program`], which says what it reads ([`Program::fields`]) and
//! runs over a [`Context`] ([`Program::eval`]). The expression language takes one through
//! `arcade('…')` ([`crate::query`]), anywhere an expression goes.
//!
//! The syntax and functions follow Esri's published reference, and where that is silent, what its
//! samples expect. What the interpreter doesn't have ([`unsupported_functions`]) is an error that
//! names it ([`CompileError::Unsupported`]), never a wrong value. It reads and writes nothing: no
//! file, no portal, no log.
//!
//! Known differences: a date without a zone is taken as UTC, and `Now` and `Today` are in UTC;
//! shapes have no Z or M ([`Program::approximations`]), and a polygon's outer rings run clockwise
//! however the script made them; characters are counted as Unicode ones rather than UTF-16 units,
//! but in `ToCharCode` and `ToCodePoint`; `Random` and `Guid` give a feature the same each time it is
//! drawn; a machine's own time zone (`ToLocal`, `system`) isn't known.

mod catalog;
mod dates;
mod direction;
mod eval;
mod format;
mod funcs;
#[cfg(test)]
mod hostile_tests;
mod lex;
mod parse;
mod shape;
mod stop;
#[cfg(test)]
mod tests;
mod value;
mod zones;

pub use catalog::{supported_functions, unsupported_functions};
pub use stop::{Stopping, stop_when, stopped};
pub use value::Value;

use crate::date::DateTime;
use crate::raster::Crs;
use crate::{Dataset, Geometry};
use std::sync::Arc;

/// Longest script accepted, in bytes.
pub const MAX_SOURCE: usize = 256 * 1024;

/// Why a script can't be used.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum CompileError {
    #[error("Arcade, line {line}: {message}")]
    Syntax { line: u32, message: String },
    /// It imports a module, which would have to be fetched from a portal.
    #[error("Arcade, line {line}: import isn't supported, as a module comes from a portal")]
    Import { line: u32 },
    /// It calls documented functions, or reads profile variables, that RustGIS doesn't have.
    #[error("Arcade: RustGIS doesn't have {}", .0.join(", "))]
    Unsupported(Vec<String>),
}

/// The kind of thing that stopped a script.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ErrorKind {
    /// A value of a kind an operator or function doesn't take, or outside what it takes.
    Value,
    /// A field, key or index that isn't there.
    Missing,
    /// It ran too long, nested too deeply, or made too much.
    Limit,
    /// Something RustGIS doesn't have, found only as it ran.
    Unsupported,
    /// The run or map frame it was part of was stopped ([`stopped`]).
    Cancelled,
}

/// What stopped a script on one feature.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("Arcade, line {line}: {message}")]
pub struct EvalError {
    pub kind: ErrorKind,
    pub line: u32,
    pub message: String,
}

/// What a run may take before it is stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Expressions and statements evaluated, and items gone through by functions.
    pub steps: u32,
    /// Bytes of text, items of arrays and dictionaries, and corners of shapes made, in all.
    pub memory: usize,
    /// Bytes of one text.
    pub text: usize,
}

impl Default for Limits {
    /// Room for any script written to label or draw a feature, and an end for one that isn't: after
    /// 10 ms of adding numbers, 80 ms of writing them out and 200 ms of measuring shapes, the
    /// slowest (the `how_long_scripts_take` test, at the dev profile's `opt-level = 1`). A common label or class
    /// takes 1 to 2 µs. So one script may run where it is asked for; many, as over a layer or in a
    /// pop-up, run where Cancel reaches them.
    fn default() -> Self {
        Limits { steps: 1 << 19, memory: 16 << 20, text: crate::query::MAX_TEXT }
    }
}

/// The feature a script runs for.
pub trait Source {
    /// The value of the field `name`, in any letter case; none when there is no such field.
    fn field(&self, name: &str) -> Option<crate::Value>;

    /// The value of the `i`th of [`Program::fields`], whose name is `name`: a source that looked the
    /// fields up beforehand answers without looking.
    fn nth(&self, i: usize, name: &str) -> Option<crate::Value> {
        let _ = i;
        self.field(name)
    }

    /// Every field's name.
    fn names(&self) -> Vec<String>;

    /// Its shape and the system that is in.
    fn geometry(&self) -> Option<(Geometry, Option<Crs>)>;

    /// A number that tells it from the others, for `Random`.
    fn seed(&self) -> u64 {
        0
    }
}

/// A row of a dataset.
#[derive(Clone, Copy, Debug)]
pub struct Row<'a> {
    pub ds: &'a Dataset,
    pub row: usize,
}

impl Source for Row<'_> {
    fn field(&self, name: &str) -> Option<crate::Value> {
        let i = self.ds.field_index(name)?;
        Some(self.ds.features.row(self.row).and_then(|r| r.stored_value(i).map(|v| v.into_owned())).unwrap_or_default())
    }

    fn names(&self) -> Vec<String> {
        self.ds.fields.iter().map(|f| f.name.clone()).collect()
    }

    fn geometry(&self) -> Option<(Geometry, Option<Crs>)> {
        in_source_crs(self.ds, self.ds.features.row(self.row)?.geometry()?)
    }

    fn seed(&self) -> u64 {
        self.ds.features.row(self.row).map_or(0, |r| r.id())
    }
}

/// A geometry of `ds` in the system it was read in, where a planar measure is Esri's; as it is held
/// when it can't be given there.
pub(crate) fn in_source_crs(ds: &Dataset, g: &Geometry) -> Option<(Geometry, Option<Crs>)> {
    let held = ds.coord_crs();
    if let Some(crs) = ds.crs.filter(|c| *c != held)
        && let Some(moved) = held.to(crs).ok().and_then(|to| to.whole_geometry(g))
    {
        return Some((moved, Some(crs)));
    }
    Some((g.clone(), Some(held)))
}

/// What a field may hold, for one subtype or for all: coded values, or numbers in a range.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Domain {
    pub field: String,
    pub subtype: Option<i64>,
    /// The domain's own name; empty when it isn't known.
    pub name: String,
    /// Each code and its description.
    pub codes: Vec<(crate::Value, String)>,
    /// The least and the most, of a range.
    pub range: Option<(f64, f64)>,
}

/// The coded values and subtypes of a layer's table, which `DomainName`, `DomainCode`, `Domain`,
/// `SubtypeName`, `SubtypeCode` and `Subtypes` read.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Codes {
    pub domains: Vec<Domain>,
    /// The field that holds each feature's subtype.
    pub subtype_field: Option<String>,
    pub subtypes: Vec<(i64, String)>,
}

impl Codes {
    /// Reads the text [`Codes::to_json`] writes:
    /// `{"domains": [{"field": "TYPE", "codes": [[1, "Road"]]}], "subtypeField": "SUB",
    /// "subtypes": [[1, "Main"]]}`, a domain with a `"subtype"` when it is for one alone, a `"name"`
    /// when it has one, and a `"range": [0, 130]` in place of codes when it is one.
    pub fn from_json(text: &str) -> Result<Codes, String> {
        let bad = |what: &str| format!("the coded values aren't written correctly: {what}");
        let json: serde_json::Value = serde_json::from_str(text).map_err(|e| bad(&e.to_string()))?;
        let list = |v: Option<&serde_json::Value>, what: &str| match v {
            None => Ok(Vec::new()),
            Some(v) => v.as_array().cloned().ok_or_else(|| bad(&format!("{what} must be a list"))),
        };
        let pair = |v: &serde_json::Value| Some((v.get(0)?.clone(), v.get(1)?.as_str()?.to_string()));
        let mut out = Codes { subtype_field: json.get("subtypeField").and_then(|f| f.as_str()).map(str::to_string), ..Codes::default() };
        if !json.is_object() {
            return Err(bad("an object is expected"));
        }
        for d in list(json.get("domains"), "domains")? {
            let field = d.get("field").and_then(|f| f.as_str()).ok_or_else(|| bad("a domain has no field"))?;
            let codes = list(d.get("codes"), "codes")?
                .iter()
                .map(|c| pair(c).map(|(c, n)| (crate::Value::from_json(&c), n)))
                .collect::<Option<Vec<_>>>()
                .ok_or_else(|| bad("a code must be [code, name]"))?;
            let end = |i: usize| d.get("range").and_then(|r| r.get(i)).and_then(serde_json::Value::as_f64);
            out.domains.push(Domain {
                field: field.into(),
                subtype: d.get("subtype").and_then(serde_json::Value::as_i64),
                name: d.get("name").and_then(|n| n.as_str()).unwrap_or_default().into(),
                codes,
                range: end(0).zip(end(1)),
            });
        }
        for s in list(json.get("subtypes"), "subtypes")? {
            let (code, name) = pair(&s).ok_or_else(|| bad("a subtype must be [code, name]"))?;
            out.subtypes.push((code.as_i64().ok_or_else(|| bad("a subtype's code must be a whole number"))?, name));
        }
        Ok(out)
    }

    /// The text [`Codes::from_json`] reads.
    pub fn to_json(&self) -> String {
        let domains: Vec<serde_json::Value> = self
            .domains
            .iter()
            .map(|d| {
                let codes: Vec<serde_json::Value> = d.codes.iter().map(|(c, n)| serde_json::json!([c.to_json(), n])).collect();
                let mut out = serde_json::json!({"field": d.field, "codes": codes});
                if let Some(o) = out.as_object_mut() {
                    if let Some(s) = d.subtype {
                        o.insert("subtype".into(), s.into());
                    }
                    if !d.name.is_empty() {
                        o.insert("name".into(), d.name.as_str().into());
                    }
                    if let Some((lo, hi)) = d.range {
                        o.insert("range".into(), serde_json::json!([lo, hi]));
                    }
                }
                out
            })
            .collect();
        let mut out = serde_json::json!({"domains": domains});
        if let (Some(f), Some(o)) = (&self.subtype_field, out.as_object_mut()) {
            o.insert("subtypeField".into(), f.as_str().into());
            o.insert("subtypes".into(), self.subtypes.iter().map(|(c, n)| serde_json::json!([c, n])).collect());
        }
        out.to_string()
    }
}

/// What a script runs over. Everything is optional: a script that reads what isn't here stops with
/// an error that says so.
#[derive(Clone, Default)]
pub struct Context<'a> {
    /// `$feature`.
    pub feature: Option<&'a dyn Source>,
    /// `$view.scale`: the scale denominator of the map being drawn; null when it isn't known.
    pub scale: Option<f64>,
    pub codes: Option<&'a Codes>,
    /// Values of other profile variables, by name without the `$` (`value`).
    pub globals: &'a [(&'a str, Value)],
    /// The tables `$layer` (named `$layer`) and `FeatureSetByName` find.
    pub layers: &'a [(&'a str, Arc<Dataset>)],
    /// The time `Now` gives; the clock's without one.
    pub now: Option<DateTime>,
    pub limits: Limits,
}

/// A number by a pattern as `Text` takes it (`#,##0.00`, `0.0%`); an error for one with no digits.
pub fn number_text(n: f64, pattern: &str) -> Result<String, String> {
    format::number_by(n, pattern)
}

/// A script ready to run.
#[derive(Clone, Debug, PartialEq)]
pub struct Program {
    source: Arc<str>,
    parsed: parse::Parsed,
}

/// Reads a script, refusing one that RustGIS can't run as Esri does.
pub fn compile(source: &str) -> Result<Program, CompileError> {
    let p = read(source)?;
    if p.parsed.unsupported.is_empty() { Ok(p) } else { Err(CompileError::Unsupported(p.parsed.unsupported)) }
}

/// Reads a script even when it uses what RustGIS doesn't have ([`Program::unsupported`]); running it
/// stops where it does.
pub fn read(source: &str) -> Result<Program, CompileError> {
    if source.len() > MAX_SOURCE {
        return Err(CompileError::Syntax { line: 1, message: "the script is too long".into() });
    }
    Ok(Program { source: source.into(), parsed: parse::parse(lex::lex(source)?)? })
}

impl Program {
    pub fn source(&self) -> &str {
        &self.source
    }

    /// The fields the script names, as it writes them, each once. A feature must have them.
    pub fn fields(&self) -> impl ExactSizeIterator<Item = &str> {
        self.parsed.fields.iter().map(|f| &*f.name)
    }

    /// Fields it only asks after (`HasKey($feature, 'x')`), so a feature may lack them.
    pub fn asked_fields(&self) -> impl ExactSizeIterator<Item = &str> {
        self.parsed.asked.iter().map(|f| &*f.name)
    }

    /// Whether it can read any field (`$feature[name]`, or a feature passed on whole).
    pub fn reads_all_fields(&self) -> bool {
        self.parsed.reads_all
    }

    pub fn uses_geometry(&self) -> bool {
        self.parsed.geometry
    }

    /// Whether it measures an area on the ellipsoid, which some rings around the poles don't have.
    pub fn uses_geodetic_area(&self) -> bool {
        self.parsed.geodetic_area
    }

    /// Whether it reads `$view.scale`.
    pub fn uses_scale(&self) -> bool {
        self.parsed.scale
    }

    /// Whether it needs the layer's coded values or subtypes ([`Codes`]).
    pub fn uses_codes(&self) -> bool {
        self.parsed.codes
    }

    /// The profile variables it reads besides `$feature` and `$view`, in lower case without the `$`.
    pub fn globals(&self) -> impl ExactSizeIterator<Item = &str> {
        self.parsed.globals.iter().map(|g| &**g)
    }

    /// What it uses that RustGIS doesn't have: empty for a [`compile`]d one.
    pub fn unsupported(&self) -> &[String] {
        &self.parsed.unsupported
    }

    /// How what it gives may differ from ArcGIS's, one phrase each; none for most scripts.
    pub fn approximations(&self) -> Vec<&'static str> {
        let mut out = Vec::new();
        if self.parsed.clock {
            out.push("the current time is in UTC");
        }
        if self.parsed.zm {
            out.push("Z and M values are null, as RustGIS doesn't keep them");
        }
        out
    }

    /// Runs the script. It looks at whether its run was [`stopped`] before it starts and every few
    /// thousand steps, so that the rest of a stopped loop over many features takes no time.
    pub fn eval(&self, ctx: &Context<'_>) -> Result<Value, EvalError> {
        eval::run(&self.parsed, ctx).map_err(|e| *e)
    }
}

/// The steps scripts have taken on this thread so far: what a walk over many features takes
/// between two looks, for one that stops at the same feature on every machine.
pub fn steps_taken() -> u64 {
    eval::TAKEN.with(std::cell::Cell::get)
}

/// The expression of RustGIS's own language that is the same as a script which only gives a field, a
/// text or a number (`$feature.NAME` is `NAME`), so that a plain field label stays one.
pub fn to_sql(source: &str) -> Option<String> {
    let p = compile(source).ok()?;
    let [parse::Stmt { kind: parse::Kind::Expr(e) | parse::Kind::Return(Some(e)), .. }] = p.parsed.body.as_slice() else {
        return None;
    };
    match e {
        parse::Expr::Field(i) => Some(quoted_field(p.fields().nth(*i)?)),
        parse::Expr::Text(t) => Some(format!("'{}'", t.replace('\'', "''"))),
        parse::Expr::Num(n) if n.is_finite() && n.abs() < 1e15 => Some(format::number(*n)),
        _ => None,
    }
}

/// A field as an expression names it, quoted when its name needs it.
fn quoted_field(name: &str) -> String {
    let word = !name.starts_with(|c: char| c.is_ascii_digit()) && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    if word && !name.is_empty() && !crate::query::Kw::ALL.iter().any(|k| k.word().eq_ignore_ascii_case(name)) {
        name.to_string()
    } else {
        format!("\"{}\"", name.replace('"', "\"\""))
    }
}

/// `arcade('…')` with the script as the expression language writes a text, its `'` doubled.
pub fn to_expression(source: &str) -> String {
    format!("arcade('{}')", source.replace('\'', "''"))
}

/// The script with the fields of its feature renamed: `rename` gives a field's new name, or none to
/// keep it. A name the script only builds as it runs isn't found; [`Program::reads_all_fields`] says
/// there may be one.
pub fn rename_fields(source: &str, rename: impl Fn(&str) -> Option<String>) -> Result<String, CompileError> {
    let p = read(source)?;
    let mut edits: Vec<(usize, usize, String)> = Vec::new();
    for f in p.parsed.fields.iter().chain(&p.parsed.asked) {
        let Some(new) = rename(&f.name) else { continue };
        let quoted = format::json_text(&new);
        for &(from, to, dot) in &f.spans {
            edits.push((from, to, if dot { format!("[{quoted}]") } else { quoted.clone() }));
        }
    }
    edits.sort();
    let mut out = String::new();
    let mut at = 0;
    for (from, to, new) in edits {
        out.push_str(source.get(at..from).unwrap_or(""));
        out.push_str(&new);
        at = to;
    }
    out.push_str(source.get(at..).unwrap_or(""));
    Ok(out)
}
