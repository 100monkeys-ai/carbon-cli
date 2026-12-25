//! Output: human-readable by default, `--json` everywhere (ADR-0002 D7).

use serde_json::Value;

/// Pretty JSON.
pub fn json(v: &Value) -> String {
    serde_json::to_string_pretty(v).unwrap_or_else(|_| v.to_string())
}

/// `text` as it is written to a terminal: every control character but
/// newline and tab (C0, DEL, C1) and every bidi control is shown as its
/// `\u{..}` escape. JSON output escapes controls already.
pub fn printable(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        let bidi = matches!(
            c,
            '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
        );
        if (c.is_control() && c != '\n' && c != '\t') || bidi {
            out.push_str(&format!("\\u{{{:x}}}", c as u32));
        } else {
            out.push(c);
        }
    }
    out
}

/// Print `v` as JSON, or as the human rendering made [`printable`].
pub fn emit(as_json: bool, v: &Value, human: impl FnOnce(&Value) -> String) {
    if as_json {
        println!("{}", json(v));
    } else {
        let s = human(v);
        if !s.trim().is_empty() {
            println!("{}", printable(s.trim_end()));
        }
    }
}

/// A scalar field as text ("" when absent or null).
pub fn field(v: &Value, key: &str) -> String {
    match v.get(key) {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(other) => other.to_string(),
    }
}

/// `key: value` lines for the scalar fields of an object, in order, then any
/// nested values as JSON. Falls back to pretty JSON for non-objects.
pub fn summary(v: &Value) -> String {
    let Some(obj) = v.as_object() else {
        return match v {
            Value::String(s) => s.clone(),
            other => json(other),
        };
    };
    let mut out = String::new();
    let mut nested = Vec::new();
    for (k, val) in obj {
        match val {
            Value::Array(_) | Value::Object(_) => nested.push((k, val)),
            Value::Null => out.push_str(&format!("{k}: -\n")),
            Value::String(s) => out.push_str(&format!("{k}: {s}\n")),
            other => out.push_str(&format!("{k}: {other}\n")),
        }
    }
    for (k, val) in nested {
        let empty = match val {
            Value::Array(a) => a.is_empty(),
            Value::Object(o) => o.is_empty(),
            _ => false,
        };
        if empty {
            out.push_str(&format!("{k}: (none)\n"));
        } else {
            out.push_str(&format!("{k}:\n"));
            for line in json(val).lines() {
                out.push_str("  ");
                out.push_str(line);
                out.push('\n');
            }
        }
    }
    out
}

/// Tree entries as `mode sha256 size<TAB>path` lines.
pub fn entries(v: &Value) -> String {
    let mut out = String::new();
    for e in v
        .get("entries")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let id = match field(e, "sha256") {
            s if s.is_empty() => field(e, "commit"),
            s => s,
        };
        out.push_str(&format!(
            "{} {} {:>9}\t{}\n",
            field(e, "mode"),
            id,
            field(e, "size"),
            field(e, "path")
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    /// Every control character and bidi control is shown as its escape; a
    /// newline and a tab stay, and plain text is unchanged.
    #[test]
    fn printable_shows_controls_as_escapes() {
        let shown = super::printable("a\u{1b}]52;c;YQ==\u{7}b\u{9b}2Jc\u{202e}d\u{7f}\n\te");
        assert_eq!(
            shown,
            "a\\u{1b}]52;c;YQ==\\u{7}b\\u{9b}2Jc\\u{202e}d\\u{7f}\n\te"
        );
        assert_eq!(super::printable("plain text, ok"), "plain text, ok");
    }
}
