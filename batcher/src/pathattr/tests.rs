use super::*;

fn m(id: &str, paths: &[&str]) -> MemberPaths {
    MemberPaths {
        id: id.into(),
        paths: paths.iter().map(|p| p.to_string()).collect(),
        resolution: None,
    }
}

fn resolution(paths: &[&str]) -> ResolutionPaths {
    ResolutionPaths {
        sha: "res1".into(),
        onto_label: "main".into(),
        paths: paths.iter().map(|p| p.to_string()).collect(),
    }
}

#[test_id(t9eyi21)]
#[test]
fn a_red_naming_only_a_file_the_resolution_wrote_is_the_resolutions_fault() {
    let own = vec!["a/src/own.rs".to_string()];
    let res = resolution(&["a/src/merged.rs"]);
    assert_eq!(
        fault("FAIL a/src/merged.rs:3 boom", &res, &own),
        Fault::Resolution
    );
}

#[test_id(tvfywgm)]
#[test]
fn a_red_naming_a_file_of_the_members_own_commits_is_the_members_fault() {
    let own = vec!["a/src/own.rs".to_string(), "a/src/merged.rs".to_string()];
    let res = resolution(&["a/src/merged.rs"]);
    assert_eq!(fault("FAIL a/src/own.rs:3 boom", &res, &own), Fault::Member);
    assert_eq!(
        fault("a/src/own.rs and a/src/merged.rs", &res, &own),
        Fault::Member
    );
    assert_eq!(fault("nothing named", &res, &own), Fault::Member);
}

#[test_id(tkjqd8d)]
#[test]
fn a_file_only_the_resolution_wrote_implicates_its_member_in_attribution() {
    let mut a = m("sp-a", &["a/src/own.rs"]);
    a.resolution = Some(resolution(&["a/src/merged.rs"]));
    let reds = [red("t", "FAIL a/src/merged.rs:3", &[])];
    assert_eq!(
        attribute(&reds, &[a, m("sp-b", &["b/src/x.rs"])]),
        Verdict::Eject(vec![("sp-a".into(), "t: names a/src/merged.rs".into())])
    );
}

fn red(suite: &str, evidence: &str, own: &[&str]) -> Red {
    Red {
        suite: suite.into(),
        evidence: evidence.into(),
        own: own.iter().map(|g| g.to_string()).collect(),
    }
}

fn round() -> Vec<MemberPaths> {
    vec![
        m(
            "sp-2yclhz",
            &[
                "sentinel/src/check4.rs",
                "sentinel/src/audit.rs",
                "sentinel/src/lib.rs",
            ],
        ),
        m(
            "sp-73vuz3",
            &["systemd/spira-nix-gc.service", "systemd/spira-nix-gc.timer"],
        ),
        m(
            "sp-38qf5k",
            &["batcher-cut/src/pace.rs", "batcher-cut/src/io.rs"],
        ),
        m("sp-other", &["doc/notes.md", "sentinel/src/lib.rs"]),
    ]
}

fn eject_ids(v: &Verdict) -> Vec<&str> {
    match v {
        Verdict::Eject(o) => o.iter().map(|(id, _)| id.as_str()).collect(),
        Verdict::Ambiguous(_) => vec![],
    }
}

#[test_id(t4auii7)]
#[test]
fn r_auto_58_fence_names_check4() {
    let r = red(
        "fence: event-taxonomy",
        "event-taxonomy: sentinel/src/check4.rs: no call site emits bead.poisoned",
        &[],
    );
    assert_eq!(eject_ids(&attribute(&[r], &round())), ["sp-2yclhz"]);
}

#[test_id(t5zshhv)]
#[test]
fn r_auto_58_recert_names_units() {
    let r = red("doctor", "world_planes.rs:39 units with no valid Plane=: [\"spira-nix-gc.service\", ...] and doctor spira-nix-gc-prod.service's ExecStart", &[]);
    assert_eq!(eject_ids(&attribute(&[r], &round())), ["sp-73vuz3"]);
}

#[test_id(t9dlr5b)]
#[test]
fn r_auto_59_two_reds_two_owners() {
    let a = red(
        "test-wire-token",
        "grep: /w/sentinel/src/audit.rs: No such file",
        &[],
    );
    let b = red(
        "test-batcher-cut-x",
        "wanted [PR 1 opened] in [no round cut: no trigger]",
        &["batcher-cut/"],
    );
    let v = attribute(&[a, b], &round());
    assert_eq!(eject_ids(&v), ["sp-2yclhz", "sp-38qf5k"]);
}

#[test_id(trigmcv)]
#[test]
fn a_red_naming_two_members_is_ambiguous_with_both_listed() {
    let r = red(
        "s",
        "sentinel/src/audit.rs and batcher-cut/src/io.rs both failed",
        &[],
    );
    match attribute(&[r], &round()) {
        Verdict::Ambiguous(rows) => assert_eq!(
            rows[0].candidates.keys().collect::<Vec<_>>(),
            ["sp-2yclhz", "sp-38qf5k"]
        ),
        v => panic!("{v:?}"),
    }
}

#[test_id(tl1yktf)]
#[test]
fn a_red_naming_no_member_pauses() {
    let r = red(
        "s",
        "assertion failed at unrelated/thing.rs:3",
        &["elsewhere/"],
    );
    assert!(matches!(attribute(&[r], &round()), Verdict::Ambiguous(_)));
}

#[test_id(t44uosr)]
#[test]
fn one_ambiguous_red_pauses_the_round_even_if_another_is_owned() {
    let a = red("a", "sentinel/src/check4.rs", &[]);
    let b = red("b", "nothing here", &[]);
    assert!(matches!(
        attribute(&[a, b], &round()),
        Verdict::Ambiguous(_)
    ));
}

#[test_id(ty2bvho)]
#[test]
fn no_reds_is_ambiguous() {
    assert!(matches!(attribute(&[], &round()), Verdict::Ambiguous(_)));
}

#[test_id(txpwoua)]
#[test]
fn generic_bare_basenames_implicate_nobody() {
    let r = red("s", "error in lib.rs:12", &[]);
    assert!(matches!(attribute(&[r], &round()), Verdict::Ambiguous(_)));
}

#[test_id(tiav27v)]
#[test]
fn evidence_outranks_own_paths() {
    let r = red("s", "sentinel/src/check4.rs missing", &["batcher-cut/"]);
    assert_eq!(eject_ids(&attribute(&[r], &round())), ["sp-2yclhz"]);
}

#[test_id(tlj7kji)]
#[test]
fn parses_reds_file() {
    let t = "@@ a own=x/,y*.sh\nline 1\n@@ b\nline 2\n";
    let r = parse_reds(t).unwrap();
    assert_eq!(r.len(), 2);
    assert_eq!(r[0].own, ["x/", "y*.sh"]);
    assert_eq!(r[1].evidence, "line 2\n");
    assert!(parse_reds("stray\n").is_err());
}

#[test_id(t018zyo)]
#[test]
fn glob_matches() {
    assert!(glob("test-*.sh", "test-a.sh"));
    assert!(!glob("test-*.sh", "test-a.rs"));
    assert!(glob("a/", "a/b/c"));
    assert!(!glob("a/", "ab/c"));
}

const FEATURE_PANIC: &str = "thread 'x' panicked at round-vm/tests/unit_deadline_real.rs:39:5:\nerror: the package 'tiny' does not contain this feature: integration\n";

#[test_id(th7mpkg)]
#[test]
fn a_red_naming_a_test_file_no_member_touched_is_owned_by_the_one_member_that_touches_its_crate() {
    let members = vec![
        m("sp-a", &["round-vm/src/run.rs", "round-vm/Cargo.toml"]),
        m("sp-b", &["docs/x.md"]),
    ];
    let v = attribute(&[red("integration-tests", FEATURE_PANIC, &[])], &members);
    assert_eq!(eject_ids(&v), ["sp-a"]);
}

#[test_id(tgtatju)]
#[test]
fn a_red_naming_a_crate_two_members_touch_stays_ambiguous() {
    let members = vec![
        m("sp-a", &["round-vm/src/run.rs"]),
        m("sp-b", &["round-vm/src/vm.rs"]),
    ];
    assert!(matches!(
        attribute(&[red("integration-tests", FEATURE_PANIC, &[])], &members),
        Verdict::Ambiguous(_)
    ));
}

#[test_id(t0a7ifv)]
#[test]
fn the_exact_file_outranks_its_crate() {
    let members = vec![
        m("sp-a", &["round-vm/tests/unit_deadline_real.rs"]),
        m("sp-b", &["round-vm/src/vm.rs"]),
    ];
    assert_eq!(
        eject_ids(&attribute(
            &[red("integration-tests", FEATURE_PANIC, &[])],
            &members
        )),
        ["sp-a"]
    );
}

#[test_id(t55i3ub)]
#[test]
fn a_top_level_directory_that_is_not_a_crate_does_not_stand_for_its_crate() {
    let members = vec![m("sp-a", &["spira/test-other.sh"])];
    assert!(matches!(
        attribute(&[red("fence", "spira/test-x.sh: bad", &[])], &members),
        Verdict::Ambiguous(_)
    ));
}

#[test_id(tmuig7r)]
#[test]
fn a_crate_relative_token_names_no_members_file() {
    let members = vec![m("sp-a", &["spira-runtime/src/lib.rs"])];
    for evidence in [
        "panicked at src/lib.rs:7",
        "error in lib.rs:7",
        "./src/lib.rs:7",
    ] {
        match attribute(&[red("t", evidence, &[])], &members) {
            Verdict::Ambiguous(rows) => {
                assert!(rows[0].candidates.is_empty(), "{evidence}: {rows:?}")
            }
            v => panic!("{evidence}: {v:?}"),
        }
        assert!(
            named_among(evidence, &members[0].paths).is_empty(),
            "{evidence}"
        );
    }
    let deeper = vec!["sim/tests/it/rounds.rs".to_string()];
    assert!(named_among("tests/it/rounds.rs:1 it/rounds.rs:1", &deeper).is_empty());
}

#[test_id(tst1kms)]
#[test]
fn a_token_carrying_the_crate_directory_names_the_members_file() {
    let members = vec![m("sp-a", &["spira-runtime/src/lib.rs"])];
    // not a path: red output text
    for evidence in [
        "spira-runtime/src/lib.rs:7",
        "/w/spira-runtime/src/lib.rs:7",
    ] {
        assert_eq!(
            attribute(&[red("t", evidence, &[])], &members),
            Verdict::Eject(vec![(
                "sp-a".into(),
                "t: names spira-runtime/src/lib.rs".into()
            )]),
            "{evidence}"
        );
        assert_eq!(
            named_among(evidence, &members[0].paths),
            [&members[0].paths[0]],
            "{evidence}"
        );
    }
    let nested = vec!["tools/sandbox/src/run.rs".to_string()];
    assert_eq!(named_among("sandbox/src/run.rs:1", &nested), [&nested[0]]);
}

#[test_id(ty6n14c)]
#[test]
fn a_red_in_a_crate_whose_test_reads_a_changed_file_names_the_member_that_changed_it() {
    let tree = testkit::TempDir::new("pathattr-reads");
    for (rel, text) in [
        ("a/src/x.rs", ""),
        ("b/src/lib.rs", ""),
        (
            "b/tests/t.rs",
            "fn f() { let _ = include_str!(\"../../a/src/x.rs\"); }\n",
        ),
    ] {
        let p = tree.path().join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }
    let crates = ["a", "b"].map(|n| source_reads::Crate {
        name: n.into(),
        dir: n.into(),
    });
    let reads = Reads::scan(tree.path(), &crates);
    let members = [m("sp-a", &["a/src/x.rs"]), m("sp-c", &["c/src/y.rs"])];
    let reds = [red("unit-tests", "FAIL b/tests/t.rs:3 boom", &[])];
    assert!(matches!(
        attribute(&reds, &members),
        Verdict::Ambiguous(rows) if rows[0].candidates.is_empty()
    ));
    assert_eq!(
        eject_ids(&attribute_reading(&reds, &members, &reads)),
        ["sp-a"]
    );
}
