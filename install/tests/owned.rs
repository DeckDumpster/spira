// `owned.sh list` against the lines `units-install --list-manifest` prints for a host that names a
// deployment adapter: the planned units and environment files are the removal list's rows. A real
// shell script reads the lines; the program that prints them is a stub that replays the real
// formatter's output, since what is under test is the script's reading of those lines.

#[macro_use]
extern crate spira_test_id;

use install::planned_units::manifest_lines;
use release::deploy::{Entry, Kind, Plan, Record};
use std::process::Command;

#[test_id(t466a9m)]
#[test]
fn owned_lists_every_planned_unit_and_environment_file_for_removal() {
    let dir = testkit::TempDir::new("owned-planned");
    let (bin, home, run) = (dir.join("bin"), dir.join("home"), dir.join("run"));
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::create_dir_all(&home).unwrap();
    let env = dir.join("etc/web.env");
    let entry = |path: &std::path::Path, kind, enabled| Entry {
        path: path.to_path_buf(),
        kind,
        content: String::new(),
        mode: 0o600,
        enabled,
    };
    let plan = Plan {
        entries: vec![
            entry(&dir.join("u/shop-web.service"), Kind::Unit, true),
            entry(&dir.join("u/shop-sweep.timer"), Kind::Unit, false),
            entry(&env, Kind::Environment, false),
        ],
    };
    let said: String = manifest_lines(&Record::of_plan(&plan))
        .iter()
        .map(|l| format!("{l}\n"))
        .collect();
    testkit::write_exe(
        bin.join("units-install"),
        &format!("#!/bin/sh\ncat <<'EOF'\n{said}EOF\n"),
    );

    let out = Command::new("bash")
        .arg(testkit::manifest_dir().join("../spira/owned.sh"))
        .args(["list", "prod"])
        .env_clear()
        .env("HOME", &home)
        .env(
            "PATH",
            format!(
                "{}:{}:{}",
                bin.display(),
                system_paths::USR_BIN,
                system_paths::BIN
            ),
        )
        .env("SPIRA_HOME", testkit::manifest_dir().join("../spira"))
        .env("SPIRA_RUN", &run)
        .env("SPIRA_DB", dir.join("db"))
        .output()
        .unwrap();

    let rows = String::from_utf8_lossy(&out.stdout);
    let unit_dir = home.join(".config/systemd/user");
    for want in [
        format!(
            "unit|shop-web.service|{}/shop-web.service|install|keep",
            unit_dir.display()
        ),
        format!(
            "unit|shop-sweep.timer|{}/shop-sweep.timer|install|keep",
            unit_dir.display()
        ),
        format!(
            "environment-file|web.env|{}|install|optional",
            env.display()
        ),
    ] {
        assert!(
            rows.lines().any(|l| l == want),
            "{want} not in\n{rows}\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}
