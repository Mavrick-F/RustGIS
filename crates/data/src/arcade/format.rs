//! Numbers and dates as Arcade's `Text` writes them, and numbers as `Number` reads them.
//!
//! Number patterns follow the Unicode number format patterns (`#,##0.00`) as Esri documents them for
//! `Text`: digits, a group and a decimal mark, a percent sign, and `positive;negative`. Date
//! patterns take the letters Esri lists (`MMM D, Y`, `h:mm A`), with `[literal]` text.

use super::value::Moment;

/// A number as JavaScript writes it, which is how Arcade joins one to text: the shortest digits
/// that read back as it, with an exponent from 1e21 up and below 1e-6.
pub(super) fn number(n: f64) -> String {
    if n.is_nan() {
        return "NaN".into();
    }
    if n.is_infinite() {
        return if n > 0.0 { "Infinity" } else { "-Infinity" }.into();
    }
    if n == 0.0 {
        return "0".into();
    }
    if n.abs() < 1e21 && n.abs() >= 1e-6 {
        return n.to_string();
    }
    let t = format!("{n:e}");
    match t.split_once('e') {
        Some((m, e)) if !e.starts_with('-') => format!("{m}e+{e}"),
        _ => t,
    }
}

/// `n` (not negative) to `places` decimals, an exact half rounded up.
fn fixed(n: f64, places: usize) -> String {
    let s = format!("{n:.places$}");
    // Rust rounds an exact half to even. It is one only when `n` ends exactly one digit further.
    let more = format!("{n:.0$}", places + 1);
    let bits = n.to_bits();
    let exponent = i64::try_from((bits >> 52) & 0x7ff).unwrap_or(0);
    let mantissa = (bits & ((1 << 52) - 1)) | (1 << 52);
    // Binary digits after the point, as many as the decimal digits that write `n` exactly.
    let fraction = 1075 - exponent - i64::from(mantissa.trailing_zeros());
    let half = more.ends_with('5') && exponent > 0 && fraction <= places as i64 + 1;
    if !half {
        return s;
    }
    // The digits before the 5, one more in the last place.
    let mut digits: Vec<u8> = more.bytes().collect();
    digits.pop();
    if digits.last() == Some(&b'.') {
        digits.pop();
    }
    for d in digits.iter_mut().rev() {
        match *d {
            b'.' => {}
            b'9' => *d = b'0',
            _ => {
                *d += 1;
                return String::from_utf8(digits).unwrap_or(s);
            }
        }
    }
    digits.insert(0, b'1');
    String::from_utf8(digits).unwrap_or(s)
}

/// The digits of a pattern: where they start and end in it.
fn digits_of(pattern: &str) -> Option<(usize, usize)> {
    let mut from = 0;
    loop {
        let start = from + pattern.get(from..)?.find(['#', '0', ','])?;
        let rest = pattern.get(start..)?;
        let whole = rest.find(|c| !matches!(c, '#' | '0' | ',')).unwrap_or(rest.len());
        let kept = rest.get(..whole)?;
        // Commas alone are text, and a comma after the digits isn't one of them.
        if !kept.contains(['#', '0']) {
            from = start + whole;
            continue;
        }
        let trimmed = kept.trim_end_matches(',').len();
        if trimmed < whole {
            return Some((start, start + trimmed));
        }
        let mut end = whole;
        if let Some(fraction) = rest.get(whole..).and_then(|r| r.strip_prefix('.')) {
            let zeros = fraction.find(|c| c != '0').unwrap_or(fraction.len());
            let hashes = fraction.get(zeros..).map_or(0, |r| r.find(|c| c != '#').unwrap_or(r.len()));
            end += 1 + zeros + hashes;
        }
        return Some((start, start + end));
    }
}

/// `n` by a number pattern (`#,###.00`, `$0.0`, `0%`); an error for a pattern with no digits.
pub(super) fn number_by(n: f64, pattern: &str) -> Result<String, String> {
    if !n.is_finite() {
        return Ok(number(n));
    }
    let mut parts = pattern.split(';');
    let positive = parts.next().unwrap_or("");
    let own;
    let pattern = match parts.next() {
        Some(negative) if n < 0.0 && !negative.is_empty() => negative,
        _ if n < 0.0 => {
            own = format!("-{positive}");
            &own
        }
        _ => positive,
    };
    let bad = || format!("'{pattern}' is not a number format");
    let n = if pattern.contains('%') {
        n * 100.0
    } else if pattern.contains('\u{2030}') {
        n * 1000.0
    } else {
        n
    };
    // The digits are the positive pattern's, wherever the negative one puts them.
    let digits = digits_of(positive).and_then(|(a, b)| positive.get(a..b)).ok_or_else(bad)?;
    let (start, end) = digits_of(pattern).ok_or_else(bad)?;
    let shown = by_digits(n.abs(), digits);
    Ok(format!("{}{shown}{}", pattern.get(..start).unwrap_or(""), pattern.get(end..).unwrap_or("")))
}

fn by_digits(n: f64, pattern: &str) -> String {
    let (whole_pattern, fraction_pattern) = pattern.split_once('.').unwrap_or((pattern, ""));
    let places = fraction_pattern.len().min(100);
    let shown = fixed(n, places);
    let (whole, fraction) = shown.split_once('.').unwrap_or((&shown, ""));
    // `#` places show no closing zeros.
    let least = fraction_pattern.rfind('0').map_or(0, |i| i + 1);
    let mut fraction = fraction.to_string();
    while fraction.len() > least && fraction.ends_with('0') {
        fraction.pop();
    }
    let marks = whole_pattern.replace(',', "");
    let mut whole = whole.to_string();
    if let Some(first) = marks.find('0') {
        let least = marks.len() - first;
        if whole.len() < least {
            whole.insert_str(0, &"0".repeat(least - whole.len()));
        }
        // A pattern of zeros alone shows as many digits as it has: `Text(1234, '00')` is 34.
        if !marks.contains('#') {
            whole = whole.get(whole.len() - least..).unwrap_or("").to_string();
        }
    }
    // The last comma gives the size of the first group, the one before it that of the others.
    let mut groups = whole_pattern.split(',').rev();
    let first = groups.next().map_or(0, str::len);
    let grouped = whole_pattern.contains(',') && first > 0;
    let others = if whole_pattern.matches(',').count() > 1 { groups.next().map_or(first, str::len).max(1) } else { first };
    if grouped {
        let mut out: Vec<String> = Vec::new();
        let mut size = first;
        while whole.len() > size {
            out.push(whole.split_off(whole.len() - size));
            size = others;
        }
        out.push(whole);
        out.reverse();
        whole = out.join(",");
    }
    if fraction.is_empty() { whole } else { format!("{whole}.{fraction}") }
}

/// The number `text` holds, written by `pattern`; none when it isn't one so written.
pub(super) fn parse_by(text: &str, pattern: &str) -> Option<f64> {
    let positive = pattern.split(';').next().unwrap_or("");
    let (start, end) = digits_of(positive)?;
    let digits = positive.get(start..end)?;
    let (before, after) = (positive.get(..start)?.trim(), positive.get(end..)?.trim());
    let mut t = text.trim();
    let mut negative = false;
    if let Some(rest) = t.strip_prefix('-') {
        negative = true;
        t = rest.trim_start();
    }
    t = t.strip_prefix(before)?.strip_suffix(after)?.trim();
    if let Some(rest) = t.strip_prefix('-').filter(|_| !negative) {
        negative = true;
        t = rest;
    }
    // As many decimals as the pattern has, and no fewer than its zeros.
    let (most, least) = digits.split_once('.').map_or((0, 0), |(_, d)| (d.len(), d.matches('0').count()));
    let places = t.split_once('.').map_or(0, |(_, d)| d.len());
    if places < least || places > most {
        return None;
    }
    let plain = if digits.contains(',') { t.replace(',', "") } else { t.to_string() };
    if plain.is_empty() || !plain.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
        return None;
    }
    let n: f64 = plain.parse().ok()?;
    let n = if positive.contains('%') {
        n / 100.0
    } else if positive.contains('\u{2030}') {
        n / 1000.0
    } else {
        n
    };
    Some(if negative { -n } else { n })
}

/// `n` rounded by `how` at `places` decimals. The point moves in the shortest digits that write
/// `n`, so 1.005 to two places is 1.01 although it is held as a little less.
pub(super) fn at_places(n: f64, places: f64, how: fn(f64) -> f64) -> f64 {
    if !n.is_finite() || places.is_nan() {
        return if places.is_nan() { f64::NAN } else { n };
    }
    let places = places.trunc().clamp(-400.0, 400.0) as i32;
    if places == 0 {
        return how(n) + 0.0;
    }
    let shift = |n: f64, by: i32| -> f64 {
        let t = format!("{n:e}");
        let Some((m, e)) = t.split_once('e') else { return n };
        let e = e.parse::<i32>().unwrap_or(0).saturating_add(by);
        format!("{m}e{e}").parse().unwrap_or(n)
    };
    let moved = shift(n, places);
    // So large or so small that there is nothing to round.
    if !moved.is_finite() {
        return n;
    }
    shift(how(moved), -places) + 0.0
}

/// Rounded with a half going up: 2.5 is 3 and -2.5 is -2, as JavaScript rounds.
pub(super) fn half_up(n: f64) -> f64 {
    let floor = n.floor();
    if n - floor >= 0.5 { floor + 1.0 } else { floor }
}

const MONTHS: [&str; 12] =
    ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
const DAYS: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];

/// The letters a date pattern takes, the longest first of those that start alike.
const LETTERS: &[&str] = &[
    "YYYY", "YY", "Y", "Qo", "Q", "MMMM", "MMM", "MM", "Mo", "M", "DDDD", "DDD", "DD", "Do", "D", "dddd", "ddd", "dd", "do", "d", "E", "e",
    "WW", "Wo", "W", "ww", "wo", "w", "GGGG", "GG", "gggg", "gg", "HH", "H", "hh", "h", "kk", "k", "mm", "m", "ss", "s", "SSS", "SS", "S",
    "A", "a", "ZZZZZ", "ZZZZ", "ZZZ", "ZZ", "Z", "X", "x", "LTS", "LT", "LLLL", "LLL", "LL", "L", "llll", "lll", "ll", "l",
];

fn ordinal(n: i64) -> String {
    let end = match (n % 10, n % 100) {
        (_, 11..=13) => "th",
        (1, _) => "st",
        (2, _) => "nd",
        (3, _) => "rd",
        _ => "th",
    };
    format!("{n}{end}")
}

/// The offset from UTC as `+02:00`, or `+0200`.
fn offset(minutes: i64, colon: bool) -> String {
    let sign = if minutes < 0 { '-' } else { '+' };
    let (h, m) = (minutes.abs() / 60, minutes.abs() % 60);
    if colon { format!("{sign}{h:02}:{m:02}") } else { format!("{sign}{h:02}{m:02}") }
}

/// The parts of a date or time read by a pattern; none when the text isn't as it says.
#[derive(Default)]
pub(super) struct Parts {
    pub year: Option<i64>,
    pub month: Option<i64>,
    pub day: Option<i64>,
    pub day_of_year: Option<i64>,
    pub hour: i64,
    pub minute: i64,
    pub second: i64,
}

/// Reads a text by a pattern of the letters `DateOnly` takes, or `Time` when `clock` (there `M` is
/// a minute too, as Esri's example of it has).
pub(super) fn parts_by(text: &str, pattern: &str, clock: bool) -> Option<Parts> {
    let mut out = Parts::default();
    let (mut t, mut rest) = (text.trim(), pattern.trim());
    let mut afternoon = None;
    while let Some(c) = rest.chars().next() {
        let same = rest.len() - rest.trim_start_matches(c).len();
        let word = |names: &[&str], n: usize| {
            names.iter().zip(1i64..).find_map(|(name, i)| {
                let name = name.get(..n.min(name.len()))?;
                let head = t.get(..name.len())?;
                head.eq_ignore_ascii_case(name).then(|| (i, t.get(name.len()..).unwrap_or("")))
            })
        };
        let known = c.is_ascii_alphabetic();
        if !known {
            t = t.strip_prefix(c)?;
            rest = rest.get(c.len_utf8()..)?;
            continue;
        }
        match (c, same) {
            ('M', 3 | 4) if !clock => {
                let (i, left) = word(&MONTHS, if same == 3 { 3 } else { 20 })?;
                (out.month, t) = (Some(i), left);
            }
            ('d', 3 | 4) if !clock => t = word(&DAYS, if same == 3 { 3 } else { 20 })?.1,
            ('A' | 'a', 1) if clock => {
                let head = t.get(..2)?;
                afternoon = Some(if head.eq_ignore_ascii_case("pm") {
                    true
                } else if head.eq_ignore_ascii_case("am") {
                    false
                } else {
                    return None;
                });
                t = t.get(2..)?;
            }
            _ => {
                let most = match (c, same) {
                    ('Y', 1 | 4) => 4,
                    ('D', 3) => 3,
                    _ => 2,
                };
                let n = t.bytes().take(most).take_while(u8::is_ascii_digit).count();
                let v: i64 = t.get(..n)?.parse().ok()?;
                match (c, same) {
                    ('Y', 1 | 4) if !clock => out.year = Some(v),
                    ('Y', 2) if !clock => out.year = Some(if v < 69 { 2000 + v } else { 1900 + v }),
                    ('M', 1 | 2) if !clock => out.month = Some(v),
                    ('D', 1 | 2) if !clock => out.day = Some(v),
                    ('D', 3) if !clock => out.day_of_year = Some(v),
                    ('d', 1) if !clock => {}
                    ('h' | 'H', 1 | 2) if clock => out.hour = v,
                    ('m' | 'M', 1 | 2) if clock => out.minute = v,
                    ('s', 1 | 2) if clock => out.second = v,
                    _ => return None,
                }
                t = t.get(n..)?;
            }
        }
        rest = rest.get(same..)?;
    }
    match afternoon {
        Some(_) if !(1..=12).contains(&out.hour) => return None,
        Some(true) => out.hour = out.hour % 12 + 12,
        Some(false) => out.hour %= 12,
        None => {}
    }
    t.trim().is_empty().then_some(out)
}

/// A date by a pattern. Letters that aren't in [`LETTERS`] and other characters stay as they are.
pub(super) fn date_by(d: &Moment, pattern: &str) -> String {
    let mut out = String::new();
    let mut rest = pattern;
    while let Some(c) = rest.chars().next() {
        if c == '['
            && let Some(end) = rest.find(']')
        {
            out.push_str(rest.get(1..end).unwrap_or(""));
            rest = rest.get(end + 1..).unwrap_or("");
            continue;
        }
        match LETTERS.iter().find(|l| rest.starts_with(**l)) {
            Some(l) => {
                out.push_str(&part(d, l));
                rest = rest.get(l.len()..).unwrap_or("");
            }
            None => {
                out.push(c);
                rest = rest.get(c.len_utf8()..).unwrap_or("");
            }
        }
    }
    out
}

fn part(d: &Moment, letters: &str) -> String {
    let (y, mo, day) = d.ymd();
    let (h, mi, s, ms) = d.hms();
    let h12 = if h % 12 == 0 { 12 } else { h % 12 };
    let wd = d.weekday();
    let name = |names: &[&str], i: i64, n: usize| {
        usize::try_from(i).ok().and_then(|i| names.get(i)).map(|t| t.get(..n.min(t.len())).unwrap_or(t).to_string()).unwrap_or_default()
    };
    let composed = match letters {
        "LTS" => "h:mm:ss A",
        "LT" => "h:mm A",
        "LLLL" => "dddd, MMMM D, YYYY h:mm A",
        "LLL" => "MMMM D, YYYY h:mm A",
        "LL" => "MMMM D, YYYY",
        "L" => "MM/DD/YYYY",
        "llll" => "ddd, MMM D, YYYY h:mm A",
        "lll" => "MMM D, YYYY h:mm A",
        "ll" => "MMM D, YYYY",
        "l" => "M/D/YYYY",
        _ => "",
    };
    if !composed.is_empty() {
        return date_by(d, composed);
    }
    let year2 = |y: i64| format!("{:02}", y.rem_euclid(100));
    match letters {
        "YYYY" => format!("{y:04}"),
        "YY" => year2(y),
        "Y" => y.to_string(),
        "Q" => ((mo + 2) / 3).to_string(),
        "Qo" => ordinal((mo + 2) / 3),
        "MMMM" => name(&MONTHS, mo - 1, 20),
        "MMM" => name(&MONTHS, mo - 1, 3),
        "MM" => format!("{mo:02}"),
        "Mo" => ordinal(mo),
        "M" => mo.to_string(),
        "DDDD" => format!("{:03}", d.day_of_year()),
        "DDD" => d.day_of_year().to_string(),
        "DD" => format!("{day:02}"),
        "Do" => ordinal(day),
        "D" => day.to_string(),
        "dddd" => name(&DAYS, wd, 20),
        "ddd" => name(&DAYS, wd, 3),
        "dd" => name(&DAYS, wd, 2),
        "do" => ordinal(wd),
        // From 1 to 7, Sunday last.
        "d" => if wd == 0 { 7 } else { wd }.to_string(),
        "e" => wd.to_string(),
        "E" => d.iso_weekday().to_string(),
        "WW" => format!("{:02}", d.iso_week().1),
        "Wo" => ordinal(d.iso_week().1),
        "W" => d.iso_week().1.to_string(),
        "ww" => format!("{:02}", d.us_week().1),
        "wo" => ordinal(d.us_week().1),
        "w" => d.us_week().1.to_string(),
        "GGGG" => format!("{:04}", d.iso_week().0),
        "GG" => year2(d.iso_week().0),
        "gggg" => format!("{:04}", d.us_week().0),
        "gg" => year2(d.us_week().0),
        "HH" => format!("{h:02}"),
        "H" => h.to_string(),
        "hh" => format!("{h12:02}"),
        "h" => h12.to_string(),
        "kk" => format!("{:02}", if h == 0 { 24 } else { h }),
        "k" => if h == 0 { 24 } else { h }.to_string(),
        "mm" => format!("{mi:02}"),
        "m" => mi.to_string(),
        "ss" => format!("{s:02}"),
        "s" => s.to_string(),
        "SSS" => format!("{ms:03}"),
        "SS" => format!("{:02}", ms / 10),
        "S" => (ms / 100).to_string(),
        "A" => if h < 12 { "AM" } else { "PM" }.into(),
        "a" => if h < 12 { "am" } else { "pm" }.into(),
        "Z" => {
            let (sign, n) = (if d.offset() < 0 { '-' } else { '+' }, d.offset().abs());
            if n % 60 == 0 { format!("{sign}{}", n / 60) } else { format!("{sign}{}:{:02}", n / 60, n % 60) }
        }
        "ZZ" => offset(d.offset(), true),
        "ZZZ" => offset(d.offset(), false),
        // Only UTC has a name here.
        "ZZZZ" | "ZZZZZ" if d.shown().is_some() => d.shown().map_or_else(String::new, |(z, s)| {
            let long = if letters == "ZZZZZ" { super::zones::long_name(&s.letters, z.name()).map(str::to_string) } else { None };
            // People there use no letters: `+03`.
            long.unwrap_or_else(|| if s.letters.starts_with(['+', '-']) { format!("UTC{}", offset(d.offset(), true)) } else { s.letters })
        }),
        "ZZZZ" | "ZZZZZ" if d.offset() == 0 => "UTC".into(),
        "ZZZZ" | "ZZZZZ" => format!("UTC{}", offset(d.offset(), true)),
        "X" => d.epoch_ms().div_euclid(1000).to_string(),
        "x" => d.epoch_ms().to_string(),
        _ => String::new(),
    }
}

/// `text` as a JSON string.
pub(super) fn json_text(text: &str) -> String {
    serde_json::Value::String(text.to_string()).to_string()
}
