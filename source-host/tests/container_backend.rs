//! The host's real spawn path against scripted container clients: the declared backend answers
//! and the other one is a sentinel that records any call it gets.

#[macro_use]
extern crate spira_test_id;

use std::fs;
use std::io::Write as _;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::{Duration, Instant};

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
            "#!/bin/sh\n{check}\necho \"$*\" >> '{log}'\n[ \"$1\" = -H ] && shift 2\ncase \"$1\" in\ninfo) echo '{root}' ;;\nimages) printf '{images}' ;;\nimage) if [ \"$2\" = inspect ]; then echo '[]'; fi ;;\nesac\n",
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
        because: None,
    };
    let mut out = vec![];
    let line = format!("{}\n", serde_json::to_string(&request).unwrap());
    serve(line.as_bytes(), &mut out, &At(5_000), host, 1).unwrap();
    serde_json::from_slice(&out).unwrap()
}

/// Asks until `whole` holds of the reply: a client slower than the host's own wait leaves a reading
/// without its answer, and a later one takes it. The last reply is the caller's to judge.
fn ask_until(host: &Real, fact: &str, input: &str, whole: impl Fn(&Response) -> bool) -> Response {
    let cap = Instant::now() + Duration::from_secs(30); // clock-safe: caps the wait for the client's answer
    loop {
        let r = ask(host, fact, input);
        // clock-safe: the same cap
        if whole(&r) || Instant::now() >= cap {
            return r;
        }
        std::thread::yield_now();
    }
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
            ("SPIRA_CONTAINER_CLEANUP", "spira"),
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
    let disk: DiskSeen = answered(&ask_until(
        &host,
        "disk.read",
        &serde_json::json!({ "paths": [configured] }).to_string(),
        |r| answered::<DiskSeen>(r).paths.len() == 3,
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

    let images: ImagesSeen = answered(&ask_until(&host, "images.read", "", |r| r.err.is_none()));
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
    let mut expected = vec![
        said(&format!("info --format {info}")),
        said("images --quiet --filter dangling=true"),
        "target-reap".to_string(),
        said("images --all --quiet --no-trunc"),
        said("image inspect x"),
        said("image prune -f"),
        said("volume prune -f --filter label=spira.throwaway=1"),
    ];
    if declared == "podman" {
        expected.insert(2, said("system df -v"));
    }
    assert_eq!(lines(&calls), expected);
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
    let r = ask_until(&host, "images.read", "", |r| r.err.is_none());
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

/// Docker's image store on disk, one directory an image holding its `tags` and `digests`, with the
/// documented selection: `image prune` without `-a` removes every image that has no tag.
const STORE_CLIENT: &str = r#"#!/bin/sh
echo "$*" >> '@CALLS@'
[ "$1" = -H ] && shift 2
S='@STORE@'
list() {
    sep=
    printf '['
    while read -r l; do printf '%s"%s"' "$sep" "$l"; sep=,; done < "$1"
    printf ']'
}
case "$1 $2" in
"images --all") for d in "$S"/*; do [ -d "$d" ] && echo "sha256:${d##*/}"; done ;;
"image inspect")
    shift 2
    sep=
    printf '['
    for i; do
        d="$S/${i#sha256:}"
        printf '%s{"Id":"%s","RepoTags":' "$sep" "$i"; list "$d/tags"
        printf ',"RepoDigests":'; list "$d/digests"; printf '}'
        sep=,
    done
    echo ']' ;;
"image tag") echo "$4" >> "$S/${3#sha256:}/tags" ;;
"image rm")
    for d in "$S"/*; do
        grep -qxF "$3" "$d/tags" || continue
        grep -vxF "$3" "$d/tags" > "$d/left"
        mv "$d/left" "$d/tags"
        [ -s "$d/tags" ] || rm -r "$d"
    done ;;
"image prune") for d in "$S"/*; do [ -s "$d/tags" ] || rm -r "$d"; done ;;
esac
exit 0
"#;

fn pinned(name: &str, hex: char) -> String {
    format!(
        "registry.example/{name}@sha256:{}",
        hex.to_string().repeat(64)
    )
}

/// A host whose declared backend holds its images in `store`, with `policies` registered.
struct Disk {
    dir: testkit::TempDir,
    _env: testkit::EnvGuard,
    host: Real,
}

impl Disk {
    fn new(backend: &str, cleanup: &str, policies: &str) -> Disk {
        let path = std::env::var("PATH").unwrap_or_default();
        let dir = testkit::TempDir::new("source-host-prune");
        let at = |p: &str| dir.path().join(p);
        for d in ["bin", "release/bin", "run", "store"] {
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
        testkit::write_exe(
            at("bin").join(backend),
            &STORE_CLIENT
                .replace("@CALLS@", &calls.to_string_lossy())
                .replace("@STORE@", &at("store").to_string_lossy()),
        );
        let toml = spira_config::process::fixture_toml(
            dir.path(),
            &[
                ("SPIRA_RUN", &at("run").to_string_lossy()),
                ("SPIRA_CONTAINER_BACKEND", backend),
                ("SPIRA_DOCKER_HOST", ENDPOINT),
                ("SPIRA_CONTAINER_CLEANUP", cleanup),
            ],
        );
        let mut text = fs::read_to_string(&toml).unwrap();
        text.push_str(policies);
        fs::write(&toml, text).unwrap();
        let env = testkit::env(&[
            (spira_config::process::TOML_ENV, toml.to_str()),
            (spira_config::RELEASE_ENV, at("release").to_str()),
            (
                "PATH",
                Some(&format!("{}:{path}", at("bin").to_string_lossy())),
            ),
        ]);
        Disk {
            dir,
            _env: env,
            host: Real::default(),
        }
    }

    /// Holds `image` by digest alone, as a preload does, plus any `tags`.
    fn load(&self, image: &str, tags: &str) {
        let hex = image.rsplit(':').next().unwrap();
        let d = self.dir.path().join("store").join(hex);
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join("digests"), format!("{image}\n")).unwrap();
        fs::write(d.join("tags"), tags).unwrap();
    }

    fn resolves(&self, image: &str) -> bool {
        fs::read_dir(self.dir.path().join("store"))
            .unwrap()
            .any(|d| {
                lines(&d.unwrap().path().join("digests"))
                    .iter()
                    .any(|l| l == image)
            })
    }

    fn prune(&self) -> Response {
        ask(&self.host, "host.disk.prune", r#"{"path":"store"}"#)
    }

    fn calls(&self) -> Vec<String> {
        lines(&self.dir.path().join("calls"))
    }

    fn called(&self, end: &str) -> bool {
        self.calls().iter().any(|c| c.ends_with(end))
    }
}

/// An offline `queue.local` repository naming `check` and `round`, and one that names `online`
/// under no isolation profile.
fn policies(check: &str, round: &str, online: &str) -> String {
    format!(
        r#"
[repo.scratch]
path = "scratch"
mode = "queue.local"
[repo.scratch.check_policy]
isolation = "offline"
[[repo.scratch.check_policy.check]]
name = "lint"
argv = ["true"]
image = "{check}"
[[repo.scratch.check_policy.round_check]]
name = "full"
argv = ["true"]
image = "{round}"

[repo.online]
path = "online"
mode = "push"
[[repo.online.check_policy.check]]
name = "lint"
argv = ["true"]
image = "{online}"
"#
    )
}

fn keeps_the_offline_images(backend: &str) {
    let (p, q, online, u) = (
        pinned("img", 'a'),
        pinned("round", 'b'),
        pinned("online", 'c'),
        pinned("unrelated", 'd'),
    );
    let disk = Disk::new(backend, "spira", &policies(&p, &q, &online));
    for image in [&p, &q, &online, &u] {
        disk.load(image, "");
    }
    let pruned = disk.prune();
    assert_eq!(pruned.err, None);
    assert!(disk.resolves(&p), "a check's image was removed");
    assert!(disk.resolves(&q), "a round check's image was removed");
    assert!(!disk.resolves(&online), "no offline policy names it");
    assert!(!disk.resolves(&u), "an unrelated dangling image stayed");
    assert!(
        disk.called("volume prune -f --filter label=spira.throwaway=1"),
        "{:?}",
        disk.calls()
    );
}

#[test_id(t0e71mo)]
#[test]
fn docker_prune_keeps_every_offline_policys_image_and_removes_the_rest() {
    keeps_the_offline_images("docker");
}

#[test_id(tolk2p1)]
#[test]
fn podman_prune_keeps_every_offline_policys_image_and_removes_the_rest() {
    keeps_the_offline_images("podman");
}

#[test_id(t7olgv8)]
#[test]
fn an_image_its_policy_stops_naming_is_removed_by_the_next_prune() {
    let (p, moved) = (pinned("img", 'a'), pinned("img", 'e'));
    let disk = Disk::new("podman", "spira", &policies(&p, &p, &p));
    disk.load(&p, "");
    assert_eq!(disk.prune().err, None);
    assert!(disk.resolves(&p));

    let toml = disk.dir.path().join(spira_config::FILE_NAME);
    let text = fs::read_to_string(&toml).unwrap().replace(&p, &moved);
    fs::write(&toml, text).unwrap();
    disk.load(&moved, "");
    assert_eq!(disk.prune().err, None);
    assert!(disk.resolves(&moved));
    assert!(!disk.resolves(&p), "the superseded image was kept for good");
}

#[test_id(thps2v0)]
#[test]
fn a_policy_unreadable_when_the_prune_reads_it_removes_no_image_and_is_named() {
    let (p, u) = (pinned("img", 'a'), pinned("unrelated", 'd'));
    let disk = Disk::new("podman", "spira", &policies(&p, &p, &p));
    disk.load(&p, "");
    disk.load(&u, "");
    // The file breaks while the step runs: a document broken before it is refused whole.
    let toml = disk.dir.path().join(spira_config::FILE_NAME);
    testkit::write_exe(
        disk.dir.path().join("release/bin/target-reap"),
        &format!(
            "#!/bin/sh\necho target-reap >> '{}'\necho '[repo.scratch.check_policy.broken]' >> '{}'\n",
            disk.dir.path().join("calls").display(),
            toml.display(),
        ),
    );
    let why = disk.prune().err.expect("the step is refused");
    assert!(why.contains("check policies"), "{why}");
    assert!(why.contains("repo.scratch.check_policy"), "{why}");
    assert!(disk.resolves(&p) && disk.resolves(&u));
    assert_eq!(
        disk.calls(),
        [
            "system df -v",
            "target-reap",
            "volume prune -f --filter label=spira.throwaway=1"
        ]
    );
}

#[test_id(t7gkw0g)]
#[test]
fn external_cleanup_reaps_build_targets_and_never_calls_the_container_client() {
    let (p, u) = (pinned("img", 'a'), pinned("unrelated", 'd'));
    let disk = Disk::new("podman", "external", &policies(&p, &p, &p));
    disk.load(&p, "");
    disk.load(&u, "");
    let pruned = disk.prune();
    assert_eq!(pruned.err, None);
    let said = pruned.ok.unwrap();
    assert!(said.contains("belongs to the deployment"), "{said}");
    assert_eq!(disk.calls(), ["target-reap"]);
    assert!(disk.resolves(&p) && disk.resolves(&u));
}

#[test_id(t1jqzdl)]
#[test]
fn a_policy_broken_before_the_step_refuses_it_whole_and_removes_no_image() {
    let p = pinned("img", 'a');
    let broken = policies(&p, &p, &p).replace("name = \"full\"", "name = \"full\"\nbogus = 1");
    let disk = Disk::new("podman", "spira", &broken);
    disk.load(&p, "");
    let why = disk.prune().err.expect("the step is refused");
    assert!(why.contains("repo.scratch.check_policy"), "{why}");
    assert!(disk.resolves(&p));
    assert_eq!(disk.calls(), Vec::<String>::new());
}

#[test_id(tz1ow4w)]
#[test]
fn an_image_that_cannot_be_kept_stops_the_image_prune_and_not_the_volume_prune() {
    let (p, u) = (pinned("img", 'a'), pinned("unrelated", 'd'));
    let disk = Disk::new("podman", "spira", &policies(&p, &p, &p));
    disk.load(&p, "");
    disk.load(&u, "");
    let client = disk.dir.path().join("bin/podman");
    let script = fs::read_to_string(&client)
        .unwrap()
        .replace("\"image tag\") echo", "\"image tag\") exit 1; echo");
    testkit::write_exe(client, &script);
    let why = disk.prune().err.expect("the step is refused");
    assert!(why.contains("keeping the offline images"), "{why}");
    assert!(disk.resolves(&p) && disk.resolves(&u));
    assert!(!disk.called("image prune -f"), "{:?}", disk.calls());
    assert!(
        disk.called("volume prune -f --filter label=spira.throwaway=1"),
        "{:?}",
        disk.calls()
    );
}

/// A `Real` host whose podman is `script`, run from the fixture's own directory with
/// `@GRAPH@` replaced by the root it names.
fn scripted(script: &str) -> (testkit::TempDir, testkit::EnvGuard, std::ffi::OsString) {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let dir = testkit::TempDir::new("source-host-scripted");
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
            "#!/bin/sh\nPATH='{}'\ncd '{}'\n{}",
            path.to_string_lossy(),
            dir.path().display(),
            script.replace("@GRAPH@", &at("graph").to_string_lossy()),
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
    (dir, env, path)
}

/// Waits for `done`, for no longer than `cap`; whether it happened.
fn awaited(cap: Duration, mut done: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + cap; // clock-safe: caps the wait for a signal
    while !done() {
        if Instant::now() >= end {
            // clock-safe: the same cap
            return false;
        }
        std::thread::yield_now();
    }
    true
}

/// Waits for what the code under test does next; the test's own deadline ends a wait that never ends.
fn until(mut done: impl FnMut() -> bool) {
    while !done() {
        std::thread::yield_now();
    }
}

fn threads_and_pipes() -> (usize, usize) {
    use std::os::unix::fs::FileTypeExt;
    let threads = spira_provider_sdk::thread::ids().unwrap().len();
    let pipes = fs::read_dir(Path::new(system_paths::DEV).join("fd"))
        .unwrap()
        .flatten()
        .filter_map(|f| fs::metadata(f.path()).ok())
        .filter(|m| m.file_type().is_fifo())
        .count();
    (threads, pipes)
}

fn gone(pid_file: &Path) -> bool {
    let pid = fs::read_to_string(pid_file).unwrap();
    !spira_provider_sdk::process::exists_named(pid.trim())
}

/// The first three counts are, in turn: one that exits leaving a detached process on its output,
/// one that runs on with a child outside its group on its output, and one merely slow. The next
/// two answer, and every later one is slow.
const STUCK: &str = r#"case "$1" in
info) echo '@GRAPH@' ;;
images)
    n=1
    while ! mkdir "call$n" 2>/dev/null; do n=$((n + 1)); done
    case $n in
    1) mkfifo said
       setsid sh -c 'echo $$ > said; exec sleep 120' &
       read -r pid < said
       echo "$pid" > detached.new && mv detached.new detached ;;
    2) echo $$ > client
       setsid sh -c 'echo $$ > child; : > ready; exec sleep 120' &
       wait ;;
    4|5) echo x ;;
    *) exec sleep 120 ;;
    esac ;;
esac
"#;

#[test_id(t4w5w70)]
#[test]
fn a_stuck_count_is_ended_at_its_bound_and_a_slow_one_is_answered_as_slow() {
    let (dir, _env, _) = scripted(STUCK);
    let at = |p: &str| dir.path().join(p);
    let before = threads_and_pipes();
    let cuts: Vec<_> = (0..3).map(|_| UnixStream::pair().unwrap()).collect();
    let hosts: Vec<Real> = cuts
        .iter()
        .map(|(_, r)| Real::cut_by(r.try_clone().unwrap()))
        .collect();
    let cut = |n: usize| (&cuts[n].0).write_all(b"x").unwrap();
    std::thread::scope(|s| {
        for (n, host) in hosts.iter().enumerate() {
            let r = s.spawn(move || ask(host, "images.read", ""));
            until(|| at(&format!("call{}", n + 1)).exists());
            match n {
                0 => until(|| at("detached").exists()),
                1 => until(|| at("ready").exists()),
                _ => {}
            }
            cut(n);
            drop(r);
        }
    });
    let quiet = || {
        let now = threads_and_pipes();
        now.0 <= before.0 && now.1 <= before.1
    };
    // A count's bound runs from its own start, and its thread ends only after saying how it ended.
    until(quiet);

    for host in &hosts[..2] {
        let read = || answered::<ImagesSeen>(&ask(host, "images.read", ""));
        let mut seen = read();
        // A count that outlasts one reading's wait is answered as slow until it ends.
        until(|| {
            if seen.dangling.is_none() {
                seen = read();
            }
            seen.dangling.is_some()
        });
        assert_eq!((seen.dangling, seen.slow), (Some(1), None));
    }
    until(quiet);
    until(|| gone(&at("client")) && gone(&at("child")));
    let detached = fs::read_to_string(at("detached")).unwrap();
    // SAFETY: the process this test's own script left behind.
    unsafe { libc::kill(detached.trim().parse().unwrap(), libc::SIGKILL) };

    let seen: ImagesSeen = std::thread::scope(|s| {
        let r = s.spawn(|| answered(&ask(&hosts[2], "images.read", "")));
        until(|| at("call6").exists());
        cut(2);
        r.join().unwrap()
    });
    assert_eq!(seen.dangling, None);
    assert_eq!(
        seen.slow.as_deref(),
        Some("podman images was cut off after 5000 ms")
    );
}

/// `info` is held on `gate` the first time, and each count takes longer than a reading waits.
const COLD: &str = r#"case "$1" in
info) [ -e asked ] || { : > asked; read -r _ < gate; }
      echo '@GRAPH@' ;;
images) sleep 3; echo x; : > counted ;;
esac
"#;

fn a_fresh_program_answers_by_its_second_read(disk_between: bool) {
    let (dir, _env, _) = scripted(COLD);
    let gate = dir.path().join("gate");
    let c = std::ffi::CString::new(gate.to_str().unwrap()).unwrap();
    // SAFETY: a NUL-terminated path inside this test's own directory.
    assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
    let host = Real::default();

    let why = ask(&host, "images.read", "").err.unwrap();
    assert!(why.contains("podman info has not answered yet"), "{why}");
    fs::write(&gate, "go\n").unwrap();
    // A count asked for by now has ended; one asked for only by the next read cannot have.
    awaited(Duration::from_secs(4), || {
        dir.path().join("counted").exists()
    });
    if disk_between {
        let disk: DiskSeen = answered(&ask(&host, "disk.read", r#"{"paths":[]}"#));
        assert_eq!(disk.backend_refused, None);
    }

    let seen: ImagesSeen = answered(&ask(&host, "images.read", ""));
    assert_eq!(
        (seen.root, seen.dangling),
        (
            Some(dir.path().join("graph").to_string_lossy().into()),
            Some(1)
        )
    );
}

#[test_id(tt9gf98)]
#[test]
fn a_fresh_program_has_the_root_and_the_count_by_its_second_read() {
    a_fresh_program_answers_by_its_second_read(false);
}

#[test_id(tp779io)]
#[test]
fn a_root_taken_by_the_disk_read_still_leaves_the_count_for_the_next_read() {
    a_fresh_program_answers_by_its_second_read(true);
}

#[test_id(tdx9h8l)]
#[test]
fn a_count_that_exited_nonzero_is_an_error_even_with_its_output_held_past_the_bound() {
    let (dir, _env, _) = scripted(
        r#"case "$1" in
info) echo '@GRAPH@' ;;
images) setsid sleep 120 & echo $! >> held
        echo broken >&2
        exit 1 ;;
esac
"#,
    );
    let host = Real::default();
    let began = Instant::now(); // clock-safe: the real bound is what is proved
    assert!(ask(&host, "images.read", "").err.is_some());
    let past = Duration::from_millis(5_500);
    std::thread::sleep(past.saturating_sub(began.elapsed())); // clock-safe: waits out the call bound
    let second = ask(&host, "images.read", "");
    for pid in lines(&dir.path().join("held")) {
        // SAFETY: the processes this test's own script left behind.
        unsafe { libc::kill(pid.parse().unwrap(), libc::SIGKILL) };
    }
    let why = second.err.expect("a failed command is not a slow one");
    assert!(
        why.contains("exit status: 1") && why.contains("broken"),
        "{why}"
    );
}

#[test_id(tgj0u4v)]
#[test]
fn the_program_is_in_the_life_its_scheduler_named() {
    let _env = testkit::env(&[(runtime::programs::LIFE_ENV, Some("scheduler-9"))]);
    assert_eq!(source_host::Host::life(&Real::default()), "scheduler-9");
}
