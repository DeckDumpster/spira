//! Scratch-space housekeeping shared by the gate and testenv: recognising a build that ran
//! out of room, and sweeping stale fixture scratch by age. Age suffices because a testenv run,
//! and so every fixture a suite creates, ends at its wall-clock cap, far below the sweep's
//! minimum age. Nothing here refuses work for want of room; a filesystem that fills is cut at the consumer that filled it.

use std::fs;
use std::path::Path;
use std::time::{Duration, SystemTime};

/// Text a build prints when the scratch filesystem ran out: infrastructure, never a red.
pub fn is_exhaustion(text: &str) -> bool {
    let lower = text.to_lowercase();
    ["no space left on device", "disk quota exceeded"]
        .iter()
        .any(|m| lower.contains(m))
}

/// A fixture may leave a tree with the write bit off, which `remove_dir_all` cannot empty.
fn make_writable(dir: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let Ok(md) = fs::symlink_metadata(dir) else {
        return;
    };
    if !md.is_dir() {
        return;
    }
    let _ = fs::set_permissions(
        dir,
        fs::Permissions::from_mode(md.permissions().mode() | 0o700),
    );
    if let Ok(rd) = fs::read_dir(dir) {
        for e in rd.flatten() {
            make_writable(&e.path());
        }
    }
}

/// Remove entries of `root` whose name starts with one of `prefixes`, whose mtime is older
/// than `min_age`. Returns the names removed.
pub fn sweep(root: &Path, prefixes: &[&str], min_age: Duration) -> Vec<String> {
    let mut gone = Vec::new();
    let Ok(rd) = fs::read_dir(root) else {
        return gone;
    };
    let now = SystemTime::now();
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if !prefixes.iter().any(|p| name.starts_with(p)) {
            continue;
        }
        let Ok(md) = fs::symlink_metadata(e.path()) else {
            continue;
        };
        let old = md
            .modified()
            .ok()
            .and_then(|m| now.duration_since(m).ok())
            .is_some_and(|a| a >= min_age);
        if !old {
            continue;
        }
        let r = if md.is_dir() {
            make_writable(&e.path());
            fs::remove_dir_all(e.path())
        } else {
            fs::remove_file(e.path())
        };
        if r.is_ok() {
            gone.push(name);
        }
    }
    gone
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> testkit::TempDir {
        testkit::TempDir::new(&format!("scratch-{tag}"))
    }

    #[test_id(t7io91k)]
    #[test]
    fn classifies_exhaustion_and_nothing_else() {
        assert!(is_exhaustion("rustc-LLVM ERROR: Disk quota exceeded"));
        assert!(is_exhaustion("ld: write error: No space left on device"));
        assert!(!is_exhaustion("error[E0308]: mismatched types"));
    }

    #[test_id(ta04ehh)]
    #[test]
    fn sweep_takes_old_entries_and_spares_young_ones() {
        let d = tmp("sweep");
        for n in ["spira-old", "other-old"] {
            fs::create_dir_all(d.join(n)).unwrap();
        }
        assert!(
            sweep(&d, &["spira-"], Duration::from_secs(3600)).is_empty(),
            "young entries are spared"
        );
        let gone = sweep(&d, &["spira-"], Duration::ZERO);
        assert_eq!(gone, vec!["spira-old".to_string()]);
        assert!(d.join("other-old").exists());
    }

    #[test_id(toscu5m)]
    #[test]
    fn sweep_removes_a_tree_whose_write_bit_is_off() {
        use std::os::unix::fs::PermissionsExt;
        let d = tmp("ro");
        fs::create_dir_all(d.join("spira-ro/bin")).unwrap();
        fs::write(d.join("spira-ro/bin/tool"), "x").unwrap();
        fs::set_permissions(d.join("spira-ro/bin"), fs::Permissions::from_mode(0o555)).unwrap();
        fs::set_permissions(d.join("spira-ro"), fs::Permissions::from_mode(0o555)).unwrap();
        let gone = sweep(&d, &["spira-"], Duration::ZERO);
        assert_eq!(gone, vec!["spira-ro".to_string()]);
    }
}
