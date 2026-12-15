//! A bead session reads its rune through the lib.sh seam, which carries only the keys it names.

use dwarf::conf::Rune;
use dwarf::ports::{Env, Seam};
use dwarf::seam::{parse_snapshot, BashSeam, SNAPSHOT_VARS};

fn shipped_through_the_seam(name: &str) -> (Rune, Vec<String>) {
    let dir = testkit::TempDir::new("dwarf-rune-seam");
    let lib = dir.path().join("lib.sh");
    let labels = [
        "SCOPE",
        "CI",
        "ROOT_CAUSE",
        "SKULD",
        "SOURCE_CHECK",
        "STEWARD",
        "ISSUE_MATCH",
    ]
    .map(|l| format!("SPIRA_{l}_LABEL=x\n"))
    .concat();
    std::fs::write(
        &lib,
        format!("{labels}READY_ARGS=()\nrune_exclude() {{ :; }}\n"),
    )
    .unwrap();
    let env = Env::new(Default::default(), Default::default())
        .with_seam_path(vec![("PATH".into(), std::env::var("PATH").unwrap())]);
    let seam = BashSeam {
        lib,
        rune_file: testkit::manifest_dir().join(format!("../spira/runes/{name}.rune")),
        rune: name.into(),
        env: &env,
    };
    let vars: Vec<String> = SNAPSHOT_VARS.iter().map(|s| s.to_string()).collect();
    let out = seam.call("_dwarf_snapshot", &vars);
    let snap = parse_snapshot(&out.stdout).unwrap_or_else(|e| panic!("{e}: {}", out.stderr));
    let rune = Rune::from_vars(name, &snap.vars);
    let argv = rune.permission_args(std::path::Path::new(SCRATCH));
    (rune, argv)
}

// covers: UC-safety-fences-30
#[test_id(te0juwr)]
#[test]
fn a_bead_session_of_an_enforced_rune_is_launched_refusing_what_it_does_not_list() {
    for name in [
        "issue-match",
        "root-cause",
        "skuld",
        "source-check",
        "steward",
    ] {
        let (rune, argv) = shipped_through_the_seam(name);
        assert!(
            argv.windows(2)
                .any(|w| w == ["--permission-mode", "dontAsk"]),
            "{name}: {argv:?}"
        );
        assert!(
            !argv.iter().any(|a| a == "--dangerously-skip-permissions"),
            "{name}: {argv:?}"
        );
        assert!(
            !rune.denied_tools.is_empty(),
            "{name}: the deny list was not read"
        );
        assert!(
            argv.windows(2)
                .any(|w| w == ["--disallowedTools", rune.denied_tools.as_str()]),
            "{name}: {argv:?}"
        );
    }
}

#[test_id(t5dz1r9)]
#[test]
fn an_enforced_rune_can_say_why_it_cannot_deliver() {
    for name in [
        "issue-match",
        "root-cause",
        "skuld",
        "source-check",
        "steward",
    ] {
        let (rune, _) = shipped_through_the_seam(name);
        assert!(
            rune.tools
                .split(',')
                .any(|r| r == "Bash(work blocked*)" || r == "Bash(work blocked *)"),
            "{name}: {}",
            rune.tools
        );
    }
}

#[test_id(tfwnd97)]
#[test]
fn a_bead_session_has_the_binaries_its_rune_declares() {
    let (rune, _) = shipped_through_the_seam("root-cause");
    assert_eq!(rune.bins, ["spira-lc", "queue", "batcher", "release"]);
}

const SCRATCH: &str = "srv/run/scratch/sp-a";
/// The longest Bash command an enforced session was seen to run.
const ANALYSABLE: usize = 9_910;
const BODY_LEN: usize = 20_000;
const PRESCRIBED: [(&str, &str); 6] = [
    ("issue-match", "work issue-match differences "),
    ("skuld", "work note "),
    ("root-cause", "work note "),
    ("steward", "work verdict "),
    ("steward", "work note "),
    ("source-check", "work source-verdict gaps "),
];

/// One call a rune's prompt prescribes for a body: the Bash command, and the file it reads.
#[derive(Debug)]
struct Call {
    command: String,
    body_file: String,
}

/// Every body-taking call `name`'s prompt prescribes with `verb`, as it would be run for a
/// `BODY_LEN` body.
fn prescribed(name: &str, verb: &str) -> Vec<Call> {
    let path = testkit::manifest_dir().join(format!("../spira/runes/{name}.md"));
    let prompt = std::fs::read_to_string(path)
        .unwrap()
        .replace("{{SCRATCH}}", SCRATCH);
    let mut calls = Vec::new();
    for line in prompt.lines() {
        let indented = line.starts_with("    ").then(|| line.trim_start());
        let Some(command) = indented.filter(|l| l.starts_with(verb)) else {
            continue;
        };
        if let Some((_, tag)) = command.split_once("<<'") {
            let tag = tag.trim_end_matches('\'');
            calls.push(Call {
                command: format!("{command}\n{}\n{tag}", "x".repeat(BODY_LEN)),
                body_file: String::new(),
            });
            continue;
        }
        let file = command
            .split_once("--body-file ")
            .or_else(|| command.split_once(" - < "))
            .map(|(_, f)| f.split_whitespace().next().unwrap().to_string());
        if let Some(body_file) = file {
            calls.push(Call {
                command: command.to_string(),
                body_file,
            });
        }
    }
    assert!(
        !calls.is_empty(),
        "{name}: the prompt prescribes no `{verb}` call with a body"
    );
    calls
}

#[test_id(t745ws7)]
#[test]
fn a_prescribed_body_travels_outside_the_bash_command() {
    let mut carried = Vec::new();
    for (name, verb) in PRESCRIBED {
        for call in prescribed(name, verb) {
            if call.command.len() >= ANALYSABLE {
                carried.push(format!("{name}: {verb}{} characters", call.command.len()));
            }
        }
    }
    assert!(
        carried.is_empty(),
        "the command carries the body: {carried:#?}"
    );
}

fn admits_bash(rules: &str, command: &str) -> bool {
    testkit::bash_allows(&rules.split(',').collect::<Vec<_>>(), command)
}

/// The agent matches a file write against `Edit(..)` rules only: `//` is absolute, `./` the
/// worktree.
fn edit_admits(rules: &str, file: &str) -> bool {
    rules
        .split(',')
        .filter_map(|r| r.strip_prefix("Edit(")?.strip_suffix("/**)"))
        .any(|dir| {
            let under = |root: &str| file.strip_prefix(root).is_some_and(|f| f.starts_with('/'));
            match dir {
                "." => file.starts_with("./") && !file.contains(".."),
                _ => dir.strip_prefix('/').is_some_and(under),
            }
        })
}

#[test_id(ts55vsn)]
#[test]
fn a_rune_as_shipped_admits_every_call_its_prompt_prescribes_for_a_body() {
    let mut refused = Vec::new();
    for (name, verb) in PRESCRIBED {
        let (_, argv) = shipped_through_the_seam(name);
        let at = argv.iter().position(|a| a == "--allowedTools").unwrap();
        let rules = &argv[at + 1];
        assert!(!admits_bash(rules, "work file t"), "{name}: {rules}");
        assert!(!edit_admits(rules, "srv/elsewhere/x"), "{name}: {rules}");
        for call in prescribed(name, verb) {
            if !admits_bash(rules, &call.command) {
                refused.push(format!("{name}: the command of {verb}"));
            }
            if !edit_admits(rules, &call.body_file) {
                refused.push(format!("{name}: writing {:?} for {verb}", call.body_file));
            }
        }
    }
    refused.dedup();
    assert!(refused.is_empty(), "no rule admits: {refused:#?}");
}

#[test_id(ts6msqn)]
#[test]
fn a_steward_session_asks_the_operator_nothing_and_reads_a_tips_history_and_diff() {
    let (rune, argv) = shipped_through_the_seam("steward");
    let at = argv.iter().position(|a| a == "--allowedTools").unwrap();
    let admits = |command: &str| {
        admits_bash(&argv[at + 1], command) && !admits_bash(&rune.denied_tools, command)
    };
    for command in ["git log -1 abc123", "git diff abc123..def456"] {
        assert!(admits(command), "{command} is refused");
    }
    for command in [
        "work ask --subject x",
        "git diff --output=f abc123..def456",
        "git log --output=f -1 abc123",
        "git blame src/lib.rs",
    ] {
        assert!(!admits(command), "{command} is admitted");
    }
}

#[test_id(t8p6ngn)]
#[test]
fn the_steward_prompt_prescribes_no_operator_ask() {
    let path = testkit::manifest_dir().join("../spira/runes/steward.md");
    let prompt = std::fs::read_to_string(path).unwrap();
    assert!(prompt.contains("work verdict"), "not the steward prompt");
    assert!(!prompt.contains("work ask --"), "{prompt}");
}

#[test_id(te849gz)]
#[test]
fn the_steward_prompt_prescribes_no_return_of_a_built_change() {
    let path = testkit::manifest_dir().join("../spira/runes/steward.md");
    let prompt = std::fs::read_to_string(path).unwrap();
    assert!(
        prompt.contains("work verdict \"<title>\" departs"),
        "not the steward prompt"
    );
    assert!(!prompt.contains("\"<title>\" return"), "{prompt}");
}
