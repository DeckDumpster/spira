//! A round of a repository with a check policy: each registered round check runs once on the
//! round VM, in its own image, with the fixtures it names mounted read-only.

use std::fs;
use std::path::Path;

use spira_config::check_policy::{fixture_env, Check, RoundRun};

use crate::run::shell_quote;

/// Where the staged fixtures are pushed to on the VM, relative to its home.
pub const REMOTE_FIXTURES: &str = "round-fixtures";

/// The results subdirectory the fixtures are staged in on the host.
pub const STAGED_FIXTURES: &str = "staged-fixtures";

pub fn read(file: &str) -> Result<RoundRun, String> {
    let text =
        fs::read_to_string(file).map_err(|e| format!("round-vm run: --policy-run {file}: {e}"))?;
    let run: RoundRun = serde_json::from_str(&text)
        .map_err(|e| format!("round-vm run: --policy-run {file}: {e}"))?;
    if run.checks.is_empty() {
        return Err(format!(
            "round-vm run: --policy-run {file}: no round check to run"
        ));
    }
    Ok(run)
}

fn copy_tree(from: &Path, to: &Path) -> Result<(), String> {
    let meta = fs::symlink_metadata(from).map_err(|e| format!("{}: {e}", from.display()))?;
    if meta.is_dir() {
        fs::create_dir_all(to).map_err(|e| format!("{}: {e}", to.display()))?;
        for e in fs::read_dir(from).map_err(|e| format!("{}: {e}", from.display()))? {
            let e = e.map_err(|e| format!("{}: {e}", from.display()))?;
            copy_tree(&e.path(), &to.join(e.file_name()))?;
        }
        Ok(())
    } else if meta.is_file() {
        fs::copy(from, to)
            .map(|_| ())
            .map_err(|e| format!("{}: {e}", from.display()))
    } else {
        Err(format!("{} is neither a file nor a directory", from.display()))
    }
}

/// Copies each fixture into `into/<name>` and checks the copy against its registered digest: what
/// is pushed to the VM is exactly what was verified.
pub fn stage(run: &RoundRun, into: &Path) -> Result<(), String> {
    let _ = fs::remove_dir_all(into);
    fs::create_dir_all(into).map_err(|e| format!("{}: {e}", into.display()))?;
    for f in &run.fixtures {
        let copy = into.join(&f.name);
        copy_tree(Path::new(&f.path), &copy)
            .map_err(|e| format!("fixture {}: cannot be read: {e}", f.name))?;
        match spira_config::check_policy::digest_path(&copy) {
            Ok(d) if d == f.sha256 => {}
            Ok(d) => {
                return Err(format!(
                    "fixture {}: registered digest {} but {} holds {d}",
                    f.name, f.sha256, f.path
                ))
            }
            Err(e) => return Err(format!("fixture {}: {e}", f.name)),
        }
    }
    Ok(())
}

fn guest_fixture(name: &str) -> String {
    format!("{}/{name}", system_paths::guest::FOREIGN_FIXTURES)
}

fn invocation(c: &Check) -> String {
    let argv: Vec<String> = c.argv.iter().map(|a| shell_quote(a)).collect();
    let timeout = c
        .timeout
        .map_or(String::new(), |t| format!("timeout -k 5 {t} "));
    if !c.needs.is_empty() {
        let env: Vec<String> = c
            .env
            .iter()
            .map(|(k, v)| shell_quote(&format!("{k}={v}")))
            .collect();
        return format!("{timeout}env {} {}", env.join(" "), argv.join(" "));
    }
    let mut words = vec![
        "ctr run --rm --pids-limit \"$pids_limit\" -v \"$PWD:/work:Z\" -w /work".to_string(),
    ];
    for n in &c.fixtures {
        words.push(format!(
            "-v \"$fx/{n}:{}:ro,z\" -e {}",
            guest_fixture(n),
            shell_quote(&format!("{}={}", fixture_env(n), guest_fixture(n)))
        ));
    }
    for (k, v) in &c.env {
        words.push(format!("-e {}", shell_quote(&format!("{k}={v}"))));
    }
    words.push(shell_quote(&c.image));
    words.extend(argv);
    format!("{timeout}{}", words.join(" "))
}

/// The client the entry starts containers with: the backend the pass exported, never a default.
const CLIENT: &str = r#"ctr() {
    case "${SPIRA_CONTAINER_BACKEND:?}" in
        podman) podman "$@" ;;
        docker) env -u DOCKER_HOST -u DOCKER_CONTEXT -u DOCKER_TLS_VERIFY -u DOCKER_CERT_PATH -u DOCKER_API_VERSION "DOCKER_CONFIG=$HOME/docker-config" docker -H "${SPIRA_DOCKER_HOST:?}" "$@" ;;
        *) echo "container backend $SPIRA_CONTAINER_BACKEND is not podman or docker" >&2; return 1 ;;
    esac
}
"#;

/// The entry the round VM runs in the tree's clone: each check, then its `check.<name>.result`
/// (`<status> <secs> <rc>`, `fault` for a cut or an image that would not start) and
/// `check.<name>.out`. It exits 0 when every check is ok, 1 when one is red, 3 on a fault.
pub fn entry(run: &RoundRun) -> String {
    let mut s = format!(
        "set -u\nres=\"$HOME/round-work/.runtime/spira/batch-results\"; fx=\"$HOME/round-fixtures\"\ntrap 'rm -rf \"$fx\"' EXIT\nworst=0\n{CLIENT}"
    );
    for c in &run.checks {
        let (out, result) = (
            RoundRun::output_file(&c.name),
            RoundRun::result_file(&c.name),
        );
        let direct = !c.needs.is_empty();
        s.push_str(&format!(
            "t0=$(date +%s); rc=0\n{}{} > \"$res/{out}\" 2>&1 || rc=$?\nelapsed=$(( $(date +%s) - t0 ))\ncase \"$rc\" in 0) st=ok;; 124|137{}) st=fault;; *) st=red;; esac\nprintf '%s %s %s\\n' \"$st\" \"$elapsed\" \"$rc\" > \"$res/{result}\"\ncase \"$st\" in fault) worst=3;; red) [ \"$worst\" -eq 0 ] && worst=1;; esac\n",
            if direct {
                String::new()
            } else {
                format!(
                    "ctr pull --quiet {} > \"$res/{out}\" 2>&1 || rc=125\n[ \"$rc\" -ne 0 ] || ",
                    shell_quote(&c.image)
                )
            },
            invocation(c),
            if direct { "" } else { "|125" },
        ));
    }
    s.push_str("exit \"$worst\"\n");
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use spira_config::check_policy::{CheckPolicy, Fixture};

    fn run(fixture: &Path) -> RoundRun {
        let digest = spira_config::check_policy::digest_path(fixture).unwrap();
        let p = CheckPolicy::parse(
            "r",
            &format!(
                "[[check]]\nname = \"fast\"\nargv = [\"true\"]\nimage = \"i\"\n[[round_check]]\nname = \"slow\"\nargv = [\"sh\", \"-c\", \"cat $SPIRA_FIXTURE_DATA\"]\nimage = \"img:1\"\nfixtures = [\"data\"]\nenv = {{ K = \"it's\" }}\n[[fixture]]\nname = \"data\"\npath = \"{}\"\nsha256 = \"{digest}\"\n",
                fixture.display()
            ),
        )
        .unwrap();
        p.round_run()
    }

    #[test_id(tusovzo)]
    #[test]
    fn a_check_runs_in_its_image_with_its_fixture_read_only_and_leaves_its_own_result() {
        let d = testkit::TempDir::new("policy-run-entry");
        let f = d.path().join("data");
        fs::write(&f, "x").unwrap();
        let e = entry(&run(&f));
        assert!(e.contains("ctr pull --quiet 'img:1'"), "{e}");
        assert!(
            e.contains(&format!("-v \"$fx/data:{}:ro,z\"", guest_fixture("data"))),
            "{e}"
        );
        assert!(e.contains("-e 'K=it'\\''s'"), "{e}");
        assert!(e.contains("check.slow.result") && e.contains("check.slow.out"), "{e}");
        assert!(!e.contains("check.fast"), "a gate check is not run unless it is a round check");
        assert!(e.contains("rm -rf \"$fx\""), "the staged fixtures are removed");
    }

    #[test_id(tynyu0r)]
    #[test]
    fn a_check_entry_starts_its_containers_on_the_exported_backend_and_endpoint_only() {
        let d = testkit::TempDir::new("policy-run-docker");
        let f = d.path().join("data");
        fs::write(&f, "x").unwrap();
        let state = testkit::TempDir::new("policy-run-docker-state");
        let log = state.path().join("calls");
        testkit::write_exe(
            state.path().join("docker"),
            &format!("#!/bin/sh\necho \"$*\" >> {}\n", log.display()),
        );
        testkit::write_exe(
            state.path().join("podman"),
            &format!("#!/bin/sh\necho podman >> {}.podman\n", log.display()),
        );
        let home = testkit::TempDir::new("policy-run-docker-home");
        fs::create_dir_all(home.path().join("round-work/.runtime/spira/batch-results")).unwrap();
        let path = format!(
            "{}:{}",
            state.path().display(),
            system_paths::SYSTEM_PATH_MIN
        );
        let status = std::process::Command::new("bash")
            .args(["-c", &entry(&run(&f))])
            .env_clear()
            .env("HOME", home.path())
            .env("PATH", path)
            .env("pids_limit", "64")
            .env("SPIRA_CONTAINER_BACKEND", "docker")
            .env("SPIRA_DOCKER_HOST", "unix:///run/fake/docker.sock")
            .status()
            .unwrap();
        assert!(status.success());
        let calls = fs::read_to_string(&log).unwrap();
        assert_eq!(calls.lines().count(), 2, "{calls}");
        assert!(
            calls
                .lines()
                .all(|l| l.starts_with("-H unix:///run/fake/docker.sock ")),
            "{calls}"
        );
        assert!(!state.path().join("calls.podman").exists());
    }

    #[test_id(tndltoc)]
    #[test]
    fn a_policy_run_is_the_vm_entry_run_in_the_clone_and_takes_no_ci_entry() {
        let d = testkit::TempDir::new("policy-run-args");
        let f = d.path().join("data");
        fs::write(&f, "x").unwrap();
        let spec = d.path().join("run.json");
        fs::write(&spec, serde_json::to_string(&run(&f)).unwrap()).unwrap();
        let args = |extra: &[&str]| {
            let mut a: Vec<String> = ["tree", "--policy-run", spec.to_str().unwrap()]
                .map(String::from)
                .into();
            a.extend(extra.iter().map(|s| s.to_string()));
            crate::run::parse_run_args(&a)
        };
        let ok = args(&[]).unwrap();
        assert_eq!(ok.ci_image.as_deref(), Some(crate::run::ON_HOST));
        assert!(ok.ci_entry.unwrap().contains("check.slow.result"));
        let e = args(&["--ci-entry", "x"]).unwrap_err();
        assert!(e.contains("--policy-run") && e.contains("--ci-entry"), "{e}");
    }

    #[test_id(t8t3qtr)]
    #[test]
    fn staging_verifies_the_copy_that_is_pushed_and_refuses_another_digest() {
        let d = testkit::TempDir::new("policy-run-stage");
        let f = d.path().join("data");
        fs::create_dir(&f).unwrap();
        fs::write(f.join("a"), "one").unwrap();
        let r = run(&f);
        let staged = d.path().join("staged");
        stage(&r, &staged).unwrap();
        assert_eq!(fs::read_to_string(staged.join("data/a")).unwrap(), "one");
        fs::write(f.join("a"), "two").unwrap();
        let e = stage(&r, &staged).unwrap_err();
        assert!(e.contains("fixture data") && e.contains(&r.fixtures[0].sha256), "{e}");
        let _: &Fixture = &r.fixtures[0];
    }
}
