//! The date functions.

use super::catalog::F;
use super::eval::{Interp, Res, stop, wrong};
use super::value::{Moment, Place, Val};
use super::zones::Zone;
use super::{ErrorKind, format};
use crate::date::{Date, DateTime, days_from_civil, days_in_month};

const MS: i64 = 1000;
const DAY_MS: i64 = 86_400_000;

#[derive(Clone, Copy, PartialEq)]
enum Unit {
    /// Of so many milliseconds.
    Fixed(i64),
    Months(i64),
}

/// A unit of time as `DateAdd` and `DateDiff` name it. `M` is a month and `m` a minute.
fn unit(name: &str) -> Option<Unit> {
    let t = name.trim();
    Some(match (t, t.to_ascii_lowercase().as_str()) {
        ("M", _) | (_, "month" | "months") => Unit::Months(1),
        ("m", _) | (_, "minute" | "minutes") => Unit::Fixed(60_000),
        (_, "year" | "years" | "y") => Unit::Months(12),
        (_, "quarter" | "quarters" | "q") => Unit::Months(3),
        (_, "week" | "weeks" | "w") => Unit::Fixed(7 * DAY_MS),
        (_, "day" | "days" | "d") => Unit::Fixed(DAY_MS),
        (_, "hour" | "hours" | "h") => Unit::Fixed(3_600_000),
        (_, "second" | "seconds" | "s") => Unit::Fixed(1000),
        (_, "millisecond" | "milliseconds" | "ms") => Unit::Fixed(1),
        _ => return None,
    })
}

/// `months` later on the calendar, the day kept within its month.
fn add_months(d: Moment, months: i64) -> Option<Moment> {
    let (y, m, day) = d.ymd();
    let n = y.checked_mul(12)?.checked_add(m - 1)?.checked_add(months)?;
    let (y, m) = (n.div_euclid(12), n.rem_euclid(12) + 1);
    if !(1..=9999).contains(&y) {
        return None;
    }
    let days = days_from_civil(y, m, day.min(days_in_month(y, m)));
    Moment::at_clock(days.checked_mul(DAY_MS * MS)?.checked_add(d.time())?, d.place())
}

/// A zone by name: one of the IANA database, an offset (`+02:00`), `UTC`, `default` (the zone
/// scripts run in here, UTC) or `unknown`. The machine's own (`system`) isn't known.
fn zone(name: &str) -> Option<Place> {
    let t = name.trim();
    let is = |names: &[&str]| names.iter().any(|z| t.eq_ignore_ascii_case(z));
    if is(&["unknown"]) {
        return Some(Place::Unknown);
    }
    if is(&["utc", "z", "etc/utc", "gmt", "default"]) {
        return Some(Place::Ahead(0));
    }
    let ahead = t.strip_prefix("UTC").unwrap_or(t);
    let Some((h, m)) = ahead.strip_prefix(['+', '-']).and_then(|t| t.split_once(':')) else {
        return Zone::named(t).map(Place::In);
    };
    let (h, m) = (h.parse::<i16>().ok()?, m.parse::<i16>().ok()?);
    let sign = if ahead.starts_with('-') { -1 } else { 1 };
    ((0..=18).contains(&h) && (0..60).contains(&m)).then_some(Place::Ahead(sign * (h * 60 + m)))
}

/// A time of day in milliseconds; none when a part is out of its range.
fn clock(h: i64, m: i64, s: i64, ms: i64) -> Option<i64> {
    let within = (0..24).contains(&h) && (0..60).contains(&m) && (0..60).contains(&s) && (0..1000).contains(&ms);
    within.then(|| ((h * 60 + m) * 60 + s) * 1000 + ms)
}

/// A time of day by a pattern.
fn time_by(text: &str, pattern: &str) -> Option<i64> {
    format::parts_by(text, pattern, true).and_then(|p| clock(p.hour, p.minute, p.second, 0))
}

/// A time of day written `14:30[:15[.5]]` or `2:30[:15] PM`, in milliseconds.
fn time_of(text: &str) -> Option<i64> {
    if text.trim_end().ends_with(['M', 'm']) {
        return ["h:m A", "h:m:s A", "h:mA", "h:m:sA"].iter().find_map(|p| time_by(text, p));
    }
    DateTime::parse(&format!("2000-01-01T{}", text.trim())).filter(|d| d.offset().is_none()).map(|d| Moment::of(d).time() / MS)
}

impl Interp<'_> {
    fn zoned(&self, name: &str) -> Res<Place> {
        zone(name).map_or_else(|| stop(ErrorKind::Unsupported, format!("RustGIS doesn't have the time zone '{name}'")), Ok)
    }

    fn now(&self) -> Res<Moment> {
        let clock = || DateTime::with_offset(i64::try_from(crate::diagnostics::now_ms()).ok()?.checked_mul(MS)?, 0);
        self.ctx.now.or_else(clock).map_or_else(|| wrong("the clock gives no time"), |d| Ok(Moment::of(d)))
    }

    /// A value as a date and time, none for a null or a text that isn't one.
    pub fn moment(&self, v: &Val) -> Option<Moment> {
        match v {
            Val::Date(d) => Some(*d),
            Val::DateOnly(d) => Some(Moment::of(DateTime::from_date(*d))),
            Val::Num(n) => Moment::from_epoch_ms(*n),
            Val::Text(t) => DateTime::parse_rounding(t).map(|d| Moment::of(d.0)),
            _ => None,
        }
    }

    /// The whole numbers of a list of date parts.
    fn whole(&self, args: &[Val]) -> Option<Vec<i64>> {
        args.iter().map(|a| Some(self.number(a)).filter(|n| n.is_finite() && n.abs() < 1e12).map(|n| n.trunc() as i64)).collect()
    }

    pub fn date_function(&mut self, f: F, args: &[Val]) -> Res<Val> {
        let first = args.first().unwrap_or(&Val::Null);
        let out = |d: Option<Moment>| d.map_or(Val::Null, Val::Date);
        match f {
            F::Now | F::Timestamp => return Ok(Val::Date(self.now()?)),
            F::Today => {
                let now = self.now()?;
                return Ok(out(now.plus(-now.time())));
            }
            F::Date => return self.date(args),
            F::DateOnly => {
                return Ok(match args {
                    [] => Date::from_days(self.now()?.days()),
                    [Val::DateOnly(d)] => Some(*d),
                    [Val::Text(t), form] => {
                        let form = self.text(form)?;
                        format::parts_by(t, &form, false).and_then(|p| match (p.year?, p.day_of_year) {
                            (y, Some(n)) => Date::from_days(days_from_civil(y, 1, 1) + n - 1).filter(|_| (1..=366).contains(&n)),
                            (y, None) => Date::from_ymd(y, p.month.unwrap_or(1), p.day.unwrap_or(1)),
                        })
                    }
                    [v] => self.moment(v).and_then(|m| Date::from_days(m.days())),
                    args => match self.whole(args).as_deref() {
                        Some([y, m, d]) => Date::from_ymd(*y, m + 1, *d),
                        _ => return wrong("DateOnly needs a year, a month and a day"),
                    },
                }
                .map_or(Val::Null, Val::DateOnly));
            }
            F::Time => return self.time(args),
            F::DateAdd => return self.date_add(args),
            F::DateDiff => return self.date_diff(args),
            _ => {}
        }
        if let Val::Time(t) = first {
            return Ok(Val::Num(match f {
                F::Hour => t / 3_600_000,
                F::Minute => t / 60_000 % 60,
                F::Second => t / 1000 % 60,
                F::Millisecond => t % 1000,
                _ => return wrong(format!("a time of day has no {}", f.name())),
            } as f64));
        }
        // A missing date has no parts.
        if matches!(first, Val::Null) {
            return Ok(Val::Null);
        }
        let Some(d) = self.moment(first) else { return wrong(format!("{} needs a date, not a {}", f.name(), first.type_name())) };
        let (h, mi, s, ms) = d.hms();
        let n = match f {
            F::Year => d.ymd().0,
            F::Month => d.ymd().1 - 1,
            F::Day => d.ymd().2,
            F::Hour => h,
            F::Minute => mi,
            F::Second => s,
            F::Millisecond => ms,
            F::Weekday => d.weekday(),
            F::IsoWeekday => d.iso_weekday(),
            F::IsoMonth => d.ymd().1,
            F::IsoWeek => d.iso_week().1,
            F::IsoYear => d.iso_week().0,
            F::Week => {
                let start = args.get(1).map_or(0.0, |v| self.number(v));
                if !(0.0..=6.0).contains(&start) {
                    return wrong("the first day of a week is 0 (Sunday) to 6");
                }
                let first = (days_from_civil(d.ymd().0, 1, 1) + 4).rem_euclid(7);
                (d.day_of_year() - 1 + (first - start as i64).rem_euclid(7)) / 7
            }
            F::TimeZoneOffset => d.offset() * 60_000,
            F::TimeZone => {
                return Ok(Val::text(match d.place() {
                    Place::Unknown => "Unknown".into(),
                    Place::Ahead(0) => "UTC".to_string(),
                    Place::Ahead(_) => format::date_by(&d, "ZZ"),
                    Place::In(z) => z.name().to_string(),
                }));
            }
            F::ToUtc => return Ok(out(Moment::at(d.0.micros(), Place::Ahead(0)))),
            F::ChangeTimeZone => {
                let name = self.text(args.get(1).unwrap_or(&Val::Null))?;
                // One of an unknown zone, or made so, keeps its clock's time.
                let z = self.zoned(&name)?;
                let keeps = z == Place::Unknown || d.place() == Place::Unknown;
                return Ok(out(if keeps { Moment::at_clock(d.clock(), z) } else { Moment::at(d.0.micros(), z) }));
            }
            f => return wrong(format!("{} isn't a function of dates", f.name())),
        };
        Ok(Val::Num(n as f64))
    }

    /// `Date()`, of a number or text, or of its parts with January as month 0.
    fn date(&mut self, args: &[Val]) -> Res<Val> {
        match args {
            [] => return Ok(Val::Date(self.now()?)),
            // A null is read as 0.
            [Val::Null] => return Ok(Moment::from_epoch_ms(0.0).map_or(Val::Null, Val::Date)),
            // A text's own offset says when it is; it is shown in the scripts' zone all the same.
            [v @ Val::Text(_)] => {
                return Ok(self.moment(v).and_then(|d| Moment::at(d.0.micros(), Place::Ahead(0))).map_or(Val::Null, Val::Date));
            }
            [v @ (Val::Num(_) | Val::Date(_) | Val::DateOnly(_))] => {
                return Ok(self.moment(v).map_or(Val::Null, Val::Date));
            }
            [Val::DateOnly(d), rest @ ..] if rest.len() <= 2 => {
                let time = match rest.first() {
                    Some(Val::Time(t)) => *t,
                    None | Some(Val::Null) => 0,
                    Some(v) => return wrong(format!("Date needs a time of day, not a {}", v.type_name())),
                };
                // Of no known zone unless one is named.
                let z = match rest.get(1) {
                    None | Some(Val::Null) => Place::Unknown,
                    Some(v) => {
                        let name = self.text(v)?;
                        self.zoned(&name)?
                    }
                };
                let at = Moment::of(DateTime::from_date(*d)).clock() + time * MS;
                return Ok(Moment::at_clock(at, z).map_or(Val::Null, Val::Date));
            }
            _ => {}
        }
        // The zone can come last, as text.
        let (parts, zoned) = match args.split_last() {
            Some((Val::Text(z), parts)) if args.len() == 8 || zone(z).is_some() => (parts, self.zoned(z)?),
            // The scripts' own zone, UTC.
            _ => (args, Place::Ahead(0)),
        };
        let Some(n) = self.whole(parts).filter(|_| parts.len() >= 3) else {
            return wrong("Date needs a year, a month and a day as numbers");
        };
        let at = |i: usize| n.get(i).copied().unwrap_or(0);
        let day = Date::from_ymd(at(0), at(1) + 1, at(2));
        let within = (0..24).contains(&at(3)) && (0..60).contains(&at(4)) && (0..60).contains(&at(5)) && (0..1000).contains(&at(6));
        let (Some(day), true) = (day, within) else { return wrong("there is no such date") };
        let time = ((at(3) * 60 + at(4)) * 60 + at(5)) * 1000 + at(6);
        Ok(Moment::at_clock(day.sort_key() + time * MS, zoned).map_or(Val::Null, Val::Date))
    }

    fn time(&mut self, args: &[Val]) -> Res<Val> {
        Ok(match args {
            [] => Val::Time(self.now()?.time() / MS),
            [Val::Null] => Val::Null,
            [Val::Time(t)] => Val::Time(*t),
            [Val::Date(d)] => Val::Time(d.time() / MS),
            [Val::Text(t)] => time_of(t).map_or(Val::Null, Val::Time),
            [Val::Text(t), form] => {
                let form = self.text(form)?;
                time_by(t, &form).map_or(Val::Null, Val::Time)
            }
            // Milliseconds since midnight.
            [v] => {
                let n = self.number(v);
                if (0.0..=DAY_MS as f64).contains(&n) { Val::Time(n as i64 % DAY_MS) } else { Val::Null }
            }
            args => {
                let n = self.whole(args).unwrap_or_default();
                let at = |i: usize| n.get(i).copied().unwrap_or(0);
                clock(at(0), at(1), at(2), at(3)).filter(|_| !n.is_empty()).map_or(Val::Null, Val::Time)
            }
        })
    }

    fn time_unit(&mut self, v: Option<&Val>) -> Res<Unit> {
        let Some(v) = v else { return Ok(Unit::Fixed(1)) };
        let name = self.text(v)?;
        unit(&name).map_or_else(|| wrong(format!("'{name}' is not a unit of time")), Ok)
    }

    fn date_add(&mut self, args: &[Val]) -> Res<Val> {
        let [on, by, ..] = args else { return Ok(Val::Null) };
        let u = self.time_unit(args.get(2))?;
        let by = self.number(by);
        if matches!(on, Val::Null) {
            return Ok(Val::Null);
        }
        if !by.is_finite() || by.abs() > 1e15 {
            return wrong("DateAdd needs a number to add");
        }
        if let (Val::Time(t), Unit::Fixed(ms)) = (on, u) {
            let ms = (by * ms as f64).rem_euclid(DAY_MS as f64) as i64;
            return Ok(Val::Time((t + ms).rem_euclid(DAY_MS)));
        }
        let Some(d) = self.moment(on) else { return wrong(format!("DateAdd needs a date, not a {}", on.type_name())) };
        let sum = match u {
            // Days are the calendar's: the clock shows the same time though it went forward between.
            Unit::Fixed(ms) if ms % DAY_MS == 0 && by.fract() == 0.0 => d.plus((by * ms as f64 * 1000.0) as i64),
            Unit::Fixed(ms) => d.0.micros().checked_add((by * ms as f64 * 1000.0) as i64).and_then(|at| Moment::at(at, d.place())),
            Unit::Months(n) => (by.trunc() as i64).checked_mul(n).and_then(|n| add_months(d, n)),
        };
        Ok(match (sum, on) {
            (None, _) => return wrong("the date is past the year 9999"),
            (Some(d), Val::DateOnly(_)) => Date::from_days(d.days()).map_or(Val::Null, Val::DateOnly),
            (Some(d), _) => Val::Date(d),
        })
    }

    /// The time from the second date to the first.
    fn date_diff(&mut self, args: &[Val]) -> Res<Val> {
        let [a, b, ..] = args else { return Ok(Val::Null) };
        let u = self.time_unit(args.get(2))?;
        if let (Val::Time(a), Val::Time(b), Unit::Fixed(ms)) = (a, b, u) {
            return Ok(Val::Num((a - b) as f64 / ms as f64));
        }
        if matches!(a, Val::Null) || matches!(b, Val::Null) {
            return Ok(Val::Null);
        }
        let (Some(a), Some(b)) = (self.moment(a), self.moment(b)) else { return wrong("DateDiff needs two dates") };
        // One of an unknown zone is in the one named, else in the other's.
        let given = match args.get(3) {
            None | Some(Val::Null) => Place::Unknown,
            Some(v) => {
                let name = self.text(v)?;
                self.zoned(&name)?
            }
        };
        let z = [given, a.place(), b.place()].into_iter().find(|p| *p != Place::Unknown).unwrap_or(Place::Unknown);
        let placed = |d: Moment| if d.place() == Place::Unknown { Moment::at_clock(d.clock(), z).unwrap_or(d) } else { d };
        let (a, b) = (placed(a), placed(b));
        let ms = |a: Moment, b: Moment| (a.0.micros() - b.0.micros()) as f64 / 1000.0;
        Ok(Val::Num(match u {
            Unit::Fixed(n) => ms(a, b) / n as f64,
            // Whole months from the earlier date, and the part of the next one gone by.
            Unit::Months(n) => {
                let (from, to, sign) = if a.0.micros() < b.0.micros() { (a, b, -1.0) } else { (b, a, 1.0) };
                let (y0, m0, _) = from.ymd();
                let (y1, m1, _) = to.ymd();
                let mut whole = ((y1 - y0) * 12 + m1 - m0) / n;
                let step = |k: i64| add_months(from, k * n).unwrap_or(to);
                while whole > 0 && step(whole).0.micros() > to.0.micros() {
                    whole -= 1;
                }
                let (lo, hi) = (step(whole), step(whole + 1));
                let part = if ms(hi, lo) > 0.0 { ms(to, lo) / ms(hi, lo) } else { 0.0 };
                sign * (whole as f64 + part)
            }
        }))
    }
}
