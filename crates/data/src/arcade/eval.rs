//! Runs a program: statements, operators and what values are to one another. The functions are in
//! [`super::funcs`].

use super::catalog::F;
use super::parse::{Access, Expr, Kind, Op, Parsed, Sign, Slot, Stmt};
use super::shape::{self, Shape};
use super::value::{Moment, Set, Val, Value, time_text};
use super::{Context, ErrorKind, EvalError, format};
use crate::date::DateTime;
use crate::raster::Crs;
use crate::{Dataset, Geometry};
use rustgis_geom::Coord;
use std::rc::Rc;
use std::sync::Arc;

/// Calls of the script's functions inside one another, as Esri limits them.
const MAX_CALLS: usize = 64;
/// Expressions inside one another, across those calls.
const MAX_EVALS: usize = 400;
/// Arrays and dictionaries inside one another in what a script gives or writes as text.
const MAX_NESTED: usize = 32;

pub(super) type Res<T> = Result<T, Box<EvalError>>;

/// An error, its line filled in by the statement it stops.
pub(super) fn stop<T>(kind: ErrorKind, message: impl Into<String>) -> Res<T> {
    Err(Box::new(EvalError { kind, line: 0, message: message.into() }))
}

/// A value a function or operator doesn't take.
pub(super) fn wrong<T>(message: impl Into<String>) -> Res<T> {
    stop(ErrorKind::Value, message)
}

/// How a statement ends.
enum Flow {
    /// On to the next, with the value it gave.
    On(Val),
    Return(Val),
    Break,
    Continue,
}

/// A feature a script made or read from a table.
#[derive(Clone, Debug)]
pub(super) struct Made {
    /// The dictionary of its attributes.
    pub attributes: usize,
    pub shape: Option<Rc<Shape>>,
}

pub(super) type Items = Vec<(Arc<str>, Val)>;

pub(super) struct Interp<'a> {
    pub prog: &'a Parsed,
    pub ctx: &'a Context<'a>,
    globals: Vec<Option<Val>>,
    /// The variables of the functions being called, the innermost last from `base`.
    stack: Vec<Option<Val>>,
    base: usize,
    /// The script's function being run.
    current: Option<usize>,
    pub arrays: Vec<Vec<Val>>,
    pub dicts: Vec<Items>,
    pub made: Vec<Made>,
    steps: u32,
    memory: usize,
    calls: usize,
    depth: usize,
    /// The feature's shape, once it was asked for.
    shape: Option<Option<Rc<Shape>>>,
    pub random: u64,
}

/// How many steps go between two looks at Cancel: well under a millisecond of most scripts.
const LOOK: u32 = 1 << 12;

thread_local! {
    /// See [`super::steps_taken`].
    pub(super) static TAKEN: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

pub(super) fn look() -> Res<()> {
    if super::stopped() { stop(ErrorKind::Cancelled, "cancelled") } else { Ok(()) }
}

pub(super) fn run(prog: &Parsed, ctx: &Context<'_>) -> Res<Value> {
    look()?;
    let mut i = Interp {
        prog,
        ctx,
        globals: vec![None; prog.names.len()],
        stack: Vec::new(),
        base: 0,
        current: None,
        arrays: Vec::new(),
        dicts: Vec::new(),
        made: Vec::new(),
        steps: ctx.limits.steps,
        memory: ctx.limits.memory,
        calls: 0,
        depth: 0,
        shape: None,
        random: ctx.feature.map_or(0, |f| f.seed()),
    };
    let given = i.block(&prog.body).and_then(|flow| {
        let out = match flow {
            Flow::On(v) | Flow::Return(v) => v,
            Flow::Break | Flow::Continue => Val::Null,
        };
        i.export(&out, 0).map_err(|mut e| {
            if e.line == 0 {
                e.line = prog.body.last().map_or(1, |s| s.line);
            }
            e
        })
    });
    let taken = u64::from(ctx.limits.steps.saturating_sub(i.steps)) + 1;
    TAKEN.with(|t| t.set(t.get().saturating_add(taken)));
    given
}

impl<'a> Interp<'a> {
    /// Takes `n` steps from what the script may take.
    pub fn spend(&mut self, n: usize) -> Res<()> {
        match u32::try_from(n).ok().and_then(|n| self.steps.checked_sub(n)) {
            Some(left) => {
                let due = left / LOOK != self.steps / LOOK;
                self.steps = left;
                if due { look() } else { Ok(()) }
            }
            None => stop(ErrorKind::Limit, "the script runs too long"),
        }
    }

    /// Takes `n` bytes, or as many for an item, from what it may make.
    pub fn hold(&mut self, n: usize) -> Res<()> {
        match self.memory.checked_sub(n) {
            Some(left) => {
                self.memory = left;
                Ok(())
            }
            None => stop(ErrorKind::Limit, "the script makes too much"),
        }
    }

    pub fn new_text(&mut self, s: String) -> Res<Val> {
        if s.len() > self.ctx.limits.text {
            return stop(ErrorKind::Limit, "a text is too long");
        }
        self.hold(s.len())?;
        Ok(Val::text(s))
    }

    pub fn new_array(&mut self, items: Vec<Val>) -> Res<Val> {
        self.spend(items.len() / 8)?;
        self.hold((items.len() + 1) * 32)?;
        self.arrays.push(items);
        Ok(Val::Array(self.arrays.len() - 1))
    }

    pub fn new_dict(&mut self, items: Items) -> Res<Val> {
        self.hold((items.len() + 1) * 48)?;
        self.dicts.push(items);
        Ok(Val::Dict(self.dicts.len() - 1))
    }

    pub fn new_shape(&mut self, s: Shape) -> Res<Val> {
        let n = s.geom.coord_count();
        self.spend(n / 8)?;
        self.hold(n * 16)?;
        Ok(Val::Shape(Rc::new(s)))
    }

    /// The items of an array, copied so that a function called with one may change it.
    pub fn items(&mut self, i: usize) -> Res<Vec<Val>> {
        let n = self.arrays.get(i).map_or(0, Vec::len);
        self.spend(n / 8 + 1)?;
        Ok(self.arrays.get(i).cloned().unwrap_or_default())
    }

    // Statements.

    fn block(&mut self, body: &'a [Stmt]) -> Res<Flow> {
        let mut last = Val::Null;
        for s in body {
            let done = self.spend(1).and_then(|()| self.statement(s));
            match done {
                Ok(Flow::On(v)) => last = v,
                Ok(end) => return Ok(end),
                Err(mut e) => {
                    if e.line == 0 {
                        e.line = s.line;
                    }
                    return Err(e);
                }
            }
        }
        Ok(Flow::On(last))
    }

    fn statement(&mut self, s: &'a Stmt) -> Res<Flow> {
        match &s.kind {
            Kind::Expr(e) => {
                let v = self.eval(e)?;
                // An assignment gives nothing for the script to end with.
                Ok(Flow::On(if matches!(e, Expr::Assign(..)) { Val::Null } else { v }))
            }
            Kind::Var(list) => {
                for (slot, value) in list {
                    let v = match value {
                        Some(e) => self.eval(e)?,
                        None => Val::Null,
                    };
                    self.set(*slot, v)?;
                }
                Ok(Flow::On(Val::Null))
            }
            Kind::If(arms, otherwise) => {
                for (test, body) in arms {
                    if self.test(test)? {
                        return self.block(body);
                    }
                }
                self.block(otherwise)
            }
            Kind::Block(body) => self.block(body),
            Kind::Return(e) => Ok(Flow::Return(match e {
                Some(e) => self.eval(e)?,
                None => Val::Null,
            })),
            Kind::Break => Ok(Flow::Break),
            Kind::Continue => Ok(Flow::Continue),
            Kind::While(test, body) => {
                while self.test(test)? {
                    if let Some(end) = self.turn(body)? {
                        return Ok(end);
                    }
                }
                Ok(Flow::On(Val::Null))
            }
            Kind::For { init, test, step, body } => {
                if let Some(s) = init {
                    self.statement(s)?;
                }
                loop {
                    if let Some(t) = test
                        && !self.test(t)?
                    {
                        break;
                    }
                    if let Some(end) = self.turn(body)? {
                        return Ok(end);
                    }
                    if let Some(e) = step {
                        self.eval(e)?;
                    }
                }
                Ok(Flow::On(Val::Null))
            }
            Kind::ForIn { slot, of, over, body } => self.for_in(*slot, *of, over, body),
        }
    }

    /// One turn of a loop: what ends the loop, `Flow::On` when that is a `break`.
    fn turn(&mut self, body: &'a [Stmt]) -> Res<Option<Flow>> {
        self.spend(1)?;
        Ok(match self.block(body)? {
            Flow::On(_) | Flow::Continue => None,
            Flow::Break => Some(Flow::On(Val::Null)),
            end @ Flow::Return(_) => Some(end),
        })
    }

    fn for_in(&mut self, slot: Slot, of: bool, over: &'a Expr, body: &'a [Stmt]) -> Res<Flow> {
        let over = self.eval(over)?;
        let names = match (&over, self.ctx.feature) {
            (Val::Row, Some(f)) => f.names(),
            _ => Vec::new(),
        };
        let mut at = 0;
        loop {
            // The next item, looked up as the loop reaches it: the body may add to what it goes over.
            let next = match &over {
                Val::Null => None,
                Val::Array(i) => match self.arrays.get(*i).and_then(|a| a.get(at)) {
                    None => None,
                    Some(v) if of => Some(v.clone()),
                    Some(_) => Some(Val::Num(at as f64)),
                },
                Val::Dict(i) => match self.dicts.get(*i).and_then(|d| d.get(at)) {
                    None => None,
                    Some((_, v)) if of => Some(v.clone()),
                    Some((k, _)) => Some(Val::Text(k.clone())),
                },
                Val::Feature(i) => {
                    let item = self.made.get(*i).and_then(|f| self.dicts.get(f.attributes)).and_then(|d| d.get(at));
                    item.map(|(k, v)| if of { v.clone() } else { Val::Text(k.clone()) })
                }
                Val::Row => match names.get(at) {
                    Some(n) if of => Some(self.row_field(n)?),
                    n => n.map(|n| Val::text(n.as_str())),
                },
                Val::Set(s) => match s.rows.get(at) {
                    Some(row) => {
                        let (ds, row) = (s.ds.clone(), *row);
                        Some(self.feature_of(&ds, row)?)
                    }
                    None => None,
                },
                v => return wrong(format!("a for loop can't go over a {}", v.type_name())),
            };
            let Some(v) = next else { return Ok(Flow::On(Val::Null)) };
            self.set(slot, v)?;
            if let Some(end) = self.turn(body)? {
                return Ok(end);
            }
            at += 1;
        }
    }

    fn set(&mut self, slot: Slot, v: Val) -> Res<()> {
        let place = match slot {
            Slot::Global(i) => self.globals.get_mut(i),
            Slot::Local(i) => self.stack.get_mut(self.base + i),
        };
        if let Some(p) = place {
            *p = Some(v);
        }
        Ok(())
    }

    fn var(&self, slot: Slot) -> Option<Val> {
        match slot {
            Slot::Global(i) => self.globals.get(i),
            Slot::Local(i) => self.stack.get(self.base + i),
        }
        .cloned()
        .flatten()
    }

    /// The value of the variable `name` where the script is.
    pub fn named_var(&self, name: &str) -> Option<Val> {
        let name = name.to_lowercase();
        let within = self.current.and_then(|f| self.prog.functions.get(f));
        let local = within.and_then(|f| f.locals.iter().position(|n| *n == name)).map(Slot::Local);
        let slot = local.or_else(|| self.prog.names.iter().position(|n| *n == name).map(Slot::Global))?;
        self.var(slot)
    }

    /// Whether a condition holds: Arcade takes true and false alone.
    fn test(&mut self, e: &'a Expr) -> Res<bool> {
        let v = self.eval(e)?;
        self.truth(&v)
    }

    pub fn truth(&self, v: &Val) -> Res<bool> {
        match v {
            Val::Bool(b) => Ok(*b),
            v => wrong(format!("a condition must be true or false, not a {}", v.type_name())),
        }
    }

    // Expressions.

    pub fn eval(&mut self, e: &'a Expr) -> Res<Val> {
        self.spend(1)?;
        match e {
            Expr::Null => return Ok(Val::Null),
            Expr::Bool(b) => return Ok(Val::Bool(*b)),
            Expr::Num(n) => return Ok(Val::Num(*n)),
            Expr::Text(t) => return Ok(Val::Text(t.clone())),
            Expr::Field(i) => return self.named_field(*i),
            Expr::Var(slot) => {
                return self.var(*slot).map_or_else(|| stop(ErrorKind::Missing, "a variable is read before it is declared"), Ok);
            }
            _ => {}
        }
        if self.depth >= MAX_EVALS {
            return stop(ErrorKind::Limit, "the script nests too deeply");
        }
        self.depth += 1;
        let v = self.compound(e);
        self.depth -= 1;
        v
    }

    fn compound(&mut self, e: &'a Expr) -> Res<Val> {
        match e {
            Expr::Chain(first, rest) => self.chain(first, rest),
            Expr::Call(f, args) => self.call(*f, args),
            Expr::CallOwn(i, args) => {
                let args = self.all(args)?;
                self.call_own(*i, args)
            }
            Expr::CallVar(slot, built_in, args) => match (self.var(*slot), built_in) {
                (Some(v @ (Val::Own(_) | Val::BuiltIn(_))), _) => {
                    let args = self.all(args)?;
                    self.call_value(&v, args)
                }
                (_, Some(f)) => self.call(*f, args),
                _ => wrong("what is called is not a function"),
            },
            Expr::Path(of, path) => {
                let mut v = self.eval(of)?;
                for a in path {
                    v = self.access(&v, a)?;
                }
                Ok(v)
            }
            Expr::Sign(sign, of) => {
                let v = self.eval(of)?;
                Ok(match sign {
                    Sign::Not => Val::Bool(!self.truth(&v)?),
                    Sign::Minus => Val::Num(-self.number(&v)),
                    Sign::Plus => Val::Num(self.number(&v)),
                    Sign::BitNot => Val::Num(f64::from(!int32(self.number(&v)))),
                })
            }
            Expr::Pick(arms, otherwise) => {
                for (test, then) in arms {
                    if self.test(test)? {
                        return self.eval(then);
                    }
                }
                self.eval(otherwise)
            }
            Expr::Template(parts) => {
                let mut out = String::new();
                for p in parts {
                    let v = self.eval(p)?;
                    self.join(&mut out, &v)?;
                }
                self.new_text(out)
            }
            Expr::Array(items) => {
                let items = self.all(items)?;
                self.new_array(items)
            }
            Expr::Dict(items) => {
                let mut out: Items = Vec::with_capacity(items.len());
                for (k, e) in items {
                    let v = self.eval(e)?;
                    self.spend(out.len() / 8)?;
                    put(&mut out, k.clone(), v);
                }
                self.new_dict(out)
            }
            Expr::Assign(target, op, value) => self.assign(target, *op, value),
            Expr::Step(target, by, before) => {
                let v = self.eval(target)?;
                let old = self.number(&v);
                let new = Val::Num(old + by);
                self.store(target, new.clone())?;
                Ok(if *before { Val::Num(old) } else { new })
            }
            Expr::Feature => Ok(Val::Row),
            Expr::Scale => Ok(self.ctx.scale.map_or(Val::Null, Val::Num)),
            Expr::Global(i) => self.global(*i),
            Expr::Own(i) => Ok(Val::Own(*i)),
            Expr::BuiltIn(f) => Ok(Val::BuiltIn(*f)),
            Expr::Unsupported(i) => {
                let name = self.prog.unsupported.get(*i).map_or("something", |n| n.as_str());
                stop(ErrorKind::Unsupported, format!("RustGIS doesn't have {name}"))
            }
            Expr::Null | Expr::Bool(_) | Expr::Num(_) | Expr::Text(_) | Expr::Field(_) | Expr::Var(_) => Ok(Val::Null),
        }
    }

    pub fn all(&mut self, args: &'a [Expr]) -> Res<Vec<Val>> {
        let mut out = Vec::with_capacity(args.len());
        for a in args {
            out.push(self.eval(a)?);
        }
        Ok(out)
    }

    fn global(&mut self, i: usize) -> Res<Val> {
        let ctx = self.ctx;
        let name: &str = self.prog.globals.get(i).map_or("", |n| &**n);
        if let Some((_, v)) = ctx.globals.iter().find(|g| g.0.eq_ignore_ascii_case(name)) {
            return self.import(v, 0);
        }
        match name {
            "datastore" | "map" => Ok(Val::Store),
            "layer" => match ctx.layers.iter().find(|l| l.0 == "$layer") {
                Some((_, ds)) => self.table(ds.clone()),
                None => stop(ErrorKind::Unsupported, "$layer isn't available here"),
            },
            _ => stop(ErrorKind::Unsupported, format!("${name} isn't available here")),
        }
    }

    pub fn table(&mut self, ds: Arc<Dataset>) -> Res<Val> {
        let n = ds.features.len();
        self.spend(n / 64)?;
        self.hold(n * 8)?;
        Ok(Val::Set(Rc::new(Set { ds, rows: Rc::new((0..n).collect()) })))
    }

    fn chain(&mut self, first: &'a Expr, rest: &'a [(Op, Expr)]) -> Res<Val> {
        let mut acc = self.eval(first)?;
        for (op, e) in rest {
            match op {
                Op::And | Op::Or => {
                    // The rest isn't read once it is decided.
                    let a = self.truth(&acc)?;
                    acc = Val::Bool(if a == (*op == Op::Or) { a } else { self.test(e)? });
                }
                op => {
                    let b = self.eval(e)?;
                    acc = self.operate(*op, &acc, &b)?;
                }
            }
        }
        Ok(acc)
    }

    fn operate(&mut self, op: Op, a: &Val, b: &Val) -> Res<Val> {
        if let (Val::Text(x), Val::Text(y)) = (a, b) {
            self.spend(x.len().min(y.len()) / 256)?;
        }
        let num = |f: fn(f64, f64) -> f64, i: &Self| Val::Num(f(i.number(a), i.number(b)));
        let bits = |f: fn(i32, i32) -> i32, i: &Self| Val::Num(f64::from(f(int32(i.number(a)), int32(i.number(b)))));
        Ok(match op {
            // Text on either side joins, a null as nothing; anything else adds, a null as 0.
            Op::Add if matches!(a, Val::Text(_)) || matches!(b, Val::Text(_)) => {
                let mut s = String::new();
                self.join(&mut s, a)?;
                self.join(&mut s, b)?;
                return self.new_text(s);
            }
            Op::Add => num(|a, b| a + b, self),
            Op::Sub => num(|a, b| a - b, self),
            Op::Mul => num(|a, b| a * b, self),
            Op::Div => num(|a, b| a / b, self),
            Op::Rem => num(|a, b| a % b, self),
            Op::Eq => Val::Bool(self.equal(a, b)),
            Op::Ne => Val::Bool(!self.equal(a, b)),
            Op::Lt | Op::Le | Op::Gt | Op::Ge => Val::Bool(self.ordered(op, a, b)),
            Op::BitAnd => bits(|a, b| a & b, self),
            Op::BitOr => bits(|a, b| a | b, self),
            Op::BitXor => bits(|a, b| a ^ b, self),
            Op::Shl => bits(|a, b| a.wrapping_shl(b as u32 & 31), self),
            Op::Shr => bits(|a, b| a.wrapping_shr(b as u32 & 31), self),
            Op::ShrU => Val::Num(f64::from((int32(self.number(a)) as u32).wrapping_shr(int32(self.number(b)) as u32 & 31))),
            Op::And | Op::Or => Val::Null,
        })
    }

    /// `==`: values of different kinds are never equal, and text minds its case.
    pub fn equal(&self, a: &Val, b: &Val) -> bool {
        match (a, b) {
            (Val::Null, Val::Null) | (Val::Row, Val::Row) => true,
            (Val::Bool(x), Val::Bool(y)) => x == y,
            (Val::Num(x), Val::Num(y)) => x == y,
            (Val::Text(x), Val::Text(y)) => x == y,
            (Val::Date(x), Val::Date(y)) => x.0.micros() == y.0.micros(),
            (Val::DateOnly(x), Val::DateOnly(y)) => x == y,
            (Val::Time(x), Val::Time(y)) => x == y,
            (Val::Array(x), Val::Array(y)) | (Val::Dict(x), Val::Dict(y)) | (Val::Feature(x), Val::Feature(y)) => x == y,
            (Val::Shape(x), Val::Shape(y)) => x == y,
            (Val::Own(x), Val::Own(y)) => x == y,
            (Val::BuiltIn(x), Val::BuiltIn(y)) => x == y,
            _ => false,
        }
    }

    /// `<` and the like: two texts by their characters, anything else as numbers, a null being 0.
    /// Two nulls are neither above nor below one another.
    pub fn ordered(&self, op: Op, a: &Val, b: &Val) -> bool {
        use std::cmp::Ordering;
        let order = match (a, b) {
            (Val::Null, Val::Null) => Some(Ordering::Equal),
            (Val::Text(x), Val::Text(y)) => Some(x.cmp(y)),
            (Val::DateOnly(x), Val::DateOnly(y)) => Some(x.cmp(y)),
            // A missing date is neither before nor after one.
            (Val::Null, Val::Date(_) | Val::DateOnly(_) | Val::Time(_)) | (Val::Date(_) | Val::DateOnly(_) | Val::Time(_), Val::Null) => {
                None
            }
            _ => self.number(a).partial_cmp(&self.number(b)),
        };
        order.is_some_and(|o| match op {
            Op::Lt => o.is_lt(),
            Op::Le => o.is_le(),
            Op::Gt => o.is_gt(),
            _ => o.is_ge(),
        })
    }

    /// A value as a number: a null or empty text is 0, true is 1, a date its milliseconds since
    /// 1970, and what isn't a number NaN.
    pub fn number(&self, v: &Val) -> f64 {
        match v {
            Val::Null => 0.0,
            Val::Bool(b) => f64::from(u8::from(*b)),
            Val::Num(n) => *n,
            Val::Text(t) => text_number(t),
            Val::Date(d) => d.epoch_ms() as f64,
            Val::DateOnly(d) => f64::from(d.days()) * 86_400_000.0,
            Val::Time(t) => *t as f64,
            _ => f64::NAN,
        }
    }

    /// Adds a value to a text, as `+` joins it.
    fn join(&mut self, out: &mut String, v: &Val) -> Res<()> {
        match v {
            Val::Text(t) => out.push_str(t),
            v => out.push_str(&self.text(v)?),
        }
        self.spend(out.len() / 256)?;
        if out.len() > self.ctx.limits.text { stop(ErrorKind::Limit, "a text is too long") } else { Ok(()) }
    }

    /// A value as text.
    pub fn text(&mut self, v: &Val) -> Res<String> {
        Ok(match v {
            Val::Null => String::new(),
            Val::Bool(b) => b.to_string(),
            Val::Num(n) => format::number(*n),
            Val::Text(t) => t.to_string(),
            Val::Date(d) => d.text(),
            Val::DateOnly(d) => d.to_string(),
            Val::Time(t) => time_text(*t),
            Val::Own(_) | Val::BuiltIn(_) => "object, Function".into(),
            Val::Set(_) | Val::Store => return wrong("a FeatureSet can't be written as text"),
            v => {
                let s = self.export(v, 0)?.to_text();
                self.spend(s.len() / 64)?;
                self.hold(s.len())?;
                s
            }
        })
    }

    // Access.

    /// The value a cell of a table holds, as a script sees it.
    pub fn cell(&mut self, v: crate::Value) -> Res<Val> {
        const MOST: u64 = 1 << 53;
        Ok(match v {
            crate::Value::Null => Val::Null,
            crate::Value::Int(i) if i.unsigned_abs() <= MOST => Val::Num(i as f64),
            crate::Value::Int(i) => return wrong(format!("Arcade's numbers can't hold {i} exactly")),
            crate::Value::Float(f) => Val::Num(f),
            crate::Value::Text(t) => return self.new_text(t),
            crate::Value::Bool(b) => Val::Bool(b),
            crate::Value::Date(d) => Val::Date(Moment::of(DateTime::from_date(d))),
            crate::Value::DateTime(d) => Val::Date(Moment::of(d)),
        })
    }

    fn named_field(&mut self, i: usize) -> Res<Val> {
        let name = self.prog.fields.get(i).map_or("", |f| &*f.name);
        let Some(row) = self.ctx.feature else { return stop(ErrorKind::Unsupported, "$feature isn't available here") };
        match row.nth(i, name) {
            Some(v) => self.cell(v),
            None => stop(ErrorKind::Missing, format!("the feature has no field '{name}'")),
        }
    }

    pub fn row_field(&mut self, name: &str) -> Res<Val> {
        self.spend(4)?;
        let Some(row) = self.ctx.feature else { return stop(ErrorKind::Unsupported, "$feature isn't available here") };
        match row.field(name) {
            Some(v) => self.cell(v),
            None => stop(ErrorKind::Missing, format!("the feature has no field '{name}'")),
        }
    }

    /// The shape of the feature the script runs for.
    pub fn row_shape(&mut self) -> Res<Option<Rc<Shape>>> {
        if let Some(s) = &self.shape {
            return Ok(s.clone());
        }
        let Some(row) = self.ctx.feature else { return stop(ErrorKind::Unsupported, "$feature isn't available here") };
        let s = row.geometry().filter(|(g, _)| g.coord_count() > 0).map(|(geom, crs)| Rc::new(Shape { geom, extent: false, crs }));
        self.spend(s.as_ref().map_or(0, |s| s.geom.coord_count() / 16))?;
        self.shape = Some(s.clone());
        Ok(s)
    }

    /// A row of a table as a feature.
    pub fn feature_of(&mut self, ds: &Dataset, row: usize) -> Res<Val> {
        self.spend(ds.fields.len())?;
        let Some(r) = ds.features.row(row) else { return Ok(Val::Null) };
        let mut items = Items::with_capacity(ds.fields.len());
        for (i, f) in ds.fields.iter().enumerate() {
            let v = r.stored_value(i).map(|v| v.into_owned()).unwrap_or_default();
            items.push((f.name.as_str().into(), self.cell(v)?));
        }
        let shape = r.geometry().and_then(|g| super::in_source_crs(ds, g)).map(|(geom, crs)| Rc::new(Shape { geom, extent: false, crs }));
        self.hold(shape.as_ref().map_or(0, |s| s.geom.coord_count() * 16))?;
        self.new_feature(items, shape)
    }

    pub fn new_feature(&mut self, items: Items, shape: Option<Rc<Shape>>) -> Res<Val> {
        self.new_dict(items)?;
        self.made.push(Made { attributes: self.dicts.len() - 1, shape });
        Ok(Val::Feature(self.made.len() - 1))
    }

    fn access(&mut self, of: &Val, a: &'a Access) -> Res<Val> {
        match a {
            Access::Name(name) => self.member(of, name),
            Access::Index(e) => {
                let i = self.eval(e)?;
                self.item(of, &i)
            }
        }
    }

    pub fn item(&mut self, of: &Val, key: &Val) -> Res<Val> {
        if let Val::Array(a) = of {
            let len = self.arrays.get(*a).map_or(0, Vec::len);
            let i = self.place(key, len)?;
            return match self.arrays.get(*a).and_then(|a| a.get(i)) {
                Some(v) => Ok(v.clone()),
                None => stop(ErrorKind::Missing, format!("an array of {len} has no item {}", format::number(self.number(key)))),
            };
        }
        match key {
            Val::Text(t) => self.member(of, t),
            Val::Num(n) => {
                let name = format::number(*n);
                self.member(of, &name)
            }
            k => wrong(format!("a {} can't be a key", k.type_name())),
        }
    }

    /// Where `key` is in an array of `len`; a negative one counts from the end.
    fn place(&self, key: &Val, len: usize) -> Res<usize> {
        let Val::Num(n) = key else { return wrong(format!("an array's index must be a number, not a {}", key.type_name())) };
        if n.fract() != 0.0 || !n.is_finite() {
            return wrong("an array's index must be a whole number");
        }
        let at = if *n < 0.0 { *n + len as f64 } else { *n };
        if at < 0.0 || at > len as f64 {
            return stop(ErrorKind::Missing, format!("an array of {len} has no item {}", format::number(*n)));
        }
        Ok(at as usize)
    }

    pub fn member(&mut self, of: &Val, name: &str) -> Res<Val> {
        let missing = || stop(ErrorKind::Missing, format!("there is no '{name}'"));
        let dict = match of {
            Val::Row => return self.row_field(name),
            Val::Dict(i) => *i,
            Val::Feature(i) => match self.made.get(*i) {
                Some(f) => f.attributes,
                None => return missing(),
            },
            Val::Shape(s) => return self.shape_member(&s.clone(), name),
            v => return wrong(format!("'{name}' can't be read from a {}", v.type_name())),
        };
        let n = self.dicts.get(dict).map_or(0, Vec::len);
        self.spend(n / 8)?;
        match self.dicts.get(dict).and_then(|d| find(d, name)) {
            Some(v) => Ok(v.clone()),
            None => missing(),
        }
    }

    fn assign(&mut self, target: &'a Expr, op: Option<Op>, value: &'a Expr) -> Res<Val> {
        let v = match op {
            None => self.eval(value)?,
            Some(op) => {
                let old = self.eval(target)?;
                let by = self.eval(value)?;
                self.operate(op, &old, &by)?
            }
        };
        self.store(target, v.clone())?;
        Ok(v)
    }

    fn store(&mut self, target: &'a Expr, v: Val) -> Res<()> {
        match target {
            Expr::Var(slot) => self.set(*slot, v),
            Expr::Path(of, path) => {
                let Some((last, before)) = path.split_last() else { return Ok(()) };
                let mut on = self.eval(of)?;
                for a in before {
                    on = self.access(&on, a)?;
                }
                let key = match last {
                    Access::Name(n) => Val::Text(n.clone()),
                    Access::Index(e) => self.eval(e)?,
                };
                self.put_item(&on, &key, v)
            }
            _ => wrong("this can't be assigned to"),
        }
    }

    fn put_item(&mut self, on: &Val, key: &Val, v: Val) -> Res<()> {
        match on {
            Val::Array(a) => {
                let len = self.arrays.get(*a).map_or(0, Vec::len);
                let i = self.place(key, len)?;
                if i == len {
                    self.hold(32)?;
                }
                if let Some(array) = self.arrays.get_mut(*a) {
                    // The place after the last adds one.
                    match array.get_mut(i) {
                        Some(old) => *old = v,
                        None => array.push(v),
                    }
                }
                Ok(())
            }
            Val::Dict(d) => {
                let key: Arc<str> = match key {
                    Val::Text(t) => t.clone(),
                    Val::Num(n) => format::number(*n).into(),
                    k => return wrong(format!("a {} can't be a key", k.type_name())),
                };
                let n = self.dicts.get(*d).map_or(0, Vec::len);
                self.spend(n / 8)?;
                self.hold(48)?;
                if let Some(dict) = self.dicts.get_mut(*d) {
                    put(dict, key, v);
                }
                Ok(())
            }
            v => wrong(format!("a {} can't be changed", v.type_name())),
        }
    }

    /// `name` of a shape: its coordinates, parts, extent, system and type.
    fn shape_member(&mut self, s: &Rc<Shape>, name: &str) -> Res<Val> {
        let crs = s.crs;
        let name = name.to_ascii_lowercase();
        match name.as_str() {
            "type" => {
                return Ok(Val::text(match &s.geom {
                    _ if s.extent => "extent",
                    Geometry::Point(_) => "point",
                    Geometry::MultiPoint(_) => "multipoint",
                    Geometry::Line(_) => "polyline",
                    Geometry::Polygon(_) => "polygon",
                }));
            }
            "hasz" | "hasm" => return Ok(Val::Bool(false)),
            "spatialreference" => {
                let wkid = crs.and_then(shape::wkid).map_or(Val::Null, Val::Num);
                return self.new_dict(vec![("wkid".into(), wkid)]);
            }
            "extent" if !s.extent => return self.new_shape(shape::rectangle(&s.geom.extent(), crs)),
            _ => {}
        }
        if s.extent {
            let e = s.geom.extent();
            return Ok(Val::Num(match name.as_str() {
                "xmin" => e.min_x,
                "ymin" => e.min_y,
                "xmax" => e.max_x,
                "ymax" => e.max_y,
                "width" => e.width(),
                "height" => e.height(),
                "zmin" | "zmax" | "mmin" | "mmax" => return Ok(Val::Null),
                _ => return stop(ErrorKind::Missing, format!("an extent has no '{name}'")),
            }));
        }
        match (&s.geom, name.as_str()) {
            (Geometry::Point(c), "x") => Ok(Val::Num(c.x)),
            (Geometry::Point(c), "y") => Ok(Val::Num(c.y)),
            (Geometry::Point(_), "z" | "m") => Ok(Val::Null),
            (Geometry::MultiPoint(p), "points") => self.points(p, crs),
            (Geometry::Line(parts), "paths") => {
                let mut out = Vec::new();
                for p in parts {
                    out.push(self.points(p, crs)?);
                }
                self.new_array(out)
            }
            (Geometry::Polygon(parts), "rings") => {
                self.spend(s.geom.coord_count())?;
                let mut out = Vec::new();
                for r in shape::esri_rings(parts) {
                    out.push(self.points(&r, crs)?);
                }
                self.new_array(out)
            }
            _ => stop(ErrorKind::Missing, format!("a {} has no '{name}'", s.type_name())),
        }
    }

    fn points(&mut self, p: &[Coord], crs: Option<Crs>) -> Res<Val> {
        self.spend(p.len())?;
        self.hold(p.len() * 64)?;
        let points = p.iter().map(|c| Val::Shape(Rc::new(shape::point(*c, crs)))).collect();
        self.new_array(points)
    }

    // Calls.

    pub fn call_own(&mut self, i: usize, mut args: Vec<Val>) -> Res<Val> {
        let Some(f) = self.prog.functions.get(i) else { return wrong("the function isn't there") };
        if args.len() != f.params {
            return wrong(format!("{} takes {} arguments, not {}", f.name, f.params, args.len()));
        }
        if self.calls >= MAX_CALLS || self.depth >= MAX_EVALS {
            return stop(ErrorKind::Limit, format!("{} calls itself too deeply", f.name));
        }
        let base = std::mem::replace(&mut self.base, self.stack.len());
        self.stack.extend(args.drain(..).map(Some));
        self.stack.resize(self.base + f.locals.len(), None);
        let outer = self.current.replace(i);
        self.calls += 1;
        let end = self.block(&f.body);
        self.calls -= 1;
        self.current = outer;
        self.stack.truncate(self.base);
        self.base = base;
        Ok(match end? {
            // One that doesn't say `return` gives its last statement's value, as a script does.
            Flow::Return(v) | Flow::On(v) => v,
            Flow::Break | Flow::Continue => Val::Null,
        })
    }

    /// Calls the function a value is, with no more arguments than it takes.
    pub fn call_value(&mut self, f: &Val, args: Vec<Val>) -> Res<Val> {
        match f {
            Val::Own(i) => self.call_own(*i, args),
            Val::BuiltIn(F::Iif | F::When | F::Decode) => {
                stop(ErrorKind::Unsupported, "RustGIS doesn't have IIf, When and Decode given to another function")
            }
            Val::BuiltIn(f) => self.built_in(*f, args),
            v => wrong(format!("a {} is not a function", v.type_name())),
        }
    }

    fn call(&mut self, f: F, args: &'a [Expr]) -> Res<Val> {
        match f {
            // These read only the argument they give.
            F::Iif => {
                let [test, a, b] = args else { return wrong("IIf takes 3 arguments") };
                let pick = if self.test(test)? { a } else { b };
                self.eval(pick)
            }
            F::When => {
                let (pairs, last) = args.as_chunks::<2>();
                for [test, then] in pairs {
                    if self.test(test)? {
                        return self.eval(then);
                    }
                }
                match last.first() {
                    Some(e) => self.eval(e),
                    None => wrong("When needs a value for when nothing holds"),
                }
            }
            F::Decode => {
                let Some((what, rest)) = args.split_first() else { return Ok(Val::Null) };
                let what = self.eval(what)?;
                let (pairs, last) = rest.as_chunks::<2>();
                for [case, then] in pairs {
                    let case = self.eval(case)?;
                    if self.equal(&what, &case) {
                        return self.eval(then);
                    }
                }
                match last.first() {
                    Some(e) => self.eval(e),
                    None => wrong("Decode needs a value for when nothing matches"),
                }
            }
            f => {
                let args = self.all(args)?;
                self.built_in(f, args)
            }
        }
    }

    // In and out.

    /// A value with nothing left of the interpreter.
    pub fn export(&mut self, v: &Val, depth: usize) -> Res<Value> {
        if depth > MAX_NESTED {
            return stop(ErrorKind::Limit, "arrays and dictionaries are nested too deeply");
        }
        self.spend(1)?;
        Ok(match v {
            Val::Null => Value::Null,
            Val::Bool(b) => Value::Bool(*b),
            Val::Num(n) => Value::Number(*n),
            Val::Text(t) => {
                self.hold(if depth == 0 { 0 } else { t.len() })?;
                Value::Text(t.to_string())
            }
            Val::Date(d) => Value::Date(d.0),
            Val::DateOnly(d) => Value::DateOnly(*d),
            Val::Time(t) => Value::Time(*t),
            Val::Array(i) => {
                let items = self.items(*i)?;
                let mut out = Vec::with_capacity(items.len());
                for v in &items {
                    out.push(self.export(v, depth + 1)?);
                }
                self.hold(out.len() * 64)?;
                Value::Array(out)
            }
            Val::Dict(i) => Value::Dictionary(self.export_items(*i, depth)?),
            Val::Feature(i) => {
                let Some(f) = self.made.get(*i).cloned() else { return Ok(Value::Null) };
                let geometry = f.shape.map(|s| (s.geom.clone(), s.crs));
                self.hold(geometry.as_ref().map_or(0, |g| g.0.coord_count() * 16))?;
                Value::Feature { attributes: self.export_items(f.attributes, depth)?, geometry }
            }
            Val::Row => {
                let names = self.ctx.feature.map(|f| f.names()).unwrap_or_default();
                let mut attributes = Vec::with_capacity(names.len());
                for n in names {
                    let v = self.row_field(&n)?;
                    attributes.push((n, self.export(&v, depth + 1)?));
                }
                let geometry = self.row_shape()?.map(|s| (s.geom.clone(), s.crs));
                self.hold(geometry.as_ref().map_or(0, |g| g.0.coord_count() * 16))?;
                Value::Feature { attributes, geometry }
            }
            Val::Shape(s) => {
                self.hold(s.geom.coord_count() * 16)?;
                Value::Geometry(s.geom.clone(), s.crs)
            }
            Val::Set(s) => {
                if s.rows.len() == s.ds.features.len() {
                    return Ok(Value::FeatureSet(s.ds.clone()));
                }
                self.spend(s.rows.len())?;
                self.hold(s.rows.len() * s.ds.fields.len().max(1) * 32)?;
                Value::FeatureSet(Arc::new(rows_of(&s.ds, &s.rows)?))
            }
            Val::Own(_) | Val::BuiltIn(_) | Val::Store => return wrong(format!("a script can't give a {}", v.type_name())),
        })
    }

    fn export_items(&mut self, i: usize, depth: usize) -> Res<Vec<(String, Value)>> {
        let items = self.dicts.get(i).cloned().unwrap_or_default();
        self.hold(items.len() * 64)?;
        let mut out = Vec::with_capacity(items.len());
        for (k, v) in &items {
            out.push((k.to_string(), self.export(v, depth + 1)?));
        }
        Ok(out)
    }

    /// A value from outside, as a script sees it.
    pub fn import(&mut self, v: &Value, depth: usize) -> Res<Val> {
        if depth > MAX_NESTED {
            return stop(ErrorKind::Limit, "arrays and dictionaries are nested too deeply");
        }
        self.spend(1)?;
        let items = |i: &mut Self, items: &[(String, Value)]| -> Res<Items> {
            let mut out = Items::new();
            for (k, v) in items {
                out.push((k.as_str().into(), i.import(v, depth + 1)?));
            }
            Ok(out)
        };
        let shape = |(g, crs): &(Geometry, Option<Crs>)| Rc::new(Shape { geom: g.clone(), extent: false, crs: *crs });
        match v {
            Value::Null => Ok(Val::Null),
            Value::Bool(b) => Ok(Val::Bool(*b)),
            Value::Number(n) => Ok(Val::Num(*n)),
            Value::Text(t) => self.new_text(t.clone()),
            Value::Date(d) => Ok(Val::Date(Moment::of(*d))),
            Value::DateOnly(d) => Ok(Val::DateOnly(*d)),
            Value::Time(t) => Ok(Val::Time(*t)),
            Value::Array(list) => {
                let mut out = Vec::new();
                for v in list {
                    out.push(self.import(v, depth + 1)?);
                }
                self.new_array(out)
            }
            Value::Dictionary(list) => {
                let out = items(self, list)?;
                self.new_dict(out)
            }
            Value::Geometry(g, crs) => self.new_shape(Shape { geom: g.clone(), extent: false, crs: *crs }),
            Value::Feature { attributes, geometry } => {
                let out = items(self, attributes)?;
                self.new_feature(out, geometry.as_ref().map(shape))
            }
            Value::FeatureSet(ds) => self.table(ds.clone()),
        }
    }
}

/// Some rows of a dataset, as one of its own.
pub(super) fn rows_of(ds: &Dataset, rows: &[usize]) -> Res<Dataset> {
    let mut out = Dataset::new(ds.name.clone(), ds.geometry_type, ds.fields.clone());
    if let Err(e) = out.hold_as(ds.coord_crs(), ds.crs) {
        return wrong(e);
    }
    for r in rows {
        if let Some(f) = ds.features.row(*r) {
            let attrs = (0..ds.fields.len()).map(|i| f.stored_value(i).map(|v| v.into_owned()).unwrap_or_default()).collect();
            out.push(f.geometry().cloned(), attrs);
        }
    }
    Ok(out)
}

/// The value under `name`: as written, or else in any letter case.
pub(super) fn find<'d>(d: &'d Items, name: &str) -> Option<&'d Val> {
    let as_written = d.iter().find(|(k, _)| **k == *name);
    as_written.or_else(|| d.iter().find(|(k, _)| k.to_lowercase() == name.to_lowercase())).map(|(_, v)| v)
}

/// Puts a value under `key`, over the one there is in any letter case.
pub(super) fn put(d: &mut Items, key: Arc<str>, v: Val) {
    let at = d.iter().position(|(k, _)| *k == key).or_else(|| d.iter().position(|(k, _)| k.to_lowercase() == key.to_lowercase()));
    match at.and_then(|i| d.get_mut(i)) {
        Some(item) => item.1 = v,
        None => d.push((key, v)),
    }
}

/// A number as the 32 bits the bitwise operators work on.
fn int32(n: f64) -> i32 {
    if !n.is_finite() {
        return 0;
    }
    n.trunc().rem_euclid(4_294_967_296.0) as u32 as i32
}

/// The number a text reads as: 0 for a blank one, NaN for one that isn't a number.
pub(super) fn text_number(t: &str) -> f64 {
    let t = t.trim();
    if t.is_empty() {
        return 0.0;
    }
    if let Some(hex) = t.strip_prefix("0x").or(t.strip_prefix("0X")) {
        return u64::from_str_radix(hex, 16).map_or(f64::NAN, |n| n as f64);
    }
    match t {
        "Infinity" | "+Infinity" => return f64::INFINITY,
        "-Infinity" => return f64::NEG_INFINITY,
        _ => {}
    }
    // Rust also reads words (`inf`, `nan`) as numbers.
    if !t.bytes().all(|b| b.is_ascii_digit() || matches!(b, b'.' | b'e' | b'E' | b'+' | b'-')) {
        return f64::NAN;
    }
    t.parse().unwrap_or(f64::NAN)
}
