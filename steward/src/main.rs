//! `steward brief-check <checkout>` | `steward depart <item>` | `steward look <repo> <ref> <screen>... [--widths <w>,<w>...]` | `steward rule <repo> --ask <ask-id> --brief-file <path>` | `steward overrule <item> "<why>"`.

use steward::{brief, cli, departure, overrule, rule};

const USAGE: &str = "usage: steward brief-check <checkout> | steward look <repo> <ref> <screen>... [--widths <w>,<w>...] | steward rule <repo> --ask <ask-id> --brief-file <path> | steward depart <item> | steward overrule <item> \"<why>\" [--ask <ask-id>] [--draft <title>] [--ruling-item <item-id>] | steward machinery <tables|topics|tasks|verbs|keys> [--checkout <dir>]";

fn flag<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .map(String::as_str)
}

fn brief_check(args: &[String]) -> i32 {
    let [checkout] = args else {
        eprintln!("{USAGE}");
        return rule::CANNOT_TELL;
    };
    let faults = brief::check_tree(std::path::Path::new(checkout));
    for f in &faults {
        println!("{f}");
    }
    i32::from(!faults.is_empty())
}

fn rule_verb(args: &[String]) -> i32 {
    let usage = || {
        eprintln!("{USAGE}");
        rule::CANNOT_TELL
    };
    let [repo, rest @ ..] = args else {
        return usage();
    };
    let known = ["--ask", "--brief-file"];
    if repo.starts_with("--")
        || rest.len() % 2 != 0
        || rest.iter().step_by(2).any(|f| !known.contains(&f.as_str()))
    {
        return usage();
    }
    let (Some(ask), Some(file)) = (flag(rest, "--ask"), flag(rest, "--brief-file")) else {
        return usage();
    };
    let text = match std::fs::read_to_string(file) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("steward rule: cannot read {file}: {e}");
            return rule::CANNOT_TELL;
        }
    };
    let real = match steward::real::Real::for_repo(repo) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("steward rule: {e}");
            return rule::CANNOT_TELL;
        }
    };
    match rule::run(&real, repo, ask, &text) {
        Ok(rule::Ruled::Submitted { item, branch, kept }) => {
            println!("ruled: {item} submitted on {branch} to the queue of {repo}");
            for entry in kept {
                println!("kept, though the brief file does not list it: {entry}");
            }
            0
        }
        Ok(rule::Ruled::Already { item, state }) => {
            println!("already ruled: {item} is {state}");
            0
        }
        Err(f) => {
            eprintln!("steward rule: {f}");
            f.exit()
        }
    }
}

fn depart_verb(args: &[String]) -> i32 {
    let [item] = args else {
        eprintln!("{USAGE}");
        return rule::CANNOT_TELL;
    };
    let found = steward::real::repo_of(item).and_then(|repo| steward::real::Real::for_repo(&repo));
    let real = match found {
        Ok(r) => r,
        Err(e) => {
            eprintln!("steward depart: cannot tell: {e}");
            return rule::CANNOT_TELL;
        }
    };
    match departure::run(&real, &real.repo, item) {
        Ok(departure::Outcome::Entered(branch)) => {
            println!(
                "entered: the departure of {item} is submitted on {branch} to the queue of {}",
                real.repo
            );
            0
        }
        Ok(departure::Outcome::Already(why)) => {
            println!("already entered: {why}");
            0
        }
        Err(f) => {
            eprintln!("steward depart: {f}");
            f.exit()
        }
    }
}

fn overrule_verb(args: &[String]) -> i32 {
    let [item, why, rest @ ..] = args else {
        eprintln!("{USAGE}");
        return rule::CANNOT_TELL;
    };
    let known = ["--ask", "--draft", "--ruling-item"];
    if item.starts_with("--")
        || rest.len() % 2 != 0
        || rest.iter().step_by(2).any(|f| !known.contains(&f.as_str()))
    {
        eprintln!("{USAGE}");
        return rule::CANNOT_TELL;
    }
    let real =
        match steward::real::repo_of(item).and_then(|repo| steward::real::Real::for_repo(&repo)) {
            Ok(r) => r,
            Err(e) => {
                eprintln!("steward overrule: cannot tell: {e}");
                return rule::CANNOT_TELL;
            }
        };
    let request = overrule::Request {
        item,
        why,
        ask: flag(rest, "--ask"),
        draft: flag(rest, "--draft"),
        ruling_item: flag(rest, "--ruling-item"),
    };
    match overrule::run(&real, &real.repo, request) {
        Ok(branch) if branch.is_empty() => {
            println!("overruled: the drafts of {item} are admitted past the source check; no ruling is written to the brief");
            0
        }
        Ok(branch) => {
            println!(
                "overruled: {item} is admitted; the ruling is submitted on {branch} to the queue of {}",
                real.repo
            );
            0
        }
        Err(f) => {
            eprintln!("steward overrule: {f}");
            f.exit()
        }
    }
}

fn look_verb(args: &[String]) -> i32 {
    let [repo, reference, screens @ ..] = args else {
        eprintln!("{USAGE}");
        return rule::CANNOT_TELL;
    };
    let env = |k: &str| std::env::var(k).ok();
    let run = match testenv::settings::Settings::load(
        &testenv::settings::Source { env: &env },
        testenv::batch::now_epoch(),
    ) {
        Ok(s) => s.run,
        Err(e) => {
            eprintln!("steward look: {e}");
            return rule::CANNOT_TELL;
        }
    };
    let Some(harness) = testenv::run::Harness::locate(&env).map(|h| h.root) else {
        eprintln!("steward look: cannot find the harness (SPIRA_TESTENV_HARNESS)");
        return rule::CANNOT_TELL;
    };
    let registry = spira_config::repos::Registry::from_env(std::env::vars().collect(), &harness);
    let Some(dir) = registry.root(repo).map(std::path::PathBuf::from) else {
        eprintln!("steward look: {repo} is not in the repo registry");
        return rule::CANNOT_TELL;
    };
    let rt = match (
        std::env::current_exe(),
        testenv::worktree::scratch_root_declared(),
    ) {
        (Ok(exe), Ok(scratch_root)) => testenv::runtime::Podman {
            exe,
            harness: harness.clone(),
            scratch_root,
        },
        _ => {
            eprintln!("steward look: cannot find the container runtime");
            return rule::CANNOT_TELL;
        }
    };
    let out = steward::look::look(repo, &dir, &run, reference, screens, &rt, &harness);
    if out.code == 0 {
        println!("{}", out.text);
    } else {
        eprintln!("{}", out.text);
    }
    out.code
}

type Verb = fn(&[String]) -> i32;

const VERBS: &[(&str, Verb)] = &[
    ("brief-check", brief_check),
    ("depart", depart_verb),
    ("look", look_verb),
    ("rule", rule_verb),
    ("overrule", overrule_verb),
    ("machinery", cli::run),
];

/// The handler `main` runs for a first argument; `None` prints the usage.
fn route(first: Option<&str>) -> Option<Verb> {
    first
        .and_then(|v| spira_config::verbs::find(VERBS, v))
        .copied()
}

fn main() {
    if spira_config::verbs::answered(spira_config::verbs::names(VERBS)) {
        return;
    }
    spira_otel::metrics::process::begin_with("steward", || {
        spira_config::process::cfg("SPIRA_METRICS_ENDPOINT").ok()
    });
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = match route(args.first().map(String::as_str)) {
        Some(serve) => serve(&args[1..]),
        None => {
            eprintln!("{USAGE}");
            rule::CANNOT_TELL
        }
    };
    spira_otel::metrics::process::finish(code);
    std::process::exit(code)
}

#[cfg(test)]
mod tests {
    use super::*;
    use spira_test_id::test_id;

    #[test_id(t6f1mvn)]
    #[test]
    fn the_verbs_stated_are_the_verbs_dispatch_accepts() {
        for v in spira_config::verbs::names(VERBS) {
            assert!(route(Some(v)).is_some(), "{v}");
        }
        assert!(route(Some("no-such-verb")).is_none());
    }
}
