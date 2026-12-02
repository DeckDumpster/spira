//! `dwarf capacity <verb> ...` — the plumbing lib.sh's K-family functions become one-line
//! shims over (wave 4.26). Every verb below mirrors a retired bash function's own rc/
//! stdout contract exactly, so `spira/capacity.sh` (the one remaining bash caller) and
//! the fixtures that stub `$SPIRA_AGENT` keep working unchanged against the shim.
//!
//! Streams: the plain numeric answer (or nothing) goes on stdout; any `log`-style chatter
//! goes on stderr — `capacity_paused() { SPIRA_CAPACITY_LEFT="$(dwarf capacity paused)"; }`
//! then captures only the number, the same separation the old `_dwarf_capacity_paused`
//! seam wrapper already relied on (`capacity_paused >&2; printf '%s' "$SPIRA_CAPACITY_LEFT"`).

use crate::capacity::{self, Paused};
use crate::conf::Conf;
use crate::ports::Exec;
use crate::util;

/// `--rune <name>` anywhere after the verb, removed from the arguments: the verb then acts on
/// that rune's own pause when it signs in from its own directory, else on the default.
fn take_rune(args: &[String]) -> (Vec<String>, Option<String>) {
    match args.iter().position(|a| a == "--rune") {
        Some(i) if i + 1 < args.len() => {
            let mut rest = args.to_vec();
            let name = rest.remove(i + 1);
            rest.remove(i);
            (rest, Some(name))
        }
        _ => (args.to_vec(), None),
    }
}

pub fn run(conf: &Conf, exec: &dyn Exec, now: i64, args: &[String]) -> i32 {
    let (args, rune) = take_rune(args);
    let args = &args[..];
    let verb = args.first().map(String::as_str).unwrap_or("");
    let needs_account = !matches!(verb, "pause-clear" | "pauses");
    let own_dir = match rune.as_deref().filter(|_| needs_account).map(|r| crate::conf::persona_claude_config_dir(r, &conf.s(spira_config::process::TOML_ENV))) {
        Some(Err(why)) => {
            eprintln!("dwarf capacity: {why}");
            return 2;
        }
        Some(Ok(d)) => d,
        None => None,
    };
    let acct = crate::capacity::Account { rune: rune.as_deref().unwrap_or(""), dir: own_dir.as_deref() };
    let pause_file = acct.pause_file(conf);
    match verb {
        "paused" => {
            let v = capacity::check_and_probe(conf, exec, now, &acct);
            for l in &v.log {
                eprintln!("{}", util::log_line(now, l));
            }
            match v.state {
                Paused::Open => 1,
                Paused::Paused(n) => {
                    print!("{n}");
                    0
                }
                Paused::Unknown => {
                    print!("?");
                    0
                }
            }
        }
        "pause-set" => {
            let (Some(at), Some(why)) = (args.get(1), args.get(2)) else {
                eprintln!("usage: dwarf capacity pause-set <epoch> <reason>");
                return 2;
            };
            let at: i64 = at.trim().parse().unwrap_or(0);
            if let Some(line) = capacity::pause_set_in(&pause_file, acct.dir, &conf.ledger(), now, conf.capacity_backoff(), at, why) {
                println!("{}", util::log_line(now, &line));
            }
            0
        }
        "pause-until" => {
            let at = match capacity::read_pause_in(&pause_file, acct.dir) {
                crate::capacity::PauseState::Paused { until, .. } => until,
                _ => 0,
            };
            print!("{at}");
            0
        }
        "pause-why" => match capacity::pause_why_in(&pause_file, acct.dir) {
            Some(w) => {
                print!("{w}");
                0
            }
            None => 1,
        },
        "pauses" => {
            for (rune, until, why, dir) in capacity::rune_pauses(&conf.capacity_pause(), now) {
                println!("{rune}\t{until}\t{why}\t{dir}");
            }
            0
        }
        "pause-clear" => {
            let default = conf.capacity_pause();
            if args.iter().any(|a| a == "--all") {
                let _ = std::fs::remove_file(&default);
                let _ = std::fs::remove_dir_all(capacity::pause_path(&default, "", Some(std::path::Path::new(""))));
            } else if let Some(r) = &rune {
                let _ = std::fs::remove_file(capacity::pause_path(&default, r, Some(std::path::Path::new(""))));
            } else {
                let _ = std::fs::remove_file(&default);
            }
            0
        }
        "reset-at" => {
            let Some(logf) = args.get(1) else {
                eprintln!("usage: dwarf capacity reset-at <logfile>");
                return 2;
            };
            match capacity::reset_at(std::path::Path::new(logf), &conf.trace_mark()) {
                Some(at) => {
                    print!("{at}");
                    0
                }
                None => 1,
            }
        }
        "log-fingerprint" => {
            let Some(f) = args.get(1) else {
                eprintln!("usage: dwarf capacity log-fingerprint <file>");
                return 2;
            };
            match capacity::log_fingerprint(std::path::Path::new(f)) {
                Some(fp) => {
                    print!("{fp}");
                    0
                }
                None => 1,
            }
        }
        "withdrawn-fp" => {
            let Some(id) = args.get(1) else {
                eprintln!("usage: dwarf capacity withdrawn-fp <id>");
                return 2;
            };
            match capacity::withdrawn_fp(&conf.capacity_withdrawn(), id) {
                Some(fp) => {
                    print!("{fp}");
                    0
                }
                None => 1,
            }
        }
        "withdrawn-mark" => {
            let (Some(id), Some(fp), attempt) = (args.get(1), args.get(2), args.get(3)) else {
                eprintln!("usage: dwarf capacity withdrawn-mark <id> <fp> <attempt>");
                return 2;
            };
            let attempt: i64 = attempt.and_then(|a| a.trim().parse().ok()).unwrap_or(0);
            match capacity::withdrawn_mark(&conf.capacity_withdrawn(), id, fp, attempt, now) {
                Ok(()) => 0,
                Err(_) => 1,
            }
        }
        other => {
            eprintln!("dwarf capacity: unknown verb '{other}'");
            2
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ports::Exec;
    use crate::util::Out;
    use std::path::Path;

    struct NoExec;
    impl Exec for NoExec {
        fn exec(&self, _: &str, _: &[String], _: Option<Vec<u8>>, _: Option<&Path>) -> Out {
            unreachable!("resume never probes")
        }
    }

    fn args(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    fn pauses_in(run: &Path) -> Vec<&'static str> {
        ["capacity-pause", "capacity-pause.d/builder", "capacity-pause.d/skuld"].into_iter().filter(|f| run.join(f).exists()).collect()
    }

    fn resumed(a: &[&str]) -> Vec<&'static str> {
        let dir = testkit::TempDir::new("dwarf-capacity-resume");
        std::fs::create_dir_all(dir.path().join("capacity-pause.d")).unwrap();
        for f in ["capacity-pause", "capacity-pause.d/builder", "capacity-pause.d/skuld"] {
            std::fs::write(dir.path().join(f), "9999999999 iso why\n/d\n").unwrap();
        }
        let mut vars = crate::tests::complete_vars();
        vars.insert("SPIRA_RUN".into(), dir.path().display().to_string());
        vars.insert("SPIRA_CAPACITY_PAUSE".into(), dir.path().join("capacity-pause").display().to_string());
        let conf = Conf::new(&crate::seam::Snapshot { vars, ..Default::default() }, Path::new("h/spira"));
        assert_eq!(run(&conf, &NoExec, 1, &args(a)), 0);
        pauses_in(dir.path())
    }

    #[test_id(tqtrga0)]
    #[test]
    fn resume_lifts_the_pause_it_names_and_no_other() {
        assert_eq!(resumed(&["pause-clear"]), ["capacity-pause.d/builder", "capacity-pause.d/skuld"], "bare resume lifts only the default");
        assert_eq!(resumed(&["pause-clear", "--rune", "builder"]), ["capacity-pause", "capacity-pause.d/skuld"]);
        assert!(resumed(&["pause-clear", "--all"]).is_empty());
    }
}
