//! What a zoning code allows on each parcel: which of its sides are front, side and rear, the
//! envelope its setbacks, height and step-backs leave, the floor area and units that fit, and the
//! shadow the envelope casts. Pure geometry and arithmetic on one lot at a time; the tools over
//! layers are in `tools/zoning.rs`.

pub mod atlas;
pub mod capacity;
pub mod envelope;
pub mod fabric;
pub mod frame;
pub mod grid;
pub mod lot;
pub mod parcels;
pub mod rules;
pub mod shadow;
pub mod site;
pub mod sun;
pub mod zones;
