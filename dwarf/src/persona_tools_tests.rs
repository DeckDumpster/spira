//! Personas' tool lists, read from the shipped runes. A list refuses a call only in an enforced rune.

use spira_config::convert::persona_section;
use spira_config::convert::ConvertWarnings;
use spira_config::release_env::MODEL_BINS;
use spira_config::SpiraSection;
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

fn tools_of(persona: &str) -> Vec<String> {
    let path = spira_config::resolve::locate_home_for_process()
        .unwrap()
        .join("runes")
        .display()
        .to_string()
        + "/";
    let text = fs::read_to_string(format!("{path}{persona}.rune"))
        .unwrap_or_else(|e| panic!("{persona}.rune: {e}"));
    let (_, section) = persona_section(
        &text,
        &SpiraSection::default(),
        &mut ConvertWarnings::default(),
    );
    section.tools
}

pub(crate) fn allows(tools: &[String], cmd: &str) -> bool {
    testkit::bash_allows(tools, cmd)
}

fn check(persona: &str, allowed: &[&str], refused: &[&str]) {
    let tools = tools_of(persona);
    assert!(
        !tools.iter().any(|t| t == "Bash"),
        "{persona}: bare Bash in {tools:?}"
    );
    assert!(
        tools.iter().any(|t| t.starts_with("Bash(")),
        "{persona}: no Bash(pattern) entry"
    );
    for c in allowed {
        assert!(allows(&tools, c), "{persona}: diagnostic refused: {c}");
    }
    for c in refused {
        assert!(!allows(&tools, c), "{persona}: mutation allowed: {c}");
    }
}

const MUTATIONS: &[&str] = &[
    "bd -C /srv/db show sp-xyz",
    "bd -C /srv/db note sp-xyz 'diagnosis'",
    "rm -rf /srv/run/worktree",
    "systemctl restart spira-sentinel.service",
    "systemctl start spira-sentinel.service",
    "systemctl stop spira-sentinel.service",
    "git branch -D spira/sp-xyz",
];

// covers: UC-safety-fences-30 UC-dispatch-24
#[test_id(txbdix1)]
#[test]
fn czar_runs_its_fence_and_diagnostics_and_nothing_that_mutates_and_has_no_bare_bash() {
    check(
        "czar",
        &[
            "bash spira/czar-fence.sh deadlock",
            "czar-pass --lint-default",
            "srv/bin/queue eject sp-xyz",
            "srv/bin/landing-pass halt --reason-file -",
            "git log --oneline -10",
            "cat /var/log/czar.log",
            "ls -la /srv/run",
        ],
        MUTATIONS,
    );
}

#[test_id(tz18vju)]
#[test]
fn the_matcher_refuses_what_no_pattern_names_so_a_pass_means_something() {
    let t = vec!["Bash(git log*)".to_string(), "Read".to_string()];
    assert!(allows(&t, "git log -5") && !allows(&t, "git commit -a") && !allows(&t, "Read"));
}

/// Every binary the workspace at `root` builds.
fn workspace_bins(root: &Path) -> BTreeSet<String> {
    spira_config::reach::load_workspace(root)
        .unwrap()
        .expect("a root Cargo.toml")
        .into_iter()
        .flat_map(|k| k.bins)
        .collect()
}

/// The `RUNE_BINS` of `persona`: what its session is given beside `model-bin/`.
fn declared_bins(root: &Path, persona: &str) -> Vec<String> {
    spira_config::runes::rune_get(&root.join("spira"), persona, "RUNE_BINS", "")
        .split(',')
        .map(str::trim)
        .filter(|b| !b.is_empty())
        .map(str::to_string)
        .collect()
}

/// The `Bash(…)` command words of `tools` that are workspace binaries a model cannot run.
fn unrunnable(tools: &[String], bins: &BTreeSet<String>, declared: &[String]) -> BTreeSet<String> {
    tools
        .iter()
        .filter_map(|t| t.strip_prefix("Bash(")?.strip_suffix(')'))
        .filter_map(|p| p.split_whitespace().next())
        // A `*`-led word is a tool invoked by path, which the restricted PATH does not decide.
        .map(|w| w.trim_end_matches('*'))
        .filter(|w| {
            bins.contains(*w) && !MODEL_BINS.contains(w) && !declared.iter().any(|d| d == w)
        })
        .map(str::to_string)
        .collect()
}

#[test_id(teyoq1a)]
#[test]
fn every_workspace_binary_a_rune_names_is_one_the_model_can_run() {
    let root = spira_config::resolve::checkout_root_for_process().unwrap();
    let bins = workspace_bins(&root);
    for b in MODEL_BINS {
        assert!(bins.contains(*b), "{b} not found among {bins:?}");
    }
    let mut runes = 0;
    let mut problems = Vec::new();
    for e in fs::read_dir(root.join("spira/runes")).unwrap() {
        let name = e.unwrap().file_name().to_string_lossy().into_owned();
        let Some(persona) = name.strip_suffix(".rune") else {
            continue;
        };
        runes += 1;
        for tool in unrunnable(&tools_of(persona), &bins, &declared_bins(&root, persona)) {
            problems.push(format!(
                "{name} names `{tool}`, a workspace binary not in MODEL_BINS"
            ));
        }
    }
    assert!(runes > 0, "no rune read");
    problems.sort();
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

#[test_id(t5nahfv)]
#[test]
fn a_rune_naming_a_workspace_binary_outside_model_bins_is_caught() {
    let bins = BTreeSet::from(["queue".to_string(), "work".to_string()]);
    let t = [
        "Bash(queue*)",
        "Bash(*queue *)",
        "Bash(work show*)",
        "Bash(git log*)",
        "Read",
    ]
    .map(str::to_string);
    assert_eq!(
        unrunnable(&t, &bins, &[]),
        BTreeSet::from(["queue".to_string()])
    );
    assert!(unrunnable(&t, &bins, &["queue".to_string()]).is_empty());
}

#[test_id(t8l6j5t)]
#[test]
fn every_binary_a_rune_declares_is_a_workspace_binary() {
    let root = spira_config::resolve::checkout_root_for_process().unwrap();
    let bins = workspace_bins(&root);
    let mut declared = 0;
    for e in fs::read_dir(root.join("spira/runes")).unwrap() {
        let name = e.unwrap().file_name().to_string_lossy().into_owned();
        let Some(persona) = name.strip_suffix(".rune") else {
            continue;
        };
        for bin in declared_bins(&root, persona) {
            declared += 1;
            assert!(
                bins.contains(&bin),
                "{name} declares `{bin}`, which nothing builds"
            );
        }
    }
    assert!(
        declared > 0,
        "no rune declares a binary: the check read nothing"
    );
}

/// The first argument of each store call `edda`'s sources make.
fn store_verbs(src: &str) -> BTreeSet<String> {
    src.split("lc(&[")
        .skip(1)
        .filter_map(|r| r.trim_start().strip_prefix('"')?.split('"').next())
        .map(str::to_string)
        .collect()
}

#[test_id(tbq4e7m)]
#[test]
fn the_builder_gets_edda_alone_and_edda_asks_the_store_only_to_read() {
    let root = spira_config::resolve::checkout_root_for_process().unwrap();
    assert_eq!(declared_bins(&root, "builder"), ["edda"]);
    assert!(tools_of("builder").iter().any(|t| t == "Bash"));
    let mut verbs = BTreeSet::new();
    for f in ["store.rs", "main.rs"] {
        let src = fs::read_to_string(root.join("edda/src").join(f)).unwrap();
        verbs.extend(store_verbs(src.split("#[cfg(test)]").next().unwrap()));
    }
    assert_eq!(
        verbs,
        BTreeSet::from(["audits".to_string(), "event-seq".to_string()])
    );
    assert_eq!(
        store_verbs("let o = lc(&[\"close\", id])?;"),
        BTreeSet::from(["close".to_string()])
    );
}
