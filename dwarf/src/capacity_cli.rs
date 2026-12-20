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

/// `--<flag> <value>` anywhere after the verb, removed from the arguments.
fn take_flag(args: &[String], flag: &str) -> (Vec<String>, Option<String>) {
    match args.iter().position(|a| a == flag) {
        Some(i) if i + 1 < args.len() => {
            let mut rest = args.to_vec();
            let name = rest.remove(i + 1);
            rest.remove(i);
            (rest, Some(name))
        }
        _ => (args.to_vec(), None),
    }
}

/// The directory a verb that writes one pause acts on: the rune's only one, or the `--dir` it names
/// among several. `Err` names the list.
fn write_dir(
    rune: &str,
    dirs: &[std::path::PathBuf],
    named: Option<&str>,
) -> Result<Option<std::path::PathBuf>, String> {
    match (dirs, named) {
        ([], _) => Ok(None),
        ([one], None) => Ok(Some(one.clone())),
        (_, Some(n)) => dirs
            .iter()
            .find(|d| d.as_path() == std::path::Path::new(n))
            .cloned()
            .map(Some)
            .ok_or_else(|| {
                format!(
                    "--dir {n} is not one of {rune}'s directories: {}",
                    list(dirs)
                )
            }),
        _ => Err(format!(
            "{rune} signs in on several directories ({}); name one with --dir",
            list(dirs)
        )),
    }
}

fn list(dirs: &[std::path::PathBuf]) -> String {
    dirs.iter()
        .map(|d| d.display().to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

pub fn run(conf: &Conf, exec: &dyn Exec, now: i64, args: &[String]) -> i32 {
    let (args, rune) = take_flag(args, "--rune");
    let (args, named_dir) = take_flag(&args, "--dir");
    let args = &args[..];
    let verb = args.first().map(String::as_str).unwrap_or("");
    let needs_account = !matches!(
        verb,
        "pause-clear" | "pauses" | crate::signed_out::CLEAR_VERB | "sign-ins-out"
    );
    let who = match rune
        .as_deref()
        .filter(|_| needs_account)
        .map(|r| crate::conf::persona_accounts(r, &conf.s(spira_config::process::TOML_ENV)))
    {
        Some(Err(why)) => {
            eprintln!("dwarf capacity: {why}");
            return 2;
        }
        Some(Ok(d)) => d,
        None => Default::default(),
    };
    let dirs = who.scopes();
    let rune_name = rune.as_deref().unwrap_or("");
    let default = conf.capacity_pause();
    let bus = spira_pub::report::Bus::default();
    match verb {
        "paused" => {
            let accts = capacity::accounts(rune_name, &who);
            let mut states = vec![];
            for acct in &accts {
                let v = capacity::check_and_probe(conf, exec, now, acct, &bus);
                for l in &v.log {
                    eprintln!("{}", util::log_line(now, l));
                }
                states.push(v.state);
            }
            match capacity::open_across(&states) {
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
            let dir = match write_dir(rune_name, &dirs, named_dir.as_deref()) {
                Ok(d) => d,
                Err(why) => {
                    eprintln!("dwarf capacity: {why}");
                    return 2;
                }
            };
            let pause_file = capacity::pause_path(&default, rune_name, dir.as_deref());
            if let Some(line) = capacity::pause_set_in(
                &pause_file,
                dir.as_deref(),
                &conf.ledger(),
                now,
                conf.capacity_backoff(),
                at,
                why,
                &bus,
            ) {
                println!("{}", util::log_line(now, &line));
            }
            0
        }
        "pause-until" => {
            let at = match capacity::rune_pause_state(&default, rune_name, &dirs, now) {
                crate::capacity::PauseState::Paused { until, .. } => until,
                _ => 0,
            };
            print!("{at}");
            0
        }
        "pause-why" => match capacity::rune_pause_state(&default, rune_name, &dirs, now) {
            capacity::PauseState::Paused { why, .. } if !why.is_empty() => {
                print!("{why}");
                0
            }
            _ => 1,
        },
        "pauses" => {
            for (rune, until, why, dir) in capacity::rune_pauses(&conf.capacity_pause(), now) {
                println!("{rune}\t{until}\t{why}\t{dir}");
            }
            0
        }
        "pause-clear" => {
            let to = spira_pub::report::Reporter {
                bus: bus.clone(),
                name: "dwarf".into(),
            };
            let lifted: Vec<std::path::PathBuf> = if args.iter().any(|a| a == "--all") {
                std::fs::read_dir(capacity::pause_dir(&default))
                    .into_iter()
                    .flatten()
                    .flatten()
                    .map(|e| e.path())
                    .chain([default.clone()])
                    .collect()
            } else if let Some(r) = &rune {
                capacity::rune_files(&default, r)
            } else {
                vec![default.clone()]
            };
            for f in lifted {
                let _ = std::fs::remove_file(&f);
                spira_pub::standing::capacity(&to, &f);
            }
            if args.iter().any(|a| a == "--all") {
                let _ = std::fs::remove_dir_all(capacity::pause_dir(&default));
            }
            0
        }
        crate::signed_out::CLEAR_VERB => {
            let Some(entry) = args.get(1) else {
                eprintln!("usage: dwarf capacity sign-in-clear <tool>:<sign-in>");
                return 2;
            };
            if crate::signed_out::clear(&default, entry) {
                0
            } else {
                eprintln!("dwarf capacity: {entry} is not out of rotation");
                1
            }
        }
        "sign-ins-out" => {
            for e in crate::signed_out::listed(&default) {
                println!("{e}");
            }
            0
        }
        "reset-at" => {
            let Some(logf) = args.get(1) else {
                eprintln!("usage: dwarf capacity reset-at <saga>");
                return 2;
            };
            match capacity::reset_at(std::path::Path::new(logf), &conf.trace_mark()) {
                Ok(Some(at)) => {
                    print!("{at}");
                    0
                }
                Ok(None) => 1,
                Err(refusal) => {
                    eprintln!("dwarf capacity reset-at: {refusal}");
                    2
                }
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
        [
            "capacity-pause",
            "capacity-pause.d/builder@%d",
            "capacity-pause.d/skuld@%d",
        ]
        .into_iter()
        .filter(|f| run.join(f).exists())
        .collect()
    }

    fn resumed(a: &[&str]) -> Vec<&'static str> {
        let dir = testkit::TempDir::new("dwarf-capacity-resume");
        std::fs::create_dir_all(dir.path().join("capacity-pause.d")).unwrap();
        for f in [
            "capacity-pause",
            "capacity-pause.d/builder@%d",
            "capacity-pause.d/skuld@%d",
        ] {
            std::fs::write(dir.path().join(f), "9999999999 iso why\n/d\n").unwrap();
        }
        let mut vars = crate::tests::complete_vars();
        vars.insert("SPIRA_RUN".into(), dir.path().display().to_string());
        vars.insert(
            "SPIRA_CAPACITY_PAUSE".into(),
            dir.path().join("capacity-pause").display().to_string(),
        );
        let conf = Conf::new(
            &crate::seam::Snapshot {
                vars,
                ..Default::default()
            },
            Path::new("h/spira"),
        );
        assert_eq!(run(&conf, &NoExec, 1, &args(a)), 0);
        pauses_in(dir.path())
    }

    #[test_id(tqtrga0)]
    #[test]
    fn resume_lifts_the_pause_it_names_and_no_other() {
        assert_eq!(
            resumed(&["pause-clear"]),
            ["capacity-pause.d/builder@%d", "capacity-pause.d/skuld@%d"],
            "bare resume lifts only the default"
        );
        assert_eq!(
            resumed(&["pause-clear", "--rune", "builder"]),
            ["capacity-pause", "capacity-pause.d/skuld@%d"]
        );
        assert!(resumed(&["pause-clear", "--all"]).is_empty());
    }

    fn builder_on_two_directories(
        dir: &testkit::TempDir,
    ) -> (Conf, std::path::PathBuf, std::path::PathBuf) {
        let toml = dir.path().join("over.toml");
        let (a, b) = (dir.path().join("acc/a"), dir.path().join("acc/b"));
        std::fs::write(
            &toml,
            format!(
                "[persona.builder]\nmodel = \"m\"\nsign_ins = [\"claude:{}\", \"claude:{}\"]\n",
                a.display(),
                b.display()
            ),
        )
        .unwrap();
        let mut vars = crate::tests::complete_vars();
        vars.insert("SPIRA_RUN".into(), dir.path().display().to_string());
        vars.insert(
            "SPIRA_CAPACITY_PAUSE".into(),
            dir.path().join("capacity-pause").display().to_string(),
        );
        vars.insert(
            spira_config::process::TOML_ENV.into(),
            format!(
                "{}:{}",
                crate::tests::complete_vars()[spira_config::process::TOML_ENV],
                toml.display()
            ),
        );
        (
            Conf::new(
                &crate::seam::Snapshot {
                    vars,
                    ..Default::default()
                },
                Path::new("h/spira"),
            ),
            a,
            b,
        )
    }

    fn write_pause(dir: &testkit::TempDir, rune: &str, account: &Path) {
        let f = spira_config::claude_usage::pause_file(
            &dir.path().join("capacity-pause"),
            rune,
            account,
        );
        std::fs::create_dir_all(f.parent().unwrap()).unwrap();
        std::fs::write(f, format!("{} iso why\n{}\n", 1 + 60, account.display())).unwrap();
    }

    #[test_id(tvjnf57)]
    #[test]
    fn paused_answers_for_the_whole_list_open_while_one_directory_is_and_paused_when_none_is() {
        let dir = testkit::TempDir::new("dwarf-capacity-paused-two");
        let (conf, a, b) = builder_on_two_directories(&dir);
        write_pause(&dir, "builder", &a);
        assert_eq!(
            run(&conf, &NoExec, 1, &args(&["paused", "--rune", "builder"])),
            1,
            "B is open"
        );
        write_pause(&dir, "builder", &b);
        assert_eq!(
            run(&conf, &NoExec, 1, &args(&["paused", "--rune", "builder"])),
            0,
            "both paused"
        );
    }

    #[test_id(t1wdf7n)]
    #[test]
    fn pauses_lists_one_row_per_directory_and_pause_clear_removes_every_file_of_the_rune() {
        let dir = testkit::TempDir::new("dwarf-capacity-clear-two");
        let (conf, a, b) = builder_on_two_directories(&dir);
        write_pause(&dir, "builder", &a);
        write_pause(&dir, "builder", &b);
        write_pause(&dir, "skuld", &a);
        let rows = capacity::rune_pauses(&conf.capacity_pause(), 1);
        assert_eq!(
            rows.iter()
                .filter(|r| r.0 == "builder")
                .map(|r| r.3.clone())
                .collect::<Vec<_>>(),
            [a.display().to_string(), b.display().to_string()]
        );
        assert_eq!(
            run(
                &conf,
                &NoExec,
                1,
                &args(&["pause-clear", "--rune", "builder"])
            ),
            0
        );
        let left = capacity::rune_pauses(&conf.capacity_pause(), 1);
        assert_eq!(
            left.iter().map(|r| r.0.as_str()).collect::<Vec<_>>(),
            ["skuld"]
        );
    }

    #[test_id(tqk5a0v)]
    #[test]
    fn pause_set_on_a_rune_with_two_directories_needs_dir_and_writes_only_that_directorys_file() {
        let dir = testkit::TempDir::new("dwarf-capacity-two");
        let (conf, a, b) = builder_on_two_directories(&dir);
        assert_eq!(
            run(
                &conf,
                &NoExec,
                1,
                &args(&["pause-set", "--rune", "builder", "99999999999", "why"])
            ),
            2,
            "no --dir names the list"
        );
        assert_eq!(
            run(
                &conf,
                &NoExec,
                1,
                &args(&[
                    "pause-set",
                    "--rune",
                    "builder",
                    "--dir",
                    dir.path().join("acc/z").to_str().unwrap(),
                    "99999999999",
                    "why"
                ])
            ),
            2
        );
        assert!(!dir.path().join("capacity-pause.d").exists());
        assert_eq!(
            run(
                &conf,
                &NoExec,
                1,
                &args(&[
                    "pause-set",
                    "--rune",
                    "builder",
                    "--dir",
                    b.to_str().unwrap(),
                    "99999999999",
                    "why"
                ])
            ),
            0
        );
        let key = |d: &Path| {
            spira_config::claude_usage::pause_file(&dir.path().join("capacity-pause"), "builder", d)
        };
        assert!(key(&b).exists() && !key(&a).exists());
        assert_eq!(
            run(
                &conf,
                &NoExec,
                1,
                &args(&["pause-until", "--rune", "builder"])
            ),
            0,
            "paused on one directory only: not paused"
        );
    }
}
