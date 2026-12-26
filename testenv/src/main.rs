//! testenv — select suites for a tree, build that tree in place, run the suites in the
//! fixture container, report the verdict. Contract: DESIGN.md.

use std::io::Read;
use std::process::Command;
use std::process::ExitCode;
use testenv::build::Cargo;
use testenv::cli;
use testenv::run::{self, Deps, Harness};
use testenv::runtime;

/// Spawn `testenv warm refill <i>` detached: its own process group, no stdio of ours (a
/// gate reading our stdout must not wait on it), output appended to
/// `$SPIRA_RUN/testenv-warm.log`.
///
/// Its harness is the SLOT's checkout, never ours (sp-t26yx): a gate's testenv lives in a
/// transient `.gate.harness.*` worktree that the gate removes as soon as we exit, and a
/// refill that booted through that worktree's harness found it gone every time
/// ("no image tag — no spare"), so no gate trial ever claimed a spare and every one paid
/// a cold `up`. The slot holds the tree the trial just tested and outlives it.
fn spawn_refill(i: usize, run: &std::path::Path, slot: &std::path::Path) {
    let harness = slot
        .join(testenv::container::HARNESS_MARKER)
        .is_file()
        .then(|| slot.to_path_buf());
    spawn_warm(&["refill".to_string(), i.to_string()], run, harness);
}

/// Spawn `testenv warm sweep` detached (DESIGN.md D12), exactly as the refill.
fn spawn_sweep(run: &std::path::Path) {
    spawn_warm(&["sweep".to_string()], run, None);
}

fn spawn_warm(sub: &[String], run: &std::path::Path, harness: Option<std::path::PathBuf>) {
    use std::os::unix::process::CommandExt;
    use std::process::Stdio;
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(run.join("testenv-warm.log"));
    let (out, err) = match log.and_then(|f| f.try_clone().map(|g| (f, g))) {
        Ok((f, g)) => (Stdio::from(f), Stdio::from(g)),
        Err(_) => (Stdio::null(), Stdio::null()),
    };
    // batch-job: this runs whatever its caller names, as long as that takes
    let mut cmd = Command::new(exe);
    if let Some(h) = harness {
        cmd.env("SPIRA_TESTENV_HARNESS", h);
    }
    // Never the caller's cwd: a gate's is the worktree it is about to remove.
    let _ = cmd
        .arg("warm")
        .args(sub)
        .current_dir(run)
        .env("SPIRA_RUN", run)
        .stdin(Stdio::null())
        .stdout(out)
        .stderr(err)
        .process_group(0)
        .spawn();
}

fn load_config(who: &str) -> Option<spira_config::SpiraToml> {
    spira_config::discover(None).and_then(|p| match spira_config::load(&p) {
        Ok(doc) => Some(doc),
        Err(e) => {
            eprintln!("{who}: ignoring unreadable config: {e}");
            None
        }
    })
}

fn main() -> ExitCode {
    if spira_config::verbs::answered(verbs()) {
        return ExitCode::SUCCESS;
    }
    if matches!(route(std::env::args().nth(1).as_deref()), Route::Supervise) {
        let argv: Vec<String> = std::env::args().skip(2).collect();
        return ExitCode::from(testenv::sandbox::supervise(&argv).clamp(0, 255) as u8);
    }
    #[cfg(target_os = "macos")]
    if std::env::args().nth(1).as_deref() == Some(testenv::seatbelt::AROUND_ARG) {
        let argv: Vec<String> = std::env::args().skip(2).collect();
        return ExitCode::from(testenv::seatbelt::around(&argv).clamp(0, 255) as u8);
    }
    testenv::scope::mark_start();
    testenv::util::drop_activation_env();
    let first = std::env::args().nth(1).unwrap_or_default();
    // The container-side `plan` step meters as part of the run it sets up.
    let op = match route(Some(&first)) {
        Route::Serve(_) if first != testenv::plan::PLAN_ARG => first.as_str(),
        _ => "run",
    };
    let meter = spira_otel::metrics::Run::begin(
        spira_config::process::cfg("SPIRA_METRICS_ENDPOINT")
            .ok()
            .as_deref(),
        "testenv",
        op,
    );
    let code = real_main();
    meter.end(spira_otel::metrics::outcome_of_exit(code));
    code
}

type Verb = fn(&[String]) -> ExitCode;

const WARM: &str = "warm";

/// The dispatch table: a first argument outside it is a branch to run.
const VERBS: &[(&str, Verb)] = &[
    // `testenv test-bins <package>…` — the workspace crates whose binaries those packages' tests launch, one per line.
    ("test-bins", |args| {
        let tree = std::env::current_dir().unwrap_or_default();
        match testenv::unit::tree_test_bins(&tree, &args[1..]) {
            Ok(bins) => {
                bins.iter().for_each(|b| println!("{b}"));
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("test-bins: {e}");
                ExitCode::from(2)
            }
        }
    }),
    // `testenv lint [--verify] <tip> [<repo>]` — the fast compile-and-lint check a tip passes
    // before it may be submitted.
    ("lint", |args| {
        let env = |k: &str| std::env::var(k).ok();
        let run = match spira_config::resolve::declared_run_dir_for_process() {
            Ok(r) => r,
            Err(e) => {
                eprintln!("lint: {e}");
                return ExitCode::from(2);
            }
        };
        let home = Harness::locate(&env).map(|h| h.root).unwrap_or_default();
        let registry = spira_config::repos::Registry::from_env(std::env::vars().collect(), &home);
        let rc = testenv::lint::main(&args[1..], &run, &|n| {
            registry.root(n).map(std::path::PathBuf::from)
        });
        ExitCode::from(rc.clamp(0, 255) as u8)
    }),
    // `testenv session-reap` — remove one builder session's containers; run by slay, the dwarf's
    // teardown, the session unit's ExecStopPost and the leftover runbook.
    ("session-reap", |args| {
        let run = match spira_config::resolve::declared_run_dir_for_process() {
            Ok(r) => r,
            Err(e) => {
                eprintln!("session-reap: {e}");
                return ExitCode::from(2);
            }
        };
        let selected = testenv::worktree::scratch_root_declared().and_then(|scratch_root| {
            runtime::select(Default::default(), Default::default(), scratch_root)
        });
        let rt = match selected {
            Ok(rt) => rt,
            Err(e) => {
                eprintln!("session-reap: {e}");
                return ExitCode::from(2);
            }
        };
        let live = testenv::whose::HostLiveness {
            run: run.clone(),
            lc: spira_store::lc_call::LcClient::configured(),
        };
        let rc = testenv::session_reap::main(&args[1..], &run, rt.as_ref(), &live);
        ExitCode::from(rc.clamp(0, 255) as u8)
    }),
    // `testenv owed <tip> <repo>` — the declared tiers a tip's diff obliges it to have passed.
    ("owed", |args| {
        let env = |k: &str| std::env::var(k).ok();
        let home = Harness::locate(&env).map(|h| h.root).unwrap_or_default();
        let registry = spira_config::repos::Registry::from_env(std::env::vars().collect(), &home);
        let resolve = |n: &str| {
            registry.root(n).map(|p| {
                (
                    std::path::PathBuf::from(p),
                    registry
                        .field(n, spira_config::repos::Column::Base)
                        .unwrap_or_default(),
                )
            })
        };
        let rc = testenv::owed::main(&args[1..], &resolve);
        ExitCode::from(rc.clamp(0, 255) as u8)
    }),
    // `testenv shots …` — viewport captures of a tree's pages, and the submission guard that asks for them.
    ("shots", |args| {
        let env = |k: &str| std::env::var(k).ok();
        let run = match testenv::settings::Settings::load(
            &testenv::settings::Source { env: &env },
            testenv::batch::now_epoch(),
        ) {
            Ok(s) => s.run,
            Err(e) => {
                eprintln!("shots: {e}");
                return ExitCode::from(2);
            }
        };
        let harness = Harness::locate(&env).map(|h| h.root);
        let home = harness.clone().unwrap_or_default();
        let registry = spira_config::repos::Registry::from_env(std::env::vars().collect(), &home);
        let resolve = |n: &str| {
            registry.root(n).map(|p| {
                (
                    std::path::PathBuf::from(p),
                    registry
                        .field(n, spira_config::repos::Column::Base)
                        .unwrap_or_default(),
                )
            })
        };
        let rt = match harness.as_ref().map(|h| {
            runtime::select(
                std::env::current_exe().unwrap_or_default(),
                h.clone(),
                testenv::worktree::scratch_root_declared()?,
            )
        }) {
            Some(Err(e)) => {
                eprintln!("shots: {e}");
                return ExitCode::from(2);
            }
            other => other.and_then(Result::ok),
        };
        let rc = testenv::shots::main(
            &args[1..],
            &run,
            &resolve,
            rt.as_deref(),
            harness.as_deref(),
        );
        ExitCode::from(rc.clamp(0, 255) as u8)
    }),
    // `testenv ui <repo> [spec...]` — a repository's Playwright specs, run in the official browser image.
    ("ui", |args| {
        let env = |k: &str| std::env::var(k).ok();
        let run = match testenv::settings::Settings::load(
            &testenv::settings::Source { env: &env },
            testenv::batch::now_epoch(),
        ) {
            Ok(s) => s.run,
            Err(e) => {
                eprintln!("ui: {e}");
                return ExitCode::from(2);
            }
        };
        let harness = Harness::locate(&env).map(|h| h.root);
        let home = harness.clone().unwrap_or_default();
        let registry = spira_config::repos::Registry::from_env(std::env::vars().collect(), &home);
        let rt = match harness.as_ref().map(|h| {
            runtime::select(
                std::env::current_exe().unwrap_or_default(),
                h.clone(),
                testenv::worktree::scratch_root_declared()?,
            )
        }) {
            Some(Err(e)) => {
                eprintln!("ui: {e}");
                return ExitCode::from(2);
            }
            other => other.and_then(Result::ok),
        };
        let rc = testenv::ui::main(
            &args[1..],
            &run,
            &|n| registry.root(n).map(std::path::PathBuf::from),
            rt.as_deref(),
        );
        ExitCode::from(rc.clamp(0, 255) as u8)
    }),
    // `testenv preflight --suites <list>` — the selected suites' host dependencies, before any build.
    ("preflight", |args| {
        let rc = testenv::preflight::main(&args[1..]);
        ExitCode::from(rc.clamp(0, 255) as u8)
    }),
    // `testenv status [--json] <results-dir>` — a run's recorded phases, suites and verdict.
    ("status", |args| {
        let rc = testenv::phase::main(&args[1..]);
        ExitCode::from(rc.clamp(0, 255) as u8)
    }),
    // `testenv testdb …` — server-mode test databases (DESIGN-testdb.md).
    ("testdb", |args| {
        let rc = testenv::testdb::main(&args[1..]);
        ExitCode::from(rc.clamp(0, 255) as u8)
    }),
    // `testenv wait <out>` — block on a backgrounded run's own pid, not its VERDICT marker
    // (sp-tcarr): a run SIGKILLed mid-flight never writes one.
    ("wait", |args| {
        let rc = testenv::wait::main(&args[1..]);
        ExitCode::from(rc.clamp(0, 255) as u8)
    }),
    // `testenv container …` — the fixture container's driver (DESIGN.md §12, sp-s0e1k). A
    // branch literally named `container` is `testenv -- container`.
    ("container", |args| {
        let env = |k: &str| std::env::var(k).ok();
        let harness = Harness::locate(&env).map(|h| h.root);
        let rc = testenv::container::main(&args[1..], harness);
        ExitCode::from(rc.clamp(0, 255) as u8)
    }),
    // `testenv plan <json>` — the container setup in one exec, run inside the container
    // (DESIGN.md §11.4, sp-t26yx).
    (testenv::plan::PLAN_ARG, |args| {
        let rc = testenv::plan::main(&args[1..]);
        ExitCode::from(rc.clamp(0, 255) as u8)
    }),
    (WARM, run_or_warm),
];

/// Every top-level verb `testenv` dispatches; the sandbox's own is answered before the table.
fn verbs() -> impl Iterator<Item = &'static str> {
    std::iter::once(testenv::sandbox::SUPERVISE_ARG).chain(spira_config::verbs::names(VERBS))
}

enum Route {
    Supervise,
    Serve(Verb),
    Branch,
}

/// What a first argument asks for, for [`main`] and [`real_main`] alike.
fn route(first: Option<&str>) -> Route {
    match first {
        Some(testenv::sandbox::SUPERVISE_ARG) => Route::Supervise,
        first => first
            .and_then(|v| spira_config::verbs::find(VERBS, v))
            .map_or(Route::Branch, |serve| Route::Serve(*serve)),
    }
}

fn real_main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match route(args.first().map(String::as_str)) {
        Route::Serve(serve) => serve(&args),
        Route::Supervise | Route::Branch => run_or_warm(&args),
    }
}

fn run_or_warm(args: &[String]) -> ExitCode {
    // `testenv warm refill <slot>` — boot a warm slot's spare (DESIGN.md §11.2); spawned
    // detached by the trial that used the slot.
    let warm_refill = args.first().map(String::as_str) == Some("warm");
    let warm_sweep = warm_refill && args.get(1).map(String::as_str) == Some("sweep");
    if warm_refill
        && !warm_sweep
        && (args.get(1).map(String::as_str) != Some("refill")
            || args.get(2).and_then(|v| v.parse::<usize>().ok()).is_none())
    {
        eprintln!("usage: testenv warm refill <slot> | testenv warm sweep");
        return ExitCode::from(2);
    }
    let inv = if warm_refill {
        None
    } else {
        Some(match cli::parse(args) {
            Ok(i) => i,
            Err(cli::UsageError(lines)) => {
                for l in lines {
                    eprintln!("{l}");
                }
                println!("VERDICT FAULT rc=2 ran=0 reason=usage");
                return ExitCode::from(2);
            }
        })
    };
    runtime::install_signal_handlers();
    // A panic unwinding out of `run::execute` (a bug, not a signal) would otherwise exit
    // via Rust's default panic runtime with no VERDICT line at all — the same hang for a
    // waiter as a SIGKILL, just self-inflicted (sp-tcarr). This is the `EXIT`-trap half of
    // the contract: the hook always runs before the process actually exits on a panic.
    std::panic::set_hook(Box::new(|info| {
        println!("VERDICT FAULT rc=101 ran=0 reason=exit-101");
        eprintln!("batch: panic: {info}");
    }));
    let env = |k: &str| std::env::var(k).ok();
    let Some(harness) = Harness::locate(&env) else {
        eprintln!("batch: cannot find the harness (spira/testenv/Containerfile) above the testenv binary; set SPIRA_TESTENV_HARNESS");
        println!("VERDICT FAULT rc=2 ran=0 reason=harness-missing");
        return ExitCode::from(2);
    };
    let config = load_config("batch");
    // The container driver is this executable (DESIGN.md §12, D17) against this binary's own
    // harness copy (sp-isom7): in a release, the release; when a gate builds testenv from the
    // tree under test (gate.steps `bin SPIRA_TESTENV_BIN testenv`), that tree — so the runner
    // and the image it boots always come from the same tree.
    let Ok(exe) = std::env::current_exe() else {
        eprintln!("batch: cannot resolve this executable's own path (the container driver)");
        println!("VERDICT FAULT rc=2 ran=0 reason=harness-missing");
        return ExitCode::from(2);
    };
    let scratch_root = match testenv::worktree::scratch_root_declared() {
        Ok(r) => r,
        Err(e) => {
            eprintln!("batch: {e}; declare it in the config file $SPIRA_TOML names (spira.testenv_scratch_root), an absolute path on a disk that takes build writes");
            println!("VERDICT FAULT rc=2 ran=0 reason=harness-missing");
            return ExitCode::from(2);
        }
    };
    let rt = match runtime::select(exe, harness.root.clone(), scratch_root) {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("batch: {e}");
            println!("VERDICT FAULT rc=2 ran=0 reason=container-backend");
            return ExitCode::from(2);
        }
    };
    let stdin = || {
        let mut s = String::new();
        let _ = std::io::stdin().read_to_string(&mut s);
        s
    };
    let out = |l: &str| {
        use std::io::Write;
        let mut o = std::io::stdout().lock();
        let _ = writeln!(o, "{l}");
        let _ = o.flush();
    };
    let identity = std::env::current_exe()
        .ok()
        .and_then(|p| std::fs::read(p).ok())
        .unwrap_or_default();
    // The one source of config (per Ryan 2026-10-05): read once, here, at the true top
    // level — `run`/`report`/`warm_refill`/`warm_sweep` take the result off `Deps`, never
    // the environment or `spira_config::process::cfg` directly.
    let settings = match testenv::settings::Settings::load(
        &testenv::settings::Source { env: &env },
        testenv::batch::now_epoch(),
    ) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("batch: {e}");
            println!("VERDICT FAULT rc=2 ran=0 reason=settings-refused");
            return ExitCode::from(2);
        }
    };
    if let Some(cli::Invocation::Run(run_args)) = &inv {
        let bound = testenv::scope::initial_bound(
            settings.suite_cap,
            settings.gate_cap,
            settings.load_wait,
            settings.slot_wait,
            run_args.deadline,
        );
        match testenv::scope::start(
            true,
            settings.run_scope,
            testenv::scope::confined(),
            bound,
            &env,
        ) {
            testenv::scope::Start::NoScope => {}
            testenv::scope::Start::Reexec(bound) => {
                eprintln!(
                    "batch: cannot start in its own scope, running without one: {}",
                    testenv::scope::confine(args, bound)
                );
            }
            testenv::scope::Start::Refuse(why) => {
                eprintln!("{why}");
                println!("VERDICT FAULT rc=2 ran=0 reason=no-user-bus");
                return ExitCode::from(2);
            }
        }
    }
    let registry =
        spira_config::repos::Registry::from_env(std::env::vars().collect(), &harness.root);
    let repo_root = |name: &str| registry.root(name).map(std::path::PathBuf::from);
    let deps = Deps {
        rt: rt.as_ref(),
        tier_host: &testenv::tierhost::RoundVm {
            round_vm: spira_config::release_env::tool("round-vm").map(std::path::PathBuf::from),
        },
        builder: &Cargo,
        harness,
        env: &env,
        config: config.as_ref(),
        repo_root: &repo_root,
        policy: &spira_config::check_policy::read,
        settings,
        stdin: &stdin,
        out: &out,
        owner_dir: std::path::PathBuf::from(system_paths::TMP),
        cwd: std::env::current_dir().unwrap_or_default(),
        runner_identity: identity,
        warm_refill: &spawn_refill,
        spawn_sweep: &spawn_sweep,
        runner_exe: std::env::current_exe().unwrap_or_default(),
        load1: &testenv::timing::load1,
        sleep: &std::thread::sleep,
    };
    let rc = match inv {
        Some(inv) => run::execute(inv, &deps),
        None if warm_sweep => run::warm_sweep(&deps),
        None => run::warm_refill(args[2].parse().unwrap_or(0), &deps),
    };
    ExitCode::from(rc.clamp(0, 255) as u8)
}

#[cfg(test)]
mod tests {
    use super::*;
    use spira_test_id::test_id;

    #[test_id(tz7ys3b)]
    #[test]
    fn the_verbs_stated_are_the_verbs_dispatch_accepts() {
        for v in verbs() {
            assert!(!matches!(route(Some(v)), Route::Branch), "{v}");
        }
        assert!(matches!(route(Some("no-such-verb")), Route::Branch));
        let branch = cli::parse(&["no-such-verb".to_string()]);
        assert!(matches!(branch, Ok(cli::Invocation::Run(r)) if r.branch == "no-such-verb"));
    }
}
