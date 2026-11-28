//! supersede-duty is hosted by spira-runtime, not by a watchd row.

use std::fs;

#[test_id(tv1d9mg)]
#[test]
fn the_watchers_manifest_no_longer_carries_the_row() {
    let manifest =
        fs::read_to_string(testkit::manifest_dir().join("../spira/watchers"))
            .unwrap();
    assert!(
        manifest.lines().any(|l| l.starts_with("perf-watch|")),
        "the scan must be able to see a row"
    );
    assert!(
        !manifest.lines().any(|l| l.starts_with("supersede-duty|")),
        "spira-runtime hosts supersede-duty"
    );
}
