//! The earliest arrival by walking and transit: the round-based search of Delling, Pajor and
//! Werneck ("Round-Based Public Transit Routing", 2012) over a [`Timetable`], with walks along the
//! streets at both ends and between stops.
//!
//! Times are seconds from the start of the timetable's day. A walk to the first stop starts at the
//! departure asked for: waiting there counts, as it does for someone who leaves then.

use rustgis_data::loss::{LossCode, LossMessage};
use rustgis_data::{Result, progress};
use rustgis_geom::Coord;

use crate::gtfs::{Feed, NONE};
use crate::timetable::Timetable;
use crate::walk::{Link, Pace, Search, Seed, Walk};

/// A time never reached.
pub const NEVER: i32 = i32::MAX;
/// The most rides a search takes, whatever is asked.
const MAX_RIDES: usize = 16;

/// The conventions a travel time is measured by. Two programs agree only when these do.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rules {
    pub pace: Pace,
    /// Seconds to spare before boarding the first vehicle.
    pub board_slack: i32,
    /// Seconds to spare between leaving one vehicle and boarding the next, walks aside.
    pub transfer_slack: i32,
    /// The longest walk to the first stop, from the last one, between two, and all the way, in seconds.
    pub access: i32,
    pub egress: i32,
    pub transfer: i32,
    pub direct: i32,
    pub rides: usize,
    /// The part of a headway waited for a vehicle that runs at a headway with no set times: 1 for
    /// the longest wait, 0.5 for the average.
    pub headway_wait: f32,
    /// How far a place or a stop may be from the nearest street, in metres.
    pub snap_m: f64,
}

impl Default for Rules {
    /// OpenTripPlanner's defaults: 1.33 m/s, two minutes to change, up to 45 minutes' walk to and
    /// from transit and half an hour between stops, with
    /// the waits at signals and turns its answers show. One differs: the way from a place to its
    /// nearest street counts here ([`Pace::off_street`]).
    fn default() -> Self {
        Rules {
            pace: Pace { metres_per_second: 1.33, steps: 3.0, off_street: 1.0, signals: 15.0, turns: 0.05 },
            board_slack: 0,
            transfer_slack: 120,
            access: 45 * 60,
            egress: 45 * 60,
            transfer: 30 * 60,
            direct: 4 * 3600,
            rides: 8,
            headway_wait: 1.0,
            snap_m: 1000.0,
        }
    }
}

/// The streets and stops of a region, joined: what stays the same whatever the day and time.
pub struct Network {
    pub walk: Walk,
    pub feed: Feed,
    pub rules: Rules,
    /// Where each stop meets the streets.
    links: Vec<Option<Link>>,
    /// The walks between stops, in seconds, by the stop they start from.
    first: Vec<u32>,
    transfers: Vec<(u32, i32)>,
    /// Stops that trips call at but no street comes near.
    pub unlinked: u64,
}

impl Network {
    /// Links every stop to the streets and measures the walks between stops, on several threads.
    pub fn new(walk: Walk, feed: Feed, rules: Rules) -> Result<Network> {
        let mut called = vec![false; feed.stops.len()];
        for call in feed.trips.iter().flat_map(|t| feed.calls(t)) {
            if let Some(c) = called.get_mut(call.stop as usize) {
                *c = true;
            }
        }
        let links: Vec<Option<Link>> =
            feed.stops.iter().zip(&called).map(|(s, c)| c.then(|| walk.link(s.place, rules.snap_m)).flatten()).collect();
        let unlinked = links.iter().zip(&called).filter(|(l, c)| **c && l.is_none()).count() as u64;
        let stops: Vec<u32> = (0..links.len() as u32).collect();
        let limit = rules.transfer as f32;
        let found = crate::parallel::map(
            &stops,
            Search::bytes(&walk),
            || Search::new(&walk),
            |search, &from| {
                let mut out: Vec<(u32, i32)> = Vec::new();
                let Some(Some(link)) = links.get(from as usize) else { return Ok(out) };
                search.run(&walk, &[Seed { link: *link, time: 0.0, until: limit }], rules.pace, limit, false)?;
                for (to, l) in links.iter().enumerate() {
                    if let Some(l) = l
                        && to as u32 != from
                    {
                        let t = search.at(&walk, l, rules.pace);
                        if t <= limit {
                            out.push((to as u32, t.round() as i32));
                        }
                    }
                }
                out.shrink_to_fit();
                Ok(out)
            },
        )?;
        let mut first = Vec::with_capacity(found.len() + 1);
        first.push(0);
        let mut transfers = Vec::with_capacity(found.iter().map(Vec::len).sum());
        for f in found {
            transfers.extend(f);
            first.push(transfers.len() as u32);
        }
        Ok(Network { walk, feed, rules, links, first, transfers, unlinked })
    }

    fn walks_from(&self, stop: u32) -> &[(u32, i32)] {
        let s = stop as usize;
        match (self.first.get(s), self.first.get(s + 1)) {
            (Some(&a), Some(&b)) => self.transfers.get(a as usize..b as usize).unwrap_or(&[]),
            _ => &[],
        }
    }

    /// A place's link to the streets, or `None` when none is near enough.
    pub fn link(&self, at: Coord) -> Option<Link> {
        self.walk.link(at, self.rules.snap_m)
    }

    /// Heap bytes held.
    pub fn bytes(&self) -> usize {
        self.walk.bytes()
            + self.feed.bytes()
            + self.links.capacity() * size_of::<Option<Link>>()
            + (self.first.capacity() + 2 * self.transfers.capacity()) * 4
    }

    pub fn transfer_count(&self) -> usize {
        self.transfers.len()
    }

    /// What was left out of the network, to be said.
    pub fn losses(&self) -> Vec<LossMessage> {
        let mut out = self.feed.losses();
        if self.unlinked > 0 {
            let text =
                format!("{} stop(s) lie more than {} m from any street, so no one can walk to them", self.unlinked, self.rules.snap_m);
            out.push(LossMessage { code: LossCode::DroppedFeature, text });
        }
        out
    }
}

/// How a stop was last reached: aboard a vehicle.
#[derive(Clone, Copy, Debug)]
struct Ride {
    /// The run boarded, where, and the run left (another where the rider stayed aboard).
    boarded: u32,
    board_stop: u32,
    board_time: i32,
    /// Seconds walked before boarding, the walk to the first stop and between stops together.
    walked: i32,
}

const NO_RIDE: Ride = Ride { boarded: NONE, board_stop: NONE, board_time: 0, walked: 0 };

/// A part of a journey.
#[derive(Clone, Debug, PartialEq)]
pub enum Leg {
    /// A walk, `from` and `to` stops ([`NONE`] for the journey's own ends).
    Walk { from: u32, to: u32, start: i32, end: i32 },
    /// A ride on a trip of the feed.
    Ride { trip: u32, from: u32, to: u32, start: i32, end: i32 },
}

/// A search's state, reused from one departure to the next.
pub struct Router<'n> {
    net: &'n Network,
    day: &'n Timetable,
    access: Search,
    /// When each stop is reached aboard a vehicle at the earliest, and how.
    arrive: Vec<i32>,
    rides: Vec<Ride>,
    /// From when each stop's vehicles can be boarded, and the stop walked from ([`NONE`] from the
    /// start itself).
    ready: Vec<i32>,
    walked: Vec<u32>,
    /// Seconds walked to get there.
    on_foot: Vec<i32>,
    /// Patterns to look along this round, from which position.
    queue: Vec<u32>,
    position: Vec<u32>,
    marked: Vec<bool>,
    depart: i32,
}

impl<'n> Router<'n> {
    pub fn new(net: &'n Network, day: &'n Timetable) -> Router<'n> {
        let n = net.feed.stops.len();
        Router {
            net,
            day,
            access: Search::new(&net.walk),
            arrive: vec![NEVER; n],
            rides: vec![NO_RIDE; n],
            ready: vec![NEVER; n],
            walked: vec![NONE; n],
            on_foot: vec![0; n],
            queue: Vec::new(),
            position: vec![NONE; day.patterns.len()],
            marked: vec![false; n],
            depart: 0,
        }
    }

    /// The bytes one holds, about.
    pub fn bytes(net: &Network, day: &Timetable) -> usize {
        Search::bytes(&net.walk) + net.feed.stops.len() * 37 + day.patterns.len() * 4
    }

    /// Seconds from `from` to every stop near enough to walk to.
    pub fn walks_to_stops(&mut self, from: &Link) -> Result<Vec<(u32, i32)>> {
        let rules = &self.net.rules;
        let until = rules.access as f32;
        self.access.run(&self.net.walk, &[Seed { link: *from, time: 0.0, until }], rules.pace, until, false)?;
        Ok(self.near_stops(until))
    }

    fn near_stops(&self, until: f32) -> Vec<(u32, i32)> {
        let mut out = Vec::new();
        for (stop, link) in self.net.links.iter().enumerate() {
            if let Some(link) = link {
                let t = self.access.at(&self.net.walk, link, self.net.rules.pace);
                if t <= until {
                    out.push((stop as u32, t.round() as i32));
                }
            }
        }
        out
    }

    /// Finds when every stop is reached, leaving at `depart` with these walks to the first stops.
    /// Vehicles that arrive after `limit` are left out.
    pub fn ride(&mut self, stops: &[(u32, i32)], depart: i32, limit: i32) -> Result<()> {
        progress::check()?;
        let net = self.net;
        let rules = &net.rules;
        self.depart = depart;
        self.arrive.fill(NEVER);
        self.ready.fill(NEVER);
        self.rides.fill(NO_RIDE);
        self.walked.fill(NONE);
        self.queue.clear();
        self.position.fill(NONE);
        for &(stop, walk) in stops {
            self.board_from(stop, depart.saturating_add(walk).saturating_add(rules.board_slack), NONE, walk);
        }
        let rounds = rules.rides.min(MAX_RIDES);
        for round in 1..=rounds {
            let mut reached: Vec<u32> = Vec::new();
            for i in 0..self.queue.len() {
                let Some(&p) = self.queue.get(i) else { break };
                let from = self.position.get_mut(p as usize).map_or(0, |q| std::mem::replace(q, NONE));
                self.along(p, from as usize, limit, &mut reached);
            }
            self.queue.clear();
            if reached.is_empty() {
                break;
            }
            reached.sort_unstable();
            for stop in reached {
                if let Some(m) = self.marked.get_mut(stop as usize) {
                    *m = false;
                }
                // After the last ride there is nothing to walk to another for.
                let Some(&at) = self.arrive.get(stop as usize).filter(|_| round < rounds) else { continue };
                let from = at.saturating_add(rules.transfer_slack);
                let walked = self.rides.get(stop as usize).map_or(0, |r| r.walked);
                self.board_from(stop, from, stop, walked);
                for &(to, walk) in net.walks_from(stop) {
                    self.board_from(to, from.saturating_add(walk), stop, walked.saturating_add(walk));
                }
            }
        }
        Ok(())
    }

    /// Vehicles can be boarded at `stop` from `time`: if that is news, its patterns are looked along.
    fn board_from(&mut self, stop: u32, time: i32, walked: u32, on_foot: i32) {
        let s = stop as usize;
        let (Some(ready), Some(by)) = (self.ready.get_mut(s), self.walked.get_mut(s)) else { return };
        if time >= *ready {
            return;
        }
        (*ready, *by) = (time, walked);
        if let Some(w) = self.on_foot.get_mut(s) {
            *w = on_foot;
        }
        for passing in self.day.passing(stop) {
            if let Some(at) = self.position.get_mut(passing.pattern as usize) {
                if *at == NONE {
                    self.queue.push(passing.pattern);
                }
                *at = (*at).min(passing.position);
            }
        }
    }

    /// Rides a pattern from one of its stops on, changing to an earlier trip wherever one can be
    /// caught, and noting every stop reached sooner than before.
    fn along(&mut self, pattern: u32, from: usize, limit: i32, reached: &mut Vec<u32>) {
        let day = self.day;
        let Some(p) = day.patterns.get(pattern as usize) else { return };
        if let Some((headway, start, end)) = p.headway {
            return self.along_headway(pattern, from, limit, (headway, start, end), reached);
        }
        let stops = day.stops_of(p);
        let mut run: Option<(u32, Ride)> = None;
        for (i, &(stop, open)) in stops.iter().enumerate().skip(from) {
            if let Some((r, ride)) = run
                && open & 2 != 0
                && let Some(&(at, _)) = day.times_of(r).get(i)
                // Too late to matter here, but an earlier trip may still be caught further along.
                && at <= limit
            {
                self.reach(stop, at, ride, reached);
            }
            let ready = self.ready.get(stop as usize).copied().unwrap_or(NEVER);
            if open & 1 == 0 || ready == NEVER {
                continue;
            }
            let walked = self.on_foot.get(stop as usize).copied().unwrap_or(0);
            // An earlier trip than the one aboard is worth changing to, and so is boarding the same
            // one here after a shorter walk.
            let before = match run {
                None => u32::MAX,
                Some((r, ride)) => r + u32::from(walked < ride.walked),
            };
            if let Some(r) = day.next_run(p, i, ready, before) {
                let time = day.times_of(r).get(i).map_or(0, |t| t.1);
                run = Some((r, Ride { boarded: r, board_stop: stop, board_time: time, walked }));
            }
        }
        // At the end, riders may stay aboard as the vehicle goes on as another trip.
        let mut aboard = run;
        for _ in 0..MAX_RIDES {
            let Some((r, ride)) = aboard else { return };
            let Some(next) = day.trips.get(r as usize).map(|t| t.next).filter(|n| *n != NONE) else { return };
            let Some(p) = day.trips.get(next as usize).and_then(|t| day.patterns.get(t.pattern as usize)) else { return };
            let mut news = false;
            for (&(stop, open), &(at, _)) in day.stops_of(p).iter().zip(day.times_of(next)).skip(1) {
                if at > limit {
                    return;
                }
                if open & 2 != 0 {
                    news |= self.reach(stop, at, ride, reached);
                }
            }
            // Reached no sooner anywhere: nor will the trip after it.
            if !news {
                return;
            }
            aboard = Some((next, ride));
        }
    }

    /// [`Router::along`] a pattern that runs every `headway` seconds with no set times.
    fn along_headway(&mut self, pattern: u32, from: usize, limit: i32, (headway, start, end): (i32, i32, i32), reached: &mut Vec<u32>) {
        let day = self.day;
        let Some(p) = day.patterns.get(pattern as usize) else { return };
        let wait = (headway as f32 * self.net.rules.headway_wait).round() as i32;
        let times = day.times_of(p.first_trip);
        // When the vehicle aboard left the first stop.
        let mut aboard: Option<(i32, Ride)> = None;
        for (i, (&(stop, open), &(arrives, leaves))) in day.stops_of(p).iter().zip(times).enumerate().skip(from) {
            if let Some((began, ride)) = aboard
                && open & 2 != 0
                && began + arrives <= limit
            {
                self.reach(stop, began + arrives, ride, reached);
            }
            let ready = self.ready.get(stop as usize).copied().unwrap_or(NEVER);
            if open & 1 == 0 || ready == NEVER || i + 1 == times.len() {
                continue;
            }
            let began = (ready - leaves).max(start) + wait;
            if ready - leaves < end && aboard.is_none_or(|(b, _)| began < b) {
                aboard = Some((began, Ride { boarded: p.first_trip, board_stop: stop, board_time: began + leaves, walked: 0 }));
            }
        }
    }

    fn reach(&mut self, stop: u32, at: i32, ride: Ride, reached: &mut Vec<u32>) -> bool {
        let s = stop as usize;
        let (Some(best), Some(by), Some(marked)) = (self.arrive.get_mut(s), self.rides.get_mut(s), self.marked.get_mut(s)) else {
            return false;
        };
        if at >= *best {
            return false;
        }
        (*best, *by) = (at, ride);
        if !*marked {
            *marked = true;
            reached.push(stop);
        }
        true
    }

    /// When each stop was last reached aboard a vehicle ([`NEVER`] where it wasn't).
    pub fn arrivals(&self) -> &[i32] {
        &self.arrive
    }

    /// Walks on from every stop reached, and straight from `origin`, so `search` tells when any
    /// place is reached: until `limit` at the latest.
    pub fn walk_on(&self, search: &mut Search, origin: Option<&Link>, limit: i32) -> Result<()> {
        let rules = &self.net.rules;
        let mut seeds: Vec<Seed> = Vec::new();
        if let Some(link) = origin {
            seeds.push(Seed { link: *link, time: self.depart as f32, until: self.depart.saturating_add(rules.direct).min(limit) as f32 });
        }
        for (link, &at) in self.net.links.iter().zip(&self.arrive) {
            if let (Some(link), true) = (link, at < limit) {
                seeds.push(Seed { link: *link, time: at as f32, until: at.saturating_add(rules.egress).min(limit) as f32 });
            }
        }
        search.run(&self.net.walk, &seeds, rules.pace, limit as f32, false)
    }

    /// The legs that reached `stop`, from the first walk on.
    pub fn legs_to(&self, stop: u32) -> Vec<Leg> {
        let mut out = Vec::new();
        let (mut at, mut end) = (stop, self.arrive.get(stop as usize).copied().unwrap_or(NEVER));
        while end != NEVER && out.len() < 4 * MAX_RIDES {
            let Some(ride) = self.rides.get(at as usize).filter(|r| r.boarded != NONE) else { break };
            let trip = self.day.trips.get(ride.boarded as usize).map_or(NONE, |r| r.trip);
            out.push(Leg::Ride { trip, from: ride.board_stop, to: at, start: ride.board_time, end });
            let board = ride.board_stop as usize;
            let from = self.walked.get(board).copied().unwrap_or(NONE);
            let ready = self.ready.get(board).copied().unwrap_or(NEVER);
            if from == NONE {
                out.push(Leg::Walk {
                    from: NONE,
                    to: ride.board_stop,
                    start: self.depart,
                    end: ready.saturating_sub(self.net.rules.board_slack),
                });
                break;
            }
            let left = self.arrive.get(from as usize).copied().unwrap_or(NEVER);
            if from != ride.board_stop {
                out.push(Leg::Walk { from, to: ride.board_stop, start: left, end: ready.saturating_sub(self.net.rules.transfer_slack) });
            }
            (at, end) = (from, left);
        }
        out.reverse();
        out
    }
}

/// A journey from door to door.
#[derive(Clone, Debug, PartialEq)]
pub struct Journey {
    pub depart: i32,
    pub arrive: i32,
    pub legs: Vec<Leg>,
}

impl Journey {
    pub fn seconds(&self) -> i32 {
        self.arrive - self.depart
    }

    pub fn rides(&self) -> usize {
        self.legs.iter().filter(|l| matches!(l, Leg::Ride { .. })).count()
    }
}

/// The earliest arrival at `to`, leaving `from` at `depart`, within `most` seconds: `None` when
/// there is none.
pub fn journey(router: &mut Router<'_>, egress: &mut Search, from: &Link, to: &Link, depart: i32, most: i32) -> Result<Option<Journey>> {
    let net = router.net;
    let rules = net.rules;
    let limit = depart.saturating_add(most);
    // One walk outwards finds both the first stops and the way there on foot.
    let direct = rules.direct.min(most).max(rules.access) as f32;
    router.access.run(&net.walk, &[Seed { link: *from, time: 0.0, until: direct }], rules.pace, direct, false)?;
    let on_foot = router.access.at(&net.walk, to, rules.pace);
    let mut best = (on_foot <= rules.direct.min(most) as f32).then(|| (depart + on_foot.round() as i32, NONE, 0));
    let stops = router.near_stops(rules.access as f32);
    router.ride(&stops, depart, best.map_or(limit, |b| b.0))?;
    let until = rules.egress as f32;
    egress.run(&net.walk, &[Seed { link: *to, time: 0.0, until }], rules.pace, until, true)?;
    for (stop, (link, &at)) in net.links.iter().zip(&router.arrive).enumerate() {
        let (Some(link), true) = (link, at != NEVER) else { continue };
        let walk = egress.at(&net.walk, link, rules.pace);
        if walk > until {
            continue;
        }
        let walk = walk.round() as i32;
        let arrive = at.saturating_add(walk);
        if arrive <= limit && best.is_none_or(|b| arrive < b.0) {
            best = Some((arrive, stop as u32, walk));
        }
    }
    let Some((arrive, stop, walk)) = best else { return Ok(None) };
    let legs = if stop == NONE {
        vec![Leg::Walk { from: NONE, to: NONE, start: depart, end: arrive }]
    } else {
        let mut legs = router.legs_to(stop);
        legs.push(Leg::Walk { from: stop, to: NONE, start: arrive - walk, end: arrive });
        legs
    };
    Ok(Some(Journey { depart, arrive, legs }))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::date::Date;
    use crate::gtfs::tests::feed;
    use rustgis_data::osm::streets::{WALK, streets_of};

    const ROUTES: &str = "route_id,route_short_name,route_type\nR,1,3\nQ,2,3\n";
    const CALENDAR: &str =
        "service_id,monday,tuesday,wednesday,thursday,friday,saturday,sunday,start_date,end_date\nW,1,1,1,1,1,0,0,20250201,20250331\n";
    /// About 910 m apart along one straight street, except D, about 100 m past C.
    const STOPS: &str =
        "stop_id,stop_name,stop_lat,stop_lon\nA,A,35.0,-90.0\nB,B,35.0,-89.99\nC,C,35.0,-89.98\nD,D,35.0,-89.979\nE,E,35.0,-89.95\n";

    fn walk() -> Walk {
        let c = |x: f64| Coord::new(x, 35.0);
        let nodes = [(1, c(-90.01)), (2, c(-90.0)), (3, c(-89.98)), (4, c(-89.94))];
        Walk::new(&streets_of(&nodes, &[(1, &[1, 2, 3, 4], &[("highway", "residential")])], WALK).unwrap(), 1).unwrap()
    }

    pub(crate) fn network(trips: &str, times: &str, more: &[(&str, &str)], rules: Rules) -> Network {
        let mut tables = vec![
            ("agency.txt", "agency_name,agency_timezone\nT,America/Chicago\n"),
            ("stops.txt", STOPS),
            ("routes.txt", ROUTES),
            ("calendar.txt", CALENDAR),
            ("trips.txt", trips),
            ("stop_times.txt", times),
        ];
        tables.extend_from_slice(more);
        Network::new(walk(), feed(&tables).unwrap(), rules).unwrap()
    }

    fn day(net: &Network, date: &str) -> Timetable {
        Timetable::new(&net.feed, Date::parse(date).unwrap()).unwrap()
    }

    /// The journey between two longitudes on the street, leaving at `H:MM`, on Tuesday 18 February.
    fn go(net: &Network, day: &Timetable, from: f64, to: f64, at: &str) -> Option<Journey> {
        let link = |x: f64| net.link(Coord::new(x, 35.0)).unwrap();
        let (mut r, mut e) = (Router::new(net, day), Search::new(&net.walk));
        journey(&mut r, &mut e, &link(from), &link(to), crate::gtfs::parse_time(at).unwrap(), 8 * 3600).unwrap()
    }

    const TRIPS: &str = "route_id,service_id,trip_id\nR,W,t1\nR,W,t2\nQ,W,u1\nQ,W,u2\n";
    /// Route 1 from A to C at 8:10 and 8:40; route 2 from D to E at 8:22 and 8:30.
    const TIMES: &str = "trip_id,arrival_time,departure_time,stop_id,stop_sequence\n\
        t1,8:10:00,8:10:00,A,1\nt1,8:15:00,8:15:00,B,2\nt1,8:20:00,8:20:00,C,3\n\
        t2,8:40:00,8:40:00,A,1\nt2,8:45:00,8:45:00,B,2\nt2,8:50:00,8:50:00,C,3\n\
        u1,8:22:00,8:22:00,D,1\nu1,8:26:00,8:26:00,E,2\n\
        u2,8:30:00,8:30:00,D,1\nu2,8:34:00,8:34:00,E,2\n";

    #[test]
    fn a_ride_waits_for_its_vehicle_and_a_missed_one_waits_for_the_next() {
        let net = network(TRIPS, TIMES, &[], Rules::default());
        let d = day(&net, "20250218");
        assert_eq!((d.running, d.pattern_count()), (4, 2));
        let j = go(&net, &d, -90.0, -89.98, "8:00").unwrap();
        assert_eq!((j.arrive, j.rides()), (8 * 3600 + 20 * 60, 1));
        // A minute's walk short of the stop, leaving as the bus does.
        let j = go(&net, &d, -90.0, -89.98, "8:10:01").unwrap();
        assert_eq!(j.arrive, 8 * 3600 + 601 + 1373, "walking beats the next bus");
        assert_eq!(j.legs.len(), 1);
    }

    #[test]
    fn a_change_needs_its_walk_and_its_slack() {
        // 91 m on foot is 69 s; with two minutes to spare the 8:22 is missed.
        let net = network(TRIPS, TIMES, &[], Rules::default());
        let d = day(&net, "20250218");
        let j = go(&net, &d, -90.0, -89.95, "8:00").unwrap();
        assert_eq!((j.arrive, j.rides()), (8 * 3600 + 34 * 60, 2));
        assert!(
            matches!(j.legs.as_slice(), [Leg::Walk { .. }, Leg::Ride { .. }, Leg::Walk { start, end, .. }, Leg::Ride { .. }, Leg::Walk { .. }] if end - start == 69),
            "{:?}",
            j.legs
        );
        let net = network(TRIPS, TIMES, &[], Rules { transfer_slack: 50, ..Rules::default() });
        assert_eq!(go(&net, &day(&net, "20250218"), -90.0, -89.95, "8:00").unwrap().arrive, 8 * 3600 + 26 * 60);
        let one = network(TRIPS, TIMES, &[], Rules { rides: 1, direct: 60, ..Rules::default() });
        let j = go(&one, &day(&one, "20250218"), -90.0, -89.95, "8:00").unwrap();
        assert_eq!(j.rides(), 1);
    }

    #[test]
    fn trips_run_only_on_their_days_and_past_midnight() {
        let times = "trip_id,arrival_time,departure_time,stop_id,stop_sequence\nt1,24:10:00,24:10:00,A,1\nt1,24:20:00,24:20:00,E,2\n";
        let net = network("route_id,service_id,trip_id\nR,W,t1\n", times, &[], Rules::default());
        // Tuesday's last trip leaves on Wednesday; Friday's on Saturday; Sunday's doesn't run.
        for (date, runs) in [("20250219", true), ("20250222", true), ("20250224", false)] {
            let j = go(&net, &day(&net, date), -90.0, -89.95, "0:05").unwrap();
            assert_eq!(j.rides(), usize::from(runs), "{date}");
        }
        // And late in the evening the same trip is reached as the day's own.
        let j = go(&net, &day(&net, "20250218"), -90.0, -89.95, "23:50").unwrap();
        assert_eq!(j.arrive, 24 * 3600 + 20 * 60);
    }

    #[test]
    fn a_day_taken_away_by_an_exception_has_no_trips() {
        let net = network(
            TRIPS,
            TIMES,
            &[("calendar_dates.txt", "service_id,date,exception_type\nW,20250217,2\nW,20250222,1\n")],
            Rules::default(),
        );
        assert_eq!(day(&net, "20250217").running, 0);
        assert_eq!(day(&net, "20250222").running, 4);
        assert_eq!(day(&net, "20250223").running, 0);
    }

    #[test]
    fn faster_trips_that_overtake_are_still_found() {
        // The 8:05 is slow; the 8:10 passes it.
        let times = "trip_id,arrival_time,departure_time,stop_id,stop_sequence\n\
            t1,8:05:00,8:05:00,A,1\nt1,8:50:00,8:50:00,E,2\nt2,8:10:00,8:10:00,A,1\nt2,8:20:00,8:20:00,E,2\n";
        let net = network("route_id,service_id,trip_id\nR,W,t1\nR,W,t2\n", times, &[], Rules::default());
        let d = day(&net, "20250218");
        assert_eq!(d.pattern_count(), 2);
        assert_eq!(go(&net, &d, -90.0, -89.95, "8:00").unwrap().arrive, 8 * 3600 + 20 * 60);
    }

    #[test]
    fn riders_stay_aboard_as_the_vehicle_goes_on() {
        let times = "trip_id,arrival_time,departure_time,stop_id,stop_sequence\n\
            t1,8:05:00,8:05:00,A,1\nt1,8:15:00,8:15:00,C,2\nt2,8:16:00,8:16:00,C,1\nt2,8:20:00,8:20:00,E,2\n";
        let with = |block: &str| {
            let trips = format!("route_id,service_id,trip_id,block_id\nR,W,t1,7\nQ,W,t2,{block}\n");
            let net = network(&trips, times, &[], Rules::default());
            let d = day(&net, "20250218");
            go(&net, &d, -90.0, -89.95, "8:00").unwrap()
        };
        assert_eq!(with("7").arrive, 8 * 3600 + 20 * 60);
        assert!(with("8").arrive > 8 * 3600 + 20 * 60, "a minute isn't enough to change");
    }

    #[test]
    fn headways_with_and_without_set_times() {
        let times = "trip_id,arrival_time,departure_time,stop_id,stop_sequence\nt1,6:00:00,6:00:00,A,1\nt1,6:10:00,6:10:00,E,2\n";
        let trips = "route_id,service_id,trip_id\nR,W,t1\n";
        let run = |exact: &str, wait: f32, at: &str| {
            let f = format!("trip_id,start_time,end_time,headway_secs,exact_times\nt1,8:00:00,9:00:00,1200,{exact}\n");
            let net = network(trips, times, &[("frequencies.txt", &f)], Rules { headway_wait: wait, ..Rules::default() });
            let d = day(&net, "20250218");
            go(&net, &d, -90.0, -89.95, at).unwrap()
        };
        let h = |m: i32| 8 * 3600 + m * 60;
        // Exactly at 8:00, 8:20 and 8:40.
        assert_eq!(run("1", 1.0, "8:05").arrive, h(30));
        assert_eq!(run("1", 1.0, "8:41").rides(), 0);
        // Somewhere within twenty minutes.
        assert_eq!(run("0", 1.0, "8:05").arrive, h(35));
        assert_eq!(run("0", 0.5, "8:05").arrive, h(25));
        assert_eq!(run("0", 0.5, "7:30").arrive, h(20));
        assert_eq!(run("0", 1.0, "9:01").rides(), 0);
    }

    #[test]
    fn everywhere_at_once_agrees_with_one_pair_at_a_time() {
        let net = network(TRIPS, TIMES, &[], Rules::default());
        let d = day(&net, "20250218");
        let places: Vec<Option<Link>> = (0..30).map(|i| net.link(Coord::new(-90.009 + f64::from(i) * 0.0022, 35.0004))).collect();
        let at = 8 * 3600 + 300;
        let all =
            crate::access::from_each(&net, &d, &places, &places, &crate::access::Departures::at(at), 7200, |_, t| t.to_vec()).unwrap();
        let (mut r, mut e) = (Router::new(&net, &d), Search::new(&net.walk));
        for (i, from) in places.iter().enumerate() {
            for (k, to) in places.iter().enumerate() {
                let one = journey(&mut r, &mut e, &from.unwrap(), &to.unwrap(), at, 7200).unwrap().map_or(NEVER, |j| j.seconds());
                assert!((all[i][k] - one).abs() <= 1, "{i} {k}: {} {one}", all[i][k]);
            }
        }
        // The sum of what is within a time, and the median of a window.
        let sums =
            crate::access::reachable(&net, &d, &places, &places, &[2.0; 30], &crate::access::Departures::at(at), &[600, 1800]).unwrap();
        assert_eq!(sums[4][1], all[4].iter().filter(|t| **t <= 1800).count() as f64 * 2.0);
        assert!(sums[4][0] < sums[4][1]);
        let window = crate::access::Departures::window(at, 5, 0.5);
        let median = crate::access::from_each(&net, &d, &places, &places, &window, 7200, |_, t| t.to_vec()).unwrap();
        let mut five: Vec<i32> = (0..5)
            .map(|m| journey(&mut r, &mut e, &places[4].unwrap(), &places[25].unwrap(), at + m * 60, 7200).unwrap().unwrap().seconds())
            .collect();
        five.sort();
        assert!((median[4][25] - five[2]).abs() <= 1);
    }
}
