//! Argument parsing (DESIGN.md §2.1). Usage errors carry testenv-batch.sh's own messages,
//! because callers (batcher-cut) read some of them off stderr.

use crate::record::Mode;

pub const USAGE: &str = "usage: testenv [--mode parallel|serial] [--suites <list|->] [--profile <p>] [--direct] [--artifacts <dir>] [--deadline <secs>] [--repeat-reason <why>] [--tests <name>[,<name>...]] [--crates <crate>[,<crate>...]] [--runner container|sandbox] [--nested-containers <name>[,<name>...]] [--record <path>] [--share-keep <key> | --share <key> | --share-publish <key>] [--report [N]] <branch> [<repo-name>]";

/// Where the explicit suite list comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SuitesArg {
    List(String),
    Stdin,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunArgs {
    pub mode: Mode,
    pub suites: Option<SuitesArg>,
    pub profile: String,
    /// `--deadline S`: hard wall-clock budget for the suite phase (DESIGN.md D7).
    pub deadline: Option<u64>,
    /// `--artifacts DIR`: test these prebuilt executables, build nothing (DESIGN.md D8).
    /// As given; relative paths resolve against the caller's directory.
    pub artifacts: Option<String>,
    /// `--repeat-reason WHY`: a first check of a tip is not a retry of a cached red; the
    /// argument form of `SPIRA_VERDICT_REPEAT_CONSIDERED`, which it outranks.
    pub repeat_reason: Option<String>,
    /// `--tests a,b`: the unit-tests tier runs only the Rust tests whose names contain one of
    /// these, cargo test's own filter; None runs every test of the selected crates.
    pub tests: Option<Vec<String>>,
    /// `--crates a,b`: the unit-tests tier runs exactly these workspace crates, whatever the
    /// diff touches; None derives them from the diff.
    pub crates: Option<Vec<String>>,
    /// `--runner container|sandbox`: this run's unit runner, outranking
    /// `SPIRA_TESTENV_UNIT_RUNNER` (sp-yx0yu9).
    pub runner: Option<crate::sandbox::Runner>,
    /// `--nested-containers a,b`: these tests are marked as needing nested containers, so the
    /// run is in a container that can run them. Empty runs by the sandbox rule.
    pub nested_containers: Vec<String>,
    /// `--bare-tip`: test the branch tip alone, not merged onto the landing ref (sp-5zz517);
    /// for a red-first run, which must see the old base exactly.
    pub bare_tip: bool,
    /// `--direct`: the unit tier selects the touched crates and their direct dependents, not
    /// every transitive one; the gate and the round never pass it.
    pub direct: bool,
    /// `--record PATH`: where a unit run leaves its [`gate::unitrecord::UnitRecord`] as JSON.
    pub record: Option<String>,
    /// `--share-keep K` / `--share K`: run in the named share (a foreign repository's one
    /// checkout and overlay upper), leaving it for the next call or finishing it.
    pub share: Option<crate::foreign::Share>,
    /// `--share-publish K`: run no tier; merge the share an earlier `--share-keep` left.
    pub share_publish: Option<String>,
    pub branch: String,
    pub repo: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Invocation {
    Report(usize),
    Run(Box<RunArgs>),
}

/// A usage error: message lines for stderr; exit status 2.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageError(pub Vec<String>);

fn err(lines: &[&str]) -> UsageError {
    UsageError(lines.iter().map(|s| s.to_string()).collect())
}

fn a_key(flag: &str, v: &str) -> Result<String, UsageError> {
    let key = crate::foreign::sanitise(v);
    if v.is_empty() {
        return Err(UsageError(vec![format!(
            "batch: {flag} needs a non-empty key"
        )]));
    }
    Ok(key)
}

pub fn parse(args: &[String]) -> Result<Invocation, UsageError> {
    let mut mode = "parallel".to_string();
    let mut suites: Option<String> = None;
    let mut profile: Option<String> = None;
    let mut bare_tip = false;
    let mut direct = false;
    let mut report: Option<usize> = None;
    let mut deadline: Option<u64> = None;
    let mut artifacts: Option<String> = None;
    let mut repeat_reason: Option<String> = None;
    let mut tests: Option<Vec<String>> = None;
    let mut crates: Option<Vec<String>> = None;
    let mut runner: Option<crate::sandbox::Runner> = None;
    let mut nested_containers: Vec<String> = Vec::new();
    let mut record: Option<String> = None;
    let mut share_keep: Option<String> = None;
    let mut share_end: Option<String> = None;
    let mut share_publish: Option<String> = None;
    let mut i = 0;
    let parse_deadline = |v: &str| -> Result<u64, UsageError> {
        v.parse::<u64>()
            .ok()
            .filter(|n| *n > 0 && v.chars().all(|c| c.is_ascii_digit()))
            .ok_or_else(|| {
                UsageError(vec![format!(
                    "batch: --deadline needs a positive number of seconds, got: {v}"
                )])
            })
    };
    let parse_tests = |v: &str| -> Result<Vec<String>, UsageError> {
        let names: Vec<String> = v.split(',').map(str::to_string).collect();
        if names.iter().all(|n| {
            !n.is_empty()
                && n.chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == ':')
        }) {
            Ok(names)
        } else {
            Err(UsageError(vec![format!(
                "batch: --tests needs comma-separated Rust test names (letters, digits, _ and ::), got: {v}"
            )]))
        }
    };
    let parse_crates = |v: &str| -> Result<Vec<String>, UsageError> {
        let names: Vec<String> = v.split(',').map(str::to_string).collect();
        if names.iter().all(|n| {
            !n.is_empty()
                && n.chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        }) {
            Ok(names)
        } else {
            Err(UsageError(vec![format!(
                "batch: --crates needs comma-separated crate names, got: {v}"
            )]))
        }
    };
    let set_suites = |suites: &mut Option<String>, v: String| -> Result<(), UsageError> {
        if suites.is_some() {
            return Err(err(&["batch: --suites may only be given once"]));
        }
        *suites = Some(v);
        Ok(())
    };
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            "--mode"
            | "--suites"
            | "--profile"
            | "--deadline"
            | "--artifacts"
            | "--repeat-reason"
            | "--tests"
            | "--crates"
            | "--runner"
            | "--nested-containers"
            | "--record"
            | "--share-keep"
            | "--share"
            | "--share-publish" => {
                let v = args
                    .get(i + 1)
                    .cloned()
                    .ok_or_else(|| UsageError(vec![format!("batch: {a} requires an argument")]))?;
                match a {
                    "--mode" => mode = v,
                    "--suites" => set_suites(&mut suites, v)?,
                    "--deadline" => deadline = Some(parse_deadline(&v)?),
                    "--artifacts" => artifacts = Some(v),
                    "--record" => record = Some(v).filter(|p| !p.is_empty()),
                    "--share-keep" => share_keep = Some(v),
                    "--share" => share_end = Some(v),
                    "--share-publish" => share_publish = Some(v),
                    "--repeat-reason" => repeat_reason = Some(v),
                    "--tests" => tests = Some(parse_tests(&v)?),
                    "--crates" => crates = Some(parse_crates(&v)?),
                    "--nested-containers" => nested_containers = parse_tests(&v)?,
                    "--runner" => {
                        runner = Some(
                            crate::sandbox::Runner::parse(&v)
                                .map_err(|e| UsageError(vec![format!("batch: --runner: {e}")]))?,
                        )
                    }
                    _ => profile = Some(v),
                }
                i += 2;
            }
            "--bare-tip" => {
                bare_tip = true;
                i += 1;
            }
            "--direct" => {
                direct = true;
                i += 1;
            }
            "--report" => {
                match args.get(i + 1).and_then(|v| {
                    v.parse::<usize>()
                        .ok()
                        .filter(|_| v.starts_with(|c: char| c.is_ascii_digit()))
                }) {
                    Some(n) => {
                        report = Some(n);
                        i += 2;
                    }
                    None => {
                        report = Some(20);
                        i += 1;
                    }
                }
            }
            "--" => {
                i += 1;
                break;
            }
            _ if a.starts_with("--mode=") => {
                mode = a["--mode=".len()..].to_string();
                i += 1;
            }
            _ if a.starts_with("--suites=") => {
                set_suites(&mut suites, a["--suites=".len()..].to_string())?;
                i += 1;
            }
            _ if a.starts_with("--profile=") => {
                profile = Some(a["--profile=".len()..].to_string());
                i += 1;
            }
            _ if a.starts_with("--artifacts=") => {
                artifacts = Some(a["--artifacts=".len()..].to_string());
                i += 1;
            }
            _ if a.starts_with("--tests=") => {
                tests = Some(parse_tests(&a["--tests=".len()..])?);
                i += 1;
            }
            _ if a.starts_with("--crates=") => {
                crates = Some(parse_crates(&a["--crates=".len()..])?);
                i += 1;
            }
            _ if a.starts_with("--deadline=") => {
                deadline = Some(parse_deadline(&a["--deadline=".len()..])?);
                i += 1;
            }
            _ if a.starts_with("--report=") => {
                report = Some(a["--report=".len()..].parse().map_err(|_| {
                    UsageError(vec![format!("batch: --report needs a number, got: {a}")])
                })?);
                i += 1;
            }
            _ if a.starts_with('-') && a.len() > 1 => {
                return Err(UsageError(vec![
                    format!("batch: unknown option: {a}"),
                    USAGE.to_string(),
                ]));
            }
            _ => break,
        }
    }
    if let Some(n) = report {
        return Ok(Invocation::Report(n));
    }
    let mode = Mode::parse(&mode).ok_or_else(|| {
        UsageError(vec![format!(
            "batch: --mode must be parallel or serial, got: {mode}"
        )])
    })?;
    let rest = &args[i..];
    let branch = rest
        .first()
        .filter(|b| !b.is_empty())
        .cloned()
        .ok_or_else(|| err(&[USAGE]))?;
    let repo = rest.get(1).filter(|r| !r.is_empty()).cloned();
    if let Some(a) = &artifacts {
        if a.is_empty() {
            return Err(err(&["batch: --artifacts needs a directory"]));
        }
        if profile.is_some() {
            return Err(err(&[
                "batch: --artifacts tests prebuilt executables and builds nothing; it cannot be combined with --profile",
            ]));
        }
    }
    if crates.is_some() && direct {
        return Err(err(&["batch: --crates names the crates to run and --direct narrows the diff's; they cannot be combined"]));
    }
    if share_publish.is_some() && (share_keep.is_some() || share_end.is_some()) {
        return Err(err(&["batch: --share-publish is exclusive with --share and --share-keep: it finishes a kept share and runs no tier"]));
    }
    let share_publish = share_publish
        .map(|k| a_key("--share-publish", &k))
        .transpose()?;
    let share = match (share_keep, share_end) {
        (Some(_), Some(_)) => return Err(err(&["batch: --share and --share-keep are exclusive: a call either keeps its share or finishes it"])),
        (Some(k), None) => Some((a_key("--share-keep", &k)?, true)),
        (None, Some(k)) => Some((a_key("--share", &k)?, false)),
        (None, None) => None,
    }
    .map(|(key, keep)| crate::foreign::Share { key, keep });
    let profile = profile.unwrap_or_else(|| "dev".into());
    if profile.is_empty()
        || !profile
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(UsageError(vec![format!(
            "batch: --profile must be a cargo profile name, got: {profile}"
        )]));
    }
    let suites = suites.filter(|s| !s.is_empty()).map(|s| {
        if s == "-" {
            SuitesArg::Stdin
        } else {
            SuitesArg::List(s)
        }
    });
    Ok(Invocation::Run(Box::new(RunArgs {
        mode,
        suites,
        profile,
        bare_tip,
        direct,
        deadline,
        artifacts,
        repeat_reason,
        tests,
        crates,
        runner,
        nested_containers,
        record,
        share,
        share_publish,
        branch,
        repo,
    })))
}

/// Refuses the first of `named` that is not one of the workspace `members`, naming it.
pub fn check_crates(named: &[String], members: &[&str]) -> Result<(), String> {
    match named.iter().find(|n| !members.contains(&n.as_str())) {
        Some(n) => Err(format!("--crates: {n} is not a workspace member")),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(a: &[&str]) -> Result<Invocation, UsageError> {
        parse(&a.iter().map(|s| s.to_string()).collect::<Vec<_>>())
    }
    fn run(a: &[&str]) -> RunArgs {
        match p(a).unwrap() {
            Invocation::Run(r) => *r,
            other => panic!("{other:?}"),
        }
    }

    #[test_id(tr3ipt6)]
    #[test]
    fn a_share_flag_names_the_share_and_whether_it_is_kept() {
        let k = run(&["--share-keep", "a/b", "b"]).share.unwrap();
        assert_eq!((k.key.as_str(), k.keep), ("a_b", true));
        let e = run(&["--share", "k", "b"]).share.unwrap();
        assert_eq!((e.key.as_str(), e.keep), ("k", false));
        assert_eq!(run(&["b"]).share, None);
    }

    #[test_id(tthyc18)]
    #[test]
    fn share_publish_parses_and_is_refused_beside_either_share_flag() {
        assert_eq!(
            run(&["--share-publish", "k", "b"]).share_publish.as_deref(),
            Some("k")
        );
        assert_eq!(run(&["b"]).share_publish, None);
        for other in ["--share", "--share-keep"] {
            let UsageError(lines) = p(&["--share-publish", "k", other, "k", "b"]).unwrap_err();
            assert!(
                lines[0].contains("--share-publish") && lines[0].contains(other),
                "{lines:?}"
            );
        }
    }

    #[test_id(tar4t5g)]
    #[test]
    fn share_with_share_keep_is_refused_naming_both() {
        let UsageError(lines) = p(&["--share", "k", "--share-keep", "k", "b"]).unwrap_err();
        assert!(
            lines[0].contains("--share") && lines[0].contains("--share-keep"),
            "{lines:?}"
        );
    }

    #[test_id(tn9g5al)]
    #[test]
    fn record_is_taken_from_its_flag() {
        assert_eq!(run(&["--record", "p", "b"]).record.as_deref(), Some("p"));
        assert_eq!(run(&["b"]).record, None);
    }

    #[test_id(tvim5a9)]
    #[test]
    fn repeat_reason_is_taken_from_its_flag() {
        assert_eq!(
            run(&["--repeat-reason", "first check of this tip", "b"])
                .repeat_reason
                .as_deref(),
            Some("first check of this tip")
        );
        assert_eq!(run(&["b"]).repeat_reason, None);
    }

    #[test_id(t9804tt)]
    #[test]
    fn direct_is_taken_from_its_flag_and_is_off_without_it() {
        assert!(run(&["--direct", "b"]).direct);
        assert!(!run(&["b"]).direct);
    }

    #[test_id(txpxbza)]
    #[test]
    fn defaults_are_parallel_dev_diff() {
        let r = run(&["spira/sp-x"]);
        assert_eq!(r.mode, Mode::Parallel);
        assert_eq!(r.profile, "dev");
        assert_eq!(r.suites, None);
        assert_eq!(r.branch, "spira/sp-x");
        assert_eq!(r.repo, None);
    }

    #[test_id(tyx87uv)]
    #[test]
    fn the_profile_flag_is_taken_and_a_repo_may_follow_the_branch() {
        let r = run(&["--profile=release", "b", "srv/repo"]);
        assert_eq!(r.profile, "release");
        assert_eq!(r.repo.as_deref(), Some("srv/repo"));
    }

    #[test_id(tmfjhvi)]
    #[test]
    fn stdin_suites_and_equals_forms() {
        let r = run(&["--mode=serial", "--suites=-", "HEAD"]);
        assert_eq!(r.mode, Mode::Serial);
        assert_eq!(r.suites, Some(SuitesArg::Stdin));
    }

    #[test_id(tx5z2px)]
    #[test]
    fn suites_twice_is_refused() {
        let e = p(&["--suites", "a", "--suites=b", "x"]).unwrap_err();
        assert_eq!(e.0, vec!["batch: --suites may only be given once"]);
    }

    #[test_id(tdd6n4r)]
    #[test]
    fn unknown_option_names_it_and_prints_usage() {
        let e = p(&["--frobnicate", "x"]).unwrap_err();
        assert_eq!(e.0[0], "batch: unknown option: --frobnicate");
        assert_eq!(e.0[1], USAGE);
    }

    #[test_id(t62vhav)]
    #[test]
    fn bad_mode_and_missing_branch_are_usage_errors() {
        assert!(p(&["--mode", "fast", "x"]).unwrap_err().0[0]
            .contains("--mode must be parallel or serial"));
        assert_eq!(p(&[]).unwrap_err().0, vec![USAGE.to_string()]);
        assert!(p(&["--mode"]).is_err());
    }

    #[test_id(tuehm0i)]
    #[test]
    fn report_takes_an_optional_number() {
        assert_eq!(p(&["--report"]).unwrap(), Invocation::Report(20));
        assert_eq!(p(&["--report", "5"]).unwrap(), Invocation::Report(5));
        assert_eq!(p(&["--report=7"]).unwrap(), Invocation::Report(7));
        assert_eq!(p(&["--report", "HEAD"]).unwrap(), Invocation::Report(20));
    }

    #[test_id(t7rbmfr)]
    #[test]
    fn deadline_is_optional_and_must_be_positive_seconds() {
        assert_eq!(run(&["b"]).deadline, None);
        assert_eq!(run(&["--deadline", "300", "b"]).deadline, Some(300));
        assert_eq!(
            run(&["--deadline=60", "--suites", "a", "b"]).deadline,
            Some(60)
        );
        for bad in ["0", "-5", "5s", "", "+3"] {
            let e = p(&["--deadline", bad, "b"]).unwrap_err();
            assert!(
                e.0[0].contains("--deadline needs a positive number"),
                "{bad}"
            );
        }
        assert!(p(&["--deadline"]).is_err());
    }

    #[test_id(tnbxzs5)]
    #[test]
    fn artifacts_is_optional_and_excludes_a_build_profile() {
        assert_eq!(run(&["b"]).artifacts, None);
        assert_eq!(
            run(&["--artifacts", "bin", "--suites", "-", "sha"])
                .artifacts
                .as_deref(),
            Some("bin")
        );
        assert_eq!(
            run(&["--artifacts=x/y", "b"]).artifacts.as_deref(),
            Some("x/y")
        );
        for bad in [
            &["--artifacts", "bin", "--profile", "release", "b"][..],
            &["--artifacts=", "b"][..],
        ] {
            assert!(p(bad).unwrap_err().0[0].contains("--artifacts"), "{bad:?}");
        }
        assert!(p(&["--artifacts"]).is_err());
    }

    #[test_id(tmjo9kt)]
    #[test]
    fn tests_takes_comma_separated_test_names_and_refuses_anything_else() {
        assert_eq!(run(&["b"]).tests, None);
        assert_eq!(
            run(&["--tests", "one_name", "b"]).tests,
            Some(vec!["one_name".to_string()])
        );
        assert_eq!(
            run(&["--tests=a::b,c", "b"]).tests,
            Some(vec!["a::b".to_string(), "c".to_string()])
        );
        for bad in ["", "a,,b", "a b", "--x", "a;rm"] {
            let e = p(&["--tests", bad, "b"]).unwrap_err();
            assert!(e.0[0].contains("--tests needs comma-separated"), "{bad}");
        }
        assert!(p(&["--tests"]).is_err());
    }

    #[test_id(tkn571w)]
    #[test]
    fn profile_names_are_checked() {
        assert!(p(&["--profile", "../x", "b"]).is_err());
    }

    #[test_id(to81nje)]
    #[test]
    fn crates_takes_comma_separated_names_and_is_refused_with_direct() {
        assert_eq!(
            run(&["--crates", "mail,queue", "br"]).crates,
            Some(vec!["mail".to_string(), "queue".to_string()])
        );
        assert_eq!(
            run(&["--crates=mail", "br"]).crates,
            Some(vec!["mail".to_string()])
        );
        assert_eq!(run(&["br"]).crates, None);
        assert!(p(&["--crates", "a,,b", "br"]).is_err());
        let e = p(&["--crates", "mail", "--direct", "br"]).unwrap_err();
        assert!(
            e.0[0].contains("--crates") && e.0[0].contains("--direct"),
            "{e:?}"
        );
    }

    #[test_id(tgsmg33)]
    #[test]
    fn an_unknown_crate_is_refused_naming_it() {
        let named = ["mail".to_string(), "nosuch".to_string()];
        let e = check_crates(&named, &["mail", "queue"]).unwrap_err();
        assert!(e.contains("nosuch"), "{e}");
        assert!(check_crates(&named[..1], &["mail", "queue"]).is_ok());
    }
}
