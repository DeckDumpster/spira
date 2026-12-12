//! Where this installation is, for `spira-install`: every location comes from the release
//! `SPIRA_RELEASE` names or from the config, and an absent one refuses rather than checking clear.

use crate::bootstrap;
use crate::guards::{self, Conflict};
use crate::values::HostValues;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// An inherited checkout, which never stands in for the registered one.
pub const REPO_ENV: &str = "SPIRA_REPO";

const DEFAULT_DESIRED: &str = "desired-state/examples/default.toml";

#[derive(Debug, Clone, Default)]
pub struct Sites {
    pub release: PathBuf,
    /// The config spec `SPIRA_TOML` names.
    pub toml: String,
    pub prod: String,
    pub run: String,
    pub dolt_data: String,
    pub releases: String,
    pub home_repo: String,
    /// `[repo.<home_repo>]`'s path, checkout or not.
    registered: Option<String>,
}

/// The environment minus the variables that would stand in for the release or the config.
fn release_env(env: &BTreeMap<String, String>, home: &Path) -> BTreeMap<String, String> {
    let mut out = env.clone();
    out.remove(REPO_ENV);
    out.insert("SPIRA_HOME".into(), home.display().to_string());
    out
}

impl Sites {
    pub fn resolve(env: &BTreeMap<String, String>) -> Result<Sites, String> {
        let release = spira_config::release_env::release_root(
            env.get(spira_config::RELEASE_ENV).map(String::as_str),
        )?;
        let home = release.join("spira");
        let env = release_env(env, &home);
        let repo = spira_config::resolve::derive_repo_filesystem(&home);
        let resolved = spira_config::resolve::resolve_for_process(&home, &repo, &env)?;
        let registry = spira_config::repos::Registry::from_env(env.clone(), &home);
        let home_repo = registry.home_repo().to_string();
        let get = |k: &str| resolved.get(k).to_string();
        Ok(Sites {
            release,
            toml: env
                .get(spira_config::process::TOML_ENV)
                .cloned()
                .unwrap_or_default(),
            prod: get("SPIRA_PROD"),
            run: get("SPIRA_RUN"),
            dolt_data: get("SPIRA_DOLT_DATA"),
            releases: get("SPIRA_RELEASES"),
            registered: registry.root(""),
            home_repo,
        })
    }

    /// The home repository's registered git checkout; the error names `home_repo`.
    pub fn checkout(&self) -> Result<&str, String> {
        let name = &self.home_repo;
        match &self.registered {
            None => Err(format!(
                "no checkout is registered for home_repo '{name}' — set [repo.{name}].path in {}",
                self.toml
            )),
            Some(path) if !Path::new(path).join(".git").exists() => Err(format!(
                "home_repo '{name}' registers {path}, which is not a git checkout — set [repo.{name}].path in {}",
                self.toml
            )),
            Some(path) => Ok(path),
        }
    }

    /// The `bin/` this install's units phase renders from `SPIRA_PROD`.
    pub fn units_bin(&self) -> Result<PathBuf, String> {
        match Path::new(&self.prod).parent() {
            Some(root) if !root.as_os_str().is_empty() => Ok(root.join("bin")),
            _ => Err(format!(
                "SPIRA_PROD ('{}') names no directory — set spira.prod in {}",
                self.prod, self.toml
            )),
        }
    }
}

/// A path as the filesystem resolves it, else as written, so both sides of a comparison are
/// spelled the same way.
fn resolved(p: &Path) -> String {
    p.canonicalize()
        .unwrap_or_else(|_| p.to_path_buf())
        .to_string_lossy()
        .into_owned()
}

fn cannot_check(what: impl Into<String>) -> Conflict {
    Conflict::new(what, "fix what it names, then re-run install")
}

fn location<'a>(value: &'a str, key: &str, sites: &Sites) -> Result<&'a str, Conflict> {
    if value.is_empty() {
        return Err(cannot_check(format!(
            "cannot check: {key} resolved empty in {}",
            sites.toml
        )));
    }
    Ok(value)
}

/// Conflict 1: the installed scheduler unit execs from this installation when its `ExecStart=`
/// directory is the `bin/` this install renders.
pub fn foreign_units(instance: &str, sites: &Sites, unit_dir: &Path) -> Result<(), Conflict> {
    let unit = unit_dir.join(spira_config::unit::unit_name(
        "runtime", "service", instance,
    ));
    let text = match std::fs::read_to_string(&unit) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(cannot_check(format!("cannot read {}: {e}", unit.display()))),
    };
    let ours = resolved(&sites.units_bin().map_err(cannot_check)?);
    let theirs = text
        .lines()
        .find_map(|l| l.strip_prefix("ExecStart="))
        .and_then(|v| v.split_whitespace().next())
        .and_then(|exe| Path::new(exe).parent())
        .filter(|d| !d.as_os_str().is_empty())
        .map(resolved)
        .ok_or_else(|| {
            cannot_check(format!(
                "{} has no ExecStart= directory to compare with {ours}",
                unit.display()
            ))
        })?;
    guards::conflict_foreign(instance, Some(&theirs), &ours)
}

/// Conflict 2: a dwarf whose `--home` is `SPIRA_PROD`, under either side's spelling.
pub fn live_dwarf(sites: &Sites, cmdlines: &[(String, String)]) -> Result<(), Conflict> {
    let prod = resolved(Path::new(location(&sites.prod, "SPIRA_PROD", sites)?));
    let cmdlines: Vec<(&str, String)> = cmdlines
        .iter()
        .map(|(pid, cmd)| {
            let mut argv: Vec<String> = cmd.split('\0').map(str::to_string).collect();
            if let Some(home) = guards::dwarf_home(cmd).filter(|h| !h.is_empty()) {
                argv[2] = resolved(Path::new(home));
            }
            (pid.as_str(), argv.join("\0"))
        })
        .collect();
    guards::conflict_dwarf(&[&prod], cmdlines.iter().map(|(p, c)| (*p, c.as_str())))
}

/// Conflict 3: a gate holds one of its tree locks on the home repository,
/// `<run>/worktree/.gate.<repo>.<tree>.lock`. `free` is a non-blocking `flock` probe.
pub fn gate_lock(
    sites: &Sites,
    free: &dyn Fn(&Path) -> Result<bool, String>,
) -> Result<(), Conflict> {
    let checkout = sites.checkout().map_err(cannot_check)?;
    let repo = Path::new(checkout)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let trees = Path::new(location(&sites.run, "SPIRA_RUN", sites)?).join("worktree");
    let unlisted =
        |e: std::io::Error| cannot_check(format!("cannot list {}: {e}", trees.display()));
    let entries = match std::fs::read_dir(&trees) {
        Ok(rd) => rd.collect::<Result<Vec<_>, _>>().map_err(unlisted)?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(unlisted(e)),
    };
    let prefix = format!(".gate.{repo}.");
    for entry in entries {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !(name.starts_with(&prefix) && name.ends_with(".lock")) {
            continue;
        }
        let lock = entry.path();
        let free = free(&lock).map_err(cannot_check)?;
        guards::conflict_lock(&lock.to_string_lossy(), !free)?;
    }
    Ok(())
}

/// Conflict 4b: another instance's scheduler unit logs into this run directory.
pub fn shared_run_dir(instance: &str, sites: &Sites, unit_dir: &Path) -> Result<(), Conflict> {
    let run = resolved(Path::new(location(&sites.run, "SPIRA_RUN", sites)?));
    let our_unit = spira_config::unit::unit_name("runtime", "service", instance);
    let unreadable = |p: &Path, e: std::io::Error| {
        cannot_check(format!(
            "cannot read {} to compare with SPIRA_RUN={run}: {e}",
            p.display()
        ))
    };
    let entries = match std::fs::read_dir(unit_dir) {
        Ok(rd) => rd
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| unreadable(unit_dir, e))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(unreadable(unit_dir, e)),
    };
    let mut others = Vec::new();
    for e in entries {
        let n = e.file_name().to_string_lossy().into_owned();
        if !(n.starts_with("spira-runtime-") && n.ends_with(".service")) || n == our_unit {
            continue;
        }
        let text = std::fs::read_to_string(e.path()).map_err(|err| unreadable(&e.path(), err))?;
        let log = text.lines().find_map(|l| {
            l.strip_prefix("StandardOutput=append:")
                .or_else(|| l.strip_prefix("StandardError=append:"))
        });
        if let Some(dir) = log.and_then(|l| Path::new(l).parent()) {
            others.push((n.clone(), resolved(dir)));
        }
    }
    guards::conflict_instance_run(
        &run,
        &our_unit,
        others.iter().map(|(a, b)| (a.as_str(), b.as_str())),
    )
}

/// Conflict 5: the Dolt port is served from another data directory.
pub fn dolt_port(
    sites: &Sites,
    port: u16,
    listening: bool,
    servers: &[(String, String)],
) -> Result<(), Conflict> {
    let data = resolved(Path::new(location(
        &sites.dolt_data,
        "SPIRA_DOLT_DATA",
        sites,
    )?));
    guards::conflict_dolt(
        &data,
        port,
        listening,
        servers.iter().map(|(a, b)| (a.as_str(), b.as_str())),
    )
}

/// How a release tool ended, and everything it printed.
pub struct Ran {
    pub code: i32,
    pub output: String,
}

/// Runs a release tool by name.
pub type Run<'a> = &'a mut dyn FnMut(&str, &[&str]) -> Ran;

/// The hooks phase's commit hooks, armed in the registered checkout. `run` runs a release tool;
/// `Ok(Some(line))` is the skip line.
pub fn commit_hooks(sites: &Sites, dry: bool, run: Run) -> Result<Option<String>, String> {
    let checkout = match sites.checkout() {
        Ok(c) => c,
        Err(why) => return Ok(Some(format!("{why} — no commit hooks to arm"))),
    };
    if dry {
        return Ok(None);
    }
    let ran = run("exclude.sh", &["install", checkout]);
    let said = ran.output.trim_end();
    match ran.code {
        0 => Ok(None),
        // exclude.sh's "no harness tree": a product-only checkout has nothing to guard.
        3 => Ok(Some(said.to_string())),
        code => Err(format!("exclude.sh install exit {code}: {said}")),
    }
}

/// The release's default desired state, then the operator's fragments.
pub fn desired_documents(release: &Path, fragments: Vec<String>) -> Result<Vec<String>, String> {
    let default = release.join(DEFAULT_DESIRED);
    if !default.is_file() {
        return Err(format!(
            "this release carries no default desired state at {}",
            default.display()
        ));
    }
    let mut docs = vec![default.to_string_lossy().into_owned()];
    docs.extend(fragments);
    Ok(docs)
}

/// Phase 4's host values: `--repo` is the registered checkout, never a derivation.
pub fn units_host(
    instance: &str,
    sites: &Sites,
    env: &BTreeMap<String, String>,
    cfg: &dyn Fn(&str) -> Result<String, String>,
    path_tail: String,
) -> Result<HostValues, String> {
    let checkout = sites
        .checkout()
        .map_err(|why| format!("{why}; the units bake it into --repo"))?;
    let mut env = release_env(env, &sites.release.join("spira"));
    env.insert(REPO_ENV.into(), checkout.to_string());
    bootstrap::host_from(instance, &env, cfg, sites.toml.clone(), path_tail)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Box_ {
        dir: testkit::TempDir,
        env: BTreeMap<String, String>,
    }

    impl Box_ {
        /// A release and a config declaring this box, named by `SPIRA_TOML` and
        /// `SPIRA_RELEASE` alone. `checkout` is what the config registers for `home_repo`.
        fn new(checkout: &str) -> Box_ {
            let dir = testkit::TempDir::new("install-sites");
            let root = dir.path().canonicalize().unwrap();
            let real = spira_config::resolve::locate_home_for_process().unwrap();
            std::fs::create_dir_all(root.join("rel/spira")).unwrap();
            std::os::unix::fs::symlink(real.join("conf.d"), root.join("rel/spira/conf.d")).unwrap();
            std::fs::create_dir_all(root.join("releases/tag/bin")).unwrap();
            std::fs::create_dir_all(root.join("releases/tag/spira")).unwrap();
            std::os::unix::fs::symlink(root.join("releases/tag"), root.join("releases/current"))
                .unwrap();
            let r = root.display();
            let checkout = if checkout.is_empty() {
                String::new()
            } else {
                format!("{r}/{checkout}")
            };
            std::fs::write(
                root.join("box.toml"),
                format!(
                    "[spira]\nprod = \"{r}/releases/current/spira\"\nreleases = \"{r}/releases\"\n\
                     run = \"{r}/run\"\ndolt_data = \"{r}/dolt\"\nrepo_map = \"{r}/map\"\n\
                     [repo.spira]\npath = \"{checkout}\"\nmode = \"push\"\n"
                ),
            )
            .unwrap();
            let env = BTreeMap::from([
                (
                    "SPIRA_TOML".to_string(),
                    format!(
                        "{}:{r}/box.toml",
                        real.join("testlib/complete.toml").display()
                    ),
                ),
                ("SPIRA_RELEASE".to_string(), format!("{r}/rel")),
            ]);
            Box_ { dir, env }
        }

        fn at(&self, p: &str) -> PathBuf {
            self.dir.path().canonicalize().unwrap().join(p)
        }

        fn mkdir(&self, p: &str) {
            std::fs::create_dir_all(self.at(p)).unwrap();
        }

        fn write(&self, p: &str, text: &str) {
            std::fs::create_dir_all(self.at(p).parent().unwrap()).unwrap();
            std::fs::write(self.at(p), text).unwrap();
        }

        fn sites(&self) -> Sites {
            Sites::resolve(&self.env).expect("sites")
        }

        fn unit_execing_from(&self, bin: &str) {
            self.write(
                "units/spira-runtime-prod.service",
                &format!("[Service]\nExecStart={bin}/spira-runtime serve\n"),
            );
        }
    }

    // covers: UC-instance-lifecycle-16
    #[test_id(tz42vkh)]
    #[test]
    fn a_unit_execing_from_the_bin_spira_prod_renders_is_this_installations() {
        let b = Box_::new("checkout");
        let sites = b.sites();
        for bin in ["releases/current/bin", "releases/tag/bin"] {
            b.unit_execing_from(&b.at("").join(bin).display().to_string());
            assert_eq!(
                foreign_units("prod", &sites, &b.at("units")),
                Ok(()),
                "{bin}"
            );
        }
        let other = b.at("elsewhere/bin").display().to_string();
        b.unit_execing_from(&other);
        let e = foreign_units("prod", &sites, &b.at("units")).unwrap_err();
        let ours = b.at("releases/tag/bin").display().to_string();
        assert!(
            e.message
                .contains(&format!("exec from {other} (not {ours})")),
            "{}",
            e.message
        );
    }

    // covers: UC-instance-lifecycle-16
    #[test_id(txm832i)]
    #[test]
    fn a_dwarf_homed_at_spira_prod_under_either_spelling_is_refused() {
        let b = Box_::new("checkout");
        let sites = b.sites();
        let dwarf = |home: PathBuf| {
            vec![(
                "77".to_string(),
                format!("r/bin/dwarf\0--home\0{}\0builder\0", home.display()),
            )]
        };
        for home in ["releases/current/spira", "releases/tag/spira"] {
            let e = live_dwarf(&sites, &dwarf(b.at("").join(home))).unwrap_err();
            let ours = b.at("releases/tag/spira").display().to_string();
            assert!(
                e.message.contains("pid 77") && e.message.matches(&ours).count() == 2,
                "{home}: {}",
                e.message
            );
        }
        assert_eq!(live_dwarf(&sites, &dwarf(b.at("elsewhere/spira"))), Ok(()));
    }

    #[test_id(tukqccm)]
    #[test]
    fn the_commit_hooks_are_armed_in_the_registered_checkout() {
        let b = Box_::new("checkout");
        b.mkdir("checkout/.git");
        let mut ran = Vec::new();
        let said = commit_hooks(&b.sites(), false, &mut |tool, args| {
            ran.push(format!("{tool} {}", args.join(" ")));
            Ran {
                code: 0,
                output: String::new(),
            }
        });
        assert_eq!(said, Ok(None));
        assert_eq!(
            ran,
            [format!("exclude.sh install {}", b.at("checkout").display())]
        );
    }

    #[test_id(tmopjwa)]
    #[test]
    fn with_no_checkout_registered_the_hooks_skip_line_names_home_repo() {
        let b = Box_::new("");
        let line = commit_hooks(&b.sites(), false, &mut |_, _| panic!("nothing to arm"))
            .unwrap()
            .expect("a skip line");
        assert!(line.contains("home_repo 'spira'"), "{line}");
        assert!(!line.contains("  "), "an empty path: {line}");
    }

    fn hooks_after_exit(code: i32, output: &str) -> Result<Option<String>, String> {
        let b = Box_::new("checkout");
        b.mkdir("checkout/.git");
        commit_hooks(&b.sites(), false, &mut |_, _| Ran {
            code,
            output: output.to_string(),
        })
    }

    #[test_id(trh1y3d)]
    #[test]
    fn a_checkout_with_no_harness_tree_is_a_skip_in_the_tools_own_words() {
        let said = "exclude: no harness tree in r/smoke-repo — nothing to guard here";
        assert_eq!(
            hooks_after_exit(3, &format!("{said}\n")),
            Ok(Some(said.to_string()))
        );
    }

    #[test_id(t1tybt8)]
    #[test]
    fn a_failed_arming_names_the_exit_code_and_everything_the_tool_printed() {
        let said = "exclude: appended the ignore stanza\n\
                    exclude: no executable hook at X/hooks/pre-commit — hook NOT armed";
        let e = hooks_after_exit(1, &format!("{said}\n")).unwrap_err();
        // The whole line: no cause the tool did not print.
        assert_eq!(e, format!("exclude.sh install exit 1: {said}"));
    }

    #[test_id(thlkfj7)]
    #[test]
    fn the_desired_state_composed_is_the_releases_own_default() {
        let b = Box_::new("checkout");
        b.write("rel/desired-state/examples/default.toml", "");
        let docs = desired_documents(&b.sites().release, vec!["f.toml".into()]).unwrap();
        let default = b.at("rel/desired-state/examples/default.toml");
        assert_eq!(docs, [default.display().to_string(), "f.toml".into()]);
    }

    #[test_id(tdvpz4l)]
    #[test]
    fn a_release_without_a_default_desired_state_fails_naming_the_full_path() {
        let b = Box_::new("checkout");
        let e = desired_documents(&b.sites().release, Vec::new()).unwrap_err();
        let default = b.at("rel/desired-state/examples/default.toml");
        assert!(e.contains(&default.display().to_string()), "{e}");
    }

    #[test_id(tfcvs06)]
    #[test]
    fn an_inherited_variable_never_stands_in_for_the_config() {
        let mut b = Box_::new("checkout");
        b.mkdir("checkout/.git");
        for k in [
            "SPIRA_HOME",
            "SPIRA_REPO",
            "SPIRA_PROD",
            "SPIRA_RUN",
            "SPIRA_DOLT_DATA",
        ] {
            b.env.insert(k.into(), "inherited/elsewhere".into());
        }
        let s = b.sites();
        assert_eq!(s.prod, b.at("releases/current/spira").display().to_string());
        assert_eq!(s.run, b.at("run").display().to_string());
        assert_eq!(s.dolt_data, b.at("dolt").display().to_string());
        assert_eq!(s.checkout(), Ok(b.at("checkout").to_str().unwrap()));
    }

    // covers: UC-instance-lifecycle-16
    #[test_id(tk8sdrg)]
    #[test]
    fn a_unit_directory_that_cannot_be_read_refuses_the_run_dir_check() {
        let b = Box_::new("checkout");
        let sites = b.sites();
        assert_eq!(shared_run_dir("prod", &sites, &b.at("no-units")), Ok(()));
        b.write("not-a-directory", "");
        let e = shared_run_dir("prod", &sites, &b.at("not-a-directory")).unwrap_err();
        assert!(e.message.contains("not-a-directory"), "{}", e.message);
        b.mkdir("units/spira-runtime-other.service");
        let e = shared_run_dir("prod", &sites, &b.at("units")).unwrap_err();
        assert!(
            e.message.contains("spira-runtime-other.service"),
            "{}",
            e.message
        );
    }

    fn host_of(b: &Box_) -> Result<HostValues, String> {
        let sites = b.sites();
        let repo = sites.release.join("spira");
        let values =
            spira_config::resolve::resolve_for_process(&repo, &repo, &b.env).expect("resolve");
        let cfg = |k: &str| Ok(values.get(k).to_string());
        units_host("prod", &sites, &b.env, &cfg, String::new())
    }

    #[test_id(tmatazo)]
    #[test]
    fn the_units_repo_is_the_registered_checkout() {
        let b = Box_::new("checkout");
        b.mkdir("checkout/.git");
        let host = host_of(&b).expect("host values");
        assert_eq!(host.repo, b.at("checkout").display().to_string());
        assert_eq!(host.home, b.at("rel/spira").display().to_string());
    }

    #[test_id(tkpzbpg)]
    #[test]
    fn units_are_refused_naming_home_repo_when_no_git_checkout_is_registered() {
        for checkout in ["", "not-a-checkout"] {
            let e = host_of(&Box_::new(checkout)).unwrap_err();
            assert!(e.contains("home_repo 'spira'"), "{checkout}: {e}");
        }
    }

    // covers: UC-instance-lifecycle-16
    #[test_id(tnl21vm)]
    #[test]
    fn a_held_gate_tree_lock_on_the_home_repository_is_refused() {
        let b = Box_::new("checkout");
        b.mkdir("checkout/.git");
        let sites = b.sites();
        let held = |p: &Path| Ok(!p.ends_with(".gate.checkout.br.lock"));
        assert_eq!(
            gate_lock(&sites, &held),
            Ok(()),
            "no worktree directory yet"
        );
        b.write("run/worktree/.gate.other.br.lock", "");
        assert_eq!(gate_lock(&sites, &held), Ok(()));
        b.write("run/worktree/.gate.checkout.br.lock", "");
        let e = gate_lock(&sites, &held).unwrap_err();
        let lock = b.at("run/worktree/.gate.checkout.br.lock");
        assert!(
            e.message.contains(&lock.display().to_string()),
            "{}",
            e.message
        );
        let e = gate_lock(&sites, &|_| Err("no flock".into())).unwrap_err();
        assert!(e.message.contains("no flock"), "{}", e.message);
    }

    // covers: UC-instance-lifecycle-16
    #[test_id(tk5ms8t)]
    #[test]
    fn a_check_with_no_location_to_compare_refuses() {
        let b = Box_::new("");
        let none = Sites {
            toml: "box.toml".into(),
            ..Sites::default()
        };
        b.unit_execing_from("r/bin");
        for (check, names) in [
            (foreign_units("prod", &none, &b.at("units")), "SPIRA_PROD"),
            (live_dwarf(&none, &[]), "SPIRA_PROD"),
            (shared_run_dir("prod", &none, &b.at("units")), "SPIRA_RUN"),
            (dolt_port(&none, 3307, true, &[]), "SPIRA_DOLT_DATA"),
            (gate_lock(&b.sites(), &|_| Ok(true)), "home_repo"),
        ] {
            let e = check.expect_err(names);
            assert!(e.message.contains(names), "{names}: {}", e.message);
        }
    }
}
