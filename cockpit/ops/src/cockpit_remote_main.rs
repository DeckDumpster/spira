//! `cockpit-remote [attach|status]` — see `src/remote.rs`.

fn main() -> std::process::ExitCode {
    cockpit_ops::remote::main_exit()
}
