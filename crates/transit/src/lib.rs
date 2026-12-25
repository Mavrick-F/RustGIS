//! L2: door-to-door travel times by walking and public transport.
//!
//! - [`gtfs`] reads a timetable (a GTFS zip): stops, trips, calendars and their exceptions.
//! - [`walk`] is the walking network, made from an OpenStreetMap extract's streets.
//! - [`timetable`] is what runs around one day, laid out for searching.
//! - [`router`] finds the earliest arrival from a place at a time, everywhere or at given places.
//! - [`access`] counts what can be reached (jobs) from many places.
//! - [`lodes`] reads the Census Bureau's LODES workplace counts.
//!
//! It depends on `geom` and `data` only. Progress and Cancel go through
//! [`rustgis_data::progress`], threads through [`rustgis_data::threads`].
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

pub mod access;
pub mod date;
pub mod gtfs;
pub mod lodes;
mod parallel;
pub mod router;
pub mod timetable;
pub mod walk;

pub use rustgis_data::{DataError, Result};
