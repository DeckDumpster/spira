//! `disk.read`, for `disk-room-check`: the device and room of each watched path's filesystem.

use std::os::unix::fs::MetadataExt;
use std::path::Path;

use deciders::disk_room_check::{Seen, Watched};

use crate::sentinel::Env;

pub const FACT: &str = "disk.read";

/// Root, the run directory, the build pool, the roots hand builds leave targets under and the
/// store's data directory (empty when the store is managed independently), then the operator's
/// extra paths.
pub fn watch_paths(
    run: &Path,
    extra: &str,
    build_base: &str,
    hand_roots: &str,
    store_data: &str,
) -> Vec<String> {
    [system_paths::ROOT, &run.to_string_lossy()]
        .into_iter()
        .chain(build_base.split_whitespace())
        .chain(hand_roots.split_whitespace())
        .chain(store_data.split_whitespace())
        .chain(extra.split_whitespace())
        .map(String::from)
        .collect()
}

/// The filesystem holding `path`; none when it cannot be read.
pub fn read_fs(path: &str) -> Option<Watched> {
    let dev = std::fs::metadata(path).ok()?.dev();
    let u = watchtower::fsstat::usage(path)?;
    Some(Watched {
        path: path.into(),
        dev,
        avail_mib: u.avail_mib,
        size_mib: u.size_mib,
        used_pct: u.used_pct,
    })
}

pub fn read(env: &Env) -> Result<String, String> {
    let run = (env.cfg)("SPIRA_RUN")?;
    let paths = watch_paths(
        Path::new(&run),
        &(env.cfg)("SPIRA_DISK_WATCH_PATHS")?,
        &(env.cfg)("SPIRA_DWARF_BUILD_BASE")?,
        &(env.cfg)("SPIRA_HAND_TARGET_ROOTS")?,
        &(env.cfg)("SPIRA_DOLT_DATA")?,
    );
    let watched = paths.iter().filter_map(|p| read_fs(p)).collect();
    super::said(FACT, &Seen { watched })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(ts8mknu)]
    #[test]
    fn the_watched_paths_are_root_the_run_directory_then_each_configured_list_in_order() {
        let dir = testkit::TempDir::new("source-disk-watch");
        let run = dir.path().join("run");
        let got = watch_paths(&run, "x1 x2", "b1", "h1  h2", "");
        let run = run.to_string_lossy().into_owned();
        assert_eq!(
            got,
            [system_paths::ROOT, &run, "b1", "h1", "h2", "x1", "x2"]
        );
    }

    #[test_id(tu4fht6)]
    #[test]
    fn a_readable_path_reads_its_device_and_room_and_an_absent_one_reads_nothing() {
        let dir = testkit::TempDir::new("source-disk-fs");
        let path = dir.path().to_string_lossy().into_owned();
        let fs = read_fs(&path).unwrap();
        assert_eq!(fs.dev, std::fs::metadata(dir.path()).unwrap().dev());
        assert!(
            fs.size_mib > 0 && (0..=100).contains(&fs.used_pct),
            "{fs:?}"
        );
        assert_eq!(read_fs(&dir.path().join("absent").to_string_lossy()), None);
    }
}
