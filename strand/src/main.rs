//! strand — the stranded-work detector (DESIGN.md). Replaces spira/strand.sh and
//! spira/strand-classify.py with the same subcommands and output contract.
//!
//!   strand report [--json]      the human view; changes nothing
//!   strand check                the timer path: act where the fix is mechanical, escalate once
//!                               where it is not
//!   strand check --dry-run      classify and print, change nothing
//!   strand check --from <f>     classify a saved TSV instead of the live graph
//!   strand throttle-state       print "open|shut|unreadable<TAB>detail"
//!
//! lib.sh family E (wave 4.23, sp-0ffox) — the fleet-liveness verbs its now-shimmed
//! functions call, plus the direct target for any other caller (`bead`, `cockpit-collect`
//! use this crate in-process instead):
//!
//!   strand dwarf-alive <pidfile>            strand dwarves-live-total
//!   strand dwarf-count <rune> [exclude]
//!
//! lib.sh family T-b (wave 4.29, sp-8ofmt) — the stranded-work detectors its now-shimmed
//! functions call, plus the direct target for `groomer`/`mimir-trigger`/`cockpit-collect`
//! (they use this crate in-process instead):
//!
//!   strand detect-livelocked               strand detect-incident-needs-builder
//!   strand detect-invalid-closed           strand all-partition-members

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;
use strand::{check, config, detectors, probe};

use std::io::Read;

const HELP: &str =
    "strand report [--json]   the human view; changes nothing   (what `gt convoy stranded` was)
strand check             the timer path: act where the fix is mechanical, escalate once
                         where it is not
strand check --dry-run   classify and print, change nothing
strand check --from <f>  classify a saved TSV instead of the live graph
strand throttle-state    print \"open|shut|unreadable<TAB>detail\" — what classify_one
                         reads before calling withheld dwarves a strand
";

#[derive(Debug, PartialEq, Eq)]
enum Mode {
    Report,
    Check,
    ThrottleState,
}

#[derive(Debug, PartialEq, Eq)]
struct Args {
    mode: Mode,
    json: bool,
    dry: bool,
    from: Option<String>,
    help: bool,
}

/// As strand.sh: a first argument that is not a subcommand means `report`, and is then
/// read as a flag.
fn parse(argv: &[String]) -> Result<Args, String> {
    let mut a = Args {
        mode: Mode::Report,
        json: false,
        dry: false,
        from: None,
        help: false,
    };
    let mut rest = argv;
    match argv.first().map(String::as_str) {
        Some("report") => rest = &argv[1..],
        Some("check") => {
            a.mode = Mode::Check;
            rest = &argv[1..];
        }
        Some("throttle-state") => {
            a.mode = Mode::ThrottleState;
            rest = &argv[1..];
        }
        _ => {}
    }
    let mut i = 0;
    while i < rest.len() {
        match rest[i].as_str() {
            "--json" => a.json = true,
            "--dry-run" => a.dry = true,
            "--from" => {
                i += 1;
                a.from = Some(
                    rest.get(i)
                        .cloned()
                        .ok_or("--from needs a file, or - for stdin")?,
                );
            }
            "-h" | "--help" => a.help = true,
            other => {
                return Err(format!(
                    "unknown argument '{other}' — try: report [--json] | check [--dry-run]"
                ))
            }
        }
        i += 1;
    }
    Ok(a)
}

fn die(usage: &str) -> i32 {
    eprintln!("strand: usage: strand {usage}");
    2
}

/// The one config read every subcommand makes — `config::Config::resolve`'s own `Err` is a
/// registered key the process could not resolve from `$SPIRA_TOML`; print it and exit,
/// never substitute a value (per Ryan 2026-10-05: one source of config).
fn cfg_or_die() -> config::Config {
    match config::Config::resolve(&config::Live::load()) {
        Ok(c) => c,
        Err(e) => {
            check::warn(&format!("FATAL {e}"));
            std::process::exit(1);
        }
    }
}

/// `condition <part:kind:id>`: whether the episode an alarm reported still stands — exit 0 while
/// it does, `check::CONDITION_ENDED` once it is gone, 1 when that cannot be told.
fn cmd_condition(args: Vec<String>) -> i32 {
    if args.len() != 1 {
        return die("condition <part:kind:id>");
    }
    check::condition_exit(&cfg_or_die(), &args[0])
}

/// `dwarf_alive <pidfile>` (lib.sh, wave 4.23 sp-0ffox): the one canonical implementation —
/// `bead` and `cockpit-collect` call this crate in-process instead of keeping their own
/// copy; lib.sh's bash callers get a one-line shim onto this verb.
fn cmd_dwarf_alive(args: Vec<String>) -> i32 {
    if args.len() != 1 {
        return die("dwarf-alive <pidfile>");
    }
    i32::from(!probe::dwarf_alive(std::path::Path::new(&args[0])))
}

/// `dwarf_count <rune> [exclude-unit]` (lib.sh): live dwarves of one persona. `exclude-unit`
/// is the caller's own transient unit (sp-0hnm6's fix), matched only in the systemd-run
/// branch, exactly as the bash original.
fn cmd_dwarf_count(args: Vec<String>) -> i32 {
    if args.is_empty() || args.len() > 2 {
        return die("dwarf-count <rune> [exclude-unit]");
    }
    let cfg = cfg_or_die();
    let exclude = args.get(1).filter(|s| !s.is_empty()).map(String::as_str);
    print!("{}", probe::dwarf_count(&cfg, &args[0], exclude));
    0
}

/// `dwarves_live_total` (lib.sh): every dwarf, across every persona and lane.
fn cmd_dwarves_live_total(args: Vec<String>) -> i32 {
    if !args.is_empty() {
        return die("dwarves-live-total");
    }
    let cfg = cfg_or_die();
    print!("{}", probe::dwarves_live_total(&cfg));
    0
}

fn door_or_die() -> spira_store::lc_call::LcClient {
    spira_store::lc_call::LcClient::configured().unwrap_or_else(|e| {
        check::warn(&format!("FATAL {e}"));
        std::process::exit(2)
    })
}

/// Every detector prints its rows newline-terminated (bash: one `printf '...\n'` per row)
/// and nothing at all when there are none — never a bare trailing blank line.
fn print_lines(s: &str) {
    if !s.is_empty() {
        println!("{s}");
    }
}

/// `detect_livelocked` (lib.sh family T-b, wave 4.29, sp-8ofmt): one `LIVELOCK …` line per row.
fn cmd_detect_livelocked(args: Vec<String>) -> i32 {
    if !args.is_empty() {
        return die("detect-livelocked");
    }
    let cfg = cfg_or_die();
    print_lines(&detectors::detect_livelocked(&cfg, &door_or_die()));
    0
}

/// `detect_incident_needs_builder` (lib.sh): dies when `SPIRA_INCIDENT_LABEL` is unset,
/// exactly as the bash `${SPIRA_INCIDENT_LABEL:?…}` did.
fn cmd_detect_incident_needs_builder(args: Vec<String>) -> i32 {
    if !args.is_empty() {
        return die("detect-incident-needs-builder");
    }
    let cfg = cfg_or_die();
    match detectors::detect_incident_needs_builder(&cfg, &door_or_die()) {
        Ok(s) => {
            print_lines(&s);
            0
        }
        Err(e) => {
            check::warn(&format!("FATAL {e}"));
            1
        }
    }
}

/// `detect_invalid_closed` (lib.sh): `INVALID-CLOSED`/`UNFILED-FOLLOW`/`ALLOWED-IC` lines.
fn cmd_detect_invalid_closed(args: Vec<String>) -> i32 {
    if !args.is_empty() {
        return die("detect-invalid-closed");
    }
    let cfg = cfg_or_die();
    print_lines(&detectors::detect_invalid_closed(&cfg, &door_or_die()));
    0
}

/// `all_partition_members` (lib.sh): every open/in_progress bead any partition's own
/// labels match, every exclusion dropped.
fn cmd_all_partition_members(args: Vec<String>) -> i32 {
    if !args.is_empty() {
        return die("all-partition-members");
    }
    let cfg = cfg_or_die();
    print_lines(&detectors::all_partition_members(&cfg, &door_or_die()));
    0
}

/// `close-reason [--detect|--unfiled <prefix>] <reason>`: the statute-phrase predicates.
/// Bare: the close-time fence (prints the admitted phrase, exit 0; exit 1 when none).
/// `--detect` / `--unfiled` print the hit (or nothing) and exit 0.
fn cmd_close_reason(args: Vec<String>) -> i32 {
    use strand::closereason::{check_close_reason, check_unfiled_follow, detect_close_reason};
    let strs: Vec<&str> = args.iter().map(String::as_str).collect();
    match strs.as_slice() {
        [reason] => match check_close_reason(reason) {
            Some(hit) => {
                println!("{hit}");
                0
            }
            None => 1,
        },
        ["--detect", reason] => {
            println!("{}", detect_close_reason(reason).unwrap_or_default());
            0
        }
        ["--unfiled", prefix, reason] => {
            println!(
                "{}",
                check_unfiled_follow(reason, prefix).unwrap_or_default()
            );
            0
        }
        [] => match check_close_reason("") {
            Some(hit) => {
                println!("{hit}");
                0
            }
            None => 1,
        },
        _ => die("close-reason [--detect | --unfiled <prefix>] <reason>"),
    }
}

fn main() {
    let mut argv: Vec<String> = std::env::args().skip(1).collect();
    if let Some(verb) = argv.first().cloned() {
        let mut rest = || argv.split_off(1);
        let rc = match verb.as_str() {
            "dwarf-alive" => Some(cmd_dwarf_alive(rest())),
            "dwarf-count" => Some(cmd_dwarf_count(rest())),
            "dwarves-live-total" => Some(cmd_dwarves_live_total(rest())),
            "detect-livelocked" => Some(cmd_detect_livelocked(rest())),
            "detect-incident-needs-builder" => Some(cmd_detect_incident_needs_builder(rest())),
            "detect-invalid-closed" => Some(cmd_detect_invalid_closed(rest())),
            "close-reason" => Some(cmd_close_reason(rest())),
            "all-partition-members" => Some(cmd_all_partition_members(rest())),
            "condition" => Some(cmd_condition(rest())),
            _ => None,
        };
        if let Some(rc) = rc {
            std::process::exit(rc);
        }
    }
    let argv = argv;
    let args = match parse(&argv) {
        Ok(a) => a,
        Err(e) => {
            check::warn(&format!("FATAL {e}"));
            std::process::exit(1);
        }
    };
    if args.help {
        print!("{HELP}");
        return;
    }
    let cfg = cfg_or_die();
    if args.mode == Mode::ThrottleState {
        println!("{}", probe::throttle_line(&probe::throttle(&cfg)));
        return;
    }
    let classified = match &args.from {
        Some(f) => {
            let mut text = String::new();
            let read = if f == "-" {
                std::io::stdin().read_to_string(&mut text).map(|_| ())
            } else {
                std::fs::read_to_string(f).map(|t| text = t)
            };
            if let Err(e) = read {
                check::warn(&format!("FATAL cannot read {f}: {e}"));
                std::process::exit(1);
            }
            check::Classified {
                scheduler: spira_config::ticked::status().ok(),
                ..check::from_tsv(&cfg, &text)
            }
        }
        None => {
            match check::classify_live(&cfg, &|labels, excl| probe::ready(&cfg, labels, excl)) {
                Ok(c) => c,
                Err(e) => {
                    // R7: an unreadable input is not an empty graph — say so, write nothing.
                    check::warn(&format!("strand: cannot classify: {e}"));
                    std::process::exit(2);
                }
            }
        }
    };
    let rc = match args.mode {
        Mode::Report => {
            check::report(&cfg, &classified, args.json);
            0
        }
        Mode::Check => check::check(&cfg, classified, args.dry),
        Mode::ThrottleState => 0,
    };
    std::process::exit(rc);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(v: &[&str]) -> Result<Args, String> {
        parse(&v.iter().map(|s| s.to_string()).collect::<Vec<_>>())
    }

    #[test_id(tun4h9q)]
    #[test]
    fn modes_and_flags() {
        assert_eq!(p(&[]).unwrap().mode, Mode::Report);
        let a = p(&["--json"]).unwrap();
        assert!(a.json && a.mode == Mode::Report, "a bare flag means report");
        let a = p(&["check", "--dry-run", "--from", "-"]).unwrap();
        assert_eq!(
            (a.mode, a.dry, a.from.as_deref()),
            (Mode::Check, true, Some("-"))
        );
        assert_eq!(p(&["throttle-state"]).unwrap().mode, Mode::ThrottleState);
        assert!(p(&["check", "--from"]).is_err());
        assert_eq!(
            p(&["check", "--bogus"]).unwrap_err(),
            "unknown argument '--bogus' — try: report [--json] | check [--dry-run]"
        );
        assert!(
            p(&["bogus"]).is_err(),
            "an unknown first word is an unknown flag of report"
        );
    }
}
