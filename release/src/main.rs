//! `release` — build, verify, activate, rollback and prune spira-releases/<sha>. DESIGN.md.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;
use release::activate::{self, Ctx};
use release::bind;
use release::build::{self, BuildOpts, RealCargo};
use release::config::{self, Config, Flags};
use release::git::RealGit;
use release::install::{self, InstallOpts, RealUnpack};
use release::intake::{self, RealTemplates};
use release::machine::{self, ReleaseState};
use release::session_hook;
use release::systemctl::RealSystemctl;
use release::verify::{self, VerifyOpts};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

const USAGE: &str = "usage:
  release build <commit> [--repo R] [--target-dir T | --bin-dir D] [--clean-image-entries F]
  release verify <sha> [--no-pre-activate] [--clean-image-entries F]   (F: the entries the executor's image adds, one path a line; with it a name clash with an executable a clean worker lacks exits 83)
  release host-settings <tree>   (one line per REQUIRED setting this host leaves unfilled for <tree>: what build and verify would refuse, exiting 75)
  release config-stage <tree>   (prints SPIRA_TOML with <tree>'s config delta applied; the layers stay in a scratch dir)
  release activate <sha> [--hotfix <reason>] [--repo R] [--landed-ref REF] [--settle SECS] [--read-limit-ms MS] [--warm-wait SECS]
  release rollback [--require-ready] [--repo R] [--settle SECS]   (--require-ready: stand only on a target that comes up and is ready, else restore the starting release and exit 1)
  release prune [--keep N]
  release status [--json]
  release activating   (prints `none`, or the running activation's sha and the units it waits on, as JSON)
  release import <tarball>   (a published tarball becomes release <sha>, for verify and activate; current does not move)
  release bind create|update <release> <commit> <tarball> [--repo R]   (record that <release> was packed from <commit>: the tarball's source tree must be exactly that commit's)
  release bind read <release> | list | delete <release>
  release install-tarball <tarball> [--answers FILE] [--dry-run] [--settle SECS] [--skip-restart]
  release smoke --tarball <path> [--agent <path>] [--executor <path>]   install fresh, land one item (and one through the executor), PASS|FAIL
  release smoke-annotate <log>   (prints one ::error:: annotation per FAIL record of a smoke log)
  release smoke-local <tree>   build <tree>'s tarball, run smoke in a container, record the pass
  release session-hook install|status|uninstall|prune <substring>
  release intake install|status|uninstall
  release round-recert --batch <id> --repo <repo>   (drive one certification pass of an open round in its own unit)
every subcommand also takes --releases D and --run D
activate and rollback exit 75, having changed nothing, while another activation or rollback is running (see `release activating`); they fail otherwise with 1 or 2";

struct Args {
    pos: Vec<String>,
    flags: Flags,
    repo: Option<PathBuf>,
    target_dir: Option<PathBuf>,
    bin_dir: Option<PathBuf>,
    clean_image_entries: Option<PathBuf>,
    hotfix: Option<String>,
    require_ready: bool,
    landed_ref: String,
    settle: Duration,
    steady: Duration,
    warm_wait: Duration,
    pre_activate: bool,
    dry_run: bool,
    stage: Option<String>,
    deadline: Duration,
    skip_restart: bool,
    answers: Option<PathBuf>,
    json: bool,
}

fn parse(argv: &[String]) -> Result<Args, String> {
    let mut a = Args {
        pos: Vec::new(),
        flags: Flags::default(),
        repo: None,
        target_dir: None,
        bin_dir: None,
        clean_image_entries: None,
        hotfix: None,
        require_ready: false,
        landed_ref: "local/main".into(),
        settle: Duration::from_secs(3),
        steady: Duration::from_millis(3000),
        warm_wait: runtime::socket::STORE_RESTART, // batch-job: bounded wait for the store server to answer its first reads
        pre_activate: true,
        dry_run: false,
        stage: None,
        // batch-job: a release restart waits on every unit to come back
        deadline: Duration::from_secs(120),
        skip_restart: false,
        answers: None,
        json: false,
    };
    let mut it = argv.iter();
    while let Some(x) = it.next() {
        let mut val = |name: &str| {
            it.next()
                .cloned()
                .ok_or_else(|| format!("{name} needs a value"))
        };
        match x.as_str() {
            "--releases" => a.flags.releases = Some(val(x)?.into()),
            "--run" => a.flags.run = Some(val(x)?.into()),
            "--keep" => {
                a.flags.keep = Some(
                    val(x)?
                        .parse()
                        .map_err(|_| "--keep needs a whole number".to_string())?,
                )
            }
            "--repo" => a.repo = Some(val(x)?.into()),
            "--target-dir" => a.target_dir = Some(val(x)?.into()),
            "--bin-dir" => a.bin_dir = Some(val(x)?.into()),
            "--clean-image-entries" => a.clean_image_entries = Some(val(x)?.into()),
            "--hotfix" => a.hotfix = Some(val(x)?),
            "--landed-ref" => a.landed_ref = val(x)?,
            "--read-limit-ms" => {
                a.steady = Duration::from_millis(
                    val(x)?
                        .parse()
                        .map_err(|_| "--read-limit-ms needs whole milliseconds".to_string())?,
                )
            }
            "--warm-wait" => {
                a.warm_wait = Duration::from_secs(
                    val(x)?
                        .parse()
                        .map_err(|_| "--warm-wait needs whole seconds".to_string())?,
                )
            }
            "--settle" => {
                a.settle = Duration::from_secs(
                    val(x)?
                        .parse()
                        .map_err(|_| "--settle needs whole seconds".to_string())?,
                )
            }
            "--no-pre-activate" => a.pre_activate = false,
            "--require-ready" => a.require_ready = true,
            "--dry-run" => a.dry_run = true,
            "--skip-restart" => a.skip_restart = true,
            "--json" => a.json = true,
            "--answers" => a.answers = Some(val(x)?.into()),
            "--stage" => a.stage = Some(val(x)?),
            "--deadline" => {
                a.deadline = Duration::from_secs(
                    val(x)?
                        .parse()
                        .map_err(|_| "--deadline needs whole seconds".to_string())?,
                )
            }
            "-h" | "--help" => return Err(String::new()),
            f if f.starts_with('-') => return Err(format!("unknown flag {f}")),
            p => a.pos.push(p.to_string()),
        }
    }
    Ok(a)
}

fn clean_worker(a: &Args) -> Option<release::host::CleanWorker> {
    a.clean_image_entries
        .clone()
        .map(release::host::CleanWorker::on_host)
}

fn system_dirs() -> Vec<PathBuf> {
    release::SYSTEM_DIRS.iter().map(PathBuf::from).collect()
}

fn usage_err(m: String) -> (u8, String) {
    (
        2,
        if m.is_empty() {
            USAGE.to_string()
        } else {
            format!("{m}\n{USAGE}")
        },
    )
}

fn fail_err(m: String) -> (u8, String) {
    (1, m)
}

/// `--repo`, else the home repo's checkout, as the registry `env` names answers it.
fn checkout_for(a: &Args, env: &config::Env) -> Option<PathBuf> {
    release::repo::resolve(a.repo.as_deref().map(Path::new), env)
        .or_else(|| a.repo.clone())
        .or_else(|| {
            env.get("SPIRA_REPO")
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
        })
}

/// Before anything reads the config: `build`, and a `verify` that runs pre-activate, exit
/// [`release::HOST_FAULT_EXIT`] on an unfilled REQUIRED setting. A tree or layers that cannot
/// be read are left to the step itself to report.
fn refuse_unfilled(
    a: &Args,
    env: &config::Env,
    cmd: &str,
    rest: &[String],
) -> Result<(), (u8, String)> {
    let spec = env
        .get(spira_config::process::TOML_ENV)
        .filter(|s| !s.is_empty());
    let (Some(spec), Some(rev)) = (spec, rest.first()) else {
        return Ok(());
    };
    let releases = a.flags.releases.as_deref();
    let unfilled = match cmd {
        "build" => {
            let repo = checkout_for(a, env).unwrap_or_else(|| PathBuf::from("."));
            release::config_delta::unfilled_required_for_commit(
                &RealGit, spec, releases, &repo, rev,
            )
        }
        "verify" if a.pre_activate && release::is_sha(rev) => {
            release::config_delta::releases_for_spec(spec, releases).and_then(|r| match r {
                Some(r) => release::config_delta::unfilled_required(spec, Some(&r), &r.join(rev)),
                None => Ok(Vec::new()),
            })
        }
        _ => return Ok(()),
    };
    match unfilled {
        Ok(unfilled) if !unfilled.is_empty() => Err((
            release::HOST_FAULT_EXIT,
            release::unfilled_refusal(&unfilled),
        )),
        _ => Ok(()),
    }
}

/// [`Config::resolve`], except that `verify` and `activate` of a release resolve against that
/// release's registry, and the layers with its own config delta already applied: this binary is
/// the new release's, its registry requires the keys the delta adds, and `activate` is what writes them.
/// The real spec stays in `env`, so units are still rendered with, and the delta still applied
/// to, the files in force. The checkout comes back too when the config had to be staged: the
/// repo registry refuses the files in force for the same reason.
fn resolve_config(
    a: &Args,
    env: &config::Env,
    cmd: &str,
    rest: &[String],
) -> Result<(Config, Option<Option<PathBuf>>), String> {
    let staged = match (
        cmd,
        rest.first(),
        env.get("SPIRA_TOML").filter(|s| !s.is_empty()),
    ) {
        ("verify" | "activate", Some(sha), Some(spec)) => {
            release::config_delta::staged_for_resolution(spec, a.flags.releases.as_deref(), sha)?
        }
        ("build", Some(commit), Some(spec)) => {
            let repo = checkout_for(a, env).unwrap_or_else(|| PathBuf::from("."));
            release::config_delta::staged_for_commit(&RealGit, spec, &repo, commit)?
        }
        _ => None,
    };
    let target = match (
        cmd,
        rest.first(),
        env.get("SPIRA_TOML").filter(|s| !s.is_empty()),
    ) {
        ("verify" | "activate", Some(sha), Some(spec)) => {
            release::config_delta::releases_for_spec(spec, a.flags.releases.as_deref())?
                .map(|r| r.join(sha))
        }
        _ => None,
    };
    let resolve = || match &target {
        Some(rel) => config::resolve_as_release(&a.flags, env, rel),
        None => Config::resolve(&a.flags, env),
    };
    let Some((dir, spec)) = staged else {
        return Ok((resolve()?, None));
    };
    std::env::set_var("SPIRA_TOML", &spec);
    let cfg = resolve().map(|cfg| {
        let mut staged_env = env.clone();
        staged_env.insert(spira_config::process::TOML_ENV.into(), spec.clone());
        (cfg, Some(checkout_for(a, &staged_env)))
    });
    std::env::set_var(
        "SPIRA_TOML",
        env.get("SPIRA_TOML")
            .map(String::as_str)
            .unwrap_or_default(),
    );
    let _ = std::fs::remove_dir_all(dir);
    cfg
}

/// The release root `install`/`status` address the hook through, and its PATH tail.
///
/// PREFERS `<releases>/current` when [`Config`] resolves and that path actually exists — the
/// production shape this bead's whole fix is about (DESIGN.md "session-hook"): a release
/// rotates, `current` never does, so the registered command never needs to change again.
///
/// FALLS BACK TO `$SPIRA_RELEASE` ITSELF, taken as the release root directly with no
/// `current` join, in two cases only: `Config` cannot resolve at all (no host config
/// document, no `SPIRA_RELEASES`), or it resolves but the releases directory has no
/// `current` link yet.
/// This never fires in production, where `current` always exists and every launcher already
/// sets `SPIRA_RELEASE` before calling this — it fires in a single-release environment with
/// no rotation and no `current` concept at all (a test fixture's own synthetic release, or
/// `concierge.sh start` running against one), where addressing "through current" has no
/// meaning to begin with and refusing to register anything would be strictly worse.
fn release_root_for_session_hook(
    flags: &Flags,
    env: &config::Env,
) -> Result<(PathBuf, String), (u8, String)> {
    let live_release = || {
        env.get("SPIRA_RELEASE")
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
    };
    match Config::resolve(flags, env) {
        Ok(cfg) => {
            let want = cfg.releases.join(activate::CURRENT);
            let tail = cfg.path_tail().map_err(fail_err)?;
            if want.exists() {
                Ok((want, tail))
            } else if let Some(rel) = live_release() {
                Ok((rel, tail))
            } else {
                Ok((want, tail)) // no fallback available — let install()/status() name the missing hook
            }
        }
        Err(e) => match live_release() {
            Some(rel) => Ok((rel, String::new())),
            None => Err(fail_err(e)),
        },
    }
}

/// `release session-hook install|status|uninstall|prune <substring>` (DESIGN.md
/// "session-hook"). `uninstall`/`prune` touch only the settings file and resolve no
/// [`Config`] at all; `install`/`status` additionally need the release's own `current` and
/// PATH tail, so [`Config::resolve`] is called only on those two branches — never
/// unconditionally, which would refuse an uninstall on a box whose releases directory
/// cannot be found (exactly the state an uninstall may be reached from).
///
/// NOTE (per Ryan 2026-10-05, one source of config): every branch, `uninstall`/`prune`
/// included, now resolves `SPIRA_CLIENT_SETTINGS` through `cfg` before it does anything
/// else, which means `$SPIRA_TOML` must resolve even for an operation this function was
/// built to keep independent of `Config::resolve`'s own (heavier) requirements. If that
/// turns out to be the wrong trade for `uninstall`/`prune` specifically, the fix is to give
/// `SPIRA_CLIENT_SETTINGS` its own narrower resolution path, not to revert this read to a
/// raw environment lookup.
fn session_hook_cmd(env: &config::Env, a: &Args, rest: &[String]) -> Result<(), (u8, String)> {
    let (sub, srest) = rest.split_first().ok_or_else(|| {
        usage_err(
            "session-hook needs a subcommand: install, status, uninstall or prune <substring>"
                .into(),
        )
    })?;
    // SPIRA_CLIENT_SETTINGS is a registered key (spira/conf.d) — its own registered default
    // is already `$HOME/.claude/settings.json`, so no local HOME-derived fallback is needed
    // here any more (per Ryan 2026-10-05: one source of config). `HOME` itself is not
    // registered and is read only inside `cfg`'s own resolution now, not here.
    let settings = spira_config::process::cfg("SPIRA_CLIENT_SETTINGS")
        .map_err(fail_err)
        .and_then(|s| {
            if s.is_empty() {
                Err(fail_err("SPIRA_CLIENT_SETTINGS resolved empty".into()))
            } else {
                Ok(PathBuf::from(s))
            }
        })?;
    let spec = spira_config::process::spec().map_err(fail_err)?;
    let targets = session_hook::settings_files(settings, &spec).map_err(fail_err)?;
    let mut failed = false;
    for settings in targets {
        if let Err((code, why)) = session_hook_one(env, a, sub, srest, &spec, settings) {
            if code != 1 || !why.is_empty() {
                return Err((code, why));
            }
            failed = true;
        }
    }
    if failed {
        return Err((1, String::new()));
    }
    Ok(())
}

/// One settings file's `install|status|uninstall|prune`.
fn session_hook_one(
    env: &config::Env,
    a: &Args,
    sub: &str,
    srest: &[String],
    toml: &str,
    settings: PathBuf,
) -> Result<(), (u8, String)> {
    let mut doc = session_hook::load(&settings).map_err(fail_err)?;
    match sub {
        "uninstall" => {
            if !srest.is_empty() {
                return Err(usage_err(
                    "session-hook uninstall takes no arguments".into(),
                ));
            }
            let changed = session_hook::uninstall(&mut doc);
            session_hook::save(&settings, &doc).map_err(fail_err)?;
            println!("release: session-hook uninstall: {}", changed.join(", "));
            return Ok(());
        }
        "prune" => {
            let needle = srest
                .first()
                .ok_or_else(|| usage_err("session-hook prune needs a substring".into()))?;
            let changed = session_hook::prune(&mut doc, needle);
            session_hook::save(&settings, &doc).map_err(fail_err)?;
            println!("release: session-hook prune: {}", changed.join(", "));
            return Ok(());
        }
        "install" | "status" => {}
        other => {
            return Err(usage_err(format!(
                "unknown session-hook subcommand {other}"
            )))
        }
    }

    let (current, tail) = release_root_for_session_hook(&a.flags, env)?;
    let home = env
        .get("HOME")
        .filter(|h| !h.is_empty())
        .ok_or_else(|| fail_err("HOME is not set".into()))?;
    let env_bin = spira_config::spira_env_bin(home);
    let paths =
        session_hook::resolve(&current, &env_bin, &tail, toml, settings).map_err(fail_err)?;
    match sub {
        "install" => {
            if !srest.is_empty() {
                return Err(usage_err("session-hook install takes no arguments".into()));
            }
            let changed = session_hook::install(&mut doc, &paths).map_err(fail_err)?;
            if session_hook::save(&paths.settings, &doc).map_err(fail_err)? {
                println!("release: session-hook install: {}", changed.join(", "));
            }
        }
        "status" => {
            if !srest.is_empty() {
                return Err(usage_err("session-hook status takes no arguments".into()));
            }
            println!("session hook: {}", paths.hook.display());
            println!("settings:     {}", paths.settings.display());
            let (lines, ok) = session_hook::status(&doc, &paths);
            for l in &lines {
                println!("{l}");
            }
            if !ok {
                return Err((1, String::new()));
            }
        }
        _ => unreachable!("filtered above"),
    }
    Ok(())
}

/// `release intake install|status|uninstall` (DESIGN.md "intake"). Needs only the systemd
/// unit directory — [`config::unit_dir_from_env`], never the full [`Config`], which would
/// couple every intake call to the releases directory resolving even though intake has
/// nothing to do with one.
///
/// NOTE (per Ryan 2026-10-05, one source of config): `SPIRA_ALERT_GLOB` below now resolves
/// through `cfg`, so every subcommand still needs `$SPIRA_TOML` to resolve, even though it
/// no longer needs the releases directory specifically to.
fn intake_cmd(env: &config::Env, rest: &[String]) -> Result<(), (u8, String)> {
    let (sub, srest) = rest.split_first().ok_or_else(|| {
        usage_err("intake needs a subcommand: install, status or uninstall".into())
    })?;
    if !srest.is_empty() {
        return Err(usage_err(format!("intake {sub} takes no arguments")));
    }
    let unit_dir = config::unit_dir_from_env(env).map_err(fail_err)?;
    // SPIRA_ALERT_GLOB is a registered key (spira/conf.d); its own registered default is
    // empty, meaning "none" — intake::NO_GLOB already covers that case below.
    let pattern = spira_config::process::cfg("SPIRA_ALERT_GLOB")
        .map_err(fail_err)
        .map(|s| if s.is_empty() { None } else { Some(s) })?;
    // SPIRA_SYSTEMCTL_RELOAD is not a registered key (no spira/conf.d/ entry) — ambient env.
    let reload = env
        .get("SPIRA_SYSTEMCTL_RELOAD")
        .map(|s| s != "0")
        .unwrap_or(true);
    let sc = RealSystemctl::from_env().brief();
    match sub.as_str() {
        "install" => {
            let release_root = env
                .get("SPIRA_RELEASE")
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
                .ok_or_else(|| fail_err("SPIRA_RELEASE is not set — intake needs it to find the release's own incident.sh".into()))?;
            let o = intake::Opts {
                unit_dir,
                pattern,
                incident: release_root.join("spira/incident.sh"),
                reload,
            };
            match intake::install(&RealTemplates, &sc, &o).map_err(fail_err)? {
                None => println!("install-intake: {}", intake::NO_GLOB),
                Some(r) => {
                    let unverified = if r.unverified.is_empty() {
                        String::new()
                    } else {
                        format!(
                            ", {} unverified: {}",
                            r.unverified.len(),
                            r.unverified.join(" ")
                        )
                    };
                    println!(
                        "release: intake install: {} template(s), {} wired{unverified}",
                        r.total,
                        r.wired.len()
                    );
                    if !r.unverified.is_empty() {
                        return Err((1, String::new()));
                    }
                }
            }
        }
        "status" => {
            let o = intake::Opts {
                unit_dir,
                pattern,
                incident: PathBuf::new(),
                reload,
            };
            match intake::status(&RealTemplates, &o).map_err(fail_err)? {
                None => println!("install-intake: {}", intake::NO_GLOB),
                Some((lines, wired, total)) => {
                    for l in &lines {
                        println!("{l}");
                    }
                    println!("{wired} of {total} alert template(s) wired to incident.sh");
                    if total == 0 || wired != total {
                        return Err((1, String::new()));
                    }
                }
            }
        }
        "uninstall" => {
            let o = intake::Opts {
                unit_dir,
                pattern,
                incident: PathBuf::new(),
                reload,
            };
            match intake::uninstall(&RealTemplates, &sc, &o).map_err(fail_err)? {
                None => println!("install-intake: {}", intake::NO_GLOB),
                Some(removed) => println!("release: intake: removed {} drop-in(s)", removed.len()),
            }
        }
        other => return Err(usage_err(format!("unknown intake subcommand {other}"))),
    }
    Ok(())
}

/// Install-tarball is the first step of a fresh install, so it runs where nothing is set up:
/// no harness home of its own (a `release` binary taken out of the tarball) and no config.
/// The home is then the installing release's own tree; the config is the file `SPIRA_TOML`
/// names, else the canonical location — produced from `answers` (or a prompt on a terminal)
/// when absent, every other key at that release's registered default. When `SPIRA_TOML` was
/// unset it names the file for the rest of this process, and the operator is told to export
/// it for the steps that follow.
fn ensure_install_env(
    env: &config::Env,
    tarball: &Path,
    answers: Option<&Path>,
) -> Result<Option<install::Scratch>, String> {
    use spira_config::init;
    let own = spira_config::resolve::locate_home_for_process()
        .ok()
        .map(|h| spira_config::resolve::default_conf_d(&h))
        .filter(|d| d.is_dir());
    let mut scratch = None;
    let conf_d = match own {
        Some(d) => d,
        None => {
            let (s, home) = install::tarball_home(tarball)?;
            std::env::set_var("SPIRA_HOME", &home);
            scratch = Some(s);
            spira_config::resolve::default_conf_d(&home)
        }
    };
    let out = init::default_out(env)?;
    if let init::Outcome::Written(p) = init::ensure_from_cli(
        init::Profile::Home,
        Some(out.clone()),
        answers,
        &Default::default(),
        &conf_d,
    )? {
        println!("release: wrote {} from the operator's answers", p.display());
    }
    if env.get("SPIRA_TOML").is_none_or(|t| t.is_empty()) {
        std::env::set_var("SPIRA_TOML", &out);
        println!("release: SPIRA_TOML names the one config — export SPIRA_TOML={} for the steps that follow", out.display());
    }
    Ok(scratch)
}

fn run(argv: &[String]) -> Result<(), (u8, String)> {
    let usage = |m: String| {
        (
            2u8,
            if m.is_empty() {
                USAGE.to_string()
            } else {
                format!("{m}\n{USAGE}")
            },
        )
    };
    let a = parse(argv).map_err(usage)?;
    let (cmd, rest) = a.pos.split_first().ok_or_else(|| usage(String::new()))?;
    let want = |n: usize| {
        if rest.len() == n {
            Ok(())
        } else {
            Err(usage(format!("{cmd} takes {n} argument(s)")))
        }
    };
    let env = config::process_env();
    let fail = |e: String| (1u8, e);

    match cmd.as_str() {
        // session-hook/intake are handled here, before Config::resolve: `uninstall`/`prune`
        // (session-hook) touch only the client's own settings file and need no release at all,
        // and `intake` needs only the unit directory — resolving the full Config would refuse
        // every one of them on a box whose releases directory cannot be found, which is exactly
        // the state an uninstall may be reached from.
        "host-settings" => {
            want(1)?;
            let spec = env
                .get(spira_config::process::TOML_ENV)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    fail("host-settings needs SPIRA_TOML naming the layers to read".into())
                })?;
            let unfilled = release::config_delta::unfilled_required(
                spec,
                a.flags.releases.as_deref(),
                Path::new(&rest[0]),
            )
            .map_err(fail)?;
            for line in unfilled {
                println!("{line}");
            }
            return Ok(());
        }
        "config-stage" => {
            want(1)?;
            let spec = env
                .get("SPIRA_TOML")
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    fail(
                        "config-stage needs SPIRA_TOML naming the layers to apply the delta to"
                            .into(),
                    )
                })?;
            let staged =
                release::config_delta::staged_for_tree(spec, Path::new(&rest[0])).map_err(fail)?;
            println!("{}", staged.map_or_else(|| spec.clone(), |(_, s)| s));
            return Ok(());
        }
        "session-hook" => return session_hook_cmd(&env, &a, rest),
        "intake" => return intake_cmd(&env, rest),
        _ => {}
    }

    // A fresh box has no config yet: install-tarball is the first step of an install, so it
    // PRODUCES the config from the operator's answers (per Ryan 2026-10-07) — before anything
    // reads config. An existing file is validated and used; only the install's own convergence of
    // shipped defaults rewrites a key in it.
    let mut _home = None;
    if cmd == "install-tarball" && !a.dry_run {
        let tb = rest
            .first()
            .ok_or_else(|| usage("install-tarball takes 1 argument(s)".into()))?;
        _home = ensure_install_env(&env, Path::new(tb), a.answers.as_deref()).map_err(fail)?;
    }
    let releases = env
        .get("SPIRA_TOML")
        .filter(|s| !s.is_empty())
        .and_then(|spec| {
            release::config_delta::releases_for_spec(spec, a.flags.releases.as_deref())
                .ok()
                .flatten()
        });
    if let (Some(releases), Ok(me)) = (releases, std::env::current_exe()) {
        if let Some(target) = activate::handover_target(cmd, rest, &releases, &me).map_err(fail)? {
            use std::os::unix::process::CommandExt;
            // batch-job: exec replaces this process with the delegate release's own binary
            let e = std::process::Command::new(&target).args(argv).exec();
            return Err(fail(format!("cannot exec {}: {e}", target.display())));
        }
    }
    // [`ensure_install_env`] names the config it found when `SPIRA_TOML` did not.
    let mut env = env;
    if let (true, Ok(toml)) = (cmd == "install-tarball", spira_config::process::spec()) {
        env.insert(spira_config::process::TOML_ENV.into(), toml);
    }
    refuse_unfilled(&a, &env, cmd, rest)?;
    let (cfg, staged_repo) = resolve_config(&a, &env, cmd, rest).map_err(|e| (1, e))?;
    let repo = || {
        staged_repo
            .clone()
            .unwrap_or_else(|| checkout_for(&a, &env))
    };
    match cmd.as_str() {
        "build" => {
            want(1)?;
            let r = repo().unwrap_or_else(|| PathBuf::from("."));
            if a.bin_dir.is_some() && a.target_dir.is_some() {
                return Err(usage(
                    "--bin-dir and --target-dir exclude each other (--bin-dir runs no cargo)"
                        .into(),
                ));
            }
            let o = BuildOpts {
                repo: &r,
                commit: &rest[0],
                target_dir: a.target_dir.clone(),
                system_dirs: system_dirs(),
                bin_dir: a.bin_dir.clone(),
                clean_worker: clean_worker(&a),
            };
            let b = build::build(&cfg, &RealGit, &RealCargo, &o).map_err(|r| (r.exit(), r.why))?;
            machine::record(&cfg, &b.sha, ReleaseState::Cut, "built").map_err(fail)?;
            println!("{}", b.sha);
        }
        "verify"
            if rest
                .first()
                .is_some_and(|n| verify::is_named_by_version(&cfg.releases, n)) =>
        {
            want(1)?;
            verify::published_verdict(&cfg, &rest[0])?;
            println!(
                "release {} verifies: only its programs were checked, against its MANIFEST",
                rest[0]
            );
        }
        "verify" => {
            want(1)?;
            verify::verdict(
                &cfg,
                &rest[0],
                &VerifyOpts {
                    pre_activate: a.pre_activate,
                    system_dirs: system_dirs(),
                    clean_worker: clean_worker(&a),
                    nix: &release::spira_env::RealNix,
                },
            )?;
            println!("release {} verifies", rest[0]);
        }
        "activate" | "rollback" => {
            let sc = RealSystemctl::from_env();
            let downtime = release::telemetry::endpoint().map(|e| {
                release::downtime::Downtime::resolve(
                    spira_otel::metrics::MetricsSink::for_component(Some(&e), "spira-release"),
                )
            });
            let ctx = Ctx {
                cfg: &cfg,
                reads: &activate::RealReads(&cfg),
                sc: &sc,
                nix: &release::spira_env::RealNix,
                git: &RealGit,
                repo: repo(),
                landed_ref: a.landed_ref.clone(),
                settle: a.settle,
                steady: a.steady,
                warm_wait: a.warm_wait,
                warm_pause: Duration::from_secs(1),
                now: &std::time::Instant::now,
                adapter: &release::deploy::RealAdapter::default(),
                unit_ensure: &activate::ensure_new_units,
                channel_plugin: &activate::install_channel_plugin,
                world: &release::sessions::run_world,
                report: &|l| eprintln!("{l}"),
                publisher: &|| spira_pub::Publisher::new("release"),
                retained: &|filter| {
                    spira_pub::Retained::configured(filter, "release", &spira_config::process::cfg)?
                        .values(spira_pub::CONNECT_DEADLINE)
                },
                downtime: downtime.as_ref(),
            };
            if cmd == "activate" {
                want(1)?;
                if a.require_ready {
                    return Err(usage_err("--require-ready belongs to `release rollback`; activation always undoes an unready release".into()));
                }
                let (s, p) =
                    release::prune::activate_and_prune(&ctx, &rest[0], a.hotfix.as_deref())
                        .map_err(|r| (r.status, r.message))?;
                println!("release: {} active; {} unit file(s) rewritten, restarted [{}], deferred to next start [{}], started [{}]; {} release(s) pruned", rest[0], s.rewritten.len(), s.restarted.join(" "), s.deferred.join(" "), s.started.join(" "), p.removed.len());
                for notice in &s.notices {
                    println!("release: {notice}");
                }
                if !s.enabled.is_empty() || !s.removed.is_empty() {
                    println!(
                        "release: deployment adapter: enabled and started [{}], removed [{}]",
                        s.enabled.join(" "),
                        s.removed.join(" ")
                    );
                }
                if !p.failed.is_empty() {
                    eprintln!(
                        "release: WARN: prune could not remove: {}",
                        p.failed.join("; ")
                    );
                }
            } else {
                want(0)?;
                let sha = activate::rollback_recording(&ctx, a.require_ready)
                    .map_err(|r| (r.status, r.message))?;
                println!("release: rolled back to {sha}");
            }
        }
        "prune" => {
            want(0)?;
            let p = release::prune::prune(&cfg).map_err(fail)?;
            println!(
                "release: prune kept {}, removed {}: {}",
                p.kept.len(),
                p.removed.len(),
                p.removed.join(" ")
            );
            if !p.failed.is_empty() {
                return Err((
                    1,
                    format!("prune could not remove:\n  {}", p.failed.join("\n  ")),
                ));
            }
        }
        "activating" => {
            want(0)?;
            let state = cfg.state_dir().map_err(fail)?;
            match release::waiting::activating(&state).map_err(fail)? {
                None => println!("none"),
                Some(w) => println!(
                    "{}",
                    serde_json::to_string(&w).map_err(|e| fail(e.to_string()))?
                ),
            }
        }
        "status" => {
            want(0)?;
            if a.json {
                let state = cfg.state_dir().map_err(fail)?;
                println!(
                    "{}",
                    machine::status_all_json(&state, activate::current(&cfg).as_deref())
                        .map_err(fail)?
                );
            } else {
                print!("{}", activate::status(&cfg).map_err(fail)?);
            }
        }
        "import" => {
            want(1)?;
            let got =
                release::import::import(&cfg, &RealUnpack, Path::new(&rest[0]), &system_dirs())
                    .map_err(fail)?;
            println!("{}", got.sha);
        }
        "bind" => {
            let state = cfg.state_dir().map_err(fail)?;
            let (verb, args) = rest.split_first().ok_or_else(|| {
                usage("bind needs a verb: create, read, list, update or delete".into())
            })?;
            let arity = |n: usize| {
                if args.len() == n {
                    Ok(())
                } else {
                    Err(usage(format!("bind {verb} takes {n} argument(s)")))
                }
            };
            let show = |b: &bind::Binding| println!("{} {} {}", b.release, b.commit, b.tree);
            match verb.as_str() {
                "create" | "update" => {
                    arity(3)?;
                    let r = repo().unwrap_or_else(|| PathBuf::from("."));
                    let ports = bind::Ports {
                        git: &RealGit,
                        packer: &bind::RealPacker,
                        unpack: &RealUnpack,
                        repo: &r,
                    };
                    let tarball = Path::new(&args[2]);
                    let b = if verb == "create" {
                        bind::create(&cfg, &ports, &args[0], &args[1], tarball)
                    } else {
                        bind::update(&cfg, &ports, &args[0], &args[1], tarball)
                    }
                    .map_err(fail)?;
                    show(&b);
                }
                "read" => {
                    arity(1)?;
                    let b = bind::read(&state, &args[0]).map_err(fail)?.ok_or_else(|| {
                        fail(format!(
                            "{} has no binding; `release bind list` names the bound releases",
                            args[0]
                        ))
                    })?;
                    show(&b);
                }
                "list" => {
                    arity(0)?;
                    bind::list(&state).map_err(fail)?.iter().for_each(show);
                }
                "delete" => {
                    arity(1)?;
                    bind::delete(&state, &args[0]).map_err(fail)?;
                    println!("release: unbound {}", args[0]);
                }
                other => return Err(usage(format!("unknown bind verb {other}"))),
            }
        }
        "install-tarball" => {
            want(1)?;
            let sc = RealSystemctl::from_env();
            let o = InstallOpts {
                dry_run: a.dry_run,
                settle: a.settle,
                skip_restart: a.skip_restart,
            };
            let r = install::install(&cfg, &sc, &RealUnpack, &PathBuf::from(&rest[0]), &o)
                .map_err(fail)?;
            println!(
                "release: {} {}; {} unit(s) restarted [{}]{}, {} release(s) pruned [{}]",
                r.name,
                if a.dry_run {
                    "would install"
                } else if r.fresh {
                    "installed"
                } else {
                    "already present"
                },
                r.restarted.len(),
                r.restarted.join(" "),
                if r.restart_failed.is_empty() {
                    String::new()
                } else {
                    format!(" ({} failed)", r.restart_failed.len())
                },
                r.pruned.len(),
                r.pruned.join(" "),
            );
            for notice in &r.notices {
                println!("release: {notice}");
            }
        }
        other => return Err(usage(format!("unknown subcommand {other}"))),
    }
    Ok(())
}

fn main() -> ExitCode {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let _run = spira_store::askers::begin("release", false);
    release::telemetry::metered(&argv, || run_main(&argv))
}

fn run_main(argv: &[String]) -> ExitCode {
    match argv.first().map(String::as_str) {
        Some("smoke") => return ExitCode::from(release::smoke::main(&argv[1..])),
        Some("smoke-annotate") => return ExitCode::from(release::smoke::annotate_main(&argv[1..])),
        Some("smoke-local") => return ExitCode::from(release::smoke::local_main(&argv[1..])),
        _ => {}
    }
    if argv.first().map(String::as_str) == Some("round-recert") {
        return ExitCode::from(release::round_recert::main(&argv[1..]));
    }
    match run(argv) {
        Ok(()) => ExitCode::SUCCESS,
        Err((code, msg)) => {
            // An empty message means the detail was already printed (e.g. `session-hook
            // status`'s own lines) — nothing to add on stderr, just the exit code.
            if !msg.is_empty() {
                eprintln!("release: {msg}");
            }
            ExitCode::from(code)
        }
    }
}

#[cfg(test)]
mod tests {
    #[test_id(tgfoudh)]
    #[test]
    fn canary_is_not_a_verb() {
        assert!(!super::super::USAGE.contains("canary"));
        for op in ["canary", "canary-worker"] {
            assert!(
                !release::telemetry::OPERATIONS.contains(&op),
                "{op} is not an operation"
            );
        }
    }
}
