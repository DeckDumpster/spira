//! What each of the batcher's attribution rules finds for one failure: every match, in round
//! order, as evidence. The rules are the batcher's own, so the two cannot read one input two ways.

use batcher::buildattr::{self, MemberDiff};
use batcher::{evidence, pathattr, unitattr};
use lifecycle::mending::ProbeRecord;
use spira_config::round_reads;

use crate::pack::{Member, Spec};
use crate::verbs::{self, World};

fn diffs(members: &[Member]) -> Vec<MemberDiff> {
    members
        .iter()
        .map(|m| MemberDiff {
            id: m.bead.clone(),
            paths: m.files.clone(),
            added: m
                .diff
                .lines()
                .filter(|l| l.starts_with('+') && !l.starts_with("+++"))
                .map(|l| format!("{l}\n"))
                .collect(),
        })
        .collect()
}

fn ids(list: &[&MemberDiff]) -> String {
    if list.is_empty() {
        return "none".into();
    }
    list.iter()
        .map(|m| m.id.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}

fn named(list: &[String]) -> String {
    if list.is_empty() {
        "none".into()
    } else {
        list.join(", ")
    }
}

fn files_added_in(diff: &str, line: &str) -> Vec<String> {
    let (mut file, mut out) = (String::new(), Vec::new());
    for l in diff.lines() {
        if let Some(f) = l.strip_prefix("+++ b/") {
            file = f.to_string();
        } else if l.strip_prefix('+').is_some_and(|a| a.trim() == line) && !out.contains(&file) {
            out.push(file.clone());
        }
    }
    out
}

fn compile(out: &mut String, output: &str, ds: &[MemberDiff]) {
    out.push_str("\n## Compiler errors\n");
    let errors = buildattr::compile_errors(output);
    if errors.is_empty() {
        out.push_str("none in the output\n");
    }
    for e in &errors {
        out.push_str(&format!(
            "- {} at {}:{}: {}\n  members touching {}: {}\n  members providing what it names: {}\n",
            e.head,
            e.file,
            e.line,
            e.message,
            e.file,
            ids(&buildattr::touchers(e, ds)),
            ids(&buildattr::providers(e, ds))
        ));
    }
}

fn paths_rule(out: &mut String, title: &str, hit: Vec<&MemberDiff>, held: impl Fn(&str) -> bool) {
    out.push_str(&format!("\n## {title}\n"));
    if hit.is_empty() {
        out.push_str("no member\n");
    }
    for m in hit {
        let paths: Vec<String> = m.paths.iter().filter(|p| held(p)).cloned().collect();
        out.push_str(&format!("- {}: {}\n", m.id, paths.join(", ")));
    }
}

fn config(w: &dyn World, out: &mut String, spec: &Spec, members: &[Member]) {
    out.push_str(&format!(
        "\n## Config keys added or retired\nthe output {} a config fault (\"is not declared\")\n",
        if buildattr::is_config_fault(&spec.output) {
            "shows"
        } else {
            "does not show"
        }
    ));
    let git = |args: &[&str]| w.git(&spec.repo, args);
    let mut any = false;
    for m in members {
        let (added, retired, problems) = round_reads::config_key_changes(&git, &spec.base, &m.tip);
        if !added.is_empty() || !retired.is_empty() {
            any = true;
            out.push_str(&format!(
                "- {}: adds: {}; retires: {}\n",
                m.bead,
                added.join(","),
                retired.join(",")
            ));
        }
        for p in problems {
            any = true;
            out.push_str(&format!(
                "- {}: unreadable, so no change was found there: {p}\n",
                m.bead
            ));
        }
    }
    if !any {
        out.push_str("no member\n");
    }
}

fn assertion(out: &mut String, spec: &Spec, ds: &[MemberDiff], members: &[Member]) {
    out.push_str("\n## Added line equal to one side of a failed assertion\n");
    let delta = unitattr::assertion_delta(&spec.output);
    if delta.is_empty() {
        out.push_str("no failed assertion with a line only one side holds\n");
        return;
    }
    out.push_str(&format!(
        "lines one side holds alone: {}\n",
        delta.join(" | ")
    ));
    let hits = unitattr::assertion_hits(&delta, ds);
    if hits.is_empty() {
        out.push_str("no member\n");
    }
    for (id, line) in hits {
        let diff = members
            .iter()
            .find(|m| m.bead == id)
            .map_or("", |m| m.diff.as_str());
        out.push_str(&format!(
            "- {id} adds `{line}` in {}\n",
            named(&files_added_in(diff, &line))
        ));
    }
}

fn lint(out: &mut String, output: &str, ds: &[MemberDiff]) {
    out.push_str("\n## Lint and fence findings\n");
    let records: Vec<spira_lint::record::FindingRecord> = output
        .lines()
        .filter_map(|l| spira_lint::record::FindingRecord::parse(l.trim()).ok())
        .collect();
    if records.is_empty() {
        out.push_str("no typed finding record in the output\n");
    }
    let changed: Vec<(String, Vec<String>)> =
        ds.iter().map(|m| (m.id.clone(), m.paths.clone())).collect();
    for r in &records {
        let rule_files: Vec<&str> = [Some(r.rule_source.as_str()), r.allow_file.as_deref()]
            .into_iter()
            .flatten()
            .collect();
        let (by_path, by_rule) = evidence::lint_holders(&changed, &r.path, &rule_files);
        let list = |v: Vec<&String>| {
            if v.is_empty() {
                "none".to_string()
            } else {
                v.into_iter()
                    .map(String::as_str)
                    .collect::<Vec<_>>()
                    .join(", ")
            }
        };
        out.push_str(&format!("- {r}\n  members holding {}: {}\n  members holding the rule's source or allow file ({}): {}\n", r.path, list(by_path), rule_files.join(", "), list(by_rule)));
    }
}

fn suite(out: &mut String, spec: &Spec, ds: &[MemberDiff]) {
    let naming: Vec<&MemberDiff> = ds
        .iter()
        .filter(|m| !pathattr::named_among(&spec.suite, &m.paths).is_empty())
        .collect();
    let title = format!("Members whose diff touches the suite {}", spec.suite);
    paths_rule(out, &title, naming, |p| {
        !pathattr::named_among(&spec.suite, std::slice::from_ref(&p.to_string())).is_empty()
    });
}

fn resolution(w: &dyn World, out: &mut String, spec: &Spec, members: &[Member]) {
    out.push_str("\n## Members that entered at a conflict resolution\n");
    let mut any = false;
    for m in members {
        if w.git(
            &spec.repo,
            &["rev-parse", "--verify", &format!("{}^2", m.tip)],
        )
        .is_err()
        {
            continue;
        }
        any = true;
        let listed = w
            .git(&spec.repo, &evidence::resolution_paths_args(&m.tip))
            .unwrap_or_default();
        let resolved: Vec<String> = listed.lines().map(str::to_string).collect();
        let (in_resolution, in_own) = evidence::resolution_split(&spec.output, &resolved, &m.files);
        out.push_str(&format!(
            "- {}: evidence paths in the resolution: {}; in the member's own lines: {}\n",
            m.bead,
            named(&in_resolution),
            named(&in_own)
        ));
    }
    if !any {
        out.push_str("no member\n");
    }
}

/// What each attribution rule finds in the failure's output and the members' diffs, recorded on the failure.
pub fn attribution(w: &dyn World, spec_path: &str) -> Result<String, String> {
    let spec = verbs::load_spec(w, spec_path)?;
    let mut out = report(w, &spec, &verbs::members(w, &spec)?);
    let rec = ProbeRecord {
        call: "attribution".into(),
        without: vec![],
        tests: vec![],
        answer: out.clone(),
        failed: vec![],
        kept: String::new(),
        ..Default::default()
    };
    out.push_str(&verbs::record(w, &spec, rec));
    Ok(out)
}

pub(crate) fn report(w: &dyn World, spec: &Spec, members: &[Member]) -> String {
    let ds = diffs(members);
    let mut out = format!("attribution {} pass {} {}: what each rule finds, as evidence and not a verdict; every match, in round order\n", spec.batch, spec.pass, spec.suite);
    compile(&mut out, &spec.output, &ds);
    paths_rule(
        &mut out,
        "Members changing the round image recipe",
        buildattr::recipe_touchers(&ds),
        |p| buildattr::RECIPE_PATHS.contains(&p),
    );
    paths_rule(
        &mut out,
        "Members changing the code that runs the suites",
        buildattr::runner_touchers(&ds),
        |p| buildattr::RUNNER_PATHS.iter().any(|r| p.starts_with(r)),
    );
    config(w, &mut out, spec, members);
    assertion(&mut out, spec, &ds, members);
    lint(&mut out, &spec.output, &ds);
    suite(&mut out, spec, &ds);
    resolution(w, &mut out, spec, members);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::probe::{ProbeAnswer, ProbeRequest};
    use std::cell::RefCell;
    use std::collections::HashMap;

    struct Fake {
        spec: String,
        git: HashMap<String, String>,
        lc_calls: RefCell<Vec<String>>,
        proof: Option<String>,
    }

    impl Fake {
        fn new(suite: &str, output: &str, members: &[(&str, &[&str], &str)]) -> Fake {
            let listed: Vec<_> = members
                .iter()
                .map(|(b, _, _)| serde_json::json!({"bead": b, "tip": format!("t-{b}")}))
                .collect();
            let spec = serde_json::json!({"batch": "r-1", "pass": 2, "suite": suite, "repo": "repo", "base": "main", "output": output, "members": listed});
            let mut git = HashMap::new();
            for (b, files, diff) in members {
                git.insert(format!("diff --name-only main...t-{b}"), files.join("\n"));
                git.insert(format!("diff main...t-{b}"), diff.to_string());
            }
            Fake {
                spec: spec.to_string(),
                git,
                lc_calls: RefCell::new(vec![]),
                proof: None,
            }
        }
    }

    impl World for Fake {
        fn lc(&self, args: &[&str]) -> (i32, String) {
            self.lc_calls.borrow_mut().push(args.join(" "));
            (0, "[]".into())
        }
        fn git(&self, _repo: &str, args: &[&str]) -> Result<String, String> {
            self.git
                .get(&args.join(" "))
                .cloned()
                .ok_or_else(|| format!("no git answer for {args:?}"))
        }
        fn read(&self, path: &str) -> Result<String, String> {
            if path.ends_with(".proof") {
                return self
                    .proof
                    .clone()
                    .ok_or_else(|| format!("{path}: not found"));
            }
            Ok(self.spec.clone())
        }
        fn deadline_secs(&self) -> Result<u64, String> {
            Ok(1)
        }
        fn wiki(&self) -> Result<String, String> {
            Ok(String::new())
        }
        fn now(&self) -> i64 {
            0
        }
        fn sleep(&self, _secs: u64) {}
        fn probe_request(&self, _dir: &str, _id: &str, _req: &ProbeRequest) -> Result<(), String> {
            Ok(())
        }
        fn probe_answer(&self, _dir: &str, _id: &str) -> Result<Option<ProbeAnswer>, String> {
            Ok(None)
        }
    }

    fn section<'a>(out: &'a str, title: &str) -> &'a str {
        let from = out
            .find(&format!("## {title}"))
            .unwrap_or_else(|| panic!("no section {title}: {out}"));
        let rest = &out[from..];
        rest[3..].find("\n## ").map_or(rest, |n| &rest[..n + 3])
    }

    #[test_id(tieixvj)]
    #[test]
    fn a_manifest_error_two_members_touch_lists_both_in_round_order() {
        let w = Fake::new(
            "build",
            "error: failed to parse manifest\n --> a/Cargo.toml:3:1\n",
            &[
                ("sp-1", &["a/Cargo.toml"], "+x"),
                ("sp-0", &["docs/x.md"], "+y"),
                ("sp-2", &["a/Cargo.toml"], "+z"),
            ],
        );
        let out = attribution(&w, "spec").unwrap();
        assert!(
            section(&out, "Compiler errors").contains("members touching a/Cargo.toml: sp-1, sp-2"),
            "{out}"
        );
    }

    #[test_id(ti0xs7z)]
    #[test]
    fn the_members_providing_what_an_error_names_are_all_listed() {
        let out_text =
            "error[E0425]: cannot find value `gone` in this scope\n --> a/src/lib.rs:3:1\n";
        let w = Fake::new(
            "build",
            out_text,
            &[
                (
                    "sp-1",
                    &["a/src/x.rs"],
                    "+++ b/a/src/x.rs\n+pub fn gone() {}",
                ),
                (
                    "sp-2",
                    &["a/src/y.rs"],
                    "+++ b/a/src/y.rs\n+pub fn gone() {}",
                ),
                ("sp-3", &["a/src/lib.rs"], "+use gone;"),
            ],
        );
        let out = attribution(&w, "spec").unwrap();
        let s = section(&out, "Compiler errors");
        assert!(
            s.contains("members touching a/src/lib.rs: sp-3")
                && s.contains("providing what it names: sp-1, sp-2"),
            "{out}"
        );
    }

    #[test_id(ttot0b8)]
    #[test]
    fn every_member_changing_the_image_recipe_is_listed() {
        let w = Fake::new(
            "build",
            "",
            &[
                ("sp-1", &["flake.lock"], ""),
                ("sp-2", &["docs/a.md"], ""),
                (
                    "sp-3",
                    &["rust-toolchain.toml", "round-vm/wait-image.sh"],
                    "",
                ),
            ],
        );
        let out = attribution(&w, "spec").unwrap();
        let s = section(&out, "Members changing the round image recipe");
        assert!(
            s.contains("- sp-1: flake.lock\n- sp-3: rust-toolchain.toml, round-vm/wait-image.sh\n")
                && !s.contains("sp-2"),
            "{out}"
        );
    }

    #[test_id(taai00n)]
    #[test]
    fn every_member_changing_the_runner_code_is_listed() {
        let w = Fake::new(
            "build",
            "",
            &[
                ("sp-1", &["testenv/src/run.rs"], ""),
                ("sp-2", &["round-vm/src/run.rs", "a/b.rs"], ""),
                ("sp-3", &["a/b.rs"], ""),
            ],
        );
        let out = attribution(&w, "spec").unwrap();
        let s = section(&out, "Members changing the code that runs the suites");
        assert!(
            s.contains("- sp-1: testenv/src/run.rs\n- sp-2: round-vm/src/run.rs\n")
                && !s.contains("sp-3"),
            "{out}"
        );
    }

    #[test_id(tktip6h)]
    #[test]
    fn every_member_that_adds_or_retires_a_config_key_is_listed_with_the_change() {
        let mut w = Fake::new(
            "build",
            "error: key `a_secs` is not declared\n",
            &[
                ("sp-1", &["x"], ""),
                ("sp-2", &["y"], ""),
                ("sp-3", &["z"], ""),
            ],
        );
        for (b, status, fixture) in [
            ("sp-1", "A\tspira/conf.d/NEW_SECS\n", "[spira]\nkeep = 1\n"),
            ("sp-2", "", "[spira]\n"),
            ("sp-3", "", "[spira]\nkeep = 1\n"),
        ] {
            w.git.insert(
                format!("diff --name-status --no-renames main...t-{b} -- spira/conf.d/"),
                status.into(),
            );
            w.git
                .insert(format!("merge-base main t-{b}"), "fork\n".into());
            w.git.insert(
                format!("show t-{b}:{}", round_reads::FIXTURE),
                fixture.into(),
            );
        }
        w.git.insert(
            format!("show fork:{}", round_reads::FIXTURE),
            "[spira]\nkeep = 1\n".into(),
        );
        let out = attribution(&w, "spec").unwrap();
        let s = section(&out, "Config keys added or retired");
        assert!(s.contains("shows a config fault"), "{out}");
        assert!(
            s.contains("- sp-1: adds: NEW_SECS; retires: \n- sp-2: adds: ; retires: keep\n")
                && !s.contains("sp-3"),
            "{out}"
        );
    }

    #[test_id(trxt00h)]
    #[test]
    fn every_member_adding_a_line_one_side_of_a_failed_assertion_holds_alone_is_listed_with_it() {
        let output = "thread 't' panicked at x.rs:1:1:\nassertion `left == right` failed\n  left: \"a\\nstatus = 1\"\n right: \"a\"\n";
        let w = Fake::new(
            "unit",
            output,
            &[
                ("sp-1", &["g/a.rs"], "+++ b/g/a.rs\n+  status = 1"),
                ("sp-2", &["g/b.rs"], "+++ b/g/b.rs\n+other"),
                ("sp-3", &["g/c.rs"], "+++ b/g/c.rs\n+status = 1"),
            ],
        );
        let out = attribution(&w, "spec").unwrap();
        let s = section(&out, "Added line equal to one side of a failed assertion");
        assert!(
            s.contains("- sp-1 adds `status = 1` in g/a.rs\n- sp-3 adds `status = 1` in g/c.rs\n")
                && !s.contains("sp-2"),
            "{out}"
        );
    }

    #[test_id(tvsw4lg)]
    #[test]
    fn a_lint_finding_lists_every_member_whose_paths_hold_it_and_every_one_holding_its_rule_file() {
        let rec = spira_lint::record::FindingRecord {
            schema: 1,
            rule: "r".into(),
            path: "a/src/m.rs".into(),
            line: Some(4),
            message: "no".into(),
            rule_source: "spira-lint/src/rules/r.rs".into(),
            allow_file: Some("spira/r.allow".into()),
        };
        let w = Fake::new(
            "spira-lint",
            &format!("lint red\n{}\n", rec.to_line()),
            &[
                ("sp-1", &["a/src/m.rs"], ""),
                ("sp-2", &["spira-lint/src/rules/r.rs"], ""),
                ("sp-3", &["a/src/m.rs", "spira/r.allow"], ""),
                ("sp-4", &["docs/x"], ""),
            ],
        );
        let out = attribution(&w, "spec").unwrap();
        let s = section(&out, "Lint and fence findings");
        assert!(
            s.contains("members holding a/src/m.rs: sp-1, sp-3\n"),
            "{out}"
        );
        assert!(
            s.contains("allow file (spira-lint/src/rules/r.rs, spira/r.allow): sp-2, sp-3\n"),
            "{out}"
        );
    }

    #[test_id(tgytepv)]
    #[test]
    fn every_member_whose_diff_touches_the_failing_suite_is_listed() {
        let w = Fake::new(
            "test-x.sh",
            "FAIL",
            &[
                ("sp-1", &["spira/test-x.sh"], ""),
                ("sp-2", &["spira/lib.sh"], ""),
                ("sp-3", &["x/test-x.sh"], ""),
            ],
        );
        let out = attribution(&w, "spec").unwrap();
        let s = section(&out, "Members whose diff touches the suite test-x.sh");
        assert!(
            s.contains("- sp-1: spira/test-x.sh\n- sp-3: x/test-x.sh\n"),
            "{out}"
        );
    }

    #[test_id(ttjlz8c)]
    #[test]
    fn a_member_entered_at_a_resolution_shows_which_evidence_paths_fall_in_it_and_which_in_its_own_lines(
    ) {
        let mut w = Fake::new(
            "unit",
            "error at a/res.rs:1 and a/own.rs:2\n",
            &[
                ("sp-1", &["a/res.rs", "a/own.rs"], ""),
                ("sp-2", &["a/res.rs"], ""),
            ],
        );
        w.git
            .insert("rev-parse --verify t-sp-1^2".into(), "p2\n".into());
        w.git.insert(
            "show --cc --name-only --format= t-sp-1".into(),
            "a/res.rs\n".into(),
        );
        let out = attribution(&w, "spec").unwrap();
        let s = section(&out, "Members that entered at a conflict resolution");
        assert_eq!(s.trim_end(), "## Members that entered at a conflict resolution\n- sp-1: evidence paths in the resolution: a/res.rs; in the member's own lines: a/own.rs");
    }

    #[test_id(t07mdx5)]
    #[test]
    fn the_call_and_its_answer_are_recorded_on_the_failure() {
        let w = Fake::new("build", "", &[("sp-1", &["flake.lock"], "")]);
        let out = attribution(&w, "spec").unwrap();
        let calls = w.lc_calls.borrow();
        let event = calls
            .iter()
            .find(|c| c.starts_with("mending event r-1 --pass 2 --suite build"))
            .expect("a mending event");
        let kind: serde_json::Value = serde_json::from_str(
            event
                .split(" --kind ")
                .nth(1)
                .unwrap()
                .split(" --actor")
                .next()
                .unwrap(),
        )
        .unwrap();
        let record = &kind["Probe"]["record"];
        assert_eq!(
            (record["call"].as_str(), record["answer"].as_str()),
            (Some("attribution"), Some(out.as_str()))
        );
    }

    #[test_id(tg1pekd)]
    #[test]
    fn the_recorded_call_is_on_the_failure_row_and_failures_shows_it() {
        use lifecycle::mending::{apply, MendingEvent, MendingEventKind, MendingRow, MendingState};
        let w = Fake::new("build", "", &[("sp-1", &["flake.lock"], "")]);
        let out = attribution(&w, "spec").unwrap();
        let calls = w.lc_calls.borrow();
        let event = calls
            .iter()
            .find(|c| c.starts_with("mending event"))
            .unwrap();
        let kind: MendingEventKind = serde_json::from_str(
            event
                .split(" --kind ")
                .nth(1)
                .unwrap()
                .split(" --actor")
                .next()
                .unwrap(),
        )
        .unwrap();
        let row = MendingRow::failed("r-1", 2, "build");
        let picked = apply(
            &row,
            &MendingEvent {
                expect: MendingState::Waiting,
                version: 0,
                kind: MendingEventKind::Pickup {
                    at: 1,
                    deadline_s: 300,
                },
                actor: "mender".into(),
            },
        )
        .row;
        let ev = MendingEvent {
            expect: MendingState::Mending,
            version: picked.version,
            kind,
            actor: "mender".into(),
        };
        let held = apply(&picked, &ev);
        assert!(held.applied, "the machine takes an attribution call");
        let listing = serde_json::to_string(&[held.row]).unwrap();
        struct Listing(String, Fake);
        impl World for Listing {
            fn lc(&self, _: &[&str]) -> (i32, String) {
                (0, self.0.clone())
            }
            fn git(&self, r: &str, a: &[&str]) -> Result<String, String> {
                self.1.git(r, a)
            }
            fn read(&self, p: &str) -> Result<String, String> {
                self.1.read(p)
            }
            fn deadline_secs(&self) -> Result<u64, String> {
                Ok(1)
            }
            fn wiki(&self) -> Result<String, String> {
                Ok(String::new())
            }
            fn now(&self) -> i64 {
                0
            }
            fn sleep(&self, _: u64) {}
            fn probe_request(&self, _: &str, _: &str, _: &ProbeRequest) -> Result<(), String> {
                Ok(())
            }
            fn probe_answer(&self, _: &str, _: &str) -> Result<Option<ProbeAnswer>, String> {
                Ok(None)
            }
        }
        let shown: Vec<serde_json::Value> = serde_json::from_str(
            &verbs::failures(&Listing(listing, Fake::new("build", "", &[])), "spec").unwrap(),
        )
        .unwrap();
        assert_eq!(
            (
                shown[0]["probes"][0]["call"].as_str(),
                shown[0]["probes"][0]["answer"].as_str()
            ),
            (Some("attribution"), Some(out.as_str()))
        );
    }
}
