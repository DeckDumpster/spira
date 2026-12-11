// `spira/metrics-stack.sh` start path against a `podman` stub on PATH.

#[macro_use]
extern crate spira_test_id;

use std::process::{Command, Output};

const ALREADY: &str = "Error: network name spira-metrics already used: network already exists";

struct Host {
    dir: testkit::TempDir,
}

impl Host {
    /// A podman whose `network exists` fails and whose `network create` is `create_body`.
    fn new(create_body: &str) -> Host {
        let dir = testkit::TempDir::new("metrics-stack");
        std::fs::create_dir_all(dir.join("bin")).unwrap();
        std::fs::create_dir_all(dir.join("xdg")).unwrap();
        let log = dir.join("podman.log");
        testkit::write_exe(
            dir.join("bin/podman"),
            &format!(
                "#!/bin/sh\necho \"$*\" >> {log}\n\
                 case \" $* \" in\n\
                 *' network exists '*) exit 1 ;;\n\
                 *' network create '*) {create_body} ;;\n\
                 esac\nexit 0\n",
                log = log.display()
            ),
        );
        testkit::write_exe(dir.join("bin/systemd-notify"), "#!/bin/sh\nexit 0\n");
        Host { dir }
    }

    fn run(&self, args: &[&str]) -> Output {
        let spira = testkit::manifest_dir().join("../spira");
        Command::new("bash")
            .arg(spira.join("metrics-stack.sh"))
            .args(args)
            .env_clear()
            .env("HOME", self.dir.path())
            .env(
                "PATH",
                format!(
                    "{}:{}:{}",
                    self.dir.join("bin").display(),
                    spira.display(),
                    std::env::var("PATH").unwrap_or_default()
                ),
            )
            .env("SPIRA_HOME", &spira)
            .env("SPIRA_RUN", self.dir.join("run"))
            .env("SPIRA_DB", self.dir.join("db"))
            .env("SPIRA_METRICS_DATA", self.dir.join("data"))
            .env("SPIRA_METRICS_FLUSH_MINUTES", "5")
            .env("SPIRA_OTEL_KEEP_DAYS", "7")
            .env("XDG_RUNTIME_DIR", self.dir.join("xdg"))
            .env("USER", "nobody")
            .output()
            .unwrap()
    }

    fn podman_calls(&self) -> String {
        std::fs::read_to_string(self.dir.join("podman.log")).unwrap_or_default()
    }
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[test_id(tk81eng)]
#[test]
fn start_reaches_run_when_the_network_exists_but_podman_cannot_say_so() {
    let h = Host::new(&format!(
        "case \" $* \" in *' --ignore '*) exit 0 ;; esac; echo '{ALREADY}' >&2; exit 125"
    ));

    let out = h.run(&["logs"]);

    let calls = h.podman_calls();
    assert!(
        calls.lines().any(|l| l.contains(" run ")),
        "no run step; exit {:?}\n{calls}{}",
        out.status.code(),
        stderr(&out)
    );
    assert_ne!(out.status.code(), Some(2), "{}", stderr(&out));
}

#[test_id(tp0zl2q)]
#[test]
fn start_exits_2_with_podmans_error_when_the_network_cannot_be_created() {
    let h = Host::new("echo 'Error: netavark: cannot create bridge' >&2; exit 125");

    let out = h.run(&["logs"]);

    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
    assert!(
        stderr(&out).contains("Error: netavark: cannot create bridge"),
        "{}",
        stderr(&out)
    );
    assert!(!h.podman_calls().lines().any(|l| l.contains(" run ")));
}

#[test_id(t56k0l8)]
#[test]
fn stop_still_stops_the_container_with_ignore_and_the_grace() {
    let h = Host::new("exit 0");

    let out = h.run(&["stop", "logs", "10"]);

    assert!(out.status.success(), "{}", stderr(&out));
    assert!(
        h.podman_calls()
            .lines()
            .any(|l| l.ends_with("stop --ignore -t 10 victoria-logs")),
        "{}",
        h.podman_calls()
    );
}

#[test_id(tmse5d1)]
#[test]
fn the_collector_mounts_only_its_config_and_leaves_no_state_directory() {
    let h = Host::new("exit 0");
    let mounts = |part: &str| -> Vec<String> {
        h.run(&[part]);
        let calls = h.podman_calls();
        let run = calls.lines().rev().find(|l| l.contains(" run ")).unwrap();
        run.split_whitespace()
            .skip_while(|w| *w != "-v")
            .filter(|w| w.starts_with('/'))
            .map(String::from)
            .collect()
    };

    let logs = mounts("logs");
    assert!(
        logs.iter().any(|m| m.ends_with(":/storage")),
        "positive control: a mount is seen: {logs:?}"
    );
    let collector = mounts("collector");
    assert_eq!(collector.len(), 1, "{collector:?}");
    assert!(collector[0].ends_with("collector.yaml:/etc/otelcol/config.yaml:ro"));
    assert!(!h.dir.join("data/collector").exists());
}
