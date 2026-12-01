//! unit-run watch [--family F] | ensure-accounting [--dir DIR]
//!
//! watch: learn unit runs from the user manager's D-Bus signals, pushing one record per run to
//! the metrics store (family `unit-run-dbus`), and pushing its counts and duration there too.

fn main() {
    std::process::exit(unit_run::run_cli())
}
