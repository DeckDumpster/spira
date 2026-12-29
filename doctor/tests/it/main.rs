//! The disk-placement check's container-store roots come from the declared backend: each
//! direction runs the declared backend's scripted client and a sentinel for the other one.

#[macro_use]
extern crate spira_test_id;

use doctor::ports::World;
use doctor::real::Real;
use std::path::Path;

const ENDPOINT: &str = "unix:///run/fake/docker.sock";
const DOCKER_ROOT: &str = "fixture/docker-root";
const PODMAN_GRAPHROOT: &str = "fixture/podman-graphroot";
const PODMAN_VOLUMES: &str = "fixture/podman-volumes";

/// Writes `bin/docker` and `bin/podman`; `calls_<name>` in `dir` records each call.
fn clients(dir: &Path, docker_answers: bool, podman_answers: bool) {
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let docker = if docker_answers {
        format!(
            r#"#!/bin/sh
echo "$*" >> "{calls}/calls_docker"
[ "$1" = -H ] && [ "$2" = "{ENDPOINT}" ] && [ "$3 $4 $5" = "info --format {{{{.DockerRootDir}}}}" ] || exit 2
[ -z "${{DOCKER_HOST+x}}" ] && [ -z "${{DOCKER_CONTEXT+x}}" ] || exit 3
echo {DOCKER_ROOT}
"#,
            calls = dir.display()
        )
    } else {
        format!(
            "#!/bin/sh\necho \"$*\" >> \"{}/calls_docker\"\necho /sentinel/docker\n",
            dir.display()
        )
    };
    testkit::write_exe(bin.join("docker"), &docker);
    let podman = if podman_answers {
        format!(
            r#"#!/bin/sh
echo "$*" >> "{calls}/calls_podman"
case "$3" in
'{{{{.Store.GraphRoot}}}}') echo {PODMAN_GRAPHROOT} ;;
'{{{{.Store.VolumePath}}}}') echo {PODMAN_VOLUMES} ;;
*) exit 2 ;;
esac
"#,
            calls = dir.display()
        )
    } else {
        format!(
            "#!/bin/sh\necho \"$*\" >> \"{}/calls_podman\"\necho /sentinel/podman\n",
            dir.display()
        )
    };
    testkit::write_exe(bin.join("podman"), &podman);
    for n in ["calls_docker", "calls_podman"] {
        std::fs::write(dir.join(n), "").unwrap();
    }
}

fn config(dir: &Path, backend: &str, docker_host: &str) -> std::path::PathBuf {
    let text = spira_config::process::complete_fixture_text()
        .replace(
            "container_backend = \"podman\"",
            &format!("container_backend = \"{backend}\""),
        )
        .replace(
            "docker_host = \"\"",
            &format!("docker_host = \"{docker_host}\""),
        );
    let path = dir.join("fixture-config.toml");
    std::fs::write(&path, text).unwrap();
    path
}

/// Pins this process's config to `toml`; each test runs alone in its process.
fn pin(toml: &Path) {
    let mut env: std::collections::BTreeMap<String, String> = std::env::vars().collect();
    env.insert("SPIRA_TOML".into(), toml.display().to_string());
    spira_config::process::config_with(&env).expect("the fixture config resolves");
}

fn real(dir: &Path) -> Real {
    Real {
        home: dir.join("spira"),
        env: [
            ("PATH".to_string(), dir.join("bin").display().to_string()),
            ("DOCKER_HOST".to_string(), "tcp://ambient:1".to_string()),
            ("DOCKER_CONTEXT".to_string(), "ambient".to_string()),
        ]
        .into(),
        lc: String::new(),
        child_env: Vec::new(),
    }
}

fn calls(dir: &Path, which: &str) -> String {
    std::fs::read_to_string(dir.join(format!("calls_{which}"))).unwrap()
}

fn find(roots: &[(String, Option<std::path::PathBuf>)], name: &str) -> Option<Option<String>> {
    roots
        .iter()
        .find(|(n, _)| n == name)
        .map(|(_, p)| p.as_ref().map(|p| p.display().to_string()))
}

#[test_id(tc879zr)]
#[test]
fn a_docker_declaration_asks_the_declared_endpoint_for_its_root_and_never_runs_podman() {
    let t = testkit::TempDir::new("doctor-placement-docker");
    clients(&t, true, false);
    let toml = config(&t, "docker", ENDPOINT);
    pin(&toml);
    let roots = real(&t).placement_roots();
    assert_eq!(
        find(&roots, "docker root dir"),
        Some(Some(DOCKER_ROOT.into()))
    );
    assert_eq!(find(&roots, "podman graphroot"), None);
    assert_eq!(find(&roots, "podman volume path"), None);
    assert_eq!(calls(&t, "podman"), "");
    assert_eq!(
        calls(&t, "docker"),
        format!("-H {ENDPOINT} info --format {{{{.DockerRootDir}}}}\n")
    );
}

#[test_id(twtapn7)]
#[test]
fn a_podman_declaration_asks_podman_for_its_two_roots_and_never_runs_docker() {
    let t = testkit::TempDir::new("doctor-placement-podman");
    clients(&t, false, true);
    let toml = config(&t, "podman", "");
    pin(&toml);
    let roots = real(&t).placement_roots();
    assert_eq!(
        find(&roots, "podman graphroot"),
        Some(Some(PODMAN_GRAPHROOT.into()))
    );
    assert_eq!(
        find(&roots, "podman volume path"),
        Some(Some(PODMAN_VOLUMES.into()))
    );
    assert_eq!(find(&roots, "docker root dir"), None);
    assert_eq!(calls(&t, "docker"), "");
}

#[test_id(tm7jgje)]
#[test]
fn a_docker_declaration_without_an_endpoint_fails_naming_the_key_and_runs_no_client() {
    let t = testkit::TempDir::new("doctor-placement-refused");
    clients(&t, false, false);
    let toml = config(&t, "docker", "");
    pin(&toml);
    let lines = doctor::check_disk_placement(&real(&t));
    let refused: Vec<_> = lines
        .iter()
        .filter(|l| l.level == doctor::Level::Fail && l.msg.contains("SPIRA_DOCKER_HOST"))
        .collect();
    assert_eq!(refused.len(), 1, "{lines:?}");
    assert!(
        lines.iter().any(|l| l.msg.contains("SPIRA_CARGO_HOME")),
        "the configured roots are still judged: {lines:?}"
    );
    assert!(!lines.iter().any(|l| l.msg.contains("podman")), "{lines:?}");
    assert_eq!(
        (calls(&t, "docker"), calls(&t, "podman")),
        (String::new(), String::new())
    );
}

#[test_id(t7wivr3)]
#[test]
fn a_config_that_sets_the_metrics_store_makes_an_absent_podman_fatal() {
    let t = testkit::TempDir::new("doctor-metrics-stack");
    let toml = config(&t, "podman", "");
    let text = std::fs::read_to_string(&toml)
        .unwrap()
        .replace("metrics_data = \"\"", "metrics_data = \"/fixture/metrics\"");
    std::fs::write(&toml, text).unwrap();
    pin(&toml);
    let lines = doctor::check_metrics_stack(&real(&t));
    assert!(
        lines.len() == 1
            && lines[0].level == doctor::Level::Fail
            && lines[0].msg.contains("spira.metrics_data"),
        "{lines:?}"
    );
}

#[test_id(tddtjvy)]
#[test]
fn a_config_that_declares_docker_makes_an_absent_docker_fatal_for_the_metrics_store() {
    let t = testkit::TempDir::new("doctor-metrics-stack-docker");
    let toml = config(&t, "docker", ENDPOINT);
    let text = std::fs::read_to_string(&toml)
        .unwrap()
        .replace("metrics_data = \"\"", "metrics_data = \"/fixture/metrics\"");
    std::fs::write(&toml, text).unwrap();
    pin(&toml);
    let lines = doctor::check_metrics_stack(&real(&t));
    assert!(
        lines.len() == 1
            && lines[0].level == doctor::Level::Fail
            && lines[0].msg.contains("docker")
            && !lines[0].msg.contains("podman"),
        "{lines:?}"
    );
}

fn git(repo: &Path, args: &[&str]) {
    #[allow(
        clippy::disallowed_methods,
        reason = "test scaffolding: no scheduler task starts it"
    )]
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
}

/// A Rust repository on `main` holding `files`.
fn rust_checkout(repo: &Path, files: &[(&str, &str)]) {
    std::fs::create_dir_all(repo).unwrap();
    for (name, text) in [("Cargo.toml", "[workspace]\n")].iter().chain(files) {
        let to = repo.join(name);
        std::fs::create_dir_all(to.parent().unwrap()).unwrap();
        std::fs::write(to, text).unwrap();
    }
    git(repo, &["init", "-q", "-b", "main"]);
    git(repo, &["add", "-A"]);
    git(repo, &["commit", "-qm", "seed"]);
}

/// The installer's preflight over real repositories and the real `gate`. It goes on when `doctor`
/// finds no FAIL, so each product repository's trouble has to be a warning.
#[test_id(tk0vu1x)]
#[test]
fn an_installers_preflight_only_warns_about_product_repositories() {
    use testkit::ClearedEnv as _;
    let t = testkit::TempDir::new("doctor-product-repos");
    let (home, release) = (t.join("home"), t.join("release"));
    std::fs::create_dir_all(release.join("bin")).unwrap();
    std::fs::create_dir_all(&home).unwrap();
    let spira = testkit::manifest_dir().join("../spira");
    std::os::unix::fs::symlink(&spira, release.join("spira")).unwrap();
    for bin in ["gate", "spira-config"] {
        std::os::unix::fs::symlink(testkit::bin_exe(bin), release.join("bin").join(bin)).unwrap();
    }
    testkit::write_exe(release.join("bin/spira-lc"), "#!/bin/sh\nexit 1\n");

    let tier = "[tier.unit]\nargv = [\"true\"]\n";
    let served = format!("ci_entry = \"true\"\ndefault = [\"unit\"]\n{tier}");
    rust_checkout(&t.join("served"), &[(".spira/testenv.toml", &served)]);
    rust_checkout(
        &t.join("broken"),
        &[(".spira/testenv.toml", "ci_entry = [")],
    );
    rust_checkout(&t.join("bare"), &[]);

    let config = t.join("config.toml");
    let mut text = spira_config::process::complete_fixture_text()
        .replace("home_repo = \"spira\"", "home_repo = \"harness\"")
        .replace(
            "repo_map = \"",
            &format!("repo_map = \"{}", t.join("no-map").display()),
        );
    for name in ["served", "broken", "missing", "bare"] {
        text.push_str(&format!(
            "\n[repo.{name}]\npath = \"{}\"\nmode = \"queue.local\"\nbase = \"main\"\n",
            t.join(name).display()
        ));
    }
    std::fs::write(&config, text).unwrap();

    #[allow(
        clippy::disallowed_methods,
        reason = "test scaffolding: no scheduler task starts it"
    )]
    let out = std::process::Command::new(testkit::bin_exe("doctor"))
        .env_cleared()
        .env("HOME", &home)
        .env("PATH", testkit::script_path())
        .env("SPIRA_TOML", &config)
        .env("SPIRA_RELEASE", &release)
        .env("SPIRA_DOCTOR_INSTALLING", "1")
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stdout);
    let section: Vec<&str> = said
        .lines()
        .skip_while(|l| *l != "gate compile check")
        .skip(1)
        .take_while(|l| !l.is_empty())
        .filter(|l| !l.starts_with("        "))
        .map(str::trim)
        .collect();
    let of = |name: &str| {
        let tag = format!("{name}: ");
        section
            .iter()
            .filter(|l| l.contains(&tag))
            .map(|l| l.split_whitespace().next().unwrap())
            .collect::<Vec<_>>()
    };
    assert_eq!(of("served"), ["ok"], "{said}");
    for (name, why) in [
        ("broken", "gate definition does not resolve"),
        ("missing", "is not on disk"),
        ("bare", "no reachable compile check"),
    ] {
        assert_eq!(of(name), ["warn"], "{name}: {said}");
        let line = section.iter().find(|l| l.contains(&format!("{name}: ")));
        assert!(line.is_some_and(|l| l.contains(why)), "{name}: {said}");
    }
    assert!(!section.iter().any(|l| l.starts_with("FAIL")), "{said}");
}
