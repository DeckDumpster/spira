//! The foreign pass script's container client, run under bash against a scripted Docker client:
//! one program on the path stands for the daemon, a directory holds its containers and its calls.

use round_vm::run::{shell_quote, FOREIGN_SCRIPT};
use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};
use testkit::ClearedEnv as _;

const ENDPOINT: &str = "unix:///run/fake/docker.sock";

/// The pass script's own `round_copy`, `log_line` and client functions.
fn client_functions() -> &'static str {
    let from = FOREIGN_SCRIPT.find("round_copy() (").unwrap();
    let to = FOREIGN_SCRIPT.find("exec 2> >(round_copy").unwrap();
    &FOREIGN_SCRIPT[from..to]
}

/// A scripted Docker client over a directory standing for the daemon: `containers/<id>` per
/// container, `calls` the arguments of every call, `down` makes every call fail.
fn fake_docker(dir: &Path) {
    fs::create_dir_all(dir.join("containers")).unwrap();
    testkit::write_exe_answering(
        dir.join("docker"),
        r#"#!/bin/sh
st="${FAKE_DOCKER_STATE:?}"
echo "$*" >> "$st/calls"
[ "$1" = -H ] && { echo "$2" >> "$st/endpoints"; shift 2; }
case "$1" in
info) [ -e "$st/down" ] && { echo "Cannot connect to the Docker daemon" >&2; exit 1; }
      [ -e "$st/rootful" ] && { echo "dae1 [name=seccomp]"; exit 0; }
      echo "dae1 [name=seccomp name=rootless]" ;;
pull) exit 0 ;;
image) [ -e "$st/no-image" ] && { echo "Error response from daemon: No such image: $4" >&2; exit 1; }
       echo sha256:imageid ;;
rm) shift; for a in "$@"; do case "$a" in -*) ;; *) rm -f "$st/containers/$a" ;; esac; done ;;
run) shift
     while [ $# -gt 0 ]; do case "$1" in --cidfile) cidfile="$2"; shift 2 ;; --rm) shift ;; -e) export "$2"; shift 2 ;; --pids-limit|-v|-w) shift 2 ;; -*) shift ;; *) break ;; esac; done
     cid="ctr$$"; echo "$cid" > "$cidfile"; : > "$st/containers/$cid"
     for last; do :; done
     trap 'kill $child 2>/dev/null; exit 143' TERM
     sh -c "$last" & child=$!
     wait $child; rc=$?
     rm -f "$st/containers/$cid"
     exit $rc ;;
esac
"#,
    );
    testkit::write_exe_answering(
        dir.join("podman"),
        "#!/bin/sh\necho \"$*\" >> \"${FAKE_DOCKER_STATE:?}/podman-calls\"\nexit 1\n",
    );
}

fn client_shell(dir: &Path, home: &Path, script: &str) -> (i32, String) {
    let prelude = format!(
        "set -euo pipefail\nctr_backend=docker ctr_endpoint={ENDPOINT} ctr_fit_secs=5\n{}\n",
        client_functions()
    );
    let o = Command::new("bash")
        .args(["-c", &format!("{prelude}{script}")])
        .env_cleared()
        .env("HOME", home)
        .env("FAKE_DOCKER_STATE", dir)
        .env(
            "PATH",
            format!("{}:{}", dir.display(), testkit::script_path()),
        )
        .stdin(Stdio::null())
        .output()
        .unwrap();
    (
        o.status.code().unwrap_or(-1),
        format!(
            "{}{}",
            String::from_utf8_lossy(&o.stdout),
            String::from_utf8_lossy(&o.stderr)
        ),
    )
}

fn entry_segment(entry: &str, cap: u64) -> String {
    let from = FOREIGN_SCRIPT.find("\nphase entry\n").unwrap();
    format!(
        "phase() {{ :; }}\nres=\"$HOME/res\"; mkdir -p \"$res\"; cd \"$HOME\"\nset -- 1 2 3 4 5 6 7 8 {cap}\nimage=sha256:imageid workdir=/work pids_limit=64 on_host=- entry={} cache=() deny=()\n: \"${{sccache_endpoint=}}\" \"${{check_sccache_endpoint=}}\"\nctr_init\n{}",
        shell_quote(entry),
        &FOREIGN_SCRIPT[from..]
    )
}

fn pass_home(tag: &str) -> (testkit::TempDir, testkit::TempDir) {
    let state = testkit::TempDir::new(&format!("{tag}-daemon"));
    fake_docker(state.path());
    let home = testkit::TempDir::new(&format!("{tag}-home"));
    (state, home)
}

fn pull_segment() -> String {
    let from = FOREIGN_SCRIPT.find("\nphase pull\n").unwrap();
    let to = FOREIGN_SCRIPT.find("\nprintf 'tree=").unwrap();
    format!(
        "res=\"$HOME/round-work/.runtime/spira/batch-results\"; mkdir -p \"$res\"\nphase() {{ :; }}\nimage=registry.example/rust:1 on_host=-\n{}\necho \"image=$image\"\n",
        &FOREIGN_SCRIPT[from..to]
    )
}

#[test_id(tgzx9qg)]
#[test]
fn a_host_pass_on_docker_runs_a_ci_entry_to_a_pass_and_to_a_red_and_calls_no_podman() {
    for (entry, rc, status) in [("true", 0, "ok"), ("exit 3", 1, "red")] {
        let (state, home) = pass_home("ci-run");
        let (code, out) = client_shell(state.path(), home.path(), &entry_segment(entry, 30));
        assert_eq!(code, rc, "{out}");
        let result = fs::read_to_string(home.path().join("res/ci.result")).unwrap();
        assert!(result.starts_with(status), "{result}");
        let calls = fs::read_to_string(state.path().join("calls")).unwrap();
        assert!(calls.contains(" run --cidfile "), "{calls}");
        assert!(
            !state.path().join("podman-calls").exists(),
            "podman was called"
        );
        assert!(
            fs::read_to_string(state.path().join("endpoints"))
                .unwrap()
                .lines()
                .all(|e| e == ENDPOINT),
            "every call goes to the declared endpoint"
        );
    }
}

#[test_id(tua30t3)]
#[test]
fn a_ci_entry_sees_the_shared_cache_address_it_was_sent_and_none_when_sent_none() {
    // The image `-` is an entry run outside any container.
    for image in ["sha256:imageid", "-"] {
        for (sent, want) in [("http://cache:9431", "http://cache:9431"), ("", "absent")] {
            let (state, home) = pass_home("ci-sccache");
            let entry = "echo \"seen=${SHARED_SCCACHE_ENDPOINT-absent}\"";
            let segment = entry_segment(entry, 30).replace(
                "image=sha256:imageid ",
                &format!("image={image} sccache_endpoint={sent} "),
            );
            let script = format!("mkdir -p \"$HOME/round-work\"\n{segment}");
            let (code, out) = client_shell(state.path(), home.path(), &script);
            assert_eq!(code, 0, "{out}");
            assert!(out.contains(&format!("seen={want}\n")), "{image}: {out}");
        }
    }
}

#[test_id(tvvuc8u)]
#[test]
fn a_ci_entry_past_its_cap_leaves_no_container_of_its_pass_and_keeps_an_unrelated_one() {
    let (state, home) = pass_home("ci-cap");
    fs::write(state.path().join("containers/unrelated"), "").unwrap();
    let (code, out) = client_shell(state.path(), home.path(), &entry_segment("sleep 30", 1));
    assert_eq!(code, 124, "{out}");
    let left: Vec<String> = fs::read_dir(state.path().join("containers"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(left, ["unrelated"], "{out}");
    assert!(fs::read_to_string(home.path().join("res/round-fault-kind"))
        .unwrap()
        .starts_with("over-cap"));
}

#[test_id(tkox0xj)]
#[test]
fn a_daemon_that_does_not_answer_ends_a_pass_with_no_verdict_naming_the_backend_and_endpoint() {
    for marker in ["down", "rootful"] {
        let (state, home) = pass_home("ci-down");
        fs::write(state.path().join(marker), "").unwrap();
        let (code, out) = client_shell(state.path(), home.path(), "ctr_fit || exit 2\n");
        assert_eq!(code, 2, "{out}");
        assert!(
            out.contains(&format!("container backend docker at {ENDPOINT}")),
            "{out}"
        );
        assert!(!out.contains("IMAGE-ABSENT"), "{out}");
    }
}

#[test_id(tmpz5fa)]
#[test]
fn a_host_pass_pulls_the_declared_image_then_runs_it_by_id_and_records_the_backend_daemon_and_image(
) {
    let (state, home) = pass_home("ci-pull");
    let (code, out) = client_shell(state.path(), home.path(), &pull_segment());
    assert_eq!(code, 0, "{out}");
    assert!(
        out.contains("image=sha256:imageid"),
        "the pass runs the ID: {out}"
    );
    let calls = fs::read_to_string(state.path().join("calls")).unwrap();
    let (pull, inspect) = (
        calls.find("pull --quiet registry.example/rust:1").unwrap(),
        calls
            .find("image inspect --format {{.Id}} registry.example/rust:1")
            .unwrap(),
    );
    assert!(pull < inspect, "{calls}");
    assert_eq!(
        fs::read_to_string(
            home.path()
                .join("round-work/.runtime/spira/batch-results/round-container-backend")
        )
        .unwrap(),
        format!("backend=docker endpoint={ENDPOINT} daemon=dae1 image=sha256:imageid\n")
    );
    assert!(!state.path().join("podman-calls").exists());
}

#[test_id(tr905ba)]
#[test]
fn a_pull_the_daemon_refuses_is_exit_3_and_an_unreachable_daemon_is_exit_2_naming_it() {
    let (state, home) = pass_home("ci-pull-down");
    fs::write(state.path().join("down"), "").unwrap();
    let (code, out) = client_shell(state.path(), home.path(), &pull_segment());
    assert_eq!(code, 2, "{out}");
    assert!(out.contains(&format!("docker at {ENDPOINT}")), "{out}");
}

/// The host script's preflight, run under bash with a scripted client on a minimal path.
fn preflight(home: &Path, cache_home: &str, limits: &str, tag: &str, bin: &Path) -> (i32, String) {
    preflight_under("default", BUILTIN, home, cache_home, limits, tag, bin)
}

const BUILTIN: &str = "[\"builtin\"]";

fn preflight_under(
    network: &str,
    security: &str,
    home: &Path,
    cache_home: &str,
    limits: &str,
    tag: &str,
    bin: &Path,
) -> (i32, String) {
    let args: Vec<&str> = vec![
        "-s",
        "--",
        "127.0.0.1",
        "1",
        "",
        "1",
        "",
        cache_home,
        "",
        "0",
        "0",
        "",
        "",
        "refs/x",
        "0000",
        "",
        limits,
        "",
        "",
        tag,
        "",
        "",
        "",
        "",
        "",
        "",
        "",
        "",
        "podman",
        "",
        "",
        "5",
        network,
        "true",
        security,
    ];
    let mut c = Command::new("bash")
        .args(&args)
        .env_cleared()
        .env("HOME", home)
        .env(
            "PATH",
            format!("{}:{}", bin.display(), testkit::script_path()),
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // Padded past any pipe's capacity: bash exits before reading it all on every run, not only
    // when the kernel has handed out a small pipe.
    let script = format!("{}\n{}", round_vm::run::REMOTE_SCRIPT, "#".repeat(2 << 20));
    round_vm::procs::feed_script(&mut c, script.as_bytes()).unwrap();
    let o = c.wait_with_output().unwrap();
    (
        o.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&o.stderr).to_string(),
    )
}

fn cargo_dir(tag: &str) -> testkit::TempDir {
    let cache = testkit::TempDir::new(tag);
    fs::create_dir_all(cache.path().join("bin")).unwrap();
    testkit::write_exe(cache.path().join("bin/cargo"), "#!/bin/sh\nexit 0\n");
    cache
}

#[test_id(tju7gyt)]
#[test]
fn host_preflight_finds_cargo_under_the_configured_cache_home_not_home() {
    let home = testkit::TempDir::new("ci-pf-home");
    let cache = cargo_dir("ci-pf-cache");
    testkit::write_exe_answering(
        cache.path().join("bin/podman"),
        "#!/bin/sh\ncase \"$1\" in info) echo host;; esac\nexit 0\n",
    );
    let (_, err) = preflight(
        home.path(),
        cache.path().to_str().unwrap(),
        "limits",
        "",
        cache.path(),
    );
    assert!(err.contains("PHASE checkout"), "{err}");
    assert!(!err.contains("cargo not found"), "{err}");
}

#[test_id(t6dt95o)]
#[test]
fn preflight_refuses_an_absent_image_before_any_checkout_or_build() {
    let home = testkit::TempDir::new("ci-pf-home-img");
    let cache = cargo_dir("ci-pf-cache-img");
    testkit::write_exe_answering(
        cache.path().join("bin/podman"),
        "#!/bin/sh\ncase \"$1\" in info) echo host; exit 0;; esac\necho 'Error: image not known' >&2\nexit 125\n",
    );
    let (rc, err) = preflight(
        home.path(),
        cache.path().to_str().unwrap(),
        "limits",
        "f26562235eb6",
        &cache.path().join("bin"),
    );
    assert_eq!(rc, 3, "{err}");
    assert!(
        err.contains("IMAGE-ABSENT: localhost/spira-testenv:f26562235eb6"),
        "{err}"
    );
    assert!(!err.contains("PHASE checkout"), "{err}");
}

#[test_id(tmmxq1s)]
#[test]
fn preflight_passes_a_present_image_on_to_the_checkout() {
    let home = testkit::TempDir::new("ci-pf-home-img-ok");
    let cache = cargo_dir("ci-pf-cache-img-ok");
    testkit::write_exe_answering(
        cache.path().join("bin/podman"),
        "#!/bin/sh\ncase \"$1\" in info) echo host;; image) echo sha256:abc;; esac\nexit 0\n",
    );
    let (_, err) = preflight(
        home.path(),
        cache.path().to_str().unwrap(),
        "limits",
        "f26562235eb6",
        &cache.path().join("bin"),
    );
    assert!(err.contains("PHASE checkout"), "{err}");
}

#[test_id(tdtblci)]
#[test]
fn an_early_preflight_exit_leaves_a_runner_output_to_pull() {
    let home = testkit::TempDir::new("ci-pf-home-early");
    let cache = testkit::TempDir::new("ci-pf-cache-early");
    let (rc, err) = preflight(
        home.path(),
        cache.path().to_str().unwrap(),
        "",
        "",
        cache.path(),
    );
    assert_eq!(rc, 2, "{err}");
    assert!(
        home.path().join("round-runner.out").exists(),
        "the host's pull must find a runner output for any early exit"
    );
}

fn podman_shell(dir: &Path, home: &Path, deadline_secs: u64, script: &str) -> (i32, String) {
    let prelude = format!(
        "set -euo pipefail\nctr_backend=podman ctr_endpoint= ctr_fit_secs={deadline_secs}\n{}\n",
        client_functions()
    );
    let o = Command::new("bash")
        .args(["-c", &format!("{prelude}{script}")])
        .env_cleared()
        .env("HOME", home)
        .env(
            "PATH",
            format!("{}:{}", dir.display(), testkit::script_path()),
        )
        .stdin(Stdio::null())
        .output()
        .unwrap();
    (
        o.status.code().unwrap_or(-1),
        format!(
            "{}{}",
            String::from_utf8_lossy(&o.stdout),
            String::from_utf8_lossy(&o.stderr)
        ),
    )
}

#[test_id(tz1c4rp)]
#[test]
fn a_podman_that_never_answers_is_cut_at_the_configured_deadline_and_the_line_says_so() {
    let dir = testkit::TempDir::new("ctr-fit-hang");
    testkit::write_exe_answering(dir.path().join("podman"), "#!/bin/sh\nexec sleep 30\n");
    let home = testkit::TempDir::new("ctr-fit-hang-home");
    let (code, out) = podman_shell(dir.path(), home.path(), 1, "ctr_fit || exit 2\n");
    assert_eq!(code, 2, "{out}");
    assert!(
        out.contains("container backend podman: the daemon does not answer (the probe was cut at its 1s deadline)"),
        "{out}"
    );
}

#[test_id(t7mw2dn)]
#[test]
fn a_podman_that_refuses_is_quoted_in_its_own_words_and_not_called_cut() {
    let dir = testkit::TempDir::new("ctr-fit-refuse");
    testkit::write_exe_answering(
        dir.path().join("podman"),
        "#!/bin/sh\necho 'cannot connect to the socket' >&2\nexit 125\n",
    );
    let home = testkit::TempDir::new("ctr-fit-refuse-home");
    let (code, out) = podman_shell(dir.path(), home.path(), 5, "ctr_fit || exit 2\n");
    assert_eq!(code, 2, "{out}");
    assert!(
        out.contains("(refused: cannot connect to the socket)"),
        "{out}"
    );
    assert!(!out.contains("cut at"), "{out}");
}

#[test_id(twvtpwe)]
#[test]
fn preflight_refuses_a_missing_or_unknown_network_profile_before_any_checkout() {
    let home = testkit::TempDir::new("ci-pf-home-net");
    let cache = cargo_dir("ci-pf-cache-net");
    testkit::write_exe_answering(
        cache.path().join("bin/podman"),
        "#!/bin/sh\ncase \"$1\" in info) echo host;; esac\nexit 0\n",
    );
    let at = cache.path().to_str().unwrap();
    let under = |network| {
        preflight_under(
            network,
            BUILTIN,
            home.path(),
            at,
            "limits",
            "",
            cache.path(),
        )
    };
    let (_, err) = under("offline");
    assert!(err.contains("PHASE checkout"), "positive control: {err}");
    for bad in ["", "bridge"] {
        let (rc, err) = under(bad);
        assert_eq!(rc, 2, "{bad:?}: {err}");
        assert!(err.contains("testenv network profile"), "{bad:?}: {err}");
        assert!(!err.contains("PHASE checkout"), "{bad:?}: {err}");
    }
}

#[test_id(tcybosx)]
#[test]
fn preflight_refuses_a_missing_fixture_security_value_before_any_checkout() {
    let home = testkit::TempDir::new("ci-pf-home-sec");
    let cache = cargo_dir("ci-pf-cache-sec");
    testkit::write_exe_answering(
        cache.path().join("bin/podman"),
        "#!/bin/sh\ncase \"$1\" in info) echo host;; esac\nexit 0\n",
    );
    let at = cache.path().to_str().unwrap();
    let under = |security| {
        preflight_under(
            "default",
            security,
            home.path(),
            at,
            "limits",
            "",
            cache.path(),
        )
    };
    let (_, err) = under(r#"["--privileged"]"#);
    assert!(err.contains("PHASE checkout"), "positive control: {err}");
    let (rc, err) = under("");
    assert_eq!(rc, 2, "{err}");
    assert!(err.contains("testenv fixture security profile"), "{err}");
    assert!(!err.contains("PHASE checkout"), "{err}");
}
