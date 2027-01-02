//! The host's side of a boxed session's checks. Everything that runs the session's code goes to
//! testenv's confined runner on the session's commit: nothing here runs, configures from or reads
//! through the session's work tree, and a command that cannot run confined is refused.

use std::path::{Path, PathBuf};
use std::time::Duration;

use repo_contract::ports::Ports;
use repo_contract::shell::{DevShell, ShellEnv};
use spira_provider_sdk::env_names;
use system_paths::boxed::{
    KEPT_ANSWERS, KEPT_ANSWERS_ENV, NO_CONTAINERS_ENV, PACKAGES, PACKAGES_ENV, TEST_REGISTRY,
    TEST_REGISTRY_COPY,
};
use testenv::confined::{git, Confined, Job, Ran, Source};

/// The rows' PATH: the dev shell's, then the release, then the image's own.
const WITH_RELEASE: &str = r#"PATH="${WORK_SHELL_PATH:+$WORK_SHELL_PATH:}$SPIRA_RELEASE/bin:$SPIRA_RELEASE/spira:$PATH"; export PATH; exec "$@""#;
/// A row's program, under `work checks --supervise`: `$1` is that `work`, `$2` the row's name.
const SUPERVISED: &str = r#"PATH="${WORK_SHELL_PATH:+$WORK_SHELL_PATH:}$SPIRA_RELEASE/bin:$SPIRA_RELEASE/spira:$PATH"; export PATH; work=$1 row=$2; shift 2; exec "$work" checks --supervise "$row" -- "$@""#;
/// [`SUPERVISED`] for a row that declares `build`: `$3` is its package and its program.
const BUILD_THEN_RUN: &str = r#"PATH="${WORK_SHELL_PATH:+$WORK_SHELL_PATH:}$SPIRA_RELEASE/bin:$SPIRA_RELEASE/spira:$PATH"; export PATH; work=$1 row=$2; shift 2; "$work" checks --supervise "$row" -- cargo build -p "$1" --bin "$1" && program="${CARGO_TARGET_DIR:-target}/debug/$1" && shift && exec "$work" checks --supervise "$row" -- "$program" "$@""#;
/// The dev shell's PATH, for the two scripts above: set as PATH it would lose the image's.
const SHELL_PATH_ENV: &str = "WORK_SHELL_PATH";
/// Where `{record}` points, below the container's own temporary directory.
const RECORD: &str = "spira-check-record.json";
const METADATA_TIMEOUT: Duration = Duration::from_secs(60);
pub const CONTRACT_TIMEOUT: Duration = Duration::from_secs(3600);
/// In the worktree's git directory, which no box sees: the checks this side judged green.
const JUDGED: &str = "spira-checks.judged";

pub struct Session {
    pub git_dir: PathBuf,
    pub common: PathBuf,
    pub bead: String,
    pub source: Source,
    /// The repository's registry name.
    repo: Option<String>,
    runner: Option<Confined>,
    /// Set by `preflight`.
    shell: Option<ShellEnv>,
    /// The landing ref's commit on the host.
    landed: Option<String>,
    /// Set by `preflight`: the npm cache the rows install from.
    packages: Option<PathBuf>,
}

/// What one confined run is handed: the host's `shares` of the machine, `mounts`, and its kept
/// `deps-lint` answers from `kept`. The variable naming them is set with or without any: a container has no source to read
/// one from.
fn job<'a>(
    source: &'a Source,
    bead: &str,
    argv: Vec<String>,
    shares: Vec<(String, String)>,
    mut mounts: Vec<(PathBuf, String)>,
    kept: Option<PathBuf>,
    timeout: Duration,
) -> Job<'a> {
    let answers = kept.filter(|d| d.is_dir());
    mounts.extend(answers.map(|d| (d, KEPT_ANSWERS.to_string())));
    let mut env = [
        (spira_config::RELEASE_ENV, system_paths::boxed::RELEASE),
        (env_names::TOML, system_paths::boxed::CONFIG),
        (gate::engine::BEAD_ENV, bead),
        (KEPT_ANSWERS_ENV, KEPT_ANSWERS),
        (NO_CONTAINERS_ENV, "1"),
        ("CARGO_NET_OFFLINE", "true"),
        // The image's user need not be the one the checkout belongs to.
        ("GIT_CONFIG_COUNT", "1"),
        ("GIT_CONFIG_KEY_0", "safe.directory"),
        ("GIT_CONFIG_VALUE_0", "*"),
    ]
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .to_vec();
    env.extend(shares);
    Job {
        source,
        argv,
        env,
        ro_mounts: mounts,
        timeout,
    }
}

/// The variables a row is handed from the dev shell; none without one.
fn shell_vars(shell: Option<&ShellEnv>) -> impl Iterator<Item = (String, String)> + '_ {
    shell
        .into_iter()
        .flat_map(ShellEnv::row_vars)
        .map(|(k, v)| match k.as_str() {
            "PATH" => (SHELL_PATH_ENV.to_string(), v.clone()),
            _ => (k.clone(), v.clone()),
        })
}

fn release_mounts() -> Vec<(PathBuf, String)> {
    let env = std::env::var(spira_config::RELEASE_ENV).ok();
    let Some(release) = crate::trusted::release_root(env.as_deref()) else {
        return Vec::new();
    };
    let at = system_paths::boxed::RELEASE;
    let mut mounts: Vec<(PathBuf, String)> = ["bin", "spira"]
        .iter()
        .map(|d| (release.join(d), format!("{at}/{d}")))
        .filter(|(from, _)| from.is_dir())
        .collect();
    let nix = Path::new(system_paths::NIX);
    if nix.is_dir() {
        mounts.push((nix.to_path_buf(), system_paths::NIX.to_string()));
    }
    mounts
}

impl Session {
    /// The session whose work tree is `root`, at the commit its branch is on.
    pub fn open(root: &Path, bead: &str) -> Result<Session, String> {
        let at = |args: &[&str]| git(root, &[], args);
        let dir =
            |flag: &str| at(&["rev-parse", "--path-format=absolute", flag]).map(PathBuf::from);
        let common = dir("--git-common-dir")?;
        let checkout = common
            .parent()
            .ok_or("cannot find the checkout")?
            .to_path_buf();
        let reg =
            spira_config::repos::Registry::from_env_checkout(std::env::vars().collect(), &checkout);
        let shown = checkout.to_string_lossy();
        let mut refs: Vec<(String, String)> = Vec::new();
        let landref = spira_config::repos::landref(&reg, &shown);
        let landed = landref
            .as_ref()
            .and_then(|r| at(&["rev-parse", "--verify", "-q", &format!("{r}^{{commit}}")]).ok());
        for name in [Some(crate::CHECKS_BASE.to_string()), landref]
            .into_iter()
            .flatten()
        {
            // A ref the host does not have is one the check cannot read unboxed either.
            let Ok(full) = at(&["rev-parse", "--verify", "-q", "--symbolic-full-name", &name])
            else {
                continue;
            };
            let sha = at(&["rev-parse", "--verify", "-q", &format!("{name}^{{commit}}")])?;
            if !full.is_empty() && refs.iter().all(|(n, _)| *n != full) {
                refs.push((full, sha));
            }
        }
        Ok(Session {
            git_dir: dir("--git-dir")?,
            repo: reg.name_at(&shown),
            bead: bead.to_string(),
            source: Source {
                repo: checkout,
                commit: at(&["rev-parse", "HEAD"])?,
                branch: at(&["symbolic-ref", "--short", "-q", "HEAD"])?,
                refs,
            },
            common,
            runner: None,
            shell: None,
            landed,
            packages: None,
        })
    }

    /// The repository's registry name.
    pub fn registered(&self) -> Option<&str> {
        self.repo.as_deref()
    }

    /// The text of `path` in the commit under test; `None` when it holds no such file. Never read
    /// from the work tree, where the session could put a link to anything of the host's.
    fn committed(&self, path: &str) -> Result<Option<String>, String> {
        let at = |args: &[&str]| git(&self.source.repo, &[], args);
        let commit = &self.source.commit;
        if at(&["ls-tree", "--full-tree", commit, "--", path])?.is_empty() {
            return Ok(None);
        }
        at(&["cat-file", "blob", &format!("{commit}:{path}")]).map(Some)
    }

    /// The rows the commit under test declares.
    pub fn rows(&self) -> Result<Vec<habits::config::Check>, String> {
        crate::rows_of(
            self.committed(".spira/checks.toml")?.as_deref(),
            self.committed(gate::def::PATH)?.as_deref(),
        )
    }

    fn runner(&mut self) -> Result<&Confined, String> {
        if self.runner.is_none() {
            let repo = self.repo.as_deref().ok_or(
                "needs an image the repository does not declare (it is not in the repo registry)",
            )?;
            self.runner = Some(Confined::open(
                repo,
                self.git_dir.join("spira-confined"),
                toolbox()?,
            )?);
        }
        self.runner.as_ref().ok_or_else(|| "no runner".to_string())
    }

    /// Refuses, before anything runs, rows that cannot all run confined, naming each.
    pub fn preflight(&mut self, rows: &[habits::config::Check]) -> Result<(), String> {
        if let Some(why) = needs_refusal(rows) {
            return Err(why);
        }
        self.runner()
            .map(drop)
            .and_then(|()| {
                self.shell = self.dev_shell()?;
                if crate::packages::wanted(rows) {
                    self.packages = self.fetch_packages()?;
                }
                Ok(())
            })
            .map_err(|why| cannot_run(&names(rows), &why))
    }

    /// The dev shell of the repository's landing ref: the host evaluates its flake, so never the
    /// one in the commit under test.
    fn dev_shell(&self) -> Result<Option<ShellEnv>, String> {
        let Some(repo) = self.repo.as_deref() else {
            return Ok(None);
        };
        match repo_contract::real::Real::from_env()?.shell_env(repo, None) {
            Ok(DevShell::Entered(env)) => Ok(Some(env)),
            Ok(DevShell::Undeclared) => Ok(None),
            Ok(DevShell::DoesNotEnter(why)) | Err(why) => Err(format!(
                "needs the dev shell of the landing ref, which the host cannot enter: {why}"
            )),
        }
    }

    /// Fetched with the tools of the landing ref's dev shell, where it declares one.
    fn fetch_packages(&self) -> Result<Option<PathBuf>, String> {
        let path = crate::row_dirs(self.shell.as_ref(), crate::trusted::process_dirs(false));
        crate::packages::fetch(
            &self.source.repo,
            self.landed.as_deref(),
            &self.source.commit,
            &self.git_dir.join("spira-confined"),
            &path,
        )
    }

    /// The host's test registry as it stands, so that a row's deny list is the host's; `None`
    /// from a release that ships no registry.
    fn registry(&self) -> Result<Option<PathBuf>, String> {
        let dirs = crate::trusted::process_dirs(false);
        let Some(exe) = crate::trusted::resolve("test-registry", &dirs) else {
            return Ok(None);
        };
        let dir = self.git_dir.join("spira-confined");
        let at = dir.join(format!("test-registry-{}.sqlite", std::process::id()));
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let _ = std::fs::remove_file(&at);
        let call = |args: &[&std::ffi::OsStr]| {
            let out = spira_config::bounded::bounded_for(&exe, "60")
                .args(args)
                .output()
                .map_err(|e| format!("cannot run test-registry: {e}"))?;
            out.status.success().then_some(()).ok_or_else(|| {
                format!(
                    "the test registry cannot be copied: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                )
            })
        };
        // A registry no one has opened has no file to copy; reading it makes one.
        call(&["deny-list".as_ref(), "--at".as_ref(), "0".as_ref()])?;
        call(&["backup".as_ref(), "--out".as_ref(), at.as_os_str()])?;
        Ok(Some(at))
    }

    /// The config the container reads, written where it can be mounted from.
    fn config(&self) -> Result<PathBuf, String> {
        let repo = self
            .repo
            .as_deref()
            .ok_or("the repository is not registered")?;
        let spec = spira_config::discover(None).ok_or("there is no config to read")?;
        let doc = confined_config(
            spira_config::merge_layers(&spec.to_string_lossy())?,
            repo,
            &spira_config::process::cfg("SPIRA_ID_PREFIX")?,
            toolbox()?.as_ref(),
        );
        let dir = self.git_dir.join("spira-confined");
        let at = dir.join(format!("config-{}.toml", std::process::id()));
        let text = toml::to_string(&doc).map_err(|e| format!("cannot write the config: {e}"))?;
        std::fs::create_dir_all(&dir)
            .and_then(|()| std::fs::write(&at, text))
            .map_err(|e| format!("cannot write {}: {e}", at.display()))?;
        Ok(at)
    }

    fn run(
        &mut self,
        argv: Vec<String>,
        shell: Option<&ShellEnv>,
        mut mounts: Vec<(PathBuf, String)>,
        timeout: Duration,
    ) -> Result<Ran, String> {
        let config = self.config()?;
        mounts.extend(release_mounts());
        mounts.push((config, system_paths::boxed::CONFIG.to_string()));
        let copy = self.registry()?;
        if let Some(copy) = &copy {
            mounts.push((copy.clone(), TEST_REGISTRY_COPY.to_string()));
        }
        let source = self.source.clone();
        // With none published a row runs without one and refuses by name where it needs a number.
        let shares = spira_config::shares::configured().map_or_else(
            |why| {
                eprintln!("shares: {why}");
                Vec::new()
            },
            Vec::from,
        );
        let mut job = job(
            &source,
            &self.bead,
            argv,
            shares,
            mounts,
            spira_config::toolbox::kept_lint_answers(),
            timeout,
        );
        // A later variable wins, so the dev shell's go first.
        job.env = shell_vars(shell).chain(job.env).collect();
        if let Some(packages) = &self.packages {
            job.ro_mounts.push((packages.clone(), PACKAGES.to_string()));
            job.env
                .push((PACKAGES_ENV.to_string(), PACKAGES.to_string()));
        }
        let ran = self.runner().and_then(|runner| runner.run(job));
        if let Some(copy) = copy {
            let _ = std::fs::remove_file(copy);
        }
        ran
    }

    /// `argv` under `script`, confined.
    fn script(
        &mut self,
        script: &str,
        argv: &[String],
        shell: Option<&ShellEnv>,
        mounts: Vec<(PathBuf, String)>,
        timeout: Duration,
    ) -> Result<Ran, String> {
        // The registry is opened for writing, and npm writes to its cache, so each from a copy of
        // the read-only one.
        let script = format!(
            "[ ! -f {TEST_REGISTRY_COPY} ] || cp {TEST_REGISTRY_COPY} {TEST_REGISTRY}; \
             [ -z \"${{{PACKAGES_ENV}:-}}\" ] || {{ npm_config_cache=$(mktemp -d) && \
             cp -R \"${PACKAGES_ENV}/.\" \"$npm_config_cache\" && chmod -R u+w \"$npm_config_cache\" && \
             export npm_config_cache npm_config_offline=true; }} || exit; {script}"
        );
        let mut all = ["sh", "-c", &script, "sh"].map(String::from).to_vec();
        all.extend(argv.iter().cloned());
        self.run(all, shell, mounts, timeout)
    }

    /// One row's expanded `argv`; `Err` is why it could not run confined.
    pub fn row(&mut self, row: &habits::config::Check, argv: &[String]) -> Result<Ran, String> {
        let script = if row.build.is_some() {
            BUILD_THEN_RUN
        } else {
            SUPERVISED
        };
        let shell = self.shell.clone();
        // The host's own `work`, so the box need not hold one.
        let work = std::env::current_exe().map_err(|e| format!("cannot find `work`: {e}"))?;
        let at = format!("{}/work", system_paths::guest::RELEASE_BIN);
        let mut all = vec![at.clone(), row.name.clone()];
        all.extend_from_slice(argv);
        self.script(
            script,
            &all,
            shell.as_ref(),
            vec![(work, at)],
            Duration::from_millis(row.budget_ms.max(1)),
        )
    }

    pub fn record_path(&self) -> PathBuf {
        Path::new(system_paths::TMP).join(RECORD)
    }

    /// `cargo metadata` of the commit under test, its paths rewritten to `onto`, where the same
    /// sources can be read on the host. Cargo obeys the tree's own config, so it runs confined.
    pub fn metadata(&mut self, onto: &Path) -> Result<String, String> {
        let argv = [
            "sh",
            "-c",
            "cargo metadata --format-version 1 --no-deps 2>/dev/null",
        ]
        .map(String::from)
        .to_vec();
        let ran = self.run(argv, None, Vec::new(), METADATA_TIMEOUT)?;
        if ran.rc != 0 {
            return Err(format!("cargo metadata failed with exit status {}", ran.rc));
        }
        Ok(ran.output.replace(
            &format!("\"{}", system_paths::guest::WORK),
            &format!("\"{}", onto.display()),
        ))
    }

    /// `repo-contract check` of the commit under test: its exit status and output.
    pub fn contract(&mut self, exe: &Path) -> Result<(i32, String), String> {
        let repo = self.repo.clone().unwrap_or_default();
        let exe = std::fs::canonicalize(exe).map_err(|e| format!("{}: {e}", exe.display()))?;
        let at = format!("{}/repo-contract", system_paths::guest::RELEASE_BIN);
        let argv = [
            &at,
            "check",
            &repo,
            "--tree",
            system_paths::guest::WORK,
            "--clauses",
            crate::contract::FENCE_CLAUSES,
        ]
        .map(String::from)
        .to_vec();
        let ran = self
            .script(
                WITH_RELEASE,
                &argv,
                None,
                vec![(exe, at.clone())],
                CONTRACT_TIMEOUT,
            )
            .map_err(|why| format!("the contract check cannot run confined: {why}"))?;
        Ok((ran.rc, ran.output))
    }

    /// What a verdict is about: the commit, where it forked from the base, and its checks.
    fn key(&self) -> Result<String, String> {
        let commit = &self.source.commit;
        let fork = git(
            &self.source.repo,
            &[],
            &["merge-base", crate::CHECKS_BASE, commit],
        )
        .unwrap_or_else(|_| "-".into());
        let rows = self.committed(".spira/checks.toml")?.unwrap_or_default();
        Ok(crate::checks_pass_key(commit, &fork, &rows))
    }

    /// Records a green run, with the failing tests it waived.
    pub fn record(&self, waived: &[String]) {
        if let Ok(key) = self.key() {
            let _ = std::fs::write(
                self.git_dir.join(JUDGED),
                format!("{key}\n{}\n", waived.join(",")),
            );
        }
    }

    /// The tests waived by a green run already recorded for this commit.
    pub fn judged(&self) -> Option<String> {
        let recorded = std::fs::read_to_string(self.git_dir.join(JUDGED)).ok()?;
        let mut lines = recorded.lines();
        (lines.next()? == self.key().ok()?).then(|| lines.next().unwrap_or_default().to_string())
    }
}

pub fn toolbox() -> Result<Option<spira_config::toolbox::Toolbox>, String> {
    spira_config::toolbox::Toolbox::parse(
        std::env::var(system_paths::boxed::TOOLBOX_ENV)
            .ok()
            .as_deref(),
    )
}

/// The host's `[spira]` table whole, since a resolve in the container refuses any key left
/// undeclared, and of the registry only this repository's entry, at the checkout.
fn confined_config(
    mut host: toml::map::Map<String, toml::Value>,
    repo: &str,
    id_prefix: &str,
    toolbox: Option<&spira_config::toolbox::Toolbox>,
) -> toml::map::Map<String, toml::Value> {
    let table = |v: Option<toml::Value>| match v {
        Some(toml::Value::Table(t)) => t,
        _ => toml::map::Map::new(),
    };
    let mut spira = table(host.remove("spira"));
    spira.insert("instance".into(), "prod".into());
    spira.insert("id_prefix".into(), id_prefix.into());
    spira.insert("test_registry_path".into(), TEST_REGISTRY.into());
    // A program here builds its children's PATH from the container's HOME and `spira.path`, so
    // the toolbox's own directories are reached only through the latter.
    let path = toolbox.and_then(|t| t.env.iter().find(|(k, _)| k == "PATH"));
    if let Some((_, path)) = path {
        let host = spira.get("path").and_then(|p| p.as_str()).unwrap_or("");
        let both = [host, path].join(":").trim_matches(':').to_string();
        spira.insert("path".into(), both.into());
    }
    let mut entry = table(table(host.remove("repo")).remove(repo));
    entry.insert("path".into(), system_paths::guest::WORK.into());
    let repos = toml::map::Map::from_iter([(repo.to_string(), entry.into())]);
    toml::map::Map::from_iter([
        ("spira".to_string(), spira.into()),
        ("repo".to_string(), repos.into()),
    ])
}

fn names(rows: &[habits::config::Check]) -> Vec<&str> {
    rows.iter().map(|r| r.name.as_str()).collect()
}

/// The refusal for rows that cannot run confined.
pub fn cannot_run(rows: &[&str], why: &str) -> String {
    let rows: Vec<String> = rows.iter().map(|r| format!("{r:?}")).collect();
    format!(
        "check {} cannot run in the confined runner, and is never run anywhere else: it {why}",
        rows.join(", ")
    )
}

/// The refusal for the first row that declares a need the confined runner does not meet.
pub fn needs_refusal(rows: &[habits::config::Check]) -> Option<String> {
    let row = rows.iter().find(|r| !r.needs.is_empty())?;
    Some(cannot_run(
        &[&row.name],
        &format!(
            "needs {}, which a confined check does not have (no network, no capabilities); drop the need from .spira/checks.toml or take the row out",
            row.needs.join(", ")
        ),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tqm4v8d)]
    #[test]
    fn the_confined_config_declares_every_key_the_host_does_and_only_this_repository() {
        let host = toml::from_str(
            "[spira]\nhome_repo = \"h\"\nid_prefix = \"old\"\n\
             [repo.r]\npath = \"host-path\"\nbase = \"main\"\n\
             [repo.other]\npath = \"o\"\n[persona.p]\nsign_ins = []\n",
        )
        .unwrap();
        let tools = spira_config::toolbox::Toolbox {
            env: vec![("PATH".into(), "tools".into())],
            ..Default::default()
        };
        let doc = confined_config(host, "r", "sp", Some(&tools));
        assert_eq!(doc["spira"]["path"].as_str(), Some("tools"));
        assert_eq!(doc["spira"]["home_repo"].as_str(), Some("h"));
        assert_eq!(doc["spira"]["id_prefix"].as_str(), Some("sp"));
        assert_eq!(doc["spira"]["instance"].as_str(), Some("prod"));
        assert_eq!(doc["repo"]["r"]["base"].as_str(), Some("main"));
        assert_eq!(
            doc["repo"]["r"]["path"].as_str(),
            Some(system_paths::guest::WORK)
        );
        assert!(doc["repo"].get("other").is_none() && !doc.contains_key("persona"));
    }

    #[test_id(tr4h8mj)]
    #[test]
    fn a_job_is_handed_the_hosts_shares_and_kept_answers_and_told_of_those_even_with_none() {
        let t = testkit::TempDir::new("confined-answers");
        let source = Source {
            repo: t.path().to_path_buf(),
            commit: String::new(),
            branch: String::new(),
            refs: Vec::new(),
        };
        let shares = spira_config::shares::Shares { jobs: 3, tests: 5 }.env();
        let handed = |kept| {
            let job = job(
                &source,
                "sp-x",
                Vec::new(),
                shares.to_vec(),
                Vec::new(),
                kept,
                METADATA_TIMEOUT,
            );
            assert!(job.env.ends_with(&shares), "{:?}", job.env);
            let told = job.env.iter().find(|(k, _)| k == KEPT_ANSWERS_ENV);
            (told.map(|(_, v)| v.clone()), job.ro_mounts)
        };
        let at = KEPT_ANSWERS.to_string();
        assert_eq!(
            handed(Some(t.path().to_path_buf())),
            (Some(at.clone()), vec![(t.path().to_path_buf(), at.clone())])
        );
        for none in [None, Some(t.path().join("absent"))] {
            assert_eq!(handed(none), (Some(at.clone()), Vec::new()));
        }
    }

    #[test_id(tn7q2ka)]
    #[test]
    fn a_row_that_needs_the_network_is_refused_by_name_with_what_it_lacks() {
        let rows = habits::config::parse_checks(
            "[[check]]\nname = \"a\"\nrun = \"true\"\n[[check]]\nname = \"fetch\"\nrun = \"true\"\nneeds = [\"network\"]\n",
        )
        .unwrap();
        let why = needs_refusal(&rows).unwrap();
        assert!(
            why.contains("\"fetch\"") && why.contains("needs network"),
            "{why}"
        );
        assert!(!why.contains("\"a\""), "{why}");
        assert_eq!(needs_refusal(&rows[..1]), None);
    }
}
