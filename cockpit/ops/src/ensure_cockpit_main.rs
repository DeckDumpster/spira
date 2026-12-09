//! `ensure-cockpit up|rotate|status` — see `src/ensure/`.

fn main() -> std::process::ExitCode {
    cockpit_ops::ensure::cli::main_exit()
}
