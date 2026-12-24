//! Reads Arcade text into tokens. Keywords are found in any letter case, as ArcGIS Pro reads them
//! (`Var`, `If`, `Return`).

use super::CompileError;
use std::sync::Arc;

#[derive(Clone, Debug, PartialEq)]
pub(super) enum Tok {
    /// A name or keyword, as written.
    Word(Arc<str>),
    /// `$name`, lower case without its sigil.
    Dollar(Arc<str>),
    Num(f64),
    Text(Arc<str>),
    /// A template literal: its pieces of text, and between them each `${…}` read into tokens.
    Template(Vec<Arc<str>>, Vec<Vec<Token>>),
    /// An operator or punctuation mark.
    Op(&'static str),
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Token {
    pub tok: Tok,
    /// The line it is on, from 1.
    pub line: u32,
    /// Whether a line break comes before it.
    pub newline: bool,
    /// Where it is in the source, in bytes.
    pub span: (usize, usize),
}

/// Longest first, so `>>>` isn't read as `>>` and `>`.
const OPS: &[&str] = &[
    ">>>=", "===", "!==", ">>>", "<<=", ">>=", "...", "==", "!=", "<=", ">=", "&&", "||", "++", "--", "+=", "-=", "*=", "/=", "%=", "|=",
    "&=", "^=", "<<", ">>", "(", ")", "[", "]", "{", "}", ",", ";", ":", ".", "?", "+", "-", "*", "/", "%", "<", ">", "=", "!", "&", "|",
    "^", "~",
];

/// Template literals inside template literals, at most.
const MAX_TEMPLATES: usize = 8;

pub(super) fn lex(src: &str) -> Result<Vec<Token>, CompileError> {
    let mut lexer = Lexer { src, at: 0, line: 1 };
    lexer.tokens(false, 0)
}

struct Lexer<'a> {
    src: &'a str,
    at: usize,
    line: u32,
}

impl Lexer<'_> {
    fn rest(&self) -> &str {
        self.src.get(self.at..).unwrap_or("")
    }

    fn peek(&self) -> Option<char> {
        self.rest().chars().next()
    }

    fn bump(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.at += c.len_utf8();
        if c == '\n' {
            self.line += 1;
        }
        Some(c)
    }

    fn error(&self, message: impl Into<String>) -> CompileError {
        CompileError::Syntax { line: self.line, message: message.into() }
    }

    /// Tokens to the end, or to the `}` that closes a template's `${`.
    fn tokens(&mut self, in_template: bool, depth: usize) -> Result<Vec<Token>, CompileError> {
        let mut out = Vec::new();
        let mut braces = 0usize;
        let mut newline = true;
        loop {
            let Some(c) = self.peek() else {
                if in_template {
                    return Err(self.error("a ${ in a template literal is not closed"));
                }
                return Ok(out);
            };
            // A byte order mark counts as a space.
            if c.is_whitespace() || c == '\u{feff}' {
                newline |= c == '\n' || c == '\r';
                self.bump();
                continue;
            }
            if self.rest().starts_with("//") {
                while self.peek().is_some_and(|c| c != '\n' && c != '\r') {
                    self.bump();
                }
                continue;
            }
            if self.rest().starts_with("/*") {
                self.at += 2;
                loop {
                    if self.rest().starts_with("*/") {
                        self.at += 2;
                        break;
                    }
                    match self.bump() {
                        Some(c) => newline |= c == '\n',
                        None => return Err(self.error("a /* comment is not closed")),
                    }
                }
                continue;
            }
            let (line, start) = (self.line, self.at);
            let tok = match c {
                '0'..='9' => self.number()?,
                '.' if self.rest().chars().nth(1).is_some_and(|c| c.is_ascii_digit()) => self.number()?,
                '"' | '\'' => {
                    self.bump();
                    Tok::Text(self.text(c)?.into())
                }
                '`' => {
                    self.bump();
                    self.template(depth)?
                }
                '$' => {
                    self.bump();
                    let name = self.word();
                    if name.is_empty() {
                        return Err(self.error("a name is missing after $"));
                    }
                    Tok::Dollar(name.to_ascii_lowercase().into())
                }
                c if c.is_alphabetic() || c == '_' => Tok::Word(self.word().into()),
                _ => {
                    let Some(op) = OPS.iter().find(|op| self.rest().starts_with(**op)) else {
                        return Err(self.error(format!("unexpected '{c}'")));
                    };
                    if in_template {
                        match *op {
                            "{" => braces += 1,
                            "}" if braces == 0 => {
                                self.at += 1;
                                return Ok(out);
                            }
                            "}" => braces -= 1,
                            _ => {}
                        }
                    }
                    self.at += op.len();
                    Tok::Op(op)
                }
            };
            out.push(Token { tok, line, newline, span: (start, self.at) });
            newline = false;
        }
    }

    fn word(&mut self) -> String {
        let end = self.rest().find(|c: char| !(c.is_alphanumeric() || c == '_')).unwrap_or(self.rest().len());
        let word = self.rest().get(..end).unwrap_or("").to_string();
        self.at += end;
        word
    }

    fn number(&mut self) -> Result<Tok, CompileError> {
        let rest = self.rest();
        let lower = rest.get(..2).unwrap_or("").to_ascii_lowercase();
        if let Some(radix) = [("0x", 16), ("0b", 2), ("0o", 8)].iter().find(|(p, _)| *p == lower).map(|(_, r)| *r) {
            let digits: String = rest.chars().skip(2).take_while(|c| c.is_digit(radix)).collect();
            let n = digits.chars().filter_map(|c| c.to_digit(radix)).fold(0.0, |n, d| n * f64::from(radix) + f64::from(d));
            if digits.is_empty() {
                return Err(self.error("a number is not written correctly"));
            }
            self.at += 2 + digits.len();
            return Ok(Tok::Num(n));
        }
        let b = rest.as_bytes();
        let digits = |mut i: usize| {
            while b.get(i).is_some_and(u8::is_ascii_digit) {
                i += 1;
            }
            i
        };
        let mut i = digits(0);
        if b.get(i) == Some(&b'.') {
            i = digits(i + 1);
        }
        if matches!(b.get(i), Some(b'e' | b'E')) {
            let sign = usize::from(matches!(b.get(i + 1), Some(b'+' | b'-')));
            let end = digits(i + 1 + sign);
            if end > i + 1 + sign {
                i = end;
            }
        }
        let n = rest.get(..i).and_then(|t| t.parse::<f64>().ok());
        let glued = rest.get(i..).and_then(|t| t.chars().next()).is_some_and(|c| c.is_alphanumeric() || c == '_');
        match n {
            Some(n) if !glued => {
                self.at += i;
                Ok(Tok::Num(n))
            }
            _ => Err(self.error("a number is not written correctly")),
        }
    }

    /// What follows a backslash.
    fn escape(&mut self, out: &mut String) -> Result<(), CompileError> {
        match self.bump() {
            None => return Err(self.error("a text is not closed")),
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some('b') => out.push('\u{8}'),
            Some('f') => out.push('\u{c}'),
            Some('v') => out.push('\u{b}'),
            Some('0') => out.push('\0'),
            // A line continued.
            Some('\n') => {}
            Some(c @ ('u' | 'x')) => {
                let n = if c == 'u' { 4 } else { 2 };
                let hex = self.rest().get(..n).unwrap_or("").to_string();
                let code = u32::from_str_radix(&hex, 16).ok().filter(|_| hex.bytes().all(|b| b.is_ascii_hexdigit()));
                let Some(mut code) = code else { return Err(self.error(format!("\\{c} needs {n} hexadecimal digits"))) };
                self.at += n;
                // A character past U+FFFF is written as two.
                if (0xD800..0xDC00).contains(&code)
                    && let Some(low) =
                        self.rest().strip_prefix("\\u").and_then(|r| r.get(..4)).and_then(|h| u32::from_str_radix(h, 16).ok())
                    && (0xDC00..0xE000).contains(&low)
                {
                    self.at += 6;
                    code = 0x10000 + ((code - 0xD800) << 10) + (low - 0xDC00);
                }
                out.push(char::from_u32(code).unwrap_or(char::REPLACEMENT_CHARACTER));
            }
            Some(c) => out.push(c),
        }
        Ok(())
    }

    fn text(&mut self, quote: char) -> Result<String, CompileError> {
        let line = self.line;
        let mut out = String::new();
        loop {
            match self.bump() {
                Some(c) if c == quote => return Ok(out),
                Some('\\') => self.escape(&mut out)?,
                Some('\n') | None => {
                    return Err(CompileError::Syntax { line, message: "a text is not closed".into() });
                }
                Some(c) => out.push(c),
            }
        }
    }

    fn template(&mut self, depth: usize) -> Result<Tok, CompileError> {
        if depth >= MAX_TEMPLATES {
            return Err(self.error("template literals are nested too deeply"));
        }
        let line = self.line;
        let (mut texts, mut parts) = (Vec::new(), Vec::new());
        let mut out = String::new();
        loop {
            if self.rest().starts_with("${") {
                self.at += 2;
                texts.push(std::mem::take(&mut out).into());
                parts.push(self.tokens(true, depth + 1)?);
                continue;
            }
            match self.bump() {
                Some('`') => {
                    texts.push(out.into());
                    return Ok(Tok::Template(texts, parts));
                }
                Some('\\') => self.escape(&mut out)?,
                Some(c) => out.push(c),
                None => return Err(CompileError::Syntax { line, message: "a template literal is not closed".into() }),
            }
        }
    }
}
