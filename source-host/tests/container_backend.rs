//! The host's real spawn path against scripted container clients: the declared backend answers
//! and the other one is a sentinel that records any call it gets.

#[macro_use]
extern crate spira_test_id;

use std::fs;
use std::path::Path;

use deciders::host_wire::{DiskSeen, ImagesSeen};
use ports::Clock;
use runtime::programs::{Request, Response};
use source_host::{serve, Real};

const ENDPOINT: &str = "unix:///run/declared/docker.sock"; // not a path: a Docker endpoint
const RELEASE_TOOLS: [&str; 14] = [
    "forge",
    "units-install",
    "spira-claim",
    "strand",
    "queue",
    "spira-lc",
    "bead",
    "target-reap",
    "rebuild",
    "layout",
    "spira-lint",
    "lifecycle-guard",
    "test-registry",
    "release",
];

struct At(u64);

impl Clock for At {
    fn now_ms(&self) -> u64 {
        self.0
    }
}

/// A client that answers as a working one would, after `check`, and records each call to `log`.
fn client(path: &Path, log: &Path, root: &Path, count: u32, check: &str) {
    let images = "x\\n".repeat(count as usize);
    testkit::write_exe(
        path,
        &format!(
            "#!/bin/sh\n{check}\necho \"$*\" >> '{log}'\n[ \"$1\" = -H ] && shift 2\ncase \"$1\" in\ninfo) echo '{root}' ;;\nimages) printf '{images}' ;;\nesac\n",
            log = log.display(),
            root = root.display(),
        ),
    );
}

fn docker_check() -> String {
    format!(
        "[ \"$1\" = -H ] && [ \"$2\" = '{ENDPOINT}' ] || exit 64\n[ -z \"${{DOCKER_HOST+x}}\" ] && [ -z \"${{DOCKER_CONTEXT+x}}\" ] || exit 65"
    )
}

fn lines(path: &Path) -> Vec<String> {
    fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .map(String::from)
        .collect()
}

fn ask(host: &Real, fact: &str, input: &str) -> Response {
    let request = Request {
        id: 1,
        fact: fact.into(),
        input: input.into(),
        now_ms: 5_000,
        deadline_ms: 60_000,
    };
    let mut out = vec![];
    let line = format!("{}\n", serde_json::to_string(&request).unwrap());
    serve(line.as_bytes(), &mut out, &At(5_000), host).unwrap();
    serde_json::from_slice(&out).unwrap()
}

fn answered<T: serde::de::DeserializeOwned>(r: &Response) -> T {
    serde_json::from_str(r.ok.as_deref().unwrap_or_else(|| panic!("{:?}", r.err))).unwrap()
}

/// Declares `backend` against a scripted client of it and a sentinel of the other, and drives the
/// three paths; the sentinel's file must stay empty.
fn drive(backend: &str) {
    let dir = testkit::TempDir::new("source-host-backend");
    let at = |p: &str| dir.path().join(p);
    for d in [
        "bin",
        "release/bin",
        "run",
        "store",
        "configured",
        "docker-root",
        "podman-root",
    ] {
        fs::create_dir_all(at(d)).unwrap();
    }
    for tool in RELEASE_TOOLS {
        testkit::write_exe(at("release/bin").join(tool), "#!/bin/sh\nexit 0\n");
    }
    let calls = at("calls");
    testkit::write_exe(
        at("release/bin/target-reap"),
        &format!("#!/bin/sh\necho target-reap >> '{}'\n", calls.display()),
    );
    let sentinel = at("sentinel");
    let (declared, other, root, count) = match backend {
        "docker" => ("docker", "podman", at("docker-root"), 3),
        _ => ("podman", "docker", at("podman-root"), 2),
    };
    let check = if declared == "docker" {
        docker_check()
    } else {
        String::new()
    };
    client(&at("bin").join(declared), &calls, &root, count, &check);
    client(
        &at("bin").join(other),
        &sentinel,
        &at("sentinel-root"),
        99,
        "",
    );
    let toml = spira_config::process::fixture_toml(
        dir.path(),
        &[
            ("SPIRA_RUN", &at("run").to_string_lossy()),
            ("SPIRA_DOLT_DATA", &at("store").to_string_lossy()),
            ("SPIRA_CONTAINER_BACKEND", backend),
            ("SPIRA_DOCKER_HOST", ENDPOINT),
        ],
    );
    let _env = testkit::env(&[
        (spira_config::process::TOML_ENV, toml.to_str()),
        (spira_config::RELEASE_ENV, at("release").to_str()),
        ("PATH", at("bin").to_str()),
        ("DOCKER_HOST", Some("unix:///elsewhere.sock")), // not a path: a Docker endpoint
        ("DOCKER_CONTEXT", Some("other")),
    ]);
    let host = Real::default();

    let configured = at("configured").to_string_lossy().into_owned();
    let disk: DiskSeen = answered(&ask(
        &host,
        "disk.read",
        &serde_json::json!({ "paths": [configured] }).to_string(),
    ));
    let read: Vec<_> = disk.paths.iter().map(|p| p.path.clone()).collect();
    assert_eq!(
        read,
        [
            configured,
            at("store").to_string_lossy().into_owned(),
            root.to_string_lossy().into_owned()
        ]
    );
    assert_eq!(disk.backend_refused, None);

    let images: ImagesSeen = answered(&ask(&host, "images.read", ""));
    assert_eq!(images.root, Some(root.to_string_lossy().into_owned()));
    assert_eq!(images.dangling, Some(u64::from(count)));
    assert_eq!(images.backend.as_deref(), Some(declared));

    let pruned = ask(&host, "host.disk.prune", r#"{"path":"configured"}"#);
    assert_eq!(pruned.err, None);

    let said = |rest: &str| {
        if declared == "docker" {
            format!("-H {ENDPOINT} {rest}")
        } else {
            rest.to_string()
        }
    };
    let info = if declared == "docker" {
        "{{.DockerRootDir}}"
    } else {
        "{{.Store.GraphRoot}}"
    };
    assert_eq!(
        lines(&calls),
        [
            said(&format!("info --format {info}")),
            said("images --quiet --filter dangling=true"),
            "target-reap".to_string(),
            said("image prune -f"),
            said("volume prune -f"),
        ]
    );
    assert_eq!(lines(&sentinel), Vec::<String>::new(), "{other} was run");
}

#[test_id(tzz1h9k)]
#[test]
fn docker_declared_reads_and_prunes_through_docker_and_never_runs_podman() {
    drive("docker");
}

#[test_id(t4qm2vd)]
#[test]
fn podman_declared_reads_and_prunes_through_podman_and_never_runs_docker() {
    drive("podman");
}

/// A podman whose `info` does `on_info` before naming the root, and a `Real` host that declares it.
fn podman_host(on_info: &str) -> (testkit::TempDir, testkit::EnvGuard, Real) {
    let dir = testkit::TempDir::new("source-host-info");
    let at = |p: &str| dir.path().join(p);
    for d in ["bin", "release/bin", "run", "graph"] {
        fs::create_dir_all(at(d)).unwrap();
    }
    for tool in RELEASE_TOOLS {
        testkit::write_exe(at("release/bin").join(tool), "#!/bin/sh\nexit 0\n");
    }
    testkit::write_exe(
        at("bin/podman"),
        &format!(
            "#!/bin/sh\ncd '{}'\ncase \"$1\" in\ninfo) {on_info}\necho '{}' ;;\nesac\n",
            dir.path().display(),
            at("graph").display(),
        ),
    );
    let toml = spira_config::process::fixture_toml(
        dir.path(),
        &[
            ("SPIRA_RUN", &at("run").to_string_lossy()),
            ("SPIRA_CONTAINER_BACKEND", "podman"),
            ("SPIRA_DOCKER_HOST", ENDPOINT),
        ],
    );
    let env = testkit::env(&[
        (spira_config::process::TOML_ENV, toml.to_str()),
        (spira_config::RELEASE_ENV, at("release").to_str()),
        ("PATH", at("bin").to_str()),
    ]);
    (dir, env, Real::default())
}

#[test_id(t27h0du)]
#[test]
fn an_info_still_running_is_answered_as_unanswered_and_taken_once_it_ends() {
    let (dir, _env, host) = podman_host("read -r _ < gate");
    let gate = dir.path().join("gate");
    let c = std::ffi::CString::new(gate.to_str().unwrap()).unwrap();
    // SAFETY: a NUL-terminated path inside this test's own directory.
    assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);

    let why = ask(&host, "images.read", "").err.unwrap();
    assert!(why.contains("has not answered yet"), "{why}");

    fs::write(&gate, "go\n").unwrap();
    let cap = std::time::Instant::now() + std::time::Duration::from_secs(30); // clock-safe: caps the wait for the info's answer
    let mut r = ask(&host, "images.read", "");
    while r.err.is_some() && std::time::Instant::now() < cap {
        // clock-safe: the same cap
        std::thread::yield_now();
        r = ask(&host, "images.read", "");
    }
    let seen: ImagesSeen = answered(&r);
    assert_eq!(
        seen.root,
        Some(dir.path().join("graph").to_string_lossy().into())
    );
}

#[test_id(tgf7trt)]
#[test]
fn an_info_that_failed_once_is_asked_again_before_the_reading_is_answered() {
    let (_dir, _env, host) = podman_host("[ -e cold ] || { : > cold; exit 1; }");
    let seen: ImagesSeen = answered(&ask(&host, "images.read", ""));
    assert!(seen.root.is_some());
}

#[test_id(tn3krs8)]
#[test]
fn a_config_changed_under_a_running_instance_is_read_by_the_next_message() {
    let (dir, _env, host) = podman_host(":");
    let seen: ImagesSeen = answered(&ask(&host, "images.read", ""));
    assert_eq!(seen.backend.as_deref(), Some("podman"));
    spira_config::process::fixture_toml(
        dir.path(),
        &[
            ("SPIRA_RUN", &dir.path().join("run").to_string_lossy()),
            ("SPIRA_CONTAINER_BACKEND", "docker"),
            ("SPIRA_DOCKER_HOST", ENDPOINT),
        ],
    );
    let seen: ImagesSeen = answered(&ask(&host, "images.read", ""));
    assert_eq!(seen.backend.as_deref(), Some("docker"));
}

#[test_id(tlyjro9)]
#[test]
fn a_count_that_failed_is_not_run_again_within_the_same_reading() {
    let (dir, _env, host) = podman_host(":");
    testkit::write_exe(
        dir.path().join("bin/podman"),
        &format!(
            "#!/bin/sh\ncase \"$1\" in\ninfo) echo '{}' ;;\nimages) echo x >> '{}'; exit 1 ;;\nesac\n",
            dir.path().join("graph").display(),
            dir.path().join("counts").display(),
        ),
    );
    let why = ask(&host, "images.read", "").err.unwrap();
    assert!(why.contains("podman images failed: "), "{why}");
    assert_eq!(lines(&dir.path().join("counts")), ["x"]);
}
