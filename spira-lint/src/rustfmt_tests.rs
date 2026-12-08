//! Each rule gives a source and what `cargo fmt` makes of it the same verdict. Every fixture is a
//! pair: the source as written, then rustfmt's output for it.

use crate::testutil::TempDir;
use crate::Tree;

use crate::rules::ffx_vocabulary::{FfxVocabulary, Mode};

const CALL_DEADLINE: [&str; 2] = [
    r##"fn f(proc: &dyn Proc) {
    // batch-job: compresses one frame; it runs as long as the frame is large
    match proc.run(&ProcSpec { prog: prog.into(), args: args.to_vec(), stdin: data.to_vec(), deadline: Duration::from_secs(240) }) { _ => {} }
}
fn g(tree: &Path) -> Option<()> {
    let o = Command::new("git").arg("-C").arg(tree).args(["diff", "--name-only", "-z", "--no-renames", "HEAD"]).output().ok()?; // batch-job: git over the gate tree
    Some(())
}
"##,
    r##"fn f(proc: &dyn Proc) {
    // batch-job: compresses one frame; it runs as long as the frame is large
    match proc.run(&ProcSpec {
        prog: prog.into(),
        args: args.to_vec(),
        stdin: data.to_vec(),
        deadline: Duration::from_secs(240),
    }) {
        _ => {}
    }
}
fn g(tree: &Path) -> Option<()> {
    let o = Command::new("git")
        .arg("-C")
        .arg(tree)
        .args(["diff", "--name-only", "-z", "--no-renames", "HEAD"])
        .output()
        .ok()?; // batch-job: git over the gate tree
    Some(())
}
"##,
];
const LOOP_BLOCKING: [&str; 2] = [
    r##"async fn f(t: &mut Turn) {
    if let Err(e) = t.engine.complete(&key, o.clone()) { // loop-safe: runs on the offload pool
        t.done = std::iter::once(Done::Outcome(key, o, spent)).chain(done).collect();
    }
    let job = move || run_turn(s.lock().unwrap_or_else(|e| e.into_inner()).take().expect("the turn is in the slot")); // loop-safe: the slot is uncontended
    let t = slot.lock().unwrap_or_else(|e| e.into_inner()).take().expect("a refused turn never ran"); // loop-safe: the job never ran
}
"##,
    r##"async fn f(t: &mut Turn) {
    if let Err(e) = t.engine.complete(&key, o.clone()) {
        // loop-safe: runs on the offload pool
        t.done = std::iter::once(Done::Outcome(key, o, spent))
            .chain(done)
            .collect();
    }
    let job = move || {
        run_turn(
            s.lock()
                .unwrap_or_else(|e| e.into_inner())
                .take()
                .expect("the turn is in the slot"),
        )
    }; // loop-safe: the slot is uncontended
    let t = slot
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()
        .expect("a refused turn never ran"); // loop-safe: the job never ran
}
"##,
];
const BDQ_READ: [&str; 2] = [
    r##"fn tool_name() -> &'static str { "bdq" }
fn repo_of(&self, bead: &str) -> Result<String, String> {
    let row: Value = serde_json::from_str(self.lc(&["show", bead])?.trim()).map_err(|e| format!("spira-lc show {bead}: not JSON: {e}"))?; // BDQ_READ_CONSIDERED="the spira-lc lifecycle door, not a bd read"
    match lc_json(env, &["list", "--live"]) { // BDQ_READ_CONSIDERED="the spira-lc lifecycle door, not a bd read"
        Ok(rows) => Ok(rows),
        Err(e) => Err(e),
    }
}
"##,
    r##"fn tool_name() -> &'static str {
    "bdq"
}
fn repo_of(&self, bead: &str) -> Result<String, String> {
    let row: Value = serde_json::from_str(self.lc(&["show", bead])?.trim())
        .map_err(|e| format!("spira-lc show {bead}: not JSON: {e}"))?; // BDQ_READ_CONSIDERED="the spira-lc lifecycle door, not a bd read"
    match lc_json(env, &["list", "--live"]) {
        // BDQ_READ_CONSIDERED="the spira-lc lifecycle door, not a bd read"
        Ok(rows) => Ok(rows),
        Err(e) => Err(e),
    }
}
"##,
];
const STORE_DOOR: [&str; 2] = [
    r##"fn dolt_metrics_disabled(&self) -> bool {
    spira_config::bounded::bounded(self.env("SPIRA_DOLT_BIN").unwrap_or_else(|| "dolt".to_string())) // STORE_DOOR_CONSIDERED="dolt's own config file, read for one key"
        .args(["config", "--global", "--get", "metrics.disabled"]).stdin(Stdio::null()).output().is_ok()
}
"##,
    r##"fn dolt_metrics_disabled(&self) -> bool {
    spira_config::bounded::bounded(
        self.env("SPIRA_DOLT_BIN")
            .unwrap_or_else(|| "dolt".to_string()),
    ) // STORE_DOOR_CONSIDERED="dolt's own config file, read for one key"
    .args(["config", "--global", "--get", "metrics.disabled"])
    .stdin(Stdio::null())
    .output()
    .is_ok()
}
"##,
];
const TEST_REAL_CLOCK: [&str; 2] = [
    r##"#[test]
fn t() {
    let until = std::time::Instant::now() + HANG_GUARD; // clock-safe: caps the wait for the store's waiting-commit count
    while waiting_store_under_test.contract().backend().commits_waiting() == 0 && std::time::Instant::now() < until {
        std::thread::sleep(std::time::Duration::from_millis(1)); // clock-safe: polls the store's waiting-commit count
    }
    if written_by_the_fixture_a_moment_ago > std::time::SystemTime::now() - back_by_a_minute / 2 { // clock-safe: file mtimes are real time
        touch(path_of_the_fixture_file_that_was_written_a_moment_ago);
    }
    assert!(started_at_the_top_of_this_test_before_anything_ran_at_all.elapsed() < Duration::from_secs(1));
}
"##,
    r##"#[test]
fn t() {
    let until = std::time::Instant::now() + HANG_GUARD; // clock-safe: caps the wait for the store's waiting-commit count
    while waiting_store_under_test
        .contract()
        .backend()
        .commits_waiting()
        == 0
        && std::time::Instant::now() < until
    {
        std::thread::sleep(std::time::Duration::from_millis(1)); // clock-safe: polls the store's waiting-commit count
    }
    if written_by_the_fixture_a_moment_ago > std::time::SystemTime::now() - back_by_a_minute / 2 {
        // clock-safe: file mtimes are real time
        touch(path_of_the_fixture_file_that_was_written_a_moment_ago);
    }
    assert!(
        started_at_the_top_of_this_test_before_anything_ran_at_all.elapsed()
            < Duration::from_secs(1)
    );
}
"##,
];
const COMPILE_TIME_PATH: [&str; 2] = [
    r##"fn f() {
    let got = conditional_get("refuse-api", "http://refuse-api/p", "/p", "c", 1_000, None, |_| { // not a path: API route
        reply(401)
    });
    json!({"TCP": {"8443": {"HTTPS": true}}, "Web": {"box.tail.ts.net:8443": {"Handlers": {"/github": {"Proxy": proxy}}}}}) // not a path: a handler key
}
fn g() {
    let pointed = a_document_with_a_long_enough_name.as_ref().and_then(|v| v.pointer("/status/conditions/0/type"));
    assert_eq!(ansi_html(&crate::lcview::osc8("/rounds/r-1")), "<a href=\"/rounds/r-1\">/rounds/r-1</a>"); // not a path: a URL route
}
"##,
    r##"fn f() {
    let got = conditional_get(
        "refuse-api",
        "http://refuse-api/p",
        "/p",
        "c",
        1_000,
        None,
        |_| {
            // not a path: API route
            reply(401)
        },
    );
    json!({"TCP": {"8443": {"HTTPS": true}}, "Web": {"box.tail.ts.net:8443": {"Handlers": {"/github": {"Proxy": proxy}}}}})
    // not a path: a handler key
}
fn g() {
    let pointed = a_document_with_a_long_enough_name
        .as_ref()
        .and_then(|v| v.pointer("/status/conditions/0/type"));
    assert_eq!(
        ansi_html(&crate::lcview::osc8("/rounds/r-1")),
        "<a href=\"/rounds/r-1\">/rounds/r-1</a>"
    ); // not a path: a URL route
}
"##,
];
const FFX: [&str; 2] = [
    r##"const RETIRED: &[RetiredKey] = &[
    RetiredKey { key: "mXechen_landing_interval", bead: "a-bead-id-long-enough-to-wrap-the-line" }, // ffx-ok
];
fn t() {
    for key in ["aXon_cpu_quota", "land_cpu_quota", "a_third_key_that_makes_this_line_long"] { // ffx-ok
        assert!(parsed.retired.iter().any(|k| k == key));
    }
}
"##,
    r##"const RETIRED: &[RetiredKey] = &[
    RetiredKey {
        key: "mXechen_landing_interval",
        bead: "a-bead-id-long-enough-to-wrap-the-line",
    }, // ffx-ok
];
fn t() {
    for key in [
        "aXon_cpu_quota",
        "land_cpu_quota",
        "a_third_key_that_makes_this_line_long",
    ] {
        // ffx-ok
        assert!(parsed.retired.iter().any(|k| k == key));
    }
}
"##,
];
const LITERAL_LINT: [&str; 2] = [
    r##"fn t() {
    // literal-ok: test fixture label
    assert!(names_an_operator("needs-rXan"), "the matcher must flag an operator-named label before it is believed silent");
    assert_eq!(trigger_labels("spira", "mimir-sweep"), "spira,mimir-sweep"); // literal-ok: test fixture value, not a default
}
"##,
    r##"fn t() {
    // literal-ok: test fixture label
    assert!(
        names_an_operator("needs-rXan"),
        "the matcher must flag an operator-named label before it is believed silent"
    );
    assert_eq!(trigger_labels("spira", "mimir-sweep"), "spira,mimir-sweep"); // literal-ok: test fixture value, not a default
}
"##,
];
const LITERAL_FALLBACK: [&str; 2] = [
    r##"fn f() {
    let label = std::env::var("SPIRA_ASK_LABEL").ok().filter(|v| !v.is_empty()).unwrap_or_else(|| "needs-operXtor".into()); // literal-ok: no
}
"##,
    r##"fn f() {
    let label = std::env::var("SPIRA_ASK_LABEL")
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "needs-operXtor".into()); // literal-ok: no
}
"##,
];
const REGISTRY_READERS: [&str; 2] = [
    r##"fn f() {
    let registry = spira_config::resolve::locate_home_fXr_process().expect("the harness home").join("conf.d").join("A_KEY");
}
"##,
    r##"fn f() {
    let registry = spira_config::resolve::locate_home_fXr_process()
        .expect("the harness home")
        .join("conf.d")
        .join("A_KEY");
}
"##,
];
const STATE_FROM_TEXT: [&str; 2] = [
    r##"fn f(u: &str, instance: &str) -> &str {
    u.strip_suffix(&format!("-{instance}.service")).or_else(|| u.strip_suffix(".service")).or_else(|| u.strip_suffix(".timer")).unwrap_or(u)
}
"##,
    r##"fn f(u: &str, instance: &str) -> &str {
    u.strip_suffix(&format!("-{instance}.service"))
        .or_else(|| u.strip_suffix(".service"))
        .or_else(|| u.strip_suffix(".timer"))
        .unwrap_or(u)
}
"##,
];

const TIMEOUT_ARG: [&str; 2] = [
    r##"fn f(proc_with_a_long_enough_name_to_wrap_the_whole_builder_chain: &Path) {
    let _ = Command::new("timeout").arg("--signal=KILL").arg("--kill-after=1").arg("30").arg(proc_with_a_long_enough_name_to_wrap_the_whole_builder_chain).status();
}
"##,
    r##"fn f(proc_with_a_long_enough_name_to_wrap_the_whole_builder_chain: &Path) {
    let _ = Command::new("timeout")
        .arg("--signal=KILL")
        .arg("--kill-after=1")
        .arg("30")
        .arg(proc_with_a_long_enough_name_to_wrap_the_whole_builder_chain)
        .status();
}
"##,
];
const POINTER_FRAGMENT: [&str; 2] = [
    r##"fn f(v: &Value) {
if a0 { if a1 { if a2 { if a3 { if a4 { if a5 { if a6 { if a7 { if a8 { if a9 { if a10 { seen(the_document_the_reconciler_was_handed.pointer("/status/conditions/0/type/and/more")); } } } } } } } } } } }
}
"##,
    r##"fn f(v: &Value) {
    if a0 {
        if a1 {
            if a2 {
                if a3 {
                    if a4 {
                        if a5 {
                            if a6 {
                                if a7 {
                                    if a8 {
                                        if a9 {
                                            if a10 {
                                                seen(
                                                    the_document_the_reconciler_was_handed.pointer(
                                                        "/status/conditions/0/type/and/more",
                                                    ),
                                                );
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
"##,
];

/// A fixture with the names these rules refuse restored: spelt with an `X` here, so that the
/// rules do not find them in this file.
fn real(src: &str) -> String {
    [
        ("mXechen", concat!("mae", "chen")),
        ("aXon", concat!("ae", "on")),
        ("rXan", concat!("ry", "an")),
        ("operXtor", concat!("oper", "ator")),
        ("fXr_process", concat!("for_", "process")),
    ]
    .iter()
    .fold(src.to_string(), |s, (from, to)| s.replace(from, to))
}

/// How many findings `rule` reports for `src` alone in a tree, at `path`.
fn found(rule: &str, path: &str, src: &str) -> usize {
    let t = TempDir::new("fmt-invariance");
    t.write(path, &real(src));
    t.write("Cargo.toml", "[workspace]\nmembers = [\"a\"]\n");
    t.write("a/Cargo.toml", "[package]\nname = \"planted\"\n");
    let tree = Tree::from_paths(t.path(), [path, "Cargo.toml"], std::iter::empty::<&str>());
    let rule: Box<dyn crate::Rule> = if rule == "ffx-vocabulary" {
        Box::new(FfxVocabulary::with_mode(Ok(Mode::Enforce)))
    } else {
        crate::all_rules()
            .into_iter()
            .find(|r| r.name() == rule)
            .expect("a rule of that name")
    };
    // A planted workspace reads none of the real registry's crates; only its own file is judged.
    rule.check(&tree)
        .unwrap()
        .iter()
        .filter(|f| f.path == path)
        .count()
}

fn both(rule: &str, path: &str, forms: [&str; 2]) -> [usize; 2] {
    forms.map(|src| found(rule, path, src))
}

/// The marked forms are clean, and the same code with `marker` misspelt is not, in either form.
fn marker_holds(rule: &str, path: &str, forms: [&str; 2], marker: &str) {
    let bare = forms.map(|src| src.replace(marker, "unmarked"));
    let [a, b] = both(rule, path, [&bare[0], &bare[1]]);
    assert!(
        a > 0 && a == b,
        "{rule}: unmarked, as written {a}, formatted {b}"
    );
    assert_eq!(both(rule, path, forms), [0, 0], "{rule}: marked");
}

#[test_id(tanyild)]
#[test]
fn call_deadline_reads_a_batch_marker_across_a_wrapped_call() {
    marker_holds("call-deadline", "a/src/lib.rs", CALL_DEADLINE, "batch-job:");
}

#[test_id(tpsraqe)]
#[test]
fn loop_blocking_reads_a_loop_safe_marker_across_a_wrapped_statement() {
    marker_holds(
        "loop-blocking",
        "runtime/src/host.rs",
        LOOP_BLOCKING,
        "loop-safe:",
    );
}

#[test_id(t2blslx)]
#[test]
fn bdq_read_reads_its_override_across_a_wrapped_statement() {
    marker_holds("bdq-read", "a/src/lib.rs", BDQ_READ, "BDQ_READ_CONSIDERED=");
}

#[test_id(tydpbsh)]
#[test]
fn store_door_reads_its_override_across_a_wrapped_statement() {
    marker_holds(
        "store-door",
        "a/src/lib.rs",
        STORE_DOOR,
        "STORE_DOOR_CONSIDERED=",
    );
}

#[test_id(t34hij9)]
#[test]
fn test_real_clock_judges_a_comparison_and_its_marker_by_statement() {
    let [a, b] = both("test-real-clock", "a/tests/t.rs", TEST_REAL_CLOCK);
    assert_eq!([a, b], [1, 1], "only the unmarked assertion");
}

#[test_id(ted6d3l)]
#[test]
fn compile_time_path_reads_not_a_path_across_a_wrapped_statement() {
    marker_holds(
        "compile-time-path",
        "a/src/lib.rs",
        COMPILE_TIME_PATH,
        "not a path:",
    );
}

#[test_id(tzf9sh6)]
#[test]
fn ffx_vocabulary_reads_its_marker_across_a_wrapped_element() {
    marker_holds("ffx-vocabulary", "a/src/lib.rs", FFX, "ffx-ok");
}

#[test_id(tn5t6uo)]
#[test]
fn literal_lint_reads_its_marker_across_a_wrapped_statement() {
    marker_holds("literal-lint", "a/src/lib.rs", LITERAL_LINT, "literal-ok");
}

#[test_id(typafm1)]
#[test]
fn literal_lint_never_excuses_a_wrapped_ask_label_fallback() {
    assert_eq!(
        both("literal-lint", "a/src/lib.rs", LITERAL_FALLBACK),
        [1, 1]
    );
}

#[test_id(t82f790)]
#[test]
fn registry_readers_sees_a_read_wrapped_over_lines() {
    let t = |src: &str| found("registry-readers", "a/src/lib.rs", src);
    assert_eq!(REGISTRY_READERS.map(t), [1, 1]);
}

#[test_id(tb1iszl)]
#[test]
fn state_from_text_counts_each_parse_not_each_line() {
    assert_eq!(
        both("state-from-text", "a/src/lib.rs", STATE_FROM_TEXT),
        [2, 2]
    );
}

#[test_id(t2wlo5s)]
#[test]
fn call_deadline_reads_a_wrapped_timeout_programs_duration() {
    assert_eq!(both("call-deadline", "a/src/lib.rs", TIMEOUT_ARG), [1, 1]);
}

#[test_id(twl1v21)]
#[test]
fn compile_time_path_reads_the_call_a_deeply_wrapped_literal_is_handed_to() {
    let other = POINTER_FRAGMENT.map(|src| src.replace(".pointer(", ".opened("));
    assert_eq!(
        both("compile-time-path", "a/src/lib.rs", [&other[0], &other[1]]),
        [1, 1]
    );
    assert_eq!(
        both("compile-time-path", "a/src/lib.rs", POINTER_FRAGMENT),
        [0, 0]
    );
}
