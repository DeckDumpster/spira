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
    let argv = rune.permission_args();
    (rune, argv)
}

// covers: UC-safety-fences-30
#[test_id(te0juwr)]
#[test]
fn a_bead_session_of_an_enforced_rune_is_launched_refusing_what_it_does_not_list() {
    for name in ["root-cause", "skuld", "source-check", "steward"] {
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
    for name in ["root-cause", "skuld", "source-check", "steward"] {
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
