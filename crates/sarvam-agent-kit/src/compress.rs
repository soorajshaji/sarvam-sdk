//! Lossless shrinking of tool output before the model reads it, in the
//! spirit of Headroom without its lossy parts: JSON whitespace and repeated
//! keys, terminal colour codes, trailing spaces, blank and repeated lines.
//! Output is used only when it is at least 10% smaller.

use serde_json::{Map, Value};

const MIN_LEN: usize = 200;
const MIN_ROWS: usize = 3;
const TABLE_NOTE: &str = "[Arrays of same-shape objects are shown as {\"_cols\": [keys], \"_rows\": [[values]]}.]\n";

pub fn compress(text: &str) -> String {
    if text.len() < MIN_LEN {
        return text.to_string();
    }
    let out = shrink_json(text).unwrap_or_else(|| shrink_text(text));
    if out.len() * 10 <= text.len() * 9 { out } else { text.to_string() }
}

/// Whitespace outside strings removed. `None` if `text` isn't JSON.
fn minify(text: &str) -> Option<String> {
    let t = text.trim();
    if !(t.starts_with('{') || t.starts_with('[')) {
        return None;
    }
    let (mut out, mut in_str, mut esc) = (String::with_capacity(t.len()), false, false);
    for c in t.chars() {
        if in_str {
            out.push(c);
            match (esc, c) {
                (true, _) => esc = false,
                (_, '\\') => esc = true,
                (_, '"') => in_str = false,
                _ => {}
            }
        } else if !c.is_whitespace() {
            in_str = c == '"';
            out.push(c);
        }
    }
    serde_json::from_str::<Value>(&out).ok().map(|_| out)
}

fn shrink_json(text: &str) -> Option<String> {
    let min = minify(text)?;
    let v: Value = serde_json::from_str(&min).ok()?;
    // Rebuild only if serde gives back exactly the same text (numbers and key
    // order kept); otherwise the minified text is as far as it's safe to go.
    if serde_json::to_string(&v).ok()? != min {
        return Some(min);
    }
    let mut made = false;
    let t = tabulate(v, &mut made);
    Some(if made { format!("{TABLE_NOTE}{}", serde_json::to_string(&t).ok()?) } else { min })
}

/// `[{a,b},{a,b},…]` → `{"_cols":[a,b],"_rows":[[…],[…]]}`.
fn tabulate(v: Value, made: &mut bool) -> Value {
    match v {
        Value::Array(items) => {
            let keys: Option<Vec<String>> = match items.first() {
                Some(Value::Object(m)) if items.len() >= MIN_ROWS && m.len() >= 2 => Some(m.keys().cloned().collect()),
                _ => None,
            };
            let same = keys.as_ref().is_some_and(|k| {
                items.iter().all(|i| matches!(i, Value::Object(m) if m.len() == k.len() && m.keys().zip(k).all(|(a, b)| a == b)))
            });
            match keys.filter(|_| same) {
                Some(keys) => {
                    *made = true;
                    let rows = items
                        .into_iter()
                        .map(|i| match i {
                            Value::Object(m) => Value::Array(m.into_iter().map(|(_, x)| tabulate(x, made)).collect()),
                            other => other,
                        })
                        .collect();
                    let mut t = Map::new();
                    t.insert("_cols".into(), Value::Array(keys.into_iter().map(Value::String).collect()));
                    t.insert("_rows".into(), Value::Array(rows));
                    Value::Object(t)
                }
                None => Value::Array(items.into_iter().map(|x| tabulate(x, made)).collect()),
            }
        }
        Value::Object(m) => Value::Object(m.into_iter().map(|(k, x)| (k, tabulate(x, made))).collect()),
        other => other,
    }
}

/// Drop `ESC[…m`-style terminal codes.
fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c == '\u{1b}' && it.peek() == Some(&'[') {
            it.next();
            while it.next().is_some_and(|d| !d.is_ascii_alphabetic()) {}
        } else {
            out.push(c);
        }
    }
    out
}

fn shrink_text(text: &str) -> String {
    let clean = strip_ansi(text);
    let mut out: Vec<String> = Vec::new();
    let mut lines = clean.lines().map(str::trim_end).peekable();
    while let Some(line) = lines.next() {
        let mut n = 0;
        while lines.peek() == Some(&line) {
            lines.next();
            n += 1;
        }
        if line.is_empty() {
            if out.last().is_none_or(|l| !l.is_empty()) {
                out.push(String::new());
            }
        } else if n >= 2 {
            out.push(line.to_string());
            out.push(format!("[previous line repeated {n} more times]"));
        } else {
            out.extend(std::iter::repeat_n(line.to_string(), n + 1));
        }
    }
    out.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_or_incompressible_text_is_unchanged() {
        assert_eq!(compress("hello"), "hello");
        let prose = format!("Every word differs. {}", "x".repeat(250));
        assert_eq!(compress(&prose), prose);
    }

    #[test]
    fn pretty_json_is_minified_and_colss_built() {
        let rows: Vec<Value> = (0..20).map(|i| serde_json::json!({"city": format!("c{i}"), "mm": i})).collect();
        let pretty = serde_json::to_string_pretty(&serde_json::json!({"data": rows})).unwrap();
        let out = compress(&pretty);
        assert!(out.starts_with(TABLE_NOTE), "{out}");
        assert!(out.contains(r#"{"data":{"_cols":["city","mm"],"_rows":[["c0",0],["c1",1]"#), "{out}");
        assert!(out.len() * 2 < pretty.len(), "{} vs {}", out.len(), pretty.len());
    }

    #[test]
    fn json_numbers_and_strings_are_kept_exactly() {
        let text = format!("{{\n  \"big\": 12345678901234567890123, \"price\": 1.10, \"s\": \"a  b\\\" c\" {}\n}}", " ".repeat(300));
        let out = compress(&text);
        assert_eq!(out, r#"{"big":12345678901234567890123,"price":1.10,"s":"a  b\" c"}"#);
    }

    #[test]
    fn repeated_lines_and_colours_collapse() {
        let text = format!("start\n{}\n\n\n\n\x1b[31mred\x1b[0m   \nend", "same line\n".repeat(50).trim_end());
        let out = compress(&text);
        assert_eq!(out, "start\nsame line\n[previous line repeated 49 more times]\n\nred\nend");
    }
}
