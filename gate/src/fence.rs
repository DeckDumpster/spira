//! The fences' positive controls (sp-ufbkh; DESIGN.md "Every fence proves it checked").
//!
//! A fence that exits 0 having checked nothing (skipped, a precondition unmet, empty input)
//! looks exactly like a fence that checked everything and found it clean. So every fence the
//! gate string runs prints one line on success,
//!
//! ```text
//! fence: <name> checked <n> <unit>[ anything]
//! ```
//!
//! with `n > 0`, and the gate reads the trial's output for it. A trial that exits 0 while
//! a fence it ran is missing its line, or reports `checked 0`, is NO_VERDICT
//! `reason=fence-silent`, never PASS.
//!
//! The string is the tree's own definition (`gate.steps`, def.rs, sp-quu2w) composed, so
//! the expectation moves with the branch that ports or deletes a fence.
//!
//! Which fences a gate string runs is read from the string itself, the same way the
//! preflight reads its `bash <path>` words ([`parse::bash_paths`]): each `bash <dir>/<x>.sh`
//! is the fence `<x>`, except a
//! script handed a lint or guard word (`bash spira/lint-staged.sh "$SPIRA_LINT_BIN"`), which
//! is a runner for that tool and prints no line of its own; the
//! `"$SPIRA_LINT_BIN"` word is spira-lint and the rules it prints a line for.

use crate::parse;
use std::collections::BTreeMap;

/// The spira-lint word in a gate string (quoted or not, braced or not).
const LINT_WORDS: &[&str] = &["$SPIRA_LINT_BIN", "${SPIRA_LINT_BIN}"];

/// spira-lint's own line, always.
pub const LINT: &str = "spira-lint";

/// The spira-lint rules that print their own line, beside spira-lint's (a rule that runs
/// only with `--only <rule>` or with no `--only`). Each was a bash fence the gate could not
/// see skip (sp-ufbkh).
pub const LINT_RULE_FENCES: &[&str] = &["plan-matrix", "lockfile-lint", "test-id-row-orphan"];

/// The lifecycle analyser's word in a gate string (sp-ts2qr: `bin SPIRA_GUARD_BIN
/// lifecycle-guard` + `step "$SPIRA_GUARD_BIN" --gate .`). It is no `bash <path>` word, so
/// without this the gate would not expect its line and a guard that scanned nothing would
/// pass as silently as the test plan's fence once did (sp-ufbkh).
const GUARD_WORDS: &[&str] = &["$SPIRA_GUARD_BIN", "${SPIRA_GUARD_BIN}"];

/// lifecycle-guard's fence line: `fence: lifecycle-guard checked <n> files`.
pub const GUARD: &str = "lifecycle-guard";

/// The SOP program's fence over the alert rules' runbooks: `"$SPIRA_SOP_BIN" alert-runbooks …`.
pub const ALERT_RUNBOOKS: &str = "alert-runbooks";

/// The fences that are a subcommand named for its fence.
pub const OWN_FENCES: [&str; 3] = [
    crate::fixture::FENCE,
    crate::spawn_tally::FENCE,
    ALERT_RUNBOOKS,
];

/// The fences `cmd` runs, in the order they appear, each once.
pub fn expected(cmd: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut push = |n: &str| {
        if !out.iter().any(|x| x == n) {
            out.push(n.to_string());
        }
    };
    // Positions, so the lint word and the bash words keep their order in the string.
    let mut words: Vec<(usize, Vec<String>)> = Vec::new();
    let mut from = 0;
    for w in parse::bash_paths(cmd) {
        let at = cmd[from..].find(&w).map(|i| from + i).unwrap_or(from);
        from = at + w.len();
        let Some(stem) = w
            .rsplit('/')
            .next()
            .and_then(|b| b.strip_suffix(".sh"))
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let element_end = cmd[from..]
            .find(['&', ';', '|', '\n', '}'])
            .map_or(cmd.len(), |i| from + i);
        let runs_a_tool = LINT_WORDS.iter().chain(GUARD_WORDS).any(|t| {
            cmd[from..element_end].match_indices(t).any(|(i, _)| {
                !cmd[from + i + t.len()..]
                    .starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
            })
        });
        if !runs_a_tool {
            words.push((at, vec![stem.to_string()]));
        }
    }
    for lw in LINT_WORDS {
        let mut i = 0;
        while let Some(off) = cmd[i..].find(lw) {
            let at = i + off;
            let end = at + lw.len();
            // `$SPIRA_LINT_BIN` inside `${SPIRA_LINT_BIN}` is the braced word, counted once.
            let braced_dup = *lw == "$SPIRA_LINT_BIN" && cmd[..at].ends_with("${");
            i = end;
            if braced_dup || cmd[end..].starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
            {
                continue;
            }
            let rest = cmd[end..].trim_start_matches('"').trim_start();
            let only = rest.strip_prefix("--only").map(|r| {
                r.trim_start()
                    .split(|c: char| c.is_whitespace() || ";&|)}".contains(c))
                    .next()
                    .unwrap_or("")
            });
            let mut names = vec![LINT.to_string()];
            for r in LINT_RULE_FENCES {
                if only.is_none_or(|o| o == *r) {
                    names.push(r.to_string());
                }
            }
            words.push((at, names));
        }
    }
    for gw in GUARD_WORDS {
        let mut i = 0;
        while let Some(off) = cmd[i..].find(gw) {
            let at = i + off;
            let end = at + gw.len();
            let braced_dup = *gw == "$SPIRA_GUARD_BIN" && cmd[..at].ends_with("${");
            i = end;
            if braced_dup || cmd[end..].starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
            {
                continue;
            }
            words.push((at, vec![GUARD.to_string()]));
        }
    }
    for own in OWN_FENCES {
        if let Some(at) = cmd.find(&format!(" {own} ")) {
            words.push((at, vec![own.to_string()]));
        }
    }
    words.sort_by_key(|(at, _)| *at);
    for (_, names) in words {
        for n in names {
            push(&n);
        }
    }
    out
}

/// Every `fence: <name> checked <n> <unit>` line in `out`: the largest `n` each name reported,
/// with its unit.
pub fn lines(out: &str) -> BTreeMap<String, (u64, String)> {
    let mut m: BTreeMap<String, (u64, String)> = BTreeMap::new();
    for l in out.lines() {
        let Some(rest) = l.trim_start().strip_prefix("fence: ") else {
            continue;
        };
        let mut it = rest.split_whitespace();
        let (Some(name), Some("checked"), Some(n), Some(unit)) =
            (it.next(), it.next(), it.next(), it.next())
        else {
            continue;
        };
        let Ok(n) = n.parse::<u64>() else { continue };
        let e = m.entry(name.to_string()).or_insert((0, unit.to_string()));
        if n >= e.0 {
            *e = (n, unit.to_string());
        }
    }
    m
}

/// The fences of `expected` whose line is missing from `out` or reports `checked 0`.
pub fn silent(expected: &[String], out: &str) -> Vec<String> {
    let seen = lines(out);
    expected
        .iter()
        .filter(|f| seen.get(f.as_str()).is_none_or(|(n, _)| *n == 0))
        .cloned()
        .collect()
}

/// The fences of `expected` that `out` says checked 0, for a run too red to print them all.
pub fn zeroed(expected: &[String], out: &str) -> Vec<String> {
    let seen = lines(out);
    expected
        .iter()
        .filter(|f| seen.get(f.as_str()).is_some_and(|(n, _)| *n == 0))
        .cloned()
        .collect()
}

/// `name=n unit, …` over `expected`, for the PASS message.
pub fn summary(expected: &[String], out: &str) -> String {
    let seen = lines(out);
    expected
        .iter()
        .filter_map(|f| seen.get(f).map(|(n, u)| format!("{f}={n} {u}")))
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A parser fixture: the spira repository's gate string, with the selector binary
    /// (sp-wx2tw). The live definition is the tree's `gate.steps` (def.rs, sp-quu2w); a fence
    /// port edits that file, not this fixture.
    const PROD: &str = r#"bash spira/inventory.sh && bash spira/literal-lint.sh && bash spira/scratch-fence.sh && "$SPIRA_LINT_BIN" && bash spira/testdb-mode-lint.sh && bash spira/bd-stdin-lint.sh && bash spira/gh-intake-lint.sh && bash spira/incident-cause-lint.sh && bash spira/tmux-scope-fence.sh && bash spira/wiki-add-fence.sh && bash spira/build-fence.sh && { _s="$("$SPIRA_SELECT_BIN" gate "$SPIRA_GATE_BASE" "${SPIRA_GATE_SELECT_HEAD:-$SPIRA_GATE_BRANCH}")" || { _r=$?; [ "$_r" = 1 ] && exit 1; exit 75; }; [ -n "$_s" ] || exit 0; _b=0; "$SPIRA_TESTENV_BIN" --deadline "${SPIRA_GATE_BUDGET:-300}" --suites "${_s//$'\n'/,}" "$SPIRA_GATE_BRANCH" || _b=$?; case "$_b" in 2|3) exit 75;; *) exit "$_b";; esac; }"#;

    #[test_id(t1roirg)]
    #[test]
    fn a_script_wrapping_spira_lint_is_a_runner_not_a_fence() {
        let all = [
            "spira-lint",
            "plan-matrix",
            "lockfile-lint",
            "test-id-row-orphan",
            "build-fence",
        ];
        assert_eq!(
            expected(r#"bash spira/lint-staged.sh "$SPIRA_LINT_BIN" && bash spira/build-fence.sh"#),
            all
        );
        assert_eq!(
            expected(r#"bash spira/lint-staged.sh "$SPIRA_LINT_BIN" --only plan-matrix"#),
            ["spira-lint", "plan-matrix"]
        );
    }

    #[test_id(tct9wfc)]
    #[test]
    fn a_fence_script_is_not_a_runner_unless_the_tool_word_is_its_own_argument() {
        assert_eq!(
            expected(r#"bash spira/x.sh "$SPIRA_GUARD_BIN""#),
            ["lifecycle-guard"]
        );
        assert_eq!(
            expected(r#"bash spira/a.sh; "$SPIRA_LINT_BIN" --only plan-matrix"#)[0],
            "a"
        );
        assert_eq!(expected(r#"bash spira/a.sh || "$SPIRA_LINT_BIN""#)[0], "a");
        assert_eq!(expected(r#"bash spira/a.sh "$SPIRA_LINT_BINX""#), ["a"]);
    }

    #[test_id(tbcweys)]
    #[test]
    fn the_production_gate_string_runs_these_fences() {
        assert_eq!(
            expected(PROD),
            [
                "inventory",
                "literal-lint",
                "scratch-fence",
                "spira-lint",
                "plan-matrix",
                "lockfile-lint",
                "test-id-row-orphan",
                "testdb-mode-lint",
                "bd-stdin-lint",
                "gh-intake-lint",
                "incident-cause-lint",
                "tmux-scope-fence",
                "wiki-add-fence",
                "build-fence",
            ]
        );
    }

    #[test_id(tkbiuuq)]
    #[test]
    fn the_fixture_config_word_is_a_fence() {
        assert_eq!(
            expected(r#""$SPIRA_FIXTURE_BIN" fixture-config --tree . && x"#),
            ["fixture-config"]
        );
    }

    #[test_id(tt8vl49)]
    #[test]
    fn the_spawn_tally_word_is_a_fence_beside_fixture_config() {
        assert_eq!(
            expected(
                r#""$SPIRA_FIXTURE_BIN" fixture-config --tree . && "$SPIRA_FIXTURE_BIN" spawn-tally --tree . && x"#
            ),
            ["fixture-config", "spawn-tally"]
        );
        let text = std::fs::read_to_string(
            spira_config::resolve::checkout_root_for_process()
                .unwrap()
                .join(crate::def::PATH),
        )
        .unwrap();
        let tree = expected(&crate::def::parse(&text).unwrap().command());
        assert!(
            tree.iter().any(|f| f == "spawn-tally"),
            "gate.steps runs it: {tree:?}"
        );
    }

    #[test_id(tdj68h8)]
    #[test]
    fn the_shelf_check_is_a_fence_the_tree_runs() {
        let text = std::fs::read_to_string(
            spira_config::resolve::checkout_root_for_process()
                .unwrap()
                .join(crate::def::PATH),
        )
        .unwrap();
        let tree = expected(&crate::def::parse(&text).unwrap().command());
        assert!(tree.iter().any(|f| f == "alert-runbooks"), "{tree:?}");
    }

    #[test_id(te4cmkm)]
    #[test]
    fn spira_lint_with_only_expects_that_rule_alone() {
        assert_eq!(
            expected(r#""$SPIRA_LINT_BIN" --only payload-argv-lint && x"#),
            ["spira-lint"]
        );
        assert_eq!(
            expected(r#""${SPIRA_LINT_BIN}" --only plan-matrix"#),
            ["spira-lint", "plan-matrix"]
        );
        assert_eq!(expected("$SPIRA_LINT_BIN_OTHER"), Vec::<String>::new());
    }

    /// The lifecycle analyser is a fence by its variable, quoted or braced, in string order;
    /// a longer variable that merely starts with the name is not it.
    #[test_id(tum2lrk)]
    #[test]
    fn the_lifecycle_guard_word_is_a_fence() {
        assert_eq!(
            expected(
                r#""$SPIRA_LINT_BIN" --only x && "$SPIRA_GUARD_BIN" --gate . && bash spira/build-fence.sh"#
            ),
            ["spira-lint", "lifecycle-guard", "build-fence"]
        );
        assert_eq!(
            expected(r#""${SPIRA_GUARD_BIN}" --gate ."#),
            ["lifecycle-guard"]
        );
        assert_eq!(
            expected("$SPIRA_GUARD_BIN_OTHER --gate ."),
            Vec::<String>::new()
        );
        assert_eq!(
            silent(
                &expected(r#""$SPIRA_GUARD_BIN" --gate ."#),
                "lifecycle-guard: ok\n"
            ),
            ["lifecycle-guard"],
            "a guard run with no fence line is silent"
        );
    }

    #[test_id(tumxqlk)]
    #[test]
    fn a_string_with_no_fence_expects_none() {
        assert!(expected("").is_empty());
        assert!(expected("cargo test && run-suites").is_empty());
        assert_eq!(
            expected("bash spira/fence.sh && bash spira/fence.sh"),
            ["fence"]
        );
    }

    #[test_id(tnuzqkj)]
    #[test]
    fn lines_read_the_positive_control_and_its_count() {
        let out = "noise\nfence: inventory checked 5321 files\n  fence: plan-matrix checked 212 use-cases (40 at base)\nfence: bad checked many things\nfence: z checked 0 files\n";
        let m = lines(out);
        assert_eq!(m["inventory"], (5321, "files".into()));
        assert_eq!(m["plan-matrix"], (212, "use-cases".into()));
        assert_eq!(m["z"], (0, "files".into()));
        assert!(!m.contains_key("bad"));
    }

    #[test_id(t7obuw1)]
    #[test]
    fn a_fence_with_no_line_or_a_zero_count_is_silent() {
        let want: Vec<String> = ["a", "b", "c"].iter().map(|s| s.to_string()).collect();
        let out = "fence: a checked 3 files\nfence: c checked 0 files\n";
        assert_eq!(silent(&want, out), ["b", "c"]);
        assert!(silent(
            &want,
            "fence: a checked 1 x\nfence: b checked 1 x\nfence: c checked 1 x"
        )
        .is_empty());
        assert_eq!(summary(&want, out), "a=3 files, c=0 files");
    }
}
