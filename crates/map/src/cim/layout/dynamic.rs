//! Dynamic text: a layout text's `<dyn …/>` tags as RustGIS's `{tokens}`.

/// A text with its tags replaced, and what couldn't be: each kind of tag left out or written in
/// another form.
#[derive(Debug, Default, PartialEq)]
pub(super) struct Dynamic {
    pub text: String,
    pub dropped: Vec<String>,
    pub approximated: Vec<String>,
}

/// Most tags read in one text.
const MAX_TAGS: usize = 200;

/// Braces in the layout's own text, which would read as tokens.
pub(super) fn own(text: &str) -> String {
    text.replace('{', "(").replace('}', ")")
}

/// Replaces the tags in `source`. `page_name` is the field naming the pages of the layout's map
/// series.
pub(super) fn read(source: &str, page_name: Option<&str>) -> Dynamic {
    let mut out = Dynamic::default();
    let mut rest = source;
    for _ in 0..MAX_TAGS {
        // (ASCII lowercase keeps the byte positions.)
        let Some(at) = rest.to_ascii_lowercase().find("<dyn") else { break };
        let (before, from) = rest.split_at(at);
        out.text.push_str(&own(before));
        let Some((tag, after)) = tag_of(from) else {
            out.text.push_str(&own(from));
            return out;
        };
        put(&mut out, &tag, page_name);
        rest = after;
    }
    out.text.push_str(&own(rest));
    out
}

/// The attributes of the tag `from` starts with, and what comes after it.
fn tag_of(from: &str) -> Option<(Vec<(String, String)>, &str)> {
    let mut attributes = Vec::new();
    let mut rest = from.get(4..)?;
    loop {
        rest = rest.trim_start();
        if let Some(after) = rest.strip_prefix("/>") {
            return Some((attributes, after));
        }
        if let Some(after) = rest.strip_prefix('>') {
            // `<dyn …>shown</dyn>`: what it last showed goes with it.
            let end = after.to_ascii_lowercase().find("</dyn>");
            return Some((attributes, end.and_then(|e| after.get(e + 6..)).unwrap_or(after)));
        }
        let (name, value) = rest.split_once('=')?;
        let value = value.trim_start();
        let quote = value.chars().next().filter(|c| matches!(c, '"' | '\''))?;
        let (value, after) = value.get(1..)?.split_once(quote)?;
        attributes.push((name.trim().to_ascii_lowercase(), unescaped(value)));
        rest = after;
    }
}

fn unescaped(v: &str) -> String {
    v.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&amp;", "&")
}

fn put(out: &mut Dynamic, tag: &[(String, String)], page_name: Option<&str>) {
    let get = |key: &str| tag.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str()).unwrap_or_default();
    let lower = |key: &str| get(key).trim().to_ascii_lowercase();
    let (kind, property) = (lower("type"), lower("property"));
    // Written in RustGIS's own format rather than the tag's.
    let mut own_format = false;
    let token = match (kind.as_str(), property.as_str()) {
        ("page", "attribute") => page_name.filter(|n| n.eq_ignore_ascii_case(get("field").trim())).map(|_| "{pageName}"),
        ("page", "name") => Some("{pageName}"),
        ("page", "number" | "index" | "") => Some("{page}"),
        ("page", "count") => Some("{pages}"),
        ("layout", "name") => Some("{layout}"),
        ("mapframe", "mapname") => Some("{map}"),
        ("mapframe", "name") => None,
        ("mapframe", "scale") => {
            own_format = true;
            Some("{scale}")
        }
        ("mapframe", "center") => {
            own_format = true;
            Some("{center}")
        }
        ("mapframe", "sr") if lower("srproperty") == "name" => Some("{crs}"),
        ("date", _) => {
            own_format = !get("format").is_empty();
            Some("{date}")
        }
        ("time", _) => {
            own_format = !get("format").is_empty();
            Some("{time}")
        }
        _ => None,
    };
    let what = if property.is_empty() { kind } else { format!("{kind} {property}") };
    match token {
        Some(t) => {
            out.text.push_str(&own(get("prestr")));
            out.text.push_str(t);
            out.text.push_str(&own(get("poststr")));
            if own_format {
                out.approximated.push(what);
            }
        }
        None => {
            out.text.push_str(&own(get("emptystr")));
            out.dropped.push(what);
        }
    }
    if token.is_some() && lower("newline") == "true" {
        out.text.push('\n');
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tags_become_tokens() {
        let d = read("Map: <dyn type=\"mapFrame\" name=\"A\" property=\"mapName\"/> of {x}", None);
        assert_eq!(d, Dynamic { text: "Map: {map} of (x)".into(), ..Dynamic::default() });
        let d = read("<dyn type = 'page' property = 'attribute' field='Name'/>", Some("name"));
        assert_eq!(d, Dynamic { text: "{pageName}".into(), ..Dynamic::default() });
        let d = read("<dyn type=\"mapFrame\" property=\"sr\" srProperty=\"name\" preStr=\"CRS: \" newLine=\"true\"/>end", None);
        assert_eq!(d.text, "CRS: {crs}\nend");
    }

    #[test]
    fn what_has_no_token_is_said() {
        let d = read("a<dyn type=\"table\" property=\"value\" arcade=\"x &gt; '/>' \"/>b", None);
        assert_eq!((d.text.as_str(), d.dropped), ("ab", vec!["table value".to_string()]));
        let d = read("<dyn type=\"page\" property=\"attribute\" field=\"Other\"/>", Some("name"));
        assert_eq!(d.dropped.len(), 1);
        let d = read("<dyn type=\"date\" format=\"short\"/>", None);
        assert_eq!((d.text.as_str(), d.approximated.len(), d.dropped.len()), ("{date}", 1, 0));
    }

    #[test]
    fn broken_tags_stay_text() {
        for s in ["<dyn", "<dyn type=", "<dyn type=\"page", "<dyn é='1' x"] {
            assert_eq!(read(s, None).text, s);
        }
        read(&"<dyn type=\"date\"/>".repeat(1000), None);
    }
}
