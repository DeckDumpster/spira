//! `pilgrimage <report|status> ...` — the Concierge's answer to a walk request, and a read of the
//! recorded walks. Every other move is recorded by the work itself.

use std::process::ExitCode;

use pilgrimage::{Report, Tools, Walks};
use serde_json::json;

const USAGE: &str = "usage: pilgrimage report <bead> clean
       pilgrimage report <bead> defect \"<title>\" --repo <name> --body-file <file|->
       pilgrimage report <bead> again
       pilgrimage status [--json] [<bead>]";

fn flag(args: &[String], name: &str) -> Option<String> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .cloned()
}

fn report(args: &[String]) -> Option<(String, Report)> {
    let id = args.first()?.clone();
    let report = match args.get(1)?.as_str() {
        "clean" if args.len() == 2 => Report::Clean,
        "again" if args.len() == 2 => Report::Again,
        "defect" => Report::Defect {
            title: args.get(2).filter(|t| !t.starts_with('-'))?.clone(),
            repo: flag(args, "--repo")?,
            body_file: flag(args, "--body-file")?,
        },
        _ => return None,
    };
    Some((id, report))
}

fn run(args: Vec<String>) -> Result<String, (u8, String)> {
    let usage = || (2u8, USAGE.to_string());
    let walks = Walks::configured().map_err(|e| (1u8, e))?;
    match args.first().map(String::as_str) {
        Some("report") => {
            let (id, what) = report(&args[1..]).ok_or_else(usage)?;
            walks.report(&id, what, &Tools).map_err(|e| (1, e))
        }
        Some("status") => {
            let id = args[1..].iter().find(|a| !a.starts_with('-'));
            let found: Vec<_> = match id {
                Some(i) => walks.load(i).into_iter().collect(),
                None => walks.all(),
            };
            if let (Some(i), true) = (id, found.is_empty()) {
                return Err((1, format!("pilgrimage: {i} has no recorded events")));
            }
            if args.iter().any(|a| a == "--json") {
                return Ok(json!({"pilgrimages": found.iter().map(|p| p.status_json()).collect::<Vec<_>>()}).to_string());
            }
            Ok(found
                .iter()
                .map(|p| {
                    format!(
                        "{} {} walks={} defects={}",
                        p.id,
                        p.state().map_or("unrecorded", |s| s.name()),
                        p.walks(),
                        p.defects()
                    )
                })
                .collect::<Vec<_>>()
                .join("\n"))
        }
        _ => Err(usage()),
    }
}

fn main() -> ExitCode {
    match run(std::env::args().skip(1).collect()) {
        Ok(out) => {
            if !out.is_empty() {
                println!("{out}");
            }
            ExitCode::SUCCESS
        }
        Err((code, msg)) => {
            eprintln!("{msg}");
            ExitCode::from(code)
        }
    }
}
