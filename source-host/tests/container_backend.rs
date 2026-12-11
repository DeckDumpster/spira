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
