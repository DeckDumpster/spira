// `owned.sh` and `uninstall.sh` against the lines `units-install --list-manifest` prints for a host
// that names a deployment adapter. Real shell scripts read the lines; the program that prints them is
// a stub that replays the real formatter's output, since what is under test is the scripts' reading
// of those lines.

use install::planned_units::manifest_lines;
use release::deploy::{Entry, Kind, Plan, Record};
use std::process::Command;

/// A host whose adapter planned one unit and one environment file, and a stub `units-install`
/// that prints what the real formatter prints for that plan.
struct Planned {
    dir: testkit::TempDir,
    home: std::path::PathBuf,
    env: std::path::PathBuf,
    dropin: std::path::PathBuf,
}

impl Planned {
    fn new() -> Planned {
        let dir = testkit::TempDir::new("owned-planned");
        let (bin, home) = (dir.join("bin"), dir.join("home"));
        let env = dir.join("etc/web.env");
        let dropin = dir.join("u/shop-web.service.d/20-site.conf");
        std::fs::create_dir_all(dropin.parent().unwrap()).unwrap();
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::create_dir_all(env.parent().unwrap()).unwrap();
        std::fs::create_dir_all(home.join(".config/systemd/user")).unwrap();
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
                entry(&dropin, Kind::DropIn, false),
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
        let log = dir.join("systemctl.log");
        testkit::write_exe(
            bin.join("systemctl"),
            &format!("#!/bin/sh\necho \"$@\" >> {}\nexit 0\n", log.display()),
        );
        Planned {
            dir,
            home,
            env,
            dropin,
        }
    }

    fn systemctl_calls(&self) -> String {
        std::fs::read_to_string(self.dir.join("systemctl.log")).unwrap_or_default()
    }

    /// `script` run in a minimal environment whose `units-install` is the stub.
    fn run(&self, script: &str, args: &[&str]) -> std::process::Output {
        let spira = testkit::manifest_dir().join("../spira");
        Command::new("bash")
            .arg(spira.join(script))
            .args(args)
            .env_clear()
            .env("HOME", &self.home)
            .env(
                "PATH",
                format!(
                    "{}:{}:{}:{}",
                    self.dir.join("bin").display(),
                    spira.display(),
                    system_paths::USR_BIN,
                    system_paths::BIN
                ),
            )
            .env("SPIRA_HOME", &spira)
            .env("SPIRA_RUN", self.dir.join("run"))
            .env("SPIRA_DB", self.dir.join("db"))
            .env("SPIRA_SYSTEMCTL", self.dir.join("bin/systemctl"))
            .env("SPIRA_LOGINCTL", system_paths::BIN_TRUE)
            .env("SPIRA_TMUX", system_paths::BIN_TRUE)
            .env("USER", "nobody")
            .output()
            .unwrap()
    }
}

#[test_id(tu2g4py)]
#[test]
fn owned_checks_a_planned_environment_file_as_present_then_absent() {
    let h = Planned::new();
    std::fs::write(&h.env, "TOKEN=x").unwrap();
    let row = |out: std::process::Output| {
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .find(|l| l.starts_with("environment-file|"))
            .map(str::to_string)
            .unwrap_or_default()
    };

    let present = row(h.run("owned.sh", &["check", "prod"]));
    std::fs::remove_file(&h.env).unwrap();
    let absent = row(h.run("owned.sh", &["check", "prod"]));

    assert_eq!(
        present,
        format!("environment-file|web.env|{}|present", h.env.display())
    );
    assert_eq!(
        absent,
        format!("environment-file|web.env|{}|absent", h.env.display())
    );
}

#[test_id(tclcebw)]
#[test]
fn uninstall_removes_a_planned_unit_and_environment_file() {
    let h = Planned::new();
    let unit = h.home.join(".config/systemd/user/shop-web.service");
    std::fs::write(&unit, "[Service]\n").unwrap();
    std::fs::write(&h.env, "TOKEN=x").unwrap();

    let out = h.run("uninstall.sh", &["--yes"]);

    let said = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{said}{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!unit.exists() && !h.env.exists(), "{said}");
}

#[test_id(tlvhl9h)]
#[test]
fn owned_lists_every_planned_unit_and_environment_file_for_removal() {
    let h = Planned::new();

    let out = h.run("owned.sh", &["list", "prod"]);

    let rows = String::from_utf8_lossy(&out.stdout);
    let unit_dir = h.home.join(".config/systemd/user");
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
            h.env.display()
        ),
    ] {
        assert!(
            rows.lines().any(|l| l == want),
            "{want} not in\n{rows}\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[test_id(t8nvtyn)]
#[test]
fn owned_lists_and_checks_a_planned_drop_in_present_then_absent() {
    let h = Planned::new();
    std::fs::write(&h.dropin, "[Service]\nNice=5\n").unwrap();
    let row = |out: std::process::Output| {
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .find(|l| l.starts_with("drop-in|"))
            .map(str::to_string)
            .unwrap_or_default()
    };
    let at = h.dropin.display();

    let listed = row(h.run("owned.sh", &["list", "prod"]));
    let present = row(h.run("owned.sh", &["check", "prod"]));
    std::fs::remove_file(&h.dropin).unwrap();
    let absent = row(h.run("owned.sh", &["check", "prod"]));

    assert_eq!(
        listed,
        format!("drop-in|shop-web.service.d/20-site.conf|{at}|install|optional")
    );
    assert_eq!(
        present,
        format!("drop-in|shop-web.service.d/20-site.conf|{at}|present")
    );
    assert_eq!(
        absent,
        format!("drop-in|shop-web.service.d/20-site.conf|{at}|absent")
    );
}

#[test_id(tt2wb68)]
#[test]
fn uninstall_removes_exactly_a_planned_drop_in_and_dry_run_removes_nothing() {
    let h = Planned::new();
    let other = h.dropin.with_file_name("30-unplanned.conf");
    std::fs::write(&h.dropin, "[Service]\nNice=5\n").unwrap();
    std::fs::write(&other, "[Service]\nNice=7\n").unwrap();

    let dry = h.run("uninstall.sh", &["--dry-run"]);
    let dry_said = String::from_utf8_lossy(&dry.stdout).into_owned();
    let kept = h.dropin.exists();
    let reloads_before = h.systemctl_calls().matches("daemon-reload").count();
    let yes = h.run("uninstall.sh", &["--yes"]);

    let said = String::from_utf8_lossy(&yes.stdout);
    assert!(
        yes.status.success(),
        "{said}{}",
        String::from_utf8_lossy(&yes.stderr)
    );
    assert!(
        dry_said.contains(&h.dropin.display().to_string()),
        "{dry_said}"
    );
    assert!(kept, "a dry run removed the fragment");
    assert_eq!(reloads_before, 0, "a dry run reloaded systemd");
    assert!(!h.dropin.exists(), "{said}");
    assert!(other.exists(), "an unplanned fragment was removed");
    assert!(
        h.dropin.parent().unwrap().is_dir(),
        "its directory was removed"
    );
    assert!(h.systemctl_calls().contains("daemon-reload"));
}

#[test_id(ts4ggdo)]
#[test]
fn uninstall_asks_for_the_reload_after_a_drop_in_removal_only_when_one_was_removed() {
    let reloads = |placed: bool| {
        let h = Planned::new();
        if placed {
            std::fs::write(&h.dropin, "[Service]\nNice=5\n").unwrap();
        }
        let out = h.run("uninstall.sh", &["--yes"]);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        h.systemctl_calls().matches("daemon-reload").count()
    };

    let (without, with) = (reloads(false), reloads(true));

    assert_eq!(with, without + 1);
}
