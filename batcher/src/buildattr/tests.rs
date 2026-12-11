use super::*;

fn diff(id: &str, paths: &[&str], added: &str) -> MemberDiff {
    MemberDiff {
        id: id.into(),
        paths: paths.iter().map(|p| p.to_string()).collect(),
        added: added.into(),
    }
}

const E0063: &str = "   Compiling spira-lc v0.1.0\nerror[E0063]: missing field `directed` in initializer of `BeadEventKind`\n   --> spira-lc/src/callers.rs:726:13\n    |\n726 |             BeadEventKind::Claim {\n";

#[test_id(tzumehi)]
#[test]
fn compiler_errors_carry_their_file_line_and_message() {
    let e = compile_errors(E0063);
    assert_eq!(e.len(), 1);
    assert_eq!(
        (e[0].file.as_str(), e[0].line),
        ("spira-lc/src/callers.rs", 726)
    );
    assert!(e[0].message.contains("missing field `directed`"));
    assert!(
        compile_errors("warning: unused variable: `x`\n --> a/src/b.rs:1:1\n").is_empty(),
        "a warning is not a build red"
    );
}

#[test_id(tf8dwys)]
#[test]
fn an_initializer_is_not_a_definition_of_the_field_it_sets() {
    assert!(defines("+    directed: bool,", "directed"));
    assert!(defines(
        "+    pub(crate) directed: Option<String>,",
        "directed"
    ));
    assert!(defines("+pub fn directed(&self)", "directed"));
    assert!(!defines("+                directed: false,", "directed"));
    assert!(!defines(
        "+                directed: String::new(),",
        "directed"
    ));
    assert!(!defines("+    x.directed();", "directed"));
}

#[test_id(t8gvcn6)]
#[test]
fn only_a_signal_exit_of_the_runner_is_a_signal_death() {
    assert!(is_signal_death(
        "round-vm: PHASE-FAILED phase=suites rc=134"
    ));
    assert!(is_signal_death(
        "the remote runner exited 139, outside testenv's contract"
    ));
    assert!(!is_signal_death("round-vm: PHASE-FAILED phase=suites rc=2"));
    assert!(!is_signal_death(
        "round-vm: PHASE-FAILED phase=build rc=134"
    ));
    assert!(!is_signal_death("round-vm: harness fault — over-cap: exceeded the 600s wall bound (OVER-CAP) PHASE-FAILED phase=suites rc=137"));
    assert!(!is_signal_death(
        "the remote runner exited 101, outside testenv's contract"
    ));
}

#[test_id(tw0fmoo)]
#[test]
fn runner_touchers_match_the_directories_and_not_their_lookalikes() {
    let ds = [
        diff("a", &["round-vm/src/run.rs"], ""),
        diff("b", &["testenv/src/x.rs"], ""),
        diff("c", &["round-vm-extra/x"], ""),
        diff("d", &["doc/round-vm/x"], ""),
    ];
    let ids: Vec<&str> = runner_touchers(&ds).iter().map(|d| d.id.as_str()).collect();
    assert_eq!(ids, ["a", "b"]);
}

#[test_id(tz2gza6)]
#[test]
fn a_hand_written_resolve_steps_refusal_is_a_config_fault() {
    let none = testkit::TempDir::new("batcher-hand-step");
    let env = Default::default();
    let input = spira_config::resolve::ResolveInput {
        env: &env,
        home: none.path(),
        repo: none.path(),
        toml: None,
        conf_d: none.path(),
    };
    let refusal = spira_config::resolve::resolve(input)
        .unwrap_err()
        .to_string();
    assert!(is_config_fault(&refusal), "{refusal}");
}

#[test_id(tscbii7)]
#[test]
fn an_error_in_a_crate_relative_file_is_touched_by_no_member() {
    let ds = [MemberDiff {
        id: "sp-a".into(),
        paths: vec!["spira-runtime/src/lib.rs".into()],
        added: String::new(),
    }];
    let at = |file: &str| CompileError {
        head: "error".into(),
        message: "boom".into(),
        file: file.into(),
        line: 7,
        defined: None,
    };
    assert!(touchers(&at("src/lib.rs"), &ds).is_empty());
    assert_eq!(touchers(&at("spira-runtime/src/lib.rs"), &ds).len(), 1);
}

const E0061: &str = "error[E0061]: this function takes 3 arguments but 2 arguments were supplied\n   --> deciders/intake-filings/src/lib.rs:180:17\n    |\n180 |         let gap = min_gap_ms(a, b);\n    |                   ^^^^^^^^^^------ an argument of type `u64` is missing\n    |\nnote: function defined here\n   --> task-kernel/src/decide.rs:42:8\n    |\n42  | pub fn min_gap_ms(a: u64, b: u64) -> u64 {\n    |        ^^^^^^^^^^\n\nerror: aborting due to 1 previous error\n";

#[test_id(t7x55wx)]
#[test]
fn a_defined_here_note_names_the_definitions_path_and_item_matched_on_the_whole_identifier() {
    let e = compile_errors(E0061);
    assert_eq!(e.len(), 1, "{e:?}");
    let at = e[0].defined.as_ref().expect("the note's location");
    assert_eq!(
        (at.file.as_str(), at.line, at.item.as_str()),
        ("task-kernel/src/decide.rs", 42, "min_gap_ms")
    );
    let changed = "+++ b/task-kernel/src/decide.rs\n-pub fn min_gap_ms(a: u64, b: u64, c: u64) -> u64 {\n+pub fn min_gap_ms(a: u64, b: u64) -> u64 {\n";
    assert_eq!(
        changed_definition(changed, &at.file, &at.item).as_deref(),
        Some("+pub fn min_gap_ms(a: u64, b: u64) -> u64 {")
    );
    let longer = "+++ b/task-kernel/src/decide.rs\n+pub fn min_gap_ms_floor(a: u64) -> u64 {\n";
    assert_eq!(changed_definition(longer, &at.file, &at.item), None);
    let elsewhere = "+++ b/task-kernel/src/other.rs\n+pub fn min_gap_ms(a: u64, b: u64) -> u64 {\n";
    assert_eq!(changed_definition(elsewhere, &at.file, &at.item), None);
}

#[test_id(toxfii5)]
#[test]
fn an_error_whose_note_names_a_definition_is_tied_only_to_the_member_that_changed_it() {
    let e = &compile_errors(E0061)[0];
    let diff = |file: &str, line: &str| format!("+++ b/{file}\n{line}\n");
    let diffs = vec![
        (
            "b1".to_string(),
            diff(
                "deciders/intake-filings/src/lib.rs",
                "+let gap = min_gap_ms(a, b);",
            ),
        ),
        (
            "b2".to_string(),
            diff(
                "task-kernel/src/decide.rs",
                "+pub fn min_gap_ms(a: u64, b: u64) -> u64 {",
            ),
        ),
        (
            "b3".to_string(),
            diff(
                "task-kernel/src/decide.rs",
                "+pub fn min_gap_ms_floor(a: u64) -> u64 {",
            ),
        ),
    ];
    assert_eq!(
        definition_ties(e, &diffs),
        [(
            "b2".to_string(),
            "+pub fn min_gap_ms(a: u64, b: u64) -> u64 {".to_string()
        )]
    );
}
