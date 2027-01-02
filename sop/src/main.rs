//! `sop <subcommand> ...` — see DESIGN.md. Ported from `spira/sop.sh` (deleted, sp-8fsql);
//! same subcommands, same environment variables, called by bare name on the release PATH.

use sop::alert_runbooks;
use sop::logic::{self, AppliedArgs, Env};
use sop::ports::Bd;
use sop::real::{resolve_out_path, RealBd, RealClock, RealProc};
use std::io::Read;
use std::path::PathBuf;
use std::process::ExitCode;

const USAGE: &str = "sop — write, match and recall a Standard Operating Procedure.

  sop write <slug> [--revive] [-|<file>]
                                write or amend sop-<slug>; text on stdin or from a file;
                                --revive to write over a retired slug
  sop show <slug>               one SOP's full text
  sop list [--retired]          what is on the shelf, or the retirement records
  sop match [-|<file>]          which SOPs match an incident payload
  sop validate <slug>           the write-time validator, body on stdin — no shelf, no bd
  sop applied <slug> --bead <id>|--pass <id> --check pass|fail --held yes|no|unknown [--why -|<file>]
                                 record that a runbook was consulted, and what came of it
  sop log [--bead <id>] [--pass <id>] [--sop <slug>] [--check pass|fail] [--since <epoch>]
                                 the applications ledger, oldest first
  sop retire <slug> --reason <why>
                                remove it, recording who, when and why
  sop lint                      validate every sop- key against the write validator
  sop alert-runbooks --tree <dir> [--base <rev>]
  sop alert-runbooks --shelf <slug>...
                                 every provisioned alert rule's runbook is on the shelf
";

fn slurp(src: Option<&str>) -> std::io::Result<String> {
    match src {
        None | Some("-") => {
            let mut s = String::new();
            std::io::stdin().read_to_string(&mut s)?;
            Ok(s)
        }
        Some(path) => std::fs::read_to_string(path),
    }
}

fn env_or(name: &str, default: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| default.to_string())
}

fn build_env() -> Result<Env, String> {
    let word_cap: usize = env_or("SOP_WORD_CAP", "250").parse().unwrap_or(250);
    let why_cap: usize = env_or("SOP_WHY_CAP", "400").parse().unwrap_or(400);
    let actor = std::env::var("BEADS_ACTOR")
        .ok()
        .or_else(|| {
            std::env::var("SPIRA_DWARF")
                .ok()
                .map(|a| format!("dwarf-{a}"))
        })
        .or_else(|| std::env::var("USER").ok())
        .unwrap_or_else(|| "unknown".to_string());
    // sp-kt4l3: spira/cockpit.sh is retired (-> the cockpit-collect crate); the default
    // METRIC target is its `probe` subcommand now, not a bare bash script off PATH.
    // `real.rs::metric_probe` inserts the `probe` arg itself for this (non-overridden)
    // path — an override still runs bare, unchanged (a test's own fixture script, taking
    // just the subcmd, same as before).
    let cockpit_override = std::env::var("SOP_METRIC_COCKPIT")
        .ok()
        .filter(|v| !v.is_empty());
    let cockpit_bash_prefix = cockpit_override.is_some();
    let cockpit_bin = match cockpit_override {
        Some(c) => c,
        None => spira_config::release_env::tool("cockpit-collect")?,
    };
    Ok(Env {
        word_cap,
        why_cap,
        actor,
        cockpit_bin,
        cockpit_bash_prefix,
    })
}

/// The declared harness home: `SPIRA_HOME`, else `$SPIRA_RELEASE/spira`; neither set is a
/// refusal naming them.
fn harness_home() -> Result<PathBuf, String> {
    spira_config::resolve::locate_home_for_process()
}

fn ledger_path() -> PathBuf {
    if let Ok(p) = std::env::var("SPIRA_SOP_LEDGER") {
        return PathBuf::from(p);
    }
    // sp-ivfu3: `spira.run`, resolved in-process through `spira_config` — never the
    // literal `/tmp/spira` a bare shell used to get whenever `$SPIRA_RUN` itself was
    // unset (law-a-binary-resolves-the-config-it-reads). REFUSES, named, rather than
    // guessing, when `spira_config` itself cannot resolve.
    let env_map: std::collections::BTreeMap<String, String> = std::env::vars().collect();
    let run = harness_home()
        .and_then(|home| spira_config::resolve::resolve_run_dir(&env_map, &home))
        .unwrap_or_else(|e| {
            eprintln!("sop: FATAL: {e}");
            spira_otel::metrics::process::finish_and_exit(1);
        });
    run.join("sop").join("applied.jsonl")
}

/// A registered key's declared value, or a named refusal exit — never a substituted
/// default (per Ryan 2026-10-05: one source of config).
fn cfg_or_exit(key: &str) -> Result<String, ExitCode> {
    spira_config::process::cfg(key).map_err(|e| {
        eprintln!("sop: {e}");
        ExitCode::from(1)
    })
}

/// The synthesised page's path: `SOP_PAGE` (not a registered key — a per-invocation override) wins,
/// else `SPIRA_WIKI`'s declared value. A `SPIRA_WIKI` the config cannot resolve is a
/// refusal, never a silent "no wiki" (per Ryan 2026-10-05: one source of config); an empty
/// *declared* value still means "no wiki configured" — `resolve_out_path` itself treats it
/// that way.
fn synth_out_path() -> Result<Option<String>, ExitCode> {
    let wiki = cfg_or_exit("SPIRA_WIKI")?;
    Ok(resolve_out_path(
        std::env::var("SOP_PAGE").ok().as_deref(),
        Some(wiki.as_str()),
    ))
}

fn print_report(r: &logic::Report) -> ExitCode {
    for l in &r.out {
        println!("{l}");
    }
    for l in &r.err {
        eprintln!("{l}");
    }
    ExitCode::from(r.code.clamp(0, 255) as u8)
}

/// `SPIRA_TZ`, only for the subcommands that actually need a clock — `list`/`show`/`match`/
/// `validate`/`log`/`lint` must keep working (sop's own degraded-but-functional
/// mode, sp-upubz/sp-iku03) even when `$SPIRA_TOML` cannot resolve at all, so this is never
/// called at the top of `main` unconditionally.
fn make_clock() -> Result<RealClock, ExitCode> {
    Ok(RealClock {
        tz: cfg_or_exit("SPIRA_TZ")?,
    })
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let op = args.first().cloned().unwrap_or_else(|| "usage".into());
    spira_otel::metrics::process::begin(
        spira_config::process::metrics_endpoint().as_deref(),
        "spira-sop",
        &op,
    );
    let code = dispatch(&args);
    let ok = format!("{code:?}") == format!("{:?}", ExitCode::SUCCESS);
    if ok && matches!(op.as_str(), "write" | "retire" | "applied") {
        let name = match op.as_str() {
            "write" => "spira_sops_written",
            "retire" => "spira_sops_retired",
            _ => "spira_sops_applied",
        };
        spira_otel::metrics::process::count(name, 1, &[]);
    }
    spira_otel::metrics::process::finish_exit(code)
}

fn dispatch(args: &[String]) -> ExitCode {
    // Both answer before the store is configured: the gate step probes `--help`, and a diff that
    // touches no rule reads no shelf.
    if matches!(args.first().map(String::as_str), Some("-h" | "--help")) {
        print!("{USAGE}");
        return ExitCode::from(1);
    }
    if args.first().map(String::as_str) == Some(alert_runbooks::FENCE) {
        return print_report(&alert_runbooks::main(&args[1..], &|| {
            RealBd::configured().map(|b| Box::new(b) as Box<dyn Bd>)
        }));
    }
    let bd = match RealBd::configured() {
        Ok(b) => b,
        Err(e) => {
            eprintln!("sop: the content door is not configured: {e}");
            return ExitCode::from(2);
        }
    };
    let proc = RealProc;

    let Some(sub) = args.first().map(String::as_str) else {
        print!("{USAGE}");
        return ExitCode::from(1);
    };

    match sub {
        "write" => {
            let Some(key) = args.get(1) else {
                print!("{USAGE}");
                return ExitCode::from(1);
            };
            let revive = args[2..].iter().any(|a| a == "--revive");
            let rest: Vec<&String> = args[2..].iter().filter(|a| *a != "--revive").collect();
            if let Some(extra) = rest
                .iter()
                .skip(1)
                .chain(rest.iter().filter(|a| a.starts_with("--")))
                .next()
            {
                eprintln!("sop: write: unexpected argument: {extra}");
                return ExitCode::from(1);
            }
            let src = rest.first().map(|a| a.as_str());
            let text = match slurp(src) {
                Ok(t) => t,
                Err(e) => {
                    eprintln!("sop: {e}");
                    return ExitCode::from(1);
                }
            };
            let env = match build_env() {
                Ok(e) => e,
                Err(e) => {
                    eprintln!("sop: {e}");
                    return ExitCode::from(2);
                }
            };
            let r = logic::write(&bd, &proc, &env, key, &text, revive);
            let code = print_report(&r);
            if r.code == 0 {
                let out = match synth_out_path() {
                    Ok(o) => o,
                    Err(c) => return c,
                };
                let clock = match make_clock() {
                    Ok(c) => c,
                    Err(c) => return c,
                };
                let sr = logic::synth(&bd, &clock, out.as_deref());
                let _ = print_report(&sr);
                if let (0, Some(o)) = (sr.code, out.as_deref()) {
                    match sop::real::commit_page(
                        o,
                        &format!(
                            "refactor: regenerate SOP shelf — {}",
                            sop::shelf::slugify(key)
                        ),
                    ) {
                        Ok(Some(m)) => println!("{m}"),
                        Ok(None) => {}
                        Err(e) => {
                            eprintln!("sop: {e}");
                            return ExitCode::from(1);
                        }
                    }
                }
            }
            code
        }
        "show" => {
            let Some(key) = args.get(1) else {
                print!("{USAGE}");
                return ExitCode::from(1);
            };
            print_report(&logic::show(&bd, key))
        }
        "list" => match &args[1..] {
            [] => print_report(&logic::list(&bd, false)),
            [f] if f == "--retired" => print_report(&logic::list(&bd, true)),
            [other, ..] => {
                eprintln!("sop: list: unexpected argument: {other}");
                ExitCode::from(1)
            }
        },
        "match" => {
            let payload = match slurp(args.get(1).map(String::as_str)) {
                Ok(t) => t,
                Err(e) => {
                    eprintln!("sop: {e}");
                    return ExitCode::from(1);
                }
            };
            print_report(&logic::match_cmd(&bd, &payload))
        }
        "validate" => {
            let Some(key) = args.get(1) else {
                print!("{USAGE}");
                return ExitCode::from(1);
            };
            let mut text = String::new();
            let _ = std::io::stdin().read_to_string(&mut text);
            let env = match build_env() {
                Ok(e) => e,
                Err(e) => {
                    eprintln!("sop: {e}");
                    return ExitCode::from(2);
                }
            };
            print_report(&logic::validate_cmd(&proc, key, &text, env.word_cap))
        }
        "applied" => {
            let Some(key) = args.get(1) else {
                print!("{USAGE}");
                return ExitCode::from(1);
            };
            let mut bead = None;
            let mut pass = None;
            let mut check = "";
            let mut held = "";
            let mut why_src: Option<&str> = None;
            let mut have_why = false;
            let mut i = 2;
            while i < args.len() {
                match args[i].as_str() {
                    "--bead" if i + 1 < args.len() => {
                        bead = Some(args[i + 1].as_str());
                        i += 2;
                    }
                    "--pass" if i + 1 < args.len() => {
                        pass = Some(args[i + 1].as_str());
                        i += 2;
                    }
                    "--check" if i + 1 < args.len() => {
                        check = args[i + 1].as_str();
                        i += 2;
                    }
                    "--held" if i + 1 < args.len() => {
                        held = args[i + 1].as_str();
                        i += 2;
                    }
                    "--why" if i + 1 < args.len() => {
                        why_src = Some(args[i + 1].as_str());
                        have_why = true;
                        i += 2;
                    }
                    other => {
                        eprintln!("sop: applied: unexpected argument: {other}");
                        return ExitCode::from(1);
                    }
                }
            }
            let why_text = if have_why {
                match slurp(why_src) {
                    Ok(t) => Some(t),
                    Err(e) => {
                        eprintln!("sop: {e}");
                        return ExitCode::from(1);
                    }
                }
            } else {
                None
            };
            let env = match build_env() {
                Ok(e) => e,
                Err(e) => {
                    eprintln!("sop: {e}");
                    return ExitCode::from(2);
                }
            };
            let lp = ledger_path();
            let a = AppliedArgs {
                key,
                bead,
                pass,
                check,
                held,
                why: why_text.as_deref(),
            };
            let clock = match make_clock() {
                Ok(c) => c,
                Err(c) => return c,
            };
            print_report(&logic::applied(&bd, &proc, &clock, &env, &lp, &a))
        }
        "log" => {
            let mut f = sop::ledger::LogFilter {
                bead: None,
                pass: None,
                sop: None,
                check: None,
                since: None,
            };
            let mut i = 1;
            while i < args.len() {
                match args[i].as_str() {
                    "--bead" if i + 1 < args.len() => {
                        f.bead = Some(args[i + 1].clone());
                        i += 2;
                    }
                    "--pass" if i + 1 < args.len() => {
                        f.pass = Some(args[i + 1].clone());
                        i += 2;
                    }
                    "--sop" if i + 1 < args.len() => {
                        f.sop = Some(sop::shelf::slugify(&args[i + 1]));
                        i += 2;
                    }
                    "--check" if i + 1 < args.len() => {
                        f.check = Some(args[i + 1].clone());
                        i += 2;
                    }
                    "--since" if i + 1 < args.len() => {
                        f.since = args[i + 1].parse().ok();
                        if f.since.is_none() {
                            eprintln!(
                                "sop: log: --since takes a unix epoch, not '{}'",
                                args[i + 1]
                            );
                            return ExitCode::from(1);
                        }
                        i += 2;
                    }
                    other => {
                        eprintln!("sop: log: unexpected argument: {other}");
                        return ExitCode::from(1);
                    }
                }
            }
            let lp = ledger_path();
            let text = std::fs::read_to_string(&lp).ok();
            print_report(&logic::log(text.as_deref(), &f))
        }
        "retire" => {
            let Some(key) = args.get(1) else {
                print!("{USAGE}");
                return ExitCode::from(1);
            };
            let mut reason = "";
            let mut i = 2;
            while i < args.len() {
                match args[i].as_str() {
                    "--reason" if i + 1 < args.len() => {
                        reason = args[i + 1].as_str();
                        i += 2;
                    }
                    other => {
                        eprintln!("sop: retire: unexpected argument: {other}");
                        return ExitCode::from(1);
                    }
                }
            }
            let clock = match make_clock() {
                Ok(c) => c,
                Err(c) => return c,
            };
            let env = match build_env() {
                Ok(e) => e,
                Err(e) => {
                    eprintln!("sop: {e}");
                    return ExitCode::from(2);
                }
            };
            let r = logic::retire(&bd, &clock, &env, key, reason);
            let code = print_report(&r);
            if r.code == 0 {
                let out = match synth_out_path() {
                    Ok(o) => o,
                    Err(c) => return c,
                };
                let sr = logic::synth(&bd, &clock, out.as_deref());
                let _ = print_report(&sr);
                if let (0, Some(o)) = (sr.code, out.as_deref()) {
                    let subject = format!(
                        "refactor: retire SOP {} — {}",
                        sop::shelf::slugify(key).trim_start_matches("sop-"),
                        reason.trim()
                    );
                    match sop::real::commit_page(o, &subject) {
                        Ok(Some(m)) => println!("{m}"),
                        Ok(None) => {}
                        Err(e) => {
                            eprintln!("sop: {e}");
                            return ExitCode::from(1);
                        }
                    }
                }
            }
            code
        }
        "lint" => {
            let env = match build_env() {
                Ok(e) => e,
                Err(e) => {
                    eprintln!("sop: {e}");
                    return ExitCode::from(2);
                }
            };
            print_report(&logic::lint(&bd, env.word_cap))
        }
        _ => {
            print!("{USAGE}");
            ExitCode::from(1)
        }
    }
}
