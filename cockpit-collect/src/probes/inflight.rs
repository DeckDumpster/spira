//! `inflight_keys` — every running unit of work in one place, for the pane's WORK IN FLIGHT
//! section and the status line's segment. Each kind is read from the component that owns it;
//! a kind that cannot be read is `?`, never zero, and the segment says so (`?rounds`).

use super::{push, Cfg, Kv, Leases};
use crate::io;
use crate::quoting::sanitize;
use std::path::Path;
use std::sync::Mutex;

use runtime::units::Units;

const MAX_ROWS: usize = 12;
const KINDS: [(&str, &str); 2] = [("dwarf", "dwarves"), ("round", "rounds")];

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Row {
    pub subject: String,
    pub detail: String,
    pub started: Option<i64>,
    pub progress: Option<(u64, Option<u64>)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum World {
    Running,
    Draining,
    Halted,
}

/// What the live dwarves are read through.
struct Dwarves<'a> {
    units: Option<&'a dyn Units>,
    /// `(holder pid, bead)` of every WORKING row.
    working: &'a dyn Fn() -> Option<Vec<(u32, String)>>,
    /// The rune ids a unit that names none may have been started for.
    roster: &'a dyn Fn() -> Vec<String>,
}

pub fn inflight_keys(_cfg: &Cfg) -> Kv {
    static LEASES: Mutex<Option<Leases>> = Mutex::new(None);
    let units = super::units();
    let src = Dwarves {
        units: units.as_deref(),
        working: &super::working_holders,
        roster: &super::roster,
    };
    let mut held = LEASES.lock().unwrap_or_else(|p| p.into_inner());
    inflight_keys_with(&io::run_dir(), &src, &mut held, round_rows)
}

fn inflight_keys_with(
    run: &Path,
    src: &Dwarves,
    held: &mut Option<Leases>,
    rounds: impl FnOnce() -> Option<Vec<Row>>,
) -> Kv {
    let sources = [dwarf_rows(run, src, held), rounds()];
    compose(&sources, world(run))
}

fn world(run: &Path) -> Option<World> {
    if run.join("world.halted").exists() {
        Some(World::Halted)
    } else if run.join("world.draining").exists() {
        Some(World::Draining)
    } else if run.is_dir() {
        Some(World::Running)
    } else {
        None
    }
}

/// The live dwarves from the unit manager, read as `now` reads them; `None` when one may be
/// missing. With no unit manager (the CLI, never the tier) they are listed from the pid files.
fn dwarf_rows(run: &Path, src: &Dwarves, held: &mut Option<Leases>) -> Option<Vec<Row>> {
    let mut rows = match src.units {
        Some(units) => {
            let live = super::unit_dwarves(run, units, held, src.working, src.roster)
                .ok()
                .filter(|l| l.complete)?;
            live.dwarves
                .iter()
                .filter(|d| super::dwarf_alive(&d.record))
                .map(|d| dwarf_row(&d.record, d.pid.and_then(io::proc_started)))
                .collect()
        }
        None => listed_dwarf_rows(run)?,
    };
    rows.sort_by(|a, b| a.subject.cmp(&b.subject));
    Some(rows)
}

/// `record` is a dwarf's own file, `dwarf-<rune>-<bead>.<ext>`.
fn dwarf_row(record: &Path, started: Option<i64>) -> Row {
    let stem = record.file_stem().and_then(|s| s.to_str()).unwrap_or("");
    let rest = stem.strip_prefix("dwarf-").unwrap_or(stem);
    let (persona, bead) = rest.split_once('-').unwrap_or(("?", rest));
    Row {
        subject: bead.to_string(),
        detail: persona.to_string(),
        started,
        progress: None,
    }
}

fn listed_dwarf_rows(run: &Path) -> Option<Vec<Row>> {
    let mut rows = Vec::new();
    for name in strand::probe::holder_names(run)?.iter() {
        let path = run.join(name);
        if !(name.starts_with("dwarf-") && name.ends_with(".pid"))
            || !strand::probe::dwarf_alive(&path)
        {
            continue;
        }
        let started = std::fs::metadata(&path)
            .ok()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs() as i64);
        rows.push(dwarf_row(&path, started));
    }
    Some(rows)
}

fn round_rows() -> Option<Vec<Row>> {
    let batches = super::round::parse_batches(&super::round::list_batches()?)?;
    Some(
        batches
            .iter()
            .filter(|b| !super::round::terminal(&b.state) && b.state != "DISCARDED")
            .map(|b| Row {
                subject: format!("{}/{}", b.repo, b.id),
                detail: super::round::phase(&b.state).to_string(),
                started: Some(b.opened_at).filter(|t| *t > 0),
                progress: b
                    .progress
                    .as_ref()
                    .map(|p| (p.done as u64, p.total.map(|t| t as u64))),
            })
            .collect(),
    )
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// The compact status-line text. Same facts as the keys, composed once so the pane and the
/// status line cannot disagree about what is running.
pub fn segment(sources: &[Option<Vec<Row>>], world: Option<World>) -> String {
    let mut parts = Vec::new();
    for (i, (one, many)) in KINDS.iter().enumerate() {
        match &sources[i] {
            None => parts.push(format!("?{many}")),
            Some(rows) if rows.is_empty() => {}
            Some(rows) => {
                let mut s = plural(rows.len(), one, many);
                let prog: Vec<(u64, Option<u64>)> =
                    rows.iter().filter_map(|r| r.progress).collect();
                if !prog.is_empty() {
                    let done: u64 = prog.iter().map(|p| p.0).sum();
                    let total = if prog.iter().all(|p| p.1.is_some()) {
                        prog.iter()
                            .map(|p| p.1.unwrap_or(0))
                            .sum::<u64>()
                            .to_string()
                    } else {
                        "?".to_string()
                    };
                    s.push_str(&format!(" ({done}/{total})"));
                }
                parts.push(s);
            }
        }
    }
    let busy = parts.iter().any(|p| !p.starts_with('?'));
    let tail = match (world, busy) {
        (Some(World::Halted), _) => "halted",
        (Some(World::Draining), true) => "draining",
        (Some(World::Draining), false) => "drained",
        (None, _) => "?world",
        (Some(World::Running), true) => "",
        (Some(World::Running), false) if parts.is_empty() => "idle",
        (Some(World::Running), false) => "",
    };
    if !tail.is_empty() {
        parts.push(tail.to_string());
    }
    format!("\u{2699} {}", parts.join(" \u{b7} "))
}

pub fn compose(sources: &[Option<Vec<Row>>; 2], world: Option<World>) -> Kv {
    let mut out = Kv::new();
    let mut total = 0;
    for (i, (one, _)) in KINDS.iter().enumerate() {
        let key = format!("SP_INFLIGHT_{}_N", one.to_uppercase());
        match &sources[i] {
            Some(rows) => {
                push(&mut out, &key, rows.len().to_string());
                for r in rows {
                    if total >= MAX_ROWS {
                        break;
                    }
                    let (d, t) = r.progress.map_or((String::new(), String::new()), |(d, t)| {
                        (d.to_string(), t.map_or("?".to_string(), |t| t.to_string()))
                    });
                    let started = r.started.map_or("?".to_string(), |s| s.to_string());
                    push(
                        &mut out,
                        &format!("SP_INFLIGHT_ROW{total}"),
                        format!(
                            "{one}|{}|{}|{started}|{d}|{t}",
                            sanitize(&r.subject).replace('|', "/"),
                            sanitize(&r.detail).replace('|', "/")
                        ),
                    );
                    total += 1;
                }
            }
            None => push(&mut out, &key, "?"),
        }
    }
    let w = match world {
        Some(World::Running) => "running",
        Some(World::Draining) => "draining",
        Some(World::Halted) => "halted",
        None => "?",
    };
    push(&mut out, "SP_INFLIGHT_WORLD", w);
    push(&mut out, "SP_INFLIGHT_SEG", segment(sources, world));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use runtime::units::{ScriptedUnits, UnitDetail, UnitState};
    use std::cell::RefCell;

    fn row(s: &str, d: &str, p: Option<(u64, Option<u64>)>) -> Row {
        Row {
            subject: s.into(),
            detail: d.into(),
            started: Some(100),
            progress: p,
        }
    }
    fn get<'a>(kv: &'a Kv, k: &str) -> &'a str {
        kv.iter()
            .find(|(key, _)| key == k)
            .map(|(_, v)| v.as_str())
            .unwrap_or("<absent>")
    }

    fn unit_of(pid: u32) -> String {
        format!("spira-run-sentinel_2dcall-builder_2d{pid}_2d0.service")
    }

    /// A run directory and its unit manager; the WORKING rows are unreadable until set.
    struct Fixture {
        dir: testkit::TempDir,
        units: ScriptedUnits,
        working: RefCell<Option<Vec<(u32, String)>>>,
    }

    impl Fixture {
        fn new(name: &str) -> Fixture {
            let units =
                ScriptedUnits::new(std::sync::Arc::new(runtime::ports::VirtualClock::new(0)));
            Fixture {
                dir: testkit::TempDir::new(name),
                units,
                working: RefCell::default(),
            }
        }

        fn run(&self) -> &Path {
            self.dir.path()
        }

        fn lease(&self, bead: &str, lasts_s: i64) {
            std::fs::write(
                self.run().join(format!("dwarf-builder-{bead}.lease")),
                (io::now() + lasts_s).to_string(),
            )
            .unwrap();
        }

        fn unit(&self, pid: u32, state: UnitState) {
            self.units.install_detail(UnitDetail {
                name: unit_of(pid),
                state,
                main_pid: Some(pid),
                ..Default::default()
            });
        }

        fn holds(&self, pid: u32, bead: &str) {
            self.working
                .borrow_mut()
                .get_or_insert_with(Vec::new)
                .push((pid, bead.to_string()));
        }

        fn pass(&self, held: &mut Option<Leases>) -> Kv {
            self.pass_through(&self.units, held)
        }

        fn pass_through(&self, units: &dyn Units, held: &mut Option<Leases>) -> Kv {
            let working = || self.working.borrow().clone();
            let src = Dwarves {
                units: Some(units),
                working: &working,
                roster: &Vec::new,
            };
            inflight_keys_with(self.run(), &src, held, || Some(Vec::new()))
        }
    }

    #[test_id(t6y9k31)]
    #[test]
    fn one_dwarf_one_round_all_show_with_progress() {
        let src = [
            Some(vec![row("sp-1", "warden", None)]),
            Some(vec![row("spira/b1", "certifying", Some((412, Some(475))))]),
        ];
        let kv = compose(&src, Some(World::Running));
        assert_eq!(
            get(&kv, "SP_INFLIGHT_SEG"),
            "\u{2699} 1 dwarf \u{b7} 1 round (412/475)"
        );
        assert_eq!(get(&kv, "SP_INFLIGHT_ROUND_N"), "1");
        assert_eq!(
            get(&kv, "SP_INFLIGHT_ROW1"),
            "round|spira/b1|certifying|100|412|475"
        );
    }

    #[test_id(t5ppfxr)]
    #[test]
    fn everything_stopped_is_idle() {
        let src = [Some(vec![]), Some(vec![])];
        assert_eq!(
            get(&compose(&src, Some(World::Running)), "SP_INFLIGHT_SEG"),
            "\u{2699} idle"
        );
    }

    #[test_id(t9aqgqp)]
    #[test]
    fn an_unreadable_source_is_a_question_mark_never_idle() {
        let src = [Some(vec![]), None];
        let kv = compose(&src, Some(World::Running));
        assert_eq!(get(&kv, "SP_INFLIGHT_SEG"), "\u{2699} ?rounds");
        assert_eq!(get(&kv, "SP_INFLIGHT_ROUND_N"), "?");
        let all_dark = [None, None];
        assert!(
            !get(&compose(&all_dark, Some(World::Running)), "SP_INFLIGHT_SEG").contains("idle")
        );
        assert!(get(&compose(&src, None), "SP_INFLIGHT_SEG").contains("?world"));
    }

    #[test_id(tjjsrzp)]
    #[test]
    fn drain_reads_draining_with_work_and_drained_without() {
        let busy = [Some(vec![row("sp-1", "g", None)]), Some(vec![])];
        assert_eq!(
            get(&compose(&busy, Some(World::Draining)), "SP_INFLIGHT_SEG"),
            "\u{2699} 1 dwarf \u{b7} draining"
        );
        let idle = [Some(vec![]), Some(vec![])];
        assert_eq!(
            get(&compose(&idle, Some(World::Draining)), "SP_INFLIGHT_SEG"),
            "\u{2699} drained"
        );
    }

    #[test_id(tdat93j)]
    #[test]
    fn with_a_unit_manager_the_dwarves_are_the_live_units_not_the_pid_files() {
        let w = Fixture::new("inflight-units");
        // This process is alive, so the pid file's dwarf is one by every test but the units'.
        let me = std::process::id();
        std::fs::write(
            w.run().join(format!("dwarf-builder-sp-unnamed.{}", "pid")),
            me.to_string(),
        )
        .unwrap();
        w.lease("sp-unnamed", 3600);
        w.lease("sp-one", 3600);
        w.unit(me, UnitState::Active);
        w.holds(me, "sp-one");

        let kv = w.pass(&mut None);

        assert_eq!(get(&kv, "SP_INFLIGHT_DWARF_N"), "1");
        let started = io::proc_started(i64::from(me)).unwrap();
        assert_eq!(
            get(&kv, "SP_INFLIGHT_ROW0"),
            format!("dwarf|sp-one|builder|{started}||")
        );
        assert!(!kv.iter().any(|(_, v)| v.contains("sp-unnamed")), "{kv:?}");
    }

    #[test_id(tk7ihfm)]
    #[test]
    fn a_dwarf_whose_lease_ran_out_is_no_row() {
        let w = Fixture::new("inflight-expired");
        w.lease("sp-late", -1);
        w.unit(11, UnitState::Active);
        w.holds(11, "sp-late");
        assert_eq!(get(&w.pass(&mut None), "SP_INFLIGHT_DWARF_N"), "0");
    }

    #[test_id(tt0p4m4)]
    #[test]
    fn dwarves_that_may_be_missing_are_a_question_mark() {
        let w = Fixture::new("inflight-unread");
        w.lease("sp-one", 3600);
        w.unit(11, UnitState::Active);
        assert_eq!(
            get(&w.pass(&mut None), "SP_INFLIGHT_DWARF_N"),
            "?",
            "the WORKING rows are unreadable"
        );
        let dead = runtime::units::unreachable("no bus");
        let kv = w.pass_through(dead.as_ref(), &mut None);
        assert_eq!(
            get(&kv, "SP_INFLIGHT_DWARF_N"),
            "?",
            "the unit manager does not answer"
        );
    }

    #[test_id(t5tl7lg)]
    #[test]
    fn a_match_the_other_probe_saved_is_taken_after_the_holder_cleared_and_the_file_is_left_alone()
    {
        let w = Fixture::new("inflight-saved");
        let mut held = None;
        assert_eq!(get(&w.pass(&mut held), "SP_INFLIGHT_DWARF_N"), "0");

        w.lease("sp-submitted", 3600);
        w.unit(11, UnitState::Active);
        let unit = unit_of(11);
        let lease = w.run().join("dwarf-builder-sp-submitted.lease");
        crate::probes::write_leases(w.run(), &Leases::from([((unit, 11), lease)]));
        w.working.replace(Some(Vec::new()));
        assert_eq!(get(&w.pass(&mut held), "SP_INFLIGHT_DWARF_N"), "1");

        let saved = w.run().join(crate::probes::LIVE_DWARVES);
        let before = std::fs::read_to_string(&saved).unwrap();
        w.unit(11, UnitState::Inactive);
        assert_eq!(get(&w.pass(&mut held), "SP_INFLIGHT_DWARF_N"), "0");
        assert_eq!(std::fs::read_to_string(&saved).unwrap(), before);
    }

    #[test_id(tf58mjn)]
    #[test]
    fn an_unknown_total_is_shown_as_unknown() {
        let src = [
            Some(vec![]),
            Some(vec![row("a", "certifying", Some((3, None)))]),
        ];
        assert!(get(&compose(&src, Some(World::Running)), "SP_INFLIGHT_SEG").contains("(3/?)"));
    }
}
