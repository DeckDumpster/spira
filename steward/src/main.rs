//! `steward brief-check <checkout>` | `steward depart <item>` | `steward look <repo> <ref> <screen>... [--widths <w>,<w>...]` | `steward rule <repo> --ask <ask-id> --brief-file <path>` | `steward overrule <item> "<why>"`.

use steward::{brief, cli, departure, overrule, rule, surfaces};

const USAGE: &str = "usage: steward brief-check <checkout> | steward look <repo> <ref> <screen>... [--widths <w>,<w>...] | steward rule <repo> --ask <ask-id> --brief-file <path> | steward depart <item> | steward surfaces <repo> --head <sha> --items <id>,<id> --brief-file <path|-> | steward overrule <item> \"<why>\" [--ask <ask-id>] | steward machinery <tables|topics|tasks|verbs|keys> [--checkout <dir>]";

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

fn surfaces_verb(args: &[String]) -> i32 {
    let usage = || {
        eprintln!("{USAGE}");
        rule::CANNOT_TELL
    };
    let [repo, rest @ ..] = args else {
        return usage();
    };
    let (Some(head), Some(items), Some(file)) = (
        flag(rest, "--head"),
        flag(rest, "--items"),
        flag(rest, "--brief-file"),
    ) else {
        return usage();
    };
    let text = if file == "-" {
        std::io::read_to_string(std::io::stdin())
    } else {
        std::fs::read_to_string(file)
    };
    let text = match text {
        Ok(t) => t,
        Err(e) => {
            eprintln!("steward surfaces: cannot read {file}: {e}");
            return rule::CANNOT_TELL;
        }
    };
    let real = match steward::real::Real::for_repo(repo) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("steward surfaces: cannot tell: {e}");
            return rule::CANNOT_TELL;
        }
    };
    let items: Vec<String> = items
        .split(',')
        .filter(|i| !i.is_empty())
        .map(str::to_string)
        .collect();
    let request = surfaces::Request {
        repo,
        head,
        items: &items,
        brief: &text,
    };
    match surfaces::run(&real, &request) {
        Ok(outcome) => {
            match &outcome {
                surfaces::Outcome::Submitted { branch, .. } => {
                    println!("corrected: submitted on {branch} to the queue of {repo}")
                }
                surfaces::Outcome::Already { .. } => println!("already on its way"),
            }
            println!("{}", outcome.item());
            0
        }
        Err(f) => {
            eprintln!("steward surfaces: {f}");
            f.exit()
        }
    }
}

fn overrule_verb(args: &[String]) -> i32 {
    let [item, why, rest @ ..] = args else {
        eprintln!("{USAGE}");
        return rule::CANNOT_TELL;
    };
    let known = ["--ask"];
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
    };
    match overrule::run(&real, request) {
        Ok(()) => {
            println!("overruled: the drafts of {item} are admitted past the source check; no ruling is written to the brief");
            0
        }
        Err(f) => {
            eprintln!("steward overrule: {f}");
            f.exit()
        }
    }
}

/// What a capture needs of the box: the repository's checkout, the run store and the runtime.
struct Capturing {
    dir: std::path::PathBuf,
    run: std::path::PathBuf,
    harness: std::path::PathBuf,
    rt: testenv::runtime::Podman,
}

impl Capturing {
    fn locate(repo: &str) -> Result<Capturing, String> {
        let env = |k: &str| std::env::var(k).ok();
        let run = testenv::settings::Settings::load(
            &testenv::settings::Source { env: &env },
            testenv::batch::now_epoch(),
        )?
        .run;
        let harness = testenv::run::Harness::locate(&env)
            .map(|h| h.root)
            .ok_or("cannot find the harness (SPIRA_TESTENV_HARNESS)")?;
        let registry =
            spira_config::repos::Registry::from_env(std::env::vars().collect(), &harness);
        let dir = registry
            .root(repo)
            .map(std::path::PathBuf::from)
            .ok_or_else(|| format!("{repo} is not in the repo registry"))?;
        let rt = match (
            std::env::current_exe(),
            testenv::worktree::scratch_root_declared(),
        ) {
            (Ok(exe), Ok(scratch_root)) => testenv::runtime::Podman {
                exe,
                harness: harness.clone(),
                scratch_root,
            },
            _ => return Err("cannot find the container runtime".into()),
        };
        Ok(Capturing {
            dir,
            run,
            harness,
            rt,
        })
    }
}

fn answer(out: steward::look::Outcome) -> i32 {
    if out.code == 0 {
        println!("{}", out.text);
    } else {
        eprintln!("{}", out.text);
    }
    out.code
}

fn look_verb(args: &[String]) -> i32 {
    let [repo, reference, screens @ ..] = args else {
        eprintln!("{USAGE}");
        return rule::CANNOT_TELL;
    };
    match Capturing::locate(repo) {
        Ok(c) => answer(steward::look::look(
            repo, &c.dir, &c.run, reference, screens, &c.rt, &c.harness,
        )),
        Err(e) => {
            eprintln!("steward look: {e}");
            rule::CANNOT_TELL
        }
    }
}

fn render_verb(args: &[String]) -> i32 {
    let [repo, reference, rest @ ..] = args else {
        eprintln!("{}", steward::look::RENDER_USAGE);
        return rule::CANNOT_TELL;
    };
    match Capturing::locate(repo) {
        Ok(c) => answer(steward::look::render(
            &c.dir, &c.run, reference, rest, &c.rt, &c.harness,
        )),
        Err(e) => {
            eprintln!("steward render: {e}");
            rule::CANNOT_TELL
        }
    }
}

type Verb = fn(&[String]) -> i32;

const VERBS: &[(&str, Verb)] = &[
    ("brief-check", brief_check),
    ("depart", depart_verb),
    ("look", look_verb),
    ("render", render_verb),
    ("rule", rule_verb),
    ("overrule", overrule_verb),
    ("surfaces", surfaces_verb),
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
            eprintln!("{}", steward::look::RENDER_USAGE);
            eprintln!("{}", steward::look::SOURCE_USAGE);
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
