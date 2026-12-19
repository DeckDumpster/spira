//! LOCK HOLDERS CHECK: names what a stalled queue is blocked on. Stalled is certified beads waiting
//! for the stall window, counted from the later of the oldest waiting item's certification and the last landing; the incident lists each held lock with the holder its locker
//! recorded and stands until the stall ends. A stall that is only an open round's own locks is that
//! round's to cut.

use std::collections::BTreeSet;
use std::path::Path;

use crate::sentinel_wire::{
    certified, depth, heard, last_landed, read, Alarm, Certified, Heard, Holder, QueueAsk,
    QueueSeen, EVERY_MS, QUEUE_READ,
};
use decider::{Arg, Ask, Decider, Decision, Facts, Input, Values};

pub const NAME: &str = "lock-holders-check";
const STALL_MINS: &str = "SPIRA_QUEUE_THROTTLE_STALL_MINS";
const QUEUE_DIR: &str = "SPIRA_QUEUE_DIR";
const CERTIFIED: &str = "certified";
const LANDED: &str = "landed";
const BATCHES: &str = "batches";
const REFERENCE: &str = "incident:queue-lock-holders";
/// How far back the newest landing is looked for: ten years.
const LANDED_WINDOW_SECS: &str = "315360000";
const TERMINAL_ROUNDS: [&str; 4] = ["LANDED", "SETTLED", "ABANDONED", "DISCARDED"];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub stall_mins: i64,
    pub queue_dir: String,
}

#[derive(Clone, Debug)]
pub struct Decide {
    asks: Vec<Ask>,
}

impl Default for Decide {
    fn default() -> Self {
        let call = |words: &[&str]| words.iter().map(|w| Arg::text(w)).collect::<Vec<_>>();
        Decide {
            asks: vec![
                Ask::read(CERTIFIED, call(&["list", "--state", "CERTIFIED"])),
                Ask::read(
                    LANDED,
                    call(&[
                        "audits",
                        "--newest",
                        "--to-state",
                        "LANDED",
                        "--window",
                        LANDED_WINDOW_SECS,
                    ]),
                ),
                Ask::read(BATCHES, call(&["list", "--batches", "--window", "1"])),
            ],
        }
    }
}

/// What a held lock is, as the incident lists it.
fn render(holders: &[Holder]) -> String {
    let mut s = String::new();
    for h in holders {
        let lock = &h.lock;
        match (h.pid, h.suspect()) {
            (None, _) => s.push_str(&format!("{lock}  held, no holder record  LEAKED-LOCK SUSPECT (the locker wrote no record; `fuser -v {lock}` names the holder)\n")),
            (Some(pid), false) => s.push_str(&format!("{lock}  pid {pid}  {}\n", h.who)),
            (Some(pid), true) => s.push_str(&format!(
                "{lock}  pid {pid}  {}  LEAKED-LOCK SUSPECT (the lock outlived its recorded holder, so a process it started still holds the descriptor; `fuser -v {lock}` names it)\n",
                h.who
            )),
        }
    }
    s
}

/// The repository whose queue a live `round` verb holds; its open round accounts for the hold.
fn round_repo<'a>(h: &'a Holder, queue_dir: &str) -> Option<&'a str> {
    let dir = Path::new(&h.lock).parent()?;
    if h.suspect() || !h.who.starts_with("round ") || dir.parent() != Some(Path::new(queue_dir)) {
        return None;
    }
    dir.file_name()?.to_str()
}

/// The repositories with a round short of a terminal state.
fn open_rounds(listed: &str) -> Result<BTreeSet<String>, String> {
    let rows: Vec<serde_json::Value> =
        serde_json::from_str(listed).map_err(|e| format!("the round list is unreadable: {e}"))?;
    Ok(rows
        .iter()
        .filter(|r| {
            !r["state"]
                .as_str()
                .is_some_and(|s| TERMINAL_ROUNDS.contains(&s))
        })
        .map(|r| r["repo"].as_str().unwrap_or_default().to_string())
        .collect())
}

fn disp(v: Option<i64>) -> String {
    v.map_or_else(|| "?".into(), |n| n.to_string())
}

struct Gathered {
    rows: Vec<Certified>,
    landed: Option<i64>,
    open: Result<BTreeSet<String>, String>,
}

fn gathered(facts: &Facts) -> Result<Gathered, String> {
    Ok(Gathered {
        rows: certified(facts.read(CERTIFIED)?)?,
        landed: last_landed(facts.read(LANDED)?),
        open: open_rounds(facts.read(BATCHES)?),
    })
}

/// When the stall began: the later of the last landing and the oldest waiting item's certification.
fn stall_start(g: &Gathered, seen: &QueueSeen) -> Option<i64> {
    let certified = g
        .rows
        .iter()
        .filter(|r| depth(std::slice::from_ref(*r), &seen.rows) > 0)
        .filter_map(|r| r.since)
        .min();
    g.landed.max(certified)
}

/// What a pass says over what the source saw.
fn pass(
    cfg: &Config,
    g: &Gathered,
    seen: &QueueSeen,
    now_s: i64,
    now_ms: u64,
) -> Vec<decider::Effect> {
    let held = |r: &str| seen.noted.iter().any(|n| n == r);
    let depth = depth(&g.rows, &seen.rows);
    let since = stall_start(g, seen).map(|at| (now_s - at) / 60);
    if depth == 0 || since.is_some_and(|m| m < cfg.stall_mins) {
        return held(REFERENCE)
            .then(|| {
                Alarm::Clear {
                    references: vec![REFERENCE.into()],
                }
                .effect(now_ms)
            })
            .into_iter()
            .collect();
    }
    if held(REFERENCE) || seen.holders.is_empty() {
        return vec![];
    }
    let rounds: Option<Vec<&str>> = seen
        .holders
        .iter()
        .map(|h| round_repo(h, &cfg.queue_dir))
        .collect();
    if let Some(repos) = rounds {
        match &g.open {
            Ok(open) if repos.iter().all(|r| open.contains(*r)) => return vec![],
            Ok(_) => {}
            Err(_) => return vec![],
        }
    }
    let suspects = seen.holders.iter().filter(|h| h.suspect()).count();
    let stalled_for = format!("depth {depth}, stalled for {}m", disp(since));
    let body = format!(
        "The queue has stalled ({stalled_for}). Held landing/gate lock files and their recorded holders:\n\n{}\nA suspect lock outlived its recorded holder: a process the holder started inherited the descriptor; killing it releases the lock.\n",
        render(&seen.holders)
    );
    vec![Alarm::raise(
        "QUEUE STALL: lock holders",
        &body,
        if suspects > 0 { 1 } else { 2 },
        REFERENCE,
        "queue-lock-holders",
    )
    .effect(now_ms)]
}

impl Decider for Decide {
    type State = ();
    type Config = Config;
    const TOPICS: &'static [&'static str] = &["ref/#"];

    fn min_gap_ms(_: &Config) -> u64 {
        EVERY_MS
    }

    fn period_ms(_: &Config) -> u64 {
        EVERY_MS
    }

    fn configure(values: &Values) -> Result<Config, String> {
        let raw = values.get(STALL_MINS)?;
        Ok(Config {
            stall_mins: raw
                .trim()
                .parse()
                .map_err(|e| format!("{STALL_MINS} must be a number, got {raw:?}: {e}"))?,
            queue_dir: values.get(QUEUE_DIR)?.to_string(),
        })
    }

    fn declares(&self) -> &[Ask] {
        &self.asks
    }

    fn decide(&self, input: &Input<'_, (), Config>) -> Decision<()> {
        let mut decision = Decision {
            effects: vec![],
            carry: (),
            next_wake_ms: None,
        };
        match heard(input.event, QUEUE_READ) {
            Heard::Wake => {
                if let Ok(g) = input
                    .facts
                    .map_err(|_| ())
                    .and_then(|f| gathered(f).map_err(|_| ()))
                {
                    decision.effects = vec![read(
                        QUEUE_READ,
                        &QueueAsk {
                            rows: g.rows,
                            locks: true,
                        },
                    )];
                }
            }
            Heard::Read { body: Ok(body), .. } => {
                if let (Ok(Ok(g)), Ok(seen)) = (
                    input.facts.map(gathered),
                    serde_json::from_str::<QueueSeen>(body),
                ) {
                    let stalls = stall_start(&g, &seen)
                        .and_then(|at| u64::try_from((at + input.config.stall_mins * 60) * 1000).ok())
                        .filter(|at| *at > input.now_ms);
                    decision.next_wake_ms = (depth(&g.rows, &seen.rows) > 0)
                        .then(|| stalls.unwrap_or(input.now_ms + EVERY_MS));
                    decision.effects = pass(
                        input.config,
                        &g,
                        &seen,
                        (input.now_ms / 1000) as i64,
                        input.now_ms,
                    );
                }
            }
            Heard::Read { body: Err(_), .. } | Heard::Other => {}
        }
        decision
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sentinel_wire::{Branch, ALARM};
    use decider::{Asked, Effect, Event, Outcome};

    const NOW_S: i64 = 1_000_000;
    const QUEUE: &str = "queue-dir";

    fn cfg() -> Config {
        Config {
            stall_mins: 50,
            queue_dir: QUEUE.into(),
        }
    }

    fn facts(n: usize, landed_mins_ago: Option<i64>, rounds: &str) -> Facts {
        let rows: Vec<String> = (0..n)
            .map(|i| format!(r#"{{"bead_id":"sp-{i}","tip":"t{i}","since":1}}"#))
            .collect();
        let mut f = Facts::default();
        f.reads
            .insert(CERTIFIED.into(), format!("[{}]", rows.join(",")));
        f.reads.insert(
            LANDED.into(),
            landed_mins_ago.map_or_else(
                || "{}".to_string(),
                |m| format!(r#"{{"lc_key":"sp-x","newest_at":{}}}"#, NOW_S - m * 60),
            ),
        );
        f.reads.insert(BATCHES.into(), rounds.into());
        f
    }

    fn holder(lock: &str, pid: Option<u32>, who: &str, alive: bool) -> Holder {
        Holder {
            lock: lock.into(),
            pid,
            who: who.into(),
            alive,
        }
    }

    fn seen(n: usize, holders: Vec<Holder>, noted: &[&str]) -> QueueSeen {
        QueueSeen {
            rows: (0..n)
                .map(|i| Branch {
                    id: format!("sp-{i}"),
                    branch: true,
                    landed: Some(false),
                })
                .collect(),
            noted: noted.iter().map(|s| s.to_string()).collect(),
            holders,
            lock_files: 3,
            ..QueueSeen::default()
        }
    }

    fn turn(facts: &Facts, event: &Event) -> Decision<()> {
        Decide::default().decide(&Input {
            event,
            now_ms: NOW_S as u64 * 1000,
            facts: Ok(facts),
            delivered: &[],
            carried: &(),
            config: &cfg(),
        })
    }

    fn answered(seen: &QueueSeen) -> Event {
        Event::Answered {
            asked: Asked {
                name: QUEUE_READ.into(),
                input: String::new(),
            },
            outcome: Outcome::Succeeded(serde_json::to_string(seen).unwrap()),
        }
    }

    fn alarms(d: &Decision<()>) -> Vec<serde_json::Value> {
        d.effects
            .iter()
            .filter_map(|e| match e {
                Effect::Request(r) if r.name == ALARM => serde_json::from_str(&r.input).ok(),
                _ => None,
            })
            .collect()
    }

    const NO_ROUNDS: &str = "[]";

    #[test_id(tom48uh)]
    #[test]
    fn a_wake_asks_the_source_for_the_branches_and_the_locks() {
        let d = turn(&facts(2, Some(1), NO_ROUNDS), &Event::Woke);
        let [Effect::Probe(p)] = &d.effects[..] else {
            panic!("{:?}", d.effects)
        };
        let asked: QueueAsk = serde_json::from_str(&p.input).unwrap();
        assert_eq!(
            (p.name.as_str(), asked.rows.len(), asked.locks),
            (QUEUE_READ, 2, true)
        );
    }

    #[test_id(tdik513)]
    #[test]
    fn a_stall_at_the_window_names_every_held_lock_and_a_suspect_makes_it_priority_one() {
        let held = vec![
            holder("run/landing.lock", Some(7), "landing", true),
            holder("run/gate-admission/slot.1.lock", None, "", false),
        ];
        let d = turn(
            &facts(2, Some(50), NO_ROUNDS),
            &answered(&seen(2, held, &[])),
        );
        let [raised] = &alarms(&d)[..] else {
            panic!("{:?}", d.effects)
        };
        let raise = &raised["raise"];
        assert_eq!(raise["reference"], REFERENCE);
        assert_eq!(raise["priority"], 1);
        let body = raise["body"].as_str().unwrap();
        assert!(body.contains("depth 2, stalled for 50m"), "{body}");
        assert!(
            body.contains("run/landing.lock  pid 7  landing\n"),
            "{body}"
        );
        assert!(
            body.contains("held, no holder record  LEAKED-LOCK SUSPECT"),
            "{body}"
        );
    }

    fn certified_ago(f: &mut Facts, mins: i64) {
        f.reads.insert(
            CERTIFIED.into(),
            format!(r#"[{{"bead_id":"sp-0","tip":"t0","since":{}}}]"#, NOW_S - mins * 60),
        );
    }

    #[test_id(tscl5g1)]
    #[test]
    fn an_item_certified_after_a_quiet_spell_is_not_a_stall_until_it_has_waited_the_window() {
        let held = vec![holder("run/landing.lock", Some(7), "landing", true)];
        let mut fresh = facts(1, Some(500), NO_ROUNDS);
        certified_ago(&mut fresh, 5);
        let d = turn(&fresh, &answered(&seen(1, held.clone(), &[])));
        assert!(d.effects.is_empty(), "{:?}", d.effects);
        let mut waited = facts(1, Some(500), NO_ROUNDS);
        certified_ago(&mut waited, 60);
        let d = turn(&waited, &answered(&seen(1, held, &[])));
        let [raised] = &alarms(&d)[..] else {
            panic!("{:?}", d.effects)
        };
        let body = raised["raise"]["body"].as_str().unwrap();
        assert!(body.contains("stalled for 60m"), "{body}");
        assert!(body.contains("run/landing.lock  pid 7"), "{body}");
    }

    #[test_id(thmjwhl)]
    #[test]
    fn a_queue_that_landed_within_the_window_or_has_nothing_waiting_is_not_stalled_and_files_nothing(
    ) {
        let held = vec![holder("run/landing.lock", Some(7), "landing", true)];
        let fresh = turn(
            &facts(2, Some(49), NO_ROUNDS),
            &answered(&seen(2, held.clone(), &[])),
        );
        assert!(fresh.effects.is_empty(), "{:?}", fresh.effects);
        let empty = turn(
            &facts(0, Some(500), NO_ROUNDS),
            &answered(&seen(0, held, &[])),
        );
        assert!(empty.effects.is_empty(), "{:?}", empty.effects);
    }

    #[test_id(tx7x53l)]
    #[test]
    fn the_incident_stands_while_the_stall_does_and_is_cleared_when_it_ends() {
        let held = vec![holder("run/landing.lock", Some(7), "landing", true)];
        let standing = turn(
            &facts(2, Some(90), NO_ROUNDS),
            &answered(&seen(2, held.clone(), &[REFERENCE])),
        );
        assert!(standing.effects.is_empty(), "{:?}", standing.effects);
        let ended = turn(
            &facts(2, Some(1), NO_ROUNDS),
            &answered(&seen(2, held, &[REFERENCE])),
        );
        assert_eq!(
            alarms(&ended),
            [serde_json::json!({"clear": {"references": [REFERENCE]}})]
        );
    }

    #[test_id(ti792fy)]
    #[test]
    fn a_stall_with_no_lock_held_files_nothing() {
        let d = turn(
            &facts(2, Some(90), NO_ROUNDS),
            &answered(&seen(2, vec![], &[])),
        );
        assert!(d.effects.is_empty(), "{:?}", d.effects);
    }

    #[test_id(t4dh3tb)]
    #[test]
    fn a_stall_that_is_only_an_open_rounds_own_locks_files_nothing_and_a_closed_round_does() {
        let held = vec![holder(
            "queue-dir/spira/lock.lock",
            Some(7),
            "round cut",
            true,
        )];
        let open = r#"[{"state":"CI_RUNNING","repo":"spira"}]"#;
        let d = turn(
            &facts(2, Some(90), open),
            &answered(&seen(2, held.clone(), &[])),
        );
        assert!(d.effects.is_empty(), "{:?}", d.effects);
        let closed = r#"[{"state":"LANDED","repo":"spira"}]"#;
        let d = turn(
            &facts(2, Some(90), closed),
            &answered(&seen(2, held.clone(), &[])),
        );
        assert_eq!(alarms(&d).len(), 1);
        let unreadable = turn(
            &facts(2, Some(90), "not json"),
            &answered(&seen(2, held, &[])),
        );
        assert!(unreadable.effects.is_empty());
        assert!(unreadable.next_wake_ms.is_some(), "a stalled queue is sampled again");
    }

    #[test_id(tto7r84)]
    #[test]
    fn a_source_reported_down_raises_and_clears_nothing() {
        for outcome in [
            Outcome::Failed("source-disk exited: exit status: 3".into()),
            Outcome::TimedOut {
                lost_at_restart: true,
            },
        ] {
            let event = Event::Answered {
                asked: Asked {
                    name: QUEUE_READ.into(),
                    input: String::new(),
                },
                outcome,
            };
            let d = turn(&facts(2, Some(90), NO_ROUNDS), &event);
            assert!(d.effects.is_empty(), "{:?}", d.effects);
        }
    }

    #[test_id(tkcgqyc)]
    #[test]
    fn the_declared_keys_are_read_and_a_stall_window_that_is_not_a_number_is_refused_by_name() {
        let values = |mins: &str| Values::of([(STALL_MINS, mins), (QUEUE_DIR, "q")]);
        assert_eq!(
            Decide::configure(&values("50")).unwrap(),
            Config {
                stall_mins: 50,
                queue_dir: "q".into()
            }
        );
        assert!(Decide::configure(&values("soon"))
            .unwrap_err()
            .contains(STALL_MINS));
    }
}
