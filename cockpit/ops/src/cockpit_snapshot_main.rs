//! `cockpit-snapshot`: publishes the cockpit's snapshot, the ops document and the `slots` rows.
//! See `src/snapshot/`.

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("check-config") {
        std::process::exit(spira_config::process::check_config_verb(
            "cockpit-snapshot",
            &[],
        ));
    }
    cockpit_collect::io::bootstrap_config();
    if let Err(e) = cockpit_collect::io::try_run_dir() {
        eprintln!("cockpit-snapshot: {e}");
        std::process::exit(1);
    }
    if let Err(why) = cockpit_ops::snapshot::serve::run() {
        eprintln!("cockpit-snapshot: {why}");
        std::process::exit(1);
    }
}
