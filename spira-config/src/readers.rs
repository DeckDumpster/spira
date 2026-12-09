//! Repo paths outside a crate's own directory that the crate's tests read: the one map the gate's
//! crate selection and the batcher's red attribution share.

/// `(path or directory prefix ending in '/', crates whose tests read it)`.
const READERS: &[(&str, &[&str])] = &[
    ("systemd/", &["release", "spira-world"]),
    ("spira/pre-activate.sh", &["release", "spira-lc"]),
    ("spira/runes/", &["spira-config", "dwarf"]),
    ("spira/conf.d/", CONFIG_READERS),
    ("spira/conf.toml.d/", CONFIG_READERS),
    ("spira/config-delta.toml", CONFIG_READERS),
    ("spira/config-delta.d/", CONFIG_READERS),
];

/// Crates whose tests read the tree's config registry or delta.
pub const REGISTRY_READERS: &[&str] = &[
    "bead",
    "cockpit-ops",
    "dwarf",
    "gate",
    "install",
    "landing-pass",
    "loom",
    "queue",
    "reconciler",
    "release",
    "spira-config",
    "spira-lint",
    "spira-runtime",
    "spira-sim",
    "testenv",
    "watchd",
    "watchdog",
];
const CONFIG_READERS: &[&str] = REGISTRY_READERS;

/// `(path or directory prefix ending in '/', crates whose tests alone read it)`: a change
/// selects those crates and not their dependents. The `cross-crate-reads` lint names a missing row.
const TEST_READERS: &[(&str, &[&str])] = &[
    (".config/nextest.toml", &["testenv"]),
    ("unify/", &["gate"]),
    (
        "spira/testlib/complete.toml",
        &[
            "dwarf",
            "gate",
            "install",
            "round-vm",
            "spira-config",
            "testenv",
            "work",
        ],
    ),
    (
        "spira/testenv/Containerfile",
        &["round-vm", "spira-config", "testenv"],
    ),
    ("spira-runtime/Cargo.toml", &["testenv"]),
    ("spira-runtime/tests/", &["testenv"]),
    ("spira-lc/src/content.rs", &["mail"]),
    ("gh-intake/src/main.rs", &["mail"]),
    ("gh-intake/src/real.rs", &["mail"]),
    ("landing-pass/src/main.rs", &["mail"]),
    ("landing-pass/src/real.rs", &["mail"]),
    ("landing-pass/src/land_verify.rs", &["mail"]),
    ("watchd/src/send.rs", &["mail"]),
    ("watchd/src/context.rs", &["mail"]),
    ("spira-runtime/src/tasks/b/incident_settle.rs", &["mail"]),
    ("spira-runtime/src/tasks/b/incident_alarms.rs", &["mail"]),
    ("spira-runtime/src/tasks/b/mail_reconcile.rs", &["mail"]),
    ("spira-runtime/src/tasks/e/incident_probe.rs", &["mail"]),
    ("spira-runtime/src/tasks/f/incident_file.rs", &["mail"]),
    ("spira-runtime/src/tasks/f/intake_gh.rs", &["mail"]),
    ("spira-runtime/src/tasks/f/intake_gh_closeout.rs", &["mail"]),
    ("sim/fixtures/replay/", &["spira-lc"]),
    ("spira-lc/beads-schema.sql", &["watchtower"]),
    ("spira-lc/src/work.rs", &["work"]),
    ("systemd/mosquitto.conf", &["testkit"]),
    ("queue/src/cli.rs", &["statute-check"]),
    ("spira-config/src/build_dir_main.rs", &["statute-check"]),
    ("spira-config/src/main.rs", &["statute-check"]),
    ("spira-lc/src/lib.rs", &["statute-check"]),
    ("spira-world/src/slay.rs", &["statute-check"]),
    ("mender/src/moves.rs", &["statute-check"]),
    ("spira/doors.toml", &["statute-check"]),
    ("testenv/tests/test_sandbox.rs", &["spira-lint"]),
    ("tsd-lifecycle-export/src/main.rs", &["spira-lc"]),
    ("unit-run/src/dbus.rs", &["runtime"]),
    ("install/", &["spira-config"]),
    ("systemd/", &["runtime", "unit-run"]),
];

/// The workspace crates whose tests read `path`, whatever directory the path sits in.
pub fn readers_of(path: &str) -> Vec<&'static str> {
    let mut out = expanding_readers_of(path);
    for c in test_readers_of(path) {
        if !out.contains(&c) {
            out.push(c);
        }
    }
    out
}

/// The readers of `path` whose dependents a change to it selects too.
pub fn expanding_readers_of(path: &str) -> Vec<&'static str> {
    matching(READERS, path)
}

/// The readers of `path` a change selects without their dependents.
pub fn test_readers_of(path: &str) -> Vec<&'static str> {
    matching(TEST_READERS, path)
}

fn matching(rows: &[(&str, &'static [&'static str])], path: &str) -> Vec<&'static str> {
    let mut out: Vec<&'static str> = vec![];
    for (key, crates) in rows {
        let hit = if key.ends_with('/') {
            path.starts_with(key)
        } else {
            path == *key
        };
        if hit {
            for c in *crates {
                if !out.contains(c) {
                    out.push(c);
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(t2usiy1)]
    #[test]
    fn a_shipped_rune_is_read_by_spira_config_and_dwarf() {
        let r = readers_of("spira/runes/disabled/qa.rune");
        assert!(r.contains(&"spira-config") && r.contains(&"dwarf"), "{r:?}");
    }

    #[test_id(taaz8i7)]
    #[test]
    fn a_registry_key_and_a_delta_file_are_read_by_release_and_an_ordinary_source_file_by_none() {
        for p in [
            "spira/conf.d/SPIRA_TASK_MODES",
            "spira/config-delta.toml",
            "spira/config-delta.d/x.toml",
            "spira/conf.toml.d/y",
        ] {
            assert!(readers_of(p).contains(&"release"), "{p}");
        }
        assert!(readers_of("release/src/lib.rs").is_empty());
        assert!(readers_of("spira/config-delta.toml.bak").is_empty());
    }

    #[test_id(tmq7m7y)]
    #[test]
    fn the_pre_activate_script_and_the_units_keep_their_readers() {
        assert_eq!(readers_of("spira/pre-activate.sh"), ["release", "spira-lc"]);
        assert_eq!(
            readers_of("systemd/a.service"),
            ["release", "spira-world", "runtime", "unit-run"]
        );
    }
}
