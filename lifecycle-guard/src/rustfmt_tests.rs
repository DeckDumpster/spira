//! Each rule gives a source and what `cargo fmt` makes of it the same verdict. Every fixture is a
//! pair: the source as written, then rustfmt's output for it.

use crate::{bd_close, bd_reopen, bd_status, bd_status_write, finding::Finding, hold_label};

const CLOSE_CLEAN: [&str; 2] = [
    r##"fn a(e: &Effects) { let r = lc(e).call_stdin(&["close", &s.bead, "--reason-file", "-", "--actor", ACTOR], &reason(&s.head)); }
fn b(v: &[&str]) -> u8 {
    match v {
        ["close", id, "--force", "--reason", r] | ["close", id, "--reason", r, "--force"] if !r.is_empty() => { run(id, r) }
        _ => 0,
    }
}
"##,
    r##"fn a(e: &Effects) {
    let r = lc(e).call_stdin(
        &["close", &s.bead, "--reason-file", "-", "--actor", ACTOR],
        &reason(&s.head),
    );
}
fn b(v: &[&str]) -> u8 {
    match v {
        ["close", id, "--force", "--reason", r] | ["close", id, "--reason", r, "--force"]
            if !r.is_empty() =>
        {
            run(id, r)
        }
        _ => 0,
    }
}
"##,
];
const CLOSE_FOUND: [&str; 2] = [
    r##"fn a() { let r = bounded_runner_for_the_store(&self.seam, &["-C", self.database_directory_of_the_store, "close", id, "--reason", r]); }
"##,
    r##"fn a() {
    let r = bounded_runner_for_the_store(
        &self.seam,
        &[
            "-C",
            self.database_directory_of_the_store,
            "close",
            id,
            "--reason",
            r,
        ],
    );
}
"##,
];
const REOPEN_CLEAN: [&str; 2] = [
    r##"fn a(lc: &LcClient) { lc.call_stdin(&["reopen", the_identifier_of_the_bead, the_cause_of_the_rework, actor], ""); }
pub const KINDS_OF_FACT_THE_REPORT_COUNTS: &[&str] = &["claimed", "requeued", "reopen", "reclaimed"];
"##,
    r##"fn a(lc: &LcClient) {
    lc.call_stdin(
        &[
            "reopen",
            the_identifier_of_the_bead,
            the_cause_of_the_rework,
            actor,
        ],
        "",
    );
}
pub const KINDS_OF_FACT_THE_REPORT_COUNTS: &[&str] =
    &["claimed", "requeued", "reopen", "reclaimed"];
"##,
];
const REOPEN_FOUND: [&str; 2] = [
    r##"fn a() { let r = bounded_runner_for_the_store(&self.seam, &["-C", self.database_directory_of_the_store, "reopen", &leg.id]); }
"##,
    r##"fn a() {
    let r = bounded_runner_for_the_store(
        &self.seam,
        &[
            "-C",
            self.database_directory_of_the_store,
            "reopen",
            &leg.id,
        ],
    );
}
"##,
];
const STATUS_WRITE: [&str; 2] = [
    r##"fn a() { let r = self.ports_of_the_control_plane.live_store_connection().bd.close(&identifier, &reason); }
"##,
    r##"fn a() {
    let r = self
        .ports_of_the_control_plane
        .live_store_connection()
        .bd
        .close(&identifier, &reason);
}
"##,
];
const HOLD_LABEL: [&str; 2] = [
    r##"fn a() { let _ = self.dependencies.store.bd(&strings(&["label", "add", &the_identifier_of_the_bead, "spira-poison"])); }
"##,
    r##"fn a() {
    let _ = self.dependencies.store.bd(&strings(&[
        "label",
        "add",
        &the_identifier_of_the_bead,
        "spira-poison",
    ]));
}
"##,
];
const STATUS_READ: [&str; 2] = [
    r##"fn a(rows: &[Value]) -> bool { rows.first().and_then(|r| r.get("status")).and_then(Value::as_str).map(|s| s == "closed").unwrap_or(false) }
fn b(b: &Bead) -> bool { if the_bead_as_the_planning_store_last_described_it.as_ref().and_then(|b| b.assignee.as_deref()).is_some() { true } else { false } }
"##,
    r##"fn a(rows: &[Value]) -> bool {
    rows.first()
        .and_then(|r| r.get("status"))
        .and_then(Value::as_str)
        .map(|s| s == "closed")
        .unwrap_or(false)
}
fn b(b: &Bead) -> bool {
    if the_bead_as_the_planning_store_last_described_it
        .as_ref()
        .and_then(|b| b.assignee.as_deref())
        .is_some()
    {
        true
    } else {
        false
    }
}
"##,
];

fn counts(scan: fn(&str, &str) -> Vec<Finding>, path: &str, forms: [&str; 2]) -> [usize; 2] {
    forms.map(|src| scan(path, src).len())
}

#[test_id(twmjlhu)]
#[test]
fn a_wrapped_door_and_slice_pattern_are_no_bd_close() {
    assert_eq!(
        counts(bd_close::scan_text, "x/src/a.rs", CLOSE_CLEAN),
        [0, 0]
    );
}

#[test_id(td6s0zr)]
#[test]
fn a_wrapped_bd_close_is_still_refused() {
    assert_eq!(
        counts(bd_close::scan_text, "x/src/a.rs", CLOSE_FOUND),
        [1, 1]
    );
}

#[test_id(t1s2vhr)]
#[test]
fn a_wrapped_door_and_const_table_are_no_bd_reopen() {
    assert_eq!(
        counts(bd_reopen::scan_text, "x/src/a.rs", REOPEN_CLEAN),
        [0, 0]
    );
}

#[test_id(t5jph3y)]
#[test]
fn a_wrapped_bd_reopen_is_still_refused() {
    assert_eq!(
        counts(bd_reopen::scan_text, "x/src/a.rs", REOPEN_FOUND),
        [1, 1]
    );
}

#[test_id(tvghoat)]
#[test]
fn a_wrapped_status_write_is_still_refused() {
    assert_eq!(
        counts(
            bd_status_write::scan_text,
            "spira-lc/src/a.rs",
            STATUS_WRITE
        ),
        [1, 1]
    );
}

#[test_id(tdvyvhk)]
#[test]
fn a_wrapped_hold_label_is_still_refused() {
    assert_eq!(
        counts(hold_label::scan_text, "x/src/a.rs", HOLD_LABEL),
        [1, 1]
    );
}

#[test_id(toax3z7)]
#[test]
fn a_wrapped_status_read_is_still_refused() {
    assert_eq!(
        counts(bd_status::scan_text, "x/src/a.rs", STATUS_READ),
        [2, 2]
    );
}

/// A flag and its value stay one query when chained or wrapped, a suppression speaks only for
/// its own operand or vector, and only a list of verb names is a table.
#[test_id(t379ffp)]
#[test]
fn a_suppression_or_exemption_reaches_no_further_than_its_own_code() {
    let found = |scan: fn(&str, &str) -> Vec<Finding>, src: &str| scan("x/src/a.rs", src).len();
    let chained = [
        "fn a() { cmd.arg(\"--status\").arg(\"open\"); }\n",
        "fn a() {\n    cmd.arg(\"--status\")\n        .arg(\"open\");\n}\n",
    ];
    assert_eq!(chained.map(|s| found(bd_status::scan_text, s)), [1, 1]);
    let other = "fn a(a: &Bead, pr: &str) -> bool { a.status == \"closed\" || pr == \"merged\" }\n";
    assert_eq!(found(bd_status::scan_text, other), 1);
    let one_run =
        "fn a(status: &str) -> bool { status == \"in_progress\" || status == \"queued\" }\n";
    assert_eq!(found(bd_status::scan_text, one_run), 0);
    let gh = "fn a() { gh.call(&[\"issue\", \"close\", n]); }\n";
    assert_eq!(found(bd_close::scan_text, gh), 0);
    let beside_gh = "fn a() { both(&[\"pr\", \"view\"], &[\"close\", id]); }\n";
    assert_eq!(found(bd_close::scan_text, beside_gh), 1);
    let table = "const VERBS: &[&str] = &[\"unclaim\", \"close\", \"reopen\"];\n";
    assert_eq!(found(bd_close::scan_text, table), 0);
    for argv in [
        "const A: &[&str] = &[\"-C\", \"db\", \"close\", ID];\n",
        "const A: &[&str] = &[\"close\", ID];\n",
        "const A: &[&str] = &[\"--json\", \"close\", ID];\n",
    ] {
        assert_eq!(found(bd_close::scan_text, argv), 1, "{argv}");
    }
}
