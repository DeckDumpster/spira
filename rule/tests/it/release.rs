//! `audit` asking the tools of a release on disk.

use rule::audit::{audit, audit_home, prompt_findings, release_ask, release_file, Release};
use std::collections::BTreeMap;

#[test_id(tyle4ds)]
#[test]
fn a_release_on_disk_is_asked_through_its_tools_and_shims() {
    let root = testkit::TempDir::new("asked-release");
    let home = root.path().join("spira");
    let bin = root.path().join("bin");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&bin).unwrap();
    testkit::write_exe(
        bin.join("fixture-tool"),
        "#!/bin/sh\n[ \"$*\" = --verbs ] && [ -z \"$HOME$SPIRA_HOME\" ] || exit 9\necho open-batch\n",
    );
    testkit::write_exe(bin.join("broken"), "#!/bin/sh\nexit 3\n");
    testkit::write_exe(bin.join("stuck"), "#!/bin/sh\nexec sleep 60\n");
    testkit::write_exe(
        home.join("shim.sh"),
        "#!/bin/sh\nexec -a \"$0\" fixture-tool \"$@\"\n",
    );
    let text = "`fixture-tool open-batch` `fixture-tool gone` shim.sh gone \
                `broken open-batch` `stuck open-batch`";
    let book: BTreeMap<String, serde_json::Value> = [("law-x".to_string(), text.into())].into();
    let home = home.to_string_lossy();
    let (file, ask) = (release_file(&home), release_ask(&home));
    let release = Release::new(&file, &ask);

    let missing: Vec<String> = audit(&book, &release)
        .into_iter()
        .flat_map(|f| f.missing)
        .collect();
    assert_eq!(missing, ["shim.sh gone", "fixture-tool gone"]);
    let told = release.cannot_tell();
    assert_eq!(told.len(), 2, "{told:?}");
    assert!(
        told[0].contains("broken") && told[0].contains("exit status: 3"),
        "{told:?}"
    );
    assert!(
        told[1].contains("stuck") && told[1].contains("within 5s"),
        "{told:?}"
    );
}

// covers: UC-safety-fences-37
#[test_id(t87o9s4)]
#[test]
fn a_release_on_disk_ships_the_skills_its_marketplace_plugins_hold() {
    let root = testkit::TempDir::new("skill-release");
    let home = root.path().join("spira");
    let plugins = home.join("claude-plugins");
    for dir in [".claude-plugin", "p/skills/x"] {
        std::fs::create_dir_all(plugins.join(dir)).unwrap();
    }
    std::fs::write(
        plugins.join(".claude-plugin/marketplace.json"),
        r#"{"plugins": [{"name": "p"}]}"#,
    )
    .unwrap();
    std::fs::write(plugins.join("p/skills/x/SKILL.md"), "x\n").unwrap();
    let home = home.to_string_lossy();
    let (file, ask) = (release_file(&home), release_ask(&home));
    let release = Release::new(&file, &ask);

    let text = "the `x` skill, the `y` skill";
    assert_eq!(
        prompt_findings("r.md", text, &|_| false, &release),
        ["runes/r.md:1: skill y"]
    );
}

#[test_id(txwtlj3)]
#[test]
fn a_release_with_no_workspace_source_has_its_prompts_judged() {
    let root = testkit::TempDir::new("sourceless-release");
    let runes = root.path().join("spira/runes");
    std::fs::create_dir_all(&runes).unwrap();
    std::fs::write(runes.join("r.md"), "run gone.sh now\n").unwrap();
    let home = root.path().join("spira").to_string_lossy().into_owned();

    let report = audit_home(&BTreeMap::new(), &home).unwrap();
    assert_eq!(
        report.lines,
        [
            "0 of 0 statutes name something the release does not have",
            "runes/r.md:1: gone.sh",
            "1 of 1 persona prompts name something the release does not have",
        ]
    );
    assert_eq!(report.exit, 0);
}
