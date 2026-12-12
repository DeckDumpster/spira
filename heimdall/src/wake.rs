//! When the program looks again without being told: the deadlines a reading arms. A look is
//! owed at the instant a threshold it read can first be crossed, at the next sighting of a key
//! still counting, when a raised key's evidence is due a rewrite, and again after a read that
//! failed. Nothing here is a period: with none of these the answer is `None`.

use crate::watch::{raised, Carry, Cfg, Phase, Snapshot};

/// A threshold is crossed when the age is more than it, so the first look that finds it crossed
/// is one second on.
const OVER_MS: u64 = 1000;

pub const SIGHT_KEY: &str = "SPIRA_HEIMDALL_SIGHT_SECS";
pub const BROKER_KEY: &str = "SPIRA_HEIMDALL_BROKER_SECS";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Why {
    Sentinel,
    Still(String),
    Facts(String),
    Sighting(String),
    Refresh(String),
    Retry,
}

impl std::fmt::Display for Why {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Why::Sentinel => f.write_str("sentinel"),
            Why::Still(b) => write!(f, "still:{b}"),
            Why::Facts(t) => write!(f, "facts:{t}"),
            Why::Sighting(k) => write!(f, "sighting:{k}"),
            Why::Refresh(k) => write!(f, "refresh:{k}"),
            Why::Retry => f.write_str("retry"),
        }
    }
}

/// The milliseconds between a key's sightings.
pub fn sight_ms(cfg: &Cfg) -> Result<u64, String> {
    Ok(secs(cfg, SIGHT_KEY)? * 1000)
}

/// The earliest deadline and what armed it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Look {
    pub at_ms: u64,
    pub why: Why,
}

fn secs(cfg: &Cfg, key: &str) -> Result<u64, String> {
    cfg.get(key)
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|v| *v > 0)
        .ok_or_else(|| format!("{key} must be a positive integer"))
}

/// The seconds between two connects to the broker.
pub fn broker_every_ms(cfg: &Cfg) -> Result<u64, String> {
    Ok(secs(cfg, BROKER_KEY)? * 1000)
}

/// The earliest look the reading `snap` and the carry it left call for, after `now_ms`.
pub fn next_look(
    cfg: &Cfg,
    snap: &Snapshot,
    carry: &Carry,
    now_ms: u64,
) -> Result<Option<Look>, String> {
    let sight = sight_ms(cfg)?;
    let mut due: Vec<Look> = Vec::new();
    let mut arm = |at_ms: u64, why: Why| {
        if at_ms > now_ms {
            due.push(Look { at_ms, why });
        }
    };
    if !snap.world_halted && !snap.world_draining {
        if let (true, Some(next_due)) = (snap.sentinel.armed, snap.sentinel.next_due_ms) {
            let stale = secs(cfg, "SPIRA_HEIMDALL_PASS_STALE")?;
            arm((next_due / 1000 + stale) * 1000 + OVER_MS, Why::Sentinel);
        }
        let facts = secs(cfg, "SPIRA_HEIMDALL_FACTS_SECS")?;
        for run in &snap.facts_runs {
            arm(
                (run.since.max(0) as u64 + facts) * 1000 + OVER_MS,
                Why::Facts(run.task.clone()),
            );
        }
    }
    if let Some(still) = cfg
        .get("SPIRA_HEIMDALL_STILL_SECS")
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|v| *v > 0)
    {
        for s in &snap.stills {
            arm(
                (s.since.max(0) as u64 + still) * 1000 + OVER_MS,
                Why::Still(s.bead.clone()),
            );
        }
    }
    let refresh = secs(cfg, "SPIRA_HEIMDALL_REFRESH")?;
    for (key, k) in &carry.keys {
        match k.phase {
            Phase::Seen | Phase::Unseen => arm(now_ms + sight, Why::Sighting(key.clone())),
            Phase::Firing | Phase::Refreshed if raised(k.phase) => {
                let wrote = k.refreshed.or(k.first).unwrap_or(now_ms);
                arm(wrote + refresh * 1000, Why::Refresh(key.clone()));
            }
            _ => {}
        }
    }
    if !snap.db_reachable || snap.conditions_unread || snap.gate_runs_unread || snap.facts_unread {
        arm(now_ms + sight, Why::Retry);
    }
    Ok(due.into_iter().min_by_key(|l| l.at_ms))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hosted::{FactsRun, Still};
    use crate::watch::{KeyState, TaskStatus};

    const NOW: u64 = 5_000_000;

    fn cfg() -> Cfg {
        [
            (SIGHT_KEY, "120"),
            ("SPIRA_HEIMDALL_PASS_STALE", "900"),
            ("SPIRA_HEIMDALL_FACTS_SECS", "700"),
            ("SPIRA_HEIMDALL_STILL_SECS", "600"),
            ("SPIRA_HEIMDALL_REFRESH", "3600"),
        ]
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
    }

    fn idle() -> Snapshot {
        Snapshot {
            db_reachable: true,
            sentinel: TaskStatus {
                armed: true,
                next_due_ms: None,
                effect_failures: 0,
            },
            ..Default::default()
        }
    }

    fn look(snap: &Snapshot, carry: &Carry) -> Option<Look> {
        next_look(&cfg(), snap, carry, NOW).unwrap()
    }

    fn key(phase: Phase) -> Carry {
        let mut c = Carry::default();
        c.keys.insert(
            "k".into(),
            KeyState {
                phase,
                refreshed: Some(NOW - 1000),
                ..Default::default()
            },
        );
        c
    }

    #[test_id(tn4uf5q)]
    #[test]
    fn an_idle_reading_arms_no_deadline() {
        assert_eq!(look(&idle(), &Carry::default()), None);
        let quiet = key(Phase::Quiet);
        assert_eq!(look(&idle(), &quiet), None);
        assert_eq!(look(&idle(), &key(Phase::Cleared)), None);
    }

    #[test_id(tdz5k2m)]
    #[test]
    fn a_sentinel_owed_a_wake_arms_that_wake_plus_the_stale_threshold() {
        let mut s = idle();
        s.sentinel.next_due_ms = Some(NOW + 60_000);
        assert_eq!(
            look(&s, &Carry::default()),
            Some(Look {
                at_ms: NOW + 60_000 + 900_000 + OVER_MS,
                why: Why::Sentinel
            })
        );
    }

    #[test_id(tf9m1ws)]
    #[test]
    fn a_still_file_and_a_facts_run_each_arm_their_threshold_and_the_earlier_one_is_taken() {
        let mut s = idle();
        s.stills = vec![Still {
            bead: "sp-a".into(),
            since: (NOW / 1000) as i64,
            ..Default::default()
        }];
        s.facts_runs = vec![FactsRun {
            task: "t".into(),
            since: (NOW / 1000) as i64 - 200,
            ..Default::default()
        }];
        assert_eq!(
            look(&s, &Carry::default()),
            Some(Look {
                at_ms: NOW + 500_000 + OVER_MS,
                why: Why::Facts("t".into())
            })
        );
        s.facts_runs.clear();
        assert_eq!(
            look(&s, &Carry::default()),
            Some(Look {
                at_ms: NOW + 600_000 + OVER_MS,
                why: Why::Still("sp-a".into())
            })
        );
    }

    #[test_id(tq2c8vh)]
    #[test]
    fn a_halted_world_arms_no_sentinel_or_facts_deadline() {
        let mut s = idle();
        s.world_halted = true;
        s.sentinel.next_due_ms = Some(NOW + 60_000);
        s.facts_runs = vec![FactsRun {
            task: "t".into(),
            since: (NOW / 1000) as i64,
            ..Default::default()
        }];
        assert_eq!(look(&s, &Carry::default()), None);
    }

    #[test_id(tu6y0rd)]
    #[test]
    fn a_threshold_already_crossed_arms_nothing_for_it() {
        let mut s = idle();
        s.stills = vec![Still {
            bead: "sp-a".into(),
            since: (NOW / 1000) as i64 - 602,
            ..Default::default()
        }];
        assert_eq!(look(&s, &Carry::default()), None);
    }

    #[test_id(tk8h3jb)]
    #[test]
    fn a_counting_key_arms_one_sighting_a_sight_period_on() {
        for phase in [Phase::Seen, Phase::Unseen] {
            assert_eq!(
                look(&idle(), &key(phase)),
                Some(Look {
                    at_ms: NOW + 120_000,
                    why: Why::Sighting("k".into())
                })
            );
        }
    }

    #[test_id(tw7p4xe)]
    #[test]
    fn a_raised_key_arms_its_refresh_from_its_last_write() {
        assert_eq!(
            look(&idle(), &key(Phase::Firing)),
            Some(Look {
                at_ms: NOW - 1000 + 3_600_000,
                why: Why::Refresh("k".into())
            })
        );
    }

    #[test_id(tb1n6za)]
    #[test]
    fn a_read_that_failed_is_looked_at_again_a_sight_period_on() {
        for snap in [
            Snapshot::default(),
            Snapshot {
                conditions_unread: true,
                ..idle()
            },
            Snapshot {
                gate_runs_unread: true,
                ..idle()
            },
            Snapshot {
                facts_unread: true,
                ..idle()
            },
        ] {
            assert_eq!(
                look(&snap, &Carry::default()),
                Some(Look {
                    at_ms: NOW + 120_000,
                    why: Why::Retry
                })
            );
        }
    }
}
