//! The names a Mac's `unitctl` answers to besides its own, for the programs that call systemd's.

use std::path::Path;

const UNITCTL: &str = "unitctl";
const ANSWERS_AS: [&str; 3] = ["systemctl", "systemd-notify", "systemd-run"];

/// Each link a release carries for them: its path in the release, and its target. `spira/` as
/// well as `bin/`, because an imported release keeps `spira/` and rebuilds `bin/`.
pub fn systemd_links() -> impl Iterator<Item = (String, String)> {
    ANSWERS_AS.into_iter().flat_map(|name| {
        [
            (format!("bin/{name}"), UNITCTL.to_string()),
            (format!("spira/{name}"), format!("../bin/{UNITCTL}")),
        ]
    })
}

/// Makes [`systemd_links`] in `release`. A name already there is left as it is.
pub fn make_systemd_links(release: &Path) -> Result<(), String> {
    if !release.join("bin").join(UNITCTL).is_file() {
        return Err(format!("bin/{UNITCTL} is not built"));
    }
    let spira = release.join("spira");
    std::fs::create_dir_all(&spira).map_err(|e| format!("{}: {e}", spira.display()))?;
    for (link, target) in systemd_links() {
        let at = release.join(&link);
        if at.symlink_metadata().is_ok() {
            continue;
        }
        std::os::unix::fs::symlink(&target, &at)
            .map_err(|e| format!("cannot symlink {link} -> {target}: {e}"))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(teo0qxa)]
    #[test]
    fn each_systemd_name_in_bin_and_spira_reaches_unitctl() {
        let release = testkit::TempDir::new("systemd-names");
        assert!(make_systemd_links(&release).is_err());
        std::fs::create_dir_all(release.join("bin")).unwrap();
        std::fs::write(release.join("bin/unitctl"), "unitctl").unwrap();
        make_systemd_links(&release).unwrap();
        make_systemd_links(&release).unwrap();
        for dir in ["bin", "spira"] {
            for name in ["systemctl", "systemd-notify", "systemd-run"] {
                let reached = std::fs::read_to_string(release.join(dir).join(name)).unwrap();
                assert_eq!(reached, "unitctl", "{dir}/{name}");
            }
        }
    }
}
