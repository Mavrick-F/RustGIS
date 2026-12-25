//! Reads tokens into a program: names resolved to slots, functions to [`F`], and what the script
//! reads of its feature noted on the way.

use super::CompileError;
use super::catalog::{self, F};
use super::lex::{Tok, Token};
use std::sync::Arc;

/// Deepest nesting of blocks, brackets, calls and signs accepted.
pub(super) const MAX_DEPTH: usize = 64;
/// Most arguments of a call, items of a list or terms of a chain.
const MAX_ITEMS: usize = 4096;
/// Most functions and most variables of a scope.
const MAX_NAMES: usize = 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Op {
    Or,
    And,
    BitOr,
    BitXor,
    BitAnd,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    Shl,
    Shr,
    ShrU,
    Add,
    Sub,
    Mul,
    Div,
    Rem,
}

impl Op {
    /// The operator written so, and how tightly it binds.
    fn of(s: &str) -> Option<(Op, u8)> {
        Some(match s {
            "||" => (Op::Or, 0),
            "&&" => (Op::And, 1),
            "|" => (Op::BitOr, 2),
            "^" => (Op::BitXor, 3),
            "&" => (Op::BitAnd, 4),
            "==" | "===" => (Op::Eq, 5),
            "!=" | "!==" => (Op::Ne, 5),
            "<" => (Op::Lt, 6),
            "<=" => (Op::Le, 6),
            ">" => (Op::Gt, 6),
            ">=" => (Op::Ge, 6),
            "<<" => (Op::Shl, 7),
            ">>" => (Op::Shr, 7),
            ">>>" => (Op::ShrU, 7),
            "+" => (Op::Add, 8),
            "-" => (Op::Sub, 8),
            "*" => (Op::Mul, 9),
            "/" => (Op::Div, 9),
            "%" => (Op::Rem, 9),
            _ => return None,
        })
    }

    fn level(self) -> u8 {
        match self {
            Op::Or => 0,
            Op::And => 1,
            Op::BitOr => 2,
            Op::BitXor => 3,
            Op::BitAnd => 4,
            Op::Eq | Op::Ne => 5,
            Op::Lt | Op::Le | Op::Gt | Op::Ge => 6,
            Op::Shl | Op::Shr | Op::ShrU => 7,
            Op::Add | Op::Sub => 8,
            Op::Mul | Op::Div | Op::Rem => 9,
        }
    }
}

/// Where a variable is kept.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Slot {
    Global(usize),
    Local(usize),
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum Access {
    /// `.name` or `["name"]`.
    Name(Arc<str>),
    Index(Expr),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Sign {
    Not,
    Minus,
    Plus,
    BitNot,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum Expr {
    Null,
    Bool(bool),
    Num(f64),
    Text(Arc<str>),
    Template(Vec<Expr>),
    Var(Slot),
    /// A field of `$feature` named in the script, by its place in [`Program::fields`].
    Field(usize),
    /// `$feature` as a whole.
    Feature,
    /// `$view.scale`.
    Scale,
    /// Another `$name`, by its place in [`Program::globals`].
    Global(usize),
    Array(Vec<Expr>),
    Dict(Vec<(Arc<str>, Expr)>),
    Path(Box<Expr>, Vec<Access>),
    /// `first op term op term …` of one binding strength, from the left.
    Chain(Box<Expr>, Vec<(Op, Expr)>),
    Sign(Sign, Box<Expr>),
    /// `a ? b : c ? d : e`.
    Pick(Vec<(Expr, Expr)>, Box<Expr>),
    /// `target = value`, or `target op= value`.
    Assign(Box<Expr>, Option<Op>, Box<Expr>),
    /// `++x`, `x--`: what it adds, and whether the value before is given.
    Step(Box<Expr>, f64, bool),
    Call(F, Vec<Expr>),
    /// A call of a function of the script.
    CallOwn(usize, Vec<Expr>),
    /// A call of the function a variable holds, or of the built-in one of its name when it
    /// holds something else.
    CallVar(Slot, Option<F>, Vec<Expr>),
    /// A function of the script, or a built-in one, given as a value.
    Own(usize),
    BuiltIn(F),
    /// Something the interpreter doesn't have, by its place in [`Program::unsupported`].
    Unsupported(usize),
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Stmt {
    pub line: u32,
    pub kind: Kind,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum Kind {
    Var(Vec<(Slot, Option<Expr>)>),
    Expr(Expr),
    If(Vec<(Expr, Vec<Stmt>)>, Vec<Stmt>),
    For {
        init: Option<Box<Stmt>>,
        test: Option<Expr>,
        step: Option<Expr>,
        body: Vec<Stmt>,
    },
    /// `for (var k in over)`, or `of`.
    ForIn {
        slot: Slot,
        of: bool,
        over: Expr,
        body: Vec<Stmt>,
    },
    While(Expr, Vec<Stmt>),
    Return(Option<Expr>),
    Break,
    Continue,
    Block(Vec<Stmt>),
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Function {
    pub name: Arc<str>,
    pub params: usize,
    /// Its parameters and the variables declared in it, in lower case.
    pub locals: Vec<String>,
    pub body: Vec<Stmt>,
}

/// A field the script names, and where in its source.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct FieldRef {
    pub name: Arc<str>,
    /// Bytes of the source, and whether they are `.name` (or else a quoted text).
    pub spans: Vec<(usize, usize, bool)>,
}

/// What a script reads and calls.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Parsed {
    pub body: Vec<Stmt>,
    pub functions: Vec<Function>,
    /// The names of its global variables, in lower case.
    pub names: Vec<String>,
    /// Fields it can't do without.
    pub fields: Vec<FieldRef>,
    /// Fields it only asks after (`HasKey($feature, 'x')`).
    pub asked: Vec<FieldRef>,
    pub globals: Vec<Arc<str>>,
    pub unsupported: Vec<String>,
    /// It reads its feature in a way that can reach any field and the shape.
    pub reads_all: bool,
    pub geometry: bool,
    pub geodetic_area: bool,
    pub scale: bool,
    pub clock: bool,
    pub codes: bool,
    pub zm: bool,
}

struct Name {
    name: String,
    /// The line it was first used on, until it is declared.
    pending: Option<u32>,
}

struct Parser {
    toks: Vec<Token>,
    at: usize,
    depth: usize,
    globals: Vec<Name>,
    /// The parameters and variables of the function being read.
    locals: Option<Vec<String>>,
    /// The names of the script's functions, found before reading it.
    own: Vec<String>,
    functions: Vec<Option<Function>>,
    loops: usize,
    /// Uses of `$feature` that no call narrowed to a field or the shape.
    bare: usize,
    out: Parsed,
}

pub(super) fn parse(toks: Vec<Token>) -> Result<Parsed, CompileError> {
    let mut own: Vec<String> = Vec::new();
    for pair in toks.windows(2) {
        if let [Token { tok: Tok::Word(a), .. }, Token { tok: Tok::Word(b), line, .. }] = pair
            && a.eq_ignore_ascii_case("function")
        {
            let name = b.to_lowercase();
            if own.contains(&name) {
                return Err(CompileError::Syntax { line: *line, message: format!("the function '{b}' is defined twice") });
            }
            if own.len() >= MAX_NAMES {
                return Err(CompileError::Syntax { line: *line, message: "the script has too many functions".into() });
            }
            own.push(name);
        }
    }
    let functions = own.iter().map(|_| None).collect();
    let mut p =
        Parser { toks, at: 0, depth: 0, globals: Vec::new(), locals: None, own, functions, loops: 0, bare: 0, out: Parsed::default() };
    let mut body = Vec::new();
    while p.at < p.toks.len() {
        if let Some(s) = p.statement()? {
            body.push(s);
        }
    }
    if body.is_empty() {
        return Err(CompileError::Syntax { line: p.line(), message: "the script is empty".into() });
    }
    if let Some((name, line)) = p.globals.iter().find_map(|g| Some((&g.name, g.pending?))) {
        return Err(CompileError::Syntax { line, message: format!("'{name}' is not defined") });
    }
    if p.functions.iter().any(Option::is_none) {
        return Err(CompileError::Syntax { line: 1, message: "a function is not defined correctly".into() });
    }
    let mut out = p.out;
    out.body = body;
    out.names = p.globals.into_iter().map(|g| g.name).collect();
    out.functions = p.functions.into_iter().flatten().collect();
    if p.bare > 0 {
        out.reads_all = true;
        out.geometry = true;
    }
    out.zm &= out.geometry;
    Ok(out)
}

/// Adds `name` to `refs`, or finds it there.
fn field_ref(refs: &mut Vec<FieldRef>, name: &str, span: Option<(usize, usize, bool)>) -> usize {
    let i = refs.iter().position(|f| f.name.eq_ignore_ascii_case(name)).unwrap_or(refs.len());
    if i == refs.len() {
        refs.push(FieldRef { name: name.into(), spans: Vec::new() });
    }
    if let (Some(f), Some(span)) = (refs.get_mut(i), span) {
        f.spans.push(span);
    }
    i
}

impl Parser {
    fn peek(&self) -> Option<&Tok> {
        self.toks.get(self.at).map(|t| &t.tok)
    }

    fn line(&self) -> u32 {
        self.toks.get(self.at).or(self.toks.last()).map_or(1, |t| t.line)
    }

    fn error<T>(&self, message: impl Into<String>) -> Result<T, CompileError> {
        Err(CompileError::Syntax { line: self.line(), message: message.into() })
    }

    /// An error that `what` was expected where the parser is.
    fn expected<T>(&self, what: &str) -> Result<T, CompileError> {
        let found = match self.peek() {
            None => "the end of the script".to_string(),
            Some(Tok::Word(w)) => format!("'{w}'"),
            Some(Tok::Dollar(w)) => format!("'${w}'"),
            Some(Tok::Num(n)) => n.to_string(),
            Some(Tok::Text(_)) => "a text".into(),
            Some(Tok::Template(..)) => "a template literal".into(),
            Some(Tok::Op(o)) => format!("'{o}'"),
        };
        self.error(format!("expected {what}, found {found}"))
    }

    fn is(&self, op: &str) -> bool {
        matches!(self.peek(), Some(Tok::Op(o)) if *o == op)
    }

    fn eat(&mut self, op: &str) -> bool {
        let y = self.is(op);
        self.at += usize::from(y);
        y
    }

    fn need(&mut self, op: &str) -> Result<(), CompileError> {
        if self.eat(op) { Ok(()) } else { self.expected(&format!("'{op}'")) }
    }

    fn is_word(&self, word: &str) -> bool {
        matches!(self.peek(), Some(Tok::Word(w)) if w.eq_ignore_ascii_case(word))
    }

    fn eat_word(&mut self, word: &str) -> bool {
        let y = self.is_word(word);
        self.at += usize::from(y);
        y
    }

    fn after_newline(&self) -> bool {
        self.toks.get(self.at).is_none_or(|t| t.newline)
    }

    fn deeper(&mut self) -> Result<(), CompileError> {
        self.depth += 1;
        if self.depth > MAX_DEPTH { self.error("the script is nested too deeply") } else { Ok(()) }
    }

    fn unsupported(&mut self, name: &str) -> Expr {
        let list = &mut self.out.unsupported;
        let i = list.iter().position(|n| n == name).unwrap_or(list.len());
        if i == list.len() {
            list.push(name.to_string());
        }
        Expr::Unsupported(i)
    }

    /// The name being declared here.
    fn declared(&mut self) -> Result<Slot, CompileError> {
        let Some(Tok::Word(w)) = self.peek().cloned() else { return self.expected("a name") };
        if reserved(&w) {
            return self.error(format!("'{w}' can't be a variable's name"));
        }
        self.at += 1;
        let name = w.to_lowercase();
        if let Some(locals) = &mut self.locals {
            let i = locals.iter().position(|n| *n == name).unwrap_or(locals.len());
            if i == locals.len() {
                locals.push(name);
            }
            if i >= MAX_NAMES {
                return self.error("the function has too many variables");
            }
            return Ok(Slot::Local(i));
        }
        let i = self.global(name, None)?;
        if let Some(g) = self.globals.get_mut(i) {
            g.pending = None;
        }
        Ok(Slot::Global(i))
    }

    fn global(&mut self, name: String, pending: Option<u32>) -> Result<usize, CompileError> {
        let i = self.globals.iter().position(|g| g.name == name).unwrap_or(self.globals.len());
        if i >= MAX_NAMES {
            return self.error("the script has too many variables");
        }
        if i == self.globals.len() {
            self.globals.push(Name { name, pending });
        }
        Ok(i)
    }

    /// The variable `name` (lower case) already declared, or used before.
    fn slot(&self, name: &str) -> Option<Slot> {
        let local = self.locals.as_ref().and_then(|l| l.iter().position(|n| n == name)).map(Slot::Local);
        local.or_else(|| self.globals.iter().position(|g| g.name == name).map(Slot::Global))
    }

    /// A statement; none for a lone `;` or a function's definition.
    fn statement(&mut self) -> Result<Option<Stmt>, CompileError> {
        if self.eat(";") {
            return Ok(None);
        }
        self.deeper()?;
        let line = self.line();
        let kind = self.statement_kind()?;
        self.depth -= 1;
        Ok(kind.map(|kind| Stmt { line, kind }))
    }

    fn statement_kind(&mut self) -> Result<Option<Kind>, CompileError> {
        if self.is("{") {
            return Ok(Some(Kind::Block(self.block()?)));
        }
        let word = match self.peek() {
            Some(Tok::Word(w)) => w.to_ascii_lowercase(),
            _ => String::new(),
        };
        let kind = match word.as_str() {
            "var" => {
                self.at += 1;
                self.variables()?
            }
            "if" => {
                self.at += 1;
                let mut arms = Vec::new();
                let mut otherwise = Vec::new();
                loop {
                    self.need("(")?;
                    let test = self.expression()?;
                    self.need(")")?;
                    arms.push((test, self.body()?));
                    if arms.len() > MAX_ITEMS {
                        return self.error("an if has too many branches");
                    }
                    // `if (a) x; else y`.
                    if self.is(";")
                        && matches!(self.toks.get(self.at + 1), Some(Token { tok: Tok::Word(w), .. }) if w.eq_ignore_ascii_case("else"))
                    {
                        self.at += 1;
                    }
                    if !self.eat_word("else") {
                        break;
                    }
                    if !self.eat_word("if") {
                        otherwise = self.body()?;
                        break;
                    }
                }
                return Ok(Some(Kind::If(arms, otherwise)));
            }
            "for" => {
                self.at += 1;
                return self.for_loop().map(Some);
            }
            "while" => {
                self.at += 1;
                self.need("(")?;
                let test = self.expression()?;
                self.need(")")?;
                return Ok(Some(Kind::While(test, self.loop_body()?)));
            }
            "function" => {
                self.at += 1;
                self.function()?;
                return Ok(None);
            }
            "return" => {
                self.at += 1;
                // As in JavaScript, what is on the next line is another statement.
                let none = self.after_newline() || self.is(";") || self.is("}");
                Kind::Return(if none { None } else { Some(self.expression()?) })
            }
            "break" | "continue" => {
                if self.loops == 0 {
                    return self.error(format!("'{word}' is not in a loop"));
                }
                self.at += 1;
                if word == "break" { Kind::Break } else { Kind::Continue }
            }
            "import" | "export" => return Err(CompileError::Import { line: self.line() }),
            "else" => return self.error("an else has no if before it"),
            _ => Kind::Expr(self.expression()?),
        };
        self.eat(";");
        Ok(Some(kind))
    }

    /// `a = 1, b`, after `var`.
    fn variables(&mut self) -> Result<Kind, CompileError> {
        let mut list = Vec::new();
        loop {
            // The value is read first: `var x = Split(x, '.')` reads the x there was.
            let at = self.at;
            let Some(Tok::Word(_)) = self.peek() else { return self.expected("a name") };
            self.at += 1;
            let value = if self.eat("=") { Some(self.expression()?) } else { None };
            let end = std::mem::replace(&mut self.at, at);
            let slot = self.declared()?;
            self.at = end;
            list.push((slot, value));
            if list.len() > MAX_ITEMS {
                return self.error("too many variables are declared at once");
            }
            if !self.eat(",") {
                return Ok(Kind::Var(list));
            }
        }
    }

    fn block(&mut self) -> Result<Vec<Stmt>, CompileError> {
        self.need("{")?;
        let mut out = Vec::new();
        while !self.eat("}") {
            if self.peek().is_none() {
                return self.expected("'}'");
            }
            out.extend(self.statement()?);
        }
        Ok(out)
    }

    /// What an `if`, an `else` or a loop runs: a block, or one statement.
    fn body(&mut self) -> Result<Vec<Stmt>, CompileError> {
        if self.is("{") {
            self.deeper()?;
            let b = self.block()?;
            self.depth -= 1;
            return Ok(b);
        }
        if self.peek().is_none() {
            return self.expected("a statement");
        }
        Ok(self.statement()?.into_iter().collect())
    }

    fn loop_body(&mut self) -> Result<Vec<Stmt>, CompileError> {
        self.loops += 1;
        let body = self.body()?;
        self.loops -= 1;
        Ok(body)
    }

    fn for_loop(&mut self) -> Result<Kind, CompileError> {
        self.need("(")?;
        let line = self.line();
        let start = self.at;
        let var = self.eat_word("var");
        // `for (var k in …)`, `for (k of …)`.
        let each = matches!(self.peek(), Some(Tok::Word(_)))
            && matches!(self.toks.get(self.at + 1), Some(Token { tok: Tok::Word(w), .. }) if w.eq_ignore_ascii_case("in") || w.eq_ignore_ascii_case("of"));
        if each {
            let slot = if var {
                self.declared()?
            } else {
                match self.primary()? {
                    Expr::Var(slot) => slot,
                    _ => return self.error("a for loop needs a variable"),
                }
            };
            let of = self.is_word("of");
            self.at += 1;
            let over = self.expression()?;
            self.need(")")?;
            return Ok(Kind::ForIn { slot, of, over, body: self.loop_body()? });
        }
        self.at = start;
        let init = if self.is(";") {
            None
        } else if self.eat_word("var") {
            Some(Box::new(Stmt { line, kind: self.variables()? }))
        } else {
            Some(Box::new(Stmt { line, kind: Kind::Expr(self.expression()?) }))
        };
        self.need(";")?;
        let test = if self.is(";") { None } else { Some(self.expression()?) };
        self.need(";")?;
        let step = if self.is(")") { None } else { Some(self.expression()?) };
        self.need(")")?;
        Ok(Kind::For { init, test, step, body: self.loop_body()? })
    }

    fn function(&mut self) -> Result<(), CompileError> {
        if self.locals.is_some() || self.depth > 1 {
            return self.error("a function can't be defined inside another or inside a block");
        }
        let Some(Tok::Word(name)) = self.peek().cloned() else { return self.expected("the function's name") };
        self.at += 1;
        let lower = name.to_lowercase();
        self.need("(")?;
        let mut params: Vec<String> = Vec::new();
        self.locals = Some(Vec::new());
        while !self.eat(")") {
            if !params.is_empty() {
                self.need(",")?;
            }
            let Some(Tok::Word(p)) = self.peek().cloned() else { return self.expected("a parameter") };
            if params.contains(&p.to_lowercase()) {
                return self.error(format!("the parameter '{p}' is there twice"));
            }
            self.declared()?;
            params.push(p.to_lowercase());
        }
        let loops = std::mem::take(&mut self.loops);
        self.deeper()?;
        let body = self.block()?;
        self.depth -= 1;
        self.loops = loops;
        let locals = self.locals.take().unwrap_or_default();
        if let Some(slot) = self.own.iter().position(|n| *n == lower).and_then(|i| self.functions.get_mut(i)) {
            *slot = Some(Function { name, params: params.len(), locals, body });
        }
        Ok(())
    }

    fn expression(&mut self) -> Result<Expr, CompileError> {
        self.deeper()?;
        let first = self.binary(0)?;
        let e = if self.is("?") {
            let mut arms = Vec::new();
            let mut test = first;
            loop {
                self.need("?")?;
                let then = self.expression()?;
                self.need(":")?;
                arms.push((test, then));
                if arms.len() > MAX_ITEMS {
                    return self.error("a ? : has too many branches");
                }
                let next = self.binary(0)?;
                if self.is("?") {
                    test = next;
                } else {
                    break Expr::Pick(arms, Box::new(self.assignment(next)?));
                }
            }
        } else {
            self.assignment(first)?
        };
        self.depth -= 1;
        Ok(e)
    }

    fn assignment(&mut self, target: Expr) -> Result<Expr, CompileError> {
        let op = match self.peek() {
            Some(Tok::Op("=")) => None,
            Some(Tok::Op(o @ ("+=" | "-=" | "*=" | "/=" | "%=" | "|=" | "&=" | "^=" | "<<=" | ">>=" | ">>>="))) => {
                o.strip_suffix('=').and_then(Op::of).map(|o| o.0)
            }
            _ => return Ok(target),
        };
        self.assignable(&target)?;
        self.at += 1;
        let value = self.expression()?;
        Ok(Expr::Assign(Box::new(target), op, Box::new(value)))
    }

    fn assignable(&self, target: &Expr) -> Result<(), CompileError> {
        match target {
            Expr::Var(_) => Ok(()),
            Expr::Path(of, _) if !matches!(**of, Expr::Feature | Expr::Field(_) | Expr::Global(_)) => Ok(()),
            Expr::Field(_) | Expr::Path(..) | Expr::Feature => self.error("a feature can't be changed"),
            _ => self.error("only a variable or an item of an array or dictionary can be assigned to"),
        }
    }

    fn binary(&mut self, least: u8) -> Result<Expr, CompileError> {
        let mut left = self.unary()?;
        while let Some(Tok::Op(o)) = self.peek()
            && let Some((op, level)) = Op::of(o)
            && level >= least
        {
            self.at += 1;
            let right = self.binary(level + 1)?;
            left = match left {
                Expr::Chain(first, mut rest) if rest.first().is_some_and(|(o, _)| o.level() == level) => {
                    if rest.len() >= MAX_ITEMS {
                        return self.error("an expression has too many terms");
                    }
                    rest.push((op, right));
                    Expr::Chain(first, rest)
                }
                left => Expr::Chain(Box::new(left), vec![(op, right)]),
            };
        }
        Ok(left)
    }

    fn unary(&mut self) -> Result<Expr, CompileError> {
        let sign = match self.peek() {
            Some(Tok::Op("!")) => Sign::Not,
            Some(Tok::Op("-")) => Sign::Minus,
            Some(Tok::Op("+")) => Sign::Plus,
            Some(Tok::Op("~")) => Sign::BitNot,
            Some(Tok::Op(o @ ("++" | "--"))) => {
                let by = if *o == "++" { 1.0 } else { -1.0 };
                self.at += 1;
                self.deeper()?;
                let target = self.unary()?;
                self.depth -= 1;
                self.assignable(&target)?;
                return Ok(Expr::Step(Box::new(target), by, false));
            }
            _ => return self.postfix(),
        };
        self.at += 1;
        self.deeper()?;
        let e = self.unary()?;
        self.depth -= 1;
        Ok(match (sign, e) {
            (Sign::Minus, Expr::Num(n)) => Expr::Num(-n),
            (sign, e) => Expr::Sign(sign, Box::new(e)),
        })
    }

    fn postfix(&mut self) -> Result<Expr, CompileError> {
        let base = self.primary()?;
        let mut path = Vec::new();
        loop {
            if path.len() > MAX_ITEMS {
                return self.error("an expression has too many terms");
            }
            if self.eat(".") {
                let Some(Tok::Word(w)) = self.peek().cloned() else { return self.expected("a name") };
                self.at += 1;
                path.push(Access::Name(w));
            } else if self.eat("[") {
                let e = self.expression()?;
                self.need("]")?;
                path.push(if let Expr::Text(t) = e { Access::Name(t) } else { Access::Index(e) });
            } else if self.is("(") && !path.is_empty() {
                return self.error("Arcade has no methods: a function is called by its name");
            } else {
                break;
            }
            if let Some(Access::Name(n)) = path.last() {
                self.out.zm |= n.eq_ignore_ascii_case("z") || n.eq_ignore_ascii_case("m");
            }
        }
        let e = if path.is_empty() { base } else { Expr::Path(Box::new(base), path) };
        // As in JavaScript, `++` on the next line belongs to what follows it.
        if let Some(Tok::Op(o @ ("++" | "--"))) = self.peek()
            && !self.after_newline()
        {
            let by = if *o == "++" { 1.0 } else { -1.0 };
            self.assignable(&e)?;
            self.at += 1;
            return Ok(Expr::Step(Box::new(e), by, true));
        }
        Ok(e)
    }

    /// `$feature`, `$view` or another profile variable, with the name read after the first two.
    fn dollar(&mut self, name: &str) -> Result<Expr, CompileError> {
        let next = |i: usize| self.toks.get(self.at + i);
        // `.name`, or `["name"]`: the name, where it is, and how many tokens it takes.
        let named = match (next(0), next(1), next(2)) {
            (Some(Token { tok: Tok::Op("."), span: from, .. }), Some(Token { tok: Tok::Word(w), span, .. }), _) => {
                Some((w.clone(), (from.0, span.1, true), 2))
            }
            (Some(Token { tok: Tok::Op("["), .. }), Some(Token { tok: Tok::Text(w), span, .. }), Some(Token { tok: Tok::Op("]"), .. })) => {
                Some((w.clone(), (span.0, span.1, false), 3))
            }
            _ => None,
        };
        match (name, named) {
            ("feature", Some((field, span, n))) => {
                self.at += n;
                Ok(Expr::Field(field_ref(&mut self.out.fields, &field, Some(span))))
            }
            ("feature", None) => {
                // `$feature[name]` can be any field, but not the shape.
                if self.is("[") {
                    self.out.reads_all = true;
                } else {
                    self.bare += 1;
                }
                Ok(Expr::Feature)
            }
            ("view", Some((prop, _, n))) => {
                self.at += n;
                if prop.eq_ignore_ascii_case("scale") {
                    self.out.scale = true;
                    return Ok(Expr::Scale);
                }
                Ok(self.unsupported(&format!("$view.{prop}")))
            }
            ("view", None) => Ok(self.unsupported("$view")),
            _ => {
                if !catalog::GLOBALS.contains(&name) {
                    return self.error(format!("Arcade has no '${name}'"));
                }
                let i = self.out.globals.iter().position(|g| **g == *name).unwrap_or(self.out.globals.len());
                if i == self.out.globals.len() {
                    self.out.globals.push(name.into());
                }
                Ok(Expr::Global(i))
            }
        }
    }

    fn primary(&mut self) -> Result<Expr, CompileError> {
        let Some(tok) = self.peek().cloned() else { return self.expected("a value") };
        self.at += 1;
        Ok(match tok {
            Tok::Num(n) => Expr::Num(n),
            Tok::Text(t) => Expr::Text(t),
            Tok::Template(texts, parts) => {
                let mut out = Vec::new();
                let mut parts = parts.into_iter();
                for t in texts {
                    if !t.is_empty() {
                        out.push(Expr::Text(t));
                    }
                    if let Some(part) = parts.next() {
                        out.push(self.template_part(part)?);
                    }
                }
                Expr::Template(out)
            }
            Tok::Dollar(name) => self.dollar(&name)?,
            Tok::Op("(") => {
                let e = self.expression()?;
                self.need(")")?;
                e
            }
            Tok::Op("[") => Expr::Array(self.list("]")?),
            Tok::Op("{") => self.dictionary()?,
            Tok::Word(w) => self.word(&w)?,
            Tok::Op(_) => {
                self.at -= 1;
                return self.expected("a value");
            }
        })
    }

    /// The expression of a `${…}`, whose tokens were read with the template's.
    fn template_part(&mut self, part: Vec<Token>) -> Result<Expr, CompileError> {
        let outer = std::mem::replace(&mut self.toks, part);
        let at = std::mem::take(&mut self.at);
        let e = self.expression();
        let ended = if self.at < self.toks.len() { self.expected("'}'") } else { Ok(()) };
        self.toks = outer;
        self.at = at;
        let e = e?;
        ended?;
        Ok(e)
    }

    /// Expressions separated by commas, up to `end`. A comma may come last.
    fn list(&mut self, end: &str) -> Result<Vec<Expr>, CompileError> {
        let mut out = Vec::new();
        while !self.eat(end) {
            if !out.is_empty() {
                self.need(",")?;
                if self.eat(end) {
                    break;
                }
            }
            if out.len() >= MAX_ITEMS {
                return self.error("a list has too many items");
            }
            out.push(self.expression()?);
        }
        Ok(out)
    }

    fn dictionary(&mut self) -> Result<Expr, CompileError> {
        let mut out: Vec<(Arc<str>, Expr)> = Vec::new();
        while !self.eat("}") {
            if !out.is_empty() {
                self.need(",")?;
                if self.eat("}") {
                    break;
                }
            }
            if out.len() >= MAX_ITEMS {
                return self.error("a dictionary has too many items");
            }
            let key: Arc<str> = match self.peek().cloned() {
                Some(Tok::Word(w)) => w,
                Some(Tok::Text(t)) => t,
                Some(Tok::Num(n)) => super::format::number(n).into(),
                _ => return self.expected("a key"),
            };
            self.at += 1;
            if !self.is(":") && !matches!(self.toks.get(self.at.wrapping_sub(1)).map(|t| &t.tok), Some(Tok::Word(_))) {
                return self.expected("':'");
            }
            // `{name}` is `{name: name}`.
            let value = if self.eat(":") { self.expression()? } else { self.word(&key)? };
            out.push((key, value));
        }
        Ok(Expr::Dict(out))
    }

    /// A name: a constant, a call, a variable or a function.
    fn word(&mut self, w: &str) -> Result<Expr, CompileError> {
        let name = w.to_lowercase();
        match name.as_str() {
            "true" => return Ok(Expr::Bool(true)),
            "false" => return Ok(Expr::Bool(false)),
            "null" => return Ok(Expr::Null),
            "import" => return Err(CompileError::Import { line: self.line() }),
            _ if reserved(&name) => {
                self.at -= 1;
                return self.expected("a value");
            }
            _ => {}
        }
        let slot = self.slot(&name);
        let own = self.own.iter().position(|n| *n == name);
        if self.eat("(") {
            return self.call(w, slot, own);
        }
        if let Some(slot) = slot {
            return Ok(Expr::Var(slot));
        }
        if let Some(i) = own {
            return Ok(Expr::Own(i));
        }
        match name.as_str() {
            "pi" => return Ok(Expr::Num(std::f64::consts::PI)),
            "infinity" => return Ok(Expr::Num(f64::INFINITY)),
            "nan" => return Ok(Expr::Num(f64::NAN)),
            "textformatting" => {
                self.need(".")?;
                let text = match self.peek() {
                    Some(Tok::Word(w)) => match w.to_ascii_lowercase().as_str() {
                        "newline" => "\n",
                        "tab" => "\t",
                        "doublequote" => "\"",
                        "singlequote" => "'",
                        "forwardslash" => "/",
                        "backwardslash" | "backslash" => "\\",
                        _ => return self.expected("a TextFormatting constant"),
                    },
                    _ => return self.expected("a TextFormatting constant"),
                };
                self.at += 1;
                return Ok(Expr::Text(text.into()));
            }
            _ => {}
        }
        if let Some((_, f, ..)) = catalog::function(&name) {
            return Ok(Expr::BuiltIn(f));
        }
        // Declared further on, or a mistake: told once the whole script is read.
        let line = self.toks.get(self.at.saturating_sub(1)).map_or(1, |t| t.line);
        self.global(name, Some(line)).map(|i| Expr::Var(Slot::Global(i)))
    }

    /// A call, after its `(`.
    fn call(&mut self, w: &str, slot: Option<Slot>, own: Option<usize>) -> Result<Expr, CompileError> {
        let line = self.line();
        let wrong = |message: String| Err(CompileError::Syntax { line, message });
        let mut args = Vec::new();
        // Where the text each argument is alone is, for the fields calls name.
        let mut texts = Vec::new();
        while !self.eat(")") {
            if !args.is_empty() {
                self.need(",")?;
                if self.eat(")") {
                    break;
                }
            }
            if args.len() >= MAX_ITEMS {
                return self.error("a call has too many arguments");
            }
            let span = self.toks.get(self.at).map(|t| (t.span.0, t.span.1, false));
            args.push(self.expression()?);
            texts.push(span);
        }
        let built_in = catalog::function(w);
        if let Some(slot) = slot {
            return Ok(Expr::CallVar(slot, built_in.map(|f| f.1), args));
        }
        if let Some(i) = own {
            return Ok(Expr::CallOwn(i, args));
        }
        let Some((name, f, min, max)) = built_in else {
            if let Some(name) = catalog::unsupported(w) {
                return Ok(self.unsupported(name));
            }
            return wrong(format!("Arcade has no function '{w}'{}", catalog::closest(w)));
        };
        if args.len() < min || args.len() > max {
            let n = match (min, max) {
                (a, b) if a == b => a.to_string(),
                (a, usize::MAX) => format!("{a} or more"),
                (a, b) => format!("{a} to {b}"),
            };
            return wrong(format!("{name} takes {n} argument{}, not {}", if n == "1" { "" } else { "s" }, args.len()));
        }
        self.reads(f, &args, &texts);
        Ok(Expr::Call(f, args))
    }

    /// Notes what a call reads: a feature given to most functions is read whole, but some read
    /// only its shape or the fields they name.
    fn reads(&mut self, f: F, args: &[Expr], texts: &[Option<(usize, usize, bool)>]) {
        self.out.clock |= f.reads_clock(args.len());
        self.out.codes |= f.reads_codes();
        self.out.geodetic_area |= f == F::AreaGeodetic;
        let whole = args.iter().filter(|a| matches!(a, Expr::Feature)).count();
        if whole == 0 {
            return;
        }
        if f.reads_only_shape() {
            self.out.geometry = true;
            self.bare -= whole;
            return;
        }
        if !matches!(args.first(), Some(Expr::Feature)) || whole > 1 {
            return;
        }
        let text = |i: usize| match (args.get(i), texts.get(i)) {
            (Some(Expr::Text(t)), Some(span)) => Some((t.clone(), *span)),
            _ => None,
        };
        match f {
            F::SubtypeCode | F::SubtypeName | F::Subtypes | F::Schema | F::TypeOf | F::GdbVersion | F::TimeReceived => self.bare -= 1,
            F::Domain | F::DomainCode | F::DomainName => {
                if let Some((name, span)) = text(1) {
                    field_ref(&mut self.out.fields, &name, span);
                    self.bare -= 1;
                }
            }
            F::HasKey | F::HasValue | F::DefaultValue => {
                if let Some((name, span)) = text(1) {
                    field_ref(&mut self.out.asked, &name, span);
                    self.bare -= 1;
                }
            }
            F::Expects => {
                let mut names = Vec::new();
                for (i, a) in args.iter().enumerate().skip(1) {
                    match a {
                        Expr::Text(t) => names.push((t.clone(), texts.get(i).copied().flatten())),
                        Expr::Array(items) => {
                            names.extend(items.iter().filter_map(|e| if let Expr::Text(t) = e { Some((t.clone(), None)) } else { None }))
                        }
                        _ => {}
                    }
                }
                // `Expects($feature, '*')` asks for every field, as a feature read whole does.
                if names.iter().any(|(n, _)| n.contains('*')) {
                    self.out.reads_all = true;
                } else {
                    for (n, span) in names {
                        field_ref(&mut self.out.asked, &n, span);
                    }
                }
                self.bare -= 1;
            }
            _ => {}
        }
    }
}

/// Words that can't name a variable.
fn reserved(w: &str) -> bool {
    const WORDS: &[&str] = &[
        "var", "if", "else", "for", "while", "function", "return", "break", "continue", "in", "of", "true", "false", "null", "import",
        "export",
    ];
    WORDS.iter().any(|k| k.eq_ignore_ascii_case(w))
}
