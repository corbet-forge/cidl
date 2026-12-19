//! JSON text byte for byte as Python's `json.dumps(value, indent=n, ensure_ascii=False)` writes it, and the two Python
//! behaviours a port of a Python tool over JSON documents needs besides: `str(value)` and the truthiness of a value.
//!
//! Key order is the order of the document (`serde_json` with `preserve_order`), as a Python dict keeps insertion order.
use serde_json::Value;

/// The settings of Python's `json.dumps` that a port needs.
#[derive(Debug, Clone, Copy)]
pub struct Dump {
    /// `indent=n`; `None` writes one line with the separators `, ` and `: `.
    pub indent: Option<usize>,
    /// `sort_keys=True`: object keys in code point order.
    pub sort_keys: bool,
    /// `ensure_ascii=True` (Python's default): everything but printable ASCII is written as `\uXXXX`.
    pub ensure_ascii: bool,
}

/// `json.dumps(value, indent=indent, ensure_ascii=False)` (no trailing newline).
pub fn dumps(value: &Value, indent: usize) -> String {
    dumps_with(
        value,
        Dump {
            indent: Some(indent),
            sort_keys: false,
            ensure_ascii: false,
        },
    )
}

/// `json.dumps(value, ...)` with the given settings (no trailing newline).
pub fn dumps_with(value: &Value, settings: Dump) -> String {
    let mut out = String::new();
    write_value(value, settings, 0, &mut out);
    out
}

fn pad(out: &mut String, n: usize) {
    for _ in 0..n {
        out.push(' ');
    }
}

fn write_value(value: &Value, settings: Dump, level: usize, out: &mut String) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(true) => out.push_str("true"),
        Value::Bool(false) => out.push_str("false"),
        Value::Number(n) => match n.as_f64() {
            Some(f) if n.is_f64() => out.push_str(&float_repr(f)),
            _ => out.push_str(&n.to_string()),
        },
        Value::String(s) => write_string(s, settings.ensure_ascii, out),
        Value::Array(items) => {
            if items.is_empty() {
                out.push_str("[]");
                return;
            }
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                separator(settings, level, i, out);
                write_value(item, settings, level + 1, out);
            }
            close(settings, level, ']', out);
        }
        Value::Object(map) => {
            if map.is_empty() {
                out.push_str("{}");
                return;
            }
            out.push('{');
            let mut entries: Vec<(&String, &Value)> = map.iter().collect();
            if settings.sort_keys {
                entries.sort_by(|a, b| a.0.cmp(b.0));
            }
            for (i, (key, item)) in entries.into_iter().enumerate() {
                separator(settings, level, i, out);
                write_string(key, settings.ensure_ascii, out);
                out.push_str(": ");
                write_value(item, settings, level + 1, out);
            }
            close(settings, level, '}', out);
        }
    }
}

/// What comes before an item: the opening line break (first item) or `,` and the line break; without `indent` just `, `.
fn separator(settings: Dump, level: usize, index: usize, out: &mut String) {
    match settings.indent {
        Some(n) => {
            if index > 0 {
                out.push(',');
            }
            out.push('\n');
            pad(out, n * (level + 1));
        }
        None => {
            if index > 0 {
                out.push_str(", ");
            }
        }
    }
}

fn close(settings: Dump, level: usize, bracket: char, out: &mut String) {
    if let Some(n) = settings.indent {
        out.push('\n');
        pad(out, n * level);
    }
    out.push(bracket);
}

/// Python escapes `"`, `\`, backspace, form feed, newline, return, tab and every other control character below 0x20 as
/// `\u00xx`; with `ensure_ascii` also everything outside the printable ASCII range (0x7f included), a character beyond
/// the basic plane as a surrogate pair. Without it, any other text is written as it is.
fn write_string(s: &str, ensure_ascii: bool, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c if ensure_ascii && !(' '..='~').contains(&c) => {
                let mut units = [0u16; 2];
                for unit in c.encode_utf16(&mut units) {
                    out.push_str(&format!("\\u{unit:04x}"));
                }
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// Python's `repr(float)`: the shortest digits that read back, fixed notation for decimal exponents -4 to 15, else
/// `d.ddde+XX` with at least two exponent digits.
pub fn float_repr(f: f64) -> String {
    if f.is_nan() {
        return "NaN".into();
    }
    if f.is_infinite() {
        return if f < 0.0 { "-Infinity" } else { "Infinity" }.into();
    }
    let sign = if f.is_sign_negative() { "-" } else { "" };
    let sci = format!("{:e}", f.abs());
    let (mantissa, exp) = sci.split_once('e').unwrap_or((&sci, "0"));
    let exp: i32 = exp.parse().unwrap_or(0);
    let digits: String = mantissa.chars().filter(|c| *c != '.').collect();
    let decpt = exp + 1;
    let body = if !(-3..=16).contains(&decpt) {
        let rest = &digits[1..];
        let dot = if rest.is_empty() { "" } else { "." };
        let e = decpt - 1;
        format!(
            "{}{}{}e{}{:02}",
            &digits[..1],
            dot,
            rest,
            if e < 0 { '-' } else { '+' },
            e.abs()
        )
    } else if decpt <= 0 {
        format!("0.{}{}", "0".repeat((-decpt) as usize), digits)
    } else if decpt as usize >= digits.len() {
        format!("{}{}.0", digits, "0".repeat(decpt as usize - digits.len()))
    } else {
        format!(
            "{}.{}",
            &digits[..decpt as usize],
            &digits[decpt as usize..]
        )
    };
    format!("{sign}{body}")
}

/// Python's truthiness: `None`, `False`, zero, the empty string, list and dict are false.
pub fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => match n.as_f64() {
            Some(f) => f != 0.0,
            None => true,
        },
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// Python's `str(value)` of the value a JSON document holds: a string as it is, `None`, `True`, `False`, numbers as
/// Python prints them, a list or dict as its `repr`.
pub fn py_str(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        other => py_repr(other),
    }
}

/// Python's `repr(value)`.
pub fn py_repr(value: &Value) -> String {
    match value {
        Value::Null => "None".into(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::Number(n) => match n.as_f64() {
            Some(f) if n.is_f64() => {
                if f.is_nan() {
                    "nan".into()
                } else if f.is_infinite() {
                    if f < 0.0 { "-inf" } else { "inf" }.into()
                } else {
                    float_repr(f)
                }
            }
            _ => n.to_string(),
        },
        Value::String(s) => str_repr(s),
        Value::Array(items) => {
            let parts: Vec<String> = items.iter().map(py_repr).collect();
            format!("[{}]", parts.join(", "))
        }
        Value::Object(map) => {
            let parts: Vec<String> = map
                .iter()
                .map(|(k, v)| format!("{}: {}", str_repr(k), py_repr(v)))
                .collect();
            format!("{{{}}}", parts.join(", "))
        }
    }
}

/// Python's `repr(str)`: single quotes unless the text has a single and no double quote.
fn str_repr(s: &str) -> String {
    let quote = if s.contains('\'') && !s.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::new();
    out.push(quote);
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c if (c as u32) < 0x20 || c as u32 == 0x7f => {
                out.push_str(&format!("\\x{:02x}", c as u32))
            }
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

/// Python's `str.splitlines()`: the line boundaries Python knows (`\n`, `\r\n`, `\r`, `\v`, `\f`, the three separators
/// 0x1c-0x1e, 0x85, U+2028 and U+2029); no empty last element.
pub fn splitlines(text: &str) -> Vec<&str> {
    let mut lines = Vec::new();
    let mut start = 0;
    let mut chars = text.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        let boundary = matches!(
            c,
            '\n' | '\r'
                | '\u{b}'
                | '\u{c}'
                | '\u{1c}'
                | '\u{1d}'
                | '\u{1e}'
                | '\u{85}'
                | '\u{2028}'
                | '\u{2029}'
        );
        if !boundary {
            continue;
        }
        lines.push(&text[start..i]);
        let mut end = i + c.len_utf8();
        if c == '\r' {
            if let Some(&(j, '\n')) = chars.peek() {
                chars.next();
                end = j + 1;
            }
        }
        start = end;
    }
    if start < text.len() {
        lines.push(&text[start..]);
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn pretty_text_is_pythons() {
        let v = json!({"a": [1, 2, {"b": null}], "c": {}, "d": [], "e": "x\"y\\z\n\t\u{1}é\u{7f}", "f": true});
        let want = "{\n  \"a\": [\n    1,\n    2,\n    {\n      \"b\": null\n    }\n  ],\n  \"c\": {},\n  \"d\": [],\n  \"e\": \"x\\\"y\\\\z\\n\\t\\u0001é\u{7f}\",\n  \"f\": true\n}";
        assert_eq!(dumps(&v, 2), want);
    }

    #[test]
    fn python_defaults_sorted_keys_and_ascii() {
        let v: Value = serde_json::from_str(
            r#"{"b": "é\u007f\ud83d\ude00", "a": [1, {"z": 0, "y": []}], "c": {}}"#,
        )
        .unwrap();
        let one = Dump {
            indent: Some(1),
            sort_keys: true,
            ensure_ascii: true,
        };
        assert_eq!(
            dumps_with(&v, one),
            "{\n \"a\": [\n  1,\n  {\n   \"y\": [],\n   \"z\": 0\n  }\n ],\n \"b\": \"\\u00e9\\u007f\\ud83d\\ude00\",\n \"c\": {}\n}"
        );
        let flat = Dump {
            indent: None,
            sort_keys: false,
            ensure_ascii: true,
        };
        assert_eq!(dumps_with(&v, flat), "{\"b\": \"\\u00e9\\u007f\\ud83d\\ude00\", \"a\": [1, {\"z\": 0, \"y\": []}], \"c\": {}}");
        assert_eq!(dumps_with(&Value::String("o/x".into()), flat), "\"o/x\"");
    }

    #[test]
    fn keys_keep_the_order_of_the_text() {
        let v: Value = serde_json::from_str(r#"{"z": 1, "a": 2, "m": 3}"#).unwrap();
        assert_eq!(dumps(&v, 2), "{\n  \"z\": 1,\n  \"a\": 2,\n  \"m\": 3\n}");
    }

    #[test]
    fn floats_are_pythons_repr() {
        for (f, want) in [
            (1.0, "1.0"),
            (0.5, "0.5"),
            (100000.0, "100000.0"),
            (1e15, "1000000000000000.0"),
            (1e16, "1e+16"),
            (1.5e16, "1.5e+16"),
            (0.0001, "0.0001"),
            (0.00001, "1e-05"),
            (1.25e-7, "1.25e-07"),
            (-0.0, "-0.0"),
            (123.456, "123.456"),
            (1e100, "1e+100"),
        ] {
            assert_eq!(float_repr(f), want, "{f:e}");
        }
    }

    #[test]
    fn str_and_truthiness_follow_python() {
        assert_eq!(py_str(&json!(null)), "None");
        assert_eq!(py_str(&json!(true)), "True");
        assert_eq!(py_str(&json!(5)), "5");
        assert_eq!(py_str(&json!("a")), "a");
        assert_eq!(py_str(&json!(["a", 1, null])), "['a', 1, None]");
        assert_eq!(py_str(&json!({"k": "it's"})), "{'k': \"it's\"}");
        assert!(
            !truthy(&json!(0))
                && !truthy(&json!(""))
                && !truthy(&json!([]))
                && !truthy(&json!({}))
                && !truthy(&json!(null))
        );
        assert!(truthy(&json!("0")) && truthy(&json!(1)) && truthy(&json!([0])));
    }

    #[test]
    fn splitlines_matches_python() {
        assert_eq!(splitlines("a\nb\r\nc\rd"), vec!["a", "b", "c", "d"]);
        assert_eq!(splitlines("a\n\nb\n"), vec!["a", "", "b"]);
        assert_eq!(splitlines(""), Vec::<&str>::new());
        assert_eq!(splitlines("a\u{2028}b\u{b}c"), vec!["a", "b", "c"]);
    }
}
