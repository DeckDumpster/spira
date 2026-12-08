//! The shell script is the subject (the binary-spira-spawning exception): `metrics-stack.sh` runs
//! under `bash` beside an empty `conf.sh` and the real `metrics/stack.env`, with a stub `podman`
//! that records its arguments.
// covers: systemd/spira-metrics-vm.service systemd/spira-metrics-logs.service systemd/spira-metrics-collector.service systemd/spira-metrics-grafana.service
#[macro_use]
extern crate spira_test_id;
use std::fs;
use std::process::Command;

const STUB_PODMAN: &str = "#!/bin/bash\nprintf '%s ' \"$@\" >> \"$PODMAN_LOG.all\"; echo >> \"$PODMAN_LOG.all\"\nwhile [ \"${1:0:2}\" = -- ]; do shift 2; done\nif [ \"$1\" = inspect ]; then echo 4242; exit 0; fi\n[ \"$1\" = run ] || exit 0\nprintf '%s\\n' \"$@\" > \"$PODMAN_LOG\"\nwhile IFS= read -r l; do echo \"service-prints $l\" >> \"$EVENTS\"; echo \"$l\"; done <<< \"$PODMAN_OUT\"\n";
const READY_LINES: &str = "starting server at http://127.0.0.1:8428/\nstarted server at http://0.0.0.0:9428/\nEverything is ready. Begin running and processing data.\nlogger=http.server msg=\"HTTP Server Listen\"";

fn root() -> std::path::PathBuf {
    spira_config::resolve::checkout_root_for_process().unwrap()
}

fn unit(name: &str) -> String {
    fs::read_to_string(root().join("systemd").join(name)).unwrap()
}

fn unit_args(name: &str) -> Vec<String> {
    let text = unit(name);
    let line = text.lines().find(|l| l.starts_with("ExecStart=")).unwrap();
    let rest = line.split("metrics-stack.sh").nth(1).unwrap();
    rest.split_whitespace().map(String::from).collect()
}

fn dirs() -> (testkit::TempDir, String, String) {
    let t = testkit::TempDir::new("metrics-stack-dirs");
    let data = t.path().join("data").display().to_string();
    let xdg = t.path().join("xdg").display().to_string();
    (t, data, xdg)
}

fn store_flags_for(data: &str, xdg: &str) -> String {
    format!("--root {data}/podman --runroot {xdg}/spira-metrics-podman")
}

fn podman_run_with(args: &[String], flush: Option<&str>) -> Option<Vec<String>> {
    let (_t, _, xdg) = dirs();
    let t = testkit::TempDir::new("metrics-stack-data");
    podman_run_in(args, flush, &t.path().display().to_string(), Some(&xdg)).0
}

const STUB_NOTIFY: &str = "#!/bin/bash\necho \"ready-to-systemd $*\" >> \"$EVENTS\"\n";

fn podman_run_in(
    args: &[String],
    flush: Option<&str>,
    data: &str,
    xdg: Option<&str>,
) -> (Option<Vec<String>>, Vec<String>) {
    let (run, all, _, _) = podman_run_events(args, flush, data, xdg, READY_LINES);
    (run, all)
}

fn podman_run_events(
    args: &[String],
    flush: Option<&str>,
    data: &str,
    xdg: Option<&str>,
    service_output: &str,
) -> (Option<Vec<String>>, Vec<String>, Vec<String>, Option<i32>) {
    let t = testkit::TempDir::new("metrics-stack");
    let d = t.path();
    fs::create_dir_all(d.join("bin")).unwrap();
    fs::create_dir_all(d.join("metrics")).unwrap();
    fs::write(d.join("conf.sh"), "").unwrap();
    fs::write(
        d.join("metrics-stack.sh"),
        fs::read_to_string(root().join("spira/metrics-stack.sh")).unwrap(),
    )
    .unwrap();
    fs::write(
        d.join("metrics/stack.env"),
        fs::read_to_string(root().join("spira/metrics/stack.env")).unwrap(),
    )
    .unwrap();
    testkit::write_exe(d.join("bin/podman"), STUB_PODMAN);
    testkit::write_exe(d.join("bin/systemd-notify"), STUB_NOTIFY);
    let path = format!(
        "{}:{}",
        d.join("bin").display(),
        std::env::var("PATH").unwrap()
    );
    let log = d.join("podman.log");
    let mut cmd = Command::new("bash");
    cmd.arg(d.join("metrics-stack.sh")).args(args).env_clear();
    if let Some(m) = flush {
        cmd.env("SPIRA_METRICS_FLUSH_MINUTES", m);
    }
    if let Some(x) = xdg {
        cmd.env("XDG_RUNTIME_DIR", x);
    }
    let out = cmd
        .env("PATH", path)
        .env("HOME", d.join("home"))
        .env("PODMAN_LOG", &log)
        .env("EVENTS", d.join("events.log"))
        .env("PODMAN_OUT", service_output)
        .env("SPIRA_METRICS_DATA", data)
        .env("SPIRA_OTEL_KEEP_DAYS", "9")
        .env("SPIRA_RUN", d.join("run"))
        .env("SPIRA_METRICS_GRAFANA_ADDR", "127.0.0.1:3000")
        .output()
        .unwrap();
    let all: Vec<String> = fs::read_to_string(d.join("podman.log.all"))
        .unwrap_or_default()
        .lines()
        .map(String::from)
        .collect();
    if out.status.code() == Some(2) {
        let err = String::from_utf8_lossy(&out.stderr);
        let named = if xdg.is_some_and(|x| x.starts_with('/')) {
            "SPIRA_METRICS_FLUSH_MINUTES"
        } else {
            "XDG_RUNTIME_DIR"
        };
        assert!(err.contains(named), "{args:?}: {err}");
        assert!(!log.exists(), "podman ran: {args:?}");
        return (None, all, Vec::new(), out.status.code());
    }
    let events = fs::read_to_string(d.join("events.log"))
        .unwrap_or_default()
        .lines()
        .map(String::from)
        .collect();
    (
        Some(
            fs::read_to_string(log)
                .unwrap()
                .lines()
                .map(String::from)
                .collect(),
        ),
        all,
        events,
        out.status.code(),
    )
}

fn has(run: &[String], flag: &str) -> bool {
    run.iter().any(|a| a.starts_with(flag))
}

fn assert_store(unit_name: &str, image: &str) {
    assert_store_at(unit_name, image, "60");
    assert_store_at(unit_name, image, "7");
}

fn assert_store_at(unit_name: &str, image: &str, minutes: &str) {
    let flush = format!("-inmemoryDataFlushInterval={minutes}m");
    let run = podman_run_with(&unit_args(unit_name), Some(minutes)).expect("podman run");
    let at = |s: &str| {
        run.iter()
            .position(|a| a == s || a.starts_with(s))
            .unwrap_or_else(|| panic!("{s} missing: {run:?}"))
    };
    let img = run.iter().position(|a| a.contains(image)).unwrap();
    assert!(at(&flush) > img, "{run:?}");
    for f in ["-storageDataPath=", "-retentionPeriod=", "-httpListenAddr="] {
        assert!(has(&run, f), "{f} missing: {run:?}");
    }
}

#[test_id(tyyalxu)]
#[test]
fn the_metrics_unit_passes_the_configured_flush_flag_after_the_image_with_its_other_flags() {
    assert_store("spira-metrics-vm.service", "victoria-metrics");
}

#[test_id(t5aud14)]
#[test]
fn the_logs_unit_passes_the_configured_flush_flag_after_the_image_with_its_other_flags() {
    assert_store("spira-metrics-logs.service", "victoria-logs");
}

#[test_id(tail4w2)]
#[test]
fn each_store_unit_comment_states_the_loss_as_twice_the_flush_key() {
    for (n, what) in [
        ("spira-metrics-vm.service", "metrics"),
        ("spira-metrics-logs.service", "logs"),
    ] {
        let want = format!("loses up to twice SPIRA_METRICS_FLUSH_MINUTES of {what}.");
        assert!(
            unit(n)
                .lines()
                .any(|l| l.starts_with('#') && l.contains(&want)),
            "{n}"
        );
    }
}

#[test_id(tuwvpiv)]
#[test]
fn the_collector_gets_no_flush_flag() {
    let run = podman_run_with(&["collector".to_string()], None).expect("podman run");
    assert!(run.iter().any(|a| a == "otel-collector"), "{run:?}");
    assert!(!has(&run, "-inmemoryDataFlushInterval"), "{run:?}");
}

#[test_id(t2fjda4)]
#[test]
fn each_store_unit_stops_with_one_sigterm_and_hides_no_exit_status() {
    for n in ["spira-metrics-vm.service", "spira-metrics-logs.service"] {
        let service = service_lines(n);
        assert!(
            service.iter().any(|l| l == "KillMode=mixed"),
            "{n}: KillMode=mixed missing"
        );
        assert!(
            service.iter().any(|l| l == "TimeoutStopSec=90"),
            "{n}: TimeoutStopSec=90 missing"
        );
        assert!(
            !service.iter().any(|l| l.starts_with("SuccessExitStatus")),
            "{n}"
        );
    }
}

#[test_id(twh6f97)]
#[test]
fn a_store_without_a_positive_numeric_flush_key_exits_2_naming_it_and_runs_no_podman() {
    for part in ["vm", "logs"] {
        for v in [None, Some("0"), Some("00"), Some("x")] {
            assert!(
                podman_run_with(&[part.to_string()], v).is_none(),
                "{part} {v:?}"
            );
        }
    }
}

#[test_id(tidl3k9)]
#[test]
fn a_bad_flush_key_does_not_stop_an_idle_store_or_the_collector() {
    assert!(podman_run_with(&["collector".to_string()], Some("x")).is_some());
    let t = testkit::TempDir::new("metrics-stack-idle");
    let d = t.path();
    fs::write(d.join("conf.sh"), "").unwrap();
    fs::write(
        d.join("metrics-stack.sh"),
        fs::read_to_string(root().join("spira/metrics-stack.sh")).unwrap(),
    )
    .unwrap();
    let out = Command::new("bash")
        .arg(d.join("metrics-stack.sh"))
        .arg("vm")
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap())
        .env("SPIRA_METRICS_DATA", "")
        .env("SPIRA_METRICS_IDLE_ONCE", "1")
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test_id(tvn24ds)]
#[test]
fn each_container_gets_a_gomaxprocs_of_its_units_cpu_quota_rounded_up_before_the_image() {
    for (part, image) in [
        ("vm", "docker.io/victoriametrics/victoria-metrics:"),
        ("logs", "docker.io/victoriametrics/victoria-logs:"),
        (
            "collector",
            "docker.io/otel/opentelemetry-collector-contrib:",
        ),
        ("grafana", "docker.io/grafana/grafana:"),
    ] {
        let name = format!("spira-metrics-{part}.service");
        let text = unit(&name);
        let quota = text
            .lines()
            .find_map(|l| l.strip_prefix("CPUQuota="))
            .expect("CPUQuota");
        let percent: u32 = quota.strip_suffix('%').unwrap().parse().unwrap();
        let want = format!("GOMAXPROCS={}", percent.div_ceil(100));
        let run = podman_run_with(&[part.to_string()], Some("60")).expect("podman run");
        let img = run
            .iter()
            .position(|a| a.starts_with(image))
            .unwrap_or_else(|| panic!("{image} missing: {run:?}"));
        let set: Vec<&[String]> = run
            .windows(2)
            .filter(|w| w[1].starts_with("GOMAXPROCS="))
            .collect();
        assert_eq!(
            set,
            [["-e".to_string(), want].as_slice()],
            "{part}: {run:?}"
        );
        assert!(
            run[..img].windows(2).any(|w| w == set[0]),
            "{part}: after the image: {run:?}"
        );
    }
}

#[test_id(ttsm7kj)]
#[test]
fn grafana_is_told_not_to_check_for_plugin_updates() {
    let run = podman_run_with(&["grafana".to_string()], None).expect("podman run");
    let img = run
        .iter()
        .position(|a| a.starts_with("docker.io/grafana/grafana:"))
        .unwrap_or_else(|| panic!("grafana image missing: {run:?}"));
    let want = ["-e", "GF_ANALYTICS_CHECK_FOR_PLUGIN_UPDATES=false"];
    assert!(run[..img].windows(2).any(|w| w == want), "{run:?}");
}

#[test_id(t0ng3tl)]
#[test]
fn every_shipped_gate_recompile_alert_group_is_evaluated_every_five_minutes() {
    let path = root().join("spira/metrics/grafana/provisioning/alerting/gate-recompile.yaml");
    let text = fs::read_to_string(path).unwrap();
    let groups: Vec<&str> = text.split("\n  - ").skip(1).collect();
    assert!(!groups.is_empty(), "no alert group found: {text}");
    for group in groups {
        let intervals: Vec<&str> = group
            .lines()
            .filter_map(|l| l.strip_prefix("    interval:"))
            .map(str::trim)
            .collect();
        assert_eq!(intervals, ["5m"], "{group}");
    }
}

const PARTS: [(&str, &str); 4] = [
    ("vm", "victoria-metrics"),
    ("logs", "victoria-logs"),
    ("collector", "otel-collector"),
    ("grafana", "grafana"),
];

fn service_lines(name: &str) -> Vec<String> {
    unit(name)
        .lines()
        .skip_while(|l| *l != "[Service]")
        .skip(1)
        .take_while(|l| !l.starts_with('['))
        .filter(|l| !l.trim_start().starts_with('#'))
        .map(String::from)
        .collect()
}

fn setting(name: &str, key: &str) -> String {
    let prefix = format!("{key}=");
    service_lines(name)
        .iter()
        .find_map(|l| l.strip_prefix(&prefix).map(String::from))
        .unwrap_or_else(|| panic!("{name}: {key} missing"))
}

#[test_id(to2f8ca)]
#[test]
fn each_part_runs_attached_so_its_output_arrives_on_a_pipe() {
    for (part, container) in PARTS {
        let run = podman_run_with(&[part.to_string()], Some("5")).expect("podman run");
        let image = run
            .iter()
            .position(|a| a.contains("docker.io/"))
            .unwrap_or_else(|| panic!("{part}: no image: {run:?}"));
        for flag in ["--sdnotify=ignore", "--rm", "--replace", "--cgroups=split"] {
            assert!(
                run[..image].iter().any(|a| a == flag),
                "{part}: {flag} missing before the image: {run:?}"
            );
        }
        assert!(
            run.windows(2)
                .any(|w| w[0] == "--name" && w[1] == container),
            "{part}: {run:?}"
        );
    }
}

#[test_id(t73bivc)]
#[test]
fn each_shipped_unit_waits_for_conmon_and_stops_its_container_inside_its_stop_timeout() {
    for (part, _) in PARTS {
        let n = format!("spira-metrics-{part}.service");
        assert_eq!(setting(&n, "Type"), "notify", "{n}");
        assert_eq!(setting(&n, "NotifyAccess"), "all", "{n}");
        // Without delegation systemd cannot spawn ExecStop beside the split sub-cgroups.
        assert_eq!(setting(&n, "Delegate"), "yes", "{n}");
        // An image pull now counts against the start timeout.
        assert_eq!(setting(&n, "TimeoutStartSec"), "900", "{n}");
        let stop = setting(&n, "ExecStop");
        let (_, args) = stop
            .split_once("metrics-stack.sh stop ")
            .unwrap_or_else(|| panic!("{n}: {stop}"));
        let args: Vec<&str> = args.trim_end_matches('\'').split_whitespace().collect();
        assert_eq!(args[0], part, "{n}: {stop}");
        let grace: u32 = args[1].parse().unwrap();
        let limit: u32 = setting(&n, "TimeoutStopSec").parse().unwrap();
        assert!(
            grace < limit,
            "{n}: -t {grace} is not inside TimeoutStopSec={limit}"
        );
    }
}

fn podman_calls_from_exec_stop(
    unit_name: &str,
    main_process: &str,
    data: &str,
    xdg: &str,
) -> String {
    let t = testkit::TempDir::new("metrics-stack-stop");
    let d = t.path();
    fs::create_dir_all(d.join("bin")).unwrap();
    testkit::write_exe(
        d.join("bin/podman"),
        "#!/bin/bash\nprintf '%s ' \"$@\" >> \"$PODMAN_LOG\"\n",
    );
    testkit::write_exe(d.join(main_process), "#!/bin/bash\nread -r _\n");
    fs::write(d.join("conf.sh"), "").unwrap();
    fs::create_dir_all(d.join("metrics")).unwrap();
    testkit::write_exe(
        d.join("metrics-stack.sh"),
        &fs::read_to_string(root().join("spira/metrics-stack.sh")).unwrap(),
    );
    fs::write(
        d.join("metrics/stack.env"),
        fs::read_to_string(root().join("spira/metrics/stack.env")).unwrap(),
    )
    .unwrap();
    let mut main = Command::new(d.join(main_process))
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let stop = setting(unit_name, "ExecStop");
    let script = stop
        .split_once(" -c '")
        .unwrap()
        .1
        .strip_suffix('\'')
        .unwrap()
        .replace("$$", "$")
        .replace("@SPIRA_PROD@", &d.display().to_string());
    let log = d.join("podman.log");
    let status = Command::new("sh")
        .args(["-c", &script])
        .env_clear()
        .env(
            "PATH",
            format!(
                "{}:{}",
                d.join("bin").display(),
                std::env::var("PATH").unwrap()
            ),
        )
        .env("PODMAN_LOG", &log)
        .env("MAINPID", main.id().to_string())
        .env("SPIRA_METRICS_DATA", data)
        .env("XDG_RUNTIME_DIR", xdg)
        .status()
        .unwrap();
    drop(main.stdin.take());
    main.wait().unwrap();
    assert!(status.success(), "{unit_name}");
    fs::read_to_string(log).unwrap_or_default()
}

#[test_id(t5ahsp4)]
#[test]
fn a_unit_stops_the_named_container_only_when_its_main_process_is_conmon() {
    let (_t, data, xdg) = dirs();
    for (part, container) in PARTS {
        let n = format!("spira-metrics-{part}.service");
        assert!(
            podman_calls_from_exec_stop(&n, "conmon", &data, &xdg)
                .ends_with(&format!(" {container} ")),
            "{n}"
        );
        // Container names are shared across instances: an idle unit must not stop another's.
        assert_eq!(
            podman_calls_from_exec_stop(&n, "idle-script", &data, &xdg),
            "",
            "{n}"
        );
    }
}

#[test_id(t837psw)]
#[test]
fn an_idle_part_reports_ready_to_systemd_itself() {
    for (part, _) in PARTS {
        let t = testkit::TempDir::new("metrics-stack-ready");
        let d = t.path();
        fs::create_dir_all(d.join("bin")).unwrap();
        fs::write(d.join("conf.sh"), "").unwrap();
        fs::write(
            d.join("metrics-stack.sh"),
            fs::read_to_string(root().join("spira/metrics-stack.sh")).unwrap(),
        )
        .unwrap();
        testkit::write_exe(
            d.join("bin/systemd-notify"),
            "#!/bin/bash\nprintf '%s\\n' \"$@\" >> \"$NOTIFY_LOG\"\n",
        );
        let log = d.join("notify.log");
        let out = Command::new("bash")
            .arg(d.join("metrics-stack.sh"))
            .arg(part)
            .env_clear()
            .env(
                "PATH",
                format!(
                    "{}:{}",
                    d.join("bin").display(),
                    std::env::var("PATH").unwrap()
                ),
            )
            .env("SPIRA_METRICS_DATA", "")
            .env("SPIRA_METRICS_IDLE_ONCE", "1")
            .env("NOTIFY_LOG", &log)
            .output()
            .unwrap();
        assert_eq!(
            out.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(
            fs::read_to_string(log).unwrap_or_default(),
            "--ready\n",
            "{part}"
        );
    }
}

#[test_id(tm3s7qa)]
#[test]
fn every_metrics_podman_call_uses_the_metrics_store() {
    for (part, _) in PARTS {
        let (_t, data, xdg) = dirs();
        let (run, all) = podman_run_in(&[part.to_string()], Some("5"), &data, Some(&xdg));
        assert!(run.is_some(), "{part}");
        assert!(
            all.iter().any(|c| c.contains(" network ")),
            "{part}: {all:?}"
        );
        for call in &all {
            assert!(
                call.starts_with(&format!("{} ", store_flags_for(&data, &xdg))),
                "{part}: {call}"
            );
        }
    }
}

#[test_id(t9vzpt8)]
#[test]
fn a_metrics_store_without_an_absolute_runtime_dir_exits_2_naming_it_and_runs_no_podman() {
    for part in ["vm", "logs", "collector", "grafana"] {
        for xdg in [None, Some("rel")] {
            let t = testkit::TempDir::new("metrics-stack-data");
            let (run, all) = podman_run_in(
                &[part.to_string()],
                Some("5"),
                &t.path().display().to_string(),
                xdg,
            );
            assert!(run.is_none(), "{part} {xdg:?}");
            assert!(all.is_empty(), "{part} {xdg:?}: {all:?}");
        }
    }
    let (_dt, data, _) = dirs();
    let t = testkit::TempDir::new("metrics-stack-stop-xdg");
    let d = t.path();
    fs::create_dir_all(d.join("bin")).unwrap();
    fs::write(d.join("conf.sh"), "").unwrap();
    testkit::write_exe(
        d.join("bin/podman"),
        "#!/bin/bash\nprintf '%s ' \"$@\" >> \"$PODMAN_LOG\"\n",
    );
    fs::write(
        d.join("metrics-stack.sh"),
        fs::read_to_string(root().join("spira/metrics-stack.sh")).unwrap(),
    )
    .unwrap();
    let log = d.join("podman.log");
    for xdg in [None, Some("rel")] {
        let mut cmd = Command::new("bash");
        cmd.args([
            d.join("metrics-stack.sh").to_str().unwrap(),
            "stop",
            "vm",
            "75",
        ])
        .env_clear()
        .env(
            "PATH",
            format!(
                "{}:{}",
                d.join("bin").display(),
                std::env::var("PATH").unwrap()
            ),
        )
        .env("PODMAN_LOG", &log)
        .env("SPIRA_METRICS_DATA", &data);
        if let Some(x) = xdg {
            cmd.env("XDG_RUNTIME_DIR", x);
        }
        let out = cmd.output().unwrap();
        assert_eq!(out.status.code(), Some(2), "stop {xdg:?}");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("XDG_RUNTIME_DIR"),
            "stop {xdg:?}"
        );
        assert!(!log.exists(), "stop {xdg:?}");
    }
}

#[test_id(tq5w9xc)]
#[test]
fn each_store_unit_stop_reaches_the_metrics_store() {
    for (part, container) in PARTS {
        let n = format!("spira-metrics-{part}.service");
        let (_t, data, xdg) = dirs();
        let calls = podman_calls_from_exec_stop(&n, "conmon", &data, &xdg);
        assert!(
            calls.starts_with(&format!(
                "{} stop --ignore -t ",
                store_flags_for(&data, &xdg)
            )),
            "{n}: {calls}"
        );
        assert!(calls.ends_with(&format!(" {container} ")), "{n}: {calls}");
    }
}

#[test_id(toj4s96)]
#[test]
fn a_stop_verb_with_no_metrics_store_configured_exits_0_and_runs_no_podman() {
    let t = testkit::TempDir::new("metrics-stack-stop-idle");
    let d = t.path();
    fs::create_dir_all(d.join("bin")).unwrap();
    fs::write(d.join("conf.sh"), "").unwrap();
    testkit::write_exe(
        d.join("bin/podman"),
        "#!/bin/bash\nprintf '%s ' \"$@\" >> \"$PODMAN_LOG\"\n",
    );
    fs::write(
        d.join("metrics-stack.sh"),
        fs::read_to_string(root().join("spira/metrics-stack.sh")).unwrap(),
    )
    .unwrap();
    let log = d.join("podman.log");
    let out = Command::new("bash")
        .args([
            d.join("metrics-stack.sh").to_str().unwrap(),
            "stop",
            "vm",
            "75",
        ])
        .env_clear()
        .env(
            "PATH",
            format!(
                "{}:{}",
                d.join("bin").display(),
                std::env::var("PATH").unwrap()
            ),
        )
        .env("PODMAN_LOG", &log)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert!(!log.exists());
}

#[test_id(t553nja)]
#[test]
fn a_part_reports_ready_to_systemd_only_after_its_own_ready_line_is_printed() {
    for (part, ready) in [
        ("vm", "starting server at http://127.0.0.1:8428/"),
        ("logs", "started server at http://0.0.0.0:9428/"),
        (
            "collector",
            "Everything is ready. Begin running and processing data.",
        ),
        (
            "grafana",
            "logger=http.server msg=\"HTTP Server Listen\" address=[::]:3000",
        ),
    ] {
        let (_t, data, xdg) = dirs();
        let out = format!("starting up\nrunning provisioning\n{ready}\nserving\n{ready}");
        let (run, _, events, _) =
            podman_run_events(&[part.to_string()], Some("5"), &data, Some(&xdg), &out);
        let run = run.expect("podman run");
        assert!(
            !run.iter()
                .any(|a| a.starts_with("--sdnotify=conmon") || a == "-d"),
            "{part}: {run:?}"
        );
        let notified: Vec<usize> = (0..events.len())
            .filter(|&i| events[i].starts_with("ready-to-systemd"))
            .collect();
        let printed = events
            .iter()
            .position(|e| *e == format!("service-prints {ready}"))
            .expect("ready line printed");
        assert_eq!(notified.len(), 1, "{part}: {events:?}");
        assert!(notified[0] > printed, "{part}: {events:?}");
        assert_eq!(
            events[notified[0]], "ready-to-systemd --ready MAINPID=4242",
            "{part}"
        );
    }
}

#[test_id(t4w1xq9)]
#[test]
fn a_part_whose_service_exits_before_its_ready_line_never_reports_ready_and_fails_the_start() {
    for part in ["vm", "logs", "collector", "grafana"] {
        let (_t, data, xdg) = dirs();
        let (run, _, events, code) = podman_run_events(
            &[part.to_string()],
            Some("5"),
            &data,
            Some(&xdg),
            "provisioning\ncannot create rule: UID is longer than 40 symbols",
        );
        assert!(run.is_some(), "{part}");
        assert!(code.is_some_and(|c| c != 0), "{part}: {code:?}");
        assert!(
            !events.iter().any(|e| e.starts_with("ready-to-systemd")),
            "{part}: {events:?}"
        );
    }
}
