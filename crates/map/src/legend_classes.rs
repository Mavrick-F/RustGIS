//! The Unique Values classes a layer's legend found among its kept rows, kept until something
//! they were found from changes, so a legend shown on every frame (the Layers pane's) doesn't walk
//! every row on every frame. Kept without the rows themselves.

use std::sync::{Arc, Mutex, Weak};

use rustgis_data::query::Env;
use rustgis_data::raster::Crs;
use rustgis_data::{Dataset, Field, GeometryType};

use crate::symbology::{Renderer, UsedClasses};

/// Everything [`Renderer::used_classes`] reads, as it was when they were found: compared by
/// value, but for the rows, compared by identity, which any change to a row's value or geometry,
/// or to which rows there are, replaces ([`rustgis_data::Features::allocation_key`]).
#[derive(Debug)]
struct Found {
    rows: Weak<rustgis_data::Table>,
    field: String,
    expression: Option<String>,
    /// The values the classes stand for, in order: the walk gives each row the first that matches.
    values: Vec<String>,
    fields: Vec<Field>,
    /// An expression reads these too (the units of `$area`, the place of a row).
    crs: Option<Crs>,
    held_in: Crs,
    geometry_type: GeometryType,
    windowed: bool,
    /// The kept rows, one entry a row (none: every row), as given: a byte a row.
    kept: Vec<bool>,
    /// The scale and page, which only an expression reads.
    env: Option<Env>,
    used: UsedClasses,
}

impl Found {
    /// Its classes, if they were found from these inputs.
    fn of(&self, renderer: &Renderer, ds: &Dataset, kept: &[bool], env: &Env) -> Option<&UsedClasses> {
        let Renderer::Unique { field, expression, classes, .. } = renderer else { return None };
        let same = self.rows.ptr_eq(&ds.features.allocation_key())
            && self.field == *field
            && self.expression == *expression
            && self.values.len() == classes.len()
            && self.values.iter().zip(classes).all(|(a, (b, _))| a == b)
            && self.fields == ds.fields
            && self.crs == ds.crs
            && self.held_in == ds.held_in
            && self.geometry_type == ds.geometry_type
            && self.windowed == ds.windowed
            && self.kept == kept
            && self.env.as_ref() == expression.as_ref().map(|_| env);
        same.then_some(&self.used)
    }
}

#[cfg(test)]
thread_local! {
    /// How many times this thread walked a layer's rows for its classes, for the tests.
    pub(crate) static WALKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Shared by a layer's copies, which hold the same rows until one of them changes.
#[derive(Clone, Debug, Default)]
pub(super) struct Cache(Arc<Mutex<Option<Found>>>);

impl Cache {
    /// [`Renderer::used_classes`] of `ds`'s `kept` rows, found again only when something it reads
    /// has changed since they were last found.
    pub(super) fn used(&self, renderer: &Renderer, ds: &Dataset, kept: &[bool], env: &Env) -> UsedClasses {
        let Renderer::Unique { field, expression, classes, .. } = renderer else { return renderer.used_classes(ds, kept, env.clone()) };
        // The memo is disposable; a poisoned lock leaves the rows as they were.
        if let Some(used) = self.0.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|f| f.of(renderer, ds, kept, env)) {
            return used.clone();
        }
        #[cfg(test)]
        WALKS.with(|w| w.set(w.get() + 1));
        // Walked without the lock: a copy drawing on another thread (a layout's legend) never
        // waits for this one, nor this one for it.
        let used = renderer.used_classes(ds, kept, env.clone());
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = Some(Found {
            rows: ds.features.allocation_key(),
            field: field.clone(),
            expression: expression.clone(),
            values: classes.iter().map(|(v, _)| v.clone()).collect(),
            fields: ds.fields.clone(),
            crs: ds.crs,
            held_in: ds.held_in,
            geometry_type: ds.geometry_type,
            windowed: ds.windowed,
            kept: kept.to_vec(),
            env: expression.as_ref().map(|_| env.clone()),
            used: used.clone(),
        });
        used
    }
}
