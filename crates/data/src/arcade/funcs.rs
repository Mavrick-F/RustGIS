//! The functions of Arcade's library, but the dates' ([`super::dates`]).

use super::catalog::F;
use super::eval::{Interp, Items, Res, find, look, put, stop, text_number, wrong};
use super::shape::{self, Shape};
use super::value::{Set, Val, Value};
use super::{ErrorKind, direction, format};
use crate::raster::Crs;
use crate::{Dataset, Field, FieldType, Geometry, GeometryType};
use rustgis_geom::Coord;
use std::rc::Rc;
use std::sync::Arc;

/// Most items of an array `Array` and `Resize` make.
const MAX_ARRAY: f64 = 100_000.0;
/// How many rows of a table a clause is worked out for between two looks at Cancel.
const ROWS_A_LOOK: usize = 1024;

/// The first `n` characters of `s` from character `from`.
fn chars(s: &str, from: usize, n: usize) -> &str {
    let at = |i: usize| s.char_indices().nth(i).map_or(s.len(), |c| c.0);
    let rest = s.get(at(from)..).unwrap_or("");
    let end = rest.char_indices().nth(n).map_or(rest.len(), |c| c.0);
    rest.get(..end).unwrap_or("")
}

/// A number as a count or place: whole, and not below zero.
fn count(n: f64) -> usize {
    if n.is_nan() { 0 } else { n.trunc().clamp(0.0, 1e9) as usize }
}

/// Text as an address holds it.
fn url_text(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// A GUID in one of the forms `StandardizeGuid` names.
fn guid(text: &str, form: &str) -> Option<Result<String, String>> {
    let digits: String = text.chars().filter(|c| !matches!(c, '{' | '}' | '(' | ')' | '-' | ' ')).collect::<String>().to_lowercase();
    if digits.len() != 32 || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let part = |a: usize, b: usize| digits.get(a..b).unwrap_or("");
    let dashed = [part(0, 8), part(8, 12), part(12, 16), part(16, 20), part(20, 32)].join("-");
    Some(match form.to_ascii_lowercase().as_str() {
        "digits" => Ok(digits),
        "digits-hyphen" => Ok(dashed),
        "digits-hyphen-braces" => Ok(format!("{{{dashed}}}")),
        "digits-hyphen-parentheses" => Ok(format!("({dashed})")),
        _ => Err(format!("'{form}' is not a GUID format")),
    })
}

/// Statistics of numbers, as Arcade works them out: of the whole population.
fn statistic(f: F, n: &[f64]) -> f64 {
    let sum: f64 = n.iter().sum();
    let mean = sum / n.len() as f64;
    let variance = || n.iter().map(|x| (x - mean).powi(2)).sum::<f64>() / n.len() as f64;
    match f {
        F::Sum => sum,
        F::Stdev => variance().sqrt(),
        F::Variance => variance(),
        _ => mean,
    }
}

impl<'a> Interp<'a> {
    /// SplitMix64, from the feature's own number, so a redraw gives the same.
    fn next_random(&mut self) -> u64 {
        self.random = self.random.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.random;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    pub fn built_in(&mut self, f: F, args: Vec<Val>) -> Res<Val> {
        self.spend(2)?;
        let null = Val::Null;
        let a = args.first().unwrap_or(&null);
        let b = args.get(1).unwrap_or(&null);
        let c = args.get(2).unwrap_or(&null);
        let one = |g: fn(f64) -> f64, i: &Self| Ok(Val::Num(g(i.number(a))));
        match f {
            // Text.
            F::Concatenate => self.concatenate(&args),
            F::Find => {
                let (what, text) = (self.text(a)?, self.text(b)?);
                self.spend(text.len() / 64)?;
                let from = count(self.number(c));
                let start = text.char_indices().nth(from).map_or(text.len(), |c| c.0);
                let hit = text.get(start..).and_then(|t| t.find(&what)).and_then(|i| text.get(..start + i));
                Ok(Val::Num(hit.map_or(-1.0, |before| before.chars().count() as f64)))
            }
            F::FromCharCode | F::FromCodePoint => {
                let list = self.list(&args)?;
                let units: Vec<f64> = list.iter().map(|v| self.number(v)).collect();
                let text = if f == F::FromCharCode {
                    String::from_utf16_lossy(&units.iter().map(|n| n.rem_euclid(65536.0) as u16).collect::<Vec<_>>())
                } else {
                    match units.iter().map(|n| char::from_u32(*n as u32).filter(|_| *n >= 0.0)).collect::<Option<String>>() {
                        Some(t) => t,
                        None => return wrong("there is no such character"),
                    }
                };
                self.new_text(text)
            }
            F::ToCharCode | F::ToCodePoint => {
                let text = self.text(a)?;
                let at = count(self.number(b));
                // Positions count UTF-16 units; a pair is one code point from its first half.
                let mut units = text.encode_utf16().skip(at);
                let first = units.next();
                let n = match (first, units.next()) {
                    (Some(h @ 0xD800..=0xDBFF), Some(l @ 0xDC00..=0xDFFF)) if f == F::ToCodePoint => {
                        Some(0x10000 + ((u32::from(h) - 0xD800) << 10) + (u32::from(l) - 0xDC00))
                    }
                    _ => first.map(u32::from),
                };
                match n {
                    Some(n) => Ok(Val::Num(f64::from(n))),
                    None => wrong("the text has no such character"),
                }
            }
            F::Left | F::Right | F::Mid => {
                let text = self.text(a)?;
                self.spend(text.len() / 64)?;
                let n = count(self.number(b));
                let part = match f {
                    F::Left => chars(&text, 0, n),
                    F::Right => chars(&text, text.chars().count().saturating_sub(n), n),
                    _ => chars(&text, n, if args.len() > 2 { count(self.number(c)) } else { usize::MAX }),
                };
                self.new_text(part.to_string())
            }
            F::Lower => self.text(a).map(|t| t.to_lowercase()).and_then(|t| self.new_text(t)),
            F::Upper => self.text(a).map(|t| t.to_uppercase()).and_then(|t| self.new_text(t)),
            F::Trim => self.text(a).map(|t| t.trim().to_string()).and_then(|t| self.new_text(t)),
            F::Proper => {
                let text = self.text(a)?;
                let first_only = match args.get(1) {
                    None | Some(Val::Null) => false,
                    Some(v) => match self.text(v)?.to_lowercase().as_str() {
                        "everyword" => false,
                        "firstword" => true,
                        other => return wrong(format!("Proper takes 'everyword' or 'firstword', not '{other}'")),
                    },
                };
                let mut out = String::new();
                let mut start = true;
                for c in text.chars() {
                    if c.is_whitespace() {
                        start |= !first_only;
                        out.push(c);
                    } else if start {
                        start = false;
                        out.extend(c.to_uppercase());
                    } else {
                        out.extend(c.to_lowercase());
                    }
                }
                self.new_text(out)
            }
            F::Replace => {
                let (text, from, to) = (self.text(a)?, self.text(b)?, self.text(c)?);
                let all = match args.get(3) {
                    None => true,
                    Some(v) => self.truth(v)?,
                };
                self.spend(text.len() / 64)?;
                if from.is_empty() {
                    return self.new_text(text);
                }
                let hits = if all { text.matches(&*from).count() } else { 1 };
                if hits.saturating_mul(to.len()) > self.ctx.limits.text {
                    return stop(ErrorKind::Limit, "a text is too long");
                }
                let out = if all { text.replace(&*from, &to) } else { text.replacen(&*from, &to, 1) };
                self.new_text(out)
            }
            F::Split => {
                let (text, by) = (self.text(a)?, self.text(b)?);
                let limit = args.get(2).map_or(-1.0, |v| self.number(v));
                let skip_empty = match args.get(3) {
                    None => false,
                    Some(v) => self.truth(v)?,
                };
                let mut parts: Vec<Val> = Vec::new();
                let pieces: Box<dyn Iterator<Item = &str>> =
                    if by.is_empty() { Box::new(text.split("").filter(|t| !t.is_empty())) } else { Box::new(text.split(&*by)) };
                // As in JavaScript, a limit leaves out what is past it.
                let most = if limit < 0.0 || limit.is_nan() { usize::MAX } else { count(limit) };
                for t in pieces.filter(|t| !skip_empty || !t.is_empty()).take(most) {
                    self.hold(t.len() + 48)?;
                    parts.push(Val::text(t));
                }
                self.new_array(parts)
            }
            F::StandardizeFilename => {
                let text = self.text(a)?;
                let mut out = String::with_capacity(text.len());
                for c in text.chars() {
                    match c {
                        '/' | '\\' | '|' => out.push('-'),
                        '*' | '<' | '>' | '?' => out.push('_'),
                        ':' => out.push_str(", "),
                        c => out.push(c),
                    }
                }
                self.new_text(out)
            }
            F::Guid => {
                let form = if args.is_empty() { "digits-hyphen-braces".into() } else { self.text(a)? };
                // Version 4: random but for its version and variant (RFC 9562).
                let high = self.next_random() & !0xF000 | 0x4000;
                let low = self.next_random() & !(0xC000 << 48) | 0x8000 << 48;
                match guid(&format!("{high:016x}{low:016x}"), &form) {
                    Some(Ok(t)) => self.new_text(t),
                    Some(Err(e)) => wrong(e),
                    None => Ok(Val::Null),
                }
            }
            F::StandardizeGuid => {
                let (text, form) = (self.text(a)?, self.text(b)?);
                match guid(&text, &form) {
                    None => Ok(Val::Null),
                    Some(Ok(t)) => self.new_text(t),
                    Some(Err(e)) => wrong(e),
                }
            }
            F::Text => match b {
                Val::Null => self.text(a).and_then(|t| self.new_text(t)),
                by => {
                    let by = self.text(by)?;
                    self.formatted(a, &by)
                }
            },
            F::ToHex => {
                let n = self.number(a);
                if !n.is_finite() || n.abs() > 9e15 {
                    return wrong("ToHex needs a whole number");
                }
                let digits = format!("{:X}", n.abs().trunc() as u64);
                self.new_text(if n < 0.0 { format!("-{digits}") } else { digits })
            }
            F::UrlEncode => {
                let pairs = match a {
                    Val::Dict(i) => self.dicts.get(*i).cloned(),
                    _ => None,
                };
                let Some(items) = pairs else {
                    let t = self.text(a)?;
                    return self.new_text(url_text(&t));
                };
                // In the order of their names, as `GetKeys` gives them.
                let mut items: Vec<_> = items.iter().collect();
                items.sort_by(|a, b| a.0.cmp(&b.0));
                let mut out = Vec::new();
                for (k, v) in items {
                    out.push(format!("{}={}", url_text(k), url_text(&self.text(v)?)));
                }
                self.new_text(out.join("&"))
            }
            // Math.
            F::Abs => one(f64::abs, self),
            F::Acos => one(f64::acos, self),
            F::Asin => one(f64::asin, self),
            F::Atan => one(f64::atan, self),
            F::Atan2 => Ok(Val::Num(self.number(a).atan2(self.number(b)))),
            F::Cos => one(f64::cos, self),
            F::Exp => one(f64::exp, self),
            F::Log => {
                let n = self.number(a);
                Ok(Val::Num(match args.get(1).map(|b| self.number(b)) {
                    None => n.ln(),
                    Some(by) if n <= 0.0 || by <= 0.0 || by == 1.0 => f64::NAN,
                    Some(10.0) => n.log10(),
                    Some(2.0) => n.log2(),
                    Some(by) => n.ln() / by.ln(),
                }))
            }
            F::Sign => {
                let n = self.number(a);
                Ok(Val::Num(if n == 0.0 || n.is_nan() { n } else { n.signum() }))
            }
            F::Product => {
                let mut product = 1.0;
                for v in self.list(&args)? {
                    self.spend(1)?;
                    // An array in the array is no number.
                    product *= if matches!(v, Val::Array(_) | Val::Dict(_)) { f64::NAN } else { self.number(&v) };
                }
                Ok(Val::Num(product))
            }
            F::Pow => Ok(Val::Num(self.number(a).powf(self.number(b)))),
            F::Sin => one(f64::sin, self),
            F::Sqrt => one(f64::sqrt, self),
            F::Tan => one(f64::tan, self),
            F::Ceil | F::Floor | F::Round => {
                let how = match f {
                    F::Ceil => f64::ceil,
                    F::Floor => f64::floor,
                    _ => format::half_up,
                };
                Ok(Val::Num(format::at_places(self.number(a), self.number(b), how)))
            }
            F::Constrain => {
                let (n, lo, hi) = (self.number(a), self.number(b), self.number(c));
                Ok(Val::Num(if n < lo {
                    lo
                } else if n > hi {
                    hi
                } else {
                    n
                }))
            }
            F::Number => self.parse_number(a, args.get(1)),
            F::Random => Ok(Val::Num((self.next_random() >> 11) as f64 / (1u64 << 53) as f64)),
            F::Average | F::Mean | F::Sum | F::Stdev | F::Variance | F::Min | F::Max => self.statistics(f, &args),
            // Logical.
            F::Boolean => match a {
                Val::Bool(b) => Ok(Val::Bool(*b)),
                Val::Null => Ok(Val::Bool(false)),
                Val::Num(n) => Ok(Val::Bool(*n != 0.0 && !n.is_nan())),
                Val::Text(t) if t.eq_ignore_ascii_case("true") => Ok(Val::Bool(true)),
                Val::Text(t) if t.eq_ignore_ascii_case("false") || t.is_empty() => Ok(Val::Bool(false)),
                Val::Text(t) if !text_number(t).is_nan() => Ok(Val::Bool(text_number(t) != 0.0)),
                Val::Text(_) => Ok(Val::Bool(false)),
                v => wrong(format!("this {} is neither true nor false", v.type_name())),
            },
            F::IsEmpty => {
                let empty = is_empty(a)
                    || matches!(b, Val::Bool(true))
                        && match a {
                            Val::Array(i) => self.arrays.get(*i).is_none_or(Vec::is_empty),
                            Val::Dict(i) => self.dicts.get(*i).is_none_or(Vec::is_empty),
                            Val::Set(s) => s.rows.is_empty(),
                            Val::Feature(i) => self
                                .made
                                .get(*i)
                                .is_none_or(|f| f.shape.is_none() && self.dicts.get(f.attributes).is_none_or(Vec::is_empty)),
                            _ => false,
                        };
                Ok(Val::Bool(empty))
            }
            F::ConvertDirection => self.direction(a, b, c),
            F::IsNan => Ok(Val::Bool(matches!(a, Val::Num(n) if n.is_nan()))),
            F::TypeOf => Ok(Val::text(a.type_name())),
            F::Equals => self.equals(a, b),
            F::DefaultValue => match args.as_slice() {
                [v, default] => Ok(if is_empty(v) { default.clone() } else { v.clone() }),
                [of, key, default] => {
                    let mut v = of.clone();
                    let keys = match key {
                        Val::Array(i) => self.items(*i)?,
                        k => vec![k.clone()],
                    };
                    for (depth, k) in keys.iter().enumerate() {
                        v = match self.item(&v, k) {
                            Ok(v) => v,
                            Err(e) if e.kind == ErrorKind::Missing => return Ok(default.clone()),
                            Err(_) if depth > 0 || is_empty(&v) => return Ok(default.clone()),
                            Err(e) => return Err(e),
                        };
                    }
                    Ok(if is_empty(&v) { default.clone() } else { v })
                }
                _ => Ok(Val::Null),
            },
            F::Iif | F::When | F::Decode => Ok(Val::Null),
            F::ChangeTimeZone
            | F::Date
            | F::DateAdd
            | F::DateDiff
            | F::DateOnly
            | F::Day
            | F::Hour
            | F::IsoMonth
            | F::IsoWeek
            | F::IsoWeekday
            | F::IsoYear
            | F::Millisecond
            | F::Minute
            | F::Month
            | F::Now
            | F::Second
            | F::Time
            | F::TimeZone
            | F::TimeZoneOffset
            | F::Timestamp
            | F::Today
            | F::ToUtc
            | F::Week
            | F::Weekday
            | F::Year => self.date_function(f, &args),
            F::All
            | F::Any
            | F::Array
            | F::Back
            | F::Count
            | F::Dictionary
            | F::Distinct
            | F::Erase
            | F::Filter
            | F::First
            | F::FromJson
            | F::Front
            | F::GetKeys
            | F::GetValues
            | F::HasKey
            | F::HasValue
            | F::Includes
            | F::IndexOf
            | F::Insert
            | F::Map
            | F::None
            | F::Pop
            | F::Push
            | F::Reduce
            | F::Resize
            | F::Reverse
            | F::Slice
            | F::Sort
            | F::Splice
            | F::Top => self.lists(f, &args),
            F::Console
            | F::Domain
            | F::DomainCode
            | F::DomainName
            | F::Expects
            | F::Feature
            | F::FeatureInFilter
            | F::FeatureSet
            | F::FeatureSetByName
            | F::FilterBySubtypeCode
            | F::GroupBy
            | F::OrderBy
            | F::Schema
            | F::GdbVersion
            | F::TimeReceived
            | F::SubtypeCode
            | F::SubtypeName
            | F::Subtypes => self.tables(f, &args),
            f => self.geometry(f, &args),
        }
    }

    /// The arguments, or the items of the array that is the only one.
    fn list(&mut self, args: &[Val]) -> Res<Vec<Val>> {
        match args {
            [Val::Array(i)] => self.items(*i),
            args => Ok(args.to_vec()),
        }
    }

    fn concatenate(&mut self, args: &[Val]) -> Res<Val> {
        let (items, by, form) = match args {
            [Val::Array(i), rest @ ..] => {
                let by = match rest.first() {
                    Some(v) => self.text(v)?,
                    None => String::new(),
                };
                let form = match rest.get(1) {
                    Some(v) => Some(self.text(v)?).filter(|f| !f.is_empty()),
                    None => None,
                };
                (self.items(*i)?, by, form)
            }
            args => (args.to_vec(), String::new(), None),
        };
        let mut out = String::new();
        for (i, v) in items.iter().enumerate() {
            if i > 0 {
                out.push_str(&by);
            }
            let t = match &form {
                Some(form) => {
                    let v = self.formatted(v, form)?;
                    self.text(&v)?
                }
                None => self.text(v)?,
            };
            out.push_str(&t);
            if out.len() > self.ctx.limits.text {
                return stop(ErrorKind::Limit, "a text is too long");
            }
        }
        self.new_text(out)
    }

    /// `Text(v, by)`.
    fn formatted(&mut self, v: &Val, by: &str) -> Res<Val> {
        self.spend(by.len() / 16)?;
        let out = match v {
            Val::Num(n) => match format::number_by(*n, by) {
                Ok(t) => t,
                Err(e) => return wrong(e),
            },
            Val::Date(d) => format::date_by(d, by),
            Val::DateOnly(_) => self.moment(v).map(|d| format::date_by(&d, by)).unwrap_or_default(),
            Val::Time(t) => {
                let day = crate::Date::from_days(0).map(crate::DateTime::from_date).map(super::value::Moment::of);
                day.and_then(|d| d.plus(t * 1000)).map(|d| format::date_by(&d, by)).unwrap_or_default()
            }
            // Nothing else takes a format.
            v => self.text(v)?,
        };
        self.new_text(out)
    }

    fn parse_number(&mut self, v: &Val, by: Option<&Val>) -> Res<Val> {
        if let (Val::Text(t), Some(by)) = (v, by)
            && !matches!(by, Val::Null)
        {
            let by = self.text(by)?;
            return Ok(Val::Num(format::parse_by(t, &by).unwrap_or(f64::NAN)));
        }
        Ok(Val::Num(self.number(v)))
    }

    /// Numbers of the arguments, arrays among them read through; or of a table's column.
    fn numbers(&mut self, args: &[Val]) -> Res<Vec<f64>> {
        if let [Val::Set(s), by] = args {
            let by = self.text(by)?;
            let mut out = Vec::new();
            for v in self.column(&s.clone(), &by)? {
                // Statistics of a table skip its missing values, as a database's do.
                if !v.is_null() {
                    let v = self.cell(v)?;
                    out.push(self.number(&v));
                }
            }
            return Ok(out);
        }
        let mut out = Vec::new();
        for v in args {
            match v {
                Val::Array(i) => {
                    for v in self.items(*i)? {
                        out.push(self.number(&v));
                    }
                }
                Val::Set(_) => return wrong("statistics of a FeatureSet need the name of a field"),
                v => out.push(self.number(v)),
            }
        }
        Ok(out)
    }

    fn statistics(&mut self, f: F, args: &[Val]) -> Res<Val> {
        let table = matches!(args.first(), Some(Val::Set(_)));
        let n = self.numbers(args)?;
        if n.is_empty() {
            return Ok(match f {
                F::Min | F::Max => Val::Null,
                F::Sum => Val::Num(0.0),
                _ if table => Val::Null,
                _ => Val::Num(0.0),
            });
        }
        Ok(Val::Num(match f {
            // One that isn't a number makes the result one that isn't.
            F::Min | F::Max if n.iter().any(|n| n.is_nan()) => f64::NAN,
            F::Min => n.iter().copied().fold(f64::INFINITY, f64::min),
            F::Max => n.iter().copied().fold(f64::NEG_INFINITY, f64::max),
            f => statistic(f, &n),
        }))
    }

    fn equals(&mut self, a: &Val, b: &Val) -> Res<Val> {
        if let (Val::Shape(x), Val::Shape(y)) = (a, b) {
            if x == y {
                return Ok(Val::Bool(true));
            }
            self.spend((x.geom.coord_count() + y.geom.coord_count()) / 4)?;
            return match shape::relate(x, y) {
                Ok(m) => Ok(Val::Bool(m.is_equal_topo())),
                Err(_) => Ok(Val::Bool(false)),
            };
        }
        Ok(Val::Bool(self.equal(a, b)))
    }

    // Arrays and dictionaries.

    fn array_of(&self, f: F, v: &Val) -> Res<usize> {
        match v {
            Val::Array(i) => Ok(*i),
            v => wrong(format!("{} needs an array, not a {}", f.name(), v.type_name())),
        }
    }

    fn lists(&mut self, f: F, args: &[Val]) -> Res<Val> {
        let null = Val::Null;
        let a = args.first().unwrap_or(&null);
        let b = args.get(1).unwrap_or(&null);
        let c = args.get(2).unwrap_or(&null);
        match f {
            F::Count => Ok(Val::Num(match a {
                Val::Null => 0.0,
                Val::Text(t) => t.chars().count() as f64,
                Val::Array(i) => self.arrays.get(*i).map_or(0, Vec::len) as f64,
                Val::Dict(i) => self.dicts.get(*i).map_or(0, Vec::len) as f64,
                Val::Set(s) => s.rows.len() as f64,
                Val::Row => self.ctx.feature.map_or(0, |f| f.names().len()) as f64,
                Val::Feature(i) => self.made.get(*i).and_then(|f| self.dicts.get(f.attributes)).map_or(0, Vec::len) as f64,
                v => return wrong(format!("Count can't count a {}", v.type_name())),
            })),
            F::Filter if matches!(a, Val::Set(_)) => {
                let Val::Set(s) = a else { return Ok(Val::Null) };
                let sql = self.text(b)?;
                self.where_rows(&s.clone(), &sql)
            }
            F::All | F::Any | F::None | F::Filter | F::Map => {
                let items = {
                    let i = self.array_of(f, a)?;
                    self.items(i)?
                };
                let mut out = Vec::new();
                for v in items {
                    self.spend(1)?;
                    let r = self.call_value(b, vec![v.clone()])?;
                    match f {
                        F::Map => out.push(r),
                        F::Filter if self.truth(&r)? => out.push(v),
                        F::All if !self.truth(&r)? => return Ok(Val::Bool(false)),
                        F::Any if self.truth(&r)? => return Ok(Val::Bool(true)),
                        F::None if self.truth(&r)? => return Ok(Val::Bool(false)),
                        _ => {}
                    }
                }
                match f {
                    F::Map | F::Filter => self.new_array(out),
                    F::Any => Ok(Val::Bool(false)),
                    _ => Ok(Val::Bool(true)),
                }
            }
            F::Reduce => {
                let i = self.array_of(f, a)?;
                let mut items = self.items(i)?.into_iter();
                let mut acc = match args.get(2) {
                    Some(v) => v.clone(),
                    None => items.next().unwrap_or(Val::Null),
                };
                for v in items {
                    acc = self.call_value(b, vec![acc, v])?;
                }
                Ok(acc)
            }
            F::Array if matches!(a, Val::Array(_)) => {
                if matches!(b, Val::Bool(true)) {
                    let whole = self.export(a, 0)?;
                    return self.import(&whole, 0);
                }
                let i = self.array_of(f, a)?;
                let items = self.items(i)?;
                self.new_array(items)
            }
            F::Array => {
                let n = self.number(a);
                if n.is_nan() || !(0.0..=MAX_ARRAY).contains(&n) {
                    return stop(ErrorKind::Limit, "an array can't be this long");
                }
                self.new_array(vec![b.clone(); n as usize])
            }
            F::Resize => {
                let i = self.array_of(f, a)?;
                let n = self.number(b);
                if n.is_nan() || !(0.0..=MAX_ARRAY).contains(&n) {
                    return stop(ErrorKind::Limit, "an array can't be this long");
                }
                self.hold(n as usize * 32)?;
                self.spend(n as usize / 8)?;
                if let Some(array) = self.arrays.get_mut(i) {
                    array.resize(n as usize, c.clone());
                }
                Ok(Val::Null)
            }
            F::First | F::Front | F::Back => match a {
                Val::Set(s) => match s.rows.first() {
                    Some(row) if f == F::First => self.feature_of(&s.ds.clone(), *row),
                    _ => Ok(Val::Null),
                },
                Val::Array(i) => {
                    let array = self.arrays.get(*i);
                    match if f == F::Back { array.and_then(|a| a.last()) } else { array.and_then(|a| a.first()) } {
                        Some(v) => Ok(v.clone()),
                        None if f == F::First => Ok(Val::Null),
                        None => stop(ErrorKind::Missing, "the array is empty"),
                    }
                }
                v => wrong(format!("{} needs an array, not a {}", f.name(), v.type_name())),
            },
            F::Top => {
                let n = count(self.number(b));
                match a {
                    Val::Set(s) => {
                        self.spend(s.rows.len().min(n) / 8)?;
                        let rows = s.rows.iter().take(n).copied().collect();
                        Ok(Val::Set(Rc::new(Set { ds: s.ds.clone(), rows: Rc::new(rows) })))
                    }
                    a => {
                        let i = self.array_of(f, a)?;
                        let mut items = self.items(i)?;
                        items.truncate(n);
                        self.new_array(items)
                    }
                }
            }
            F::Insert | F::Erase if matches!(a, Val::Dict(_)) => {
                let (Val::Dict(i), key) = (a, self.text(b)?) else { return Ok(Val::Null) };
                self.hold(32)?;
                self.spend(self.dicts.get(*i).map_or(0, Vec::len) / 8)?;
                if let Some(dict) = self.dicts.get_mut(*i) {
                    if f == F::Insert {
                        put(dict, key.into(), c.clone());
                    } else {
                        dict.retain(|(k, _)| !k.eq_ignore_ascii_case(&key));
                    }
                }
                Ok(Val::Null)
            }
            F::Push | F::Insert => {
                let i = self.array_of(f, a)?;
                self.hold(32)?;
                let len = self.arrays.get(i).map_or(0, Vec::len);
                let (at, v) = if f == F::Push {
                    (len, b)
                } else {
                    let n = self.number(b);
                    (count(if n < 0.0 { n + len as f64 } else { n }), c)
                };
                if at > len {
                    return stop(ErrorKind::Missing, format!("an array of {len} has no place {at}"));
                }
                self.spend((len - at) / 64)?;
                if let Some(array) = self.arrays.get_mut(i) {
                    array.insert(at, v.clone());
                }
                Ok(if f == F::Push { Val::Num((len + 1) as f64) } else { Val::Null })
            }
            F::Pop | F::Erase => {
                let i = self.array_of(f, a)?;
                let len = self.arrays.get(i).map_or(0, Vec::len);
                let n = if f == F::Pop { len as f64 - 1.0 } else { self.number(b) };
                let at = if n < 0.0 && f == F::Erase { n + len as f64 } else { n };
                self.spend(len / 64)?;
                match self.arrays.get_mut(i) {
                    Some(array) if at >= 0.0 && at < array.len() as f64 => {
                        let v = array.remove(at as usize);
                        Ok(if f == F::Pop { v } else { Val::Null })
                    }
                    _ if f == F::Pop => stop(ErrorKind::Missing, "the array is empty"),
                    _ => stop(ErrorKind::Missing, format!("an array of {len} has no item {}", format::number(n))),
                }
            }
            F::Reverse => {
                let i = self.array_of(f, a)?;
                let mut items = self.items(i)?;
                items.reverse();
                self.new_array(items)
            }
            F::Slice => {
                let i = self.array_of(f, a)?;
                let mut items = self.items(i)?;
                let len = items.len() as f64;
                let place = |n: f64| if n < 0.0 { (n + len).max(0.0) } else { n.min(len) } as usize;
                let from = place(self.number(b));
                let to = place(if matches!(c, Val::Null) { len } else { self.number(c) });
                items.truncate(to);
                self.new_array(items.split_off(from.min(to)))
            }
            F::Splice => {
                let mut out = Vec::new();
                for v in args {
                    match v {
                        Val::Array(i) => out.extend(self.items(*i)?),
                        v => out.push(v.clone()),
                    }
                }
                self.new_array(out)
            }
            F::Includes | F::IndexOf => {
                let i = self.array_of(f, a)?;
                let items = self.arrays.get(i);
                let at = items.and_then(|a| a.iter().position(|v| self.equal(v, b)));
                self.spend(at.or(self.arrays.get(i).map(Vec::len)).unwrap_or(0) / 8)?;
                Ok(if f == F::Includes { Val::Bool(at.is_some()) } else { Val::Num(at.map_or(-1.0, |i| i as f64)) })
            }
            F::Distinct => self.distinct(args),
            F::Sort => self.sort(a, args.get(1)),
            F::HasKey | F::HasValue => self.has(f, a, b),
            F::GetKeys | F::GetValues => {
                let Val::Dict(i) = a else { return wrong(format!("{} needs a dictionary, not a {}", f.name(), a.type_name())) };
                let mut items = self.dicts.get(*i).cloned().unwrap_or_default();
                self.spend(items.len())?;
                items.sort_by(|a, b| a.0.cmp(&b.0));
                let keep = |(k, v): (Arc<str>, Val)| if f == F::GetKeys { Val::Text(k) } else { v };
                self.new_array(items.into_iter().map(keep).collect())
            }
            F::Dictionary => self.dictionary(args),
            F::FromJson => {
                let t = self.text(a)?;
                self.read_json(&t)
            }
            f => wrong(format!("{} isn't a function of arrays", f.name())),
        }
    }

    fn distinct(&mut self, args: &[Val]) -> Res<Val> {
        if let [Val::Set(s), by] = args {
            let fields: Vec<_> = self.named(by)?.into_iter().map(|(n, e, _)| (n, e)).collect();
            return self.group(&s.clone(), &fields, &[]);
        }
        let items = self.list(args)?;
        let mut out: Vec<Val> = Vec::new();
        for v in items {
            self.spend(out.len() / 8)?;
            if !out.iter().any(|x| self.equal(x, &v)) {
                out.push(v);
            }
        }
        self.new_array(out)
    }

    /// Whether `a` comes after `b`: by the script's function, or numbers and dates by size and
    /// anything else by its text.
    fn after(&mut self, by: Option<&Val>, same: bool, a: &Val, b: &Val) -> Res<bool> {
        self.spend(1)?;
        if let Some(f) = by {
            let v = self.call_value(f, vec![a.clone(), b.clone()])?;
            return Ok(self.number(&v) > 0.0);
        }
        Ok(if same { self.number(a) > self.number(b) } else { self.text(a)? > self.text(b)? })
    }

    /// Sorted by merging, as the script's function needn't be consistent.
    fn sort(&mut self, a: &Val, by: Option<&Val>) -> Res<Val> {
        let i = self.array_of(F::Sort, a)?;
        let mut items = self.items(i)?;
        let by = by.filter(|v| !matches!(v, Val::Null));
        let mut nulls = Vec::new();
        if by.is_none() {
            // Dictionaries have no order of their own, and nulls go last.
            if items.iter().any(|v| matches!(v, Val::Dict(_))) {
                return self.new_array(items);
            }
            (nulls, items) = items.into_iter().partition(|v| matches!(v, Val::Null));
        }
        let numeric = |v: &Val| matches!(v, Val::Num(n) if !n.is_nan()) || matches!(v, Val::Bool(_));
        let same = items.iter().all(numeric) || items.iter().all(|v| matches!(v, Val::Date(_) | Val::DateOnly(_)));
        let mut width = 1;
        while width < items.len() {
            let mut out = Vec::with_capacity(items.len());
            for run in items.chunks(2 * width) {
                let (mut x, mut y) = (run.get(..width).unwrap_or(run), run.get(width..).unwrap_or(&[]));
                while let (Some(p), Some(q)) = (x.first(), y.first()) {
                    if self.after(by, same, p, q)? {
                        out.push(q.clone());
                        y = y.get(1..).unwrap_or(&[]);
                    } else {
                        out.push(p.clone());
                        x = x.get(1..).unwrap_or(&[]);
                    }
                }
                out.extend_from_slice(x);
                out.extend_from_slice(y);
            }
            items = out;
            width *= 2;
        }
        items.append(&mut nulls);
        self.new_array(items)
    }

    fn has(&mut self, f: F, of: &Val, key: &Val) -> Res<Val> {
        if matches!(of, Val::Null) {
            return Ok(Val::Bool(false));
        }
        let keys = match key {
            Val::Array(i) if f == F::HasValue => self.items(*i)?,
            k => vec![k.clone()],
        };
        let mut v = of.clone();
        for (depth, k) in keys.iter().enumerate() {
            v = match self.item(&v, k) {
                Ok(v) => v,
                Err(e) if e.kind == ErrorKind::Missing => return Ok(Val::Bool(false)),
                // Nor has a number or a text further in anything at a key.
                Err(_) if f == F::HasValue && (depth > 0 || is_empty(&v)) => return Ok(Val::Bool(false)),
                Err(e) => return Err(e),
            };
        }
        Ok(Val::Bool(f == F::HasKey || !is_empty(&v)))
    }

    fn dictionary(&mut self, args: &[Val]) -> Res<Val> {
        match args {
            [Val::Text(t)] => {
                let v = self.read_json(&t.clone())?;
                if matches!(v, Val::Dict(_)) { Ok(v) } else { wrong("the text is not a dictionary") }
            }
            [Val::Row | Val::Feature(_) | Val::Shape(_)] => {
                let v = args.first().map_or(Ok(Value::Null), |v| self.export(v, 0))?;
                self.read_json(&v.to_text())
            }
            [v @ Val::Dict(i)] | [v @ Val::Dict(i), Val::Bool(_)] => {
                if matches!(args.get(1), Some(Val::Bool(true))) {
                    let whole = self.export(v, 0)?;
                    return self.import(&whole, 0);
                }
                let items = self.dicts.get(*i).cloned().unwrap_or_default();
                self.new_dict(items)
            }
            args => {
                let (pairs, rest) = args.as_chunks::<2>();
                if !rest.is_empty() {
                    return wrong("Dictionary needs a value for each key");
                }
                let mut out = Items::new();
                for [k, v] in pairs {
                    let Val::Text(k) = k else { return wrong("a dictionary's keys must be texts") };
                    self.spend(out.len() / 8)?;
                    put(&mut out, k.clone(), v.clone());
                }
                self.new_dict(out)
            }
        }
    }

    fn read_json(&mut self, text: &str) -> Res<Val> {
        self.spend(text.len() / 32)?;
        match serde_json::from_str::<serde_json::Value>(text) {
            Ok(v) => self.json_value(&v, 0),
            Err(_) => wrong("the text is not JSON"),
        }
    }

    fn json_value(&mut self, v: &serde_json::Value, depth: usize) -> Res<Val> {
        use serde_json::Value as J;
        if depth > 32 {
            return stop(ErrorKind::Limit, "arrays and dictionaries are nested too deeply");
        }
        self.spend(1)?;
        match v {
            J::Null => Ok(Val::Null),
            J::Bool(b) => Ok(Val::Bool(*b)),
            J::Number(n) => Ok(Val::Num(n.as_f64().unwrap_or(f64::NAN))),
            J::String(s) => self.new_text(s.clone()),
            J::Array(items) => {
                let mut out = Vec::with_capacity(items.len());
                for v in items {
                    out.push(self.json_value(v, depth + 1)?);
                }
                self.new_array(out)
            }
            J::Object(items) => {
                let mut out = Items::new();
                for (k, v) in items {
                    let v = self.json_value(v, depth + 1)?;
                    out.push((k.as_str().into(), v));
                }
                self.new_dict(out)
            }
        }
    }

    // Features and tables.

    fn tables(&mut self, f: F, args: &[Val]) -> Res<Val> {
        let null = Val::Null;
        let a = args.first().unwrap_or(&null);
        let b = args.get(1).unwrap_or(&null);
        match f {
            // Messages for whoever writes the script, and what it says it reads.
            // No layer is a stream, and no data is read from a version of a geodatabase.
            F::Console | F::Expects | F::TimeReceived => Ok(Val::Null),
            F::GdbVersion => self.new_text(String::new()),
            F::Domain | F::DomainCode | F::DomainName | F::SubtypeCode | F::SubtypeName | F::Subtypes => self.codes(f, args),
            F::Feature => match args {
                [Val::Row] => Ok(Val::Row),
                [Val::Feature(i)] => Ok(Val::Feature(*i)),
                [v @ (Val::Dict(_) | Val::Text(_))] => {
                    let v = if let Val::Text(t) = v { self.read_json(&t.clone())? } else { v.clone() };
                    let Val::Dict(d) = v else { return wrong("Feature needs a dictionary") };
                    self.feature_from(d)
                }
                [shape, rest @ ..] => {
                    let shape = match shape {
                        Val::Null => None,
                        v => self.shape_of(v)?,
                    };
                    let items = match rest {
                        [] => Items::new(),
                        [Val::Dict(d)] => self.dicts.get(*d).cloned().unwrap_or_default(),
                        rest => match self.dictionary(rest)? {
                            Val::Dict(d) => self.dicts.get(d).cloned().unwrap_or_default(),
                            _ => Items::new(),
                        },
                    };
                    self.new_feature(items, shape)
                }
                [] => Ok(Val::Null),
            },
            F::FeatureInFilter => {
                let sql = if is_empty(b) { String::new() } else { self.text(b)? };
                if matches!(a, Val::Null) || sql.trim().is_empty() {
                    return Ok(Val::Bool(!matches!(a, Val::Null)));
                }
                let s = self.alone(a)?;
                let kept = self.where_rows(&s, &sql)?;
                Ok(Val::Bool(matches!(kept, Val::Set(s) if !s.rows.is_empty())))
            }
            F::FilterBySubtypeCode => {
                let Val::Set(s) = a else { return wrong("FilterBySubtypeCode needs a FeatureSet") };
                let own = self.ctx.layers.iter().any(|(n, ds)| *n == "$layer" && Arc::ptr_eq(ds, &s.ds));
                let Some(field) = self.ctx.codes.and_then(|c| c.subtype_field.clone()).filter(|_| own) else {
                    return stop(ErrorKind::Unsupported, "RustGIS has FilterBySubtypeCode of a $layer with subtypes only");
                };
                let code = self.number(b);
                let mut rows = Vec::new();
                for (row, v) in s.rows.iter().zip(self.column(&s.clone(), &field)?) {
                    if v.as_f64() == Some(code) {
                        rows.push(*row);
                    }
                }
                Ok(Val::Set(Rc::new(Set { ds: s.ds.clone(), rows: Rc::new(rows) })))
            }
            F::FeatureSet => {
                let v = if let Val::Text(t) = a { self.read_json(&t.clone())? } else { a.clone() };
                match v {
                    Val::Dict(d) => self.feature_set(d),
                    Val::Set(s) => Ok(Val::Set(s)),
                    v => wrong(format!("FeatureSet needs a dictionary, not a {}", v.type_name())),
                }
            }
            F::FeatureSetByName => {
                let name = self.text(b)?;
                match self.ctx.layers.iter().find(|l| l.0.eq_ignore_ascii_case(&name)) {
                    Some((_, ds)) => self.table(ds.clone()),
                    None => stop(ErrorKind::Unsupported, format!("the layer '{name}' isn't available here")),
                }
            }
            F::OrderBy => {
                let Val::Set(s) = a else { return wrong("OrderBy needs a FeatureSet") };
                let by = self.text(b)?;
                self.order(&s.clone(), &by)
            }
            F::GroupBy => {
                let Val::Set(s) = a else { return wrong("GroupBy needs a FeatureSet") };
                let fields = self.named(b)?.into_iter().map(|(n, e, _)| (n, e)).collect::<Vec<_>>();
                let stats = self.named(args.get(2).unwrap_or(&Val::Null))?;
                self.group(&s.clone(), &fields, &stats)
            }
            F::Schema => {
                let (ds, shape) = match a {
                    Val::Set(s) => (s.ds.clone(), s.ds.geometry_type),
                    // The types are those of the values it holds.
                    a => {
                        let shape = match self.export(a, 0)? {
                            Value::Feature { geometry: Some((Geometry::Point(_) | Geometry::MultiPoint(_), _)), .. } => GeometryType::Point,
                            Value::Feature { geometry: Some((Geometry::Line(_), _)), .. } => GeometryType::Polyline,
                            Value::Feature { geometry: Some((Geometry::Polygon(_), _)), .. } => GeometryType::Polygon,
                            _ => GeometryType::None,
                        };
                        (self.alone(a)?.ds, shape)
                    }
                };
                let mut out = Vec::new();
                for f in &ds.fields {
                    let alias = f.alias.as_deref().unwrap_or(&f.name);
                    let item = vec![
                        ("name".into(), Val::text(f.name.as_str())),
                        ("alias".into(), Val::text(alias)),
                        ("type".into(), Val::text(esri_type(f.ty))),
                    ];
                    out.push(self.new_dict(item)?);
                }
                let fields = self.new_array(out)?;
                let shape = match shape {
                    GeometryType::Point => "esriGeometryPoint",
                    GeometryType::Polyline => "esriGeometryLine",
                    GeometryType::Polygon => "esriGeometryPolygon",
                    GeometryType::None => "esriGeometryNull",
                };
                self.new_dict(vec![
                    ("fields".into(), fields),
                    ("geometryType".into(), Val::text(shape)),
                    ("globalIdField".into(), Val::text("")),
                    ("objectIdField".into(), Val::text("")),
                ])
            }
            f => wrong(format!("{} isn't a function of features", f.name())),
        }
    }

    /// A table of the one feature's attributes, for a clause to be read against.
    fn alone(&mut self, v: &Val) -> Res<Set> {
        let whole = self.export(v, 0)?;
        let Value::Feature { attributes, .. } = whole else { return wrong(format!("a {} is not a feature", v.type_name())) };
        let (mut fields, mut row) = (Vec::new(), Vec::new());
        for (name, v) in attributes {
            let v = v.to_cell();
            let ty = match &v {
                crate::Value::Int(_) => FieldType::Integer,
                crate::Value::Float(_) => FieldType::Double,
                crate::Value::Bool(_) => FieldType::Boolean,
                crate::Value::Date(_) => FieldType::Date,
                crate::Value::DateTime(_) => FieldType::DateTime,
                _ => FieldType::Text,
            };
            fields.push(Field::new(name, ty));
            row.push(v);
        }
        let mut ds = Dataset::new("Feature", GeometryType::None, fields);
        ds.push(None, row);
        Ok(Set { ds: Arc::new(ds), rows: Rc::new(vec![0]) })
    }

    fn direction(&mut self, input: &Val, of: &Val, to: &Val) -> Res<Val> {
        use direction::Item;
        let said = |i: &mut Self, v: &Val, key: &str| -> Res<Option<String>> {
            let Val::Dict(d) = v else { return wrong("ConvertDirection needs dictionaries that say how to read and write it") };
            match i.dicts.get(*d).and_then(|d| find(d, key)).cloned() {
                None | Some(Val::Null) => Ok(None),
                Some(v) => i.text(&v).map(Some),
            }
        };
        let spec = |i: &mut Self, v: &Val| -> Res<(direction::Angle, direction::From)> {
            let angle = said(i, v, "angleType")?.unwrap_or_else(|| "degrees".into());
            let from = said(i, v, "directionType")?.unwrap_or_else(|| "north".into());
            Ok((direction::angle(&angle).or_else(wrong)?, direction::from(&from).or_else(wrong)?))
        };
        let (angle, from) = spec(self, of)?;
        let (out_angle, out_from) = spec(self, to)?;
        let items = match input {
            Val::Null => return Ok(Val::Null),
            Val::Text(t) => direction::items(t),
            Val::Array(i) => {
                let mut out = Vec::new();
                for v in self.items(*i)? {
                    self.spend(1)?;
                    match &v {
                        Val::Text(t) => out.extend(direction::items(t)),
                        v => out.push(Item::Number(self.number(v))),
                    }
                }
                out
            }
            v => vec![Item::Number(self.number(v))],
        };
        let north = direction::read(&items, angle, from).or_else(wrong)?;
        if said(self, to, "outputType")?.is_some_and(|t| t.eq_ignore_ascii_case("text")) {
            let Some(format) = said(self, to, "format")? else {
                return stop(ErrorKind::Unsupported, "RustGIS writes a direction as text only by a format");
            };
            self.spend(format.len())?;
            return self.new_text(direction::text(north, out_from, &format));
        }
        let mut out: Vec<Val> = direction::value(north, out_angle, out_from)
            .into_iter()
            .map(|i| match i {
                Item::Number(n) => Val::Num(n),
                Item::Letter(c) => Val::text(c.to_string()),
            })
            .collect();
        match (out.len(), out.pop()) {
            (1, Some(v)) => Ok(v),
            (_, last) => {
                out.extend(last);
                self.new_array(out)
            }
        }
    }

    fn feature_from(&mut self, d: usize) -> Res<Val> {
        let items = self.dicts.get(d).cloned().unwrap_or_default();
        let shape = match find(&items, "geometry").cloned() {
            None | Some(Val::Null) => None,
            Some(v) => self.shape_of(&v)?,
        };
        let attributes = match find(&items, "attributes") {
            Some(Val::Dict(a)) => self.dicts.get(*a).cloned().unwrap_or_default(),
            _ => Items::new(),
        };
        self.new_feature(attributes, shape)
    }

    /// A table of a dictionary as Esri's `FeatureSet` takes it: fields, a geometry type and
    /// features.
    fn feature_set(&mut self, d: usize) -> Res<Val> {
        let items = self.dicts.get(d).cloned().unwrap_or_default();
        let list = |i: &mut Self, key: &str| match find(&items, key) {
            Some(Val::Array(a)) => i.items(*a),
            _ => Ok(Vec::new()),
        };
        let mut fields = Vec::new();
        for f in list(self, "fields")? {
            let name = self.member(&f, "name")?;
            let ty = self.member(&f, "type")?;
            let ty = self.text(&ty)?.to_ascii_lowercase();
            let ty = match ty.strip_prefix("esrifieldtype").unwrap_or(&ty) {
                "string" | "guid" | "globalid" => FieldType::Text,
                "integer" | "smallinteger" | "biginteger" | "oid" | "long" => FieldType::Integer,
                "double" | "single" | "number" => FieldType::Double,
                "date" => FieldType::DateTime,
                "dateonly" => FieldType::Date,
                other => return wrong(format!("a field can't be of type '{other}'")),
            };
            fields.push(Field::new(self.text(&name)?, ty));
        }
        let kind = match find(&items, "geometryType").cloned() {
            None | Some(Val::Null) => GeometryType::None,
            Some(v) => match self.text(&v)?.to_ascii_lowercase().as_str() {
                "esrigeometrypoint" | "esrigeometrymultipoint" => GeometryType::Point,
                "esrigeometrypolyline" => GeometryType::Polyline,
                "esrigeometrypolygon" => GeometryType::Polygon,
                _ => GeometryType::None,
            },
        };
        let mut crs = match find(&items, "spatialReference").cloned() {
            Some(v) => self.crs_of(&v)?,
            None => None,
        };
        let features = list(self, "features")?;
        self.hold(features.len() * fields.len().max(1) * 32)?;
        let mut rows = Vec::new();
        for f in &features {
            let f = if let Val::Dict(d) = f { self.feature_from(*d)? } else { f.clone() };
            let Val::Feature(i) = f else { return wrong("a FeatureSet's features must be dictionaries or features") };
            let Some(f) = self.made.get(i).cloned() else { continue };
            let attrs = self.dicts.get(f.attributes).cloned().unwrap_or_default();
            let mut row = Vec::with_capacity(fields.len());
            for field in &fields {
                self.spend(1)?;
                let v = find(&attrs, &field.name).cloned().unwrap_or(Val::Null);
                row.push(self.stored(&v, field.ty)?);
            }
            if crs.is_none() {
                crs = f.shape.as_ref().and_then(|s| s.crs);
            }
            rows.push((f.shape.as_ref().map(|s| s.geom.clone()).filter(|_| kind != GeometryType::None), row));
        }
        let mut ds = Dataset::new("FeatureSet", kind, fields);
        if let Some(crs) = crs.filter(|_| kind != GeometryType::None)
            && let Err(e) = ds.hold_as(crs, Some(crs))
        {
            return wrong(e);
        }
        for (g, row) in rows {
            ds.push(g, row);
        }
        self.table(Arc::new(ds))
    }

    /// A value as a field of type `ty` holds it.
    fn stored(&mut self, v: &Val, ty: FieldType) -> Res<crate::Value> {
        if matches!(v, Val::Null) {
            return Ok(crate::Value::Null);
        }
        Ok(match ty {
            FieldType::Text => crate::Value::Text(self.text(v)?),
            FieldType::Date | FieldType::DateTime => match self.moment(v) {
                Some(m) if ty == FieldType::Date => crate::Value::Date(m.0.date()),
                Some(m) => crate::Value::DateTime(m.0),
                None => crate::Value::Null,
            },
            _ => match Value::Number(self.number(v)).to_cell() {
                crate::Value::Float(f) if ty == FieldType::Integer => crate::Value::Int(f as i64),
                crate::Value::Int(i) if ty == FieldType::Double => crate::Value::Float(i as f64),
                v => v,
            },
        })
    }

    /// A clause of a script with its variables (`@name`) written in.
    fn sql(&mut self, text: &str) -> Res<String> {
        let mut out = String::new();
        let mut rest = text;
        while let Some(at) = rest.find(['\'', '"', '@']) {
            out.push_str(rest.get(..at).unwrap_or(""));
            rest = rest.get(at..).unwrap_or("");
            let Some(mark) = rest.chars().next() else { break };
            let after = rest.get(1..).unwrap_or("");
            if mark != '@' {
                let end = after.find(mark).map_or(rest.len(), |i| i + 2);
                out.push_str(rest.get(..end).unwrap_or(""));
                rest = rest.get(end..).unwrap_or("");
                continue;
            }
            let end = after.find(|c: char| !(c.is_alphanumeric() || c == '_')).unwrap_or(after.len());
            let name = after.get(..end).unwrap_or("");
            let Some(v) = self.named_var(name) else {
                return stop(ErrorKind::Missing, format!("the clause's '@{name}' is not a variable"));
            };
            match v {
                Val::Null => out.push_str("NULL"),
                Val::Num(_) | Val::Bool(_) => out.push_str(&self.text(&v)?),
                v => {
                    let t = if let Val::Date(d) = v { d.0.to_string() } else { self.text(&v)? };
                    out.push_str(&format!("'{}'", t.replace('\'', "''")));
                }
            }
            rest = after.get(end..).unwrap_or("");
        }
        out.push_str(rest);
        Ok(out)
    }

    fn clause(&mut self, s: &Set, text: &str) -> Res<crate::query::Expr> {
        let text = self.sql(text)?;
        let e = crate::query::parse_fields(&text, &s.ds).or_else(|e| wrong(format!("the clause '{text}' can't be read: {e}")))?;
        // A script run for each row would take its own steps over again.
        if crate::query::runs_script(&e) {
            return wrong(format!("the clause '{text}' runs a script"));
        }
        // A long clause takes longer on each row.
        self.spend(s.rows.len().saturating_mul(text.len() / 64))?;
        Ok(e)
    }

    /// What a field, or an expression of fields, is on each row of a table.
    fn column(&mut self, s: &Set, by: &str) -> Res<Vec<crate::Value>> {
        // A field's name alone needs no quotes, whatever is in it.
        let e = match s.ds.field_index(by.trim()) {
            Some(i) => crate::query::Expr::Field(i),
            None => self.clause(s, by)?,
        };
        self.spend(s.rows.len())?;
        self.hold(s.rows.len() * 32)?;
        let env = crate::query::Env::default();
        let mut out = Vec::with_capacity(s.rows.len());
        for some in s.rows.chunks(ROWS_A_LOOK) {
            look()?;
            out.extend(some.iter().map(|r| crate::query::value(&e, &s.ds, *r, &env)));
        }
        Ok(out)
    }

    fn where_rows(&mut self, s: &Set, sql: &str) -> Res<Val> {
        let e = self.clause(s, sql)?;
        self.spend(s.rows.len())?;
        let mut rows = Vec::new();
        for some in s.rows.chunks(ROWS_A_LOOK) {
            look()?;
            rows.extend(some.iter().copied().filter(|r| crate::query::eval(&e, &s.ds, *r)));
        }
        Ok(Val::Set(Rc::new(Set { ds: s.ds.clone(), rows: Rc::new(rows) })))
    }

    fn order(&mut self, s: &Set, by: &str) -> Res<Val> {
        let mut keys = Vec::new();
        for part in by.split(',') {
            let part = part.trim();
            let (name, down) = match part.rsplit_once(char::is_whitespace) {
                Some((n, way)) if way.eq_ignore_ascii_case("desc") => (n, true),
                Some((n, way)) if way.eq_ignore_ascii_case("asc") => (n, false),
                _ => (part, false),
            };
            keys.push((self.column(s, name)?, down));
        }
        let mut order: Vec<usize> = (0..s.rows.len()).collect();
        self.spend(order.len() * 4)?;
        order.sort_by(|a, b| {
            for (column, down) in &keys {
                let o = match (column.get(*a), column.get(*b)) {
                    (Some(x), Some(y)) => crate::value::cmp_values(x, y),
                    _ => std::cmp::Ordering::Equal,
                };
                if !o.is_eq() {
                    return if *down { o.reverse() } else { o };
                }
            }
            std::cmp::Ordering::Equal
        });
        let rows = order.into_iter().filter_map(|i| s.rows.get(i).copied()).collect();
        Ok(Val::Set(Rc::new(Set { ds: s.ds.clone(), rows: Rc::new(rows) })))
    }

    /// The names, expressions and statistics of `GroupBy`'s arguments: a field's name, or a
    /// dictionary, or an array of either.
    fn named(&mut self, v: &Val) -> Res<Vec<(String, String, String)>> {
        let items = match v {
            Val::Null => Vec::new(),
            Val::Array(i) => self.items(*i)?,
            v => vec![v.clone()],
        };
        let mut out = Vec::new();
        for v in &items {
            out.push(match v {
                Val::Text(t) => (t.to_string(), t.to_string(), String::new()),
                v => {
                    let name = self.member(v, "name")?;
                    let expression = self.member(v, "expression")?;
                    let statistic = self.member(v, "statistic").unwrap_or(Val::Null);
                    (self.text(&name)?, self.text(&expression)?, self.text(&statistic)?.to_ascii_lowercase())
                }
            });
        }
        Ok(out)
    }

    /// One row for each combination of values of `fields`, with statistics of the rows it stands
    /// for.
    fn group(&mut self, s: &Set, fields: &[(String, String)], stats: &[(String, String, String)]) -> Res<Val> {
        let mut keys = Vec::new();
        for (_, e) in fields {
            keys.push(self.column(s, e)?);
        }
        let mut values = Vec::new();
        for (_, e, stat) in stats {
            // `count` can take `*` or 1.
            let e = if e.trim() == "*" { "1" } else { e };
            values.push((self.column(s, e)?, stat.as_str()));
        }
        // Rows in the order of their keys, so equal ones are together.
        let key = |i: usize| keys.iter().map(|k| k.get(i).cloned().unwrap_or_default()).collect::<Vec<_>>();
        let compare = |a: &usize, b: &usize| {
            let by = keys.iter().map(|k| match (k.get(*a), k.get(*b)) {
                (Some(x), Some(y)) => crate::value::cmp_values(x, y).then_with(|| x.to_string().cmp(&y.to_string())),
                _ => std::cmp::Ordering::Equal,
            });
            by.fold(std::cmp::Ordering::Equal, std::cmp::Ordering::then)
        };
        let mut order: Vec<usize> = (0..s.rows.len()).collect();
        self.spend(order.len() * 4)?;
        order.sort_by(compare);
        let type_of = |column: &[crate::Value]| {
            let v = column.iter().find(|v| !v.is_null());
            match v {
                Some(crate::Value::Int(_) | crate::Value::Bool(_)) => FieldType::Integer,
                Some(crate::Value::Float(_)) => FieldType::Double,
                Some(crate::Value::Date(_)) => FieldType::Date,
                Some(crate::Value::DateTime(_)) => FieldType::DateTime,
                _ => FieldType::Text,
            }
        };
        let mut rows = Vec::new();
        for group in order.chunk_by(|a, b| compare(a, b).is_eq()) {
            let mut row = group.first().map(|i| key(*i)).unwrap_or_default();
            for (column, stat) in &values {
                let present: Vec<&crate::Value> = group.iter().filter_map(|i| column.get(*i)).filter(|v| !v.is_null()).collect();
                let n: Vec<f64> = present.iter().filter_map(|v| v.as_f64()).collect();
                row.push(match *stat {
                    "count" => crate::Value::Int(present.len() as i64),
                    "min" => present.into_iter().min_by(|a, b| crate::value::cmp_values(*a, *b)).cloned().unwrap_or_default(),
                    "max" => present.into_iter().max_by(|a, b| crate::value::cmp_values(*a, *b)).cloned().unwrap_or_default(),
                    _ if n.is_empty() => crate::Value::Null,
                    "sum" => crate::Value::Float(statistic(F::Sum, &n)),
                    "avg" | "average" | "mean" => crate::Value::Float(statistic(F::Mean, &n)),
                    // A database's, of a sample.
                    "stdev" | "stddev" | "var" | "variance" => {
                        let k = n.len() as f64;
                        let v = if n.len() > 1 { statistic(F::Variance, &n) * k / (k - 1.0) } else { 0.0 };
                        crate::Value::Float(if stat.starts_with("st") { v.sqrt() } else { v })
                    }
                    other => return wrong(format!("'{other}' is not a statistic")),
                });
            }
            rows.push(row);
        }
        let names = fields.iter().map(|f| &f.0).chain(stats.iter().map(|f| &f.0));
        let fields = names
            .enumerate()
            .map(|(i, n)| Field::new(n.clone(), type_of(&rows.iter().filter_map(|r| r.get(i).cloned()).collect::<Vec<_>>())))
            .collect();
        let mut ds = Dataset::new("GroupBy", GeometryType::None, fields);
        for row in rows {
            ds.push(None, row);
        }
        self.table(Arc::new(ds))
    }

    /// The coded values and subtypes of the feature's layer.
    fn codes(&mut self, f: F, args: &[Val]) -> Res<Val> {
        let Some(codes) = self.ctx.codes else {
            return stop(ErrorKind::Unsupported, format!("{} needs the layer's coded values, which aren't here", f.name()));
        };
        if !matches!(args.first(), Some(Val::Row)) {
            return stop(ErrorKind::Unsupported, format!("RustGIS has {} of $feature only", f.name()));
        }
        // The feature's own subtype, or the one asked for.
        let own = match &codes.subtype_field {
            Some(field) => self.row_field(field)?,
            None => Val::Null,
        };
        match f {
            F::SubtypeCode => return Ok(own),
            F::Subtypes if codes.subtype_field.is_none() => return Ok(Val::Null),
            F::SubtypeName => {
                let name = codes.subtypes.iter().find(|s| matches!(own, Val::Num(n) if n == s.0 as f64));
                return Ok(Val::text(name.map_or("", |s| s.1.as_str())));
            }
            F::Subtypes => {
                let mut list = Vec::new();
                for (code, name) in &codes.subtypes {
                    let name = self.new_text(name.clone())?;
                    list.push(self.new_dict(vec![("code".into(), Val::Num(*code as f64)), ("name".into(), name)])?);
                }
                let list = self.new_array(list)?;
                let field = codes.subtype_field.as_deref().map_or(Val::Null, Val::text);
                return self.new_dict(vec![("subtypeField".into(), field), ("subtypes".into(), list)]);
            }
            _ => {}
        }
        let field = self.text(args.get(1).unwrap_or(&Val::Null))?;
        let last = if f == F::Domain { args.get(2) } else { args.get(3) };
        let subtype = match last {
            None | Some(Val::Null) => own,
            // By its name, or its code.
            Some(v) => {
                let name = self.text(v)?;
                let named = codes.subtypes.iter().find(|s| matches!(v, Val::Text(_)) && s.1 == name);
                Val::Num(named.map_or_else(|| self.number(v), |s| s.0 as f64))
            }
        };
        let subtype = matches!(subtype, Val::Num(_)).then(|| self.number(&subtype));
        let of_field = || codes.domains.iter().filter(|d| d.field.eq_ignore_ascii_case(&field));
        let domain =
            of_field().find(|d| d.subtype.is_some_and(|s| Some(s as f64) == subtype)).or_else(|| of_field().find(|d| d.subtype.is_none()));
        let Some(domain) = domain else {
            // The field takes any value.
            return Ok(if f == F::Domain { Val::Null } else { Val::text("") });
        };
        if f == F::Domain {
            let mut list = Vec::new();
            for (code, name) in &domain.codes {
                let code = self.cell(code.clone())?;
                let name = self.new_text(name.clone())?;
                list.push(self.new_dict(vec![("code".into(), code), ("name".into(), name)])?);
            }
            let ty = match self.ctx.feature.and_then(|r| r.field(&field)) {
                Some(crate::Value::Int(_)) => "esriFieldTypeInteger",
                Some(crate::Value::Float(_)) => "esriFieldTypeDouble",
                Some(crate::Value::Date(_) | crate::Value::DateTime(_)) => "esriFieldTypeDate",
                Some(crate::Value::Text(_)) => "esriFieldTypeString",
                // An empty field says nothing of its type: its codes do.
                _ if domain.range.is_some() => "esriFieldTypeDouble",
                _ if matches!(domain.codes.first(), Some((crate::Value::Int(_), _))) => "esriFieldTypeInteger",
                _ => "esriFieldTypeString",
            };
            let kind = if domain.range.is_some() { "range" } else { "codedValue" };
            let mut out: Items =
                vec![("type".into(), Val::text(kind)), ("name".into(), Val::text(domain.name.clone())), ("dataType".into(), Val::text(ty))];
            match domain.range {
                Some((lo, hi)) => out.extend([("min".into(), Val::Num(lo)), ("max".into(), Val::Num(hi))]),
                None => out.push(("codedValues".into(), self.new_array(list)?)),
            }
            return self.new_dict(out);
        }
        let v = match args.get(2) {
            Some(v) => v.clone(),
            None => self.row_field(&field)?,
        };
        self.spend(domain.codes.len() / 4)?;
        let v = self.text(&v)?;
        // Codes are compared as text, as a code kept in JSON may have changed its kind.
        for (code, name) in &domain.codes {
            let code = self.cell(code.clone())?;
            if f == F::DomainName && self.text(&code)? == v {
                return self.new_text(name.clone());
            }
            if f == F::DomainCode && *name == v {
                return Ok(code);
            }
        }
        // A script may ask for the code of a value that is a code already.
        Ok(Val::text(""))
    }

    // Geometry.

    fn crs_of(&mut self, v: &Val) -> Res<Option<Crs>> {
        let wkid = match v {
            Val::Null => return Ok(None),
            Val::Num(n) => *n,
            v => {
                let w = self.member(v, "latestWkid").or_else(|_| self.member(v, "wkid"))?;
                if matches!(w, Val::Null) {
                    return Ok(None);
                }
                self.number(&w)
            }
        };
        if !(1.0..=1e6).contains(&wkid) || wkid.fract() != 0.0 {
            return wrong("a spatial reference needs a wkid");
        }
        let code = wkid as u32;
        // Esri's own numbers for Web Mercator.
        if matches!(code, 102_100 | 102_113 | 900_913) {
            return Ok(Some(Crs::WebMercator));
        }
        match Crs::from_epsg(code).or_else(|| crate::raster::crs::esri_crs(code)) {
            Some(c) => Ok(Some(c)),
            None => stop(ErrorKind::Unsupported, format!("RustGIS doesn't have the spatial reference {code}")),
        }
    }

    /// The shape a value is or has; none for a feature without one.
    fn shape_of(&mut self, v: &Val) -> Res<Option<Rc<Shape>>> {
        match v {
            Val::Shape(s) => Ok(Some(s.clone())),
            Val::Row => self.row_shape(),
            Val::Feature(i) => Ok(self.made.get(*i).and_then(|f| f.shape.clone())),
            Val::Null => Ok(None),
            Val::Dict(i) => self.shape_from(*i).map(Some),
            Val::Text(t) => match self.read_json(&t.clone())? {
                Val::Dict(i) => self.shape_from(i).map(Some),
                _ => wrong("the text is not a geometry"),
            },
            v => wrong(format!("a {} has no geometry", v.type_name())),
        }
    }

    /// A point of a dictionary, an array of numbers or a point.
    fn coord(&mut self, v: &Val) -> Res<(Coord, Option<Crs>)> {
        let pair = match v {
            Val::Shape(s) => match &s.geom {
                Geometry::Point(c) => return Ok((*c, s.crs)),
                _ => return wrong("a point is needed"),
            },
            Val::Array(i) => {
                let a = self.items(*i)?;
                (a.first().cloned().unwrap_or(Val::Null), a.get(1).cloned().unwrap_or(Val::Null))
            }
            v => (self.member(v, "x")?, self.member(v, "y")?),
        };
        match pair {
            (Val::Num(x), Val::Num(y)) => Ok((Coord::new(x, y), None)),
            _ => wrong("a point needs an x and a y that are numbers"),
        }
    }

    fn coords(&mut self, v: &Val) -> Res<Vec<Coord>> {
        let Val::Array(i) = v else { return wrong("an array of points is needed") };
        let items = self.items(*i)?;
        self.hold(items.len() * 16)?;
        let mut out = Vec::with_capacity(items.len());
        for v in &items {
            self.spend(1)?;
            out.push(self.coord(v)?.0);
        }
        Ok(out)
    }

    fn parts(&mut self, v: &Val) -> Res<Vec<Vec<Coord>>> {
        let Val::Array(i) = v else { return wrong("an array of arrays of points is needed") };
        let items = self.items(*i)?;
        let mut out = Vec::with_capacity(items.len());
        for v in &items {
            out.push(self.coords(v)?);
        }
        Ok(out)
    }

    /// A shape of a dictionary as Esri writes it: `x` and `y`, `points`, `paths`, `rings`, or an
    /// extent's corners.
    fn shape_from(&mut self, d: usize) -> Res<Rc<Shape>> {
        let items = self.dicts.get(d).cloned().unwrap_or_default();
        let crs = match find(&items, "spatialReference").cloned() {
            Some(v) => self.crs_of(&v)?,
            None => None,
        };
        let geom = if let Some(v) = find(&items, "paths") {
            Geometry::Line(self.parts(v)?)
        } else if let Some(v) = find(&items, "rings") {
            shape::polygon_of(self.parts(v)?)
        } else if let Some(v) = find(&items, "points") {
            Geometry::MultiPoint(self.coords(v)?)
        } else if find(&items, "xmin").is_some() {
            let at = |k: &str| find(&items, k).map_or(f64::NAN, |v| self.number(v));
            let e = rustgis_geom::Extent { min_x: at("xmin"), min_y: at("ymin"), max_x: at("xmax"), max_y: at("ymax") };
            return Ok(Rc::new(shape::rectangle(&e, crs)));
        } else {
            Geometry::Point(self.coord(&Val::Dict(d))?.0)
        };
        Ok(Rc::new(Shape { geom, extent: false, crs }))
    }

    /// A geometry function's result: none is a null, and a refusal the script's error.
    fn shaped(&mut self, s: Result<Option<Shape>, String>) -> Res<Val> {
        match s {
            Ok(Some(s)) => self.new_shape(s),
            Ok(None) => Ok(Val::Null),
            Err(e) => wrong(e),
        }
    }

    fn unit(&mut self, v: Option<&Val>) -> Res<Option<String>> {
        match v {
            None | Some(Val::Null) => Ok(None),
            Some(v) => self.text(v).map(Some),
        }
    }

    fn geometry(&mut self, f: F, args: &[Val]) -> Res<Val> {
        let null = Val::Null;
        let a = args.first().unwrap_or(&null);
        let b = args.get(1).unwrap_or(&null);
        let c = args.get(2).unwrap_or(&null);
        let refuse = |e: String| -> Res<Val> { wrong(e) };
        let relation = matches!(
            f,
            F::Contains | F::Crosses | F::Disjoint | F::EnvelopeIntersects | F::Intersects | F::Overlaps | F::Touches | F::Within
        );
        // A table is filtered by what its shapes are to the other.
        if relation {
            match (a, b) {
                (Val::Set(s), other) | (other, Val::Set(s)) => return self.related_rows(f, &s.clone(), other, matches!(a, Val::Set(_))),
                _ => {}
            }
        }
        let curve = match f {
            F::AreaGeodetic | F::LengthGeodetic => args.get(2),
            F::DistanceGeodetic => args.get(3),
            _ => None,
        };
        if let Some(v) = curve.filter(|v| !matches!(v, Val::Null)) {
            let name = self.text(v)?;
            if !name.eq_ignore_ascii_case("geodesic") {
                return stop(ErrorKind::Unsupported, format!("RustGIS measures along geodesics, not by '{name}'"));
            }
        }
        // The area or length of a table is that of its shapes together.
        if let (F::Area | F::AreaGeodetic | F::Length | F::LengthGeodetic, Val::Set(s)) = (f, a) {
            let mut sum = 0.0;
            for row in s.rows.clone().iter() {
                let v = self.feature_of(&s.ds.clone(), *row)?;
                let n = self.geometry(f, &[v, b.clone()])?;
                sum += self.number(&n);
            }
            return Ok(Val::Num(sum));
        }
        match f {
            F::Union => {
                let list = self.list(args)?;
                let mut shapes = Vec::new();
                for v in &list {
                    shapes.extend(self.shape_of(v)?);
                }
                let n: usize = shapes.iter().map(|s| s.geom.coord_count()).sum();
                self.spend(n)?;
                let s = shape::union(&shapes.iter().map(|s| &**s).collect::<Vec<_>>());
                return self.shaped(s);
            }
            F::Point | F::Multipoint | F::Polyline | F::Polygon => {
                let Some(s) = self.shape_of(a)? else { return Ok(Val::Null) };
                let kind = matches!(
                    (f, &s.geom),
                    (F::Point, Geometry::Point(_))
                        | (F::Multipoint, Geometry::MultiPoint(_))
                        | (F::Polyline, Geometry::Line(_))
                        | (F::Polygon, Geometry::Polygon(_))
                );
                return if kind { Ok(Val::Shape(s)) } else { wrong(format!("this is not a {}", f.name().to_lowercase())) };
            }
            F::Angle | F::Bearing => {
                let mut at = Vec::new();
                for v in args {
                    match self.shape_of(v)?.as_ref().map(|s| &s.geom) {
                        Some(Geometry::Point(c)) => at.push(*c),
                        Some(_) => return wrong(format!("{} needs points", f.name())),
                        None => return Ok(Val::Null),
                    }
                }
                let of = if f == F::Angle { shape::angle } else { shape::bearing };
                return Ok(match at.as_slice() {
                    [a, b, rest @ ..] => Val::Num(of(*a, *b, rest.first().copied())),
                    _ => Val::Null,
                });
            }
            F::RingIsClockwise => {
                let ring = self.coords(a)?;
                return Ok(Val::Bool(shape::is_clockwise(&ring)));
            }
            F::SetGeometry => {
                let Val::Feature(i) = a else { return wrong("SetGeometry needs a feature the script made") };
                let s = self.shape_of(b)?;
                if let Some(f) = self.made.get_mut(*i) {
                    f.shape = s;
                }
                return Ok(Val::Null);
            }
            // An array's is the mean of its points.
            F::Centroid if matches!(a, Val::Array(_)) => {
                let points = self.coords(a)?;
                let first = match a {
                    Val::Array(i) => self.arrays.get(*i).and_then(|p| p.first()).cloned(),
                    _ => None,
                };
                let crs = first.and_then(|v| if let Val::Shape(s) = v { s.crs } else { None });
                let n = points.len() as f64;
                if points.is_empty() {
                    return Ok(Val::Null);
                }
                let (x, y) = points.iter().fold((0.0, 0.0), |(x, y), p| (x + p.x, y + p.y));
                return self.new_shape(shape::point(Coord::new(x / n, y / n), crs));
            }
            _ => {}
        }
        let Some(s) = self.shape_of(a)? else {
            // Of nothing: no measure and no shape, and nothing it touches.
            return Ok(match f {
                F::Area | F::AreaGeodetic | F::Length | F::LengthGeodetic => Val::Num(0.0),
                F::Disjoint => Val::Bool(true),
                _ if relation || f == F::Relate => Val::Bool(false),
                _ => Val::Null,
            });
        };
        let size = s.geom.coord_count();
        // Along geodesics, a corner takes as long as some ten steps; two leave room for a coastline.
        let geodetic = matches!(f, F::AreaGeodetic | F::LengthGeodetic);
        self.spend(if geodetic { size.saturating_mul(2) } else { size / 4 })?;
        // Functions of one shape.
        match f {
            F::Geometry => return Ok(Val::Shape(s)),
            F::Extent => return self.new_shape(shape::rectangle(&s.geom.extent(), s.crs)),
            F::Area | F::AreaGeodetic | F::Length | F::LengthGeodetic => {
                let unit = self.unit(args.get(1))?;
                let of = match f {
                    F::Area => shape::area,
                    F::AreaGeodetic => shape::area_geodetic,
                    F::Length => shape::length,
                    _ => shape::length_geodetic,
                };
                return of(&s, unit.as_deref()).map_or_else(refuse, |n| Ok(Val::Num(n)));
            }
            F::Centroid if !matches!(b, Val::Null) => {
                let how = self.text(b)?;
                return match how.to_ascii_lowercase().as_str() {
                    "geometric" => self.shaped(Ok(shape::centroid(&s))),
                    "labelpoint" => self.shaped(Ok(s.geom.label_point().map(|c| shape::point(c, s.crs)))),
                    _ => wrong(format!("Centroid has no algorithm '{how}'")),
                };
            }
            F::Centroid => return self.shaped(Ok(shape::centroid(&s))),
            F::LabelPoint => return self.shaped(Ok(s.geom.label_point().map(|c| shape::point(c, s.crs)))),
            F::ConvexHull => return self.shaped(shape::convex_hull(&s)),
            F::Buffer => {
                let (by, unit) = (self.number(b), self.unit(args.get(2))?);
                self.spend(size * 8)?;
                return self.shaped(shape::buffer(&s, by, unit.as_deref()));
            }
            F::Densify => {
                let (most, unit) = (self.number(b), self.unit(args.get(2))?);
                return self.shaped(shape::densify(&s, most, unit.as_deref()).map(Some));
            }
            F::Generalize => {
                // The third argument asks to drop parts that collapse, which this keeps.
                let (tolerance, unit) = (self.number(b), self.unit(args.get(3))?);
                self.spend(size)?;
                return self.shaped(shape::generalize(&s, tolerance, unit.as_deref()).map(Some));
            }
            F::Rotate => {
                let about = match c {
                    Val::Null => match &s.geom {
                        Geometry::Point(p) => *p,
                        _ => match shape::centroid(&s).map(|c| c.geom) {
                            Some(Geometry::Point(p)) => p,
                            _ => return Ok(Val::Null),
                        },
                    },
                    v => match self.shape_of(v)?.as_ref().map(|s| &s.geom) {
                        Some(Geometry::Point(p)) => *p,
                        _ => return wrong("Rotate needs a point to turn about"),
                    },
                };
                let by = self.number(b);
                return self.new_shape(shape::rotate(&s, by, about));
            }
            F::MultiPartToSinglePart => {
                let parts: Vec<Geometry> = match &s.geom {
                    Geometry::MultiPoint(p) => p.iter().map(|c| Geometry::Point(*c)).collect(),
                    Geometry::Line(p) => p.iter().map(|l| Geometry::Line(vec![l.clone()])).collect(),
                    Geometry::Polygon(p) => p.iter().map(|r| Geometry::Polygon(vec![r.clone()])).collect(),
                    g => vec![g.clone()],
                };
                let mut out = Vec::new();
                for geom in parts {
                    out.push(self.new_shape(Shape { geom, extent: false, crs: s.crs })?);
                }
                return self.new_array(out);
            }
            F::DistanceToCoordinate => {
                let at = self.number(b);
                return match shape::along(&s, at) {
                    Ok(p) => self.along(p, s.crs),
                    Err(e) => wrong(e),
                };
            }
            _ => {}
        }
        let Some(t) = self.shape_of(b)? else {
            return Ok(if f == F::Disjoint {
                Val::Bool(true)
            } else if relation || f == F::Relate {
                Val::Bool(false)
            } else {
                Val::Null
            });
        };
        self.spend(t.geom.coord_count() / 4)?;
        // Functions of two.
        match f {
            F::Distance => {
                let unit = self.unit(args.get(2))?;
                shape::distance(&s, &t, unit.as_deref()).map_or_else(refuse, |n| Ok(n.map_or(Val::Null, Val::Num)))
            }
            F::DistanceGeodetic => {
                let unit = self.unit(args.get(2))?;
                shape::distance_geodetic(&s, &t, unit.as_deref()).map_or_else(refuse, |n| Ok(Val::Num(n)))
            }
            F::Intersection | F::Clip => self.shaped(shape::intersection(&s, &t)),
            F::Difference => self.shaped(shape::difference(&s, &t)),
            F::SymmetricDifference => self.shaped(shape::symmetric_difference(&s, &t)),
            F::NearestCoordinate | F::NearestVertex => {
                let near = if f == F::NearestVertex { shape::nearest_vertex(&s, &t) } else { shape::nearest(&s, &t) };
                match near {
                    Ok(Some((c, d))) => {
                        let at = self.new_shape(shape::point(c, s.crs))?;
                        self.new_dict(vec![("coordinate".into(), at), ("distance".into(), Val::Num(d))])
                    }
                    Ok(None) => Ok(Val::Null),
                    Err(e) => wrong(e),
                }
            }
            F::PointToCoordinate => match shape::nearest_along(&s, &t) {
                Ok(p) => self.along(p, s.crs),
                Err(e) => wrong(e),
            },
            F::Relate => {
                let pattern = self.text(c)?;
                match shape::relate(&s, &t).map(|m| m.matches(&pattern)) {
                    Ok(Ok(y)) => Ok(Val::Bool(y)),
                    Ok(Err(_)) => wrong(format!("'{pattern}' is not a relation: nine of 0, 1, 2, T, F and * are needed")),
                    Err(e) => wrong(e),
                }
            }
            f => self.related(f, &s, &t).map(Val::Bool),
        }
    }

    fn along(&mut self, p: Option<shape::Along>, crs: Option<Crs>) -> Res<Val> {
        let Some(p) = p else { return Ok(Val::Null) };
        let at = self.new_shape(shape::point(p.at, crs))?;
        self.new_dict(vec![
            ("coordinate".into(), at),
            ("distanceAlong".into(), Val::Num(p.along)),
            ("partId".into(), Val::Num(p.part as f64)),
            ("segmentId".into(), Val::Num(p.segment as f64)),
        ])
    }

    fn related(&mut self, f: F, a: &Shape, b: &Shape) -> Res<bool> {
        let (x, y) = (a.geom.extent(), b.geom.extent());
        let apart = !x.intersects(&y);
        if let (Some(p), Some(q)) = (a.crs, b.crs)
            && p != q
        {
            return wrong("the shapes are in different coordinate systems");
        }
        if f == F::EnvelopeIntersects {
            return Ok(!apart);
        }
        if apart {
            return Ok(f == F::Disjoint);
        }
        self.spend(a.geom.coord_count() + b.geom.coord_count())?;
        let m = shape::relate(a, b).or_else(wrong)?;
        Ok(match f {
            F::Contains => m.is_contains(),
            F::Crosses => m.is_crosses(),
            F::Disjoint => m.is_disjoint(),
            F::Intersects => m.is_intersects(),
            F::Overlaps => m.is_overlaps(),
            F::Touches => m.is_touches(),
            F::Within => m.is_within(),
            f => return wrong(format!("{} isn't a relation", f.name())),
        })
    }

    /// The rows of a table whose shapes are so related to one, which comes second when `set_first`.
    fn related_rows(&mut self, f: F, s: &Set, other: &Val, set_first: bool) -> Res<Val> {
        let shape = self.shape_of(other)?;
        let mut rows = Vec::new();
        if let Some(shape) = shape {
            for r in s.rows.iter() {
                self.spend(2)?;
                let Some(g) = s.ds.features.row(*r).and_then(|r| r.geometry()) else { continue };
                let Some((geom, crs)) = super::in_source_crs(&s.ds, g) else { continue };
                let row = Shape { geom, extent: false, crs };
                if if set_first { self.related(f, &row, &shape)? } else { self.related(f, &shape, &row)? } {
                    rows.push(*r);
                }
            }
        }
        Ok(Val::Set(Rc::new(Set { ds: s.ds.clone(), rows: Rc::new(rows) })))
    }
}

/// `IsEmpty`: a null or a text with nothing in it.
fn is_empty(v: &Val) -> bool {
    match v {
        Val::Null => true,
        Val::Text(t) => t.is_empty(),
        _ => false,
    }
}

fn esri_type(ty: FieldType) -> &'static str {
    match ty {
        FieldType::Integer => "esriFieldTypeInteger",
        FieldType::Double => "esriFieldTypeDouble",
        FieldType::Date => "esriFieldTypeDateOnly",
        FieldType::DateTime => "esriFieldTypeDate",
        _ => "esriFieldTypeString",
    }
}
