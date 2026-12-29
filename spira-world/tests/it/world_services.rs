//! `world stop --all` then `world start`, against the real unit manager and the shipped metrics
//! units. The metrics store runs its real container; the other parts have no store and idle.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use testkit::TempDir;

struct Rig {
    d: TempDir,
    instance: String,
    checkout: PathBuf,
    units: PathBuf,
}

fn env(key: &str) -> String {
    std::env::var(key).unwrap_or_else(|_| panic!("{key} is not set"))
}

fn said(o: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

fn systemctl(args: &[&str]) -> Output {
    Command::new("systemctl")
        .arg("--user")
        .args(args)
        .output()
        .unwrap()
}

const PARTS: [&str; 5] = ["vm", "logs", "collector", "grafana", "alarms"];

impl Rig {
    fn new() -> Rig {
        let d = TempDir::new("world-services");
        std::fs::create_dir_all(d.path().join("run")).unwrap();
        std::fs::create_dir_all(d.path().join("release/bin")).unwrap();
        testkit::write_exe(d.path().join("release/bin/doctor"), "#!/bin/sh\nexit 0\n");
        let rig = Rig {
            instance: format!("ws{}", std::process::id()),
            checkout: testkit::manifest_dir().join("..").canonicalize().unwrap(),
            units: Path::new(&env("XDG_RUNTIME_DIR")).join("systemd/user"),
            d,
        };
        let with_store = rig.toml("with-store", &rig.data().display().to_string());
        let idle = rig.toml("idle", "");
        std::fs::create_dir_all(&rig.units).unwrap();
        for part in PARTS {
            let toml = if part == "vm" { &with_store } else { &idle };
            rig.render(part, toml);
        }
        assert!(systemctl(&["daemon-reload"]).status.success());
        rig
    }

    fn data(&self) -> PathBuf {
        self.d.path().join("data")
    }

    fn at(&self, p: &str) -> String {
        self.d.path().join(p).display().to_string()
    }

    fn toml(&self, name: &str, data: &str) -> PathBuf {
        let dir = self.d.path().join(name);
        std::fs::create_dir_all(&dir).unwrap();
        spira_config::process::fixture_toml(
            &dir,
            &[
                ("SPIRA_WORKSPACES", &self.at("")),
                ("SPIRA_INSTANCE", &self.instance),
                ("SPIRA_RUN", &self.at("run")),
                ("SPIRA_MAIL", &self.at("mail")),
                ("SPIRA_LC_SOCKET", &self.at("lc.sock")),
                ("SPIRA_RUNTIME_SOCKET", &self.at("scheduler.sock")),
                ("SPIRA_CONTAINER_BACKEND", "podman"),
                ("SPIRA_METRICS_DATA", data),
            ],
        )
    }

    fn unit(&self, part: &str) -> String {
        format!("spira-metrics-{part}-{}.service", self.instance)
    }

    fn render(&self, part: &str, toml: &Path) {
        let template = self
            .checkout
            .join(format!("systemd/spira-metrics-{part}.service"));
        let bins = testkit::bin_exe("spira-config");
        let spira = self.checkout.join("spira").display().to_string();
        let text = std::fs::read_to_string(template)
            .unwrap()
            .replace("@SPIRA_RELEASE@", &self.at("release"))
            .replace("@SPIRA_TOML@", &toml.display().to_string())
            .replace(
                "@SPIRA_ENV_PATH@",
                &bins.parent().unwrap().to_string_lossy(),
            )
            .replace("@SPIRA_PATH_TAIL@", "")
            .replace("@SPIRA_PROD@", &spira)
            .replace("@SPIRA_HOME@", &spira)
            .replace("@SPIRA_RUN@", &self.at("run"))
            .replace("@SPIRA_INSTANCE@", &self.instance);
        std::fs::write(self.units.join(self.unit(part)), text).unwrap();
    }

    /// The store is the stack's own, so its image is pulled there and no start waits on it.
    fn pull_store_image(&self) {
        let env_file =
            std::fs::read_to_string(self.checkout.join("spira/metrics/stack.env")).unwrap();
        let image = env_file
            .lines()
            .find_map(|l| l.strip_prefix("VM_IMAGE="))
            .unwrap();
        let o = self.podman(&["pull", "-q", image]);
        assert!(o.status.success(), "{}", said(&o));
    }

    fn podman(&self, args: &[&str]) -> Output {
        Command::new("podman")
            .arg("--root")
            .arg(self.data().join("podman"))
            .arg("--runroot")
            .arg(Path::new(&env("XDG_RUNTIME_DIR")).join("spira-metrics-podman"))
            .args(args)
            .output()
            .unwrap()
    }

    fn world(&self, args: &[&str]) -> String {
        let toml = self.d.path().join("with-store");
        let o = Command::new(testkit::bin_exe("world"))
            .args(args)
            .env("SPIRA_TOML", toml.join(spira_config::FILE_NAME))
            .env("SPIRA_HOME", self.checkout.join("spira"))
            .env("SPIRA_RELEASE", self.at("release"))
            .output()
            .unwrap();
        said(&o)
    }

    fn states(&self) -> Vec<(&'static str, String)> {
        PARTS
            .iter()
            .map(|p| {
                let o = systemctl(&["is-active", &self.unit(p)]);
                (*p, String::from_utf8_lossy(&o.stdout).trim().to_string())
            })
            .collect()
    }

    fn all(state: &str) -> Vec<(&'static str, String)> {
        PARTS.iter().map(|p| (*p, state.to_string())).collect()
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        for part in PARTS {
            let unit = self.unit(part);
            systemctl(&["disable", "--now", &unit]);
            systemctl(&["reset-failed", &unit]);
            let _ = std::fs::remove_file(self.units.join(unit));
        }
        systemctl(&["daemon-reload"]);
        let _ = Command::new("podman")
            .args(["unshare", "rm", "-rf"])
            .arg(self.data())
            .output();
    }
}

#[test_id(t38a5p8)]
#[test]
#[ignore = "needs nested containers"]
fn a_start_brings_the_metrics_services_up_and_a_halt_leaves_none_failed() {
    assert!(
        std::env::var_os("SPIRA_VM_CONTAINER_TEST").is_some(),
        "needs rootless podman: run it through `testenv --tests <name>`"
    );
    let rig = Rig::new();
    rig.pull_store_image();

    let first = rig.world(&["start"]);
    assert_eq!(rig.states(), Rig::all("active"), "{first}");

    let halted = rig.world(&["stop", "--all"]);
    assert_eq!(rig.states(), Rig::all("inactive"), "{halted}");

    let again = rig.world(&["start"]);
    assert_eq!(rig.states(), Rig::all("active"), "{again}");
    for part in PARTS {
        assert!(
            again.contains(&format!("started {}", rig.unit(part))),
            "{again}"
        );
    }
}
