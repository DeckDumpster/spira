//! `doctor` — runs every check and prints the report. See DESIGN.md §3.

use doctor::real::Real;
use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let rc = doctor::cli(&args, &mut std::io::stdout(), Real::try_new);
    ExitCode::from(rc.clamp(0, 255) as u8)
}
