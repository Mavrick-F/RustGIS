//! `cargo xtask saved-fields [--update]`: the order of the fields of the types that are saved.
//!
//! Serde also reads a struct from a list of its fields in order, and files hold such lists, so a
//! field put before another shifts every one after it: the old file is refused, or read wrong.
//! `xtask/saved-fields.txt` holds the order. A new field goes after the ones there, with a serde
//! default. `--update` adds new types and fields that come last, and refuses anything else.
//!
//! It reads the source as `cargo fmt` lays it out, not as the compiler does: types at the top level
//! of `crates/{geom,data,map,engine}/src` that derive both `Serialize` and `Deserialize`, and the
//! enum variants with named fields. A type made by a macro, or read by hand, isn't seen.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

const LIST: &str = "xtask/saved-fields.txt";
const CRATES: &[&str] = &["geom", "data", "map", "engine"];

type Types = BTreeMap<String, Vec<String>>;

pub fn run(root: &Path, args: &[String]) -> Result<(), String> {
    let mut now = Types::new();
    for krate in CRATES {
        let src = root.join("crates").join(krate).join("src");
        let mut files = Vec::new();
        sources(&src, &mut files)?;
        for file in files {
            let text = std::fs::read_to_string(&file).map_err(|e| format!("{}: {e}", file.display()))?;
            let place = file.strip_prefix(&src).unwrap_or(&file).with_extension("");
            let place = place.components().map(|c| c.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/");
            for (name, fields) in types(&text) {
                now.insert(format!("{krate}/{place}::{name}"), fields);
            }
        }
    }
    let path = root.join(LIST);
    let saved = parse(&std::fs::read_to_string(&path).unwrap_or_default());
    let (moved, stale) = compare(&saved, &now);
    if !moved.is_empty() {
        return Err(moved.join("\n"));
    }
    if stale.is_empty() {
        println!("saved-fields: ok ({} types)", now.len());
        return Ok(());
    }
    if args.iter().any(|a| a == "--update") {
        let text: String = now.iter().map(|(name, fields)| format!("{name}: {}\n", fields.join(" "))).collect();
        std::fs::write(&path, text).map_err(|e| format!("{LIST}: {e}"))?;
        println!("wrote {LIST}");
        return Ok(());
    }
    Err(format!("{}\nrun `cargo xtask saved-fields --update` and commit {LIST}", stale.join("\n")))
}

/// The Rust files below `dir` that aren't tests.
fn sources(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    for entry in std::fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))? {
        let path = entry.map_err(|e| e.to_string())?.path();
        let stem = path.file_stem().unwrap_or_default().to_string_lossy().to_string();
        if stem == "tests" || stem.ends_with("_tests") {
            continue;
        }
        if path.is_dir() {
            sources(&path, out)?;
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
    Ok(())
}

fn parse(text: &str) -> Types {
    text.lines()
        .filter_map(|l| l.rsplit_once(':'))
        .map(|(name, fields)| (name.to_string(), fields.split_whitespace().map(str::to_string).collect()))
        .collect()
}

/// What breaks old files, and what only the list lacks or no longer needs.
fn compare(saved: &Types, now: &Types) -> (Vec<String>, Vec<String>) {
    let (mut moved, mut stale) = (Vec::new(), Vec::new());
    for (name, old) in saved {
        match now.get(name) {
            None => stale.push(format!("{name} is in {LIST} but not in the source (moved, renamed or gone)")),
            Some(new) if new == old => {}
            Some(new) if new.starts_with(old) => {
                stale.push(format!("{name} has new fields: {}", new.get(old.len()..).unwrap_or_default().join(" ")))
            }
            Some(new) => {
                let at = old.iter().zip(new).position(|(a, b)| a != b).unwrap_or_else(|| new.len().min(old.len()));
                moved.push(format!(
                    "{name}: field {} was `{}` and is now `{}`. Files saved as lists hold the fields in this order, so old ones stop opening: \
                     put a new field last, with a serde default, and keep a removed one's place",
                    at + 1,
                    old.get(at).map_or("(none)", String::as_str),
                    new.get(at).map_or("(none)", String::as_str),
                ));
            }
        }
    }
    stale.extend(now.keys().filter(|name| !saved.contains_key(*name)).map(|name| format!("{name} is new")));
    (moved, stale)
}

/// The name before a field's `:`, at `indent` spaces.
fn field(line: &str, indent: usize) -> Option<&str> {
    let rest = line.strip_prefix(&" ".repeat(indent)).filter(|r| !r.starts_with([' ', '#', '/']))?;
    let rest = match rest.strip_prefix("pub") {
        Some(r) if r.starts_with('(') => r.split_once(") ")?.1,
        Some(r) if r.starts_with(' ') => r.trim_start(),
        _ => rest,
    };
    let (name, _) = rest.split_once(':')?;
    let name = name.strip_prefix("r#").unwrap_or(name);
    (!name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || c == '_')).then_some(name)
}

/// Whether a field's attributes leave it out of what is read.
fn skipped(attributes: &str) -> bool {
    attributes.contains("serde") && attributes.split(['(', ')', ',', ' ', '\n']).any(|w| w == "skip" || w == "skip_deserializing")
}

/// The saved types of a source file: each struct, and each enum's variant, with its fields in order.
fn types(text: &str) -> Vec<(String, Vec<String>)> {
    let mut out: Vec<(String, Vec<String>)> = Vec::new();
    // The attributes before the line, and the type and variant it is in.
    let (mut attributes, mut inside, mut variant) = (String::new(), None::<(String, bool)>, None::<String>);
    for line in text.lines() {
        let trimmed = line.trim_start();
        let Some((name, is_enum)) = inside.clone() else {
            let head = line
                .strip_prefix("pub(crate) ")
                .or_else(|| line.strip_prefix("pub(super) "))
                .or_else(|| line.strip_prefix("pub "))
                .unwrap_or(line);
            let is_enum = head.starts_with("enum ");
            if let Some(rest) = head.strip_prefix("struct ").or_else(|| head.strip_prefix("enum ")) {
                let words = |w: &str| attributes.split(|c: char| !c.is_alphanumeric()).any(|a| a == w);
                let name: String = rest.chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect();
                if line.ends_with('{') && words("Serialize") && words("Deserialize") {
                    if !is_enum {
                        out.push((name.clone(), Vec::new()));
                    }
                    inside = Some((name, is_enum));
                }
                attributes.clear();
            } else if line.starts_with(['#', ' ', ')']) {
                attributes.push_str(line);
                attributes.push('\n');
            } else if !line.starts_with("//") {
                attributes.clear();
            }
            continue;
        };
        if line == "}" {
            (inside, variant) = (None, None);
            attributes.clear();
            continue;
        }
        if is_enum && variant.is_none() {
            // `Name {` with its fields below, or `Name { a: A, b: B },` on one line.
            let Some((v, fields)) =
                trimmed.split_once(" {").filter(|(v, _)| line.starts_with("    ") && v.chars().all(char::is_alphanumeric))
            else {
                continue;
            };
            let key = format!("{name}::{v}");
            let one_line = fields.split_once('}').map(|(f, _)| f);
            out.push((key.clone(), one_line.map(one_line_fields).unwrap_or_default()));
            if one_line.is_none() {
                variant = Some(key);
            }
            attributes.clear();
            continue;
        }
        let indent = if is_enum { 8 } else { 4 };
        if is_enum && line.starts_with("    }") {
            variant = None;
            attributes.clear();
        } else if let Some(f) = field(line, indent) {
            if !skipped(&attributes)
                && let Some((_, fields)) = out.last_mut()
            {
                fields.push(f.to_string());
            }
            attributes.clear();
        } else if !trimmed.starts_with("//") {
            attributes.push_str(line);
            attributes.push('\n');
        }
    }
    out
}

/// The names in `a: A, b: Vec<(B, C)>`.
fn one_line_fields(text: &str) -> Vec<String> {
    let (mut depth, mut names, mut word) = (0usize, Vec::new(), String::new());
    let mut naming = true;
    for c in text.chars() {
        match c {
            '<' | '(' | '[' => depth += 1,
            '>' | ')' | ']' => depth = depth.saturating_sub(1),
            ':' if depth == 0 && naming => {
                names.push(word.trim().to_string());
                naming = false;
            }
            ',' if depth == 0 => {
                word.clear();
                naming = true;
            }
            _ if depth == 0 && naming => word.push(c),
            _ => {}
        }
    }
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    const SOURCE: &str = r#"
/// A saved one.
#[derive(Clone, Serialize, Deserialize)]
#[serde(
    default
)]
pub struct Saved {
    /// First: a note.
    pub a: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) b: Option<u8>,
    #[serde(skip)]
    pub cache: u8,
    #[serde(
        default,
        deserialize_with = "de"
    )]
    r#type: Vec<(u8, u8)>,
}

#[derive(Serialize)]
pub struct WrittenOnly {
    pub a: u8,
}

#[derive(Serialize, Deserialize)]
pub enum Kind {
    Plain,
    Short { x: f64, y: Vec<(u8, u8)> },
    Long {
        #[serde(default)]
        one: u8,
        two: u8,
    },
    Last(u8),
}
"#;

    fn of(fields: &str) -> Types {
        parse(&format!("map/lib::Saved: {fields}\n"))
    }

    #[test]
    fn the_saved_types_and_their_fields_are_read_in_order() {
        let found: Vec<String> = types(SOURCE).iter().map(|(n, f)| format!("{n}: {}", f.join(" "))).collect();
        assert_eq!(found, ["Saved: a b type", "Kind::Short: x y", "Kind::Long: one two"]);
    }

    #[test]
    fn a_field_anywhere_but_last_is_refused_and_one_at_the_end_only_listed() {
        let old = of("a b");
        for broken in ["a new b", "new a b", "b a", "a", "a new"] {
            let (moved, _) = compare(&old, &of(broken));
            assert_eq!(moved.len(), 1, "{broken}");
        }
        let (moved, stale) = compare(&old, &of("a b new"));
        assert!(moved.is_empty() && stale == ["map/lib::Saved has new fields: new"], "{stale:?}");
        assert_eq!(compare(&old, &old), (Vec::new(), Vec::new()));
    }

    /// The source as it is, so a plain `cargo test` finds a field put before others too.
    #[test]
    fn the_saved_types_keep_the_order_of_the_list() {
        run(&crate::root(), &[]).unwrap();
    }
}
