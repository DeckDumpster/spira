// `spira/metrics-stack.sh` against a scripted container client on PATH.

use std::io::{BufRead, BufReader};
use testkit::ClearedEnv as _;

use crate::alert_drill::declared;
use std::process::{Command, Output, Stdio};

const ALREADY: &str = "Error: network name spira-metrics already used: network already exists";

struct Host {
    dir: testkit::TempDir,
}

impl Host {
    /// A podman that knows no network until it makes one, whose `network create` is `create_body`,
    /// and whose every container is this install's. Each call is logged after a space.
    fn new(create_body: &str) -> Host {
        let dir = testkit::TempDir::new("metrics-stack");
        std::fs::create_dir_all(dir.join("bin")).unwrap();
        std::fs::create_dir_all(dir.join("xdg")).unwrap();
        let log = dir.join("podman.log");
        testkit::write_exe(
            dir.join("bin/podman"),
            &format!(
                "#!/bin/sh\necho \" $*\" >> {log}\n\
                 case \" $* \" in\n\
                 *' network exists '*|*' network inspect '*) exit 1 ;;\n\
                 *' container inspect '*) echo {data} ;;\n\
                 *' network create '*) {create_body} ;;\n\
                 esac\nexit 0\n",
                log = log.display(),
                data = dir.join("data").display(),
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
            .env_cleared()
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
            .env("SPIRA_CONTAINER_BACKEND", "podman")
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
#[cfg_attr(
    target_os = "macos",
    ignore = "the stack has a store of its own on Linux only; a Mac's is the podman machine's"
)]
fn start_reaches_run_when_the_network_exists_but_podman_cannot_say_so() {
    let h = Host::new(&format!(
        "case \" $* \" in *' --ignore '*) exit 0 ;; esac; echo '{ALREADY}' >&2; exit 125"
    ));

    let out = h.run(&["logs"]);

    let calls = h.podman_calls();
    assert!(
        calls.lines().any(|l| l.contains("run --rm ")),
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
    assert!(!h.podman_calls().lines().any(|l| l.contains("run --rm ")));
}

#[test_id(t56k0l8)]
#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "the stack has a store of its own on Linux only; a Mac's is the podman machine's"
)]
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
        let run = calls
            .lines()
            .rev()
            .find(|l| l.contains("run --rm "))
            .unwrap();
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

const PARTS: [(&str, &str, &str); 4] = [
    ("vm", "victoria-metrics", "starting server at"),
    ("logs", "victoria-logs", "started server at"),
    ("collector", "otel-collector", "Everything is ready"),
    ("grafana", "grafana", "HTTP Server Listen"),
];

/// The shell text of the unit's `ExecStop`, as systemd would hand it to `/bin/sh`, with the
/// launcher directory replaced by one holding a recorder.
fn exec_stop(part: &str, prod: &std::path::Path) -> String {
    let unit = testkit::manifest_dir().join(format!("../systemd/spira-metrics-{part}.service"));
    let text = std::fs::read_to_string(unit).unwrap();
    let line = text
        .lines()
        .find_map(|l| l.strip_prefix("ExecStop=/bin/sh -c '"))
        .and_then(|l| l.strip_suffix('\''))
        .expect("the unit has an ExecStop shell line");
    line.replace("$$", "$")
        .replace("@SPIRA_PROD@", &prod.display().to_string())
}

/// The grace the unit's `ExecStop` passes to the stop verb.
fn unit_grace(part: &str) -> String {
    let text = exec_stop(part, std::path::Path::new("prod"));
    let after = text
        .split(&format!("stop {part} "))
        .nth(1)
        .expect("the unit stops its own part");
    after.chars().take_while(char::is_ascii_digit).collect()
}

const ALERT_PATH_KEY: &str = "SPIRA_METRICS_ALERT_PATH_PING_URL";
const CONCIERGE_KEY: &str = "SPIRA_METRICS_CONCIERGE_READING_PING_URL";
const ALERT_PATH_URL: &str = "https://monitor.example/ping/alert-path";
const CONCIERGE_URL: &str = "http://192.0.2.8:8000/ping/concierge";
const ESCALATION_KEY: &str = "SPIRA_METRICS_ESCALATION_URL";
const ESCALATION_URL: &str = "https://monitor.example/ping/operator/fail";

/// A scripted client of `backend` and nothing of the other one, with a `systemd-notify` that
/// records its arguments and runs the unit's `ExecStop` against the process that called it.
struct Unit {
    dir: testkit::TempDir,
    backend: &'static str,
}

impl Unit {
    const ENDPOINT: &'static str = "unix:///run/fake/docker.sock";

    fn new(backend: &'static str, run_body: &str) -> Unit {
        let dir = testkit::TempDir::new("metrics-unit");
        for d in ["bin", "sys", "xdg", "prod"] {
            std::fs::create_dir_all(dir.join(d)).unwrap();
        }
        for d in testkit::script_path().split(':') {
            for e in std::fs::read_dir(d).unwrap().flatten() {
                let name = e.file_name();
                if name != "docker" && name != "podman" {
                    let _ = std::os::unix::fs::symlink(e.path(), dir.join("sys").join(&name));
                }
            }
        }
        let out = dir.display().to_string();
        testkit::write_exe(
            dir.join("bin").join(backend),
            &format!(
                r#"#!/bin/sh
echo "$*" >> "{out}/client.log"
while :; do case "$1" in -H|--*) shift 2 ;; *) break ;; esac; done
case "$1" in
info) echo '{{"SecurityOptions":["name=rootless"]}}' ;;
inspect) echo 4242 ;;
container) echo "{out}/data" ;;
run) {run_body} ;;
stop) [ ! -f "{out}/run.pid" ] || kill "$(cat "{out}/run.pid")" ;;
esac
exit 0
"#
            ),
        );
        testkit::write_exe(
            dir.join("bin/gate"),
            &format!(
                "#!/bin/sh\necho \"$*\" >> \"{out}/gate.log\"\nfor last; do :; done\nmkdir -p \"$last\"\n"
            ),
        );
        testkit::write_exe(
            dir.join("prod/metrics-stack.sh"),
            &format!("#!/bin/sh\necho \"$*\" >> \"{out}/execstop.log\"\n"),
        );
        testkit::write_exe(
            dir.join("bin/systemd-notify"),
            &format!(
                "#!/bin/sh\necho \"$*\" >> \"{out}/notify.log\"\n\
                 MAINPID=$PPID /bin/sh \"{out}/execstop.sh\"\n"
            ),
        );
        Unit { dir, backend }
    }

    fn command(&self, args: &[&str]) -> Command {
        let spira = testkit::manifest_dir().join("../spira");
        let part = *args.iter().find(|a| **a != "stop").unwrap();
        // The receiver is no container, so its unit has no ExecStop.
        if part != "alarms" {
            std::fs::write(
                self.dir.join("execstop.sh"),
                exec_stop(part, &self.dir.join("prod")),
            )
            .unwrap();
        }
        let mut c = Command::new("bash");
        c.arg(spira.join("metrics-stack.sh"))
            .args(args)
            .env_cleared()
            .env("HOME", self.dir.path())
            .env(
                "PATH",
                format!(
                    "{}:{}",
                    self.dir.join("bin").display(),
                    self.dir.join("sys").display()
                ),
            )
            .env("SPIRA_HOME", &spira)
            .env("SPIRA_RUN", self.dir.join("run"))
            .env("SPIRA_CONTAINER_BACKEND", self.backend)
            .env("SPIRA_DOCKER_HOST", Self::ENDPOINT)
            .env("SPIRA_METRICS_DATA", self.dir.join("data"))
            .env("SPIRA_METRICS_FLUSH_MINUTES", "5")
            .env("SPIRA_OTEL_KEEP_DAYS", "7")
            .env("SPIRA_METRICS_GRAFANA_ADDR", "127.0.0.1:3000")
            .env("SPIRA_METRICS_ALARM_ADDR", "192.0.2.7:9433")
            .env(ALERT_PATH_KEY, ALERT_PATH_URL)
            .env(CONCIERGE_KEY, CONCIERGE_URL)
            .env(ESCALATION_KEY, ESCALATION_URL)
            .env("XDG_RUNTIME_DIR", self.dir.join("xdg"))
            .stdin(Stdio::null());
        c
    }

    fn run(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }

    fn log(&self, name: &str) -> Vec<String> {
        std::fs::read_to_string(self.dir.join(name))
            .unwrap_or_default()
            .lines()
            .map(String::from)
            .collect()
    }

    /// The client's calls, each one checked to have named the declared endpoint.
    fn docker_calls(&self) -> Vec<String> {
        let prefix = format!("-H {} ", Self::ENDPOINT);
        self.log("client.log")
            .iter()
            .map(|c| {
                c.strip_prefix(&prefix)
                    .unwrap_or_else(|| panic!("a call missed the endpoint: {c}"))
                    .to_string()
            })
            .collect()
    }
}

#[test_id(t65c07s)]
#[test]
fn on_docker_each_part_runs_attached_reads_ready_and_is_stopped_by_its_unit() {
    for (part, name, ready) in PARTS {
        let u = Unit::new("docker", &format!("echo '{ready}'; exit 137"));
        let grace = unit_grace(part);

        let out = u.run(&[part]);

        let calls = u.docker_calls();
        let run = calls
            .iter()
            .find(|c| c.starts_with("run "))
            .unwrap_or_else(|| panic!("{part}: no run: {calls:?} {}", stderr(&out)));
        assert!(run.contains(&format!("--name {name} ")), "{run}");
        for podman_only in ["--replace", "--cgroups", "--sdnotify"] {
            assert!(!run.contains(podman_only), "{run}");
        }
        assert_eq!(u.log("notify.log"), ["--ready"], "{part}: {}", stderr(&out));
        assert_eq!(
            u.log("execstop.log"),
            [format!("stop {part} {grace}")],
            "{part}: the unit's ExecStop must recognise the launcher as its main process"
        );
        assert_eq!(
            calls.last().unwrap(),
            &format!("stop -t {grace} {name}"),
            "{part}: a client that died leaves no container behind"
        );
        assert_eq!(out.status.code(), Some(137), "{part}: {}", stderr(&out));
    }
}

#[test_id(t1478ge)]
#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "podman's conmon runs in the podman machine there, not on the host"
)]
fn on_podman_the_unit_hands_over_to_conmon_and_the_launcher_is_not_mistaken_for_it() {
    let u = Unit::new("podman", "echo 'Everything is ready'; exit 0");

    let out = u.run(&["collector"]);

    assert_eq!(
        u.log("notify.log"),
        ["--ready MAINPID=4242"],
        "{}",
        stderr(&out)
    );
    assert_eq!(u.log("execstop.log"), Vec::<String>::new());
    assert!(!u.log("client.log").iter().any(|c| c.contains(" stop ")));
}

#[test_id(txtgw2u)]
#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "podman's conmon runs in the podman machine there, not on the host"
)]
fn a_podman_inspect_that_gets_no_answer_is_asked_again_and_the_unit_hands_over_to_conmon() {
    let u = Unit::new("podman", "echo 'Everything is ready'; exit 0");
    let out_dir = u.dir.display().to_string();
    testkit::write_exe(
        u.dir.join("bin/podman"),
        &format!(
            r#"#!/bin/sh
echo "$*" >> "{out_dir}/client.log"
while :; do case "$1" in -H|--*) shift 2 ;; *) break ;; esac; done
case "$1" in
info) echo '{{"SecurityOptions":["name=rootless"]}}' ;;
inspect) if [ -f "{out_dir}/asked" ]; then echo 4242; else : > "{out_dir}/asked"; sleep 60; fi ;;
container) echo "{out_dir}/data" ;;
run) echo 'Everything is ready' ;;
esac
exit 0
"#
        ),
    );

    let out = u.run(&["collector"]);

    assert_eq!(
        u.log("notify.log"),
        ["--ready MAINPID=4242"],
        "{}",
        stderr(&out)
    );
    assert!(stderr(&out).contains("got no answer"), "{}", stderr(&out));
}

#[test_id(tnjjn4e)]
#[test]
fn on_docker_the_stop_verb_stops_with_the_grace_and_forgives_a_container_already_gone() {
    let u = Unit::new("docker", "exit 0");
    let out = u.run(&["stop", "collector", "20"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(
        u.docker_calls().last().unwrap(),
        "stop -t 20 otel-collector"
    );

    let gone = Unit::new("docker", "exit 0");
    testkit::write_exe(
        gone.dir.join("bin/docker"),
        "#!/bin/sh\ncase \"$3\" in\ninfo) echo name=rootless ;;\n\
         container) echo 'Error response from daemon: No such container: otel-collector' >&2; exit 1 ;;\n\
         stop) exit 1 ;;\nesac\n",
    );
    let out = gone.run(&["stop", "collector", "20"]);
    assert!(out.status.success(), "{}", stderr(&out));

    testkit::write_exe(
        gone.dir.join("bin/docker"),
        &format!(
            "#!/bin/sh\ncase \"$3\" in\ninfo) echo name=rootless ;;\n\
             container) echo '{}' ;;\n\
             stop) echo 'Error response from daemon: permission denied' >&2; exit 1 ;;\nesac\n",
            gone.dir.join("data").display()
        ),
    );
    let out = gone.run(&["stop", "collector", "20"]);
    assert!(!out.status.success());
    assert!(
        stderr(&out).contains("permission denied"),
        "{}",
        stderr(&out)
    );
}

#[test_id(ta6g07h)]
#[test]
fn a_stop_before_ready_stops_the_docker_container_the_unit_has_no_exec_stop_for() {
    let u = Unit::new("docker", "");
    let out_dir = u.dir.display().to_string();
    testkit::write_exe(
        u.dir.join("bin/docker"),
        &format!(
            r#"#!/bin/sh
shift 2
echo "$*" >> "{out_dir}/client.log"
case "$1" in
info) echo name=rootless ;;
container) echo "{out_dir}/data" ;;
run) echo $$ > "{out_dir}/run.pid"; echo running; exec cat ;;
stop) [ ! -f "{out_dir}/run.pid" ] || kill "$(cat "{out_dir}/run.pid")" ;;
esac
"#
        ),
    );
    let mut child = u
        .command(&["logs"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    // The client blocks reading this pipe until the launcher stops it; `wait` would close it.
    let _open = child.stdin.take();

    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    assert!(
        lines.any(|l| l.unwrap() == "running"),
        "the launcher ended before its container ran"
    );
    assert!(Command::new("kill")
        .arg(child.id().to_string())
        .status()
        .unwrap()
        .success());

    assert!(child.wait().unwrap().success());
    assert_eq!(
        u.log("client.log").last().unwrap(),
        &format!("stop -t {} victoria-logs", unit_grace("logs"))
    );
}

#[test_id(taloj2e)]
#[test]
fn a_docker_declaration_without_a_docker_client_exits_2_and_never_falls_back_to_podman() {
    let u = Unit::new("docker", "exit 0");
    std::fs::remove_file(u.dir.join("bin/docker")).unwrap();
    testkit::write_exe(
        u.dir.join("bin/podman"),
        &format!(
            "#!/bin/sh\necho \"$*\" >> \"{}/client.log\"\n",
            u.dir.display()
        ),
    );

    let out = u.run(&["collector"]);

    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
    assert!(stderr(&out).contains("docker"), "{}", stderr(&out));
    assert_eq!(u.log("client.log"), Vec::<String>::new());
}

#[test_id(tj3azqp)]
#[test]
fn a_docker_container_of_the_same_name_that_is_not_this_installs_is_never_touched() {
    for owner in ["", "another-install"] {
        let u = Unit::new("docker", "exit 0");
        testkit::write_exe(
            u.dir.join("bin/docker"),
            &format!(
                "#!/bin/sh\nshift 2\necho \"$*\" >> \"{}/client.log\"\n\
                 case \"$1\" in\ninfo) echo name=rootless ;;\ncontainer) echo '{owner}' ;;\nesac\n",
                u.dir.display()
            ),
        );
        for args in [&["grafana"][..], &["stop", "grafana", "20"][..]] {
            let out = u.run(args);
            assert_eq!(out.status.code(), Some(2), "{args:?}: {}", stderr(&out));
            assert!(
                stderr(&out).contains("container grafana"),
                "{}",
                stderr(&out)
            );
        }
        let calls = u.log("client.log");
        assert!(
            calls.iter().any(|c| c.starts_with("container inspect ")),
            "positive control: {calls:?}"
        );
        for verb in ["stop ", "rm ", "run "] {
            assert!(!calls.iter().any(|c| c.starts_with(verb)), "{calls:?}");
        }
    }
}

/// A process named `comm`, holding a child that stands for the container and runs `on_term` when
/// signalled. Both end when the returned process's stdin closes.
/// Each backend with the name its unit's main process has. Podman's runs in a machine of its own on
/// a Mac, whose units have only the attached client.
const MAIN_PROCESSES: &[(&str, &str)] = &[
    #[cfg(target_os = "linux")]
    ("podman", "conmon"),
    ("docker", "spira-dockerrun"),
];

fn main_process(comm: &str, on_term: &str) -> std::process::Child {
    let script = format!(
        r#"[ ! -d /proc/self ] || printf {comm} > /proc/$$/comm
exec 3<&0
bash -c 'trap "{on_term}" TERM; echo up; read -r _ <&3' &
wait
read -r _"#
    );
    let mut main = Command::new("bash")
        .args(["-c", &script])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut up = String::new();
    BufReader::new(main.stdout.take().unwrap())
        .read_line(&mut up)
        .unwrap();
    assert_eq!(up, "up\n");
    main
}

/// A client of `backend` that records each call in `client.log` and runs `arms` as its `case` on
/// the arguments; `inspect` answers this install's own label.
fn stalling_client(u: &Unit, arms: &str) {
    let out_dir = u.dir.display().to_string();
    testkit::write_exe(
        u.dir.join("bin").join(u.backend),
        &format!(
            r#"#!/bin/sh
echo "$*" >> "{out_dir}/client.log"
case " $* " in
*' info '*) echo name=rootless ;;
*' inspect '*) echo "{out_dir}/data" ;;
{arms}
esac
"#
        ),
    );
}

/// Runs `shell` with the unit's environment and `main` as its main process, then ends `main`.
fn run_step(u: &Unit, mut main: std::process::Child, shell: &str) -> Output {
    let base = u.command(&["stop", "grafana", "20"]);
    let out = Command::new("timeout")
        .args(["15", "sh", "-c", shell])
        .env_cleared()
        .envs(base.get_envs().filter_map(|(k, v)| Some((k, v?))))
        .env("MAINPID", main.id().to_string())
        .stdin(Stdio::null())
        .output()
        .unwrap();
    drop(main.stdin.take());
    main.wait().unwrap();
    out
}

#[test_id(tshlj00)]
#[test]
fn a_stop_client_that_stalls_before_it_signals_does_not_keep_the_container_waiting() {
    for &(backend, comm) in MAIN_PROCESSES {
        let u = Unit::new(backend, "exit 0");
        let log = u.dir.join("client.log").display().to_string();
        // `stop` never reaches the container; docker's `kill` does, on the daemon's side.
        stalling_client(
            &u,
            &format!(
                "*' kill --signal TERM grafana '*) echo TERM >> \"{log}\" ;;\n\
                 *' stop '*) exec sleep 1000 ;;"
            ),
        );
        let main = main_process(comm, &format!("echo TERM >> {log}; exit 0"));
        let grace = unit_grace("grafana");
        let spira = testkit::manifest_dir().join("../spira");

        let out = run_step(&u, main, &exec_stop("grafana", &spira));

        let calls = u.log("client.log");
        let at = |what: &str| calls.iter().position(|c| c.ends_with(what));
        let stop = match backend {
            "podman" => format!("stop --ignore -t {grace} grafana"),
            _ => format!("stop -t {grace} grafana"),
        };
        let (term, stop) = (at("TERM"), at(&stop));
        assert!(
            term.is_some() && stop.is_some() && term < stop,
            "{backend}: the signal must reach the container ahead of the stalling stop: {calls:?} {}",
            stderr(&out)
        );
        if backend == "podman" {
            assert_eq!(term, Some(0), "no engine call may stand before the signal");
        }
        assert_eq!(out.status.code(), Some(0), "{backend}: {}", stderr(&out));
    }
}

#[test_id(ts5k9nm)]
#[test]
fn a_container_that_outlives_its_grace_is_killed_by_the_stop_client() {
    for &(backend, comm) in MAIN_PROCESSES {
        let u = Unit::new(backend, "exit 0");
        stalling_client(&u, "*' wait '*) exec sleep 1000 ;;");
        let main = main_process(comm, "");
        let stack = testkit::manifest_dir().join("../spira/metrics-stack.sh");

        let out = run_step(
            &u,
            main,
            &format!("exec {} stop grafana 1", stack.display()),
        );

        let calls = u.log("client.log");
        assert!(
            calls
                .iter()
                .any(|c| c.contains("stop ") && c.ends_with("-t 0 grafana")),
            "{backend}: {calls:?} {}",
            stderr(&out)
        );
        assert_eq!(out.status.code(), Some(0), "{backend}: {}", stderr(&out));
    }
}

/// `--rm` removes a signalled container as the stop client reaches for it, and the client fails.
#[test_id(tijf2dc)]
#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "podman's conmon runs in the podman machine there, not on the host"
)]
fn a_stop_client_that_finds_the_signalled_container_gone_does_not_fail_the_unit() {
    for (on_term, grace, code) in [("exit 0", "20", 0), (":", "1", 125)] {
        let u = Unit::new("podman", "exit 0");
        stalling_client(
            &u,
            "*' stop '*) echo 'Error: no container with ID x found in database' >&2; exit 125 ;;",
        );
        let main = main_process("conmon", on_term);
        let stack = testkit::manifest_dir().join("../spira/metrics-stack.sh");

        let out = run_step(
            &u,
            main,
            &format!("exec {} stop grafana {grace}", stack.display()),
        );

        assert_eq!(out.status.code(), Some(code), "{on_term}: {}", stderr(&out));
    }
}

#[test_id(t7wkokp)]
#[test]
fn on_docker_a_stalled_kill_still_leaves_time_for_the_stop_to_signal() {
    let u = Unit::new("docker", "exit 0");
    stalling_client(&u, "*' kill '*) exec sleep 1000 ;;");
    let spira = testkit::manifest_dir().join("../spira");
    let main = main_process("spira-dockerrun", "");

    let out = run_step(&u, main, &exec_stop("grafana", &spira));

    assert_eq!(
        u.docker_calls().last().unwrap(),
        "stop -t 20 grafana",
        "{}",
        stderr(&out)
    );
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
}

#[test_id(tnvhg4v)]
#[test]
fn a_docker_container_that_is_not_this_installs_is_never_signalled() {
    for owner in ["", "another-install"] {
        let u = Unit::new("docker", "exit 0");
        testkit::write_exe(
            u.dir.join("bin/docker"),
            &format!(
                "#!/bin/sh\nshift 2\necho \"$*\" >> \"{}/client.log\"\n\
                 case \"$1\" in\ninfo) echo name=rootless ;;\ncontainer) echo '{owner}' ;;\nesac\n",
                u.dir.display()
            ),
        );
        for args in [&["grafana"][..], &["stop", "grafana", "20"][..]] {
            u.run(args);
        }
        let calls = u.log("client.log");
        assert!(
            calls.iter().any(|c| c.starts_with("container inspect ")),
            "positive control: {calls:?}"
        );
        for verb in ["kill ", "wait "] {
            assert!(!calls.iter().any(|c| c.starts_with(verb)), "{calls:?}");
        }
    }
}

#[test_id(t7czu1e)]
#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "podman's conmon runs in the podman machine there, not on the host"
)]
fn each_units_exec_stop_stops_its_part_when_the_main_process_is_conmon() {
    for (part, _, _) in PARTS {
        let u = Unit::new("podman", "exit 0");
        let mut conmon = Command::new("bash")
            .args([
                "-c",
                "printf conmon > /proc/$$/comm && echo named; read -r _",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut named = String::new();
        BufReader::new(conmon.stdout.take().unwrap())
            .read_line(&mut named)
            .unwrap();
        assert_eq!(named, "named\n");

        let ran = Command::new("sh")
            .arg("-c")
            .arg(exec_stop(part, &u.dir.join("prod")))
            .env("MAINPID", conmon.id().to_string())
            .status()
            .unwrap();
        drop(conmon.stdin.take());
        conmon.wait().unwrap();

        assert!(ran.success());
        assert_eq!(
            u.log("execstop.log"),
            [format!("stop {part} {}", unit_grace(part))]
        );
    }
}

#[test_id(tpomrlj)]
#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "the stack has a store of its own on Linux only; a Mac's is the podman machine's"
)]
fn on_podman_the_launcher_passes_the_private_store_and_the_same_arguments() {
    let u = Unit::new("podman", "echo 'Everything is ready'; exit 0");
    let out = u.run(&["collector"]);
    u.run(&["stop", "collector", "20"]);

    let store = format!(
        "--root {} --runroot {}",
        u.dir.join("data/podman").display(),
        u.dir.join("xdg/spira-metrics-podman").display()
    );
    let spira = testkit::manifest_dir()
        .join("../spira")
        .canonicalize()
        .unwrap();
    let mut want = vec![
        format!("{store} network create --ignore spira-metrics"),
        format!(
            "{store} run --rm --replace --network spira-metrics --cgroups=split \
                 --sdnotify=ignore --security-opt no-new-privileges --name otel-collector \
                 -e GOMAXPROCS=1 -p 127.0.0.1:4318:4318 \
                 -v {}/metrics/collector.yaml:/etc/otelcol/config.yaml:ro \
                 docker.io/otel/opentelemetry-collector-contrib:0.108.0 \
                 --config=/etc/otelcol/config.yaml",
            spira.display()
        ),
    ];
    want.push(format!(
        "{store} inspect --format {{{{.State.ConmonPid}}}} otel-collector"
    ));
    want.push(format!("{store} stop --ignore -t 20 otel-collector"));
    assert_eq!(u.log("client.log"), want, "{}", stderr(&out));
}

#[cfg(target_os = "macos")]
#[test_id(tl0vxpp)]
#[test]
fn on_a_macs_podman_the_launcher_names_no_store_and_stops_its_own_container() {
    let u = Unit::new("podman", "echo 'Everything is ready'; exit 0");
    let out = u.run(&["collector"]);
    let started = u.log("client.log");
    let run = started.iter().find(|c| c.starts_with("run ")).unwrap();
    let labelled = format!(
        "run --rm --network spira-metrics --label spira.metrics_data={} --security-opt",
        u.dir.join("data").display()
    );
    assert!(run.starts_with(&labelled), "{run}");
    assert_eq!(u.log("notify.log"), ["--ready"], "{}", stderr(&out));

    let stopped = u.run(&["stop", "collector", "20"]);
    assert!(stopped.status.success(), "{}", stderr(&stopped));
    let calls = u.log("client.log");
    assert!(
        calls[started.len()..]
            .iter()
            .any(|c| c.starts_with("stop -t ") && c.ends_with(" otel-collector")),
        "{calls:?}"
    );
    // The client there drives the podman machine, and refuses a storage flag.
    assert!(!calls.iter().any(|c| c.contains("--root")), "{calls:?}");
}

/// The contact point's target the launcher must never invent.
const DEAD_ADDRESS: &str = "127.0.0.1:9/unconfigured";

#[test_id(t0e41w3)]
#[test]
fn grafana_is_not_started_without_a_target_its_alerts_can_reach() {
    for target in [
        None,
        Some(""),
        Some("127.0.0.1:9433"),
        Some("0.0.0.0:9433"),
        Some("192.0.2.7"),
    ] {
        let u = Unit::new("podman", "exit 0");
        let mut command = u.command(&["grafana"]);
        match target {
            Some(t) => command.env("SPIRA_METRICS_ALARM_ADDR", t),
            None => command.env_remove("SPIRA_METRICS_ALARM_ADDR"),
        };

        let out = command.output().unwrap();

        assert_eq!(out.status.code(), Some(2), "{target:?}: {}", stderr(&out));
        assert!(
            stderr(&out).contains("SPIRA_METRICS_ALARM_ADDR"),
            "{target:?}: {}",
            stderr(&out)
        );
        assert!(
            !u.log("client.log").iter().any(|c| c.contains("run --rm ")),
            "{target:?}: {:?}",
            u.log("client.log")
        );
    }
}

#[test_id(tkiel0k)]
#[test]
fn grafana_is_not_started_without_the_operators_escalation_address() {
    for value in [None, Some(""), Some("ftp://x")] {
        let u = Unit::new("podman", "exit 0");
        let mut command = u.command(&["grafana"]);
        match value {
            Some(v) => command.env(ESCALATION_KEY, v),
            None => command.env_remove(ESCALATION_KEY),
        };

        let out = command.output().unwrap();

        assert_eq!(out.status.code(), Some(2), "{value:?}: {}", stderr(&out));
        assert!(
            stderr(&out).contains(ESCALATION_KEY),
            "{value:?}: {}",
            stderr(&out)
        );
        assert!(
            !u.log("client.log").iter().any(|c| c.contains("run --rm ")),
            "{value:?}: {:?}",
            u.log("client.log")
        );
    }
}

#[test_id(ttnxmbf)]
#[test]
fn grafana_is_not_started_without_both_outside_monitor_addresses() {
    for key in [ALERT_PATH_KEY, CONCIERGE_KEY] {
        for value in [None, Some(""), Some("ftp://x")] {
            let u = Unit::new("podman", "exit 0");
            let mut command = u.command(&["grafana"]);
            match value {
                Some(v) => command.env(key, v),
                None => command.env_remove(key),
            };

            let out = command.output().unwrap();

            assert_eq!(
                out.status.code(),
                Some(2),
                "{key}={value:?}: {}",
                stderr(&out)
            );
            assert!(
                stderr(&out).contains(key),
                "{key}={value:?}: {}",
                stderr(&out)
            );
            assert!(
                !u.log("client.log").iter().any(|c| c.contains("run --rm ")),
                "{key}={value:?}: {:?}",
                u.log("client.log")
            );
        }
    }
}

#[test_id(tbyqwk0)]
#[test]
fn grafana_is_started_pointing_at_the_configured_receiver_with_its_token() {
    let u = Unit::new("podman", "echo 'HTTP Server Listen'; exit 0");

    let out = u.run(&["grafana"]);

    let calls = u.log("client.log");
    let run = calls
        .iter()
        .find(|c| c.contains("run --rm "))
        .unwrap_or_else(|| panic!("no run: {calls:?} {}", stderr(&out)));
    assert!(
        run.contains("-e SPIRA_ALARM_URL=http://192.0.2.7:9433/grafana "),
        "{run}"
    );
    let credential = u.dir.join("data/grafana-alarm.credential");
    assert!(
        run.contains(&format!("-v {}:/run/alarm-token:ro ", credential.display())),
        "{run}"
    );
    let token = std::fs::read_to_string(&credential).unwrap();
    assert!(token.len() >= 24 && !run.contains(&token), "{run}");
    assert!(!calls.iter().any(|c| c.contains(DEAD_ADDRESS)), "{calls:?}");
}

#[test_id(t6y79f4)]
#[test]
fn grafana_mounts_the_notification_policies_assembled_from_the_routes_beside_the_rules() {
    let u = Unit::new("podman", "echo 'HTTP Server Listen'; exit 0");

    u.run(&["grafana"]);

    let spira = testkit::manifest_dir()
        .join("../spira")
        .canonicalize()
        .unwrap();
    let staged = u.dir.join("data/grafana-provisioning");
    assert_eq!(
        u.log("gate.log"),
        [format!(
            "alert-routes --provisioning {s}/metrics/grafana/provisioning --routes {s}/metrics/alert-routes --out {}",
            staged.display(),
            s = spira.display()
        )]
    );
    let calls = u.log("client.log");
    let run = calls.iter().find(|c| c.contains("run --rm ")).unwrap();
    assert!(
        run.contains(&format!(
            "-v {}:/etc/grafana/provisioning:ro ",
            staged.display()
        )),
        "{run}"
    );
}

#[test_id(tdcklke)]
#[test]
fn grafana_keeps_a_resolution_deliverable_for_longer_than_a_silence_lasts() {
    let u = Unit::new("podman", "echo 'HTTP Server Listen'; exit 0");

    let out = u.run(&["grafana"]);

    let calls = u.log("client.log");
    for setting in ["RESOLVED_ALERT_RETENTION", "NOTIFICATION_LOG_RETENTION"] {
        let arg = format!("-e GF_UNIFIED_ALERTING_{setting}=720h ");
        assert!(
            calls.iter().any(|c| c.contains(&arg)),
            "{setting}: {calls:?} {}",
            stderr(&out)
        );
    }
}

#[test_id(ts65aw3)]
#[test]
fn grafanas_outside_monitor_contact_points_post_to_exactly_the_configured_addresses() {
    let u = Unit::new("podman", "echo 'HTTP Server Listen'; exit 0");

    let out = u.run(&["grafana"]);

    let calls = u.log("client.log");
    let run = calls
        .iter()
        .find(|c| c.contains("run --rm "))
        .unwrap_or_else(|| panic!("no run: {calls:?} {}", stderr(&out)));
    let contacts = contact_points();
    let posted: Vec<String> = [ALERT_PATH_CONTACT, CONCIERGE_CONTACT]
        .iter()
        .map(|name| {
            let url = field(contact(&contacts, name), "url:");
            let var = url
                .strip_prefix("$__env{")
                .and_then(|v| v.strip_suffix('}'))
                .unwrap_or_else(|| panic!("{name} posts to {url:?}"));
            let given: Vec<&str> = run
                .split_whitespace()
                .filter_map(|w| w.strip_prefix(&format!("{var}=")))
                .collect();
            assert_eq!(given.len(), 1, "{name}: {var} in {run}");
            given[0].to_string()
        })
        .collect();
    assert_eq!(posted, [ALERT_PATH_URL, CONCIERGE_URL]);
    let escalation = field(contact(&contacts, ESCALATION_CONTACT), "url:");
    assert_eq!(escalation, format!("$__env{{{ESCALATION_KEY}}}"));
    assert!(
        run.contains(&format!("-e {ESCALATION_KEY}={ESCALATION_URL} ")),
        "{run}"
    );
}

#[test_id(t27b0gv)]
#[test]
fn the_alarms_unit_runs_the_receiver_only_on_an_address_a_container_can_reach() {
    let u = Unit::new("podman", "exit 0");
    testkit::write_exe(
        u.dir.join("bin/incident"),
        &format!(
            "#!/bin/sh\necho \"$*\" >> \"{}/incident.log\"\n",
            u.dir.display()
        ),
    );

    let out = u.run(&["alarms"]);

    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(u.log("incident.log"), ["grafana-alarms"]);
    let refused = u
        .command(&["alarms"])
        .env("SPIRA_METRICS_ALARM_ADDR", "127.0.0.1:9433")
        .output()
        .unwrap();
    assert_eq!(refused.status.code(), Some(2), "{}", stderr(&refused));
    assert_eq!(u.log("incident.log").len(), 1);
}

#[test_id(tybk6to)]
#[test]
fn an_auto_address_reaches_grafana_as_the_receiver_resolves_it() {
    let u = Unit::new("podman", "echo 'HTTP Server Listen'; exit 0");
    testkit::write_exe(
        u.dir.join("bin/incident"),
        "#!/bin/sh\n[ \"$*\" = 'grafana-alarms address' ] && echo 192.0.2.9:9433\n",
    );

    let out = u
        .command(&["grafana"])
        .env("SPIRA_METRICS_ALARM_ADDR", "auto:9433")
        .output()
        .unwrap();

    let calls = u.log("client.log");
    assert!(
        calls
            .iter()
            .any(|c| c.contains("-e SPIRA_ALARM_URL=http://192.0.2.9:9433/grafana ")),
        "{calls:?} {}",
        stderr(&out)
    );
}

const BUS_CONTACT: &str = "spira-page";
/// The same bus, on a repeat long enough that its notification log outlives a silence.
const CLEARED_CONTACT: &str = "spira-page-cleared";
const ALERT_PATH_CONTACT: &str = "spira-alert-path-ping";
const CONCIERGE_CONTACT: &str = "spira-concierge-reading-ping";
const ESCALATION_CONTACT: &str = "spira-escalation";
/// The rule label that is each alarm's escalation time.
const ESCALATE_AFTER: &str = "spira_escalate_after";
const ALERT_PATH_RULE: &str = "spira-alert-path-alive";
const CONCIERGE_RULE: &str = "spira-concierge-reading";
/// The one bus rule that fires when its query cannot be evaluated: a store outage is one alarm.
const STORE_RULE: &str = "spira-metrics-store-unreachable";

fn alerting_dir() -> std::path::PathBuf {
    testkit::manifest_dir().join("../spira/metrics/grafana/provisioning/alerting")
}

/// Each provisioned contact point's own block, by name.
fn contact_points() -> Vec<(String, String)> {
    std::fs::read_to_string(alerting_dir().join("contact-points.yaml"))
        .unwrap()
        .split("  - orgId: ")
        .skip(1)
        .map(|block| (field(block, "name:").to_string(), block.to_string()))
        .collect()
}

fn contact<'a>(contacts: &'a [(String, String)], name: &str) -> &'a str {
    &contacts
        .iter()
        .find(|(n, _)| n == name)
        .unwrap_or_else(|| panic!("no contact point {name}"))
        .1
}

/// The first value of `key` in `block`.
fn field<'a>(block: &'a str, key: &str) -> &'a str {
    block
        .lines()
        .find_map(|l| l.trim().strip_prefix(key))
        .map(str::trim)
        .unwrap_or_else(|| panic!("no {key} in {block}"))
}

/// A provisioning file as Grafana loads it: the policies are the assembled tree.
fn provisioned(file: &str) -> serde_yaml::Value {
    if file == alert_routes::POLICIES {
        let tree = testkit::manifest_dir().join("..");
        return serde_yaml::from_str(&alert_routes::assemble_tree(&tree).unwrap()).unwrap();
    }
    serde_yaml::from_str(&std::fs::read_to_string(alerting_dir().join(file)).unwrap()).unwrap()
}

fn text(v: &serde_yaml::Value) -> String {
    v.as_str().unwrap_or_default().to_string()
}

fn list(v: &serde_yaml::Value) -> Vec<serde_yaml::Value> {
    v.as_sequence().cloned().unwrap_or_default()
}

#[derive(Debug, PartialEq, Eq)]
struct Route {
    receiver: String,
    group_by: Vec<String>,
    group_wait: String,
    group_interval: String,
    repeat_interval: String,
}

impl Route {
    fn read(v: &serde_yaml::Value) -> Route {
        Route {
            receiver: text(&v["receiver"]),
            group_by: list(&v["group_by"]).iter().map(text).collect(),
            group_wait: text(&v["group_wait"]),
            group_interval: text(&v["group_interval"]),
            repeat_interval: text(&v["repeat_interval"]),
        }
    }
}

/// Every contact point Grafana sends a firing alert of this rule to, with the timing it sends at.
/// A rule's own `notification_settings` is a route of its own, matched ahead of the policy tree.
fn deliveries(rule: &serde_yaml::Value) -> Vec<Route> {
    if !rule["notification_settings"].is_null() {
        return vec![Route::read(&rule["notification_settings"])];
    }
    let label = |name: &str| match name {
        "alertname" => text(&rule["title"]),
        _ => text(&rule["labels"][name]),
    };
    let policies = provisioned("policies.yaml");
    let root = &list(&policies["policies"])[0];
    let mut sent = Vec::new();
    for route in list(&root["routes"]) {
        let matches = list(&route["object_matchers"]).iter().all(|m| {
            let m: Vec<String> = list(m).iter().map(text).collect();
            assert_eq!(m[1], "=", "only equality is modelled: {m:?}");
            label(&m[0]) == m[2]
        });
        if matches {
            sent.push(Route::read(&route));
            if route["continue"].as_bool() != Some(true) {
                return sent;
            }
        }
    }
    if sent.is_empty() {
        sent.push(Route::read(root));
    }
    sent
}

pub(crate) fn provisioned_rules() -> std::collections::BTreeMap<String, serde_yaml::Value> {
    let mut rules = std::collections::BTreeMap::new();
    for entry in std::fs::read_dir(alerting_dir()).unwrap() {
        let file = entry.unwrap().file_name().into_string().unwrap();
        for group in list(&provisioned(&file)["groups"]) {
            for rule in list(&group["rules"]) {
                rules.insert(text(&rule["uid"]), rule);
            }
        }
    }
    rules
}

const LIVENESS_LABEL: &str = "spira_liveness";
/// A rule `<uid>-no-series` pages on its series' absence for the rule `<uid>`; where it names its own runbook, that runbook has one owner.
const MISSING_SUFFIX: &str = "-no-series";

/// The seconds of a `for` written as whole numbers and unit letters; none for one it cannot read.
fn held_seconds(said: &str) -> Option<u64> {
    said.split_inclusive(|c: char| c.is_ascii_alphabetic())
        .map(|part| {
            let (n, unit) = part.split_at(part.len() - 1);
            let scale = match unit {
                "s" => 1,
                "m" => 60,
                "h" => 3600,
                _ => return None,
            };
            Some(n.parse::<u64>().ok()? * scale)
        })
        .sum()
}

/// A liveness rule's `for` outlasts at least one evaluation of its group, or it pages at the first.
const LIVENESS_MIN_FOR_S: u64 = 300;

/// Every fault of every rule in the provisioning files `(name, text)` against the rule format:
/// the fields it must state, the states a liveness or ping rule must read, one rule per runbook.
fn format_faults(files: &[(String, String)]) -> (Vec<String>, Vec<String>) {
    let said = |v: &serde_yaml::Value| v.as_str().unwrap_or_default().trim().to_string();
    let (mut uids, mut faults) = (Vec::new(), Vec::new());
    let mut runbooks = std::collections::BTreeMap::<String, Vec<String>>::new();
    for (file, body) in files {
        let doc: serde_yaml::Value =
            serde_yaml::from_str(body).unwrap_or_else(|e| panic!("{file}: {e}"));
        let groups = doc["groups"].as_sequence().into_iter().flatten();
        for rule in groups.flat_map(|g| g["rules"].as_sequence().into_iter().flatten()) {
            let uid = said(&rule["uid"]);
            let mut wrong = Vec::new();
            for field in ["title", "for", "noDataState", "execErrState"] {
                if said(&rule[field]).is_empty() {
                    wrong.push(format!("lacks {field}"));
                }
            }
            let data: Vec<&serde_yaml::Value> =
                rule["data"].as_sequence().into_iter().flatten().collect();
            if !data.iter().any(|d| !said(&d["model"]["expr"]).is_empty()) {
                wrong.push("lacks a query".to_string());
            }
            let condition = said(&rule["condition"]);
            if !data.iter().any(|d| said(&d["refId"]) == condition) {
                wrong.push("lacks a condition naming one of its data".to_string());
            }
            let summary = said(&rule["annotations"]["summary"]);
            if summary.is_empty() {
                wrong.push("lacks summary".to_string());
            } else if [". ", "? ", "! ", "\n"].iter().any(|b| summary.contains(b)) {
                wrong.push("summary is more than one sentence".to_string());
            }
            let named = sop::alert_runbooks::rules(&[(file.clone(), body.clone())])
                .unwrap_or_else(|e| panic!("{e}"))
                .into_iter()
                .find(|r| r.uid == uid)
                .filter(|r| !r.unlabelled_branch)
                .map(|r| r.runbooks)
                .unwrap_or_default();
            if named.is_empty() {
                wrong.push("lacks runbook".to_string());
            }
            let owner = uid.strip_suffix(MISSING_SUFFIX).unwrap_or(&uid).to_string();
            for runbook in named {
                let owners = runbooks.entry(runbook).or_default();
                if !owners.contains(&owner) {
                    owners.push(owner.clone());
                }
            }
            let ping = [ALERT_PATH_CONTACT, CONCIERGE_CONTACT]
                .contains(&said(&rule["notification_settings"]["receiver"]).as_str());
            let liveness = said(&rule["labels"][LIVENESS_LABEL]) == "true";
            let (no_data, error) = (said(&rule["noDataState"]), said(&rule["execErrState"]));
            if ping && (no_data != "OK" || error != "OK") {
                wrong
                    .push("is a ping rule and must read noDataState and execErrState as OK".into());
            }
            if liveness && no_data != "Alerting" {
                wrong.push("is a liveness rule and must have noDataState: Alerting".into());
            }
            if liveness
                && no_data == "Alerting"
                && held_seconds(&said(&rule["for"])).is_none_or(|s| s < LIVENESS_MIN_FOR_S)
            {
                wrong.push(
                    "is a liveness rule whose missing-data page has no bound: its for must be at least 5m, \
                     the producer's restart and first pass"
                        .into(),
                );
            }
            if (ping || liveness) && error == "KeepLast" {
                wrong.push("must not have execErrState: KeepLast".into());
            }
            if uid == STORE_RULE && error != "Alerting" {
                wrong.push("must have execErrState: Alerting".into());
            }
            if uid != STORE_RULE && !ping && error != "OK" {
                wrong.push("must have execErrState: OK, so a store outage is one alarm".into());
            }
            if !wrong.is_empty() {
                faults.push(format!("{uid} ({file}): {}", wrong.join(", ")));
            }
            uids.push(uid);
        }
    }
    if !uids.iter().any(|u| u == STORE_RULE) {
        faults.push(format!("no rule {STORE_RULE}"));
    }
    for (runbook, rules) in runbooks.iter().filter(|(_, r)| r.len() > 1) {
        faults.push(format!(
            "runbook {runbook} is named by {}",
            rules.join(" and ")
        ));
    }
    (uids, faults)
}

fn alerting_files() -> Vec<(String, String)> {
    let mut files: Vec<(String, String)> = std::fs::read_dir(alerting_dir())
        .unwrap()
        .map(|e| e.unwrap().path())
        .map(|p| {
            let name = p.file_name().unwrap().to_string_lossy().into_owned();
            (name, std::fs::read_to_string(p).unwrap())
        })
        .collect();
    files.sort();
    files
}

#[test_id(tucrtg0)]
#[test]
fn every_provisioned_rule_states_every_field_of_the_rule_format() {
    let (uids, faults) = format_faults(&alerting_files());
    let read = |uid: &str| uids.iter().any(|u| u == uid);
    assert!(read(ALERT_PATH_RULE), "the rules were not found: {uids:?}");
    assert!(faults.is_empty(), "{}", faults.join("\n"));
    for uid in [
        "spira-forge-calls-without-a-cause",
        "spira-forge-delivery-over-bound",
        "spira-gate-unit-test-recompiled",
        "spira-restart-downtime-over-bound",
        "spira-restart-downtime-without-bound",
        ALERT_PATH_RULE,
        CONCIERGE_RULE,
    ] {
        assert!(read(uid), "{uid} was not read: {uids:?}");
    }
}

#[test_id(tpnqiyg)]
#[test]
fn the_rule_format_check_reports_each_planted_fault() {
    let rule = |uid: &str, edit: &[(&str, &str)]| {
        let mut body = format!(
            "      - uid: {uid}\n        title: t\n        condition: C\n        for: 0s\n        \
             noDataState: OK\n        execErrState: OK\n        \
             data: [{{ refId: A, model: {{ expr: up }} }}, {{ refId: C }}]\n        \
             annotations: {{ summary: s, runbook: alarm-{uid} }}\n"
        );
        for (from, to) in edit {
            assert!(body.contains(from), "{from}: {body}");
            body = body.replace(from, to);
        }
        body
    };
    let store = rule(
        STORE_RULE,
        &[("execErrState: OK", "execErrState: Alerting")],
    );
    let found = |rules: &[String]| {
        let file = format!("groups:\n  - rules:\n{}{store}", rules.concat());
        format_faults(&[("planted.yaml".to_string(), file)]).1
    };
    assert_eq!(found(&[rule("whole", &[])]), Vec::<String>::new());
    assert_eq!(
        found(&[rule("a", &[("noDataState: OK", "noDataState:")])]),
        ["a (planted.yaml): lacks noDataState"]
    );
    assert_eq!(
        found(&[rule(
            "b",
            &[(
                "for: 0s",
                "for: 0s\n        labels: { spira_liveness: \"true\" }"
            )]
        )]),
        ["b (planted.yaml): is a liveness rule and must have noDataState: Alerting"]
    );
    assert_eq!(
        found(&[rule(
            "h",
            &[
                ("for: 0s", "for: 0s\n        labels: { spira_liveness: \"true\" }"),
                ("noDataState: OK", "noDataState: Alerting")
            ]
        )]),
        ["h (planted.yaml): is a liveness rule whose missing-data page has no bound: its for must be at \
          least 5m, the producer's restart and first pass"]
    );
    assert_eq!(
        found(&[rule(
            "j",
            &[
                ("for: 0s", "for: 1m\n        labels: { spira_liveness: \"true\" }"),
                ("noDataState: OK", "noDataState: Alerting")
            ]
        )]),
        ["j (planted.yaml): is a liveness rule whose missing-data page has no bound: its for must be at \
          least 5m, the producer's restart and first pass"]
    );
    assert_eq!(
        found(&[rule(
            "i",
            &[
                (
                    "for: 0s",
                    "for: 5m\n        labels: { spira_liveness: \"true\" }"
                ),
                ("noDataState: OK", "noDataState: Alerting")
            ]
        )]),
        Vec::<String>::new()
    );
    let ping = format!("        notification_settings: {{ receiver: {ALERT_PATH_CONTACT} }}\n");
    let pinging = rule("c", &[("execErrState: OK", "execErrState: KeepLast")]) + &ping;
    assert_eq!(
        found(&[pinging]),
        [
            "c (planted.yaml): is a ping rule and must read noDataState and execErrState as OK, \
          must not have execErrState: KeepLast"
        ]
    );
    assert_eq!(
        found(&[rule("d", &[]), rule("e", &[("alarm-e", "alarm-d")])]),
        ["runbook alarm-d is named by d and e"]
    );
    assert_eq!(
        found(&[rule("f", &[("execErrState: OK", "execErrState: Error")])]),
        ["f (planted.yaml): must have execErrState: OK, so a store outage is one alarm"]
    );
    let without = format!("groups:\n  - rules:\n{}", rule("g", &[]));
    assert_eq!(
        format_faults(&[("planted.yaml".to_string(), without)]).1,
        [format!("no rule {STORE_RULE}")]
    );
    let silent = format!("groups:\n  - rules:\n{}", rule(STORE_RULE, &[]));
    assert_eq!(
        format_faults(&[("planted.yaml".to_string(), silent)]).1,
        [format!(
            "{STORE_RULE} (planted.yaml): must have execErrState: Alerting"
        )]
    );
}

#[test_id(tdyrur1)]
#[test]
fn every_provisioned_rule_routes_to_the_contact_point_that_publishes_to_the_bus() {
    let contacts = contact_points();
    assert_eq!(contacts.len(), 5, "{contacts:?}");
    let bus = contact(&contacts, BUS_CONTACT);
    assert!(bus.contains("url: $__env{SPIRA_ALARM_URL}"), "{bus}");
    assert!(
        bus.contains("authorization_credentials: $__file{/run/alarm-token}"),
        "{bus}"
    );

    let settings = |name| {
        let block = contact(&contacts, name);
        block[block.find("settings:").unwrap()..].trim_end()
    };
    assert_eq!(settings(CLEARED_CONTACT), settings(BUS_CONTACT));

    let mut bus_uids = Vec::new();
    let mut pinging = Vec::new();
    for (uid, rule) in provisioned_rules() {
        let receivers: Vec<String> = deliveries(&rule).into_iter().map(|r| r.receiver).collect();
        if receivers.iter().any(|r| r == BUS_CONTACT) {
            assert_eq!(text(&rule["labels"]["spira_rule"]), uid, "{uid}");
            assert!(
                receivers == [BUS_CONTACT, ESCALATION_CONTACT]
                    || receivers == [BUS_CONTACT, CLEARED_CONTACT, ESCALATION_CONTACT],
                "{uid}: {receivers:?}"
            );
            bus_uids.push(uid);
        } else {
            pinging.push((uid, receivers));
        }
    }
    let mut expected: Vec<&str> = declared().map(|r| r.uid).collect();
    expected.sort_unstable();
    assert_eq!(bus_uids, expected);
    assert_eq!(
        pinging,
        [
            (
                ALERT_PATH_RULE.to_string(),
                vec![ALERT_PATH_CONTACT.to_string()]
            ),
            (
                CONCIERGE_RULE.to_string(),
                vec![CONCIERGE_CONTACT.to_string()]
            ),
        ]
    );
}

#[test_id(tsrg3dv)]
#[test]
fn every_alarm_reaches_the_bus_as_before_and_the_operator_after_its_escalation_time() {
    let route = |receiver: &str, by: &[&str], wait: &str, repeat: &str| Route {
        receiver: receiver.into(),
        group_by: by.iter().map(|s| s.to_string()).collect(),
        group_wait: wait.into(),
        group_interval: "5m".into(),
        repeat_interval: repeat.into(),
    };
    // Grafana always groups by folder and rule title besides what a rule asks for.
    let by = |more: &[&'static str]| [&["grafana_folder", "alertname"][..], more].concat();
    let rules = provisioned_rules();
    for (uid, rule) in &rules {
        let after = text(&rule["labels"][ESCALATE_AFTER]);
        if [ALERT_PATH_RULE, CONCIERGE_RULE].contains(&uid.as_str()) {
            assert_eq!(after, "", "{uid}");
            assert!(
                deliveries(rule)
                    .iter()
                    .all(|r| r.receiver != BUS_CONTACT && r.receiver != ESCALATION_CONTACT),
                "{uid}"
            );
            continue;
        }
        assert!(!after.is_empty(), "{uid} carries no {ESCALATE_AFTER}");
        let sent = deliveries(rule);
        // One group per label set, so each waits its own time and is posted once.
        let escalation = route(ESCALATION_CONTACT, &["..."], &after, "8760h");
        assert_eq!(sent.last(), Some(&escalation), "{uid}");
        assert_eq!(sent[0].receiver, BUS_CONTACT, "{uid}");
        // The log entry that carries a resolution past a silence lives twice the repeat.
        let kept: Vec<&Route> = sent
            .iter()
            .filter(|r| r.receiver != ESCALATION_CONTACT && r.repeat_interval == "8760h")
            .collect();
        assert_eq!(kept.len(), 1, "{uid}: {sent:?}");
        let extra = usize::from(sent[0].repeat_interval != "8760h");
        assert_eq!(sent.len(), 2 + extra, "{uid}: {sent:?}");
        if extra == 1 {
            assert_eq!(sent[1].receiver, CLEARED_CONTACT, "{uid}");
            assert_eq!(sent[1].group_by, sent[0].group_by, "{uid}");
        }
    }
    for r in declared() {
        assert_eq!(
            deliveries(&rules[r.uid])[0],
            route(BUS_CONTACT, &by(r.group_by), "30s", r.repeat),
            "{}",
            r.uid
        );
        assert_eq!(
            text(&rules[r.uid]["labels"][ESCALATE_AFTER]),
            "1h",
            "{}",
            r.uid
        );
    }

    let contacts = list(&provisioned("contact-points.yaml")["contactPoints"]);
    let escalation = contacts
        .iter()
        .find(|c| text(&c["name"]) == ESCALATION_CONTACT)
        .expect("the escalation contact point");
    let receivers = list(&escalation["receivers"]);
    assert_eq!(receivers.len(), 1);
    // A post to the address pages, so a resolved notification must never be one.
    assert_eq!(receivers[0]["disableResolveMessage"].as_bool(), Some(true));
    assert_eq!(
        text(&receivers[0]["settings"]["url"]),
        format!("$__env{{{ESCALATION_KEY}}}")
    );
}

/// What a runbook rule lacks of what its responder needs, given the rules the policy tree pages.
fn responder_faults(uid: &str, rule: &serde_yaml::Value, paged: &[String]) -> Vec<String> {
    let mut wrong = Vec::new();
    for field in ["summary", "runbook"] {
        if text(&rule["annotations"][field]).is_empty() {
            wrong.push(format!("{uid}: lacks {field}"));
        }
    }
    if text(&rule["for"]).is_empty() {
        wrong.push(format!("{uid}: lacks for"));
    }
    let no_data = match text(&rule["labels"][LIVENESS_LABEL]).as_str() {
        "true" => "Alerting",
        _ => "OK",
    };
    if text(&rule["noDataState"]) != no_data {
        wrong.push(format!("{uid}: must have noDataState: {no_data}"));
    }
    if text(&rule["labels"][ESCALATE_AFTER]) != "1h" {
        wrong.push(format!("{uid}: must have {ESCALATE_AFTER}: 1h"));
    }
    if !paged.iter().any(|p| p == uid) {
        wrong.push(format!("{uid}: no page route: {paged:?}"));
    }
    wrong
}

#[test_id(tgilo4e)]
#[test]
fn every_runbook_rule_states_what_a_responder_needs_and_has_a_page_route() {
    let rules = provisioned_rules();
    let root = list(&provisioned("policies.yaml")["policies"])[0].clone();
    let paged: Vec<String> = list(&root["routes"])
        .iter()
        .filter(|r| text(&r["receiver"]) == BUS_CONTACT)
        .flat_map(|r| list(&r["object_matchers"]))
        .map(|m| list(&m).iter().map(text).collect::<Vec<_>>())
        .filter(|m| m[..2] == ["spira_rule", "="])
        .map(|m| m[2].clone())
        .collect();
    for uid in declared().filter(|r| r.runbook).map(|r| r.uid) {
        let rule = rules.get(uid).unwrap_or_else(|| panic!("no rule {uid}"));
        assert_eq!(responder_faults(uid, rule, &paged), Vec::<String>::new());
    }
}

#[test_id(tt8hid0)]
#[test]
fn a_responder_check_wants_alerting_on_no_data_from_a_liveness_rule_alone() {
    let paged = vec!["r".to_string()];
    let faults = |labels: &str, no_data: &str| {
        let yaml = format!(
            "for: 0s\nnoDataState: {no_data}\n\
             labels: {{ {ESCALATE_AFTER}: 1h{labels} }}\n\
             annotations: {{ summary: s, runbook: b }}\n"
        );
        responder_faults("r", &serde_yaml::from_str(&yaml).unwrap(), &paged)
    };
    let liveness = format!(", {LIVENESS_LABEL}: \"true\"");
    assert_eq!(faults(&liveness, "Alerting"), Vec::<String>::new());
    assert_eq!(faults("", "OK"), Vec::<String>::new());
    assert_eq!(faults("", "Alerting"), ["r: must have noDataState: OK"]);
    assert_eq!(
        faults(&liveness, "OK"),
        ["r: must have noDataState: Alerting"]
    );
}

#[test_id(t95dvcx)]
#[test]
fn the_mostly_over_limit_summary_states_the_share_and_names_the_task() {
    let rules = provisioned_rules();
    let summary = text(&rules["spira-lc-requests-mostly-over-limit"]["annotations"]["summary"]);
    for needed in [
        "{{ humanizePercentage $values.A.Value }}",
        "{{ $labels.task }}",
    ] {
        assert!(summary.contains(needed), "{needed}: {summary}");
    }
}

#[test_id(tfo43a9)]
#[test]
fn the_outside_monitor_checks_ping_only_while_their_reading_is_good() {
    let rules = provisioned_rules();
    let rule = |uid: &str| rules.get(uid).unwrap_or_else(|| panic!("no rule {uid}"));
    let alert_path = rule(ALERT_PATH_RULE);
    let concierge = rule(CONCIERGE_RULE);

    let groups = list(&provisioned("outside-monitor.yaml")["groups"]);
    assert_eq!(groups.len(), 1, "{groups:?}");
    assert_eq!(text(&groups[0]["interval"]), "5m");

    for (r, contact_name) in [
        (alert_path, ALERT_PATH_CONTACT),
        (concierge, CONCIERGE_CONTACT),
    ] {
        let settings = &r["notification_settings"];
        assert_eq!(text(&settings["receiver"]), contact_name, "{r:?}");
        assert_eq!(text(&r["data"][0]["datasourceUid"]), "spira-vm", "{r:?}");
        assert_eq!(text(&r["noDataState"]), "OK", "{r:?}");
        assert_eq!(text(&r["execErrState"]), "OK", "{r:?}");
        // A repeat shorter than the group's interval sends at every flush.
        assert_eq!(text(&settings["group_interval"]), "5m", "{r:?}");
        assert_eq!(text(&settings["repeat_interval"]), "1m", "{r:?}");
        let evaluator = &r["data"][1]["model"]["conditions"][0]["evaluator"];
        assert_eq!(text(&evaluator["type"]), "gt", "{r:?}");
        assert_eq!(evaluator["params"][0].as_i64(), Some(0), "{r:?}");
        assert!(r["labels"].is_null(), "{r:?}");
    }

    let expression = |r: &serde_yaml::Value| text(&r["data"][0]["model"]["expr"]);
    assert_eq!(expression(alert_path), "vector(1)");

    let expr = expression(concierge);
    // The names spira-sub pushes: a rename there must turn this red, not silence the check.
    let read = |series: &str| {
        format!(
            "last_over_time({series}{{subscriber=\"{}\"}}[3m])",
            spira_sub::cli::DEFAULT_NAME
        )
    };
    let acking = read(spira_sub::run::ACKING_READER);
    let oldest = read(spira_sub::run::OLDEST_UNACKED_SENT);
    assert_eq!(
        expr,
        format!(
            "count({acking} == 1 and on (subscriber) ({oldest} == 0 or (time() - {oldest}) < 900)) or vector(0)"
        )
    );

    let contacts = contact_points();
    for name in [ALERT_PATH_CONTACT, CONCIERGE_CONTACT] {
        let c = contact(&contacts, name);
        assert_eq!(field(c, "disableResolveMessage:"), "true", "{c}");
        assert_eq!(field(c, "httpMethod:"), "POST", "{c}");
        assert_eq!(c.matches("type: ").count(), 1, "{c}");
    }
}

const KNOWN_SERIES: &str = "spira_gh_api_calls";
const KNOWN_EMITTER: &str = "forge/src/spend.rs";
const PLANTED_SERIES: &str = "spira_planted_series_nothing_emits";

/// Where the series the rules read are emitted: each rule file names its own. The gate selects this
/// crate for a change to a path its sources are seen to read, so each is a literal in its file.
fn emitter_reads() -> Vec<std::path::PathBuf> {
    let mut dirs: Vec<_> = crate::alert_drill::rules::ALL
        .iter()
        .flat_map(|c| (c.emitters)())
        .collect();
    dirs.sort();
    dirs.dedup();
    dirs
}

/// Every string literal of program code, with the files that hold it.
fn program_literals(
    root: &std::path::Path,
) -> std::collections::BTreeMap<String, std::collections::BTreeSet<String>> {
    use spira_lint::{lex, rust_test};

    let manifest: toml::Table = std::fs::read_to_string(root.join("Cargo.toml"))
        .unwrap()
        .parse()
        .unwrap();
    let mut dirs = workspace_members::disk_members(root, &manifest).unwrap();
    dirs.retain(|d| !["testkit", "sim", "spira/sim"].contains(&d.as_str()));
    dirs.push("spira".to_string());
    let mut paths = std::collections::BTreeSet::new();
    let mut left = dirs.clone();
    while let Some(dir) = left.pop() {
        for e in std::fs::read_dir(root.join(&dir)).unwrap() {
            let e = e.unwrap();
            let path = format!("{dir}/{}", e.file_name().to_str().unwrap());
            if ["spira/sim", "spira/testlib"].contains(&path.as_str()) {
                continue;
            }
            match e.file_type().unwrap() {
                t if t.is_dir() => left.push(path),
                t if t.is_file() => {
                    paths.insert(path);
                }
                _ => {}
            }
        }
    }

    let tree = spira_lint::Tree::from_paths(root, paths, Vec::<String>::new());
    let rust: Vec<_> = tree
        .entries
        .iter()
        .filter(|e| e.path.ends_with(".rs"))
        .map(|e| (e, rust_test::shape(tree.content(e).unwrap())))
        .collect();
    let whole_tests = rust_test::whole_test_files(&tree, &rust);

    let mut out = std::collections::BTreeMap::<String, std::collections::BTreeSet<String>>::new();
    let mut add = |literal: &str, path: &str| {
        out.entry(literal.to_string())
            .or_default()
            .insert(path.to_string());
    };
    for (e, shape) in &rust {
        if whole_tests.contains(&e.path) {
            continue;
        }
        let classified = lex::rust::classify(tree.content(e).unwrap());
        let literal = |i: usize| classified.class[i] == lex::rust::Class::Literal;
        let mut i = 0;
        while i < classified.src.len() {
            let end = (i..classified.src.len())
                .find(|&j| !literal(j))
                .unwrap_or(classified.src.len());
            if end > i && !shape.covers(i) {
                let run = String::from_utf8_lossy(&classified.src[i..end]);
                if let (Some(a), Some(z)) = (run.find('"'), run.rfind('"')) {
                    if a < z {
                        add(&run[a + 1..z], &e.path);
                    }
                }
            }
            i = end + 1;
        }
    }
    for e in &tree.entries {
        let content = tree.content(e).unwrap_or_default();
        if e.path.starts_with("spira/") && (e.path.ends_with(".sh") || content.starts_with(b"#!")) {
            for word in lex::shell::parse(content).iter().flat_map(|c| &c.words) {
                add(&word.unquoted(), &e.path);
            }
        }
    }
    out
}

fn name_pattern() -> regex::Regex {
    regex::Regex::new(r#"__name__\s*=~\s*"[^"]*spira_"#).unwrap()
}

/// The `spira_` metric names a PromQL query reads: no label name and no label value.
fn series_read(expr: &str) -> std::collections::BTreeSet<String> {
    let find = |pattern: &str, text: &str| -> Vec<String> {
        regex::Regex::new(pattern)
            .unwrap()
            .captures_iter(text)
            .map(|c| c[c.len() - 1].to_string())
            .collect()
    };
    let by_name = find(r#"__name__\s*=\s*"(spira_[A-Za-z0-9_]+)""#, expr);
    let bare = regex::Regex::new(concat!(
        r#""(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'|`[^`]*`"#,
        r"|\b(?:by|without|on|ignoring|group_left|group_right)\s*\([^)]*\)",
    ))
    .unwrap()
    .replace_all(expr, " ");
    let bare = regex::Regex::new(r"\{[^}]*\}")
        .unwrap()
        .replace_all(&bare, " ");
    find(r"\bspira_[A-Za-z0-9_]+", &bare)
        .into_iter()
        .chain(by_name)
        .collect()
}

/// The files that emit `series`, under its own name or the instrument's name before the store
/// added an OTLP suffix.
fn emitters(
    literals: &std::collections::BTreeMap<String, std::collections::BTreeSet<String>>,
    series: &str,
) -> std::collections::BTreeSet<String> {
    ["", "_total", "_bucket", "_count", "_sum"]
        .iter()
        .filter_map(|suffix| series.strip_suffix(suffix))
        .filter_map(|name| literals.get(name))
        .flatten()
        .cloned()
        .collect()
}

fn exprs(v: &serde_yaml::Value, out: &mut Vec<String>) {
    match v {
        serde_yaml::Value::Mapping(m) => {
            for (k, v) in m {
                match (k.as_str(), v.as_str()) {
                    (Some("expr"), Some(expr)) => out.push(expr.to_string()),
                    _ => exprs(v, out),
                }
            }
        }
        serde_yaml::Value::Sequence(s) => s.iter().for_each(|v| exprs(v, out)),
        _ => {}
    }
}

/// Each `uid: series` a rule reads that nothing emits, or whose emitter the gate would not
/// bring this test to.
fn unbacked(
    rules: &std::collections::BTreeMap<String, serde_yaml::Value>,
    literals: &std::collections::BTreeMap<String, std::collections::BTreeSet<String>>,
    gate_reads: &source_reads::Reads,
) -> Vec<String> {
    let mut red = Vec::new();
    for (uid, rule) in rules {
        let mut queries = Vec::new();
        exprs(rule, &mut queries);
        if queries.is_empty() {
            red.push(format!("{uid}: no expr was read"));
        }
        for query in &queries {
            if name_pattern().is_match(query) {
                red.push(format!(
                    "{uid}: a __name__ pattern over spira_ cannot be judged, name each series: {query}"
                ));
            }
        }
        let series: std::collections::BTreeSet<String> =
            queries.iter().flat_map(|q| series_read(q)).collect();
        for name in series {
            let files = emitters(literals, &name);
            if files.is_empty() {
                red.push(format!("{uid}: {name} is emitted by no program code"));
            }
            for file in files {
                if !gate_reads.readers_of(&file).contains(&"install") {
                    red.push(format!(
                        "{uid}: {name} is emitted by {file}: add its directory (under spira/, the file) to emitter_reads()"
                    ));
                }
            }
        }
    }
    red
}

/// The paths the gate sees this crate's sources read.
fn install_reads(root: &std::path::Path) -> source_reads::Reads {
    let install = source_reads::Crate {
        name: "install".into(),
        dir: "install".into(),
    };
    source_reads::Reads::scan(root, &[install])
}

#[test_id(thzi0cw)]
#[test]
fn a_dashboard_shows_the_io_pressure_beside_the_running_work_over_one_time_range() {
    let dir = testkit::manifest_dir().join("../spira/metrics/grafana/dashboards");
    let shown = std::fs::read_dir(dir).unwrap().any(|entry| {
        let text = std::fs::read_to_string(entry.unwrap().path()).unwrap();
        let dash: serde_json::Value = serde_json::from_str(&text).unwrap();
        let panels = dash["panels"].as_array().cloned().unwrap_or_default();
        // A panel with its own `timeFrom` or `timeShift` leaves the dashboard's range.
        let queries = |series: &str| {
            panels.iter().any(|p| {
                p["timeFrom"].is_null()
                    && p["timeShift"].is_null()
                    && p["targets"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .any(|t| t["expr"].as_str().is_some_and(|e| e.contains(series)))
            })
        };
        queries("spira_host_io_full_avg60") && queries("spira_work_running")
    });
    assert!(
        shown,
        "no dashboard shows the pressure beside the running work"
    );
}

#[test_id(tzo0trt)]
#[test]
fn every_series_a_provisioned_alert_rule_reads_is_emitted_by_program_code() {
    let root = testkit::manifest_dir().join("..");
    let literals = program_literals(&root);
    assert!(
        emitters(&literals, KNOWN_SERIES).contains(KNOWN_EMITTER),
        "positive control: {KNOWN_SERIES} in {KNOWN_EMITTER} was not seen under {}",
        root.display()
    );
    let gate_reads = install_reads(&root);
    assert!(emitter_reads().iter().all(|d| d.exists()));

    let rules = provisioned_rules();
    assert!(rules.contains_key("spira-forge-calls-without-a-cause"));
    let red = unbacked(&rules, &literals, &gate_reads);
    assert!(red.is_empty(), "{}", red.join("\n"));
}

#[test_id(t1gno6z)]
#[test]
fn only_a_literal_of_program_code_or_a_word_of_a_script_counts_as_an_emitter() {
    let tree = testkit::TempDir::new("series-emitters");
    let write = |path: &str, text: &str| {
        let path = tree.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    write("Cargo.toml", "[workspace]\nmembers = [\"a\"]\n");
    write("a/Cargo.toml", "");
    write(
        "a/src/lib.rs",
        "// \"spira_in_comment\"\nconst A: &str = \"spira_in_code\";\n\
         #[cfg(test)]\nmod t {\n    const B: &str = \"spira_in_test_region\";\n}\n",
    );
    write("a/tests/t.rs", "const C: &str = \"spira_in_test_file\";\n");
    write(
        "spira/x.sh",
        "# spira_in_shell_comment\npush spira_in_sh 1\n",
    );
    write("spira/hook", "#!/bin/sh\npush 'spira_in_shebang' 1\n");
    write("spira/testlib/f.sh", "push spira_in_testlib 1\n");
    write("spira/notes.md", "spira_in_doc\n");
    let literals = program_literals(tree.path());

    for (name, file) in [
        ("spira_in_code", "a/src/lib.rs"),
        ("spira_in_code_total", "a/src/lib.rs"),
        ("spira_in_sh", "spira/x.sh"),
        ("spira_in_shebang", "spira/hook"),
    ] {
        assert_eq!(
            emitters(&literals, name),
            [file.to_string()].into(),
            "{name}"
        );
    }
    for name in [
        "spira_in_comment",
        "spira_in_test_region",
        "spira_in_test_file",
        "spira_in_shell_comment",
        "spira_in_testlib",
        "spira_in_doc",
    ] {
        assert!(emitters(&literals, name).is_empty(), "{name}");
    }
}

#[test_id(tq25k8h)]
#[test]
fn the_series_check_reports_every_rule_it_cannot_back_in_one_red() {
    let root = testkit::manifest_dir().join("..");
    let gate_reads = install_reads(&root);
    let literals = [(
        "spira_unread".to_string(),
        ["unread/src/a.rs".to_string()].into(),
    )]
    .into();
    let rule = |expr: &str| -> serde_yaml::Value {
        serde_yaml::from_str(&format!("data: [{{model: {{expr: '{expr}'}}}}]")).unwrap()
    };
    let by_pattern = "{__name__=~\"spira_.*\"}";
    let rules = [
        ("a-empty".to_string(), serde_yaml::Value::Null),
        (
            "b-planted".to_string(),
            rule(&format!(
                "sum by (spira_label) ({PLANTED_SERIES}{{a=\"spira_value\"}})"
            )),
        ),
        ("c-pattern".to_string(), rule(by_pattern)),
        ("d-unread".to_string(), rule("{__name__=\"spira_unread\"}")),
    ]
    .into();

    assert_eq!(
        unbacked(&rules, &literals, &gate_reads),
        [
            "a-empty: no expr was read".to_string(),
            format!("b-planted: {PLANTED_SERIES} is emitted by no program code"),
            format!("c-pattern: a __name__ pattern over spira_ cannot be judged, name each series: {by_pattern}"),
            "d-unread: spira_unread is emitted by unread/src/a.rs: add its directory (under spira/, the file) to emitter_reads()".to_string(),
        ]
    );
}
