// The real `spira-install` against a release of stubs that record being run. An install runs the
// programs its release carries, on a host that may have no `make` and no Rust toolchain.

use std::path::PathBuf;
use std::process::Command;
use testkit::ClearedEnv as _;

/// A home, and a release of recording stubs with its config.
struct Host {
    dir: testkit::TempDir,
    home: PathBuf,
    release: PathBuf,
    config: PathBuf,
    log: PathBuf,
}

fn host(tag: &str) -> Host {
    let dir = testkit::TempDir::new(tag);
    let (home, release, log) = (dir.join("home"), dir.join("release"), dir.join("ran"));
    for d in [&home, &release.join("bin"), &release.join("spira")] {
        std::fs::create_dir_all(d).unwrap();
    }
    let record = |name: &str| format!("#!/bin/sh\necho {name} >>'{}'\n", log.display());
    for (path, name) in [
        (release.join("bin/doctor"), "doctor"),
        (release.join("bin/make"), "make"),
        (release.join("bin/cargo"), "cargo"),
        (release.join("spira/build.sh"), "build.sh"),
    ] {
        testkit::write_exe(path, &record(name));
    }
    // A database inside a git checkout is refused, which ends the run before anything serves.
    std::fs::create_dir_all(dir.join("checkout/.git")).unwrap();
    let spira = testkit::manifest_dir().join("../spira");
    for entry in std::fs::read_dir(&spira).unwrap() {
        let name = entry.unwrap().file_name();
        let to = release.join("spira").join(&name);
        if !to.exists() {
            std::os::unix::fs::symlink(spira.join(&name), to).unwrap();
        }
    }
    let path = |p: &str| dir.join(p).display().to_string();
    let config = testkit::config_fixture::fixture(
        &spira,
        dir.path(),
        &[
            ("SPIRA_RUN", &path("run")),
            ("SPIRA_DB", &path("checkout/db")),
            ("SPIRA_DOLT_DATA", &path("dolt")),
        ],
    );

    Host {
        dir,
        home,
        release,
        config,
        log,
    }
}

impl Host {
    fn install(&self, path: &str, args: &[&str]) -> String {
        let out = Command::new(testkit::bin_exe("spira-install"))
            .args(args)
            .env_cleared()
            .env("HOME", &self.home)
            .env("PATH", path)
            .env("SPIRA_TOML", &self.config)
            .env("SPIRA_RELEASE", &self.release)
            // The conflict checks read this host's own processes and ports.
            .env("SPIRA_INSTALL_CONFLICT_CONSIDERED", "1")
            .env("SPIRA_LC_PASSWORD_FILE", self.dir.join("lc-password"))
            .env("XDG_CONFIG_HOME", self.dir.join("config"))
            .output()
            .unwrap();
        format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
    }
}

#[test_id(tpnnzxg)]
#[test]
fn an_install_reaches_the_database_phase_without_building_anything() {
    let host = host("install-no-build");
    let said = host.install(&testkit::script_path(), &[]);
    assert!(said.contains("[phase 3: database]"), "{said}");
    assert_eq!(
        std::fs::read_to_string(&host.log).unwrap(),
        "doctor\n",
        "{said}"
    );
}

#[test_id(tsl7xda)]
#[test]
fn a_dry_run_on_a_host_with_only_nix_plans_no_download_but_the_spira_env_build() {
    let host = host("install-dry-only-nix");
    let tools = host.dir.join("tools");
    std::fs::create_dir_all(&tools).unwrap();
    testkit::write_exe(tools.join("nix"), "#!/bin/sh\nexit 1\n");
    for f in ["flake.nix", "flake.lock"] {
        std::fs::write(host.release.join(f), "{}\n").unwrap();
    }

    let said = host.install(&tools.display().to_string(), &["--dry-run"]);

    let phase = said
        .split_once("[phase -1: dependencies]")
        .and_then(|(_, rest)| rest.split_once("[phase 0: preflight]"))
        .unwrap_or_else(|| panic!("{said}"))
        .0;
    let planned: Vec<_> = phase
        .lines()
        .filter_map(|l| l.trim().strip_prefix("would: "))
        .collect();
    assert_eq!(planned.len(), 2, "{said}");
    assert!(
        planned[0].starts_with("run: nix build ") && planned[0].contains("#spira-env"),
        "{said}"
    );
    assert!(planned[1].starts_with("set metrics.disabled"), "{said}");
}
