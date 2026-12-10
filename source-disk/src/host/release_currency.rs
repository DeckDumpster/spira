//! `release-currency.read`, for `release-currency-check`: the current release and the units off it.

use std::path::{Path, PathBuf};

use deciders::release_currency_check::{Off, Seen};
use runtime::units::{UnitDetail, Units};

use crate::sentinel::Env;

pub const FACT: &str = "release-currency.read";

/// A process's executable: the path `/proc/<pid>/exe` links to, which names its release, and a
/// path its bytes can be read through, which outlasts a pruned release.
pub struct Exe {
    pub shown: PathBuf,
    pub image: PathBuf,
}

fn sha_of(path: &str) -> &str {
    path.trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or(path)
}

/// Each unit that renders a release other than `current`, or renders `current` and runs a process
/// started from another release whose bytes differ, with the release it started from.
pub fn units_off_current(
    units: &[UnitDetail],
    releases: &str,
    current: &str,
    running: &dyn Fn(u32) -> Option<Exe>,
) -> Vec<Off> {
    let mut out = Vec::new();
    for u in units {
        let Some(release) = u
            .environment
            .iter()
            .find_map(|e| e.strip_prefix("SPIRA_RELEASE="))
        else {
            continue;
        };
        let sha = sha_of(release);
        let started = if sha == "current" {
            u.main_pid
                .and_then(running)
                .and_then(|exe| outlived_release(releases, current, &exe))
        } else {
            Some(sha.to_string())
        };
        if let Some(started) = started.filter(|s| s != current) {
            out.push(Off {
                unit: u.name.clone(),
                started,
            });
        }
    }
    out
}

/// The release `exe` runs from, unless its bytes are still what `current` ships: activation
/// leaves such a process running, by the same test.
fn outlived_release(releases: &str, current: &str, exe: &Exe) -> Option<String> {
    let shown = exe.shown.to_string_lossy();
    let shown = Path::new(shown.strip_suffix(" (deleted)").unwrap_or(&shown));
    let canon_root = std::fs::canonicalize(releases).ok();
    let rest = canon_root
        .and_then(|c| shown.strip_prefix(c).ok())
        .or_else(|| shown.strip_prefix(releases).ok())?;
    let mut parts = rest.components();
    let started = parts.next()?.as_os_str().to_string_lossy().into_owned();
    if started != current {
        release::units::outlived(
            &exe.image,
            &Path::new(releases).join(current).join(parts.as_path()),
        )?;
    }
    Some(started)
}

fn process_exe(pid: u32) -> Option<Exe> {
    let image = release::systemctl::main_pid_exe(&pid.to_string())?;
    Some(Exe {
        shown: std::fs::read_link(&image).ok()?,
        image,
    })
}

/// What `units` and the store under `releases` show; no current release when the store has no
/// `current` link or the manager cannot list `glob`.
pub fn seen(
    units: &dyn Units,
    releases: &str,
    glob: &str,
    running: &dyn Fn(u32) -> Option<Exe>,
) -> Seen {
    let current = std::fs::read_link(Path::new(releases).join("current"))
        .ok()
        .map(|t| sha_of(&t.to_string_lossy()).to_string());
    let (Some(current), Ok(listed)) = (current, units.list(glob)) else {
        return Seen::default();
    };
    Seen {
        off: units_off_current(&listed, releases, &current, running),
        current: Some(current),
    }
}

pub fn read(env: &Env) -> Result<String, String> {
    let releases = (env.cfg)("SPIRA_RELEASES")?;
    let seen = if releases.is_empty() {
        Seen::default()
    } else {
        let glob = (env.cfg)("SPIRA_RELEASE_CURRENCY_UNITS")?;
        let units = runtime::units::host((env.getenv)("SPIRA_SYSTEMCTL").as_deref());
        seen(&*units, &releases, &glob, &process_exe)
    };
    super::said(FACT, &seen)
}

#[cfg(test)]
mod tests {
    use super::*;
    use runtime::units::ScriptedUnits;
    use std::sync::Arc;

    fn unit(name: &str, release: &str, pid: u32) -> UnitDetail {
        UnitDetail {
            name: name.into(),
            state: runtime::units::UnitState::Active,
            main_pid: Some(pid),
            environment: vec![format!("SPIRA_RELEASE={release}")],
            ..UnitDetail::default()
        }
    }

    /// A store with releases `new` (current) and `old`, each shipping `bin/loom`; `old`'s
    /// binary differs from `new`'s and `same`'s does not.
    fn store(dir: &Path) -> String {
        for (rel, bytes) in [("new", "v2"), ("old", "v1"), ("same", "v2")] {
            std::fs::create_dir_all(dir.join(rel).join("bin")).unwrap();
            std::fs::write(dir.join(rel).join("bin").join("loom"), bytes).unwrap();
        }
        std::os::unix::fs::symlink("new", dir.join("current")).unwrap();
        dir.to_string_lossy().into_owned()
    }

    #[test_id(t3pfny8)]
    #[test]
    fn a_unit_naming_an_old_release_or_running_one_whose_bytes_differ_is_off_current_and_one_whose_bytes_match_is_not(
    ) {
        let dir = testkit::TempDir::new("source-release-currency");
        let releases = store(dir.path());
        let running = |pid: u32| {
            let rel = match pid {
                1 => "old",
                2 => "same",
                _ => return None,
            };
            let image = dir.path().join(rel).join("bin").join("loom");
            Some(Exe {
                shown: image.clone(),
                image,
            })
        };
        let units = [
            unit("a.service", &format!("{releases}/old"), 0),
            unit("b.service", &format!("{releases}/current"), 1),
            unit("c.service", &format!("{releases}/current"), 2),
            unit("d.service", &format!("{releases}/new"), 0),
            UnitDetail::absent("e.service"),
        ];
        let off = units_off_current(&units, &releases, "new", &running);
        assert_eq!(
            off,
            [
                Off {
                    unit: "a.service".into(),
                    started: "old".into()
                },
                Off {
                    unit: "b.service".into(),
                    started: "old".into()
                },
            ]
        );
    }

    #[test_id(tm9epbv)]
    #[test]
    fn the_reading_names_the_current_release_and_is_unknown_without_a_link_or_a_manager() {
        let dir = testkit::TempDir::new("source-release-currency-seen");
        let releases = store(dir.path());
        let scripted = Arc::new(ScriptedUnits::new(Arc::new(
            runtime::ports::VirtualClock::new(0),
        )));
        scripted.install_detail(unit("spira-a.service", &format!("{releases}/old"), 0));
        let s = seen(&*scripted, &releases, "spira-*", &|_| None);
        assert_eq!(s.current.as_deref(), Some("new"));
        assert_eq!(s.off.len(), 1);
        let down = runtime::units::unreachable("no manager");
        assert_eq!(
            seen(&*down, &releases, "spira-*", &|_| None),
            Seen::default()
        );
        let bare = dir.path().join("bare");
        std::fs::create_dir(&bare).unwrap();
        assert_eq!(
            seen(&*scripted, &bare.to_string_lossy(), "spira-*", &|_| None),
            Seen::default()
        );
    }
}
