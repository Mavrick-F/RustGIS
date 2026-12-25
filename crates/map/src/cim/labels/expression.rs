//! Label expressions into RustGIS's expression language.

use std::fmt::Write as _;

/// What a label expression came to.
#[derive(Debug, Default, PartialEq)]
pub(in crate::cim) struct Text {
    /// The field it shows, or the first one it reads; empty for none.
    pub field: String,
    /// The text as an expression; none shows the field alone.
    pub expr: Option<String>,
    /// Formatting tags that hold for the whole text.
    pub bold: bool,
    pub italic: bool,
    /// How many formatting tags were left out.
    pub tags: usize,
    /// The script couldn't be read: `field` stands for the text.
    pub unread: bool,
}

/// Longest script looked at (a longer one is left out).
const MAX_SCRIPT: usize = 60_000;
/// Deepest nesting of brackets and calls read.
const MAX_DEPTH: usize = 40;
/// The most parts a named step of a script comes to: each can use the ones before it twice.
const MAX_PARTS: usize = 300;

/// Text as a literal of the expression language.
pub(in crate::cim) fn literal(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// A field's name as the expression language quotes it.
pub(in crate::cim) fn field_name(s: &str) -> String {
    format!("\"{}\"", s.replace('"', "\"\""))
}

/// Reads `source`, written in `engine` (`Arcade`, `VBScript`, `JScript` or `Python`).
pub(in crate::cim) fn read(engine: &str, source: &str) -> Text {
    let source = source.trim();
    if source.is_empty() {
        return Text::default();
    }
    if source.len() > MAX_SCRIPT {
        return Text { unread: true, ..Text::default() };
    }
    let arcade = engine.eq_ignore_ascii_case("Arcade") || engine.is_empty();
    let (plain, tags) = without_tags(source);
    let mut text = if arcade { arcade_text(&plain) } else { script_text(engine, &plain) };
    text.tags = tags.left_out;
    // A tag round the whole text is a property of the class.
    if tags.bold && !text.unread {
        text.bold = true;
    }
    if tags.italic && !text.unread {
        text.italic = true;
    }
    text
}

fn arcade_text(source: &str) -> Text {
    let source = source.trim().trim_end_matches(';').trim_end();
    if let Some(e) = parse(source, Syntax::Arcade) {
        return from_expr(e);
    }
    Text { field: first_arcade_field(source), expr: Some(format!("arcade({})", literal(source))), ..Text::default() }
}

fn script_text(engine: &str, source: &str) -> Text {
    let syntax = if engine.eq_ignore_ascii_case("VBScript") { Syntax::Vb } else { Syntax::Python };
    let python = || if syntax == Syntax::Python { steps(source) } else { None };
    match body(source, syntax).and_then(|b| parse(b, syntax)).or_else(python) {
        Some(e) => from_expr(e),
        None => Text { field: first_bracketed(source), unread: true, ..Text::default() },
    }
}

/// The expression a one-line `FindLabel` returns, or `source` itself where it has no function.
fn body(source: &str, syntax: Syntax) -> Option<&str> {
    let lower = source.to_ascii_lowercase();
    match syntax {
        Syntax::Vb if lower.starts_with("function") => {
            let open = source.get(source.find(')')? + 1..)?.trim();
            let end = open.to_ascii_lowercase().rfind("end function")?;
            let line = open.get(..end)?.trim();
            let (name, value) = line.split_once('=')?;
            (name.trim().eq_ignore_ascii_case("FindLabel") && !value.trim().contains('\n')).then(|| value.trim())
        }
        Syntax::Python if lower.starts_with("def ") => {
            let open = source.get(source.find(')')? + 1..)?.trim_start().strip_prefix(':')?.trim();
            let value = open.strip_prefix("return")?;
            (value.starts_with([' ', '(', '\t']) && !value.trim().contains('\n')).then(|| value.trim())
        }
        Syntax::Python if lower.starts_with("function") => {
            // JScript: function FindLabel ( [A] ) { return [A]; }
            let open = source.get(source.find(')')? + 1..)?.trim().strip_prefix('{')?.trim().strip_suffix('}')?.trim();
            let value = open.strip_prefix("return")?.trim().trim_end_matches(';').trim_end();
            (!value.contains([';', '\n'])).then_some(value)
        }
        _ => Some(source),
    }
}

/// What a Python `FindLabel` of plain steps returns: names given a value, then `return`.
fn steps(source: &str) -> Option<Expr> {
    if !source.starts_with("def ") {
        return None;
    }
    let open = source.get(source.find(')')? + 1..)?.trim_start().strip_prefix(':')?;
    let mut names: Vec<(String, Expr)> = Vec::new();
    let mut lines = open.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#'));
    while let Some(line) = lines.next() {
        if let Some(value) = line.strip_prefix("return").filter(|v| v.starts_with([' ', '(', '\t'])) {
            return if lines.next().is_none() { parse_with(value, Syntax::Python, names) } else { None };
        }
        let (name, value) = line.split_once('=')?;
        // A name can say its type: `x: str = …`.
        let name = name.split(':').next().unwrap_or_default().trim();
        if !is_name(name) || names.len() >= MAX_DEPTH {
            return None;
        }
        let value = parse_with(value, Syntax::Python, names.clone())?;
        if value.size() > MAX_PARTS {
            return None;
        }
        names.retain(|(n, _)| n != name);
        names.push((name.to_string(), value));
    }
    None
}

fn is_name(s: &str) -> bool {
    s.starts_with(|c: char| c.is_alphabetic() || c == '_') && s.chars().all(|c| c.is_alphanumeric() || c == '_')
}

fn from_expr(e: Expr) -> Text {
    let mut field = String::new();
    e.first_field(&mut field);
    let expr = match &e {
        Expr::Field(_) => None,
        _ => Some(e.sql()),
    };
    Text { field, expr, ..Text::default() }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Syntax {
    Arcade,
    Vb,
    Python,
}

#[derive(Clone, Debug)]
enum Expr {
    Field(String),
    Text(String),
    Number(String),
    Join(Vec<Expr>),
    Call(&'static str, Vec<Expr>),
}

impl Expr {
    /// How many parts it has.
    fn size(&self) -> usize {
        match self {
            Expr::Join(all) | Expr::Call(_, all) => all.iter().map(Expr::size).sum::<usize>() + 1,
            _ => 1,
        }
    }

    fn first_field(&self, out: &mut String) {
        if !out.is_empty() {
            return;
        }
        match self {
            Expr::Field(f) => out.clone_from(f),
            Expr::Join(all) | Expr::Call(_, all) => all.iter().for_each(|e| e.first_field(out)),
            Expr::Text(_) | Expr::Number(_) => {}
        }
    }

    fn sql(&self) -> String {
        let call = |name: &str, args: &[Expr]| {
            let args: Vec<String> = args.iter().map(Expr::sql).collect();
            format!("{name}({})", args.join(", "))
        };
        match self {
            Expr::Field(f) => field_name(f),
            Expr::Text(t) => literal(t),
            Expr::Number(n) => n.clone(),
            Expr::Join(all) => call("concat", all),
            Expr::Call(name, args) => call(name, args),
        }
    }

    fn is_text(&self) -> bool {
        matches!(
            self,
            Expr::Text(_) | Expr::Join(_) | Expr::Call("upper" | "lower" | "trim" | "to_string" | "left" | "right" | "replace", _)
        )
    }
}

/// Reads an expression made of fields, text, joins and a few text functions; `None` for any other.
fn parse(source: &str, syntax: Syntax) -> Option<Expr> {
    parse_with(source, syntax, Vec::new())
}

/// The same with the `names` a script gave values before.
fn parse_with(source: &str, syntax: Syntax, names: Vec<(String, Expr)>) -> Option<Expr> {
    let chars: Vec<char> = source.chars().collect();
    let mut p = Parser { chars, at: 0, syntax, names };
    let e = p.join(0)?;
    p.space();
    (p.at == p.chars.len()).then_some(e)
}

struct Parser {
    chars: Vec<char>,
    at: usize,
    syntax: Syntax,
    names: Vec<(String, Expr)>,
}

impl Parser {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.at).copied()
    }

    fn take(&mut self, c: char) -> bool {
        self.space();
        let is = self.peek() == Some(c);
        self.at += usize::from(is);
        is
    }

    fn space(&mut self) {
        while self.peek().is_some_and(char::is_whitespace) {
            self.at += 1;
        }
    }

    fn word(&mut self) -> String {
        let from = self.at;
        while self.peek().is_some_and(|c| c.is_alphanumeric() || c == '_') {
            self.at += 1;
        }
        self.chars.get(from..self.at).unwrap_or_default().iter().collect()
    }

    fn join(&mut self, depth: usize) -> Option<Expr> {
        if depth > MAX_DEPTH {
            return None;
        }
        let mut all = vec![self.term(depth)?];
        let mut plus = false;
        loop {
            if self.syntax == Syntax::Vb && self.take('&') {
            } else if self.take('+') {
                plus = true;
            } else {
                break;
            }
            all.push(self.term(depth)?);
        }
        if all.len() == 1 {
            return all.pop();
        }
        // In Arcade, + adds until there is text: only the first or the second makes it a join for sure.
        if self.syntax == Syntax::Arcade && plus && !all.iter().take(2).any(Expr::is_text) {
            return None;
        }
        Some(Expr::Join(all))
    }

    fn term(&mut self, depth: usize) -> Option<Expr> {
        self.space();
        let mut e = match self.peek()? {
            '(' => {
                self.at += 1;
                let e = self.join(depth + 1)?;
                if !self.take(')') {
                    return None;
                }
                e
            }
            '"' => Expr::Text(self.quoted('"')?),
            '\'' if self.syntax != Syntax::Vb => Expr::Text(self.quoted('\'')?),
            '[' if self.syntax != Syntax::Arcade => {
                let from = self.at + 1;
                let len = self.chars.get(from..)?.iter().position(|c| *c == ']')?;
                self.at = from + len + 1;
                let name: String = self.chars.get(from..from + len)?.iter().collect();
                Expr::Field(name.trim().to_string())
            }
            '$' if self.syntax == Syntax::Arcade => self.feature()?,
            c if c.is_ascii_digit() => {
                let from = self.at;
                while self.peek().is_some_and(|c| c.is_ascii_digit() || c == '.') {
                    self.at += 1;
                }
                let n: String = self.chars.get(from..self.at)?.iter().collect();
                n.parse::<f64>().ok()?;
                Expr::Number(n)
            }
            'f' | 'F' if self.syntax == Syntax::Python && matches!(self.chars.get(self.at + 1), Some('"' | '\'')) => {
                self.at += 1;
                let quote = self.peek()?;
                let text = self.quoted(quote)?;
                self.filled(&text)?
            }
            c if c.is_alphabetic() || c == '_' => self.named(depth)?,
            _ => return None,
        };
        // Python's text methods.
        while self.syntax == Syntax::Python && self.peek() == Some('.') {
            self.at += 1;
            let name = match self.word().as_str() {
                "upper" => "upper",
                "lower" => "lower",
                "strip" => "trim",
                "replace" => "replace",
                _ => return None,
            };
            if name == "replace" {
                let args = self.arguments(depth)?;
                e = Expr::Call(name, std::iter::once(e).chain(args).collect());
                if !matches!(&e, Expr::Call(_, all) if all.len() == 3) {
                    return None;
                }
                continue;
            }
            if !(self.take('(') && self.take(')')) {
                return None;
            }
            e = Expr::Call(name, vec![e]);
        }
        Some(e)
    }

    /// A formatted string of Python: `text` with the fields and names in its braces.
    fn filled(&self, text: &str) -> Option<Expr> {
        let mut all = Vec::new();
        let mut rest = text;
        while let Some((before, after)) = rest.split_once('{') {
            let (inside, more) = after.split_once('}')?;
            // Doubled braces and number formats aren't read.
            if before.contains('}') || inside.contains(['{', ':', '!']) || all.len() > MAX_PARTS {
                return None;
            }
            if !before.is_empty() {
                all.push(Expr::Text(before.to_string()));
            }
            all.push(parse_with(inside, Syntax::Python, self.names.clone())?);
            rest = more;
        }
        if rest.contains('}') {
            return None;
        }
        if !rest.is_empty() || all.is_empty() {
            all.push(Expr::Text(rest.to_string()));
        }
        Some(Expr::Join(all))
    }

    /// The arguments of a call, its brackets included.
    fn arguments(&mut self, depth: usize) -> Option<Vec<Expr>> {
        if !self.take('(') {
            return None;
        }
        let mut args = vec![self.join(depth + 1)?];
        while self.take(',') {
            args.push(self.join(depth + 1)?);
        }
        self.take(')').then_some(args)
    }

    /// `$feature.NAME` or `$feature["NAME"]`.
    fn feature(&mut self) -> Option<Expr> {
        self.at += 1;
        if !self.word().eq_ignore_ascii_case("feature") {
            return None;
        }
        let name = if self.take('.') {
            self.word()
        } else if self.take('[') {
            self.space();
            let quote = self.peek().filter(|c| matches!(c, '"' | '\''))?;
            let name = self.quoted(quote)?;
            if !self.take(']') {
                return None;
            }
            name
        } else {
            return None;
        };
        (!name.is_empty()).then_some(Expr::Field(name))
    }

    /// A constant or a call.
    fn named(&mut self, depth: usize) -> Option<Expr> {
        let word = self.word();
        let lower = word.to_ascii_lowercase();
        let constant = match (self.syntax, lower.as_str()) {
            (Syntax::Vb, "vbnewline" | "vbcrlf" | "vblf" | "vbcr") => Some("\n"),
            (Syntax::Vb, "vbtab") => Some("\t"),
            (Syntax::Arcade, "textformatting") if self.take('.') => Some(match self.word().to_ascii_lowercase().as_str() {
                "newline" => "\n",
                "doublequote" => "\"",
                "singlequote" => "'",
                "forwardslash" => "/",
                "backwardslash" => "\\",
                _ => return None,
            }),
            _ => None,
        };
        if let Some(c) = constant {
            return Some(Expr::Text(c.to_string()));
        }
        if let Some((_, value)) = self.names.iter().find(|(n, _)| *n == word) {
            return Some(value.clone());
        }
        let name = match (self.syntax, lower.as_str()) {
            (Syntax::Vb, "left") => "left",
            (Syntax::Vb, "right") => "right",
            (Syntax::Vb, "replace") => "replace",
            (Syntax::Vb, "ucase") | (Syntax::Arcade, "upper") => "upper",
            (Syntax::Vb, "lcase") | (Syntax::Arcade, "lower") => "lower",
            (Syntax::Vb | Syntax::Arcade, "trim") => "trim",
            (Syntax::Vb, "cstr") | (Syntax::Python, "str" | "unicode") => "to_string",
            (Syntax::Vb | Syntax::Python, "round") => "round",
            _ => return None,
        };
        let mut args = self.arguments(depth)?;
        let wanted = match name {
            "left" | "right" => 2..=2,
            "replace" => 3..=3,
            "round" => 1..=2,
            _ => 1..=1,
        };
        if !wanted.contains(&args.len()) {
            return None;
        }
        if name == "round" {
            let first = args.remove(0);
            args.insert(0, Expr::Call("to_real", vec![first]));
        }
        Some(Expr::Call(name, args))
    }

    fn quoted(&mut self, quote: char) -> Option<String> {
        self.at += 1;
        let mut out = String::new();
        loop {
            let c = self.peek()?;
            self.at += 1;
            if c == quote {
                if self.syntax == Syntax::Vb && self.peek() == Some(quote) {
                    self.at += 1;
                    out.push(quote);
                    continue;
                }
                return Some(out);
            }
            if c == '\\' && self.syntax != Syntax::Vb {
                let next = self.peek()?;
                self.at += 1;
                match next {
                    'n' => out.push('\n'),
                    't' => out.push('\t'),
                    'r' => {}
                    '\\' | '"' | '\'' | '/' => out.push(next),
                    _ => return None,
                }
                continue;
            }
            out.push(c);
        }
    }
}

/// The first field a script reads in brackets.
fn first_bracketed(source: &str) -> String {
    let inside = source.split_once('[').and_then(|(_, rest)| rest.split_once(']')).map(|(name, _)| name.trim());
    inside.filter(|n| !n.is_empty() && !n.contains(['"', '\'', '\n'])).unwrap_or_default().to_string()
}

/// The first field an Arcade script reads.
fn first_arcade_field(source: &str) -> String {
    let lower = source.to_ascii_lowercase();
    let rest = lower.find("$feature").and_then(|i| source.get(i..));
    let mut p = Parser { chars: rest.unwrap_or_default().chars().take(400).collect(), at: 0, syntax: Syntax::Arcade, names: Vec::new() };
    match p.feature() {
        Some(Expr::Field(f)) => f,
        _ => String::new(),
    }
}

/// The names of ArcGIS's text formatting tags.
const TAGS: &[&str] =
    &["acp", "bol", "_bol", "chr", "clr", "fnt", "ita", "_ita", "lin", "link", "scp", "sub", "sup", "und", "wrd", "alc", "cap", "chs"];

#[derive(Debug, Default)]
struct Tags {
    bold: bool,
    italic: bool,
    left_out: usize,
}

/// `source` without its text formatting tags, and what they said: one bold or italic tag round
/// the whole text is kept as such, the others are counted.
fn without_tags(source: &str) -> (String, Tags) {
    let mut tags = Tags::default();
    let mut out = String::with_capacity(source.len());
    let mut rest = source;
    // The opening tags with their name, and whether only quotes come before them.
    let mut opened: Vec<(String, bool)> = Vec::new();
    let mut last_close = 0;
    while let Some(i) = rest.find('<') {
        let (before, from) = rest.split_at(i);
        out.push_str(before);
        let inner = from.get(1..).unwrap_or_default();
        let name: String = inner.trim_start_matches('/').chars().take_while(|c| c.is_ascii_alphabetic() || *c == '_').collect();
        let name = name.to_ascii_lowercase();
        match from.find('>') {
            Some(end) if TAGS.contains(&name.as_str()) && end < 400 => {
                if inner.starts_with('/') {
                    last_close = out.len();
                } else {
                    let first = out.chars().all(|c| matches!(c, '"' | '\'' | ' '));
                    opened.push((name, first));
                }
                rest = from.get(end + 1..).unwrap_or_default();
            }
            _ => {
                out.push('<');
                rest = inner;
            }
        }
    }
    out.push_str(rest);
    let closes_last = out.get(last_close..).is_some_and(|t| t.chars().all(|c| matches!(c, '"' | '\'' | ' ' | ';')));
    for (i, (name, first)) in opened.iter().enumerate() {
        let whole = *first && closes_last && opened.iter().skip(i + 1).all(|(_, f)| *f);
        match name.as_str() {
            "bol" if whole => tags.bold = true,
            "ita" if whole => tags.italic = true,
            _ => tags.left_out += 1,
        }
    }
    (out, tags)
}

/// Text outside an expression (a layout's) without its formatting tags: whether it is bold and
/// slanted as a whole, and how many other tags were left out.
pub(in crate::cim) fn untagged(text: &str) -> (String, bool, bool, usize) {
    let (text, tags) = without_tags(text);
    (text, tags.bold, tags.italic, tags.left_out)
}

/// `text` as it reads in a note: one line, cut short.
pub(in crate::cim) fn shown(text: &str) -> String {
    let mut out = String::new();
    for (i, w) in text.split_whitespace().enumerate() {
        if out.chars().count() > 60 {
            let _ = write!(out, "…");
            break;
        }
        if i > 0 {
            out.push(' ');
        }
        out.extend(w.chars().take(60));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn expr(engine: &str, source: &str) -> (String, Option<String>) {
        let t = read(engine, source);
        assert!(!t.unread, "{source}");
        (t.field, t.expr)
    }

    #[test]
    fn a_plain_field_labels_by_the_field() {
        for (engine, source) in [
            ("Arcade", "$feature.Town"),
            ("Arcade", "$feature[\"Town\"];"),
            ("VBScript", " [Town] "),
            ("Python", "[Town]"),
            ("JScript", "function FindLabel ( [Town] ) { return [Town]; }"),
            ("Python", "def FindLabel ( [Town] ):\n  return [Town]"),
        ] {
            assert_eq!(expr(engine, source), ("Town".into(), None), "{source}");
        }
    }

    #[test]
    fn joins_become_concat() {
        let made = |s: &str| Some(s.to_string());
        assert_eq!(expr("VBScript", "\"to \" & [D] & \"m\"").1, made("concat('to ', \"D\", 'm')"));
        assert_eq!(expr("VBScript", "\"5\"\"\" & vbNewLine & UCase([D])").1, made("concat('5\"', '\n', upper(\"D\"))"));
        assert_eq!(expr("Python", "[A] + ' / ' + str([B]).upper()").1, made("concat(\"A\", ' / ', upper(to_string(\"B\")))"));
        assert_eq!(expr("Arcade", "$feature.A + ' (' + $feature.B + ')'").1, made("concat(\"A\", ' (', \"B\", ')')"));
        assert_eq!(expr("VBScript", "Function FindLabel ( [A] )\n  FindLabel = [A] & \"°\"\nEnd Function").1, made("concat(\"A\", '°')"));
        assert_eq!(expr("Arcade", "'it\\'s'"), (String::new(), made("'it''s'")));
    }

    #[test]
    fn text_functions_and_plain_steps_are_read() {
        let made = |s: &str| Some(s.to_string());
        assert_eq!(expr("VBScript", "Left([A], 24)").1, made("left(\"A\", 24)"));
        assert_eq!(expr("VBScript", "Replace([A], \"_\", \" \")").1, made("replace(\"A\", '_', ' ')"));
        assert_eq!(expr("VBScript", "Round([A], 1) & \" m\"").1, made("concat(round(to_real(\"A\"), 1), ' m')"));
        assert_eq!(expr("Python", "[A].replace('_', ' ')").1, made("replace(\"A\", '_', ' ')"));
        let script = "def FindLabel([A], [B]):\n  # two lines\n  a: str = [A]\n  b = round(float, 1)\n  return f'{a}\\n{[B]} m'";
        assert!(read("Python", script).unread, "a name that has no value");
        let script = script.replace("round(float, 1)", "[B]").replace("{[B]}", "{b}");
        assert_eq!(expr("Python", &script), ("A".into(), made("concat(\"A\", '\n', \"B\", ' m')")));
        for no in ["f'{[A]:.2f}'", "f'{{[A]}}'", "[A].replace('_')", "def FindLabel([A]):\n  x = [A]"] {
            assert!(read("Python", no).unread, "{no}");
        }
        assert!(read("VBScript", "Left([A])").unread);
        let doubling = (0..39).map(|i| format!("  a{} = a{i} + a{i}\n", i + 1)).collect::<String>();
        assert!(read("Python", &format!("def FindLabel([A]):\n  a0 = [A]\n{doubling}  return a39")).unread);
    }

    #[test]
    fn other_arcade_is_kept_for_the_interpreter() {
        let t = read("Arcade", "Round($feature.level, 1)");
        assert_eq!((t.field.as_str(), t.expr.as_deref()), ("level", Some("arcade('Round($feature.level, 1)')")));
        let t = read("Arcade", "$feature.A + $feature.B + 'x'");
        assert_eq!(t.expr.as_deref(), Some("arcade('$feature.A + $feature.B + ''x''')"));
    }

    #[test]
    fn a_script_that_isnt_read_keeps_its_first_field() {
        let t = read("Python", "def FindLabel ( [A], [B] ):\n  if [B]:\n    return [A]\n  return x");
        assert_eq!((t.field.as_str(), t.unread, t.expr), ("A", true, None));
        assert!(read("VBScript", "[A] * 2").unread);
        assert!(read("Python", &"(".repeat(5000)).unread);
        assert!(read("Python", &"x".repeat(MAX_SCRIPT + 1)).unread);
    }

    #[test]
    fn tags_are_taken_out_and_counted() {
        let t = read("VBScript", "\"<BOL>\" & [A] & \"</BOL>\"");
        assert_eq!((t.bold, t.tags, t.expr.as_deref()), (true, 0, Some("concat('', \"A\", '')")));
        let t = read("VBScript", "[A] & \"<FNT name='Wingdings' size='10'>\" & \"x\" & \"</FNT>\"");
        assert_eq!((t.bold, t.tags, t.expr.as_deref()), (false, 1, Some("concat(\"A\", '', 'x', '')")));
        let t = read("Arcade", "IIf($feature.A < 3, 'low', 'high')");
        assert_eq!((t.tags, t.expr.as_deref()), (0, Some("arcade('IIf($feature.A < 3, ''low'', ''high'')')")));
    }

    #[test]
    fn notes_show_a_short_line() {
        assert_eq!(shown("a\n  b"), "a b");
        assert!(shown(&"word ".repeat(100)).chars().count() < 130);
    }
}
