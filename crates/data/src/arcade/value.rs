//! Values while a script runs, and what it gives in the end.

use super::catalog::F;
use super::format;
use super::shape::Shape;
use super::zones::{Shown, Zone};
use crate::date::{Date, DateTime, days_from_civil};
use crate::raster::Crs;
use crate::{Dataset, Geometry};
use std::rc::Rc;
use std::sync::Arc;

const MINUTE_US: i64 = 60_000_000;
const DAY_US: i64 = 86_400_000_000;

/// A date and time. One read from a field without a zone is taken as the clock shows it, as UTC.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Moment(pub DateTime, Option<Zone>);

/// Where a date's clock is.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Place {
    Unknown,
    /// Minutes ahead of UTC.
    Ahead(i16),
    In(Zone),
}

impl Moment {
    pub fn of(d: DateTime) -> Moment {
        Moment(d, None)
    }

    /// The clock time `micros` (as if UTC) at `place`; none past the year 9999.
    pub fn at_clock(micros: i64, place: Place) -> Option<Moment> {
        let ahead = match place {
            Place::Unknown => return DateTime::local(micros).map(Moment::of),
            Place::Ahead(m) => m,
            Place::In(z) => z.minutes_at_clock(micros.div_euclid(1_000_000)),
        };
        Moment::at(micros.checked_sub(i64::from(ahead) * MINUTE_US)?, place)
    }

    /// `micros` since 1970 UTC as the clocks at `place` show it.
    pub fn at(micros: i64, place: Place) -> Option<Moment> {
        Some(match place {
            Place::Unknown => Moment::of(DateTime::local(micros)?),
            Place::Ahead(m) => Moment::of(DateTime::with_offset(micros, m)?),
            Place::In(z) => Moment(DateTime::with_offset(micros, z.minutes(micros.div_euclid(1_000_000)))?, Some(z)),
        })
    }

    pub fn place(self) -> Place {
        match (self.1, self.0.offset()) {
            (Some(z), _) => Place::In(z),
            (None, Some(m)) => Place::Ahead(m),
            (None, None) => Place::Unknown,
        }
    }

    /// What the clocks of its zone show then, when it is one with a name.
    pub fn shown(self) -> Option<(Zone, Shown)> {
        let z = self.1?;
        Some((z, z.at(self.0.micros().div_euclid(1_000_000))?))
    }

    pub fn from_epoch_ms(ms: f64) -> Option<Moment> {
        if !ms.is_finite() || ms.abs() > 1e15 {
            return None;
        }
        DateTime::with_offset((ms.trunc() as i64).checked_mul(1000)?, 0).map(Moment::of)
    }

    /// The same clock reading a part changed: `micros` more.
    pub fn plus(self, micros: i64) -> Option<Moment> {
        Moment::at_clock(self.clock().checked_add(micros)?, self.place())
    }

    /// Microseconds since 1970 as its own clock shows them.
    pub fn clock(self) -> i64 {
        self.0.micros() + self.offset() * MINUTE_US
    }

    /// Minutes from UTC, 0 without a zone.
    pub fn offset(self) -> i64 {
        i64::from(self.0.offset().unwrap_or(0))
    }

    pub fn epoch_ms(self) -> i64 {
        self.0.micros().div_euclid(1000)
    }

    pub fn days(self) -> i64 {
        self.clock().div_euclid(DAY_US)
    }

    /// Microseconds since its midnight.
    pub fn time(self) -> i64 {
        self.clock().rem_euclid(DAY_US)
    }

    pub fn ymd(self) -> (i64, i64, i64) {
        crate::date::civil_from_days(self.days())
    }

    /// Hour, minute, second and millisecond.
    pub fn hms(self) -> (i64, i64, i64, i64) {
        let ms = self.time() / 1000;
        (ms / 3_600_000, ms / 60_000 % 60, ms / 1000 % 60, ms % 1000)
    }

    /// 0 for Sunday to 6.
    pub fn weekday(self) -> i64 {
        (self.days() + 4).rem_euclid(7)
    }

    /// 1 for Monday to 7.
    pub fn iso_weekday(self) -> i64 {
        (self.days() + 3).rem_euclid(7) + 1
    }

    pub fn day_of_year(self) -> i64 {
        self.days() - days_from_civil(self.ymd().0, 1, 1) + 1
    }

    /// The ISO 8601 year and week.
    pub fn iso_week(self) -> (i64, i64) {
        // The Thursday of its week is in the week's year.
        let thursday = self.days() - self.iso_weekday() + 4;
        let year = crate::date::civil_from_days(thursday).0;
        (year, (thursday - days_from_civil(year, 1, 1)) / 7 + 1)
    }

    /// The year and week where weeks start on Sunday and the first holds 1 January.
    pub fn us_week(self) -> (i64, i64) {
        let saturday = self.days() - self.weekday() + 6;
        let year = crate::date::civil_from_days(saturday).0;
        (year, (saturday - days_from_civil(year, 1, 1)) / 7 + 1)
    }

    /// `2026-03-05T14:30:00+02:00`, without the offset when it has no zone.
    pub fn text(self) -> String {
        let pattern = if self.0.offset().is_some() { "YYYY-MM-DD[T]HH:mm:ssZZ" } else { "YYYY-MM-DD[T]HH:mm:ss" };
        format::date_by(&self, pattern)
    }
}

/// Features read as a table: a dataset, or some of its rows.
#[derive(Clone, Debug)]
pub(super) struct Set {
    pub ds: Arc<Dataset>,
    pub rows: Rc<Vec<usize>>,
}

/// A value while a script runs. Arrays, dictionaries and features are kept by the interpreter
/// ([`super::eval::Interp`]) and named by their place there, so two variables can hold the same one,
/// one that holds itself is let go of when the script ends, and copying a value copies nothing.
#[derive(Clone, Debug)]
pub(super) enum Val {
    Null,
    Bool(bool),
    Num(f64),
    Text(Arc<str>),
    Date(Moment),
    DateOnly(Date),
    /// Milliseconds since midnight.
    Time(i64),
    Array(usize),
    Dict(usize),
    /// The feature the script runs for.
    Row,
    Feature(usize),
    Shape(Rc<Shape>),
    Set(Rc<Set>),
    /// A function of the script, or a built-in one.
    Own(usize),
    BuiltIn(F),
    /// `$datastore` or `$map`: something only [`F::FeatureSetByName`] takes.
    Store,
}

impl Val {
    pub fn text(s: impl Into<Arc<str>>) -> Val {
        Val::Text(s.into())
    }

    /// What `TypeOf` calls it.
    pub fn type_name(&self) -> &'static str {
        match self {
            Val::Null => "Null",
            Val::Bool(_) => "Boolean",
            Val::Num(_) => "Number",
            Val::Text(_) => "String",
            Val::Date(_) => "Date",
            Val::DateOnly(_) => "DateOnly",
            Val::Time(_) => "Time",
            Val::Array(_) => "Array",
            Val::Dict(_) => "Dictionary",
            Val::Row | Val::Feature(_) => "Feature",
            Val::Shape(s) => s.type_name(),
            Val::Set(_) => "FeatureSet",
            Val::Own(_) | Val::BuiltIn(_) => "Function",
            Val::Store => "FeatureSetCollection",
        }
    }
}

/// What a script gives: the value it returned, with nothing left of the interpreter.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Null,
    Bool(bool),
    Number(f64),
    Text(String),
    /// A date, or a date and time.
    Date(DateTime),
    DateOnly(Date),
    /// A time of day, in milliseconds since midnight.
    Time(i64),
    Array(Vec<Value>),
    /// Keys in the order they were added.
    Dictionary(Vec<(String, Value)>),
    /// A shape and the system its coordinates are in.
    Geometry(Geometry, Option<Crs>),
    Feature {
        attributes: Vec<(String, Value)>,
        geometry: Option<(Geometry, Option<Crs>)>,
    },
    FeatureSet(Arc<Dataset>),
}

impl Value {
    /// The value under `key` of a dictionary or feature, in any letter case.
    pub fn get(&self, key: &str) -> Option<&Value> {
        match self {
            Value::Dictionary(items) | Value::Feature { attributes: items, .. } => {
                items.iter().find(|(k, _)| k.eq_ignore_ascii_case(key)).map(|(_, v)| v)
            }
            _ => None,
        }
    }

    /// As a cell of a table holds it: a whole number as an integer; null for what a cell can't
    /// hold (an array, a dictionary, a shape) and for a number that isn't finite.
    pub fn to_cell(&self) -> crate::Value {
        match self {
            Value::Bool(b) => crate::Value::Bool(*b),
            Value::Number(n) if !n.is_finite() => crate::Value::Null,
            Value::Number(n) if n.fract() == 0.0 && n.abs() < 9e15 => crate::Value::Int(*n as i64),
            Value::Number(n) => crate::Value::Float(*n),
            Value::Text(t) => crate::Value::Text(t.clone()),
            Value::Date(d) => crate::Value::DateTime(*d),
            Value::DateOnly(d) => crate::Value::Date(*d),
            Value::Time(_) => crate::Value::Text(self.to_text()),
            _ => crate::Value::Null,
        }
    }

    /// As Arcade's `Text` writes it: nothing for null, a list or dictionary as JSON.
    pub fn to_text(&self) -> String {
        match self {
            Value::Null => String::new(),
            Value::Bool(b) => b.to_string(),
            Value::Number(n) => format::number(*n),
            Value::Text(t) => t.clone(),
            Value::Date(d) => Moment::of(*d).text(),
            Value::DateOnly(d) => d.to_string(),
            Value::Time(t) => time_text(*t),
            Value::Array(items) => format!("[{}]", items.iter().map(Value::to_json_text).collect::<Vec<_>>().join(",")),
            Value::Dictionary(items) => format!("{{{}}}", json_members(items)),
            Value::Geometry(g, crs) => super::shape::json(g, *crs),
            Value::Feature { attributes, geometry } => {
                let shape = geometry.as_ref().map_or("null".to_string(), |(g, crs)| super::shape::json(g, *crs));
                format!("{{\"geometry\":{shape},\"attributes\":{{{}}}}}", json_members(attributes))
            }
            Value::FeatureSet(_) => "object, FeatureSet".into(),
        }
    }

    fn to_json_text(&self) -> String {
        match self {
            Value::Null => "null".into(),
            Value::Number(n) if !n.is_finite() => "null".into(),
            Value::Text(t) => format::json_text(t),
            Value::Date(d) => Moment::of(*d).epoch_ms().to_string(),
            Value::DateOnly(_) | Value::Time(_) | Value::FeatureSet(_) => format::json_text(&self.to_text()),
            _ => self.to_text(),
        }
    }
}

fn json_members(items: &[(String, Value)]) -> String {
    items.iter().map(|(k, v)| format!("{}:{}", format::json_text(k), v.to_json_text())).collect::<Vec<_>>().join(",")
}

pub(super) fn time_text(ms: i64) -> String {
    let whole = format!("{:02}:{:02}:{:02}", ms / 3_600_000, ms / 60_000 % 60, ms / 1000 % 60);
    if ms % 1000 == 0 { whole } else { format!("{whole}.{:03}", ms % 1000) }
}
