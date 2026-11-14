//! Markdown parsing: frontmatter, title, tags, aliases, source id, and links.

use std::{collections::BTreeMap, sync::LazyLock};

use regex::Regex;
use serde::Serialize;

/// A frontmatter scalar or list value.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
#[non_exhaustive]
pub enum FrontmatterValue {
    /// A string value.
    String(String),
    /// A numeric value.
    Number(f64),
    /// A boolean value.
    Bool(bool),
    /// A list of strings.
    List(Vec<String>),
}

/// The parsed view of a markdown note.
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct ParsedMarkdown {
    /// Frontmatter key/value pairs (in key order).
    pub frontmatter: BTreeMap<String, FrontmatterValue>,
    /// The note body (frontmatter removed).
    pub body: String,
    /// Title: first `# ` heading, else frontmatter `title`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Tags from the body and frontmatter (deduped, in first-seen order).
    pub tags: Vec<String>,
    /// Aliases from frontmatter.
    pub aliases: Vec<String>,
    /// Stable source id from frontmatter, when non-empty.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_id: Option<String>,
    /// Outgoing wikilink targets (deduped).
    pub outgoing_links: Vec<String>,
    /// True when the frontmatter block contained lines outside the supported
    /// scalar/list subset (nested maps, block scalars, comments, non-ASCII
    /// keys). Such frontmatter cannot be re-serialized without loss.
    #[serde(skip)]
    pub unsupported_frontmatter: bool,
}

#[allow(clippy::expect_used)] // compile-time-constant, known-valid patterns
static KEY_LINE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^([A-Za-z0-9_-]+):(?:\s*(.*))?$").expect("valid regex"));
#[allow(clippy::expect_used)]
static ARRAY_ITEM: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*-\s+(.+)$").expect("valid regex"));
#[allow(clippy::expect_used)]
static H1: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^#\s+(.+)$").expect("valid regex"));
#[allow(clippy::expect_used)]
static TAG: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)(?:^|\s)#([A-Za-z0-9_/-]+)").expect("valid regex"));
#[allow(clippy::expect_used)]
static WIKILINK: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\[\[([^\]|#]+)(?:[#|][^\]]*)?\]\]").expect("valid regex"));

/// Parse a markdown note. Total: never panics, never errors.
#[must_use]
pub fn parse_markdown(source: &str) -> ParsedMarkdown {
    let normalized = source.replace("\r\n", "\n");
    let (frontmatter_block, body) = split_frontmatter(&normalized);
    let (frontmatter, unsupported_frontmatter) =
        frontmatter_block.map(parse_frontmatter).unwrap_or_default();

    let title = extract_title(body).or_else(|| match frontmatter.get("title") {
        Some(FrontmatterValue::String(value)) if !value.is_empty() => Some(value.clone()),
        _ => None,
    });
    let tags = extract_tags(body, &frontmatter);
    let aliases = string_list(frontmatter.get("aliases"));
    let source_id = match frontmatter.get("source_id") {
        Some(FrontmatterValue::String(value)) if !value.is_empty() => Some(value.clone()),
        _ => None,
    };
    let outgoing_links = extract_links(body);

    ParsedMarkdown {
        frontmatter,
        body: body.to_owned(),
        title,
        tags,
        aliases,
        source_id,
        outgoing_links,
        unsupported_frontmatter,
    }
}

fn split_frontmatter(source: &str) -> (Option<&str>, &str) {
    let Some(rest) = source.strip_prefix("---\n") else {
        return (None, source);
    };
    let Some(end) = rest.find("\n---") else {
        return (None, source);
    };
    let block = rest.get(..end);
    let after = rest.get(end + 4..).unwrap_or("");
    let body = after.strip_prefix('\n').unwrap_or(after);
    (block, body)
}

/// Parse the supported frontmatter subset. The flag reports whether any
/// non-blank line fell outside that subset.
fn parse_frontmatter(block: &str) -> (BTreeMap<String, FrontmatterValue>, bool) {
    let mut map = BTreeMap::new();
    let mut unsupported = false;
    let lines: Vec<&str> = block.split('\n').collect();
    let mut cursor = 0;
    while let Some(line) = lines.get(cursor) {
        cursor += 1;
        let Some(captures) = KEY_LINE.captures(line) else {
            if !line.trim().is_empty() {
                unsupported = true;
            }
            continue;
        };
        let Some(key) = captures.get(1) else { continue };
        let raw = captures.get(2).map_or("", |m| m.as_str()).trim();
        if is_unsupported_scalar(raw) {
            unsupported = true;
        }
        let value = if raw.is_empty() {
            let mut items = Vec::new();
            while let Some(next) = lines.get(cursor) {
                let Some(item) = ARRAY_ITEM.captures(next).and_then(|c| c.get(1)) else {
                    break;
                };
                let item = item.as_str().trim();
                // Items that are themselves maps or collections cannot be carried.
                if is_unsupported_scalar(item)
                    || KEY_LINE.is_match(item)
                    || item.starts_with(['[', '{', '-'])
                {
                    unsupported = true;
                }
                items.push(decode_string(item));
                cursor += 1;
            }
            if items.is_empty() {
                FrontmatterValue::String(String::new())
            } else {
                FrontmatterValue::List(items)
            }
        } else {
            parse_scalar(raw)
        };
        map.insert(key.as_str().to_owned(), value);
    }
    (map, unsupported)
}

/// Whether an unquoted scalar uses YAML the scalar/list subset cannot carry:
/// flow maps, anchors, aliases, tags, block scalars, nulls, trailing comments,
/// or nested flow collections. Quoted scalars are always representable.
fn is_unsupported_scalar(raw: &str) -> bool {
    if raw.starts_with(['"', '\'']) {
        return false;
    }
    if let Some(inner) = raw.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        return inner.contains(['[', '{'])
            || inner
                .split(',')
                .map(str::trim)
                .any(|item| !item.is_empty() && is_unsupported_scalar(item));
    }
    raw.starts_with(['{', '&', '*', '!', '|', '>'])
        || matches!(raw, "~" | "null" | "Null" | "NULL")
        || raw.contains(" #")
        || raw.contains("\t#")
}

fn parse_scalar(raw: &str) -> FrontmatterValue {
    if let Some(inner) = raw.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        if let Ok(items) = serde_json::from_str::<Vec<String>>(raw) {
            return FrontmatterValue::List(items);
        }
        let items = inner
            .split(',')
            .map(str::trim)
            .filter(|item| !item.is_empty())
            .map(decode_string)
            .collect();
        return FrontmatterValue::List(items);
    }
    match raw {
        "true" => return FrontmatterValue::Bool(true),
        "false" => return FrontmatterValue::Bool(false),
        _ => {}
    }
    if let Some(number) = parse_canonical_number(raw) {
        return FrontmatterValue::Number(number);
    }
    FrontmatterValue::String(decode_string(raw))
}

/// Parse only the canonical finite number spelling accepted by the reference.
///
/// Mirrors `Number.isFinite(Number(raw)) && String(Number(raw)) === raw`;
/// callers trim their scalar first. Shared with framework scalar parsing.
pub(crate) fn parse_canonical_number(raw: &str) -> Option<f64> {
    let value: f64 = raw.parse().ok()?;
    if !value.is_finite() {
        return None;
    }
    let mut buffer = ryu_js::Buffer::new();
    (buffer.format(value) == raw).then_some(value)
}

fn decode_string(value: &str) -> String {
    serde_json::from_str::<String>(value).unwrap_or_else(|_| strip_quotes(value).to_owned())
}

fn strip_quotes(value: &str) -> &str {
    let value = value.strip_prefix(['"', '\'']).unwrap_or(value);
    value.strip_suffix(['"', '\'']).unwrap_or(value)
}

fn extract_title(body: &str) -> Option<String> {
    body.lines()
        .find_map(|line| H1.captures(line).and_then(|c| c.get(1)))
        .map(|m| m.as_str().trim().to_owned())
}

fn extract_tags(body: &str, frontmatter: &BTreeMap<String, FrontmatterValue>) -> Vec<String> {
    let mut tags = Vec::new();
    for key in ["tags", "tag"] {
        for tag in string_list(frontmatter.get(key)) {
            push_unique(&mut tags, tag);
        }
    }
    for captures in TAG.captures_iter(body) {
        if let Some(tag) = captures.get(1) {
            push_unique(&mut tags, tag.as_str().to_owned());
        }
    }
    tags
}

fn extract_links(source: &str) -> Vec<String> {
    let mut links = Vec::new();
    for captures in WIKILINK.captures_iter(source) {
        if let Some(target) = captures.get(1) {
            push_unique(&mut links, target.as_str().trim().to_owned());
        }
    }
    links
}

fn string_list(value: Option<&FrontmatterValue>) -> Vec<String> {
    match value {
        Some(FrontmatterValue::List(items)) => items.clone(),
        Some(FrontmatterValue::String(item)) if !item.is_empty() => vec![item.clone()],
        _ => Vec::new(),
    }
}

fn push_unique(vec: &mut Vec<String>, item: String) {
    if !vec.contains(&item) {
        vec.push(item);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_frontmatter_scalars_arrays_and_body() {
        let src = "---\ntitle: \"Hello\"\ncount: 3\ndone: true\ntags: [a, \"b\"]\naliases:\n  - one\n  - 'two'\n---\n# Heading\n\nBody text.";
        let parsed = parse_markdown(src);
        assert_eq!(
            parsed.frontmatter.get("title"),
            Some(&FrontmatterValue::String("Hello".to_owned()))
        );
        assert_eq!(
            parsed.frontmatter.get("count"),
            Some(&FrontmatterValue::Number(3.0))
        );
        assert_eq!(
            parsed.frontmatter.get("done"),
            Some(&FrontmatterValue::Bool(true))
        );
        assert_eq!(
            parsed.frontmatter.get("tags"),
            Some(&FrontmatterValue::List(vec![
                "a".to_owned(),
                "b".to_owned()
            ]))
        );
        assert_eq!(parsed.aliases, vec!["one".to_owned(), "two".to_owned()]);
        assert_eq!(parsed.body, "# Heading\n\nBody text.");
        assert_eq!(parsed.title.as_deref(), Some("Heading"));
    }

    #[test]
    fn no_frontmatter_without_leading_delimiter() {
        let parsed = parse_markdown("x\n---\ntitle: y\n---\n");
        assert!(parsed.frontmatter.is_empty());
        assert_eq!(parsed.body, "x\n---\ntitle: y\n---\n");
    }

    #[test]
    fn title_falls_back_to_frontmatter() {
        let parsed = parse_markdown("---\ntitle: FromMeta\n---\nno heading here");
        assert_eq!(parsed.title.as_deref(), Some("FromMeta"));
    }

    #[test]
    fn tags_from_body_and_frontmatter_deduped_ordered() {
        let parsed =
            parse_markdown("---\ntags: [alpha, work/x]\n---\n#alpha and #beta and #work/x");
        assert_eq!(
            parsed.tags,
            vec!["alpha".to_owned(), "work/x".to_owned(), "beta".to_owned()]
        );
    }

    #[test]
    fn source_id_and_outgoing_links() {
        let parsed = parse_markdown(
            "---\nsource_id: abc123\ncollection: [\"[[Meetings]]\"]\n---\nSee [[Target#anchor]] and [[Other|label]] and [[Target]].",
        );
        assert_eq!(parsed.source_id.as_deref(), Some("abc123"));
        assert_eq!(
            parsed.outgoing_links,
            vec!["Target".to_owned(), "Other".to_owned()]
        );
    }

    #[test]
    fn crlf_is_normalized() {
        let parsed = parse_markdown("---\r\ntitle: Y\r\n---\r\nbody");
        assert_eq!(parsed.title.as_deref(), Some("Y"));
        assert_eq!(parsed.body, "body");
    }

    #[test]
    fn non_number_strings_stay_strings() {
        let parsed = parse_markdown("---\nv: 007\nw: 1.0\n---\n");
        assert_eq!(
            parsed.frontmatter.get("v"),
            Some(&FrontmatterValue::String("007".to_owned()))
        );
        assert_eq!(
            parsed.frontmatter.get("w"),
            Some(&FrontmatterValue::String("1.0".to_owned()))
        );
    }

    #[test]
    fn quoted_scalars_and_list_elements_roundtrip_json_escaping() {
        let value = "quotes \" comma, newline\n backslash\\";
        let encoded = serde_json::to_string(value).unwrap();
        let parsed = parse_markdown(&format!(
            "---\nvalue: {encoded}\nlist: [{encoded}, \"next\"]\n---\nbody"
        ));
        assert_eq!(
            parsed.frontmatter.get("value"),
            Some(&FrontmatterValue::String(value.to_owned()))
        );
        assert_eq!(
            parsed.frontmatter.get("list"),
            Some(&FrontmatterValue::List(vec![
                value.to_owned(),
                "next".to_owned()
            ]))
        );
    }

    #[test]
    fn numeric_scalars_match_ecmascript_canonical_formatting() {
        // Expected types verified against the pinned reference's
        // Number.isFinite(Number(raw)) && String(Number(raw)) === raw.
        let cases = [
            ("1e-7", true),
            ("0.0000001", false),
            ("1e+21", true),
            ("1000000000000000000000", false),
            ("-0", false),
            ("0", true),
            ("0.1", true),
            ("1e-6", false),
            ("0.000001", true),
            ("9.999999999999997e-7", true),
            ("0.0000010000000000000002", true),
            ("999999999999999900000", true),
            ("1.0000000000000001e+21", true),
            ("1e+20", false),
            ("100000000000000000000", true),
            ("-1e-7", true),
            ("-1e+21", true),
            ("1E-7", false),
            ("1e21", false),
            ("+1", false),
            ("01", false),
            ("1.0", false),
            ("NaN", false),
            ("Infinity", false),
            ("-Infinity", false),
            ("5e-324", true),
            ("4e-324", false),
            ("1.7976931348623157e+308", true),
            ("1e309", false),
            ("-0.0000001", false),
        ];
        for (raw, numeric) in cases {
            let parsed = parse_markdown(&format!("---\nvalue: {raw}\n---\nbody"));
            let expected = if numeric {
                FrontmatterValue::Number(raw.parse().unwrap())
            } else {
                FrontmatterValue::String(raw.to_owned())
            };
            assert_eq!(
                parsed.frontmatter.get("value"),
                Some(&expected),
                "scalar {raw}"
            );
        }
    }

    #[test]
    fn flags_unsupported_frontmatter_constructs() {
        for src in [
            "---\nauthor:\n  name: Jo\n---\nb",
            "---\nnotes: |\n  multi\n---\nb",
            "---\ntitle: x\n# comment\n---\nb",
            "---\ntítulo: x\n---\nb",
            "---\nkey with space: x\n---\nb",
            "---\nauthor: {name: Jo}\n---\nb",
            "---\ntitle: x # comment\n---\nb",
            "---\nref: *anchor\n---\nb",
            "---\nbase: &anchor x\n---\nb",
            "---\ntag: !!str x\n---\nb",
            "---\nkey: ~\n---\nb",
            "---\nkey: null\n---\nb",
            "---\nfolded: >\n  text\n---\nb",
            "---\npeople:\n  - name: Jo\n---\nb",
            "---\nmatrix:\n  - [a, b]\n---\nb",
            "---\nnested: [[a], b]\n---\nb",
            "---\nmaps: [{a: b}]\n---\nb",
        ] {
            assert!(parse_markdown(src).unsupported_frontmatter, "{src}");
        }
    }

    #[test]
    fn supported_frontmatter_is_not_flagged() {
        for src in [
            "---\ntitle: x\ncount: 3\ndone: true\n---\nb",
            "---\ntags: [a, b]\naliases:\n  - one\n  - two\n---\nb",
            "---\ntitle: x\n\n\ntags: [a]\n---\nb",
            "---\ntitle: \"a # b\"\nurl: https://x.example/#frag\n---\nb",
            "---\nlist: [\"a # b\", 'c']\nitems:\n  - \"x # y\"\n---\nb",
            "---\nvalue: \"[not a list]\"\nquoted: '{not: map}'\n---\nb",
            "no frontmatter",
        ] {
            assert!(!parse_markdown(src).unsupported_frontmatter, "{src}");
        }
    }

    proptest::proptest! {
        #[test]
        fn never_panics(input in ".{0,2048}") {
            let _ = parse_markdown(&input);
        }
    }
}
