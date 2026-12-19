//! `dwarf [--home DIR] <rune> [--dry-run]` — DESIGN.md §2.1.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;
use std::collections::BTreeMap;
use std::io::Read;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use dwarf::bd::BdCli;
use dwarf::conf::{self, Conf, Rune};
use dwarf::fence::{self, Verdict};
use dwarf::ledger::Ledger;
use dwarf::ports::{Env, RealExec, RealGit};
use dwarf::run::{Deps, Mode, Run, State};
use dwarf::seam::{self, BashSeam};
use dwarf::session::{self, RealLauncher, Stop};
use dwarf::util::{self, Sink, StdSink};

fn fatal(msg: &str) -> ! {
    StdSink.err(&util::log_line(util::now_epoch(), &format!("FATAL {msg}")));
    std::process::exit(1)
}

type Subcommand = fn(&[String]) -> i32;

/// Answered before the metrics begin, so it has no row below.
const PIN_EXEC: &str = "pin-exec";
/// Parsed with the rune modes ([`parse`]), so it has no row below.
const DIRECT: &str = "direct";

/// The subcommands that take no rune; each is handed the words after its own.
const SUBCOMMANDS: &[(&str, Subcommand)] = &[
    // `dwarf dwarf-named <pidfile>` (wave 4.23, sp-0ffox): lib.sh's own one-line shim target
    // for `dwarf_named` — the only caller left after dwarf_name_take's in-process switch is
    // cockpit-collect, across the crate boundary, so this stays a real subcommand rather
    // than an in-process call. Stateless: no --home/conf resolution needed.
    ("dwarf-named", run_dwarf_named),
    ("fast-tier", run_fast_tier),
    ("search-fence", run_search_fence),
    ("tools-fence", run_tools_fence),
    ("bash-stdin", |_| run_bash_stdin()),
    ("stop", run_stop),
    ("capacity", run_capacity),
    ("transcript", run_transcript),
    ("convert-logs", run_convert_logs),
    ("ship-files", run_ship_files),
    ("ship-pass", run_ship_pass),
    ("lake-classes", run_lake_classes),
];

enum Route {
    PinExec,
    Direct,
    Sub(Subcommand),
    Rune,
}

/// What a first word asks for, for [`main`] and [`parse`] alike.
fn route(first: Option<&str>) -> Route {
    match first {
        Some(PIN_EXEC) => Route::PinExec,
        Some(DIRECT) => Route::Direct,
        first => first
            .and_then(|v| spira_config::verbs::find(SUBCOMMANDS, v))
            .map_or(Route::Rune, |serve| Route::Sub(*serve)),
    }
}

/// Every top-level verb `dwarf` dispatches; a rune is not one.
fn verbs() -> impl Iterator<Item = &'static str> {
    [PIN_EXEC, DIRECT]
        .into_iter()
        .chain(spira_config::verbs::names(SUBCOMMANDS))
}

fn run_dwarf_named(args: &[String]) -> i32 {
    let Some(pf) = args.first() else {
        fatal("usage: dwarf dwarf-named <pidfile>");
    };
    print!("{}", dwarf::naming::dwarf_named(Path::new(pf)));
    0
}

/// Parsed argv, or the usage error.
pub struct Cli {
    pub home: Option<String>,
    pub rune: String,
    pub mode: Mode,
    /// `--escape`: direct-call this rune, bypassing pool and lane checks (replaces
    /// `spira/escape.sh`, sp-zpaq0). Every other field is ignored in this mode except
    /// `home` and `rune`.
    pub escape: bool,
    /// `--dry-run` after `--escape <rune>`: passed through to the called dwarf, not a
    /// dry run of the escape decision itself.
    pub escape_dry_run: bool,
    /// `direct <rune> <bead> --by --reason`: start a dwarf onto a named bead (direct.rs).
    pub direct: Option<dwarf::direct::Request>,
}

pub fn parse(args: &[String]) -> Result<Cli, String> {
    let usage = "usage: dwarf <rune> [--dry-run]".to_string();
    let mut a: Vec<String> = args.to_vec();
    let mut home = None;
    if a.first().map(|s| s.as_str()) == Some("--home") {
        if a.len() < 2 {
            return Err(usage);
        }
        home = Some(a[1].clone());
        a.drain(..2);
    }
    if a.first().map(|s| s.as_str()) == Some("--escape") {
        let escape_usage = "usage: dwarf --escape <rune> [--dry-run]".to_string();
        let rune = a
            .get(1)
            .cloned()
            .filter(|f| !f.is_empty())
            .ok_or(escape_usage)?;
        let escape_dry_run = a.get(2).map(|s| s.as_str()) == Some("--dry-run");
        return Ok(Cli {
            home,
            rune,
            mode: Mode::Claim,
            escape: true,
            escape_dry_run,
            direct: None,
        });
    }
    if matches!(route(a.first().map(String::as_str)), Route::Direct) {
        let req = dwarf::direct::parse_request(&a[1..])?;
        return Ok(Cli {
            home,
            rune: req.rune.clone(),
            mode: Mode::Claim,
            escape: false,
            escape_dry_run: false,
            direct: Some(req),
        });
    }
    let rune = a
        .first()
        .cloned()
        .filter(|f| !f.is_empty())
        .ok_or_else(|| usage.clone())?;
    let mut mode = Mode::Claim;
    match a.get(1).map(|s| s.as_str()) {
        Some("--directed") => mode = Mode::Directed(dwarf::direct::parse_directed(&a[1..])?),
        Some("--dry-run") => mode = Mode::DryRun,
        _ => {}
    }
    Ok(Cli {
        home,
        rune,
        mode,
        escape: false,
        escape_dry_run: false,
        direct: None,
    })
}

/// `dwarf capacity <verb> ...` (wave 4.26): no rune, so this resolves config without the
/// bash seam round trip at all — `merge_resolved_config` already runs entirely in-process
/// (`spira_config::resolve::resolve_for_process`); the bash seam exists only to source a
/// rune file and lib.sh's own derived values, neither of which this subcommand needs.
fn run_stop(args: &[String]) -> i32 {
    let original: BTreeMap<String, String> = std::env::vars().collect();
    let home =
        conf::resolve_home(None, &original).unwrap_or_else(|e| fatal(&format!("dwarf: {e}")));
    let mut snap = seam::Snapshot::default();
    if let Err(e) = conf::merge_resolved_config(&mut snap, &home, &original) {
        fatal(&format!("config resolution: {e}"));
    }
    let conf = Conf::new(&snap, &home);
    dwarf::stop::run(&conf.run, args, util::now_epoch())
}

/// Run directory and trace mark as `cockpit-collect` resolves them.
fn run_transcript(args: &[String]) -> i32 {
    let host = || {
        Ok(dwarf::transcript::Host {
            run: spira_config::process::run_dir()?,
            mark: spira_config::process::cfg("SPIRA_TRACE_MARK")
                .ok()
                .filter(|v| !v.is_empty())
                .unwrap_or_else(|| conf::DEFAULT_TRACE_MARK.to_string()),
            prefix: spira_config::process::cfg("SPIRA_ID_PREFIX")?,
        })
    };
    dwarf::transcript::run(args, host, &mut std::io::stdout(), &mut std::io::stderr())
}

fn run_lake_classes(args: &[String]) -> i32 {
    dwarf::lake_classes::run(args, &mut std::io::stdout(), &mut std::io::stderr())
}

fn run_convert_logs(args: &[String]) -> i32 {
    let host = || {
        Ok(dwarf::convert_logs::Host {
            run: spira_config::process::run_dir()?,
            mark: spira_config::process::cfg("SPIRA_TRACE_MARK")
                .ok()
                .filter(|v| !v.is_empty())
                .unwrap_or_else(|| conf::DEFAULT_TRACE_MARK.to_string()),
            prefix: spira_config::process::cfg("SPIRA_ID_PREFIX")?,
        })
    };
    dwarf::convert_logs::run(args, host, &mut std::io::stdout(), &mut std::io::stderr())
}

fn run_ship_files(args: &[String]) -> i32 {
    let host = || {
        Ok(dwarf::ship_files::Host {
            run: spira_config::process::run_dir()?,
            mark: spira_config::process::cfg("SPIRA_TRACE_MARK")
                .ok()
                .filter(|v| !v.is_empty())
                .unwrap_or_else(|| conf::DEFAULT_TRACE_MARK.to_string()),
            prefix: spira_config::process::cfg("SPIRA_ID_PREFIX")?,
        })
    };
    dwarf::ship_files::run(args, host, &mut std::io::stdout(), &mut std::io::stderr())
}

fn run_ship_pass(_args: &[String]) -> i32 {
    use state_store_sqlite::durability::put::{Dest, S3Creds, Uploader};
    let host = || -> Result<dwarf::ship_pass::Host, String> {
        let url = spira_config::process::cfg("SPIRA_LAKE_URL")?;
        let dest = Dest::parse(&url).map_err(|e| format!("SPIRA_LAKE_URL: {e}"))?;
        let creds = match dest {
            Dest::File(_) => None,
            Dest::S3 { .. } => {
                let region = spira_config::process::cfg("SPIRA_LAKE_REGION")?;
                let file = spira_config::process::cfg("SPIRA_LAKE_KEY_FILE")?;
                let text = std::fs::read_to_string(&file)
                    .map_err(|e| format!("SPIRA_LAKE_KEY_FILE {file}: {e}"))?;
                let line_of = |k: &str| {
                    text.lines()
                        .find_map(|l| l.trim().strip_prefix(k)?.strip_prefix('='))
                        .map(|v| v.trim().to_string())
                };
                Some(S3Creds::from_vars(|k| match k {
                    "AWS_REGION" => Some(region.clone()),
                    k => line_of(k),
                })?)
            }
        };
        Ok(dwarf::ship_pass::Host {
            run: spira_config::process::run_dir()?,
            mark: spira_config::process::cfg("SPIRA_TRACE_MARK")
                .ok()
                .filter(|v| !v.is_empty())
                .unwrap_or_else(|| conf::DEFAULT_TRACE_MARK.to_string()),
            prefix: spira_config::process::cfg("SPIRA_ID_PREFIX")?,
            old_per_pass: conf::LAKE_OLD_BATCH,
            home_repo: spira_config::process::cfg("SPIRA_HOME_REPO")?,
            size: Box::new(lake_object_size),
            uploader: Uploader {
                dest,
                creds,
                // batch-job: one object's upload, not a round trip
                deadline: std::time::Duration::from_secs(3_600),
            },
        })
    };
    if spira_config::process::cfg("SPIRA_LAKE_URL").is_ok_and(|u| u.is_empty()) {
        return 0;
    }
    let host = match host() {
        Ok(h) => h,
        Err(e) => {
            eprintln!("dwarf ship-pass: {e}");
            return 1;
        }
    };
    dwarf::ship_pass::run(&host, &lake_jobs, &mut std::io::stderr())
}

/// The lifecycle rows and the content of `ids`, each read once for all of them.
fn lake_jobs(
    ids: &[String],
) -> Result<std::collections::BTreeMap<String, dwarf::ship_pass::Job>, String> {
    let ids = ids.join(",");
    let rows = lc_text(&["list", "--ids", &ids])? // BDQ_READ_CONSIDERED="the spira-lc lifecycle door, not a bd read"
        .ok_or("spira-lc list --ids: no answer")?;
    let content = lc_text(&[
        "content", "list", "--all", "--limit", "0", "--json", "--id", &ids,
    ])?
    .ok_or("spira-lc content list: no answer")?;
    let rows: Vec<serde_json::Value> = serde_json::from_str(rows.trim())
        .map_err(|e| format!("spira-lc list --ids: not JSON: {e}"))?;
    let items: Vec<serde_json::Value> = serde_json::from_str(content.trim())
        .map_err(|e| format!("spira-lc content list: not JSON: {e}"))?;
    let mut by_id: std::collections::HashMap<String, String> = items
        .into_iter()
        .filter_map(|i| Some((i["id"].as_str()?.to_string(), format!("[{i}]"))))
        .collect();
    Ok(rows
        .into_iter()
        .filter_map(|r| {
            let id = r["bead_id"].as_str()?.to_string();
            let show = serde_json::json!({"bead": r, "delivery": null}).to_string();
            let content = by_id.remove(&id);
            Some((id, dwarf::ship_pass::Job { show, content }))
        })
        .collect())
}

fn lake_object_size(key: &str) -> Result<Option<u64>, String> {
    use state_store_sqlite::durability::put::{Dest, Reader, S3Creds, Uploader};
    let url = spira_config::process::cfg("SPIRA_LAKE_READ_URL")?;
    let dest = Dest::parse(&url).map_err(|e| format!("SPIRA_LAKE_READ_URL: {e}"))?;
    let creds = match dest {
        Dest::File(_) => None,
        Dest::S3 { .. } => {
            let region = spira_config::process::cfg("SPIRA_LAKE_READ_REGION")?;
            let file = spira_config::process::cfg("SPIRA_LAKE_READ_KEY_FILE")?;
            let text = std::fs::read_to_string(&file)
                .map_err(|e| format!("SPIRA_LAKE_READ_KEY_FILE {file}: {e}"))?;
            let line_of = |k: &str| {
                text.lines()
                    .find_map(|l| l.trim().strip_prefix(k)?.strip_prefix('='))
                    .map(|v| v.trim().to_string())
            };
            Some(S3Creds::from_vars(|k| match k {
                "AWS_REGION" => Some(region.clone()),
                k => line_of(k),
            })?)
        }
    };
    Reader(Uploader {
        dest,
        creds,
        deadline: std::time::Duration::from_secs(60),
    })
    .size(key)
}

fn lc_text(args: &[&str]) -> Result<Option<String>, String> {
    let lc = spira_config::release_env::tool("spira-lc")?;
    let o = std::process::Command::new(lc)
        .args(args)
        .output()
        .map_err(|e| format!("spira-lc {}: {e}", args[0]))?;
    match o.status.code() {
        Some(0) => Ok(Some(String::from_utf8_lossy(&o.stdout).into_owned())),
        Some(1) => Ok(None),
        c => Err(format!("spira-lc {} exited {c:?}", args[0])),
    }
}

fn run_capacity(args: &[String]) -> i32 {
    let original: BTreeMap<String, String> = std::env::vars().collect();
    // The lifecycle machine is the only mode (sp-v62vn): a retired switch saying off is
    // refused here, by name, before anything runs; one saying on is a deprecation warning.
    match spira_config::check_lifecycle_switch_env(
        original
            .get(spira_config::LIFECYCLE_ENFORCE_ENV)
            .map(String::as_str),
    ) {
        Ok(Some(w)) => eprintln!("dwarf: {w}"),
        Ok(None) => {}
        Err(e) => fatal(&format!("dwarf: {e}")),
    }
    let home =
        conf::resolve_home(None, &original).unwrap_or_else(|e| fatal(&format!("dwarf: {e}")));
    let mut snap = seam::Snapshot::default();
    if let Err(e) = conf::merge_resolved_config(&mut snap, &home, &original) {
        fatal(&format!("config resolution: {e}"));
    }
    conf::merge_capacity_env(&mut snap, &original);
    let conf = Conf::new(&snap, &home);
    let env = Env::new(original.clone(), snap.env.clone());
    let exec = RealExec {
        env: &env,
        timeout: None,
    };
    dwarf::capacity_cli::run(&conf, &exec, util::now_epoch(), args)
}

/// `dwarf fast-tier <repo> <work> <branch> <base>`: the handoff's fast tier (`fast_tier::red`)
/// against a checkout, with an absent tool or a tree without the fence refused rather than
/// skipped. Exit 0 green, 1 red (the text on stdout), 2 usage, 3 a tool failure that judges nothing.
fn run_fast_tier(args: &[String]) -> i32 {
    let [repo, work, branch, base] = args else {
        eprintln!("usage: dwarf fast-tier <repo> <work> <branch> <base>");
        return 2;
    };
    let original: BTreeMap<String, String> = std::env::vars().collect();
    let env = Env::new(original.clone(), original);
    let (git, exec) = (
        RealGit { env: &env },
        RealExec {
            env: &env,
            timeout: None,
        },
    );
    match dwarf::fast_tier::red(
        &git,
        &exec,
        Path::new(repo),
        Path::new(work),
        branch,
        base,
        branch.strip_prefix("spira/").unwrap_or_default(),
        true,
    ) {
        Some(red) => {
            println!("{}", red.text);
            if red.harness {
                3
            } else {
                1
            }
        }
        None => {
            println!("fast tier green: {branch} against {base}");
            0
        }
    }
}

/// The value of `--name` among a fence's arguments.
fn flag(args: &[String], name: &str) -> Option<String> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .cloned()
}

/// `dwarf search-fence [--run <dir> --worktree <dir>]`: a PreToolUse hook (fence.rs).
fn run_search_fence(args: &[String]) -> i32 {
    fence::run("search-fence", args, |read| {
        let call = match read {
            Ok(c) => c,
            Err(why) => return Verdict::Unread(why),
        };
        let search = flag(args, "--run").zip(flag(args, "--worktree"));
        let search = search.as_ref().map(|(r, w)| (Path::new(r), Path::new(w)));
        let overridden = std::env::var_os(dwarf::restrict::FENCE_OVERRIDE).is_some();
        let home = std::env::var("HOME").unwrap_or_default();
        dwarf::search_fence::judge(&call, search, &home, overridden)
    })
}

/// `dwarf tools-fence --allow <rules> --deny <rules> [--worktree <dir>]`: a PreToolUse hook
/// (fence.rs).
fn run_tools_fence(args: &[String]) -> i32 {
    fence::run("tools-fence", args, |read| {
        let call = match read {
            Ok(c) => c,
            Err(why) => return Verdict::Unread(why),
        };
        let (Some(allow), Some(deny)) = (flag(args, "--allow"), flag(args, "--deny")) else {
            return Verdict::Unread("a tools fence with no rules to judge by".into());
        };
        let worktree = flag(args, "--worktree");
        let home = std::env::var("HOME").unwrap_or_default();
        dwarf::tools_fence::judge(
            &call,
            &allow,
            &deny,
            worktree.as_deref().map(Path::new),
            &home,
        )
    })
}

/// `dwarf bash-stdin`: the PreToolUse hook reading the payload on stdin; a rewrite is the JSON on
/// stdout, anything else prints nothing. Always exit 0.
fn run_bash_stdin() -> i32 {
    let mut raw = String::new();
    let _ = std::io::stdin().read_to_string(&mut raw);
    if let Some(out) = dwarf::bash_stdin::hook_output(&raw) {
        println!("{out}");
    }
    0
}

/// `dwarf --bound-run <ms> <command>`: the session's shell prefix.
fn run_bound(args: &[String]) -> i32 {
    let [ms, command] = args else {
        fatal("usage: dwarf --bound-run <silence-ms> <command>");
    };
    let Ok(ms) = ms.parse() else {
        fatal("dwarf --bound-run: the silence bound is not a number of milliseconds");
    };
    dwarf::bound::run(std::time::Duration::from_millis(ms), command)
}

fn main() {
    if let Some(code) = dwarf::boxed_init::dispatch() {
        std::process::exit(code)
    }
    if std::env::args().nth(1).as_deref() == Some(dwarf::bound::FLAG) {
        let args: Vec<String> = std::env::args().skip(2).collect();
        std::process::exit(run_bound(&args));
    }
    if spira_config::verbs::answered(verbs()) {
        return;
    }
    if matches!(route(std::env::args().nth(1).as_deref()), Route::PinExec) {
        let args: Vec<String> = std::env::args().skip(2).collect();
        let Some((release, cmd)) = args.split_first() else {
            fatal("usage: dwarf pin-exec <release> <command> [args…]")
        };
        fatal(&format!(
            "dwarf pin-exec: {}",
            spira_config::pin::exec_pinned(Path::new(release), cmd)
        ));
    }
    let _run = (std::env::args().nth(1).as_deref() != Some("ship-files"))
        .then(|| spira_store::askers::begin("dwarf", true))
        .flatten();
    spira_otel::metrics::process::begin_with("dwarf", || {
        spira_config::process::cfg("SPIRA_METRICS_ENDPOINT").ok()
    });
    let t0 = util::now_epoch();
    spira_otel::metrics::process::operation(&operation_of(
        &std::env::args().skip(1).collect::<Vec<_>>(),
    ));
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Route::Sub(serve) = route(args.first().map(String::as_str)) {
        let code = serve(&args[1..]);
        spira_otel::metrics::process::finish(code);
        std::process::exit(code)
    }
    let cli = match parse(&args) {
        Ok(c) => c,
        Err(u) => fatal(&u),
    };
    // THE LAUNCHER SETS PATH (sp-31gtu): the dwarf's launcher (the call's systemd-run) hands it a PATH set outright from SPIRA_RELEASE, and the dwarf carries it to
    // the session and its subagents unchanged — it never rebuilds or appends to it.
    let original: BTreeMap<String, String> = std::env::vars().collect();
    let home = conf::resolve_home(cli.home.as_deref(), &original)
        .unwrap_or_else(|e| fatal(&format!("dwarf: {e}")));
    let rune_file = home.join("runes").join(format!("{}.rune", cli.rune));
    if !rune_file.is_file() {
        fatal(&format!("no such rune: {}", rune_file.display()));
    }
    if let Err(e) = dwarf::rune_keys::check(&rune_file, &home) {
        fatal(&e);
    }
    let own_unit = original
        .get("DWARF_OWN_UNIT")
        .cloned()
        .unwrap_or_else(own_unit_from_cgroup);

    // conf.sh's resolution, once, through the seam.
    let seam_path = spira_config::release_env::child_path_env_for_process()
        .unwrap_or_else(|e| fatal(&format!("dwarf: {e}")));
    let boot_env = Env::new(original.clone(), BTreeMap::new()).with_seam_path(seam_path.clone());
    let boot = BashSeam {
        lib: home.join("lib.sh"),
        rune_file: rune_file.clone(),
        rune: cli.rune.clone(),
        env: &boot_env,
    };
    let vars: Vec<String> = seam::SNAPSHOT_VARS.iter().map(|s| s.to_string()).collect();
    let raw = dwarf::ports::Seam::call(&boot, "_dwarf_snapshot", &vars);
    let mut snap = match seam::parse_snapshot(&raw.stdout) {
        Ok(s) => s,
        Err(e) => fatal(&format!(
            "{}: {e}: {}",
            cli.rune,
            raw.stderr.lines().next().unwrap_or("")
        )),
    };
    if let Err(e) = conf::merge_resolved_config(&mut snap, &home, &original) {
        fatal(&format!("{}: config resolution: {e}", cli.rune));
    }
    conf::merge_capacity_env(&mut snap, &original);
    let env = Env::new(original.clone(), snap.env.clone()).with_seam_path(seam_path);
    let conf = Conf::new(&snap, &home);
    let rune = Rune::from_vars(&cli.rune, &snap.vars);
    let claim_bin = spira_config::release_env::tool("spira-claim")
        .unwrap_or_else(|e| fatal(&format!("dwarf: {e}")));

    let seam = BashSeam {
        lib: home.join("lib.sh"),
        rune_file: rune_file.clone(),
        rune: cli.rune.clone(),
        env: &env,
    };

    if cli.escape {
        // The capacity check is in-process (`capacity::check_and_probe`) so the probe fires
        // from exactly one place no matter which of this binary's entry points asks.
        let exec = RealExec {
            env: &env,
            timeout: None,
        };
        let sink = StdSink;
        let call_bin = original
            .get("SPIRA_CALL")
            .cloned()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "systemd-run".to_string());
        let call_argv = dwarf::escape::call_argv(&home, &cli.rune, None)
            .unwrap_or_else(|e| fatal(&format!("dwarf: {e}")));
        let rc = dwarf::escape::run(
            &seam,
            &exec,
            &env,
            &sink,
            &conf,
            &call_bin,
            &call_argv,
            &home,
            &cli.rune,
            cli.escape_dry_run,
            util::now_epoch(),
        );
        {
            let code = rc;
            spira_otel::metrics::process::finish(code);
            std::process::exit(code)
        };
    }
    if let Some(req) = &cli.direct {
        let exec = RealExec {
            env: &env,
            timeout: None,
        };
        let out_path = dwarf::direct::output_path(&conf.run, &req.bead);
        if let Some(dir) = out_path.parent() {
            std::fs::create_dir_all(dir)
                .unwrap_or_else(|e| fatal(&format!("dwarf: {}: {e}", dir.display())));
        }
        let call_argv = dwarf::escape::call_argv(&home, &req.rune, Some(out_path.clone()))
            .unwrap_or_else(|e| fatal(&format!("dwarf: {e}")));
        let path = env.child().get("PATH").cloned().unwrap_or_default();
        let dwarf_path = dwarf::escape::find_on_path(&path, "dwarf", dwarf::escape::is_executable);
        let call_bin = original
            .get("SPIRA_CALL")
            .cloned()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "systemd-run".to_string());
        let rc = dwarf::direct::run(
            &exec,
            &StdSink,
            &|d| std::thread::sleep(d),
            &conf.run,
            req,
            &home,
            dwarf_path.as_deref(),
            &call_bin,
            &call_argv,
            util::now_epoch(),
        );
        {
            let code = rc;
            spira_otel::metrics::process::finish(code);
            std::process::exit(code)
        };
    }
    let bd = BdCli {
        // Not a registered config key — `Conf::or`, not the strict `Conf::s`.
        fixture: Some(conf.or("SPIRA_BDJSON_FIXTURE", "")).filter(|s| !s.is_empty()),
        env: &env,
        lc: spira_store::lc_call::LcClient::configured()
            .unwrap_or_else(|e| fatal(&format!("dwarf: {e}"))),
    };
    let git = RealGit { env: &env };
    let exec = RealExec {
        env: &env,
        timeout: None,
    };
    let sink = StdSink;
    let stop = Arc::new(Stop::default());
    session::watch_signals(Arc::clone(&stop));
    let clock = util::now_epoch;
    let dry = cli.mode == Mode::DryRun;
    let mut run = Run {
        bus: Default::default(),
        d: Deps {
            bd: &bd,
            seam: &seam,
            git: &git,
            exec: &exec,
            launcher: &RealLauncher,
            sink: &sink,
            env: &env,
            clock: &clock,
            sleep: &|d| std::thread::sleep(d),
        },
        ledger: Ledger {
            path: conf.ledger(),
            dry,
        },
        conf,
        rune,
        snap,
        mode: cli.mode,
        pid: std::process::id(),
        own_unit,
        t0,
        claim_bin,
        stop,
        hb_shutdown: Arc::new(AtomicBool::new(false)),
        hb_done: Arc::new(AtomicBool::new(false)),
        rune_file,
        s: State::default(),
    };
    let code = run.main();
    {
        spira_otel::metrics::process::finish(code);
        std::process::exit(code)
    };
}

/// The bounded operation label of an argv: a subcommand, `escape`, or the run mode.
fn operation_of(args: &[String]) -> String {
    match args.first().map(String::as_str) {
        Some(c) if verbs().any(|v| v == c) => c.to_string(),
        _ if args.iter().any(|a| a == "--directed") => "directed".into(),
        _ if args.iter().any(|a| a == "--escape") => "escape".into(),
        _ if args.iter().any(|a| a == "--dry-run") => "dry-run".into(),
        _ => "claim".into(),
    }
}

/// `dwarf_own_unit`: the dwarf unit this process runs under, from its cgroup — by either name
/// (`runtime::units::is_dwarf_unit`): `spira-dwarf-*` or the scheduler's
/// `spira-run-sentinel_2dcall-*` (sp-li4zys).
fn own_unit_from_cgroup() -> String {
    own_unit_in(
        &std::fs::read_to_string(format!("{}/cgroup", system_paths::PROC_SELF)).unwrap_or_default(),
    )
}

fn own_unit_in(t: &str) -> String {
    runtime::units::dwarf_units_in_cgroup(t)
        .last()
        .map(|u| u.to_string())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    #[test_id(txf6inl)]
    #[test]
    fn the_verbs_stated_are_the_verbs_dispatch_accepts() {
        for v in crate::verbs() {
            assert!(!matches!(crate::route(Some(v)), crate::Route::Rune), "{v}");
        }
        let argv = ["no-such-verb".to_string()];
        assert!(matches!(crate::route(Some(&argv[0])), crate::Route::Rune));
        let cli = crate::parse(&argv).unwrap();
        assert_eq!(
            (cli.rune.as_str(), cli.direct.is_none()),
            ("no-such-verb", true)
        );
    }

    use super::*;

    fn a(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test_id(tlsm2vw)]
    #[test]
    fn sp_li4zys_a_dwarf_the_scheduler_started_finds_its_own_unit() {
        let own = "spira-run-sentinel_2dcall-builder_2d1794009721297_2d1.service";
        let cg = format!("0::/user.slice/user-1000.slice/user@1000.service/app.slice/{own}\n");
        assert_eq!(
            own_unit_in(&cg),
            own,
            "a scheduler-named dwarf's cgroup names its unit"
        );
        let by_name = "0::/user.slice/user-1000.slice/user@1000.service/app.slice/spira-dwarf-builder-17.service\n";
        assert_eq!(own_unit_in(by_name), "spira-dwarf-builder-17.service");
        assert_eq!(own_unit_in("0::/user.slice/user-1000.slice/user@1000.service/app.slice/spira-run-landing_2dstart-landing.service\n"), "", "a landing pass is not a dwarf");
    }

    #[test_id(tzgvsao)]
    #[test]
    fn argv_grammar() {
        assert!(parse(&[]).is_err());
        let c = parse(&a(&["builder"])).unwrap();
        assert_eq!((c.rune.as_str(), c.mode), ("builder", Mode::Claim));
        assert_eq!(
            parse(&a(&["builder", "--dry-run"])).unwrap().mode,
            Mode::DryRun
        );
        let c = parse(&a(&["--home", "h/spira", "builder", "--dry-run"])).unwrap();
        assert_eq!(c.home.as_deref(), Some("h/spira"));
    }

    fn transcript(run: &Path, args: &[&str]) -> (i32, String, String) {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let host = || {
            Ok(dwarf::transcript::Host {
                run: run.to_path_buf(),
                mark: "=== spira attempt".into(),
                prefix: "sp".into(),
            })
        };
        let code = dwarf::transcript::run(&a(args), host, &mut out, &mut err);
        let text = |b| String::from_utf8(b).unwrap();
        (code, text(out), text(err))
    }

    #[test_id(tnoujcl)]
    #[test]
    fn transcript_grammar_refuses_what_it_cannot_read() {
        let d = testkit::TempDir::new("dwarf-transcript-grammar");
        for bad in [
            &["sp-x"][..],
            &["--bead", "../x"],
            &["--bead", "sp-a/b"],
            &["--bead", "zz-x"],
            &["--bead"],
            &[],
            &["--bead", "sp-x", "--last", "0"],
            &["--bead", "sp-x", "--last", "many"],
            &["--bead", "sp-x", "--all", "--last", "2"],
        ] {
            let (code, out, err) = transcript(d.path(), bad);
            assert_eq!((code, out.as_str()), (2, ""), "{bad:?}: {err}");
            assert!(err.contains("usage:"), "{bad:?}: {err}");
        }
        let (_, _, err) = transcript(d.path(), &["sp-x"]);
        assert!(err.contains("--bead"), "{err}");
    }

    #[test_id(ta3mft1)]
    #[test]
    fn transcript_names_the_path_of_a_log_that_is_not_there() {
        let d = testkit::TempDir::new("dwarf-transcript-nolog");
        let (code, out, err) = transcript(d.path(), &["--bead", "sp-x"]);
        assert_eq!((code, out.as_str()), (1, ""), "{err}");
        assert!(
            err.contains(&d.join("sp-x.saga").display().to_string()),
            "{err}"
        );
    }

    #[test_id(ttwlsle)]
    #[test]
    fn transcript_reads_the_beads_log_and_documents_itself() {
        let d = testkit::TempDir::new("dwarf-transcript-read");
        std::fs::write(
            d.join("sp-x.saga"),
            saga::make::opened() + &saga::make::said("hello"),
        )
        .unwrap();
        let (code, out, err) = transcript(d.path(), &["--bead", "sp-x"]);
        assert_eq!(
            (code, out.as_str(), err.as_str()),
            (0, "tool: stand-in untold\n  hello\n", "")
        );
        assert_eq!(std::fs::read_dir(d.path()).unwrap().count(), 1);
        let (code, out, _) = transcript(d.path(), &["-h"]);
        assert_eq!(code, 0);
        for word in ["--bead", "--last", "--all", "Exit 0", "1 ", "2 "] {
            assert!(out.contains(word), "{word}: {out}");
        }
        assert_eq!(
            operation_of(&a(&["transcript", "--bead", "sp-x"])),
            "transcript"
        );
    }

    #[test_id(t5ufg04)]
    #[test]
    fn direct_grammar() {
        let c = parse(&a(&[
            "--home",
            "h",
            "direct",
            "builder",
            "sp-x",
            "--by",
            "concierge",
            "--reason",
            "loop fix",
        ]))
        .unwrap();
        assert_eq!(
            (c.rune.as_str(), c.home.as_deref(), c.escape),
            ("builder", Some("h"), false)
        );
        assert_eq!(c.direct.map(|r| r.bead), Some("sp-x".to_string()));
        assert!(
            parse(&a(&["direct", "builder", "sp-x"])).is_err(),
            "a directs without its requester and reason is refused"
        );
        let c = parse(&a(&[
            "builder",
            "--directed",
            "sp-x",
            "--by",
            "concierge",
            "--reason",
            "r",
            "--replaced",
            "dwarf-old",
        ]))
        .unwrap();
        assert!(
            matches!(&c.mode, Mode::Directed(s) if s.bead == "sp-x" && s.replaced.as_deref() == Some("dwarf-old"))
        );
        assert_eq!(operation_of(&a(&["direct", "builder", "sp-x"])), "direct");
    }

    #[test_id(tvovn3o)]
    #[test]
    fn escape_grammar() {
        let c = parse(&a(&["--escape", "stretchy"])).unwrap();
        assert!(c.escape);
        assert_eq!(c.rune, "stretchy");
        assert!(!c.escape_dry_run);
        let c = parse(&a(&["--escape", "stretchy", "--dry-run"])).unwrap();
        assert!(c.escape_dry_run);
        let c = parse(&a(&["--home", "h", "--escape", "stretchy"])).unwrap();
        assert_eq!(c.home.as_deref(), Some("h"));
        assert!(c.escape);
        assert!(parse(&a(&["--escape"])).is_err());
    }
}
