use std::path::{Path, PathBuf};
use std::process::Command;

/// Stands in for testenv, which needs a container runtime: it says what it was given and from
/// where, then answers with the verdict the fixture left in `verdict`.
const TESTENV: &str = "#!/bin/sh\necho \"testenv $* in $(pwd -P)\"\nread -r rc line < \"$(dirname \"$0\")/verdict\"\necho \"VERDICT $line\"\nexit \"$rc\"\n";

struct World {
    dir: testkit::TempDir,
    repo: PathBuf,
    toml: PathBuf,
}

impl World {
    /// A registered repository with a committed change, no test sandbox and no cargo workspace.
    fn new() -> World {
        let dir = testkit::TempDir::new("work-suite");
        let repo = dir.path().canonicalize().unwrap().join("house");
        std::fs::create_dir(&repo).unwrap();
        testkit::git(&repo, &["init", "-q", "-b", "spira/sp-x"]);
        testkit::git(&repo, &["commit", "-q", "--allow-empty", "-m", "change"]);
        let run = dir.path().join("run").display().to_string();
        let bin = dir.path().join("bin").display().to_string();
        let toml = spira_config::process::fixture_toml(
            dir.path(),
            &[("SPIRA_RUN", &run), ("SPIRA_NIX_PROFILE_BIN", &bin)],
        );
        let mut text = std::fs::read_to_string(&toml).unwrap();
        text.push_str(&format!(
            "\n[repo.house]\npath = \"{}\"\nmode = \"hold\"\nbase = \"spira/sp-x\"\n",
            repo.display()
        ));
        std::fs::write(&toml, text).unwrap();
        std::fs::create_dir(dir.path().join("bin")).unwrap();
        testkit::write_exe(dir.path().join("bin/testenv"), TESTENV);
        World { dir, repo, toml }
    }

    fn work(&self, verdict: &str, args: &[&str]) -> (Option<i32>, String) {
        let bin = self.dir.path().join("bin");
        std::fs::write(bin.join("verdict"), format!("{verdict}\n")).unwrap();
        let path = format!("{}:{}", bin.display(), system_paths::USR_BIN);
        let o = Command::new(testkit::bin_exe("work"))
            .arg("test")
            .args(args)
            .current_dir(&self.repo)
            .env_clear()
            .env("PATH", path)
            .env("SPIRA_HOME", spira_config::process::spira_home())
            .env("SPIRA_TOML", &self.toml)
            .env("SPIRA_WORK_BEAD_ID", "sp-x")
            .output()
            .unwrap();
        let said = [o.stdout, o.stderr].concat();
        (o.status.code(), String::from_utf8_lossy(&said).into_owned())
    }

    /// `work checks` as the session door runs it for a box, with `bin/` ahead on its PATH.
    fn confined_checks(&self, home: &Path) -> (Option<i32>, String) {
        let path = format!("{}:{}", home.join("bin").display(), system_paths::USR_BIN);
        let out = Command::new(testkit::bin_exe("work"))
            .args(["checks", "--confined"])
            .current_dir(&self.repo)
            .env_clear()
            .env("PATH", path)
            .env("HOME", home)
            .env("TMPDIR", home)
            .env("SPIRA_HOME", spira_config::process::spira_home())
            .env("SPIRA_TOML", &self.toml)
            .env("SPIRA_WORK_BEAD_ID", "sp-x")
            .env(
                system_paths::boxed::TOOLBOX_ENV,
                spira_config::toolbox::Toolbox::default().to_json(),
            )
            .output()
            .unwrap();
        let said = [out.stdout, out.stderr].concat();
        (
            out.status.code(),
            String::from_utf8_lossy(&said).into_owned(),
        )
    }

    fn ran(&self, cwd: &Path) -> String {
        let head = testkit::git(&self.repo, &["rev-parse", "HEAD"]);
        format!("testenv {} house in {}", head.trim(), cwd.display())
    }
}

#[test_id(t2ds8wq)]
#[test]
fn a_registered_repository_with_no_sandbox_has_its_suite_run_and_only_green_passes() {
    let w = World::new();
    let (code, said) = w.work("0 GREEN ran=3", &[]);
    assert_eq!(code, Some(0), "{said}");
    assert!(said.contains(&w.ran(&w.repo)), "{said}");
    assert!(said.contains("VERDICT GREEN ran=3"), "{said}");
    assert!(!said.contains("uncommitted"), "{said}");

    std::fs::write(w.repo.join("new.txt"), "x").unwrap();
    let (code, said) = w.work("1 RED ran=3 red=1", &[]);
    assert_eq!(code, Some(1), "{said}");
    assert!(said.contains("NOT tested, uncommitted: new.txt"), "{said}");

    let (code, said) = w.work("2 FAULT rc=2 ran=0 reason=no-test-entry", &[]);
    assert_eq!(code, Some(2), "{said}");
    assert!(said.contains("declares no test suite"), "{said}");

    let (_, said) = w.work("0 GREEN ran=3", &["--confined"]);
    assert!(said.contains(&w.ran(&w.repo.join(".git"))), "{said}");
}

#[test_id(t6mf1zc)]
#[test]
fn narrowing_is_refused_for_a_repository_with_no_sandbox_and_nothing_runs() {
    let w = World::new();
    let (code, said) = w.work("0 GREEN ran=3", &["--test", "drill"]);
    assert_eq!(code, Some(work::REFUSED), "{said}");
    assert!(said.contains("cannot narrow to `--test drill`"), "{said}");
    assert!(!said.contains("VERDICT"), "{said}");

    let (code, said) = w.work("0 GREEN ran=3", &["--confined", "-p", "x"]);
    assert_eq!(code, Some(work::REFUSED), "{said}");
    assert!(!said.contains("VERDICT"), "{said}");
}

/// Stands in for a rootless podman: a container's command runs here, in its checkout, with the
/// variables the run named. The fetched packages and `work` are reached where the host has them,
/// and only when the run mounts them read-only.
const PODMAN: &str = r#"#!/bin/sh
case "$1" in info) echo true; exit 0;; run) ;; *) exit 0;; esac
for a; do case "$a" in *-access) exit 0;; esac; done
while [ "$#" -gt 0 ] && ! { [ "$1" = sh ] && [ "$2" = -c ]; }; do
  case "$1" in
    -e) export "$2"; shift;;
    -v) case "$2" in
        *:/work:Z) cd "${2%:/work:Z}" || exit 125;;
        *:/spira/packages:ro,z) packages=${2%%:*};;
        *:/spira-bin/work:ro,z) work=${2%%:*};;
      esac; shift;;
  esac
  shift
done
[ -z "$packages" ] || export WORK_PACKAGES="$packages"
n=$#
while [ "$n" -gt 0 ]; do
  a=$1; shift; [ "$a" != /spira-bin/work ] || a=$work
  set -- "$@" "$a"; n=$((n-1))
done
exec "$@"
"#;

#[test_id(tdk7w3n)]
#[test]
fn a_boxed_check_gets_the_variables_and_tools_of_the_landed_dev_shell() {
    let w = World::new();
    let at = w.dir.path().canonicalize().unwrap();
    testkit::write_exe(at.join("bin/podman"), PODMAN);
    let tools = at.join("shell-bin");
    std::fs::create_dir(&tools).unwrap();
    testkit::write_exe(
        tools.join("shell-tool"),
        "#!/bin/sh\necho \"setting=$SHELL_SETTING\"\n",
    );

    let commit = |path: &str, text: &str| {
        let file = w.repo.join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, text).unwrap();
        testkit::git(&w.repo, &["add", path]);
        testkit::git(&w.repo, &["commit", "-q", "-m", path]);
    };
    let landed = "{ outputs = _: { devShells = { }; }; }\n";
    commit("flake.nix", landed);
    commit(
        ".spira/checks.toml",
        "[[check]]\nname = \"tool\"\nrun = \"shell-tool\"\nbudget_ms = 60000\n",
    );
    testkit::git(&w.repo, &["branch", "landed"]);
    // Evaluating the session's own flake would miss the cache below and fail.
    commit(
        "flake.nix",
        "{ outputs = _: { devShells = { x = 1; }; }; }\n",
    );
    let text = std::fs::read_to_string(&w.toml).unwrap();
    std::fs::write(
        &w.toml,
        text.replace("base = \"spira/sp-x\"", "base = \"landed\""),
    )
    .unwrap();

    let cache = at.join("run/repo-contract/shell");
    std::fs::create_dir_all(&cache).unwrap();
    let key = repo_contract::shell::cache_key(landed.as_bytes(), b"");
    let exported = |value: String| serde_json::json!({"type": "exported", "value": value});
    let env = serde_json::json!({"variables": {
        "PATH": exported(tools.display().to_string()),
        "SHELL_SETTING": exported("from-the-shell".into()),
    }});
    std::fs::write(cache.join(format!("{key}.json")), env.to_string()).unwrap();

    let checks = || w.confined_checks(&at);
    let (code, said) = checks();
    assert_eq!(code, Some(0), "{said}");
    assert!(said.contains("setting=from-the-shell"), "{said}");

    std::fs::remove_file(cache.join(format!("{key}.json"))).unwrap();
    testkit::write_exe(
        at.join("bin/nix"),
        "#!/bin/sh\necho no-shell-today >&2; exit 1\n",
    );
    let (code, said) = checks();
    assert_eq!(code, Some(work::REFUSED), "{said}");
    assert!(said.contains("no-shell-today"), "{said}");
    assert!(!said.contains("== tool"), "{said}");
}

/// A row's `-h` is its program's to read, and no request for `work`'s help.
#[test_id(tb7r2nd)]
#[test]
fn what_a_boxed_row_or_its_build_leaves_running_is_ended_and_named() {
    let w = World::new();
    let at = w.dir.path().canonicalize().unwrap();
    testkit::write_exe(at.join("bin/podman"), PODMAN);
    testkit::write_exe(
        at.join("bin/cargo"),
        "#!/bin/sh\nsh leave.sh build held\nmkdir -p \"${CARGO_TARGET_DIR:-target}/debug\"\ncp tool.sh \"${CARGO_TARGET_DIR:-target}/debug/tool\"\n",
    );
    testkit::write_exe(
        w.repo.join("tool.sh"),
        "#!/bin/sh\nsh leave.sh built held\n",
    );
    std::fs::write(w.repo.join("leave.sh"), crate::cli::LEAVE).unwrap();
    std::fs::create_dir(w.repo.join(".spira")).unwrap();
    std::fs::write(
        w.repo.join(".spira/checks.toml"),
        "[[check]]\nname = \"plain\"\nrun = \"sh leave.sh plain held -h\"\n\
         [[check]]\nname = \"tool\"\nrun = \"tool -h\"\nbuild = \"tool\"\n",
    )
    .unwrap();
    testkit::git(&w.repo, &["add", "-A"]);
    testkit::git(&w.repo, &["commit", "-qm", "rows"]);

    let (code, said) = w.confined_checks(&at);
    assert_eq!(code, Some(0), "{said}");
    for (row, name) in [("plain", "plain"), ("tool", "build"), ("tool", "built")] {
        // The box has its own checkout, so the pid is read from the notice.
        let head = format!("-- {row}: left a process running, now ended: pid ");
        let tail = format!(": sh -c echo up > {name}.up; read x < {name}.never left-behind");
        let pid = said
            .lines()
            .find_map(|l| l.strip_prefix(&head)?.strip_suffix(&tail))
            .unwrap_or_else(|| panic!("no notice for {name}: {said}"));
        assert!(
            testkit::gone(pid.parse().unwrap()),
            "{pid} outlived the checks"
        );
    }
}

/// Stands in for npm: `ci` leaves the lock file's text in the cache, a row says what its cache holds.
const NPM: &str = r#"#!/bin/sh
PATH="$PATH:/usr/bin:/bin"
case "$1" in
  ci) [ "$2" = --ignore-scripts ] || exit 9
      mkdir -p "$npm_config_cache" && cp package-lock.json "$npm_config_cache/fetched";;
  *) echo "offline=$npm_config_offline"; cat "$npm_config_cache/fetched";;
esac
"#;

#[test_id(tm3x9qf)]
#[test]
fn a_boxed_check_installs_from_the_landed_lock_and_a_changed_lock_is_refused_by_name() {
    let w = World::new();
    let at = w.dir.path().canonicalize().unwrap();
    testkit::write_exe(at.join("bin/podman"), PODMAN);
    testkit::write_exe(at.join("bin/npm"), NPM);
    let commit = |path: &str, text: &str| {
        let file = w.repo.join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, text).unwrap();
        testkit::git(&w.repo, &["add", path]);
        testkit::git(&w.repo, &["commit", "-q", "-m", path]);
    };
    let lock = |name: &str| format!("{{\"name\":\"{name}\",\"packages\":{{\"\":{{}}}}}}\n");
    commit("web/package.json", "{}\n");
    commit("web/package-lock.json", &lock("landed-lock"));
    commit(
        ".spira/checks.toml",
        "[[check]]\nname = \"web\"\nrun = \"npm run check\"\nbudget_ms = 60000\n",
    );
    testkit::git(&w.repo, &["branch", "landed"]);
    commit("src.js", "\n");
    let text = std::fs::read_to_string(&w.toml).unwrap();
    std::fs::write(
        &w.toml,
        text.replace("base = \"spira/sp-x\"", "base = \"landed\""),
    )
    .unwrap();

    let checks = || w.confined_checks(&at);
    let (code, said) = checks();
    assert_eq!(code, Some(0), "{said}");
    assert!(said.contains("offline=true"), "{said}");
    assert!(said.contains("landed-lock"), "{said}");

    commit("web/package-lock.json", &lock("session-lock"));
    let (code, said) = checks();
    assert_eq!(code, Some(work::REFUSED), "{said}");
    assert!(
        said.contains("cannot run") && said.contains("web/package-lock.json"),
        "{said}"
    );
    assert!(!said.contains("== web"), "{said}");
}
