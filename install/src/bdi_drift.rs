//! A declared bulk-write disk missing its per-device dirty cap. The kernel's dirty-page limit is
//! host-wide, so an uncapped bulk writer stalls every other disk's writers. This reads sysfs and
//! never writes it: installing the rule is the operator's.

use crate::checkout_drift::Probe;
use runtime::usage::whole_disk;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

/// `capped` is space-separated mount points or `MAJ:MIN` ids; `sysfs` is the bdi directory.
pub fn bdi_drift(capped: &str, max_ratio: &str, sysfs: &Path) -> Probe {
    bdi_drift_with(capped, max_ratio, sysfs, Path::new(system_paths::SYS))
}

fn bdi_drift_with(capped: &str, max_ratio: &str, sysfs: &Path, sys: &Path) -> Probe {
    let entries: Vec<&str> = capped.split_whitespace().collect();
    if entries.is_empty() {
        return Probe::Clean;
    }
    if !is_number(max_ratio) || !sysfs.is_dir() {
        return Probe::Unreadable;
    }
    let mut found = String::new();
    for entry in entries {
        let Some(id) = disk_of(entry, sys) else {
            return Probe::Unreadable;
        };
        let read = |file: &str| {
            std::fs::read_to_string(sysfs.join(&id).join(file)).map(|v| v.trim().to_string())
        };
        let (Ok(strict), Ok(ratio)) = (read("strict_limit"), read("max_ratio")) else {
            return Probe::Unreadable;
        };
        if strict != "1" || ratio != max_ratio {
            found.push_str(&format!("UNCAPPED {entry} (bdi {id}: strict_limit={strict} max_ratio={ratio}, want 1 and {max_ratio})\n"));
            found.push_str(&rule(&id, max_ratio, sys));
        }
    }
    if found.is_empty() {
        Probe::Clean
    } else {
        Probe::Drift(found)
    }
}

/// A disk known to be uncapped is reported even when no rule can be written for it.
fn rule(id: &str, max_ratio: &str, sys: &Path) -> String {
    let path = sys.join("dev/block").join(id).join("uevent");
    let uevent = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) => return format!("(no udev rule line: cannot read {}: {e})\n", path.display()),
    };
    match uevent.lines().find_map(|l| l.strip_prefix("DEVNAME=")) {
        Some(name) => format!("ACTION==\"add|change\", SUBSYSTEM==\"block\", KERNEL==\"{name}\", ATTR{{bdi/strict_limit}}=\"1\", ATTR{{bdi/max_ratio}}=\"{max_ratio}\"\n"),
        None => format!("(no udev rule line: no DEVNAME in {})\n", path.display()),
    }
}

fn is_number(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

/// Dirty pages are accounted per disk, so a mounted partition answers with its parent.
fn disk_of(entry: &str, sys: &Path) -> Option<String> {
    if entry
        .split_once(':')
        .is_some_and(|(major, minor)| is_number(major) && is_number(minor))
    {
        return Some(entry.to_string());
    }
    let dev = std::fs::metadata(entry).ok()?.dev();
    whole_disk(sys, &format!("{}:{}", libc::major(dev), libc::minor(dev))).map(|(id, _)| id)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bdi(strict_limit: &str, max_ratio: &str) -> testkit::TempDir {
        let d = testkit::TempDir::new("bdi-drift");
        let disk = d.path().join("8:32");
        std::fs::create_dir(&disk).unwrap();
        std::fs::write(disk.join("strict_limit"), format!("{strict_limit}\n")).unwrap();
        std::fs::write(disk.join("max_ratio"), format!("{max_ratio}\n")).unwrap();
        d
    }

    fn block_device(sys: &Path, id: &str, name: &str) {
        let node = sys.join("dev/block").join(id);
        std::fs::create_dir_all(&node).unwrap();
        std::fs::write(
            node.join("uevent"),
            format!("MAJOR=8\nDEVNAME={name}\nDEVTYPE=disk\n"),
        )
        .unwrap();
    }

    #[test_id(thrflkd)]
    #[test]
    fn a_capped_disk_is_clean() {
        let d = bdi("1", "5");
        assert_eq!(bdi_drift("8:32", "5", d.path()), Probe::Clean);
    }

    #[test_id(tueiebc)]
    #[test]
    fn an_uncapped_disk_is_drift_naming_the_values_it_carries_and_should_carry() {
        let d = bdi("0", "100");
        let Probe::Drift(t) = bdi_drift("8:32", "5", d.path()) else {
            panic!("expected drift")
        };
        assert!(
            t.starts_with("UNCAPPED 8:32 (bdi 8:32: strict_limit=0 max_ratio=100, want 1 and 5)\n"),
            "{t}"
        );
    }

    #[test_id(tttv91a)]
    #[test]
    fn either_value_off_the_configured_cap_is_drift() {
        for (strict, ratio) in [("0", "7"), ("1", "5")] {
            let d = bdi(strict, ratio);
            assert!(
                matches!(bdi_drift("8:32", "7", d.path()), Probe::Drift(_)),
                "{strict} {ratio}"
            );
        }
    }

    #[test_id(t0x2yp1)]
    #[test]
    fn drift_carries_the_udev_rule_line_naming_the_kernel_device() {
        let d = bdi("0", "100");
        let dev = testkit::TempDir::new("bdi-dev-block");
        block_device(dev.path(), "8:32", "sdq");
        let want = "UNCAPPED 8:32 (bdi 8:32: strict_limit=0 max_ratio=100, want 1 and 7)\nACTION==\"add|change\", SUBSYSTEM==\"block\", KERNEL==\"sdq\", ATTR{bdi/strict_limit}=\"1\", ATTR{bdi/max_ratio}=\"7\"\n";
        assert_eq!(
            bdi_drift_with("8:32", "7", d.path(), dev.path()),
            Probe::Drift(want.to_string())
        );
    }

    #[test_id(tkvwnyo)]
    #[test]
    fn a_drift_with_no_rule_says_whether_the_name_was_unread_or_absent() {
        let d = bdi("0", "100");
        let dev = testkit::TempDir::new("bdi-no-name");
        let uevent = dev.path().join("dev/block/8:32/uevent");
        let told = || match bdi_drift_with("8:32", "5", d.path(), dev.path()) {
            Probe::Drift(t) => t,
            other => panic!("expected drift, got {other:?}"),
        };
        let unread = told();
        assert!(
            unread.contains(&format!("cannot read {}: ", uevent.display()))
                && !unread.contains("ACTION=="),
            "{unread}"
        );
        std::fs::create_dir_all(uevent.parent().unwrap()).unwrap();
        std::fs::write(&uevent, "MAJOR=8\n").unwrap();
        let absent = told();
        assert!(
            absent.contains(&format!("no DEVNAME in {}", uevent.display()))
                && !absent.contains("ACTION=="),
            "{absent}"
        );
    }

    #[test_id(tjuacat)]
    #[test]
    fn what_cannot_be_read_is_unreadable_never_clean() {
        let d = bdi("1", "5");
        let gone = d.path().join("absent");
        assert_eq!(
            bdi_drift("8:48", "5", d.path()),
            Probe::Unreadable,
            "no bdi directory for the disk"
        );
        assert_eq!(
            bdi_drift("8:32 8:48", "5", d.path()),
            Probe::Unreadable,
            "one disk of two unread"
        );
        assert_eq!(
            bdi_drift("8:32", "five", d.path()),
            Probe::Unreadable,
            "max_ratio is not a number"
        );
        assert_eq!(
            bdi_drift("8:32", "5", &gone),
            Probe::Unreadable,
            "no bdi tree"
        );
        assert_eq!(
            bdi_drift("no/such/mount", "5", d.path()),
            Probe::Unreadable,
            "unresolvable entry"
        );
    }

    #[test_id(t6tp9cl)]
    #[test]
    fn no_declared_disk_is_clean() {
        let d = testkit::TempDir::new("bdi-none");
        assert_eq!(bdi_drift("", "5", d.path()), Probe::Clean);
        assert_eq!(bdi_drift("  ", "5", d.path()), Probe::Clean);
    }

    /// Skipped only where `/sys/dev/block` is absent: there is no kernel answer to compare with.
    /// The oracle for the entry's own device is the kernel's mount table, not the probe's stat.
    #[test_id(tghbwm2)]
    #[test]
    fn a_path_entry_resolves_to_the_whole_disk_sys_dev_block_names() {
        let sys = Path::new(system_paths::SYS);
        let dev_block = sys.join("dev/block");
        if !dev_block.is_dir() {
            eprintln!("skipped: {} is absent", dev_block.display());
            return;
        }
        let here = std::fs::canonicalize(testkit::manifest_dir()).unwrap();
        let mounts =
            std::fs::read_to_string(Path::new(system_paths::PROC_SELF).join("mountinfo")).unwrap();
        let mounted = mounts
            .lines()
            .filter_map(|l| {
                let f: Vec<&str> = l.split(' ').collect();
                Some((*f.get(4)?, *f.get(2)?))
            })
            .filter(|(at, _)| here.starts_with(at))
            .max_by_key(|(at, _)| at.len())
            .map(|(_, id)| id)
            .unwrap();
        let node = std::fs::canonicalize(dev_block.join(mounted)).unwrap();
        let disk = if node.join("partition").exists() {
            node.parent().unwrap().to_path_buf()
        } else {
            node
        };
        let want = std::fs::read_to_string(disk.join("dev")).unwrap();
        assert_eq!(
            disk_of(here.to_str().unwrap(), sys).as_deref(),
            Some(want.trim())
        );
    }
}
