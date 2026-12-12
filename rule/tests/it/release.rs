//! `audit` asking the tools of a release on disk.

use rule::audit::{audit, release_ask, release_file, Release};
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
        &bin.join("fixture-tool"),
        "#!/bin/sh\n[ \"$*\" = --verbs ] && [ -z \"$HOME$SPIRA_HOME\" ] || exit 9\necho open-batch\n",
    );
    testkit::write_exe(&bin.join("broken"), "#!/bin/sh\nexit 3\n");
    testkit::write_exe(&bin.join("stuck"), "#!/bin/sh\nexec sleep 60\n");
    testkit::write_exe(
        &home.join("shim.sh"),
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
