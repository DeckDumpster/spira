//! The world's work-plane halt as a watcher sees it: a declared state, so a condition of "nothing
//! is cutting or landing" is held by it rather than paged.

use deciders::watch_throughput::Halt;

/// The work plane's stamp, if the plane is halted. Its age is its mtime; the present stands in
/// when the filesystem will not say.
pub fn read_halt(run_dir: &std::path::Path) -> Option<Halt> {
    let stamp = run_dir.join("world.halted");
    let meta = std::fs::metadata(&stamp).ok()?;
    let now = || {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs())
    };
    let since = meta
        .modified()
        .ok()
        .and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or_else(now, |d| d.as_secs());
    let text = std::fs::read_to_string(&stamp).unwrap_or_default();
    let why = text
        .lines()
        .find_map(|l| l.strip_prefix("why: "))
        .unwrap_or("unstated")
        .to_string();
    Some(Halt { since, why })
}
