//! What the attributes of the Climate and Forecast (CF) conventions and the NetCDF User Guide
//! mean: packed and missing values, which variables are coordinates, map projections and time.
//! Everything here works on an open file's description and on values already read.

use super::{Attribute, File, Type, Values, Variable};

/// How a variable's stored values become the ones they stand for.
#[derive(Debug, Clone, PartialEq)]
pub struct Packing {
    /// `scale_factor`, 1 when there is none.
    pub scale: f64,
    /// `add_offset`, 0 when there is none.
    pub offset: f64,
    /// Stored values that stand for no value: `_FillValue`, or the type's default, and
    /// `missing_value`.
    pub missing: Vec<f64>,
    /// The least and greatest valid value: `valid_range`, `valid_min` and `valid_max`.
    pub valid: (f64, f64),
    /// Whether `valid` is about the values after scaling, not the stored ones.
    pub valid_is_unpacked: bool,
    /// What to add to negative numbers, when the file says its signed integers are unsigned.
    wrap: f64,
    /// The opposite: what to take from numbers of half of this and more.
    unwrap: f64,
}

impl Packing {
    pub fn of(variable: &Variable) -> Self {
        let number = |name: &str| variable.attribute(name).and_then(Values::first_f64);
        let datatype = variable.datatype;
        let width = 2_f64.powi(8 * datatype.size() as i32);
        let unsigned = variable.attribute("_Unsigned").and_then(Values::text).map(|t| t.to_ascii_lowercase());
        let signed = matches!(datatype, Type::Byte | Type::Short | Type::Int | Type::Int64);
        let wrap = if signed && unsigned.as_deref() == Some("true") { width } else { 0.0 };
        let unwrap =
            if datatype.is_number() && !datatype.is_float() && !signed && unsigned.as_deref() == Some("false") { width } else { 0.0 };
        let mut packing = Self {
            scale: number("scale_factor").unwrap_or(1.0),
            offset: number("add_offset").unwrap_or(0.0),
            missing: Vec::new(),
            valid: (f64::NEG_INFINITY, f64::INFINITY),
            valid_is_unpacked: false,
            wrap,
            unwrap,
        };
        // HDF4 writes this along with a scale that it means the other way: scale * (n - offset).
        if variable.attribute("calibrated_nt").is_some() {
            packing.offset *= -packing.scale;
        }
        // An attribute may be of a wider type than the values it is compared with.
        let stored = |n: f64| if datatype == Type::Float { f64::from(n as f32) } else { n };
        let fill = match variable.attribute("_FillValue").and_then(Values::to_f64) {
            Some(fill) => fill,
            // Every value of a byte is one a file may use.
            None if datatype.size() <= 1 => Vec::new(),
            None => datatype.default_fill().and_then(|v| v.to_f64()).unwrap_or_default(),
        };
        let missing = variable.attribute("missing_value").and_then(Values::to_f64).unwrap_or_default();
        for n in fill.into_iter().chain(missing) {
            let n = packing.widen(stored(n));
            if !n.is_nan() && !packing.missing.contains(&n) {
                packing.missing.push(n);
            }
        }
        let attribute = |name: &str| variable.attribute(name).filter(|v| v.to_f64().is_some());
        let range = attribute("valid_range").filter(|v| v.len() == 2);
        let (least, greatest) = match range {
            Some(range) => {
                let ends = range.to_f64().unwrap_or_default();
                (ends.first().copied(), ends.last().copied())
            }
            None => (number("valid_min"), number("valid_max")),
        };
        // A range in the type of the scale, wider than the stored type, is of scaled values.
        let of_type = |v: &Values| matches!(v, Values::Float(_) | Values::Double(_));
        packing.valid_is_unpacked = !datatype.is_float()
            && packing.is_scaled()
            && [range, attribute("valid_min"), attribute("valid_max")].into_iter().flatten().any(of_type);
        let end = |n: Option<f64>, none: f64| match n {
            Some(n) if n.is_nan() => none,
            Some(n) if packing.valid_is_unpacked => n,
            Some(n) => packing.widen(stored(n)),
            None => none,
        };
        packing.valid = (end(least, f64::NEG_INFINITY), end(greatest, f64::INFINITY));
        packing
    }

    /// Whether values are scaled or moved.
    pub fn is_scaled(&self) -> bool {
        self.scale != 1.0 || self.offset != 0.0
    }

    /// Whether every stored value stands for itself.
    pub fn is_plain(&self) -> bool {
        !self.is_scaled()
            && self.missing.is_empty()
            && self.valid == (f64::NEG_INFINITY, f64::INFINITY)
            && self.wrap == 0.0
            && self.unwrap == 0.0
    }

    /// A stored number as the unsigned, or signed, one the file means.
    fn widen(&self, n: f64) -> f64 {
        if n < 0.0 {
            n + self.wrap
        } else if self.unwrap > 0.0 && n >= self.unwrap / 2.0 {
            n - self.unwrap
        } else {
            n
        }
    }

    /// What a stored number stands for; NaN where that is no value.
    #[inline]
    pub fn unpack_number(&self, stored: f64) -> f64 {
        let n = self.widen(stored);
        let value = n * self.scale + self.offset;
        let checked = if self.valid_is_unpacked { value } else { n };
        if self.missing.contains(&n) || checked < self.valid.0 || checked > self.valid.1 { f64::NAN } else { value }
    }

    /// What stored values stand for, with NaN for no value. None for text and the file's own
    /// types.
    pub fn unpack(&self, values: &Values) -> Option<Vec<f64>> {
        let mut numbers = values.to_f64()?;
        if !self.is_plain() {
            numbers.iter_mut().for_each(|n| *n = self.unpack_number(*n));
        }
        Some(numbers)
    }
}

/// One named state of a variable that holds categories or flags.
#[derive(Debug, Clone, PartialEq)]
pub struct Flag {
    pub meaning: String,
    /// The stored value that means it.
    pub value: Option<f64>,
    /// The bits to look at: they equal `value`, or are not all zero when there is none.
    pub mask: Option<f64>,
}

/// The categories in `flag_values`, `flag_masks` and `flag_meanings`.
pub fn flags(variable: &Variable) -> Vec<Flag> {
    let Some(meanings) = variable.attribute("flag_meanings").and_then(Values::text) else { return Vec::new() };
    let packing = Packing::of(variable);
    let numbers = |name: &str| variable.attribute(name).and_then(Values::to_f64).unwrap_or_default();
    let (values, masks) = (numbers("flag_values"), numbers("flag_masks"));
    let widened = |list: &[f64], i: usize| list.get(i).map(|&n| packing.widen(n));
    meanings
        .split_whitespace()
        .enumerate()
        .map(|(i, meaning)| Flag { meaning: meaning.to_owned(), value: widened(&values, i), mask: widened(&masks, i) })
        .filter(|flag| flag.value.is_some() || flag.mask.is_some())
        .collect()
}

/// What a coordinate measures.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Axis {
    Longitude,
    Latitude,
    /// Eastward distance, or angle, on a projected or rotated grid.
    X,
    /// Northward distance, or angle, on a projected or rotated grid.
    Y,
    Vertical,
    Time,
}

/// What a variable measures if it is a coordinate, from its units, `standard_name`, `axis` and,
/// when those say nothing, its name.
pub fn axis(variable: &Variable) -> Option<Axis> {
    let text = |name: &str| variable.attribute(name).and_then(Values::text).map(|t| t.trim().to_owned()).unwrap_or_default();
    let units = text("units");
    match units.as_str() {
        "degrees_north" | "degree_north" | "degree_N" | "degrees_N" | "degreeN" | "degreesN" => return Some(Axis::Latitude),
        "degrees_east" | "degree_east" | "degree_E" | "degrees_E" | "degreeE" | "degreesE" => return Some(Axis::Longitude),
        _ => {}
    }
    match text("standard_name").as_str() {
        "latitude" => return Some(Axis::Latitude),
        "longitude" => return Some(Axis::Longitude),
        "projection_x_coordinate" | "projection_x_angular_coordinate" | "grid_longitude" => return Some(Axis::X),
        "projection_y_coordinate" | "projection_y_angular_coordinate" | "grid_latitude" => return Some(Axis::Y),
        "time" => return Some(Axis::Time),
        name if VERTICAL_NAMES.contains(&name) || name.starts_with("atmosphere_") && name.ends_with("_coordinate") => {
            return Some(Axis::Vertical);
        }
        _ => {}
    }
    match text("axis").to_ascii_uppercase().as_str() {
        "X" => return Some(Axis::X),
        "Y" => return Some(Axis::Y),
        "Z" => return Some(Axis::Vertical),
        "T" => return Some(Axis::Time),
        _ => {}
    }
    match text("_CoordinateAxisType").as_str() {
        "Lat" => return Some(Axis::Latitude),
        "Lon" => return Some(Axis::Longitude),
        "GeoX" => return Some(Axis::X),
        "GeoY" => return Some(Axis::Y),
        "GeoZ" | "Height" | "Pressure" => return Some(Axis::Vertical),
        "Time" => return Some(Axis::Time),
        _ => {}
    }
    if Time::parse(&units, None).is_some() {
        return Some(Axis::Time);
    }
    if matches!(text("positive").to_ascii_lowercase().as_str(), "up" | "down") {
        return Some(Axis::Vertical);
    }
    match variable.name.to_ascii_lowercase().as_str() {
        "lat" | "latitude" | "nav_lat" | "xlat" => Some(Axis::Latitude),
        "lon" | "long" | "longitude" | "nav_lon" | "xlong" => Some(Axis::Longitude),
        "x" | "xc" | "easting" => Some(Axis::X),
        "y" | "yc" | "northing" => Some(Axis::Y),
        "time" => Some(Axis::Time),
        "lev" | "level" | "plev" | "depth" | "height" | "altitude" | "isobaric" => Some(Axis::Vertical),
        _ => None,
    }
}

const VERTICAL_NAMES: &[&str] = &[
    "air_pressure",
    "altitude",
    "depth",
    "height",
    "height_above_geopotential_datum",
    "height_above_mean_sea_level",
    "height_above_reference_ellipsoid",
    "model_level_number",
    "ocean_double_sigma_coordinate",
    "ocean_s_coordinate",
    "ocean_s_coordinate_g1",
    "ocean_s_coordinate_g2",
    "ocean_sigma_coordinate",
    "ocean_sigma_z_coordinate",
];

/// A variable's coordinates.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Coordinates {
    /// For each dimension, the variable that gives its places and what it measures.
    pub dimensions: Vec<(Option<usize>, Option<Axis>)>,
    /// The other variables that locate the values, from the `coordinates` attribute: single
    /// values, labels, and latitudes and longitudes of several dimensions.
    pub others: Vec<(usize, Option<Axis>)>,
    /// Names in `coordinates` the file has no variable for.
    pub unknown: Vec<String>,
}

pub fn coordinates(file: &File, variable: usize) -> Coordinates {
    let Some(v) = file.variables.get(variable) else { return Coordinates::default() };
    let measured = |i: usize| file.variables.get(i).and_then(axis);
    let dimensions = v.dimensions.iter().map(|&d| {
        let own = coordinate_variable(file, d);
        (own, own.and_then(measured))
    });
    let mut found = Coordinates { dimensions: dimensions.collect(), ..Coordinates::default() };
    let names = v.attribute("coordinates").and_then(Values::text).unwrap_or_default();
    for name in names.split_whitespace() {
        match file.resolve(v.group, name) {
            Some(i) if i == variable || found.others.iter().any(|o| o.0 == i) => {}
            Some(i) if found.dimensions.iter().any(|d| d.0 == Some(i)) => {}
            Some(i) => found.others.push((i, measured(i))),
            None => found.unknown.push(name.to_owned()),
        }
    }
    found
}

/// The variable with a dimension's name and only that dimension, which gives its places.
pub fn coordinate_variable(file: &File, dimension: usize) -> Option<usize> {
    let d = file.dimensions.get(dimension)?;
    let group = file.groups.get(d.group)?;
    let is_it = |v: &Variable| v.name == d.name && v.dimensions == [dimension];
    group.variables.iter().copied().find(|&i| file.variables.get(i).is_some_and(is_it))
}

/// The variable with the edges of a coordinate's cells: its `bounds` or `climatology`.
pub fn bounds(file: &File, variable: usize) -> Option<usize> {
    let v = file.variables.get(variable)?;
    let name = v.attribute("bounds").or_else(|| v.attribute("climatology"))?.text()?;
    file.resolve(v.group, name.trim())
}

/// A map projection or datum, as the attributes of a variable of its own.
#[derive(Debug, Clone, PartialEq)]
pub struct GridMapping {
    /// The variable that holds it.
    pub variable: usize,
    /// `grid_mapping_name`, such as `latitude_longitude`; empty when only a WKT is given.
    pub name: String,
    /// `crs_wkt`, or `spatial_ref` as GDAL writes.
    pub wkt: Option<String>,
    /// The projection's parameters and everything else said about it.
    pub attributes: Vec<Attribute>,
    /// The coordinates it is for; empty when it is for all of them.
    pub coordinates: Vec<usize>,
}

/// The projections in a variable's `grid_mapping`: a variable's name, or names each with the
/// coordinates it is for (`crs: x y wgs84: lat lon`).
pub fn grid_mappings(file: &File, variable: usize) -> Vec<GridMapping> {
    let Some(v) = file.variables.get(variable) else { return Vec::new() };
    let Some(names) = v.attribute("grid_mapping").and_then(Values::text) else { return Vec::new() };
    let mut found: Vec<GridMapping> = Vec::new();
    for word in names.split_whitespace() {
        let name = word.strip_suffix(':');
        if name.is_none()
            && let Some(last) = found.last_mut()
        {
            last.coordinates.extend(file.resolve(v.group, word));
            continue;
        }
        let Some(at) = file.resolve(v.group, name.unwrap_or(word)) else { continue };
        let Some(holder) = file.variables.get(at) else { continue };
        let text = |name: &str| holder.attribute(name).and_then(Values::text).map(std::borrow::Cow::into_owned);
        found.push(GridMapping {
            variable: at,
            name: text("grid_mapping_name").unwrap_or_default(),
            wkt: text("crs_wkt").or_else(|| text("spatial_ref")).filter(|t| !t.trim().is_empty()),
            attributes: holder.attributes.clone(),
            coordinates: Vec::new(),
        });
    }
    found
}

/// The first value and the step of evenly spaced coordinates, none when they aren't even. A
/// place may be off by a thousandth of a step, or by what 32-bit numbers round.
pub fn even_spacing(places: &[f64]) -> Option<(f64, f64)> {
    let (&first, &last) = (places.first()?, places.last()?);
    let gaps = places.len().checked_sub(1).filter(|&n| n > 0)?;
    let step = (last - first) / gaps as f64;
    let largest = first.abs().max(last.abs());
    let off = (step.abs() * 1e-3).max(largest * f64::from(f32::EPSILON) * 2.0);
    let even = |(i, &place): (usize, &f64)| (place - (first + step * i as f64)).abs() <= off;
    // The rounding must not be as large as the step itself.
    (step.is_finite() && step != 0.0 && off < step.abs() / 2.0 && places.iter().enumerate().all(even)).then_some((first, step))
}

/// How days are counted into months and years.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Calendar {
    /// Julian up to 4 October 1582, Gregorian from the next day, 15 October.
    #[default]
    Standard,
    /// Gregorian throughout.
    ProlepticGregorian,
    Julian,
    /// 365 days every year.
    NoLeap,
    /// 366 days every year.
    AllLeap,
    /// 12 months of 30 days.
    Days360,
}

/// Days before each month of a year without a leap day.
const BEFORE_MONTH: [i64; 12] = [0, 31, 59, 90, 120, 151, 181, 212, 243, 273, 304, 334];
/// The Julian day number of 15 October 1582, the first day of the Gregorian calendar.
const GREGORIAN_START: i64 = 2_299_161;
/// Past this many days nothing real is dated, and sums stay far from overflowing.
const MAX_DAYS: i64 = 1 << 40;

impl Calendar {
    /// The calendar a `calendar` attribute names, in any case. None for one CF doesn't define.
    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name.trim().to_ascii_lowercase().as_str() {
            "" | "standard" | "gregorian" | "utc" | "tai" => Self::Standard,
            "proleptic_gregorian" => Self::ProlepticGregorian,
            "julian" => Self::Julian,
            "noleap" | "no_leap" | "365_day" => Self::NoLeap,
            "all_leap" | "366_day" => Self::AllLeap,
            "360_day" | "360" => Self::Days360,
            _ => return None,
        })
    }

    /// Whether a year has a leap day. The year before 1 is 0.
    fn is_leap(self, year: i64) -> bool {
        let gregorian = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
        match self {
            Self::Standard if year > 1582 => gregorian,
            Self::Standard | Self::Julian => year % 4 == 0,
            Self::ProlepticGregorian => gregorian,
            Self::NoLeap | Self::Days360 => false,
            Self::AllLeap => true,
        }
    }

    pub fn days_in_month(self, year: i64, month: u8) -> u8 {
        match (self, month) {
            (Self::Days360, _) => 30,
            (_, 2) => 28 + u8::from(self.is_leap(year)),
            (_, 4 | 6 | 9 | 11) => 30,
            _ => 31,
        }
    }

    /// The number of a day, counted from a day of the calendar's own. For the calendars people
    /// use it is the Julian day number.
    fn day_number(self, year: i64, month: u8, day: u8) -> i64 {
        let day = i64::from(day) - 1;
        let month = i64::from(month.clamp(1, 12)) - 1;
        let before = BEFORE_MONTH.get(month as usize).copied().unwrap_or(0);
        let leap_day = i64::from(month >= 2 && self.is_leap(year));
        // Leap days in the years before this one.
        let last = year - 1;
        let julian = || 365 * year + last.div_euclid(4) + before + leap_day + day + 1_721_059;
        let gregorian = || {
            let leap_days = last.div_euclid(4) - last.div_euclid(100) + last.div_euclid(400);
            365 * year + leap_days + before + leap_day + day + 1_721_061
        };
        match self {
            Self::Standard if (year, month, day) >= (1582, 9, 14) => gregorian(),
            Self::Standard | Self::Julian => julian(),
            Self::ProlepticGregorian => gregorian(),
            Self::NoLeap => 365 * year + before + day,
            Self::AllLeap => 366 * year + before + leap_day + day,
            Self::Days360 => 360 * year + 30 * month + day,
        }
    }

    /// The year, month and day of a day's number.
    fn date(self, number: i64) -> (i64, u8, u8) {
        // A year that is right or one too early or late, then the month from its first day.
        let mut year = match self {
            Self::Standard | Self::Julian | Self::ProlepticGregorian => ((number - 1_721_061) as f64 / 365.2425).floor() as i64,
            Self::NoLeap => number.div_euclid(365),
            Self::AllLeap => number.div_euclid(366),
            Self::Days360 => number.div_euclid(360),
        };
        while self.day_number(year, 1, 1) > number {
            year -= 1;
        }
        while self.day_number(year + 1, 1, 1) <= number {
            year += 1;
        }
        let month = (2..=12).rev().find(|&m| self.day_number(year, m, 1) <= number).unwrap_or(1);
        // Ten days are left out of October 1582.
        let mut day = number - self.day_number(year, month, 1);
        if self == Self::Standard && (year, month) == (1582, 10) && number >= GREGORIAN_START {
            day += 10;
        }
        (year, month, (day + 1).clamp(1, 31) as u8)
    }
}

/// A date and time in some calendar, which may not exist in the one people use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Date {
    /// 0 is the year before 1.
    pub year: i64,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
    pub nanosecond: u32,
}

impl std::fmt::Display for Date {
    /// As ISO 8601 writes it: `2024-07-12T06:00:00`, with a fraction only when there is one.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let sign = if self.year < 0 { "-" } else { "" };
        write!(f, "{sign}{:04}-{:02}-{:02}", self.year.unsigned_abs(), self.month, self.day)?;
        write!(f, "T{:02}:{:02}:{:02}", self.hour, self.minute, self.second)?;
        if self.nanosecond > 0 {
            write!(f, ".{}", format!("{:09}", self.nanosecond).trim_end_matches('0'))?;
        }
        Ok(())
    }
}

const SECOND: i64 = 1_000_000_000;
const DAY: i64 = 86_400 * SECOND;

/// A unit of time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Unit {
    /// So many nanoseconds.
    Fixed(i64),
    /// So many months of the calendar, a fraction being that part of the month it falls in.
    Months(i64),
}

/// Times counted from a date, as `units` such as `days since 1850-01-01` and `calendar` say.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Time {
    pub calendar: Calendar,
    unit: Unit,
    /// The day counted from, by its number in the calendar, and nanoseconds into it.
    start_day: i64,
    start_time: i64,
}

impl Time {
    /// None when `units` aren't of time since a date, or the calendar isn't one CF defines.
    pub fn parse(units: &str, calendar: Option<&str>) -> Option<Self> {
        let calendar = Calendar::from_name(calendar.unwrap_or_default())?;
        let mut words = units.split_whitespace();
        let unit = words.next()?;
        let since = words.next()?.to_ascii_lowercase();
        if !matches!(since.as_str(), "since" | "after" | "from" | "ref" | "@") {
            return None;
        }
        let unit = match unit.to_ascii_lowercase().as_str() {
            "ns" | "nanosecond" | "nanoseconds" | "nanosec" | "nanosecs" => Unit::Fixed(1),
            "us" | "microsecond" | "microseconds" | "microsec" | "microsecs" => Unit::Fixed(1_000),
            "ms" | "msec" | "msecs" | "millisecond" | "milliseconds" | "millisec" | "millisecs" => Unit::Fixed(1_000_000),
            "s" | "sec" | "secs" | "second" | "seconds" => Unit::Fixed(SECOND),
            "min" | "mins" | "minute" | "minutes" => Unit::Fixed(60 * SECOND),
            "h" | "hr" | "hrs" | "hour" | "hours" => Unit::Fixed(3600 * SECOND),
            "d" | "day" | "days" => Unit::Fixed(DAY),
            "week" | "weeks" => Unit::Fixed(7 * DAY),
            "month" | "months" | "mon" | "mons" => Unit::Months(1),
            "year" | "years" | "yr" | "yrs" => Unit::Months(12),
            "common_year" | "common_years" => Unit::Fixed(365 * DAY),
            _ => return None,
        };
        let rest = words.collect::<Vec<_>>().join(" ");
        let (day, time) = parse_date(&rest, calendar)?;
        Some(Self { calendar, unit, start_day: day, start_time: time })
    }

    /// The units and calendar of a variable's attributes.
    pub fn of(variable: &Variable) -> Option<Self> {
        let calendar = variable.attribute("calendar").and_then(Values::text);
        Self::parse(&variable.attribute("units")?.text()?, calendar.as_deref())
    }

    /// Whether times are counted in months or years, which conventions advise against since they
    /// aren't all as long. They are taken as those of the calendar.
    pub fn counts_months(&self) -> bool {
        matches!(self.unit, Unit::Months(_))
    }

    /// The date a number stands for. None for no number, or one past any real date.
    pub fn date(&self, value: f64) -> Option<Date> {
        if !value.is_finite() {
            return None;
        }
        let (whole, part) = (value.floor(), value - value.floor());
        let (day, time) = match self.unit {
            Unit::Fixed(unit) => {
                if whole.abs() * (unit as f64) > MAX_DAYS as f64 * DAY as f64 {
                    return None;
                }
                let total = whole as i128 * i128::from(unit) + i128::from(self.start_time) + (part * unit as f64).round() as i128;
                let total = snap(total, value, unit);
                let day = i64::try_from(total.div_euclid(DAY.into())).ok()?;
                (self.start_day + day, total.rem_euclid(DAY.into()) as i64)
            }
            Unit::Months(count) => {
                let months = value * count as f64;
                if months.abs() > MAX_DAYS as f64 / 31.0 {
                    return None;
                }
                let (year, month, day) = self.calendar.date(self.start_day);
                let month_at = |n: i64| {
                    let n = year * 12 + i64::from(month) - 1 + n;
                    let (year, month) = (n.div_euclid(12), (n.rem_euclid(12) + 1) as u8);
                    self.calendar.day_number(year, month, day.min(self.calendar.days_in_month(year, month)))
                };
                let n = months.floor() as i64;
                let (from, to) = (month_at(n), month_at(n + 1));
                let into = ((months - months.floor()) * (to - from) as f64 * DAY as f64).round() as i128;
                let total = snap(into + i128::from(self.start_time), 1.0, DAY);
                (from + i64::try_from(total.div_euclid(DAY.into())).ok()?, total.rem_euclid(DAY.into()) as i64)
            }
        };
        let (year, month, day) = self.calendar.date(day);
        let seconds = time / SECOND;
        Some(Date {
            year,
            month,
            day,
            hour: (seconds / 3600) as u8,
            minute: (seconds / 60 % 60) as u8,
            second: (seconds % 60) as u8,
            nanosecond: (time % SECOND) as u32,
        })
    }

    /// The number that stands for a date of this calendar, to find a time in a file. None when
    /// times are counted in months.
    pub fn value(&self, date: &Date) -> Option<f64> {
        let Unit::Fixed(unit) = self.unit else { return None };
        if date.year.abs() > MAX_DAYS / 366 {
            return None;
        }
        let day = self.calendar.day_number(date.year, date.month, date.day) - self.start_day;
        let seconds = i64::from(date.hour) * 3600 + i64::from(date.minute) * 60 + i64::from(date.second);
        let time = seconds * SECOND + i64::from(date.nanosecond) - self.start_time;
        let total = i128::from(day) * i128::from(DAY) + i128::from(time);
        let unit = i128::from(unit);
        Some(total.div_euclid(unit) as f64 + total.rem_euclid(unit) as f64 / unit as f64)
    }
}

/// Moves a time to the whole second, or millisecond, that the digits of its number can't tell it
/// from: a third of a day should be 08:00:00, not 07:59:59.999999.
fn snap(total: i128, value: f64, unit: i64) -> i128 {
    let digit = (value.abs().max(1.0) * f64::EPSILON * unit as f64).ceil() as i128 + 1;
    for step in [i128::from(SECOND), 1_000_000] {
        let nearest = (total + step / 2).div_euclid(step) * step;
        if (nearest - total).abs() <= digit && digit < step / 2 {
            return nearest;
        }
    }
    total
}

/// The day number and nanoseconds into the day, in UTC, of a date such as `1900-1-1 00:00:0.0`,
/// `2000-01-01T12:00:00Z` or `1992-10-8 15:15:42.5 -6:00`.
fn parse_date(text: &str, calendar: Calendar) -> Option<(i64, i64)> {
    let text = text.trim();
    let (sign, digits) = match text.strip_prefix('-') {
        Some(rest) => (-1, rest),
        None => (1, text.strip_prefix('+').unwrap_or(text)),
    };
    let end = digits.find([' ', 'T', 't']).unwrap_or(digits.len());
    let (date, time) = digits.split_at_checked(end)?;
    let mut parts = date.split('-');
    let mut next = |default: Option<i64>| match parts.next() {
        Some(part) if !part.is_empty() && part.len() <= 9 => part.parse::<i64>().ok(),
        Some(_) => None,
        None => default,
    };
    let (year, month, day) = (next(None)? * sign, next(Some(1))?, next(Some(1))?);
    if parts.next().is_some() {
        return None;
    }
    let (month, day) = (u8::try_from(month).ok()?, u8::try_from(day).ok()?);
    let last = calendar.days_in_month(year, month);
    if !(1..=12).contains(&month) || day == 0 || day > last {
        return None;
    }
    let time = time.trim_start_matches(['T', 't', ' ']).trim();
    let time = time.strip_suffix("UTC").or_else(|| time.strip_suffix("GMT")).or_else(|| time.strip_suffix(['Z', 'z'])).unwrap_or(time);
    // A zone is after a sign or a space: "12:00-06:00", "12:00 -6", "12:00 6:00".
    let zone = time.find(['+', '-', ' ']).unwrap_or(time.len());
    let (clock, zone) = time.split_at_checked(zone)?;
    let into = if clock.is_empty() { 0 } else { parse_clock(clock)? };
    let zone = zone.trim();
    let offset = match zone.strip_prefix('-') {
        _ if zone.is_empty() => 0,
        Some(zone) => -parse_zone(zone.trim())?,
        None => parse_zone(zone.strip_prefix('+').unwrap_or(zone).trim())?,
    };
    let into = into - offset;
    Some((calendar.day_number(year, month, day) + into.div_euclid(DAY), into.rem_euclid(DAY)))
}

/// `hh[:mm[:ss[.fraction]]]` in nanoseconds.
fn parse_clock(text: &str) -> Option<i64> {
    let mut parts = text.split(':');
    let hour: u32 = parts.next()?.parse().ok()?;
    let minute: u32 = parts.next().map_or(Some(0), |p| p.parse().ok())?;
    let second: f64 = parts.next().map_or(Some(0.0), |p| p.parse().ok())?;
    if hour > 24 || minute > 59 || !(0.0..=61.0).contains(&second) || parts.next().is_some() {
        return None;
    }
    Some((i64::from(hour) * 3600 + i64::from(minute) * 60) * SECOND + (second * SECOND as f64).round() as i64)
}

/// `h`, `hh:mm` or `hhmm` in nanoseconds.
fn parse_zone(text: &str) -> Option<i64> {
    let (hours, minutes) = match text.split_once(':') {
        Some(parts) => parts,
        None if text.len() > 2 => text.split_at_checked(text.len() - 2)?,
        None => (text, "0"),
    };
    let (hours, minutes): (i64, i64) = (hours.parse().ok()?, minutes.parse().ok()?);
    ((0..=18).contains(&hours) && (0..60).contains(&minutes)).then_some((hours * 60 + minutes) * 60 * SECOND)
}
