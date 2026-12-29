//! Dwarf identity (lib.sh family E, wave 4.23 sp-0ffox: "plus dwarf names → dwarf").
//!
//! `dwarf_name_take`/`dwarf_named` had exactly one caller each outside their own definition:
//! this crate's own seam calls (`run.rs::take_name`) for the former, and
//! `cockpit-collect` (across the crate boundary) for the latter — confirmed by a whole-tree
//! grep (git grep incl. Rust literals and fixtures). `dwarf_name_take` is RETIRED from
//! lib.sh outright and switched in-process here (no other caller ever reached it through
//! the seam); `dwarf_named` keeps a one-line lib.sh shim onto a new `dwarf dwarf-named <pidfile>`
//! subcommand, since cockpit-collect still needs it by name.
//!
//! A DWARF HAS A NAME. Every instance used to be `dwarf-builder`, indistinguishable in the
//! pane, in `bd` history and in the commit graph. Named for the dwarves of Spira. The prefix
//! stays `dwarf-` so every existing count that greps for it still works.

use std::path::{Path, PathBuf};

pub const NAMES: &[&str] = &[
    "brokkr", "eitri", "dvalin", "andvari", "alviss", "fjalar", "galar", "regin", "nordri",
    "austri",
];

/// Which builder last took `name`, so that asking about one name reads one builder's files.
fn claim_file(run: &Path, name: &str) -> PathBuf {
    run.join(format!(".dwarf-name.{name}"))
}

/// Record that the dwarf at `pidfile` goes by `name`.
pub fn claim_name(pidfile: &Path, name: &str) {
    let _ = std::fs::write(pidfile.with_extension("name"), name);
    if let (true, Some(run), Some(file)) =
        (NAMES.contains(&name), pidfile.parent(), pidfile.file_name())
    {
        let _ = std::fs::write(claim_file(run, name), file.as_encoded_bytes());
    }
}

/// Held only while the claiming dwarf lives and still goes by it: a dead dwarf's name is free at
/// once.
fn held(run: &Path, name: &str) -> bool {
    let Ok(file) = std::fs::read_to_string(claim_file(run, name)) else {
        return false;
    };
    let pidfile = run.join(file);
    dwarf_named(&pidfile) == name && pidfile.is_file() && strand::probe::dwarf_alive(&pidfile)
}

/// `dwarf_name_take <rune>` — a name not currently held by a live dwarf. `rune` is accepted
/// (matching lib.sh's signature) but unused: names are global across the fleet, not
/// per-persona, exactly as the bash original.
///
/// A CURSOR, NOT "first free": picking the first free name meant two consecutive sessions
/// were both "brokkr", hiding the fact that a bead had been dropped with work in flight —
/// a cursor makes consecutive dwarves distinguishable even when nothing else is running.
pub fn dwarf_name_take(run: &Path, _rune: &str) -> String {
    let cursor_path = run.join(".dwarf-name-cursor");
    let last: usize = std::fs::read_to_string(&cursor_path)
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(0);
    let total = NAMES.len();
    for tries in 0..total {
        let cursor = (last + 1 + tries) % total;
        let name = NAMES[cursor];
        if !held(run, name) {
            let _ = std::fs::write(&cursor_path, cursor.to_string());
            return name.to_string();
        }
    }
    // More concurrent dwarves than names is not an error, just unusual; fall back to a
    // numbered one rather than reusing a name and making two of them indistinguishable —
    // lib.sh's `date +%s | tail -c 4`.
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format!("dwarf{}", secs % 10000)
}

/// `dwarf_named <pidfile>` — the name held by that dwarf, if any, else `?`.
pub fn dwarf_named(pidfile: &Path) -> String {
    std::fs::read_to_string(pidfile.with_extension("name")).unwrap_or_else(|_| "?".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fresh(name: &str) -> testkit::TempDir {
        testkit::TempDir::new(&format!("dwarf-naming-{name}"))
    }

    #[test_id(thl9jbb)]
    #[test]
    fn a_pristine_run_dir_takes_the_name_right_after_the_cursor() {
        let run = fresh("fresh");
        // last=0 (no cursor file) -> cursor=(0+1+0)%10=1 -> NAMES[1] = "eitri".
        assert_eq!(dwarf_name_take(&run, "builder"), "eitri");
        assert_eq!(
            std::fs::read_to_string(run.join(".dwarf-name-cursor")).unwrap(),
            "1"
        );
    }

    #[test_id(tidzeih)]
    #[test]
    fn the_cursor_advances_and_never_repeats_the_previous_dwarves_name() {
        let run = fresh("advance");
        let first = dwarf_name_take(&run, "builder");
        let second = dwarf_name_take(&run, "builder");
        assert_ne!(
            first, second,
            "consecutive dwarves must be distinguishable even with nothing live"
        );
        assert_eq!(first, "eitri");
        assert_eq!(second, "dvalin");
    }

    #[test_id(tf1wxc3)]
    #[test]
    fn a_name_held_by_a_dead_pid_is_free_immediately() {
        let run = fresh("dead");
        claim_name(&run.join("dwarf-builder-sp-1.pid"), "eitri");
        std::fs::write(run.join("dwarf-builder-sp-1.pid"), "999999999").unwrap();
        // last=0 -> first try is "eitri", but the claiming pid is dead, so it is NOT
        // live and "eitri" remains available.
        assert_eq!(dwarf_name_take(&run, "builder"), "eitri");
    }

    #[test_id(tl8hsbm)]
    #[test]
    fn a_name_held_by_a_live_dwarf_is_skipped() {
        let run = fresh("live");
        let pidfile = run.join("dwarf-builder-sp-1.pid");
        claim_name(&pidfile, "eitri");
        std::fs::write(&pidfile, "1").unwrap();
        strand::probe::write_lease(&pidfile, i64::MAX);
        let name = dwarf_name_take(&run, "builder");
        assert_ne!(
            name, "eitri",
            "eitri is live — must not be handed out twice"
        );
        assert_eq!(name, "dvalin");
    }

    #[test_id(tehhwff)]
    #[test]
    fn named_reads_the_sibling_name_file_or_a_question_mark() {
        let run = fresh("named");
        let pf = run.join("dwarf-builder-sp-1.pid");
        std::fs::write(&pf, "1").unwrap();
        std::fs::write(run.join("dwarf-builder-sp-1.name"), "dvalin").unwrap();
        assert_eq!(dwarf_named(&pf), "dvalin");
        assert_eq!(dwarf_named(&run.join("dwarf-builder-sp-2.pid")), "?");
    }
}
