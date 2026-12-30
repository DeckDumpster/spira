//! QUEUE LOCK AGE: a queue lock someone holds is touched within the preflight wall. A held lock
//! whose newer of the lock file and its heartbeat is older than that is a gap; no step is declared,
//! and a gap standing past the grace is handed to an incident.

use decider::{Ask, Decider, Decision, Input, Row, Values};

use crate::host_wire::{self as wire, Carry, HostRow, Judged, LocksSeen};
use crate::row_hysteresis::{self as hysteresis, Limits};

pub const NAME: &str = "queue-lock-age";
const WALL_KEY: &str = "SPIRA_PREFLIGHT_WALL_SECS";
const ROW: HostRow = HostRow {
    row: hysteresis::Row {
        name: NAME,
        resource: "queue-locks",
        verb: "none declared",
        frees: false,
    },
    read: wire::LOCKS_READ,
    steps: false,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub limits: Limits,
    pub wall_secs: u64,
}

#[derive(Clone, Debug, Default)]
pub struct Decide;

fn judge(body: &str, wall_secs: u64, now_secs: u64) -> Result<Judged, String> {
    let seen: LocksSeen =
        serde_json::from_str(body).map_err(|e| format!("{}: unreadable: {e}", wire::LOCKS_READ))?;
    if seen.held.is_some() {
        return Ok(Judged::held());
    }
    let (mut gap, mut unreadable, mut old) = (0.0, None, vec![]);
    for lock in &seen.locks {
        match lock.mtime {
            None => {
                unreadable.get_or_insert("lock file mtime unreadable".to_string());
            }
            Some(mt) if now_secs.saturating_sub(mt) > wall_secs => {
                gap += 1.0;
                old.push(lock.repo.as_str());
            }
            Some(_) => {}
        }
    }
    let what = if old.is_empty() {
        String::new()
    } else {
        format!(
            "queue lock untouched for over {wall_secs}s: {}",
            hysteresis::named(&old)
        )
    };
    Ok(Judged::of(gap, unreadable, vec![]).saying(what))
}

impl Decider for Decide {
    type State = Carry;
    type Config = Config;

    fn period_ms(config: &Config) -> u64 {
        config.limits.backstop_ms
    }
    const ROWS: &'static [Row] = &[];

    fn configure(values: &Values) -> Result<Config, String> {
        let raw = values.get(WALL_KEY)?;
        Ok(Config {
            limits: Limits::configure(values)?,
            wall_secs: raw
                .trim()
                .parse()
                .map_err(|_| format!("{WALL_KEY} is not a valid value: {raw:?}"))?,
        })
    }

    fn declares(&self) -> &[Ask] {
        &[]
    }

    fn decide(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        let cfg = input.config;
        let now_secs = input.now_ms / 1000;
        wire::turn(&ROW, input, &cfg.limits, &(), |body| {
            judge(body, cfg.wall_secs, now_secs)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host_wire::fixture::*;
    use crate::host_wire::LockSeen;
    use crate::row_hysteresis::fixture::{limits, values, BACKSTOP_MS, GRACE_MS};

    const WALL: u64 = 900;

    fn config() -> Config {
        Decide::configure(&values(&[(WALL_KEY, "900")])).unwrap()
    }

    /// A lock touched at `mtime` epoch seconds, read with the clock at zero.
    fn held_since(mtime: Option<u64>) -> LocksSeen {
        LocksSeen {
            held: None,
            locks: vec![LockSeen {
                repo: "harness".into(),
                mtime,
            }],
        }
    }

    fn at(now_ms: u64, seen: &LocksSeen) -> Decision<Carry> {
        looked(
            &Decide,
            &config(),
            now_ms,
            &Carry::default(),
            &answered(wire::LOCKS_READ, seen),
        )
    }

    fn raised(turns: &[Decision<Carry>]) -> Vec<(String, String)> {
        turns.iter().flat_map(|d| incidents(&d.effects)).collect()
    }

    #[test_id(t532a38)]
    #[test]
    fn a_wake_asks_the_source_for_the_held_locks() {
        let d = turn_of(
            &Decide,
            &config(),
            0,
            &Carry::default(),
            &decider::Event::Woke,
        );
        let [decider::Effect::Probe(p)] = &d.effects[..] else {
            panic!("{:?}", d.effects)
        };
        assert_eq!(p.name, "source-host.queue-locks.read");
    }

    #[test_id(ttygcu4)]
    #[test]
    fn a_held_lock_older_than_the_wall_is_a_gap_and_one_at_the_wall_is_not() {
        let now = 10_000;
        let past = at(now * 1000, &held_since(Some(now - WALL - 1)));
        assert_eq!(past.carry.keep.measurements.len(), 1);
        let at_wall = at(now * 1000, &held_since(Some(now - WALL)));
        assert_eq!(at_wall.carry.keep, Default::default());
    }

    #[test_id(txr3et5)]
    #[test]
    fn a_stale_lock_standing_past_the_grace_is_handed_to_an_incident_once() {
        let stale = answered(wire::LOCKS_READ, &held_since(Some(0)));
        let turns: Vec<_> = {
            let mut out = vec![];
            let mut carried = Carry::default();
            let start = (WALL + 1) * 1000;
            let mut now = start;
            while now <= start + GRACE_MS + BACKSTOP_MS {
                let d = looked(&Decide, &config(), now, &carried, &stale);
                carried = d.carry.clone();
                out.push(d);
                now += BACKSTOP_MS;
            }
            out
        };
        assert_eq!(
            raised(&turns),
            [(
                "reconciler:queue-lock-age".to_string(),
                "reconciler row queue-lock-age: queue lock untouched for over 900s: harness"
                    .to_string()
            )]
        );
        assert!(turns.iter().all(|d| steps(&d.effects).is_empty()));
    }

    #[test_id(ty6bjw2)]
    #[test]
    fn a_lock_whose_age_cannot_be_read_is_unreadable() {
        let d = at(0, &held_since(None));
        assert!(d.carry.keep.unreadable.is_some());
    }

    #[test_id(t12ndt4)]
    #[test]
    fn nothing_is_measured_while_the_world_is_halted_or_the_remedies_lane_is_stopped() {
        let mut held = held_since(Some(0));
        held.held = Some("reconciler: skipped — world is halted".into());
        let d = at(10_000_000, &held);
        assert_eq!(d.carry.keep, Default::default());
        assert!(d.effects.is_empty());
    }

    #[test_id(th2bkws)]
    #[test]
    fn a_source_reported_down_reaches_the_row_as_an_unread_reading_and_nothing_is_stepped() {
        let d = standing(
            &Decide,
            &config(),
            BACKSTOP_MS,
            GRACE_MS,
            &failed(wire::LOCKS_READ, "source-host exited"),
        );
        assert_eq!(raised(&d).len(), 1);
        assert!(d.iter().all(|t| steps(&t.effects).is_empty()));
    }

    #[test_id(t33fusv)]
    #[test]
    fn a_wall_that_is_not_a_number_is_refused_by_name() {
        let why = Decide::configure(&values(&[(WALL_KEY, "soon")])).unwrap_err();
        assert!(why.contains(WALL_KEY), "{why}");
        assert_eq!(config().limits, limits());
    }
}
