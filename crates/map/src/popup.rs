//! What a click on a layer's feature shows: a title, texts, tables of fields and pictures, with
//! values computed by Arcade scripts. A layer without a pop-up of its own shows all its fields.
//!
//! Titles, texts and addresses are templates: `{NAME}` is a field's value and `{expression/tag}`
//! the result of the pop-up's script named `tag`.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;

use rustgis_data::arcade::{self, Codes, Context, Domain, Row};
use rustgis_data::{Dataset, ValueRef, progress};
use serde::{Deserialize, Serialize};

use crate::design::{Design, DomainKind};
use crate::{Layer, Map};

/// The most parts, scripts and rows a pop-up has: further ones of a file aren't shown.
pub const MAX_PARTS: usize = 64;
pub const MAX_SCRIPTS: usize = 200;
pub const MAX_ROWS: usize = 1000;
/// Bytes of what a template is filled in to.
pub const MAX_TEXT: usize = 64 << 10;

/// A layer's own pop-up.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Popup {
    /// A click passes the layer over.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub off: bool,
    /// Its title, a template; empty for the feature's name.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub title: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub scripts: Vec<Script>,
    /// From the top down.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub parts: Vec<Part>,
}

impl Popup {
    /// Its scripts, the parts' own among them.
    fn sources(&self) -> impl Iterator<Item = &str> {
        let own = self.parts.iter().filter_map(|p| if let Part::Arcade { script, .. } = p { Some(script.as_str()) } else { None });
        self.scripts.iter().map(|s| s.arcade.as_str()).chain(own)
    }
}

/// An Arcade script whose result a template or a table names as `expression/name`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Script {
    pub name: String,
    /// What a table calls it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub title: String,
    pub arcade: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Part {
    Text(Vec<Run>),
    Fields {
        #[serde(default, skip_serializing_if = "String::is_empty")]
        title: String,
        /// None: every field of the layer.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        rows: Vec<FieldRow>,
    },
    Image {
        #[serde(default, skip_serializing_if = "String::is_empty")]
        title: String,
        url: String,
        /// The page a click on it opens.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        link: String,
    },
    /// A script that gives a text (`{type: 'text', text: …}`) or a table (`{type: 'fields', …}`).
    Arcade {
        #[serde(default, skip_serializing_if = "String::is_empty")]
        title: String,
        script: String,
    },
}

/// A stretch of text, a template; its line breaks are in it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Run {
    pub text: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub bold: bool,
    /// The page a click on it opens.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub link: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FieldRow {
    /// A field's name, or `expression/name`.
    pub field: String,
    /// What it is called here; empty for its alias.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub label: String,
    /// How its numbers are written, as a pattern: `#,##0.00`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub format: String,
}

/// A pop-up filled in for a feature.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Shown {
    /// Empty when the pop-up sets none.
    pub title: String,
    pub parts: Vec<ShownPart>,
    /// What couldn't be shown and why, each once.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub problems: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ShownPart {
    Text(Vec<Run>),
    Fields { title: String, rows: Vec<(String, String)> },
    Image { title: String, url: String, link: String },
}

/// The text of HTML as a pop-up shows it: its blocks as lines, bold and links kept. `true` when it
/// had colours, fonts, sizes or an alignment besides, which aren't.
pub fn html(source: &str) -> (Vec<Part>, bool) {
    let mut out = Html::default();
    let mut rest = source;
    while let Some(at) = rest.find('<') {
        let (text, tail) = rest.split_at(at);
        out.text(text);
        // A `<` that opens no tag is text.
        let tag = tail.get(1..).filter(|t| t.starts_with(|c: char| c.is_ascii_alphabetic() || c == '/' || c == '!'));
        let Some((tag, after)) = tag.and_then(|t| t.split_once('>')) else {
            out.text("<");
            rest = tail.get(1..).unwrap_or_default();
            // Nothing closes any further tag.
            if !rest.contains('>') {
                break;
            }
            continue;
        };
        rest = after;
        out.tag(tag);
    }
    out.text(rest);
    out.flush();
    let styled = out.styled && !out.parts.is_empty();
    (out.parts, styled)
}

#[derive(Default)]
struct Html {
    parts: Vec<Part>,
    runs: Vec<Run>,
    bold: Vec<(String, bool)>,
    links: Vec<String>,
    /// In a tag whose content isn't shown.
    hidden: usize,
    styled: bool,
    /// Between a block's end and the next text.
    ended: bool,
}

impl Html {
    fn text(&mut self, text: &str) {
        if self.hidden > 0 || text.is_empty() {
            return;
        }
        let mut plain = String::new();
        for c in text.chars() {
            if !c.is_whitespace() || c == '\u{a0}' {
                plain.push(c);
            } else if !plain.ends_with(' ') {
                plain.push(' ');
            }
        }
        if self.ended || self.runs.last().is_none_or(|r| r.text.ends_with(['\n', ' '])) {
            plain = plain.trim_start_matches(' ').to_string();
        }
        if plain.is_empty() {
            return;
        }
        if std::mem::take(&mut self.ended) {
            self.push("\n");
        }
        // Entities last: a space one names stays.
        self.push(&entities(&plain));
    }

    fn push(&mut self, text: &str) {
        let bold = self.bold.iter().any(|(_, b)| *b);
        let link = self.links.last().cloned().unwrap_or_default();
        match self.runs.last_mut() {
            Some(r) if (r.bold, &r.link) == (bold, &link) => r.text.push_str(text),
            _ => self.runs.push(Run { text: text.to_string(), bold, link }),
        }
    }

    fn tag(&mut self, tag: &str) {
        let closes = tag.starts_with('/');
        let tag = tag.trim_start_matches('/');
        let name: String = tag.chars().take_while(char::is_ascii_alphanumeric).map(|c| c.to_ascii_lowercase()).collect();
        let style = attribute(tag, "style").unwrap_or_default().to_ascii_lowercase().replace(' ', "");
        let looks = ["color:", "font-family:", "font-size:", "text-align:", "background:", "font-style:", "text-decoration:"];
        self.styled |= looks.iter().any(|k| style.contains(k)) || matches!(name.as_str(), "font" | "i" | "em" | "u");
        match name.as_str() {
            "head" | "style" | "script" | "title" => {
                self.hidden = if closes { self.hidden.saturating_sub(1) } else { self.hidden + 1 };
            }
            _ if self.hidden > 0 => return,
            "br" => {
                self.ended = false;
                self.push("\n");
            }
            "p" | "div" | "tr" | "li" | "ul" | "ol" | "table" | "figure" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "hr" => {
                self.ended = self.runs.last().is_some_and(|r| !r.text.ends_with('\n'));
            }
            // A row's cells stand apart.
            "td" | "th" if closes => self.push("  "),
            "img" => {
                if let Some(url) = attribute(tag, "src") {
                    self.flush();
                    let title = attribute(tag, "alt").unwrap_or_default();
                    self.parts.push(Part::Image { title, url, link: self.links.last().cloned().unwrap_or_default() });
                }
            }
            "a" if closes => {
                self.links.pop();
            }
            "a" => self.links.push(attribute(tag, "href").unwrap_or_default()),
            _ => {}
        }
        let own = matches!(name.as_str(), "b" | "strong" | "th" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6");
        if own || matches!(name.as_str(), "span" | "p" | "div" | "td") {
            if closes {
                if let Some(i) = self.bold.iter().rposition(|(n, _)| *n == name) {
                    self.bold.truncate(i);
                }
            } else if self.bold.len() < 256 {
                self.bold.push((name, own || style.contains("font-weight:bold")));
            }
        }
    }

    /// Ends the text so far as a part of its own.
    fn flush(&mut self) {
        self.ended = false;
        let mut runs = std::mem::take(&mut self.runs);
        while let Some(last) = runs.last_mut() {
            last.text.truncate(last.text.trim_end().len());
            if !last.text.is_empty() {
                break;
            }
            runs.pop();
        }
        if !runs.is_empty() {
            self.parts.push(Part::Text(runs));
        }
    }
}

/// The value of a tag's attribute, quoted or not.
fn attribute(tag: &str, key: &str) -> Option<String> {
    let mut rest = tag;
    loop {
        let (before, after) = rest.split_once('=')?;
        let name = before.trim_end().rsplit(char::is_whitespace).next().unwrap_or_default();
        let after = after.trim_start();
        let (value, next) = match after.chars().next() {
            Some(q @ ('"' | '\'')) => after.get(1..)?.split_once(q)?,
            _ => after.split_once(char::is_whitespace).unwrap_or((after, "")),
        };
        if name.eq_ignore_ascii_case(key) {
            return Some(entities(value));
        }
        rest = next;
    }
}

/// `text` with the entities HTML writers use read.
fn entities(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        let (before, tail) = rest.split_at(at);
        out.push_str(before);
        let after = tail.get(1..).unwrap_or_default();
        let read = after.char_indices().take(10).find(|(_, c)| *c == ';').and_then(|(end, _)| {
            let c = entity(after.get(..end)?)?;
            Some((c, after.get(end + 1..)?))
        });
        match read {
            Some((c, next)) => {
                out.push(c);
                rest = next;
            }
            None => {
                out.push('&');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

fn entity(name: &str) -> Option<char> {
    Some(match name {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" => '\'',
        "nbsp" => '\u{a0}',
        "copy" => '©',
        "reg" => '®',
        "deg" => '°',
        "ndash" => '–',
        "mdash" => '—',
        "bull" => '•',
        "hellip" => '…',
        _ => {
            let n = name.strip_prefix('#')?;
            let code = match n.strip_prefix(['x', 'X']) {
                Some(hex) => u32::from_str_radix(hex, 16),
                None => n.parse(),
            };
            char::from_u32(code.ok()?)?
        }
    })
}

/// The names a template stands for (`NAME`, `expression/tag`), in their order.
pub fn names(template: &str) -> Vec<&str> {
    let mut out = Vec::new();
    pieces(template, |p| {
        if let Piece::Name(n) = p {
            out.push(n);
        }
    });
    out
}

enum Piece<'a> {
    Text(&'a str),
    Name(&'a str),
}

fn pieces<'a>(template: &'a str, mut each: impl FnMut(Piece<'a>)) {
    let mut rest = template;
    while let Some(at) = rest.find('{') {
        let (before, tail) = rest.split_at(at);
        each(Piece::Text(before));
        // To the brace that closes it, with none opened between.
        let after = tail.get(1..).unwrap_or_default();
        let end = after.find(['{', '}']).filter(|e| after.get(*e..).is_some_and(|t| t.starts_with('}')));
        let name = end.and_then(|e| after.get(..e)).map(str::trim).filter(|n| !n.is_empty());
        match (name, end) {
            (Some(name), Some(end)) => {
                each(Piece::Name(name));
                rest = after.get(end + 1..).unwrap_or_default();
            }
            _ => {
                each(Piece::Text("{"));
                rest = after;
            }
        }
    }
    each(Piece::Text(rest));
}

/// The coded values, ranges and subtypes of a layer, for the functions that read them.
pub fn codes(design: &Design) -> Codes {
    let domain = |d: &crate::design::Domain| match &d.kind {
        DomainKind::Coded(codes) => Domain { field: d.field.clone(), codes: codes.clone(), ..Domain::default() },
        DomainKind::Range { min, max } => Domain { field: d.field.clone(), range: Some((*min, *max)), ..Domain::default() },
    };
    Codes {
        domains: design.domains.iter().map(domain).collect(),
        subtype_field: design.subtypes.as_ref().map(|s| s.field.clone()),
        subtypes: design.subtypes.iter().flat_map(|s| &s.subtypes).map(|s| (s.code, s.name.clone())).collect(),
    }
}

/// The pop-up of `layer` filled in for a row; `None` when it has none of its own, and when the run
/// it is part of is cancelled. Its scripts run here, each to its step limit at most
/// ([`arcade::Limits`]); a window fills it in on a thread of its own ([`Question`]).
pub fn show(map: &Map, layer: &Layer, row: usize, scale: f64) -> Option<Shown> {
    Question::new(map, layer, row, scale)?.answer().ok()
}

/// All that filling in a layer's own pop-up for one feature reads, taken from the map so that it
/// can be done on another thread. The rows are shared with the layers, not copied.
pub struct Question {
    popup: Popup,
    dataset: Dataset,
    design: Design,
    row: usize,
    scale: f64,
    /// The map's layers as scripts read them; none when no script does.
    tables: Vec<(String, Arc<Dataset>)>,
}

impl Question {
    /// `None` when the layer has no pop-up of its own, or not that row.
    pub fn new(map: &Map, layer: &Layer, row: usize, scale: f64) -> Option<Question> {
        let popup = layer.popup.clone()?;
        layer.dataset.features.row(row)?;
        let mut tables = Vec::new();
        let reads = |s: &str| {
            let s = s.to_ascii_lowercase();
            ["featureset", "$layer", "$map"].iter().any(|w| s.contains(w))
        };
        if popup.sources().any(reads) {
            // A layer read a view at a time would answer for the rows in view alone, so it isn't
            // among them.
            let whole = |l: &&Layer| !l.dataset.windowed && !l.is_raster();
            let own = std::iter::once(layer).filter(whole).map(|l| ("$layer".to_string(), Arc::new(l.dataset.clone())));
            tables.extend(own.chain(map.layers.iter().filter(whole).map(|l| (l.name.clone(), Arc::new(l.dataset.clone())))));
        }
        Some(Question { popup, dataset: layer.dataset.clone(), design: layer.design.clone(), row, scale, tables })
    }

    /// Whether scripts run to answer it: without any, filling it in only writes out a row.
    pub fn runs_scripts(&self) -> bool {
        self.popup.sources().next().is_some()
    }

    /// The pop-up filled in. It counts its parts for the progress and looks at Cancel between them
    /// and within each script.
    pub fn answer(&self) -> rustgis_data::Result<Shown> {
        let fill = Fill {
            layers: self.tables.iter().map(|(n, d)| (n.as_str(), d.clone())).collect(),
            asked: self,
            codes: codes(&self.design),
            problems: RefCell::default(),
            known: RefCell::default(),
        };
        let parts = || self.popup.parts.iter().take(MAX_PARTS);
        progress::begin(parts().count() + 1);
        let title = fill.template(&self.popup.title);
        progress::step(1)?;
        let mut shown = Vec::new();
        for part in parts() {
            fill.part(part, &mut shown);
            progress::step(1)?;
        }
        Ok(Shown { title: title.trim().to_string(), parts: shown, problems: fill.problems.into_inner() })
    }
}

struct Fill<'a> {
    asked: &'a Question,
    layers: Vec<(&'a str, Arc<Dataset>)>,
    codes: Codes,
    problems: RefCell<Vec<String>>,
    /// The scripts' results so far.
    known: RefCell<HashMap<String, String>>,
}

impl Fill<'_> {
    fn problem(&self, text: String) {
        let mut all = self.problems.borrow_mut();
        if all.len() < 20 && !all.contains(&text) {
            all.push(text);
        }
    }

    fn template(&self, template: &str) -> String {
        let mut out = String::new();
        pieces(template, |p| {
            let text = match p {
                Piece::Text(t) => t.to_string(),
                Piece::Name(n) => self.named(n, "").unwrap_or_default(),
            };
            if out.len() + text.len() <= MAX_TEXT {
                out.push_str(&text);
            } else {
                self.problem("a text too long to show is cut".into());
            }
        });
        out
    }

    /// The text of a field or a script's result; `None` when there is no such thing.
    fn named(&self, name: &str, format: &str) -> Option<String> {
        if let Some(tag) = script_name(name) {
            return self.script(tag);
        }
        let (ds, design) = (&self.asked.dataset, &self.asked.design);
        let Some(i) = ds.field_index(name) else {
            // A database's own numbering isn't kept, so nobody misses it.
            if !["objectid", "fid", "oid"].iter().any(|own| name.eq_ignore_ascii_case(own)) {
                self.problem(format!("no field named {name}"));
            }
            return None;
        };
        let value = ds.value(self.asked.row, i);
        if let Some(said) = design.domain(name).and_then(|d| d.describe(value)) {
            return Some(said.to_string());
        }
        if let (Some(subtypes), Some(code)) = (design.subtypes.as_ref().filter(|s| s.field.eq_ignore_ascii_case(name)), value.as_f64())
            && let Some(own) = subtypes.subtypes.iter().find(|s| s.code as f64 == code)
        {
            return Some(own.name.clone());
        }
        let number = if format.is_empty() || !matches!(value, ValueRef::Int(_) | ValueRef::Float(_)) { None } else { value.as_f64() };
        Some(number.and_then(|n| arcade::number_text(n, format).ok()).unwrap_or_else(|| value.to_string()))
    }

    fn script(&self, tag: &str) -> Option<String> {
        if let Some(t) = self.known.borrow().get(tag) {
            return Some(t.clone());
        }
        let Some(script) = self.asked.popup.scripts.iter().take(MAX_SCRIPTS).find(|s| s.name.eq_ignore_ascii_case(tag)) else {
            self.problem(format!("no expression named {tag}"));
            return None;
        };
        let what = if script.title.is_empty() { tag } else { &script.title };
        let text = self.run(&script.arcade, what).map(|v| v.to_text()).unwrap_or_default();
        self.known.borrow_mut().insert(tag.to_string(), text.clone());
        Some(text)
    }

    fn run(&self, source: &str, what: &str) -> Option<arcade::Value> {
        let what = if what.is_empty() { "an expression" } else { what };
        let result = arcade::read(source).map_err(|e| e.to_string()).and_then(|program| {
            let row = Row { ds: &self.asked.dataset, row: self.asked.row };
            let ctx = Context {
                feature: Some(&row),
                scale: Some(self.asked.scale),
                codes: Some(&self.codes),
                layers: &self.layers,
                ..Context::default()
            };
            program.eval(&ctx).map_err(|e| e.to_string())
        });
        result.map_err(|e| self.problem(format!("{what}: {e}"))).ok()
    }

    fn part(&self, part: &Part, out: &mut Vec<ShownPart>) {
        match part {
            Part::Text(runs) => {
                let fill = |r: &Run| Run { text: self.template(&r.text), bold: r.bold, link: self.template(&r.link) };
                let runs: Vec<Run> = runs.iter().take(MAX_ROWS).map(fill).collect();
                if runs.iter().any(|r| !r.text.trim().is_empty()) {
                    out.push(ShownPart::Text(runs));
                }
            }
            Part::Fields { title, rows } => {
                let rows = if rows.is_empty() {
                    let all = self.asked.dataset.fields.iter().take(MAX_ROWS);
                    all.filter_map(|f| Some((f.display().to_string(), self.named(&f.name, "")?))).collect()
                } else {
                    rows.iter().take(MAX_ROWS).filter_map(|r| Some((self.label(r), self.named(&r.field, &r.format)?))).collect()
                };
                out.push(ShownPart::Fields { title: self.template(title), rows });
            }
            Part::Image { title, url, link } => {
                let url = self.template(url);
                if !url.trim().is_empty() {
                    out.push(ShownPart::Image { title: self.template(title), url, link: self.template(link) });
                }
            }
            Part::Arcade { title, script } => {
                if let Some(v) = self.run(script, title) {
                    self.given(&v, title, out);
                }
            }
        }
    }

    fn label(&self, row: &FieldRow) -> String {
        if !row.label.is_empty() {
            return row.label.clone();
        }
        if let Some(tag) = script_name(&row.field) {
            let script = self.asked.popup.scripts.iter().find(|s| s.name.eq_ignore_ascii_case(tag) && !s.title.is_empty());
            return script.map_or(tag, |s| &s.title).to_string();
        }
        let ds = &self.asked.dataset;
        ds.field_index(&row.field).and_then(|i| ds.fields.get(i)).map_or(row.field.as_str(), |f| f.display()).to_string()
    }

    /// What a script part gives: a text or a table, as its `type` says.
    fn given(&self, v: &arcade::Value, name: &str, out: &mut Vec<ShownPart>) {
        use arcade::Value as V;
        let text = |v: &V, key: &str| v.get(key).map(V::to_text).unwrap_or_default();
        let shown = |t: &str, out: &mut Vec<ShownPart>| {
            for p in html(t).0 {
                match p {
                    Part::Text(runs) => out.push(ShownPart::Text(runs)),
                    Part::Image { title, url, link } => out.push(ShownPart::Image { title, url, link }),
                    Part::Fields { .. } | Part::Arcade { .. } => {}
                }
            }
        };
        match (v, text(v, "type").as_str()) {
            (V::Null, _) => {}
            (V::Text(t), _) => shown(t, out),
            (_, "text") => shown(&text(v, "text"), out),
            (_, "fields") => {
                shown(&text(v, "description"), out);
                let values = v.get("attributes").unwrap_or(&V::Null);
                let mut rows = Vec::new();
                if let Some(V::Array(infos)) = v.get("fieldInfos") {
                    for info in infos.iter().take(MAX_ROWS).filter(|i| !matches!(i.get("visible"), Some(V::Bool(false)))) {
                        let (field, label) = (text(info, "fieldName"), text(info, "label"));
                        let value = text(values, &field);
                        rows.push((if label.is_empty() { field } else { label }, value));
                    }
                } else if let V::Dictionary(items) = values {
                    rows.extend(items.iter().take(MAX_ROWS).map(|(k, v)| (k.clone(), v.to_text())));
                }
                out.push(ShownPart::Fields { title: text(v, "title"), rows });
            }
            (_, "media") => self.problem("a chart or picture an expression makes isn't shown".into()),
            _ => self.problem(format!("{}: it gives neither a text nor a table", if name.is_empty() { "an expression" } else { name })),
        }
    }
}

/// The `tag` of `expression/tag`.
pub fn script_name(name: &str) -> Option<&str> {
    let (kind, tag) = name.split_once('/')?;
    kind.trim().eq_ignore_ascii_case("expression").then(|| tag.trim())
}

#[cfg(test)]
#[path = "popup_tests.rs"]
mod tests;
