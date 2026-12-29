//! `dwarf transcript`: a builder's session, redacted, to stdout. Reads the saga and nothing else.

use std::io::{ErrorKind, Write};
use std::path::PathBuf;

use crate::trace::{self, Reach};

const USAGE: &str = "usage: dwarf transcript --bead <id> [--last <n> | --all]";

const HELP: &str = "\
Print what the builder working an item said, ran and got back. Credentials print as ***.
Writes to stdout only and changes nothing.

  --bead <id>  the item whose saga, <SPIRA_RUN>/<id>.saga or, once the item
                is finished, <SPIRA_RUN>/history/<id>/<id>.saga, is read (required)
  --last <n>   the last n moments of the current attempt (default 20)
  --all        every moment of every attempt in the saga, each led by its mark line
  -h, --help   this text

Exit 0 printed; 1 the saga, or the configuration naming it, cannot be read; 2 usage.";

/// What the configuration says about where sessions are logged.
pub struct Host {
    pub run: PathBuf,
    pub mark: String,
    pub prefix: String,
}

fn parse(args: &[String]) -> Result<(&str, Reach), String> {
    let (mut bead, mut last, mut all) = (None, None, false);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--bead" => bead = Some(it.next().ok_or("--bead needs an id")?.as_str()),
            "--last" => {
                let n = it.next().and_then(|n| n.parse().ok()).filter(|&n| n > 0);
                last = Some(n.ok_or("--last needs a number above 0")?);
            }
            "--all" => all = true,
            other => {
                return Err(format!(
                    "unknown argument {other:?}: name the item with --bead <id>"
                ))
            }
        }
    }
    let bead = bead.ok_or("--bead <id> is required")?;
    let reach = match (all, last) {
        (true, Some(_)) => return Err("--all and --last exclude each other".into()),
        (true, None) => Reach::All,
        (false, n) => Reach::Last(n.unwrap_or(20)),
    };
    Ok((bead, reach))
}

/// The verb: returns its exit code.
pub fn run(
    args: &[String],
    host: impl FnOnce() -> Result<Host, String>,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        let _ = writeln!(out, "{USAGE}\n\n{HELP}");
        return 0;
    }
    let mut usage = |why: String| {
        let _ = writeln!(err, "dwarf transcript: {why}\n{USAGE}");
        2
    };
    let (bead, reach) = match parse(args) {
        Ok(p) => p,
        Err(why) => return usage(why),
    };
    let host = match host() {
        Ok(h) => h,
        Err(why) => {
            let _ = writeln!(err, "dwarf transcript: {why}");
            return 1;
        }
    };
    if !bead::looks_like_bead_id(&host.prefix, bead) {
        return usage(format!("--bead {bead:?} is not a bead id"));
    }
    let home = spira_config::history::home(&host.run, bead);
    let path = saga::saga_path(&home.join(format!("{bead}.log")));
    match trace::transcript(&path, &host.mark, reach, out) {
        Ok(()) => 0,
        // A reader that stopped early, as `| head` does.
        Err(e) if e.kind() == ErrorKind::BrokenPipe => 0,
        Err(e) => {
            let _ = writeln!(err, "dwarf transcript: {}: {e}", path.display());
            1
        }
    }
}
