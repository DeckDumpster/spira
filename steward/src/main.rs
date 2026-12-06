//! `steward machinery <kind> [--checkout <dir>] [--lc-socket <path>] [--runtime-socket <path>] [--sub-dir <dir>]`

use std::path::PathBuf;
use std::process::ExitCode;

use steward::live::{Absent, Running, Sockets};
use steward::{Kind, KINDS};

const USAGE: &str = "usage: steward machinery <tables|topics|tasks|verbs|keys> [--checkout <dir>] [--lc-socket <path>] [--runtime-socket <path>] [--sub-dir <dir>]";

fn main() -> ExitCode {
    spira_otel::metrics::process::begin_with("steward", || spira_config::process::cfg("SPIRA_METRICS_ENDPOINT").ok());
    let argv: Vec<String> = std::env::args().skip(1).collect();
    spira_otel::metrics::process::operation(argv.first().map_or("none", String::as_str));
    let code = match run(&argv) {
        Ok(text) => {
            print!("{text}");
            0
        }
        Err((code, why)) => {
            eprintln!("steward: {why}");
            i32::from(code)
        }
    };
    spira_otel::metrics::process::finish(code);
    ExitCode::from(code as u8)
}

fn run(argv: &[String]) -> Result<String, (u8, String)> {
    let refused = |why: String| (2u8, why);
    if argv.first().map(String::as_str) != Some("machinery") {
        return Err(refused(USAGE.to_string()));
    }
    let mut rest = argv[1..].iter();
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
