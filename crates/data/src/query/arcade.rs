//! `arcade('…')` and `arcade_text('…')`: an Arcade script ([`crate::arcade`]) as a value of the
//! expression language, compiled as the expression is parsed and run for each row.

use super::{Env, Expr, Fault, Func, ParseFailure, Parser};
use crate::arcade::{Codes, Context, Program, Source, compile, in_source_crs};
use crate::raster::Crs;
use crate::{Dataset, Feature, Geometry, Measure, Value};
use std::sync::Arc;

/// A compiled script against a dataset's fields.
#[derive(Clone, Debug, PartialEq)]
pub struct ArcadeCall {
    program: Program,
    codes: Option<Codes>,
    /// The field of each of the program's names, in their order.
    columns: Vec<usize>,
    /// Those it reads besides: the ones it only asks after, and its subtype's.
    others: Vec<usize>,
    /// Whether the result is wanted as the text ArcGIS writes.
    text: bool,
}

impl ArcadeCall {
    pub fn program(&self) -> &Program {
        &self.program
    }

    pub(super) fn reads_field(&self, field: usize) -> bool {
        self.program.reads_all_fields() || self.columns.contains(&field) || self.others.contains(&field)
    }

    pub(super) fn measures(&self, measure: fn(Measure) -> bool) -> bool {
        let p = &self.program;
        // `measure` picks areas alone, or any use of the shape.
        (p.uses_geodetic_area() && measure(Measure::Area)) || (p.uses_geometry() && measure(Measure::Length))
    }

    pub(super) fn value(&self, ds: &Dataset, feature: Option<&Feature>, row: usize, env: &Env) -> Result<Value, Fault> {
        let row = Row { ds, feature, row, columns: &self.columns };
        let ctx = Context { feature: Some(&row), scale: env.map_scale, codes: self.codes.as_ref(), ..Context::default() };
        let v = self.program.eval(&ctx).map_err(|_| Fault::Arcade)?;
        Ok(if self.text && !matches!(v, crate::arcade::Value::Null) { Value::Text(v.to_text()) } else { v.to_cell() })
    }
}

struct Row<'a> {
    ds: &'a Dataset,
    feature: Option<&'a Feature>,
    row: usize,
    columns: &'a [usize],
}

impl Row<'_> {
    fn at(&self, column: usize) -> Value {
        match self.feature {
            Some(f) => f.attrs.get(column).cloned().unwrap_or_default(),
            None => self.ds.features.row(self.row).and_then(|r| r.stored_value(column).map(|v| v.into_owned())).unwrap_or_default(),
        }
    }
}

impl Source for Row<'_> {
    fn field(&self, name: &str) -> Option<Value> {
        self.ds.field_index(name).map(|i| self.at(i))
    }

    fn nth(&self, i: usize, _: &str) -> Option<Value> {
        self.columns.get(i).map(|i| self.at(*i))
    }

    fn names(&self) -> Vec<String> {
        self.ds.fields.iter().map(|f| f.name.clone()).collect()
    }

    fn geometry(&self) -> Option<(Geometry, Option<Crs>)> {
        in_source_crs(
            self.ds,
            match self.feature {
                Some(f) => f.geometry.as_ref()?,
                None => self.ds.features.row(self.row)?.geometry()?,
            },
        )
    }

    fn seed(&self) -> u64 {
        self.feature.map(|f| f.id).or_else(|| self.ds.features.row(self.row).map(|r| r.id())).unwrap_or(0)
    }
}

impl Parser<'_> {
    /// The call of `f` with `args`: the script, and the coded values of the layer when the script
    /// reads them.
    pub(super) fn arcade(&self, f: Func, args: &[Expr]) -> Result<Expr, ParseFailure> {
        let name = f.spec().name;
        let texts = args.iter().map(|a| match a {
            Expr::Lit(Value::Text(t)) => Ok(t.as_str()),
            _ => Err(ParseFailure::Other(format!("{name} takes a script written as text: {name}('$feature.NAME')"))),
        });
        let texts = texts.collect::<Result<Vec<_>, _>>()?;
        let program = compile(texts.first().copied().unwrap_or("")).map_err(|e| ParseFailure::Other(e.to_string()))?;
        if let Some(g) = program.globals().next() {
            return Err(ParseFailure::Other(format!("Arcade: ${g} isn't available in an expression")));
        }
        let codes = texts.get(1).map(|t| Codes::from_json(t)).transpose()?;
        if program.uses_codes() && codes.is_none() {
            let message = format!("Arcade: the script reads coded values or subtypes, which {name} takes as its second argument");
            return Err(ParseFailure::Other(message));
        }
        let mut columns = Vec::new();
        for n in program.fields() {
            columns.push(self.ds.field_index(n).ok_or_else(|| ParseFailure::NoField(format!("no field named '{n}'")))?);
        }
        let subtype = codes.as_ref().and_then(|c| c.subtype_field.as_deref());
        let others = program.asked_fields().chain(subtype).filter_map(|n| self.ds.field_index(n)).collect();
        if program.uses_geodetic_area() {
            self.check_areas()?;
        }
        // A script that only gives a field is that field.
        if f == Func::Arcade
            && let ([column], Some(_)) = (columns.as_slice(), crate::arcade::to_sql(program.source()))
        {
            return Ok(Expr::Field(*column));
        }
        Ok(Expr::Arcade(Arc::new(ArcadeCall { program, codes, columns, others, text: f == Func::ArcadeText })))
    }
}
