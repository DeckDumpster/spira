//! unit-supervise <root> <unit> <launchd domain>: runs one unit; launchd starts it, nobody else.

#[cfg(target_os = "macos")]
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [root, unit, domain] = args.as_slice() else {
        eprintln!("usage: unit-supervise <root> <unit> <launchd domain>");
        std::process::exit(2);
    };
    let e = launchd_units::supervise(&launchd_units::Store::at(root.into()), unit, domain);
    eprintln!("unit-supervise: {unit}: {e}");
    std::process::exit(1);
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("unit-supervise: launchd is macOS only");
    std::process::exit(2);
}
