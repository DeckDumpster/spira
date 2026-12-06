//! `steward machinery <kind>`: the verb's command line.

use std::path::PathBuf;

use steward::live::{Absent, Running, Sockets};
use steward::{Kind, KINDS};

const USAGE: &str = "usage: steward machinery <tables|topics|tasks|verbs|keys> [--checkout <dir>] [--lc-socket <path>] [--runtime-socket <path>] [--sub-dir <dir>]";

/// Exits 0 with the answer, 1 for a scan that found nothing, 2 for a refused command line.
pub fn run(args: &[String]) -> i32 {
    match answer(args) {
        Ok(text) => {
            print!("{text}");
            0
        }
        Err((code, why)) => {
            eprintln!("steward: {why}");
            i32::from(code)
        }
    }
}

fn answer(argv: &[String]) -> Result<String, (u8, String)> {
    let refused = |why: String| (2u8, why);
    let mut rest = argv.iter();
    let kind = rest.next().ok_or_else(|| {
        refused(format!(
            "no kind named; the kinds are {}\n{USAGE}",
            KINDS.join(", ")
        ))
    })?;
    let kind: Kind = kind.parse().map_err(refused)?;
    let (mut checkout, mut sockets, mut sub_dir) =
        (None::<PathBuf>, Sockets::default(), None::<PathBuf>);
    while let Some(flag) = rest.next() {
        let value = rest
            .next()
            .ok_or_else(|| refused(format!("{flag} takes a value\n{USAGE}")))?;
        match flag.as_str() {
            "--checkout" => checkout = Some(value.into()),
            "--lc-socket" => sockets.lc = Some(value.into()),
            "--runtime-socket" => sockets.runtime = Some(value.into()),
            "--sub-dir" => sub_dir = Some(value.into()),
            other => return Err(refused(format!("unknown argument {other}\n{USAGE}"))),
        }
    }
    let checkout = match checkout {
        Some(c) => c,
        None => spira_config::resolve::locate_home_for_process().map_err(|e| (1, e))?,
    };
    let configured = |flag: Option<PathBuf>, key: &str| {
        flag.or_else(|| {
            spira_config::process::cfg(key)
                .ok()
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        })
    };
    sockets.lc = configured(sockets.lc, "SPIRA_LC_SOCKET");
    sockets.runtime = configured(sockets.runtime, "SPIRA_RUNTIME_SOCKET");
    sockets.sub_dir = configured(sub_dir, "SPIRA_SUB_CONTROL_DIR");
    let live: Box<dyn Running> = if matches!(kind, Kind::Topics | Kind::Tasks) {
        Box::new(sockets)
    } else {
        Box::new(Absent("not asked".into()))
    };
    let answer = steward::machinery(kind, &checkout, live.as_ref()).map_err(|e| (1, e))?;
    Ok(answer.render(&checkout))
}
