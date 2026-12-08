//! `spira/metrics-ready.sh` runs under `bash` against a tree of the real launcher and `stack.env`,
//! with a stub `podman` whose containers print the ready line the pinned image really prints.
// covers: spira/metrics-ready.sh
#[macro_use]
extern crate spira_test_id;
use std::fs;
use std::process::{Command, Output};

const STUB_PODMAN: &str = r#"#!/bin/bash
[ "$1" = run ] || exit 0
case "$*" in
  *victoria-metrics:*) echo "starting server at http://127.0.0.1:8428/" ;;
  *victoria-logs:*) echo "started server at http://0.0.0.0:9428/" ;;
  *opentelemetry-collector-contrib:*) echo "Everything is ready. Begin running and processing data." ;;
  *grafana/grafana:*) echo "HTTP Server Listen" ;;
esac
"#;

fn root() -> std::path::PathBuf {
    spira_config::resolve::checkout_root_for_process().unwrap()
}

fn check_tree(edit_launcher: impl Fn(String) -> String) -> (testkit::TempDir, Command) {
    let t = testkit::TempDir::new("metrics-ready");
    let d = t.path();
    fs::create_dir_all(d.join("tree/spira/metrics")).unwrap();
    fs::create_dir_all(d.join("bin")).unwrap();
    fs::write(d.join("tree/spira/conf.sh"), "").unwrap();
    fs::write(
        d.join("tree/spira/metrics-stack.sh"),
        edit_launcher(fs::read_to_string(root().join("spira/metrics-stack.sh")).unwrap()),
    )
    .unwrap();
    fs::write(
        d.join("tree/spira/metrics/stack.env"),
        fs::read_to_string(root().join("spira/metrics/stack.env")).unwrap(),
    )
    .unwrap();
    testkit::write_exe(d.join("bin/podman"), STUB_PODMAN);
    let mut cmd = Command::new("bash");
    cmd.arg(root().join("spira/metrics-ready.sh"))
        .arg("--tree")
        .arg(d.join("tree"))
        .env_clear()
        .env(
            "PATH",
            format!(
                "{}:{}",
                d.join("bin").display(),
                std::env::var("PATH").unwrap()
            ),
        )
        .env("HOME", d.join("home"))
        .env("TMPDIR", d);
    (t, cmd)
}

fn text(o: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

#[test_id(tl773zl)]
#[test]
fn the_check_passes_four_services_when_each_image_prints_the_text_the_launcher_waits_for() {
    let (_t, mut cmd) = check_tree(|s| s);
    let out = cmd.arg("--force").output().unwrap();
    let all = text(&out);
    assert_eq!(out.status.code(), Some(0), "{all}");
    assert!(
        all.contains("fence: metrics-ready checked 4 services"),
        "{all}"
    );
}

#[test_id(tzcuuvl)]
#[test]
fn the_check_fails_naming_the_service_image_and_text_when_the_launcher_waits_for_a_line_the_image_never_prints(
) {
    let (_t, mut cmd) = check_tree(|s| {
        let edited = s.replace(
            "start_container victoria-metrics \"starting server at\"",
            "start_container victoria-metrics \"zz never printed\"",
        );
        assert_ne!(edited, s);
        edited
    });
    let out = cmd.arg("--force").output().unwrap();
    let all = text(&out);
    assert_eq!(out.status.code(), Some(1), "{all}");
    assert!(all.contains("victoria-metrics (docker.io/victoriametrics/victoria-metrics:v1.102.1) never printed 'zz never printed'"), "{all}");
    for ok in ["victoria-logs", "otel-collector", "grafana"] {
        assert!(
            all.contains(&format!("{ok} (")) && all.contains("printed '"),
            "{ok}: {all}"
        );
    }
    assert!(!all.contains("fence: metrics-ready"), "{all}");
}

#[test_id(tj0y811)]
#[test]
fn a_diff_touching_neither_input_starts_no_container_and_prints_its_skip_and_fence_lines() {
    let (t, mut cmd) = check_tree(|s| s);
    let git = |args: &[&str]| {
        let o = Command::new("git")
            .arg("-C")
            .arg(t.path().join("tree"))
            .args(args)
            .env_clear()
            .env("PATH", std::env::var("PATH").unwrap())
            .output()
            .unwrap();
        assert!(o.status.success(), "{args:?}: {}", text(&o));
    };
    git(&["init", "-q", "-b", "main"]);
    git(&[
        "-c",
        "user.name=t",
        "-c",
        "user.email=t@t",
        "commit",
        "-q",
        "--allow-empty",
        "-m",
        "base",
    ]);
    fs::write(t.path().join("tree/other.txt"), "x").unwrap();
    git(&["add", "other.txt"]);
    git(&[
        "-c",
        "user.name=t",
        "-c",
        "user.email=t@t",
        "commit",
        "-q",
        "-m",
        "other",
    ]);
    let out = cmd.args(["--base", "HEAD~1"]).output().unwrap();
    let all = text(&out);
    assert_eq!(out.status.code(), Some(0), "{all}");
    assert!(
        all.contains("skipped") && all.contains("fence: metrics-ready checked"),
        "{all}"
    );
    assert!(!all.contains("printed '"), "{all}");
}
