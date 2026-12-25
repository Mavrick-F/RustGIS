//! Reads a GTFS timetable: a zip of comma-separated tables, or the tables themselves
//! (<https://gtfs.org/documentation/schedule/reference/>).
//!
//! The feed is hostile: a row that can't be read is left out and counted in [`Skipped`], a table
//! that must be there and isn't is an error.

use std::collections::HashMap;

use rustgis_data::loss::{LossCode, LossMessage};
use rustgis_data::{DataError, Result, progress};
use rustgis_geom::Coord;

use crate::date::{Clocks, Date};

/// The most stop times read: about 24 bytes each, some ten times New York City's subway and buses.
const MAX_STOP_TIMES: usize = if cfg!(target_arch = "wasm32") { 6_000_000 } else { 200_000_000 };
/// The latest time of day read: a trip that runs for a week.
const MAX_TIME: i32 = 7 * 86_400;
/// No index (a stop without a station, a trip without a block).
pub const NONE: u32 = u32::MAX;

/// The tables read, of those a feed may hold.
const TABLES: &[&str] =
    &["agency.txt", "stops.txt", "routes.txt", "trips.txt", "stop_times.txt", "calendar.txt", "calendar_dates.txt", "frequencies.txt"];

#[derive(Clone, Debug, PartialEq)]
pub struct Stop {
    pub id: String,
    pub name: String,
    pub place: Coord,
    /// The station it belongs to, or [`NONE`].
    pub parent: u32,
    /// GTFS's `location_type`: 0 for a stop or platform, 1 for a station.
    pub kind: u8,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Route {
    pub id: String,
    /// What riders call it: its short name, or its long one.
    pub name: String,
    /// GTFS's `route_type` (3 is a bus).
    pub kind: u16,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Trip {
    pub id: String,
    pub route: u32,
    pub service: u32,
    /// The vehicle's run, which riders may stay aboard from one trip to the next, or [`NONE`].
    pub block: u32,
    first: u32,
    count: u32,
}

/// A vehicle's call at a stop, in seconds from the start of the service day.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Call {
    pub stop: u32,
    pub arrive: i32,
    pub depart: i32,
    pub board: bool,
    pub alight: bool,
}

/// Trips repeated at a headway instead of listed one by one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Frequency {
    pub trip: u32,
    pub start: i32,
    pub end: i32,
    pub headway: i32,
    /// Whether the departures are exactly at `start` and every `headway` after it.
    pub exact: bool,
}

/// The days a set of trips runs on.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Service {
    pub id: String,
    /// Its days of the week, Monday the lowest bit, between `first` and `last`.
    weekdays: u8,
    range: Option<(Date, Date)>,
    /// Days added and taken away, in order.
    added: Vec<Date>,
    removed: Vec<Date>,
}

impl Service {
    pub fn runs(&self, day: Date) -> bool {
        if self.removed.binary_search(&day).is_ok() {
            return false;
        }
        self.added.binary_search(&day).is_ok()
            || self.range.is_some_and(|(first, last)| day >= first && day <= last) && self.weekdays >> day.weekday() & 1 == 1
    }
}

/// What was left out of a feed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Skipped {
    /// Stops with no usable place.
    pub stops: u64,
    /// Trips of an unknown route or service, or with fewer than two usable calls.
    pub trips: u64,
    /// Calls of unknown trips or stops, or with times that can't be read or run backwards.
    pub calls: u64,
    /// Calendar rows and exceptions that can't be read.
    pub calendars: u64,
    /// Frequencies that can't be read or name an unknown trip.
    pub frequencies: u64,
    /// Calls with no time of their own, given one between those around them.
    pub interpolated: u64,
}

/// A timetable.
#[derive(Clone, Debug, Default)]
pub struct Feed {
    pub agency: String,
    pub timezone: String,
    pub stops: Vec<Stop>,
    pub routes: Vec<Route>,
    pub trips: Vec<Trip>,
    calls: Vec<Call>,
    pub services: Vec<Service>,
    pub frequencies: Vec<Frequency>,
    pub skipped: Skipped,
}

/// A table's rows, read by column name.
struct Table<'a> {
    rows: csv::Reader<&'a [u8]>,
    columns: HashMap<String, usize>,
}

impl<'a> Table<'a> {
    fn new(bytes: &'a [u8]) -> Result<Self> {
        let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
        let mut rows = csv::ReaderBuilder::new().flexible(true).trim(csv::Trim::All).from_reader(bytes);
        let headers = rows.byte_headers().map_err(|e| DataError::Format(format!("a GTFS table can't be read: {e}")))?;
        let columns = headers.iter().enumerate().map(|(i, h)| (String::from_utf8_lossy(h).to_ascii_lowercase(), i)).collect();
        Ok(Table { rows, columns })
    }

    fn column(&self, name: &str) -> Column {
        Column(self.columns.get(name).copied())
    }

    /// Every row in turn, stopping at Cancel. A row the reader can't make sense of goes to `bad`.
    fn each(mut self, mut row: impl FnMut(&Row<'_>), mut bad: impl FnMut()) -> Result<()> {
        let mut record = csv::ByteRecord::new();
        let mut n = 0usize;
        loop {
            n += 1;
            if n.is_multiple_of(4096) {
                progress::check()?;
            }
            match self.rows.read_byte_record(&mut record) {
                Ok(true) => row(&Row(&record)),
                Ok(false) => return Ok(()),
                Err(_) => {
                    bad();
                    if self.rows.is_done() {
                        return Ok(());
                    }
                }
            }
        }
    }
}

#[derive(Clone, Copy)]
struct Column(Option<usize>);
struct Row<'r>(&'r csv::ByteRecord);

impl<'r> Row<'r> {
    /// A cell's text; empty where the row or the table has none.
    fn text(&self, column: Column) -> &'r str {
        column.0.and_then(|i| self.0.get(i)).and_then(|b| std::str::from_utf8(b).ok()).unwrap_or("")
    }

    fn owned(&self, column: Column) -> String {
        column.0.and_then(|i| self.0.get(i)).map(|b| String::from_utf8_lossy(b).into_owned()).unwrap_or_default()
    }
}

/// A time of day in seconds: `H:MM:SS`, past 24:00:00 for a trip that runs into the next day.
pub fn parse_time(text: &str) -> Option<i32> {
    let mut parts = text.trim().split(':');
    let mut next = || {
        let part = parts.next()?;
        (!part.is_empty() && part.len() <= 3 && part.bytes().all(|b| b.is_ascii_digit())).then(|| part.parse::<i32>().ok()).flatten()
    };
    let (h, m) = (next()?, next()?);
    let s = match text.matches(':').count() {
        1 => 0,
        2 => next()?,
        _ => return None,
    };
    let t = h * 3600 + m * 60 + s;
    (m < 60 && s < 60 && t <= MAX_TIME).then_some(t)
}

impl Feed {
    /// Reads a GTFS zip. The tables may lie in a folder inside it.
    pub fn read_zip(bytes: &[u8]) -> Result<Feed> {
        let base = |name: &str| name.rsplit(['/', '\\']).next().unwrap_or(name).to_ascii_lowercase();
        let files = rustgis_data::zip::read_matching(bytes, |name| TABLES.contains(&base(name).as_str()) && !name.starts_with("__MACOSX"))
            .map_err(|e| DataError::Format(format!("not a readable GTFS zip: {e}")))?;
        Feed::read(&files.iter().map(|(name, bytes)| (base(name), bytes.as_slice())).collect())
    }

    /// Reads a feed from its tables, by file name.
    pub fn read(files: &HashMap<String, &[u8]>) -> Result<Feed> {
        let table = |name: &str| files.get(name).map(|b| Table::new(b)).transpose();
        let needed = |name: &str| table(name)?.ok_or_else(|| DataError::Format(format!("the GTFS feed has no {name}")));
        let mut feed = Feed::default();
        let mut skipped = Skipped::default();
        if let Some(t) = table("agency.txt")? {
            let (name, zone) = (t.column("agency_name"), t.column("agency_timezone"));
            t.each(
                |r| {
                    if feed.agency.is_empty() {
                        feed.agency = r.owned(name);
                    }
                    if feed.timezone.is_empty() {
                        feed.timezone = r.owned(zone);
                    }
                },
                || {},
            )?;
        }
        let stop_ids = feed.read_stops(needed("stops.txt")?, &mut skipped)?;
        let mut route_ids: HashMap<String, u32> = HashMap::new();
        {
            let t = needed("routes.txt")?;
            let (id, short, long, kind) =
                (t.column("route_id"), t.column("route_short_name"), t.column("route_long_name"), t.column("route_type"));
            t.each(
                |r| {
                    let name = if r.text(short).is_empty() { r.owned(long) } else { r.owned(short) };
                    route_ids.entry(r.owned(id)).or_insert_with(|| {
                        feed.routes.push(Route { id: r.owned(id), name, kind: r.text(kind).parse().unwrap_or(3) });
                        feed.routes.len() as u32 - 1
                    });
                },
                || {},
            )?;
        }
        let service_ids = feed.read_services(table("calendar.txt")?, table("calendar_dates.txt")?, &mut skipped)?;
        let mut trip_ids: HashMap<String, u32> = HashMap::new();
        {
            let t = needed("trips.txt")?;
            let (id, route, service, block) = (t.column("trip_id"), t.column("route_id"), t.column("service_id"), t.column("block_id"));
            let mut blocks: HashMap<String, u32> = HashMap::new();
            let bad = std::cell::Cell::new(0u64);
            t.each(
                |r| {
                    let (Some(&route), Some(&service)) = (route_ids.get(r.text(route)), service_ids.get(r.text(service))) else {
                        bad.set(bad.get() + 1);
                        return;
                    };
                    if trip_ids.contains_key(r.text(id)) {
                        bad.set(bad.get() + 1);
                        return;
                    }
                    let block = match r.text(block) {
                        "" => NONE,
                        b => {
                            let next = blocks.len() as u32;
                            *blocks.entry(b.to_string()).or_insert(next)
                        }
                    };
                    trip_ids.insert(r.owned(id), feed.trips.len() as u32);
                    feed.trips.push(Trip { id: r.owned(id), route, service, block, first: 0, count: 0 });
                },
                || bad.set(bad.get() + 1),
            )?;
            skipped.trips = bad.get();
        }
        feed.read_calls(needed("stop_times.txt")?, &trip_ids, &stop_ids, &mut skipped)?;
        if let Some(t) = table("frequencies.txt")? {
            let c = ["trip_id", "start_time", "end_time", "headway_secs", "exact_times"].map(|n| t.column(n));
            let [id, start, end, headway, exact] = c;
            let bad = std::cell::Cell::new(0);
            t.each(
                |r| {
                    let trip = trip_ids.get(r.text(id)).copied();
                    let headway = r.text(headway).parse::<i32>().ok().filter(|h| (1..=86_400).contains(h));
                    match (trip, parse_time(r.text(start)), parse_time(r.text(end)), headway) {
                        (Some(trip), Some(start), Some(end), Some(headway)) if end > start => {
                            feed.frequencies.push(Frequency { trip, start, end, headway, exact: r.text(exact) == "1" });
                        }
                        _ => bad.set(bad.get() + 1),
                    }
                },
                || bad.set(bad.get() + 1),
            )?;
            skipped.frequencies = bad.get();
        }
        feed.skipped = skipped;
        if feed.stops.is_empty() {
            return Err(DataError::Format("the GTFS feed has no usable stops".into()));
        }
        if feed.trips.iter().all(|t| t.count < 2) {
            return Err(DataError::Format("the GTFS feed has no usable trips".into()));
        }
        Ok(feed)
    }

    fn read_stops(&mut self, t: Table<'_>, skipped: &mut Skipped) -> Result<HashMap<String, u32>> {
        let c = ["stop_id", "stop_name", "stop_lat", "stop_lon", "location_type", "parent_station"].map(|n| t.column(n));
        let [id, name, lat, lon, kind, parent] = c;
        let mut ids: HashMap<String, u32> = HashMap::new();
        let mut parents = Vec::new();
        let bad = std::cell::Cell::new(0u64);
        t.each(
            |r| {
                let place = r.text(lon).parse::<f64>().ok().zip(r.text(lat).parse::<f64>().ok()).map(|(x, y)| Coord::new(x, y));
                // A feed with no place for a stop often writes 0, 0.
                let place = place.filter(|c| c.is_finite() && c.x.abs() <= 180.0 && c.y.abs() <= 90.0 && (c.x != 0.0 || c.y != 0.0));
                let kind = r.text(kind).parse().unwrap_or(0u8);
                let (Some(place), false) = (place, ids.contains_key(r.text(id))) else {
                    // Generic nodes and boarding areas (3, 4) needn't have a place, and no trip calls there.
                    if kind < 3 {
                        bad.set(bad.get() + 1);
                    }
                    return;
                };
                ids.insert(r.owned(id), self.stops.len() as u32);
                self.stops.push(Stop { id: r.owned(id), name: r.owned(name), place, parent: NONE, kind });
                parents.push(r.owned(parent));
            },
            || bad.set(bad.get() + 1),
        )?;
        skipped.stops = bad.get();
        for (stop, parent) in self.stops.iter_mut().zip(parents) {
            stop.parent = ids.get(&parent).copied().unwrap_or(NONE);
        }
        Ok(ids)
    }

    fn read_services(
        &mut self,
        calendar: Option<Table<'_>>,
        exceptions: Option<Table<'_>>,
        skipped: &mut Skipped,
    ) -> Result<HashMap<String, u32>> {
        if calendar.is_none() && exceptions.is_none() {
            return Err(DataError::Format("the GTFS feed has neither calendar.txt nor calendar_dates.txt".into()));
        }
        let mut ids: HashMap<String, u32> = HashMap::new();
        let mut of = |services: &mut Vec<Service>, id: &str| -> usize {
            if let Some(&i) = ids.get(id) {
                return i as usize;
            }
            ids.insert(id.to_string(), services.len() as u32);
            services.push(Service { id: id.to_string(), ..Default::default() });
            services.len() - 1
        };
        let bad = std::cell::Cell::new(0u64);
        if let Some(t) = calendar {
            let days = ["monday", "tuesday", "wednesday", "thursday", "friday", "saturday", "sunday"].map(|d| t.column(d));
            let (id, start, end) = (t.column("service_id"), t.column("start_date"), t.column("end_date"));
            t.each(
                |r| {
                    let i = of(&mut self.services, r.text(id));
                    let (Some(from), Some(to)) = (Date::parse(r.text(start)), Date::parse(r.text(end))) else {
                        bad.set(bad.get() + 1);
                        return;
                    };
                    if let Some(s) = self.services.get_mut(i) {
                        s.weekdays = days.iter().enumerate().fold(0, |b, (k, c)| b | u8::from(r.text(*c) == "1") << k);
                        s.range = Some((from, to));
                    }
                },
                || bad.set(bad.get() + 1),
            )?;
        }
        if let Some(t) = exceptions {
            let (id, date, kind) = (t.column("service_id"), t.column("date"), t.column("exception_type"));
            t.each(
                |r| {
                    let (Some(day), kind @ ("1" | "2")) = (Date::parse(r.text(date)), r.text(kind)) else {
                        bad.set(bad.get() + 1);
                        return;
                    };
                    let i = of(&mut self.services, r.text(id));
                    if let Some(s) = self.services.get_mut(i) {
                        if kind == "1" { s.added.push(day) } else { s.removed.push(day) }
                    }
                },
                || bad.set(bad.get() + 1),
            )?;
        }
        skipped.calendars = bad.get();
        for s in &mut self.services {
            s.added.sort_unstable();
            s.removed.sort_unstable();
        }
        Ok(ids)
    }

    /// Reads the calls and lays them out by trip, in order, filling in the times a feed leaves out
    /// between two timed calls.
    fn read_calls(
        &mut self,
        t: Table<'_>,
        trips: &HashMap<String, u32>,
        stops: &HashMap<String, u32>,
        skipped: &mut Skipped,
    ) -> Result<()> {
        const UNTIMED: i32 = -1;
        let c =
            ["trip_id", "stop_id", "stop_sequence", "arrival_time", "departure_time", "pickup_type", "drop_off_type"].map(|n| t.column(n));
        let [trip, stop, sequence, arrive, depart, pickup, drop_off] = c;
        let mut rows: Vec<(u32, u32, Call)> = Vec::new();
        let bad = std::cell::Cell::new(0u64);
        let over = std::cell::Cell::new(false);
        // A trip's calls usually follow one another: its id is looked up once.
        let mut last: (String, Option<u32>) = (String::new(), None);
        t.each(
            |r| {
                if last.0 != r.text(trip) || last.1.is_none() {
                    last = (r.owned(trip), trips.get(r.text(trip)).copied());
                }
                let time = |c: Column| match r.text(c) {
                    "" => Some(UNTIMED),
                    t => parse_time(t),
                };
                let sequence = r.text(sequence).parse::<u32>().ok();
                let (Some(trip), Some(&stop), Some(sequence), Some(a), Some(d)) =
                    (last.1, stops.get(r.text(stop)), sequence, time(arrive), time(depart))
                else {
                    bad.set(bad.get() + 1);
                    return;
                };
                if rows.len() >= MAX_STOP_TIMES {
                    over.set(true);
                    return;
                }
                // One of the two stands for both.
                let (a, d) = (if a == UNTIMED { d } else { a }, if d == UNTIMED { a } else { d });
                let call = Call { stop, arrive: a, depart: d, board: r.text(pickup) != "1", alight: r.text(drop_off) != "1" };
                rows.push((trip, sequence, call));
            },
            || bad.set(bad.get() + 1),
        )?;
        if over.get() {
            return Err(DataError::Format(format!("the GTFS feed has more than {MAX_STOP_TIMES} stop times: use a smaller feed")));
        }
        rows.sort_by_key(|r| (r.0, r.1));
        self.calls.reserve_exact(rows.len());
        let mut dropped = bad.get();
        for of_trip in rows.chunk_by(|a, b| a.0 == b.0) {
            let Some(&(trip, ..)) = of_trip.first() else { continue };
            let first = self.calls.len();
            for &(_, _, call) in of_trip {
                let before = self.calls.get(first..).and_then(|c| c.iter().rev().find(|c| c.depart != UNTIMED)).map(|c| c.depart);
                // A vehicle that arrives before it left the last stop is a mistake in the feed.
                let backwards = call.arrive != UNTIMED && (before.is_some_and(|b| call.arrive < b) || call.depart < call.arrive);
                if backwards || (call.arrive == UNTIMED && before.is_none()) {
                    dropped += 1;
                } else {
                    self.calls.push(call);
                }
            }
            // Calls after the last timed one have no time to give.
            while self.calls.len() > first && self.calls.last().is_some_and(|c| c.arrive == UNTIMED) {
                self.calls.pop();
                dropped += 1;
            }
            skipped.interpolated += self.calls.get_mut(first..).map_or(0, |calls| fill_times(calls, UNTIMED));
            let count = self.calls.len() - first;
            if let Some(t) = self.trips.get_mut(trip as usize)
                && count >= 2
            {
                (t.first, t.count) = (first as u32, count as u32);
            } else {
                self.calls.truncate(first);
            }
        }
        skipped.calls = dropped;
        skipped.trips += self.trips.iter().filter(|t| t.count == 0).count() as u64;
        Ok(())
    }

    pub fn calls(&self, trip: &Trip) -> &[Call] {
        self.calls.get(trip.first as usize..trip.first as usize + trip.count as usize).unwrap_or(&[])
    }

    pub fn clocks(&self) -> Clocks {
        Clocks::of(&self.timezone)
    }

    /// The first and last day any service runs.
    pub fn span(&self) -> Option<(Date, Date)> {
        let days = || {
            let ranges = self.services.iter().filter(|s| s.weekdays != 0).filter_map(|s| s.range);
            ranges.flat_map(|(a, b)| [a, b]).chain(self.services.iter().flat_map(|s| s.added.iter().copied()))
        };
        days().min().zip(days().max())
    }

    /// Heap bytes held, texts estimated.
    pub fn bytes(&self) -> usize {
        self.calls.capacity() * size_of::<Call>()
            + self.stops.capacity() * (size_of::<Stop>() + 48)
            + self.trips.capacity() * (size_of::<Trip>() + 24)
            + self.routes.capacity() * (size_of::<Route>() + 32)
    }

    /// What was left out or approximated, to be said.
    pub fn losses(&self) -> Vec<LossMessage> {
        let s = &self.skipped;
        let mut out = Vec::new();
        let mut say = |n: u64, code: LossCode, text: &str| {
            if n > 0 {
                out.push(LossMessage { code, text: format!("GTFS: {n} {text}") });
            }
        };
        say(s.stops, LossCode::DroppedFeature, "stop(s) with no usable place, or an id already used, were left out");
        say(s.trips, LossCode::DroppedFeature, "trip(s) with no known route, service or two usable calls were left out");
        say(s.calls, LossCode::DroppedFeature, "stop time(s) of unknown trips or stops, or with unusable times, were left out");
        say(s.calendars, LossCode::DroppedFeature, "calendar row(s) that can't be read were left out");
        say(s.frequencies, LossCode::DroppedFeature, "frequency row(s) that can't be read were left out");
        if self.clocks() == Clocks::Unknown && self.calls.iter().any(|c| c.arrive >= 86_400) {
            let text = format!(
                "GTFS: clock changes in the time zone '{}' aren't known: trips past midnight may be an hour out on those days",
                self.timezone
            );
            out.push(LossMessage { code: LossCode::ApproximatedTravelTime, text });
        }
        out
    }
}

/// Gives untimed calls times between the timed ones around them, evenly by call, and returns how
/// many. The first and last are timed.
fn fill_times(calls: &mut [Call], untimed: i32) -> u64 {
    let timed: Vec<(usize, i32, i32)> =
        calls.iter().enumerate().filter(|(_, c)| c.arrive != untimed).map(|(i, c)| (i, c.arrive, c.depart)).collect();
    if timed.len() == calls.len() {
        return 0;
    }
    let mut filled = 0;
    for w in timed.windows(2) {
        let &[(i, _, from), (j, to, _)] = w else { continue };
        for (k, call) in calls.iter_mut().enumerate().take(j).skip(i + 1) {
            let t = i64::from(from) + (i64::from(to) - i64::from(from)) * (k - i) as i64 / (j - i) as i64;
            (call.arrive, call.depart) = (t as i32, t as i32);
            filled += 1;
        }
    }
    filled
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn feed(tables: &[(&str, &str)]) -> Result<Feed> {
        Feed::read(&tables.iter().map(|(n, t)| (n.to_string(), t.as_bytes())).collect())
    }

    pub(crate) const STOPS: &str = "stop_id,stop_name,stop_lat,stop_lon\nA,Alpha,35.0,-90.0\nB,Beta,35.0,-89.95\nC,Gamma,35.0,-89.90\n";
    const ROUTES: &str = "route_id,route_short_name,route_long_name,route_type\nR,50,Poplar,3\n";
    const CALENDAR: &str =
        "service_id,monday,tuesday,wednesday,thursday,friday,saturday,sunday,start_date,end_date\nW,1,1,1,1,1,0,0,20250201,20250331\n";

    #[test]
    fn times_past_midnight_and_bad_ones() {
        assert_eq!(parse_time("7:05:00"), Some(25_500));
        assert_eq!(parse_time(" 25:10:30"), Some(90_630));
        assert_eq!(parse_time("08:15"), Some(29_700));
        for bad in ["", "8", "8:60:00", "a:00:00", "1:2:3:4", "-1:00:00", "999:00:00", "8:00:+1"] {
            assert_eq!(parse_time(bad), None, "{bad}");
        }
    }

    #[test]
    fn calendars_with_exceptions() {
        let f = feed(&[
            ("agency.txt", "agency_id,agency_name,agency_timezone\n1,MATA,America/Chicago\n"),
            ("stops.txt", STOPS),
            ("routes.txt", ROUTES),
            ("calendar.txt", CALENDAR),
            ("calendar_dates.txt", "service_id,date,exception_type\nW,20250217,2\nH,20250217,1\nW,20250222,1\nW,2025,1\nW,20250223,3\n"),
            ("trips.txt", "route_id,service_id,trip_id\nR,W,t1\nR,H,t2\nR,none,t3\n"),
            ("stop_times.txt", "trip_id,arrival_time,departure_time,stop_id,stop_sequence\nt1,8:00:00,8:00:00,A,1\nt1,8:10:00,8:10:00,B,2\nt2,9:00:00,9:00:00,A,1\nt2,9:10:00,9:10:00,B,2\n"),
        ])
        .unwrap();
        let runs = |service: usize, day: &str| f.services[service].runs(Date::parse(day).unwrap());
        assert!(runs(0, "20250218") && !runs(0, "20250217") && runs(0, "20250222") && !runs(0, "20250223") && !runs(0, "20250401"));
        assert!(runs(1, "20250217") && !runs(1, "20250218"));
        assert_eq!((f.skipped.calendars, f.skipped.trips), (2, 1));
        assert_eq!(f.losses().len(), 2);
        assert_eq!((f.agency.as_str(), f.clocks()), ("MATA", Clocks::NorthAmerica));
    }

    #[test]
    fn calls_are_ordered_filled_in_and_checked() {
        let f = feed(&[
            ("stops.txt", STOPS),
            ("routes.txt", ROUTES),
            ("calendar.txt", CALENDAR),
            ("trips.txt", "route_id,service_id,trip_id,block_id\nR,W,t1,b\nR,W,t2,b\nR,W,t3,\n"),
            // Out of order, untimed in the middle, one running backwards, one at no stop.
            ("stop_times.txt", "trip_id,arrival_time,departure_time,stop_id,stop_sequence,pickup_type\nt1,8:10:00,8:10:00,C,30,1\nt1,,,B,20,0\nt1,8:00:00,,A,10,0\nt2,9:00:00,9:00:00,A,1,0\nt2,8:00:00,8:00:00,B,2,0\nt2,9:20:00,9:21:00,C,3,0\nt3,9:00:00,9:00:00,Z,1,0\nt3,9:05:00,9:05:00,A,2,0\n"),
        ])
        .unwrap();
        let calls = f.calls(&f.trips[0]);
        assert_eq!(calls.iter().map(|c| (c.stop, c.arrive)).collect::<Vec<_>>(), [(0, 28_800), (1, 29_100), (2, 29_400)]);
        assert!(!calls[2].board && calls[2].alight);
        assert_eq!(f.calls(&f.trips[1]).len(), 2);
        assert!(f.calls(&f.trips[2]).is_empty());
        assert_eq!(f.trips[0].block, f.trips[1].block);
        assert_eq!(f.skipped, Skipped { calls: 2, trips: 1, interpolated: 1, ..Default::default() });
    }

    #[test]
    fn a_clean_feed_says_nothing_and_a_broken_one_is_refused() {
        let times = "trip_id,arrival_time,departure_time,stop_id,stop_sequence\nt1,8:00:00,8:00:00,A,1\nt1,8:10:00,8:10:00,B,2\n";
        let tables = [
            ("stops.txt", STOPS),
            ("routes.txt", ROUTES),
            ("calendar.txt", CALENDAR),
            ("trips.txt", "\u{feff}route_id,service_id,trip_id\nR,W,t1\n"),
            ("stop_times.txt", times),
        ];
        assert!(feed(&tables).unwrap().losses().is_empty());
        for missing in 0..tables.len() {
            let some: Vec<_> = tables.iter().enumerate().filter(|(i, _)| *i != missing).map(|(_, t)| *t).collect();
            let e = feed(&some).unwrap_err().to_string();
            assert!(e.contains("GTFS"), "{e}");
        }
        assert!(Feed::read_zip(b"not a zip").is_err());
        let zip = rustgis_data::zip::write(&tables.map(|(n, t)| (format!("google_transit/{n}"), t.as_bytes().to_vec()))).unwrap();
        assert_eq!(Feed::read_zip(&zip).unwrap().trips.len(), 1);
        for cut in (0..zip.len()).step_by(7) {
            let _ = Feed::read_zip(&zip[..cut]);
        }
    }
}
