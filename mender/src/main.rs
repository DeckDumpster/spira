//! mender — what a mender dwarf is given and how it answers (see the library). Run through
//! `work mender <verb> <spec> ...`; `<spec>` is the failure spec the calls carries.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;
use std::io::Read;
use std::process::Command;

use mender::probe::{ProbeAnswer, ProbeRequest};
use mender::verbs::{self, World};

const USAGE: &str = "mender hold read <spec> | hold verdict <spec> <split|missing-input|harness|rewrite> --detail <text> [--default <text>] --evidence <text> (diagnosis on stdin) | death <log|pressure|gates|sccache> <spec> | death verdict <spec> <branch|host|unsure> [--evidence <text>] (diagnosis on stdin) | start <spec> | pack <spec> | diff <spec> <bead> | bead <id> | members <spec> | failures <spec> | passes <spec> | verdicts <spec> | landing <spec> | paths <spec> | attribution <spec> | rerun <spec> --without <id>[,<id>…] | move <spec> <bead> <commit> | triaged <spec> | diagnose <spec> [<environment|flaky|return|unsure> [--member <bead>]...] (text on stdin) | outcome <spec> <mended|environment|flaky|return|unsure|unreached> [--checks <text>] [--member <bead>]... [--alone] [--cause test-outside --test <id>...] (diagnosis on stdin)";

struct Real;

impl World for Real {
    fn lc(&self, args: &[&str]) -> (i32, String) {
        let bin = match spira_store::lc_call::lc_bin() {
            Ok(b) => b,
            Err(e) => return (2, e),
        };
        let mut cmd = Command::new(bin);
        cmd.args(args);
        spira_store::lc_call::run_bounded(cmd, spira_store::lc_call::LC_TIMEOUT)
    }

    fn git(&self, repo: &str, args: &[&str]) -> Result<String, String> {
        let out = spira_config::bounded::bounded("git")
            .arg("-C")
            .arg(repo)
            .args(args)
            .output()
            .map_err(|e| format!("git: {e}"))?;
        match out.status.success() {
            true => Ok(String::from_utf8_lossy(&out.stdout).into_owned()),
            false => Err(format!(
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            )),
        }
    }

    fn read(&self, path: &str) -> Result<String, String> {
        std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))
    }

    fn deadline_secs(&self) -> Result<u64, String> {
        spira_config::process::cfg_parse("SPIRA_MENDER_DEADLINE_SECS")
    }

    fn now(&self) -> i64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
    }

    fn sleep(&self, secs: u64) {
        std::thread::sleep(std::time::Duration::from_secs(secs));
    }

    fn count(&self, name: &str, value: u64) {
        mender::telemetry::count(&mender::telemetry::sink(), name, value);
    }

    fn probe_request(&self, dir: &str, id: &str, req: &ProbeRequest) -> Result<(), String> {
        let text = req.to_json();
        std::fs::create_dir_all(dir).map_err(|e| format!("{dir}: {e}"))?;
        let (tmp, to) = (format!("{dir}/{id}.req.tmp"), format!("{dir}/{id}.req"));
        std::fs::write(&tmp, text)
            .and_then(|()| std::fs::rename(&tmp, &to))
            .map_err(|e| format!("{to}: {e}"))
    }

    fn probe_answer(&self, dir: &str, id: &str) -> Result<Option<ProbeAnswer>, String> {
        let path = format!("{dir}/{id}.ans");
        match std::fs::read_to_string(&path) {
            Ok(text) => ProbeAnswer::from_json(&text)
                .map(Some)
                .map_err(|e| format!("{path}: {e}")),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("{path}: {e}")),
        }
    }

    fn cargo_metadata(&self, dir: &str) -> Result<String, String> {
        // EXTERNAL: cargo — the workspace's package graph
        let out = spira_config::bounded::bounded("cargo")
            .current_dir(dir)
            .args([
                "metadata",
                "--format-version",
                "1",
                "--no-deps",
                "--offline",
            ])
            .output()
            .map_err(|e| format!("cargo metadata: {e}"))?;
        match out.status.success() {
            true => Ok(String::from_utf8_lossy(&out.stdout).into_owned()),
            false => Err(format!(
                "cargo metadata in {dir} failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            )),
        }
    }

    fn wiki(&self) -> Result<String, String> {
        spira_config::process::cfg("SPIRA_WIKI").and_then(|w| {
            if w.is_empty() {
                Err("SPIRA_WIKI is empty".into())
            } else {
                Ok(w)
            }
        })
    }
}

fn stdin() -> String {
    let mut s = String::new();
    let _ = std::io::stdin().read_to_string(&mut s);
    s
}

#[derive(Default)]
struct Flags<'a> {
    checks: Option<&'a str>,
    members: Vec<&'a str>,
    cause: Option<&'a str>,
    tests: Vec<&'a str>,
    alone: bool,
}

fn outcome_flags<'a>(flags: &[&'a str]) -> Result<Flags<'a>, String> {
    let mut out = Flags::default();
    let mut it = flags.iter();
    while let Some(flag) = it.next() {
        let value = |it: &mut std::slice::Iter<'_, &'a str>| -> Result<&'a str, String> {
            let v = *it
                .next()
                .ok_or_else(|| format!("outcome: {flag} needs a value"))?;
            if v.trim().is_empty() {
                return Err(format!("outcome: {flag} is empty"));
            }
            Ok(v)
        };
        match *flag {
            "--checks" => out.checks = Some(value(&mut it)?),
            "--member" => out.members.push(value(&mut it)?),
            "--cause" => out.cause = Some(value(&mut it)?),
            "--test" => out.tests.push(value(&mut it)?),
            "--alone" => out.alone = true,
            other => return Err(format!("outcome: unknown flag {other:?}; usage: {USAGE}")),
        }
    }
    Ok(out)
}

fn provisional_members<'a>(flags: &[&'a str]) -> Result<Vec<&'a str>, String> {
    let f = outcome_flags(flags)?;
    if f.checks.is_some() || f.alone {
        return Err("--checks and --alone belong to an outcome, not a leaning".into());
    }
    if f.cause.is_some() || !f.tests.is_empty() {
        return Err("--cause belongs to an outcome, not a leaning".into());
    }
    Ok(f.members)
}

fn run(args: &[String]) -> Result<String, String> {
    let a: Vec<&str> = args.iter().map(String::as_str).collect();
    let w = Real;
    match a.as_slice() {
        ["start", spec] => verbs::start(&w, spec),
        ["pack", spec] => verbs::pack(&w, spec),
        ["diff", spec, bead] => verbs::diff(&w, spec, bead),
        ["bead", id] => verbs::bead(&w, id),
        ["paths", spec] => verbs::paths(&w, spec),
        ["attribution", spec] => mender::attribution::attribution(&w, spec),
        ["rerun", spec, "--without", ids] => verbs::rerun(
            &w,
            spec,
            &ids.split(',').filter(|i| !i.is_empty()).collect::<Vec<_>>(),
        ),
        ["members", spec] => verbs::round_members(&w, spec),
        ["failures", spec] => verbs::failures(&w, spec),
        ["passes", spec] => verbs::passes(&w, spec),
        ["verdicts", spec] => verbs::verdicts(&w, spec),
        ["landing", spec] => verbs::landing(&w, spec),
        ["hold", rest @ ..] => mender::hold::run(
            rest,
            u64::try_from(w.now()).unwrap_or(0),
            &if rest.first() == Some(&"verdict") {
                stdin()
            } else {
                String::new()
            },
        ),
        ["death", rest @ ..] => mender::death::run(
            rest,
            u64::try_from(w.now()).unwrap_or(0),
            &if rest.first() == Some(&"verdict") {
                stdin()
            } else {
                String::new()
            },
        ),
        ["move", spec, bead, commit] => {
            let run = spira_config::process::cfg("SPIRA_RUN")?;
            mender::moves::move_member(&w, std::path::Path::new(&run), spec, bead, commit)
        }
        ["triaged", spec] => verbs::triaged(&w, spec),
        ["diagnose", spec] => verbs::diagnose(&w, spec, &stdin()),
        ["diagnose", spec, kind, flags @ ..] => {
            let members = provisional_members(flags)?;
            verbs::provisional(&w, spec, kind, &stdin(), &members)
        }
        ["outcome", spec, kind, flags @ ..] => {
            let f = outcome_flags(flags)?;
            let cause = verbs::Cause {
                name: f.cause,
                tests: &f.tests,
            };
            let said = verbs::Said {
                checks: f.checks,
                members: &f.members,
                alone: f.alone,
            };
            verbs::finish_caused(&w, spec, kind, &stdin(), &said, &cause)
        }
        _ => Err(format!("usage: {USAGE}")),
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = mender::telemetry::run(
        &mender::telemetry::sink(),
        args.first().map(String::as_str),
        || match run(&args) {
            Ok(out) => {
                println!("{out}");
                0
            }
            Err(e) => {
                eprintln!("mender: {e}");
                2
            }
        },
    );
    if code != 0 {
        std::process::exit(code);
    }
}

#[cfg(test)]
mod tests {
    use super::{outcome_flags, provisional_members};

    #[test_id(tbqja5o)]
    #[test]
    fn a_provisional_verdict_takes_members_and_refuses_checks() {
        assert_eq!(
            provisional_members(&["--member", "sp-a"]).unwrap(),
            vec!["sp-a"]
        );
        assert!(provisional_members(&[]).unwrap().is_empty());
        assert!(provisional_members(&["--checks", "x"])
            .unwrap_err()
            .contains("not a leaning"));
    }

    #[test_id(tbwp7rv)]
    #[test]
    fn outcome_flags_collect_each_member() {
        assert_eq!(
            outcome_flags(&["--member", "sp-a", "--member", "sp-b"])
                .unwrap()
                .members,
            vec!["sp-a", "sp-b"]
        );
    }

    #[test_id(tnjiz85)]
    #[test]
    fn outcome_flags_refuse_a_missing_or_empty_value_and_an_unknown_flag() {
        assert!(outcome_flags(&["--checks"]).is_err());
        assert!(outcome_flags(&["--checks", " "]).is_err());
        assert!(outcome_flags(&["--ask", "a1"]).is_err());
        assert!(outcome_flags(&["--tips", "x"]).is_err());
    }
}
