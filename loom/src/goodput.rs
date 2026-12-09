//! The Goodput page: the ops pane's top line and section rows, from the same functions.

use crate::shell::shell;
use crate::stuck::esc;
use cockpit_ops::health::goodput::{view, PHONE_COLS};
use cockpit_ops::health::model::Snapshot;
use serde_json::{json, Value};

pub fn render_json(snap: &Snapshot, now: i64) -> Value {
    let v = view(snap, PHONE_COLS, now);
    json!({ "top": v.top, "sections": v.rows })
}

pub fn render_page(snap: &Snapshot, now: i64) -> String {
    let v = view(snap, PHONE_COLS, now);
    let block = |lines: &[String]| format!("<pre>{}</pre>", esc(&lines.join("\n")));
    shell(
        "goodput",
        "Goodput",
        15,
        &format!(
            "<header><h1>Goodput</h1></header><main>{}{}</main>",
            block(&v.top),
            block(&v.rows)
        ),
    )
}
