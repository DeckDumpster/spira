//! `spira-config` — validate, read, export and edit `spira.toml`.
//!
//!   spira-config init [--profile home|worker] [--out F] [--answers F] [--<key> V]...
//!                                       a fresh box's spira.toml from the operator's
//!                                       answers; an existing one is validated, never
//!                                       overwritten (spira_config::init)
//!   spira-config validate [file]        exit 1 and name the TOML path on the first error;
//!                                       also refuses a [spira] with no id_prefix (sp-k6m1m)
//!                                       and, one line each, every key `resolve` would
//!                                       refuse as not declared
//!   spira-config get <dotted.path>      one value read out of the document; exit 1 with no
//!                                       output when it is not set (not counted as a failure)
//!   spira-config container-backend [file]  the declared container backend and, for docker, its
//!                                       endpoint; refuses what `Backend::parse` refuses
//!   spira-config export --sh            `[spira]` as quoted KEY=value lines
//!   spira-config resolve --sh [file]    env > toml > derived defaults, as KEY='value' lines
//!                                       for the typed export set (sp-eekjm; SPIRA_HOME and
//!                                       SPIRA_REPO come from this process's own environment)
//!   spira-config resolve --sh-all [file]  the same resolution, but EVERY resolved key —
//!                                       conf.sh's own `eval` target (sp-ubcgo), which needs
//!                                       SPIRA_REPO_MAP/SPIRA_RUNES/SPIRA_MAX_DWARVES and every
//!                                       other registry key too, not only the typed export set
//!   ... --conf-d DIR                    read the registry from DIR instead of
//!                                       SPIRA_HOME/conf.d — conf.sh's own fix for its
//!                                       symlink fence, where SPIRA_HOME resolves to a test
//!                                       fixture but conf.d/ stays beside conf.sh's real file
//!   spira-config env-bootstrap --sh     the PATH tail conf.sh evals
//!                                       after `resolve --sh-all` (sp-kfimz, "wave 4.6");
//!                                       reads PATH, HOME, SPIRA_PATH from this
//!                                       process's own environment, same as `resolve` reads
//!                                       SPIRA_HOME/SPIRA_REPO from its own
//!   spira-config set <path> <v> <file>  write one value into <file> in place
//!   spira-config unset <path> <file>    remove one value, and its record, from <file>
//!                                       both take --by operator|install|program, the
//!                                       writer recorded; absent, the operator
//!   spira-config writer <path>|--all [file]
//!                                       who last wrote a key: operator, install, program,
//!                                       or none
//!   spira-config unmarked               each key with no writer record whose value differs
//!                                       from the literal shipped default
//!   spira-config mark <path> mine|stale the operator's ruling on one: recorded as his, or set
//!                                       to the shipped value and recorded program
//!   spira-config outside [--within SECS] <program> [args...]
//!                                       the door for a change outside Spira made from shell
//!   spira-config schema                 the JSON Schema spira.toml is validated against
//!   spira-config rune ...              the runes registry (wave 4.22, sp-r5zd2) — names,
//!                                       get, roster, task, lane, partitions, for-labels, model
//!   spira-config unit <base> [kind]      `spira_unit` (wave 4.10, sp-wqj3o): the unit name
//!                                       this installation has loaded, or '?' when neither
//!                                       the instance-qualified nor the plain form is known
//!                                       to systemd; reads SPIRA_INSTANCE, SPIRA_SYSTEMCTL
//!   spira-config deps list [tier]        `spira_deps_list` (wave 4.10, sp-wqj3o): deps.toml's
//!                                       declared program names, optionally filtered
//!   spira-config deps tier|purpose|absent <bin>
//!                                       `spira_bin_tier`/`_purpose`/`_absent`: one declared
//!                                       field, or its fallback for an undeclared name
//!   spira-config deps require <bin>...  `spira_require`: exit 1 naming each bin not on PATH
//!                                       plus its purpose; `deps list`/`tier`/`purpose`/
//!                                       `absent`/`require` all read SPIRA_HOME/deps.toml
//!
//! `validate`, `get` and `export` read `spira.toml` from: the file argument if given (`-` for
//! stdin, named on purpose), else the search `locate::locate` makes — `$SPIRA_TOML` (exclusive:
//! a pinned path that is not a file means no config, not "keep looking"), else
//! `${XDG_CONFIG_HOME:-$HOME/.config}/spira/spira.toml`, else `/etc/spira/spira.toml` (no
//! `$SPIRA_REPO` tier — sp-9hwim removed it from `conf.sh`'s matching bash search; see
//! `DESIGN-locate.md`). With no file argument and nothing resolvable, these refuse by name
//! (`NotFound`/`LegacyOnly`) instead of the prior fallback guesses — a `./spira.toml` that
//! happened to be in the current directory, or blocking forever on stdin — fail-closed, sp-hconl.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;
use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};

/// Set by a `get` that loaded its input and found the path unset: an answer, not a failure.
static KEY_NOT_SET: AtomicBool = AtomicBool::new(false);

fn env_nonempty(key: &str) -> Option<String> {
    env::var(key).ok().filter(|v| !v.is_empty())
}

use spira_config::locate::locate;
use spira_config::mark::Ruling;
use spira_config::registry::Registry as ConfRegistry;
use spira_config::repos::{Column, Registry};
use spira_config::resolve::{
    resolve, undeclared_refusals, ResolveError, ResolveInput, EXPORT_KEYS,
};
use spira_config::runes;
use spira_config::writers::{self, Writer};
use spira_config::{
    atomic_write_commit, atomic_write_start, backup_existing, export_sh, get_path, json_schema,
    load, lock_config, set_path, unset_path, validate, validate_strict, ConfigLock, LocateOutcome,
    SpiraToml,
};
use spira_config::{edit_text, is_retired_path, remove_retired_text};

/// What `read_input`'s no-file-argument path prints on refusal: what was tried.
fn describe_locate_failure(outcome: &LocateOutcome) -> String {
    match outcome {
        LocateOutcome::Found(p) => unreachable!("describe_locate_failure called on Found({p:?})"),
        LocateOutcome::NotFound { tried } if tried.is_empty() => {
            "SPIRA_TOML is not set — it names the one spira.toml".to_string()
        }
        LocateOutcome::NotFound { tried } => format!(
            "SPIRA_TOML names {}, which is not a file",
            tried
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

const RETIRE_USAGE: &str = "usage: spira-config retire <spira.key>  --bead <id>  [--tree <repo>]\n       spira-config retire --sweep  [--tree <repo>]\n\n--sweep only deletes the fixture lines of retired keys that neither the tree, the landing ref nor the active release registers; every retirement does the same.\n\nMakes every change the rules require when a config key goes away; run it in the worktree, then delete the code that reads it. The protocol: release/DESIGN.md, \"Retiring a key\".";

/// The fields the home repo's landing ref registers, read from the checkout `tree` belongs to.
fn landing_fields(tree: &Path) -> Result<BTreeSet<String>, String> {
    let git = |args: &[&str]| {
        let out = spira_config::bounded::bounded("git")
            .arg("-C")
            .arg(tree)
            .args(args)
            .output()
            .map_err(|e| format!("git: {e}"))?;
        match out.status.success() {
            true => Ok(String::from_utf8_lossy(&out.stdout).into_owned()),
            false => Err(format!(
                "git {} ({}): {}",
                args.join(" "),
                out.status,
                String::from_utf8_lossy(&out.stderr).trim()
            )),
        }
    };
    let common =
        PathBuf::from(git(&["rev-parse", "--path-format=absolute", "--git-common-dir"])?.trim());
    let checkout = common.parent().ok_or("cannot find the checkout")?;
    let reg = spira_config::repos::Registry::from_env_checkout(env::vars().collect(), checkout);
    let checkout = checkout.to_string_lossy();
    if reg.name_at(&checkout).as_deref() != Some(reg.home_repo()) {
        return Err(format!("{checkout} is not the configured home repository"));
    }
    let land = spira_config::repos::landref_explained(&reg, &checkout)?;
    let dirs = spira_config::retire::REGISTRY_DIRS.map(|d| format!("{d}/"));
    let listed = git(&["ls-tree", "--name-only", &land, "--", &dirs[0], &dirs[1]])?;
    let fields: BTreeSet<String> = listed
        .lines()
        .filter_map(|p| spira_config::retire::key_field(p.rsplit('/').next()?))
        .collect();
    if fields.is_empty() {
        return Err(format!("{land} lists no registry file"));
    }
    Ok(fields)
}

fn release_fields() -> Result<BTreeSet<String>, String> {
    let release = spira_config::release_env::release_root_for_process()?;
    let registry = ConfRegistry::load(&release.join("spira"))?;
    if registry.keys.is_empty() {
        return Err(format!("{} registers no key", release.display()));
    }
    Ok(registry.keys.into_values().map(|k| k.field).collect())
}

/// Every field the landing ref or the active release registers; either one unreadable is an error.
fn registered_outside(tree: &Path) -> Result<BTreeSet<String>, String> {
    let mut fields =
        landing_fields(tree).map_err(|e| format!("cannot read the landing ref: {e}"))?;
    fields.extend(release_fields().map_err(|e| format!("cannot read the active release: {e}"))?);
    Ok(fields)
}

fn cmd_retire(args: &[String]) -> ExitCode {
    let mut tree = None;
    let mut bead = None;
    let (mut key, mut sweep) = (None, false);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--tree" => match it.next() {
                Some(t) => tree = Some(t.clone()),
                None => {
                    eprintln!("{RETIRE_USAGE}");
                    return ExitCode::FAILURE;
                }
            },
            "--bead" => match it.next() {
                Some(b) => bead = Some(b.clone()),
                None => {
                    eprintln!("{RETIRE_USAGE}");
                    return ExitCode::FAILURE;
                }
            },
            "--sweep" => sweep = true,
            "--help" | "-h" => {
                println!("{RETIRE_USAGE}");
                return ExitCode::SUCCESS;
            }
            other if key.is_none() && !other.starts_with("--") => key = Some(other.to_string()),
            _ => {
                eprintln!("{RETIRE_USAGE}");
                return ExitCode::FAILURE;
            }
        }
    }
    let request = match (sweep, key, bead) {
        (true, None, None) => None,
        (false, Some(name), Some(bead)) => Some((name, bead)),
        _ => {
            eprintln!("{RETIRE_USAGE}");
            return ExitCode::FAILURE;
        }
    };
    let root = match tree.map(PathBuf::from).map_or_else(env::current_dir, Ok) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("spira-config retire: {e}");
            return ExitCode::FAILURE;
        }
    };
    let outside = std::cell::OnceCell::new();
    let gone = |field: &str| {
        outside
            .get_or_init(|| registered_outside(&root))
            .as_ref()
            .map(|f| !f.contains(field))
            .map_err(Clone::clone)
    };
    let done = match request {
        None => spira_config::retire::sweep_fixture(&root, None, &gone),
        Some((name, bead)) => spira_config::retire::retire_key(&root, &name, &bead, &gone),
    };
    match done {
        Ok(rep) => {
            print!("{}", rep.render());
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("spira-config retire: {e}; nothing changed");
            ExitCode::FAILURE
        }
    }
}

/// A loaded config, its warnings, and the text when it came from stdin.
type Input = (SpiraToml, Vec<String>, Option<String>);

/// FAIL CLOSED (sp-hconl): no file argument means the config SPIRA_TOML names, never
/// "guess the current directory" or "block on stdin".
fn named_config() -> Result<PathBuf, String> {
    match locate(None) {
        LocateOutcome::Found(p) => Ok(p),
        outcome => Err(describe_locate_failure(&outcome)),
    }
}

/// The config a command reads: `-` is a document on stdin; a named file, or with none the
/// one `SPIRA_TOML` names, is loaded through [`spira_config::load_with_warnings`] — layers
/// and all, never read as one literal path.
fn load_input(file: Option<&str>) -> Result<Input, String> {
    let path = match file {
        Some("-") => {
            let mut s = String::new();
            std::io::stdin()
                .read_to_string(&mut s)
                .map_err(|e| e.to_string())?;
            return spira_config::validate_with_warnings(&s).map(|(d, w)| (d, w, Some(s)));
        }
        Some(f) => PathBuf::from(f),
        None => named_config()?,
    };
    spira_config::load_with_warnings(&path).map(|(d, w)| (d, w, None))
}

fn cmd_validate(file: Option<&str>) -> ExitCode {
    let (doc, warnings, stdin) = match load_input(file) {
        Ok(input) => input,
        Err(e) => {
            eprintln!("spira-config: {e}");
            return ExitCode::FAILURE;
        }
    };
    for w in &warnings {
        eprintln!("spira-config: warning: {w}");
    }
    // STRICT: the config in force must name its id prefix (sp-k6m1m). doctor and the
    // release's pre-activate run this, so a release is never activated over one without it.
    let strict: Vec<String> = match &stdin {
        Some(text) => validate_strict(text).err().into_iter().collect(),
        None => match file.map(PathBuf::from).map_or_else(named_config, Ok) {
            Ok(path) => spira_config::file_strict_refusals(&path, &doc),
            Err(e) => vec![e],
        },
    };
    let missing = spira_config::registry::for_process()
        .and_then(|r| undeclared_refusals(&doc, &r.keys))
        .unwrap_or_else(|e| vec![e]);
    let errors: Vec<String> = strict.into_iter().chain(missing).collect();
    if errors.is_empty() {
        println!("ok");
        return ExitCode::SUCCESS;
    }
    for e in errors {
        eprintln!("spira-config: {e}");
    }
    ExitCode::FAILURE
}

fn cmd_get(path: &str, file: Option<&str>) -> ExitCode {
    let doc = match load_input(file) {
        Ok((d, ..)) => d,
        Err(e) => {
            eprintln!("spira-config: {e}");
            return ExitCode::FAILURE;
        }
    };
    match get_path(&doc, path) {
        Some(v) => {
            println!("{v}");
            ExitCode::SUCCESS
        }
        None => {
            KEY_NOT_SET.store(true, Ordering::Relaxed);
            ExitCode::FAILURE
        }
    }
}

/// `container-backend` — the two declared values, judged together by the one rule that reads them.
fn cmd_container_backend(file: Option<&str>) -> ExitCode {
    use spira_config::container_backend::Backend;
    let declared = load_input(file).and_then(|(doc, ..)| {
        let value = |key| get_path(&doc, key).unwrap_or_default();
        Backend::parse(
            &value("spira.container_backend"),
            &value("spira.docker_host"),
        )
    });
    match declared {
        Ok(Backend::Podman) => println!("podman"),
        Ok(Backend::Docker { endpoint }) => println!("docker {endpoint}"),
        Err(e) => {
            eprintln!("spira-config: {e}");
            return ExitCode::FAILURE;
        }
    }
    ExitCode::SUCCESS
}

/// After a write to the config in force, says whether the running scheduler took the new value.
/// A write typed against a staged release is not the config the scheduler runs on.
fn tell_scheduler(written: ExitCode, in_force: bool, path: &str) -> ExitCode {
    if let (true, true, Some(key)) = (
        in_force,
        format!("{written:?}") == format!("{:?}", ExitCode::SUCCESS),
        spira_config::scheduler_link::key_of_path(path),
    ) {
        let (line, taken) = spira_config::scheduler_link::told(
            spira_config::process::cfg("SPIRA_RUNTIME_SOCKET"),
            &key,
        );
        println!("{line}");
        return exit_for_told(taken);
    }
    written
}

/// After a write to the repository map, tells the running scheduler: the map keeps its path,
/// so the tasks that read it learn of a change only from this. The write has happened
/// whatever the answer, which goes to stderr, apart from what the verb prints.
fn repo_map_written() -> ExitCode {
    let (line, _) = spira_config::scheduler_link::told(
        spira_config::process::cfg("SPIRA_RUNTIME_SOCKET"),
        "SPIRA_REPO_MAP",
    );
    eprintln!("{line}");
    ExitCode::SUCCESS
}

/// A scheduler that was reached and kept its old value has not taken the write: not success.
fn exit_for_told(taken: bool) -> ExitCode {
    if taken {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

/// `get --running <KEY>` — the value the running scheduler holds for `KEY`, which is the one
/// `get` of the file does not tell once a change is waiting for its safe point.
fn cmd_get_running(key: &str) -> ExitCode {
    let held = spira_config::process::cfg("SPIRA_RUNTIME_SOCKET")
        .and_then(|sock| spira_config::scheduler_link::running(&sock, key));
    match held {
        Ok(v) => {
            println!("{v}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("spira-config get --running: {e}");
            ExitCode::FAILURE
        }
    }
}

fn cmd_export_sh(file: Option<&str>) -> ExitCode {
    match load_input(file) {
        Ok((doc, ..)) => {
            print!("{}", export_sh(&doc));
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("spira-config: {e}");
            ExitCode::FAILURE
        }
    }
}

/// `registry-index <home>` — writes the registry index `release build` ships beside `conf.d`, so
/// each process reads its registry with one open. Prints the index's path.
fn cmd_registry_index(home: &str) -> ExitCode {
    match spira_config::registry::write_index(Path::new(home)) {
        Ok(p) => {
            println!("{}", p.display());
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("spira-config registry-index: {e}");
            ExitCode::FAILURE
        }
    }
}

/// `link-model-bin <release>` — [`spira_config::release_env::link_model_bin`], the function
/// `release build` calls, for a release layout staged anywhere else (sp-jq4wq): testenv's
/// stage script and the suite library run the tree under test's OWN spira-config, so the
/// staged `model-bin/` is that tree's `MODEL_BINS`, never a list baked into the installed
/// testenv. Prints each name linked.
fn cmd_link_model_bin(release: &str) -> ExitCode {
    match spira_config::release_env::link_model_bin(Path::new(release)) {
        Ok(names) => {
            for n in names {
                println!("{n}");
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("spira-config link-model-bin: {e}");
            ExitCode::FAILURE
        }
    }
}

/// `resolve --sh [file]` / `resolve --sh-all [file]` — `spira_config::resolve()`'s result as
/// `KEY='value'` lines (sp-eekjm, "wave 4.4: spira-config resolve"; the `--sh-all` form is
/// sp-ubcgo, "wave 4.5: conf.sh becomes an eval of resolve"). `SPIRA_HOME`/`SPIRA_REPO` come
/// from THIS process's own environment, never self-located — the one caller that will
/// matter, `conf.sh`'s own `eval "$(spira-config resolve --sh-all)"`, has already derived
/// both by the time it gets here, exactly as it derives them today. `file`, if given, pins
/// the `spira.toml` to read the same way `validate`/`get`/`export` already do; with no
/// argument, it is located by `locate::locate` (no
/// `$SPIRA_TOML`/`$SPIRA_CONF` pin here means "no config file", not a search failure).
///
/// `all`: false prints only [`EXPORT_KEYS`] (the set any caller may safely re-export to a
/// child process); true prints every resolved key, `SPIRA_REPO_MAP`/`SPIRA_RUNES`/
/// `SPIRA_MAX_DWARVES` included — `conf.sh` is sourced, not exec'd, so reading those in-process
/// here is the same thing bash's own `spira_conf_defaults` always did; `conf.sh` decides
/// separately, in bash, which names to then `export` to ITS children.
///
/// `conf_d_override`: the registry directory to read, when the caller's own `SPIRA_HOME`
/// is NOT where `conf.d/` actually lives. `conf.sh`'s symlink fence is exactly this case —
/// dozens of suites `ln -s ".../conf.sh" "$FIXTURE/spira/conf.sh"` so `SPIRA_HOME` resolves
/// to the fixture, deliberately, while `conf.d/` and `conf-gen.sh` stay beside conf.sh's
/// REAL file (see conf.sh's own `_spira_conf_gen_ensure`, "RESOLVES THE SYMLINK, unlike
/// SPIRA_HOME's own derivation"). `home.join("conf.d")` alone would look for a registry
/// inside the fixture, find nothing, and `resolve` would silently compute only its ~30
/// hand-ported keys — every one of the ~270 registry-backed keys gone without an error
/// (sp-ubcgo: caught by the conf-toml suite's T1 before this override existed). `None` keeps
/// the plain `home.join("conf.d")` default, for callers whose `SPIRA_HOME` is not a symlink
/// target at all (every Rust crate that calls `resolve()` as a library already passes its
/// own `conf_d`, so this override is a CLI-only concern).
fn cmd_resolve_sh(all: bool, file: Option<&str>, conf_d_override: Option<&str>) -> ExitCode {
    let home = match env::var("SPIRA_HOME") {
        Ok(h) if !h.is_empty() => PathBuf::from(h),
        _ => {
            eprintln!("spira-config resolve: SPIRA_HOME is not set — this must be derived by the caller (conf.sh), never self-located");
            return ExitCode::FAILURE;
        }
    };
    let repo = match env::var("SPIRA_REPO") {
        Ok(r) if !r.is_empty() => PathBuf::from(r),
        _ => {
            eprintln!("spira-config resolve: SPIRA_REPO is not set — this must be derived by the caller (conf.sh), never self-located");
            return ExitCode::FAILURE;
        }
    };

    let conf_d = conf_d_override
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join("conf.d"));
    if let Some(dir) = conf_d_override.and_then(|_| tree_spira_dir(&conf_d)) {
        RESOLVED_TREE.get_or_init(|| dir.to_path_buf());
    }
    let toml_path = match file
        .map(str::to_string)
        .or_else(|| locate(None).found().map(|p| p.display().to_string()))
    {
        Some(f) => match staged_for_other_tree(&f, &conf_d) {
            Ok(staged) => Some(PathBuf::from(staged.unwrap_or(f))),
            Err(e) => {
                eprintln!("spira-config resolve: {e}");
                return ExitCode::FAILURE;
            }
        },
        None => None,
    };
    let tree_registry = match conf_d_override.and_then(|_| tree_spira_dir(&conf_d)) {
        Some(dir) if dir.join("conf.toml.d").is_dir() => match ConfRegistry::load(dir) {
            Ok(r) => Some(r),
            Err(e) => {
                eprintln!("spira-config resolve: {e}");
                return ExitCode::FAILURE;
            }
        },
        _ => None,
    };
    let doc = match toml_path {
        Some(p) => match tree_registry
            .as_ref()
            .map_or_else(|| load(&p), |r| spira_config::load_against(&p, r))
        {
            Ok(d) => Some(d),
            Err(e) => {
                eprintln!("spira-config resolve: {e}");
                return ExitCode::FAILURE;
            }
        },
        None => None,
    };

    let env_map: BTreeMap<String, String> = env::vars().collect();
    match resolve(ResolveInput {
        env: &env_map,
        home: &home,
        repo: &repo,
        toml: doc.as_ref(),
        conf_d: &conf_d,
    }) {
        Ok(resolved) => {
            for w in &resolved.warnings {
                eprintln!("{w}");
            }
            if all {
                print!("{}", resolved.to_sh_all());
            } else {
                print!("{}", resolved.to_sh(EXPORT_KEYS));
            }
            ExitCode::SUCCESS
        }
        Err(ResolveError::Containment(violations)) => {
            for v in &violations {
                eprintln!("{v}");
            }
            eprintln!(
                "spira: containment check failed for instance {} — halting",
                env_nonempty("SPIRA_INSTANCE").unwrap_or_default()
            );
            ExitCode::FAILURE
        }
        Err(ResolveError::Registry(e)) => {
            eprintln!("spira-config resolve: {e}");
            ExitCode::FAILURE
        }
    }
}

/// `env-bootstrap --sh`: `conf.sh`'s own `eval` target, run right after `resolve --sh-all`.
/// `PATH`, `HOME` and `SPIRA_PATH` come from this process's environment: `conf.sh` passes them
/// on the call, none being exported yet.
fn cmd_env_bootstrap_sh() -> ExitCode {
    let current_path = env::var("PATH").unwrap_or_default();
    let home = env::var("HOME").unwrap_or_default();
    let spira_path = env_nonempty("SPIRA_PATH").unwrap_or_default();
    print!(
        "{}",
        spira_config::env_bootstrap::bootstrap_sh(&current_path, &spira_path, &home)
    );
    ExitCode::SUCCESS
}

/// `unit <base> [kind]` (sp-wqj3o, "wave 4.10") — `conf.sh`'s own `spira_unit`, now a
/// one-line shim onto this. `SPIRA_INSTANCE` and `SPIRA_SYSTEMCTL` are read from the
/// environment, same not-yet-exported reason as every other `cmd_*` function here that reads
/// a per-copy fact `conf.sh` passes explicitly.
fn cmd_unit(args: &[String]) -> ExitCode {
    let instance = env_nonempty("SPIRA_INSTANCE").unwrap_or_default();
    let Some(base) = args.first() else {
        eprintln!("usage: spira-config unit <base> [service|timer]");
        return ExitCode::FAILURE;
    };
    let kind = args.get(1).map(String::as_str).unwrap_or("service");
    let systemctl = env::var("SPIRA_SYSTEMCTL")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "systemctl".to_string());
    println!(
        "{}",
        spira_config::unit::resolve_unit(base, kind, &instance, &systemctl)
    );
    ExitCode::SUCCESS
}

/// `deps.toml`, resolved the same per-copy way every other `cmd_*` function here reads
/// `SPIRA_HOME`: the caller's own fact, passed explicitly rather than assumed ambient.
fn deps_path() -> PathBuf {
    PathBuf::from(env::var("SPIRA_HOME").unwrap_or_default()).join("deps.toml")
}

/// `deps list|tier|purpose|absent|require ...` (sp-wqj3o, "wave 4.10") — `conf.sh`'s own
/// `spira_deps_list`/`spira_bin_tier`/`spira_bin_purpose`/`spira_bin_absent`/`spira_require`,
/// now reading `deps.toml` in-process ([`spira_config::deps`]) instead of a `python3
/// tomllib` subshell `conf.sh` ran unconditionally at every source of itself.
fn cmd_deps(args: &[String]) -> ExitCode {
    let deps = spira_config::deps::load(&deps_path());
    match args.first().map(String::as_str) {
        Some("list") => {
            for name in spira_config::deps::list(&deps, args.get(1).map(String::as_str)) {
                println!("{name}");
            }
            ExitCode::SUCCESS
        }
        Some("tier") => match args.get(1) {
            Some(bin) => {
                println!("{}", spira_config::deps::tier_of(&deps, bin));
                ExitCode::SUCCESS
            }
            None => {
                eprintln!("usage: spira-config deps tier <bin>");
                ExitCode::FAILURE
            }
        },
        Some("purpose") => match args.get(1) {
            Some(bin) => {
                println!("{}", spira_config::deps::purpose_of(&deps, bin));
                ExitCode::SUCCESS
            }
            None => {
                eprintln!("usage: spira-config deps purpose <bin>");
                ExitCode::FAILURE
            }
        },
        Some("provided") => match args.get(1) {
            Some(provider) => {
                for name in spira_config::deps::provided_by(&deps, provider) {
                    println!("{name}");
                }
                ExitCode::SUCCESS
            }
            None => {
                eprintln!("usage: spira-config deps provided <provider>");
                ExitCode::FAILURE
            }
        },
        Some("absent") => match args.get(1) {
            Some(bin) => {
                println!("{}", spira_config::deps::absent_of(&deps, bin));
                ExitCode::SUCCESS
            }
            None => {
                eprintln!("usage: spira-config deps absent <bin>");
                ExitCode::FAILURE
            }
        },
        Some("require") if args.len() > 1 => {
            let bins: Vec<&str> = args[1..].iter().map(String::as_str).collect();
            let path = env::var("PATH").unwrap_or_default();
            let conf_file = env::var("SPIRA_TOML_FILE")
                .ok()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "$SPIRA_TOML".to_string());
            match spira_config::deps::require(&deps, &bins, &path, &conf_file) {
                Ok(()) => ExitCode::SUCCESS,
                Err(msg) => {
                    eprint!("{msg}");
                    ExitCode::FAILURE
                }
            }
        }
        _ => {
            eprintln!("usage: spira-config deps <list [tier]|tier <bin>|purpose <bin>|absent <bin>|require <bin>...>");
            ExitCode::FAILURE
        }
    }
}

/// The repo registry in force for THIS process (sp-37rmg, "wave 4.11"; `Registry::from_env`
/// since sp-k6lku). `SPIRA_HOME` is read straight out of the environment — the caller's own
/// per-copy fact, same as `cmd_resolve_sh`'s own `SPIRA_HOME`/`SPIRA_REPO` — but
/// `SPIRA_REPO_MAP`/`SPIRA_HOME_REPO`/`SPIRA_REPO`/`SPIRA_REPO_DERIVED` are NOT assumed
/// present: a shim or a bash sourcer that already resolved conf.sh threads them through
/// explicitly and `from_env` leaves them untouched, but this binary is also the one a bare
/// shell or a unit calls directly (`spira-config repo root <name>` typed by hand, or by a
/// caller that never sourced conf.sh at all) — exactly the case conf.sh's own
/// never-exports-them design breaks without an in-process resolve (sp-z3eyk). A
/// `SPIRA_REPO_MAP` that resolves to nothing, or to an unreadable path, is still "no map"
/// (`Registry::map_present() == false`), matching `[ -f "$SPIRA_REPO_MAP" ]`'s own
/// existence-only test.
fn repo_registry() -> Registry {
    let env_map: BTreeMap<String, String> = env::vars().collect();
    // Named, never searched for: SPIRA_HOME, else the release this runs from — what every
    // launcher sets (resolve::locate_home). Neither is no home, and the config cannot resolve.
    let home = spira_config::resolve::locate_home_for_process().unwrap_or_default();
    Registry::from_env_checkout(env_map, &home)
}

fn parse_column(s: &str) -> Option<Column> {
    match s {
        "path" => Some(Column::Path),
        "land" => Some(Column::Land),
        "base" => Some(Column::Base),
        "format" => Some(Column::Format),
        "gate" => Some(Column::Gate),
        "lanes" => Some(Column::Lanes),
        _ => None,
    }
}

/// `spira_containment_check`/`_spira_remote_is_real` (sp-eekjm ported the logic into
/// [`spira_config::containment`]; this is the CLI door onto it lib.sh's own shim calls,
/// sp-37rmg) — `SPIRA_INSTANCE`, `SPIRA_WORKSPACES` and `SPIRA_REPO_MAP` read from the
/// environment exactly as the bash original reads its own globals. Prints every violation,
/// then the same halting line lib.sh printed, and exits 1 — a non-prod instance naming a
/// checkout outside its workspaces root, or with a real remote, must halt the whole process
/// that sourced it, not just this one check.
fn cmd_repo_containment_check() -> ExitCode {
    // conf.sh has just resolved and EXPORTED these from the one source of config (lib.sh is
    // this check's only caller, right after it) — read as resolved config, never as a default.
    let instance = env_nonempty("SPIRA_INSTANCE").unwrap_or_default();
    let workspaces = env_nonempty("SPIRA_WORKSPACES").unwrap_or_default();
    let map_text = env::var("SPIRA_REPO_MAP")
        .ok()
        .filter(|p| !p.is_empty())
        .and_then(|p| spira_config::containment::read_repo_map(Path::new(&p)))
        .or_else(|| {
            let doc = spira_config::locate::locate(None)
                .found()
                .and_then(|p| spira_config::load(&p).ok())?;
            Some(spira_config::repos::render_map(&doc))
        });
    match spira_config::containment::check(&instance, &workspaces, map_text.as_deref()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(violations) => {
            for v in &violations {
                eprintln!("{v}");
            }
            eprintln!("spira: containment check failed for instance {instance} — halting");
            ExitCode::FAILURE
        }
    }
}

fn cmd_repo_add(args: &[String]) -> ExitCode {
    const USAGE: &str = "usage: spira-config repo add <name> --path P --queue local|forge [--remote URL] [--land-ref R] [--format CMD] [--publish <remote>|none [--publish-branch B] [--publish-mode pr|push]] [--existing-issues file|from-now]  (--existing-issues defaults to file; --publish is required with --queue local)";
    let Some(name) = args.first().filter(|a| !a.starts_with("--")) else {
        eprintln!("{USAGE}");
        return ExitCode::FAILURE;
    };
    let (mut path, mut queue, mut remote, mut land_ref, mut format, mut gate) =
        (None, None, None, None, String::new(), String::new());
    let (mut publish, mut publish_branch, mut publish_mode) = (None, None, None);
    let mut existing_issues = None;
    let mut i = 1;
    while i < args.len() {
        let val = args.get(i + 1).cloned();
        match (args[i].as_str(), val) {
            ("--path", Some(v)) => path = Some(PathBuf::from(v)),
            ("--queue", Some(v)) => queue = spira_config::repo_admin::Queue::parse(&v),
            ("--remote", Some(v)) => remote = Some(v),
            ("--land-ref", Some(v)) => land_ref = Some(v),
            ("--format", Some(v)) => format = v,
            ("--gate", Some(v)) => gate = v,
            ("--publish", Some(v)) => publish = Some(v),
            ("--publish-branch", Some(v)) => publish_branch = Some(v),
            ("--publish-mode", Some(v)) => publish_mode = Some(v),
            ("--existing-issues", Some(v)) => {
                let Some(choice) = spira_config::ExistingIssues::parse(&v) else {
                    eprintln!("repo add: --existing-issues is file or from-now, not {v:?}");
                    return ExitCode::FAILURE;
                };
                existing_issues = Some(choice);
            }
            _ => {
                eprintln!("{USAGE}");
                return ExitCode::FAILURE;
            }
        }
        i += 2;
    }
    let (Some(path), Some(queue)) = (path, queue) else {
        eprintln!("{USAGE}");
        return ExitCode::FAILURE;
    };
    let targets = repo_targets();
    let a = spira_config::repo_admin::AddArgs {
        name: name.clone(),
        path,
        queue,
        remote,
        land_ref,
        format,
        gate,
        publish,
        publish_branch,
        publish_mode,
        existing_issues,
    };
    let land = |sha: &str| land_seed(name, sha);
    match spira_config::repo_admin::add_landing(&a, &targets, &land) {
        Ok(did) => {
            for d in &did {
                println!("repo add: {d}");
            }
            if did.is_empty() {
                println!("repo add: {name} already registered, nothing changed");
            } else {
                repo_map_written();
            }
            if let Some(line) = spira_config::repo_admin::existing_issues_notice(name, &targets) {
                println!("repo add: {line}");
            }
            let code = cmd_repo_check(&repo_registry(), std::slice::from_ref(name));
            print_contract(name);
            code
        }
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

/// Records the seed as the registration's landing, then publishes it. A publish that fails here
/// is retried by the publisher, which reads the same record.
fn land_seed(repo: &str, sha: &str) -> Result<Vec<String>, String> {
    let dir = |key| spira_config::process::cfg(key).map(std::path::PathBuf::from);
    spira_config::seed_landing::record(
        &dir("SPIRA_QUEUE_DIR")?,
        &dir("SPIRA_RUN")?,
        repo,
        sha,
        spira_config::vtime::now_epoch(),
    )?;
    let queue = spira_config::release_env::tool("queue")?;
    let out = spira_config::bounded::bounded_for(queue, "600")
        .args(["publish", repo])
        .output()
        .map_err(|e| format!("cannot run queue publish: {e}"))?;
    let said = |b: &[u8]| String::from_utf8_lossy(b).trim().to_string();
    if !out.status.success() {
        return Err(format!("queue publish: {}", said(&out.stderr)));
    }
    Ok(said(&out.stdout).lines().map(str::to_string).collect())
}

/// The landing contract's clauses for a repository just added; informative, never fails the add.
fn print_contract(repo: &str) {
    let checker = spira_config::release_env::tool("repo-contract")
        .unwrap_or_else(|_| "repo-contract".to_string());
    let out = match spira_config::bounded::bounded_for(checker, "3600")
        .args(["check", repo])
        .output()
    {
        Ok(o) => o,
        Err(e) => {
            eprintln!("repo add: cannot run repo-contract: {e}");
            return;
        }
    };
    let stdout = String::from_utf8_lossy(&out.stdout);
    print!("{stdout}");
    if let Some(hint) = contract_hint(repo, &stdout) {
        println!("{hint}");
    }
}

fn contract_hint(name: &str, check_output: &str) -> Option<String> {
    check_output
        .lines()
        .any(|l| l.starts_with("not met "))
        .then(|| format!("bring it in line: file a bead for {name} that runs repo-contract scaffold with `bead.sh file ... --contract-fix`"))
}

fn repo_targets() -> spira_config::repo_admin::Targets {
    spira_config::repo_admin::Targets {
        map: spira_config::repos::process_map_path(),
        toml: spira_config::locate::locate(None).found(),
    }
}

fn cmd_repo_import(args: &[String]) -> ExitCode {
    if !args.is_empty() {
        eprintln!("usage: spira-config repo import");
        return ExitCode::FAILURE;
    }
    match spira_config::repo_admin::import(&repo_targets()) {
        Ok(did) => {
            for d in &did {
                println!("repo import: {d}");
            }
            if did.is_empty() {
                println!("repo import: [repo.*] and the repo-map already agree, nothing changed");
                return ExitCode::SUCCESS;
            }
            repo_map_written()
        }
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

fn cmd_repo_set(args: &[String]) -> ExitCode {
    let [name, field, value] = args else {
        eprintln!("usage: spira-config repo set <name> <path|queue|land|format|lanes|existing-issues|publish-remote|publish-branch|publish-mode> <value>");
        return ExitCode::FAILURE;
    };
    match spira_config::repo_admin::set(name, field, value, &repo_targets()) {
        Ok((old, new)) => {
            println!("repo set: {name} {field}: {old:?} -> {new:?}");
            repo_map_written()
        }
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

fn cmd_repo_publish(reg: &Registry, args: &[String]) -> ExitCode {
    let json_err = |e: String| {
        println!("{}", serde_json::json!({ "error": e }));
        ExitCode::FAILURE
    };
    let names: Vec<String> = match args {
        [a] if a == "--all" => reg.all(),
        [n] if !n.starts_with("--") => vec![n.clone()],
        _ => return json_err("usage: spira-config repo publish <name>|--all".to_string()),
    };
    let t = repo_targets();
    for name in &names {
        match spira_config::repo_admin::publish_target(name, &t) {
            Ok(v) => println!("{v}"),
            Err(e) => return json_err(e),
        }
    }
    ExitCode::SUCCESS
}

fn cmd_repo_rm(args: &[String]) -> ExitCode {
    let [name] = args else {
        eprintln!("usage: spira-config repo rm <name>");
        return ExitCode::FAILURE;
    };
    match spira_config::repo_admin::rm(name, &repo_targets()) {
        Ok(old) => {
            println!("repo rm: {name}: removed {old:?}");
            repo_map_written()
        }
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

fn cmd_repo_policy(reg: &Registry, args: &[String]) -> ExitCode {
    use spira_config::repo_policy as policy;
    const USAGE: &str = "usage: spira-config repo policy set <name> < policy.toml | show <name> | list | rm <name> | digest <path>";
    let t = repo_targets();
    let result: Result<String, String> = match args.iter().map(String::as_str).collect::<Vec<_>>()[..]
    {
        ["set", name] => std::io::read_to_string(std::io::stdin())
            .map_err(|e| format!("repo policy set: stdin: {e}"))
            .and_then(|text| policy::set(name, reg.home_repo(), &text, &t))
            .map(|identity| format!("repo policy set: {name}: identity {identity}")),
        ["show", name] => policy::show(name, &t),
        ["list"] => policy::list(&t).map(|l| l.join("\n")),
        ["rm", name] => policy::rm(name, &t).map(|()| format!("repo policy rm: {name}: removed")),
        ["digest", path] => policy::digest(Path::new(path)),
        _ => Err(USAGE.to_string()),
    };
    match result {
        Ok(out) => {
            if !out.is_empty() {
                println!("{out}");
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

fn cmd_repo_own(args: &[String]) -> ExitCode {
    use spira_config::repo_own as own;
    const USAGE: &str =
        "usage: spira-config repo own set <name> <path>... | show <name> | rm <name>";
    let t = repo_targets();
    let result: Result<String, String> = match args.iter().map(String::as_str).collect::<Vec<_>>()[..]
    {
        ["set", name, ref paths @ ..] => {
            let paths: Vec<String> = paths.iter().map(|p| p.to_string()).collect();
            own::set(name, &paths, &t)
                .map(|()| format!("repo own set: {name}: {} paths", paths.len()))
        }
        ["show", name] => own::show(name, &t),
        ["rm", name] => own::rm(name, &t).map(|()| format!("repo own rm: {name}: cleared")),
        _ => Err(USAGE.to_string()),
    };
    match result {
        Ok(out) => {
            println!("{out}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

fn piece_line(repo: &str, p: &spira_config::repo_admin::Piece) -> String {
    let mark = match (p.ok, p.untold) {
        (true, _) => "ok  ",
        (false, false) => "FAIL",
        (false, true) => "cannot tell",
    };
    format!("{mark} {repo}: {}: {}", p.name, p.detail)
}

fn cmd_repo_check(reg: &Registry, args: &[String]) -> ExitCode {
    let names: Vec<String> = match args.first().map(String::as_str) {
        Some("--all") => reg.all(),
        Some(n) if !n.starts_with("--") => vec![n.to_string()],
        _ => {
            eprintln!("usage: spira-config repo check <name>|--all");
            return ExitCode::FAILURE;
        }
    };
    let mut red = false;
    for name in &names {
        for p in spira_config::repo_admin::check(reg, name) {
            println!("{}", piece_line(name, &p));
            red |= !p.ok;
        }
    }
    if red {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

/// `repo <field|names|all|home-repo|root|land|land-queued|gate|format|base|name-at|same|
/// containment-check|landref|ref-remote|ref-branch|qualify-base-ref|landrefs|publish-forge|publishes-nowhere>
/// ...` — the CLI door onto [`spira_config::repos`] for the bash scripts that still call
/// lib.sh's `repo_field`/`repo_root`/`spira_landref`/... by name (now one-line shims onto
/// this), and for any Rust crate that has not yet been switched to call the library
/// in-process (wave4-decomposition.md row 13). `field`/`gate`/`format`/`base` refuse (exit 1,
/// no output) when `SPIRA_REPO_MAP` itself is absent — matching `repo_field`'s own
/// `[ -f "$SPIRA_REPO_MAP" ] || return 1` — while `land`/`land-queued`/`names`/`all`/
/// `home-repo` never refuse, matching their bash originals exactly (see `repos.rs`'s own doc
/// on each). The base-ref verbs (sp-o88bx, "wave 4.12") follow their own lib.sh originals'
/// refusal shapes one-for-one, also documented on their `spira_config::repos` functions.
fn cmd_repo(args: &[String]) -> ExitCode {
    let reg = repo_registry();
    match args.first().map(String::as_str) {
        Some("field") => match (
            args.get(1),
            args.get(2).map(String::as_str).and_then(parse_column),
        ) {
            (Some(name), Some(col)) => match reg.field(name, col) {
                Some(v) => {
                    println!("{v}");
                    ExitCode::SUCCESS
                }
                None => ExitCode::FAILURE,
            },
            _ => {
                eprintln!(
                    "usage: spira-config repo field <name> <path|land|base|format|gate|lanes>"
                );
                ExitCode::FAILURE
            }
        },
        Some("names") => {
            for n in reg.names() {
                println!("{n}");
            }
            ExitCode::SUCCESS
        }
        Some("all") => {
            for n in reg.all() {
                println!("{n}");
            }
            ExitCode::SUCCESS
        }
        Some("add") => cmd_repo_add(&args[1..]),
        Some("set") => cmd_repo_set(&args[1..]),
        Some("rm") => cmd_repo_rm(&args[1..]),
        Some("import") => cmd_repo_import(&args[1..]),
        Some("policy") => cmd_repo_policy(&reg, &args[1..]),
        Some("own") => cmd_repo_own(&args[1..]),
        Some("publish") => cmd_repo_publish(&reg, &args[1..]),
        Some("check") => cmd_repo_check(&reg, &args[1..]),
        Some("home-repo") => {
            println!("{}", reg.home_repo());
            ExitCode::SUCCESS
        }
        Some("root") => match args.get(1) {
            Some(name) => match reg.root(name) {
                Some(p) => {
                    println!("{p}");
                    ExitCode::SUCCESS
                }
                None => ExitCode::FAILURE,
            },
            None => {
                eprintln!("usage: spira-config repo root <name>");
                ExitCode::FAILURE
            }
        },
        Some("land") => match args.get(1) {
            Some(name) => {
                println!("{}", reg.land(name));
                ExitCode::SUCCESS
            }
            None => {
                eprintln!("usage: spira-config repo land <name>");
                ExitCode::FAILURE
            }
        },
        Some("land-queued") => match args.get(1) {
            Some(name) => {
                if reg.land_queued(name) {
                    ExitCode::SUCCESS
                } else {
                    ExitCode::FAILURE
                }
            }
            None => {
                eprintln!("usage: spira-config repo land-queued <name>");
                ExitCode::FAILURE
            }
        },
        Some("gate") => match args.get(1) {
            Some(name) => match reg.gate(name) {
                Some(v) => {
                    println!("{v}");
                    ExitCode::SUCCESS
                }
                None => ExitCode::FAILURE,
            },
            None => {
                eprintln!("usage: spira-config repo gate <name>");
                ExitCode::FAILURE
            }
        },
        Some("format") => match args.get(1) {
            Some(name) => match reg.format(name) {
                Some(v) => {
                    println!("{v}");
                    ExitCode::SUCCESS
                }
                None => ExitCode::FAILURE,
            },
            None => {
                eprintln!("usage: spira-config repo format <name>");
                ExitCode::FAILURE
            }
        },
        Some("base") => match args.get(1) {
            Some(name) => match reg.base(name) {
                Some(v) => {
                    println!("{v}");
                    ExitCode::SUCCESS
                }
                None => ExitCode::FAILURE,
            },
            None => {
                eprintln!("usage: spira-config repo base <name>");
                ExitCode::FAILURE
            }
        },
        Some("name-at") => match args.get(1) {
            Some(path) => match reg.name_at(path) {
                Some(n) => {
                    println!("{n}");
                    ExitCode::SUCCESS
                }
                None => ExitCode::FAILURE,
            },
            None => {
                eprintln!("usage: spira-config repo name-at <path>");
                ExitCode::FAILURE
            }
        },
        Some("same") => match (args.get(1), args.get(2)) {
            (Some(a), Some(b)) => {
                if spira_config::repos::same_repo(a, b) {
                    ExitCode::SUCCESS
                } else {
                    ExitCode::FAILURE
                }
            }
            _ => {
                eprintln!("usage: spira-config repo same <a> <b>");
                ExitCode::FAILURE
            }
        },
        Some("containment-check") => cmd_repo_containment_check(),
        // Family W (sp-o88bx, "wave 4.12"): spira_landref/ref_remote/ref_branch/
        // qualify_base_ref/spira_landrefs/spira_publish_forge. Unlike the lookups above,
        // `ref-branch` and `qualify-base-ref` never consult the registry at all (they only
        // ever shell to git on the repo they're given), so lib.sh's shims for those two skip
        // `_spira_config_repo`'s env threading entirely — see lib.sh's own comment.
        Some("landref") => {
            let arg = args.get(1).map(String::as_str).unwrap_or("");
            match spira_config::repos::landref(&reg, arg) {
                Some(v) => {
                    println!("{v}");
                    ExitCode::SUCCESS
                }
                None => ExitCode::FAILURE,
            }
        }
        Some("ref-remote") => match args.get(1) {
            // An empty `repo` positional is the shim's "${2:-}" with nothing passed, which
            // means "no repo given" — same convention as `root`'s empty name defaulting to
            // the home repo elsewhere in this file, not a literal empty path to shell `git
            // -C` onto.
            Some(r) => match spira_config::repos::ref_remote(
                r,
                args.get(2).map(String::as_str).filter(|s| !s.is_empty()),
            ) {
                Some(v) => {
                    println!("{v}");
                    ExitCode::SUCCESS
                }
                None => ExitCode::FAILURE,
            },
            None => {
                eprintln!("usage: spira-config repo ref-remote <ref> [repo]");
                ExitCode::FAILURE
            }
        },
        Some("ref-branch") => match args.get(1) {
            Some(r) => {
                println!("{}", spira_config::repos::ref_branch(r));
                ExitCode::SUCCESS
            }
            None => {
                eprintln!("usage: spira-config repo ref-branch <ref>");
                ExitCode::FAILURE
            }
        },
        Some("qualify-base-ref") => match (args.get(1), args.get(2)) {
            (Some(r), Some(repo)) => {
                println!("{}", spira_config::repos::qualify_base_ref(r, repo));
                ExitCode::SUCCESS
            }
            _ => {
                eprintln!("usage: spira-config repo qualify-base-ref <ref> <repo>");
                ExitCode::FAILURE
            }
        },
        Some("landrefs") => match args.get(1) {
            Some(repo) => match spira_config::repos::landrefs(&reg, repo) {
                Some((base, None)) => {
                    println!("{base}");
                    ExitCode::SUCCESS
                }
                Some((base, Some(local))) => {
                    println!("{base} {local}");
                    ExitCode::SUCCESS
                }
                None => ExitCode::FAILURE,
            },
            None => {
                eprintln!("usage: spira-config repo landrefs <repo>");
                ExitCode::FAILURE
            }
        },
        Some("publish-forge") => match args.get(1) {
            Some(name) => {
                let env_map: BTreeMap<String, String> = env::vars().collect();
                match spira_config::repos::publish_forge(&reg, name, &env_map) {
                    Some((remote, branch)) => {
                        println!("{remote} {branch}");
                        ExitCode::SUCCESS
                    }
                    None => ExitCode::FAILURE,
                }
            }
            None => {
                eprintln!("usage: spira-config repo publish-forge <name>");
                ExitCode::FAILURE
            }
        },
        Some("publishes-nowhere") => match args.get(1) {
            Some(name) => {
                let env_map: BTreeMap<String, String> = env::vars().collect();
                if spira_config::repos::publishes_nowhere(&reg, name, &env_map) {
                    ExitCode::SUCCESS
                } else {
                    ExitCode::FAILURE
                }
            }
            None => {
                eprintln!("usage: spira-config repo publishes-nowhere <name>");
                ExitCode::FAILURE
            }
        },
        _ => {
            eprintln!(
                "usage: spira-config repo <field|names|all|home-repo|root|land|land-queued|\n\
                 \x20            gate|format|base|name-at|same|containment-check|landref|\n\
                 \x20            ref-remote|ref-branch|qualify-base-ref|landrefs|publish-forge|publishes-nowhere|add|set|rm|import|check> ..."
            );
            ExitCode::FAILURE
        }
    }
}

fn cmd_schema() -> ExitCode {
    match json_schema().and_then(|s| serde_json::to_string_pretty(&s).map_err(|e| e.to_string())) {
        Ok(s) => {
            println!("{s}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("spira-config: {e}");
            ExitCode::FAILURE
        }
    }
}

fn read_text_and_doc(
    file: &str,
    reg: Option<&ConfRegistry>,
) -> Result<(String, SpiraToml), String> {
    let text = if Path::new(file).exists() {
        fs::read_to_string(file).map_err(|e| format!("{file}: {e}"))?
    } else {
        String::new()
    };
    let doc = if text.trim().is_empty() {
        SpiraToml::default()
    } else {
        validate_in(&text, reg)?
    };
    Ok((text, doc))
}

/// A `tests/fixtures/` file is an input: a writer pointed at one rewrites tracked content and
/// leaves its `.bak.*` backup in the tree for every later scan to find.
fn is_checked_in_fixture(path: &Path) -> bool {
    let parts: Vec<_> = path.components().collect();
    parts
        .windows(2)
        .any(|w| w[0].as_os_str() == "tests" && w[1].as_os_str() == "fixtures")
}

/// The lock a writing verb takes before it reads `file`. A fixture is refused first, so that
/// not even a lock file lands beside one.
fn lock_for_write(file: &str, verb: &str) -> Result<ConfigLock, ExitCode> {
    if is_checked_in_fixture(Path::new(file)) {
        eprintln!("spira-config {verb}: {file}: refusing to write a checked-in test fixture — layer an override file over it instead");
        return Err(ExitCode::FAILURE);
    }
    lock_config(Path::new(file)).map_err(|e| {
        eprintln!("spira-config {verb}: {file}: {e}");
        ExitCode::FAILURE
    })
}

/// Writes `doc` to `file` for `set`/`unset`: temp file, validate the temp file's own
/// contents, back up whatever `file` currently holds, then rename — in that order, so a
/// crash at any point before the rename leaves `file` exactly as it was, and a doc that
/// fails to round-trip through validation is never renamed into place at all.
fn write_doc(
    lock: ConfigLock,
    file: &str,
    text: &str,
    verb: &str,
    reg: Option<&ConfRegistry>,
    wrote: &[(&str, Writer)],
) -> ExitCode {
    let out = text.to_string();
    let path = Path::new(file);
    let pending = match atomic_write_start(path, &out) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("spira-config {verb}: {file}: {e}");
            return ExitCode::FAILURE;
        }
    };
    if let Err(e) = validate_in(&out, reg) {
        eprintln!(
            "spira-config {verb}: {file}: refusing to write a document that fails to validate: {e}"
        );
        return ExitCode::FAILURE;
    }
    // An unreadable record refuses before the file changes.
    if let Err(e) = writers::read(path) {
        eprintln!("spira-config {verb}: {e}");
        return ExitCode::FAILURE;
    }
    let old = fs::read_to_string(path).unwrap_or_default();
    let mirror = match spira_config::repos::stage_mirror(path, &old, &out, reg) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("spira-config {verb}: {file}: {e}");
            return ExitCode::FAILURE;
        }
    };
    if let Err(e) = backup_existing(path) {
        eprintln!("spira-config {verb}: {file}: could not back up existing file: {e}");
        return ExitCode::FAILURE;
    }
    let written = atomic_write_commit(pending)
        .map_err(|e| e.to_string())
        .and_then(|()| {
            mirror.map_or(Ok(false), |m| {
                m.commit_or_restore(path, &old).map(|()| true)
            })
        });
    let written = written.and_then(|mirrored| {
        writers::record(path, &out, wrote)?;
        Ok(mirrored)
    });
    // Released before the scheduler is told: it may write this file while we wait on it.
    drop(lock);
    match written {
        Ok(true) => repo_map_written(),
        Ok(_) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("spira-config {verb}: {file}: {e}");
            ExitCode::FAILURE
        }
    }
}

fn validate_in(text: &str, reg: Option<&ConfRegistry>) -> Result<SpiraToml, String> {
    match reg {
        Some(r) => spira_config::validate_with(text, r).map(|(d, _)| d),
        None => validate(text),
    }
}

/// The registry of the release at `dir` (its `conf.d` directly, or under `dir/spira`) — the
/// one a `--release` write is typed against; a directory with neither is a refusal, never a
/// fall back to the installed registry.
fn staged_registry(dir: &str) -> Result<ConfRegistry, String> {
    let dir = Path::new(dir);
    let home = [dir.to_path_buf(), dir.join("spira")]
        .into_iter()
        .find(|h| h.join("conf.d").is_dir())
        .ok_or_else(|| {
            format!(
                "--release {}: no conf.d there or under spira/ — not a release",
                dir.display()
            )
        })?;
    ConfRegistry::load(&home)
}

/// The leading flags of a `set`/`unset` argument list.
struct WriteFlags {
    release: Option<ConfRegistry>,
    /// `set` is the operator's own command, so a write that names no class is theirs.
    by: Writer,
}

fn split_flags(args: &[String]) -> Result<(WriteFlags, &[String]), String> {
    let mut flags = WriteFlags {
        release: None,
        by: Writer::Operator,
    };
    let mut rest = args;
    loop {
        rest = match rest {
            [flag, dir, more @ ..] if flag == "--release" => {
                flags.release = Some(staged_registry(dir)?);
                more
            }
            [flag, class, more @ ..] if flag == "--by" => {
                flags.by = Writer::parse(class).map_err(|e| format!("--by: {e}"))?;
                more
            }
            [flag] if flag == "--release" => {
                return Err("--release needs a release directory".to_string())
            }
            [flag] if flag == "--by" => return Err("--by needs a class".to_string()),
            _ => return Ok((flags, rest)),
        };
    }
}

/// `unmarked` — one line per key awaiting the operator's ruling.
fn cmd_unmarked() -> ExitCode {
    let answer = named_config().and_then(|spec| {
        let reg = spira_config::registry::for_process()?;
        spira_config::mark::unmarked(&spec, reg)?
            .iter()
            .map(|u| {
                let json = |v| serde_json::to_string(v).map_err(|e| e.to_string());
                Ok(format!(
                    "{} live={} shipped={}\n",
                    u.key,
                    json(&u.live)?,
                    json(&u.shipped)?
                ))
            })
            .collect::<Result<String, String>>()
    });
    match answer {
        Ok(out) => {
            print!("{out}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("spira-config unmarked: {e}");
            ExitCode::FAILURE
        }
    }
}

/// `mark <dotted.path> mine|stale` — the operator's verb.
fn cmd_mark(path: &str, ruling: Ruling) -> ExitCode {
    let done = named_config().and_then(|spec| {
        let reg = spira_config::registry::for_process()?;
        spira_config::mark::mark(&spec, reg, path, ruling)
    });
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("spira-config mark: {e}");
            ExitCode::FAILURE
        }
    }
}

/// `writer <dotted.path> [file]` and `writer --all [file]`.
fn cmd_writer(what: &str, file: Option<&str>) -> ExitCode {
    let spec = match locate(file.map(PathBuf::from)) {
        LocateOutcome::Found(p) => p,
        none => {
            eprintln!("spira-config writer: {}", describe_locate_failure(&none));
            return ExitCode::FAILURE;
        }
    };
    let layers = spira_config::repo_admin::layers(&spec);
    let answer = if what == "--all" {
        writers::in_force(&layers).map(|all| {
            all.iter()
                .map(|(key, by)| format!("{key} {}\n", by.as_str()))
                .collect::<String>()
        })
    } else {
        writers::writer_of(&layers, what)
            .map(|by| format!("{}\n", by.map_or("none", Writer::as_str)))
    };
    match answer {
        Ok(out) => {
            print!("{out}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("spira-config writer: {e}");
            ExitCode::FAILURE
        }
    }
}

/// `set [--release <dir>] [--by <class>] <dotted.path> <value> <file>` — write one path's value into `file`
/// in place. `--release` types the write against that release's registry instead of the one in
/// force, so a staged release's new keys can be written before it is active.
fn cmd_set(flags: &WriteFlags, path: &str, value: &str, file: &str) -> ExitCode {
    let reg = flags.release.as_ref();
    let lock = match lock_for_write(file, "set") {
        Ok(l) => l,
        Err(code) => return code,
    };
    let (text, doc) = match read_text_and_doc(file, reg) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("spira-config: {e}");
            return ExitCode::FAILURE;
        }
    };
    let set = match reg {
        Some(r) => spira_config::set_path_with(r, &doc, path, value),
        None => set_path(&doc, path, value),
    };
    let new_doc = match set {
        Ok(d) => d,
        Err(e) => {
            eprintln!("spira-config set: {e}");
            return ExitCode::FAILURE;
        }
    };
    match edit_text(&text, &doc, &new_doc) {
        Ok(out) => write_doc(lock, file, &out, "set", reg, &[(path, flags.by)]),
        Err(e) => {
            eprintln!("spira-config set: {file}: {e}");
            ExitCode::FAILURE
        }
    }
}

/// `unset [--release <dir>] [--by <class>] <dotted.path> <file>` — remove one path's value from `file` in
/// place, so the key stops appearing rather than being left behind as an empty string.
fn cmd_unset(flags: &WriteFlags, path: &str, file: &str) -> ExitCode {
    let reg = flags.release.as_ref();
    let lock = match lock_for_write(file, "unset") {
        Ok(l) => l,
        Err(code) => return code,
    };
    let (text, doc) = match read_text_and_doc(file, reg) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("spira-config: {e}");
            return ExitCode::FAILURE;
        }
    };
    let section = spira_config::text_has_table(&text, path);
    let mut unknown = false;
    let unset = if section {
        Ok(doc.clone())
    } else {
        match reg {
            Some(r) => spira_config::unset_path_with(r, &doc, path),
            None => unset_path(&doc, path),
        }
    };
    let new_doc = match unset {
        Ok(d) => d,
        Err(e) if spira_config::is_null_section_refusal(&e) => doc.clone(),
        Err(e) if e.contains("unknown field") && spira_config::text_has_key(&text, path) => {
            unknown = true;
            doc.clone()
        }
        Err(e) => {
            eprintln!("spira-config unset: {e}");
            return ExitCode::FAILURE;
        }
    };
    let edited = if section || unknown || is_retired_path(path) {
        remove_retired_text(&text, path)
    } else {
        edit_text(&text, &doc, &new_doc)
    };
    match edited {
        Ok(out) => {
            let code = write_doc(lock, file, &out, "unset", reg, &[]);
            if out != text && fs::read_to_string(file).is_ok_and(|t| t == out) {
                println!("removed {path}");
            }
            code
        }
        Err(e) => {
            eprintln!("spira-config unset: {file}: {e}");
            ExitCode::FAILURE
        }
    }
}

/// `$SPIRA_HOME`, or the refusal every `rune` subcommand prints and fails on — the runes
/// lives at `<home>/runes`, and every lib.sh caller this binary now backs already has
/// `SPIRA_HOME` set by the time it calls one of these (conf.sh resolves it before lib.sh is
/// sourced), so an unset value here means something upstream broke, not "use a guess".
fn rune_home() -> Result<PathBuf, String> {
    match env::var("SPIRA_HOME") {
        Ok(h) if !h.is_empty() => Ok(PathBuf::from(h)),
        _ => Err("SPIRA_HOME is not set".to_string()),
    }
}

/// `rune ...` — the runes registry (wave 4.22, sp-r5zd2): `spira-config rune <verb>`
/// backs lib.sh's own `rune_names`/`spira_runes`/`spira_task_runes`/`spira_reactive_runes`/
/// `rune_get`/`rune_partitions`/`runes_for_labels`/`persona_model`, each now a one-line
/// shim onto one of these verbs.
fn cmd_rune(args: &[String]) -> ExitCode {
    let home = match rune_home() {
        Ok(h) => h,
        Err(e) => {
            eprintln!("spira-config rune: {e}");
            return ExitCode::FAILURE;
        }
    };
    // The roster is the declared one (spira.runes), never an environment override.
    let roster = match spira_config::process::cfg("SPIRA_RUNES") {
        Ok(r) => r,
        Err(e) => {
            eprintln!("spira-config rune: {e}");
            return ExitCode::FAILURE;
        }
    };
    let roster_override = Some(roster.as_str());
    match args.first().map(String::as_str) {
        Some("names") => {
            for n in runes::rune_names(&home) {
                println!("{n}");
            }
            ExitCode::SUCCESS
        }
        Some("get") => match (args.get(1), args.get(2)) {
            (Some(rune), Some(var)) => {
                let def = args.get(3).map(String::as_str).unwrap_or("");
                print!("{}", runes::rune_get(&home, rune, var, def));
                ExitCode::SUCCESS
            }
            _ => {
                eprintln!("usage: spira-config rune get <rune> <var> [default]");
                ExitCode::FAILURE
            }
        },
        Some("roster") => {
            print!("{}", runes::spira_runes(&home, roster_override));
            ExitCode::SUCCESS
        }
        Some("task") => {
            print!("{}", runes::spira_task_runes(&home, roster_override));
            ExitCode::SUCCESS
        }
        Some("reactive") => {
            print!("{}", runes::spira_reactive_runes(&home, roster_override));
            ExitCode::SUCCESS
        }
        Some("partitions") => {
            for (labels, exclude) in runes::rune_partitions(&home, roster_override) {
                println!("{labels}\t{exclude}");
            }
            ExitCode::SUCCESS
        }
        Some("taking") => {
            let labels = runes::split_csv(args.get(1).map(String::as_str).unwrap_or(""));
            let cfg = spira_config::process::cfg;
            let (wait, open) = match (
                cfg("SPIRA_QUEUE_WAIT_LABEL"),
                cfg("SPIRA_OPEN_CHILDREN_LABEL"),
            ) {
                (Ok(w), Ok(o)) => (w, o),
                (Err(e), _) | (_, Err(e)) => {
                    eprintln!("spira-config rune taking: {e}");
                    return ExitCode::FAILURE;
                }
            };
            match runes::partitions(&home, roster_override, &wait, &open) {
                Ok(parts) => {
                    for n in runes::taking(&labels, &parts, &wait) {
                        println!("{n}");
                    }
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("spira-config rune taking: {e}");
                    ExitCode::FAILURE
                }
            }
        }
        Some("for-labels") => match args.get(1) {
            Some(labels) => {
                for f in runes::runes_for_labels(&home, labels) {
                    println!("{f}");
                }
                ExitCode::SUCCESS
            }
            None => {
                eprintln!("usage: spira-config rune for-labels <labels>");
                ExitCode::FAILURE
            }
        },
        Some("model") => match args.get(1) {
            Some(rune) => {
                let def = args.get(2).map(String::as_str);
                print!("{}", runes::persona_model(rune, def));
                ExitCode::SUCCESS
            }
            None => {
                eprintln!("usage: spira-config rune model <rune> [default]");
                ExitCode::FAILURE
            }
        },
        _ => {
            eprintln!(
                "usage: spira-config rune <names|get|roster|task|lane|partitions|taking|for-labels|model> ...\n\
                 \n\
                 \x20 names                           every persona in the runes, one per line\n\
                 \x20 get <rune> <var> [default]      one field of a rune\n\
                 \x20 roster                           spira_runes: the active roster, in priority order\n\
                 \x20 task                             spira_task_runes: the pool's call set\n\
                 \x20 reactive                          spira_reactive_runes: the reactive runes\n\
                 \x20 partitions                       rune_partitions: labels\\texclude-labels, one per line\n\
                 \x20 for-labels <labels>              runes_for_labels: personas whose partition IS <labels>\n\
                 \x20 model <rune> [default]          persona_model: the model this persona launches under"
            );
            ExitCode::FAILURE
        }
    }
}

fn cmd_local_pass(args: &[String]) -> ExitCode {
    use spira_config::local_pass::{check, record, Kind, Verdict, OVERRIDE_ENV};
    let usage = || {
        eprintln!("usage: spira-config local-pass <record|check> <full-suite|smoke> <commit-sha> [producer]");
        ExitCode::from(2)
    };
    let (Some(op), Some(kind), Some(sha)) = (
        args.first(),
        args.get(1).and_then(|k| Kind::parse(k)),
        args.get(2),
    ) else {
        return usage();
    };
    // The run dir is resolved from config like every other reader (publish checks the same
    // record under its config's run dir), never read raw from the environment
    // (law-a-binary-resolves-the-config-it-reads).
    let run = match spira_config::process::cfg("SPIRA_RUN") {
        Ok(r) if !r.trim().is_empty() => PathBuf::from(r.trim()),
        Ok(_) => {
            eprintln!("local-pass: spira.run resolves empty");
            return ExitCode::FAILURE;
        }
        Err(e) => {
            eprintln!("local-pass: {e}");
            return ExitCode::FAILURE;
        }
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
        .to_string();
    let who = env::var("USER").unwrap_or_else(|_| "unknown".into());
    match op.as_str() {
        "record" => match record(
            &run,
            kind,
            sha,
            args.get(3).map(String::as_str).unwrap_or("unknown"),
            &now,
        ) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("{e}");
                ExitCode::FAILURE
            }
        },
        "check" => match check(
            &run,
            kind,
            sha,
            env::var(OVERRIDE_ENV).ok().as_deref(),
            &who,
            &now,
        ) {
            Ok(Verdict::Passed) => ExitCode::SUCCESS,
            Ok(Verdict::Overridden(r)) => {
                eprintln!(
                    "local-pass: {} check for {sha} OVERRIDDEN: {r}",
                    kind.as_str()
                );
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("{e}");
                ExitCode::FAILURE
            }
        },
        _ => usage(),
    }
}

const INIT_HELP: &str =
    "usage: spira-config init [--profile home|worker] [--out F] [--answers F] [--<key> VALUE]...

  --profile home    (default) asks for and checks every install answer, the three
                    outside-monitor URLs (metrics_alert_path_ping_url,
                    metrics_concierge_reading_ping_url, metrics_escalation_url) included
  --profile worker  a stateless model workspace on a registered executor: leaves the three
                    outside-monitor URLs out, writes each declared empty, and still checks one
                    that is answered; every other answer is asked and checked as home does";

/// `spira-config init`: a fresh box's spira.toml from the operator's answers
/// (`spira_config::init`) — validated and used when one is already there, never overwritten.
fn cmd_init(args: &[String]) -> ExitCode {
    if args.first().is_some_and(|a| a == "-h" || a == "--help") {
        println!("{INIT_HELP}");
        return ExitCode::SUCCESS;
    }
    let (mut flags, rest) = match spira_config::init::split_flags(args, &[]) {
        Ok(x) => x,
        Err(e) => {
            eprintln!("spira-config init: {e}");
            return ExitCode::from(2);
        }
    };
    if !rest.is_empty() {
        eprintln!(
            "spira-config init: unexpected argument(s): {}",
            rest.join(" ")
        );
        return ExitCode::from(2);
    }
    let out = flags.remove("out").map(std::path::PathBuf::from);
    let answers = flags.remove("answers").map(std::path::PathBuf::from);
    let profile = match flags
        .remove("profile")
        .as_deref()
        .map(spira_config::init::Profile::parse)
    {
        None => spira_config::init::Profile::Home,
        Some(Ok(p)) => p,
        Some(Err(e)) => {
            eprintln!("spira-config init: {e}");
            return ExitCode::from(2);
        }
    };
    // Every other key's registered default comes from this release's own registry.
    let conf_d = match spira_config::resolve::locate_home_for_process() {
        Ok(h) => spira_config::resolve::default_conf_d(&h),
        Err(e) => {
            eprintln!("spira-config init: {e}");
            return ExitCode::FAILURE;
        }
    };
    match spira_config::init::ensure_from_cli(profile, out, answers.as_deref(), &flags, &conf_d) {
        Ok(spira_config::init::Outcome::Existing(p)) => {
            println!("spira-config init: using existing {}", p.display());
            ExitCode::SUCCESS
        }
        Ok(spira_config::init::Outcome::Written(p)) => {
            println!("spira-config init: wrote {}", p.display());
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("spira-config init: {e}");
            ExitCode::FAILURE
        }
    }
}

fn main() -> ExitCode {
    if spira_config::verbs::answered(spira_config::verbs::names(VERBS)) {
        return ExitCode::SUCCESS;
    }
    let args: Vec<String> = env::args().skip(1).collect();
    let endpoint =
        env_nonempty("SPIRA_METRICS_ENDPOINT").or_else(spira_config::process::metrics_endpoint);
    let op = args.first().map(String::as_str).unwrap_or("usage");
    spira_otel::metrics::process::begin(endpoint.as_deref(), "spira-config", op);
    let production = production_target(&args);
    let tee = production
        .as_ref()
        .and_then(|_| spira_config::resolve_alarm::StderrTee::start());
    let code = dispatch(&args);
    let error = tee.and_then(spira_config::resolve_alarm::StderrTee::finish);
    let failed = format!("{code:?}") != format!("{:?}", ExitCode::SUCCESS);
    if let (true, false, Some(file)) = (failed, KEY_NOT_SET.load(Ordering::Relaxed), production) {
        let caller = spira_config::resolve_alarm::caller_of_process();
        let process = spira_config::resolve_alarm::process_labels();
        let mut labels: Vec<(&str, &str)> = vec![
            ("file", &file),
            ("caller", &caller),
            ("error", error.as_deref().unwrap_or("")),
        ];
        labels.extend(process.iter().map(|(k, v)| (*k, v.as_str())));
        labels.push(("active_release", active_release_label(&file)));
        spira_otel::metrics::process::count("spira_config_resolve_failures", 1, &labels);
    }
    spira_otel::metrics::process::finish_exit(code)
}

/// The config file this run resolves when it is the installed production config.
fn production_target(args: &[String]) -> Option<String> {
    use spira_config::resolve_alarm as alarm;
    let spec = alarm::target(args, env::var(alarm::TOML_ENV).ok().as_deref())?;
    is_production_spec(&spec).then_some(spec)
}

fn is_production_spec(spec: &str) -> bool {
    use spira_config::resolve_alarm as alarm;
    alarm::unit_dir(
        env::var("XDG_CONFIG_HOME").ok().as_deref(),
        env::var("HOME").ok().as_deref(),
    )
    .is_some_and(|dir| alarm::is_production(spec, &alarm::production_tomls(&dir)))
}

/// The release `current` names under the releases directory the production config gives;
/// `None` when it cannot be read, and the caller's `SPIRA_RELEASE` stands for the active release.
fn current_release(file: &str) -> Option<PathBuf> {
    let doc = spira_config::load(Path::new(file)).ok()?;
    let releases = spira_config::get_path(&doc, "spira.releases").filter(|r| !r.is_empty())?;
    fs::read_link(Path::new(&releases).join("current"))
        .ok()
        .map(|t| {
            if t.is_absolute() {
                t
            } else {
                Path::new(&releases).join(t)
            }
        })
}

/// `false` only when `current` is readable and `SPIRA_HOME` belongs to another tree; anything
/// unknown stays `true`, so the alarm fails toward paging.
fn active_release_label(file: &str) -> &'static str {
    let home = RESOLVED_TREE
        .get()
        .cloned()
        .unwrap_or_else(spira_config::process::spira_home);
    let tree = if home.ends_with("spira") {
        home.parent().map(Path::to_path_buf).unwrap_or(home)
    } else {
        home
    };
    let (Some(active), Ok(tree)) = (current_release(file), fs::canonicalize(&tree)) else {
        return "true";
    };
    match fs::canonicalize(&active) {
        Ok(a) if a != tree => "false",
        _ => "true",
    }
}

/// The tree's `spira` directory, when `conf_d` is the `conf.d` of one.
fn tree_spira_dir(conf_d: &Path) -> Option<&Path> {
    conf_d
        .parent()
        .filter(|_| conf_d.ends_with("conf.d"))
        .filter(|d| d.ends_with("spira"))
}

/// The `spira` directory of the tree a resolve checked and resolved against.
static RESOLVED_TREE: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// A tree other than the active release resolving the production config reads it with that
/// tree's own config delta applied, as `release config-stage` prints it; a delta that does not
/// apply is that command's error, never the unstaged config.
fn staged_for_other_tree(file: &str, conf_d: &Path) -> Result<Option<String>, String> {
    let own = env_nonempty(spira_config::RELEASE_ENV);
    let Some(tree) = tree_spira_dir(conf_d).and_then(Path::parent) else {
        return Ok(None);
    };
    let same = |a: &Path, b: &Path| {
        a == b || matches!((fs::canonicalize(a), fs::canonicalize(b)), (Ok(x), Ok(y)) if x == y)
    };
    if !is_production_spec(file) {
        return Ok(None);
    }
    let Some(active) = current_release(file).or_else(|| own.clone().map(PathBuf::from)) else {
        return Ok(None);
    };
    if same(tree, &active) {
        return Ok(None);
    }
    let release =
        spira_config::release_env::resolve_tool("release", own.as_deref().or(active.to_str()))?;
    let out = spira_config::bounded::bounded(release)
        .args(["config-stage".as_ref(), tree.as_os_str()])
        .env(spira_config::process::TOML_ENV, file)
        .output()
        .map_err(|e| format!("release config-stage: {e}"))?;
    if !out.status.success() {
        let said = String::from_utf8_lossy(&out.stderr);
        return Err(match said.trim().lines().next() {
            Some(line) => line.to_string(),
            None => format!("release config-stage {}", how_it_ended(out.status.code())),
        });
    }
    Ok(Some(
        String::from_utf8_lossy(&out.stdout).trim().to_string(),
    ))
}

fn how_it_ended(code: Option<i32>) -> String {
    spira_config::bounded::how_it_ended(code, spira_config::bounded::CALL_TIMEOUT_SECS)
}

type Verb = fn(&[String]) -> ExitCode;

const VERBS: &[(&str, Verb)] = &[
    ("validate", |args| {
        cmd_validate(args.get(1).map(String::as_str))
    }),
    ("get", |args| {
        if args.get(1).map(String::as_str) == Some("--running") {
            match args.get(2) {
                Some(key) => cmd_get_running(key),
                None => {
                    eprintln!("usage: spira-config get --running <KEY>");
                    ExitCode::FAILURE
                }
            }
        } else {
            match args.get(1) {
                Some(path) => cmd_get(path, args.get(2).map(String::as_str)),
                None => {
                    eprintln!("usage: spira-config get <path> [file]");
                    ExitCode::FAILURE
                }
            }
        }
    }),
    ("container-backend", |args| {
        cmd_container_backend(args.get(1).map(String::as_str))
    }),
    ("export", |args| {
        if args.get(1).map(String::as_str) == Some("--sh") {
            cmd_export_sh(args.get(2).map(String::as_str))
        } else {
            eprintln!("usage: spira-config export --sh [file]");
            ExitCode::FAILURE
        }
    }),
    ("resolve", |args| {
        let all = match args.get(1).map(String::as_str) {
            Some("--sh") => false,
            Some("--sh-all") => true,
            _ => {
                eprintln!("usage: spira-config resolve --sh|--sh-all [--conf-d DIR] [file]");
                return ExitCode::FAILURE;
            }
        };
        let mut conf_d: Option<String> = None;
        let mut file: Option<String> = None;
        let mut i = 2;
        while i < args.len() {
            match args[i].as_str() {
                "--conf-d" => {
                    conf_d = args.get(i + 1).cloned();
                    if conf_d.is_none() {
                        eprintln!(
                            "usage: spira-config resolve --sh|--sh-all [--conf-d DIR] [file]"
                        );
                        return ExitCode::FAILURE;
                    }
                    i += 2;
                }
                other => {
                    file = Some(other.to_string());
                    i += 1;
                }
            }
        }
        cmd_resolve_sh(all, file.as_deref(), conf_d.as_deref())
    }),
    ("env-bootstrap", |args| {
        if args.get(1).map(String::as_str) == Some("--sh") {
            cmd_env_bootstrap_sh()
        } else {
            eprintln!("usage: spira-config env-bootstrap --sh");
            ExitCode::FAILURE
        }
    }),
    ("repo", |args| cmd_repo(&args[1..])),
    ("outside", |args| cmd_outside(&args[1..])),
    ("retire", |args| cmd_retire(&args[1..])),
    ("set", |args| match split_flags(&args[1..]) {
        Ok((flags, [path, value, file])) => tell_scheduler(
            cmd_set(&flags, path, value, file),
            flags.release.is_none(),
            path,
        ),
        Ok(_) => {
            eprintln!("usage: spira-config set [--release <dir>] [--by operator|install|program] <dotted.path> <value> <file>");
            ExitCode::FAILURE
        }
        Err(e) => {
            eprintln!("spira-config set: {e}");
            ExitCode::FAILURE
        }
    }),
    ("unset", |args| match split_flags(&args[1..]) {
        Ok((flags, [path, file])) => {
            tell_scheduler(cmd_unset(&flags, path, file), flags.release.is_none(), path)
        }
        Ok(_) => {
            eprintln!("usage: spira-config unset [--release <dir>] [--by operator|install|program] <dotted.path> <file>");
            ExitCode::FAILURE
        }
        Err(e) => {
            eprintln!("spira-config unset: {e}");
            ExitCode::FAILURE
        }
    }),
    ("writer", |args| match &args[1..] {
        [what] => cmd_writer(what, None),
        [what, file] => cmd_writer(what, Some(file)),
        _ => {
            eprintln!("usage: spira-config writer <dotted.path>|--all [file]");
            ExitCode::FAILURE
        }
    }),
    ("unmarked", |args| match &args[1..] {
        [] => cmd_unmarked(),
        _ => {
            eprintln!("usage: spira-config unmarked");
            ExitCode::FAILURE
        }
    }),
    ("mark", |args| {
        let ([path, _], Some(ruling)) = (&args[1..], args.get(2).and_then(|w| Ruling::parse(w)))
        else {
            eprintln!("usage: spira-config mark <dotted.path> mine|stale");
            return ExitCode::FAILURE;
        };
        let code = cmd_mark(path, ruling);
        // Only a stale ruling changes a value a scheduler may hold.
        match ruling {
            Ruling::Stale => tell_scheduler(code, true, path),
            Ruling::Mine => code,
        }
    }),
    ("link-model-bin", |args| match args.get(1) {
        Some(release) => cmd_link_model_bin(release),
        None => {
            eprintln!("usage: spira-config link-model-bin <release>");
            ExitCode::FAILURE
        }
    }),
    ("registry-index", |args| match args.get(1) {
        Some(home) => cmd_registry_index(home),
        None => {
            eprintln!("usage: spira-config registry-index <home>");
            ExitCode::FAILURE
        }
    }),
    ("init", |args| cmd_init(&args[1..])),
    ("schema", |_| cmd_schema()),
    ("rune", |args| cmd_rune(&args[1..])),
    ("unit", |args| cmd_unit(&args[1..])),
    ("deps", |args| cmd_deps(&args[1..])),
    ("local-pass", |args| cmd_local_pass(&args[1..])),
];

/// A change made from shell, through the door (`spira_config::outside`). Exits as the program
/// did; 124 when it was killed at its limit.
fn cmd_outside(args: &[String]) -> ExitCode {
    let (asked, rest) = match args {
        [flag, secs, rest @ ..] if flag == "--within" => {
            (spira_config::outside::limit_named(secs), rest)
        }
        rest => (spira_config::outside::LIMIT, rest),
    };
    let Some((program, args)) = rest.split_first() else {
        eprintln!("usage: spira-config outside [--within SECS] <program> [args...]");
        return ExitCode::from(2);
    };
    let status = spira_config::outside::change_within(program, asked)
        .args(args)
        .status();
    match status {
        Ok(s) => ExitCode::from(s.code().and_then(|c| u8::try_from(c).ok()).unwrap_or(1)),
        Err(e) => {
            eprintln!("spira-config outside: {program}: {e}");
            ExitCode::FAILURE
        }
    }
}

fn route(verb: &str) -> Option<fn(&[String]) -> ExitCode> {
    spira_config::verbs::find(VERBS, verb).copied()
}

fn dispatch(args: &[String]) -> ExitCode {
    match args.first().and_then(|v| route(v)) {
        Some(serve) => serve(args),
        None => {
            eprintln!(
                "usage: spira-config <validate|get|export|resolve|env-bootstrap|\n\
                 \x20       set|unset|writer|unmarked|mark|schema|rune|unit|deps|repo|outside> ...\n\
                 \n\
                 \x20 init [--profile home|worker] [--out F] [--answers F] [--<key> VALUE]...\n\
                 \x20 validate [file]\n\
                 \x20 get <dotted.path> [file]\n\
                 \x20 export --sh [file]\n\
                 \x20 resolve --sh|--sh-all [--conf-d DIR] [file]\n\
                 \x20 env-bootstrap --sh\n\
                 \x20 set [--release DIR] [--by operator|install|program] <dotted.path> <value> <file>\n\
                 \x20 unset [--release DIR] [--by operator|install|program] <dotted.path> <file>\n\
                 \x20 writer <dotted.path>|--all [file]\n\
                 \x20 unmarked\n\
                 \x20 mark <dotted.path> mine|stale\n\
                 \x20 link-model-bin <release>\n\
                 \x20 registry-index <home>\n\
                 \x20 outside [--within SECS] <program> [args...]\n\
                 \x20 schema\n\
                 \x20 rune <names|get|roster|task|lane|partitions|taking|for-labels|model> ...\n\
                 \x20 unit <base> [service|timer]\n\
                 \x20 deps <list [tier]|tier <bin>|purpose <bin>|absent <bin>|require <bin>...>\n\
                 \x20 repo <field|names|all|home-repo|root|land|land-queued|gate|format|base|\n\
                 \x20      name-at|same|containment-check> ..."
            );
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod contract_tests {
    use super::contract_hint;

    #[test_id(t2jnedn)]
    #[test]
    fn a_clause_not_met_prints_the_scaffold_hint_and_all_met_prints_none() {
        let red = "met landing: ok\nnot met deploy: no deploy.toml\n";
        assert_eq!(contract_hint("probe", red).unwrap(), "bring it in line: file a bead for probe that runs repo-contract scaffold with `bead.sh file ... --contract-fix`");
        assert_eq!(contract_hint("probe", "met deploy: x\n"), None);
        assert_eq!(contract_hint("probe", ""), None);
    }
}

#[cfg(test)]
mod tests {
    #[test_id(t5p0zsa)]
    #[test]
    fn the_verbs_stated_are_the_verbs_dispatch_accepts() {
        for v in spira_config::verbs::names(crate::VERBS) {
            assert!(crate::route(v).is_some(), "{v}");
        }
        assert_eq!(
            format!("{:?}", crate::dispatch(&["no-such-verb".to_string()])),
            format!("{:?}", ExitCode::FAILURE)
        );
    }

    #[test_id(t4aauaw)]
    #[test]
    fn outside_exits_as_the_program_did_and_124_at_the_limit() {
        let run = |a: &[&str]| {
            let args: Vec<String> = a.iter().map(|s| s.to_string()).collect();
            format!("{:?}", crate::cmd_outside(&args))
        };
        let exit = |n: u8| format!("{:?}", ExitCode::from(n));
        assert_eq!(run(&["--within", "0.2", "sleep", "30"]), exit(124));
        assert_eq!(run(&["false"]), exit(1));
        assert_eq!(run(&[]), exit(2));
    }

    use super::exit_for_told;
    use std::process::ExitCode;

    #[test_id(tuk5osa)]
    #[test]
    fn a_piece_that_could_not_be_told_is_not_printed_as_missing() {
        let line = |ok, untold| {
            crate::piece_line(
                "r",
                &spira_config::repo_admin::Piece {
                    name: "gate",
                    detail: "why".into(),
                    ok,
                    untold,
                },
            )
        };
        assert_eq!(line(true, false), "ok   r: gate: why");
        assert_eq!(line(false, false), "FAIL r: gate: why");
        assert_eq!(line(false, true), "cannot tell r: gate: why");
    }

    #[test_id(tc5oufl)]
    #[test]
    fn a_stage_that_printed_nothing_is_named_by_how_it_ended() {
        let said = |c| crate::how_it_ended(Some(c));
        assert_eq!(said(124), "was killed at its 5s deadline");
        assert_eq!(said(137), "was killed by signal 9");
        assert_eq!(said(3), "exited 3 with no message");
        assert!(said(127).contains("not found"));
        assert!(crate::how_it_ended(None).contains("no exit status"));
    }

    #[test_id(tpm8ifr)]
    #[test]
    fn only_a_connected_but_silent_scheduler_exits_non_zero() {
        assert_eq!(
            format!("{:?}", exit_for_told(false)),
            format!("{:?}", ExitCode::FAILURE)
        );
        assert_eq!(
            format!("{:?}", exit_for_told(true)),
            format!("{:?}", ExitCode::SUCCESS)
        );
    }
}
