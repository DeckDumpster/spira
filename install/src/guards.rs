//! The root installer's pre-flight guards: path collisions between instances, the five
//! conflict predicates (phase 0.5), the `SPIRA_PROD` git/bootstrap guards, and the database
//! git guard. Each is a pure function over injected state (a `/proc` root, a TCP probe, a set
//! of other config files already read) rather than the real filesystem or network, matching
//! docs/test-plan/instance-lifecycle.md's own extraction plan for these checks.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// A conflict guard's refusal: an exit code (always 5, kept explicit because
/// `_conflict_report` in the bash always used one), a one-line reason and a remedy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conflict {
    pub code: i32,
    pub message: String,
    pub remedy: String,
}

impl Conflict {
    pub(crate) fn new(message: impl Into<String>, remedy: impl Into<String>) -> Conflict {
        Conflict {
            code: 5,
            message: message.into(),
            remedy: remedy.into(),
        }
    }
}

// ---------------------------------------------------------------------------------------
// _check_path_collisions
// ---------------------------------------------------------------------------------------

/// One other instance's config file, already parsed into its `SPIRA_INSTANCE` (default
/// "prod") and whichever of the five watched keys it sets explicitly. Parsing the raw file
/// text (trim, strip `#` comments and quotes, `~`/`$HOME` expansion) is [`parse_conf_keys`];
/// kept separate so a test can hand this struct in directly.
#[derive(Debug, Clone, Default)]
pub struct OtherConf {
    pub file: String,
    pub instance: String,
    pub values: BTreeMap<String, String>,
}

pub const COLLISION_KEYS: &[&str] = &["SPIRA_RUN", "SPIRA_DB", "SPIRA_PROD", "SPIRA_DOLT_DATA"];

/// Parse one `*.conf` file's text into an [`OtherConf`] (units.sh's `_check_path_collisions`
/// inline parser, in Rust): `KEY=VALUE` lines only, `#`-comments and blank lines skipped,
/// surrounding quotes stripped, a leading `~` or `$HOME`/`${HOME}` expanded against `home`.
pub fn parse_conf_keys(file: &str, text: &str, home: &str) -> OtherConf {
    let mut c = OtherConf {
        file: file.to_string(),
        instance: "prod".to_string(),
        values: BTreeMap::new(),
    };
    for line in text.lines() {
        let line = line.trim_start();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, val)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim().to_string();
        let mut val = val.trim().to_string();
        if (val.starts_with('"') && val.ends_with('"') && val.len() >= 2)
            || (val.starts_with('\'') && val.ends_with('\'') && val.len() >= 2)
        {
            val = val[1..val.len() - 1].to_string();
        }
        if val == "~" {
            val = home.to_string();
        } else if let Some(rest) = val.strip_prefix("~/") {
            val = format!("{home}/{rest}");
        }
        val = val.replace("$HOME", home).replace("${HOME}", home);
        if key == "SPIRA_INSTANCE" {
            c.instance = val;
        } else if COLLISION_KEYS.contains(&key.as_str()) {
            c.values.insert(key, val);
        }
    }
    c
}

/// A different instance's config setting one of [`COLLISION_KEYS`] to the same value this
/// instance resolved. Checked before any directory is created or unit written, so a refusal
/// leaves the box exactly as it was.
pub fn check_path_collisions(
    this_instance: &str,
    this: &BTreeMap<&str, &str>,
    others: &[OtherConf],
) -> Result<(), Vec<String>> {
    let mut problems = Vec::new();
    for other in others {
        if other.instance == this_instance {
            continue;
        }
        for key in COLLISION_KEYS {
            let (Some(their_val), Some(our_val)) = (other.values.get(*key), this.get(key)) else {
                continue;
            };
            if their_val == our_val {
                problems.push(format!(
                    "{key} collides with instance {} ({}): both set to {}",
                    other.instance, other.file, our_val
                ));
            }
        }
    }
    if problems.is_empty() {
        Ok(())
    } else {
        Err(problems)
    }
}

// ---------------------------------------------------------------------------------------
// Conflict predicates 1–5 (root install.sh phase 0.5)
// ---------------------------------------------------------------------------------------

/// Conflict 1: a foreign harness copy owns this instance's unit names. `installed_exec_dir`
/// is the directory an already-installed `spira-sentinel*.service`'s `ExecStart=` resolves
/// to (`None` when no such unit is installed), already canonicalised by the caller; `our_dir`
/// is this installation's own equivalent, also canonicalised.
pub fn conflict_foreign(
    instance: &str,
    installed_exec_dir: Option<&str>,
    our_dir: &str,
) -> Result<(), Conflict> {
    let Some(theirs) = installed_exec_dir else {
        return Ok(());
    };
    if theirs == our_dir {
        return Ok(());
    }
    Err(Conflict::new(
        format!("installed units for instance '{instance}' exec from {theirs} (not {our_dir})"),
        "uninstall the other copy first, or re-run with SPIRA_INSTALL_CONFLICT_CONSIDERED=1 to repoint the units",
    ))
}

/// The `--home` a process was launched with, if its argv is a dwarf's:
/// `<dir>/dwarf --home <home> …`.
pub fn dwarf_home(cmdline: &str) -> Option<&str> {
    let mut argv = cmdline.split('\0');
    let program = Path::new(argv.next()?).file_name()?;
    (program == "dwarf" && argv.next()? == "--home").then(|| argv.next())?
}

/// Conflict 2: a live dwarf under this installation, known by any of `homes`. `cmdlines`
/// stands in for scanning `/proc/*/cmdline` (never `pgrep -f`, which matches the caller's own
/// command line — law-a-pattern-match-is-not-an-identity-check): each entry is `(pid, cmdline)`.
pub fn conflict_dwarf<'a>(
    homes: &[&str],
    cmdlines: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> Result<(), Conflict> {
    let trim = |h| str::trim_end_matches(h, '/');
    for (pid, cmd) in cmdlines {
        let Some(theirs) = dwarf_home(cmd).filter(|h| !h.is_empty()) else {
            continue;
        };
        if let Some(ours) = homes.iter().find(|ours| trim(ours) == trim(theirs)) {
            return Err(Conflict::new(
                format!("live dwarf running under this installation (pid {pid}): its --home {theirs} is this installation's {ours}"),
                "wait for it to finish, or run: world stop; then re-run install",
            ));
        }
    }
    Ok(())
}

/// Conflict 3: the landing gate's tree lock is held. `held` stands in for `flock -n <lock>
/// true` failing.
pub fn conflict_lock(lock: &str, held: bool) -> Result<(), Conflict> {
    if held {
        Err(Conflict::new(
            format!("landing pass in flight — gate tree lock is held at {lock}"),
            "wait for the landing pass to complete, then re-run install",
        ))
    } else {
        Ok(())
    }
}

/// Conflict 4a: the instance argument disagrees with the existing config's `SPIRA_INSTANCE`.
pub fn conflict_instance_arg(
    instance: &str,
    conf_instance: Option<&str>,
    conf_file: &str,
) -> Result<(), Conflict> {
    match conf_instance {
        Some(v) if !v.is_empty() && v != instance => Err(Conflict::new(
            format!("instance argument '{instance}' disagrees with config SPIRA_INSTANCE='{v}'"),
            format!("re-run without an instance argument, or edit SPIRA_INSTANCE in {conf_file}"),
        )),
        _ => Ok(()),
    }
}

/// The instance to install: the configured `spira.instance`, which an explicit request (argument
/// or `SPIRA_INSTANCE`) must agree with — a disagreement is refused, never resolved either way.
pub fn settle_instance(
    requested: Option<&str>,
    configured: Option<&str>,
) -> Result<String, Conflict> {
    match (requested, configured) {
        (Some(r), Some(c)) if r != c => Err(Conflict::new(
            format!("instance '{r}' disagrees with spira.instance='{c}' in the config"),
            "re-run without an instance argument, or edit spira.instance in the config",
        )),
        (Some(r), _) => Ok(r.to_string()),
        (None, Some(c)) => Ok(c.to_string()),
        (None, None) => Ok("prod".to_string()),
    }
}

/// Conflict 4b: another installed instance's sentinel already points its `SPIRA_RUN` at this
/// one's run directory. `other_sentinels` is `(unit_basename, its StandardOutput run dir)`,
/// already resolved and canonicalised by the caller.
pub fn conflict_instance_run<'a>(
    run_dir: &str,
    our_unit: &str,
    other_sentinels: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> Result<(), Conflict> {
    for (unit, other_run) in other_sentinels {
        if unit == our_unit {
            continue;
        }
        if other_run == run_dir {
            let other_instance = unit
                .strip_suffix(".service")
                .and_then(|s| s.rsplit('-').next())
                .unwrap_or(unit);
            return Err(Conflict::new(format!("instance '{other_instance}' units ({unit}) already point at SPIRA_RUN={run_dir}"), "use a different SPIRA_RUN, or uninstall the other instance first"));
        }
    }
    Ok(())
}

/// Conflict 5: a Dolt `sql-server` is listening on the configured port with a different
/// `data_dir`. `listening` stands in for the TCP probe; `servers` is `(cmdline, data_dir)`
/// for every `sql-server` process found under `/proc` (data_dir already extracted from
/// `--data-dir` or a `--config` file by the caller, and canonicalised).
pub fn conflict_dolt<'a>(
    dolt_data: &str,
    port: u16,
    listening: bool,
    servers: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> Result<(), Conflict> {
    if dolt_data.is_empty() || !listening {
        return Ok(());
    }
    for (_cmd, data_dir) in servers {
        if data_dir != dolt_data {
            return Err(Conflict::new(format!("Dolt server listening on port {port} is serving '{data_dir}' (not {dolt_data})"), "stop the other Dolt server or set SPIRA_DOLT_DATA to match its data directory"));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------
// SPIRA_PROD / SPIRA_DB guards
// ---------------------------------------------------------------------------------------

/// `_configure_prod_guard`: `CONFIGURE_PROD` must be the harness subdir (it holds `conf.sh`),
/// not the clone root.
pub fn configure_prod_guard(path: &str, has_conf_sh: bool) -> Result<(), String> {
    if path.is_empty() || has_conf_sh {
        return Ok(());
    }
    Err(format!("CONFIGURE_PROD ({path}) does not contain conf.sh — set CONFIGURE_PROD to the harness subdir: {path}/spira"))
}

/// `_prod_guard`: `SPIRA_PROD` must not be a git checkout — the release model requires it to
/// resolve through `<releases>/current`, which `release install-tarball` swaps atomically.
pub fn prod_guard(
    path: &str,
    is_git_checkout: bool,
    override_set: bool,
    releases: &str,
) -> Result<(), String> {
    if override_set {
        return Ok(());
    }
    if path.is_empty() {
        return Err("REFUSING — SPIRA_PROD resolved empty, so there is nothing to judge; set spira.prod in the config".into());
    }
    if !is_git_checkout {
        return Ok(());
    }
    Err(format!(
        "REFUSING — SPIRA_PROD ({path}) is a git checkout. The release model requires SPIRA_PROD to resolve through {releases}/current \
         (the symlink release install-tarball swaps on each deploy). Activate a release tarball first: release install-tarball <tarball>. \
         Override: SPIRA_INSTALL_PROD_GIT_CONSIDERED=1"
    ))
}

/// `_bootstrap_decision`: a missing `SPIRA_PROD`'s parent must resolve under `releases`
/// (phase 4 may bootstrap `releases/bootstrap` from the installing clone); otherwise refuse,
/// naming `release install-tarball`.
pub fn bootstrap_decision(prod: &str, releases_canon: &str) -> Result<(), String> {
    let parent = Path::new(prod)
        .parent()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_default();
    if parent == releases_canon || parent.starts_with(&format!("{releases_canon}/")) {
        return Ok(());
    }
    Err(format!("SPIRA_PROD ({prod}) does not exist — activate a release first: release install-tarball <tarball>"))
}

/// `_db_git_guard`: refuse a database inside a git checkout (any `.git` in a directory
/// above it), or whose own repository has a remote. The database's own repository with no
/// remote is allowed.
pub fn db_git_guard(
    db: &str,
    own_repo_remotes: &[String],
    ancestor_git_dir: Option<&str>,
) -> Result<(), String> {
    if db.is_empty() {
        return Ok(());
    }
    if !own_repo_remotes.is_empty() {
        return Err(format!(
            "REFUSING database at {db} — its own git repository has a remote ({}). A database with a git remote is one push from publishing every bead body. \
             Remove the remote (git -C {db} remote remove <name>) or move SPIRA_DB.",
            own_repo_remotes.join(" ")
        ));
    }
    if let Some(dir) = ancestor_git_dir {
        return Err(format!(
            "REFUSING database at {db} — it is inside a git checkout ({dir}). A git-tracked database accumulates internal notes and is one \"git add -A\" \
             from publishing every bead body. Set SPIRA_DB outside any git checkout in {toml}.",
            toml = spira_config::FILE_NAME
        ));
    }
    Ok(())
}

/// The beads store is always a server's: with no data directory there is no server to create it
/// on, so install refuses by the key's name.
pub fn require_dolt_data(dolt_data: Option<&str>) -> Result<String, String> {
    match dolt_data {
        Some(dir) if !dir.is_empty() => Ok(dir.to_string()),
        _ => Err("SPIRA_DOLT_DATA is unset — set spira.dolt_data to the directory the dolt server serves".into()),
    }
}

/// Install's launch requirement: `SPIRA_TOML` names the config and `SPIRA_RELEASE` the release
/// it installs. Either missing is a refusal naming it — no default config path, no release
/// found by searching upward from this binary.
pub fn require_declared(
    spira_toml: Option<&str>,
    spira_release: Option<&str>,
) -> Result<std::path::PathBuf, String> {
    if spira_toml.is_none_or(str::is_empty) {
        return Err(
            "SPIRA_TOML is not set — it names the one source of config; there is no default path"
                .into(),
        );
    }
    spira_config::release_env::release_root(spira_release)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tms2e4o)]
    #[test]
    fn install_without_spira_toml_refuses_naming_it() {
        let e = require_declared(None, Some("r")).unwrap_err();
        assert!(e.contains("SPIRA_TOML is not set"), "{e}");
    }

    #[test_id(tst6xco)]
    #[test]
    fn install_without_spira_release_refuses_naming_it() {
        let e = require_declared(Some("c/one-source.toml"), None).unwrap_err();
        assert!(e.contains("SPIRA_RELEASE is not set"), "{e}");
        assert_eq!(
            require_declared(Some("c/one-source.toml"), Some("r/")).unwrap(),
            std::path::PathBuf::from("r")
        );
    }

    #[test_id(ttigdrv)]
    #[test]
    fn conf_key_parsing_strips_quotes_and_expands_home() {
        let c = parse_conf_keys(
            "other.conf",
            "# comment\nSPIRA_INSTANCE=test\nSPIRA_RUN=\"~/run\"\nSPIRA_DB='$HOME/db'\nIGNORED=1\n",
            "opt/fixture",
        );
        assert_eq!(c.instance, "test");
        assert_eq!(c.values["SPIRA_RUN"], "opt/fixture/run");
        assert_eq!(c.values["SPIRA_DB"], "opt/fixture/db");
        assert!(!c.values.contains_key("IGNORED"));
    }

    #[test_id(tocorbe)]
    #[test]
    fn a_shared_run_dir_across_instances_collides() {
        let this: BTreeMap<&str, &str> = BTreeMap::from([("SPIRA_RUN", "run/prod")]);
        let other = OtherConf {
            file: "test.conf".into(),
            instance: "test".into(),
            values: BTreeMap::from([("SPIRA_RUN".to_string(), "run/prod".to_string())]),
        };
        assert!(check_path_collisions("prod", &this, &[other]).is_err());
    }

    #[test_id(tjho64i)]
    #[test]
    fn the_same_instance_never_collides_with_itself() {
        let this: BTreeMap<&str, &str> = BTreeMap::from([("SPIRA_RUN", "run/prod")]);
        let other = OtherConf {
            file: "prod.conf".into(),
            instance: "prod".into(),
            values: BTreeMap::from([("SPIRA_RUN".to_string(), "run/prod".to_string())]),
        };
        assert!(check_path_collisions("prod", &this, &[other]).is_ok());
    }

    #[test_id(t9r7pbz)]
    #[test]
    fn conflict_foreign_is_clear_when_no_unit_is_installed_or_it_matches() {
        assert!(conflict_foreign("prod", None, "home").is_ok());
        assert!(conflict_foreign("prod", Some("home"), "home").is_ok());
        assert!(conflict_foreign("prod", Some("other"), "home").is_err());
    }

    #[test_id(thhl649)]
    #[test]
    fn conflict_dwarf_matches_the_full_argv_entry_only() {
        let check = |cmd: &str| conflict_dwarf(&["home"], [("123", cmd)]);
        let live = check("rels/t1/bin/dwarf\0--home\0home\0builder").unwrap_err();
        assert!(live.message.contains("pid 123"), "{}", live.message);
        assert!(check("rels/t1/bin/dwarf\0--home\0other\0builder").is_ok());
        // A caller whose OWN cmdline merely mentions the path must not match —
        // law-a-pattern-match-is-not-an-identity-check.
        assert!(check("grep\0-alFf\0/dev/stdin\0rels/t1/bin/dwarf --home home").is_ok());
        assert!(
            check("bash\0rels/t1/bin/dwarf\0--home\0home").is_ok(),
            "argv[0] is not dwarf"
        );
        assert!(check("rels/t1/bin/dwarf\0--home\0home\0--escape\0builder").is_err());
        assert!(
            check("rels/t1/bin/dwarf\0--home\0home/\0builder").is_err(),
            "a trailing slash on the argv"
        );
        assert!(
            conflict_dwarf(
                &["home/"],
                [("123", "rels/t1/bin/dwarf\0--home\0home\0builder")]
            )
            .is_err(),
            "a trailing slash on our name"
        );
        assert!(
            live.remedy.contains("world stop") && !live.remedy.contains("world.sh"),
            "{}",
            live.remedy
        );
    }

    #[test_id(tisn0z8)]
    #[test]
    fn conflict_dolt_is_clear_unless_a_different_data_dir_is_being_served() {
        assert!(conflict_dolt("dolt", 3307, false, []).is_ok());
        assert!(conflict_dolt("dolt", 3307, true, [("sql-server", "dolt")]).is_ok());
        assert!(conflict_dolt("dolt", 3307, true, [("sql-server", "other")]).is_err());
    }

    #[test_id(ta8o2mh)]
    #[test]
    fn bootstrap_decision_requires_prods_parent_under_releases() {
        assert!(bootstrap_decision("releases/bootstrap", "releases").is_ok());
        assert!(bootstrap_decision("elsewhere/spira", "releases").is_err());
    }

    #[test_id(t2aqdc8)]
    #[test]
    fn conflict_lock_is_clear_unless_the_gate_tree_lock_is_held() {
        assert!(conflict_lock("run/.gate.lock", false).is_ok());
        let e = conflict_lock("run/.gate.lock", true).unwrap_err();
        assert!(
            e.message.contains("landing pass in flight"),
            "{}",
            e.message
        );
    }

    #[test_id(tgscalc)]
    #[test]
    fn conflict_instance_arg_is_clear_unless_it_disagrees_with_the_existing_config() {
        assert!(conflict_instance_arg("prod", None, "spira.conf").is_ok());
        assert!(conflict_instance_arg("prod", Some("prod"), "spira.conf").is_ok());
        let e = conflict_instance_arg("test", Some("prod"), "spira.conf").unwrap_err();
        assert!(e.message.contains("disagrees"), "{}", e.message);
    }

    #[test_id(towb8ty)]
    #[test]
    fn settle_instance_follows_the_config_and_refuses_a_disagreeing_request() {
        assert_eq!(settle_instance(None, Some("lab")).unwrap(), "lab");
        assert_eq!(settle_instance(Some("lab"), Some("lab")).unwrap(), "lab");
        assert_eq!(settle_instance(Some("lab"), None).unwrap(), "lab");
        assert_eq!(settle_instance(None, None).unwrap(), "prod");
        let e = settle_instance(Some("prod"), Some("lab")).unwrap_err();
        assert!(e.message.contains("disagrees"), "{}", e.message);
    }

    #[test_id(tfwjou4)]
    #[test]
    fn conflict_instance_run_is_clear_unless_another_instance_shares_the_run_dir() {
        assert!(conflict_instance_run("run/prod", "spira-sentinel-prod.service", []).is_ok());
        // The same unit name (our own) is never a conflict, whatever its run dir says.
        assert!(conflict_instance_run(
            "run/prod",
            "spira-sentinel-prod.service",
            [("spira-sentinel-prod.service", "run/prod")]
        )
        .is_ok());
        let e = conflict_instance_run(
            "run/prod",
            "spira-sentinel-prod.service",
            [("spira-sentinel-test.service", "run/prod")],
        )
        .unwrap_err();
        assert!(e.message.contains("instance 'test'"), "{}", e.message);
    }

    #[test_id(tq5gcwb)]
    #[test]
    fn prod_guard_refuses_a_git_checkout_unless_overridden() {
        assert!(prod_guard("prod", false, false, "releases").is_ok());
        assert!(
            prod_guard("prod", true, true, "releases").is_ok(),
            "the override bypasses it"
        );
        let e = prod_guard("prod", true, false, "releases").unwrap_err();
        assert!(e.contains("git checkout"), "{e}");
        assert!(prod_guard("", false, false, "releases").is_err());
    }

    #[test_id(t3w4nbi)]
    #[test]
    fn configure_prod_guard_requires_conf_sh_at_the_named_path() {
        assert!(
            configure_prod_guard("", false).is_ok(),
            "unset is not this guard's concern"
        );
        assert!(configure_prod_guard("harness", true).is_ok());
        let e = configure_prod_guard("harness", false).unwrap_err();
        assert!(e.contains("does not contain conf.sh"), "{e}");
    }

    #[test_id(t6gi4u0)]
    #[test]
    fn db_git_guard_refuses_a_remote_before_an_ancestor_checkout() {
        assert!(
            db_git_guard("db", &["origin".to_string()], Some("checkout"))
                .unwrap_err()
                .contains("remote")
        );
        assert!(db_git_guard("db", &[], Some("checkout"))
            .unwrap_err()
            .contains("checkout"));
        assert!(db_git_guard("db", &[], None).is_ok());
    }
}

/// The first ancestor directory of `path` a service user outside its owner cannot traverse:
/// neither world-executable, nor group-executable with the directory's group being `gid`.
pub fn untraversable_ancestor(path: &Path, gid: Option<u32>) -> Option<PathBuf> {
    use std::os::unix::fs::MetadataExt;
    path.ancestors()
        .skip(1)
        .filter(|a| !a.as_os_str().is_empty())
        .find_map(|dir| {
            let md = std::fs::metadata(dir).ok()?;
            let mode = md.mode();
            let ok = mode & 0o001 != 0 || (mode & 0o010 != 0 && Some(md.gid()) == gid);
            (!ok).then(|| dir.to_path_buf())
        })
}

#[cfg(test)]
mod traverse_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn dir_with(mode: u32) -> testkit::TempDir {
        let d = testkit::TempDir::new("trav");
        std::fs::set_permissions(d.path(), std::fs::Permissions::from_mode(mode)).unwrap();
        d
    }

    #[test_id(tkl4krf)]
    #[test]
    fn a_closed_ancestor_is_named_and_an_open_one_is_not() {
        let closed = dir_with(0o750);
        let bin = closed.path().join("bin/spira-lc");
        assert_eq!(
            untraversable_ancestor(&bin, None),
            Some(closed.path().to_path_buf())
        );
        let open = dir_with(0o755);
        assert_eq!(
            untraversable_ancestor(&open.path().join("bin/spira-lc"), None),
            None
        );
    }

    #[test_id(tbohv7b)]
    #[test]
    fn an_unset_dolt_data_directory_is_refused_by_the_keys_name() {
        for unset in [None, Some("")] {
            let e = require_dolt_data(unset).unwrap_err();
            assert!(
                e.contains("SPIRA_DOLT_DATA") && e.contains("spira.dolt_data"),
                "{e}"
            );
        }
        assert_eq!(require_dolt_data(Some("d")), Ok("d".to_string()));
    }
}
