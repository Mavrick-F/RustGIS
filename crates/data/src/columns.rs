//! How [`crate::Features`] keeps a layer's rows (#2431): split into parts of up to [`PART`] rows,
//! and in each part every field's values in a column of their own, beside the part's ids and
//! geometry. Every column of a part, and its ids and geometry, is shared (`Arc`) and copied only by
//! a change to it, so a copy of the layer (an Undo snapshot) holds only what was changed since:
//! setting one value copies one part of one column, and adding or removing a field changes no
//! part of the others.
//!
//! Rows stay dense and in order: removing rows moves the rows after them up, so a row's position
//! is what selection, labels and caches key on. A part never holds no rows.

use crate::{Feature, Geometry, Value};
use std::sync::Arc;

/// The most rows a part holds: about 100 KB per column of values, small enough that one edit copies
/// little, large enough that a layer of half a million rows is a hundred-odd parts.
pub(crate) const PART: usize = 4096;

/// Up to [`PART`] consecutive rows.
#[derive(Clone, Debug)]
pub(crate) struct Part {
    pub(crate) ids: Arc<Vec<u64>>,
    pub(crate) geoms: Arc<Vec<Option<Geometry>>>,
    /// One per field, each as long as `ids`.
    pub(crate) cols: Vec<Arc<Vec<Value>>>,
}

impl Part {
    pub(crate) fn len(&self) -> usize {
        self.ids.len()
    }

    /// Builds a part from rows, every one given `ncols` values (Null where a row has fewer).
    fn of_rows(rows: impl ExactSizeIterator<Item = Feature>, ncols: usize) -> Part {
        let n = rows.len();
        let mut ids = Vec::with_capacity(n);
        let mut geoms = Vec::with_capacity(n);
        let mut cols: Vec<Vec<Value>> = (0..ncols).map(|_| Vec::with_capacity(n)).collect();
        for f in rows {
            ids.push(f.id);
            geoms.push(f.geometry);
            let mut values = f.attrs.into_iter();
            for col in &mut cols {
                col.push(values.next().unwrap_or(Value::Null));
            }
        }
        Part::of(ids, geoms, cols)
    }

    fn of(ids: Vec<u64>, geoms: Vec<Option<Geometry>>, cols: Vec<Vec<Value>>) -> Part {
        Part { ids: Arc::new(ids), geoms: Arc::new(geoms), cols: cols.into_iter().map(Arc::new).collect() }
    }

    /// Row `i` as a [`Feature`].
    pub(crate) fn feature(&self, i: usize) -> Option<Feature> {
        Some(Feature {
            id: *self.ids.get(i)?,
            geometry: self.geoms.get(i).cloned().flatten(),
            attrs: self.cols.iter().map(|c| c.get(i).cloned().unwrap_or(Value::Null)).collect(),
        })
    }

    /// The rows of the part `keep` says yes to (by position in it), as a part, or `None` if none.
    fn kept(&self, keep: &[bool]) -> (Vec<u64>, Vec<Option<Geometry>>, Vec<Vec<Value>>) {
        let k = |i: &usize| keep.get(*i).copied().unwrap_or(true);
        let rows = || (0..self.len()).filter(k);
        let ids = rows().filter_map(|i| self.ids.get(i).copied()).collect();
        let geoms = rows().map(|i| self.geoms.get(i).cloned().flatten()).collect();
        let cols = self.cols.iter().map(|c| rows().map(|i| c.get(i).cloned().unwrap_or(Value::Null)).collect()).collect();
        (ids, geoms, cols)
    }

    /// Whether another owner (a copy of the layer) holds any of it.
    fn shared(&self) -> bool {
        Arc::strong_count(&self.ids) > 1 || Arc::strong_count(&self.geoms) > 1 || self.cols.iter().any(|c| Arc::strong_count(c) > 1)
    }

    /// Heap memory the part holds: its vectors (spare capacity included), text and geometry.
    fn bytes(&self) -> usize {
        let mut n = vec_bytes(&self.ids).saturating_add(vec_bytes(&self.geoms));
        for g in self.geoms.iter().flatten() {
            n = n.saturating_add(crate::source::chunk_memory::geometry_bytes(g));
        }
        for c in &self.cols {
            n = n.saturating_add(values_bytes(c));
        }
        n
    }
}

fn vec_bytes<T>(v: &Vec<T>) -> usize {
    v.capacity().saturating_mul(size_of::<T>())
}

/// What a column of values holds: the vector and the text in it.
pub(crate) fn values_bytes(values: &Vec<Value>) -> usize {
    values.iter().fold(vec_bytes(values), |n, v| {
        n.saturating_add(match v {
            Value::Text(s) => s.capacity(),
            _ => 0,
        })
    })
}

/// A layer's rows in parts. Cloning it copies the parts' pointers, not their rows.
#[derive(Debug)]
pub struct Table {
    /// The first row of each part, then the row count: part `p` holds rows `starts[p]..starts[p + 1]`.
    starts: Vec<usize>,
    /// Every part but the last holds [`PART`] rows, so a row's part is a division.
    uniform: bool,
    /// How many values each row has (the fields).
    ncols: usize,
    parts: Vec<Part>,
    /// The rows as features, built on the first read through the row slice tests use
    /// (`row-slice`) and dropped by any change.
    #[cfg(any(test, feature = "row-slice"))]
    rows: std::sync::OnceLock<Vec<Feature>>,
}

impl Clone for Table {
    fn clone(&self) -> Table {
        Table {
            starts: self.starts.clone(),
            uniform: self.uniform,
            ncols: self.ncols,
            parts: self.parts.clone(),
            #[cfg(any(test, feature = "row-slice"))]
            rows: Default::default(),
        }
    }
}

impl Default for Table {
    fn default() -> Table {
        Table {
            starts: vec![0],
            uniform: true,
            ncols: 0,
            parts: Vec::new(),
            #[cfg(any(test, feature = "row-slice"))]
            rows: Default::default(),
        }
    }
}

impl Table {
    /// The rows in parts, each row given as many values as the longest has (Null where it has fewer).
    pub(crate) fn from_rows(rows: Vec<Feature>) -> Table {
        let ncols = rows.iter().map(|f| f.attrs.len()).max().unwrap_or(0);
        let mut t = Table { ncols, ..Table::default() };
        let mut rows = rows.into_iter();
        loop {
            let n = rows.len().min(PART);
            if n == 0 {
                break;
            }
            t.parts.push(Part::of_rows(rows.by_ref().take(n), ncols));
        }
        t.restart();
        t
    }

    /// Sets `starts` and `uniform` from the parts, after a change to how many rows they hold.
    fn restart(&mut self) {
        self.parts.retain(|p| p.len() > 0);
        self.starts.clear();
        self.starts.reserve(self.parts.len() + 1);
        let mut at = 0usize;
        self.starts.push(0);
        for p in &self.parts {
            at = at.saturating_add(p.len());
            self.starts.push(at);
        }
        let n = self.parts.len();
        self.uniform = self.parts.iter().take(n.saturating_sub(1)).all(|p| p.len() == PART);
    }

    /// The rows as features ([`Table::rows`]).
    #[cfg(any(test, feature = "row-slice"))]
    pub(crate) fn row_slice(&self) -> &[Feature] {
        self.rows.get_or_init(|| {
            let mut v = Vec::with_capacity(self.len());
            for p in &self.parts {
                v.extend((0..p.len()).filter_map(|i| p.feature(i)));
            }
            v
        })
    }

    /// Drops the rows built for the old row slice, before a change.
    pub(crate) fn changing(&mut self) {
        #[cfg(any(test, feature = "row-slice"))]
        self.rows.take();
    }

    pub(crate) fn len(&self) -> usize {
        self.starts.last().copied().unwrap_or(0)
    }

    pub(crate) fn ncols(&self) -> usize {
        self.ncols
    }

    pub(crate) fn parts(&self) -> &[Part] {
        &self.parts
    }

    /// The part row `row` is in and where in it, if there is a row `row`.
    #[inline]
    pub(crate) fn locate(&self, row: usize) -> Option<(usize, usize)> {
        if row >= self.len() {
            return None;
        }
        if self.uniform {
            return Some((row / PART, row % PART));
        }
        let p = self.starts.partition_point(|&s| s <= row).checked_sub(1)?;
        Some((p, row.checked_sub(*self.starts.get(p)?)?))
    }

    /// The part and position of row `row`, and the part to change it in.
    fn part_mut(&mut self, row: usize) -> Option<(&mut Part, usize)> {
        let (p, i) = self.locate(row)?;
        Some((self.parts.get_mut(p)?, i))
    }

    pub(crate) fn part_of(&self, row: usize) -> Option<(&Part, usize)> {
        let (p, i) = self.locate(row)?;
        Some((self.parts.get(p)?, i))
    }

    /// The memory every part holds, each counted once.
    pub(crate) fn bytes(&self) -> usize {
        // No rows hold nothing worth counting (the row index's one entry aside).
        if self.parts.is_empty() {
            return 0;
        }
        let parts = self.parts.iter().fold(0usize, |n, p| n.saturating_add(p.bytes()));
        parts
            .saturating_add(vec_bytes(&self.starts))
            .saturating_add(vec_bytes(&self.parts))
            .saturating_add(self.parts.iter().fold(0usize, |n, p| n.saturating_add(vec_bytes(&p.cols))))
    }

    /// Each piece of storage the parts hold, for counting shared ones once.
    pub(crate) fn pieces(&self) -> impl Iterator<Item = crate::Piece> + '_ {
        self.parts
            .iter()
            .flat_map(|p| [crate::Piece::of(&p.ids), crate::Piece::of(&p.geoms)].into_iter().chain(p.cols.iter().map(crate::Piece::of)))
    }

    /// Appends a row, giving it `ncols` values; more add columns of Null to the other rows.
    pub(crate) fn push(&mut self, f: Feature, copy: &mut dyn FnMut(usize)) {
        if f.attrs.len() > self.ncols {
            self.add_columns(f.attrs.len() - self.ncols, &Value::Null);
        }
        let ncols = self.ncols;
        match self.parts.last_mut().filter(|p| p.len() < PART) {
            Some(p) => {
                let Feature { id, geometry, attrs } = f;
                make_mut(&mut p.ids, copy).push(id);
                make_mut(&mut p.geoms, copy).push(geometry);
                let mut values = attrs.into_iter();
                for c in &mut p.cols {
                    make_mut(c, copy).push(values.next().unwrap_or(Value::Null));
                }
                if let Some(end) = self.starts.last_mut() {
                    *end = end.saturating_add(1);
                }
            }
            None => {
                // It grows as a vector does, so a small layer holds little spare room.
                self.parts.push(Part::of_rows(std::iter::once(f), ncols));
                let end = self.len().saturating_add(1);
                self.starts.push(end);
                // A new part after a full one keeps the division right.
                self.uniform = self.uniform && self.parts.iter().rev().nth(1).is_none_or(|p| p.len() == PART);
            }
        }
    }

    /// Appends `rows` in order: the last part filled up first, then whole new parts built at
    /// their size, so appending a reader's chunks leaves no spare room but the last part's.
    pub(crate) fn extend(&mut self, rows: Vec<Feature>, copy: &mut dyn FnMut(usize)) {
        let mut rows = rows.into_iter();
        while self.parts.last().is_some_and(|p| p.len() < PART) {
            let Some(f) = rows.next() else { return };
            self.push(f, copy);
        }
        let width = rows.as_slice().iter().map(|f| f.attrs.len()).max().unwrap_or(0);
        if width > self.ncols {
            self.add_columns(width - self.ncols, &Value::Null);
        }
        let ncols = self.ncols;
        loop {
            let n = rows.len().min(PART);
            if n == 0 {
                break;
            }
            self.parts.push(Part::of_rows(rows.by_ref().take(n), ncols));
        }
        self.restart();
    }

    pub(crate) fn set_value(&mut self, row: usize, field: usize, value: Value, copy: &mut dyn FnMut(usize)) -> Option<Value> {
        let (p, i) = self.part_mut(row)?;
        let col = p.cols.get_mut(field)?;
        col.get(i)?;
        make_mut(col, copy).get_mut(i).map(|cell| std::mem::replace(cell, value))
    }

    pub(crate) fn set_geometry(&mut self, row: usize, geometry: Option<Geometry>, copy: &mut dyn FnMut(usize)) -> Option<Option<Geometry>> {
        let (p, i) = self.part_mut(row)?;
        p.geoms.get(i)?;
        make_mut(&mut p.geoms, copy).get_mut(i).map(|g| std::mem::replace(g, geometry))
    }

    pub(crate) fn set_id(&mut self, row: usize, id: u64, copy: &mut dyn FnMut(usize)) -> Option<u64> {
        let (p, i) = self.part_mut(row)?;
        p.ids.get(i)?;
        make_mut(&mut p.ids, copy).get_mut(i).map(|v| std::mem::replace(v, id))
    }

    /// Adds `n` columns holding `value` in every row: new columns, nothing copied.
    pub(crate) fn add_columns(&mut self, n: usize, value: &Value) {
        for p in &mut self.parts {
            let len = p.len();
            p.cols.extend((0..n).map(|_| Arc::new(vec![value.clone(); len])));
        }
        self.ncols = self.ncols.saturating_add(n);
    }

    /// Builds `n` columns holding `value` in every row, calling `step` before each row (for
    /// progress and Cancel), without changing the table: [`Table::install_columns`] adds them.
    pub(crate) fn build_columns<E>(
        &self,
        n: usize,
        value: &Value,
        step: &mut dyn FnMut() -> Result<(), E>,
    ) -> Result<Vec<Vec<Arc<Vec<Value>>>>, E> {
        let mut built = Vec::with_capacity(self.parts.len());
        for p in &self.parts {
            let len = p.len();
            let mut cols: Vec<Vec<Value>> = (0..n).map(|_| Vec::with_capacity(len)).collect();
            for _ in 0..len {
                step()?;
                for c in &mut cols {
                    c.push(value.clone());
                }
            }
            built.push(cols.into_iter().map(Arc::new).collect());
        }
        Ok(built)
    }

    /// Adds the columns [`Table::build_columns`] built for these parts.
    pub(crate) fn install_columns(&mut self, built: Vec<Vec<Arc<Vec<Value>>>>) {
        let n = built.first().map_or(0, Vec::len);
        if built.len() != self.parts.len() {
            return;
        }
        for (p, cols) in self.parts.iter_mut().zip(built) {
            p.cols.extend(cols);
        }
        self.ncols = self.ncols.saturating_add(n);
    }

    /// The same rows' values (their columns shared, not copied) with `geometry`, one per row in
    /// order, and ids numbered from 1; `None` when there isn't one geometry per row.
    pub(crate) fn with_geometry(&self, geometry: Vec<Option<Geometry>>) -> Option<Table> {
        if geometry.len() != self.len() {
            return None;
        }
        let mut geometry = geometry.into_iter();
        let mut id = 0u64;
        let parts = self
            .parts
            .iter()
            .map(|p| {
                let n = p.len();
                let ids = (0..n)
                    .map(|_| {
                        id = id.saturating_add(1);
                        id
                    })
                    .collect();
                Part { ids: Arc::new(ids), geoms: Arc::new(geometry.by_ref().take(n).collect()), cols: p.cols.clone() }
            })
            .collect();
        Some(Table { starts: self.starts.clone(), uniform: self.uniform, ncols: self.ncols, parts, ..Table::default() })
    }

    /// Adds one column holding `values` in row order; `values` must have one per row.
    pub(crate) fn push_column(&mut self, values: Vec<Value>) -> Result<(), Vec<Value>> {
        if values.len() != self.len() {
            return Err(values);
        }
        let mut it = values.into_iter();
        for p in &mut self.parts {
            let n = p.len();
            p.cols.push(Arc::new(it.by_ref().take(n).collect()));
        }
        self.ncols = self.ncols.saturating_add(1);
        Ok(())
    }

    pub(crate) fn remove_column(&mut self, field: usize) -> bool {
        if field >= self.ncols {
            return false;
        }
        for p in &mut self.parts {
            if field < p.cols.len() {
                p.cols.remove(field);
            }
        }
        self.ncols -= 1;
        true
    }

    /// Replaces column `field` with `values`, one per row, returning the old values when `keep`.
    pub(crate) fn replace_column(&mut self, field: usize, values: Vec<Value>, keep: bool) -> Result<Vec<Value>, Vec<Value>> {
        if values.len() != self.len() || field >= self.ncols {
            return Err(values);
        }
        let mut old = Vec::with_capacity(if keep { values.len() } else { 0 });
        let mut it = values.into_iter();
        for p in &mut self.parts {
            let n = p.len();
            let new = Arc::new(it.by_ref().take(n).collect::<Vec<_>>());
            if let Some(c) = p.cols.get_mut(field) {
                let was = std::mem::replace(c, new);
                if !keep {
                    continue;
                }
                // The old part's values move out when nothing else holds them.
                match Arc::try_unwrap(was) {
                    Ok(v) => old.extend(v),
                    Err(shared) => old.extend(shared.iter().cloned()),
                }
            }
        }
        Ok(old)
    }

    /// Removes row `row`, moving the rows after it up.
    pub(crate) fn remove_row(&mut self, row: usize, copy: &mut dyn FnMut(usize)) -> Option<Feature> {
        let (p, i) = self.locate(row)?;
        let part = self.parts.get_mut(p)?;
        let f = part.feature(i)?;
        if part.len() == 1 {
            self.parts.remove(p);
        } else {
            make_mut(&mut part.ids, copy).remove(i);
            make_mut(&mut part.geoms, copy).remove(i);
            for c in &mut part.cols {
                make_mut(c, copy).remove(i);
            }
        }
        self.restart();
        Some(f)
    }

    /// Keeps the rows `keep` (one per row) says yes to. Parts that lose rows are rebuilt, and runs of
    /// them packed into full parts again, so deletes leave neither holes nor a trail of tiny parts;
    /// parts that keep every row stay shared.
    pub(crate) fn retain(&mut self, keep: &[bool], copy: &mut dyn FnMut(usize)) {
        let parts = std::mem::take(&mut self.parts);
        let mut out: Vec<Part> = Vec::with_capacity(parts.len());
        // Kept rows of the changed parts in a row, not yet made into parts.
        let mut run: Option<(Vec<u64>, Vec<Option<Geometry>>, Vec<Vec<Value>>)> = None;
        let ncols = self.ncols;
        let flush = |run: &mut Option<(Vec<u64>, Vec<Option<Geometry>>, Vec<Vec<Value>>)>, out: &mut Vec<Part>| {
            if let Some((ids, geoms, cols)) = run.take() {
                let mut ids = ids.into_iter();
                let mut geoms = geoms.into_iter();
                let mut cols: Vec<_> = cols.into_iter().map(Vec::into_iter).collect();
                loop {
                    let n = ids.len().min(PART);
                    if n == 0 {
                        break;
                    }
                    out.push(Part::of(
                        ids.by_ref().take(n).collect(),
                        geoms.by_ref().take(n).collect(),
                        cols.iter_mut().map(|c| c.by_ref().take(n).collect()).collect(),
                    ));
                }
            }
        };
        let mut row = 0usize;
        for p in parts {
            let n = p.len();
            let k = keep.get(row..row.saturating_add(n)).unwrap_or(&[]);
            row = row.saturating_add(n);
            if k.iter().all(|k| *k) {
                flush(&mut run, &mut out);
                out.push(p);
                continue;
            }
            // The kept rows are copied: what that copies of a part another owner holds counts.
            if p.shared() {
                copy(p.bytes());
            }
            let (ids, geoms, cols) = p.kept(k);
            let r = run.get_or_insert_with(|| (Vec::new(), Vec::new(), (0..ncols).map(|_| Vec::new()).collect()));
            r.0.extend(ids);
            r.1.extend(geoms);
            for (dst, src) in r.2.iter_mut().zip(cols) {
                dst.extend(src);
            }
        }
        flush(&mut run, &mut out);
        self.parts = out;
        self.restart();
    }

    pub(crate) fn truncate(&mut self, len: usize, copy: &mut dyn FnMut(usize)) {
        if len >= self.len() {
            return;
        }
        if let Some((p, i)) = self.locate(len) {
            self.parts.truncate(p.saturating_add(1));
            if let Some(part) = self.parts.get_mut(p) {
                make_mut(&mut part.ids, copy).truncate(i);
                make_mut(&mut part.geoms, copy).truncate(i);
                for c in &mut part.cols {
                    make_mut(c, copy).truncate(i);
                }
            }
        }
        self.restart();
    }

    /// Every row's id and geometry as a feature without values, the geometry moved out (copied
    /// out of parts another owner holds); [`Table::put_geometry`] puts it back.
    pub(crate) fn take_geometry(&mut self, copy: &mut dyn FnMut(usize)) -> Vec<Feature> {
        let mut out = Vec::with_capacity(self.len());
        for p in &mut self.parts {
            let ids = &p.ids;
            let geoms = make_mut(&mut p.geoms, copy);
            out.extend(ids.iter().zip(geoms.iter_mut()).map(|(id, g)| Feature { id: *id, geometry: g.take(), attrs: Vec::new() }));
        }
        out
    }

    /// Puts back the geometry [`Table::take_geometry`] took, row by row, and the ids with it.
    pub(crate) fn put_geometry(&mut self, rows: Vec<Feature>) {
        let mut rows = rows.into_iter();
        for p in &mut self.parts {
            let n = p.len();
            let mut ids = Vec::with_capacity(n);
            let geoms = Arc::make_mut(&mut p.geoms);
            for g in geoms.iter_mut() {
                let Some(f) = rows.next() else { return };
                ids.push(f.id);
                *g = f.geometry;
            }
            if ids.as_slice() != p.ids.as_slice() {
                ids.resize(n, 0);
                p.ids = Arc::new(ids);
            }
        }
    }

    /// Calls `f` on field `field`'s value in each row, in order, to change it in place, copying
    /// the parts of the column another owner holds first.
    pub(crate) fn each_value_mut<E>(
        &mut self,
        field: usize,
        copy: &mut dyn FnMut(usize),
        mut f: impl FnMut(usize, &mut Value) -> Result<(), E>,
    ) -> Result<(), E> {
        let mut row = 0usize;
        for p in &mut self.parts {
            let Some(c) = p.cols.get_mut(field) else { return Ok(()) };
            for v in make_mut(c, copy).iter_mut() {
                f(row, v)?;
                row += 1;
            }
        }
        Ok(())
    }

    /// The rows as features, moving them out of parts nothing else holds.
    pub(crate) fn into_rows(self) -> Vec<Feature> {
        let mut out = Vec::with_capacity(self.len());
        for p in self.parts {
            let ids = Arc::unwrap_or_clone(p.ids);
            let geoms = Arc::unwrap_or_clone(p.geoms);
            let mut cols: Vec<std::vec::IntoIter<Value>> = p.cols.into_iter().map(|c| Arc::unwrap_or_clone(c).into_iter()).collect();
            for (id, geometry) in ids.into_iter().zip(geoms) {
                out.push(Feature { id, geometry, attrs: cols.iter_mut().map(|c| c.next().unwrap_or(Value::Null)).collect() });
            }
        }
        out
    }
}

/// `Arc::make_mut`, telling `copy` the size of what it copies first when another owner shares it.
fn make_mut<'a, T: Clone>(v: &'a mut Arc<Vec<T>>, copy: &mut dyn FnMut(usize)) -> &'a mut Vec<T>
where
    Vec<T>: Measured,
{
    if Arc::strong_count(v) > 1 {
        copy(v.measured());
    }
    Arc::make_mut(v)
}

/// The memory a part's vector holds, for telling what a copy costs.
pub(crate) trait Measured {
    fn measured(&self) -> usize;
}

impl Measured for Vec<u64> {
    fn measured(&self) -> usize {
        vec_bytes(self)
    }
}

impl Measured for Vec<Value> {
    fn measured(&self) -> usize {
        values_bytes(self)
    }
}

impl Measured for Vec<Option<Geometry>> {
    fn measured(&self) -> usize {
        self.iter().flatten().fold(vec_bytes(self), |n, g| n.saturating_add(crate::source::chunk_memory::geometry_bytes(g)))
    }
}

/// The rows of a [`Table`] in order, each a position in its part.
#[derive(Clone)]
pub(crate) struct Rows<'a> {
    parts: &'a [Part],
    /// The next row from the front: its part and place in it.
    front: (usize, usize),
    /// One past the next row from the back.
    back: (usize, usize),
    left: usize,
}

impl<'a> Rows<'a> {
    pub(crate) fn new(t: &'a Table) -> Rows<'a> {
        let last = t.parts.len().saturating_sub(1);
        let back = (last, t.parts.last().map_or(0, Part::len));
        Rows { parts: &t.parts, front: (0, 0), back, left: t.len() }
    }
}

impl<'a> Iterator for Rows<'a> {
    type Item = (&'a Part, usize);

    #[inline]
    fn next(&mut self) -> Option<(&'a Part, usize)> {
        if self.left == 0 {
            return None;
        }
        let (p, i) = self.front;
        let part = self.parts.get(p)?;
        self.left -= 1;
        self.front = if i + 1 >= part.len() { (p + 1, 0) } else { (p, i + 1) };
        Some((part, i))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.left, Some(self.left))
    }
}

impl DoubleEndedIterator for Rows<'_> {
    fn next_back(&mut self) -> Option<Self::Item> {
        if self.left == 0 {
            return None;
        }
        let (mut p, mut i) = self.back;
        if i == 0 {
            p = p.checked_sub(1)?;
            i = self.parts.get(p)?.len();
        }
        i -= 1;
        self.back = (p, i);
        self.left -= 1;
        Some((self.parts.get(p)?, i))
    }
}

impl ExactSizeIterator for Rows<'_> {}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(n: usize) -> Vec<Feature> {
        (0..n)
            .map(|i| Feature { id: i as u64 + 1, geometry: None, attrs: vec![Value::Int(i as i64), Value::Text(format!("r{i}"))] })
            .collect()
    }

    #[test]
    fn rows_cross_parts_both_ways() {
        let t = Table::from_rows(rows(PART * 2 + 5));
        assert_eq!(t.parts().len(), 3);
        assert!(t.uniform);
        let ids: Vec<u64> = Rows::new(&t).filter_map(|(p, i)| p.ids.get(i).copied()).collect();
        assert_eq!(ids, (1..=(PART as u64 * 2 + 5)).collect::<Vec<_>>());
        let back: Vec<u64> = Rows::new(&t).rev().filter_map(|(p, i)| p.ids.get(i).copied()).collect();
        assert_eq!(back.first(), Some(&(PART as u64 * 2 + 5)));
        assert_eq!(back.len(), PART * 2 + 5);
        let mut both = Rows::new(&t);
        assert_eq!(both.len(), PART * 2 + 5);
        both.next();
        both.next_back();
        assert_eq!(both.len(), PART * 2 + 3);
    }

    #[test]
    fn deletes_repack_changed_parts_and_keep_the_rest_shared() {
        let mut t = Table::from_rows(rows(PART * 3));
        let before = t.clone();
        // Drop every other row of the first two parts.
        let keep: Vec<bool> = (0..PART * 3).map(|r| r >= PART * 2 || r % 2 == 0).collect();
        let mut copied = 0;
        t.retain(&keep, &mut |b| copied += b);
        assert_eq!(t.len(), PART * 2);
        assert_eq!(t.parts().len(), 2);
        assert!(t.uniform);
        assert!(copied > 0);
        assert!(Arc::ptr_eq(&t.parts()[1].cols[0], &before.parts()[2].cols[0]));
        assert_eq!(t.locate(PART), Some((1, 0)));
        assert_eq!(t.part_of(1).and_then(|(p, i)| p.ids.get(i).copied()), Some(3));
    }

    #[test]
    fn a_short_part_in_the_middle_is_found_by_search() {
        let mut t = Table::from_rows(rows(PART * 2 + 3));
        t.remove_row(10, &mut |_| {});
        assert!(!t.uniform);
        assert_eq!(t.locate(PART - 1), Some((1, 0)));
        assert_eq!(t.locate(PART * 2 + 1), Some((2, 2)));
        assert_eq!(t.locate(PART * 2 + 2), None);
    }
}
