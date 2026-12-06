//! `steward brief-check <checkout>` | `steward rule <repo> --ask <ask-id> --brief-file <path>`.

use steward::{brief, rule};

mod machinery;

const USAGE: &str = "usage: steward brief-check <checkout> | steward rule <repo> --ask <ask-id> --brief-file <path> | steward machinery <tables|topics|tasks|verbs|keys> [--checkout <dir>]";

fn flag<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).map(String::as_str)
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
    let (Some(repo), Some(ask), Some(file)) = (args.first().filter(|a| !a.starts_with("--")), flag(args, "--ask"), flag(args, "--brief-file")) else {
        eprintln!("{USAGE}");
        return rule::CANNOT_TELL;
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
    match rule::run(&real, ask, &text) {
        Ok(branch) => {
            println!("ruled: {branch} submitted to the queue of {repo}");
            0
        }
        Err(f) => {
            eprintln!("steward rule: {f}");
            f.exit()
        }
    }
}

fn main() {
    spira_otel::metrics::process::begin_with("steward", || spira_config::process::cfg("SPIRA_METRICS_ENDPOINT").ok());
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = match args.first().map(String::as_str) {
        Some("brief-check") => brief_check(&args[1..]),
        Some("rule") => rule_verb(&args[1..]),
        Some("machinery") => machinery::run(&args[1..]),
        _ => {
            eprintln!("{USAGE}");
            rule::CANNOT_TELL
        }
    };
    spira_otel::metrics::process::finish(code);
    std::process::exit(code)
}
