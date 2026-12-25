//! Time zones by their name in the IANA database (`America/New_York`), read from its compiled form
//! (TZif, RFC 9636) with the rule for the years after its list (a POSIX `TZ` text).

use crate::date::{civil_from_days, days_from_civil, days_in_month};

const DAY: i64 = 86_400;

/// A zone of the database, by its name there.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Zone(&'static str);

/// What a zone's clocks show at a time.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Shown {
    /// Seconds ahead of UTC.
    pub offset: i64,
    /// `EDT`, or an offset such as `+03` where people use no letters.
    pub letters: String,
    pub summer: bool,
}

impl Zone {
    pub fn named(name: &str) -> Option<Zone> {
        jiff_tzdb::get(name.trim()).map(|(name, _)| Zone(name))
    }

    pub fn name(self) -> &'static str {
        self.0
    }

    /// What its clocks show `at` seconds since 1970.
    pub fn at(self, at: i64) -> Option<Shown> {
        Table::read(jiff_tzdb::get(self.0)?.1)?.at(at)
    }

    /// Minutes ahead of UTC. (Before clocks were set by zones they ran to the second: rounded.)
    pub fn minutes(self, at: i64) -> i16 {
        self.at(at).map_or(0, |s| s.offset.div_euclid(60) as i16)
    }

    /// The minutes ahead of UTC when its clocks show `clock` (seconds, as if UTC). Shown twice, as
    /// summer ends, it is the first; skipped, as summer starts, it is as if the clocks hadn't gone
    /// forward yet.
    pub fn minutes_at_clock(self, clock: i64) -> i16 {
        let before = self.minutes(clock - DAY);
        let after = self.minutes(clock + DAY);
        let shows = |m: i16| self.minutes(clock - i64::from(m) * 60) == m;
        if !shows(before) && shows(after) { after } else { before }
    }
}

/// The 64-bit part of a TZif file.
struct Table<'d> {
    /// When the clocks change, 8 bytes each.
    times: &'d [u8],
    /// Which of the kinds each change is to.
    changes: &'d [u8],
    /// Six bytes each: the offset, whether it is summer time, where its letters are.
    kinds: &'d [u8],
    letters: &'d [u8],
    rule: &'d str,
}

impl<'d> Table<'d> {
    fn read(data: &'d [u8]) -> Option<Table<'d>> {
        // The first part, of 32-bit times, is passed over.
        let (_, rest) = Table::part(data, 4)?;
        let (mut table, rest) = Table::part(rest, 8)?;
        table.rule = std::str::from_utf8(rest).ok()?.trim_matches('\n');
        Some(table)
    }

    /// A header and what it counts, whose times are `wide` bytes, and what follows.
    fn part(data: &'d [u8], wide: usize) -> Option<(Table<'d>, &'d [u8])> {
        let (head, mut rest) = data.split_at_checked(44)?;
        let head = head.strip_prefix(b"TZif")?.get(16..)?;
        let count = |i: usize| Some(u32::from_be_bytes(head.get(i * 4..i * 4 + 4)?.try_into().ok()?) as usize);
        let (utc, standard, leaps, times, kinds, letters) = (count(0)?, count(1)?, count(2)?, count(3)?, count(4)?, count(5)?);
        let mut take = |n: usize| {
            let (a, b) = rest.split_at_checked(n)?;
            rest = b;
            Some(a)
        };
        let table = Table {
            times: take(times.checked_mul(wide)?)?,
            changes: take(times)?,
            kinds: take(kinds.checked_mul(6)?)?,
            letters: take(letters)?,
            rule: "",
        };
        take(leaps.checked_mul(wide + 4)?)?;
        take(standard)?;
        take(utc)?;
        Some((table, rest))
    }

    fn time(&self, i: usize) -> Option<i64> {
        Some(i64::from_be_bytes(self.times.get(i * 8..i * 8 + 8)?.try_into().ok()?))
    }

    fn kind(&self, i: usize) -> Option<Shown> {
        let k = self.kinds.get(i * 6..i * 6 + 6)?;
        let offset = i32::from_be_bytes(k.get(..4)?.try_into().ok()?);
        let letters = self.letters.get(usize::from(*k.get(5)?)..)?.split(|b| *b == 0).next()?;
        Some(Shown { offset: i64::from(offset), letters: String::from_utf8_lossy(letters).into_owned(), summer: *k.get(4)? != 0 })
    }

    fn at(&self, at: i64) -> Option<Shown> {
        // How many changes there have been.
        let (mut low, mut high) = (0, self.changes.len());
        while low < high {
            let mid = low + (high - low) / 2;
            if self.time(mid)? <= at { low = mid + 1 } else { high = mid }
        }
        if low == self.changes.len()
            && let Some(shown) = rule(self.rule, at)
        {
            return Some(shown);
        }
        self.kind(low.checked_sub(1).map_or(Some(0), |i| self.changes.get(i).map(|k| usize::from(*k)))?)
    }
}

/// A time zone's rule (`EST5EDT,M3.2.0,M11.1.0`) at a time.
fn rule(text: &str, at: i64) -> Option<Shown> {
    let mut r = Reader(text);
    let (letters, behind) = (r.letters()?, r.time()?);
    let standard = Shown { offset: -behind, letters, summer: false };
    if r.0.is_empty() {
        return Some(standard);
    }
    let letters = r.letters()?;
    let offset = if r.0.starts_with(',') { standard.offset + 3600 } else { -r.time()? };
    let summer = Shown { offset, letters, summer: true };
    let (start, end) = (r.day()?, r.day()?);
    let year = civil_from_days((at + standard.offset).div_euclid(DAY)).0;
    let (start, end) = (start.in_year(year) - standard.offset, end.in_year(year) - summer.offset);
    // South of the equator it goes on over New Year.
    let on = if start < end { (start..end).contains(&at) } else { !(end..start).contains(&at) };
    Some(if on { summer } else { standard })
}

/// A day of the year the clocks change on, and when in it, in seconds.
#[derive(Clone, Copy)]
enum Day {
    /// The `week`th `weekday` (5 the last) of `month`.
    Week { month: i64, week: i64, weekday: i64, time: i64 },
    /// From 1, 29 February never counted.
    Julian(i64, i64),
    /// From 0.
    Nth(i64, i64),
}

impl Day {
    /// In seconds since 1970, by the clock.
    fn in_year(self, year: i64) -> i64 {
        let (day, time) = match self {
            Day::Week { month, week, weekday, time } => {
                let first = days_from_civil(year, month, 1);
                let to = (weekday - (first + 4)).rem_euclid(7);
                let last = days_in_month(year, month) - 1;
                let mut day = to + (week - 1) * 7;
                while day > last {
                    day -= 7;
                }
                (first + day, time)
            }
            Day::Julian(n, time) => {
                let leap = days_in_month(year, 2) == 29 && n >= 60;
                (days_from_civil(year, 1, 1) + n - 1 + i64::from(leap), time)
            }
            Day::Nth(n, time) => (days_from_civil(year, 1, 1) + n, time),
        };
        day * DAY + time
    }
}

struct Reader<'t>(&'t str);

impl Reader<'_> {
    fn eat(&mut self, c: char) -> Option<()> {
        self.0 = self.0.strip_prefix(c)?;
        Some(())
    }

    fn number(&mut self) -> Option<i64> {
        let end = self.0.find(|c: char| !c.is_ascii_digit()).unwrap_or(self.0.len());
        let (n, rest) = self.0.split_at_checked(end)?;
        self.0 = rest;
        n.parse().ok().filter(|n| *n < 100_000)
    }

    /// A zone's letters, in angle brackets when they are more than letters.
    fn letters(&mut self) -> Option<String> {
        if self.eat('<').is_some() {
            let (name, rest) = self.0.split_once('>')?;
            self.0 = rest;
            return Some(name.to_string());
        }
        let end = self.0.find(|c: char| !c.is_ascii_alphabetic()).unwrap_or(self.0.len());
        let (name, rest) = self.0.split_at_checked(end).filter(|(n, _)| !n.is_empty())?;
        self.0 = rest;
        Some(name.to_string())
    }

    /// `[+-]h[:mm[:ss]]` in seconds.
    fn time(&mut self) -> Option<i64> {
        let sign = if self.eat('-').is_some() { -1 } else { 1 };
        let _ = self.eat('+');
        let mut seconds = self.number()? * 3600;
        for part in [60, 1] {
            if self.eat(':').is_some() {
                seconds += self.number()? * part;
            }
        }
        Some(sign * seconds)
    }

    /// `,M3.2.0[/2]`, `,J60` or `,59`.
    fn day(&mut self) -> Option<Day> {
        self.eat(',')?;
        let mut parts = [0; 3];
        let kind = self.0.chars().next()?;
        if kind == 'M' {
            self.eat('M')?;
            for (i, p) in parts.iter_mut().enumerate() {
                if i > 0 {
                    self.eat('.')?;
                }
                *p = self.number()?;
            }
        } else {
            let _ = self.eat('J');
            if let Some(p) = parts.first_mut() {
                *p = self.number()?;
            }
        }
        let time = if self.eat('/').is_some() { self.time()? } else { 7200 };
        let [a, week, weekday] = parts;
        Some(match kind {
            'M' if (1..=12).contains(&a) && (1..=5).contains(&week) && weekday < 7 => Day::Week { month: a, week, weekday, time },
            'M' => return None,
            'J' => Day::Julian(a, time),
            _ => Day::Nth(a, time),
        })
    }
}

/// The full name of a zone by its letters, where one name goes with them; `name` tells the
/// American `CST` from China's.
pub(super) fn long_name(letters: &str, name: &str) -> Option<&'static str> {
    let america = name.starts_with("America/") || name.starts_with("US/") || name.starts_with("Canada/") || name.starts_with("Pacific/");
    Some(match letters {
        "UTC" => "Coordinated Universal Time",
        "EST" if america => "Eastern Standard Time",
        "EDT" if america => "Eastern Daylight Time",
        "CST" if america => "Central Standard Time",
        "CDT" if america => "Central Daylight Time",
        "MST" if america => "Mountain Standard Time",
        "MDT" if america => "Mountain Daylight Time",
        "PST" if america => "Pacific Standard Time",
        "PDT" if america => "Pacific Daylight Time",
        "AKST" => "Alaska Standard Time",
        "AKDT" => "Alaska Daylight Time",
        "HST" => "Hawaii-Aleutian Standard Time",
        "AST" if america => "Atlantic Standard Time",
        "ADT" if america => "Atlantic Daylight Time",
        "NST" => "Newfoundland Standard Time",
        "NDT" => "Newfoundland Daylight Time",
        "GMT" => "Greenwich Mean Time",
        "BST" if name.starts_with("Europe/") => "British Summer Time",
        "WET" => "Western European Standard Time",
        "WEST" => "Western European Summer Time",
        "CET" => "Central European Standard Time",
        "CEST" => "Central European Summer Time",
        "EET" => "Eastern European Standard Time",
        "EEST" => "Eastern European Summer Time",
        "JST" => "Japan Standard Time",
        "IST" if name == "Asia/Kolkata" || name == "Asia/Calcutta" => "India Standard Time",
        "CST" if name.starts_with("Asia/") => "China Standard Time",
        "AEST" => "Australian Eastern Standard Time",
        "AEDT" => "Australian Eastern Daylight Time",
        "ACST" => "Australian Central Standard Time",
        "ACDT" => "Australian Central Daylight Time",
        "AWST" => "Australian Western Standard Time",
        "NZST" => "New Zealand Standard Time",
        "NZDT" => "New Zealand Daylight Time",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utc(y: i64, m: i64, d: i64, h: i64) -> i64 {
        days_from_civil(y, m, d) * DAY + h * 3600
    }

    #[test]
    fn zones_follow_their_history_and_their_rule() {
        let ny = Zone::named("america/new_york").unwrap();
        assert_eq!(ny.name(), "America/New_York");
        let at = |z: Zone, t| z.at(t).map(|s| (s.offset / 60, s.letters, s.summer)).unwrap();
        assert_eq!(at(ny, utc(2011, 11, 11, 13)), (-300, "EST".into(), false));
        // By the rule: 14 March and 7 November 2060.
        assert_eq!(at(ny, utc(2060, 3, 14, 6)), (-300, "EST".into(), false));
        assert_eq!(at(ny, utc(2060, 3, 14, 7)), (-240, "EDT".into(), true));
        assert_eq!(at(ny, utc(2060, 11, 7, 5)), (-240, "EDT".into(), true));
        assert_eq!(at(ny, utc(2060, 11, 7, 6)), (-300, "EST".into(), false));
        // War time, summer over New Year, and a zone whose letters are digits.
        assert_eq!(at(ny, utc(1943, 1, 1, 0)).0, -240);
        let sydney = Zone::named("Australia/Sydney").unwrap();
        assert_eq!((at(sydney, utc(2050, 1, 1, 0)).0, at(sydney, utc(2050, 7, 1, 0)).0), (660, 600));
        assert_eq!(at(Zone::named("Asia/Kathmandu").unwrap(), utc(2030, 1, 1, 0)), (345, "+0545".into(), false));
        assert_eq!(Zone::named("Nowhere/Here"), None);
    }

    #[test]
    fn a_clocks_time_skipped_or_shown_twice_has_one_place() {
        let la = Zone::named("America/Los_Angeles").unwrap();
        assert_eq!(la.minutes_at_clock(utc(2024, 1, 1, 12)), -480);
        assert_eq!(la.minutes_at_clock(utc(2024, 7, 1, 12)), -420);
        assert_eq!(la.minutes_at_clock(utc(2024, 3, 10, 2)), -480);
        assert_eq!(la.minutes_at_clock(utc(2024, 3, 10, 3)), -420);
        assert_eq!(la.minutes_at_clock(utc(2024, 11, 3, 1)), -420);
        assert_eq!(la.minutes_at_clock(utc(2024, 11, 3, 2)), -480);
    }

    #[test]
    fn every_zone_reads_at_any_time() {
        for name in jiff_tzdb::available() {
            let z = Zone::named(name).unwrap();
            for t in [i64::MIN / 4, utc(1800, 1, 1, 0), 0, utc(2025, 7, 1, 0), utc(9999, 12, 31, 0), i64::MAX / 4] {
                let shown = z.at(t).unwrap();
                assert!(shown.offset.abs() <= 16 * 3600, "{name}");
            }
            let (_, data) = jiff_tzdb::get(name).unwrap();
            for cut in [0, 10, 44, 60, data.len() / 2, data.len() - 1] {
                let _ = Table::read(&data[..cut]).and_then(|t| t.at(utc(2025, 7, 1, 0)));
            }
        }
        for text in ["", "EST", "EST5EDT", "EST5EDT,M3.2.0", "EST5EDT,M13.9.9,M1.1.1", "A5B,J60/1,300", "<+3", "X99999999999"] {
            let _ = rule(text, 0);
        }
    }
}
