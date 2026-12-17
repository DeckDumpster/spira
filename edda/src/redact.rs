//! The redaction a session transcript gets, over every string an entry carries.

use serde_json::Value;
use spira_config::redact::redact_line;

pub fn text(s: &str) -> String {
    s.split('\n')
        .map(redact_line)
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn value(v: &mut Value) {
    match v {
        Value::String(s) => *s = text(s),
        Value::Array(a) => a.iter_mut().for_each(value),
        Value::Object(o) => {
            for (k, v) in o.iter_mut() {
                // Decoded JSON splits a key from its value, so the line rule is asked with them joined.
                let probe = format!("{k}=probe-value");
                match v {
                    Value::String(s) if !s.is_empty() && redact_line(&probe) != probe => {
                        *s = "***".into()
                    }
                    _ => value(v),
                }
            }
        }
        _ => {}
    }
}
