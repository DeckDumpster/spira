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

// covers: UC-safety-fences-38
#[test_id(ta6hwi9)]
#[test]
fn the_audit_of_a_release_on_disk_reads_what_its_components_publish() {
    let root = testkit::TempDir::new("published-release");
    let write = |path: &str, text: &str| {
        let path = root.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    write("spira/runes/r.md", "nothing to name\n");
    std::fs::create_dir_all(root.path().join("bin")).unwrap();
    testkit::write_exe(root.path().join("bin/work"), "#!/bin/sh\necho read\n");
    let home = root.path().join("spira").to_string_lossy().into_owned();
    let audited = || audit_home(&BTreeMap::new(), &home);

    let refused = audited().err().unwrap();
    assert!(refused.contains("no workspace source"), "{refused}");

    write("Cargo.toml", "[workspace]\nmembers = [\"work\"]\n");
    write("work/Cargo.toml", "[package]\nname = \"work\"\n");
    write(
        "work/src/main.rs",
        "fn main() { \"next: work read; work nosuch\"; }\n",
    );
    let report = audited().unwrap();
    assert_eq!(
        report.lines[2..],
        [
            "work/src/main.rs:1: work nosuch",
            "1 of 1 published texts name something the release does not have",
        ]
    );
    assert_eq!(report.exit, 0);
}
