//! Graphics layers: shapes, text and pictures drawn on the map, each carrying its own style.
//!
//! A graphics layer is a layer of mixed geometry whose features keep their look in attributes
//! ([`FIELDS`]), so every graphic can differ. Text graphics are drawn by the label engine (centred
//! on their point), and dynamic text expands tokens such as `{scale}` when drawn.

use rustgis_data::{Dataset, Field, FieldType, GeometryType, Value};

use crate::layout::{MAX_LETTER_SPACING, MIN_LETTER_SPACING, TextAlign};
use crate::{Marker, Rgba, Symbol};

/// The graphic kinds.
pub const SHAPES: &[&str] =
    &["point", "text", "line", "curve", "freehand", "polygon", "lasso", "rectangle", "circle", "ellipse", "picture"];

/// The attribute fields of a graphics layer: (name, type).
pub const FIELDS: &[(&str, FieldType)] = &[
    ("kind", FieldType::Text),
    ("text", FieldType::Text),
    ("fill", FieldType::Text),
    ("outline", FieldType::Text),
    ("width", FieldType::Double),
    ("size", FieldType::Double),
    ("font_size", FieldType::Double),
    ("image", FieldType::Text),
    // Last: graphics layers made before them lack them, and read them as plain text (#516, #535).
    ("bold", FieldType::Boolean),
    ("italic", FieldType::Boolean),
    ("align", FieldType::Text),
    ("letter_spacing", FieldType::Double),
];

/// Tokens dynamic text expands: (token, description).
pub const TOKENS: &[(&str, &str)] = &[
    ("{map}", "Map name"),
    ("{scale}", "Map scale"),
    ("{date}", "Current date"),
    ("{time}", "Current time"),
    ("{crs}", "Coordinate system"),
    ("{layers}", "Number of layers"),
    ("{center}", "Map centre"),
];

/// An empty graphics dataset.
pub fn dataset(name: &str) -> Dataset {
    Dataset::new(name, GeometryType::None, FIELDS.iter().map(|(n, t)| Field::new(*n, *t)).collect())
}

fn text<'a>(ds: &'a Dataset, row: usize, field: &str) -> Option<&'a str> {
    match ds.field_index(field).map(|fi| ds.value(row, fi)) {
        Some(Value::Text(t)) => Some(t.as_str()),
        _ => None,
    }
}

fn num(ds: &Dataset, row: usize, field: &str) -> Option<f64> {
    ds.field_index(field).and_then(|fi| ds.value(row, fi).as_f64()).filter(|v| v.is_finite())
}

/// The graphic kind of a row.
pub fn kind(ds: &Dataset, row: usize) -> &str {
    text(ds, row, "kind").unwrap_or("")
}

/// The text a row shows (text graphics only).
pub fn label(ds: &Dataset, row: usize) -> Option<&str> {
    if kind(ds, row) == "text" { text(ds, row, "text").filter(|t| !t.is_empty()) } else { None }
}

/// The font sizes text is drawn at, in points: a text graphic (`graphics.add`, `graphics.edit`,
/// Add Text) and a layout's text (`layout.addElement`, `layout.update`), so the same text can
/// look the same on the map and on the page (#516).
pub const FONT_SIZE: std::ops::RangeInclusive<f64> = 2.0..=400.0;

/// The font size of a text graphic, in points.
pub fn font_size(ds: &Dataset, row: usize) -> f32 {
    num(ds, row, "font_size").unwrap_or(14.0).clamp(*FONT_SIZE.start(), *FONT_SIZE.end()) as f32
}

/// Whether a text graphic is drawn bold; false where the layer has no `bold` field (graphics
/// layers made before it).
pub fn bold(ds: &Dataset, row: usize) -> bool {
    num(ds, row, "bold").is_some_and(|v| v != 0.0)
}

/// Whether a text graphic is drawn italic (#535); false where the layer has no `italic` field.
pub fn italic(ds: &Dataset, row: usize) -> bool {
    num(ds, row, "italic").is_some_and(|v| v != 0.0)
}

/// How a text graphic's lines are aligned in their block, which stays centred on its point
/// (#535): left where the layer has no `align` field or it holds something else (typed in the
/// attribute table), as text graphics have always been laid out.
pub fn align(ds: &Dataset, row: usize) -> TextAlign {
    text(ds, row, "align").and_then(TextAlign::from_name).unwrap_or_default()
}

/// A text graphic's letter spacing in points (#535), within a layout text's range; 0 where the
/// layer has no `letter_spacing` field.
pub fn letter_spacing(ds: &Dataset, row: usize) -> f32 {
    num(ds, row, "letter_spacing").unwrap_or(0.0).clamp(MIN_LETTER_SPACING, MAX_LETTER_SPACING) as f32
}

/// The colour text graphics are drawn in when their `fill` doesn't say.
pub const TEXT_COLOR: Rgba = Rgba::rgb(0x20, 0x20, 0x20);

/// The text colour of a text graphic.
pub fn text_color(ds: &Dataset, row: usize) -> Rgba {
    text(ds, row, "fill").and_then(Rgba::from_hex).unwrap_or(TEXT_COLOR)
}

/// The symbol a graphic draws with.
pub fn symbol(ds: &Dataset, row: usize) -> Symbol {
    let fill = text(ds, row, "fill").and_then(Rgba::from_hex).unwrap_or(Rgba::new(0x4A, 0x90, 0xD9, 90));
    let stroke = text(ds, row, "outline").and_then(Rgba::from_hex).unwrap_or(Rgba::rgb(0x1F, 0x4E, 0x8C));
    let width = num(ds, row, "width").unwrap_or(1.5).clamp(0.0, 50.0) as f32;
    let size = num(ds, row, "size").unwrap_or(10.0).clamp(0.0, 200.0) as f32;
    match kind(ds, row) {
        // Text and pictures draw themselves; their geometry stays invisible.
        "text" | "picture" => {
            Symbol { fill: Rgba::new(0, 0, 0, 0), stroke: Rgba::new(0, 0, 0, 0), stroke_width: 0.0, size: 0.0, marker: Marker::Circle }
        }
        // A line's colour is its outline.
        "line" | "curve" | "freehand" => Symbol { fill: stroke, stroke, stroke_width: width, size, marker: Marker::Circle },
        _ => Symbol { fill, stroke, stroke_width: width, size, marker: Marker::Circle },
    }
}

/// One graphic with its look, as a graphics layer keeps it in a row (see [`FIELDS`]): what an
/// import adds (`project.importQgis`). `None` and the defaults leave a field empty, which draws
/// as a graphic drawn without that setting does.
#[derive(Clone, Debug, PartialEq)]
pub struct Graphic {
    /// One of [`SHAPES`].
    pub kind: &'static str,
    pub geometry: rustgis_data::Geometry,
    /// A text graphic's text.
    pub text: Option<String>,
    /// The fill; a text's colour.
    pub fill: Option<Rgba>,
    /// The outline; a line's colour.
    pub outline: Option<Rgba>,
    /// The outline's (a line's) width, in points.
    pub width: Option<f32>,
    /// A point's size, in points.
    pub size: Option<f32>,
    /// A text's font size, in points.
    pub font_size: Option<f32>,
    pub bold: bool,
    pub italic: bool,
    pub align: Option<TextAlign>,
    pub letter_spacing: f32,
    /// A picture's PNG or JPEG, base64.
    pub image: Option<String>,
}

impl Graphic {
    /// A graphic of `kind` at `geometry`, with nothing else set.
    pub fn new(kind: &'static str, geometry: rustgis_data::Geometry) -> Self {
        Graphic {
            kind,
            geometry,
            text: None,
            fill: None,
            outline: None,
            width: None,
            size: None,
            font_size: None,
            bold: false,
            italic: false,
            align: None,
            letter_spacing: 0.0,
            image: None,
        }
    }
}

/// The longest text a graphic keeps, in characters.
pub const MAX_TEXT: usize = 2000;
/// The widest outline (line), in points.
pub const MAX_WIDTH: f64 = 50.0;
/// The largest point, in points.
pub const MAX_SIZE: f64 = 200.0;

/// Whether [`push`] cuts something of `g` to fit: a text past [`MAX_TEXT`], a font size outside
/// [`FONT_SIZE`], a width or size below 0 or past [`MAX_WIDTH`] / [`MAX_SIZE`], or letter spacing outside
/// [`MIN_LETTER_SPACING`]..=[`MAX_LETTER_SPACING`].
pub fn cut(g: &Graphic) -> bool {
    let past = |v: Option<f32>, max: f64| v.is_some_and(|v| f64::from(v) > max || v < 0.0);
    g.text.as_ref().is_some_and(|t| t.chars().nth(MAX_TEXT).is_some())
        || g.font_size.is_some_and(|f| !FONT_SIZE.contains(&f64::from(f)))
        || past(g.width, MAX_WIDTH)
        || past(g.size, MAX_SIZE)
        // Not finite (a spacing past what an f32 holds): left out, so cut too.
        || !(MIN_LETTER_SPACING..=MAX_LETTER_SPACING).contains(&f64::from(g.letter_spacing))
}

/// Adds `g` to the graphics dataset `ds` as its last row, its numbers in the ranges the
/// `graphics.*` commands keep them in; a dataset made before a field gains it where `g` sets it.
pub fn push(ds: &mut Dataset, g: Graphic) {
    let text = |v: Option<String>| v.map_or(Value::Null, Value::Text);
    let hex = |c: Option<Rgba>| c.map_or(Value::Null, |c| Value::Text(c.hex()));
    let num = |v: Option<f32>, min: f64, max: f64| {
        v.filter(|v| v.is_finite()).map_or(Value::Null, |v| Value::Float(f64::from(v).clamp(min, max)))
    };
    let mut sets = vec![
        ("kind", Value::Text(g.kind.to_string())),
        ("text", text(g.text.map(|t| t.chars().take(MAX_TEXT).collect()))),
        ("fill", hex(g.fill)),
        ("outline", hex(g.outline)),
        ("width", num(g.width, 0.0, MAX_WIDTH)),
        ("size", num(g.size, 0.0, MAX_SIZE)),
        ("font_size", num(g.font_size, *FONT_SIZE.start(), *FONT_SIZE.end())),
        ("image", text(g.image)),
    ];
    if g.bold {
        sets.push(("bold", Value::Bool(true)));
    }
    if g.italic {
        sets.push(("italic", Value::Bool(true)));
    }
    if let Some(a) = g.align {
        sets.push(("align", Value::Text(a.code().into())));
    }
    if g.letter_spacing != 0.0 && g.letter_spacing.is_finite() {
        sets.push(("letter_spacing", Value::Float(f64::from(g.letter_spacing).clamp(MIN_LETTER_SPACING, MAX_LETTER_SPACING))));
    }
    let mut attrs = vec![Value::Null; ds.fields.len()];
    for (name, v) in sets {
        if matches!(v, Value::Null) {
            continue;
        }
        let ty = FIELDS.iter().find(|(n, _)| *n == name).map_or(FieldType::Text, |(_, t)| *t);
        let fi = ds.ensure_field(name, ty);
        if attrs.len() <= fi {
            attrs.resize(fi + 1, Value::Null);
        }
        if let Some(cell) = attrs.get_mut(fi) {
            *cell = v;
        }
    }
    ds.push(Some(g.geometry), attrs);
}

/// What dynamic text tokens stand for when a map is drawn.
pub struct TokenValues {
    pub map: String,
    pub scale: f64,
    pub crs: String,
    pub layers: usize,
    pub center: rustgis_geom::Coord,
    /// The time `{date}` and `{time}` print: the computer's clock, as seconds since 1970 read in its
    /// own time zone (see [`local_now`]).
    pub now: u64,
}

impl TokenValues {
    /// The values a map's dynamic text shows at `scale`, now.
    pub fn of(map: &crate::Map, scale: f64) -> Self {
        TokenValues {
            map: map.name.clone(),
            scale,
            crs: map.projection.label(),
            layers: map.layers.iter().filter(|l| !l.graphics).count(),
            center: map.center_lonlat(),
            now: local_now(),
        }
    }
}

/// The computer's clock now, as seconds since 1970 read in its own time zone: what `{date}` and
/// `{time}` print (#4214), as the clock on the screen shows it. In the browser, the browser's zone.
pub fn local_now() -> u64 {
    let utc = web_time::SystemTime::now().duration_since(web_time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    wall_clock(utc, local_offset(utc))
}

/// `utc`, seconds since 1970, as a clock `offset` seconds east of UTC reads it (UTC−03:00 is
/// −10800).
pub fn wall_clock(utc: u64, offset: i32) -> u64 {
    utc.saturating_add_signed(i64::from(offset))
}

/// The computer's offset from UTC at `utc`, in seconds east, daylight saving included. chrono's
/// lookup of a moment always answers here: on Unix a zone it can't read is UTC, and the browser
/// always gives one.
#[cfg(not(windows))]
fn local_offset(utc: u64) -> i32 {
    use chrono::{Offset, TimeZone};
    i64::try_from(utc)
        .ok()
        .and_then(|s| chrono::DateTime::from_timestamp(s, 0))
        .map_or(0, |t| chrono::Local.offset_from_utc_datetime(&t.naive_utc()).fix().local_minus_utc())
}

/// The computer's offset from UTC at `utc`, in seconds east, daylight saving included. On Windows
/// chrono's lookup of a moment panics when the system can't give the zone's rules for that year,
/// so the offset is found from its lookup of wall times, which answers "none" then.
#[cfg(windows)]
fn local_offset(utc: u64) -> i32 {
    use chrono::TimeZone;
    zone_offset(utc, |wall| chrono::Local.offset_from_local_datetime(wall))
}

/// The offset of a zone at `utc` (seconds since 1970), in seconds east, from `zone`, its lookup
/// of a wall time: the offset `o` whose wall times `utc + o` and a second later the zone reads
/// back with `o`. The second later is for the moment of a change: chrono counts both edges of
/// the skipped or repeated wall times as either side's, so both offsets read back there, and only
/// the new one a second later. The offsets tried are the zone's at the wall times `utc` and a day
/// either side, so both sides of a change are among them. A zone that answers none of them (its
/// rules can't be read) gives UTC's, 0, said once in the log.
#[cfg(any(windows, test))]
fn zone_offset(utc: u64, zone: impl Fn(&chrono::NaiveDateTime) -> chrono::MappedLocalTime<chrono::FixedOffset>) -> i32 {
    use chrono::LocalResult::{Ambiguous, Single};
    let offsets = |wall: Option<chrono::NaiveDateTime>| match wall.map(|w| zone(&w)) {
        Some(Single(o)) => vec![o.local_minus_utc()],
        Some(Ambiguous(a, b)) => vec![a.local_minus_utc(), b.local_minus_utc()],
        _ => Vec::new(),
    };
    let found = i64::try_from(utc).ok().and_then(|s| chrono::DateTime::from_timestamp(s, 0)).and_then(|t| {
        let (t, day) = (t.naive_utc(), chrono::TimeDelta::days(1));
        let reads_back = |o: i32| {
            [0, 1].into_iter().all(|s| {
                let wall = t.checked_add_signed(chrono::TimeDelta::seconds(i64::from(o) + s));
                offsets(wall).contains(&o)
            })
        };
        [Some(t), t.checked_sub_signed(day), t.checked_add_signed(day)].into_iter().flat_map(&offsets).find(|&o| reads_back(o))
    });
    found.unwrap_or_else(|| {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| log::warn!("the computer's time zone can't be read: {{date}} and {{time}} print UTC"));
        0
    })
}

/// Expands dynamic text tokens.
pub fn expand(text: &str, v: &TokenValues) -> String {
    if !text.contains('{') {
        return text.to_string();
    }
    let (date, time) = civil(v.now);
    // One pass, so a value containing a token (a map named "{date}") is left as it is.
    let mut out = String::with_capacity(text.len() + 16);
    let mut rest = text;
    while let Some(i) = rest.find('{') {
        out.push_str(rest.get(..i).unwrap_or(""));
        let tail = rest.get(i..).unwrap_or("");
        let token = tail.find('}').and_then(|j| tail.get(..=j)).unwrap_or("");
        let value = match token {
            "{map}" => Some(v.map.clone()),
            "{scale}" => Some(scale_ratio(v.scale)),
            "{date}" => Some(date.clone()),
            "{time}" => Some(time.clone()),
            "{crs}" => Some(v.crs.clone()),
            "{layers}" => Some(v.layers.to_string()),
            "{center}" => Some(rustgis_geom::format_lonlat(v.center)),
            _ => None,
        };
        match value {
            Some(val) => {
                out.push_str(&val);
                rest = tail.get(token.len()..).unwrap_or("");
            }
            None => {
                out.push('{');
                rest = tail.get(1..).unwrap_or("");
            }
        }
    }
    out.push_str(rest);
    out
}

/// A scale denominator as a ratio: `1:12,345`, or `2:1` and `2.5:1` once the map is larger than
/// life.
pub fn scale_ratio(scale: f64) -> String {
    // `max` reads NaN as 0: no scale is 1:0, as `thousands` shows nothing below it.
    if scale.is_nan() || scale <= 0.0 || scale >= 1.0 {
        return format!("1:{}", thousands(scale.max(0.0)));
    }
    let times = 1.0 / scale;
    let times = if times < 10.0 { format!("{times:.1}") } else { thousands(times) };
    format!("{}:1", times.strip_suffix(".0").unwrap_or(&times))
}

/// `v` rounded, its thousands apart with commas (`6,300,000`).
pub fn thousands(v: f64) -> String {
    commas(&format!("{:.0}", v.clamp(0.0, 1e15)))
}

/// `digits`, a whole number written out, with its thousands apart with commas (`6300000` to
/// `6,300,000`).
pub fn commas(digits: &str) -> String {
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// The date of `secs` since 1970 day first, `04/12/2026`, as a layout with
/// [`day_first_date`](crate::layout::Layout::day_first_date) prints `{date}` (#3740).
pub fn day_first_date(secs: u64) -> String {
    let (y, m, d) = rustgis_data::date::civil_from_days((secs / 86_400) as i64);
    format!("{d:02}/{m:02}/{y:04}")
}

/// (YYYY-MM-DD, HH:MM) of `secs` since 1970, as a clock reads them: in UTC for a moment (the
/// history's), on the computer's clock for [`local_now`].
pub fn civil(secs: u64) -> (String, String) {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let (y, m, d) = rustgis_data::date::civil_from_days(days);
    (format!("{y:04}-{m:02}-{d:02}"), format!("{:02}:{:02}", rem / 3600, rem % 3600 / 60))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_expand() {
        let v = TokenValues {
            map: "World".into(),
            scale: 25_000_000.0,
            crs: "Web Mercator".into(),
            layers: 4,
            center: rustgis_geom::Coord::new(0.0, 0.0),
            now: 1_760_140_800, // 2025-10-11 00:00 UTC
        };
        assert_eq!(expand("{map} at {scale}", &v), "World at 1:25,000,000");
        assert_eq!(expand("{date} {time} · {layers}", &v), "2025-10-11 00:00 · 4");
        assert_eq!(day_first_date(v.now), "11/10/2025");
        assert_eq!(expand("plain", &v), "plain");
        let named = TokenValues { map: "{date}".into(), ..v };
        assert_eq!(expand("{map} {nope} {", &named), "{date} {nope} {");
    }

    #[test]
    fn the_date_and_time_are_read_on_the_computers_clock() {
        // #4214: a moment as clocks away from UTC read it, a day apart around midnight.
        let at = |utc: u64, offset: i32| {
            let v = TokenValues {
                map: String::new(),
                scale: 1.0,
                crs: String::new(),
                layers: 0,
                center: rustgis_geom::Coord::new(0.0, 0.0),
                now: wall_clock(utc, offset),
            };
            (expand("{date} {time}", &v), day_first_date(v.now))
        };
        // Hours and minutes: of an instant (`big_h`, `big_m`) and of an offset (`h`, `m`).
        let (big_h, big_m): (u64, u64) = (3600, 60);
        let (h, m): (i32, i32) = (3600, 60);
        let morning = 1_796_860_800 + 13 * big_h + 36 * big_m; // 2026-12-10 13:36 UTC
        assert_eq!(at(morning, 0).0, "2026-12-10 13:36");
        assert_eq!(at(morning, -3 * h).0, "2026-12-10 10:36");
        // Tokyo's morning is still the day before in UTC; UTC−03:00's late evening is the day after.
        let tokyo = 1_796_860_800 - 4 * big_h + 30 * big_m; // 2026-12-09 20:30 UTC
        assert_eq!(at(tokyo, 9 * h), ("2026-12-10 05:30".to_string(), "10/12/2026".to_string()));
        let late = 1_796_860_800 + 25 * big_h; // 2026-12-11 01:00 UTC
        assert_eq!(at(late, -3 * h), ("2026-12-10 22:00".to_string(), "10/12/2026".to_string()));
        assert_eq!(at(late, 5 * h + 45 * m).0, "2026-12-11 06:45");
        // Past either end, the clock stops there.
        assert_eq!(wall_clock(60, -3 * h), 0);
        assert_eq!(wall_clock(u64::MAX - 60, 9 * h), u64::MAX);
        // The map's own values read the computer's clock: between the clock read before and after.
        use chrono::TimeZone;
        let clock = || {
            let utc = web_time::SystemTime::now().duration_since(web_time::UNIX_EPOCH).unwrap().as_secs();
            let at = chrono::Local.timestamp_opt(i64::try_from(utc).unwrap(), 0).single().unwrap();
            assert_eq!(local_offset(utc), at.offset().local_minus_utc(), "the offset at {utc}");
            wall_clock(utc, local_offset(utc))
        };
        let before = clock();
        let now = TokenValues::of(&crate::Map::new("m"), 1.0).now;
        let after = clock();
        assert!((before..=after).contains(&now), "{now}, the clock {before} to {after}");
    }

    #[test]
    fn a_zones_offset_is_found_from_its_wall_times() {
        // #4334's review: on Windows chrono's lookup of a moment panics when the zone's rules can't
        // be read, so the offset is found from its lookup of wall times. A zone `base` seconds
        // east, then each `(moment, offset)` change, read as chrono reads one on Windows
        // (`lookup_with_dst_transitions`): both edges of a change's skipped or repeated wall times
        // count as either side's.
        use chrono::{FixedOffset, MappedLocalTime, NaiveDate, NaiveDateTime};
        let zone = |base: i32, changes: Vec<(i64, i32)>| {
            move |wall: &NaiveDateTime| {
                let (w, fix) = (wall.and_utc().timestamp(), |o| FixedOffset::east_opt(o).unwrap());
                let mut before = base;
                for &(change, after) in &changes {
                    let earliest = change + i64::from(before.min(after));
                    let latest = change + i64::from(before.max(after));
                    if w < earliest {
                        return MappedLocalTime::Single(fix(before));
                    }
                    if w <= latest {
                        return match () {
                            _ if after < before => MappedLocalTime::Ambiguous(fix(before), fix(after)),
                            _ if w == earliest => MappedLocalTime::Single(fix(before)),
                            _ if w == latest => MappedLocalTime::Single(fix(after)),
                            _ => MappedLocalTime::None,
                        };
                    }
                    before = after;
                }
                MappedLocalTime::Single(fix(before))
            }
        };
        let utc = |m: u32, d: u32, h: u32, min: u32| {
            let t = NaiveDate::from_ymd_opt(2026, m, d).and_then(|d| d.and_hms_opt(h, min, 0)).unwrap();
            u64::try_from(t.and_utc().timestamp()).unwrap()
        };
        let (h, m): (i32, i32) = (3600, 60);
        // New York: −5 h, −4 h from 2026-03-08 07:00 UTC (2 am becomes 3 am), −5 h again from
        // 2026-11-01 06:00 UTC (2 am becomes 1 am, which comes twice).
        let changes = vec![(utc(3, 8, 7, 0) as i64, -4 * h), (utc(11, 1, 6, 0) as i64, -5 * h)];
        let new_york = zone(-5 * h, changes);
        assert_eq!(zone_offset(utc(3, 8, 7, 0) - 1, &new_york), -5 * h);
        assert_eq!(zone_offset(utc(3, 8, 7, 0), &new_york), -4 * h);
        assert_eq!(zone_offset(utc(7, 1, 12, 0), &new_york), -4 * h);
        // 1:30 am twice: first in daylight time, then an hour later in standard time.
        assert_eq!(zone_offset(utc(11, 1, 5, 30), &new_york), -4 * h);
        assert_eq!(zone_offset(utc(11, 1, 6, 30), &new_york), -5 * h);
        // 02:30 UTC read as a wall time falls in the hour New York skips: found a day either side.
        assert_eq!(zone_offset(utc(3, 8, 2, 30), &new_york), -5 * h);
        // Berlin, east of UTC: +1 h, +2 h from 2026-03-29 01:00 UTC, +1 h again from 2026-10-25
        // 01:00 UTC. At the second of each change both offsets read back; the new one is right.
        let changes = vec![(utc(3, 29, 1, 0) as i64, 2 * h), (utc(10, 25, 1, 0) as i64, h)];
        let berlin = zone(h, changes);
        assert_eq!(zone_offset(utc(3, 29, 1, 0) - 1, &berlin), h);
        assert_eq!(zone_offset(utc(3, 29, 1, 0), &berlin), 2 * h);
        assert_eq!(zone_offset(utc(10, 25, 1, 0) - 1, &berlin), 2 * h);
        assert_eq!(zone_offset(utc(10, 25, 1, 0), &berlin), h);
        // A zone east of UTC, by hours and minutes.
        let kathmandu = zone(5 * h + 45 * m, Vec::new());
        assert_eq!(zone_offset(utc(12, 10, 13, 36), &kathmandu), 5 * h + 45 * m);
        // A zone that can't be read: UTC, with no panic.
        assert_eq!(zone_offset(utc(12, 10, 13, 36), |_: &NaiveDateTime| MappedLocalTime::None), 0);
    }

    #[test]
    fn scales_larger_than_life_read_as_ratios() {
        assert_eq!(scale_ratio(20.0), "1:20");
        assert_eq!(scale_ratio(1.4), "1:1");
        // Just under 1:1 (a scale set to 1, back from metres per pixel), still 1:1.
        assert_eq!(scale_ratio(0.999_999), "1:1");
        assert_eq!(scale_ratio(0.7), "1.4:1");
        assert_eq!(scale_ratio(0.5), "2:1");
        assert_eq!(scale_ratio(0.04), "25:1");
        assert_eq!(scale_ratio(0.0005), "2,000:1");
        for nothing in [0.0, -3.0, f64::NAN, f64::NEG_INFINITY] {
            assert_eq!(scale_ratio(nothing), "1:0", "{nothing}");
        }
        assert_eq!(scale_ratio(f64::INFINITY), "1:1,000,000,000,000,000");
    }
}
