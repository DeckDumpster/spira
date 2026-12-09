//! Keeps exactly one scheduled code review in a non-closed state: the morning after it closes, the next is
//! staged. Each tick asks the world for the reviews and the epoch the next one is due; `decide` over
//! snapshot and carried state only compares epochs and does no IO.
//! Topics: conditions, retained on `watch/cr-cadence/cr-<n>` while a review is stale and
//! `watch/cr-cadence/all` while opening the next fails; the staged review is an event on
//! `watch/cr-cadence/event`.

pub mod config;
mod reads;
mod row;
pub use row::{TaskRow, CLASSES};

use cr::record::{Kind, State};
use runtime::event::*;
use serde::{Deserialize, Serialize};

use super::{answered_effect, answers_observe, carried};
use task_kernel::watch_topics::{self, Standing, Watched};

pub const STREAM: &str = "watch.cr-cadence";
pub const TICK: EventKindTag = "cr-cadence.tick";
pub const STATE_TAG: EventKindTag = "cr-cadence.state";
pub const OBSERVE: &str = "cr-cadence.observe";
pub const OPEN: &str = "cr-cadence.open";
pub const NAME: &str = "cr-cadence";

const OBSERVE_DEADLINE_MS: u64 = 60_000;
pub const OPEN_CALL_SECS: u64 = 100;
const OPEN_DEADLINE_MS: u64 = (OPEN_CALL_SECS + 20) * 1000;
const DAY: u64 = 86_400;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CrCadence {
    pub interval_ms: u64,
    pub stale_days: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewObs {
    pub number: u32,
    pub kind: Kind,
    pub state: State,
    /// Milliseconds since the epoch, as the review record holds them.
    pub staged_at: u64,
    pub closed_at: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub reviews: Vec<ReviewObs>,
    pub due_at: u64,
    /// `cr`'s answer to whether a scheduled review is still live: its number and state.
    pub blocker: Option<(u32, State)>,
}

impl Snapshot {
    /// The snapshot of the review records, with the blocker as `cr` names it.
    pub fn from_records(records: &[cr::record::Review], due_at: u64) -> Snapshot {
        let reviews = records
            .iter()
            .map(|r| ReviewObs {
                number: r.number,
                kind: r.kind,
                state: r.state,
                staged_at: r.staged_at,
                closed_at: r.closed_at,
            })
            .collect();
        Snapshot {
            reviews,
            due_at,
            blocker: cr::record::scheduled_blocker(records),
        }
    }

    /// The same, from observations: each is given a record with nothing but the fields they carry.
    pub fn new(reviews: Vec<ReviewObs>, due_at: u64) -> Snapshot {
        let unit = cr::units::Unit {
            id: String::new(),
            kind: cr::units::Kind::Module,
            files: vec![],
            title: String::new(),
        };
        let records: Vec<cr::record::Review> = reviews
            .iter()
            .map(|o| cr::record::Review {
                number: o.number,
                kind: o.kind,
                state: o.state,
                source_repo: String::new(),
                source_sha: String::new(),
                collection: None,
                url: None,
                unit: unit.clone(),
                sealed_sha256: None,
                staged_at: o.staged_at,
                opened_at: None,
                published_at: None,
                closed_at: o.closed_at,
            })
            .collect();
        Snapshot::from_records(&records, due_at)
    }
}

/// Carried between ticks as the body of the latest state event, and sent to each observe: `anchor` is
/// when the row first looked, from which the first review is due when none has ever existed.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub anchor: Option<u64>,
    pub requested: Option<u64>,
    pub watch: Watched,
}

fn live(r: &ReviewObs) -> bool {
    r.state != State::Closed
}

/// The state to carry, and whether to open the next scheduled review.
pub fn decide(carry: &Carry, snap: &Snapshot, now: u64) -> (Carry, bool) {
    let mut next = carry.clone();
    next.anchor.get_or_insert(now);
    let open = snap.blocker.is_none() && now >= snap.due_at && carry.requested != Some(snap.due_at);
    if open {
        next.requested = Some(snap.due_at);
    }
    (next, open)
}

/// Each live review past the stale age, with its line.
fn stale<'a>(
    cfg: &'a CrCadence,
    snap: &'a Snapshot,
    now: u64,
) -> impl Iterator<Item = (u32, String)> + 'a {
    snap.reviews
        .iter()
        .filter(|r| live(r))
        .filter_map(move |r| {
            let age = now.saturating_sub(r.staged_at / 1000);
            (age > cfg.stale_days * DAY).then(|| {
                (
                    r.number,
                    format!("CR {:03} open {} days", r.number, age / DAY),
                )
            })
        })
}

const OPEN_FAILED: &str = "open-failed/";

/// The first moment after `now_ms` at which the snapshot changes what the row does: the next review
/// falling due, or a live review going stale.
fn due_at(cfg: &CrCadence, snap: &Snapshot, now_ms: u64) -> Option<u64> {
    let open = snap
        .blocker
        .is_none()
        .then_some(snap.due_at.saturating_mul(1000));
    let stale = snap.reviews.iter().filter(|r| live(r)).map(|r| {
        r.staged_at
            .saturating_add((cfg.stale_days * DAY + 1) * 1000)
    });
    open.into_iter()
        .chain(stale)
        .filter(|at| *at > now_ms)
        .min()
}

/// What the topics hold after a look: the stale reviews, and a failed open while the next review
/// is still owed.
fn standing(cfg: &CrCadence, watch: &Watched, snap: &Snapshot, now: u64) -> Vec<Standing> {
    let owed = snap.blocker.is_none() && now >= snap.due_at;
    let failed = watch
        .held
        .iter()
        .filter(|h| owed && h.id.starts_with(OPEN_FAILED))
        .cloned();
    stale(cfg, snap, now)
        .map(|(n, line)| watch.kept(&format!("stale/{n}"), &format!("cr-{n:03}"), || line))
        .chain(failed)
        .collect()
}

/// What the topics hold after an open ended: `failure` replaces whatever the last one said.
fn after_open(watch: &Watched, failure: Option<(&str, &str)>) -> Vec<Standing> {
    let mut held: Vec<Standing> = watch
        .held
        .iter()
        .filter(|h| !h.id.starts_with(OPEN_FAILED))
        .cloned()
        .collect();
    held.extend(failure.map(|(why, line)| {
        watch.kept(&watch_topics::digest_id(OPEN_FAILED, why), "all", || {
            line.to_string()
        })
    }));
    held
}

/// `cr open`'s first line is `<NNN> <unit>`.
fn staged_line(out: &str) -> String {
    let number = out.split_whitespace().next().unwrap_or("???");
    format!("CR {number} staged (scheduled): seal with cr seal --review {number}")
}

impl CrCadence {
    pub fn registration(self) -> Registration {
        Registration::new(NAME, self)
    }

    pub fn boot() -> (&'static str, &'static str, EventKind) {
        ("cr-cadence/boot", STREAM, EventKind::new(TICK, ""))
    }
}

fn state(c: &Carry) -> Command {
    Command::Emit(EventKind::new(
        STATE_TAG,
        &serde_json::to_string(c).unwrap_or_default(),
    ))
}

impl Handler for CrCadence {
    fn interests(&self) -> &[EventKindTag] {
        &[TICK, EFFECT_SUCCEEDED, EFFECT_FAILED, EFFECT_TIMED_OUT]
    }

    fn handle(&self, ctx: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
        if ev.stream.0 != STREAM {
            return vec![];
        }
        let now = ev.at / 1000;
        let carry = carried::<Carry>(view, &ev.stream, STATE_TAG);
        if ev.kind.tag == TICK {
            let input = watch_topics::asked_with(
                serde_json::to_value(&carry).unwrap_or_default(),
                NAME,
                &carry.watch.published,
            );
            return vec![
                Command::Probe(EffectSpec::probe(OBSERVE, input, OBSERVE_DEADLINE_MS)),
                Command::Timer {
                    at: ev.at + self.interval_ms,
                    kind: EventKind::new(TICK, ""),
                },
            ];
        }
        if let Some(again) = watch_topics::again(view, ev, &carry.watch.published) {
            return vec![Command::Effect(again)];
        }
        if answers_observe(view, ev, OBSERVE) {
            let Some(snap) = (ev.kind.tag == EFFECT_SUCCEEDED)
                .then(|| serde_json::from_str::<Snapshot>(&ev.kind.body).ok())
                .flatten()
            else {
                return vec![];
            };
            let (mut next, open) = decide(&carry, &snap, now);
            let change = next
                .watch
                .pass(NAME, standing(self, &carry.watch, &snap, now), ev.at);
            ctx.event()
                .set("cr_cadence.held", next.watch.held.len() as u64);
            let mut cmds = vec![];
            if next != carry {
                cmds.push(state(&next));
            }
            if open {
                cmds.push(Command::Effect(EffectSpec::keyed(
                    OPEN,
                    format!("{NAME}:open:{}", snap.due_at),
                    String::new(),
                    OPEN_DEADLINE_MS,
                )));
            }
            cmds.extend(change.map(Command::Effect));
            cmds.extend(due_at(self, &snap, ev.at).map(|at| Command::Due { at }));
            return cmds;
        }
        if answered_effect(view, ev).as_deref() != Some(OPEN) {
            return vec![];
        }
        if ev.kind.tag == EFFECT_SUCCEEDED {
            let staged = staged_line(&ev.kind.body);
            let mut next = carry.clone();
            let change = next.watch.pass(NAME, after_open(&carry.watch, None), ev.at);
            let mut cmds = if next == carry {
                vec![]
            } else {
                vec![state(&next)]
            };
            cmds.push(Command::Effect(watch_topics::report(NAME, &staged, ev.at)));
            cmds.extend(change.map(Command::Effect));
            return cmds;
        }
        let why = if ev.kind.tag == EFFECT_FAILED {
            ev.kind.body.trim()
        } else {
            "timed out"
        };
        let line = format!("cr open --count 1 --scheduled failed: {why}");
        let mut retry = Carry {
            requested: None,
            ..carry.clone()
        };
        let change = retry
            .watch
            .pass(NAME, after_open(&carry.watch, Some((why, &line))), ev.at);
        let mut cmds = vec![state(&retry)];
        cmds.extend(change.map(Command::Effect));
        cmds.push(Command::Due {
            at: ev.at + self.interval_ms,
        });
        cmds
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rigs::*;
    use runtime::taskrig::TaskRig;

    const STALE: u64 = 14;

    fn cfg() -> CrCadence {
        CrCadence {
            interval_ms: 3_600_000,
            stale_days: STALE,
        }
    }

    fn review(number: u32, state: State, staged_s: u64) -> ReviewObs {
        ReviewObs {
            number,
            kind: Kind::Scheduled,
            state,
            staged_at: staged_s * 1000,
            closed_at: (state == State::Closed).then_some(staged_s * 1000),
        }
    }

    fn snap(reviews: Vec<ReviewObs>, due_s: u64) -> Snapshot {
        Snapshot::new(reviews, due_s)
    }

    #[test_id(t9i3gw7)]
    #[test]
    fn a_due_review_with_no_live_one_is_opened_once_per_due_epoch() {
        let s = snap(vec![review(1, State::Closed, 0)], 100);
        let (next, open) = decide(&Carry::default(), &s, 100);
        assert!(open);
        assert_eq!(next.requested, Some(100));
        let (_, again) = decide(&next, &s, 200);
        assert!(!again);
    }

    #[test_id(to0sjdu)]
    #[test]
    fn a_review_not_yet_due_is_not_opened() {
        let (_, open) = decide(&Carry::default(), &snap(vec![], 100), 99);
        assert!(!open);
    }

    #[test_id(tsd82no)]
    #[test]
    fn a_live_scheduled_review_blocks_opening_the_next() {
        let s = snap(vec![review(1, State::Open, 0)], 10);
        assert!(s.blocker.is_some());
        let (_, open) = decide(&Carry::default(), &s, 1000);
        assert!(!open);
    }

    #[test_id(tenvki3)]
    #[test]
    fn the_anchor_is_set_by_the_first_look_and_kept() {
        let s = snap(vec![], 10_000);
        let (first, _) = decide(&Carry::default(), &s, 50);
        assert_eq!(first.anchor, Some(50));
        let (second, _) = decide(&first, &s, 90);
        assert_eq!(second.anchor, Some(50));
    }

    #[test_id(tdls4t9)]
    #[test]
    fn a_live_review_is_stale_only_past_the_limit() {
        let s = snap(
            vec![
                review(1, State::Open, 0),
                review(2, State::Closed, 0),
                review(3, State::Staged, 14 * DAY),
            ],
            u64::MAX / 2000,
        );
        let now = 14 * DAY + 5 * DAY;
        let found: Vec<_> = stale(&cfg(), &s, now).collect();
        assert_eq!(found, vec![(1, "CR 001 open 19 days".to_string())]);
        assert_eq!(stale(&cfg(), &s, 14 * DAY).count(), 0);
    }

    #[test_id(tfa2zl8)]
    #[test]
    fn the_next_wake_is_the_earliest_of_the_due_epoch_and_a_review_going_stale() {
        let s = snap(vec![review(1, State::Open, 100)], 0);
        assert!(s.blocker.is_some());
        let stale_at = (100 + STALE * DAY + 1) * 1000;
        assert_eq!(due_at(&cfg(), &s, 0), Some(stale_at));
        assert_eq!(due_at(&cfg(), &s, stale_at), None);
        let free = snap(vec![review(1, State::Closed, 100)], 500);
        assert_eq!(due_at(&cfg(), &free, 0), Some(500_000));
    }

    #[test_id(tpy8v6m)]
    #[test]
    fn the_staged_line_names_the_number_cr_open_printed() {
        assert_eq!(
            staged_line("042 unit-x\nmore"),
            "CR 042 staged (scheduled): seal with cr seal --review 042"
        );
        assert!(staged_line("").starts_with("CR ??? staged"));
    }

    fn world(s: Snapshot) -> impl Fn() -> String + Send + Sync + 'static {
        move || serde_json::to_string(&s).unwrap()
    }

    fn rig(s: Snapshot, open: Result<&'static str, &'static str>) -> TaskRig {
        watching(cfg().registration(), OBSERVE, world(s))
            .double(OPEN, move |_| open.map(String::from).map_err(String::from))
    }

    fn opens(rig: &TaskRig) -> Vec<String> {
        rig.requested()
            .iter()
            .filter(|q| q.name == OPEN)
            .map(|q| q.key.clone())
            .collect()
    }

    #[test_id(t9gmrto)]
    #[test]
    fn a_due_review_is_opened_under_a_key_naming_its_epoch() {
        let mut rig = rig(snap(vec![], 0), Ok("007 unit"));
        tick(&mut rig, STREAM, TICK);
        assert_eq!(opens(&rig), vec![format!("{NAME}:open:0")]);
    }

    #[test_id(tks0zl7)]
    #[test]
    fn a_staged_review_is_reported_as_an_event_and_not_opened_again() {
        let mut rig = rig(snap(vec![], 0), Ok("007 unit"));
        tick(&mut rig, STREAM, TICK);
        rig.advance(3_600_000).unwrap();
        assert_eq!(opens(&rig).len(), 1);
        assert!(publishes(&rig)
            .iter()
            .any(|p| p.to_string().contains("CR 007 staged (scheduled)")));
    }

    #[test_id(t19koqn)]
    #[test]
    fn a_failed_open_is_held_and_asked_again_a_cadence_later() {
        let mut rig = rig(snap(vec![], 0), Err("no network"));
        tick(&mut rig, STREAM, TICK);
        assert!(publishes(&rig)[0]
            .to_string()
            .contains("cr open --count 1 --scheduled failed: no network"));
        assert_eq!(opens(&rig).len(), 1);
        rig.advance(3_599_999).unwrap();
        assert_eq!(opens(&rig).len(), 1, "not asked again before a cadence");
        rig.advance(1).unwrap();
        assert_eq!(opens(&rig).len(), 2, "{:?}", opens(&rig));
    }

    #[test_id(t1zkeon)]
    #[test]
    fn an_open_that_times_out_is_held_as_timed_out_and_asked_again_a_cadence_later() {
        let mut rig = TaskRig::new(1, cfg().registration())
            .unwrap()
            .double(OBSERVE, {
                let w = world(snap(vec![], 0));
                move |_| Ok(w())
            });
        rig = rig.hanging(OPEN);
        tick(&mut rig, STREAM, TICK);
        rig.advance(3_600_000).unwrap();
        assert_eq!(opens(&rig).len(), 2);
        assert!(publishes(&rig)[0].to_string().contains("failed: timed out"));
    }

    #[test_id(tpgnbxq)]
    #[test]
    fn a_stale_review_is_held_and_cleared_when_it_closes() {
        let stale = snap(vec![review(1, State::Open, 0)], 0);
        let stale_json = serde_json::to_string(&stale).unwrap();
        let closed_json =
            serde_json::to_string(&snap(vec![review(1, State::Closed, 0)], u64::MAX / 2000))
                .unwrap();
        let n = std::sync::atomic::AtomicUsize::new(0);
        let mut rig = TaskRig::new(1, cfg().registration())
            .unwrap()
            .double(OBSERVE, move |_| {
                Ok(
                    if n.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                        stale_json.clone()
                    } else {
                        closed_json.clone()
                    },
                )
            })
            .double(task_kernel::answers::WATCH_PUBLISH, |_| Ok(String::new()));
        rig.advance(20 * DAY * 1000).unwrap();
        tick(&mut rig, STREAM, TICK);
        assert!(publishes(&rig)[0]
            .to_string()
            .contains("CR 001 open 20 days"));
        rig.advance(3_600_000).unwrap();
        let cleared = publishes(&rig)[1]["clear"].clone();
        assert_eq!(cleared.as_array().map(Vec::len), Some(1));
        assert!(publishes(&rig)[0]
            .to_string()
            .contains(cleared[0].as_str().unwrap()));
    }
}

/// What this task asks of the host's effects.
pub trait HostBinding: crate::Host {
    fn cr_cadence_snapshot(&self, input: &str) -> Result<String, String>;
    fn cr_open(&self) -> Result<String, String>;
}
