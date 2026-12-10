use decider::{Ask, Decider, Decision, Effect, Event, Input, Outcome, Request, Root, Values, Watch};
use serde::{Deserialize, Serialize};

pub const NAME: &str = "sweep.target";
pub const OBSERVE: &str = "sweep.target.observe";
pub const REMOVE_TARGET: &str = "sweep.target.remove_target";
pub const REMOVE_FOREIGN_RUN: &str = "sweep.target.remove_foreign_run";
pub const REMOVE_HAND_TARGET: &str = "sweep.target.remove_hand_target";

/// The shortest time between two passes. Free disk has no event source: it is read when a run or
/// worktree directory is made or removed and when the soonest thing still to go stale does.
pub const CADENCE_MS: u64 = 120_000;
pub const OBSERVE_DEADLINE_MS: u64 = 60_000;
const REMOVE_TARGET_DEADLINE_MS: u64 = 120_000;
const REMOVE_RUN_DEADLINE_MS: u64 = 300_000;
/// A foreign-cache run directory older than this and not busy is stale.
pub const STALE_RUN_AGE_SECS: u64 = 3_600;

pub const KEYS: &[&str] = &[
    "SPIRA_REAP_DISK_FLOOR_GIB",
    "SPIRA_REAP_IDLE_SECS",
    "SPIRA_RUN",
    "SPIRA_HAND_TARGET_ROOTS",
    "SPIRA_HAND_TARGET_IDLE_SECS",
];

/// One worktree's build output.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Candidate {
    pub id: String,
    pub target: String,
    pub idle_secs: u64,
    pub busy: bool,
    pub bytes: u64,
}

/// One foreign-cache run directory.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForeignRun {
    pub path: String,
    pub age_secs: u64,
    pub busy: bool,
    pub bytes: u64,
}

/// A hand-built target nothing has written for the idle threshold. `written_at` is when it was
/// last written, in Unix seconds, so a rebuilt target at the same path is a new removal.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandTarget {
    pub path: String,
    pub guard: String,
    pub written_at: u64,
    pub bytes: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    /// Free space under the worktree root; `None` when unreadable, which reclaims nothing.
    pub free_bytes: Option<u64>,
    pub floor_bytes: u64,
    pub idle_secs_min: u64,
    pub candidates: Vec<Candidate>,
    pub foreign_stale: Vec<ForeignRun>,
    #[serde(default)]
    pub hand_stale: Vec<HandTarget>,
    /// Seconds until the first thing not yet stale becomes so: a foreign run, a hand-built target,
    /// or below the floor a candidate's idle bound.
    #[serde(default)]
    pub next_stale_in_secs: Option<u64>,
}

/// What `remove_target` is asked: the candidate, and the idle threshold it is checked against again.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Removal {
    pub candidate: Candidate,
    pub idle_secs_min: u64,
}

/// No carried state: every wake observes again.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Carry {}

/// Whether a run directory this old, busy or not, is the reaper's to take.
pub fn is_stale(age_secs: Option<u64>, min_age_secs: u64, busy: bool) -> bool {
    !busy && age_secs.is_some_and(|a| a >= min_age_secs)
}

/// The idle (`idle_secs >= min`), not busy candidates, oldest first and then by id, taken until
/// their summed bytes cover `deficit`; the last one taken may overshoot. Indexes into `items`.
pub fn pick_idle(items: &[Candidate], min: u64, deficit: u64) -> Vec<usize> {
    let mut idle: Vec<usize> = (0..items.len())
        .filter(|&i| items[i].idle_secs >= min && !items[i].busy)
        .collect();
    idle.sort_by(|&a, &b| {
        items[b]
            .idle_secs
            .cmp(&items[a].idle_secs)
            .then_with(|| items[a].id.cmp(&items[b].id))
    });
    let mut freed = 0u64;
    idle.into_iter()
        .take_while(|&i| {
            let more = freed < deficit;
            freed = freed.saturating_add(items[i].bytes);
            more
        })
        .collect()
}

fn request(name: &str, key: String, input: &impl Serialize, deadline_ms: u64) -> Effect {
    Effect::Request(Request {
        name: name.to_string(),
        key,
        input: serde_json::to_string(input).unwrap_or_default(),
        deadline_ms,
    })
}

/// Stale foreign runs, then hand-built targets, then, below the floor only, idle targets oldest
/// first until the deficit is covered.
fn removals(snap: &Snapshot) -> Vec<Effect> {
    let mut out: Vec<Effect> = snap
        .foreign_stale
        .iter()
        .filter(|r| is_stale(Some(r.age_secs), STALE_RUN_AGE_SECS, r.busy))
        .map(|r| request(REMOVE_FOREIGN_RUN, r.path.clone(), r, REMOVE_RUN_DEADLINE_MS))
        .collect();
    out.extend(snap.hand_stale.iter().map(|h| {
        request(
            REMOVE_HAND_TARGET,
            format!("{}@{}", h.path, h.written_at),
            h,
            REMOVE_RUN_DEADLINE_MS,
        )
    }));
    let Some(free) = snap.free_bytes.filter(|f| *f < snap.floor_bytes) else {
        return out;
    };
    for i in pick_idle(&snap.candidates, snap.idle_secs_min, snap.floor_bytes - free) {
        let c = &snap.candidates[i];
        out.push(request(
            REMOVE_TARGET,
            c.target.clone(),
            &Removal {
                candidate: c.clone(),
                idle_secs_min: snap.idle_secs_min,
            },
            REMOVE_TARGET_DEADLINE_MS,
        ));
    }
    out
}

#[derive(Default)]
pub struct Decide {
    asks: Vec<Ask>,
}

impl Decider for Decide {
    type State = Carry;
    type Config = ();

    const WATCHES: &'static [Watch] = &[
        Watch::PathList("SPIRA_HAND_TARGET_ROOTS"),
        Watch::File(Root::Run, "worktree"),
        Watch::UnderTo(Root::Run, "foreign-cache", 2),
    ];

    fn min_gap_ms(_: &()) -> u64 {
        CADENCE_MS
    }

    fn configure(values: &Values) -> Result<(), String> {
        KEYS.iter().try_for_each(|k| values.get(k).map(|_| ()))
    }

    fn declares(&self) -> &[Ask] {
        &self.asks
    }

    fn decide(&self, input: &Input<'_, Carry, ()>) -> Decision<Carry> {
        let mut decision = Decision {
            effects: vec![],
            carry: input.carried.clone(),
            next_wake_ms: None,
        };
        match input.event {
            Event::Woke => {
                decision.effects.push(Effect::Probe(Request {
                    name: OBSERVE.to_string(),
                    key: OBSERVE.to_string(),
                    input: String::new(),
                    deadline_ms: OBSERVE_DEADLINE_MS,
                }));
            }
            Event::Answered {
                asked,
                outcome: Outcome::Succeeded(body),
            } if asked.name == OBSERVE => {
                if let Ok(snap) = serde_json::from_str::<Snapshot>(body) {
                    decision.effects = removals(&snap);
                    decision.next_wake_ms = snap
                        .next_stale_in_secs
                        .map(|s| input.now_ms + s * 1000);
                }
            }
            Event::Answered { .. } | Event::Heard { .. } => {}
        }
        decision
    }
}

#[cfg(test)]
mod tests;
